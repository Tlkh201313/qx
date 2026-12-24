//! `impact`: who calls a symbol, and who calls those.

use super::*;

pub(super) const DEFAULT_IMPACT_DEPTH: usize = 2;
pub(super) const MAX_IMPACT_DEPTH: usize = 5;
pub(super) const DEFAULT_IMPACT_LIMIT: usize = 60;
pub(super) const MAX_IMPACT_LIMIT: usize = 200;
pub(super) const TOP_LEVEL: &str = "(top-level)";

/// `caller` at `path:line` references `via`, `depth` hops from a seed.
#[derive(Clone, Debug)]
pub(crate) struct ImpactNode {
    pub depth: usize,
    pub caller: String,
    pub path: String,
    pub line: usize,
    pub via: String,
    pub is_test: bool,
}

pub(super) struct ImpactResult {
    pub(super) mode: &'static str,
    pub(super) target: String,
    pub(super) seeds: Vec<String>,
    pub(super) depth: usize,
    pub(super) scanned_files: usize,
    pub(super) nodes: Vec<ImpactNode>,
    pub(super) truncated: bool,
    pub(super) failed: bool,
}

/// Breadth-first caller expansion from `seeds`; `callers_of(frontier)` returns the callers of
/// those names. Each `(caller, path)` appears once and seeds never do. Tests and top-level code
/// are reported but not expanded, and a name is expanded once, so cycles end. Each level is sorted
/// tests first, then by path and line, before the `max_nodes` cap cuts it.
pub(crate) fn compute_impact_bfs(
    seeds: &[String],
    max_depth: usize,
    max_nodes: usize,
    mut callers_of: impl FnMut(&[String]) -> Vec<ImpactNode>,
) -> (Vec<ImpactNode>, bool) {
    use std::collections::HashSet;
    let mut expanded: HashSet<String> = seeds.iter().cloned().collect();
    let mut frontier: Vec<String> = expanded.iter().cloned().collect();
    frontier.sort();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut nodes: Vec<ImpactNode> = Vec::new();
    for depth in 1..=max_depth {
        if frontier.is_empty() {
            break;
        }
        let mut level: Vec<ImpactNode> = callers_of(&frontier)
            .into_iter()
            .filter(|n| !seeds.contains(&n.caller) && seen.insert((n.caller.clone(), n.path.clone())))
            .map(|n| ImpactNode { depth, ..n })
            .collect();
        level.sort_by(|a, b| {
            b.is_test
                .cmp(&a.is_test)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.caller.cmp(&b.caller))
        });
        let room = max_nodes.saturating_sub(nodes.len());
        if level.len() > room {
            level.truncate(room);
            nodes.append(&mut level);
            return (nodes, true);
        }
        frontier = level
            .iter()
            .filter(|n| !n.is_test && n.caller != TOP_LEVEL && expanded.insert(n.caller.clone()))
            .map(|n| n.caller.clone())
            .collect();
        frontier.sort();
        nodes.append(&mut level);
    }
    (nodes, false)
}

pub(in crate::fsops) fn impact(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let path = path_arg(args).map(str::trim).filter(|s| !s.is_empty());
    let (target, scope) = match opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => (p, path),
        None => match path {
            Some(p) if root.resolve_read(p).is_ok_and(|r| r.is_file()) => (p, None),
            _ => return Err(FsError::arg("impact needs pattern (a symbol or file) or path (a file)")),
        },
    };
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let depth = usize_arg(args, "limit", DEFAULT_IMPACT_DEPTH, 1, MAX_IMPACT_DEPTH)?;
    let max_nodes = usize_arg(args, "max_results", DEFAULT_IMPACT_LIMIT, 1, MAX_IMPACT_LIMIT)?;
    let res = collect_impact(root, target, scope, include, depth, max_nodes, bool_arg(args, "all", false))?;
    Ok(Reply { text: render_impact(&res), structured: impact_json(&res), ..Reply::default() })
}

pub(super) fn is_test_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    let file = low.rsplit('/').next().unwrap_or(&low);
    low.starts_with("tests/")
        || low.contains("/tests/")
        || file.starts_with("test_")
        || [".test.", ".spec.", "_test."].iter().any(|m| file.contains(m))
}

/// True when the symbol `enc` of `syms` (or the file at `path`) is test code: a test file,
/// a `test_*`/`*_test` name, or in Rust a `#[test]`-style attribute or a `mod tests` around it.
pub(super) fn is_test_code(lang: &str, path: &str, syms: &[Symbol], enc: Option<usize>, lines: &[&str]) -> bool {
    if is_test_path(path) {
        return true;
    }
    let Some(sym) = enc.map(|i| &syms[i]) else {
        return false;
    };
    let low = sym.name.to_ascii_lowercase();
    if low.starts_with("test_") || low.ends_with("_test") || low == "tests" {
        return true;
    }
    lang == "rust"
        && (lines.get(sym.start.saturating_sub(4)..sym.start.saturating_sub(1)).unwrap_or(&[]).iter().any(|l| {
            let t = l.trim();
            t.starts_with("#[test") || t.starts_with("#[cfg(test") || t.contains("::test]") || t.contains("::test(")
        }) || syms.iter().any(|m| {
            m.kind == "mod" && m.name.eq_ignore_ascii_case("tests") && m.start <= sym.start && sym.end <= m.end
        }))
}

