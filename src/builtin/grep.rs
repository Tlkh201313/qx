//! `grep` over files and directories.

use super::gnu_regex::{alternation_is_longest, bre_to_regex, ere_safe, needs_regex};
use super::text::{READ_CAP, count_arg};
use super::{ok, path_of};
use crate::exec::Outcome;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// More files than this and the real grep is the honest answer.
const MAX_GREP_FILES: usize = 20_000;

/// Stop before compaction would have to throw away the tail anyway.
const GREP_OUT_CAP: usize = 8 * 1024 * 1024;

/// Parsed GNU `grep` invocation shared by file-mode `cmd_grep` and pipe-mode `filter_grep`.
pub(super) struct GrepSpec<'a> {
    matcher: GrepMatcher,
    number: bool,
    list_only: bool,
    pub(super) recursive: bool,
    invert: bool,
    quiet: bool,
    count_only: bool,
    only_matching: bool,
    pub(super) filename_mode: Option<bool>,
    context: bool,
    bctx: usize,
    actx: usize,
    max_count: Option<usize>,
    pub(super) include: Option<String>,
    pub(super) operands: Vec<&'a String>,
}

enum GrepMatcher {
    Literal(String),
    Regex(regex::Regex),
}

impl GrepMatcher {
    fn is_match(&self, s: &str) -> bool {
        match self {
            GrepMatcher::Literal(lit) => s.contains(lit.as_str()),
            GrepMatcher::Regex(re) => re.is_match(s),
        }
    }

    fn is_ascii_safe(&self) -> bool {
        match self {
            GrepMatcher::Literal(lit) => lit.is_ascii(),
            GrepMatcher::Regex(re) => re.as_str().is_ascii(),
        }
    }
}

fn compile_grep_matcher(
    patterns: &[String],
    fixed: bool,
    extended: bool,
    insensitive: bool,
    word_regexp: bool,
    only_matching: bool,
) -> Option<GrepMatcher> {
    if patterns.is_empty() || patterns.iter().any(|p| p.is_empty() || p.contains('\n')) {
        return None;
    }
    if patterns.len() == 1 && !insensitive && !word_regexp && !only_matching && (fixed || !needs_regex(&patterns[0])) {
        return Some(GrepMatcher::Literal(patterns[0].clone()));
    }
    let mut parts: Vec<String> = Vec::with_capacity(patterns.len());
    for p in patterns {
        let translated = if fixed {
            regex::escape(p)
        } else if extended {
            if !ere_safe(p) {
                return None;
            }
            p.clone()
        } else {
            bre_to_regex(p)?
        };
        parts.push(translated);
    }
    let joined = if parts.len() == 1 {
        parts.pop()?
    } else {
        parts.into_iter().map(|p| format!("(?:{p})")).collect::<Vec<_>>().join("|")
    };
    if only_matching && !alternation_is_longest(&joined) {
        return None;
    }
    let expr = if word_regexp {
        // `-w` matches whole words bounded by start/end or non-word chars (even for `-foo`/`foo-`).
        // Decline `-o` (capturing boundary chars would distort `-o`) and empty branches (`foo|`).
        if only_matching || joined.starts_with('|') || joined.ends_with('|') || joined.contains("||") {
            return None;
        }
        format!(r"(?:^|[^A-Za-z0-9_])(?:{joined})(?:$|[^A-Za-z0-9_])")
    } else {
        joined
    };
    let re = regex::RegexBuilder::new(&expr)
        .case_insensitive(insensitive)
        .size_limit(8 * 1024 * 1024)
        .build()
        .ok()?;
    Some(GrepMatcher::Regex(re))
}

