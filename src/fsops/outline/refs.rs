//! `refs`: where a name is used.

use super::*;

pub(super) const DEFAULT_REFS_LIMIT: usize = 100;
pub(super) const MAX_REFS_LIMIT: usize = 500;

pub(super) struct RefHit {
    /// Index of the matched name in the `needles` given to `scan_refs`.
    pub(super) needle: usize,
    pub(super) is_def: bool,
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) enclosing: Option<String>,
    /// `enclosing` is a `mod` or `impl` block, not a callable.
    pub(super) enclosing_is_scope: bool,
    pub(super) in_test: bool,
    pub(super) snippet: String,
}

pub(super) struct RefsResult {
    pub(super) query: String,
    pub(super) scope: String,
    pub(super) scanned_files: usize,
    pub(super) raw_bytes: usize,
    pub(super) definitions: usize,
    pub(super) references: usize,
    pub(super) shown: Vec<RefHit>,
    pub(super) truncated: bool,
    pub(super) failed: bool,
}

pub(in crate::fsops) fn refs(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let query = req_str(args, "pattern")?.trim();
    if query.is_empty() {
        return Err(FsError::arg("pattern must be a non-empty symbol name"));
    }
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let limit = usize_arg(
        args,
        if args.get("limit").is_some() { "limit" } else { "max_results" },
        DEFAULT_REFS_LIMIT,
        1,
        MAX_REFS_LIMIT,
    )?;
    let all = bool_arg(args, "all", false);
    let target = root.resolve_read(raw).map_err(|e| e.fb("grep"))?;
    let res = collect_refs(root, &target, raw, query, include, limit, all)?;
    let text = render_refs(&res);
    let structured = json!({
        "op": "refs",
        "path": res.scope,
        "query": res.query,
        "files": res.scanned_files,
        "definitions": res.definitions,
        "references": res.references,
        "count": res.definitions + res.references,
        "shown": res.shown.len(),
        "truncated": res.truncated || res.failed,
        "bytes": res.raw_bytes,
        "items": refs_hits_json(&res.shown),
    });
    Ok(Reply { text, structured, ..Reply::default() })
}

pub(super) fn collect_refs(
    root: &Root,
    target: &Path,
    raw: &str,
    query: &str,
    include: Option<&str>,
    limit: usize,
    all: bool,
) -> Result<RefsResult, FsError> {
    let md = fs::metadata(target).map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("grep"))?;
    let files = source_files(root, target, md.is_file(), include, all, is_code_lang)?;
    let (raw_bytes, mut hits, failed) = scan_refs(root, &files, &[query], false);
    hits.sort_by(|a, b| {
        b.is_def
            .cmp(&a.is_def)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });
    let definitions = hits.iter().filter(|h| h.is_def).count();
    let references = hits.len() - definitions;
    let truncated = hits.len() > limit;
    hits.truncate(limit);

    Ok(RefsResult {
        query: query.to_string(),
        scope: root.display(target),
        scanned_files: files.len(),
        raw_bytes,
        definitions,
        references,
        shown: hits,
        truncated,
        failed,
    })
}

