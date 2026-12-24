//! `grep` and `rg` output: hits grouped by file, capped, with the definitions of the searched names kept.

/// `path:line:content`, else bare `path:content` (rg piped without line numbers).
pub(super) fn split_match(line: &str) -> Option<(&str, &str, &str)> {
    split_numbered(line).or_else(|| split_bare(line))
}

/// The path must look like one, and a numeric tail is `grep -c` output, not a match.
fn split_bare(line: &str) -> Option<(&str, &str, &str)> {
    let drive = matches!(line.as_bytes(), [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic());
    let from = if drive { 2 } else { 0 };
    let i = from + line.get(from..)?.find(':')?;
    let (path, content) = (&line[..i], line[i + 1..].trim_end());
    let path_like = !path.is_empty()
        && !path.contains(char::is_whitespace)
        && path.contains(['.', '/', '\\']);
    // An empty tail is a matched blank line (rg without -n), not a count.
    let counted = !content.trim().is_empty() && content.trim().bytes().all(|b| b.is_ascii_digit());
    (path_like && !counted).then_some((path, "", content))
}

/// Parse `path:line:content` from the left; Windows drive colons are skipped
/// because the segment after them is not numeric.
pub(super) fn split_numbered(line: &str) -> Option<(&str, &str, &str)> {
    let b = line.as_bytes();
    for i in 0..b.len() {
        if b[i] != b':' || i == 0 {
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j == start || j >= b.len() || b[j] != b':' {
            continue;
        }
        // Another colon in the path part means an earlier one was not the separator: the
        // `12:30:` of a timestamp is not a line number. Nor is `2024-01-01 12` a path: a space
        // needs a directory separator beside it, and a path has a letter.
        let drive = matches!(b, [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic());
        let path = &line[if drive { 2 } else { 0 }..i];
        if path.contains(':')
            || (path.contains(char::is_whitespace) && !path.contains(['/', '\\']))
            || !path.chars().any(char::is_alphabetic)
        {
            continue;
        }
        let content = &line[j + 1..];
        if content.is_empty() {
            continue;
        }
        return Some((&line[..i], &line[start..j], content));
    }
    None
}

/// Lines a search digest gives its file names and matches: with its total and trailer lines it stays
/// under the 400-line bound of `digest`, whose compaction would otherwise cut files out of the middle.
pub(super) const GREP_LINES: usize = 380;

/// Matches of one file a search digest looks at: the rest only count.
const GREP_PER_FILE: usize = 25;

/// Files a search digest names: with the line each of them gets, they fill the whole budget.
const GREP_NAMES: usize = GREP_LINES / 2;

/// One line a search digest shows for a file: the same text on several lines of the file (a `#[cfg]`
/// twin, a repeated call) is one line holding every line number, `12,40:text (x2)`. Without line
/// numbers there is nothing to tell repeats apart by, so only a repeat right after its twin folds.
struct Hit<'a> {
    /// Line numbers of the matches that share the text; empty without them.
    nums: Vec<&'a str>,
    text: &'a str,
    /// Matches that share the text.
    count: usize,
}

/// A match of a file, or the run of matches without line numbers that repeat it right after each other.
struct Run<'a> {
    num: &'a str,
    text: &'a str,
    count: usize,
}

struct Found<'a> {
    path: &'a str,
    /// Every match of the file, shown or not.
    seen: usize,
    /// Empty for a file past the names the digest gives.
    hits: Vec<Hit<'a>>,
    /// How many of `hits`, from the first, the digest shows.
    shown: usize,
}

/// The matches of a file in the order they were found, the repeats of a line without numbers that
/// follow it directly folded into one run.
fn runs<'a>(found: Vec<(&'a str, &'a str)>) -> Vec<Run<'a>> {
    let mut runs: Vec<Run> = Vec::new();
    for (num, text) in found {
        match runs.last_mut() {
            Some(r) if num.is_empty() && r.num.is_empty() && r.text == text => r.count += 1,
            _ => runs.push(Run { num, text, count: 1 }),
        }
    }
    runs
}

/// The first `GREP_PER_FILE` matches of `runs`: the run that reaches past them is cut short.
fn cap(mut runs: Vec<Run>) -> Vec<Run> {
    let mut room = GREP_PER_FILE;
    runs.retain_mut(|r| {
        r.count = r.count.min(room);
        room -= r.count;
        r.count > 0
    });
    runs
}

