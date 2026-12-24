//! `diff_symbols`: which declarations a git diff touched.

use super::*;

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

pub(super) struct TouchedSymbol {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) kind: &'static str,
    pub(super) name: String,
    pub(super) signature: String,
    pub(super) added: usize,
    pub(super) removed: usize,
}

pub(super) struct DiffFileSummary {
    pub(super) path: String,
    pub(super) deleted: bool,
    pub(super) added: usize,
    pub(super) removed: usize,
    pub(super) symbols: Vec<TouchedSymbol>,
    pub(super) top_level_changes: usize,
}

pub(super) struct DiffSymbolsResult {
    pub(super) rev: String,
    pub(super) raw_diff_bytes: usize,
    pub(super) total_added: usize,
    pub(super) total_removed: usize,
    pub(super) total_symbols: usize,
    pub(super) files: Vec<DiffFileSummary>,
}

pub(super) fn validate_diff_rev(rev: &str) -> Result<(), FsError> {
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

pub(in crate::fsops) fn diff_symbols(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let rev = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = rev {
        validate_diff_rev(r)?;
    }
    let scope = path_arg(args).map(str::trim).filter(|s| !s.is_empty() && *s != ".");
    let res = collect_diff_symbols(&root.cwd, rev, scope)?;
    let text = render_diff_symbols(&res);
    let structured = diff_symbols_json(&res);
    Ok(Reply { text, structured, raw: res.raw_diff_bytes, ..Reply::default() })
}

pub(super) fn run_git_capture(cwd: &Path, args: &[&str]) -> Result<String, FsError> {
    let mut c = crate::resolve::git_cmd(cwd);
    c.args(args);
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

pub(super) fn collect_diff_symbols(
    cwd: &Path,
    rev: Option<&str>,
    scope: Option<&str>,
) -> Result<DiffSymbolsResult, FsError> {
    // Pure-Rust repo root lookup avoids a ~60 ms `git rev-parse --show-toplevel` spawn; fall back
    // to git only when `GIT_DIR` or an unusual worktree layout hides `.git` from ancestor walk.
    let git_root = match super::search::find_repo_top(cwd) {
        Some(r) => r,
        None => PathBuf::from(run_git_capture(cwd, &["rev-parse", "--show-toplevel"])?.trim()),
    };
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
        let syms = read_source(&full)
            .map(|(lang, bytes)| extract_symbols(lang, &decode_text(&bytes)))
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

pub(super) fn parse_hunk_new_range(rest: &str) -> Option<(usize, usize)> {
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

pub(super) fn render_diff_symbols(r: &DiffSymbolsResult) -> String {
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

pub(super) fn diff_symbols_json(r: &DiffSymbolsResult) -> Value {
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
    json!({
        "op": "diff_symbols",
        "rev": r.rev,
        "files": r.files.len(),
        "count": r.total_symbols,
        "added": r.total_added,
        "removed": r.total_removed,
        "bytes": r.raw_diff_bytes,
        "items": items,
    })
}
