//! Changing files: `mkdir`, `rm`, `cp`, `mv` and `touch`.

use super::powershell::clear_readonly;
use super::{done, fail, path_of, stopped, wildcard};
use crate::exec::Outcome;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// `remove_dir_all`, one top-level entry at a time so a cancel or timeout stops it between entries.
/// Each entry still goes through std's own removal, which never follows a link. std may delete a
/// read-only file whatever `force` says: a caller that must keep one asks `has_readonly` first.
pub(super) fn remove_tree(path: &Path, force: bool) -> std::io::Result<()> {
    for entry in fs::read_dir(path)? {
        if crate::exec::should_stop() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped (cancelled or timed out)"));
        }
        let p = entry?.path();
        let md = fs::symlink_metadata(&p)?;
        if md.is_dir() && !md.file_type().is_symlink() {
            if force {
                remove_tree(&p, true)?;
            } else {
                fs::remove_dir_all(&p)?;
            }
        } else if md.file_type().is_symlink() && fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir(&p)?; // a directory link: the link only
        } else {
            if force {
                clear_readonly(&p);
            }
            fs::remove_dir_all(&p).or_else(|_| fs::remove_file(&p))?;
        }
    }
    if force {
        clear_readonly(path);
    }
    fs::remove_dir(path)
}

// ---------------------------------------------------------------- mutation

pub(super) fn cmd_mkdir(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let mut parents = false;
    let mut paths: Vec<&str> = Vec::new();
    for a in args {
        if a == "-p" || a == "--parents" {
            parents = true;
        } else if (a.starts_with('-') && a.len() > 1) || wildcard(a) {
            return None;
        } else {
            paths.push(a);
        }
    }
    if paths.is_empty() {
        return None;
    }
    // cmd's mkdir makes the missing parents of a `\` path and GNU's refuses: the real one decides.
    if !parents && paths.iter().any(|p| p.contains('\\') && !path_of(cwd, p).parent().is_some_and(Path::is_dir)) {
        return None;
    }
    let mut err = String::new();
    for p in paths {
        let path = path_of(cwd, p);
        let res = if parents { fs::create_dir_all(&path) } else { fs::create_dir(&path) };
        if let Err(e) = res {
            err.push_str(&format!("mkdir: {}: {e}\n", path.display()));
        }
    }
    Some(done(String::new(), err))
}

fn norm_path(path: &Path) -> String {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_default()
                .join(path)
        }
    });
    let mut s = canon.to_string_lossy().to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    s.trim_end_matches(['\\', '/']).to_string()
}

/// Paths `rm` never removes: a drive root, the user profile, and the directory the command
/// runs in (the call's `cwd` as well as the process's own).
pub(super) fn dangerous(path: &Path, call_cwd: Option<&Path>) -> bool {
    let s = norm_path(path);
    if s.is_empty() || (s.len() == 2 && s.ends_with(':')) {
        return true;
    }
    if call_cwd.is_some_and(|c| s == norm_path(c)) {
        return true;
    }
    if let Some(home) = crate::resolve::home_dir() {
        if s == norm_path(&home) {
            return true;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if s == norm_path(&cwd) {
            return true;
        }
    }
    false
}

/// `rm`, and with `keep_readonly` cmd's `del`, which refuses a read-only file.
pub(super) fn cmd_rm(args: &[String], cwd: Option<&Path>, keep_readonly: bool) -> Option<Outcome> {
    let mut force = false;
    let mut recursive = false;
    let mut paths: Vec<&str> = Vec::new();
    // After `--` every word is a name, so `rm -- -r x` never turns recursive.
    let mut options = true;
    for a in args {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            if a.starts_with("--") {
                return None;
            }
            for ch in a[1..].chars() {
                match ch {
                    'f' => force = true,
                    'r' | 'R' => recursive = true,
                    _ => return None,
                }
            }
        } else if wildcard(a) {
            return None;
        } else {
            paths.push(a);
        }
    }
    if paths.is_empty() {
        return None;
    }
    // Judged before anything is removed. A folder is walked only with `-r`: without it the refusal stands.
    if keep_readonly && paths.iter().map(|p| path_of(cwd, p)).any(|p| (recursive || !p.is_dir()) && has_readonly(&p)) {
        return None;
    }

    let mut err = String::new();
    for p in paths {
        let path = path_of(cwd, p);
        // Like GNU rm: `.` and `..` are never removed, however they are spelled.
        let dot = matches!(p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some("." | ".."));
        if dot || dangerous(&path, cwd) {
            err.push_str(&format!("rm: refusing to remove {}\n", path.display()));
            continue;
        }
        if fs::symlink_metadata(&path).is_err() {
            if !force {
                err.push_str(&format!("rm: {}: no such file or directory\n", path.display()));
            }
            continue;
        }
        let res = if path.is_dir() {
            if recursive {
                let link = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
                // A link to a directory: std removes the link only. A real tree: entry by entry,
                // so a cancel or timeout can stop it.
                if link { fs::remove_dir_all(&path) } else { remove_tree(&path, false) }
            } else {
                Err(std::io::Error::other(
                    "is a directory (use -r)",
                ))
            }
        } else {
            fs::remove_file(&path)
        };
        if let Err(e) = res {
            if e.kind() == std::io::ErrorKind::Interrupted {
                return Some(stopped());
            }
            err.push_str(&format!("rm: {}: {e}\n", path.display()));
        }
    }
    Some(done(String::new(), err))
}

