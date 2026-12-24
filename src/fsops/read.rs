//! The `read`, `list` and `stat` operations: rendering, decoding and read memory.

use super::*;
use crate::runmem::{self, Repeats};

/// What `read` already sent for one file: sorted inclusive `(lo, hi, max_line_chars)` ranges of
/// one exact content. Keeping multiple disjoint windows avoids forgetting lines 1..100 when the
/// agent jumps to lines 500..600, and per-range width avoids wiping wider reads when a narrower
/// read follows.
struct Served {
    version: Version,
    ranges: Vec<(usize, usize, usize)>,
    at: std::time::Instant,
}

const SERVED_IDLE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const SERVED_MAX: usize = 256;
const SERVED_MAX_RANGES: usize = 32;
const RESULT_MEM_MAX_KEY: usize = 512;

static RESULTS: Repeats = Repeats::new();

fn result_mem_key(op: &str, cwd: &Path, args: &Value) -> Option<String> {
    let map = args.as_object()?;
    let norm = super::norm_dir_key(cwd);
    let mut out = String::with_capacity(op.len() + norm.len() + 32);
    out.push_str(op);
    out.push('\0');
    out.push_str(&norm);
    out.push('\0');
    // A `Map` iterates, and prints, in key order, so argument order does not change the key.
    for (k, v) in map {
        if v.is_null() || matches!(k.as_str(), "fresh" | "cwd" | "op") {
            continue;
        }
        let _ = serde_json::to_string(k).map(|s| out.push_str(&s));
        out.push('=');
        out.push_str(&v.to_string());
        out.push(';');
        if out.len() > RESULT_MEM_MAX_KEY {
            return None;
        }
    }
    Some(out)
}

/// Hash-only repeat suppression for read-only `fs` ops (`glob`, `grep`, `list`, `outline`, etc.).
/// Because the op already ran and we hash its rendered reply bytes, any edit that changes output by
/// even one byte automatically returns the fresh reply. No reply text is retained in memory.
pub(super) fn check_result_mem(op: &str, root: &Root, args: &Value, reply: &mut Reply) {
    use std::hash::{Hash, Hasher};
    if !matches!(
        op,
        "glob" | "grep" | "list" | "stat" | "outline" | "orient" | "symbols" | "refs" | "diff_symbols" | "context" | "impact"
    ) || !text_stubs_on()
        || reply.is_error
        || !reply.images.is_empty()
    {
        return;
    }
    let Some(key) = result_mem_key(op, &root.cwd, args) else {
        return;
    };
    let len = reply.text.len();
    if len < runmem::MIN_BYTES {
        RESULTS.forget(&key);
        return;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    reply.text.hash(&mut h);
    let hash = h.finish();
    if !bool_arg(args, "fresh", false) {
        if let Some(age) = RESULTS.recall(&key, hash) {
            reply.text = format!(
                "[qx] unchanged since your last {op} ({age} ago, {len}B): the text you already have is still current; fresh=true sends it again"
            );
            // Replace full structured payload (e.g. `context`'s `text` or symbol arrays) so
            // `Structured::Full` clients get the same token savings.
            let mut mini = json!({ "op": op, "unchanged": true, "bytes": len });
            if let (Value::Object(dst), Value::Object(src)) = (&mut mini, &reply.structured) {
                if let Some(p) = src.get("path").filter(|v| v.is_string()) {
                    dst.insert("path".into(), p.clone());
                }
                if let Some(c) = src.get("count").filter(|v| v.is_number()) {
                    dst.insert("count".into(), c.clone());
                }
            }
            reply.structured = mini;
            reply.raw = len;
            return;
        }
    }
    // A reply longer than the room left is cut on its way out: the client never gets all of it.
    if len > root.room {
        RESULTS.forget(&key);
        return;
    }
    RESULTS.remember(&key, hash);
}

fn served() -> &'static Mutex<HashMap<PathBuf, Served>> {
    static MAP: OnceLock<Mutex<HashMap<PathBuf, Served>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `QX_READ_MEMORY=off` turns the stubs off for the whole server.
pub(super) fn read_memory_on() -> bool {
    std::env::var("QX_READ_MEMORY").map(|v| !v.eq_ignore_ascii_case("off")).unwrap_or(true)
}

/// Whether a repeat may be answered with "unchanged since your last read". Claude Code's subagents share
/// one server, and a compacted session has lost what it read, so there qx cannot tell who holds the
/// text: 73 of 92 stubs in two weeks of transcripts went to an agent that had never seen it. Grok and
/// Cursor keep one server for every chat of a window, which is the same problem.
fn text_stubs_on() -> bool {
    read_memory_on() && crate::client::current().spec().shared == crate::client::Shared::No
}

/// True when sorted `(a, b, width)` ranges with `width >= need_width` cover every line in `lo..=hi`.
fn ranges_cover(ranges: &[(usize, usize, usize)], lo: usize, hi: usize, need_width: usize) -> bool {
    if hi < lo {
        return false;
    }
    let mut covered = lo;
    for &(a, b, w) in ranges {
        if w < need_width {
            continue;
        }
        if a > covered {
            break;
        }
        if b >= covered {
            if b >= hi {
                return true;
            }
            covered = b.saturating_add(1);
        }
    }
    false
}

/// True when lines `lo..=hi` of this exact content were already sent, at least as wide, within the idle limit.
fn already_served(path: &Path, version: Version, lo: usize, hi: usize, max_line_chars: usize) -> bool {
    let map = served().lock().unwrap_or_else(|e| e.into_inner());
    map.get(path).is_some_and(|s| {
        s.version.len == version.len
            && s.version.hash == version.hash
            && s.at.elapsed() < SERVED_IDLE
            && ranges_cover(&s.ranges, lo, hi, max_line_chars)
    })
}

fn insert_merged_range(ranges: &mut Vec<(usize, usize, usize)>, lo: usize, hi: usize, width: usize) {
    ranges.push((lo, hi, width));
    // Coalesce adjacent or overlapping ranges that share the same clip width.
    ranges.sort_unstable_by_key(|&(a, b, w)| (w, a, b));
    let mut by_width: Vec<(usize, usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b, w) in ranges.drain(..) {
        if let Some(last) = by_width.last_mut() {
            if last.2 == w && a <= last.1.saturating_add(1) {
                last.1 = last.1.max(b);
                continue;
            }
        }
        by_width.push((a, b, w));
    }
    // Drop any range fully covered by an equal-or-wider range.
    let mut kept: Vec<(usize, usize, usize)> = Vec::with_capacity(by_width.len());
    for (i, &(a, b, w)) in by_width.iter().enumerate() {
        let subsumed = by_width.iter().enumerate().any(|(j, &(a2, b2, w2))| {
            j != i && a2 <= a && b <= b2 && (w2 > w || (w2 == w && (a2, b2) != (a, b)))
        });
        if !subsumed {
            kept.push((a, b, w));
        }
    }
    kept.sort_unstable();
    // Bound stored ranges without evicting the range that was just served.
    while kept.len() > SERVED_MAX_RANGES {
        let evict = kept
            .iter()
            .position(|&(a, b, w)| !(a <= lo && hi <= b && w >= width))
            .unwrap_or(0);
        kept.remove(evict);
    }
    *ranges = kept;
}

/// Note that lines `lo..=hi` reached the agent. Disjoint ranges are kept; adjacent/overlapping
/// ranges of the same content merge without losing earlier reads at different clip widths.
fn note_served(path: &Path, version: Version, lo: usize, hi: usize, max_line_chars: usize) {
    if hi < lo {
        return;
    }
    let mut map = served().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= SERVED_MAX && !map.contains_key(path) {
        map.retain(|_, s| s.at.elapsed() < SERVED_IDLE);
        if map.len() >= SERVED_MAX {
            map.clear();
        }
    }
    let now = std::time::Instant::now();
    if let Some(s) = map.get_mut(path) {
        if s.version.len == version.len
            && s.version.hash == version.hash
            && s.at.elapsed() < SERVED_IDLE
        {
            insert_merged_range(&mut s.ranges, lo, hi, max_line_chars);
            s.at = now;
            return;
        }
    }
    map.insert(
        path.to_path_buf(),
        Served { version, ranges: vec![(lo, hi, max_line_chars)], at: now },
    );
}

// --------------------------------------------------------------------- read

/// Lines read around a lone line number.
const AROUND: usize = 20;

/// `file:10-40`, `file#L10-L40` or `file:10` as `(file, first, last)`. Only for a path that did not open
/// as written, so a file or stream with such a name always wins.
fn line_span(raw: &str) -> Option<(&str, usize, usize)> {
    let raw = super::path::unquoted(raw);
    // `#L` may be part of a folder name (`C#Lib/x:3`), so a tail that is no range falls to `:`.
    raw.rsplit_once("#L")
        .and_then(|(file, span)| span_of(file, span, true))
        .or_else(|| raw.rsplit_once(':').and_then(|(file, span)| span_of(file, span, false)))
}

fn span_of<'a>(file: &'a str, span: &str, hash: bool) -> Option<(&'a str, usize, usize)> {
    // `parse` alone takes `+10`; the bounds are those of `offset`.
    let line = |s: &str| {
        let n = s.parse().ok().filter(|_| s.bytes().all(|b| b.is_ascii_digit()))?;
        (1..=usize::MAX / 2).contains(&n).then_some(n)
    };
    // `C:10` is drive-relative.
    if file.is_empty() || (file.len() == 1 && file.as_bytes()[0].is_ascii_alphabetic()) {
        return None;
    }
    let (first, last) = match span.split_once('-') {
        Some((a, b)) => {
            let b = if hash { b.strip_prefix('L').unwrap_or(b) } else { b };
            (line(a)?, line(b)?)
        }
        None => {
            let n = line(span)?;
            (n.saturating_sub(AROUND).max(1), n.saturating_add(AROUND))
        }
    };
    (first <= last).then_some((file, first, last))
}