pub(super) fn parse_grep_args(args: &[String]) -> Option<GrepSpec<'_>> {
    let mut insensitive = false;
    let mut number = false;
    let mut list_only = false;
    let mut recursive = false;
    let mut fixed = false;
    let mut extended = false;
    let mut invert = false;
    let mut quiet = false;
    let mut count_only = false;
    let mut only_matching = false;
    let mut word_regexp = false;
    let mut filename_mode: Option<bool> = None;
    let mut before: Option<usize> = None;
    let mut after: Option<usize> = None;
    let mut default_ctx: Option<usize> = None;
    let mut max_count: Option<usize> = None;
    let mut include: Option<String> = None;
    let mut patterns: Vec<String> = Vec::new();
    let mut words: Vec<&String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            words.extend(&args[i + 1..]);
            break;
        }
        if let Some(rest) = a.strip_prefix("--") {
            let (key, val) = match rest.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (rest, None),
            };
            match key {
                "include" => {
                    let v = val?;
                    if !simple_include(v) || include.is_some() {
                        return None;
                    }
                    include = Some(v.to_string());
                }
                "regexp" => patterns.push(val?.to_string()),
                "invert-match" => invert = true,
                "quiet" | "silent" => quiet = true,
                "fixed-strings" => fixed = true,
                "extended-regexp" => extended = true,
                "only-matching" => only_matching = true,
                "word-regexp" => word_regexp = true,
                "no-filename" => filename_mode = Some(false),
                "with-filename" => filename_mode = Some(true),
                "count" => count_only = true,
                "after-context" => after = Some(count_arg(val?)?),
                "before-context" => before = Some(count_arg(val?)?),
                "context" => default_ctx = Some(count_arg(val?)?),
                "max-count" => max_count = Some(count_arg(val?)?),
                "line-number" => number = true,
                "ignore-case" => insensitive = true,
                "files-with-matches" => list_only = true,
                "recursive" => recursive = true,
                "dereference-recursive" => return None,
                "color" | "colour" if matches!(val, None | Some("never" | "auto")) => {}
                "line-buffered" => {}
                _ => return None,
            }
        } else if a.len() > 1 && a.starts_with('-') {
            let body = &a[1..];
            if body.chars().all(|c| c.is_ascii_digit()) {
                default_ctx = Some(count_arg(body)?);
                i += 1;
                continue;
            }
            for (pos, ch) in body.char_indices() {
                match ch {
                    'i' => insensitive = true,
                    'n' => number = true,
                    'l' => list_only = true,
                    'r' => recursive = true,
                    'R' => return None,
                    'F' => fixed = true,
                    'E' => extended = true,
                    'v' => invert = true,
                    'q' => quiet = true,
                    'c' => count_only = true,
                    'o' => only_matching = true,
                    'w' => word_regexp = true,
                    'h' => filename_mode = Some(false),
                    'H' => filename_mode = Some(true),
                    's' => {}
                    'e' => {
                        let rest = &body[pos + ch.len_utf8()..];
                        let p = if rest.is_empty() {
                            i += 1;
                            args.get(i)?.clone()
                        } else {
                            rest.to_string()
                        };
                        patterns.push(p);
                        break;
                    }
                    'A' | 'B' | 'C' | 'm' => {
                        let rest = &body[pos + ch.len_utf8()..];
                        let n = if rest.is_empty() {
                            i += 1;
                            args.get(i)?.clone()
                        } else {
                            rest.to_string()
                        };
                        let n = Some(count_arg(&n)?);
                        match ch {
                            'A' => after = n,
                            'B' => before = n,
                            'm' => max_count = n,
                            _ => default_ctx = n,
                        }
                        break;
                    }
                    _ => return None,
                }
            }
        } else {
            words.push(&args[i]);
        }
        i += 1;
    }
    if fixed && extended {
        return None;
    }
    let context = before.is_some() || after.is_some() || default_ctx.is_some();
    let bctx = before.or(default_ctx).unwrap_or(0);
    let actx = after.or(default_ctx).unwrap_or(0);
    if context && (count_only || list_only) {
        return None;
    }
    if only_matching && (invert || count_only || list_only || context) {
        return None;
    }
    // GNU grep changed `-m` + `-A`/`-B`/`-C` trailing-context behavior across versions (3.0 stops
    // before the next matching line; newer builds differ). Let the installed grep answer `-m -A/-B/-C`.
    if max_count.is_some() && context {
        return None;
    }
    let mut words = words.into_iter();
    if patterns.is_empty() {
        let p = words.next()?;
        if p == "-" {
            return None;
        }
        patterns.push(p.clone());
    }
    let matcher = compile_grep_matcher(&patterns, fixed, extended, insensitive, word_regexp, only_matching)?;
    Some(GrepSpec {
        matcher,
        number,
        list_only,
        recursive,
        invert,
        quiet,
        count_only,
        only_matching,
        filename_mode,
        context,
        bctx,
        actx,
        max_count,
        include,
        operands: words.collect(),
    })
}