pub(super) fn copy_rec(src: &Path, dst: &Path, depth: usize, force: bool, stamp: bool) -> std::io::Result<()> {
    if crate::exec::should_stop() {
        return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped (cancelled or timed out)"));
    }
    if depth > 64 {
        return Err(std::io::Error::other(
            "directory nesting is too deep (possible junction cycle)",
        ));
    }
    let md = fs::symlink_metadata(src)?;
    if md.file_type().is_symlink() {
        if fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false) {
            return Err(std::io::Error::other(
                "refusing to follow a directory symlink",
            ));
        }
        if force {
            clear_readonly(dst);
        }
        fs::copy(src, dst)?;
        return Ok(());
    }
    if md.is_dir() {
        // A missing parent is the caller's error (`cp -r d nodir/x`); only the tree itself is made.
        match fs::create_dir(dst) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_rec(&e.path(), &dst.join(e.file_name()), depth + 1, force, stamp)?;
        }
        Ok(())
    } else {
        if force {
            clear_readonly(dst);
        }
        fs::copy(src, dst)?;
        // CopyFileExW keeps the source's write time, as Copy-Item, `copy` and a move do. GNU `cp` stamps
        // now, and make and cargo rely on that.
        if stamp {
            if let Ok(f) = fs::OpenOptions::new().write(true).open(dst) {
                let _ = f.set_modified(SystemTime::now());
            }
        }
        Ok(())
    }
}

/// A symlink or junction anywhere under `p`, `p` included: GNU `cp -r` copies it as a link and this
/// builtin would copy its target, so such a tree is left to the real tool.
pub(super) fn has_link(p: &Path, depth: usize) -> bool {
    let Ok(md) = fs::symlink_metadata(p) else { return false };
    if md.file_type().is_symlink() {
        return true;
    }
    md.is_dir() && (depth > 64 || fs::read_dir(p).into_iter().flatten().flatten().any(|e| has_link(&e.path(), depth + 1)))
}

/// A read-only file at `p` or under it, without following links.
pub(super) fn has_readonly(p: &Path) -> bool {
    // A listing carries each entry's attributes, where asking by path would open every file.
    fn under(p: &Path, md: std::io::Result<fs::Metadata>) -> bool {
        match md {
            Ok(m) if m.is_dir() => fs::read_dir(p).into_iter().flatten().flatten().any(|e| under(&e.path(), e.metadata())),
            Ok(m) => m.permissions().readonly(),
            Err(_) => false,
        }
    }
    under(p, fs::symlink_metadata(p))
}

/// `out/`, `out\` and `out\.` ask for a folder. Windows drops that ending and acts on a file `out`.
pub(super) fn asks_for_folder(raw: &str) -> bool {
    matches!(raw.rsplit(['/', '\\']).next(), Some("" | "."))
}