/// The lines to show for `runs`: the same text on several numbered matches is one line.
fn fold(runs: Vec<Run>) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    for r in runs {
        match hits.iter_mut().find(|h| !r.num.is_empty() && !h.nums.is_empty() && h.text == r.text) {
            Some(h) => {
                h.nums.push(r.num);
                h.count += 1;
            }
            None => hits.push(Hit { nums: if r.num.is_empty() { Vec::new() } else { vec![r.num] }, text: r.text, count: r.count }),
        }
    }
    hits
}

/// `rg --heading` shape: each file's path on its own line, then its matches as `12:text`, in the order
/// of the files' first match. The line budget is spent breadth first: every file shows its first line
/// before any shows a second, so a long file cannot hide the files after it. Within a file the lines
/// that define one of `names` come first. A file whose matches were not all shown says how many it
/// had (`path (25 of 40)`).
pub(super) fn grep(text: &str, names: &Names) -> Option<(String, usize, bool)> {
    let mut matches = Vec::new();
    for line in text.lines() {
        match split_match(line) {
            Some(m) => matches.push(m),
            // `--` alone is a group separator. Context lines (`-A`), `Binary file x matches` and the like
            // cannot be placed in a group, so a digest would drop them without a trace: leave the output
            // to generic compaction.
            None if line.trim().is_empty() || line == "--" => {}
            None => return None,
        }
    }
    let parsed = matches.len();
    if parsed < 3 {
        return None;
    }
    // (path, matches, the matches themselves): only the files that get named keep theirs, the rest count.
    type Group<'a> = (&'a str, usize, Vec<(&'a str, &'a str)>);
    let mut by_file: Vec<Group> = Vec::new();
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (path, num, content) in matches {
        let g = *index.entry(path).or_insert_with(|| {
            by_file.push((path, 0, Vec::new()));
            by_file.len() - 1
        });
        by_file[g].1 += 1;
        if g < GREP_NAMES {
            // Indentation is nesting depth, not content: the match keeps its text and its line number.
            by_file[g].2.push((num, content.trim()));
        }
    }
    let mut files: Vec<Found> = by_file
        .into_iter()
        .map(|(path, seen, found)| {
            let mut found = runs(found);
            if !names.words.is_empty() {
                // A file with 60 calls must not push its one definition past the per-file cap.
                let config = config_file(path);
                let (mut defs, calls): (Vec<_>, Vec<_>) = found.into_iter().partition(|r| defines(r.text, names, config));
                defs.extend(calls);
                found = defs;
            }
            Found { path, seen, hits: fold(cap(found)), shown: 0 }
        })
        .collect();

    // Every file is named while that takes at most half the budget (the file list is the map of the
    // answer); the lines get the rest, which always covers one line for each file named.
    let named = files.len().min(GREP_NAMES);
    let mut budget = GREP_LINES - named;
    'rounds: for round in 0..GREP_PER_FILE {
        for f in files.iter_mut().take(named).filter(|f| f.hits.len() > round) {
            if budget == 0 {
                break 'rounds;
            }
            budget -= 1;
            f.shown = round + 1;
        }
    }

    // The per-file counts alone make the agent add them up; one total survives the grouping.
    let mut out = format!("{parsed} matches in {} files\n", files.len());
    let mut kept = 0usize;
    let mut cut_lines = 0usize;
    for f in files.iter().take(named) {
        let shown = &f.hits[..f.shown];
        let kept_here: usize = shown.iter().map(|h| h.count).sum();
        kept += kept_here;
        out.push_str(f.path);
        if f.seen > kept_here {
            out.push_str(&format!(" ({kept_here} of {})", f.seen));
        }
        out.push('\n');
        for h in shown {
            if h.nums.is_empty() {
                out.push_str("  ");
            } else {
                out.push_str(&h.nums.join(","));
                out.push(':');
            }
            // A minified line is cut in the middle, not at the end: its tail (where a stack, a path or the
            // match often sits) stays, and the flag spools the whole line.
            if h.text.len() > 500 {
                let head = (0..=250).rev().find(|&i| h.text.is_char_boundary(i)).unwrap_or(0);
                let tail = (h.text.len() - 250..=h.text.len()).find(|&i| h.text.is_char_boundary(i)).unwrap_or(h.text.len());
                cut_lines += 1;
                out.push_str(&format!("{} … {}", &h.text[..head], &h.text[tail..]));
            } else {
                out.push_str(h.text);
            }
            if h.count > 1 {
                out.push_str(&format!(" (x{})", h.count));
            }
            out.push('\n');
        }
    }
    if files.len() > named {
        out.push_str(&format!("[qx] +{} more files with matches (cap reached)\n", files.len() - named));
    }
    let hidden = parsed - kept;
    if hidden > 0 {
        out.push_str(&format!("[qx] match cap reached: {hidden} matches not shown\n"));
    }
    if cut_lines > 0 {
        out.push_str(&format!("[qx] {cut_lines} long lines cut to their first and last 250 bytes\n"));
    }
    Some((out, hidden, hidden > 0 || cut_lines > 0))
}

