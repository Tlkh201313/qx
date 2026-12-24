//! Reading one file for matches, and the cache of file contents.

use super::*;

pub(super) struct ScanFile {
    pub(super) path: PathBuf,
    pub(super) matches: Vec<Match>,
    pub(super) total: usize,
    pub(super) binary: bool,
    pub(super) large: bool,
    pub(super) error: bool,
}

/// What a search found in a file the last time it read it, valid while the index still reports the
/// same mtime. Opening and reading a file costs 100-200 us on Windows even when it is cached by the OS;
/// a search over a settled workspace is then pure memory.
pub(super) enum Cached {
    Text(std::sync::Arc<str>),
    Binary,
}

pub(super) static CONTENT: std::sync::RwLock<Option<HashMap<PathBuf, (SystemTime, Cached)>>> = std::sync::RwLock::new(None);
pub(super) static CONTENT_BYTES: AtomicUsize = AtomicUsize::new(0);
pub(super) const MAX_CONTENT_BYTES: usize = 32 << 20;
pub(super) const MAX_CACHED_FILE: usize = 256 << 10;

/// A file written less than this long ago is read fresh: its writer may still be going.
pub(super) const SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

pub(super) fn content_get(path: &Path, mtime: SystemTime) -> Option<Cached> {
    let guard = CONTENT.read().ok()?;
    let (m, c) = guard.as_ref()?.get(path)?;
    if *m != mtime {
        return None;
    }
    Some(match c {
        Cached::Text(t) => Cached::Text(t.clone()),
        Cached::Binary => Cached::Binary,
    })
}

pub(super) fn count_cold_files(files: &[(PathBuf, Option<SystemTime>)]) -> usize {
    let Ok(guard) = CONTENT.read() else { return files.len() };
    let Some(map) = guard.as_ref() else { return files.len() };
    files
        .iter()
        .filter(|(p, m)| m.is_none_or(|mt| map.get(p).is_none_or(|(cached_m, _)| *cached_m != mt)))
        .count()
}

pub(super) fn content_put(path: &Path, mtime: SystemTime, what: Cached) {
    if SystemTime::now().duration_since(mtime).map_or(true, |age| age < SETTLE) {
        return;
    }
    let size = match &what {
        Cached::Text(t) => t.len() + 128,
        Cached::Binary => 128,
    };
    if let Ok(mut guard) = CONTENT.write() {
        let map = guard.get_or_insert_with(HashMap::new);
        // Full: start over. Refusing new files would keep the oldest ones (and deleted ones) for the whole
        // session and stop the cache helping; a cleared one refills with what is searched now.
        if CONTENT_BYTES.load(Ordering::Relaxed) + size > MAX_CONTENT_BYTES {
            map.clear();
            map.shrink_to_fit();
            CONTENT_BYTES.store(0, Ordering::Relaxed);
        }
        if let Some((_, old)) = map.insert(path.to_path_buf(), (mtime, what)) {
            let old_size = match old {
                Cached::Text(t) => t.len() + 128,
                Cached::Binary => 128,
            };
            CONTENT_BYTES.fetch_sub(old_size.min(CONTENT_BYTES.load(Ordering::Relaxed)), Ordering::Relaxed);
        }
        CONTENT_BYTES.fetch_add(size, Ordering::Relaxed);
    }
}

/// The index saw `path` change: what is cached for it no longer counts, even when the rewrite kept
/// its mtime. With `tree`, everything cached below it goes too (a folder was removed or renamed away).
pub(crate) fn content_forget(path: &Path, tree: bool) {
    let Ok(mut guard) = CONTENT.write() else { return };
    let Some(map) = guard.as_mut() else { return };
    let size = |c: &Cached| match c {
        Cached::Text(t) => t.len() + 128,
        Cached::Binary => 128,
    };
    let mut freed = map.remove(path).map_or(0, |(_, c)| size(&c));
    if tree {
        map.retain(|k, (_, c)| {
            let keep = !k.starts_with(path);
            if !keep {
                freed += size(c);
            }
            keep
        });
    }
    CONTENT_BYTES.fetch_sub(freed.min(CONTENT_BYTES.load(Ordering::Relaxed)), Ordering::Relaxed);
}

