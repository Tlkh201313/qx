//! Fast zero-dependency structural code outlines for `fs op=outline` and `qx outline`.
//!
//! Scans source files in a single linear pass to emit `start-end: signature` spans
//! across Rust, TypeScript/JavaScript, Python, Go, C/C++/C#/Java/Kotlin/Swift,
//! PowerShell, Markdown, TOML, YAML, and JSON without external parsers.

use super::*;
use std::fmt::Write as _;

const DEFAULT_OUTLINE_LIMIT: usize = 200;
const MAX_OUTLINE_LIMIT: usize = 1_000;
const DEFAULT_OUTLINE_FILES: usize = 32;
const MAX_OUTLINE_FILES: usize = 100;
const DEFAULT_SYMBOLS_LIMIT: usize = 50;
const MAX_SYMBOLS_LIMIT: usize = 500;
const DEFAULT_REFS_LIMIT: usize = 100;
const MAX_REFS_LIMIT: usize = 500;
const MAX_SIG_CHARS: usize = 140;

#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub start: usize,
    pub end: usize,
    pub depth: usize,
    pub kind: &'static str,
    pub name: String,
    pub signature: String,
}

pub(crate) struct FileOutline {
    pub path: String,
    pub lang: Option<&'static str>,
    pub lines: usize,
    pub raw_bytes: usize,
    pub total_symbols: usize,
    pub shown: Vec<Symbol>,
    pub truncated: bool,
}

pub(super) fn outline(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let filter = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let limit = usize_arg(args, "limit", DEFAULT_OUTLINE_LIMIT, 1, MAX_OUTLINE_LIMIT)?;
    let max_files = usize_arg(args, "max_results", DEFAULT_OUTLINE_FILES, 1, MAX_OUTLINE_FILES)?;
    let all = bool_arg(args, "all", false);
    let target = root.resolve_read(raw).map_err(|e| e.fb("read"))?;
    let md = fs::metadata(&target)
        .map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
    if md.is_dir() {
        return outline_dir(root, &target, filter, limit, max_files, all);
    }
    let fo = outline_single_file(root, &target, raw, filter, limit)?;
    crate::stats::note_raw(fo.raw_bytes);
    let text = render_file_outline(&fo);
    let structured = json!({
        "op": "outline",
        "path": fo.path,
        "lang": fo.lang.unwrap_or("unknown"),
        "lines": fo.lines,
        "count": fo.total_symbols,
        "shown": fo.shown.len(),
        "truncated": fo.truncated,
        "bytes": fo.raw_bytes,
        "symbols": symbols_json(&fo.shown),
    });
    Ok(Reply { text, structured, is_error: false })
}

fn outline_dir(
    root: &Root,
    dir: &Path,
    filter: Option<&str>,
    limit: usize,
    max_files: usize,
    all: bool,
) -> Result<Reply, FsError> {
    let (buckets, _skipped, _capped) = walk_live(dir, all, Vec::new, |acc, p, _| {
        if lang_for(p).is_some() {
            acc.push(p.to_path_buf());
        }
    });
    let mut files: Vec<PathBuf> = buckets.into_iter().flatten().collect();
    files.sort_by_key(|a| root.display(a));
    let mut out = String::new();
    let mut file_objs = Vec::new();
    let mut total_symbols = 0usize;
    let mut total_bytes = 0usize;
    let mut shown_files = 0usize;
    let mut truncated = false;
    for path in files {
        if shown_files >= max_files || out.len() >= CLIENT_REPLY_BYTES - 2_000 {
            truncated = true;
            break;
        }
        let disp = root.display(&path);
        let Ok(fo) = outline_single_file(root, &path, &disp, filter, limit) else {
            continue;
        };
        if filter.is_some() && fo.shown.is_empty() {
            continue;
        }
        total_bytes += fo.raw_bytes;
        total_symbols += fo.shown.len();
        shown_files += 1;
        out.push_str(&render_file_outline(&fo));
        out.push('\n');
        file_objs.push(json!({
            "path": fo.path,
            "lang": fo.lang.unwrap_or("unknown"),
            "lines": fo.lines,
            "count": fo.total_symbols,
            "symbols": symbols_json(&fo.shown),
        }));
    }
    crate::stats::note_raw(total_bytes);
    if out.is_empty() {
        out = match filter {
            Some(f) => format!("no outline symbols matching \"{f}\" under {}", root.display(dir)),
            None => format!("no supported source files under {}", root.display(dir)),
        };
    } else if truncated {
        let _ = writeln!(out, "[qx] output capped at {shown_files} files; pass a narrower path or pattern");
    }
    Ok(Reply {
        text: out.trim_end().to_string(),
        structured: json!({
            "op": "outline",
            "path": root.display(dir),
            "files": shown_files,
            "count": total_symbols,
            "truncated": truncated,
            "bytes": total_bytes,
            "items": file_objs,
        }),
        is_error: false,
    })
}

/// CLI entrypoint backing `qx outline <path>... [--filter TEXT] [--limit N] [--json] [--cwd DIR]`.
pub fn outline_cli(
    paths: &[String],
    cwd: Option<&Path>,
    filter: Option<&str>,
    limit: usize,
    as_json: bool,
) -> Result<(String, usize, usize), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.message)?;
    let filter = filter.map(str::trim).filter(|s| !s.is_empty());
    let limit = limit.clamp(1, MAX_OUTLINE_LIMIT);
    let targets: Vec<String> = if paths.is_empty() { vec![".".to_string()] } else { paths.to_vec() };
    let mut outlines: Vec<FileOutline> = Vec::new();
    for raw in &targets {
        let resolved = root.resolve_read(raw).map_err(|e| e.message)?;
        let md = fs::metadata(&resolved).map_err(|e| format!("cannot read \"{raw}\": {e}"))?;
        if md.is_dir() {
            let (buckets, _, _) = walk_live(&resolved, false, Vec::new, |acc, p, _| {
                if lang_for(p).is_some() {
                    acc.push(p.to_path_buf());
                }
            });
            let mut dir_files: Vec<PathBuf> = buckets.into_iter().flatten().collect();
            dir_files.sort_by_key(|a| root.display(a));
            for p in dir_files.into_iter().take(MAX_OUTLINE_FILES) {
                let disp = root.display(&p);
                if let Some(fo) = outline_single_file(&root, &p, &disp, filter, limit)
                    .ok()
                    .filter(|fo| filter.is_none() || !fo.shown.is_empty())
                {
                    outlines.push(fo);
                }
            }
        } else {
            outlines.push(outline_single_file(&root, &resolved, raw, filter, limit).map_err(|e| e.message)?);
        }
    }
    let raw_bytes: usize = outlines.iter().map(|f| f.raw_bytes).sum();
    let total_symbols: usize = outlines.iter().map(|f| f.shown.len()).sum();
    let rendered = if as_json {
        let files_json: Vec<Value> = outlines
            .iter()
            .map(|fo| {
                json!({
                    "path": fo.path,
                    "lang": fo.lang.unwrap_or("unknown"),
                    "lines": fo.lines,
                    "count": fo.total_symbols,
                    "truncated": fo.truncated,
                    "symbols": symbols_json(&fo.shown),
                })
            })
            .collect();
        serde_json::to_string(&json!({
            "files": files_json,
            "total_symbols": total_symbols,
            "duration_ms": started.elapsed().as_millis() as u64,
        }))
        .map_err(|e| format!("json error: {e}"))?
    } else {
        let mut s = String::new();
        for (i, fo) in outlines.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            s.push_str(&render_file_outline(fo));
        }
        s
    };
    Ok((rendered, raw_bytes, total_symbols))
}

fn outline_single_file(
    root: &Root,
    path: &Path,
    raw: &str,
    filter: Option<&str>,
    limit: usize,
) -> Result<FileOutline, FsError> {
    let (bytes, _version) = read_file(path, "read")?;
    if bytes
        .iter()
        .take(8192)
        .any(|&b| b == 0 && !(bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])))
    {
        return Err(FsError::new("FS_BINARY", format!("cannot outline \"{raw}\": binary data")).fb("read"));
    }
    let text = decode_text(&bytes);
    let line_count = count_lines(text.as_bytes());
    let display = root.display(path);
    let lang = lang_for(path);
    let mut syms = match lang {
        Some(l) => extract_symbols(l, &text),
        None => Vec::new(),
    };
    if let Some(needle) = filter {
        let low = needle.to_ascii_lowercase();
        syms.retain(|s| s.name.to_ascii_lowercase().contains(&low) || s.signature.to_ascii_lowercase().contains(&low));
    }
    let total_symbols = syms.len();
    let truncated = syms.len() > limit;
    syms.truncate(limit);
    Ok(FileOutline {
        path: display,
        lang,
        lines: line_count,
        raw_bytes: bytes.len(),
        total_symbols,
        shown: syms,
        truncated,
    })
}

fn render_file_outline(fo: &FileOutline) -> String {
    let mut out = String::new();
    match fo.lang {
        None => {
            let _ = writeln!(out, "{} ({} lines; no structural outline for this file type)", fo.path, fo.lines);
            return out;
        }
        Some(_) if fo.shown.len() < fo.total_symbols => {
            let _ = writeln!(
                out,
                "{} ({} lines, {} of {} symbols)",
                fo.path,
                fo.lines,
                fo.shown.len(),
                fo.total_symbols
            );
        }
        Some(_) => {
            let _ = writeln!(out, "{} ({} lines, {} symbols)", fo.path, fo.lines, fo.total_symbols);
        }
    }
    for s in &fo.shown {
        for _ in 0..s.depth {
            out.push_str("  ");
        }
        if s.start == s.end {
            let _ = writeln!(out, "{}: {}", s.start, s.signature);
        } else {
            let _ = writeln!(out, "{}-{}: {}", s.start, s.end, s.signature);
        }
    }
    if fo.truncated {
        let _ = writeln!(out, "[qx] {} more symbol(s) omitted; raise limit or pass pattern", fo.total_symbols - fo.shown.len());
    }
    out
}

fn symbols_json(syms: &[Symbol]) -> Vec<Value> {
    syms.iter()
        .map(|s| {
            json!({
                "start": s.start,
                "end": s.end,
                "depth": s.depth,
                "kind": s.kind,
                "name": s.name,
                "signature": s.signature,
            })
        })
        .collect()
}

pub(crate) fn lang_for(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" | "pyi" => Some("python"),
        "go" => Some("go"),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some("c_cpp"),
        "cs" => Some("csharp"),
        "java" => Some("java"),
        "kt" | "kts" => Some("kotlin"),
        "swift" => Some("swift"),
        "ps1" | "psm1" | "psd1" => Some("powershell"),
        "md" | "mdx" => Some("markdown"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "json" => Some("json"),
        _ => None,
    }
}

pub(crate) fn extract_symbols(lang: &str, text: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = text.lines().collect();
    match lang {
        "python" => extract_python(&lines),
        "markdown" => extract_markdown(&lines),
        "toml" => extract_toml(&lines),
        "yaml" => extract_yaml(&lines),
        "json" => extract_json(&lines),
        _ => extract_braced(lang, &lines),
    }
}

/// Resolve a symbol query against a file's outline symbols.
/// Exact name match wins over case-insensitive exact match, which wins over substring match.
/// Returns `(matched_symbols, sample_available_names)` for helpful error hints.
pub(crate) fn resolve_symbol_spans(lang: &str, text: &str, query: &str) -> (Vec<Symbol>, Vec<String>) {
    let all = extract_symbols(lang, text);
    let mut hints: Vec<String> = Vec::new();
    for s in &all {
        if !hints.contains(&s.name) {
            hints.push(s.name.clone());
            if hints.len() >= 8 {
                break;
            }
        }
    }
    let mut picked: Vec<Symbol> = all.iter().filter(|s| s.name == query).cloned().collect();
    if picked.is_empty() {
        picked = all.iter().filter(|s| s.name.eq_ignore_ascii_case(query)).cloned().collect();
    }
    if picked.is_empty() {
        let low = query.to_ascii_lowercase();
        picked = all
            .iter()
            .filter(|s| {
                s.name.to_ascii_lowercase().contains(&low) || s.signature.to_ascii_lowercase().contains(&low)
            })
            .cloned()
            .collect();
    }
    // Drop matches strictly nested inside another matched span so we never duplicate lines.
    let kept: Vec<Symbol> = picked
        .iter()
        .enumerate()
        .filter(|(i, s)| {
            !picked
                .iter()
                .enumerate()
                .any(|(j, o)| j != *i && o.start <= s.start && s.end <= o.end && (o.start < s.start || s.end < o.end))
        })
        .map(|(_, s)| s.clone())
        .collect();
    (kept, hints)
}

