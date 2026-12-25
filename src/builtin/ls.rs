//! `ls` and `dir`: options, the walk, sorting and the listing.

use super::{done, fail, ok, path_of, wildcard};
use crate::exec::Outcome;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------- listing

const LS_HARD_CAP: usize = 1_000_000;
pub(super) const LS_HEADER_THRESHOLD: usize = 200;
const LS_SAMPLE_HEAD: usize = 100;
const LS_SAMPLE_TAIL: usize = 20;
const LS_GAP_DIRS: usize = 50;
const LS_R_LINE_CAP: usize = 2_000;
const LS_MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum LsSort {
    Name,
    Time,
    Size,
}

pub(super) struct LsOpts {
    pub(super) full: bool,
    pub(super) all: bool,
    pub(super) long: bool,
    pub(super) recursive: bool,
    pub(super) reverse: bool,
    pub(super) dirs_as_files: bool,
    pub(super) sort: LsSort,
}

struct LsEntry {
    name: String,
    lower: String,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    readonly: bool,
}

pub(super) struct LsWalk {
    pub(super) shown: usize,
    pub(super) limit: usize,
    pub(super) capped: bool,
    pub(super) depth_capped: bool,
    pub(super) err: String,
}

/// Put the files or folders named on the line in the order `-t`, `-S` and `-r` ask for; without one they
/// stay as typed. `key` gives an operand's name, time and size.
fn sort_operands<T>(rows: &mut [T], opts: &LsOpts, key: impl Fn(&T) -> (&str, Option<SystemTime>, u64)) {
    if opts.reverse || !matches!(opts.sort, LsSort::Name) {
        rows.sort_by(|a, b| key(a).0.cmp(key(b).0));
    }
    match opts.sort {
        LsSort::Name => {}
        LsSort::Time => rows.sort_by_key(|r| std::cmp::Reverse(key(r).1)),
        LsSort::Size => rows.sort_by_key(|r| std::cmp::Reverse(key(r).2)),
    }
    if opts.reverse {
        rows.reverse();
    }
}

pub(super) fn cmd_ls(args: &[String], cwd: Option<&Path>, full: bool) -> Option<Outcome> {
    let mut opts = LsOpts {
        full,
        all: false,
        long: false,
        recursive: false,
        reverse: false,
        dirs_as_files: false,
        sort: LsSort::Name,
    };
    let mut paths: Vec<&str> = Vec::new();
    let mut literal = false;

    for a in args {
        if !literal && a == "--" {
            literal = true;
            continue;
        }
        if !literal && a.starts_with('-') && a.len() > 1 {
            if a.starts_with("--") {
                match a.as_str() {
                    "--color" | "--color=auto" | "--color=never" => continue,
                    // Colours and directory grouping are not produced here: the real ls answers.
                    _ => return None,
                }
            }
            for ch in a[1..].chars() {
                match ch {
                    'a' | 'A' => opts.all = true,
                    'l' => opts.long = true,
                    'R' => opts.recursive = true,
                    'r' => opts.reverse = true,
                    't' => opts.sort = LsSort::Time,
                    'S' => opts.sort = LsSort::Size,
                    'd' => opts.dirs_as_files = true,
                    '1' => {}
                    _ => return None,
                }
            }
        } else {
            if wildcard(a) {
                return None;
            }
            paths.push(a);
        }
    }
    if paths.is_empty() {
        paths.push(".");
    }
    // A long listing would show the target's type and size instead of the link: the real ls answers.
    if opts.long && paths.iter().any(|p| fs::symlink_metadata(path_of(cwd, p)).is_ok_and(|m| m.file_type().is_symlink())) {
        return None;
    }

    let mut out = String::new();
    if opts.dirs_as_files {
        let mut rows = Vec::new();
        for p in paths {
            let path = path_of(cwd, p);
            match fs::metadata(&path) {
                Ok(md) => rows.push((p, md.is_dir(), md.len(), md.modified().ok(), md.permissions().readonly())),
                Err(e) => return Some(fail(format!("ls: {}: {e}", path.display()))),
            }
        }
        sort_operands(&mut rows, &opts, |r| (r.0, r.3, r.2));
        let style = LongStyle::new(opts.full, rows.iter().map(|r| (r.2, r.3, r.1)));
        if opts.long && !rows.is_empty() {
            out.push_str(&style.header());
        }
        for (p, is_dir, len, modified, readonly) in rows {
            write_entry(&mut out, p, is_dir, len, modified, readonly, opts.long, &style);
        }
        return Some(ok(out));
    }

    if opts.recursive {
        let mut walk = LsWalk {
            shown: 0,
            limit: LS_R_LINE_CAP,
            capped: false,
            depth_capped: false,
            err: String::new(),
        };
        for p in &paths {
            let path = path_of(cwd, p);
            if let Err(e) = fs::metadata(&path) {
                return Some(fail(format!("ls: {}: {e}", path.display())));
            }
            list_recursive(&path, p, &opts, &mut out, &mut walk, 0)?;
        }
        // Whoever needs every entry, like the next program in a pipe, gets them from the real `ls`.
        if full && (walk.capped || walk.depth_capped) {
            return None;
        }
        if walk.capped {
            let _ = writeln!(out, "[qx] -R capped at {LS_R_LINE_CAP} displayed entries");
        }
        if walk.depth_capped {
            let _ = writeln!(out, "[qx] -R depth capped at {LS_MAX_DEPTH}");
        }
        // An unreadable subdirectory is an error, not a quiet gap in an otherwise successful listing.
        return Some(done(out, walk.err));
    }

    // Like ls: the file operands first, as one listing, then each directory under a `name:` header, so a
    // file named after a directory is never read as one of its entries. One bad operand does not hide
    // the others: its error goes to stderr and the exit code is 1.
    let multiple = paths.len() > 1;
    let mut err = String::new();
    let mut files: Vec<(&str, fs::Metadata)> = Vec::new();
    let mut dirs: Vec<(&str, PathBuf, fs::Metadata)> = Vec::new();
    for p in paths {
        let path = path_of(cwd, p);
        match fs::metadata(&path) {
            Ok(md) if md.is_dir() => dirs.push((p, path, md)),
            Ok(md) => files.push((p, md)),
            Err(e) => {
                let _ = writeln!(err, "ls: {}: {e}", path.display());
            }
        }
    }
    sort_operands(&mut files, &opts, |(p, md)| (p, md.modified().ok(), md.len()));
    sort_operands(&mut dirs, &opts, |(p, _, md)| (p, md.modified().ok(), md.len()));
    if opts.long && !files.is_empty() {
        let style = LongStyle::new(opts.full, files.iter().map(|(_, md)| (md.len(), md.modified().ok(), false)));
        out.push_str(&style.header());
        for (p, md) in &files {
            write_entry(&mut out, p, false, md.len(), md.modified().ok(), md.permissions().readonly(), true, &style);
        }
    } else {
        for (p, _) in &files {
            out.push_str(p);
            out.push('\n');
        }
    }
    for (p, path, _) in dirs {
        if multiple {
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = writeln!(out, "{p}:");
        }
        match list_dir(&path, &opts) {
            Ok(s) => out.push_str(&s),
            // A symlink in a long listing (see `collect_entries`): the real ls answers.
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return None,
            Err(e) => {
                let _ = writeln!(err, "ls: {}: {e}", path.display());
            }
        }
    }
    Some(done(out, err))
}

