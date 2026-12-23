//! "Did you mean": the existing paths closest to one that does not exist. An agent that mistypes a path
//! otherwise spends a turn looking for the right one.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Files looked at in one walk; a bigger tree is only searched this far. The walk stops there, so a folder
/// with millions of files costs no more than one with this many.
const MAX_FILES: usize = 50_000;
/// Missing paths of one failed command that get a line.
const MAX_LINES: usize = 2;
/// Paths looked up for one failed command, so a long list of errors cannot cost a search per line.
const MAX_LOOKUPS: usize = 4;
/// Suggestions in one line.
const LINE_PATHS: usize = 3;

/// Up to `max` existing paths `missing` most likely meant, nearest first: relative to `cwd` with `/`
/// when inside it, absolute otherwise. Nothing when `missing` exists or nothing is close enough.
pub fn suggest(cwd: &Path, missing: &str, max: usize) -> Vec<String> {
    find(cwd, missing, max, crate::resolve::home_dir().as_deref())
}

fn find(cwd: &Path, missing: &str, max: usize, home: Option<&Path>) -> Vec<String> {
    find_within(cwd, missing, max, home, MAX_FILES)
}

/// `find`, walking no more than `cap` files at a time.
fn find_within(cwd: &Path, missing: &str, max: usize, home: Option<&Path>, cap: usize) -> Vec<String> {
    if max == 0 {
        return Vec::new();
    }
    // `qx squeeze --cwd .` hands the folder over as typed.
    let abs = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let cwd = plain(&abs);
    let Some(target) = target_path(cwd, missing, home) else { return Vec::new() };
    if fs::symlink_metadata(&target).is_ok() {
        return Vec::new();
    }
    let Some(deep) = target.ancestors().skip(1).find(|d| d.is_dir()) else { return Vec::new() };
    let Some(root) = search_root(deep, home) else { return Vec::new() };
    // `root` is `deep` or a folder above it, so the path and its nearest existing folder both lie below it.
    let (Ok(rel), Ok(near_dir)) = (target.strip_prefix(&root), deep.strip_prefix(&root)) else { return Vec::new() };
    let (rel, near_dir) = (slash(rel), slash(near_dir));
    let probe = Probe::new(&rel, &near_dir);
    let scan = |from: &Path| -> Vec<Hit> {
        let parts = crate::fsops::walk_first(from, cap, Part::default, |part, path, _| probe.visit(part, &root, path));
        parts.into_iter().flat_map(|p| p.hits).collect()
    };
    // Most mistakes are in a folder that exists: read that one first, the whole tree only when it has nothing.
    let mut hits = if deep == root { Vec::new() } else { scan(deep) };
    if hits.is_empty() {
        hits = scan(&root);
    }
    // A file of the same name with another extension counts only in the nearest folder that has one.
    let nearest = hits.iter().filter(|h| h.same_stem).map(|h| h.score).min();
    hits.retain(|h| !h.same_stem || Some(h.score) == nearest);
    hits.sort_by(|a, b| a.rel.cmp(&b.rel).then(a.score.cmp(&b.score)));
    hits.dedup_by(|later, earlier| later.rel == earlier.rel);
    hits.sort_by(|a, b| a.score.cmp(&b.score).then_with(|| a.rel.cmp(&b.rel)));
    hits.into_iter().take(max).map(|h| show(&root.join(&h.rel), cwd)).collect()
}

/// `\\?\C:\dir` as `C:\dir`: the form that compares with a path typed by hand. The cwd of `fs` and the paths
/// of the workspace index come this way.
pub(crate) fn plain(p: &Path) -> &Path {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => Path::new(rest),
        _ => p,
    }
}

fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn show(abs: &Path, cwd: &Path) -> String {
    slash(abs.strip_prefix(cwd).unwrap_or(abs))
}

/// `raw` as an absolute path without `.` and `..`: `/`, `\` and `C:/x`, Git Bash's `/c/x` and `~/x` all read.
/// None for a path on another machine, which a probe could stall on when that machine is down, and for an
/// internal URL (`memory://root/x.md`), which names no file.
fn target_path(cwd: &Path, raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')))
        .unwrap_or(raw);
    let s = raw.replace('\\', "/");
    if s.is_empty() || s.starts_with("//") || has_scheme(&s) {
        return None;
    }
    let p = if s == "~" || s.starts_with("~/") {
        home?.join(s[1..].trim_start_matches('/'))
    } else if let Some(win) = msys_drive(&s) {
        PathBuf::from(win)
    } else {
        PathBuf::from(&s)
    };
    let p = if p.is_absolute() { p } else { cwd.join(p) };
    let mut clean = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(clean.components().next_back(), Some(Component::Normal(_))) {
                    clean.pop();
                }
            }
            c => clean.push(c.as_os_str()),
        }
    }
    Some(clean)
}

/// Whether `s` starts with `scheme://`. A scheme is two letters or more: `C://x` is a drive.
fn has_scheme(s: &str) -> bool {
    s.split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}