/// True when `target` is `src` itself or lies inside it, judged on real paths (the nearest existing
/// ancestor of a not-yet-created target). `allow_same` lets an exact match through (mv case-rename).
pub(super) fn into_self(src: &Path, target: &Path, allow_same: bool) -> bool {
    let Ok(s) = fs::canonicalize(src) else { return false };
    let mut d = target.to_path_buf();
    let mut exact = true;
    loop {
        let probe = if d.as_os_str().is_empty() { Path::new(".") } else { d.as_path() };
        if let Ok(c) = fs::canonicalize(probe) {
            return c.starts_with(&s) && !(exact && allow_same && c == s);
        }
        if !d.pop() {
            return false;
        }
        exact = false;
    }
}

/// `cp`, and with `stamp` off cmd's `copy`, which keeps each file's time.
pub(super) fn cmd_cp(args: &[String], cwd: Option<&Path>, stamp: bool) -> Option<Outcome> {
    let mut recursive = false;
    let mut paths: Vec<&str> = Vec::new();
    for a in args {
        if a == "-r" || a == "-R" || a == "--recursive" {
            recursive = true;
        } else if (a.starts_with('-') && a.len() > 1) || wildcard(a) {
            return None;
        } else {
            paths.push(a);
        }
    }
    if paths.len() < 2 {
        return None;
    }
    let last = paths[paths.len() - 1];
    let dst = path_of(cwd, last);
    let srcs = &paths[..paths.len() - 1];

    if srcs.len() > 1 && !dst.is_dir() {
        return Some(fail("cp: target must be a directory for multiple sources".into()));
    }
    if recursive && srcs.iter().any(|s| has_link(&path_of(cwd, s), 0)) {
        return None;
    }

    let mut err = String::new();
    for s in srcs {
        let src = path_of(cwd, s);
        if src.is_dir() && !recursive {
            err.push_str(&format!(
                "cp: {}: is a directory (use -r)\n",
                src.display()
            ));
            continue;
        }
        if asks_for_folder(last) && !dst.is_dir() && src.is_file() {
            err.push_str(&format!("cp: {} -> {}: not a directory\n", src.display(), dst.display()));
            continue;
        }
        // `cp -r src/. dst` copies what is inside `src`; `file_name()` would drop the `.` and nest it.
        let contents = *s == "." || s.ends_with("/.") || s.ends_with("\\.");
        let target = if dst.is_dir() && !contents {
            dst.join(src.file_name().unwrap_or_default())
        } else {
            dst.clone()
        };
        if src.is_dir() && target.is_file() {
            err.push_str(&format!("cp: cannot overwrite non-directory '{}' with directory '{}'\n", target.display(), src.display()));
            continue;
        }
        if into_self(&src, &target, false) {
            err.push_str(&format!(
                "cp: {} -> {}: destination is the source or inside it\n",
                src.display(),
                target.display()
            ));
            continue;
        }
        if let Err(e) = copy_rec(&src, &target, 0, false, stamp) {
            err.push_str(&format!("cp: {} -> {}: {e}\n", src.display(), target.display()));
        }
    }
    Some(done(String::new(), err))
}

/// The copy half of a move across volumes (the caller deletes the source afterwards), with GNU mv's
/// rules: a non-empty target directory is refused, an empty one is replaced, a directory never
/// replaces a file nor a file a directory. The copy goes to a sibling first and is renamed into place
/// only once complete, so a failure (a locked file, a full disk) never leaves a half tree behind.
pub(super) fn move_across(src: &Path, target: &Path) -> std::io::Result<()> {
    let refuse = |why: &str| Err(std::io::Error::other(why.to_string()));
    let src_dir = fs::symlink_metadata(src)?.is_dir();
    if has_link(src, 0) {
        return refuse("a link would be copied as its target; use the real mv");
    }
    if let Ok(md) = fs::symlink_metadata(target) {
        match (src_dir, md.is_dir()) {
            (true, true) if fs::read_dir(target)?.next().is_some() => return refuse("target directory is not empty"),
            (true, true) => fs::remove_dir(target)?,
            (true, false) => return refuse("cannot overwrite a non-directory with a directory"),
            (false, true) => return refuse("cannot overwrite a directory with a non-directory"),
            (false, false) => {}
        }
    }
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = target.with_file_name(format!(".{name}.qx-mv-{}", std::process::id()));
    let cleanup = |t: &Path| {
        let _ = if src_dir { fs::remove_dir_all(t) } else { fs::remove_file(t) };
    };
    if let Err(e) = copy_rec(src, &temp, 0, false, false) {
        cleanup(&temp);
        return Err(e);
    }
    fs::rename(&temp, target).inspect_err(|_| cleanup(&temp))
}