pub(super) fn read(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let mut raw = req_path(args)?;
    let tail = tail_arg(args);
    let mut offset = if tail.is_some() {
        1
    } else {
        usize_arg(args, "offset", 1, 1, usize::MAX / 2)
            .map_err(|_| FsError::arg("`offset` must be a whole number: 1 or more, or -N for the last N lines"))?
    };
    let mut limit = usize_arg(args, "limit", DEFAULT_READ_LINES, 1, MAX_READ_LINES)?;
    let max_line_chars = usize_arg(
        args,
        "max_line_chars",
        DEFAULT_READ_LINE_CHARS,
        80,
        MAX_READ_LINE_CHARS,
    )?;
    // Any error, not only "not found": a volume without streams calls `a:1` an invalid name.
    let path = match root.resolve_read(raw) {
        Ok(path) => path,
        Err(e) => {
            let Some((file, first, last)) = line_span(raw) else {
                return Err(e.fb("read"));
            };
            if ["offset", "limit", "symbol"].iter().any(|k| filled(args, k)) {
                return Err(FsError::arg(format!(
                    "\"{raw}\" already names the lines: drop `offset`, `limit` and `symbol`, or the range"
                ))
                .fb("read"));
            }
            (raw, offset, limit) = (file, first, (last - first).saturating_add(1).min(MAX_READ_LINES));
            root.resolve_read(raw).map_err(|e| e.fb("read"))?
        }
    };
    let md = fs::metadata(&path).ok();
    if md.as_ref().is_some_and(|m| m.is_file() && m.len() > MAX_READ_BYTES) {
        if let Some(n) = tail {
            return Err(FsError::arg(format!(
                "a negative `offset` (the last lines) works up to {} MiB and \"{raw}\" is larger: use a 1-based `offset`, or `tail -n {n}` with the run tool",
                MAX_READ_BYTES >> 20
            )));
        }
        if filled(args, "symbol") {
            return Err(FsError::arg(format!(
                "`symbol` works up to {} MiB and \"{raw}\" is larger: `grep` for its first line, then read from that `offset`",
                MAX_READ_BYTES >> 20
            )));
        }
        return read_large(root, &path, raw, offset, limit, max_line_chars);
    }
    if md.as_ref().is_some_and(|m| m.is_dir()) {
        // A directory is a listing: the same answer `list` gives, in one call instead of an error and a retry.
        return list(root, &json!({ "path": raw }));
    }
    let (bytes, version) = read_file(&path, "read")?;
    if super::image::is_image_bytes(&bytes)
        && args.get("offset").is_none_or(Value::is_null)
        && args.get("limit").is_none_or(Value::is_null)
        && opt_str(args, "symbol").is_none()
    {
        return super::image::view_single_loaded(root, &path, raw, &bytes, version, args);
    }
    if is_binary(&bytes) {
        return Err(FsError::new(
            "FS_BINARY",
            format!("cannot read \"{raw}\" as text: binary data"),
        )
        .fb("read"));
    }
    let text = decode_text(&bytes);
    let display = root.display(&path);
    // Memory of what this server already sent: an unchanged file and a window the agent holds get a stub.
    let total = count_lines(text.as_bytes());
    if let Some(n) = tail {
        offset = total.saturating_sub(n) + 1;
    }
    if let Some(sym_query) = opt_str(args, "symbol").map(str::trim).filter(|s| !s.is_empty()) {
        return read_symbol(
            root.room,
            &path,
            raw,
            &display,
            &text,
            version,
            bytes.len(),
            total,
            sym_query,
            args,
            limit,
            max_line_chars,
        );
    }
    let want_hi = offset.saturating_add(limit - 1).min(total);
    if text_stubs_on() && !bool_arg(args, "fresh", false) && total > 0 && offset <= total
        && already_served(&path, version, offset, want_hi, max_line_chars)
    {
        remember(&path, version);
        return Ok(Reply {
            text: format!(
                "[qx] unchanged since your last read (lines {offset}-{want_hi} of {total}): the text you already have is still current; fresh=true sends it again"
            ),
            structured: json!({
                "op": "read",
                "path": display,
                "lines": 0,
                "total_lines": total,
                "end_line": want_hi,
                "truncated": false,
                "unchanged": true,
                "start_line": offset,
                "bytes": bytes.len(),
            }),
            ..Reply::default()
        });
    }
    let out = render_read(
        &display,
        &text,
        offset,
        limit,
        max_line_chars,
        root.room,
    );
    remember(&path, version);
    if out.lines > 0 {
        note_served(&path, version, offset, out.end_line, max_line_chars);
    }
    Ok(Reply {
        text: out.text,
        structured: json!({
            "op": "read",
            "path": display,
            "lines": out.lines,
            "total_lines": out.total,
            "end_line": out.end_line,
            "truncated": out.truncated,
            "bytes": bytes.len(),
        }),
        ..Reply::default()
    })
}

