//! The built-ins that filter the standard output of the command before them in a pipe.

use super::grep::{grep_body, parse_grep_args};
use super::sed::{apply_sed_subst, parse_sed_range, parse_sed_subst};
use super::text::{Window, count_arg, parse_head_args};
use super::{env_of, ok};
use crate::exec::Outcome;
use std::fmt::Write as _;
use std::time::Instant;

// --------------------------------------------------------- in-memory pipe filters

/// Run a downstream pipeline filter (`| head`, `| tail`, `| grep`, `| wc`, `| sed -n`, `| cut`,
/// `| sort`, `| uniq`, `| tr`, `| cat`) in-process on `stdin`. Conservative: any unsupported flag,
/// file operand or subtle locale case returns `None` so the caller falls back to the real shell.
pub fn try_filter(program: &str, args: &[String], stdin: &str, envs: &[(String, String)]) -> Option<Outcome> {
    if env_of(envs, "QX_NO_BUILTINS").as_deref() == Some("1") {
        return None;
    }
    let start = Instant::now();
    let name = program.to_ascii_lowercase();
    let mut out = match name.as_str() {
        "head" => filter_head(args, stdin, false),
        "tail" => filter_head(args, stdin, true),
        "grep" => filter_grep(args, stdin),
        "wc" => filter_wc(args, stdin),
        "sed" => filter_sed(args, stdin),
        "cut" => filter_cut(args, stdin),
        "sort" => filter_sort(args, stdin),
        "uniq" => filter_uniq(args, stdin),
        "tr" => filter_tr(args, stdin),
        "cat" if args.is_empty() || args == ["-"] => Some(ok(stdin.to_string())),
        _ => None,
    }?;
    out.elapsed = start.elapsed();
    Some(out)
}

/// True when `program` is a filter `try_filter` knows how to inspect (cheap pre-check for planning).
pub fn is_filter_name(program: &str) -> bool {
    matches!(
        program.to_ascii_lowercase().as_str(),
        "head" | "tail" | "grep" | "wc" | "sed" | "cut" | "sort" | "uniq" | "tr" | "cat"
    )
}

fn filter_head(args: &[String], stdin: &str, tail: bool) -> Option<Outcome> {
    let (window, files) = parse_head_args(args, tail)?;
    if !(files.is_empty() || files == ["-"]) {
        return None;
    }
    match window {
        Window::Lines(n) => {
            if n == 0 {
                return Some(ok(String::new()));
            }
            if !tail {
                let mut out = String::new();
                for line in stdin.split_inclusive('\n').take(n) {
                    out.push_str(line);
                }
                Some(ok(out))
            } else {
                let lines: Vec<&str> = stdin.split_inclusive('\n').collect();
                let start = lines.len().saturating_sub(n);
                Some(ok(lines[start..].concat()))
            }
        }
        Window::FromLine(from) => {
            let lines: Vec<&str> = stdin.split_inclusive('\n').collect();
            let start = from.saturating_sub(1).min(lines.len());
            Some(ok(lines[start..].concat()))
        }
        Window::Bytes(n) => {
            let bytes = stdin.as_bytes();
            let take = bytes.len().min(n);
            let slice = if tail { &bytes[bytes.len() - take..] } else { &bytes[..take] };
            Some(ok(std::str::from_utf8(slice).ok()?.to_string()))
        }
    }
}

fn filter_grep(args: &[String], stdin: &str) -> Option<Outcome> {
    let spec = parse_grep_args(args)?;
    if spec.recursive || spec.include.is_some() {
        return None;
    }
    if !(spec.operands.is_empty() || (spec.operands.len() == 1 && spec.operands[0] == "-")) {
        return None;
    }
    let disp = if spec.filename_mode == Some(true) { Some("(standard input)") } else { None };
    let mut out = String::new();
    let mut hits = 0usize;
    let mut printed = false;
    let capped = grep_body(stdin, disp, &spec, &mut out, &mut hits, &mut printed);
    if capped {
        return Some(ok(out));
    }
    Some(Outcome { code: i32::from(hits == 0), stdout: out, ..Outcome::default() })
}

