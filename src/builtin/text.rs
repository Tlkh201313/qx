//! Reading files: `cat`, `head` and `wc`, and the caps on how much is read.

use super::{done, fail, ok, path_of, stopped, wildcard};
use crate::exec::Outcome;
use std::fmt::Write as _;
use std::fs::File;
use std::io::BufRead;
use std::io::Read;
use std::io::Seek;
use std::io::{BufReader, SeekFrom};
use std::path::Path;

// ---------------------------------------------------------------- reading

pub(super) const READ_CAP: u64 = 32 * 1024 * 1024;

fn read_text_capped(path: &Path) -> std::io::Result<(String, bool)> {
    let f = File::open(path)?;
    let mut buf = Vec::new();
    f.take(READ_CAP + 1).read_to_end(&mut buf)?;
    let cut = buf.len() as u64 > READ_CAP;
    if cut {
        buf.truncate(READ_CAP as usize);
    }
    Ok((crate::exec::decode_owned(buf), cut))
}

/// A whole file for `cat`. Past the cap it keeps the start and the last 2 MiB (a log's failure is at its
/// end) with a marker for the middle, as a command's captured output does; the flag says it did.
fn read_text_ends(path: &Path) -> std::io::Result<(String, bool)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut bom = [0u8; 2];
    let got = f.read(&mut bom)?;
    f.seek(SeekFrom::Start(0))?;
    // UTF-16 has to be decoded from its start, so it keeps the plain cap.
    if len <= READ_CAP || crate::fsops::is_utf16(&bom[..got]) {
        drop(f);
        let (mut text, cut) = read_text_capped(path)?;
        if cut {
            text.push_str("\n[qx] cat truncated at 32 MiB\n");
        }
        return Ok((text, cut));
    }
    let tail_len = READ_CAP / 16;
    let mut head = Vec::new();
    // 256 bytes of room for the marker line, so the joined text always fits under the cap `cat` enforces
    // afterwards (that cut would otherwise take the end this function exists to keep).
    f.by_ref().take(READ_CAP - tail_len - 256).read_to_end(&mut head)?;
    let mut tail = Vec::new();
    f.seek(SeekFrom::Start(len - tail_len))?;
    f.take(tail_len).read_to_end(&mut tail)?;
    // Whole lines on both sides of the gap.
    if let Some(i) = head.iter().rposition(|&b| b == b'\n') {
        head.truncate(i + 1);
    }
    if let Some(i) = tail.iter().position(|&b| b == b'\n') {
        tail.drain(..=i);
    }
    let omitted = len - head.len() as u64 - tail.len() as u64;
    head.extend_from_slice(format!("[qx] ... {omitted} bytes omitted (cat reads at most 32 MiB) ...\n").as_bytes());
    head.extend_from_slice(&tail);
    Ok((crate::exec::decode_owned(head), true))
}

pub(super) fn cmd_cat(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let mut number = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a == "-n" {
            number = true;
        } else if a.starts_with('-') || wildcard(a) {
            // A bare `-` is stdin, which the real cat reads.
            return None;
        } else {
            files.push(a);
        }
    }
    if files.is_empty() {
        return None;
    }

    let mut out = String::new();
    let mut err = String::new();
    let mut n = 0usize;
    for f in files {
        let path = path_of(cwd, f);
        match read_text_ends(&path) {
            Ok((text, _cut)) => {
                if number {
                    // Each line keeps its own terminator: CRLF stays CRLF, a missing final newline stays missing.
                    // A line a file left open runs on into the next one and is numbered once.
                    for line in text.split_inclusive('\n') {
                        if out.is_empty() || out.ends_with('\n') {
                            n += 1;
                            let _ = write!(out, "{n:>6}\t");
                        }
                        out.push_str(line);
                    }
                } else if out.is_empty() {
                    out = text; // the common case: one file, no second copy
                } else {
                    out.push_str(&text);
                }
                if out.len() > READ_CAP as usize {
                    out.truncate(crate::compact::floor_boundary(&out, READ_CAP as usize));
                    out.push_str("\n[qx] cat truncated at 32 MiB\n");
                    break;
                }
            }
            Err(e) => {
                err.push_str(&format!("cat: {}: {}\n", path.display(), why(&path, &e)));
            }
        }
    }
    Some(done(out, err))
}