/// Ends a symbol read that stopped after line `last`: `left` are the definitions it did not send whole.
fn cut_note(last: usize, left: &[(usize, usize)]) -> String {
    const NAMED: usize = 20;
    let mut lines: Vec<String> = left.iter().take(NAMED).map(|(lo, hi)| format!("{lo}-{hi}")).collect();
    if left.len() > NAMED {
        lines.push(format!("and {} more", left.len() - NAMED));
    }
    format!("\n[cut at line {last}; not shown in full: lines {}]", lines.join(", "))
}

#[allow(clippy::too_many_arguments)]
fn read_symbol(
    room: usize,
    path: &Path,
    raw: &str,
    display: &str,
    text: &str,
    version: Version,
    raw_bytes: usize,
    total: usize,
    sym_query: &str,
    args: &Value,
    limit: usize,
    max_line_chars: usize,
) -> Result<Reply, FsError> {
    let Some(lang) = lang_for(path) else {
        return Err(FsError::new(
            "FS_NOT_FOUND",
            format!("no outline grammar for \"{raw}\" to resolve symbol \"{sym_query}\""),
        )
        .fb("read"));
    };
    let (matches, hints) = resolve_symbol_spans(lang, text, sym_query);
    if matches.is_empty() {
        let hint = if hints.is_empty() {
            String::new()
        } else {
            format!(" (available: {})", hints.join(", "))
        };
        return Err(FsError::new(
            "FS_NOT_FOUND",
            format!("symbol \"{sym_query}\" not found in \"{display}\"{hint}"),
        )
        .fb("read"));
    }
    let context = usize_arg(args, "context", 0, 0, 50)?;
    let spans: Vec<_> = matches.iter().map(|s| (s.start.saturating_sub(context).max(1), (s.end + context).min(total))).collect();
    if matches.len() == 1 {
        let sym = &matches[0];
        let (lo, hi) = spans[0];
        let span_limit = (hi.saturating_sub(lo) + 1).min(limit);
        let want_hi = lo.saturating_add(span_limit.saturating_sub(1)).min(total);
        if text_stubs_on()
            && !bool_arg(args, "fresh", false)
            && total > 0
            && lo <= total
            && already_served(path, version, lo, want_hi, max_line_chars)
        {
            remember(path, version);
            return Ok(Reply {
                text: format!(
                    "[qx] unchanged since your last read (symbol {sym_query}, lines {lo}-{want_hi} of {total}): the text you already have is still current; fresh=true sends it again"
                ),
                structured: json!({
                    "op": "read",
                    "path": display,
                    "symbol": sym_query,
                    "matched": 1,
                    "lines": 0,
                    "total_lines": total,
                    "start_line": lo,
                    "end_line": want_hi,
                    "truncated": false,
                    "unchanged": true,
                    "bytes": raw_bytes,
                }),
                ..Reply::default()
            });
        }
        let out = render_read(display, text, lo, span_limit, max_line_chars, room);
        remember(path, version);
        if out.lines > 0 {
            note_served(path, version, lo, out.end_line, max_line_chars);
        }
        let mut body = format!(
            "[symbol: {} (lines {lo}-{} of {total})]\n{}",
            sym.signature, out.end_line, out.text
        );
        if out.end_line < hi {
            body.push_str(&cut_note(out.end_line, &spans));
        }
        return Ok(Reply {
            text: body,
            structured: json!({
                "op": "read",
                "path": display,
                "symbol": sym_query,
                "matched": 1,
                "name": sym.name,
                "kind": sym.kind,
                "signature": sym.signature,
                "start_line": lo,
                "end_line": out.end_line,
                "lines": out.lines,
                "total_lines": out.total,
                "truncated": out.truncated,
                "bytes": raw_bytes,
            }),
            ..Reply::default()
        });
    }

    let lines: Vec<&str> = text.split('\n').take(total).collect();
    let mut rem_lines = limit;
    let mut body = String::new();
    let mut shown_lines = 0usize;
    let mut first_lo = 0usize;
    let mut last_hi = 0usize;
    // The first definition not sent whole.
    let mut cut = None;
    let mut spans_json = Vec::new();
    for (idx, sym) in matches.iter().enumerate() {
        if cut.is_some() || rem_lines == 0 {
            cut.get_or_insert(idx);
            break;
        }
        let (lo, hi) = spans[idx];
        if first_lo == 0 {
            first_lo = lo;
        }
        if idx > 0 {
            body.push('\n');
        }
        body.push_str(&format!("== {lo}-{hi}: {} ==\n", sym.signature));
        let mut sym_end = lo.saturating_sub(1);
        for n in lo..=hi {
            let before = body.len();
            let line = lines[n - 1];
            push_usize(&mut body, n);
            body.push_str(after_number());
            push_clipped(&mut body, line.strip_suffix('\r').unwrap_or(line), max_line_chars);
            body.push('\n');
            if rem_lines == 0 || body.len() > room {
                body.truncate(before);
                cut = Some(idx);
                break;
            }
            shown_lines += 1;
            rem_lines -= 1;
            sym_end = n;
            last_hi = n;
        }
        spans_json.push(json!({
            "name": sym.name,
            "kind": sym.kind,
            "signature": sym.signature,
            "start": sym.start,
            "end": sym.end,
            "slice_start": lo,
            "slice_end": sym_end,
        }));
    }
    remember(path, version);
    body.truncate(body.trim_end().len());
    if let Some(idx) = cut {
        body.push_str(&cut_note(last_hi, &spans[idx..]));
    }
    Ok(Reply {
        text: body,
        structured: json!({
            "op": "read",
            "path": display,
            "symbol": sym_query,
            "matched": matches.len(),
            "start_line": first_lo,
            "end_line": last_hi,
            "lines": shown_lines,
            "total_lines": total,
            "truncated": cut.is_some(),
            "bytes": raw_bytes,
            "symbols": spans_json,
        }),
        ..Reply::default()
    })
}