/// Words that define the name after them, in most languages.
const DEFINERS: &[&str] = &[
    "fn", "func", "fun", "def", "class", "struct", "enum", "trait", "impl", "interface", "type", "function", "const", "let", "var", "static",
    "module", "macro_rules!", "#define",
];

/// Words that may come between the start of a line and its definer (`pub(crate)` is one too).
const MODIFIERS: &[&str] = &[
    "pub", "export", "async", "static", "const", "unsafe", "extern", "default", "abstract", "final", "private", "public", "protected", "override",
    "inline",
];

/// What a search looks for, as far as its command line shows it.
#[derive(Default)]
pub(super) struct Names {
    words: Vec<String>,
    ignore_case: bool,
}

impl Names {
    /// Where the name of the search that starts at `at` ends: `foo` in `foo(`, not in `foobar` or `foo::bar`.
    fn at(&self, t: &[u8], at: usize) -> Option<usize> {
        self.words.iter().find_map(|n| {
            let end = at + n.len();
            let s = t.get(at..end)?;
            let same = if self.ignore_case { s.eq_ignore_ascii_case(n.as_bytes()) } else { s == n.as_bytes() };
            let more = t.get(end).is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_') || t[end..].starts_with(b"::");
            (same && !more).then_some(end)
        })
    }
}

/// Files whose lines are `name = value` or `name: value` settings.
fn config_file(path: &str) -> bool {
    const ENDINGS: &[&str] = &[".toml", ".yaml", ".yml", ".json", ".jsonc", ".ini", ".cfg", ".conf", ".env", ".properties"];
    let p = path.as_bytes();
    ENDINGS.iter().any(|e| p.len() >= e.len() && p[p.len() - e.len()..].eq_ignore_ascii_case(e.as_bytes()))
}

/// Where the modifier that starts at `at` (a word ending at `end`) ends: `pub`, `pub(in a::b)`, `extern "C"`.
fn modifier_end(t: &[u8], at: usize, end: usize) -> Option<usize> {
    let word = &t[at..end];
    if word.starts_with(b"pub(") {
        return t[at..].iter().position(|&b| b == b')').map(|p| at + p + 1);
    }
    if !MODIFIERS.iter().any(|m| m.as_bytes() == word) {
        return None;
    }
    if word == b"extern" {
        let abi = end + t[end..].iter().take_while(|b| b.is_ascii_whitespace()).count();
        if t.get(abi) == Some(&b'"') {
            return t[abi + 1..].iter().position(|&b| b == b'"').map(|p| abi + p + 2);
        }
    }
    Some(end)
}