fn list_dir(path: &Path, opts: &LsOpts) -> std::io::Result<String> {
    let (mut entries, total, dirs, files, capped) = collect_entries(path, opts)?;
    sort_entries(&mut entries, opts);
    let mut walk = LsWalk {
        shown: 0,
        limit: usize::MAX,
        capped: false,
        depth_capped: false,
        err: String::new(),
    };
    let mut out = String::new();
    write_listing(&mut out, &entries, total, dirs, files, capped, opts, &mut walk);
    Ok(out)
}

/// `None` declines the whole command (a symlink in a long listing).
pub(super) fn list_recursive(
    path: &Path,
    display: &str,
    opts: &LsOpts,
    out: &mut String,
    walk: &mut LsWalk,
    depth: usize,
) -> Option<()> {
    if walk.capped {
        return Some(());
    }
    if depth > LS_MAX_DEPTH {
        walk.depth_capped = true;
        return Some(());
    }

    let (mut entries, total, dirs, files, capped) = match collect_entries(path, opts) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return None,
        Err(e) => {
            let _ = writeln!(walk.err, "ls: {}: {e}", path.display());
            return Some(());
        }
    };
    sort_entries(&mut entries, opts);
    let _ = writeln!(out, "{display}:");
    write_listing(out, &entries, total, dirs, files, capped, opts, walk);
    if walk.capped {
        return Some(());
    }

    let children: Vec<String> = entries
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| e.name.clone())
        .collect();
    for name in children {
        if walk.capped {
            return Some(());
        }
        let child = path.join(&name);
        let child_display = Path::new(display).join(&name).display().to_string();
        list_recursive(&child, &child_display, opts, out, walk, depth + 1)?;
    }
    Some(())
}

