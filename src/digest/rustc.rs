//! Folding the diagnostics of rustc and clippy, and the output of `cargo test`.

/// Lint name in rustc's `= note: `#[warn(clippy::x)]` on by default` or `= note: `-D clippy::x` implied by ...`.
fn lint_name(t: &str) -> Option<&str> {
    let t = t.strip_prefix("= note: `")?;
    if let Some(r) = t.strip_prefix("#[") {
        return r.split_once('(')?.1.split_once(")]").map(|(n, _)| n);
    }
    let n = t.strip_prefix("-D ")?.split('`').next()?;
    (n != "warnings").then_some(n)
}

/// Text after the markers of a `|` row: `|   ^^^ help: x`, `|   help: x` or `|   ---- label`. None when the row is not a `|` row.
fn pipe_row(u: &str) -> Option<&str> {
    let r = u.strip_prefix('|')?.trim_start();
    Some(r.trim_start_matches(['^', '-', '~']).trim_start())
}

/// `^^^ help: use `is_empty`: `v.is_empty()`` label (or a bare `help:` pipe row): the text after `help: `.
fn inline_help(u: &str) -> Option<&str> {
    pipe_row(u)?.strip_prefix("help: ")
}

/// `---- matches all the values already` span label: markers followed by text, not a help.
fn span_label(u: &str) -> bool {
    let Some(r) = u.strip_prefix('|') else { return false };
    let r = r.trim_start();
    let text = r.trim_start_matches(['^', '-', '~']);
    text.len() < r.len() && !text.trim().is_empty() && !text.trim_start().starts_with("help: ")
}

/// What follows the line number of a row. rustc pads the numbers of a block to the widest: `9  |` beside `10 |`.
fn after_number(u: &str) -> Option<&str> {
    let rest = u.trim_start_matches(|c: char| c.is_ascii_digit());
    (rest.len() < u.len() && rest.starts_with(' ')).then(|| rest.trim_start())
}

/// `4 |   source` row.
fn source_line(u: &str) -> bool {
    after_number(u).is_some_and(|r| r.starts_with('|'))
}

/// `5 +     v[0]` or `5 ~     v[0]` line of a rustc suggestion: added or changed.
fn plus_line(u: &str) -> bool {
    after_number(u).is_some_and(|r| r.starts_with("+ ") || r.starts_with("~ "))
}

/// `|     ^^^^^` row: it marks the source line above without a word about it.
fn bare_carets(u: &str) -> bool {
    u.strip_prefix('|').is_some_and(|r| !r.trim().is_empty() && r.trim().bytes().all(|b| b == b'^'))
}

/// rustc/clippy blocks: the lint name moves onto the header line; the `= note`/`= help: ...visit` lines it
/// came from, the source snippet and the suggestion diff are noise. A warning keeps its header, `-->`, and one
/// fix (the inline `help:` label, else the suggestion's `help:` + `+`/`~` lines), and every line it marks. Errors keep their whole block.
pub(super) fn fold_rustc(lines: &[&str], keep: &mut [bool], noise: &mut [bool], over: &mut [Option<String>]) {
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_end();
        let header = t.starts_with("warning:") || t.starts_with("error[") || t.starts_with("error:");
        if !header || !lines.get(i + 1).is_some_and(|n| n.trim_start().starts_with("--> ")) {
            i += 1;
            continue;
        }
        let warn = t.starts_with("warning");
        let end = (i + 1..lines.len()).take(200).find(|&k| lines[k].trim().is_empty()).unwrap_or(lines.len().min(i + 201));
        let mut lint = None;
        let mut inline = false;
        let mut fix: Vec<usize> = Vec::new();
        let mut last_src: Option<usize> = None;
        let mut marked: Vec<usize> = Vec::new();
        let pin = |j: usize, keep: &mut [bool], noise: &mut [bool]| {
            noise[j] = false;
            keep[j] = true;
        };
        for j in i + 1..end {
            let u = lines[j].trim();
            if warn {
                noise[j] = true;
            }
            if let Some(n) = lint_name(u) {
                lint = lint.or(Some(n));
                noise[j] = true;
            } else if u.starts_with("= help: for further information visit") || u == "|" {
                noise[j] = true;
            } else if warn {
                if source_line(u) {
                    last_src = Some(j);
                } else if bare_carets(u) {
                    marked.extend(last_src);
                } else if ["--> ", "::: ", "= note:", "= help:"].iter().any(|p| u.starts_with(p)) || lines[j].starts_with("note: ") {
                    pin(j, keep, noise);
                } else if let Some(h) = inline_help(u) {
                    over[j] = Some(format!("help: {h}"));
                    inline = true;
                    pin(j, keep, noise);
                } else if span_label(u) {
                    pin(j, keep, noise);
                    if let Some(s) = last_src {
                        pin(s, keep, noise);
                    }
                } else if lines[j].starts_with("help: ") || (!fix.is_empty() && plus_line(u)) {
                    fix.push(j);
                }
            }
        }
        // One marked line is where `-->` points; of several, `-->` names only the first.
        if marked.len() > 1 {
            for j in marked {
                pin(j, keep, noise);
            }
        }
        if !inline {
            for j in fix {
                pin(j, keep, noise);
            }
        }
        if let Some(n) = lint {
            if !t.ends_with(']') {
                over[i] = Some(format!("{t} [{n}]"));
            }
        }
        i = end;
    }
}

/// cargo test prints a failing test three times: `test x ... FAILED`, its `---- x stdout ----` block, and the
/// closing `failures:` list. The block carries the facts, so the other two are noise when it exists.
pub(super) fn fold_cargo_test(lines: &[&str], noise: &mut [bool]) {
    let blocks: std::collections::HashSet<&str> =
        lines.iter().filter_map(|l| l.trim().strip_prefix("---- ")?.strip_suffix(" stdout ----")).collect();
    let results = lines.iter().filter(|l| l.trim().starts_with("test result:")).count();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.starts_with("note: run with `RUST_BACKTRACE") {
            noise[i] = true;
        } else if t.starts_with("error: test failed, to rerun pass") && results <= 1 {
            // With several test binaries it is the only clue which one failed.
            noise[i] = true;
        } else if let Some(n) = t.strip_prefix("test ").and_then(|r| r.strip_suffix(" ... FAILED")) {
            // `#[should_panic]` tests read `test x - should panic ... FAILED`; their block is `---- x stdout ----`.
            noise[i] = blocks.contains(n.strip_suffix(" - should panic").unwrap_or(n));
        } else if t == "failures:" {
            let mut k = i + 1;
            while lines.get(k).is_some_and(|v| v.trim().is_empty()) {
                k += 1;
            }
            if lines.get(k).is_some_and(|v| v.trim().starts_with("---- ")) {
                noise[i] = true;
                continue;
            }
            let names: Vec<usize> = (i + 1..lines.len()).take_while(|&k| lines[k].starts_with("    ") && !lines[k].trim().is_empty()).collect();
            if !names.is_empty() && names.iter().all(|&k| blocks.contains(lines[k].trim())) {
                noise[i] = true;
                names.iter().for_each(|&k| noise[k] = true);
            }
        }
    }
}