/// Windows calls opening a folder "Access is denied", which reads as a permissions problem.
fn why(path: &Path, e: &std::io::Error) -> String {
    if path.is_dir() { "Is a directory".to_string() } else { e.to_string() }
}

/// `usize::parse` accepts `+2`, which `tail -n +2` means as "from line 2".
pub(super) fn count_arg(s: &str) -> Option<usize> {
    if s.starts_with('+') {
        None
    } else {
        s.parse().ok()
    }
}

/// `-n` counts lines, `-c` counts bytes; the last one on the line wins, as in GNU.
#[derive(Clone, Copy)]
pub(super) enum Window {
    Lines(usize),
    /// `tail -n +N` (1-based start line, stdin filter only).
    FromLine(usize),
    Bytes(usize),
}

pub(super) fn parse_head_args(args: &[String], allow_plus: bool) -> Option<(Window, Vec<&str>)> {
    let mut window = Window::Lines(10);
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let spec = if a == "-n" || a == "--lines" {
            i += 1;
            Some((false, args.get(i)?.as_str()))
        } else if a == "-c" || a == "--bytes" {
            i += 1;
            Some((true, args.get(i)?.as_str()))
        } else if let Some(rest) = a.strip_prefix("--lines=") {
            Some((false, rest))
        } else if let Some(rest) = a.strip_prefix("--bytes=") {
            Some((true, rest))
        } else if let Some(rest) = a.strip_prefix("-n") {
            Some((false, rest))
        } else if let Some(rest) = a.strip_prefix("-c") {
            Some((true, rest))
        } else if a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            // `-40` is POSIX/GNU shorthand for `-n 40`.
            Some((false, &a[1..]))
        } else {
            None
        };
        match spec {
            Some((false, rest)) if allow_plus && rest.starts_with('+') => {
                let n = count_arg(&rest[1..])?;
                window = Window::FromLine(n.max(1));
                i += 1;
            }
            Some((bytes, rest)) => {
                let n = count_arg(rest)?;
                window = if bytes { Window::Bytes(n) } else { Window::Lines(n) };
                i += 1;
            }
            None if a == "--" => {
                files.extend(args[i + 1..].iter().map(String::as_str));
                break;
            }
            None if (a.starts_with('-') && a.len() > 1) || wildcard(a) => return None,
            None => {
                files.push(a);
                i += 1;
            }
        }
    }
    Some((window, files))
}

/// When a pipeline stage is a plain stdin `head -N` / `head -n N`, returns `Some(N)` so an
/// upstream native command can stop streaming as soon as `N` lines have arrived.
pub fn head_line_limit(program: &str, args: &[String]) -> Option<usize> {
    if !program.eq_ignore_ascii_case("head") {
        return None;
    }
    let (Window::Lines(n), files) = parse_head_args(args, false)? else { return None };
    if files.is_empty() || files == ["-"] { Some(n) } else { None }
}

pub(super) fn cmd_head(args: &[String], cwd: Option<&Path>, tail: bool) -> Option<Outcome> {
    let (window, files) = parse_head_args(args, false)?;
    if files.len() != 1 || files[0] == "-" {
        return None;
    }
    let path = path_of(cwd, files[0]);
    let tool = if tail { "tail" } else { "head" };
    if let Window::Bytes(n) = window {
        return match read_bytes_window(&path, n, tail) {
            Ok(Some(t)) => Some(ok(t)),
            // Raw bytes cannot survive the reply format: a binary window runs for real.
            Ok(None) => None,
            Err(e) => Some(fail(format!("{tool}: {}: {}", path.display(), why(&path, &e)))),
        };
    }
    let Window::Lines(count) = window else { return None };
    match read_head_tail(&path, count, tail) {
        Ok(Some(t)) => Some(ok(t)),
        // Too big for the 32 MiB window: the real tool prints all of it.
        Ok(None) => None,
        Err(e) => Some(fail(format!("{tool}: {}: {}", path.display(), why(&path, &e)))),
    }
}