pub(super) fn scan_file(path: &Path, indexed: Option<SystemTime>, matcher: &Matcher, fast: Option<&regex::Regex>, max_line_chars: usize, max_store: usize) -> ScanFile {
    let mut sf = ScanFile {
        path: path.to_path_buf(),
        matches: Vec::new(),
        total: 0,
        binary: false,
        large: false,
        error: false,
    };
    if let Some(m) = indexed {
        match content_get(path, m) {
            Some(Cached::Binary) => {
                sf.binary = true;
                return sf;
            }
            Some(Cached::Text(text)) => {
                scan_text(&text, matcher, fast, max_line_chars, max_store, &mut sf);
                return sf;
            }
            None => {}
        }
    }
    let Ok(md) = fs::metadata(path) else {
        sf.error = true;
        return sf;
    };
    if !md.is_file() {
        return sf;
    }
    if md.len() > MAX_GREP_FILE_BYTES {
        if md.len() > MAX_GREP_STREAM_BYTES {
            sf.large = true;
            return sf;
        }
        scan_stream(path, matcher, fast, max_line_chars, max_store, &mut sf);
        return sf;
    }
    let bytes = match read_unless_binary(path, md.len()) {
        Ok(Some(b)) => b,
        Ok(None) => {
            sf.binary = true;
            if let Some(m) = indexed {
                content_put(path, m, Cached::Binary);
            }
            return sf;
        }
        Err(_) => {
            sf.error = true;
            return sf;
        }
    };
    let cacheable = indexed.filter(|_| bytes.len() <= MAX_CACHED_FILE);
    let text = crate::exec::decode_owned(bytes);
    if let Some(m) = cacheable {
        content_put(path, m, Cached::Text(std::sync::Arc::from(text.as_str())));
    }
    scan_text(&text, matcher, fast, max_line_chars, max_store, &mut sf);
    sf
}

/// The file's bytes, or `None` when its first 8 KB hold a NUL (a binary: the rest is never read).
pub(super) fn read_unless_binary(path: &Path, len: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(len as usize + 1);
    Read::by_ref(&mut f).take(8192).read_to_end(&mut bytes)?;
    if is_binary(&bytes) {
        return Ok(None);
    }
    f.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

pub(super) fn scan_text(text: &str, matcher: &Matcher, fast: Option<&regex::Regex>, max_line_chars: usize, max_store: usize, sf: &mut ScanFile) {
    // A byte-order mark is not part of the first line: `^fn` must match it.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match fast {
        Some(re) => scan_buffer(text, 1, re, matcher, max_line_chars, max_store, sf),
        None => {
            if text.is_empty() {
                return;
            }
            let text = text.strip_suffix('\n').unwrap_or(text);
            for (idx, line) in text.split('\n').enumerate() {
                let line = line.strip_suffix('\r').unwrap_or(line);
                if !matcher.is_match(line) {
                    continue;
                }
                sf.total += 1;
                if sf.matches.len() < max_store {
                    sf.matches.push(make_match(idx + 1, line, max_line_chars, matcher));
                }
            }
        }
    }
}

/// Search the whole text at once and look only at the lines the search lands on. `re` is a
/// multi-line version of the pattern that finds a superset of the matching lines; each line it
/// names is then judged by the exact per-line `matcher`, so the answer is the same as testing
/// every line, without testing the lines that cannot match.
pub(super) fn scan_buffer(text: &str, first_line: usize, re: &regex::Regex, matcher: &Matcher, max_line_chars: usize, max_store: usize, sf: &mut ScanFile) {
    let bytes = text.as_bytes();
    let (mut cursor, mut counted_to, mut line_no) = (0usize, 0usize, first_line);
    while cursor <= text.len() {
        let Some(m) = re.find_at(text, cursor) else { break };
        let s = m.start();
        // After the last line break there is no line: `^$` or `x*` would report an empty one.
        if s == text.len() && (s == 0 || bytes[s - 1] == b'\n') {
            break;
        }
        let ls = bytes[..s].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let le = bytes[s..].iter().position(|&b| b == b'\n').map_or(text.len(), |i| s + i);
        let line = text[ls..le].strip_suffix('\r').unwrap_or(&text[ls..le]);
        cursor = le + 1;
        if !matcher.is_match(line) {
            continue;
        }
        line_no += bytes[counted_to..ls].iter().filter(|&&b| b == b'\n').count();
        counted_to = ls;
        sf.total += 1;
        if sf.matches.len() < max_store {
            sf.matches.push(make_match(line_no, line, max_line_chars, matcher));
        }
    }
}

