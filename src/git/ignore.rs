//! Git's ignore rules: which untracked files `status` leaves out.

/// The rules of one file, in order. `base` is its folder below the root with a `/` at its end, empty at the root.
pub(super) struct Rules {
    base: String,
    rules: Vec<Rule>,
}

struct Rule {
    pattern: Vec<u8>,
    /// `!x`: not ignored after all.
    keep: bool,
    only_dirs: bool,
    /// No `/` in it: looked for in the last part of a path, at any depth.
    name_only: bool,
}

impl Rules {
    /// `None` when a pattern uses something not known here.
    pub(super) fn parse(base: &str, text: &[u8]) -> Option<Rules> {
        let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
        let mut rules = Vec::new();
        for line in text.split(|b| *b == b'\n') {
            if line.is_empty() || line[0] == b'#' {
                continue;
            }
            let line = without_trailing_spaces(line.strip_suffix(b"\r").unwrap_or(line));
            let (keep, line) = line.strip_prefix(b"!").map_or((false, line), |rest| (true, rest));
            let (only_dirs, line) = line.strip_suffix(b"/").map_or((false, line), |rest| (true, rest));
            if line.windows(2).any(|w| w == b"[:") || line.contains(&0) {
                return None;
            }
            let name_only = !line.contains(&b'/');
            let pattern = if name_only { line } else { line.strip_prefix(b"/").unwrap_or(line) };
            rules.push(Rule { pattern: pattern.to_vec(), keep, only_dirs, name_only });
        }
        Some(Rules { base: base.to_string(), rules })
    }

    /// What this file says about `path` (from the root): its last rule that matches decides.
    fn verdict(&self, path: &str, dir: bool) -> Option<bool> {
        let below = path.strip_prefix(self.base.as_str())?;
        let name = below.rsplit('/').next().unwrap_or(below);
        let hit = |r: &&Rule| (dir || !r.only_dirs) && matches(&r.pattern, 0, if r.name_only { name } else { below }.as_bytes());
        self.rules.iter().rev().find(hit).map(|r| !r.keep)
    }
}

/// Whether `path` is ignored, its own folder being not. `lists` holds the weakest file first.
pub(super) fn ignored(lists: &[Rules], path: &str, dir: bool) -> bool {
    lists.iter().rev().find_map(|l| l.verdict(path, dir)).unwrap_or(false)
}

fn without_trailing_spaces(line: &[u8]) -> &[u8] {
    let (mut end, mut at) = (None, 0);
    while at < line.len() {
        match line[at] {
            b' ' => end = end.or(Some(at)),
            b'\\' if at + 1 == line.len() => return line,
            b'\\' => (at, end) = (at + 1, None),
            _ => end = None,
        }
        at += 1;
    }
    &line[..end.unwrap_or(line.len())]
}

/// Git's `wildmatch` with a path's rules (`*` and `?` stop at `/`, `**/` does not) and without regard to case,
/// as `core.ignoreCase` has it. `pat[from..]` against all of `text`.
fn matches(pat: &[u8], from: usize, text: &[u8]) -> bool {
    let (mut p, mut t) = (from, 0);
    while p < pat.len() {
        let c = pat[p].to_ascii_lowercase();
        if c == b'*' {
            let stars = pat[p..].iter().take_while(|b| **b == b'*').count();
            let rest = p + stars;
            let opens = p == 0 || pat[p - 1] == b'/';
            let closes = matches!(pat[rest..], [] | [b'/', ..] | [b'\\', b'/', ..]);
            let deep = stars > 1 && opens && closes;
            // `a/**/b` also matches `a/b`.
            if deep && pat.get(rest) == Some(&b'/') && matches(pat, rest + 1, &text[t..]) {
                return true;
            }
            return (t..=text.len()).take_while(|at| deep || !text[t..*at].contains(&b'/')).any(|at| matches(pat, rest, &text[at..]));
        }
        let Some(ch) = text.get(t).map(u8::to_ascii_lowercase) else { return false };
        match c {
            b'?' if ch == b'/' => return false,
            b'?' => {}
            b'[' => match class(pat, p, ch) {
                Some((true, end)) if ch != b'/' => p = end,
                _ => return false,
            },
            b'\\' => {
                p += 1;
                if pat.get(p).map(u8::to_ascii_lowercase) != Some(ch) {
                    return false;
                }
            }
            _ if c != ch => return false,
            _ => {}
        }
        (p, t) = (p + 1, t + 1);
    }
    t == text.len()
}

/// `[a-z]` at `pat[open]` against `ch`, a lower-case letter: whether it matches and where its `]` is. A capital
/// in the class only matches as the end of a range, as in git. `None` for a class that never closes.
fn class(pat: &[u8], open: usize, ch: u8) -> Option<(bool, usize)> {
    let mut p = open + 1;
    let negated = matches!(pat.get(p), Some(b'!' | b'^'));
    p += usize::from(negated);
    let (mut hit, mut before) = (false, 0u8);
    loop {
        let mut c = *pat.get(p)?;
        if c == b'\\' {
            p += 1;
            c = *pat.get(p)?;
            hit |= c == ch;
        } else if c == b'-' && before != 0 && pat.get(p + 1).is_some_and(|n| *n != b']') {
            p += 1;
            if pat[p] == b'\\' {
                p += 1;
            }
            let range = before..=*pat.get(p)?;
            hit |= range.contains(&ch) || (ch.is_ascii_lowercase() && range.contains(&ch.to_ascii_uppercase()));
            c = 0;
        } else {
            hit |= c == ch;
        }
        before = c;
        p += 1;
        if *pat.get(p)? == b']' {
            return Some((hit != negated, p));
        }
    }
}

#[test]
fn the_rules_match_as_git_has_them() {
    let ignored = |rules: &str, path: &str| {
        let lists = [Rules::parse("", rules.as_bytes()).unwrap()];
        super::ignore::ignored(&lists, path.trim_end_matches('/'), path.ends_with('/'))
    };
    for (rules, path, want) in [
        ("*.log", "a/b/x.LOG", true),
        ("*.log\n!keep.log", "keep.log", false),
        ("/target", "sub/target", false),
        ("target/", "sub/target/", true),
        ("target/", "sub/target", false),
        ("a/*.txt", "a/b/x.txt", false),
        ("a/**/x", "a/x", true),
        ("a/**/x", "a/b/c/x", true),
        ("**/x", "x", true),
        ("a/**", "a/b/c", true),
        ("a/**", "a/", false),
        ("*.py[cod]", "m.pyc", true),
        ("[Dd]ebug", "debug", true),
        ("[!a]b", "ab", false),
        ("[D]x", "dx", false),
        ("[A-Z]x", "dx", true),
        ("a ", "a", true),
        ("a\\ ", "a ", true),
        ("\\#x", "#x", true),
        ("x?z", "x/z", false),
        ("foo\\", "foo", false),
        ("[ab", "a", false),
        ("a*b*c", "aXbXbYc", true),
    ] {
        assert_eq!(ignored(rules, path), want, "{rules:?} {path}");
    }
    assert!(Rules::parse("", b"[[:digit:]]x").is_none());
}