/// `-c`: a byte window, text only. A window that is binary or not valid UTF-8 is left to the
/// real tool, because mangled bytes would be worse than a spawn.
fn read_bytes_window(path: &Path, n: usize, tail: bool) -> std::io::Result<Option<String>> {
    // GNU tail does not open a file it will print nothing of; head does, and fails on a missing one.
    if n == 0 && tail {
        return Ok(Some(String::new()));
    }
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let want = len.min(n as u64);
    // Past the cap the window would be cut short; the real tool prints all of it.
    if want > READ_CAP {
        return Ok(None);
    }
    let start = if tail { len - want } else { 0 };
    let mut buf = vec![0u8; want as usize];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut buf)?;
    if buf.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(buf).ok())
}

/// Read only what `head`/`tail` needs, from a 32 MiB window. `None` when the window is too small
/// to hold the answer, so the real tool answers instead of a silently short result.
pub(super) fn read_head_tail(path: &Path, count: usize, tail: bool) -> std::io::Result<Option<String>> {
    if count == 0 && tail {
        return Ok(Some(String::new()));
    }
    let mut f = File::open(path)?;
    if count == 0 {
        return Ok(Some(String::new()));
    }
    // UTF-16 (PowerShell 5.1 `>`) has to be decoded whole: a line slice or a mid-file window has no BOM.
    let mut bom = [0u8; 2];
    let got = f.read(&mut bom)?;
    f.seek(SeekFrom::Start(0))?;
    if crate::fsops::is_utf16(&bom[..got]) {
        let (text, cut) = read_text_capped(path)?;
        if cut {
            return Ok(None);
        }
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let pick = if tail { &lines[lines.len().saturating_sub(count)..] } else { &lines[..lines.len().min(count)] };
        return Ok(Some(pick.concat()));
    }
    let len = f.metadata()?.len();
    if !tail {
        // Stream until `count` lines instead of reading the whole 32 MiB window.
        let mut reader = BufReader::new(f.take(READ_CAP));
        let mut out = String::new();
        let mut buf = Vec::new();
        let mut seen = 0usize;
        while seen < count {
            buf.clear();
            let n = reader.read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            seen += 1;
            // Verbatim: output can be redirected to a file, so CRLF and a missing final newline survive.
            out.push_str(&crate::exec::decode(&buf));
        }
        if seen < count && len > READ_CAP && reader.get_ref().limit() == 0 {
            return Ok(None);
        }
        return Ok(Some(out));
    }

    // Walk backwards in small chunks until enough line breaks are found. The
    // 32 MiB bound keeps a newline-free multi-GB file from being loaded whole.
    let mut pos = len;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut total = 0usize;
    let mut newlines = 0usize;
    while pos > 0 && total < READ_CAP as usize {
        let take = (pos.min(64 * 1024) as usize).min(READ_CAP as usize - total);
        pos -= take as u64;
        let mut chunk = vec![0u8; take];
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut chunk)?;
        newlines += chunk.iter().filter(|b| **b == b'\n').count();
        total += take;
        chunks.push(chunk);
        if pos == 0 || newlines > count {
            break;
        }
    }
    if pos > 0 && newlines <= count {
        return Ok(None);
    }
    let mut buf = Vec::with_capacity(total);
    for chunk in chunks.iter().rev() {
        buf.extend_from_slice(chunk);
    }
    let text = crate::exec::decode(&buf);
    let text = if pos > 0 {
        match text.find('\n') {
            Some(i) => text[i + 1..].to_string(),
            None => String::new(),
        }
    } else {
        text
    };

    let mut ring: std::collections::VecDeque<&str> = std::collections::VecDeque::new();
    for line in text.split_inclusive('\n') {
        if ring.len() == count {
            ring.pop_front();
        }
        ring.push_back(line);
    }
    Ok(Some(ring.into_iter().collect()))
}