fn collect_entries(
    path: &Path,
    opts: &LsOpts,
) -> std::io::Result<(Vec<LsEntry>, usize, usize, usize, bool)> {
    let need_meta = opts.long || opts.sort != LsSort::Name;
    let mut entries: Vec<LsEntry> = Vec::new();
    let (mut total, mut dirs, mut files) = (0usize, 0usize, 0usize);
    let mut capped = false;

    for e in fs::read_dir(path)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if !opts.all && name.starts_with('.') {
            continue;
        }
        total += 1;
        let ft = e.file_type().ok();
        // `-l` would show the target's size and type, not the link: `Unsupported` makes ls decline.
        if opts.long && ft.is_some_and(|t| t.is_symlink()) {
            return Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
        }
        let is_dir = ft.is_some_and(|t| t.is_dir());
        if is_dir {
            dirs += 1;
        } else {
            files += 1;
        }
        if entries.len() >= LS_HARD_CAP {
            capped = true;
            continue;
        }
        let md = if need_meta { e.metadata().ok() } else { None };
        let len = md.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = md.as_ref().and_then(|m| m.modified().ok());
        let readonly = md.as_ref().is_some_and(|m| m.permissions().readonly());
        entries.push(LsEntry {
            lower: name.to_ascii_lowercase(),
            name,
            is_dir,
            len,
            modified,
            readonly,
        });
    }
    Ok((entries, total, dirs, files, capped))
}

fn sort_entries(entries: &mut [LsEntry], opts: &LsOpts) {
    entries.sort_by(|a, b| {
        let order = match opts.sort {
            LsSort::Name => a.lower.cmp(&b.lower),
            LsSort::Time => b.modified.cmp(&a.modified),
            LsSort::Size => b.len.cmp(&a.len),
        };
        order.then_with(|| a.lower.cmp(&b.lower))
    });
    if opts.reverse {
        entries.reverse();
    }
}

#[allow(clippy::too_many_arguments)]
fn write_listing(
    out: &mut String,
    entries: &[LsEntry],
    total: usize,
    dirs: usize,
    files: usize,
    stored_capped: bool,
    opts: &LsOpts,
    walk: &mut LsWalk,
) {
    let full = opts.full;
    if !full && total > LS_HEADER_THRESHOLD {
        write_header(out, total, dirs, files, entries, stored_capped);
    }

    let n = entries.len();
    let style = LongStyle::new(full, entries.iter().map(|e| (e.len, e.modified, e.is_dir)));
    if opts.long && n > 0 {
        out.push_str(&style.header());
    }
    if full || n <= LS_SAMPLE_HEAD + LS_SAMPLE_TAIL {
        for e in entries {
            if !take_line(walk) {
                break;
            }
            write_entry(out, &e.name, e.is_dir, e.len, e.modified, e.readonly, opts.long, &style);
        }
    } else {
        for e in &entries[..LS_SAMPLE_HEAD] {
            if !take_line(walk) {
                break;
            }
            write_entry(out, &e.name, e.is_dir, e.len, e.modified, e.readonly, opts.long, &style);
        }
        if !walk.capped {
            // Directories are navigation anchors: never drop one silently.
            let gap = &entries[LS_SAMPLE_HEAD..n - LS_SAMPLE_TAIL];
            let _ = write!(
                out,
                "... {} more entries (showing {LS_SAMPLE_HEAD}+{LS_SAMPLE_TAIL})",
                gap.len()
            );
            let mut hidden = gap.iter().filter(|e| e.is_dir);
            let names: Vec<&str> = hidden.by_ref().take(LS_GAP_DIRS).map(|e| e.name.as_str()).collect();
            if !names.is_empty() {
                let _ = write!(out, "; dirs inside: {}", names.join(", "));
                let more = hidden.count();
                if more > 0 {
                    let _ = write!(out, " +{more}");
                }
            }
            out.push_str(" ...\n");
            for e in &entries[n - LS_SAMPLE_TAIL..] {
                if !take_line(walk) {
                    break;
                }
                write_entry(out, &e.name, e.is_dir, e.len, e.modified, e.readonly, opts.long, &style);
            }
        }
    }
    if stored_capped {
        let _ = writeln!(
            out,
            "[qx] listing capped at {LS_HARD_CAP} stored entries; total {total}"
        );
    }
}

fn take_line(walk: &mut LsWalk) -> bool {
    if walk.shown >= walk.limit {
        walk.capped = true;
        return false;
    }
    walk.shown += 1;
    true
}

fn write_header(
    out: &mut String,
    total: usize,
    dirs: usize,
    files: usize,
    entries: &[LsEntry],
    capped: bool,
) {
    let mut ext: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for e in entries {
        if e.is_dir {
            continue;
        }
        if let Some(x) = Path::new(&e.name).extension().and_then(|x| x.to_str()) {
            *ext.entry(x).or_insert(0) += 1;
        }
    }
    let mut top: Vec<(&str, usize)> = ext.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    top.truncate(6);

    let _ = write!(out, "[qx] {total} entries ({dirs} dirs, {files} files)");
    if capped {
        let _ = write!(out, ", stored {}", entries.len());
    }
    if !top.is_empty() {
        out.push_str(" | ext:");
        for (x, count) in top {
            let _ = write!(out, " .{x} {count}");
        }
    }
    out.push('\n');
}