/// Whether a line defines one of `names`, whatever the language: after only modifiers (`pub(crate) async`)
/// comes a definer and then the name (`fn foo<T>(`, `let mut foo`, `class Foo:`, `#define FOO`). In a
/// `config` file the name opening the line with `=` or `:` after it is a definition too (`foo = 1`,
/// `"foo": 1`). Calls, uses, comments and paths (`let foo::Bar(x) = y`) are not definitions, and `foo`
/// is not `Foo` unless the search ignores case.
fn defines(text: &str, names: &Names, config: bool) -> bool {
    // A definition sits at the start of its line: a minified line is not scanned to its end.
    let t = &text.as_bytes()[..text.len().min(200)];
    let skip = |mut i: usize| {
        while t.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let mut at = 0;
    loop {
        let end = at + t[at..].iter().take_while(|b| !b.is_ascii_whitespace()).count();
        let word = &t[at..end];
        if DEFINERS.iter().any(|d| d.as_bytes() == word) {
            let mut name = skip(end);
            if name > end && matches!(word, b"let" | b"static") && t[name..].starts_with(b"mut ") {
                name = skip(name + 3);
            }
            if name > end && names.at(t, name).is_some() {
                return true;
            }
        }
        // `const` and `static` define a name and modify a definition: `const fn foo`.
        match modifier_end(t, at, end) {
            Some(next) => at = skip(next),
            None => break,
        }
    }
    config && {
        let quote = usize::from(matches!(t.first(), Some(b'"' | b'\'')));
        names.at(t, quote).is_some_and(|end| {
            // `"foo": 1` closes its quote; `foo = 1` and `foo: 1`, not `foo == 1`, `foo => 1` or `foo::x`.
            let after = if quote == 1 { (t.get(end) == t.first()).then_some(end + 1) } else { Some(end) };
            let rest = after.map_or(&[][..], |a| &t[skip(a)..]);
            match rest {
                [b'=', next, ..] => !matches!(next, b'=' | b'>'),
                [b':', next, ..] => *next != b':',
                [b'=' | b':'] => true,
                _ => false,
            }
        })
    }
}

/// The names a search looks for: the pattern of `grep -rn foo src`, `rg -n "fn foo(" .` or
/// `rg -e a -e b`, one per `|` alternative. A pattern that is not a name between anchors, a `(` and
/// definers (`\bfoo\b`, `fn foo`, `foo(`) gives none.
pub(super) fn search_names(label: &str) -> Names {
    let words = shell_words(label);
    let Some(at) = words.iter().position(|w| matches!(w.as_str(), "grep" | "rg" | "findstr")) else {
        return Names::default();
    };
    let (rg, findstr) = (words[at] == "rg", words[at] == "findstr");
    let ignore_case = words[at + 1..].iter().any(|w| {
        w == "--ignore-case" || (w.starts_with('-') && !w.starts_with("--") && w.contains('i')) || (findstr && w.eq_ignore_ascii_case("/i"))
    });
    let mut args = words[at + 1..].iter();
    let (mut explicit, mut first): (Vec<&str>, Option<&str>) = (Vec::new(), None);
    while let Some(w) = args.next() {
        match w.as_str() {
            "-e" | "--regexp" => explicit.extend(args.next().map(String::as_str)),
            w if takes_value(w, rg) => {
                args.next();
            }
            w if w.starts_with("--regexp=") => explicit.push(&w[9..]),
            // `-ne foo`: a cluster of short options ending in `e` takes the pattern next.
            w if w.len() > 2 && w.starts_with('-') && !w.starts_with("--") && w.ends_with('e') => explicit.extend(args.next().map(String::as_str)),
            w if w.starts_with('-') || (findstr && w.starts_with('/')) => {}
            w => {
                first.get_or_insert(w);
            }
        }
    }
    if explicit.is_empty() {
        explicit.extend(first);
    }
    let words = explicit
        .into_iter()
        .flat_map(|pattern| pattern.split('|'))
        .filter_map(|alt| {
            let alt = alt.replace("\\b", "").replace("\\<", "").replace("\\>", "");
            let alt = alt.trim_matches(|c: char| c.is_whitespace() || matches!(c, '^' | '$' | '(' | ')' | '\\'));
            let mut parts = alt.split_whitespace().rev();
            let name = parts.next()?;
            let simple = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && parts.all(|p| DEFINERS.contains(&p) || MODIFIERS.contains(&p));
            simple.then(|| name.to_string())
        })
        .collect();
    Names { words, ignore_case }
}

/// Whether `grep` (or `rg`) reads the next word as the value of option `w`, which makes it no pattern.
/// `-r` and `-E` are flags of `grep` but `rg`'s replacement and encoding.
fn takes_value(w: &str, rg: bool) -> bool {
    const BOTH: &[&str] = &[
        "-f", "--file", "-m", "--max-count", "-A", "-B", "-C", "--after-context", "--before-context", "--context", "-d", "--include", "--exclude",
        "--exclude-dir",
    ];
    const RG: &[&str] = &[
        "-g", "--glob", "--iglob", "-t", "--type", "-T", "--type-not", "--type-add", "--type-clear", "-r", "--replace", "--sort", "--sortr",
        "--pre", "--pre-glob", "-E", "--encoding", "--max-depth", "--max-filesize", "--color", "--colour", "-j", "--threads", "-M",
        "--max-columns", "--ignore-file", "--path-separator", "--context-separator", "--engine",
    ];
    const GREP: &[&str] = &["--directories", "-D", "--devices", "--binary-files", "--label", "--exclude-from"];
    BOTH.contains(&w) || if rg { RG.contains(&w) } else { GREP.contains(&w) }
}

/// The words of a command line with their quotes removed: `rg -n "fn foo" src` is `rg`, `-n`, `fn foo`, `src`.
fn shell_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut cur, mut quote, mut open) = (String::new(), None, false);
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                open = true;
            }
            None if c.is_whitespace() => {
                if open || !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                    open = false;
                }
            }
            None => cur.push(c),
        }
    }
    if open || !cur.is_empty() {
        words.push(cur);
    }
    words
}
