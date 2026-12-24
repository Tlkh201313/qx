//! `sed`: line ranges and substitutions, and rewriting a file in place.

use super::gnu_regex::{alternation_is_longest, bre_to_regex, ere_safe};
use super::text::{READ_CAP, count_arg};
use super::{done, ok, path_of, wildcard};
use crate::exec::Outcome;
use std::fmt::Write as _;
use std::fs;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Parse `sed -n 'A,Bp'` / `sed -n 'Np'` into `(from, to, remaining_file_args)`.
pub(super) fn parse_sed_range(args: &[String]) -> Option<(usize, usize, &[String])> {
    let mut quiet = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-n" | "--quiet" | "--silent" => quiet = true,
            "--" => {
                i += 1;
                break;
            }
            _ if a.starts_with('-') && a.len() > 1 => return None,
            _ => break,
        }
        i += 1;
    }
    if !quiet {
        return None;
    }
    let body = args.get(i)?.trim().strip_suffix('p')?;
    i += 1;
    let (from, to) = match body.split_once(',') {
        Some((a, b)) => (count_arg(a)?, count_arg(b)?),
        None => {
            let n = count_arg(body)?;
            (n, n)
        }
    };
    if from == 0 || to < from {
        return None;
    }
    Some((from, to, &args[i..]))
}

struct SedExpr {
    re: regex::Regex,
    replacement: String,
    global: bool,
}

pub(super) struct SedSubst<'a> {
    exprs: Vec<SedExpr>,
    pub(super) in_place: bool,
    pub(super) files: &'a [String],
}

/// Split a sed script on unquoted `;` separators outside `s<d>pat<d>rep<d>[g]` bodies.
fn split_sed_script(script: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut rest = script;
    loop {
        // ASCII only: GNU sed reads NBSP and other Unicode spaces as an unknown command.
        let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if trimmed.is_empty() {
            break;
        }
        if let Some(after_s) = trimmed.strip_prefix('s') {
            let delim = after_s.chars().next()?;
            if !delim.is_ascii_punctuation() || matches!(delim, '\\' | '[' | ']') {
                return None;
            }
            let body = &after_s[1..];
            let (_, after_pat) = split_sed_delim(body, delim, true)?;
            let (_, after_rep) = split_sed_delim(after_pat, delim, false)?;
            let end = after_rep
                .find(|c: char| c == ';' || c.is_ascii_whitespace())
                .unwrap_or(after_rep.len());
            let expr_len = trimmed.len() - after_rep.len() + end;
            out.push(&trimmed[..expr_len]);
            let tail = &trimmed[expr_len..];
            let tail_trim = tail.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if tail_trim.is_empty() {
                break;
            }
            rest = tail_trim.strip_prefix(';')?;
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn parse_one_sed_expr(script: &str, extended: bool) -> Option<SedExpr> {
    let rest = script.strip_prefix('s')?;
    let delim = rest.chars().next()?;
    if !delim.is_ascii_punctuation() || matches!(delim, '\\' | '[' | ']') {
        return None;
    }
    let body = &rest[1..];
    let (raw_pat, after_pat) = split_sed_delim(body, delim, true)?;
    let (raw_rep, flags) = split_sed_delim(after_pat, delim, false)?;
    if raw_pat.is_empty() || raw_pat.contains('\n') || raw_rep.contains('\n') {
        return None;
    }
    // In BRE, an escaped delimiter that is also a BRE operator (`\|`, `\(`, `\+`, etc.) means the
    // literal character, not the operator; decline so `bre_to_regex` never misinterprets it.
    if !extended && "|()+?{}".contains(delim) && has_escaped_char(raw_pat, delim) {
        return None;
    }
    let global = match flags {
        "" => false,
        "g" => true,
        _ => return None,
    };
    let pat = unescape_sed_delim(raw_pat, delim);
    let expr = if extended {
        if !ere_safe(&pat) {
            return None;
        }
        pat
    } else {
        bre_to_regex(&pat)?
    };
    if !alternation_is_longest(&expr) {
        return None;
    }
    // An earlier expression can put `\n` into the line, and GNU `.` matches it.
    let re = regex::RegexBuilder::new(&expr)
        .size_limit(8 * 1024 * 1024)
        .dot_matches_new_line(true)
        .build()
        .ok()?;
    let replacement = translate_sed_replacement(raw_rep, delim, re.captures_len())?;
    Some(SedExpr { re, replacement, global })
}

/// Parse a GNU `sed` substitution command: `[-E|-r] [-i] 's<d><pat><d><rep><d>[g][; ...]' [files...]`.
/// Declines backup suffixes (`-i.bak`), addresses, extra flags (`p`/`i`/`I`/`w`/`e`), non-ASCII
/// delimiters, Perl escapes, backreferences in the pattern, and unsupported replacement escapes.
pub(super) fn parse_sed_subst(args: &[String]) -> Option<SedSubst<'_>> {
    let mut extended = false;
    let mut in_place = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-E" | "-r" | "--regexp-extended" => extended = true,
            "-i" | "--in-place" => in_place = true,
            "--" => {
                i += 1;
                break;
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                if a.starts_with("--") {
                    return None;
                }
                for ch in a[1..].chars() {
                    match ch {
                        'E' | 'r' => extended = true,
                        'i' => return None, // `-i` bundled with other flags or suffix is ambiguous
                        _ => return None,
                    }
                }
            }
            _ => break,
        }
        i += 1;
    }
    let script = args.get(i)?.as_str();
    i += 1;
    let parts = split_sed_script(script)?;
    let mut exprs = Vec::with_capacity(parts.len());
    for part in parts {
        exprs.push(parse_one_sed_expr(part, extended)?);
    }
    Some(SedSubst {
        exprs,
        in_place,
        files: &args[i..],
    })
}