pub(super) fn collect_impact(
    root: &Root,
    target: &str,
    scope: Option<&str>,
    include: Option<&str>,
    max_depth: usize,
    max_nodes: usize,
    all: bool,
) -> Result<ImpactResult, FsError> {
    // Without a scope, `target` may name a file whose symbols seed the walk.
    let file = if scope.is_none() { root.resolve_read(target).ok().filter(|p| p.is_file()) } else { None };
    let (mode, label, seeds) = match file {
        Some(file) => {
            let (text, _) = read_text_for_context(&file, target)?;
            let lang = lang_for(&file).ok_or_else(|| {
                FsError::new("FS_UNSUPPORTED", format!("no outline grammar for \"{target}\" to seed impact")).fb("read")
            })?;
            let syms = extract_symbols(lang, &text);
            let lines: Vec<&str> = text.lines().collect();
            let disp = root.display(&file);
            // Test symbols seed only an all-test file, so the file's own tests stay callers.
            let (mut seeds, mut tests) = (Vec::new(), Vec::new());
            for (i, s) in syms.iter().enumerate() {
                if s.name.is_empty() || matches!(s.kind, "mod" | "impl") {
                    continue;
                }
                let bucket = if is_test_code(lang, &disp, &syms, Some(i), &lines) { &mut tests } else { &mut seeds };
                push_unique(bucket, s.name.clone());
            }
            if seeds.is_empty() {
                seeds = tests;
            }
            ("file", disp, seeds)
        }
        None => ("symbol", target.to_string(), vec![target.to_string()]),
    };
    let scope_raw = scope.unwrap_or(".");
    let scope = root.resolve_read(scope_raw).map_err(|e| e.fb("grep"))?;
    let md = fs::metadata(&scope).map_err(|e| FsError::io(format!("cannot read \"{scope_raw}\""), e).fb("grep"))?;
    let files = source_files(root, &scope, md.is_file(), include, all, is_code_lang)?;
    let mut failed = false;
    let (nodes, truncated) = compute_impact_bfs(&seeds, max_depth, max_nodes, |frontier| {
        let needles: Vec<&str> = frontier.iter().map(String::as_str).collect();
        let (_, hits, lost) = scan_refs(root, &files, &needles, true);
        failed |= lost;
        hits.into_iter()
            .filter(|h| !h.is_def)
            .filter_map(|h| {
                let via = needles[h.needle];
                let caller = match h.enclosing {
                    Some(c) if !h.enclosing_is_scope => c,
                    _ => TOP_LEVEL.to_string(),
                };
                (caller != via).then(|| ImpactNode {
                    depth: 0,
                    caller,
                    path: h.path,
                    line: h.line,
                    via: via.to_string(),
                    is_test: h.in_test,
                })
            })
            .collect()
    });
    Ok(ImpactResult {
        mode,
        target: label,
        seeds,
        depth: max_depth,
        scanned_files: files.len(),
        nodes,
        truncated,
        failed,
    })
}

pub(super) fn render_impact(r: &ImpactResult) -> String {
    let what = if r.mode == "file" { format!("{} ({} symbols)", r.target, r.seeds.len()) } else { r.target.clone() };
    if r.nodes.is_empty() {
        let none = format!("impact {what} (depth {}): no callers across {} files", r.depth, r.scanned_files);
        return note_failed(none, r.failed);
    }
    let files: std::collections::HashSet<&str> = r.nodes.iter().map(|n| n.path.as_str()).collect();
    let tests = r.nodes.iter().filter(|n| n.is_test).count();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "impact {what} (depth {}): {} caller(s) in {} file(s), {tests} test(s); [hop] path:line caller (via callee)",
        r.depth,
        r.nodes.len(),
        files.len()
    );
    for (label, want_test) in [("tests:", true), ("callers:", false)] {
        let mut group = r.nodes.iter().filter(|n| n.is_test == want_test).peekable();
        if group.peek().is_none() {
            continue;
        }
        let _ = writeln!(out, "{label}");
        for n in group {
            let _ = writeln!(out, "  [{}] {}:{} {} (via {})", n.depth, n.path, n.line, n.caller, n.via);
        }
    }
    if r.truncated {
        let _ = writeln!(out, "[qx] capped at {} callers; raise max_results (--limit) or lower depth", r.nodes.len());
    }
    note_failed(out.trim_end().to_string(), r.failed)
}

pub(super) fn impact_json(r: &ImpactResult) -> Value {
    let list = |test: bool| -> Vec<Value> {
        r.nodes
            .iter()
            .filter(|n| n.is_test == test)
            .map(|n| json!({ "depth": n.depth, "caller": n.caller, "path": n.path, "line": n.line, "via": n.via }))
            .collect()
    };
    json!({
        "op": "impact",
        "mode": r.mode,
        "target": r.target,
        "seeds": r.seeds,
        "depth": r.depth,
        "files": r.nodes.iter().map(|n| n.path.as_str()).collect::<std::collections::HashSet<_>>().len(),
        "scanned_files": r.scanned_files,
        "count": r.nodes.len(),
        "callers": list(false),
        "affected_tests": list(true),
        "truncated": r.truncated || r.failed,
    })
}
