//! Glob patterns and the `glob` op.

use super::*;

pub(in crate::fsops) fn glob(root: &Root, args: &Value, paths: &mut PathList) -> Result<Reply, FsError> {
    let pattern = req_str(args, "pattern")?;
    let reply = glob_once(root, args, pattern, paths);
    // `app/[id]/*.tsx` and `pages/[id].tsx` name a folder or file called `[id]`, which as a pattern is a
    // one-letter class. When that finds nothing, every bracket is tried as a plain character.
    let nothing = match &reply {
        Ok(r) => r.structured["count"] == 0,
        Err(e) => e.code == SCAN_CAPPED,
    };
    if nothing && pattern.contains('[') {
        if let Some(retry) = glob_once(root, args, &pattern.replace('[', "[[]"), paths).ok().filter(|r| r.structured["count"] != 0) {
            return Ok(retry);
        }
    }
    reply
}

pub(super) fn glob_once(root: &Root, args: &Value, pattern: &str, paths: &mut PathList) -> Result<Reply, FsError> {
    if pattern.starts_with('!') {
        return Err(FsError::new("FS_UNSUPPORTED", "negated glob patterns are not supported by qx").fb("glob"));
    }
    let raw_path = path_arg(args).unwrap_or(".");
    let root_path = root.resolve_read(raw_path).map_err(|e| e.fb("glob"))?;
    let patterns = expand_braces(&relative_pattern(pattern, &root_path));
    let max_results = usize_arg(
        args,
        if args.get("max_results").is_none_or(Value::is_null) { "limit" } else { "max_results" },
        DEFAULT_GLOB_RESULTS,
        1,
        MAX_GLOB_RESULTS,
    )?;
    let ignore_case = bool_arg(args, "ignore_case", false);
    // Asking for a generated directory by name (`node_modules/**`) is asking to look inside it.
    let all = bool_arg(args, "all", false)
        || patterns.iter().any(|p| names_skipped_dir(p) || names_ignored_dir(&root_path, p))
        || names_skipped_dir(raw_path);
    let globs = compile_globs(&patterns, ignore_case);
    let mut skipped: Vec<String> = Vec::new();

    let mut hits = Newest::new();
    let mut count = 0usize;
    let scanned: usize;
    let mut scan_capped = false;

    let md = fs::metadata(&root_path)
        .map_err(|e| FsError::io(format!("cannot stat \"{raw_path}\""), e).fb("glob"))?;
    if md.is_file() {
        scanned = 1;
        let rel = root_path
            .file_name()
            .map(|s| s.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if matches_any(&globs, &rel, &rel, &mut GlobScratch::default()) {
            count = 1;
            keep_newest(&mut hits, max_results, md.modified().unwrap_or(UNIX_EPOCH), &root_path);
        }
    } else {
        // Match inside the walk: only hits are stored, and a hit's mtime comes from the directory entry
        // (free on Windows) instead of a second stat. Each walker thread keeps its own newest hits;
        // the newest `max_results` of all of them are the newest overall, whatever order they arrive in.
        // Patterns with a directory part (`src/**/*.rs`) can only match below it: read just that range.
        let mut hints: Vec<String> = Vec::new();
        if !ignore_case && patterns.iter().all(|p| p.contains('/') && !literal_dir(p).is_empty()) {
            let mut dirs: Vec<String> = patterns.iter().map(|p| literal_dir(p)).collect();
            // By path component, not by string: `src-x` sorts before `src/a`, which would hide that `src` covers it.
            dirs.sort_by(|a, b| a.split('/').cmp(b.split('/')));
            // Exact case on every platform: the matcher is case-sensitive, so `Src` and `src/deep` are different ranges.
            dirs.dedup_by(|b, a| b == a || b.strip_prefix(a.as_str()).is_some_and(|rest| rest.starts_with('/')));
            hints = dirs;
        }
        // No `**` and a `/` in every pattern: a match lies as many directories down as the pattern has.
        let max_depth = if patterns.iter().all(|p| p.contains('/') && !p.contains("**")) {
            patterns.iter().map(|p| p.split('/').count() - 1).max()
        } else {
            None
        };
        let (parts, skipped_dirs) = walk_bounded(&root_path, all, &hints, max_depth, GlobPart::default, |part, p, meta| {
            part.walked += 1;
            let rel = p
                .strip_prefix(&root_path)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            let base = p
                .file_name()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            if matches_any(&globs, &rel, &base, &mut part.scratch) {
                part.count += 1;
                keep_newest(&mut part.hits, max_results, meta.modified(), p);
            }
        });
        skipped = skipped_dirs;
        let mut walked = 0usize;
        for part in parts {
            walked += part.walked;
            count += part.count;
            for Reverse((modified, Reverse(p))) in part.hits {
                keep_newest(&mut hits, max_results, modified, &p);
            }
        }
        scan_capped = walked >= walk_cap();
        scanned = walked;
    }

    let mut hits: Vec<(SystemTime, PathBuf)> = hits.into_iter().map(|Reverse((t, Reverse(p)))| (t, p)).collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let shown = hits.len().min(max_results);
    let mut out = String::new();
    if scan_capped {
        if count == 0 {
            return Err(capped_without_a_hit(root, &root_path, scanned));
        }
        out.push_str(&capped_note(root, &root_path, scanned));
    }
    for (_, p) in hits.iter().take(shown) {
        let path = root.display(p);
        paths.push(&path);
        out.push_str(&path);
        out.push('\n');
    }
    if count == 0 {
        out.push_str("No files found.\n");
        out.push_str(&outside_note(&patterns, &root_path));
    } else if count > shown {
        // Point at qx's own knob: a native glob returns fewer paths, not more.
        let more = if shown < MAX_GLOB_RESULTS {
            format!("raise `max_results` (up to {MAX_GLOB_RESULTS}) or narrow the pattern")
        } else {
            "narrow the pattern".to_string()
        };
        out.push_str(&format!(
            "[qx] showing {shown} of {}{count} paths; {more}.\n",
            if scan_capped { "at least " } else { "" },
        ));
    }
    // Said only when nothing was found: with hits the line is ~45 tokens on every call, and the
    // `all` option is in the tool's description.
    if count == 0 && !skipped.is_empty() {
        out.push_str(&skip_note(&skipped));
    }
    Ok(Reply {
        text: out,
        structured: json!({
            "op": "glob",
            "path": root.display(&root_path),
            "count": count,
            "shown": shown,
            "truncated": count > shown || scan_capped,
            "scan_capped": scan_capped,
            "scanned": scanned,
        }),
        ..Reply::default()
    })
}

/// The newest hits of a glob, as a min-heap whose top is the worst one kept: memory stays
/// bounded and a late, newer file still displaces an older one.
pub(super) type Newest = BinaryHeap<Reverse<(SystemTime, Reverse<PathBuf>)>>;

/// What one walker thread found.
#[derive(Default)]
pub(super) struct GlobPart {
    pub(super) hits: Newest,
    pub(super) count: usize,
    pub(super) walked: usize,
    pub(super) scratch: GlobScratch,
}

pub(super) fn keep_newest(hits: &mut Newest, max_results: usize, modified: SystemTime, p: &Path) {
    if hits.len() < max_results || hits.peek().is_some_and(|Reverse((t, _))| modified >= *t) {
        hits.push(Reverse((modified, Reverse(p.to_path_buf()))));
        if hits.len() > max_results {
            hits.pop();
        }
    }
}

pub(super) fn compile_globs(patterns: &[String], ignore_case: bool) -> Vec<Glob> {
    patterns.iter().map(|p| Glob::new(p, ignore_case)).collect()
}

pub(super) fn matches_any(globs: &[Glob], rel: &str, base: &str, scratch: &mut GlobScratch) -> bool {
    globs.iter().any(|g| g.matches(if g.has_slash { rel } else { base }, scratch))
}

pub(in crate::fsops) fn filter_paths_by_include(paths: &mut Vec<PathBuf>, rel_to: &Path, include: &str) -> Result<(), FsError> {
    if split_top_level(include).len() > 1 {
        return Err(FsError::arg(
            "include takes one glob; comma-separated lists are not supported (use *.{a,b})",
        ));
    }
    if include.starts_with('!') {
        return Err(FsError::new(
            "FS_UNSUPPORTED",
            "negated include globs are not supported; search with a narrower include",
        ));
    }
    let patterns = expand_braces(&relative_pattern(include, rel_to));
    let globs = compile_globs(&patterns, false);
    let mut scratch = GlobScratch::default();
    paths.retain(|p| {
        let rel = p
            .strip_prefix(rel_to)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        let base = p.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
        matches_any(&globs, &rel, &base, &mut scratch)
    });
    Ok(())
}

/// A glob is matched against paths relative to the searched folder: `./src/**` and `<folder>/src/**`
/// mean `src/**`, and would otherwise match nothing.
pub(super) fn relative_pattern(pattern: &str, base: &Path) -> String {
    let mut p = pattern.replace('\\', "/");
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    let b = base.to_string_lossy().replace('\\', "/");
    let b = b.strip_prefix("//?/").unwrap_or(&b).trim_end_matches('/');
    if p.len() > b.len() && p.is_char_boundary(b.len()) && p[..b.len()].eq_ignore_ascii_case(b) && p.as_bytes()[b.len()] == b'/' {
        return p[b.len() + 1..].to_string();
    }
    p
}

/// A pattern that is still absolute after `relative_pattern` points outside the searched folder and can never match.
pub(super) fn outside_note(patterns: &[String], root: &Path) -> String {
    let absolute = |p: &str| p.starts_with('/') || matches!(p.as_bytes(), [d, b':', b'/', ..] if d.is_ascii_alphabetic());
    if patterns.iter().any(|p| absolute(p)) {
        format!("[qx] an absolute pattern lies outside the searched folder {}; give that folder as `path` and keep the pattern relative.\n", root.display())
    } else {
        String::new()
    }
}

pub(super) fn expand_braces(pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    expand_braces_into(pattern, 0, &mut out);
    if out.is_empty() {
        out.push(pattern.to_string());
    }
    out
}

pub(super) fn expand_braces_into(pattern: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 8 || out.len() >= 32 {
        out.push(pattern.to_string());
        return;
    }
    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        let mut level = 0i32;
        let mut j = i;
        while j < bytes.len() {
            match bytes[j] {
                b'{' => level += 1,
                b'}' => {
                    level -= 1;
                    if level == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let inner = &pattern[i + 1..j];
        let parts = split_top_level(inner);
        if parts.len() > 1 {
            for part in parts {
                let mut next = String::with_capacity(pattern.len());
                next.push_str(&pattern[..i]);
                next.push_str(part);
                next.push_str(&pattern[j + 1..]);
                expand_braces_into(&next, depth + 1, out);
                if out.len() >= 32 {
                    return;
                }
            }
            return;
        }
        i = j + 1;
    }
    out.push(pattern.to_string());
}

pub(super) fn split_top_level(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut level = 0i32;
    let mut start = 0usize;
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'{' => level += 1,
            b'}' => level -= 1,
            b',' if level == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// One glob pattern, analysed once per call: matching a path then reuses the caller's scratch and
/// allocates nothing.
pub(super) struct Glob {
    /// A pattern with a `/` is matched against the relative path, one without against the name.
    pub(super) has_slash: bool,
    pub(super) ignore_case: bool,
    pub(super) fast: Option<FastGlob>,
    /// The pattern's chars, folded the way the text will be.
    pub(super) chars: Vec<char>,
}

/// The shapes that cover nearly every real pattern: `LIT`, `*LIT`, `**/LIT` and `**/*LIT`, where LIT
/// has no glob character. `**/LIT` needs LIT to start a path segment, while the `*` of `**/*LIT` may
/// start inside a name; `*` cannot cross '/'. Matched by a byte compare.
pub(super) struct FastGlob {
    pub(super) lit: String,
    pub(super) anywhere: bool,
    pub(super) star: bool,
    pub(super) segment: bool,
}

/// Per-thread buffers for the general matcher: the folded text and its memo table.
#[derive(Default)]
pub(super) struct GlobScratch {
    pub(super) text: Vec<char>,
    pub(super) memo: Vec<u8>,
}

/// Char by char, so `Ä` and `ä` meet the way Windows names do; each char folds alike wherever it sits.
pub(super) fn fold_into(s: &str, ignore_case: bool, out: &mut Vec<char>) {
    out.clear();
    if ignore_case && s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase() as char));
    } else if ignore_case {
        out.extend(s.chars().flat_map(char::to_lowercase));
    } else {
        out.extend(s.chars());
    }
}

impl Glob {
    pub(super) fn new(pattern: &str, ignore_case: bool) -> Self {
        let mut chars = Vec::new();
        fold_into(pattern, ignore_case, &mut chars);
        Self { has_slash: pattern.contains('/'), ignore_case, fast: FastGlob::new(pattern, ignore_case), chars }
    }

    pub(super) fn matches(&self, text: &str, scratch: &mut GlobScratch) -> bool {
        match &self.fast {
            Some(f) => f.matches(text, self.ignore_case),
            None => self.general(text, scratch),
        }
    }

    pub(super) fn general(&self, text: &str, scratch: &mut GlobScratch) -> bool {
        fold_into(text, self.ignore_case, &mut scratch.text);
        scratch.memo.clear();
        scratch.memo.resize((self.chars.len() + 1) * (scratch.text.len() + 1), 0);
        glob_go(&self.chars, 0, &scratch.text, 0, &mut scratch.memo)
    }
}

impl FastGlob {
    pub(super) fn new(pattern: &str, ignore_case: bool) -> Option<Self> {
        let plain = |s: &str| !s.contains(['*', '?', '[', '\\']);
        // (literal, `**/` prefix, `*` prefix, literal must start a path segment)
        let (lit, anywhere, star, segment) = if let Some(rest) = pattern.strip_prefix("**/") {
            match rest.strip_prefix('*') {
                Some(lit) => (lit, true, false, false),
                None => (rest, true, false, true),
            }
        } else if let Some(lit) = pattern.strip_prefix('*') {
            (lit, false, true, false)
        } else {
            (pattern, false, false, false)
        };
        // The byte compare folds ASCII only.
        if !plain(lit) || (ignore_case && !lit.is_ascii()) {
            return None;
        }
        Some(Self { lit: lit.to_string(), anywhere, star, segment })
    }

    pub(super) fn matches(&self, text: &str, ignore_case: bool) -> bool {
        let (t, l) = (text.as_bytes(), self.lit.as_bytes());
        let eq = |a: &[u8]| if ignore_case { a.eq_ignore_ascii_case(l) } else { a == l };
        if self.anywhere {
            t.len() >= l.len()
                && eq(&t[t.len() - l.len()..])
                && (!self.segment || t.len() == l.len() || t[t.len() - l.len() - 1] == b'/')
        } else if self.star {
            t.len() >= l.len() && eq(&t[t.len() - l.len()..]) && !t[..t.len() - l.len()].contains(&b'/')
        } else {
            t.len() == l.len() && eq(t)
        }
    }
}

pub(super) fn glob_go(
    p: &[char],
    i: usize,
    t: &[char],
    k: usize,
    memo: &mut [u8],
) -> bool {
    let slot = i * (t.len() + 1) + k; // 0 = unknown, 1 = no match, 2 = match
    if memo[slot] != 0 {
        return memo[slot] == 2;
    }
    let result = if i == p.len() {
        k == t.len()
    } else {
        match p[i] {
            '*' => {
                if i + 1 < p.len() && p[i + 1] == '*' {
                    let j = i + 2;
                    if j < p.len() && p[j] == '/' {
                        // `**/` swallows whole directories: what follows starts a path segment.
                        let at_segment = k == 0 || t[k - 1] == '/';
                        (at_segment && glob_go(p, j + 1, t, k, memo))
                            || (k < t.len() && glob_go(p, i, t, k + 1, memo))
                    } else {
                        glob_go(p, j, t, k, memo) || (k < t.len() && glob_go(p, i, t, k + 1, memo))
                    }
                } else {
                    glob_go(p, i + 1, t, k, memo)
                        || (k < t.len() && t[k] != '/' && glob_go(p, i, t, k + 1, memo))
                }
            }
            '?' => k < t.len() && t[k] != '/' && glob_go(p, i + 1, t, k + 1, memo),
            '[' => {
                if let Some((matched, next)) = class_match(p, i, t.get(k).copied()) {
                    // `[!a]` "matches" the end of the text; stepping past it would index outside the memo.
                    matched && k < t.len() && glob_go(p, next, t, k + 1, memo)
                } else {
                    k < t.len() && t[k] == '[' && glob_go(p, i + 1, t, k + 1, memo)
                }
            }
            '\\' if i + 1 < p.len() => {
                k < t.len() && t[k] == p[i + 1] && glob_go(p, i + 2, t, k + 1, memo)
            }
            c => k < t.len() && t[k] == c && glob_go(p, i + 1, t, k + 1, memo),
        }
    };
    memo[slot] = if result { 2 } else { 1 };
    result
}

pub(super) fn class_match(p: &[char], start: usize, c: Option<char>) -> Option<(bool, usize)> {
    let mut j = start + 1;
    let negate = j < p.len() && (p[j] == '!' || p[j] == '^');
    if negate {
        j += 1;
    }
    let mut matched = false;
    let mut first = true;
    while j < p.len() && (p[j] != ']' || first) {
        first = false;
        let (lo, next) = if p[j] == '\\' && j + 1 < p.len() {
            (p[j + 1], j + 2)
        } else {
            (p[j], j + 1)
        };
        if next < p.len() && p[next] == '-' && next + 1 < p.len() && p[next + 1] != ']' {
            let hi = p[next + 1];
            if let Some(ch) = c {
                if ch != '/' && ch >= lo && ch <= hi {
                    matched = true;
                }
            }
            j = next + 2;
        } else {
            if c == Some(lo) && lo != '/' {
                matched = true;
            }
            j = next;
        }
    }
    if j >= p.len() {
        return None;
    }
    Some((if negate { !matched } else { matched }, j + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glob_fast(pattern: &str, text: &str, ignore_case: bool) -> Option<bool> {
        FastGlob::new(pattern, ignore_case).map(|f| f.matches(text, ignore_case))
    }

    fn glob_general(pattern: &str, text: &str, ignore_case: bool) -> bool {
        Glob::new(pattern, ignore_case).general(text, &mut GlobScratch::default())
    }

    fn glob_match(pattern: &str, text: &str, ignore_case: bool) -> bool {
        Glob::new(pattern, ignore_case).matches(text, &mut GlobScratch::default())
    }

    #[test]
    fn glob_ignore_case_folds_non_ascii_letters() {
        assert!(glob_match("\u{e4}.txt", "\u{c4}.TXT", true));
        assert!(glob_match("**/*\u{e4}.txt", "dir/X\u{c4}.TXT", true));
        assert!(glob_match("*.txt", "\u{c4}.TXT", true));
        assert!(!glob_match("\u{e4}.txt", "\u{c4}.TXT", false));
    }

    #[test]
    fn an_absolute_pattern_outside_the_folder_says_why_it_found_nothing() {
        let dir = tmp("glob-outside");
        let other = tmp("glob-outside-other");
        fs::write(other.join("x.rs"), "fn x() {}\n").unwrap();
        let abs = format!("{}/*.rs", other.display().to_string().replace('\\', "/"));
        let r = invoke(&dir, "glob", json!({"pattern": abs}));
        assert!(r.text.contains("No files found") && r.text.contains("absolute pattern"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern": "fn", "include": abs}));
        assert!(r.text.contains("No matches found") && r.text.contains("absolute pattern"), "{}", r.text);
        let r = invoke(&dir, "glob", json!({"pattern": "*.nothing"}));
        assert!(r.text.contains("No files found") && !r.text.contains("absolute"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&other);
    }

    #[test]
    fn glob_and_include_accept_a_dot_slash_or_absolute_prefix() {
        let dir = tmp("glob-prefix");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src").join("a.rs"), "fn main() {}\n").unwrap();
        let r = invoke(&dir, "glob", json!({"pattern": "./src/*.rs"}));
        assert!(r.text.contains("a.rs"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern": "main", "include": "./src/*.rs"}));
        assert!(r.text.contains("Found 1 match"), "{}", r.text);
        let base = Path::new("C:/proj");
        assert_eq!(relative_pattern("C:\\proj\\src\\**\\*.rs", base), "src/**/*.rs");
        assert_eq!(relative_pattern("c:/proj/src/*.rs", base), "src/*.rs");
        assert_eq!(relative_pattern("C:/projx/src/*.rs", base), "C:/projx/src/*.rs");
        assert_eq!(relative_pattern("././a/*.rs", base), "a/*.rs");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_is_recursive_skips_generated_dirs_and_supports_braces() {
        let dir = tmp("glob");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        fs::write(dir.join("src/a.rs"), "").unwrap();
        fs::write(dir.join("src/b.txt"), "").unwrap();
        fs::write(dir.join("README.md"), "").unwrap();
        fs::write(dir.join("node_modules/x.rs"), "").unwrap();

        let r = invoke(&dir, "glob", json!({"pattern":"**/*.{rs,txt}"}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("src/a.rs"));
        assert!(r.text.contains("src/b.txt"));
        assert!(!r.text.contains("node_modules/x.rs"));
        assert!(!r.text.contains("not searched"), "a search with hits does not repeat the note: {}", r.text);
        let r = invoke(&dir, "glob", json!({"pattern":"**/*.nothing"}));
        assert!(r.text.contains("not searched: node_modules"), "an empty result says what was left out: {}", r.text);
        // Naming the directory, or asking for all, looks inside it.
        let r = invoke(&dir, "glob", json!({"pattern":"node_modules/**/*.rs"}));
        assert!(r.text.contains("node_modules/x.rs"), "{}", r.text);
        let r = invoke(&dir, "glob", json!({"pattern":"**/*.rs", "all": true}));
        assert!(r.text.contains("node_modules/x.rs"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_lists_the_truly_newest_when_matches_exceed_the_cap() {
        let dir = tmp("glob-newest");
        let base = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for i in 0..40u64 {
            let p = dir.join(format!("f{i:02}.txt"));
            fs::write(&p, "").unwrap();
            // f33 is the newest and f21 the second newest, both far past any "first N in walk order" prefix
            let age = match i {
                33 => 1000,
                21 => 900,
                _ => i,
            };
            let f = OpenOptions::new().write(true).open(&p).unwrap();
            f.set_modified(base + std::time::Duration::from_secs(age)).unwrap();
        }
        let r = invoke(&dir, "glob", json!({"pattern":"*.txt","max_results":2}));
        assert!(!r.is_error, "{}", r.text);
        let lines: Vec<&str> = r.text.lines().collect();
        assert!(lines[0].ends_with("f33.txt") && lines[1].ends_with("f21.txt"), "{}", r.text);
        assert_eq!(r.structured["count"], 40);
        assert_eq!(r.structured["shown"], 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn double_star_slash_starts_at_a_path_segment() {
        // `**/name` is "name in any directory", not "anything that ends in name".
        assert!(!glob_match("**/name", "xname", false));
        assert!(!glob_match("**/index.js", "a/reindex.js", false));
        assert!(!glob_match("src/**/mod.rs", "src/a/submod.rs", false));
        assert!(glob_match("**/name", "name", false) && glob_match("**/name", "a/b/name", false));
        assert!(glob_match("src/**/mod.rs", "src/mod.rs", false) && glob_match("src/**/mod.rs", "src/a/b/mod.rs", false));
        // a star after the slash may still start inside a name
        assert!(glob_match("**/*.rs", "xb.rs", false) && glob_match("**/*.rs", "a/xb.rs", false));
    }

    #[test]
    fn glob_fast_path_agrees_with_the_general_matcher() {
        let patterns = ["*.rs", "**/*.rs", "**/name", "**/*", "*", "Cargo.toml", "**/a/b", "*a/b", "x.RS", "**/"];
        let texts = [
            "a.rs", "src/deep/a.rs", "a/.rs", "x.rs/y.rs", "a/b.rs/c", "dir.rs/", "xname", "d/name", "Cargo.toml",
            "a/b", "xa/b", "x/a/b", "x.rs", "X.RS", "src/Z.Rs", "", "caf\u{e9}.rs", "\u{e9}", "n/\u{e9}.rs",
        ];
        for p in patterns {
            for t in texts {
                for ic in [false, true] {
                    assert_eq!(glob_match(p, t, ic), glob_general(p, t, ic), "{p} vs {t} ic={ic}");
                }
            }
        }
        assert!(glob_fast("**/*.rs", "a/b.rs", false) == Some(true) && glob_fast("src/[ab].rs", "x", false).is_none());
        // the general matcher's memo must not alias a trailing negated class onto the next row
        assert!(!glob_match("a[!b]", "a", false) && glob_match("a[!b]*", "ac", false));
    }

    #[test]
    fn glob_matcher_handles_star_star_and_classes() {
        assert!(glob_match("**/*.rs", "src/deep/a.rs", false));
        assert!(!glob_match("*.rs", "src/a.rs", false));
        assert!(glob_match("*.rs", "a.rs", false));
        assert!(glob_match("src/[ab].rs", "src/a.rs", false));
        assert!(!glob_match("src/[!a].rs", "src/a.rs", false));
        assert!(glob_match("src/**/x?.rs", "src/a/b/x1.rs", false));
    }

    #[test]
    fn glob_brackets_in_a_folder_name_are_literal_when_nothing_else_matches() {
        let dir = tmp("glob-brackets");
        fs::create_dir_all(dir.join("app/[id]")).unwrap();
        fs::write(dir.join("app/[id]/page.tsx"), "").unwrap();
        let r = invoke(&dir, "glob", json!({"pattern":"app/[id]/*.tsx"}));
        assert!(r.text.contains("app/[id]/page.tsx"), "{}", r.text);
        assert_eq!(r.structured["count"], 1, "{}", r.text);
        // A real class still works and is not reinterpreted.
        fs::create_dir_all(dir.join("app/i")).unwrap();
        fs::write(dir.join("app/i/x.tsx"), "").unwrap();
        let r = invoke(&dir, "glob", json!({"pattern":"app/[id]/*.tsx"}));
        assert!(r.text.contains("app/i/x.tsx") && !r.text.contains("page.tsx"), "{}", r.text);
        // A file called `[id].tsx`, with and without a folder part.
        fs::create_dir_all(dir.join("pages")).unwrap();
        fs::write(dir.join("pages/[id].tsx"), "").unwrap();
        for pat in ["pages/[id].tsx", "**/[id].tsx", "[id].tsx"] {
            let r = invoke(&dir.join(if pat == "[id].tsx" { "pages" } else { "." }), "glob", json!({"pattern": pat}));
            assert_eq!(r.structured["count"], 1, "{pat}: {}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