fn filter_wc(args: &[String], stdin: &str) -> Option<Outcome> {
    let (mut lines_f, mut words_f, mut bytes_f) = (false, false, false);
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'l' => lines_f = true,
                    'w' => words_f = true,
                    'c' => bytes_f = true,
                    _ => return None,
                }
            }
        } else {
            return None;
        }
    }
    let bytes = stdin.as_bytes();
    let any = lines_f || words_f || bytes_f;
    if !bytes.is_ascii() && (words_f || !any) {
        return None;
    }
    let mut lines = 0usize;
    let mut words = 0usize;
    let mut in_word = false;
    for &b in bytes {
        if b == b'\n' {
            lines += 1;
        }
        if b.is_ascii_whitespace() || b == 0x0B {
            in_word = false;
        } else if !in_word {
            in_word = true;
            words += 1;
        }
    }
    let count = usize::from(lines_f) + usize::from(words_f) + usize::from(bytes_f);
    let out = if count == 1 {
        let v = if lines_f { lines } else if words_f { words } else { bytes.len() };
        format!("{v}\n")
    } else {
        let mut cols = Vec::new();
        if lines_f || !any {
            cols.push(format!("{lines:>7}"));
        }
        if words_f || !any {
            cols.push(format!("{words:>7}"));
        }
        if bytes_f || !any {
            cols.push(format!("{:>7}", bytes.len()));
        }
        format!("{}\n", cols.join(" "))
    };
    Some(ok(out))
}

fn filter_sed(args: &[String], stdin: &str) -> Option<Outcome> {
    if let Some(subst) = parse_sed_subst(args) {
        if subst.in_place || !(subst.files.is_empty() || subst.files == ["-"]) {
            return None;
        }
        return Some(ok(apply_sed_subst(&subst, stdin)));
    }
    let (from, to, rest) = parse_sed_range(args)?;
    if !(rest.is_empty() || rest == ["-"]) {
        return None;
    }
    let mut out = String::new();
    for (idx, line) in stdin.split_inclusive('\n').enumerate() {
        let n = idx + 1;
        if n > to {
            break;
        }
        if n >= from {
            out.push_str(line);
        }
    }
    Some(ok(out))
}