/// Whole-word code references to any of `needles` in `files`, read in parallel, as `scan_files` returns them.
/// `tag_tests` also marks hits that sit in test code.
pub(super) fn scan_refs(root: &Root, files: &[PathBuf], needles: &[&str], tag_tests: bool) -> (usize, Vec<RefHit>, bool) {
    let ascii_idents: HashMap<&[u8], usize> = needles
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.is_empty() && n.bytes().all(is_ascii_ident))
        .map(|(i, n)| (n.as_bytes(), i))
        .collect();
    let ident_lens = ascii_idents.keys().fold(0u64, |m, k| m | 1 << k.len().min(63));

    let scan_one = |path: &Path| -> (usize, Vec<RefHit>) {
        let Some((lang, bytes)) = read_source(path) else {
            return (0, Vec::new());
        };
        let raw_len = bytes.len();
        let is_utf16 = is_utf16(&bytes);
        let found: Vec<usize> =
            if is_utf16 { (0..needles.len()).collect() } else { needles_in(&bytes, needles, &ascii_idents, ident_lens) };
        if found.is_empty() {
            return (raw_len, Vec::new());
        }
        let text = decode_text(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let syms = extract_symbols(lang, &text);
        let disp = root.display(path);
        // Identifier needles cost one hash lookup per word; any other needle (`a::b`) a substring scan.
        let (words, others): (Vec<usize>, Vec<usize>) =
            found.into_iter().partition(|&i| !needles[i].is_empty() && needles[i].chars().all(is_ident_char));
        let by_word: HashMap<&str, usize> = words.into_iter().map(|i| (needles[i], i)).collect();
        let mut out = Vec::new();
        let mut in_block_comment = false;
        let mut matched: Vec<usize> = Vec::new();
        for (idx, &line) in lines.iter().enumerate() {
            matched.clear();
            code_segments(lang, line, &mut in_block_comment, |s, e| {
                for w in line[s..e].split(|c: char| !is_ident_char(c)) {
                    if let Some(&i) = by_word.get(w) {
                        if !matched.contains(&i) {
                            matched.push(i);
                        }
                    }
                }
                for &i in &others {
                    if !matched.contains(&i) && seg_has_ident(line, s, e, needles[i]) {
                        matched.push(i);
                    }
                }
            });
            if matched.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let enc = syms
                .iter()
                .enumerate()
                .filter(|(_, s)| s.start <= line_no && line_no <= s.end)
                .max_by(|(_, a), (_, b)| a.depth.cmp(&b.depth).then_with(|| (b.end - b.start).cmp(&(a.end - a.start))))
                .map(|(i, _)| i);
            for &needle in &matched {
                let query = needles[needle];
                let is_def = syms.iter().any(|s| s.start == line_no && s.name == query);
                out.push(RefHit {
                    needle,
                    is_def,
                    path: disp.clone(),
                    line: line_no,
                    enclosing: if is_def { Some(query.to_string()) } else { enc.map(|i| syms[i].name.clone()) },
                    enclosing_is_scope: !is_def && enc.is_some_and(|i| matches!(syms[i].kind, "mod" | "impl")),
                    in_test: tag_tests && !is_def && is_test_code(lang, &disp, &syms, enc, &lines),
                    snippet: clip_ref_line(line.trim()),
                });
            }
        }
        (raw_len, out)
    };

    scan_files(files, scan_one)
}

pub(super) fn contains_exact_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let limit = haystack.len() - needle.len();
    let mut i = 0;
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return true;
        }
        i += 1;
    }
    false
}

pub(super) fn is_ascii_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(super) fn needles_in(bytes: &[u8], needles: &[&str], ascii_idents: &HashMap<&[u8], usize>, ident_lens: u64) -> Vec<usize> {
    // `decode_text` drops NULs (one can sit past the binary sniff), so the scan sees a word they split.
    let joined: Vec<u8>;
    let bytes = if bytes.contains(&0) {
        joined = bytes.iter().copied().filter(|&b| b != 0).collect();
        &joined[..]
    } else {
        bytes
    };
    let mut hit = vec![false; needles.len()];
    if !ascii_idents.is_empty() {
        for token in bytes.split(|&b| !is_ascii_ident(b)) {
            if (ident_lens >> token.len().min(63)) & 1 == 0 {
                continue;
            }
            if let Some(&i) = ascii_idents.get(token) {
                hit[i] = true;
            }
        }
    }
    (0..needles.len())
        .filter(|&i| hit[i] || (!ascii_idents.contains_key(needles[i].as_bytes()) && contains_exact_bytes(bytes, needles[i].as_bytes())))
        .collect()
}

pub(super) fn clip_ref_line(s: &str) -> String {
    if s.len() <= MAX_SIG_CHARS {
        s.to_string()
    } else {
        format!("{}...", clip_utf8(s, MAX_SIG_CHARS - 3))
    }
}

pub(super) fn render_refs(res: &RefsResult) -> String {
    if res.shown.is_empty() {
        return note_failed(format!("no references to \"{}\" under {}", res.query, res.scope), res.failed);
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}: {} def(s), {} ref(s) across {} files",
        res.query, res.definitions, res.references, res.scanned_files
    );
    for h in &res.shown {
        if h.is_def {
            let _ = writeln!(out, "{}:{} [def] {}", h.path, h.line, h.snippet);
        } else if let Some(enc) = &h.enclosing {
            let _ = writeln!(out, "{}:{} [in {enc}] {}", h.path, h.line, h.snippet);
        } else {
            let _ = writeln!(out, "{}:{} [top] {}", h.path, h.line, h.snippet);
        }
    }
    if res.truncated {
        let _ = writeln!(
            out,
            "[qx] showing {} of {} occurrences; raise limit or pass include/path",
            res.shown.len(),
            res.definitions + res.references
        );
    }
    note_failed(out.trim_end().to_string(), res.failed)
}

pub(super) fn refs_hits_json(hits: &[RefHit]) -> Vec<Value> {
    hits.iter()
        .map(|h| {
            json!({
                "path": h.path,
                "line": h.line,
                "kind": if h.is_def { "def" } else { "ref" },
                "enclosing": h.enclosing,
                "text": h.snippet,
            })
        })
        .collect()
}