/// Strip one trailing `\n` (and optional preceding `\r`).
fn trim_eol(raw: &str) -> &str {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Emit matches from one text body (a file or stdin) into `out`. Returns `true` when output hit
/// `GREP_OUT_CAP` and the caller should stop immediately.
pub(super) fn grep_body(
    text: &str,
    disp: Option<&str>,
    spec: &GrepSpec<'_>,
    out: &mut String,
    hits: &mut usize,
    printed: &mut bool,
) -> bool {
    let raw_lines: Vec<&str> = text.split_inclusive('\n').collect();
    // GNU grep -m0 exits 1 with no output at all, even under -c.
    if spec.max_count == Some(0) {
        return false;
    }
    if spec.only_matching {
        let GrepMatcher::Regex(re) = &spec.matcher else { return false };
        let mut matched_lines = 0usize;
        for (idx, raw) in raw_lines.iter().enumerate() {
            let line = trim_eol(raw);
            let mut line_matched = false;
            for m in re.find_iter(line) {
                line_matched = true;
                *hits += 1;
                if spec.quiet {
                    return false;
                }
                if m.is_empty() {
                    continue;
                }
                if let Some(d) = disp {
                    out.push_str(d);
                    out.push(':');
                }
                if spec.number {
                    let _ = write!(out, "{}:", idx + 1);
                }
                out.push_str(m.as_str());
                out.push('\n');
                if out.len() >= GREP_OUT_CAP {
                    out.push_str("[qx] grep output truncated at 8 MiB\n");
                    return true;
                }
            }
            if line_matched {
                matched_lines += 1;
                if spec.max_count.is_some_and(|lim| matched_lines >= lim) {
                    break;
                }
            }
        }
        return false;
    }
    let mut is_sel = vec![false; raw_lines.len()];
    let mut selected = Vec::new();
    for (idx, raw) in raw_lines.iter().enumerate() {
        let line = trim_eol(raw);
        if spec.matcher.is_match(line) != spec.invert {
            is_sel[idx] = true;
            selected.push(idx);
            if spec.max_count.is_some_and(|lim| selected.len() >= lim) {
                break;
            }
        }
    }
    if selected.is_empty() {
        if spec.count_only && !spec.list_only && !spec.quiet {
            if let Some(d) = disp {
                out.push_str(d);
                out.push(':');
            }
            out.push_str("0\n");
        }
        return false;
    }
    *hits += selected.len();
    if spec.quiet {
        return false;
    }
    if spec.list_only {
        out.push_str(disp.unwrap_or("(standard input)"));
        out.push('\n');
        return false;
    }
    if spec.count_only {
        if let Some(d) = disp {
            out.push_str(d);
            out.push(':');
        }
        let _ = writeln!(out, "{}", selected.len());
        return false;
    }
    let mut show = vec![false; raw_lines.len()];
    for &i in &selected {
        let from = i.saturating_sub(spec.bctx);
        let to = (i + spec.actx).min(raw_lines.len() - 1);
        for s in &mut show[from..=to] {
            *s = true;
        }
    }
    let mut last: Option<usize> = None;
    for (idx, raw) in raw_lines.iter().enumerate() {
        if !show[idx] {
            continue;
        }
        let new_group = match last {
            Some(p) => p + 1 != idx,
            None => *printed,
        };
        if spec.context && new_group {
            out.push_str("--\n");
        }
        *printed = true;
        last = Some(idx);
        let sep = if is_sel[idx] { ':' } else { '-' };
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        if let Some(d) = disp {
            out.push_str(d);
            out.push(sep);
        }
        if spec.number {
            let _ = write!(out, "{}", idx + 1);
            out.push(sep);
        }
        out.push_str(line);
        out.push('\n');
        if out.len() >= GREP_OUT_CAP {
            out.push_str("[qx] grep output truncated at 8 MiB\n");
            return true;
        }
    }
    false
}

/// `grep` for the shapes agents type: literal, BRE and `-E` regex patterns with `-r`, `-n`, `-i`,
/// `-l`, `-v`, `-q`, `-c`, `-o`, `-w`, `-h`/`-H`, `-e`, `-A/-B/-C` and `--include=*.ext`.
/// Anything subtle (backreferences, POSIX bracket classes, unreadable/binary hits, >32 MiB files)
/// returns `None` so real `grep` answers.
pub(super) fn cmd_grep(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let spec = parse_grep_args(args)?;
    let included = |file: &Path| {
        spec.include
            .as_ref()
            .is_none_or(|g| file.file_name().is_some_and(|n| n.to_string_lossy().ends_with(&g[1..])))
    };
    let mut specs: Vec<(&str, PathBuf)> = Vec::new();
    if spec.operands.is_empty() {
        if !spec.recursive {
            return None;
        }
        specs.push(("", path_of(cwd, ".")));
    } else {
        for raw in &spec.operands {
            if *raw == "-" || raw.starts_with('/') {
                return None;
            }
            specs.push((raw.as_str(), path_of(cwd, raw)));
        }
    }
    for (_, path) in &specs {
        fs::metadata(path).ok().filter(|m| m.is_file() || (m.is_dir() && spec.recursive))?;
    }

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut walked = false;
    for (raw, path) in &specs {
        let md = fs::metadata(path).ok()?;
        if md.is_file() {
            if included(path) {
                files.push((raw.to_string(), path.clone()));
            }
            continue;
        }
        if !md.is_dir() || !spec.recursive {
            return None;
        }
        walked = true;
        let base = raw.trim_end_matches(['/', '\\']);
        let mut full = false;
        let complete = crate::fsops::walk_every_file(path, |file| {
            if files.len() >= MAX_GREP_FILES || crate::exec::should_stop() {
                full = true;
                return false;
            }
            let rel = file.strip_prefix(path).unwrap_or(file).to_string_lossy().replace('\\', "/");
            if rel.is_empty() || !included(file) {
                return true;
            }
            let disp = if base.is_empty() { rel } else { format!("{base}/{rel}") };
            files.push((disp, file.to_path_buf()));
            true
        });
        if full || !complete {
            return None;
        }
    }
    if files.len() > MAX_GREP_FILES {
        return None;
    }

    let multiple = spec.filename_mode.unwrap_or(walked || specs.len() > 1);
    let mut out = String::new();
    let mut hits = 0usize;
    let mut printed = false;
    for (disp, path) in &files {
        // The caller marks it as timed out; what was found so far is worth having.
        if crate::exec::should_stop() {
            return Some(Outcome { code: 1, stdout: out, ..Outcome::default() });
        }
        if fs::metadata(path).ok()?.len() > READ_CAP {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let text = match std::str::from_utf8(&bytes) {
            Ok(t) if !bytes.contains(&0) => t,
            _ => {
                if spec.invert || !spec.matcher.is_ascii_safe() {
                    return None;
                }
                if String::from_utf8_lossy(&bytes)
                    .split('\n')
                    .any(|l| spec.matcher.is_match(l.strip_suffix('\r').unwrap_or(l)))
                {
                    return None;
                }
                ""
            }
        };
        let capped = grep_body(
            text,
            (multiple || spec.list_only).then_some(disp.as_str()),
            &spec,
            &mut out,
            &mut hits,
            &mut printed,
        );
        if capped {
            return Some(ok(out));
        }
        if spec.quiet && hits > 0 {
            break;
        }
    }
    Some(Outcome { code: i32::from(hits == 0), stdout: out, ..Outcome::default() })
}

/// The one `--include` shape qx can honour exactly: `*.ext`.
fn simple_include(g: &str) -> bool {
    match g.strip_prefix("*.") {
        Some(ext) => !ext.is_empty() && !ext.chars().any(|c| "*?[]\\/".contains(c)),
        None => false,
    }
}