fn has_escaped_char(s: &str, ch: char) -> bool {
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.next() == Some(ch) {
            return true;
        }
    }
    false
}

fn split_sed_delim(s: &str, delim: char, track_class: bool) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let d = delim as u8;
    let mut i = 0usize;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            let next = s[i + 1..].chars().next()?;
            i += 1 + next.len_utf8();
            continue;
        }
        if track_class && b == b'[' && !in_class {
            in_class = true;
            i += 1;
            if bytes.get(i) == Some(&b'^') {
                i += 1;
            }
            if bytes.get(i) == Some(&b']') {
                i += 1;
            }
            continue;
        }
        if track_class && b == b']' && in_class {
            in_class = false;
            i += 1;
            continue;
        }
        if b == d && !in_class {
            return Some((&s[..i], &s[i + 1..]));
        }
        i += 1;
    }
    None
}

fn unescape_sed_delim(raw: &str, delim: char) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek().copied() {
                Some(n) if n == delim => {
                    chars.next();
                    // Escaped delimiter only needs regex escaping if it is a regex metachar.
                    if ".[]()*+?^${}|\\".contains(delim) {
                        out.push('\\');
                    }
                    out.push(delim);
                }
                Some(n) => {
                    out.push('\\');
                    out.push(n);
                    chars.next();
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn translate_sed_replacement(raw: &str, delim: char, captures_len: usize) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => out.push_str("${0}"),
            '$' => out.push_str("$$"),
            '\\' => match chars.next()? {
                '&' => out.push('&'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                d @ '1'..='9' => {
                    let idx = (d as u8 - b'0') as usize;
                    if idx >= captures_len {
                        return None;
                    }
                    let _ = write!(out, "${{{idx}}}");
                }
                ch if ch == delim => {
                    if ch == '$' {
                        out.push_str("$$");
                    } else {
                        out.push(ch);
                    }
                }
                _ => return None,
            },
            _ => out.push(c),
        }
    }
    Some(out)
}

pub(super) fn apply_sed_subst(subst: &SedSubst<'_>, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for raw in text.split_inclusive('\n') {
        // The CR of a CRLF file belongs to the line's end: `s/x$/y/` matches before it, and it stays.
        let end = ["\r\n", "\n"].into_iter().find(|e| raw.ends_with(e)).unwrap_or("");
        let mut line = std::borrow::Cow::Borrowed(&raw[..raw.len() - end.len()]);
        for expr in &subst.exprs {
            let replaced = if expr.global {
                expr.re.replace_all(&line, expr.replacement.as_str())
            } else {
                expr.re.replace(&line, expr.replacement.as_str())
            };
            if let std::borrow::Cow::Owned(s) = replaced {
                line = std::borrow::Cow::Owned(s);
            }
        }
        out.push_str(&line);
        out.push_str(end);
    }
    out
}