/// Parse GNU `cut` range list (`1-220`, `1,3,5`, `2-`, `-10`) into sorted merged 1-based inclusive
/// `(lo, hi)` intervals (`usize::MAX` for open end).
fn parse_cut_ranges(spec: &str) -> Option<Vec<(usize, usize)>> {
    if spec.is_empty() {
        return None;
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for part in spec.split(',') {
        let (lo, hi) = match part.split_once('-') {
            Some(("", "")) => return None,
            Some(("", b)) => (1, count_arg(b)?),
            Some((a, "")) => (count_arg(a)?, usize::MAX),
            Some((a, b)) => (count_arg(a)?, count_arg(b)?),
            None => {
                let n = count_arg(part)?;
                (n, n)
            }
        };
        if lo == 0 || hi < lo {
            return None;
        }
        ranges.push((lo, hi));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        if let Some(last) = merged.last_mut() {
            if lo <= last.1.saturating_add(1) {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        merged.push((lo, hi));
    }
    Some(merged)
}

fn filter_cut(args: &[String], stdin: &str) -> Option<Outcome> {
    let mut chars_spec: Option<String> = None;
    let mut fields_spec: Option<String> = None;
    let mut delim: char = '\t';
    let mut has_delim = false;
    let mut only_delimited = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-" {
            i += 1;
            continue;
        }
        if a == "-s" || a == "--only-delimited" {
            only_delimited = true;
        } else if a == "-c" || a == "--characters" {
            if chars_spec.is_some() {
                return None;
            }
            i += 1;
            chars_spec = Some(args.get(i)?.clone());
        } else if let Some(rest) = a.strip_prefix("-c").or_else(|| a.strip_prefix("--characters=")) {
            if chars_spec.is_some() {
                return None;
            }
            chars_spec = Some(rest.to_string());
        } else if a == "-f" || a == "--fields" {
            if fields_spec.is_some() {
                return None;
            }
            i += 1;
            fields_spec = Some(args.get(i)?.clone());
        } else if let Some(rest) = a.strip_prefix("-f").or_else(|| a.strip_prefix("--fields=")) {
            if fields_spec.is_some() {
                return None;
            }
            fields_spec = Some(rest.to_string());
        } else if a == "-d" || a == "--delimiter" {
            i += 1;
            let d = args.get(i)?;
            let mut cs = d.chars();
            delim = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            has_delim = true;
        } else if let Some(rest) = a.strip_prefix("-d").or_else(|| a.strip_prefix("--delimiter=")) {
            let mut cs = rest.chars();
            delim = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            has_delim = true;
        } else {
            return None;
        }
        i += 1;
    }
    if chars_spec.is_some() == fields_spec.is_some() {
        return None;
    }
    if chars_spec.is_some() && (has_delim || only_delimited) {
        return None;
    }
    let ranges = parse_cut_ranges(chars_spec.as_deref().or(fields_spec.as_deref())?)?;
    let mut out = String::with_capacity(stdin.len().min(64 * 1024));
    for raw in stdin.split_inclusive('\n') {
        let has_nl = raw.ends_with('\n');
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        if chars_spec.is_some() {
            for (idx, ch) in line.chars().enumerate() {
                let pos = idx + 1;
                if ranges.iter().any(|&(lo, hi)| pos >= lo && pos <= hi) {
                    out.push(ch);
                }
            }
            if has_nl || !line.is_empty() {
                out.push('\n');
            }
        } else if !line.contains(delim) {
            if !only_delimited {
                out.push_str(line);
                if has_nl || !line.is_empty() {
                    out.push('\n');
                }
            }
        } else {
            let mut first = true;
            for (idx, field) in line.split(delim).enumerate() {
                let pos = idx + 1;
                if ranges.iter().any(|&(lo, hi)| pos >= lo && pos <= hi) {
                    if !first {
                        out.push(delim);
                    }
                    first = false;
                    out.push_str(field);
                }
            }
            if has_nl || !line.is_empty() {
                out.push('\n');
            }
        }
    }
    Some(ok(out))
}

/// GNU `sort -n` leading number: skips only ASCII space/tab (never `+`), normalizes `-0.0` to
/// `0.0`, and declines numbers with >15 significant digits where `f64` loses integer precision.
fn leading_num(s: &str) -> Option<f64> {
    let s = s.trim_start_matches([' ', '\t']);
    let mut end = 0;
    let b = s.as_bytes();
    if b.get(end) == Some(&b'-') {
        end += 1;
    }
    let mut sig_digits = 0usize;
    let mut nonzero = false;
    let mut saw_digit = false;
    while end < b.len() && b[end].is_ascii_digit() {
        saw_digit = true;
        if b[end] != b'0' {
            nonzero = true;
        }
        if nonzero {
            sig_digits += 1;
        }
        end += 1;
    }
    if b.get(end) == Some(&b'.') {
        end += 1;
        while end < b.len() && b[end].is_ascii_digit() {
            saw_digit = true;
            if b[end] != b'0' {
                nonzero = true;
            }
            if nonzero {
                sig_digits += 1;
            }
            end += 1;
        }
    }
    if !saw_digit {
        return Some(0.0);
    }
    if sig_digits > 15 {
        return None;
    }
    let v = s[..end].parse::<f64>().ok()?;
    Some(if v == 0.0 { 0.0 } else { v })
}

fn filter_sort(args: &[String], stdin: &str) -> Option<Outcome> {
    let (mut reverse, mut numeric, mut unique, mut fold) = (false, false, false, false);
    let mut saw_dash = false;
    for a in args {
        if a == "-" {
            if saw_dash {
                return None;
            }
            saw_dash = true;
            continue;
        }
        if let Some(rest) = a.strip_prefix("--") {
            match rest {
                "reverse" => reverse = true,
                "numeric-sort" => numeric = true,
                "unique" => unique = true,
                "ignore-case" => fold = true,
                _ => return None,
            }
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'r' => reverse = true,
                    'n' => numeric = true,
                    'u' => unique = true,
                    'f' => fold = true,
                    _ => return None,
                }
            }
        } else {
            return None;
        }
    }
    let mut lines: Vec<&str> = stdin
        .split_inclusive('\n')
        .map(|l| l.strip_suffix('\n').unwrap_or(l))
        .collect();
    if numeric {
        // Pre-validate every line fits safely in exact f64 precision; decline >53-bit ints.
        let mut keyed: Vec<(f64, &str)> = Vec::with_capacity(lines.len());
        for l in lines {
            keyed.push((leading_num(l)?, l));
        }
        keyed.sort_by(|(na, a), (nb, b)| {
            // GNU sort -u disables the last-resort full-line comparison and keeps the first
            // input line for each equal key (Rust's `sort_by` is stable, preserving input order).
            let ord = if unique {
                na.total_cmp(nb)
            } else {
                na.total_cmp(nb).then_with(|| {
                    if fold {
                        a.to_ascii_lowercase()
                            .cmp(&b.to_ascii_lowercase())
                            .then_with(|| a.cmp(b))
                    } else {
                        a.cmp(b)
                    }
                })
            };
            if reverse { ord.reverse() } else { ord }
        });
        if unique {
            keyed.dedup_by(|(na, _), (nb, _)| na.total_cmp(nb).is_eq());
        }
        let mut out = String::with_capacity(stdin.len() + 1);
        for (_, l) in keyed {
            out.push_str(l);
            out.push('\n');
        }
        return Some(ok(out));
    }
    lines.sort_by(|a, b| {
        let ord = if fold {
            let base = a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase());
            if unique { base } else { base.then_with(|| a.cmp(b)) }
        } else {
            a.cmp(b)
        };
        if reverse { ord.reverse() } else { ord }
    });
    if unique {
        lines.dedup_by(|a, b| if fold { a.eq_ignore_ascii_case(b) } else { a == b });
    }
    let mut out = String::with_capacity(stdin.len() + 1);
    for l in lines {
        out.push_str(l);
        out.push('\n');
    }
    Some(ok(out))
}