/// Git Bash's `/c/Users/x` as `C:/Users/x`.
fn msys_drive(s: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let (drive, tail) = s.strip_prefix('/')?.split_once('/').unwrap_or((&s[1..], ""));
    (drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic()).then(|| format!("{}:/{tail}", drive.to_ascii_uppercase()))
}

/// Where to look: the top of the git work tree around the nearest folder that exists, else that folder.
/// None when that is a drive root, the home folder or a folder that holds it: there is no telling what in
/// such a folder was meant, and walking it is far too much.
fn search_root(deep: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let top = deep.ancestors().find(|d| d.join(".git").exists()).unwrap_or(deep);
    let too_wide = top.parent().is_none() || home.is_some_and(|h| holds(top, h));
    (!too_wide).then(|| top.to_path_buf())
}

/// Whether `inner` is `outer` or lies below it, as Windows reads paths: letter case, `/` or `\` and a
/// trailing slash make no difference (`c:/users/user/` is `C:\Users\USER`).
fn holds(outer: &Path, inner: &Path) -> bool {
    let key = |p: &Path| p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
    key(plain(inner)).starts_with(&key(plain(outer)))
}

/// The missing path, taken apart once for every candidate it is compared with.
struct Probe<'a> {
    rel: &'a str,
    dir: &'a str,
    /// The nearest folder of the missing path that exists, below the root.
    near_dir: &'a str,
    name: &'a str,
    stem: &'a str,
    /// Most edits a path may differ by: a fifth of its length (two at least), and no more than a third of
    /// the letters of its name, so a short name never matches a stranger.
    limit: usize,
}

struct Hit {
    rel: String,
    score: u32,
    same_stem: bool,
}

#[derive(Default)]
struct Part {
    hits: Vec<Hit>,
    /// Folders already weighed, so a folder is not weighed again for each file in it.
    dirs: HashSet<String>,
    rel: String,
    rows: Vec<u16>,
}

impl<'a> Probe<'a> {
    fn new(rel: &'a str, near_dir: &'a str) -> Self {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let stem = split_ext(name).0;
        let limit = std::cmp::min((rel.len() / 5).max(2), stem.chars().count() / 3);
        Probe { rel, dir, near_dir, name, stem, limit }
    }

    fn visit(&self, part: &mut Part, root: &Path, path: &Path) {
        let Ok(rel) = plain(path).strip_prefix(root) else { return };
        let mut buf = std::mem::take(&mut part.rel);
        buf.clear();
        buf.extend(rel.to_string_lossy().chars().map(|c| if c == '\\' { '/' } else { c }));
        self.weigh(part, &buf, false);
        let mut dir = buf.rsplit_once('/').map_or("", |(d, _)| d);
        while !dir.is_empty() && !part.dirs.contains(dir) {
            part.dirs.insert(dir.to_string());
            self.weigh(part, dir, true);
            dir = dir.rsplit_once('/').map_or("", |(d, _)| d);
        }
        part.rel = buf;
    }

    /// Scores one path below the root (lower is nearer): the same name in another folder, the same name
    /// with another extension in the missing path's folder or the nearest of its folders that exists, or a few
    /// edits away from the whole path. Case never counts.
    fn weigh(&self, part: &mut Part, rel: &str, is_dir: bool) {
        let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        let mut best: Option<(u32, bool)> = None;
        if name.eq_ignore_ascii_case(self.name) {
            best = Some((1 + dir_gap(dir, self.dir), false));
        } else if !is_dir
            && split_ext(name).0.eq_ignore_ascii_case(self.stem)
            && (dir.eq_ignore_ascii_case(self.dir) || dir.eq_ignore_ascii_case(self.near_dir))
        {
            best = Some((2 + dir_gap(dir, self.dir), true));
        }
        if let Some(d) = within(rel.as_bytes(), self.rel.as_bytes(), self.limit, &mut part.rows).map(|d| d as u32) {
            if best.is_none_or(|(score, _)| d < score) {
                best = Some((d, false));
            }
        }
        if let Some((score, same_stem)) = best {
            part.hits.push(Hit { rel: rel.to_string(), score, same_stem });
        }
    }
}

/// `read.rs` as `read` and `rs`; a leading dot is part of the name (`.gitignore`).
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

/// Folder steps between two `/`-separated folders: up from one to what they share, down to the other.
fn dir_gap(a: &str, b: &str) -> u32 {
    let (mut a, mut b) = (a.split('/').filter(|s| !s.is_empty()), b.split('/').filter(|s| !s.is_empty()));
    let (mut gap, mut shared) = (0, true);
    loop {
        match (a.next(), b.next()) {
            (None, None) => return gap,
            (Some(x), Some(y)) if shared && x.eq_ignore_ascii_case(y) => {}
            (x, y) => {
                shared = false;
                gap += u32::from(x.is_some()) + u32::from(y.is_some());
            }
        }
    }
}