/// CLI entrypoint backing `qx slice <file> <symbol> [--context N] [--limit N] [--json] [--cwd DIR]`.
pub fn slice_cli(
    raw_path: &str,
    symbol: &str,
    cwd: Option<&Path>,
    context: usize,
    limit: usize,
    as_json: bool,
) -> Result<(String, usize, usize), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.message)?;
    let resolved = root.resolve_read(raw_path).map_err(|e| e.message)?;
    let (bytes, _) = read_file(&resolved, "read").map_err(|e| e.message)?;
    if bytes
        .iter()
        .take(8192)
        .any(|&b| b == 0 && !(bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])))
    {
        return Err(format!("cannot slice \"{raw_path}\": binary data"));
    }
    let text = decode_text(&bytes);
    let total = count_lines(text.as_bytes());
    let display = root.display(&resolved);
    let Some(lang) = lang_for(&resolved) else {
        return Err(format!("no outline grammar for \"{raw_path}\" to resolve symbol \"{symbol}\""));
    };
    let (matches, hints) = resolve_symbol_spans(lang, &text, symbol);
    if matches.is_empty() {
        let hint = if hints.is_empty() {
            String::new()
        } else {
            format!(" (available: {})", hints.join(", "))
        };
        return Err(format!("symbol \"{symbol}\" not found in \"{display}\"{hint}"));
    }
    let lines: Vec<&str> = text.split('\n').take(total).collect();
    let ctx = context.min(50);
    let cap = limit.clamp(1, MAX_READ_LINES);
    let mut rem = cap;
    let mut out = String::new();
    let mut json_matches: Vec<Value> = Vec::new();
    for (idx, sym) in matches.iter().enumerate() {
        if rem == 0 {
            break;
        }
        let lo = sym.start.saturating_sub(ctx).max(1);
        let hi = (sym.end + ctx).min(total).min(lo.saturating_add(rem).saturating_sub(1));
        let mut block = String::new();
        for n in lo..=hi {
            if let Some(line) = lines.get(n - 1) {
                let line = line.strip_suffix('\r').unwrap_or(line);
                if !block.is_empty() {
                    block.push('\n');
                }
                let _ = write!(block, "{n}: {line}");
            }
        }
        rem = rem.saturating_sub(hi.saturating_sub(lo) + 1);
        if as_json {
            json_matches.push(json!({
                "name": sym.name,
                "kind": sym.kind,
                "signature": sym.signature,
                "start": sym.start,
                "end": sym.end,
                "slice_start": lo,
                "slice_end": hi,
                "text": block,
            }));
        } else {
            if idx > 0 {
                out.push('\n');
            }
            if matches.len() == 1 {
                let _ = writeln!(out, "{display}:{lo}-{hi} ({})", sym.signature);
            } else {
                let _ = writeln!(out, "== {lo}-{hi}: {} ==", sym.signature);
            }
            out.push_str(&block);
            out.push('\n');
        }
    }
    let rendered = if as_json {
        serde_json::to_string(&json!({
            "path": display,
            "lang": lang,
            "total_lines": total,
            "query": symbol,
            "matched": matches.len(),
            "matches": json_matches,
            "duration_ms": started.elapsed().as_millis() as u64,
        }))
        .map_err(|e| format!("json error: {e}"))?
    } else {
        out.trim_end().to_string()
    };
    Ok((rendered, bytes.len(), matches.len()))
}

// ------------------------------------------------------------ workspace symbols

struct SymbolHit {
    tier: u8,
    path: String,
    start: usize,
    end: usize,
    kind: &'static str,
    name: String,
    signature: String,
}

struct SymbolsResult {
    query: String,
    scope: String,
    scanned_files: usize,
    raw_bytes: usize,
    total_matches: usize,
    shown: Vec<SymbolHit>,
    truncated: bool,
}

pub(super) fn symbols(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let query = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let limit = usize_arg(
        args,
        if args.get("limit").is_some() { "limit" } else { "max_results" },
        DEFAULT_SYMBOLS_LIMIT,
        1,
        MAX_SYMBOLS_LIMIT,
    )?;
    let all = bool_arg(args, "all", false);
    let target = root.resolve_read(raw).map_err(|e| e.fb("grep"))?;
    let res = collect_symbols(root, &target, raw, query, include, limit, all)?;
    crate::stats::note_raw(res.raw_bytes);
    let text = render_symbols(&res);
    let structured = json!({
        "op": "symbols",
        "path": res.scope,
        "query": res.query,
        "files": res.scanned_files,
        "count": res.total_matches,
        "shown": res.shown.len(),
        "truncated": res.truncated,
        "bytes": res.raw_bytes,
        "symbols": symbols_hits_json(&res.shown),
    });
    Ok(Reply { text, structured, is_error: false })
}

/// CLI entrypoint backing `qx symbols [query] [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR] [--all]`.
pub fn symbols_cli(
    query: Option<&str>,
    raw_path: Option<&str>,
    include: Option<&str>,
    cwd: Option<&Path>,
    limit: usize,
    all: bool,
    as_json: bool,
) -> Result<(String, usize, usize), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.message)?;
    let raw = raw_path.unwrap_or(".");
    let target = root.resolve_read(raw).map_err(|e| e.message)?;
    let limit = limit.clamp(1, MAX_SYMBOLS_LIMIT);
    let q = query.map(str::trim).filter(|s| !s.is_empty());
    let inc = include.map(str::trim).filter(|s| !s.is_empty());
    let res = collect_symbols(&root, &target, raw, q, inc, limit, all).map_err(|e| e.message)?;
    let rendered = if as_json {
        serde_json::to_string(&json!({
            "path": res.scope,
            "query": res.query,
            "files": res.scanned_files,
            "count": res.total_matches,
            "shown": res.shown.len(),
            "truncated": res.truncated,
            "symbols": symbols_hits_json(&res.shown),
            "duration_ms": started.elapsed().as_millis() as u64,
        }))
        .map_err(|e| format!("json error: {e}"))?
    } else {
        render_symbols(&res)
    };
    Ok((rendered, res.raw_bytes, res.total_matches))
}