/// The multi-line search expression for `scan_buffer`, when it is certain to find every line the
/// per-line matcher would accept: a pattern with no anchors or flags that mean something different
/// on a whole text than on one line.
pub(super) fn fast_regex(pattern: &str, text: bool, ignore_case: bool) -> Option<regex::Regex> {
    let ci = if ignore_case { "(?i)" } else { "" };
    let source = if text {
        if pattern.is_empty() {
            return None;
        }
        format!("{ci}{}", regex::escape(pattern))
    } else {
        let p = pattern;
        if p.is_empty() || p.contains("\\A") || p.contains("\\z") || p.contains("\\Z") || p.contains("\\n") || p.contains("\\r") {
            return None;
        }
        // Only plain groups and `(?i)`: any other flag could change what `^`, `$` or `.` mean.
        let mut rest = p;
        while let Some(i) = rest.find("(?") {
            let after = &rest[i + 2..];
            if !(after.starts_with(':') || after.starts_with("i)") || after.starts_with("P<") || after.starts_with('<')) {
                return None;
            }
            rest = after;
        }
        format!("(?mR){ci}{p}")
    };
    regex::RegexBuilder::new(&source).size_limit(32 * 1024 * 1024).build().ok()
}

/// Reads past the rest of the current line. False on a read error.
pub(super) fn skip_line(r: &mut impl std::io::BufRead) -> bool {
    loop {
        let (done, used) = match r.fill_buf() {
            Ok([]) => return true,
            Ok(b) => match b.iter().position(|&c| c == b'\n') {
                Some(i) => (true, i + 1),
                None => (false, b.len()),
            },
            Err(_) => return false,
        };
        r.consume(used);
        if done {
            return true;
        }
    }
}

