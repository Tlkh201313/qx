//! Folding pytest failures.

use super::diagnostic::{dedent_run, pytest_frame, pytest_heading};

/// pytest: `=====` banners carry no facts, the failure heading becomes `name:`, the closing counts lose their
/// padding, long-style source context (indented, before a block's `>` line) is noise, and the short summary's
/// `+  where` repeats the `E` lines. Native/short frames and captured output are content and stay.
pub(super) fn fold_pytest(lines: &[&str], keep: &mut [bool], noise: &mut [bool], over: &mut [Option<String>]) {
    let where_text: std::collections::HashSet<&str> = lines
        .iter()
        .filter(|l| l.starts_with("E   "))
        .filter_map(|l| l.strip_prefix('E'))
        .map(str::trim)
        .filter(|r| r.starts_with('+'))
        .collect();
    let mut in_fail = false;
    // Inside a frame block, before its `>` line: the indented lines there are `def` and source context.
    let mut context = false;
    // Failure headings as (line, test key, has an `E` line), and `FAILED nodeid` lines of the short summary.
    let mut heads: Vec<(usize, String, bool)> = Vec::new();
    let mut failed: Vec<(usize, &str)> = Vec::new();
    // Consecutive `>`/`E` lines, re-indented together.
    let mut run: Vec<usize> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim_end();
        if t.starts_with("==") && t.ends_with("==") {
            dedent_run(lines, &mut run, over);
            let title = t.trim_matches('=').trim();
            if ["test session starts", "FAILURES", "ERRORS", "short test summary info"].contains(&title) {
                noise[i] = true;
                in_fail = title == "FAILURES" || title == "ERRORS";
                continue;
            }
            in_fail = false;
            context = false;
            let counts = ["passed", "failed", "error", "skipped", "no tests ran"].iter().any(|k| title.contains(k));
            if counts && (title.contains(|c: char| c.is_ascii_digit()) || title == "no tests ran") {
                over[i] = Some(title.to_string());
            }
            continue;
        }
        if let Some(id) = t.strip_prefix("FAILED ") {
            failed.push((i, id.split(" - ").next().unwrap_or(id)));
        }
        if in_fail && !t.trim().is_empty() {
            let u = t.trim();
            if !l.starts_with(char::is_whitespace) {
                let rest = t.find(".py:").map(|p| t[p + 4..].trim_start_matches(|c: char| c.is_ascii_digit()));
                if pytest_heading(t) {
                    heads.push((i, pytest_key(t.trim_matches('_').trim()), false));
                }
                if pytest_heading(t) || t.chars().all(|c| matches!(c, '_' | ' ')) {
                    context = true;
                } else if pytest_frame(t) {
                    // `file.py:5: in f` is a --tb=short frame whose source line follows: content.
                    context = !rest.is_some_and(|r| r.trim_start_matches(':').trim_start().starts_with("in "));
                } else if t.starts_with("> ") || t.starts_with("---") || t.starts_with("Traceback") {
                    context = false;
                }
                if t.starts_with("E   ") {
                    if let Some(h) = heads.last_mut() {
                        h.2 = true;
                    }
                }
            } else if u.starts_with("File \"") {
                context = false;
                keep[i] = true;
            } else if context || u.chars().all(|c| matches!(c, '^' | '~' | ' ')) {
                noise[i] = true;
            } else {
                // --tb=native/short frames, captured stdout/log text: content.
                keep[i] = true;
            }
            if t.starts_with("> ") || t.starts_with("E   ") || t == "E" {
                run.push(i);
            } else if !noise[i] {
                dedent_run(lines, &mut run, over);
            }
        } else {
            dedent_run(lines, &mut run, over);
        }
        if !l.starts_with('E') && t.trim_start().starts_with('+') && where_text.contains(t.trim()) {
            noise[i] = true;
        }
    }
    dedent_run(lines, &mut run, over);

    // A failure block that was shown carries the node id; its `FAILED` line only repeats the first `E` line.
    // A `FAILED` line whose test has no block here (summary-only, `-rA`) is the only record and stays.
    let mut used = vec![false; heads.len()];
    for (f, id) in failed {
        let key = pytest_key_of_node(id);
        if let Some(h) = (0..heads.len()).find(|&h| !used[h] && heads[h].2 && heads[h].1 == key) {
            used[h] = true;
            over[heads[h].0] = Some(format!("{id}:"));
            noise[f] = true;
            // The message's further lines (indented under it) repeat the block's `E` lines too.
            for k in f + 1..lines.len() {
                let l = lines[k];
                if !l.trim().is_empty() && !l.starts_with(char::is_whitespace) {
                    break;
                }
                noise[k] = true;
            }
        }
    }
}

/// `TestX.test_y[1-2]` heading name to `test_y[1-2]`: the part a node id ends with.
fn pytest_key(name: &str) -> String {
    let (base, param) = name.split_once('[').map_or((name, String::new()), |(b, p)| (b, format!("[{p}")));
    format!("{}{param}", base.rsplit('.').next().unwrap_or(base))
}

/// `a.py::TestX::test_y[1-2]` to `test_y[1-2]`.
fn pytest_key_of_node(id: &str) -> String {
    // A parameter id may contain `::`, so cut at the last `::` before any `[`.
    let head = id.split('[').next().unwrap_or(id);
    let start = head.rfind("::").map_or(0, |p| p + 2);
    id[start..].to_string()
}
