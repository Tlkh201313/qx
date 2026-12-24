//! File lists, and folding the folder that many lines repeat.

use super::label::{core_label, is_runtime};
use crate::compact;

/// Paths under the cwd in the text a reply shows (the spool keeps the original). A build or test shortens
/// both streams; a script's traceback, digested or too short to be, sits on stderr, so the program's own
/// output stays as printed.
pub fn shorten_paths(profile: &str, label: &str, so: &mut String, se: &mut String, cwd: Option<&std::path::Path>) {
    match profile {
        "build" | "test" => compact::relative_to_cwd(so, se, cwd),
        "traceback" | "" if is_runtime(&core_label(&label.to_ascii_lowercase())) => compact::relative_to_cwd(&mut String::new(), se, cwd),
        _ => {}
    }
}

/// Lossless as a set: every path of one directory goes on ONE line `dir/{a,b,c}` (directories in order
/// of first appearance, names in their original order), so the order across directories is regrouped.
/// That is safe for `git ls-files` too: it prints in path order, so the set (with the directory of each
/// name) is the whole answer and regrouping loses nothing, even with root files between directories.
/// When the order is the answer (`rg --files --sort modified`, a pipe into `sort`), `regroup` is false
/// and only consecutive paths of one directory share a line. When 3+ names of a line share one ending
/// that starts at a `.`, `-` or `_` it is factored out: `dir/{a,b,c}.rs`, `dir/{a,b,c}-v2.md`. Names or
/// dirs that hold `,{}`, a root name (no directory to share) or a directory path itself stay as plain lines.
/// Half the lines must carry a directory: a repo's file list has root files (`Cargo.toml`, `README.md`)
/// beside its folders, and those must not keep the folders from being grouped.
pub(super) fn paths(text: &str, regroup: bool) -> Option<(String, usize)> {
    let sep = |c: char| c == '/' || c == '\\';
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    if lines.len() < 12 || lines.iter().filter(|l| l.contains(sep)).count() * 2 < lines.len() {
        return None;
    }
    let cut = |l: &str| l.rfind(sep).map_or(0, |k| k + 1);
    // A line that ends in a separator is a directory entry: it never joins the files of that directory.
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut index: std::collections::HashMap<(&str, bool), usize> = std::collections::HashMap::new();
    for l in &lines {
        let dir = &l[..cut(l)];
        let key = (dir, dir.len() == l.len());
        let g = match index.get(&key) {
            Some(&g) if regroup || g + 1 == groups.len() => g,
            _ => {
                groups.push((dir, Vec::new()));
                index.insert(key, groups.len() - 1);
                groups.len() - 1
            }
        };
        groups[g].1.push(&l[dir.len()..]);
    }
    // The longest ending every name shares that starts at a `.`, `-` or `_` and leaves each stem
    // non-empty: `.rs` of `a.rs`, `-v2.md` of `a-v2.md`; none for `Makefile` or a dotfile (`.gitignore`).
    fn shared_tail<'a>(names: &[&'a str]) -> Option<&'a str> {
        let first = names[0];
        let same = names[1..].iter().map(|n| first.bytes().rev().zip(n.bytes().rev()).take_while(|(a, b)| a == b).count()).min()?;
        let shortest = names.iter().map(|n| n.len()).min()?;
        (first.len() - same..first.len())
            .find(|&k| matches!(first.as_bytes()[k], b'.' | b'-' | b'_') && k + 1 < first.len() && first.len() - k < shortest)
            .map(|k| &first[k..])
    }
    let mut out = String::new();
    let mut shown = 0usize;
    for (dir, names) in &groups {
        if dir.is_empty() || names.len() < 2 || dir.contains([',', '{', '}']) || names.iter().any(|n| n.is_empty() || n.contains([',', '{', '}'])) {
            for n in names {
                out.push_str(dir);
                out.push_str(n);
                out.push('\n');
                shown += 1;
            }
            continue;
        }
        for chunk in names.chunks(60) {
            let common = (chunk.len() >= 3).then(|| shared_tail(chunk)).flatten();
            match (chunk.len(), common) {
                (1, _) => out.push_str(&format!("{dir}{}", chunk[0])),
                (_, Some(e)) => {
                    let stems: Vec<&str> = chunk.iter().map(|n| &n[..n.len() - e.len()]).collect();
                    out.push_str(&format!("{dir}{{{}}}{e}", stems.join(",")));
                }
                _ => out.push_str(&format!("{dir}{{{}}}", chunk.join(","))),
            }
            out.push('\n');
            shown += 1;
        }
    }
    Some((out, lines.len().saturating_sub(shown)))
}

/// `path:3`
pub(super) fn ends_with_line_number(t: &str) -> bool {
    t.rsplit_once(':').is_some_and(|(p, n)| !p.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