/// The edit distance of `a` and `b` (ASCII case ignored; swapping two neighbours is one edit) when it is at most
/// `k`. Only the band of cells within `k` of the diagonal is filled, and a row that is all over `k` ends it.
fn within(a: &[u8], b: &[u8], k: usize, rows: &mut Vec<u16>) -> Option<usize> {
    let (n, m) = (a.len(), b.len());
    if n.abs_diff(m) > k || n.max(m) > 1024 {
        return None;
    }
    let w = m + 1;
    let over = (k + 1) as u16;
    rows.clear();
    rows.resize(3 * w, over);
    for (j, cell) in rows.iter_mut().enumerate().take(m.min(k) + 1) {
        *cell = j as u16;
    }
    let same = |x: u8, y: u8| x.eq_ignore_ascii_case(&y);
    for i in 1..=n {
        let (cur, prev, prev2) = (i % 3 * w, (i - 1) % 3 * w, (i + 1) % 3 * w);
        let (lo, hi) = (i.saturating_sub(k), (i + k).min(m));
        let mut best = over;
        let first = if lo == 0 {
            rows[cur] = i as u16;
            best = i as u16;
            1
        } else {
            rows[cur + lo - 1] = over;
            lo
        };
        for j in first..=hi {
            let mut v = (rows[prev + j - 1] + u16::from(!same(a[i - 1], b[j - 1]))).min(rows[prev + j] + 1).min(rows[cur + j - 1] + 1);
            if i > 1 && j > 1 && same(a[i - 1], b[j - 2]) && same(a[i - 2], b[j - 1]) {
                v = v.min(rows[prev2 + j - 2] + 1);
            }
            v = v.min(over);
            rows[cur + j] = v;
            best = best.min(v);
        }
        if hi < m {
            rows[cur + hi + 1] = over;
        }
        if best > k as u16 {
            return None;
        }
    }
    let d = usize::from(rows[n % 3 * w + m]);
    (d <= k).then_some(d)
}

/// The note for a command that exited `code` with `outputs` (its streams): a `[qx] PATH not found; did you
/// mean: a, b` line for each of the first two paths its not-found messages name that have something near
/// them. `cwd` is where it ran (the process cwd when None), moved by a leading `cd DIR &&` in `label`.
/// Empty for a passing command and, at the cost of a scan of the text, for any output without such a message.
pub fn notes(label: &str, cwd: Option<&Path>, code: i32, outputs: &[&str]) -> String {
    if code == 0 || !outputs.iter().any(|t| mentions_missing(t)) {
        return String::new();
    }
    let Some(base) = cwd.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok()) else { return String::new() };
    let dir = work_dir(label, &base);
    let mut named: Vec<String> = Vec::new();
    let mut unnamed = false;
    'scan: for text in outputs {
        for line in text.lines() {
            match not_found_in(line) {
                Some(Found::Path(p)) => {
                    let p = unescape(p);
                    if !named.contains(&p) {
                        named.push(p);
                        if named.len() == MAX_LOOKUPS {
                            break 'scan;
                        }
                    }
                }
                Some(Found::Unnamed) => unnamed = true,
                _ => {}
            }
        }
    }
    if named.is_empty() && unnamed {
        named = command_paths(label, &dir);
    }
    let mut out = String::new();
    let mut lines = 0;
    for p in named {
        // A run of `qx cmd` already carries its own line, and one of squeeze's would repeat it.
        let said = format!("[qx] {p} not found");
        if outputs.iter().any(|t| t.contains(&said)) {
            continue;
        }
        let near = suggest(&dir, &p, LINE_PATHS);
        if near.is_empty() {
            continue;
        }
        let _ = writeln!(out, "[qx] {p} not found; did you mean: {}", near.join(", "));
        lines += 1;
        if lines == MAX_LINES {
            break;
        }
    }
    out
}