/// Volume and file number, which every name of one file shares. Of a link itself, not of what it points to.
fn file_id(p: &Path) -> Option<(u32, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle, io::RawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(file: RawHandle, info: *mut [u32; 13]) -> i32;
    }
    // FILE_FLAG_BACKUP_SEMANTICS opens a folder, FILE_FLAG_OPEN_REPARSE_POINT the link.
    let file = fs::OpenOptions::new().access_mode(0).custom_flags(0x0200_0000 | 0x0020_0000).open(p).ok()?;
    let mut info = [0u32; 13];
    // SAFETY: the handle is open for the whole call, and `info` has the size the call writes.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    (ok != 0).then(|| id_of(&info)).flatten()
}

/// Out of BY_HANDLE_FILE_INFORMATION: 13 words, the volume in [7] and the file number in [11] and [12]. Number 0 is
/// a file system that has none (some network drives), so two such files are never taken for one.
pub(super) fn id_of(info: &[u32; 13]) -> Option<(u32, u64)> {
    let number = u64::from(info[11]) << 32 | u64::from(info[12]);
    (number != 0).then_some((info[7], number))
}

/// `p` with its links followed. On the command line there is no `cwd`, and the parent of a bare name is empty.
fn real(p: &Path) -> Option<PathBuf> {
    fs::canonicalize(if p.as_os_str().is_empty() { Path::new(".") } else { p }).ok()
}

/// `target` is `src` itself with its name in another case, one entry of one folder: a rename.
fn new_case(src: &Path, target: &Path) -> bool {
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    src.file_name() != target.file_name()
        && file_id(src).is_some_and(|id| file_id(target) == Some(id))
        && name(src) == name(target)
        && src.parent().and_then(real) == target.parent().and_then(real)
}

/// What GNU's `mv` calls the same file: one file under both names, or a link moved onto what it points to, which
/// would be left pointing to itself. A new case for the same name is a rename.
fn same_file(src: &Path, target: &Path) -> bool {
    if file_id(src).is_some_and(|id| file_id(target) == Some(id)) {
        return !new_case(src, target);
    }
    if !src.is_symlink() || target.is_symlink() {
        return false;
    }
    // Windows cannot follow a target written with `/`; Git's tools can, and GNU's `mv` refuses that one too.
    let leads_to = real(src).or_else(|| {
        let to = fs::read_link(src).ok()?.to_str()?.replace('/', "\\");
        real(&src.parent().unwrap_or(Path::new("")).join(to))
    });
    leads_to.is_some_and(|s| real(target) == Some(s))
}