/// `wc`'s flags as [lines, words, bytes], all three when none is given, and its operands. A bare `-`
/// is stdin, which only the real tool reads.
pub(super) fn parse_wc(args: &[String]) -> Option<([bool; 3], Vec<&str>)> {
    let mut want = [false; 3];
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if let Some(flags) = a.strip_prefix('-') {
            if flags.is_empty() {
                return None;
            }
            for ch in flags.chars() {
                want[match ch {
                    'l' => 0,
                    'w' => 1,
                    'c' => 2,
                    _ => return None,
                }] = true;
            }
        } else if wildcard(a) {
            return None;
        } else {
            files.push(a);
        }
    }
    if want == [false; 3] {
        want = [true; 3];
    }
    Some((want, files))
}

/// One `wc` row: the counts asked for, right-aligned to `width`, then the name if there is one.
pub(super) fn wc_row(counts: [usize; 3], want: [bool; 3], width: usize, name: &str) -> String {
    let mut cols: Vec<String> = counts.iter().zip(want).filter(|(_, w)| *w).map(|(n, _)| format!("{n:>width$}")).collect();
    if !name.is_empty() {
        cols.push(name.to_string());
    }
    cols.join(" ") + "\n"
}

pub(super) fn cmd_wc(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let (want, files) = parse_wc(args)?;
    if files.is_empty() {
        return None;
    }
    let mut rows = Vec::with_capacity(files.len() + 1);
    let mut total = [0usize; 3];
    for &name in &files {
        let path = path_of(cwd, name);
        // GNU prints an error and a `0` row for a folder: the real one does that.
        if path.is_dir() {
            return None;
        }
        match File::open(&path).and_then(count) {
            Ok((_, false)) if want[1] => return None,
            Ok((c, _)) => {
                total = [total[0] + c[0], total[1] + c[1], total[2] + c[2]];
                rows.push((c, name));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Some(stopped()),
            // With several files the real one words its error among the rows of the others.
            Err(_) if files.len() > 1 => return None,
            Err(e) => return Some(fail(format!("wc: {}: {e}", path.display()))),
        }
    }
    // GNU's width: none for one count of one file, else the digits of all the files' bytes.
    let single = files.len() == 1 && want.iter().filter(|w| **w).count() == 1;
    let width = if single { 1 } else { total[2].to_string().len() };
    if files.len() > 1 {
        rows.push((total, "total"));
    }
    Some(ok(rows.into_iter().map(|(c, name)| wc_row(c, want, width, name)).collect()))
}

/// [lines, words, bytes] of a stream and whether it is all ASCII. Streamed so `wc` on a
/// multi-gigabyte log stays bounded.
pub(super) fn count(mut f: impl Read) -> std::io::Result<([usize; 3], bool)> {
    let mut buf = [0u8; 64 * 1024];
    let (mut lines, mut words, mut bytes) = (0usize, 0usize, 0usize);
    let mut in_word = false;
    let mut ascii = true;
    loop {
        if crate::exec::should_stop() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped (cancelled or timed out)"));
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        bytes += n;
        for &b in &buf[..n] {
            if b == b'\n' {
                lines += 1;
            }
            ascii &= b.is_ascii();
            // C `isspace` also counts the vertical tab, which `is_ascii_whitespace` leaves out.
            if b.is_ascii_whitespace() || b == 0x0B {
                in_word = false;
            } else if b.is_ascii_graphic() && !in_word {
                // GNU starts a word on a printable character only, and a control byte ends none.
                in_word = true;
                words += 1;
            }
        }
    }
    // GNU counts words by locale whitespace (U+00A0 and friends in UTF-8); only ASCII is exact here.
    Ok(([lines, words, bytes], ascii))
}
