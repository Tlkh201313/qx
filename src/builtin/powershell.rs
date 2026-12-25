//! The PowerShell cmdlets that run in-process: `Test-Path`, `Remove-Item`, `Copy-Item`, `Move-Item`, `Rename-Item`, `New-Item` and `Set-Content`.

use super::files::{asks_for_folder, copy_rec, dangerous, has_link, has_readonly, into_self, move_across, remove_tree};
use super::{fail, ok, path_of, stopped, wildcard};
use crate::exec::Outcome;
use std::fs;
use std::path::Path;

/// `Start-Sleep` and `Get-Content` spelled as the built-in that does the same. Any parameter that is
/// not understood returns None, and the real cmdlet runs.
pub(super) fn ps_cmdlet(name: &str, args: &[String]) -> Option<(&'static str, Vec<String>)> {
    let mut it = args.iter();
    match name {
        "start-sleep" => {
            let mut secs: Option<f64> = None;
            while let Some(a) = it.next() {
                let low = a.to_ascii_lowercase();
                let ms = matches!(low.as_str(), "-m" | "-ms" | "-milliseconds");
                if ms || matches!(low.as_str(), "-s" | "-seconds") {
                    let v: f64 = it.next()?.parse().ok()?;
                    secs = Some(if ms { v / 1000.0 } else { v });
                } else if secs.is_none() && !a.starts_with('-') {
                    secs = Some(a.parse().ok()?);
                } else {
                    return None;
                }
            }
            Some(("sleep", vec![secs?.to_string()]))
        }
        "get-content" | "gc" => {
            let (mut path, mut head, mut tail) = (None, None, None);
            let mut args_it = args.iter();
            while let Some(a) = args_it.next() {
                let low = a.to_ascii_lowercase();
                match low.as_str() {
                    "-path" | "-literalpath" | "-lp" => path = Some(args_it.next()?.clone()),
                    "-totalcount" | "-head" | "-first" => head = Some(args_it.next()?.clone()),
                    "-tail" | "-last" => tail = Some(args_it.next()?.clone()),
                    "-raw" => {}
                    _ if a.starts_with('-') || path.is_some() => return None,
                    _ => path = Some(a.clone()),
                }
            }
            let path = path?;
            match (head, tail) {
                (Some(n), None) => Some(("head", vec!["-n".into(), n, path])),
                (None, Some(n)) => Some(("tail", vec!["-n".into(), n, path])),
                (None, None) => Some(("cat", vec![path])),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(super) fn cmd_test_path(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let (mut path, mut kind) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_ascii_lowercase().as_str() {
            "-path" | "-literalpath" | "-lp" => path = Some(it.next()?.clone()),
            "-pathtype" => kind = Some(it.next()?.to_ascii_lowercase()),
            _ if a.starts_with('-') || path.is_some() => return None,
            _ => path = Some(a.clone()),
        }
    }
    let path = path?;
    // PowerShell refuses an empty path; joined to the folder it would name the folder.
    if path.is_empty() || wildcard(&path) || path.contains('[') {
        return None;
    }
    let p = path_of(cwd, &path);
    let yes = match kind.as_deref() {
        None | Some("any") => p.exists(),
        Some("leaf") => p.is_file(),
        Some("container") => p.is_dir(),
        _ => return None,
    };
    Some(ok(format!("{}\n", if yes { "True" } else { "False" })))
}

pub(super) fn clear_readonly(p: &Path) {
    if let Ok(md) = fs::symlink_metadata(p) {
        let mut perms = md.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(p, perms);
        }
    }
}

/// `Remove-Item` / `ri` for common file and tree removals. Declines `-WhatIf`, `-Confirm`,
/// wildcards, comma lists, and non-empty directories without `-Recurse` to real PowerShell.
pub(super) fn cmd_remove_item(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let (mut path, mut recursive, mut force, mut ignore_missing) = (None, false, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.to_ascii_lowercase().as_str() {
            "-path" | "-literalpath" | "-lp" if path.is_none() => path = Some(it.next()?.clone()),
            "-recurse" => recursive = true,
            "-force" => force = true,
            "-erroraction" | "-ea" => match it.next()?.to_ascii_lowercase().as_str() {
                "silentlycontinue" | "ignore" => ignore_missing = true,
                _ => return None,
            },
            _ if a.starts_with('-') || path.is_some() => return None,
            _ => path = Some(a.clone()),
        }
    }
    let raw = path?;
    if wildcard(&raw) || raw.contains(['[', ',']) {
        return None;
    }
    let path = path_of(cwd, &raw);
    let dot = matches!(raw.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some("." | ".."));
    if dot || dangerous(&path, cwd) {
        return Some(fail(format!("Remove-Item: refusing to remove {}", path.display())));
    }
    let md = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Some(if ignore_missing {
                ok(String::new())
            } else {
                fail(format!("Remove-Item: Cannot find path '{}' because it does not exist.", path.display()))
            });
        }
        Err(e) => return Some(fail(format!("Remove-Item: {}: {e}", path.display()))),
    };
    // PowerShell refuses a read-only file without -Force, and std would delete it.
    if !force && has_readonly(&path) {
        return None;
    }
    let res = if md.file_type().is_symlink() {
        if fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir(&path)
        } else {
            fs::remove_file(&path)
        }
    } else if md.is_dir() {
        if recursive {
            remove_tree(&path, force)
        } else {
            if force {
                clear_readonly(&path);
            }
            match fs::remove_dir(&path) {
                Ok(()) => Ok(()),
                Err(_) => return None,
            }
        }
    } else {
        if force {
            clear_readonly(&path);
        }
        fs::remove_file(&path)
    };
    match res {
        Ok(()) => Some(ok(String::new())),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Some(stopped()),
        Err(e) if ignore_missing && e.kind() == std::io::ErrorKind::NotFound => Some(ok(String::new())),
        Err(e) => Some(fail(format!("Remove-Item: {}: {e}", path.display()))),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PsKind {
    Copy,
    Move,
    Rename,
}

struct PsSrcDst {
    src: String,
    dst: String,
    recursive: bool,
    force: bool,
    ignore_missing: bool,
}

/// Shared parser and path validator for PowerShell two-operand item cmdlets (`Copy-Item`,
/// `Move-Item`, `Rename-Item`).
fn parse_ps_src_dst(args: &[String], kind: PsKind) -> Option<PsSrcDst> {
    let (mut src, mut dst, mut recursive, mut force, mut ignore_missing) = (None, None, false, false, false);
    let mut it = args.iter();
    let is_dst_flag = |f: &str| {
        if kind == PsKind::Rename {
            f == "-newname"
        } else {
            matches!(f, "-destination" | "-dest")
        }
    };
    while let Some(a) = it.next() {
        if let Some((flag, val)) = a.split_once(':').filter(|(f, _)| f.starts_with('-')) {
            let low = flag.to_ascii_lowercase();
            match low.as_str() {
                "-path" | "-literalpath" | "-lp" if src.is_none() && !val.is_empty() => src = Some(val.to_string()),
                _ if is_dst_flag(&low) && dst.is_none() && !val.is_empty() => dst = Some(val.to_string()),
                "-erroraction" | "-ea" => match val.to_ascii_lowercase().as_str() {
                    "silentlycontinue" | "ignore" => ignore_missing = true,
                    _ => return None,
                },
                _ => return None,
            }
            continue;
        }
        let low = a.to_ascii_lowercase();
        match low.as_str() {
            "-path" | "-literalpath" | "-lp" if src.is_none() => src = Some(it.next()?.clone()),
            _ if is_dst_flag(&low) && dst.is_none() => dst = Some(it.next()?.clone()),
            "-recurse" if kind == PsKind::Copy => recursive = true,
            "-force" => force = true,
            "-erroraction" | "-ea" => match it.next()?.to_ascii_lowercase().as_str() {
                "silentlycontinue" | "ignore" => ignore_missing = true,
                _ => return None,
            },
            _ if a.starts_with('-') => return None,
            _ if src.is_none() => src = Some(a.clone()),
            _ if dst.is_none() => dst = Some(a.clone()),
            _ => return None,
        }
    }
    let (raw_src, raw_dst) = (src?, dst?);
    let bad_src = |raw: &str| {
        raw.is_empty()
            || raw.starts_with('/')
            || wildcard(raw)
            || raw.contains(['[', ','])
            || raw.find(':').is_some_and(|i| i >= 2)
    };
    let bad_dst = if kind == PsKind::Rename {
        raw_dst.is_empty() || wildcard(&raw_dst) || raw_dst.contains(['[', ','])
    } else {
        bad_src(&raw_dst)
    };
    let dot = matches!(raw_src.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some("." | ".."));
    if bad_src(&raw_src) || bad_dst || dot {
        return None;
    }
    Some(PsSrcDst {
        src: raw_src,
        dst: raw_dst,
        recursive,
        force,
        ignore_missing,
    })
}

fn ps_src_metadata(cmdlet: &str, src: &Path, silent: bool, missing: impl FnOnce() -> String) -> Result<fs::Metadata, Option<Outcome>> {
    match fs::symlink_metadata(src) {
        Ok(m) => Ok(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Some(if silent { ok(String::new()) } else { fail(missing()) })),
        Err(e) => Err((!silent).then(|| fail(format!("{cmdlet}: {}: {e}", src.display())))),
    }
}

/// `Copy-Item` / `cpi` for single files and recursive directory trees. Declines wildcards,
/// provider paths, non-recursive directory copies, and unsupported flags to real PowerShell.
pub(super) fn cmd_copy_item(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let p = parse_ps_src_dst(args, PsKind::Copy)?;
    let src = path_of(cwd, &p.src);
    let dst = path_of(cwd, &p.dst);
    let md = match ps_src_metadata("Copy-Item", &src, p.ignore_missing, || {
        format!("Copy-Item: Cannot find path '{}' because it does not exist.", src.display())
    }) {
        Ok(m) => m,
        Err(out) => return out,
    };
    if md.file_type().is_symlink() || (md.is_dir() && (!p.recursive || has_link(&src, 0))) {
        return None;
    }
    let target = if dst.is_dir() {
        dst.join(src.file_name()?)
    } else {
        dst
    };
    if md.is_dir() && target.is_file() {
        return Some(fail(format!(
            "Copy-Item: cannot overwrite non-directory '{}' with directory '{}'",
            target.display(),
            src.display()
        )));
    }
    if into_self(&src, &target, false) {
        return Some(fail(format!(
            "Copy-Item: {} -> {}: destination is the source or inside it",
            src.display(),
            target.display()
        )));
    }
    match copy_rec(&src, &target, 0, p.force, false) {
        Ok(()) => Some(ok(String::new())),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Some(stopped()),
        Err(_) if p.ignore_missing => None,
        Err(e) => Some(fail(format!("Copy-Item: {} -> {}: {e}", src.display(), target.display()))),
    }
}

/// `Move-Item` / `mi` with PowerShell overwrite rules (`-Force` needed to replace distinct
/// existing files; case-renames always allowed). Declines wildcards, providers, symlinks, and
/// unsupported flags to real PowerShell.
pub(super) fn cmd_move_item(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let p = parse_ps_src_dst(args, PsKind::Move)?;
    let src = path_of(cwd, &p.src);
    let dst = path_of(cwd, &p.dst);
    // A rename would replace a file `b` named as `b\`, which PowerShell refuses even with -Force.
    if asks_for_folder(&p.dst) && !dst.is_dir() {
        return None;
    }
    let md = match ps_src_metadata("Move-Item", &src, p.ignore_missing, || {
        format!("Move-Item: Cannot find path '{}' because it does not exist.", src.display())
    }) {
        Ok(m) => m,
        Err(out) => return out,
    };
    if md.file_type().is_symlink() {
        return None;
    }
    let target = if dst.is_dir() {
        dst.join(src.file_name()?)
    } else {
        dst
    };
    if into_self(&src, &target, true) {
        return Some(fail(format!(
            "Move-Item: {} -> {}: cannot move a directory into itself",
            src.display(),
            target.display()
        )));
    }
    if let Ok(tmd) = fs::symlink_metadata(&target) {
        let same = fs::canonicalize(&src)
            .ok()
            .is_some_and(|s| fs::canonicalize(&target).ok().as_ref() == Some(&s));
        if !same {
            if !p.force {
                return (!p.ignore_missing)
                    .then(|| fail(format!("Move-Item: Cannot create a file when that file already exists: {}", target.display())));
            }
            if md.is_dir() || tmd.is_dir() || tmd.file_type().is_symlink() {
                return None;
            }
            clear_readonly(&target);
        }
    }
    match fs::rename(&src, &target) {
        Ok(()) => Some(ok(String::new())),
        Err(e) if matches!(e.raw_os_error(), Some(17 | 18)) => {
            if let Err(e2) = move_across(&src, &target) {
                return (!p.ignore_missing).then(|| fail(format!("Move-Item: {} -> {}: {e}; {e2}", src.display(), target.display())));
            }
            let gone = if md.is_dir() {
                remove_tree(&src, p.force)
            } else {
                if p.force {
                    clear_readonly(&src);
                }
                fs::remove_file(&src)
            };
            match gone {
                Ok(()) => Some(ok(String::new())),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Some(stopped()),
                Err(_) if p.ignore_missing => None,
                Err(e) => Some(fail(format!("Move-Item: {}: copied, but removing the source failed: {e}", src.display()))),
            }
        }
        Err(e) => (!p.ignore_missing).then(|| fail(format!("Move-Item: {} -> {}: {e}", src.display(), target.display()))),
    }
}

/// `Rename-Item` / `rni` renames in place (`src.with_file_name(new_name)`), rejects separators in
/// `-NewName`, and refuses to overwrite distinct existing items even with `-Force`.
pub(super) fn cmd_rename_item(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let p = parse_ps_src_dst(args, PsKind::Rename)?;
    if p.dst.contains(['/', '\\', ':']) || matches!(p.dst.as_str(), "." | "..") {
        return (!p.ignore_missing).then(|| {
            fail(format!("Rename-Item: Cannot rename the specified target '{}', because it represents a path or device name.", p.dst))
        });
    }
    let src = path_of(cwd, &p.src);
    src.file_name()?;
    let md = match ps_src_metadata("Rename-Item", &src, p.ignore_missing, || {
        format!("Rename-Item: Cannot rename because item at '{}' does not exist.", src.display())
    }) {
        Ok(m) => m,
        Err(out) => return out,
    };
    if md.file_type().is_symlink() {
        return None;
    }
    let target = src.with_file_name(&p.dst);
    if fs::symlink_metadata(&target).is_ok() {
        let same = fs::canonicalize(&src)
            .ok()
            .is_some_and(|s| fs::canonicalize(&target).ok().as_ref() == Some(&s));
        if !same {
            return (!p.ignore_missing)
                .then(|| fail(format!("Rename-Item: Cannot create a file when that file already exists: {}", target.display())));
        }
    }
    match fs::rename(&src, &target) {
        Ok(()) => Some(ok(String::new())),
        Err(e) => (!p.ignore_missing).then(|| fail(format!("Rename-Item: {} -> {}: {e}", src.display(), target.display()))),
    }
}

/// `New-Item` / `ni` for directories and files (`-ItemType Directory|File`, `-Path`, `-Name`,
/// `-Value`, `-Force`). Declines link item types, non-ASCII values, wildcards, provider paths,
/// type conflicts, and unsupported flags to real PowerShell.
pub(super) fn cmd_new_item(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
    let (mut path, mut name, mut is_dir, mut force, mut value) = (None, None, None, false, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, val) = if a.starts_with('-') {
            match a.split_once(':') {
                Some((f, v)) if !v.is_empty() => (f.to_ascii_lowercase(), Some(v.to_string())),
                Some(_) => return None,
                None => (a.to_ascii_lowercase(), None),
            }
        } else {
            (String::new(), None)
        };
        match flag.as_str() {
            "-path" if path.is_none() => path = Some(val.or_else(|| it.next().cloned())?),
            "-name" if name.is_none() => name = Some(val.or_else(|| it.next().cloned())?),
            "-itemtype" | "-type" if is_dir.is_none() => {
                let kind = val.or_else(|| it.next().cloned())?.to_ascii_lowercase();
                is_dir = Some(match kind.as_str() {
                    "directory" | "dir" => true,
                    "file" => false,
                    _ => return None,
                });
            }
            "-value" if value.is_none() => value = Some(val.or_else(|| it.next().cloned())?),
            "-force" if val.is_none() => force = true,
            "" if path.is_none() => path = Some(a.clone()),
            _ => return None,
        }
    }
    let is_dir = is_dir.unwrap_or(false);
    if is_dir && value.is_some() || value.as_deref().is_some_and(|v| !v.is_ascii()) {
        return None;
    }
    let bad = |s: &str| {
        s.is_empty()
            || s.starts_with('/')
            || wildcard(s)
            || s.contains(['[', ','])
            || s.find(':').is_some_and(|i| i >= 2)
    };
    if path.as_deref().is_some_and(bad) || name.as_deref().is_some_and(bad) {
        return None;
    }
    let target = match (&path, &name) {
        (Some(p), Some(n)) => {
            if Path::new(n).is_absolute() || n.starts_with(['/', '\\']) || n.as_bytes().get(1) == Some(&b':') {
                return None;
            }
            path_of(cwd, p).join(n)
        }
        (Some(p), None) => path_of(cwd, p),
        (None, Some(n)) => path_of(cwd, n),
        (None, None) => return None,
    };
    let raw_leaf = name.as_deref().or(path.as_deref())?;
    let dot = matches!(raw_leaf.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some("." | ".."));
    if dot || target.file_name().is_none() {
        return None;
    }
    let write_file = |truncate: bool| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true);
        if truncate {
            opts.create(true).truncate(true);
        } else {
            opts.create_new(true);
        }
        let mut f = opts.open(&target)?;
        if let Some(v) = &value {
            std::io::Write::write_all(&mut f, v.as_bytes())?;
        }
        Ok(())
    };
    match fs::symlink_metadata(&target) {
        Ok(md) => {
            if md.file_type().is_symlink() || md.is_dir() != is_dir {
                return None;
            }
            if !force {
                return Some(if is_dir {
                    fail(format!("New-Item: An item with the specified name {} already exists.", target.display()))
                } else {
                    fail(format!("New-Item: The file '{}' already exists.", target.display()))
                });
            }
            if !is_dir {
                // Intentionally keep read-only attributes intact: PowerShell 5.1 denies `-Force` on read-only files.
                if let Err(e) = write_file(true) {
                    return Some(fail(format!("New-Item: {}: {e}", target.display())));
                }
            }
            Some(ok(format!("{}\n", target.display())))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let res = if is_dir {
                fs::create_dir_all(&target)
            } else {
                if let Some(parent) = target.parent().filter(|p| force && !p.as_os_str().is_empty()) {
                    if let Err(e) = fs::create_dir_all(parent) {
                        return Some(fail(format!("New-Item: {}: {e}", target.display())));
                    }
                }
                write_file(false)
            };
            match res {
                Ok(()) => Some(ok(format!("{}\n", target.display()))),
                Err(e) => Some(fail(format!("New-Item: {}: {e}", target.display()))),
            }
        }
        Err(e) => Some(fail(format!("New-Item: {}: {e}", target.display()))),
    }
}