/// A file too big to load: stream it to the requested window. Not observed, so it cannot be
/// written back whole; `edit` still works on files under its own size cap.
fn read_large(root: &Root, path: &Path, raw: &str, offset: usize, limit: usize, max_line_chars: usize) -> Result<Reply, FsError> {
    use std::io::{BufRead, BufReader};
    let f = fs::File::open(path).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut r = BufReader::with_capacity(1 << 20, f);
    let head = r.fill_buf().map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
    if head.iter().take(8192).any(|&b| b == 0) {
        return Err(FsError::new("FS_BINARY", format!("cannot read \"{raw}\" as text: binary data")).fb("read"));
    }
    let (mut buf, mut body) = (Vec::new(), String::new());
    let (mut n, mut shown, mut more) = (0usize, 0usize, false);
    let mut end_line = offset.saturating_sub(1);
    loop {
        buf.clear();
        let got = r.read_until(b'\n', &mut buf).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
        if got == 0 {
            break;
        }
        n += 1;
        if n < offset {
            continue;
        }
        if shown >= limit {
            more = true;
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        let mut one = String::new();
        push_usize(&mut one, n);
        one.push_str(after_number());
        push_clipped(&mut one, line, max_line_chars);
        if body.len() + one.len() + 1 > root.room {
            more = true;
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&one);
        shown += 1;
        end_line = n;
    }
    let display = root.display(path);
    let text = if lean() {
        lean_read(&body, offset, end_line, (!more).then_some(n), more)
    } else {
        let footer = if more {
            format!("(Showing lines {offset}-{end_line} of a {size}-byte file. Use offset={} to continue.)", end_line + 1)
        } else {
            format!("(End of file - total {n} lines)")
        };
        format!("<path>{display}</path>\n<type>file</type>\n<content>\n{body}\n\n{footer}\n</content>")
    };
    Ok(Reply {
        text,
        structured: json!({ "op": "read", "path": display, "lines": shown, "end_line": end_line, "truncated": more, "bytes": size }),
        ..Reply::default()
    })
}

/// Claude Code and Codex get a read without the tag frame (the call already names the path, and a
/// batch header repeats it): the numbered lines, plus one bracketed line only when the window is
/// not the whole file from line 1. Other clients keep the OpenCode-shaped frame.
pub(super) fn lean() -> bool {
    crate::client::current().spec().lean_reads
}

/// Between a line's number and its text: a tab, as Claude Code's own `Read` writes it, which costs about 6.5% fewer
/// tokens over a source file than `: `.
pub(super) fn after_number() -> &'static str {
    if lean() { "\t" } else { ": " }
}

fn lean_read(body: &str, offset: usize, end: usize, total: Option<usize>, more: bool) -> String {
    let note = if more {
        let of = total.map(|t| format!(" of {t}")).unwrap_or_default();
        format!("[lines {offset}-{end}{of}; offset={} for more]", end + 1)
    } else if total == Some(0) {
        "(empty file)".to_string()
    } else if offset > 1 {
        format!("[end, {} lines]", total.unwrap_or(end))
    } else {
        return body.to_string();
    };
    if body.is_empty() {
        note
    } else {
        format!("{body}\n{note}")
    }
}

struct ReadWindow {
    text: String,
    lines: usize,
    total: usize,
    end_line: usize,
    truncated: bool,
}

fn render_read(
    display: &str,
    text: &str,
    offset: usize,
    limit: usize,
    max_line_chars: usize,
    max_bytes: usize,
) -> ReadWindow {
    let total = count_lines(text.as_bytes());
    if offset > total && !(total == 0 && offset == 1) {
        let note = format!("(offset {offset} is past the end: the file has {total} lines)");
        return ReadWindow {
            text: if lean() { note } else { format!("<path>{display}</path>\n<type>file</type>\n<content>\n{note}\n</content>") },
            lines: 0,
            total,
            end_line: total,
            truncated: false,
        };
    }

    let mut body = String::with_capacity(max_bytes.min(text.len() + 128));
    let mut linebuf = String::with_capacity(256);
    let mut shown = 0usize;
    let mut end_line = offset.saturating_sub(1);
    let mut cut_by_bytes = false;

    for (idx, line) in text.split('\n').enumerate() {
        let n = idx + 1;
        if n > total {
            break;
        }
        if n < offset {
            continue;
        }
        if shown >= limit {
            break;
        }
        linebuf.clear();
        push_usize(&mut linebuf, n);
        linebuf.push_str(after_number());
        push_clipped(
            &mut linebuf,
            line.strip_suffix('\r').unwrap_or(line),
            max_line_chars,
        );
        let add = linebuf.len() + usize::from(!body.is_empty());
        if body.len() + add > max_bytes {
            cut_by_bytes = true;
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&linebuf);
        shown += 1;
        end_line = n;
    }

    let text = if lean() {
        lean_read(&body, offset, end_line, Some(total), cut_by_bytes || end_line < total)
    } else {
        let footer = if cut_by_bytes {
            format!(
                "(Output capped. Showing lines {offset}-{end_line}. Use offset={} to continue.)",
                end_line + 1
            )
        } else if end_line < total {
            format!(
                "(Showing lines {offset}-{end_line} of {total}. Use offset={} to continue.)",
                end_line + 1
            )
        } else {
            format!("(End of file - total {total} lines)")
        };
        let body = if body.is_empty() {
            footer
        } else {
            format!("{body}\n\n{footer}")
        };
        format!("<path>{display}</path>\n<type>file</type>\n<content>\n{body}\n</content>")
    };
    ReadWindow {
        text,
        lines: shown,
        total,
        end_line,
        truncated: cut_by_bytes || end_line < total,
    }
}

/// Lines in `text`: a last one without its `\n` counts too.
pub(super) fn count_lines(text: &[u8]) -> usize {
    text.iter().filter(|&&b| b == b'\n').count() + usize::from(text.last().is_some_and(|&b| b != b'\n'))
}

pub(super) fn decode_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if is_utf16(bytes) {
        return std::borrow::Cow::Owned(crate::exec::decode(bytes));
    }
    let s = String::from_utf8_lossy(bytes);
    // A UTF-8 BOM is not part of the first line; write keeps it (see `carry_over_encoding`).
    if let Some(rest) = s.strip_prefix('\u{feff}') {
        return std::borrow::Cow::Owned(rest.replace('\0', ""));
    }
    if s.contains('\0') {
        std::borrow::Cow::Owned(s.replace('\0', ""))
    } else {
        s
    }
}

pub(super) fn push_usize(out: &mut String, mut n: usize) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.push_str(std::str::from_utf8(&buf[i..]).unwrap_or("0"));
}

pub(super) fn push_clipped(out: &mut String, line: &str, max: usize) {
    let end = line.char_indices().nth(max).map_or(line.len(), |(idx, _)| idx);
    out.push_str(&line[..end]);
    if end < line.len() {
        out.push_str("... (line truncated to ");
        push_usize(out, max);
        out.push_str(" chars)");
    }
}