fn collect_symbols(
    root: &Root,
    target: &Path,
    raw: &str,
    query: Option<&str>,
    include: Option<&str>,
    limit: usize,
    all: bool,
) -> Result<SymbolsResult, FsError> {
    let md = fs::metadata(target).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("grep"))?;
    let mut files: Vec<PathBuf> = if md.is_file() {
        if lang_for(target).is_some() {
            vec![target.to_path_buf()]
        } else {
            Vec::new()
        }
    } else {
        let cache_dirs: Vec<String> = if all {
            Vec::new()
        } else {
            fs::read_dir(target)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    (p.is_dir() && p.join("CACHEDIR.TAG").is_file())
                        .then(|| format!("{}/", e.file_name().to_string_lossy()))
                })
                .collect()
        };
        let (buckets, _skipped) = walk_files(target, all, Vec::new, |acc, p, _| {
            if lang_for(p).is_none() {
                return;
            }
            if !cache_dirs.is_empty() {
                let rel = p.strip_prefix(target).unwrap_or(p).to_string_lossy().replace('\\', "/");
                if cache_dirs.iter().any(|c| rel.starts_with(c)) {
                    return;
                }
            }
            acc.push(p.to_path_buf());
        });
        buckets.into_iter().flatten().collect()
    };

    if let Some(inc) = include {
        let rel_to = if md.is_file() { root.cwd.as_path() } else { target };
        filter_paths_by_include(&mut files, rel_to, inc)?;
    }

    let scanned_files = files.len();
    let q_low = query.map(str::to_ascii_lowercase);
    let q_bytes = q_low.as_deref().map(str::as_bytes);
    let threads = if files.len() <= 8 {
        1
    } else {
        fs_threads().min(files.len())
    };

    let scan_one = |path: &Path| -> (usize, Vec<SymbolHit>) {
        let Some(lang) = lang_for(path) else {
            return (0, Vec::new());
        };
        let Ok(meta) = fs::metadata(path) else {
            return (0, Vec::new());
        };
        if !meta.is_file() || meta.len() > MAX_GREP_FILE_BYTES {
            return (0, Vec::new());
        }
        let Ok(bytes) = fs::read(path) else {
            return (0, Vec::new());
        };
        let raw_len = bytes.len();
        let is_utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
        if !is_utf16 && bytes.iter().take(8192).any(|&b| b == 0) {
            return (0, Vec::new());
        }
        // Fast ASCII case-insensitive pre-filter skips >95% of non-matching files before parsing.
        if !is_utf16 && q_bytes.is_some_and(|nb| !contains_ascii_ci(&bytes, nb)) {
            return (raw_len, Vec::new());
        }
        let text = decode_text(&bytes);
        let syms = extract_symbols(lang, &text);
        let disp = root.display(path);
        let mut out = Vec::new();
        for s in syms {
            if let Some(tier) = rank_symbol(&s, query, q_low.as_deref()) {
                out.push(SymbolHit {
                    tier,
                    path: disp.clone(),
                    start: s.start,
                    end: s.end,
                    kind: s.kind,
                    name: s.name,
                    signature: s.signature,
                });
            }
        }
        (raw_len, out)
    };

    let (mut raw_bytes, mut hits) = (0usize, Vec::new());
    if threads <= 1 {
        for p in &files {
            let (b, mut h) = scan_one(p);
            raw_bytes = raw_bytes.saturating_add(b);
            hits.append(&mut h);
        }
    } else {
        let chunk = files.len().div_ceil(threads);
        let scan_ref = &scan_one;
        let parts: Vec<(usize, Vec<SymbolHit>)> = std::thread::scope(|s| {
            let handles: Vec<_> = files
                .chunks(chunk)
                .map(|slice| {
                    s.spawn(move || {
                        let mut b_sum = 0usize;
                        let mut local = Vec::new();
                        for p in slice {
                            let (b, mut h) = scan_ref(p);
                            b_sum = b_sum.saturating_add(b);
                            local.append(&mut h);
                        }
                        (b_sum, local)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for (b, mut h) in parts {
            raw_bytes = raw_bytes.saturating_add(b);
            hits.append(&mut h);
        }
    }

    hits.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| a.name.cmp(&b.name))
    });
    let total_matches = hits.len();
    let truncated = total_matches > limit;
    hits.truncate(limit);

    Ok(SymbolsResult {
        query: query.unwrap_or("").to_string(),
        scope: root.display(target),
        scanned_files,
        raw_bytes,
        total_matches,
        shown: hits,
        truncated,
    })
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let first = needle_lower[0];
    let first_up = first.to_ascii_uppercase();
    let limit = haystack.len() - needle_lower.len();
    let mut i = 0;
    while i <= limit {
        let b = haystack[i];
        if (b == first || b == first_up)
            && haystack[i..i + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

fn rank_symbol(s: &Symbol, query: Option<&str>, q_low: Option<&str>) -> Option<u8> {
    let (Some(q), Some(low)) = (query, q_low) else {
        return Some(0);
    };
    if s.name == q {
        Some(0)
    } else if s.name.eq_ignore_ascii_case(q) {
        Some(1)
    } else if s.name.to_ascii_lowercase().starts_with(low) {
        Some(2)
    } else if s.name.to_ascii_lowercase().contains(low) {
        Some(3)
    } else if s.signature.to_ascii_lowercase().contains(low) {
        Some(4)
    } else {
        None
    }
}

fn render_symbols(res: &SymbolsResult) -> String {
    if res.shown.is_empty() {
        return if res.query.is_empty() {
            format!("no symbols found under {}", res.scope)
        } else {
            format!("no symbol definitions matching \"{}\" under {}", res.query, res.scope)
        };
    }
    let mut out = String::new();
    for h in &res.shown {
        if h.start == h.end {
            let _ = writeln!(out, "{}:{} [{}] {}", h.path, h.start, h.kind, h.signature);
        } else {
            let _ = writeln!(out, "{}:{}-{} [{}] {}", h.path, h.start, h.end, h.kind, h.signature);
        }
    }
    if res.truncated {
        let _ = writeln!(
            out,
            "[qx] showing {} of {} symbol definitions; raise limit or pass include/path",
            res.shown.len(),
            res.total_matches
        );
    }
    out.trim_end().to_string()
}

fn symbols_hits_json(hits: &[SymbolHit]) -> Vec<Value> {
    hits.iter()
        .map(|h| {
            json!({
                "path": h.path,
                "start": h.start,
                "end": h.end,
                "kind": h.kind,
                "name": h.name,
                "signature": h.signature,
            })
        })
        .collect()
}

// ------------------------------------------------------------ workspace refs

struct RefHit {
    is_def: bool,
    path: String,
    line: usize,
    enclosing: Option<String>,
    snippet: String,
}

struct RefsResult {
    query: String,
    scope: String,
    scanned_files: usize,
    raw_bytes: usize,
    definitions: usize,
    references: usize,
    shown: Vec<RefHit>,
    truncated: bool,
}

pub(super) fn refs(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let query = req_str(args, "pattern")?.trim();
    if query.is_empty() {
        return Err(FsError::arg("pattern must be a non-empty symbol name"));
    }
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let limit = usize_arg(
        args,
        if args.get("limit").is_some() { "limit" } else { "max_results" },
        DEFAULT_REFS_LIMIT,
        1,
        MAX_REFS_LIMIT,
    )?;
    let all = bool_arg(args, "all", false);
    let target = root.resolve_read(raw).map_err(|e| e.fb("grep"))?;
    let res = collect_refs(root, &target, raw, query, include, limit, all)?;
    crate::stats::note_raw(res.raw_bytes);
    let text = render_refs(&res);
    let structured = json!({
        "op": "refs",
        "path": res.scope,
        "query": res.query,
        "files": res.scanned_files,
        "definitions": res.definitions,
        "references": res.references,
        "count": res.definitions + res.references,
        "shown": res.shown.len(),
        "truncated": res.truncated,
        "bytes": res.raw_bytes,
        "items": refs_hits_json(&res.shown),
    });
    Ok(Reply { text, structured, is_error: false })
}

/// CLI entrypoint backing `qx refs <symbol> [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR] [--all]`.
pub fn refs_cli(
    query: &str,
    raw_path: Option<&str>,
    include: Option<&str>,
    cwd: Option<&Path>,
    limit: usize,
    all: bool,
    as_json: bool,
) -> Result<(String, usize, usize), String> {
    let started = Instant::now();
    let q = query.trim();
    if q.is_empty() {
        return Err("symbol name must be non-empty".to_string());
    }
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.message)?;
    let raw = raw_path.unwrap_or(".");
    let target = root.resolve_read(raw).map_err(|e| e.message)?;
    let limit = limit.clamp(1, MAX_REFS_LIMIT);
    let inc = include.map(str::trim).filter(|s| !s.is_empty());
    let res = collect_refs(&root, &target, raw, q, inc, limit, all).map_err(|e| e.message)?;
    let total = res.definitions + res.references;
    let rendered = if as_json {
        serde_json::to_string(&json!({
            "path": res.scope,
            "query": res.query,
            "files": res.scanned_files,
            "definitions": res.definitions,
            "references": res.references,
            "count": total,
            "shown": res.shown.len(),
            "truncated": res.truncated,
            "items": refs_hits_json(&res.shown),
            "duration_ms": started.elapsed().as_millis() as u64,
        }))
        .map_err(|e| format!("json error: {e}"))?
    } else {
        render_refs(&res)
    };
    Ok((rendered, res.raw_bytes, total))
}

fn is_code_ref_lang(lang: &str) -> bool {
    !matches!(lang, "markdown" | "toml" | "yaml" | "json")
}

fn collect_refs(
    root: &Root,
    target: &Path,
    raw: &str,
    query: &str,
    include: Option<&str>,
    limit: usize,
    all: bool,
) -> Result<RefsResult, FsError> {
    let md = fs::metadata(target).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("grep"))?;
    let mut files: Vec<PathBuf> = if md.is_file() {
        if lang_for(target).is_some() {
            vec![target.to_path_buf()]
        } else {
            Vec::new()
        }
    } else {
        let cache_dirs: Vec<String> = if all {
            Vec::new()
        } else {
            fs::read_dir(target)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    (p.is_dir() && p.join("CACHEDIR.TAG").is_file())
                        .then(|| format!("{}/", e.file_name().to_string_lossy()))
                })
                .collect()
        };
        let (buckets, _skipped) = walk_files(target, all, Vec::new, |acc, p, _| {
            if !lang_for(p).is_some_and(is_code_ref_lang) {
                return;
            }
            if !cache_dirs.is_empty() {
                let rel = p.strip_prefix(target).unwrap_or(p).to_string_lossy().replace('\\', "/");
                if cache_dirs.iter().any(|c| rel.starts_with(c)) {
                    return;
                }
            }
            acc.push(p.to_path_buf());
        });
        buckets.into_iter().flatten().collect()
    };

    if let Some(inc) = include {
        let rel_to = if md.is_file() { root.cwd.as_path() } else { target };
        filter_paths_by_include(&mut files, rel_to, inc)?;
    }

    let scanned_files = files.len();
    let q_bytes = query.as_bytes();
    let threads = if files.len() <= 8 {
        1
    } else {
        fs_threads().min(files.len())
    };

    let scan_one = |path: &Path| -> (usize, Vec<RefHit>) {
        let Some(lang) = lang_for(path) else {
            return (0, Vec::new());
        };
        let Ok(meta) = fs::metadata(path) else {
            return (0, Vec::new());
        };
        if !meta.is_file() || meta.len() > MAX_GREP_FILE_BYTES {
            return (0, Vec::new());
        }
        let Ok(bytes) = fs::read(path) else {
            return (0, Vec::new());
        };
        let raw_len = bytes.len();
        let is_utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
        if !is_utf16 && bytes.iter().take(8192).any(|&b| b == 0) {
            return (0, Vec::new());
        }
        // Fast exact-byte pre-filter skips >95% of non-matching files before symbol parsing.
        if !is_utf16 && !contains_exact_bytes(&bytes, q_bytes) {
            return (raw_len, Vec::new());
        }
        let text = decode_text(&bytes);
        let syms = extract_symbols(lang, &text);
        let disp = root.display(path);
        let mut out = Vec::new();
        let mut in_block_comment = false;
        for (idx, line) in text.lines().enumerate() {
            let line_no = idx + 1;
            if !line_has_code_ident(lang, line, query, &mut in_block_comment) {
                continue;
            }
            let is_def = syms.iter().any(|s| s.start == line_no && s.name == query);
            let enclosing = if is_def {
                Some(query.to_string())
            } else {
                syms.iter()
                    .filter(|s| s.start <= line_no && line_no <= s.end)
                    .max_by(|a, b| a.depth.cmp(&b.depth).then_with(|| (b.end - b.start).cmp(&(a.end - a.start))))
                    .map(|s| s.name.clone())
            };
            let snippet = clip_ref_line(line.trim());
            out.push(RefHit {
                is_def,
                path: disp.clone(),
                line: line_no,
                enclosing,
                snippet,
            });
        }
        (raw_len, out)
    };

    let (mut raw_bytes, mut hits) = (0usize, Vec::new());
    if threads <= 1 {
        for p in &files {
            let (b, mut h) = scan_one(p);
            raw_bytes = raw_bytes.saturating_add(b);
            hits.append(&mut h);
        }
    } else {
        let chunk = files.len().div_ceil(threads);
        let scan_ref = &scan_one;
        let parts: Vec<(usize, Vec<RefHit>)> = std::thread::scope(|s| {
            let handles: Vec<_> = files
                .chunks(chunk)
                .map(|slice| {
                    s.spawn(move || {
                        let mut b_sum = 0usize;
                        let mut local = Vec::new();
                        for p in slice {
                            let (b, mut h) = scan_ref(p);
                            b_sum = b_sum.saturating_add(b);
                            local.append(&mut h);
                        }
                        (b_sum, local)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for (b, mut h) in parts {
            raw_bytes = raw_bytes.saturating_add(b);
            hits.append(&mut h);
        }
    }

    hits.sort_by(|a, b| {
        b.is_def
            .cmp(&a.is_def)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });
    let definitions = hits.iter().filter(|h| h.is_def).count();
    let references = hits.len() - definitions;
    let truncated = hits.len() > limit;
    hits.truncate(limit);

    Ok(RefsResult {
        query: query.to_string(),
        scope: root.display(target),
        scanned_files,
        raw_bytes,
        definitions,
        references,
        shown: hits,
        truncated,
    })
}

fn contains_exact_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let limit = haystack.len() - needle.len();
    let mut i = 0;
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return true;
        }
        i += 1;
    }
    false
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// True when `needle` appears as a whole-word identifier outside strings and comments on `line`,
/// updating `in_block_comment` across lines.
pub(crate) fn line_has_code_ident(lang: &str, line: &str, needle: &str, in_block_comment: &mut bool) -> bool {
    let b = line.as_bytes();
    let n = b.len();
    let ps = lang == "powershell";
    let py = lang == "python";
    let rust = lang == "rust";
    let go = lang == "go";
    let mut i = 0usize;
    let mut seg_start: Option<usize> = None;
    let mut found = false;

    let check_seg = |start: usize, end: usize| -> bool {
        if start >= end || !line.is_char_boundary(start) || !line.is_char_boundary(end) {
            return false;
        }
        let seg = &line[start..end];
        for (off, _) in seg.match_indices(needle) {
            let abs_start = start + off;
            let abs_end = abs_start + needle.len();
            let before_ok = !line[..abs_start].chars().next_back().is_some_and(is_ident_char);
            let after_ok = !line[abs_end..].chars().next().is_some_and(is_ident_char);
            if before_ok && after_ok {
                return true;
            }
        }
        false
    };

    while i < n {
        if *in_block_comment {
            let ends = i + 1 < n
                && ((ps && b[i] == b'#' && b[i + 1] == b'>') || (!ps && !py && b[i] == b'*' && b[i + 1] == b'/'));
            if ends {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let c = b[i];
        // Line comments stop the rest of the line.
        if (py && c == b'#') || (ps && c == b'#' && !(i + 1 < n && b[i + 1] == b'>')) {
            break;
        }
        if !ps && !py && c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            break;
        }
        // Block comment start.
        let starts_block = (ps && c == b'<' && i + 1 < n && b[i + 1] == b'#')
            || (!ps && !py && c == b'/' && i + 1 < n && b[i + 1] == b'*');
        if starts_block {
            if seg_start.take().is_some_and(|s| !found && check_seg(s, i)) {
                found = true;
            }
            *in_block_comment = true;
            i += 2;
            continue;
        }
        // Double-quoted or backtick string literal.
        if c == b'"' || (!ps && c == b'`') {
            if seg_start.take().is_some_and(|s| !found && check_seg(s, i)) {
                found = true;
            }
            let quote = c;
            i += 1;
            while i < n {
                let is_esc = (!ps && b[i] == b'\\' && !(go && quote == b'`')) || (ps && b[i] == b'`');
                if is_esc {
                    i += 2;
                } else if b[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Single-quoted string (with Rust lifetime safety).
        if c == b'\'' {
            if rust {
                if i + 1 < n && b[i + 1] == b'\\' {
                    if seg_start.take().is_some_and(|s| !found && check_seg(s, i)) {
                        found = true;
                    }
                    i += 2;
                    while i < n && b[i] != b'\'' {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    continue;
                }
                if i + 2 < n && b[i + 2] == b'\'' {
                    if seg_start.take().is_some_and(|s| !found && check_seg(s, i)) {
                        found = true;
                    }
                    i += 3;
                    continue;
                }
                if seg_start.is_none() {
                    seg_start = Some(i);
                }
                i += 1;
                continue;
            }
            if seg_start.take().is_some_and(|s| !found && check_seg(s, i)) {
                found = true;
            }
            i += 1;
            while i < n {
                if b[i] == b'\\' && !ps {
                    i += 2;
                } else if b[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if seg_start.is_none() {
            seg_start = Some(i);
        }
        i += 1;
    }
    if seg_start.is_some_and(|s| !found && check_seg(s, i)) {
        found = true;
    }
    found
}

fn clip_ref_line(s: &str) -> String {
    if s.len() <= MAX_SIG_CHARS {
        s.to_string()
    } else {
        let mut end = MAX_SIG_CHARS - 3;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &s[..end])
    }
}

fn render_refs(res: &RefsResult) -> String {
    if res.shown.is_empty() {
        return format!("no references to \"{}\" under {}", res.query, res.scope);
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: {} def(s), {} ref(s) across {} files",
        res.query, res.definitions, res.references, res.scanned_files
    );
    for h in &res.shown {
        if h.is_def {
            let _ = writeln!(out, "{}:{} [def] {}", h.path, h.line, h.snippet);
        } else if let Some(enc) = &h.enclosing {
            let _ = writeln!(out, "{}:{} [in {enc}] {}", h.path, h.line, h.snippet);
        } else {
            let _ = writeln!(out, "{}:{} [top] {}", h.path, h.line, h.snippet);
        }
    }
    if res.truncated {
        let _ = writeln!(
            out,
            "[qx] showing {} of {} occurrences; raise limit or pass include/path",
            res.shown.len(),
            res.definitions + res.references
        );
    }
    out.trim_end().to_string()
}

fn refs_hits_json(hits: &[RefHit]) -> Vec<Value> {
    hits.iter()
        .map(|h| {
            json!({
                "path": h.path,
                "line": h.line,
                "kind": if h.is_def { "def" } else { "ref" },
                "enclosing": h.enclosing,
                "text": h.snippet,
            })
        })
        .collect()
}

// ------------------------------------------------------------ semantic diff-symbols

#[derive(Clone, Debug)]
pub(crate) struct DiffHunk {
    pub lo: usize,
    pub hi: usize,
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct DiffFileHunks {
    pub path: String,
    pub deleted: bool,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<DiffHunk>,
}

struct TouchedSymbol {
    start: usize,
    end: usize,
    kind: &'static str,
    name: String,
    signature: String,
    added: usize,
    removed: usize,
}

struct DiffFileSummary {
    path: String,
    deleted: bool,
    added: usize,
    removed: usize,
    symbols: Vec<TouchedSymbol>,
    top_level_changes: usize,
}

struct DiffSymbolsResult {
    rev: String,
    raw_diff_bytes: usize,
    total_added: usize,
    total_removed: usize,
    total_symbols: usize,
    files: Vec<DiffFileSummary>,
}

fn validate_diff_rev(rev: &str) -> Result<(), FsError> {
    if rev.is_empty() || rev.bytes().any(|b| b < 0x20 || b == 0x7f || b == b' ') {
        return Err(FsError::arg("invalid git rev"));
    }
    if rev.starts_with('-') && !matches!(rev, "--staged" | "--cached") {
        return Err(FsError::arg(format!(
            "git option \"{rev}\" is not allowed; pass a ref, range, or --staged"
        )));
    }
    Ok(())
}

pub(super) fn diff_symbols(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let rev = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = rev {
        validate_diff_rev(r)?;
    }
    let scope = path_arg(args).map(str::trim).filter(|s| !s.is_empty() && *s != ".");
    let res = collect_diff_symbols(&root.cwd, rev, scope)?;
    crate::stats::note_raw(res.raw_diff_bytes);
    let text = render_diff_symbols(&res);
    let structured = diff_symbols_json(&res, None);
    Ok(Reply { text, structured, is_error: false })
}

/// CLI entrypoint backing `qx diff-symbols [rev] [--staged] [--json] [--cwd DIR]`.
pub fn diff_symbols_cli(
    rev: Option<&str>,
    staged: bool,
    cwd: Option<&Path>,
    as_json: bool,
) -> Result<(String, usize), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let effective_rev = if staged {
        Some("--staged")
    } else {
        rev.map(str::trim).filter(|s| !s.is_empty())
    };
    if let Some(r) = effective_rev {
        validate_diff_rev(r).map_err(|e| e.message)?;
    }
    let res = collect_diff_symbols(&base, effective_rev, None).map_err(|e| e.message)?;
    let rendered = if as_json {
        serde_json::to_string(&diff_symbols_json(&res, Some(started.elapsed().as_millis() as u64)))
            .map_err(|e| format!("json error: {e}"))?
    } else {
        render_diff_symbols(&res)
    };
    Ok((rendered, res.raw_diff_bytes))
}

fn run_git_capture(cwd: &Path, args: &[&str]) -> Result<String, FsError> {
    let mut c = std::process::Command::new("git");
    c.arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    let out = c
        .output()
        .map_err(|e| FsError::io("cannot run git diff", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(FsError::new(
            "FS_GIT_ERROR",
            if err.is_empty() { "git diff failed".to_string() } else { err },
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn collect_diff_symbols(
    cwd: &Path,
    rev: Option<&str>,
    scope: Option<&str>,
) -> Result<DiffSymbolsResult, FsError> {
    let top = run_git_capture(cwd, &["rev-parse", "--show-toplevel"])?;
    let git_root = PathBuf::from(top.trim());
    let mut git_args: Vec<&str> = vec!["diff", "--unified=0", "--no-color", "--no-ext-diff"];
    if let Some(r) = rev {
        if matches!(r, "--staged" | "--cached") {
            git_args.push("--cached");
        } else {
            git_args.push(r);
        }
    }
    if let Some(sc) = scope {
        git_args.push("--");
        git_args.push(sc);
    }
    let diff = run_git_capture(cwd, &git_args)?;
    let raw_diff_bytes = diff.len();
    let parsed = parse_diff_hunks(&diff);

    let mut files = Vec::new();
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let mut total_symbols = 0usize;

    for df in parsed {
        total_added += df.added;
        total_removed += df.removed;
        if df.deleted {
            files.push(DiffFileSummary {
                path: df.path,
                deleted: true,
                added: df.added,
                removed: df.removed,
                symbols: Vec::new(),
                top_level_changes: 0,
            });
            continue;
        }
        let full = git_root.join(&df.path);
        let syms = lang_for(&full)
            .and_then(|lang| {
                let bytes = fs::read(&full).ok()?;
                if bytes.len() as u64 > MAX_GREP_FILE_BYTES {
                    return None;
                }
                let is_utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
                if !is_utf16 && bytes.iter().take(8192).any(|&b| b == 0) {
                    return None;
                }
                let text = decode_text(&bytes);
                Some(extract_symbols(lang, &text))
            })
            .unwrap_or_default();

        let mut sym_deltas: Vec<(usize, usize, usize)> = Vec::new(); // (sym_idx, add, rem)
        let mut top_level_changes = 0usize;
        for h in &df.hunks {
            let overlapping: Vec<usize> = syms
                .iter()
                .enumerate()
                .filter(|(_, s)| s.start <= h.hi && h.lo <= s.end)
                .map(|(i, _)| i)
                .collect();
            let leaf: Vec<usize> = overlapping
                .iter()
                .copied()
                .filter(|&i| {
                    let s = &syms[i];
                    !overlapping.iter().any(|&j| {
                        j != i
                            && s.start <= syms[j].start
                            && syms[j].end <= s.end
                            && (s.start < syms[j].start || syms[j].end < s.end)
                    })
                })
                .collect();
            if leaf.is_empty() {
                top_level_changes += 1;
            } else {
                let multi = leaf.len() > 1;
                for idx in leaf {
                    let ov = h.hi.min(syms[idx].end).saturating_sub(h.lo.max(syms[idx].start)) + 1;
                    let add_n = if multi { h.added.min(ov) } else { h.added };
                    let rem_n = if multi { h.removed.min(ov) } else { h.removed };
                    if let Some(entry) = sym_deltas.iter_mut().find(|(k, _, _)| *k == idx) {
                        entry.1 += add_n;
                        entry.2 += rem_n;
                    } else {
                        sym_deltas.push((idx, add_n, rem_n));
                    }
                }
            }
        }
        sym_deltas.sort_by_key(|(idx, _, _)| *idx);
        let touched: Vec<TouchedSymbol> = sym_deltas
            .into_iter()
            .map(|(idx, a, r)| {
                let s = &syms[idx];
                TouchedSymbol {
                    start: s.start,
                    end: s.end,
                    kind: s.kind,
                    name: s.name.clone(),
                    signature: s.signature.clone(),
                    added: a,
                    removed: r,
                }
            })
            .collect();
        total_symbols += touched.len();
        files.push(DiffFileSummary {
            path: df.path,
            deleted: false,
            added: df.added,
            removed: df.removed,
            symbols: touched,
            top_level_changes,
        });
    }

    Ok(DiffSymbolsResult {
        rev: rev.unwrap_or("working-tree").to_string(),
        raw_diff_bytes,
        total_added,
        total_removed,
        total_symbols,
        files,
    })
}

pub(crate) fn parse_diff_hunks(diff: &str) -> Vec<DiffFileHunks> {
    let mut files: Vec<DiffFileHunks> = Vec::new();
    let mut cur: Option<DiffFileHunks> = None;
    let mut cur_hunk: Option<DiffHunk> = None;

    let flush_hunk = |cur: &mut Option<DiffFileHunks>, h: &mut Option<DiffHunk>| {
        if let (Some(f), Some(hk)) = (cur.as_mut(), h.take()) {
            f.added += hk.added;
            f.removed += hk.removed;
            f.hunks.push(hk);
        }
    };

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_hunk(&mut cur, &mut cur_hunk);
            if let Some(f) = cur.take() {
                files.push(f);
            }
            let path = rest
                .split(" b/")
                .nth(1)
                .unwrap_or(rest)
                .trim_matches('"')
                .to_string();
            cur = Some(DiffFileHunks {
                path,
                deleted: false,
                added: 0,
                removed: 0,
                hunks: Vec::new(),
            });
            continue;
        }
        if line == "+++ /dev/null" {
            if let Some(f) = cur.as_mut() {
                f.deleted = true;
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("+++ b/") {
            if let Some(f) = cur.as_mut() {
                f.path = p.trim_matches('"').to_string();
            }
            continue;
        }
        if line.starts_with("--- ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            flush_hunk(&mut cur, &mut cur_hunk);
            if let Some((lo, hi)) = parse_hunk_new_range(rest) {
                cur_hunk = Some(DiffHunk { lo, hi, added: 0, removed: 0 });
            }
            continue;
        }
        if let Some(h) = cur_hunk.as_mut() {
            if line.starts_with('+') {
                h.added += 1;
            } else if line.starts_with('-') {
                h.removed += 1;
            }
        }
    }
    flush_hunk(&mut cur, &mut cur_hunk);
    if let Some(f) = cur.take() {
        files.push(f);
    }
    files
}

fn parse_hunk_new_range(rest: &str) -> Option<(usize, usize)> {
    let header = rest.split(" @@").next()?;
    let plus = header.split_whitespace().find(|tok| tok.starts_with('+'))?;
    let body = &plus[1..];
    let (start_s, count_s) = match body.split_once(',') {
        Some((a, b)) => (a, Some(b)),
        None => (body, None),
    };
    let start: usize = start_s.parse().ok()?;
    let count: usize = match count_s {
        Some(c) => c.parse().ok()?,
        None => 1,
    };
    let lo = start.max(1);
    let hi = if count == 0 {
        lo
    } else {
        lo.saturating_add(count - 1)
    };
    Some((lo, hi))
}

fn render_diff_symbols(r: &DiffSymbolsResult) -> String {
    if r.files.is_empty() {
        return format!("diff-symbols ({}): no changes", r.rev);
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "diff-symbols ({}, {} file(s), {} symbol(s), +{} -{} lines)",
        r.rev,
        r.files.len(),
        r.total_symbols,
        r.total_added,
        r.total_removed
    );
    for f in &r.files {
        if f.deleted {
            let _ = writeln!(out, "{} (deleted, -{} lines)", f.path, f.removed);
            continue;
        }
        let _ = writeln!(out, "{} (+{} -{})", f.path, f.added, f.removed);
        for s in &f.symbols {
            if s.start == s.end {
                let _ = writeln!(out, "  {} [{}] {} (+{} -{})", s.start, s.kind, s.signature, s.added, s.removed);
            } else {
                let _ = writeln!(
                    out,
                    "  {}-{} [{}] {} (+{} -{})",
                    s.start, s.end, s.kind, s.signature, s.added, s.removed
                );
            }
        }
        if f.symbols.is_empty() && f.top_level_changes > 0 {
            let _ = writeln!(out, "  (top-level / non-symbol changes: {} hunk(s))", f.top_level_changes);
        }
    }
    out.trim_end().to_string()
}

fn diff_symbols_json(r: &DiffSymbolsResult, duration_ms: Option<u64>) -> Value {
    let items: Vec<Value> = r
        .files
        .iter()
        .map(|f| {
            let syms: Vec<Value> = f
                .symbols
                .iter()
                .map(|s| {
                    json!({
                        "start": s.start,
                        "end": s.end,
                        "kind": s.kind,
                        "name": s.name,
                        "signature": s.signature,
                        "added": s.added,
                        "removed": s.removed,
                    })
                })
                .collect();
            json!({
                "path": f.path,
                "status": if f.deleted { "deleted" } else { "modified" },
                "added": f.added,
                "removed": f.removed,
                "symbols": syms,
            })
        })
        .collect();
    let mut obj = json!({
        "op": "diff_symbols",
        "rev": r.rev,
        "files": r.files.len(),
        "count": r.total_symbols,
        "added": r.total_added,
        "removed": r.total_removed,
        "bytes": r.raw_diff_bytes,
        "items": items,
    });
    if let (Some(ms), Value::Object(map)) = (duration_ms, &mut obj) {
        map.insert("duration_ms".to_string(), json!(ms));
    }
    obj
}

// ------------------------------------------------------------ token-budgeted context packer

const DEFAULT_CONTEXT_BUDGET: usize = 4_096;
const MIN_CONTEXT_BUDGET: usize = 512;
const MAX_CONTEXT_BUDGET: usize = 65_536;

struct ContextResult {
    mode: &'static str,
    target: String,
    budget: usize,
    raw_bytes: usize,
    text: String,
    sections: Vec<String>,
    files: Vec<String>,
    truncated: bool,
}

fn clip_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Deterministically pack priority-ordered sections into at most `budget.max(64)` bytes,
/// respecting UTF-8 char boundaries and trimming on clean line boundaries whenever possible.
pub(crate) fn pack_sections(header: &str, sections: &[(&str, String)], budget: usize) -> (String, Vec<String>, bool) {
    let cap = budget.max(64);
    let hdr = header.trim_end();
    let mut out = clip_utf8(hdr, cap).to_string();
    let mut included: Vec<String> = Vec::new();
    let mut truncated = out.len() < hdr.len();

    for (title, raw_body) in sections {
        let body = raw_body.trim_end();
        if body.is_empty() {
            continue;
        }
        let prefix = format!("\n\n## {title}\n");
        let needed = prefix.len().saturating_add(body.len());
        if out.len().saturating_add(needed) <= cap {
            out.push_str(&prefix);
            out.push_str(body);
            included.push((*title).to_string());
            continue;
        }

        truncated = true;
        let footer = format!("\n[qx] trimmed at {cap}B budget; raise --budget");
        let avail = cap.saturating_sub(out.len()).saturating_sub(footer.len());
        if avail > prefix.len() {
            let body_cap = avail - prefix.len();
            let raw_slice = clip_utf8(body, body_cap);
            let clean_slice = if raw_slice.len() < body.len() {
                match raw_slice.rfind('\n') {
                    Some(nl) if nl > 0 => &raw_slice[..nl],
                    _ => raw_slice,
                }
            } else {
                raw_slice
            };
            let clean_slice = clean_slice.trim_end();
            if !clean_slice.is_empty() {
                out.push_str(&prefix);
                out.push_str(clean_slice);
                included.push((*title).to_string());
            }
        }
        if out.len().saturating_add(footer.len()) <= cap {
            out.push_str(&footer);
        }
        break;
    }

    debug_assert!(out.len() <= cap);
    (out, included, truncated)
}

pub(super) fn context(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw_path = path_arg(args).map(str::trim).filter(|s| !s.is_empty());
    let query = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let all = bool_arg(args, "all", false);
    let budget = usize_arg(
        args,
        if args.get("limit").is_some() { "limit" } else { "max_results" },
        DEFAULT_CONTEXT_BUDGET,
        MIN_CONTEXT_BUDGET,
        MAX_CONTEXT_BUDGET,
    )?;
    let res = collect_context(root, raw_path, query, include, budget, all)?;
    crate::stats::note_raw(res.raw_bytes);
    let structured = context_json(&res, None);
    Ok(Reply {
        text: res.text,
        structured,
        is_error: false,
    })
}

/// CLI entrypoint backing `qx context [query|file] [--budget N] [--include GLOB] [--cwd DIR] [--json]`.
pub fn context_cli(
    query_or_file: Option<&str>,
    budget: usize,
    include: Option<&str>,
    cwd: Option<&Path>,
    all: bool,
    as_json: bool,
) -> Result<(String, usize), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.message)?;
    let cap = budget.clamp(MIN_CONTEXT_BUDGET, MAX_CONTEXT_BUDGET);
    let q = query_or_file.map(str::trim).filter(|s| !s.is_empty() && *s != ".");
    let res = collect_context(&root, None, q, include, cap, all).map_err(|e| e.message)?;
    let rendered = if as_json {
        serde_json::to_string(&context_json(&res, Some(started.elapsed().as_millis() as u64)))
            .map_err(|e| format!("json error: {e}"))?
    } else {
        res.text
    };
    Ok((rendered, res.raw_bytes))
}

fn split_file_symbol(root: &Root, raw: &str) -> Option<(PathBuf, String)> {
    let (left, right) = raw.rsplit_once(':')?;
    if left.len() <= 1 || right.is_empty() || left.ends_with('/') || left.ends_with('\\') {
        return None;
    }
    let resolved = root.resolve_read(left).ok()?;
    resolved.is_file().then(|| (resolved, right.to_string()))
}

fn read_text_for_context(path: &Path, raw: &str) -> Result<(String, usize), FsError> {
    let (bytes, _) = read_file(path, "read")?;
    let is_utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    if !is_utf16 && bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(FsError::new(
            "FS_BINARY",
            format!("cannot pack context for \"{raw}\": binary data"),
        )
        .fb("read"));
    }
    let len = bytes.len();
    Ok((decode_text(&bytes).into_owned(), len))
}

fn format_numbered_span(text: &str, lo: usize, hi: usize) -> String {
    let total = count_lines(text.as_bytes());
    let start = lo.max(1);
    let end = hi.min(total);
    let mut out = String::new();
    for (idx, line) in text.split('\n').take(total).enumerate() {
        let n = idx + 1;
        if n < start {
            continue;
        }
        if n > end {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let _ = write!(out, "{n}: {line}");
    }
    out
}

fn format_outline_compact(syms: &[Symbol], max_items: usize) -> String {
    let mut out = String::new();
    for s in syms.iter().take(max_items) {
        if s.start == s.end {
            let _ = writeln!(out, "{} [{}] {}", s.start, s.kind, s.signature);
        } else {
            let _ = writeln!(out, "{}-{} [{}] {}", s.start, s.end, s.kind, s.signature);
        }
    }
    if syms.len() > max_items {
        let _ = writeln!(out, "... ({} more symbols)", syms.len() - max_items);
    }
    out.trim_end().to_string()
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn collect_context(
    root: &Root,
    raw_path: Option<&str>,
    query: Option<&str>,
    include: Option<&str>,
    budget: usize,
    all: bool,
) -> Result<ContextResult, FsError> {
    let badge = orient::repo_badge(&root.cwd);
    let mut sections: Vec<(&str, String)> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut raw_bytes = 0usize;

    // Resolve file vs file:symbol vs symbol vs repo mode cleanly.
    let explicit_file = match raw_path {
        Some(p) if p != "." => {
            let r = root.resolve_read(p).map_err(|e| e.fb("read"))?;
            let md = fs::metadata(&r).map_err(|e| FsError::io(format!("cannot read \"{p}\""), e).fb("read"))?;
            if md.is_file() { Some((r, p.to_string())) } else { None }
        }
        _ => None,
    };

    let mut slice_trimmed = false;
    let (mode, target_label): (&'static str, String) = if let Some((file_path, raw_p)) = explicit_file {
        if let Some(sym_q) = query {
            pack_file_symbol(root, &file_path, &raw_p, sym_q, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
        } else {
            pack_file(root, &file_path, &raw_p, &mut sections, &mut files, &mut raw_bytes)?
        }
    } else if let Some(q) = query {
        if raw_path.is_none() {
            if let Some((file_path, sym_name)) = split_file_symbol(root, q) {
                pack_file_symbol(root, &file_path, q, &sym_name, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
            } else if let Some(file_path) = root.resolve_read(q).ok().filter(|p| p.is_file()) {
                pack_file(root, &file_path, q, &mut sections, &mut files, &mut raw_bytes)?
            } else {
                pack_symbol_query(root, raw_path.unwrap_or("."), q, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
            }
        } else {
            pack_symbol_query(root, raw_path.unwrap_or("."), q, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
        }
    } else {
        let scope_raw = raw_path.unwrap_or(".");
        let scope_dir = root.resolve_read(scope_raw).map_err(|e| e.fb("list"))?;
        let (orient_txt, orient_raw) = orient::orient_summary_text(root, &scope_dir, all);
        raw_bytes = raw_bytes.saturating_add(orient_raw);
        sections.push(("orient", orient_txt));
        if budget >= 1536 {
            if let Ok(sym_res) = collect_symbols(root, &scope_dir, scope_raw, None, include, 25, all) {
                if !sym_res.shown.is_empty() {
                    for h in &sym_res.shown {
                        push_unique(&mut files, h.path.clone());
                    }
                    sections.push(("symbols", render_symbols(&sym_res)));
                }
            }
        }
        ("repo", root.display(&scope_dir))
    };

    let header = format!("[context] {badge} | mode={mode} | target={target_label} | budget={budget}B");
    let (text, included, packed_trunc) = pack_sections(&header, &sections, budget);
    Ok(ContextResult {
        mode,
        target: target_label,
        budget,
        raw_bytes,
        text,
        sections: included,
        files,
        truncated: packed_trunc || slice_trimmed,
    })
}

fn pack_file(
    root: &Root,
    file_path: &Path,
    raw_p: &str,
    sections: &mut Vec<(&'static str, String)>,
    files: &mut Vec<String>,
    raw_bytes: &mut usize,
) -> Result<(&'static str, String), FsError> {
    let (text, bytes_len) = read_text_for_context(file_path, raw_p)?;
    *raw_bytes = raw_bytes.saturating_add(bytes_len);
    let disp = root.display(file_path);
    push_unique(files, disp.clone());
    if let Some(lang) = lang_for(file_path) {
        let syms = extract_symbols(lang, &text);
        if !syms.is_empty() {
            sections.push(("outline", format_outline_compact(&syms, 80)));
        }
    }
    let total = count_lines(text.as_bytes());
    if total > 0 {
        sections.push(("head", format_numbered_span(&text, 1, total.min(80))));
    }
    Ok(("file", disp))
}

#[allow(clippy::too_many_arguments)]
fn pack_file_symbol(
    root: &Root,
    file_path: &Path,
    raw_p: &str,
    sym_name: &str,
    include: Option<&str>,
    budget: usize,
    all: bool,
    sections: &mut Vec<(&'static str, String)>,
    files: &mut Vec<String>,
    raw_bytes: &mut usize,
    slice_trimmed: &mut bool,
) -> Result<(&'static str, String), FsError> {
    let (text, bytes_len) = read_text_for_context(file_path, raw_p)?;
    *raw_bytes = raw_bytes.saturating_add(bytes_len);
    let disp = root.display(file_path);
    push_unique(files, disp.clone());
    let Some(lang) = lang_for(file_path) else {
        return Err(FsError::new(
            "FS_UNSUPPORTED",
            format!("no outline grammar for \"{disp}\" to resolve symbol \"{sym_name}\""),
        )
        .fb("read"));
    };
    let (matches, hints) = resolve_symbol_spans(lang, &text, sym_name);
    if matches.is_empty() {
        let hint = if hints.is_empty() {
            String::new()
        } else {
            format!(" (available: {})", hints.join(", "))
        };
        return Err(FsError::new(
            "FS_NOT_FOUND",
            format!("symbol \"{sym_name}\" not found in \"{disp}\"{hint}"),
        )
        .fb("read"));
    }
    let mut slice_buf = String::new();
    for (idx, m) in matches.iter().take(2).enumerate() {
        if idx > 0 {
            slice_buf.push('\n');
        }
        let _ = writeln!(slice_buf, "{disp}:{}-{} ({})", m.start, m.end, m.signature);
        slice_buf.push_str(&format_numbered_span(&text, m.start, m.end));
        slice_buf.push('\n');
    }
    let lookup_name = matches[0].name.as_str();
    let callers_text = collect_refs(root, &root.cwd, ".", lookup_name, include, 25, all)
        .ok()
        .and_then(|refs_res| {
            *raw_bytes = raw_bytes.saturating_add(refs_res.raw_bytes);
            if refs_res.shown.is_empty() {
                None
            } else {
                for h in &refs_res.shown {
                    push_unique(files, h.path.clone());
                }
                Some(render_refs(&refs_res))
            }
        });
    let mut slice_text = slice_buf.trim_end().to_string();
    if callers_text.is_some() {
        let (trimmed, did_trim) = reserve_slice_budget(&slice_text, budget);
        slice_text = trimmed;
        *slice_trimmed |= did_trim;
    }
    sections.push(("slice", slice_text));
    if let Some(ct) = callers_text {
        sections.push(("callers", ct));
    }
    let syms = extract_symbols(lang, &text);
    if !syms.is_empty() {
        sections.push(("outline", format_outline_compact(&syms, 40)));
    }
    Ok(("file_symbol", format!("{disp}:{lookup_name}")))
}

fn reserve_slice_budget(slice_text: &str, total_budget: usize) -> (String, bool) {
    let slice_cap = (total_budget * 60) / 100;
    if slice_text.len() <= slice_cap || slice_cap < 128 {
        return (slice_text.to_string(), false);
    }
    let note = "\n... (slice trimmed to reserve room for callers)";
    let keep = slice_cap.saturating_sub(note.len());
    let cut = clip_utf8(slice_text, keep);
    let clean = match cut.rfind('\n') {
        Some(nl) if nl > 0 => &cut[..nl],
        _ => cut,
    };
    (format!("{}{note}", clean.trim_end()), true)
}

#[allow(clippy::too_many_arguments)]
fn pack_symbol_query(
    root: &Root,
    scope_raw: &str,
    query: &str,
    include: Option<&str>,
    budget: usize,
    all: bool,
    sections: &mut Vec<(&'static str, String)>,
    files: &mut Vec<String>,
    raw_bytes: &mut usize,
    slice_trimmed: &mut bool,
) -> Result<(&'static str, String), FsError> {
    let scope_dir = root.resolve_read(scope_raw).map_err(|e| e.fb("grep"))?;
    let sym_res = collect_symbols(root, &scope_dir, scope_raw, Some(query), include, 20, all)?;
    *raw_bytes = raw_bytes.saturating_add(sym_res.raw_bytes);
    sections.push(("definitions", render_symbols(&sym_res)));

    if !sym_res.shown.is_empty() {
        let mut slice_buf = String::new();
        for (idx, hit) in sym_res.shown.iter().take(2).enumerate() {
            push_unique(files, hit.path.clone());
            if let Ok(resolved) = root.resolve_read(&hit.path) {
                if let Ok((text, b_len)) = read_text_for_context(&resolved, &hit.path) {
                    *raw_bytes = raw_bytes.saturating_add(b_len);
                    if idx > 0 {
                        slice_buf.push('\n');
                    }
                    let _ = writeln!(slice_buf, "{}:{}-{} ({})", hit.path, hit.start, hit.end, hit.signature);
                    slice_buf.push_str(&format_numbered_span(&text, hit.start, hit.end));
                    slice_buf.push('\n');
                }
            }
        }

        let top_name = sym_res.shown[0].name.as_str();
        let callers_text = collect_refs(root, &scope_dir, scope_raw, top_name, include, 25, all)
            .ok()
            .and_then(|refs_res| {
                *raw_bytes = raw_bytes.saturating_add(refs_res.raw_bytes);
                if refs_res.shown.is_empty() {
                    None
                } else {
                    for h in &refs_res.shown {
                        push_unique(files, h.path.clone());
                    }
                    Some(render_refs(&refs_res))
                }
            });

        if !slice_buf.is_empty() {
            let mut slice_text = slice_buf.trim_end().to_string();
            if callers_text.is_some() {
                let (trimmed, did_trim) = reserve_slice_budget(&slice_text, budget);
                slice_text = trimmed;
                *slice_trimmed |= did_trim;
            }
            sections.push(("slices", slice_text));
        }
        if let Some(ct) = callers_text {
            sections.push(("callers", ct));
        }
    }
    Ok(("symbol", query.to_string()))
}

fn context_json(r: &ContextResult, duration_ms: Option<u64>) -> Value {
    let mut obj = json!({
        "op": "context",
        "mode": r.mode,
        "target": r.target,
        "budget": r.budget,
        "bytes": r.text.len(),
        "raw_bytes": r.raw_bytes,
        "estimated_tokens": r.text.len().div_ceil(4),
        "sections": r.sections,
        "files": r.files.len(),
        "file_paths": r.files,
        "truncated": r.truncated,
        "text": r.text,
    });
    if let (Some(ms), Value::Object(map)) = (duration_ms, &mut obj) {
        map.insert("duration_ms".to_string(), json!(ms));
    }
    obj
}

// ------------------------------------------------------------ transitive impact blast-radius

const DEFAULT_IMPACT_DEPTH: usize = 2;
const MAX_IMPACT_DEPTH: usize = 5;
const DEFAULT_IMPACT_LIMIT: usize = 60;
const MAX_IMPACT_LIMIT: usize = 200;
const MAX_IMPACT_SEEDS: usize = 25;
const MAX_FRONTIER_WIDTH: usize = 40;

#[derive(Clone, Debug)]
pub(crate) struct ImpactEdge {
    pub caller: String,
    pub path: String,
    pub line: usize,
    pub is_test: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ImpactNode {
    pub depth: usize,
    pub caller: String,
    pub path: String,
    pub line: usize,
    pub via: String,
    pub is_test: bool,
}

struct ImpactResult {
    mode: &'static str,
    target: String,
    seeds: Vec<String>,
    depth: usize,
    scanned_files: usize,
    raw_bytes: usize,
    affected_files: Vec<String>,
    nodes: Vec<ImpactNode>,
    truncated: bool,
}

/// Pure, cycle-safe BFS blast-radius expansion over a callee -> callers adjacency map.
/// Guarantees `1 <= node.depth <= max_depth`, `nodes.len() <= max_nodes`, no duplicate
/// `(caller, path)` entries, and deterministic termination on cycles.
pub(crate) fn compute_impact_bfs(
    seeds: &[String],
    edges: &HashMap<String, Vec<ImpactEdge>>,
    max_depth: usize,
    max_nodes: usize,
) -> (Vec<ImpactNode>, bool) {
    use std::collections::HashSet;
    let depth_cap = max_depth.clamp(1, MAX_IMPACT_DEPTH);
    let node_cap = max_nodes.clamp(1, MAX_IMPACT_LIMIT);
    let mut seed_set: HashSet<String> = HashSet::new();
    let mut seen_syms: HashSet<String> = HashSet::new();
    let mut frontier: Vec<String> = Vec::new();
    for s in seeds {
        if !s.is_empty() && seed_set.insert(s.clone()) {
            seen_syms.insert(s.clone());
            frontier.push(s.clone());
        }
    }
    let mut seen_nodes: HashSet<(String, String)> = HashSet::new();
    let mut nodes: Vec<ImpactNode> = Vec::new();

    for hop in 1..=depth_cap {
        if frontier.is_empty() {
            break;
        }
        frontier.sort();
        frontier.dedup();
        let mut next_frontier: Vec<String> = Vec::new();
        for callee in &frontier {
            let Some(list) = edges.get(callee) else {
                continue;
            };
            for e in list {
                if seed_set.contains(&e.caller) {
                    continue;
                }
                if !seen_nodes.insert((e.caller.clone(), e.path.clone())) {
                    continue;
                }
                nodes.push(ImpactNode {
                    depth: hop,
                    caller: e.caller.clone(),
                    path: e.path.clone(),
                    line: e.line,
                    via: callee.clone(),
                    is_test: e.is_test,
                });
                if !e.is_test && e.caller != "(top-level)" && seen_syms.insert(e.caller.clone()) {
                    next_frontier.push(e.caller.clone());
                }
            }
        }
        frontier = next_frontier;
    }

    nodes.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| b.is_test.cmp(&a.is_test))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.caller.cmp(&b.caller))
    });
    let truncated = nodes.len() > node_cap;
    nodes.truncate(node_cap);
    (nodes, truncated)
}

pub(super) fn impact(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw_path = path_arg(args).map(str::trim).filter(|s| !s.is_empty());
    let query = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let all = bool_arg(args, "all", false);
    let depth = usize_arg(args, "limit", DEFAULT_IMPACT_DEPTH, 1, MAX_IMPACT_DEPTH)?;
    let max_nodes = usize_arg(args, "max_results", DEFAULT_IMPACT_LIMIT, 1, MAX_IMPACT_LIMIT)?;
    let res = collect_impact(root, raw_path, query, include, depth, max_nodes, all)?;
    crate::stats::note_raw(res.raw_bytes);
    let text = render_impact(&res);
    let structured = impact_json(&res, None);
    Ok(Reply { text, structured, is_error: false })
}

/// CLI entrypoint backing `qx impact <symbol|file> [--depth N] [--limit N] [--include GLOB] [--all] [--json] [--cwd DIR]`.
#[allow(clippy::too_many_arguments)]
pub fn impact_cli(
    target: &str,
    depth: usize,
    max_nodes: usize,
    include: Option<&str>,
    cwd: Option<&Path>,
    all: bool,
    as_json: bool,
) -> Result<(String, usize), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.message)?;
    let t = target.trim();
    if t.is_empty() {
        return Err("impact requires a symbol name or file path".to_string());
    }
    let d = depth.clamp(1, MAX_IMPACT_DEPTH);
    let lim = max_nodes.clamp(1, MAX_IMPACT_LIMIT);
    let res = collect_impact(&root, None, Some(t), include, d, lim, all).map_err(|e| e.message)?;
    let rendered = if as_json {
        serde_json::to_string(&impact_json(&res, Some(started.elapsed().as_millis() as u64)))
            .map_err(|e| format!("json error: {e}"))?
    } else {
        render_impact(&res)
    };
    Ok((rendered, res.raw_bytes))
}

fn is_test_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.starts_with("tests/")
        || low.contains("/tests/")
        || low.contains(".test.")
        || low.contains(".spec.")
        || low.contains("_test.")
        || low.rsplit('/').next().is_some_and(|f| f.starts_with("test_"))
}

fn is_test_caller(lang: &str, path: &str, syms: &[Symbol], enc_idx: Option<usize>, lines: &[&str]) -> bool {
    if is_test_path(path) {
        return true;
    }
    let Some(idx) = enc_idx else {
        return false;
    };
    let sym = &syms[idx];
    let low = sym.name.to_ascii_lowercase();
    if low.starts_with("test_") || low.ends_with("_test") || low == "tests" {
        return true;
    }
    if lang == "rust" {
        let first = sym.start.saturating_sub(4);
        let end = sym.start.saturating_sub(1).min(lines.len());
        for line in &lines[first..end] {
            let t = line.trim();
            if t.starts_with("#[test")
                || t.contains("::test]")
                || t.contains("::test(")
                || t.starts_with("#[cfg(test")
            {
                return true;
            }
        }
        if syms.iter().any(|outer| {
            outer.kind == "mod"
                && outer.name.eq_ignore_ascii_case("tests")
                && outer.start <= sym.start
                && sym.end <= outer.end
        }) {
            return true;
        }
    }
    false
}

fn extract_file_seeds(file_path: &Path, raw_p: &str) -> Result<(Vec<String>, usize), FsError> {
    let (text, bytes_len) = read_text_for_context(file_path, raw_p)?;
    let Some(lang) = lang_for(file_path) else {
        return Err(FsError::new(
            "FS_UNSUPPORTED",
            format!("no outline grammar for \"{raw_p}\" to extract impact seeds"),
        )
        .fb("read"));
    };
    let syms = extract_symbols(lang, &text);
    let mut non_test: Vec<String> = Vec::new();
    let mut fallback: Vec<String> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (i, s) in syms.iter().enumerate() {
        if s.name.is_empty() || matches!(s.kind, "mod" | "impl") {
            continue;
        }
        if is_test_caller(lang, raw_p, &syms, Some(i), &lines) {
            push_unique(&mut fallback, s.name.clone());
        } else {
            push_unique(&mut non_test, s.name.clone());
        }
    }
    let mut seeds = if non_test.is_empty() { fallback } else { non_test };
    seeds.truncate(MAX_IMPACT_SEEDS);
    Ok((seeds, bytes_len))
}

#[allow(clippy::too_many_arguments)]
fn collect_impact(
    root: &Root,
    raw_path: Option<&str>,
    query: Option<&str>,
    include: Option<&str>,
    max_depth: usize,
    max_nodes: usize,
    all: bool,
) -> Result<ImpactResult, FsError> {
    use std::collections::HashSet;
    let mut raw_bytes = 0usize;

    let explicit_file = match raw_path {
        Some(p) if p != "." => {
            let r = root.resolve_read(p).map_err(|e| e.fb("read"))?;
            let md = fs::metadata(&r).map_err(|e| FsError::io(format!("cannot read \"{p}\""), e).fb("read"))?;
            if md.is_file() { Some((r, p.to_string())) } else { None }
        }
        _ => None,
    };

    let (mode, target_label, seeds, scope_dir): (&'static str, String, Vec<String>, PathBuf) =
        if let Some((file_path, raw_p)) = explicit_file {
            if let Some(q) = query {
                ("symbol", q.to_string(), vec![q.to_string()], root.cwd.clone())
            } else {
                let (s, b) = extract_file_seeds(&file_path, &raw_p)?;
                raw_bytes = raw_bytes.saturating_add(b);
                ("file", root.display(&file_path), s, root.cwd.clone())
            }
        } else if let Some(q) = query {
            if raw_path.is_none() {
                if let Some(file_path) = root.resolve_read(q).ok().filter(|p| p.is_file()) {
                    let (s, b) = extract_file_seeds(&file_path, q)?;
                    raw_bytes = raw_bytes.saturating_add(b);
                    ("file", root.display(&file_path), s, root.cwd.clone())
                } else {
                    ("symbol", q.to_string(), vec![q.to_string()], root.cwd.clone())
                }
            } else {
                let sc = root.resolve_read(raw_path.unwrap_or(".")).map_err(|e| e.fb("grep"))?;
                ("symbol", q.to_string(), vec![q.to_string()], sc)
            }
        } else {
            return Err(FsError::arg("impact requires a symbol pattern or a file path"));
        };

    let cache_dirs: Vec<String> = if all {
        Vec::new()
    } else {
        fs::read_dir(&scope_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                (p.is_dir() && p.join("CACHEDIR.TAG").is_file())
                    .then(|| format!("{}/", e.file_name().to_string_lossy()))
            })
            .collect()
    };
    let (buckets, _skipped) = walk_files(&scope_dir, all, Vec::new, |acc, p, _| {
        if !lang_for(p).is_some_and(is_code_ref_lang) {
            return;
        }
        if !cache_dirs.is_empty() {
            let rel = p.strip_prefix(&scope_dir).unwrap_or(p).to_string_lossy().replace('\\', "/");
            if cache_dirs.iter().any(|c| rel.starts_with(c)) {
                return;
            }
        }
        acc.push(p.to_path_buf());
    });
    let mut files: Vec<PathBuf> = buckets.into_iter().flatten().collect();
    if let Some(inc) = include {
        filter_paths_by_include(&mut files, &scope_dir, inc)?;
    }
    let scanned_files = files.len();
    let threads = if files.len() <= 8 { 1 } else { fs_threads().min(files.len()) };

    // Read eligible source files ONCE across all BFS hops (zero repeated disk I/O per hop).
    struct CachedFile {
        lang: &'static str,
        disp: String,
        bytes: Vec<u8>,
        is_utf16: bool,
    }
    let load_one = |path: &Path| -> Option<CachedFile> {
        let lang = lang_for(path)?;
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_GREP_FILE_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let is_utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
        if !is_utf16 && bytes.iter().take(8192).any(|&b| b == 0) {
            return None;
        }
        Some(CachedFile {
            lang,
            disp: root.display(path),
            bytes,
            is_utf16,
        })
    };
    let cached: Vec<CachedFile> = if threads <= 1 {
        files.iter().filter_map(|p| load_one(p)).collect()
    } else {
        let chunk = files.len().div_ceil(threads);
        let load_ref = &load_one;
        std::thread::scope(|s| {
            let handles: Vec<_> = files
                .chunks(chunk)
                .map(|slice| {
                    s.spawn(move || slice.iter().filter_map(|p| load_ref(p)).collect::<Vec<_>>())
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).flatten().collect()
        })
    };
    for cf in &cached {
        raw_bytes = raw_bytes.saturating_add(cf.bytes.len());
    }

    let mut edges_map: HashMap<String, Vec<ImpactEdge>> = HashMap::new();
    let mut seen_syms: HashSet<String> = seeds.iter().cloned().collect();
    let mut frontier: Vec<String> = seeds.clone();

    for _hop in 1..=max_depth {
        frontier.truncate(MAX_FRONTIER_WIDTH);
        if frontier.is_empty() {
            break;
        }
        let frontier_ref = &frontier;
        let scan_cached = |cf: &CachedFile| -> Vec<(String, ImpactEdge)> {
            let matched: Vec<&str> = frontier_ref
                .iter()
                .map(String::as_str)
                .filter(|n| cf.is_utf16 || contains_exact_bytes(&cf.bytes, n.as_bytes()))
                .collect();
            if matched.is_empty() {
                return Vec::new();
            }
            let text = decode_text(&cf.bytes);
            let lines: Vec<&str> = text.lines().collect();
            let syms = extract_symbols(cf.lang, &text);
            let mut local: Vec<(String, ImpactEdge)> = Vec::new();
            let mut seen_local: HashSet<(String, String)> = HashSet::new();

            for needle in matched {
                let mut in_bc = false;
                for (idx, line) in lines.iter().enumerate() {
                    let line_no = idx + 1;
                    if !line_has_code_ident(cf.lang, line, needle, &mut in_bc) {
                        continue;
                    }
                    if syms.iter().any(|s| s.start == line_no && s.name == needle) {
                        continue;
                    }
                    let enc_idx = syms
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| {
                            s.start <= line_no
                                && line_no <= s.end
                                && !matches!(s.kind, "mod" | "impl")
                        })
                        .min_by_key(|(_, s)| (s.end.saturating_sub(s.start), s.start))
                        .map(|(i, _)| i);
                    let caller = match enc_idx {
                        Some(i) if syms[i].name == needle => continue,
                        Some(i) => syms[i].name.clone(),
                        None => "(top-level)".to_string(),
                    };
                    if !seen_local.insert((needle.to_string(), caller.clone())) {
                        continue;
                    }
                    let is_test = is_test_caller(cf.lang, &cf.disp, &syms, enc_idx, &lines);
                    local.push((
                        needle.to_string(),
                        ImpactEdge {
                            caller,
                            path: cf.disp.clone(),
                            line: line_no,
                            is_test,
                        },
                    ));
                }
            }
            local
        };

        let mut hop_edges: Vec<(String, ImpactEdge)> = Vec::new();
        if threads <= 1 || cached.len() <= 8 {
            for cf in &cached {
                hop_edges.append(&mut scan_cached(cf));
            }
        } else {
            let chunk = cached.len().div_ceil(threads);
            let scan_ref = &scan_cached;
            let parts: Vec<Vec<(String, ImpactEdge)>> = std::thread::scope(|s| {
                let handles: Vec<_> = cached
                    .chunks(chunk)
                    .map(|slice| {
                        s.spawn(move || {
                            let mut acc = Vec::new();
                            for cf in slice {
                                acc.append(&mut scan_ref(cf));
                            }
                            acc
                        })
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            for mut e in parts {
                hop_edges.append(&mut e);
            }
        }

        let mut next_frontier: Vec<String> = Vec::new();
        for (callee, edge) in hop_edges {
            if !edge.is_test && edge.caller != "(top-level)" && seen_syms.insert(edge.caller.clone()) {
                next_frontier.push(edge.caller.clone());
            }
            edges_map.entry(callee).or_default().push(edge);
        }
        frontier = next_frontier;
    }

    let (nodes, truncated) = compute_impact_bfs(&seeds, &edges_map, max_depth, max_nodes);
    let mut affected_files: Vec<String> = Vec::new();
    for n in &nodes {
        push_unique(&mut affected_files, n.path.clone());
    }
    affected_files.sort();

    Ok(ImpactResult {
        mode,
        target: target_label,
        seeds,
        depth: max_depth,
        scanned_files,
        raw_bytes,
        affected_files,
        nodes,
        truncated,
    })
}

fn render_impact(r: &ImpactResult) -> String {
    let test_nodes: Vec<&ImpactNode> = r.nodes.iter().filter(|n| n.is_test).collect();
    if r.nodes.is_empty() {
        return format!(
            "impact({}, depth<={}): no callers found across {} files",
            r.target, r.depth, r.scanned_files
        );
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "impact({}, depth<={}): {} caller(s) across {} file(s), {} affected test(s)",
        r.target,
        r.depth,
        r.nodes.len(),
        r.affected_files.len(),
        test_nodes.len()
    );
    if !test_nodes.is_empty() {
        let _ = writeln!(out, "affected tests:");
        for t in &test_nodes {
            let _ = writeln!(out, "  [hop {}] {}:{} {} (via {})", t.depth, t.path, t.line, t.caller, t.via);
        }
    }
    let _ = writeln!(out, "callers:");
    for n in &r.nodes {
        let tag = if n.is_test { " [test]" } else { "" };
        let _ = writeln!(out, "  [hop {}] {}:{} {}{} (via {})", n.depth, n.path, n.line, n.caller, tag, n.via);
    }
    if r.truncated {
        let _ = writeln!(
            out,
            "[qx] capped at {} callers; raise --limit/max_results or lower --depth",
            r.nodes.len()
        );
    }
    out.trim_end().to_string()
}

fn impact_json(r: &ImpactResult, duration_ms: Option<u64>) -> Value {
    let to_val = |n: &ImpactNode| {
        json!({
            "depth": n.depth,
            "caller": n.caller,
            "path": n.path,
            "line": n.line,
            "via": n.via,
            "is_test": n.is_test,
        })
    };
    let nodes_json: Vec<Value> = r.nodes.iter().map(to_val).collect();
    let tests_json: Vec<Value> = r.nodes.iter().filter(|n| n.is_test).map(to_val).collect();
    let mut obj = json!({
        "op": "impact",
        "mode": r.mode,
        "target": r.target,
        "seeds": r.seeds,
        "depth": r.depth,
        "scanned_files": r.scanned_files,
        "files": r.affected_files.len(),
        "affected_files": r.affected_files,
        "count": r.nodes.len(),
        "affected_tests": tests_json,
        "nodes": nodes_json,
        "truncated": r.truncated,
    });
    if let (Some(ms), Value::Object(map)) = (duration_ms, &mut obj) {
        map.insert("duration_ms".to_string(), json!(ms));
    }
    obj
}

// ------------------------------------------------------------------ braced langs

struct LineBraces {
    opens: usize,
    closes: usize,
    saw_semi: bool,
}

fn scan_brace_line(lang: &str, line: &str, in_block_comment: &mut bool) -> LineBraces {
    let b = line.as_bytes();
    let n = b.len();
    let (mut i, mut opens, mut closes, mut saw_semi) = (0, 0, 0, false);
    let ps = lang == "powershell";
    let rust = lang == "rust";
    let go = lang == "go";
    while i < n {
        if *in_block_comment {
            let ends_comment = i + 1 < n
                && ((ps && b[i] == b'#' && b[i + 1] == b'>') || (!ps && b[i] == b'*' && b[i + 1] == b'/'));
            if ends_comment {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let c = b[i];
        if ps && c == b'#' {
            break;
        }
        if ps && i + 1 < n && c == b'<' && b[i + 1] == b'#' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if !ps && i + 1 < n && c == b'/' && b[i + 1] == b'/' {
            break;
        }
        if !ps && i + 1 < n && c == b'/' && b[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if c == b'"' {
            i += 1;
            while i < n {
                if b[i] == b'\\' && !ps {
                    i += 2;
                } else if b[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if c == b'`' && !ps {
            i += 1;
            while i < n {
                if b[i] == b'\\' && !go {
                    i += 2;
                } else if b[i] == b'`' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if c == b'\'' {
            if rust {
                if i + 1 < n && b[i + 1] == b'\\' {
                    i += 2;
                    while i < n && b[i] != b'\'' {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    continue;
                }
                if i + 2 < n && b[i + 2] == b'\'' {
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            i += 1;
            while i < n {
                if b[i] == b'\\' && !ps {
                    i += 2;
                } else if b[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        match c {
            b'{' => opens += 1,
            b'}' => closes += 1,
            b';' if opens == 0 => saw_semi = true,
            _ => {}
        }
        i += 1;
    }
    LineBraces { opens, closes, saw_semi }
}

struct OpenBlock {
    sym_idx: usize,
    close_depth: usize,
    is_container: bool,
}

fn extract_braced(lang: &str, lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut blocks: Vec<OpenBlock> = Vec::new();
    let mut pending: Option<(usize, usize, bool)> = None;
    let mut fn_end_depth: Option<usize> = None;
    let mut depth = 0usize;
    let mut in_block_comment = false;

    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let depth_before = depth;
        let was_in_comment = in_block_comment;
        let lb = scan_brace_line(lang, line, &mut in_block_comment);
        let depth_after = depth_before + lb.opens - lb.closes.min(depth_before + lb.opens);

        if !was_in_comment && fn_end_depth.is_none() {
            if let Some((sym_idx, start_depth, is_container)) = pending {
                if lb.opens > 0 {
                    pending = None;
                    if depth_after <= start_depth {
                        syms[sym_idx].end = line_no;
                    } else {
                        blocks.push(OpenBlock { sym_idx, close_depth: start_depth, is_container });
                        if !is_container {
                            fn_end_depth = Some(start_depth);
                        }
                    }
                } else if lb.saw_semi {
                    pending = None;
                    syms[sym_idx].end = line_no;
                }
            } else {
                let in_class_like = blocks.last().is_some_and(|b| b.is_container);
                if let Some((kind, name, is_container, may_have_body)) = match_braced_decl(lang, line.trim(), depth_before, in_class_like) {
                    let sig = collect_signature(lines, idx, lang);
                    let sym_idx = syms.len();
                    syms.push(Symbol {
                        start: line_no,
                        end: line_no,
                        depth: blocks.len(),
                        kind,
                        name,
                        signature: sig,
                    });
                    if may_have_body {
                        if lb.opens > 0 {
                            if depth_after <= depth_before {
                                syms[sym_idx].end = line_no;
                            } else {
                                blocks.push(OpenBlock { sym_idx, close_depth: depth_before, is_container });
                                if !is_container {
                                    fn_end_depth = Some(depth_before);
                                }
                            }
                        } else if !lb.saw_semi {
                            pending = Some((sym_idx, depth_before, is_container));
                        }
                    }
                }
            }
        }

        depth = depth_after;
        if fn_end_depth.is_some_and(|t| depth <= t) {
            fn_end_depth = None;
        }
        while let Some(top) = blocks.last() {
            if depth <= top.close_depth {
                let b = blocks.pop().unwrap();
                syms[b.sym_idx].end = line_no;
            } else {
                break;
            }
        }
    }
    let last = lines.len().max(1);
    for b in blocks {
        syms[b.sym_idx].end = last;
    }
    syms
}

fn match_braced_decl(
    lang: &str,
    trimmed: &str,
    depth: usize,
    in_container: bool,
) -> Option<(&'static str, String, bool, bool)> {
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
        || trimmed.starts_with('@')
    {
        return None;
    }
    match lang {
        "rust" => match_rust(trimmed, depth),
        "typescript" | "javascript" => match_ts_js(trimmed, depth, in_container),
        "go" => match_go(trimmed, depth),
        "powershell" => match_ps(trimmed),
        _ => match_c_family(trimmed, depth, in_container),
    }
}

fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    if !rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
        Some(rest.trim_start())
    } else {
        None
    }
}

fn ident_prefix(s: &str) -> Option<String> {
    let end = s
        .char_indices()
        .take_while(|(_, c)| c.is_alphanumeric() || matches!(c, '_' | '-' | '$'))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    (end > 0).then(|| s[..end].to_string())
}

fn match_rust(t: &str, depth: usize) -> Option<(&'static str, String, bool, bool)> {
    let mut s = t;
    if let Some(after_pub) = strip_word(s, "pub") {
        s = after_pub
            .strip_prefix('(')
            .and_then(|ap| ap.split_once(')').map(|(_, rest)| rest.trim_start()))
            .unwrap_or(after_pub);
    }
    for kw in ["default", "unsafe", "async", "const"] {
        if kw == "const" && strip_word(s, "const").is_some_and(|r| !r.starts_with("fn") && !r.starts_with("unsafe")) {
            break;
        }
        if let Some(rest) = strip_word(s, kw) {
            s = rest;
        }
    }
    if let Some(after_ext) = strip_word(s, "extern") {
        s = after_ext
            .strip_prefix('"')
            .and_then(|q| q.split_once('"').map(|(_, rest)| rest.trim_start()))
            .unwrap_or(after_ext);
    }
    if let Some(r) = strip_word(s, "fn") {
        return Some(("fn", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "struct") {
        return Some(("struct", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "enum") {
        return Some(("enum", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "trait") {
        return Some(("trait", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "impl") {
        let name = r.split('{').next().unwrap_or(r).trim().to_string();
        return (!name.is_empty()).then_some(("impl", name, true, true));
    }
    if let Some(r) = strip_word(s, "mod") {
        return Some(("mod", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "macro_rules!") {
        return Some(("macro", ident_prefix(r.trim_start())?, false, true));
    }
    if let Some(r) = strip_word(s, "type") {
        return Some(("type", ident_prefix(r)?, false, false));
    }
    if depth == 0 {
        if let Some(r) = strip_word(s, "const") {
            return Some(("const", ident_prefix(r)?, false, false));
        }
        if let Some(r) = strip_word(s, "static") {
            let r = strip_word(r, "mut").unwrap_or(r);
            return Some(("static", ident_prefix(r)?, false, false));
        }
    }
    None
}

fn match_ts_js(t: &str, depth: usize, in_container: bool) -> Option<(&'static str, String, bool, bool)> {
    let mut s = t;
    for kw in [
        "export", "default", "declare", "abstract", "async", "public", "private", "protected", "readonly", "static",
        "override",
    ] {
        if let Some(rest) = strip_word(s, kw) {
            s = rest;
        }
    }
    if let Some(r) = strip_word(s, "function") {
        let r = r.strip_prefix('*').unwrap_or(r).trim_start();
        return Some(("fn", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "class") {
        return Some(("class", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "interface") {
        return Some(("interface", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "namespace") {
        return Some(("namespace", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "enum") {
        return Some(("enum", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "type") {
        return Some(("type", ident_prefix(r)?, false, false));
    }
    if depth == 0 {
        for kw in ["const", "let", "var"] {
            if let Some(r) = strip_word(s, kw) {
                let name = ident_prefix(r)?;
                if r.contains("=>") || r.contains("function") {
                    return Some(("fn", name, false, true));
                }
            }
        }
    }
    if in_container {
        let s = strip_word(s, "get")
            .or_else(|| strip_word(s, "set"))
            .filter(|rest| rest.chars().next().is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$')))
            .unwrap_or(s);
        let name = ident_prefix(s)?;
        if !matches!(
            name.as_str(),
            "if" | "for" | "while" | "switch" | "catch" | "return" | "new" | "throw" | "else" | "try" | "finally"
        ) && s[name.len()..].trim_start().starts_with(['(', '<'])
            && t.contains('{')
        {
            return Some(("method", name, false, true));
        }
    }
    None
}

fn match_go(t: &str, depth: usize) -> Option<(&'static str, String, bool, bool)> {
    if let Some(r) = strip_word(t, "func") {
        let after_recv = if let Some(rest) = r.strip_prefix('(') {
            rest.split_once(')')?.1.trim_start()
        } else {
            r
        };
        return Some(("fn", ident_prefix(after_recv)?, false, true));
    }
    if depth == 0 {
        return strip_word(t, "type").and_then(|r| Some(("type", ident_prefix(r)?, false, true)));
    }
    None
}

fn match_ps(t: &str) -> Option<(&'static str, String, bool, bool)> {
    let low = t.to_ascii_lowercase();
    for (kw, kind, is_c) in [
        ("function", "fn", false),
        ("filter", "fn", false),
        ("class", "class", true),
        ("enum", "enum", false),
    ] {
        if let Some(rest) = strip_word(&low, kw) {
            let offset = low.len() - rest.len();
            let name = ident_prefix(&t[offset..])?;
            return Some((kind, name, is_c, true));
        }
    }
    None
}

fn match_c_family(t: &str, depth: usize, in_container: bool) -> Option<(&'static str, String, bool, bool)> {
    let mut s = t;
    for kw in [
        "public", "private", "protected", "internal", "static", "final", "abstract", "virtual", "override", "async",
        "extern", "inline", "constexpr", "sealed", "partial", "export", "open", "data",
    ] {
        if let Some(rest) = strip_word(s, kw) {
            s = rest;
        }
    }
    for (kw, kind, is_c) in [
        ("namespace", "namespace", true),
        ("class", "class", true),
        ("struct", "struct", true),
        ("interface", "interface", true),
        ("protocol", "protocol", true),
        ("trait", "trait", true),
        ("record", "record", true),
        ("enum", "enum", false),
        ("fun", "fn", false),
        ("func", "fn", false),
    ] {
        if let Some(r) = strip_word(s, kw) {
            return Some((kind, ident_prefix(r)?, is_c, true));
        }
    }
    if (depth == 0 || in_container) && t.contains('(') && t.ends_with('{') && !t.contains('=') {
        let before = t.split('(').next()?.trim_end();
        let name = before.rsplit(|c: char| !c.is_alphanumeric() && c != '_' && c != '~').next()?;
        if !name.is_empty()
            && !matches!(
                name,
                "if" | "for" | "while" | "switch" | "catch" | "else" | "do" | "try" | "lock" | "using" | "synchronized" | "return"
            )
        {
            return Some(("fn", name.to_string(), false, true));
        }
    }
    None
}

fn collect_signature(lines: &[&str], start_idx: usize, lang: &str) -> String {
    let mut raw = String::new();
    for line in lines.iter().skip(start_idx).take(8) {
        let t = line.trim();
        let cut = if lang == "powershell" {
            t.split('#').next().unwrap_or(t)
        } else {
            t.split("//").next().unwrap_or(t)
        }
        .trim();
        if !raw.is_empty() && !cut.is_empty() {
            raw.push(' ');
        }
        if let Some(before) = cut.split('{').next() {
            raw.push_str(before.trim_end());
            if cut.contains('{') || cut.ends_with(';') {
                break;
            }
        }
    }
    let cleaned = raw
        .trim_end_matches(['{', ';', ' '])
        .trim_end_matches("=>")
        .trim()
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(", )", ")")
        .replace(",)", ")");
    if cleaned.len() > MAX_SIG_CHARS {
        let mut end = MAX_SIG_CHARS - 3;
        while !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &cleaned[..end])
    } else {
        cleaned
    }
}

// ------------------------------------------------------------ non-braced langs

fn extract_python(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut indents: Vec<usize> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        let (kind, rest) = if let Some(r) = strip_word(trimmed, "class") {
            ("class", r)
        } else if let Some(r) = strip_word(trimmed, "def") {
            ("fn", r)
        } else if let Some(r) = strip_word(trimmed, "async").and_then(|r| strip_word(r, "def")) {
            ("fn", r)
        } else {
            continue;
        };
        let Some(name) = ident_prefix(rest) else {
            continue;
        };
        while indents.last().is_some_and(|&prev| indent <= prev) {
            indents.pop();
        }
        let depth = indents.len();
        indents.push(indent);
        let mut end = i + 1;
        for (j, next) in lines.iter().enumerate().skip(i + 1) {
            let nt = next.trim_start();
            if nt.is_empty() || nt.starts_with('#') {
                continue;
            }
            if next.len() - nt.len() <= indent {
                break;
            }
            end = j + 1;
        }
        let mut sig = String::new();
        for l in lines.iter().skip(i).take(6) {
            let t = l.trim();
            if !sig.is_empty() {
                sig.push(' ');
            }
            sig.push_str(t);
            if t.ends_with(':') {
                break;
            }
        }
        let sig = sig.trim_end_matches(':').trim().to_string();
        syms.push(Symbol {
            start: i + 1,
            end,
            depth,
            kind,
            name,
            signature: sig,
        });
    }
    syms
}

fn extract_markdown(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut fence: Option<u8> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            let ch = t.as_bytes()[0];
            fence = if fence == Some(ch) { None } else if fence.is_none() { Some(ch) } else { fence };
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let hashes = t.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && t.as_bytes().get(hashes) == Some(&b' ') {
            let title = t[hashes + 1..].trim().to_string();
            if let Some(prev) = syms.last_mut() {
                prev.end = i;
            }
            syms.push(Symbol {
                start: i + 1,
                end: lines.len(),
                depth: hashes - 1,
                kind: "heading",
                name: title,
                signature: t.trim().to_string(),
            });
        }
    }
    syms
}

fn extract_toml(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') && !t.starts_with("[[#") {
            let inner = t.trim_matches(['[', ']']).trim();
            if inner.is_empty() {
                continue;
            }
            if let Some(prev) = syms.last_mut() {
                prev.end = i;
            }
            let depth = usize::from(inner.contains('.'));
            syms.push(Symbol {
                start: i + 1,
                end: lines.len(),
                depth,
                kind: "section",
                name: inner.to_string(),
                signature: t.to_string(),
            });
        }
    }
    syms
}

fn extract_yaml(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() || line.starts_with([' ', '\t', '#', '-', '.']) {
            continue;
        }
        if let Some((key, _)) = line.split_once(':') {
            let key = key.trim().trim_matches(['"', '\'']);
            if key.is_empty() {
                continue;
            }
            if let Some(prev) = syms.last_mut() {
                prev.end = i;
            }
            syms.push(Symbol {
                start: i + 1,
                end: lines.len(),
                depth: 0,
                kind: "key",
                name: key.to_string(),
                signature: key.to_string(),
            });
        }
    }
    syms
}

fn extract_json(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut depth = 0usize;
    let mut in_comment = false;
    for (i, line) in lines.iter().enumerate() {
        let before = depth;
        if before == 1 {
            if let Some((key, after)) = line
                .trim_start()
                .strip_prefix('"')
                .and_then(|rest| rest.split_once('"'))
                .filter(|(_, after)| after.trim_start().starts_with(':'))
            {
                let _ = after;
                if let Some(prev) = syms.last_mut() {
                    prev.end = i;
                }
                syms.push(Symbol {
                    start: i + 1,
                    end: i + 1,
                    depth: 0,
                    kind: "key",
                    name: key.to_string(),
                    signature: key.to_string(),
                });
            }
        }
        let lb = scan_brace_line("json", line, &mut in_comment);
        depth = before + lb.opens - lb.closes.min(before + lb.opens);
    }
    if let Some(last) = syms.last_mut() {
        last.end = lines.len().saturating_sub(1).max(last.start);
    }
    syms
}