/// A file too big to load whole is searched line by line.
pub(super) fn scan_stream(path: &Path, matcher: &Matcher, fast: Option<&regex::Regex>, max_line_chars: usize, max_store: usize, sf: &mut ScanFile) {
    use std::io::{BufRead, BufReader, Read};
    let Ok(f) = fs::File::open(path) else {
        sf.error = true;
        return;
    };
    const LONG_LINE: usize = 16 << 20;
    let mut r = BufReader::with_capacity(1 << 20, f);
    match r.fill_buf() {
        Ok(head) if head.iter().take(8192).any(|&b| b == 0) => {
            sf.binary = true;
            return;
        }
        Err(_) => {
            sf.error = true;
            return;
        }
        _ => {}
    }
    // As in `scan_text`: the mark is not part of the first line.
    if r.fill_buf().is_ok_and(|h| h.starts_with(b"\xEF\xBB\xBF")) {
        r.consume(3);
    }
    if let Some(re) = fast {
        // 4 MB at a time, cut at the last line break: the whole-buffer search at memory speed.
        const CHUNK: usize = 4 << 20;
        let mut skipping = false;
        let mut carry: Vec<u8> = Vec::new();
        let mut first_line = 1usize;
        let mut block = vec![0u8; CHUNK];
        loop {
            let Ok(n) = r.read(&mut block) else {
                sf.error = true;
                return;
            };
            let mut fresh = &block[..n];
            if skipping {
                // The rest of a line already searched as a prefix: dropped up to its line break.
                match fresh.iter().position(|&b| b == b'\n') {
                    Some(i) => {
                        skipping = false;
                        fresh = &fresh[i + 1..];
                    }
                    None if n == 0 => return,
                    None => continue,
                }
            }
            carry.extend_from_slice(fresh);
            let cut = if n == 0 { carry.len() } else { carry.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1) };
            if cut > 0 {
                let text = String::from_utf8_lossy(&carry[..cut]);
                scan_buffer(&text, first_line, re, matcher, max_line_chars, max_store, sf);
                first_line += carry[..cut].iter().filter(|&&b| b == b'\n').count();
                carry.drain(..cut);
            } else if carry.len() > LONG_LINE {
                // One line this long (a minified bundle, a data blob) would be held whole: only its first
                // LONG_LINE bytes are searched, as one line, and the rest is skipped.
                let text = String::from_utf8_lossy(&carry);
                scan_buffer(&text, first_line, re, matcher, max_line_chars, max_store, sf);
                first_line += 1;
                carry.clear();
                skipping = true;
            }
            if n == 0 {
                return;
            }
        }
    }
    let mut buf = Vec::new();
    let mut idx = 0usize;
    loop {
        buf.clear();
        // At most LONG_LINE bytes of a line are held; the rest of a longer one is read past and dropped.
        match (&mut r).take(LONG_LINE as u64).read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if n == LONG_LINE && buf.last() != Some(&b'\n') && !skip_line(&mut r) {
                    sf.error = true;
                    break;
                }
            }
            Err(_) => {
                sf.error = true;
                break;
            }
        }
        idx += 1;
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        if !matcher.is_match(line) {
            continue;
        }
        sf.total += 1;
        if sf.matches.len() < max_store {
            sf.matches.push(make_match(idx, line, max_line_chars, matcher));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::search::testing::*;

    struct CountingReader<R> {
        inner: R,
        read: std::rc::Rc<std::cell::Cell<usize>>,
    }

    #[test]
    fn grep_sees_a_rewrite_that_keeps_the_size_and_the_mtime() {
        let _turn = index_turn();
        let dir = tmp("grep-same-mtime");
        let f = dir.join("a.rs");
        fs::write(&f, "fn alpha() {}\n").unwrap();
        // Settled (older than SETTLE), so the first search caches the content under this mtime.
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        let set = || fs::OpenOptions::new().write(true).open(&f).unwrap().set_modified(old).unwrap();
        set();
        crate::index::ensure(&dir);
        assert!(crate::index::snapshot(&fs::canonicalize(&dir).unwrap()).is_some(), "an index was built");
        let g = |pat: &str| invoke(&dir, "grep", json!({"pattern": pat})).text;
        assert!(g("alpha").contains("a.rs"), "{}", g("alpha"));
        fs::write(&f, "fn omega() {}\n").unwrap();
        set();
        assert!(g("alpha").contains("No matches"), "{}", g("alpha"));
        assert!(g("omega").contains("a.rs"), "{}", g("omega"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_ignore_case_reaches_the_fast_path_for_regex_and_literal() {
        let dir = tmp("grep-ci");
        fs::write(dir.join("a.txt"), "Hello world\nhello world\nHELLO WORLD\nnothing\n").unwrap();
        for args in [
            json!({"pattern":"hello","ignore_case":true}),
            json!({"pattern":"hel+o","ignore_case":true}),
            json!({"pattern":"hello","ignore_case":true,"literal":true}),
        ] {
            let r = invoke(&dir, "grep", args.clone());
            assert!(r.text.contains("Found 3 matches"), "{args}: {}", r.text);
        }
        let r = invoke(&dir, "grep", json!({"pattern":"hello"}));
        assert!(r.text.contains("Found 1 match"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_reports_no_phantom_empty_line_at_the_end_of_a_file() {
        let dir = tmp("grep-phantom");
        fs::write(dir.join("two.txt"), "a\nb\n").unwrap();
        fs::write(dir.join("gap.txt"), "a\n\nb\n").unwrap();
        // Fast path (anchors only) and the per-line path (`\r` keeps it off the fast path).
        for pat in ["^$", "^$|\\r"] {
            let r = invoke(&dir, "grep", json!({"pattern": pat}));
            assert!(r.text.contains("Found 1 match in 1 file") && r.text.contains("2: "), "{pat}: {}", r.text);
            assert!(!r.text.contains("two.txt"), "{pat}: {}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_shows_the_part_of_a_long_line_that_matched() {
        let dir = tmp("grep-window");
        let line = format!("{}NEEDLE{}\n", "x".repeat(3000), "y".repeat(3000));
        fs::write(dir.join("min.js"), line).unwrap();
        for ci in [false, true] {
            let r = invoke(&dir, "grep", json!({"pattern": "needle", "ignore_case": true, "literal": ci}));
            assert!(r.text.contains("NEEDLE") && r.text.contains("truncated"), "{}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn streamed_grep_does_not_hold_a_huge_single_line() {
        let dir = tmp("grep-longline");
        let path = dir.join("blob.txt");
        // One 20 MB line (more than the 16 MB held), then two normal lines.
        let mut text = format!("NEEDLE first{}\n", "z".repeat(20 << 20));
        text.push_str("plain\nNEEDLE last\n");
        fs::write(&path, text).unwrap();
        let matcher = regex::Regex::new("NEEDLE").unwrap();
        let fast = fast_regex("NEEDLE", true, false).unwrap();
        let mut sf = ScanFile { path: path.clone(), matches: Vec::new(), total: 0, binary: false, large: false, error: false };
        scan_stream(&path, &matcher, Some(&fast), 200, 10, &mut sf);
        let lines: Vec<usize> = sf.matches.iter().map(|m| m.line).collect();
        assert_eq!(lines, [1, 3], "{:?}", sf.matches.iter().map(|m| (m.line, m.text.len())).collect::<Vec<_>>());
        assert!(sf.matches[0].text.len() < 400);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_line_by_line_path_does_not_hold_a_huge_single_line_either() {
        let dir = tmp("grep-longline-slow");
        let path = dir.join("blob.txt");
        let mut text = format!("NEEDLE first{}\n", "z".repeat(20 << 20));
        text.push_str("plain\nNEEDLE last\n");
        fs::write(&path, text).unwrap();
        let matcher = regex::Regex::new("NEEDLE").unwrap();
        let mut sf = ScanFile { path: path.clone(), matches: Vec::new(), total: 0, binary: false, large: false, error: false };
        scan_stream(&path, &matcher, None, 200, 10, &mut sf);
        let lines: Vec<usize> = sf.matches.iter().map(|m| m.line).collect();
        assert_eq!(lines, [1, 3], "{:?}", sf.matches.iter().map(|m| (m.line, m.text.len())).collect::<Vec<_>>());
        assert!(!sf.error && sf.matches[0].text.len() < 400);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_windows_come_from_a_stream_that_stops_at_the_last_wanted_line() {
        let text: String = (1..=200_000).map(|i| format!("line {i} padding padding padding\n")).collect();
        let total = text.len();
        let read = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let r = std::io::BufReader::with_capacity(8192, CountingReader { inner: text.as_bytes(), read: read.clone() });
        let got = collect_lines(r, &[(99, 103), (101, 105)], 2000);
        let mut keys: Vec<_> = got.keys().copied().collect();
        keys.sort();
        assert_eq!(keys, (99..=105).collect::<Vec<_>>());
        assert_eq!(got[&100], "line 100 padding padding padding");
        assert!(read.get() < total / 100, "read {} of {total} bytes", read.get());
    }

    #[test]
    fn grep_context_on_a_streamed_file_gives_the_same_lines() {
        let dir = tmp("grep-ctx-stream");
        let mut text = String::new();
        for i in 1..=200_000 {
            if i == 150_000 {
                text.push_str("UNIQUE_NEEDLE_LINE\n");
            } else {
                text.push_str(&format!("filler line number {i} with some padding text\n"));
            }
        }
        assert!(text.len() as u64 > MAX_GREP_FILE_BYTES);
        fs::write(dir.join("big.log"), &text).unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"UNIQUE_NEEDLE_LINE","path":"big.log","context":2}));
        assert!(r.text.contains("149998- filler line number 149998 with some padding text\n"), "{}", r.text);
        assert!(r.text.contains("149999- filler line number 149999"), "{}", r.text);
        assert!(r.text.contains("150000: UNIQUE_NEEDLE_LINE"), "{}", r.text);
        assert!(r.text.contains("150001- filler line number 150001"), "{}", r.text);
        assert!(r.text.contains("150002- filler line number 150002"), "{}", r.text);
        assert!(!r.text.contains("150003-") && !r.text.contains("149997-"), "{}", r.text);
        // A match on the last line has no after-context and does not fail.
        fs::write(dir.join("tail.log"), format!("{text}UNIQUE_NEEDLE_TAIL\n")).unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"UNIQUE_NEEDLE_TAIL","path":"tail.log","context":2}));
        assert!(r.text.contains("200001: UNIQUE_NEEDLE_TAIL") && r.text.contains("200000- filler"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A full content cache starts over instead of refusing every new file for the rest of the session.
    #[test]
    fn a_full_content_cache_clears_and_caches_new_files_again() {
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let chunk: std::sync::Arc<str> = std::sync::Arc::from("x".repeat(200 << 10).as_str());
        let puts = MAX_CONTENT_BYTES / (200 << 10) + 8;
        for i in 0..puts {
            content_put(Path::new(&format!("full-cache-test-{i}")), old, Cached::Text(chunk.clone()));
        }
        let last = Path::new("full-cache-test-last");
        content_put(last, old, Cached::Text(chunk));
        assert!(content_get(last, old).is_some(), "a new file is cached after the cache filled");
        assert!(CONTENT_BYTES.load(Ordering::Relaxed) <= MAX_CONTENT_BYTES, "the cache stays within its cap");
    }

    impl<R: std::io::Read> std::io::Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read.set(self.read.get() + n);
            Ok(n)
        }
    }
}