fn filter_uniq(args: &[String], stdin: &str) -> Option<Outcome> {
    let (mut count, mut repeated, mut unique_only, mut fold) = (false, false, false, false);
    let mut saw_dash = false;
    for a in args {
        if a == "-" {
            if saw_dash {
                return None;
            }
            saw_dash = true;
            continue;
        }
        if let Some(rest) = a.strip_prefix("--") {
            match rest {
                "count" => count = true,
                "repeated" => repeated = true,
                "unique" => unique_only = true,
                "ignore-case" => fold = true,
                _ => return None,
            }
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'c' => count = true,
                    'd' => repeated = true,
                    'u' => unique_only = true,
                    'i' => fold = true,
                    _ => return None,
                }
            }
        } else {
            return None;
        }
    }
    let mut out = String::with_capacity(stdin.len());
    let mut cur: Option<(&str, usize)> = None;
    let flush = |cur: Option<(&str, usize)>, out: &mut String| {
        let Some((line, n)) = cur else { return };
        if (repeated && n < 2) || (unique_only && n > 1) {
            return;
        }
        if count {
            let _ = writeln!(out, "{n:>7} {line}");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    };
    for raw in stdin.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let same = cur.is_some_and(|(prev, _)| if fold { prev.eq_ignore_ascii_case(line) } else { prev == line });
        if same {
            if let Some((_, n)) = cur.as_mut() {
                *n += 1;
            }
        } else {
            flush(cur, &mut out);
            cur = Some((line, 1));
        }
    }
    flush(cur, &mut out);
    Some(ok(out))
}

fn expand_tr_set(s: &str) -> Option<Vec<u8>> {
    // Decline POSIX classes `[:...]`, equivalence `[=c=]`, and repeat syntax `[c*n]`.
    if !s.is_ascii() || s.contains('[') {
        return None;
    }
    let b = s.as_bytes();
    let mut chars = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let ch = if b[i] == b'\\' {
            i += 1;
            match *b.get(i)? {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'\\' => b'\\',
                _ => return None,
            }
        } else {
            b[i]
        };
        i += 1;
        if b.get(i) == Some(&b'-') && i + 1 < b.len() {
            i += 1;
            let end = if b[i] == b'\\' {
                i += 1;
                match *b.get(i)? {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'\\' => b'\\',
                    _ => return None,
                }
            } else {
                b[i]
            };
            i += 1;
            if end < ch {
                return None;
            }
            for c in ch..=end {
                chars.push(c);
            }
        } else {
            chars.push(ch);
        }
    }
    Some(chars)
}

fn filter_tr(args: &[String], stdin: &str) -> Option<Outcome> {
    if !stdin.is_ascii() {
        return None;
    }
    match args {
        [flag, set] if (flag == "-d" || flag == "--delete") && !(set.len() > 1 && set.starts_with('-')) => {
            let del = expand_tr_set(set)?;
            let mut drop = [false; 128];
            for b in del {
                drop[b as usize] = true;
            }
            let out: String = stdin.bytes().filter(|&b| !drop[b as usize]).map(char::from).collect();
            Some(ok(out))
        }
        [set1, set2] if !set1.starts_with('-') && !set2.starts_with('-') => {
            let s1 = expand_tr_set(set1)?;
            let s2 = expand_tr_set(set2)?;
            if s1.is_empty() || s2.is_empty() {
                return None;
            }
            let mut map: [u8; 128] = std::array::from_fn(|i| i as u8);
            for (idx, &from) in s1.iter().enumerate() {
                let to = s2.get(idx).copied().unwrap_or(*s2.last()?);
                map[from as usize] = to;
            }
            let out: String = stdin.bytes().map(|b| char::from(map[b as usize])).collect();
            Some(ok(out))
        }
        _ => None,
    }
}