fn write_atomic_sed(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let target_md = fs::symlink_metadata(path)?;
    if !target_md.is_file() || target_md.file_type().is_symlink() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "target is not a regular file"));
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".qx-sed-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let res = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        let mut f = opts.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// `sed -n 'A,Bp'` (and `-n Ap`) prints one line range, and `sed [-E|-r] [-i] 's/pat/rep/[g]'`
/// applies a simple substitution. Every other script, flag, `$` address or multi-address form
/// returns `None` so real `sed` answers.
pub(super) fn cmd_sed(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    if let Some(subst) = parse_sed_subst(args) {
        if subst.files.is_empty() {
            return None;
        }
        // Read & validate every file before mutating any of them in `-i` mode.
        let mut loaded: Vec<(PathBuf, String)> = Vec::with_capacity(subst.files.len());
        for raw in subst.files {
            if raw == "-" || raw.starts_with('-') || wildcard(raw) {
                return None;
            }
            let path = path_of(cwd, raw);
            let md = fs::symlink_metadata(&path).ok()?;
            if !md.is_file() || md.file_type().is_symlink() || md.len() > READ_CAP {
                return None;
            }
            let bytes = fs::read(&path).ok()?;
            if bytes.contains(&0) {
                return None;
            }
            let text = std::str::from_utf8(&bytes).ok()?.to_string();
            loaded.push((path, text));
        }
        if subst.in_place {
            let mut err = String::new();
            for (path, text) in loaded {
                let updated = apply_sed_subst(&subst, &text);
                // Avoid rewriting unchanged files so dev watchers and cargo rebuilds stay idle.
                if updated == text {
                    continue;
                }
                if let Err(e) = write_atomic_sed(&path, &updated) {
                    let _ = writeln!(err, "sed: {}: {e}", path.display());
                }
            }
            return Some(done(String::new(), err));
        }
        // sed reads the files as one stream of lines: a last line without a newline still ends there.
        let mut all = String::new();
        for (_, text) in &loaded {
            if !text.is_empty() && !all.is_empty() && !all.ends_with('\n') {
                all.push('\n');
            }
            all.push_str(text);
        }
        return Some(ok(apply_sed_subst(&subst, &all)));
    }
    let (from, to, rest) = parse_sed_range(args)?;
    let mut paths: Vec<&str> = Vec::new();
    for raw in rest {
        if raw == "-" || raw.starts_with('-') || wildcard(raw) {
            return None;
        }
        paths.push(raw.as_str());
    }
    if paths.is_empty() {
        // No file means stdin, which qx never gives a child.
        return None;
    }
    let mut out = String::new();
    let mut line_no = 0usize;
    // The last line printed had no newline (end of a file): GNU sed adds it once more output follows.
    let mut owed_newline = false;
    let mut emit = |line: &str, out: &mut String| {
        let has_nl = line.ends_with('\n');
        let line = line.strip_suffix('\n').unwrap_or(line);
        if owed_newline {
            out.push('\n');
        }
        out.push_str(line);
        if has_nl {
            out.push('\n');
        }
        // The last line of the input keeps whatever terminator it had.
        owed_newline = !has_nl;
    };
    for raw in &paths {
        let path = path_of(cwd, raw);
        let md = fs::metadata(&path).ok()?;
        if !md.is_file() {
            return None;
        }
        if md.len() > READ_CAP {
            // Past the cap: stream the top of the file and stop at the range. A range that does not end
            // inside the first READ_CAP bytes, or a binary file, is the real tool's.
            let mut reader = BufReader::new(fs::File::open(&path).ok()?.take(READ_CAP));
            let mut buf = Vec::new();
            while line_no < to {
                buf.clear();
                if reader.read_until(b'\n', &mut buf).ok()? == 0 {
                    break;
                }
                if buf.contains(&0) || (!buf.ends_with(b"\n") && reader.get_ref().limit() == 0) {
                    return None;
                }
                line_no += 1;
                if line_no >= from {
                    emit(&crate::exec::decode(&buf), &mut out);
                }
            }
            if line_no < to && reader.get_ref().limit() == 0 {
                return None;
            }
            continue;
        }
        let bytes = fs::read(&path).ok()?;
        if bytes[..bytes.len().min(8192)].contains(&0) {
            return None;
        }
        let text = crate::exec::decode(&bytes);
        for line in text.split_inclusive('\n') {
            line_no += 1;
            if line_no > to {
                break;
            }
            if line_no >= from {
                emit(line, &mut out);
            }
        }
    }
    Some(ok(out))
}