/// Layout of one long listing. Compact (default): no synthetic mode string, size padded to the
/// widest file size (directories print none), zone plus any shared date and minute stated once in a
/// header line. `full` keeps the classic `-rw-r--r-- <size:10> <date time UTC> name` rows.
pub(super) struct LongStyle {
    full: bool,
    width: usize,
    /// Date shared by every entry; rows then carry only `HH:MM`.
    date: Option<String>,
    /// `HH:MM` shared by every entry (implies a shared date); rows then carry no time at all.
    minute: Option<String>,
}

impl LongStyle {
    pub(super) fn new<I: IntoIterator<Item = (u64, Option<SystemTime>, bool)>>(full: bool, items: I) -> LongStyle {
        // Compared as numbers: a listing of 1,000 files must not format 2,000 dates to print one.
        let minutes = |t: SystemTime| t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 60);
        let mut largest = 0;
        let mut first: Option<SystemTime> = None;
        let (mut same_date, mut same_minute) = (true, true);
        for (len, modified, is_dir) in items {
            if !is_dir {
                largest = largest.max(len);
            }
            let t = modified.unwrap_or(UNIX_EPOCH);
            let (a, b) = (minutes(*first.get_or_insert(t)), minutes(t));
            same_date &= a / 1440 == b / 1440;
            same_minute &= a == b;
        }
        let width = largest.to_string().len();
        LongStyle { full, width, date: first.filter(|_| same_date).map(ymd_string), minute: first.filter(|_| same_minute).map(hm_string) }
    }

    /// One line stating what the rows omit; empty in full mode.
    pub(super) fn header(&self) -> String {
        match (&self.date, &self.minute, self.full) {
            (_, _, true) => String::new(),
            (Some(d), Some(m), false) => format!("(UTC {d} {m})\n"),
            (Some(d), None, false) => format!("(UTC {d})\n"),
            (None, _, false) => "(times UTC)\n".to_string(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_entry(
    out: &mut String,
    name: &str,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    readonly: bool,
    long: bool,
    style: &LongStyle,
) {
    if !long {
        out.push_str(name);
        out.push('\n');
        return;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let exec = !is_dir && matches!(ext.as_str(), "exe" | "cmd" | "bat" | "ps1" | "com");
    let t = modified.unwrap_or(UNIX_EPOCH);
    if style.full {
        // On Windows a folder's read-only attribute is only a marker; it does not stop writes into it.
        let w = if readonly && !is_dir { '-' } else { 'w' };
        let mode = if is_dir {
            format!("dr{w}xr-xr-x")
        } else if exec {
            format!("-r{w}xr-xr-x")
        } else {
            format!("-r{w}-r--r--")
        };
        let _ = write!(out, "{mode} {len:>10} ");
        write_time(out, t);
        out.push(' ');
        out.push_str(name);
        out.push('\n');
        return;
    }
    // A directory's size is always 0 on Windows: it carries nothing, so the column shows `-`. Never empty:
    // with the time hoisted into the header, `2024 notes/` would read as a 2024-byte entry `notes/`.
    if is_dir {
        let _ = write!(out, "{:>w$} ", "-", w = style.width);
    } else {
        let _ = write!(out, "{len:>w$} ", w = style.width);
    }
    if style.minute.is_none() {
        if style.date.is_none() {
            out.push_str(&ymd_string(t));
            out.push(' ');
        }
        out.push_str(&hm_string(t));
        out.push(' ');
    }
    out.push_str(name);
    // ls -F style markers: `/` directory, `*` executable; ` [ro]` only for a set read-only bit.
    if is_dir {
        out.push('/');
    } else if exec {
        out.push('*');
    }
    if readonly && !is_dir {
        out.push_str(" [ro]");
    }
    out.push('\n');
}

fn write_time(out: &mut String, t: SystemTime) {
    out.push_str(&format_time(t));
}

fn ymd_hm(t: SystemTime) -> (i64, u32, u32, u64, u64) {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u64;
    let (y, m, d) = civil_from_days(days);
    (y, m, d, rem / 3600, (rem % 3600) / 60)
}

fn ymd_string(t: SystemTime) -> String {
    let (y, m, d, _, _) = ymd_hm(t);
    format!("{y:04}-{m:02}-{d:02}")
}

fn hm_string(t: SystemTime) -> String {
    let (_, _, _, h, mi) = ymd_hm(t);
    format!("{h:02}:{mi:02}")
}

pub(crate) fn format_time(t: SystemTime) -> String {
    format!("{} {} UTC", ymd_string(t), hm_string(t))
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    ((y + if m <= 2 { 1 } else { 0 }), m as u32, d as u32)
}
