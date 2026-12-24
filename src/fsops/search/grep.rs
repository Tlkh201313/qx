//! The `grep` op: which files, which matches, how they are shown.

use super::*;

/// How one `grep` call matches a line. Plain text is the escaped pattern, so one engine and one
/// case-folding rule serve both.
pub(in crate::fsops) type Matcher = regex::Regex;

pub(in crate::fsops) fn grep(root: &Root, args: &Value, paths: &mut PathList) -> Result<Reply, FsError> {
    let needle = req_str(args, "pattern")?;
    let raw_path = path_arg(args).unwrap_or(".");
    let root_path = root.resolve_read(raw_path).map_err(|e| e.fb("grep"))?;
    if needle.contains(['\n', '\r']) {
        return Err(FsError::arg(
            "pattern is matched line by line: remove the line break (match one line, or one line at a time)",
        )
        .fb("grep"));
    }
    let include = opt_str(args, "include");
    if let Some(inc) = include {
        // A comma inside braces (`*.{ts,tsx}`) is one glob; only a top-level comma is a list.
        if split_top_level(inc).len() > 1 {
            return Err(FsError::arg(
                "include takes one glob; comma-separated lists are not supported (use *.{a,b})",
            )
            .fb("grep"));
        }
        if inc.starts_with('!') {
            return Err(FsError::new(
                "FS_UNSUPPORTED",
                "negated include globs are not supported; search with a narrower include",
            )
            .fb("grep"));
        }
    }
    let include_patterns = include.map(|s| expand_braces(&relative_pattern(s, &root_path)));
    let ignore_case = bool_arg(args, "ignore_case", false);
    let all = bool_arg(args, "all", false)
        || names_skipped_dir(raw_path)
        || include_patterns.as_ref().is_some_and(|ps| ps.iter().any(|p| names_skipped_dir(p) || names_ignored_dir(&root_path, p)));
    let max_matches = usize_arg(
        args,
        if args.get("max_matches").is_none_or(Value::is_null) { "limit" } else { "max_matches" },
        DEFAULT_GREP_MATCHES,
        1,
        MAX_GREP_MATCHES,
    )?;
    let max_line_chars = usize_arg(
        args,
        "max_line_chars",
        DEFAULT_GREP_LINE_CHARS,
        20,
        MAX_READ_LINE_CHARS,
    )?;
    // `context`, `-A`, `-B` and `-C` are grep and Claude Code's own names: models send them unprompted,
    // so they are honoured though the schema does not advertise them.
    let mut context_cut = false;
    let mut ctx = |k: &str| {
        let n = args.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())));
        context_cut |= n.is_some_and(|v| v > MAX_GREP_CONTEXT as u64);
        n.map_or(0, |v| (v as usize).min(MAX_GREP_CONTEXT))
    };
    let c = ctx("context").max(ctx("-C"));
    let (before, after) = (c.max(ctx("-B")), c.max(ctx("-A")));

    // Regex by default, like the dsh grep tool. A pattern that is not a valid regex (`foo(`, a lone `[`)
    // is searched as plain text instead of failing, and the reply says so.
    let build = |p: &str| regex::RegexBuilder::new(p).case_insensitive(ignore_case).size_limit(32 * 1024 * 1024).build();
    let literal = bool_arg(args, "literal", false);
    let mut literal_fallback = false;
    let built = if literal {
        build(&regex::escape(needle))
    } else {
        build(needle).or_else(|_| {
            literal_fallback = true;
            build(&regex::escape(needle))
        })
    };
    let matcher = built.map_err(|e| FsError::arg(format!("pattern too large to search: {e}")).fb("grep"))?;

    // With the file's mtime when the index supplied the list: that is what makes its cached text usable.
    let mut files: Vec<(PathBuf, Option<SystemTime>)> = Vec::new();
    let md = fs::metadata(&root_path)
        .map_err(|e| FsError::io(format!("cannot stat \"{raw_path}\""), e).fb("grep"))?;
    let mut scan_capped = false;
    let mut skipped_dirs: Vec<String> = Vec::new();
    if md.is_file() {
        files.push((root_path.clone(), None));
    } else {
        let (parts, skipped) = walk_files(&root_path, all, Vec::new, |found: &mut Vec<(PathBuf, Option<SystemTime>)>, p, meta| {
            found.push((p.to_path_buf(), meta.indexed_mtime()))
        });
        skipped_dirs = skipped;
        files = parts.into_iter().flatten().collect();
        scan_capped = files.len() >= walk_cap();
    }
    let walked = files.len();
    // No sort here: matching files are sorted by path below, which fixes the output order.
    if let Some(patterns) = &include_patterns {
        let globs = compile_globs(patterns, ignore_case);
        let mut scratch = GlobScratch::default();
        // Below a folder, `include` is relative to it. A single file has nothing below it: its path from
        // the workspace is what `include` is then matched against.
        let rel_to = if md.is_file() { root.cwd.as_path() } else { root_path.as_path() };
        files.retain(|(p, _)| {
            let rel = p
                .strip_prefix(rel_to)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            let base = p
                .file_name()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            matches_any(&globs, &rel, &base, &mut scratch)
        });
    }

    let trace = std::env::var_os("QX_FS_TRACE").is_some();
    let t_scan = Instant::now();
    let panicked = AtomicBool::new(false);
    let fast = fast_regex(needle, literal || literal_fallback, ignore_case);
    let fast = fast.as_ref();
    let matcher = &matcher;
    // Threads cost ~60 us each to start: only as many as the work is worth. A file whose text is
    // cached takes ~10 us; one that must be opened and read, ~150 us. Count cold files under one
    // read-lock acquisition with zero Arc clones.
    let cold = count_cold_files(&files);
    let work_us = cold * 150 + (files.len() - cold) * 10;
    let threads = fs_threads().min(files.len().max(1)).min(work_us / 400 + 1);
    let mut scans: Vec<ScanFile> = if threads <= 1 {
        files
            .iter()
            .map(|(p, m)| scan_file(p, *m, matcher, fast, max_line_chars, max_matches))
            .collect()
    } else {
        // Each thread takes the next unread file, so one big file does not leave the others idle.
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        let mut mine = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some((p, m)) = files.get(i) else { break };
                            mine.push(scan_file(p, *m, matcher, fast, max_line_chars, max_matches));
                        }
                        mine
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(files.len());
            for h in handles {
                match h.join() {
                    Ok(v) => out.extend(v),
                    Err(_) => panicked.store(true, Ordering::Relaxed),
                }
            }
            out
        })
    };
    if trace {
        let big = scans.iter().filter(|s| s.large).count();
        eprintln!("[grep] files {} cold {} threads {} scan {:?} large {} fast {}", files.len(), cold, threads, t_scan.elapsed(), big, fast.is_some());
    }
    let total: usize = scans.iter().map(|s| s.total).sum();
    let skipped_binary: usize = scans.iter().filter(|s| s.binary).count();
    let skipped_large: usize = scans.iter().filter(|s| s.large).count();
    let read_errors: usize = scans.iter().filter(|s| s.error).count();
    scans.retain(|s| s.total > 0); // only files with matches are listed: sort just those
    scans.sort_by(|a, b| a.path.cmp(&b.path));
    let with_matches = scans.len();

    // Grouped by file, like the dsh grep tool: the path is said once per file, not once per match.
    let caps = match_caps(&scans, max_matches);
    let mut out = String::new();
    let mut shown = 0usize;
    let mut unshown_files = 0usize;
    if scan_capped {
        if total == 0 {
            return Err(capped_without_a_hit(root, &root_path, walked));
        }
        out.push_str(&capped_note(root, &root_path, walked));
    }
    if total > 0 {
        out.push_str(&format!(
            "Found {total} match{} in {with_matches} file{}\n",
            if total == 1 { "" } else { "es" },
            if with_matches == 1 { "" } else { "s" }
        ));
    }
    for (sf, &cap) in scans.iter().zip(&caps) {
        if cap == 0 {
            unshown_files += 1;
            continue;
        }
        out.push('\n');
        let path = root.display(&sf.path);
        paths.push(&path);
        out.push_str(&path);
        if cap < sf.total {
            out.push_str(&format!(" ({cap} of {})", sf.total));
        }
        let kept = &sf.matches[..cap];
        if before + after == 0 {
            // Without context lines, trim ASCII indentation (when the match does not touch it and the
            // line has content left) and fold identical unclipped match lines within the file.
            enum Row<'a> {
                Folded(&'a str, Vec<usize>),
                Single(&'a str, usize),
            }
            let mut rows: Vec<Row<'_>> = Vec::new();
            let mut idx: HashMap<&str, usize> = HashMap::new();
            for m in kept {
                let trimmed = m.text.trim_start_matches([' ', '\t']);
                let t = if !m.hits_indent && !trimmed.is_empty() { trimmed } else { m.text.as_str() };
                if m.clipped {
                    rows.push(Row::Single(t, m.line));
                    continue;
                }
                match idx.get(t) {
                    Some(&g) => {
                        if let Row::Folded(_, ref mut nums) = rows[g] {
                            nums.push(m.line);
                        }
                    }
                    None => {
                        idx.insert(t, rows.len());
                        rows.push(Row::Folded(t, vec![m.line]));
                    }
                }
            }
            for row in rows {
                out.push('\n');
                match row {
                    Row::Single(text, n) => {
                        push_usize(&mut out, n);
                        out.push_str(": ");
                        out.push_str(text);
                        shown += 1;
                    }
                    Row::Folded(text, nums) => {
                        for (k, &n) in nums.iter().enumerate() {
                            if k > 0 {
                                out.push(',');
                            }
                            push_usize(&mut out, n);
                        }
                        out.push_str(": ");
                        out.push_str(text);
                        if nums.len() > 1 {
                            out.push_str(&format!(" (x{})", nums.len()));
                        }
                        shown += nums.len();
                    }
                }
            }
        } else {
            let lines = context_lines(&sf.path, kept, before, after, max_line_chars);
            let mut next = 1usize; // the first line of this file not yet printed
            for (i, m) in kept.iter().enumerate() {
                let from = m.line.saturating_sub(before).max(next);
                if !lines.is_empty() && from > next && next > 1 {
                    out.push_str("\n--");
                }
                for n in from..m.line {
                    if let Some(l) = lines.get(&n) {
                        out.push('\n');
                        push_usize(&mut out, n);
                        out.push_str("- ");
                        push_clipped(&mut out, l, max_line_chars);
                    }
                }
                out.push('\n');
                push_usize(&mut out, m.line);
                out.push_str(": ");
                out.push_str(&m.text);
                shown += 1;
                next = m.line + 1;
                let stop = kept.get(i + 1).map_or(usize::MAX, |n| n.line);
                let last = (m.line + after).min(stop.saturating_sub(1));
                let mut printed_to = next;
                for n in next..=last {
                    // Past the end of the file there is no line: the window simply has none.
                    let Some(l) = lines.get(&n) else { break };
                    out.push('\n');
                    push_usize(&mut out, n);
                    out.push_str("- ");
                    push_clipped(&mut out, l, max_line_chars);
                    printed_to = n + 1;
                }
                next = printed_to;
            }
        }
    }
    if total == 0 {
        out.push_str("No matches found.\n");
        out.push_str(&outside_note(include_patterns.as_deref().unwrap_or_default(), &root_path));
    } else if total > shown {
        if unshown_files > 0 {
            out.push_str(&format!(
                "\n[qx] showing {shown} of {total} matches ({unshown_files} more file(s) not shown); narrow the pattern, path or include.\n"
            ));
        } else {
            out.push_str(&format!(
                "\n[qx] showing {shown} of {total} matches; narrow the pattern, path or include.\n"
            ));
        }
    } else {
        out.push('\n');
    }
    if context_cut {
        out.push_str(&format!("[qx] context is capped at {MAX_GREP_CONTEXT} lines; read the file for more.\n"));
    }
    if literal_fallback {
        out.push_str("[qx] the pattern is not a valid regex; it was searched as plain text.\n");
    }
    let left_out: Vec<String> = [(skipped_binary, "binary"), (skipped_large, "large"), (read_errors, "unreadable")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    if !left_out.is_empty() {
        out.push_str(&format!("[qx] skipped {} file(s).\n", left_out.join(", ")));
    }
    if total == 0 && !skipped_dirs.is_empty() {
        out.push_str(&skip_note(&skipped_dirs));
    }
    if panicked.load(Ordering::Relaxed) {
        out.push_str(WORKER_FAILED);
    }
    Ok(Reply {
        text: out,
        structured: json!({
            "op": "grep",
            "count": total,
            "files": with_matches,
            "shown": shown,
            "truncated": total > shown || scan_capped || panicked.load(Ordering::Relaxed),
            "skipped_binary": skipped_binary,
            "skipped_large": skipped_large,
            "read_errors": read_errors,
            "scan_capped": scan_capped,
            "threads": threads,
            "scanned": files.len(),
        }),
        ..Reply::default()
    })
}

pub(super) struct Match {
    pub(super) line: usize,
    pub(super) text: String,
    pub(super) clipped: bool,
    pub(super) hits_indent: bool,
}

pub(super) fn make_match(line_no: usize, line: &str, max_line_chars: usize, matcher: &Matcher) -> Match {
    let lead = line.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
    let hits_indent = matcher.find(line).is_some_and(|m| m.start() < lead);
    let (text, clipped) = clip_match(line, max_line_chars, matcher);
    Match { line: line_no, text, clipped, hits_indent }
}

pub(super) fn match_caps(scans: &[ScanFile], max_matches: usize) -> Vec<usize> {
    let total: usize = scans.iter().map(|s| s.total).sum();
    if total <= max_matches || scans.len() <= 1 {
        return scans.iter().map(|s| s.matches.len()).collect();
    }
    if scans.len() >= max_matches {
        return (0..scans.len()).map(|i| usize::from(i < max_matches)).collect();
    }
    let mut order: Vec<usize> = (0..scans.len()).collect();
    order.sort_by_key(|&i| (scans[i].matches.len(), i));
    let mut caps = vec![0usize; scans.len()];
    let mut rem = max_matches;
    for (pos, &i) in order.iter().enumerate() {
        let left = scans.len() - pos;
        let share = rem.div_ceil(left);
        let take = scans[i].matches.len().min(share);
        caps[i] = take;
        rem -= take;
    }
    caps
}

/// The lines around a file's matches, by line number: only those, never the whole file. A file over
/// `MAX_GREP_FILE_BYTES` is streamed (as `scan_stream` read it) and the read stops at the last wanted line.
pub(super) fn context_lines(path: &Path, matches: &[Match], before: usize, after: usize, max_chars: usize) -> HashMap<usize, String> {
    use std::io::{BufReader, Cursor, Read};
    let ranges: Vec<(usize, usize)> = matches.iter().map(|m| (m.line.saturating_sub(before).max(1), m.line + after)).collect();
    let Ok(mut f) = fs::File::open(path) else { return HashMap::new() };
    if f.metadata().is_ok_and(|m| m.len() > MAX_GREP_FILE_BYTES) {
        return collect_lines(BufReader::with_capacity(1 << 20, f), &ranges, max_chars);
    }
    let mut bytes = Vec::new();
    if f.read_to_end(&mut bytes).is_err() {
        return HashMap::new();
    }
    let text = decode_text(&bytes);
    collect_lines(Cursor::new(text.as_bytes()), &ranges, max_chars)
}

/// Lines `(first, last)`, 1-based and both included, read from `r` and kept by number; reading stops after
/// the last wanted line. `ranges` ascend in both ends. A kept line is cut to one char past `max_chars`
/// (`push_clipped` then says it was cut), so a huge line is never held whole.
pub(super) fn collect_lines(mut r: impl std::io::BufRead, ranges: &[(usize, usize)], max_chars: usize) -> HashMap<usize, String> {
    let mut out = HashMap::new();
    let Some(last) = ranges.iter().map(|r| r.1).max() else { return out };
    let keep = (max_chars + 1) * 4;
    let (mut ri, mut buf) = (0usize, Vec::new());
    for n in 1..=last {
        buf.clear();
        let mut any = false;
        loop {
            let (done, used) = match r.fill_buf() {
                Ok([]) | Err(_) => break,
                Ok(b) => {
                    any = true;
                    let (upto, done) = b.iter().position(|&c| c == b'\n').map_or((b.len(), false), |i| (i + 1, true));
                    buf.extend_from_slice(&b[..upto.min(keep.saturating_sub(buf.len()))]);
                    (done, upto)
                }
            };
            r.consume(used);
            if done {
                break;
            }
        }
        if !any {
            break;
        }
        while ri < ranges.len() && ranges[ri].1 < n {
            ri += 1;
        }
        if ri < ranges.len() && ranges[ri].0 <= n {
            let line = String::from_utf8_lossy(&buf);
            let line = line.trim_end_matches(['\n', '\r']);
            out.insert(n, line.chars().take(max_chars + 1).collect());
        }
    }
    out
}

/// What a search left out on purpose, so "no matches" is never mistaken for "searched everywhere".
pub(super) fn skip_note(skipped: &[String]) -> String {
    format!("[qx] not searched: {} (all=true includes them)\n", skipped.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_that_runs_out_says_so_first_and_never_claims_nothing_matched() {
        let dir = tmp("scan-cap");
        // Deep enough that a walker thread held up over `notes` cannot be overtaken at the bottom: the
        // folders are read level by level only as closely as the threads keep step.
        let deep = format!("deep{}", "/a".repeat(40));
        for d in [deep.as_str(), "notes"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        for i in 0..30 {
            fs::write(dir.join(format!("{deep}/f{i:02}.txt")), "alpha\n").unwrap();
        }
        fs::write(dir.join("notes/top.md"), "needle\n").unwrap();
        fs::create_dir_all(dir.join("notes/[id]")).unwrap();
        fs::write(dir.join("notes/[id]/page.tsx"), "").unwrap();
        TEST_WALK_CAP.set(Some(10));
        // The shallow file is reached before the budget goes on the deep folder.
        let g = invoke(&dir, "glob", json!({"pattern": "**/*.md", "all": true}));
        let r = invoke(&dir, "grep", json!({"pattern": "needle", "all": true}));
        let bracket = invoke(&dir, "glob", json!({"pattern": "**/[id]/page.tsx", "all": true}));
        assert!(!bracket.is_error && bracket.text.contains("page.tsx"), "{}", bracket.text);
        let none = [
            invoke(&dir, "glob", json!({"pattern": "**/*.zip", "all": true})),
            invoke(&dir, "grep", json!({"pattern": "absent", "all": true})),
        ];
        TEST_WALK_CAP.set(None);
        for (found, hit) in [(g, "notes/top.md"), (r, "needle")] {
            let first = found.text.lines().next().unwrap().to_string();
            assert!(!found.is_error && found.text.replace('\\', "/").contains(hit), "{}", found.text);
            assert!(first.starts_with("[qx] incomplete: the scan stopped after 10 files") && first.contains("such as deep, notes"), "{first}");
            assert_eq!((&found.structured["scan_capped"], &found.structured["truncated"]), (&json!(true), &json!(true)));
        }
        for r in none {
            assert!(r.is_error && r.structured["code"] == "FS_SCAN_CAPPED", "{}", r.text);
            assert!(r.text.starts_with("Error: nothing matched in the first 10 files") && r.text.contains("such as deep, notes"), "{}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_anchors_match_the_first_line_after_a_byte_order_mark() {
        let dir = tmp("grep-bom");
        fs::write(dir.join("a.rs"), "\u{feff}fn main() {}\nlet x = 1;\n").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern": "^fn"}));
        assert!(r.text.contains("a.rs"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_honours_context_arguments_and_caps_them() {
        let dir = tmp("grep-ctx");
        let body: String = (1..=20).map(|i| if i == 5 || i == 7 || i == 18 { format!("hit {i}\n") } else { format!("l{i}\n") }).collect();
        fs::write(dir.join("a.txt"), body).unwrap();
        let g = |extra: Value| {
            let mut a = json!({"pattern": "hit"});
            a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            invoke(&dir, "grep", a).text
        };
        // Overlapping context merges; a gap gets `--`; matches keep `:`, context takes `-`.
        let t = g(json!({"-C": 1}));
        assert!(t.contains("4- l4\n5: hit 5\n6- l6\n7: hit 7\n8- l8\n--\n17- l17\n18: hit 18\n19- l19"), "{t}");
        // After only, and `context` spelled out; never more than the cap.
        let t = g(json!({"-A": 1}));
        assert!(t.contains("5: hit 5\n6- l6\n7: hit 7\n8- l8\n--\n18: hit 18\n19- l19") && !t.contains("4- l4"), "{t}");
        assert!(g(json!({"context": 99})).starts_with(g(json!({"context": MAX_GREP_CONTEXT})).trim_end()));
        assert!(g(json!({"context": 99})).contains("context is capped at 60 lines"));
        assert!(!g(json!({"context": MAX_GREP_CONTEXT})).contains("capped"));
        assert!(g(json!({"context": 99})).contains("12- l12\n13- l13"));
        // No context asked: exactly the old shape.
        assert!(!g(json!({})).contains("- l"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_searches_only_the_paths_glob_and_limit_it_was_given() {
        let dir = tmp("grep-scope");
        for f in ["a.md", "b.md", "c.rs"] {
            fs::write(dir.join(f), format!("needle one {f}\nneedle two {f}\n")).unwrap();
        }
        let r = invoke(&dir, "grep", json!({"pattern": "needle", "paths": ["a.md", "b.md"]}));
        assert!(r.text.contains("a.md") && r.text.contains("b.md") && !r.text.contains("c.rs"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern": "needle", "glob": "*.md"}));
        assert!(r.text.contains("b.md") && !r.text.contains("c.rs") && !r.text.contains("ignored"), "{}", r.text);
        // One path, or several globs, in the other shape.
        let r = invoke(&dir, "grep", json!({"pattern": "needle", "paths": "a.md"}));
        assert!(r.text.contains("a.md") && !r.text.contains("b.md"), "{}", r.text);
        for globs in [json!(["*.md"]), json!(["a.*", "b.*"])] {
            let r = invoke(&dir, "grep", json!({"pattern": "needle", "glob": globs}));
            assert!(r.text.contains("b.md") && !r.text.contains("c.rs"), "{}", r.text);
        }
        // An empty option is one left out, and `path` wins over a single `paths`.
        for args in [json!({"path": "a.md", "paths": ""}), json!({"path": "a.md", "paths": "c.rs"}), json!({"path": "a.md", "glob": ""})] {
            let mut args = args;
            args["pattern"] = json!("needle");
            let r = invoke(&dir, "grep", args);
            assert!(r.text.contains("needle one a.md") && !r.text.contains("c.rs"), "{}", r.text);
        }
        for f in ["e{f.txt", "c,d.txt"] {
            fs::write(dir.join(f), "needle\n").unwrap();
            let r = invoke(&dir, "grep", json!({"pattern": "needle", "include": [f, "*.md"]}));
            assert!(r.text.contains(f) && r.text.contains("b.md") && !r.text.contains("c.rs"), "{f}: {}", r.text);
        }
        let r = invoke(&dir, "glob", json!({"pattern": "*.md", "limit": 1}));
        assert!(r.text.contains("a.md") != r.text.contains("b.md"), "{}", r.text);
        // What an operation has no use for is named.
        let r = invoke(&dir, "list", json!({"glob": "*.md"}));
        assert!(r.text.contains("[qx] `list` does not read: include"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern": "needle", "path": "a.md", "limit": 1}));
        assert!(r.text.contains("needle one") && !r.text.contains("needle two"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_ignore_case_folds_non_ascii_letters_like_a_regex_does() {
        let dir = tmp("grep-ci-unicode");
        fs::write(dir.join("a.txt"), "caf\u{e9}\nCAF\u{c9}\nplain\n").unwrap();
        for args in [
            json!({"pattern":"caf\u{e9}","ignore_case":true,"literal":true}),
            json!({"pattern":"caf\u{e9}","ignore_case":true}),
        ] {
            let r = invoke(&dir, "grep", args.clone());
            assert!(r.text.contains("Found 2 matches"), "{args}: {}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_explains_patterns_that_cannot_match_literally() {
        let dir = tmp("grep-literal");
        fs::write(dir.join("a.txt"), "TODO: x\na\nb\n").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"TODO|FIXME"}));
        assert!(!r.is_error && r.text.contains("Found 1 match") && r.text.contains("1: TODO: x"), "{}", r.text);
        // Not a valid regex: searched as text, and said so.
        let r = invoke(&dir, "grep", json!({"pattern":"TODO: x("}));
        assert!(r.text.contains("No matches found") && r.text.contains("not a valid regex"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern":"a\nb"}));
        assert!(r.is_error, "{}", r.text);
        assert_eq!(r.structured["code"], "FS_BAD_ARG");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_include_takes_a_brace_glob() {
        let dir = tmp("grep-brace");
        for f in ["a.ts", "b.tsx", "c.rs"] {
            fs::write(dir.join(f), "needle\n").unwrap();
        }
        let r = invoke(&dir, "grep", json!({"pattern":"needle","include":"*.{ts,tsx}"}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("a.ts") && r.text.contains("b.tsx") && !r.text.contains("c.rs"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern":"needle","include":"*.ts,*.tsx"}));
        assert_eq!(r.structured["code"], "FS_BAD_ARG", "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_is_literal_parallel_and_honors_include() {
        let dir = tmp("grep");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "first\nneedle here\nlast\n").unwrap();
        fs::write(dir.join("src/b.txt"), "needle here too\n").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"needle"}));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("src/a.rs\n2: needle here"), "{}", r.text);
        assert!(r.text.contains("src/b.txt\n1: needle here too"), "{}", r.text);
        assert_eq!(r.structured["count"], 2);

        let r = invoke(&dir, "grep", json!({"pattern":"needle","include":"*.rs"}));
        assert!(r.text.contains("src/a.rs"));
        assert!(!r.text.contains("src/b.txt"));

        // The pattern is a regex; `literal` searches it as text.
        let r = invoke(&dir, "grep", json!({"pattern":"n.*e\\b"}));
        assert!(r.text.contains("src/a.rs"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern":"n.*e", "literal": true}));
        assert!(r.text.contains("No matches found"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_skips_binary_files() {
        let dir = tmp("binary");
        fs::write(dir.join("a.bin"), [0u8, 1, 2, 3]).unwrap();
        fs::write(dir.join("a.txt"), "needle\n").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"needle"}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["skipped_binary"], 1);
        assert!(r.text.contains("a.txt\n1: needle"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_of_one_file_matches_include_against_its_path() {
        let dir = tmp("grep-file-include");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/one.rs"), "needle\n").unwrap();
        for inc in ["**/*.rs", "src/*.rs", "*.rs", "src/one.rs"] {
            let r = invoke(&dir, "grep", json!({"pattern":"needle","path":"src/one.rs","include":inc}));
            assert!(r.text.contains("Found 1 match"), "include {inc}: {}", r.text);
        }
        let r = invoke(&dir, "grep", json!({"pattern":"needle","path":"src/one.rs","include":"**/*.txt"}));
        assert!(r.text.contains("No matches"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_context_given_as_a_string_is_honoured() {
        let dir = tmp("grep-ctx-string");
        fs::write(dir.join("a.txt"), "one\nneedle\nthree\n").unwrap();
        let num = invoke(&dir, "grep", json!({"pattern":"needle","context":1}));
        let txt = invoke(&dir, "grep", json!({"pattern":"needle","context":"1"}));
        assert!(num.text.contains("1- one") && num.text.contains("3- three"), "{}", num.text);
        assert_eq!(num.text, txt.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_spreads_max_matches_across_files_instead_of_starving_later_files() {
        let dir = tmp("grep-spread");
        let lines = |tag: &str, n: usize| -> String {
            (1..=n).map(|i| format!("needle {tag}{i}\n")).collect()
        };
        fs::write(dir.join("a.rs"), lines("a", 20)).unwrap();
        fs::write(dir.join("b.rs"), lines("b", 3)).unwrap();
        fs::write(dir.join("c.rs"), lines("c", 20)).unwrap();
        fs::write(dir.join("d.rs"), lines("d", 2)).unwrap();

        let r = invoke(&dir, "grep", json!({"pattern": "needle", "max_matches": 10}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["shown"], 10, "{}", r.text);
        assert_eq!(r.structured["count"], 45, "{}", r.text);
        assert_eq!(r.structured["files"], 4, "{}", r.text);
        assert_eq!(r.structured["truncated"], true, "{}", r.text);

        for f in ["a.rs", "b.rs", "c.rs", "d.rs"] {
            assert!(r.text.contains(f), "missing {f} in:\n{}", r.text);
        }
        assert!(r.text.contains("a.rs (3 of 20)\n1: needle a1\n2: needle a2\n3: needle a3\n"), "{}", r.text);
        assert!(!r.text.contains("needle a4"), "{}", r.text);
        assert!(r.text.contains("\nb.rs\n1: needle b1\n2: needle b2\n3: needle b3\n") && !r.text.contains("b.rs ("), "{}", r.text);
        assert!(r.text.contains("c.rs (2 of 20)\n1: needle c1\n2: needle c2\n"), "{}", r.text);
        assert!(!r.text.contains("needle c3"), "{}", r.text);
        assert!(r.text.contains("\nd.rs\n1: needle d1\n2: needle d2\n") && !r.text.contains("d.rs ("), "{}", r.text);
        assert!(
            r.text.contains("\n[qx] showing 10 of 45 matches; narrow the pattern, path or include.\n"),
            "{}",
            r.text
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_notes_unshown_files_when_matching_files_exceed_max_matches() {
        let dir = tmp("grep-unshown-files");
        for i in 1..=5 {
            fs::write(
                dir.join(format!("f{i}.rs")),
                format!("needle f{i}_1\nneedle f{i}_2\nneedle f{i}_3\n"),
            )
            .unwrap();
        }

        let r = invoke(&dir, "grep", json!({"pattern": "needle", "max_matches": 3}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["shown"], 3, "{}", r.text);
        assert_eq!(r.structured["count"], 15, "{}", r.text);
        assert_eq!(r.structured["files"], 5, "{}", r.text);
        assert_eq!(r.structured["truncated"], true, "{}", r.text);

        for i in 1..=3 {
            assert!(
                r.text.contains(&format!("f{i}.rs (1 of 3)\n1: needle f{i}_1\n")),
                "missing f{i}.rs (1 of 3) in:\n{}",
                r.text
            );
            assert!(!r.text.contains(&format!("needle f{i}_2")), "{}", r.text);
        }
        assert!(!r.text.contains("f4.rs") && !r.text.contains("f5.rs"), "{}", r.text);
        assert!(
            r.text.contains("\n[qx] showing 3 of 15 matches (2 more file(s) not shown); narrow the pattern, path or include.\n"),
            "{}",
            r.text
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_with_context_and_per_file_cap_only_prints_kept_matches_and_their_context() {
        let dir = tmp("grep-ctx-cap");
        // a.rs has adjacent matches at lines 2 and 3 plus later matches at 6 and 9 (cap = 1).
        fs::write(
            dir.join("a.rs"),
            "a1\nneedle a2\nneedle a3\na4\na5\nneedle a6\na7\na8\nneedle a9\na10\n",
        )
        .unwrap();
        // b.rs has 2 matches (cap = 2 via water-filling) separated by gap lines so `--` is expected only in b.rs.
        fs::write(
            dir.join("b.rs"),
            "b1\nneedle b2\nb3\nb4\nb5\nneedle b6\nb7\n",
        )
        .unwrap();
        // c.rs has 2 matches (cap = 1) so only line 2 and its +/-1 context appear.
        fs::write(
            dir.join("c.rs"),
            "c1\nneedle c2\nc3\nc4\nc5\nneedle c6\nc7\n",
        )
        .unwrap();

        let r = invoke(&dir, "grep", json!({"pattern": "needle", "context": 1, "max_matches": 4}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["shown"], 4, "{}", r.text);
        assert_eq!(r.structured["count"], 8, "{}", r.text);
        assert_eq!(r.structured["files"], 3, "{}", r.text);

        // Adjacent match at line 3 must appear as `3-` after-context of line 2, not truncated by unshown match at line 3.
        assert!(
            r.text.contains("a.rs (1 of 4)\n1- a1\n2: needle a2\n3- needle a3\n"),
            "expected a.rs with 3- after-context in:\n{}",
            r.text
        );
        assert!(!r.text.contains("3: needle a3") && !r.text.contains("a4") && !r.text.contains("a6") && !r.text.contains("a9"), "{}", r.text);

        // b.rs gets both matches uncapped, with `--` separating its two hunks.
        assert!(
            r.text.contains("\nb.rs\n1- b1\n2: needle b2\n3- b3\n--\n5- b5\n6: needle b6\n7- b7\n") && !r.text.contains("b.rs ("),
            "{}",
            r.text
        );

        // c.rs gets 1 of 2 matches and only its +/-1 context.
        assert!(
            r.text.contains("c.rs (1 of 2)\n1- c1\n2: needle c2\n3- c3\n"),
            "{}",
            r.text
        );
        assert!(!r.text.contains("c5") && !r.text.contains("c6") && !r.text.contains("c7"), "{}", r.text);

        // Only b.rs has 2 shown hunks, so there must be exactly 1 `--` separator (no stray `--` in capped files).
        assert_eq!(r.text.matches("\n--\n").count(), 1, "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_without_context_trims_indent_and_folds_duplicate_lines() {
        let dir = tmp("grep-fold");
        fs::write(
            dir.join("dup.rs"),
            "fn a() {\n        let x = needle();\n    let y = other();\n    let x = needle();\n}\n",
        )
        .unwrap();
        let r = invoke(&dir, "grep", json!({"pattern": "needle"}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["count"], 2);
        assert_eq!(r.structured["shown"], 2);
        assert!(r.text.contains("2,4: let x = needle(); (x2)"), "{}", r.text);
        assert!(!r.text.contains("        let x"), "{}", r.text);

        // With context requested, original indentation and separate line rows are preserved.
        let rc = invoke(&dir, "grep", json!({"pattern": "needle", "context": 1}));
        assert!(rc.text.contains("2:         let x = needle();"), "{}", rc.text);
        assert!(rc.text.contains("4:     let x = needle();"), "{}", rc.text);

        // Clipped lines with identical windows must never falsely fold together.
        let big1 = format!("A{}needle{}1\n", "x".repeat(2500), "y".repeat(2500));
        let big2 = format!("B{}needle{}2\n", "x".repeat(2500), "y".repeat(2500));
        fs::write(dir.join("long.txt"), format!("{big1}{big2}")).unwrap();
        let rl = invoke(&dir, "grep", json!({"pattern": "needle", "path": "long.txt"}));
        assert!(!rl.text.contains("(x2)"), "clipped lines falsely folded:\n{}", rl.text);
        assert_eq!(rl.structured["shown"], 2);

        // Matches touching leading whitespace preserve indentation.
        fs::write(dir.join("ws.txt"), "    foo\n  foo\n").unwrap();
        let rw = invoke(&dir, "grep", json!({"pattern": "^\\s+", "path": "ws.txt"}));
        assert!(rw.text.contains("1:     foo") && rw.text.contains("2:   foo"), "{}", rw.text);
        let _ = fs::remove_dir_all(&dir);
    }
}