/// Python prints a Windows path with every backslash doubled; a UNC path, which starts with two, is left alone.
fn unescape(p: &str) -> String {
    if p.starts_with(r"\\") {
        p.to_string()
    } else {
        p.replace(r"\\", r"\")
    }
}

/// A cheap test that any line may be a not-found message, so a failing run without one costs almost nothing.
fn mentions_missing(text: &str) -> bool {
    ["o such file or directory", "annot find", "ould not find", "pathspec", "could not read"].iter().any(|m| text.contains(m))
}

/// The folder of a leading `cd DIR &&` or `cd DIR;`, resolved against `base`, else `base`.
fn work_dir(label: &str, base: &Path) -> PathBuf {
    let Some(dir) = leading_cd(label) else { return base.to_path_buf() };
    target_path(base, dir, crate::resolve::home_dir().as_deref()).filter(|d| d.is_dir()).unwrap_or_else(|| base.to_path_buf())
}

fn leading_cd(label: &str) -> Option<&str> {
    let mut rest = label.trim_start().strip_prefix("cd")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    rest = rest.trim_start();
    // cmd's `cd /d DIR`.
    if let Some(after) = rest.strip_prefix("/d").filter(|r| r.starts_with(char::is_whitespace)) {
        rest = after.trim_start();
    }
    let (dir, after) = match rest.chars().next()? {
        q @ ('"' | '\'') => {
            let inner = &rest[1..];
            let end = inner.find(q)?;
            (&inner[..end], &inner[end + 1..])
        }
        _ => {
            let end = rest.find(|c: char| c.is_whitespace() || c == ';' || c == '&').unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        }
    };
    let after = after.trim_start();
    (after.starts_with("&&") || after.starts_with(';')).then_some(dir).filter(|d| !d.is_empty())
}

enum Found<'a> {
    /// The message names this path.
    Path(&'a str),
    /// A not-found message that names none (`The system cannot find the path specified`).
    Unnamed,
}

/// What a line says about a path that is not there.
fn not_found_in(line: &str) -> Option<Found<'_>> {
    // Messages that name the path in quotes after a fixed phrase.
    const ANCHORS: [(&str, &str); 5] = [
        ("Cannot find path", ""),
        ("Could not find file", ""),
        ("Could not find a part of the path", ""),
        ("could not read", ""),
        ("pathspec", "did not match"),
    ];
    for (anchor, also) in ANCHORS {
        if let (Some(i), true) = (line.find(anchor), line.contains(also)) {
            if let Some(p) = quoted(&line[i + anchor.len()..]) {
                return Some(Found::Path(p));
            }
        }
    }
    let phrase = ["No such file or directory", "no such file or directory"].into_iter().find_map(|p| line.find(p).map(|i| (i, p.len())));
    if let Some((i, len)) = phrase {
        let rest = &line[i + len..];
        // Python's `: 'p'` and Node's `, open 'p'` follow the phrase.
        if rest.starts_with(": ") || rest.starts_with(", ") {
            return Some(quoted(rest).map_or(Found::Unnamed, Found::Path));
        }
        // Rust's `(os error 2)` names nothing: the path is in the command.
        if rest.trim_start().starts_with("(os error") {
            return Some(Found::Unnamed);
        }
        // `prog: PATH: No such ...`, with Python's `[Errno 2]` and GNU's quotes in between.
        let head = line[..i].trim_end();
        let head = head.strip_suffix("[Errno 2]").unwrap_or(head).trim_end();
        let head = head.strip_suffix(':').unwrap_or(head);
        let seg = head.rsplit(": ").next().unwrap_or(head);
        if let Some(p) = last_quoted(seg) {
            return Some(Found::Path(p));
        }
        let seg = seg.strip_prefix("can't read ").unwrap_or(seg).trim();
        // A bare word before the phrase is a program or `Error`; a path comes after a `prog: `.
        return Some(if head.contains(": ") && !seg.is_empty() { Found::Path(seg) } else { Found::Unnamed });
    }
    line.contains("The system cannot find the").then_some(Found::Unnamed)
}

/// The first quoted text in `s` (`'x'`, `"x"` or `‘x’`).
fn quoted(s: &str) -> Option<&str> {
    let (at, open) = s.char_indices().find(|(_, c)| matches!(c, '\'' | '"' | '\u{2018}'))?;
    let close = if open == '\u{2018}' { '\u{2019}' } else { open };
    let inner = &s[at + open.len_utf8()..];
    Some(&inner[..inner.find(close)?]).filter(|p| !p.is_empty())
}

/// The last quoted text in `s`: the path in `cannot open 'x' for reading` and in `can't open file 'x'`.
fn last_quoted(s: &str) -> Option<&str> {
    [('\'', '\''), ('"', '"'), ('\u{2018}', '\u{2019}')].into_iter().find_map(|(open, close)| {
        let end = s.rfind(close)?;
        let start = s[..end].rfind(open)?;
        Some(&s[start + open.len_utf8()..end]).filter(|p| !p.is_empty())
    })
}

/// Words of `label` that look like paths and do not exist, for a message that names none.
fn command_paths(label: &str, dir: &Path) -> Vec<String> {
    let home = crate::resolve::home_dir();
    let mut found: Vec<String> = Vec::new();
    for w in command_words(label) {
        let pathlike = w.contains(['/', '\\', '.']) && !w.contains(['*', '?', '[', '=']) && !w.contains("://") && !w.starts_with(['-', '$', '%', '@']);
        let missing = || target_path(dir, &w, home.as_deref()).is_some_and(|t| fs::symlink_metadata(t).is_err());
        if pathlike && !found.contains(&w) && missing() {
            found.push(w);
            if found.len() == MAX_LOOKUPS {
                break;
            }
        }
    }
    found
}