/// A grep hit shown within `max` characters: a long line is cut around the first match, not at its head,
/// so the text that matched is in what the model sees. Returns `(text, clipped)`.
pub(super) fn clip_match(line: &str, max: usize, matcher: &Matcher) -> (String, bool) {
    let mut out = String::with_capacity(line.len().min(max + 64));
    let before = matcher.find(line).map_or(0, |m| line[..m.start()].chars().count());
    let start = before.saturating_sub(max / 2);
    if start == 0 {
        let len_before = out.len();
        push_clipped(&mut out, line, max);
        let clipped = out.len() != len_before + line.len();
        return (out, clipped);
    }
    let from = line.char_indices().nth(start).map_or(line.len(), |(i, _)| i);
    out.push_str("...");
    push_clipped(&mut out, &line[from..], max);
    (out, true)
}

// --------------------------------------------------------------------- list

pub(super) fn list(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let path = root.resolve_read(raw).map_err(|e| e.fb("list"))?;
    let md = fs::metadata(&path)
        .map_err(|e| FsError::io(format!("cannot stat \"{raw}\""), e).fb("list"))?;
    let mut rows: Vec<(u8, String, u64, String)> = Vec::new();
    if md.is_dir() {
        let entries = fs::read_dir(&path)
            .map_err(|e| FsError::io(format!("cannot list \"{raw}\""), e).fb("list"))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let (kind, size, extra) = if ft.is_symlink() {
                let target = fs::read_link(entry.path())
                    .map(|p| format!(" -> {}", p.display()))
                    .unwrap_or_default();
                (2u8, 0u64, target)
            } else if ft.is_dir() {
                (0, 0, String::new())
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                (1, size, String::new())
            };
            rows.push((kind, name, size, extra));
        }
    } else {
        rows.push((
            1,
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| raw.to_string()),
            md.len(),
            String::new(),
        ));
    }
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });

    let shown = rows.len().min(MAX_LIST_ENTRIES);
    let mut out = String::new();
    if rows.is_empty() {
        out.push_str("(empty)\n");
    }
    for (kind, name, size, extra) in rows.iter().take(shown) {
        match kind {
            0 => out.push_str(&format!("d {name}/\n")),
            2 => out.push_str(&format!("l {name}{extra}\n")),
            _ => out.push_str(&format!("f {size} {name}\n")),
        }
    }
    if rows.len() > shown {
        out.push_str(&format!(
            "[qx] showing {shown} of {} entries; list a subfolder or `glob` a pattern for the rest.\n",
            rows.len(),
        ));
    }
    Ok(Reply {
        text: out,
        structured: json!({
            "op": "list",
            "path": root.display(&path),
            "count": rows.len(),
            "shown": shown,
            "truncated": rows.len() > shown,
        }),
        ..Reply::default()
    })
}

