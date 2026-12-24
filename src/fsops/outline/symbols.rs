//! `symbols`: declarations across the workspace.

use super::*;

pub(super) const DEFAULT_SYMBOLS_LIMIT: usize = 50;
pub(super) const MAX_SYMBOLS_LIMIT: usize = 500;

pub(super) struct SymbolHit {
    pub(super) tier: u8,
    pub(super) path: String,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) kind: &'static str,
    pub(super) name: String,
    pub(super) signature: String,
}

pub(super) struct SymbolsResult {
    pub(super) query: String,
    pub(super) scope: String,
    pub(super) scanned_files: usize,
    pub(super) raw_bytes: usize,
    pub(super) total_matches: usize,
    pub(super) shown: Vec<SymbolHit>,
    pub(super) truncated: bool,
    pub(super) failed: bool,
}

pub(in crate::fsops) fn symbols(root: &Root, args: &Value) -> Result<Reply, FsError> {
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
    let text = render_symbols(&res);
    let structured = json!({
        "op": "symbols",
        "path": res.scope,
        "query": res.query,
        "files": res.scanned_files,
        "count": res.total_matches,
        "shown": res.shown.len(),
        "truncated": res.truncated || res.failed,
        "bytes": res.raw_bytes,
        "symbols": symbols_hits_json(&res.shown),
    });
    Ok(Reply { text, structured, ..Reply::default() })
}

pub(super) fn collect_symbols(
    root: &Root,
    target: &Path,
    raw: &str,
    query: Option<&str>,
    include: Option<&str>,
    limit: usize,
    all: bool,
) -> Result<SymbolsResult, FsError> {
    let md = fs::metadata(target).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("grep"))?;
    let files = source_files(root, target, md.is_file(), include, all, |_| true)?;

    let scanned_files = files.len();
    let q_low = query.map(str::to_ascii_lowercase);
    let q_bytes = q_low.as_deref().map(str::as_bytes);

    let scan_one = |path: &Path| -> (usize, Vec<SymbolHit>) {
        let Some((lang, bytes)) = read_source(path) else {
            return (0, Vec::new());
        };
        let raw_len = bytes.len();
        let is_utf16 = is_utf16(&bytes);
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

    let (raw_bytes, mut hits, failed) = scan_files(&files, scan_one);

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
        failed,
    })
}

pub(super) fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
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

pub(super) fn rank_symbol(s: &Symbol, query: Option<&str>, q_low: Option<&str>) -> Option<u8> {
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

pub(super) fn render_symbols(res: &SymbolsResult) -> String {
    if res.shown.is_empty() {
        let none = if res.query.is_empty() {
            format!("no symbols found under {}", res.scope)
        } else {
            format!("no symbol definitions matching \"{}\" under {}", res.query, res.scope)
        };
        return note_failed(none, res.failed);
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
    note_failed(out.trim_end().to_string(), res.failed)
}

pub(super) fn symbols_hits_json(hits: &[SymbolHit]) -> Vec<Value> {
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