/// `Set-Content` and `Add-Content` / `ac` for ASCII writes and appends (`-Path`, `-LiteralPath`,
/// `-lp`, `-Value`, `-NoNewline`, `-Force`; positional `path value`). Preserves read-only attributes
/// under `-Force` and declines `sc` (`sc.exe`), non-ASCII values, symlinks, and unsupported flags.
pub(super) fn cmd_write_content(args: &[String], cwd: Option<&Path>, append: bool) -> Option<Outcome> {
    let (mut path, mut value, mut no_newline, mut force) = (None, None, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, val) = if a.starts_with('-') {
            match a.split_once(':') {
                Some((f, v)) if !v.is_empty() => (f.to_ascii_lowercase(), Some(v.to_string())),
                Some(_) => return None,
                None => (a.to_ascii_lowercase(), None),
            }
        } else {
            (String::new(), None)
        };
        match flag.as_str() {
            "-path" | "-literalpath" | "-lp" if path.is_none() => {
                path = Some(val.or_else(|| it.next().cloned())?);
            }
            "-value" if value.is_none() => value = Some(val.or_else(|| it.next().cloned())?),
            "-nonewline" if val.is_none() => no_newline = true,
            "-force" if val.is_none() => force = true,
            "" if path.is_none() => path = Some(a.clone()),
            "" if value.is_none() => value = Some(a.clone()),
            _ => return None,
        }
    }
    let (raw_path, value) = (path?, value?);
    if !value.is_ascii() {
        return None;
    }
    let bad = raw_path.is_empty()
        || raw_path.starts_with('/')
        || wildcard(&raw_path)
        || raw_path.contains(['[', ','])
        || raw_path.find(':').is_some_and(|i| i >= 2)
        || matches!(raw_path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some("." | ".."));
    if bad {
        return None;
    }
    let target = path_of(cwd, &raw_path);
    let label = if append { "Add-Content" } else { "Set-Content" };
    let was_readonly = match fs::symlink_metadata(&target) {
        Ok(md) => {
            if md.file_type().is_symlink() || md.is_dir() {
                return None;
            }
            // PowerShell appends in the file's own encoding.
            if append {
                let mut bom = [0u8; 2];
                let got = fs::File::open(&target).and_then(|mut f| std::io::Read::read(&mut f, &mut bom)).ok()?;
                if crate::fsops::is_utf16(&bom[..got]) {
                    return None;
                }
            }
            let ro = md.permissions().readonly();
            if ro && force {
                clear_readonly(&target);
            }
            ro
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Some(fail(format!("{label}: {}: {e}", target.display()))),
    };
    let res = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .append(append)
        .truncate(!append)
        .open(&target)
        .and_then(|mut f| {
            std::io::Write::write_all(&mut f, value.as_bytes())?;
            if !no_newline {
                std::io::Write::write_all(&mut f, b"\r\n")?;
            }
            Ok(())
        });
    if let Some(md) = fs::metadata(&target).ok().filter(|_| was_readonly && force) {
        let mut perms = md.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(&target, perms);
    }
    match res {
        Ok(()) => Some(ok(String::new())),
        Err(e) => Some(fail(format!("{label}: {}: {e}", target.display()))),
    }
}