pub(super) fn cmd_mv(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let mut paths: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            return None;
        }
        if wildcard(a) {
            return None;
        }
        paths.push(a);
    }
    if paths.len() < 2 {
        return None;
    }
    let last = paths[paths.len() - 1];
    let dst = path_of(cwd, last);
    let srcs = &paths[..paths.len() - 1];
    if srcs.len() > 1 && !dst.is_dir() {
        return Some(fail("mv: target must be a directory for multiple sources".into()));
    }

    let mut err = String::new();
    let mut made: Vec<String> = Vec::new();
    for s in srcs {
        let src = path_of(cwd, s);
        // `dlnk/` and `f/.` ask for a folder, which a link or a file is not. A rename would drop the ending and move it.
        if asks_for_folder(s) && src.components().collect::<PathBuf>().symlink_metadata().is_ok_and(|m| !m.is_dir()) {
            err.push_str(&format!("mv: {}: not a directory\n", src.display()));
            continue;
        }
        // A link to a folder moves as the link, as a file does. `None`: nothing is there.
        let real_dir = src.symlink_metadata().ok().map(|m| m.is_dir());
        // `mv dl DL` is a rename though `DL` is a folder, for that folder is `dl` itself. Several sources never are one:
        // when one of them was the link `dl` itself and is gone, the next must not become a file of that name.
        let into = srcs.len() > 1 || dst.is_dir() && (asks_for_folder(last) || !new_case(&src, &dst));
        let target = if into {
            dst.join(src.file_name().unwrap_or_default())
        } else {
            // The name a rename acts on: `is_file` is false for `b\`, yet a folder moved there replaces `b`.
            dst.components().collect()
        };
        // A rename drops the slash: a file or a link would become the file `out`, or replace the file `b`.
        if asks_for_folder(last) && !dst.is_dir() && real_dir == Some(false) {
            err.push_str(&format!("mv: {} -> {}: not a directory\n", src.display(), dst.display()));
            continue;
        }
        if real_dir == Some(true) && target.is_file() {
            err.push_str(&format!("mv: cannot overwrite non-directory '{}' with directory '{}'\n", target.display(), src.display()));
            continue;
        }
        if same_file(&src, &target) {
            // GNU's mv says nothing when the source is written with a folder and both paths read the same, case and
            // `.` aside (`./a a`). By way of a junction they do not, and it is an error again.
            let read = |p: &Path| p.strip_prefix(".").unwrap_or(p).components().collect::<PathBuf>().to_string_lossy().to_lowercase();
            if s.contains(['/', '\\']) && read(&src) == read(&target) {
                continue;
            }
            let name = target.file_name().unwrap_or_default().to_string_lossy();
            let shown = if dst.is_dir() { format!("{}/{name}", last.trim_end_matches(['/', '\\'])) } else { last.to_string() };
            err.push_str(&format!("mv: '{s}' and '{shown}' are the same file\n"));
            continue;
        }
        // `mv x/a y/a d`: the second would replace the first, which has just left its place. A folder may take the place
        // of an empty one, and in a folder that tells `a` from `A` nothing is there yet.
        let key = target.to_string_lossy().to_lowercase();
        let there = || target.symlink_metadata().is_ok_and(|m| real_dir != Some(true) || !m.is_dir());
        if real_dir.is_some() && made.contains(&key) && there() {
            err.push_str(&format!("mv: will not overwrite just-created '{}' with '{s}'\n", target.display()));
            continue;
        }
        // A link moves as itself, so the folder it points to takes it like any other.
        if real_dir == Some(true) && into_self(&src, &target, true) {
            err.push_str(&format!(
                "mv: {} -> {}: cannot move a directory into itself\n",
                src.display(),
                target.display()
            ));
            continue;
        }
        if let Err(e) = fs::rename(&src, &target) {
            // Copy+delete only across volumes (17 = ERROR_NOT_SAME_DEVICE, 18 = EXDEV); any other
            // failure (locked dir, non-empty target) must not merge or duplicate the tree.
            if !matches!(e.raw_os_error(), Some(17 | 18)) {
                err.push_str(&format!("mv: {} -> {}: {e}\n", src.display(), target.display()));
                continue;
            }
            if let Err(e2) = move_across(&src, &target) {
                err.push_str(&format!(
                    "mv: {} -> {}: {e}; {e2}\n",
                    src.display(),
                    target.display()
                ));
                continue;
            }
            let gone = if src.is_dir() {
                fs::remove_dir_all(&src)
            } else {
                fs::remove_file(&src)
            };
            if let Err(e) = gone {
                err.push_str(&format!("mv: {}: copied, but removing the source failed: {e}\n", src.display()));
            }
        }
        made.push(key);
    }
    Some(done(String::new(), err))
}

pub(super) fn cmd_touch(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-') || wildcard(a)) {
        return None;
    }
    let readonly = |a: &String| fs::metadata(path_of(cwd, a)).is_ok_and(|m| m.permissions().readonly());
    // A folder cannot be opened for append; the real touch updates its time.
    if args.iter().any(readonly) || args.iter().any(|a| path_of(cwd, a).is_dir()) {
        return None;
    }
    let mut err = String::new();
    for a in args {
        let path = path_of(cwd, a);
        let res = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|f| f.set_modified(SystemTime::now()));
        if let Err(e) = res {
            err.push_str(&format!("touch: {}: {e}\n", path.display()));
        }
    }
    Some(done(String::new(), err))
}