/// The words of a command line after each command's own name: quotes are dropped, `;` `|` `&` end a command.
fn command_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut cur, mut quote, mut program) = (String::new(), None, true);
    for c in line.chars().chain(std::iter::once(';')) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() || matches!(c, ';' | '|' | '&' | '>' | '<') => {
                if !cur.is_empty() {
                    if !program {
                        words.push(std::mem::take(&mut cur));
                    }
                    cur.clear();
                    program = false;
                }
                program |= matches!(c, ';' | '|' | '&');
            }
            (None, c) => cur.push(c),
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!("qx-near-{}-{}-{tag}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }

    /// A small project whose top holds a `.git`, so a search covers all of it.
    fn tree(tag: &str) -> PathBuf {
        let d = tmp(tag);
        for f in [
            "src/main.rs",
            "src/fsops/read.rs",
            "src/fsops/write.rs",
            "src/util/helper.rs",
            "other/deep/helper.rs",
            "docs/guide.md",
            "README.md",
            ".git/HEAD",
        ] {
            touch(&d, f);
        }
        d
    }

    fn sug(d: &Path, missing: &str) -> Vec<String> {
        find(d, missing, 3, None)
    }

    fn slash(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn a_typo_in_a_file_name_finds_the_file() {
        let d = tree("typo");
        assert_eq!(sug(&d, "src/fsops/raed.rs"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "src/fsops/read.rss"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn the_same_name_with_another_extension_finds_the_file() {
        let d = tree("ext");
        assert_eq!(sug(&d, "src/fsops/read.markdown"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "README"), ["README.md"]);
    }

    #[test]
    fn a_missing_or_extra_folder_level_finds_the_file() {
        let d = tree("levels");
        assert_eq!(sug(&d, "src/read.rs"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "src/fsops/old/read.rs"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "read.rs"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_typo_in_a_folder_name_finds_the_folder_and_the_file_in_it() {
        let d = tree("dirtypo");
        assert_eq!(sug(&d, "src/fsop"), ["src/fsops"]);
        assert_eq!(sug(&d, "src/fsop/read.rs"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn wrong_separators_and_case_still_find_the_file() {
        let d = tree("sepcase");
        assert_eq!(sug(&d, r"src\fsops\Raed.RS"), ["src/fsops/read.rs"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_git_bash_drive_path_is_read_as_the_windows_path() {
        let d = tree("gitbash");
        let s = slash(&d);
        let (drive, rest) = s.split_once(':').expect("a drive path");
        let bash = format!("/{}{}/src/fsops/raed.rs", drive.to_ascii_lowercase(), rest);
        assert_eq!(sug(&d, &bash), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_home_path_is_read_from_the_home_folder() {
        let home = tmp("home");
        touch(&home, "proj/src/fsops/read.rs");
        touch(&home, "proj/.git/HEAD");
        let elsewhere = tmp("home-cwd");
        assert_eq!(find(&elsewhere, "~/proj/src/fsops/raed.rs", 3, Some(&home)), [slash(&home.join("proj/src/fsops/read.rs"))]);
    }

    #[test]
    fn a_home_folder_itself_is_never_walked() {
        let home = tmp("home-bare");
        touch(&home, "AppData/junk.bin");
        let cwd = tmp("home-bare-cwd");
        touch(&cwd, "notes.txt");
        // `~/notes.txt` is missing and its nearest folder is home: the search falls back to the cwd, not the whole home.
        assert!(find(&cwd, "~/notes.txt", 3, Some(&home)).is_empty());
        assert!(find(&cwd, "~/junk.bin", 3, Some(&home)).is_empty());
    }

    #[test]
    fn the_home_folder_as_the_cwd_is_never_searched() {
        let home = tmp("home-cwd-self");
        touch(&home, "notes.txt");
        touch(&home, "Documents/notes.md");
        assert!(find(&home, "nots.txt", 3, Some(&home)).is_empty());
        // A folder inside it is the nearest existing one and is searched, home's own files are not.
        assert_eq!(find(&home, "Documents/nots.md", 3, Some(&home)), ["Documents/notes.md"]);
    }

    #[test]
    fn a_folder_that_holds_the_home_folder_is_never_searched_either() {
        let above = tmp("above-home");
        let home = above.join("me");
        touch(&home, "notes.txt");
        touch(&above, "other.txt");
        assert!(find(&above, "othr.txt", 3, Some(&home)).is_empty());
        assert!(find(&above, "me/nots.txt", 3, Some(&home)).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn home_is_home_in_any_letter_case_slash_style_or_trailing_slash() {
        // `--cwd c:/users/user` or `cd c:/users/user && ...` names the same folder as USERPROFILE does.
        let above = tmp("home-case");
        let home = above.join("Me");
        touch(&home, "notes.txt");
        touch(&above, "other.txt");
        let typed = format!("{}/", slash(&home).to_lowercase());
        assert!(find(&home, "nots.txt", 3, Some(Path::new(&typed))).is_empty());
        assert!(find(&above, "othr.txt", 3, Some(Path::new(&typed))).is_empty());
        let typed_cwd = PathBuf::from(slash(&home).to_uppercase());
        assert!(find(&typed_cwd, "nots.txt", 3, Some(&home)).is_empty());
    }

    #[test]
    fn a_search_looks_at_no_more_files_than_the_cap() {
        let d = tmp("cap");
        touch(&d, "a/read.rs");
        touch(&d, "b/read.rs");
        assert_eq!(find_within(&d, "x/read.rs", 3, None, 100).len(), 2);
        // One file looked at, one suggestion: the rest of the tree is never read.
        assert_eq!(find_within(&d, "x/read.rs", 3, None, 1).len(), 1);
    }

    #[test]
    fn a_path_outside_the_folder_searched_gets_nothing() {
        let cwd = tmp("outside");
        touch(&cwd, "notes.txt");
        // Under no folder of the cwd (a drive root is the nearest one that exists): a file of that name here is a stranger.
        assert!(find(&cwd, "/qx-no-such-dir/notes.txt", 3, None).is_empty());
        assert!(find(&cwd, "/qx-no-such-dir/nots.txt", 3, None).is_empty());
    }

    #[test]
    fn a_relative_cwd_is_read_against_the_process_folder() {
        // `qx squeeze --cwd .` hands the cwd over as typed. Tests run in the package root.
        assert_eq!(find(Path::new("."), "src/nera.rs", 3, None), ["src/near.rs"]);
    }

    #[test]
    fn an_internal_url_is_not_a_path() {
        let d = tree("url");
        assert!(sug(&d, "memory://root/MAIN.md").is_empty());
        assert!(sug(&d, "local://README.md").is_empty());
        assert!(sug(&d, "HTTPS://example.com/src/main.rs").is_empty());
    }

    #[test]
    fn another_extension_counts_only_in_the_missing_path_s_folder_or_its_nearest_existing_one() {
        let d = tree("stem");
        touch(&d, "scripts/build.sh");
        touch(&d, "src/index.rs");
        touch(&d, "node_modules/x/other.js");
        assert!(sug(&d, "scripts/main.py").is_empty());
        assert!(sug(&d, "docs/index.md").is_empty());
        assert!(sug(&d, "node_modules/x/index.js").is_empty());
        assert_eq!(sug(&d, "src/main.txt"), ["src/main.rs"]);
        assert_eq!(sug(&d, "src/fsops/old/read.md"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn an_existing_path_gets_nothing() {
        let d = tree("exists");
        assert!(sug(&d, "src/main.rs").is_empty());
        assert!(sug(&d, "src/fsops").is_empty());
        assert!(sug(&d, "./src/../src/main.rs").is_empty());
    }

    #[test]
    fn an_unrelated_path_gets_nothing() {
        let d = tree("unrelated");
        assert!(sug(&d, "zzz/qqqq.xyz").is_empty());
        assert!(sug(&d, "src/fsops/x.rs").is_empty());
        // Two of four letters wrong is a different name, not a typo.
        assert!(sug(&d, "src/fsops/near.rs").is_empty());
        assert!(sug(&d, "build/output.bin").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_verbatim_cwd_and_the_index_s_verbatim_paths_are_read_as_plain_ones() {
        let d = tree("verbatim");
        let verbatim = PathBuf::from(format!(r"\\?\{}", d.display()));
        assert_eq!(find(&verbatim, "src/fsops/raed.rs", 3, None), ["src/fsops/read.rs"]);
        // The workspace index holds its files by their verbatim paths.
        let probe = Probe::new("src/fsops/raed.rs", "src/fsops");
        let mut part = Part::default();
        probe.visit(&mut part, Path::new(r"C:\w"), Path::new(r"\\?\C:\w\src\fsops\read.rs"));
        assert_eq!(part.hits.iter().map(|h| h.rel.as_str()).collect::<Vec<_>>(), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_hit_in_the_nearest_existing_folder_ends_the_search() {
        let d = tree("nearest-first");
        touch(&d, "other/raed.rs");
        assert_eq!(sug(&d, "src/fsops/raed.rs"), ["src/fsops/read.rs"]);
        // With nothing near it there, the whole tree is read.
        assert_eq!(sug(&d, "src/util/raed.rs"), ["other/raed.rs"]);
    }

    #[test]
    fn same_name_matches_come_nearest_folder_first_and_max_cuts_the_list() {
        let d = tree("nearest");
        assert_eq!(sug(&d, "src/fsops/helper.rs"), ["src/util/helper.rs", "other/deep/helper.rs"]);
        assert_eq!(find(&d, "src/fsops/helper.rs", 1, None), ["src/util/helper.rs"]);
        assert!(find(&d, "src/fsops/helper.rs", 0, None).is_empty());
    }

    #[test]
    fn paths_are_relative_to_the_cwd_when_inside_it_and_absolute_otherwise() {
        let d = tree("relcwd");
        assert_eq!(find(&d.join("src"), "fsops/raed.rs", 3, None), ["fsops/read.rs"]);
        assert_eq!(find(&d.join("src/fsops"), "../util/helpr.rs", 3, None), [slash(&d.join("src/util/helper.rs"))]);
    }

    #[test]
    fn without_a_git_top_the_search_stays_below_the_nearest_existing_folder() {
        let d = tmp("nogit");
        touch(&d, "src/fsops/read.rs");
        touch(&d, "docs/read.rs");
        assert_eq!(sug(&d, "src/read.rs"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_folder_git_ignores_is_not_suggested() {
        let d = tmp("ignored");
        if !std::process::Command::new("git").arg("init").arg("-q").arg(&d).output().is_ok_and(|o| o.status.success()) {
            return; // no git on this machine: nothing to check
        }
        fs::write(d.join(".gitignore"), "ignored/\n").unwrap();
        touch(&d, "ignored/read.rs");
        touch(&d, "src/fsops/read.rs");
        assert_eq!(sug(&d, "read.rs"), ["src/fsops/read.rs"]);
    }

    fn full(a: &[u8], b: &[u8]) -> usize {
        let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for (i, row) in d.iter_mut().enumerate() {
            row[0] = i;
        }
        for (j, cell) in d[0].iter_mut().enumerate() {
            *cell = j;
        }
        for i in 1..=a.len() {
            for j in 1..=b.len() {
                let same = a[i - 1].eq_ignore_ascii_case(&b[j - 1]);
                d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(!same));
                if i > 1 && j > 1 && a[i - 1].eq_ignore_ascii_case(&b[j - 2]) && a[i - 2].eq_ignore_ascii_case(&b[j - 1]) {
                    d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
                }
            }
        }
        d[a.len()][b.len()]
    }

    #[test]
    fn the_bounded_distance_agrees_with_the_full_one() {
        let mut seed = 7u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as usize
        };
        let alphabet = b"abAB/.";
        let mut rows = Vec::new();
        let mut hits = 0;
        for _ in 0..5000 {
            let (n, m, k) = (next() % 9, next() % 9, next() % 5);
            let a: Vec<u8> = (0..n).map(|_| alphabet[next() % alphabet.len()]).collect();
            let b: Vec<u8> = (0..m).map(|_| alphabet[next() % alphabet.len()]).collect();
            let want = Some(full(&a, &b)).filter(|d| *d <= k);
            hits += usize::from(want.is_some());
            assert_eq!(within(&a, &b, k, &mut rows), want, "{a:?} {b:?} k={k}");
        }
        assert!(hits > 500, "the sample must hold many near pairs, got {hits}");
    }

    #[test]
    fn a_swap_of_two_neighbours_costs_one_edit() {
        let mut rows = Vec::new();
        assert_eq!(within(b"raed.rs", b"read.rs", 1, &mut rows), Some(1));
        assert_eq!(within(b"READ.rs", b"read.RS", 0, &mut rows), Some(0));
        assert_eq!(within(b"abc", b"xyz", 2, &mut rows), None);
    }

    #[test]
    fn each_not_found_message_names_its_path() {
        let named = [
            ("cat: src/raed.rs: No such file or directory", "src/raed.rs"),
            ("bash: line 1: ./run.sh: No such file or directory", "./run.sh"),
            ("ls: cannot access 'src/my file.rs': No such file or directory", "src/my file.rs"),
            ("tail: cannot open 'x.log' for reading: No such file or directory", "x.log"),
            ("find: 'gone': No such file or directory", "gone"),
            ("sed: can't read nofile.txt: No such file or directory", "nofile.txt"),
            (r"python: can't open file 'C:\work\tool.py': [Errno 2] No such file or directory", r"C:\work\tool.py"),
            ("FileNotFoundError: [Errno 2] No such file or directory: 'data/in.csv'", "data/in.csv"),
            (r"Get-Content : Cannot find path 'C:\work\a.txt' because it does not exist.", r"C:\work\a.txt"),
            (r"Get-Content : Could not find a part of the path 'C:\work\a\b.txt'.", r"C:\work\a\b.txt"),
            ("fatal: pathspec 'src/raed.rs' did not match any files", "src/raed.rs"),
            ("error: pathspec 'x.rs' did not match any file(s) known to git", "x.rs"),
            ("error: could not read 'a/b.txt': No such file or directory", "a/b.txt"),
            (r"Error: ENOENT: no such file or directory, open 'C:\p\x.js'", r"C:\p\x.js"),
        ];
        for (line, path) in named {
            match not_found_in(line) {
                Some(Found::Path(p)) => assert_eq!(p, path, "{line}"),
                _ => panic!("no path found in: {line}"),
            }
        }
        for line in [
            "The system cannot find the path specified.",
            "The system cannot find the file specified.",
            "Error: failed to read config: No such file or directory (os error 2)",
            "No such file or directory",
        ] {
            assert!(matches!(not_found_in(line), Some(Found::Unnamed)), "{line}");
        }
        for line in ["", "test result: FAILED. 1 passed; 1 failed", "cat: x: Permission denied", "warning: LF will be replaced by CRLF in a.rs"] {
            assert!(not_found_in(line).is_none(), "{line}");
        }
    }

    fn small() -> PathBuf {
        let d = tmp("notes");
        for f in ["src/read.rs", "src/write.rs", "src/main.rs", "README.md"] {
            touch(&d, f);
        }
        d
    }

    const CAT: &str = "cat: src/raed.rs: No such file or directory\n";
    const CAT_NOTE: &str = "[qx] src/raed.rs not found; did you mean: src/read.rs\n";

    #[test]
    fn a_failed_command_gets_one_line_per_missing_path() {
        let d = small();
        assert_eq!(notes("cat src/raed.rs", Some(&d), 1, &[CAT]), CAT_NOTE);
        // Either stream may hold the message.
        assert_eq!(notes("cat src/raed.rs", Some(&d), 1, &["", CAT]), CAT_NOTE);
    }

    #[test]
    fn a_leading_cd_moves_the_search_folder() {
        let d = small();
        let elsewhere = tmp("notes-elsewhere");
        let dir = d.display();
        assert_eq!(notes(&format!("cd \"{dir}\" && cat src/raed.rs"), Some(&elsewhere), 1, &[CAT]), CAT_NOTE);
        assert_eq!(notes(&format!("cd \"{dir}\"; cat src/raed.rs"), Some(&elsewhere), 1, &[CAT]), CAT_NOTE);
        // A relative folder is read against the cwd; one that does not exist changes nothing.
        let parent = d.parent().unwrap();
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(notes(&format!("cd {name} && cat src/raed.rs"), Some(parent), 1, &[CAT]), CAT_NOTE);
        assert_eq!(notes("cd nowhere && cat src/raed.rs", Some(&d), 1, &[CAT]), CAT_NOTE);
    }

    #[test]
    fn a_passing_command_or_one_without_a_message_gets_nothing() {
        let d = small();
        assert_eq!(notes("cat src/raed.rs", Some(&d), 0, &[CAT]), "");
        assert_eq!(notes("cargo build", Some(&d), 101, &["error[E0308]: mismatched types\n"]), "");
    }

    #[test]
    fn a_message_for_a_path_that_exists_gets_nothing() {
        let d = small();
        assert_eq!(notes("cat src/read.rs", Some(&d), 1, &["cat: src/read.rs: No such file or directory\n"]), "");
    }

    #[test]
    fn a_path_with_nothing_near_it_gets_nothing() {
        let d = small();
        assert_eq!(notes("cat zzz/qqqq.xyz", Some(&d), 1, &["cat: zzz/qqqq.xyz: No such file or directory\n"]), "");
    }

    #[test]
    fn a_path_the_output_already_has_a_line_for_gets_no_second_one() {
        let d = small();
        let said = format!("{CAT}{CAT_NOTE}");
        assert_eq!(notes("cat src/raed.rs", Some(&d), 1, &[&said]), "");
        // Another path in the same output still gets its own.
        let two = format!("{said}cat: src/wirte.rs: No such file or directory\n");
        assert_eq!(notes("cat src/raed.rs src/wirte.rs", Some(&d), 1, &[&two]), "[qx] src/wirte.rs not found; did you mean: src/write.rs\n");
    }

    #[test]
    fn at_most_two_paths_get_a_line() {
        let d = small();
        let out = "cat: src/raed.rs: No such file or directory\ncat: src/wirte.rs: No such file or directory\ncat: src/mian.rs: No such file or directory\n";
        let got = notes("cat src/raed.rs src/wirte.rs src/mian.rs", Some(&d), 1, &[out]);
        assert_eq!(
            got,
            "[qx] src/raed.rs not found; did you mean: src/read.rs\n[qx] src/wirte.rs not found; did you mean: src/write.rs\n"
        );
    }

    #[cfg(windows)]
    #[test]
    fn python_s_doubled_backslashes_are_read_as_single() {
        let d = tmp("pyslash");
        touch(&d, "src/read.py");
        let path = d.join("src").join("raed.py");
        let err = format!("python: can't open file '{}': [Errno 2] No such file or directory\n", path.display().to_string().replace('\\', r"\\"));
        let got = notes("python src/raed.py", Some(&d), 2, &[&err]);
        assert_eq!(got, format!("[qx] {} not found; did you mean: src/read.py\n", path.display()));
    }

    #[test]
    fn a_message_without_a_path_uses_the_paths_in_the_command() {
        let d = small();
        let msg = "The system cannot find the file specified.\n";
        let got = notes(r"type README.md src\raed.rs --flag", Some(&d), 1, &[msg]);
        assert_eq!(got, "[qx] src\\raed.rs not found; did you mean: src/read.rs\n");
        assert_eq!(notes("type README.md", Some(&d), 1, &[msg]), "");
    }
}