pub(super) fn stat(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = req_path(args)?;
    let path = root.resolve_read(raw).map_err(|e| e.fb("stat"))?;
    let md = fs::metadata(&path)
        .map_err(|e| FsError::io(format!("cannot stat \"{raw}\""), e).fb("stat"))?;
    let kind = if md.is_dir() {
        "dir"
    } else if md.is_file() {
        "file"
    } else {
        "other"
    };
    let modified = md
        .modified()
        .map(crate::builtin::format_time)
        .unwrap_or_else(|_| "unknown".to_string());
    let text = format!(
        "path: {}\ntype: {kind}\nsize: {}\nmodified: {modified}\nreadonly: {}",
        root.display(&path),
        md.len(),
        md.permissions().readonly()
    );
    Ok(Reply {
        text,
        structured: json!({
            "op": "stat",
            "path": root.display(&path),
            "kind": kind,
            "size": md.len(),
            "readonly": md.permissions().readonly(),
        }),
        ..Reply::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeat_read_of_an_unchanged_file_is_a_stub_until_the_file_changes() {
        let dir = tmp("read-memory");
        let f = dir.join("a.txt");
        fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
        let first = invoke(&dir, "read", json!({"path": "a.txt"}));
        assert!(first.text.contains("four"), "{}", first.text);
        // Same window again: one line, no content.
        let again = invoke(&dir, "read", json!({"path": "a.txt"}));
        assert!(again.text.starts_with("[qx] unchanged since your last read"), "{}", again.text);
        assert!(!again.text.contains("four"));
        assert_eq!(again.structured["unchanged"], json!(true));
        // A window inside what was sent is covered too.
        let inner = invoke(&dir, "read", json!({"path": "a.txt", "offset": 2, "limit": 2}));
        assert!(inner.text.starts_with("[qx] unchanged"), "{}", inner.text);
        // fresh=true always sends the text.
        let fresh = invoke(&dir, "read", json!({"path": "a.txt", "fresh": true}));
        assert!(fresh.text.contains("four"), "{}", fresh.text);
        // A change of content (same size) is sent in full again.
        fs::write(&f, "one\ntwo\nthree\nFOUR\n").unwrap();
        let changed = invoke(&dir, "read", json!({"path": "a.txt"}));
        assert!(changed.text.contains("FOUR"), "{}", changed.text);
    }

    #[test]
    fn a_negative_offset_reads_the_last_lines() {
        let dir = tmp("read-tail");
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        for off in [json!(-2), json!("-2"), json!(-2.0)] {
            let r = invoke(&dir, "read", json!({"path": "a.txt", "offset": off, "fresh": true}));
            assert!(!r.is_error && r.text.contains("3: three") && r.text.contains("4: four") && !r.text.contains("two"), "{off}: {}", r.text);
        }
        // More than there is: the whole file. With `limit`: the first of those last lines.
        let r = invoke(&dir, "read", json!({"path": "a.txt", "offset": -99, "fresh": true}));
        assert!(r.text.contains("1: one") && r.text.contains("4: four"), "{}", r.text);
        let r = invoke(&dir, "read", json!({"path": "a.txt", "offset": -3, "limit": 1, "fresh": true}));
        assert!(r.text.contains("2: two") && !r.text.contains("three"), "{}", r.text);
        let r = invoke(&dir, "read", json!({"path": "a.txt", "offset": "last"}));
        assert!(r.is_error && r.structured["code"] == "FS_BAD_ARG" && r.text.contains("`offset` must be a whole number: 1 or more, or -N"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reply_that_was_cut_is_never_called_unchanged() {
        let dir = tmp("cut-no-stub");
        let body: String = (0..200).map(|i| format!("needle {i:03} {}\n", "x".repeat(1_500))).collect();
        fs::write(dir.join("a.txt"), body).unwrap();
        for _ in 0..2 {
            let r = invoke(&dir, "grep", json!({"pattern": "needle"}));
            assert!(r.text.contains("[qx] reply cut at"), "{}", &r.text[..200.min(r.text.len())]);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_client_whose_chats_share_one_server_gets_no_stub() {
        use crate::client::Client;
        let dir = tmp("shared-no-stub");
        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        for c in [Client::Grok, Client::Cursor, Client::ClaudeCode] {
            for _ in 0..2 {
                let r = crate::client::scoped(c, || invoke(&dir, "read", json!({"path": "a.txt"})));
                assert!(r.text.contains("two"), "{c:?}: {}", r.text);
            }
        }
        let again = crate::client::scoped(Client::Generic, || invoke(&dir, "read", json!({"path": "a.txt"})));
        assert!(again.text.contains("the text you already have is still current; fresh=true sends it again"), "{}", again.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_memory_never_stubs_lines_that_were_not_sent() {
        let dir = tmp("read-memory-range");
        let body: String = (1..=10).map(|i| format!("line{i}\n")).collect();
        fs::write(dir.join("b.txt"), body).unwrap();
        let head = invoke(&dir, "read", json!({"path": "b.txt", "limit": 3}));
        assert!(head.text.contains("line3") && !head.text.contains("line4"), "{}", head.text);
        // The rest of the file was never sent: it must come through, and then everything is covered.
        let rest = invoke(&dir, "read", json!({"path": "b.txt", "offset": 4}));
        assert!(rest.text.contains("line10"), "{}", rest.text);
        let all = invoke(&dir, "read", json!({"path": "b.txt"}));
        assert!(all.text.starts_with("[qx] unchanged"), "{}", all.text);
    }

    #[test]
    fn read_numbers_lines_and_observes_the_file() {
        // Checked in the framed shape: pin a client that gets the frame (the process-wide client is
        // changed by other tests while this one runs).
        crate::client::scoped(crate::client::Client::Generic, read_numbers_lines_body);
    }
    fn read_numbers_lines_body() {
        let dir = tmp("read");
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let r = invoke(&dir, "read", json!({"path":"a.txt"}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("1: one"));
        assert!(r.text.contains("3: three"));
        assert!(r.text.contains("End of file - total 3 lines"));
        assert_eq!(r.structured["total_lines"], 3);

        let r = invoke(&dir, "write", json!({"path":"a.txt","content":"changed\n"}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("Updated file (+1 -3 lines)"), "{}", r.text);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "changed\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_and_codex_read_replies_drop_the_frame_but_keep_every_signal() {
        use crate::client::{scoped, Client};
        let dir = tmp("lean-read");
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(dir.join("empty.txt"), "").unwrap();
        for c in [Client::ClaudeCode, Client::Codex] {
            // `fresh`: this test checks the framing of a reply, not the read memory.
            let t = |mut args: Value| {
                args["fresh"] = json!(true);
                scoped(c, || invoke(&dir, "read", args)).text
            };
            // Whole file from line 1: the lines and nothing else.
            assert_eq!(t(json!({"path": "a.txt"})), "1\tone\n2\ttwo\n3\tthree");
            // A window says where it is and how to go on; the end of a later window says it is the end.
            assert_eq!(t(json!({"path": "a.txt", "limit": 1})), "1\tone\n[lines 1-1 of 3; offset=2 for more]");
            assert_eq!(t(json!({"path": "a.txt", "offset": 2})), "2\ttwo\n3\tthree\n[end, 3 lines]");
            assert_eq!(t(json!({"path": "a.txt", "offset": 9})), "(offset 9 is past the end: the file has 3 lines)");
            assert_eq!(t(json!({"path": "empty.txt"})), "(empty file)");
            assert_eq!(
                scoped(c, || invoke(&dir, "write", json!({"path": "w.txt", "content": "x\n"}))).text,
                "Created file (+1 -0 lines)"
            );
            fs::remove_file(dir.join("w.txt")).unwrap();
            // A name that stands for several symbols, and the source in a context bundle.
            fs::write(dir.join("two.rs"), "impl A {\n    fn new() {}\n}\nimpl B {\n    fn new() {}\n}\n").unwrap();
            let two = t(json!({"path": "two.rs", "symbol": "new"}));
            assert!(two.contains("2\t    fn new() {}") && two.contains("5\t    fn new() {}"), "{two}");
            let bundle = scoped(c, || invoke(&dir, "context", json!({"path": "two.rs"}))).text;
            assert!(bundle.contains("2\t    fn new() {}"), "{bundle}");
            fs::remove_file(dir.join("two.rs")).unwrap();
            // A batch keeps one header per item and no tags inside it.
            let b = scoped(c, || invoke(&dir, "read", json!({"paths": ["a.txt", "empty.txt"], "fresh": true}))).text;
            assert_eq!(b, "== 1/2 read a.txt ==\n1\tone\n2\ttwo\n3\tthree\n\n== 2/2 read empty.txt ==\n(empty file)");
        }
        // Everyone else keeps the tag frame.
        let r = scoped(Client::OpenCode, || invoke(&dir, "read", json!({"path": "a.txt", "fresh": true})));
        assert!(r.text.starts_with("<path>a.txt</path>\n<type>file</type>\n<content>\n1: one"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_range_in_the_path_reads_those_lines() {
        let dir = tmp("range");
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        fs::write(dir.join("long.txt"), (1..=100).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
        crate::client::scoped(crate::client::Client::ClaudeCode, || {
            let cwd = dir.to_string_lossy().to_string();
            let want = "2\ttwo\n3\tthree\n[lines 2-3 of 5; offset=4 for more]";
            let absolute = format!("{}:2-3", dir.join("a.txt").display());
            for path in ["a.txt:2-3", "a.txt#L2-L3", "a.txt#L2-3", absolute.as_str()] {
                assert_eq!(invoke(&dir, "read", json!({"path": path})).text, want, "{path}");
                assert_eq!(call(&json!({"cwd": cwd, "path": path})).text, want, "no op: {path}");
            }
            // An empty `symbol` is an option left out.
            assert_eq!(invoke(&dir, "read", json!({"path": "a.txt:2-3", "symbol": ""})).text, want);
            let b = call(&json!({"cwd": cwd, "paths": ["a.txt:2-3", "a.txt#L5"]}));
            assert!(b.text.contains(want) && b.text.contains("5\tfive"), "{}", b.text);
            let b = call(&json!({"cwd": cwd, "ops": [{"path": "a.txt:2-3"}]}));
            assert!(b.text.contains(want), "{}", b.text);
            // One line number reads around it.
            for (path, first, last) in [("long.txt:50", 30, 70), ("long.txt#L50", 30, 70), ("long.txt:3", 1, 23)] {
                let r = invoke(&dir, "read", json!({"path": path}));
                assert!(r.text.starts_with(&format!("{first}\tline {first}\n")), "{path}: {}", r.text);
                assert_eq!((&r.structured["end_line"], &r.structured["lines"]), (&json!(last), &json!(last - first + 1)), "{path}");
            }
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_range_survives_a_hash_in_a_folder_quotes_and_a_trailing_space() {
        let dir = tmp("range-spelled");
        fs::create_dir_all(dir.join("C#Lib")).unwrap();
        fs::write(dir.join("C#Lib/x.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        crate::client::scoped(crate::client::Client::ClaudeCode, || for path in ["C#Lib/x.txt:3-4", "C#Lib/x.txt:3-4 ", "\"C#Lib/x.txt:3-4\"", "'C#Lib/x.txt:3-4'", "\"C#Lib/x.txt\":3-4", "C#Lib/x.txt#L3-L4 "] {
            let r = invoke(&dir, "read", json!({"path": path}));
            assert!(!r.is_error && r.text.starts_with("3\tthree\n4\tfour"), "{path}: {}", r.text);
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_that_exists_as_written_is_never_taken_for_a_range() {
        let dir = tmp("range-literal");
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(dir.join("a.txt#L2"), "hash file\nsecond\n").unwrap();
        let r = invoke(&dir, "read", json!({"path": "a.txt#L2"}));
        assert!(r.text.contains("hash file") && r.text.contains("second"), "{}", r.text);
        // A stream of `a.txt`, not a line range.
        fs::write(dir.join("a.txt:2"), "stream\n").unwrap();
        let r = invoke(&dir, "read", json!({"path": "a.txt:2"}));
        assert!(r.text.contains("stream") && !r.text.contains("two"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_is_not_a_range_stays_an_error_and_a_range_takes_no_window() {
        let dir = tmp("range-errors");
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(dir.join("read.txt"), "x\n").unwrap();
        for path in ["C:10", "a.txt:0", "a.txt:9-3", "a.txt:+2", "a.txt:123456789012345678901234567890", "a.txt:18446744073709551610-18446744073709551615", ":2"] {
            let r = invoke(&dir, "read", json!({"path": path}));
            assert!(r.is_error, "{path}: {}", r.text);
        }
        let r = invoke(&dir, "read", json!({"path": "raed.txt:2"}));
        assert!(r.is_error && r.text.contains("did you mean: read.txt"), "{}", r.text);
        for extra in [json!({"offset": 1}), json!({"limit": 1}), json!({"symbol": "one"})] {
            let mut args = extra.clone();
            args["path"] = json!("a.txt:2");
            let r = invoke(&dir, "read", args);
            assert_eq!(r.structured["code"], "FS_BAD_ARG", "{extra}: {}", r.text);
            assert!(r.text.contains("\"a.txt:2\" already names the lines: drop `offset`, `limit` and `symbol`, or the range"), "{}", r.text);
        }
        let b = invoke(&dir, "read", json!({"paths": ["a.txt:2", "read.txt"], "limit": 1}));
        assert!(!b.is_error && b.structured["failed"] == 1 && b.text.contains("1: x"), "{}", b.text);
        let r = invoke(&dir, "write", json!({"path": "a.txt:2", "content": "no"}));
        assert!(r.is_error, "{}", r.text);
        assert!(fs::metadata(dir.join("a.txt:2")).is_err());
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "one\ntwo\nthree\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_and_stat_work() {
        let dir = tmp("list");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "abc").unwrap();
        let r = invoke(&dir, "list", json!({}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("d src/"));
        let r = invoke(&dir, "stat", json!({"path":"src/a.rs"}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("type: file"));
        assert!(r.text.contains("size: 3"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_memory_keeps_disjoint_ranges_and_merges_adjacent_ones() {
        let dir = tmp("read-multirange");
        let body: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.join("m.txt"), &body).unwrap();

        let r1 = invoke(&dir, "read", json!({"path": "m.txt", "offset": 1, "limit": 5}));
        assert!(!r1.is_error && r1.structured["unchanged"] != true);
        // Jump to a disjoint window (20..25); earlier 1..5 must remain remembered.
        let r2 = invoke(&dir, "read", json!({"path": "m.txt", "offset": 20, "limit": 5}));
        assert!(!r2.is_error && r2.structured["unchanged"] != true);
        let r3 = invoke(&dir, "read", json!({"path": "m.txt", "offset": 1, "limit": 5}));
        assert_eq!(r3.structured["unchanged"], true, "disjoint window must not evict earlier window");
        // Adjacent read 6..10 merges with 1..5 so 1..10 is now cached as one range.
        let r4 = invoke(&dir, "read", json!({"path": "m.txt", "offset": 6, "limit": 5}));
        assert!(!r4.is_error && r4.structured["unchanged"] != true);
        let r5 = invoke(&dir, "read", json!({"path": "m.txt", "offset": 1, "limit": 10}));
        assert_eq!(r5.structured["unchanged"], true, "adjacent windows should merge");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_memory_preserves_per_range_width_and_newest_range_on_eviction() {
        let dir = tmp("read-width-evict");
        let body: String = (1..=120).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.join("w.txt"), &body).unwrap();

        // Read 1..5 at wide clip, then 10..15 at narrow clip: 1..5 must stay remembered at wide clip,
        // while 10..15 only stubs at narrow clip and NOT at wide clip.
        let r1 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 1, "limit": 5, "max_line_chars": 400}));
        assert!(r1.structured["unchanged"] != true);
        let r2 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 10, "limit": 6, "max_line_chars": 120}));
        assert!(r2.structured["unchanged"] != true);
        let r3 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 1, "limit": 5, "max_line_chars": 400}));
        assert_eq!(r3.structured["unchanged"], true, "narrower read on another window must not wipe wider read");
        let r4 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 10, "limit": 6, "max_line_chars": 120}));
        assert_eq!(r4.structured["unchanged"], true, "narrower window must still stub at narrow width");
        let r5 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 10, "limit": 6, "max_line_chars": 400}));
        assert!(r5.structured["unchanged"] != true, "narrower window must NOT stub when wider width is requested");

        // Adjacent mixed-width reads (1..5@400 and 6..9@800) cover 1..9@400, not 1..9@800.
        let _ = invoke(&dir, "read", json!({"path": "w.txt", "offset": 6, "limit": 4, "max_line_chars": 800}));
        let r6 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 1, "limit": 9, "max_line_chars": 400}));
        assert_eq!(r6.structured["unchanged"], true);
        let r7 = invoke(&dir, "read", json!({"path": "w.txt", "offset": 1, "limit": 9, "max_line_chars": 800}));
        assert!(r7.structured["unchanged"] != true);

        // Filling past SERVED_MAX_RANGES in descending line order must NOT evict the newly inserted low range.
        let mut ranges = Vec::new();
        for k in (1..=SERVED_MAX_RANGES + 3).rev() {
            let line = k * 3;
            insert_merged_range(&mut ranges, line, line, 400);
        }
        assert!(ranges.len() <= SERVED_MAX_RANGES);
        assert!(ranges_cover(&ranges, 3, 3, 400), "newest low-line range must survive eviction: {ranges:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_code_always_gets_the_text_it_asks_for() {
        let dir = tmp("no-stub-cc");
        fs::write(dir.join("s.txt"), "one line of text\n".repeat(40)).unwrap();
        crate::client::scoped(crate::client::Client::ClaudeCode, || {
            for (op, args) in [
                ("read", json!({"path": "s.txt"})),
                ("grep", json!({"path": "s.txt", "pattern": "text"})),
            ] {
                let (first, second) = (invoke(&dir, op, args.clone()), invoke(&dir, op, args));
                assert_eq!(first.text, second.text, "{op}");
                assert!(second.text.contains("one line of text"), "{op}");
            }
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_batch_read_says_where_it_stopped_and_sends_the_rest_when_asked() {
        let dir = tmp("batch-room");
        let line = |n: usize| format!("line {n} {}\n", "x".repeat(90));
        for f in ["a.txt", "b.txt"] {
            fs::write(dir.join(f), (1..=380).map(line).collect::<String>()).unwrap();
        }
        let r = call(&json!({"op": "read", "cwd": dir.to_string_lossy(), "paths": ["a.txt", "b.txt"]}));
        assert!(!r.text.contains("reply cut at"), "{}", &r.text[r.text.len() - 300..]);
        let last = (1..=380).rev().find(|n| r.text.matches(&line(*n)).count() == 2).unwrap();
        assert!(last < 380 && r.text.contains(&format!("offset={}", last + 1)), "{last}: {}", &r.text[r.text.len() - 300..]);
        let rest = invoke(&dir, "read", json!({"path": "b.txt", "offset": last + 1}));
        assert!(rest.text.contains(&line(last + 1)), "{}", rest.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_symbol_read_that_was_cut_names_what_it_left_out() {
        let dir = tmp("symbol-cut");
        let body = |n: usize| (0..n).map(|i| format!("    let line_{i} = {i}; // {}\n", "x".repeat(60))).collect::<String>();
        let dup = |j: usize| format!("mod m{j} {{\n}}\nfn dup() {{\n{}}}\n", body(330));
        fs::write(dir.join("dup.rs"), dup(0) + &dup(1) + "fn alone() {\n    1;\n    2;\n}\n").unwrap();
        fs::write(dir.join("filler.txt"), body(400)).unwrap();
        let read = |extra: Value| {
            let mut args = json!({"path": "dup.rs", "fresh": true});
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            invoke(&dir, "read", args)
        };
        let r = read(json!({"symbol": "dup", "limit": 20}));
        assert!(r.text.ends_with("\n[cut at line 22; not shown in full: lines 3-334, 337-668]"), "{}", r.text);
        let r = read(json!({"symbol": "dup", "limit": 332}));
        assert!(r.text.ends_with("\n[cut at line 334; not shown in full: lines 337-668]"), "{}", &r.text[r.text.len() - 200..]);
        let r = read(json!({"symbol": "alone", "limit": 2}));
        assert!(r.text.ends_with("\n[cut at line 670; not shown in full: lines 669-672]"), "{}", r.text);
        for whole in [json!({"symbol": "alone"}), json!({"symbol": "alone", "limit": 4}), json!({"symbol": "m", "limit": 4})] {
            let r = read(whole);
            assert!(!r.is_error && !r.text.contains("[cut at"), "{}", r.text);
        }
        // In a batch only the room that is left counts.
        let r = call(&json!({"cwd": dir, "ops": [{"op": "read", "path": "filler.txt"}, {"op": "read", "path": "dup.rs", "symbol": "dup"}]}));
        let tail = &r.text[r.text.len() - 200..];
        assert!(tail.contains("[cut at line ") && tail.ends_with(", 337-668]") && !r.text.contains("reply cut at"), "{tail}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_over_the_read_cap_keeps_to_the_room_of_a_batch_and_refuses_a_symbol() {
        let dir = tmp("read-large");
        fs::write(dir.join("filler.txt"), ("y".repeat(90) + "\n").repeat(330)).unwrap();
        // The zeros that make it big are never reached.
        fs::write(dir.join("large.rs"), "fn first() {\n}\n".to_string() + &format!("// {}\n", "x".repeat(90)).repeat(1000)).unwrap();
        OpenOptions::new().write(true).open(dir.join("large.rs")).unwrap().set_len(MAX_READ_BYTES + 1).unwrap();
        let r = call(&json!({"cwd": dir, "ops": [{"op": "read", "path": "filler.txt"}, {"op": "read", "path": "large.rs"}]}));
        let tail = &r.text[r.text.len() - 200..];
        assert!(tail.contains("offset=") && !r.text.contains("reply cut at"), "{tail}");
        let r = invoke(&dir, "read", json!({"path": "large.rs", "symbol": "first", "limit": 3}));
        assert!(r.is_error && r.structured["code"] == "FS_BAD_ARG" && r.text.contains("`symbol`"), "{}", r.text);
        let r = invoke(&dir, "read", json!({"path": "large.rs", "symbol": "", "limit": 3}));
        assert!(!r.is_error && r.text.contains("1: fn first() {"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn result_mem_stubs_unchanged_search_and_resends_on_change_or_fresh() {
        let dir = tmp("result-mem-grep");
        let body: String = (1..=20).map(|i| format!("pub fn fn_{i}() -> usize {{ {i} }}\n")).collect();
        fs::write(dir.join("lib.rs"), &body).unwrap();

        let r1 = invoke(&dir, "grep", json!({"pattern": "pub fn"}));
        assert!(!r1.is_error && r1.text.len() >= runmem::MIN_BYTES, "{}", r1.text);
        assert!(r1.structured["unchanged"] != true);

        let r2 = invoke(&dir, "grep", json!({"pattern": "pub fn"}));
        assert!(r2.text.starts_with("[qx] unchanged since your last grep"), "{}", r2.text);
        assert_eq!(r2.structured["unchanged"], true);
        assert_eq!(r2.structured["bytes"], r1.text.len());

        // `fresh: true` sends full output again.
        let r3 = invoke(&dir, "grep", json!({"pattern": "pub fn", "fresh": true}));
        assert!(r3.text.contains("fn_20") && r3.structured["unchanged"] != true, "{}", r3.text);

        // Any edit invalidates automatically because output hash changes.
        fs::write(dir.join("lib.rs"), format!("{body}pub fn fn_21() -> usize {{ 21 }}\n")).unwrap();
        let r4 = invoke(&dir, "grep", json!({"pattern": "pub fn"}));
        assert!(r4.text.contains("fn_21") && r4.structured["unchanged"] != true, "{}", r4.text);

        // Different option produces distinct key (not falsely stubbed).
        let r5 = invoke(&dir, "grep", json!({"pattern": "pub fn", "include": "*.rs"}));
        assert!(r5.text.contains("fn_21") && r5.structured["unchanged"] != true, "{}", r5.text);

        // Canonical key ignores `fresh` and key ordering, and quotes keys against separator injection.
        let k1 = result_mem_key("grep", &dir, &json!({"pattern": "a", "include": "*.rs"})).unwrap();
        let k2 = result_mem_key("grep", &dir, &json!({"include": "*.rs", "pattern": "a", "fresh": true})).unwrap();
        assert_eq!(k1, k2);
        let k3 = result_mem_key("grep", &dir, &json!({"a=true;b": 1})).unwrap();
        let k4 = result_mem_key("grep", &dir, &json!({"a": true, "b": 1})).unwrap();
        assert_ne!(k3, k4);
        assert!(r2.structured.get("matches").is_none() && r2.structured.get("text").is_none());

        let _ = fs::remove_dir_all(&dir);
    }

}
