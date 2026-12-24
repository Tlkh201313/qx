//! Commands implemented natively: no process creation at all.
//!
//! Every handler is conservative: if it sees a flag or shape it does not fully
//! understand it returns `None` and qx falls back to the real executable.

use crate::resolve;
use std::fmt::Write as _;
use std::fs;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct BuiltinOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
}

/// A `NAME=value` prefix on the command line (`QX_LS_FULL=1 ls`) reaches built-ins like it reaches a child.
fn env_of(envs: &[(String, String)], key: &str) -> Option<String> {
    let mine = envs.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(key));
    mine.map(|(_, v)| v.clone()).or_else(|| std::env::var(key).ok())
}

pub fn try_exec(program: &str, args: &[String], cwd: Option<&Path>, envs: &[(String, String)]) -> Option<BuiltinOut> {
    if env_of(envs, "QX_NO_BUILTINS").as_deref() == Some("1") {
        return None;
    }
    if program.is_empty() || program.contains('/') || program.contains('\\') {
        return None;
    }
    if program.contains('*') || program.contains('?') {
        return None;
    }

    let start = Instant::now();
    let mut name = program.to_ascii_lowercase();
    // PowerShell cmdlets with a POSIX twin run as that twin: no 50-90 ms for a shell to read a file.
    let translated = ps_cmdlet(&name, args);
    let args: &[String] = match &translated {
        Some((n, a)) => {
            name = (*n).to_string();
            a
        }
        None => args,
    };
    // grep checks its own operands: a pattern such as `/api/users` is not a path.
    if name != "grep" && PATHY.contains(&name.as_str()) && args.iter().any(|a| a.starts_with('/')) {
        return None;
    }
    // `Test-Path env:FOO`, `ls HKCU:\`: a PowerShell provider path, not a file under the cwd.
    // grep and sed take patterns and scripts, where a colon is ordinary text.
    if !matches!(name.as_str(), "grep" | "sed" | "echo" | "write-output" | "write-host")
        && (PATHY.contains(&name.as_str()) || name == "test-path")
        && args.iter().any(|a| !a.starts_with('-') && a.find(':').is_some_and(|i| i >= 2))
    {
        return None;
    }
    let mut out = match name.as_str() {
        "pwd" => cmd_pwd(args, cwd),
        "echo" => cmd_echo(args),
        "true" => Some(ok(String::new())),
        "false" => Some(BuiltinOut {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
            elapsed: Duration::ZERO,
        }),
        "ls" | "dir" => cmd_ls(args, cwd, env_of(envs, "QX_LS_FULL").is_some()),
        "cat" | "type" => cmd_cat(args, cwd),
        "head" => cmd_head(args, cwd, false),
        "tail" => cmd_head(args, cwd, true),
        "wc" => cmd_wc(args, cwd),
        "grep" => cmd_grep(args, cwd),
        "sed" => cmd_sed(args, cwd),
        "mkdir" => cmd_mkdir(args, cwd),
        "rm" | "del" | "erase" => cmd_rm(args, cwd),
        "cp" | "copy" => cmd_cp(args, cwd),
        "mv" | "move" => cmd_mv(args, cwd),
        "touch" => cmd_touch(args, cwd),
        "which" => cmd_which(args),
        "basename" => cmd_basename(args),
        "dirname" => cmd_dirname(args),
        "realpath" => cmd_realpath(args, cwd),
        "whoami" => cmd_whoami(args),
        "hostname" => cmd_hostname(args),
        "seq" => cmd_seq(args),
        "sleep" => cmd_sleep(args),
        "clear" | "cls" => Some(ok("\x1b[2J\x1b[H".to_string())),
        "test-path" => cmd_test_path(args, cwd),
        "remove-item" | "ri" => cmd_remove_item(args, cwd),
        "copy-item" | "cpi" => cmd_copy_item(args, cwd),
        "move-item" | "mi" => cmd_move_item(args, cwd),
        "rename-item" | "rni" => cmd_rename_item(args, cwd),
        "new-item" | "ni" => cmd_new_item(args, cwd),
        "set-content" => cmd_write_content(args, cwd, false),
        "add-content" | "ac" => cmd_write_content(args, cwd, true),
        "write-output" | "write-host" => {
            if args.iter().any(|a| a.starts_with('-')) {
                None
            } else {
                let sep = if name == "write-host" { " " } else { "\n" };
                Some(ok(format!("{}\n", args.join(sep))))
            }
        }
        _ => None,
    }?;
    out.elapsed = start.elapsed();
    Some(out)
}

/// Every name `try_exec` may answer in-process.
pub const NAMES: &[&str] = &[
    "pwd", "echo", "true", "false", "ls", "dir", "cat", "type", "head", "tail", "wc", "mkdir", "rm",
    "del", "erase", "cp", "copy", "mv", "move", "touch", "which", "basename", "dirname", "realpath",
    "whoami", "hostname", "seq", "sleep", "clear", "cls", "grep", "sed", "start-sleep", "get-content", "gc",
    "test-path", "remove-item", "ri", "copy-item", "cpi", "move-item", "mi", "rename-item", "rni", "new-item", "ni",
    "set-content", "add-content", "ac", "write-output", "write-host",
];

/// `Start-Sleep` and `Get-Content` spelled as the built-in that does the same. Any parameter that is
/// not understood returns None, and the real cmdlet runs.
fn ps_cmdlet(name: &str, args: &[String]) -> Option<(&'static str, Vec<String>)> {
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

fn cmd_test_path(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
    if wildcard(&path) || path.contains('[') {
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

fn clear_readonly(p: &Path) {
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
fn cmd_remove_item(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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

fn ps_src_metadata(cmdlet: &str, src: &Path, silent: bool, missing: impl FnOnce() -> String) -> Result<fs::Metadata, Option<BuiltinOut>> {
    match fs::symlink_metadata(src) {
        Ok(m) => Ok(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Some(if silent { ok(String::new()) } else { fail(missing()) })),
        Err(e) => Err((!silent).then(|| fail(format!("{cmdlet}: {}: {e}", src.display())))),
    }
}

/// `Copy-Item` / `cpi` for single files and recursive directory trees. Declines wildcards,
/// provider paths, non-recursive directory copies, and unsupported flags to real PowerShell.
fn cmd_copy_item(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
    match copy_rec(&src, &target, 0, p.force) {
        Ok(()) => Some(ok(String::new())),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Some(stopped()),
        Err(_) if p.ignore_missing => None,
        Err(e) => Some(fail(format!("Copy-Item: {} -> {}: {e}", src.display(), target.display()))),
    }
}

/// `Move-Item` / `mi` with PowerShell overwrite rules (`-Force` needed to replace distinct
/// existing files; case-renames always allowed). Declines wildcards, providers, symlinks, and
/// unsupported flags to real PowerShell.
fn cmd_move_item(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
    let p = parse_ps_src_dst(args, PsKind::Move)?;
    let src = path_of(cwd, &p.src);
    let dst = path_of(cwd, &p.dst);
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
fn cmd_rename_item(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
fn cmd_new_item(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
fn cmd_write_content(args: &[String], cwd: Option<&Path>, append: bool) -> Option<BuiltinOut> {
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

/// Names that take file paths. A `/x` argument is a cmd.exe switch (`dir /b`) or an MSYS path
/// (`/tmp/x`); neither is a Windows path, so the real tool gets it.
const PATHY: &[&str] = &[
    "ls", "dir", "cat", "type", "head", "tail", "wc", "mkdir", "rm", "del", "erase", "cp", "copy", "mv", "move",
    "touch", "realpath", "sed", "grep", "remove-item", "ri", "copy-item", "cpi", "move-item", "mi",
    "rename-item", "rni", "new-item", "ni", "set-content", "add-content", "ac",
];

pub fn is_builtin(name: &str) -> bool {
    NAMES.contains(&name.to_ascii_lowercase().as_str())
}

fn ok(stdout: String) -> BuiltinOut {
    BuiltinOut {
        code: 0,
        stdout,
        stderr: String::new(),
        elapsed: Duration::ZERO,
    }
}

fn fail(msg: String) -> BuiltinOut {
    BuiltinOut {
        code: 1,
        stdout: String::new(),
        stderr: format!("{msg}\n"),
        elapsed: Duration::ZERO,
    }
}

pub(crate) fn path_of(cwd: Option<&Path>, s: &str) -> PathBuf {
    let p = PathBuf::from(s);
    if p.is_absolute() {
        p
    } else if let Some(c) = cwd {
        c.join(p)
    } else {
        p
    }
}

fn wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

// ---------------------------------------------------------------- basics

fn cmd_pwd(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
    if !args.is_empty() {
        return None;
    }
    match cwd {
        Some(c) => Some(ok(format!("{}\n", c.display()))),
        None => {
            let d = std::env::current_dir().ok()?;
            Some(ok(format!("{}\n", d.display())))
        }
    }
}

fn cmd_echo(args: &[String]) -> Option<BuiltinOut> {
    let mut newline = true;
    let mut start = 0;
    while let Some(a) = args.get(start) {
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else {
            break;
        };
        // GNU echo treats only `-n`/`-e`/`-E` (and combinations thereof) as options; `echo ----`
        // or `echo ---` is literal text.
        if !flags.bytes().all(|b| matches!(b, b'n' | b'e' | b'E')) {
            break;
        }
        if flags.bytes().any(|b| matches!(b, b'e' | b'E')) {
            return None;
        }
        newline = false;
        start += 1;
    }
    let mut s = args[start..].join(" ");
    if newline {
        s.push('\n');
    }
    Some(ok(s))
}

fn cmd_sleep(args: &[String]) -> Option<BuiltinOut> {
    if args.len() != 1 || args[0].starts_with('-') {
        return None;
    }
    let secs: f64 = args[0].parse().ok()?;
    if !(0.0..=10.0).contains(&secs) {
        return None;
    }
    // In slices, so a cancel or the call's timeout ends it like it ends a real `sleep`.
    let end = std::time::Instant::now() + Duration::from_secs_f64(secs);
    loop {
        if crate::exec::should_stop() {
            return Some(stopped());
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Some(ok(String::new()));
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// A built-in cut short by a cancel or the call's timeout: exit 124, like a killed child.
fn stopped() -> BuiltinOut {
    BuiltinOut {
        code: 124,
        stdout: String::new(),
        stderr: "qx: stopped (cancelled or timed out)\n".to_string(),
        elapsed: Duration::ZERO,
    }
}

/// `remove_dir_all`, one top-level entry at a time so a cancel or timeout stops it between entries.
/// Each entry still goes through std's own removal, which never follows a link and clears read-only
/// when `force` is set.
fn remove_tree(path: &Path, force: bool) -> std::io::Result<()> {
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

// ---------------------------------------------------------------- listing

const LS_HARD_CAP: usize = 1_000_000;
const LS_HEADER_THRESHOLD: usize = 200;
const LS_SAMPLE_HEAD: usize = 100;
const LS_SAMPLE_TAIL: usize = 20;
const LS_GAP_DIRS: usize = 50;
const LS_R_LINE_CAP: usize = 2_000;
const LS_MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, PartialEq)]
enum LsSort {
    Name,
    Time,
    Size,
}

struct LsOpts {
    full: bool,
    all: bool,
    long: bool,
    recursive: bool,
    reverse: bool,
    dirs_as_files: bool,
    sort: LsSort,
}

struct LsEntry {
    name: String,
    lower: String,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    readonly: bool,
}

struct LsWalk {
    shown: usize,
    limit: usize,
    capped: bool,
    depth_capped: bool,
    err: String,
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

fn cmd_ls(args: &[String], cwd: Option<&Path>, full: bool) -> Option<BuiltinOut> {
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
        if walk.capped {
            let _ = writeln!(out, "[qx] -R capped at {LS_R_LINE_CAP} displayed entries");
        }
        if walk.depth_capped {
            let _ = writeln!(out, "[qx] -R depth capped at {LS_MAX_DEPTH}");
        }
        // An unreadable subdirectory is an error, not a quiet gap in an otherwise successful listing.
        return Some(BuiltinOut { code: i32::from(!walk.err.is_empty()), stdout: out, stderr: walk.err, elapsed: Duration::ZERO });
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
    Some(BuiltinOut { code: i32::from(!err.is_empty()), stdout: out, stderr: err, elapsed: Duration::ZERO })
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
fn list_recursive(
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
struct LongStyle {
    full: bool,
    width: usize,
    /// Date shared by every entry; rows then carry only `HH:MM`.
    date: Option<String>,
    /// `HH:MM` shared by every entry (implies a shared date); rows then carry no time at all.
    minute: Option<String>,
}

impl LongStyle {
    fn new<I: IntoIterator<Item = (u64, Option<SystemTime>, bool)>>(full: bool, items: I) -> LongStyle {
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
    fn header(&self) -> String {
        match (&self.date, &self.minute, self.full) {
            (_, _, true) => String::new(),
            (Some(d), Some(m), false) => format!("(UTC {d} {m})\n"),
            (Some(d), None, false) => format!("(UTC {d})\n"),
            (None, _, false) => "(times UTC)\n".to_string(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_entry(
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

// ---------------------------------------------------------------- reading

const READ_CAP: u64 = 32 * 1024 * 1024;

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
    if len <= READ_CAP || (got == 2 && (bom == [0xFF, 0xFE] || bom == [0xFE, 0xFF])) {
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

fn cmd_cat(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
    let mut number = false;
    let mut files: Vec<&str> = Vec::new();
    for a in args {
        if a == "-n" {
            number = true;
        } else if (a.starts_with('-') && a.len() > 1) || wildcard(a) {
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
    let mut code = 0;
    let mut n = 0usize;
    for f in files {
        let path = path_of(cwd, f);
        match read_text_ends(&path) {
            Ok((text, _cut)) => {
                if number {
                    // Each line keeps its own terminator: CRLF stays CRLF, a missing final newline stays missing.
                    for line in text.split_inclusive('\n') {
                        n += 1;
                        let _ = write!(out, "{n:>6}\t{line}");
                    }
                } else if out.is_empty() {
                    out = text; // the common case: one file, no second copy
                } else {
                    out.push_str(&text);
                }
                if out.len() > READ_CAP as usize {
                    let mut end = READ_CAP as usize;
                    while end > 0 && !out.is_char_boundary(end) {
                        end -= 1;
                    }
                    out.truncate(end);
                    out.push_str("\n[qx] cat truncated at 32 MiB\n");
                    break;
                }
            }
            Err(e) => {
                err.push_str(&format!("cat: {}: {e}\n", path.display()));
                code = 1;
            }
        }
    }
    Some(BuiltinOut {
        code,
        stdout: out,
        stderr: err,
        elapsed: Duration::ZERO,
    })
}

/// `usize::parse` accepts `+2`, which `tail -n +2` means as "from line 2".
fn count_arg(s: &str) -> Option<usize> {
    if s.starts_with('+') {
        None
    } else {
        s.parse().ok()
    }
}

/// `-n` counts lines, `-c` counts bytes; the last one on the line wins, as in GNU.
#[derive(Clone, Copy)]
enum Window {
    Lines(usize),
    /// `tail -n +N` (1-based start line, stdin filter only).
    FromLine(usize),
    Bytes(usize),
}

fn parse_head_args(args: &[String], allow_plus: bool) -> Option<(Window, Vec<&str>)> {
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

fn cmd_head(args: &[String], cwd: Option<&Path>, tail: bool) -> Option<BuiltinOut> {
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
            Err(e) => Some(fail(format!("{tool}: {}: {e}", path.display()))),
        };
    }
    let Window::Lines(count) = window else { return None };
    match read_head_tail(&path, count, tail) {
        Ok(Some(t)) => Some(ok(t)),
        // Too big for the 32 MiB window: the real tool prints all of it.
        Ok(None) => None,
        Err(e) => Some(fail(format!("{tool}: {}: {e}", path.display()))),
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
fn read_head_tail(path: &Path, count: usize, tail: bool) -> std::io::Result<Option<String>> {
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
    if got == 2 && (bom == [0xFF, 0xFE] || bom == [0xFE, 0xFF]) {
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

fn cmd_wc(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
    let mut lines_f = false;
    let mut words_f = false;
    let mut bytes_f = false;
    let mut files: Vec<&str> = Vec::new();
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
        } else if wildcard(a) {
            return None;
        } else {
            files.push(a);
        }
    }
    if files.len() != 1 {
        return None;
    }
    let path = path_of(cwd, files[0]);
    let (lines, words, bytes, ascii) = match count_file(&path) {
        Ok(v) => v,
        Err(e) => return Some(fail(format!("wc: {}: {e}", path.display()))),
    };
    let any = lines_f || words_f || bytes_f;
    // GNU counts words by locale whitespace (U+00A0 and friends in UTF-8); only ASCII is exact here.
    if !ascii && (words_f || !any) {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if lines_f || !any {
        parts.push(lines.to_string());
    }
    if words_f || !any {
        parts.push(words.to_string());
    }
    if bytes_f || !any {
        parts.push(bytes.to_string());
    }
    parts.push(files[0].to_string());
    Some(ok(format!("{}\n", parts.join(" "))))
}

/// More files than this and the real grep is the honest answer.
const MAX_GREP_FILES: usize = 20_000;
/// Stop before compaction would have to throw away the tail anyway.
const GREP_OUT_CAP: usize = 8 * 1024 * 1024;

/// Parsed GNU `grep` invocation shared by file-mode `cmd_grep` and pipe-mode `filter_grep`.
struct GrepSpec<'a> {
    matcher: GrepMatcher,
    number: bool,
    list_only: bool,
    recursive: bool,
    invert: bool,
    quiet: bool,
    count_only: bool,
    only_matching: bool,
    filename_mode: Option<bool>,
    context: bool,
    bctx: usize,
    actx: usize,
    max_count: Option<usize>,
    include: Option<String>,
    operands: Vec<&'a String>,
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

/// Escapes with identical meaning in GNU grep (BRE/ERE) and Rust `regex`.
/// Perl escapes (`\d`, `\n`, `\r`, `\t`, `\x`, `\A`, `\z`, `\p`) and backrefs (`\1`..`\9`)
/// differ from GNU grep and are declined.
fn is_gnu_escape(ch: char) -> bool {
    matches!(
        ch,
        'w' | 'W' | 's' | 'S' | 'b' | 'B' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' | '\\' | '-'
    )
}

/// Reject Rust `regex` character-class set operators (`--`, `&&`, `~~`), POSIX bracket classes
/// (`[:`, `[.`, `[=`), and backslashes inside `[...]` where POSIX/GNU and Rust `regex` diverge.
fn scan_char_class(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    if i < bytes.len() && bytes[i] == b'^' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        i += 1;
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            return None;
        }
        if b == b'[' && matches!(bytes.get(i + 1), Some(b':' | b'.' | b'=')) {
            return None;
        }
        if matches!(b, b'-' | b'&' | b'~') && bytes.get(i + 1) == Some(&b) {
            return None;
        }
        if b == b']' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Translate a POSIX/GNU Basic Regular Expression (BRE) into Rust `regex` syntax, returning `None`
/// for backreferences, POSIX/Perl/Rust-only constructs or anything ambiguous so real `grep` handles it.
fn bre_to_regex(pat: &str) -> Option<String> {
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(pat.len() + 8);
    let mut i = 0;
    let mut at_anchor_start = true;
    while i < bytes.len() {
        let ch = pat[i..].chars().next()?;
        let len = ch.len_utf8();
        match ch {
            '[' => {
                let end = scan_char_class(bytes, i)?;
                out.push_str(&pat[i..end]);
                i = end;
                at_anchor_start = false;
            }
            '\\' => {
                i += 1;
                let next = pat[i..].chars().next()?;
                i += next.len_utf8();
                if !is_gnu_escape(next) {
                    return None;
                }
                match next {
                    '+' | '?' => {
                        // Reject lazy-quantifier sequences (`\+\?`, etc.).
                        if out.ends_with(['*', '+', '?', '}']) {
                            return None;
                        }
                        out.push(next);
                        at_anchor_start = false;
                    }
                    '(' => {
                        if pat[i..].starts_with('?') {
                            return None;
                        }
                        out.push('(');
                        at_anchor_start = true;
                    }
                    '|' => {
                        out.push('|');
                        at_anchor_start = true;
                    }
                    ')' => {
                        out.push(')');
                        at_anchor_start = false;
                    }
                    '{' => {
                        // GNU `\{,n\}` is not valid Rust regex quantifier syntax.
                        if pat[i..].starts_with(',') {
                            return None;
                        }
                        out.push('{');
                        at_anchor_start = false;
                    }
                    '}' => {
                        out.push('}');
                        at_anchor_start = false;
                    }
                    _ => {
                        out.push('\\');
                        out.push(next);
                        at_anchor_start = false;
                    }
                }
            }
            '+' | '?' | '(' | ')' | '{' | '}' | '|' => {
                out.push('\\');
                out.push(ch);
                i += len;
                at_anchor_start = false;
            }
            '^' => {
                if !at_anchor_start {
                    return None;
                }
                out.push('^');
                i += 1;
                // Nothing to repeat yet: `^*` is a line that starts with a star.
                if bytes.get(i) == Some(&b'*') {
                    out.push_str("\\*");
                    i += 1;
                }
                at_anchor_start = false;
            }
            '$' => {
                let at_end = i + 1 == bytes.len()
                    || (i + 2 < bytes.len() && bytes[i + 1] == b'\\' && matches!(bytes[i + 2], b')' | b'|'));
                if !at_end {
                    return None;
                }
                out.push('$');
                i += 1;
                at_anchor_start = false;
            }
            _ => {
                out.push(ch);
                i += len;
                at_anchor_start = false;
            }
        }
    }
    Some(out)
}

/// Guard ERE (`grep -E`) syntax against constructs where GNU grep and Rust `regex` diverge.
fn ere_safe(pat: &str) -> bool {
    let bytes = pat.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                let Some(end) = scan_char_class(bytes, i) else { return false };
                i = end;
            }
            b'\\' => {
                let Some(next) = pat[i + 1..].chars().next() else { return false };
                if !is_gnu_escape(next) {
                    return false;
                }
                i += 1 + next.len_utf8();
            }
            b'(' if bytes.get(i + 1) == Some(&b'?') => return false,
            b'^' if matches!(bytes.get(i + 1), Some(b'*' | b'+' | b'?' | b'{')) => return false,
            b'*' | b'+' | b'?' | b'}' if bytes.get(i + 1) == Some(&b'?') => return false,
            b'{' if bytes.get(i + 1) == Some(&b',') => return false,
            _ => i += 1,
        }
    }
    true
}

/// Whether the match this pattern reports is the longest one, as POSIX wants. `regex` takes the first
/// alternative that matches: `foo|foobar` finds `foo` in `foobar`. Plain words are fine unless an
/// earlier one starts a later one; any other alternation is left to the real tool.
fn alternation_is_longest(expr: &str) -> bool {
    if !expr.contains('|') {
        return true;
    }
    let words: Vec<String> = expr.split('|').map(str::to_lowercase).collect();
    !words.iter().any(|w| needs_regex(w))
        && !words.iter().enumerate().any(|(i, w)| words[i + 1..].iter().any(|later| later.len() > w.len() && later.starts_with(w)))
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

fn parse_grep_args(args: &[String]) -> Option<GrepSpec<'_>> {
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
fn grep_body(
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
fn cmd_grep(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
            return Some(BuiltinOut { code: 1, stdout: out, stderr: String::new(), elapsed: Duration::ZERO });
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
    Some(BuiltinOut {
        code: if hits > 0 { 0 } else { 1 },
        stdout: out,
        stderr: String::new(),
        elapsed: Duration::ZERO,
    })
}
/// Characters that make the pattern a regex, or (a newline) several patterns. A literal scan
/// must never answer these.
fn needs_regex(p: &str) -> bool {
    p.chars().any(|c| ".[]()*+?^${}|\\\n".contains(c))
}

/// The one `--include` shape qx can honour exactly: `*.ext`.
fn simple_include(g: &str) -> bool {
    match g.strip_prefix("*.") {
        Some(ext) => !ext.is_empty() && !ext.chars().any(|c| "*?[]\\/".contains(c)),
        None => false,
    }
}

/// Stream the file so `wc` on a multi-gigabyte log stays bounded.
fn count_file(path: &Path) -> std::io::Result<(usize, usize, usize, bool)> {
    let mut f = File::open(path)?;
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
            } else if !in_word {
                in_word = true;
                words += 1;
            }
        }
    }
    Ok((lines, words, bytes, ascii))
}

/// Parse `sed -n 'A,Bp'` / `sed -n 'Np'` into `(from, to, remaining_file_args)`.
fn parse_sed_range(args: &[String]) -> Option<(usize, usize, &[String])> {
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

struct SedSubst<'a> {
    exprs: Vec<SedExpr>,
    in_place: bool,
    files: &'a [String],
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
fn parse_sed_subst(args: &[String]) -> Option<SedSubst<'_>> {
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

fn apply_sed_subst(subst: &SedSubst<'_>, text: &str) -> String {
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            opts.mode(target_md.permissions().mode());
        }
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
fn cmd_sed(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
            let mut code = 0;
            for (path, text) in loaded {
                let updated = apply_sed_subst(&subst, &text);
                // Avoid rewriting unchanged files so dev watchers and cargo rebuilds stay idle.
                if updated == text {
                    continue;
                }
                if let Err(e) = write_atomic_sed(&path, &updated) {
                    let _ = writeln!(err, "sed: {}: {e}", path.display());
                    code = 1;
                }
            }
            return Some(BuiltinOut {
                code,
                stdout: String::new(),
                stderr: err,
                elapsed: Duration::ZERO,
            });
        }
        let mut out = String::new();
        for (_, text) in loaded {
            out.push_str(&apply_sed_subst(&subst, &text));
        }
        return Some(ok(out));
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

// --------------------------------------------------------- in-memory pipe filters

/// Run a downstream pipeline filter (`| head`, `| tail`, `| grep`, `| wc`, `| sed -n`, `| cut`,
/// `| sort`, `| uniq`, `| tr`, `| cat`) in-process on `stdin`. Conservative: any unsupported flag,
/// file operand or subtle locale case returns `None` so the caller falls back to the real shell.
pub fn try_filter(program: &str, args: &[String], stdin: &str, envs: &[(String, String)]) -> Option<BuiltinOut> {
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

fn filter_head(args: &[String], stdin: &str, tail: bool) -> Option<BuiltinOut> {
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

fn filter_grep(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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
    Some(BuiltinOut {
        code: if hits > 0 { 0 } else { 1 },
        stdout: out,
        stderr: String::new(),
        elapsed: Duration::ZERO,
    })
}

fn filter_wc(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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

fn filter_sed(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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

fn filter_cut(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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

fn filter_sort(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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

fn filter_uniq(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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

fn filter_tr(args: &[String], stdin: &str) -> Option<BuiltinOut> {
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

// ---------------------------------------------------------------- mutation

fn cmd_mkdir(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
    let mut code = 0;
    for p in paths {
        let path = path_of(cwd, p);
        let res = if parents { fs::create_dir_all(&path) } else { fs::create_dir(&path) };
        if let Err(e) = res {
            err.push_str(&format!("mkdir: {}: {e}\n", path.display()));
            code = 1;
        }
    }
    Some(BuiltinOut {
        code,
        stdout: String::new(),
        stderr: err,
        elapsed: Duration::ZERO,
    })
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
fn dangerous(path: &Path, call_cwd: Option<&Path>) -> bool {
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

fn cmd_rm(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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

    let mut err = String::new();
    let mut code = 0;
    for p in paths {
        let path = path_of(cwd, p);
        // Like GNU rm: `.` and `..` are never removed, however they are spelled.
        let dot = matches!(p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some("." | ".."));
        if dot || dangerous(&path, cwd) {
            err.push_str(&format!("rm: refusing to remove {}\n", path.display()));
            code = 1;
            continue;
        }
        if fs::symlink_metadata(&path).is_err() {
            if !force {
                err.push_str(&format!("rm: {}: no such file or directory\n", path.display()));
                code = 1;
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
            code = 1;
        }
    }
    Some(BuiltinOut {
        code,
        stdout: String::new(),
        stderr: err,
        elapsed: Duration::ZERO,
    })
}

fn copy_rec(src: &Path, dst: &Path, depth: usize, force: bool) -> std::io::Result<()> {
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
            copy_rec(&e.path(), &dst.join(e.file_name()), depth + 1, force)?;
        }
        Ok(())
    } else {
        if force {
            clear_readonly(dst);
        }
        fs::copy(src, dst)?;
        // CopyFileExW keeps the source's old write time; GNU `cp` stamps now, and make/cargo rely on that.
        if let Ok(f) = fs::OpenOptions::new().write(true).open(dst) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
        Ok(())
    }
}

/// A symlink or junction anywhere under `p`, `p` included: GNU `cp -r` copies it as a link and this
/// builtin would copy its target, so such a tree is left to the real tool.
fn has_link(p: &Path, depth: usize) -> bool {
    let Ok(md) = fs::symlink_metadata(p) else { return false };
    if md.file_type().is_symlink() {
        return true;
    }
    md.is_dir() && (depth > 64 || fs::read_dir(p).into_iter().flatten().flatten().any(|e| has_link(&e.path(), depth + 1)))
}

/// True when `target` is `src` itself or lies inside it, judged on real paths (the nearest existing
/// ancestor of a not-yet-created target). `allow_same` lets an exact match through (mv case-rename).
fn into_self(src: &Path, target: &Path, allow_same: bool) -> bool {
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

fn cmd_cp(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
    let dst = path_of(cwd, paths[paths.len() - 1]);
    let srcs = &paths[..paths.len() - 1];

    if srcs.len() > 1 && !dst.is_dir() {
        return Some(fail("cp: target must be a directory for multiple sources".into()));
    }
    if recursive && srcs.iter().any(|s| has_link(&path_of(cwd, s), 0)) {
        return None;
    }

    let mut err = String::new();
    let mut code = 0;
    for s in srcs {
        let src = path_of(cwd, s);
        if src.is_dir() && !recursive {
            err.push_str(&format!(
                "cp: {}: is a directory (use -r)\n",
                src.display()
            ));
            code = 1;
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
            code = 1;
            continue;
        }
        if into_self(&src, &target, false) {
            err.push_str(&format!(
                "cp: {} -> {}: destination is the source or inside it\n",
                src.display(),
                target.display()
            ));
            code = 1;
            continue;
        }
        if let Err(e) = copy_rec(&src, &target, 0, false) {
            err.push_str(&format!("cp: {} -> {}: {e}\n", src.display(), target.display()));
            code = 1;
        }
    }
    Some(BuiltinOut {
        code,
        stdout: String::new(),
        stderr: err,
        elapsed: Duration::ZERO,
    })
}

/// The copy half of a move across volumes (the caller deletes the source afterwards), with GNU mv's
/// rules: a non-empty target directory is refused, an empty one is replaced, a directory never
/// replaces a file nor a file a directory. The copy goes to a sibling first and is renamed into place
/// only once complete, so a failure (a locked file, a full disk) never leaves a half tree behind.
fn move_across(src: &Path, target: &Path) -> std::io::Result<()> {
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
    if let Err(e) = copy_rec(src, &temp, 0, false) {
        cleanup(&temp);
        return Err(e);
    }
    fs::rename(&temp, target).inspect_err(|_| cleanup(&temp))
}

fn cmd_mv(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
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
    let dst = path_of(cwd, paths[paths.len() - 1]);
    let srcs = &paths[..paths.len() - 1];
    if srcs.len() > 1 && !dst.is_dir() {
        return Some(fail("mv: target must be a directory for multiple sources".into()));
    }

    let mut err = String::new();
    let mut code = 0;
    for s in srcs {
        let src = path_of(cwd, s);
        let target = if dst.is_dir() {
            dst.join(src.file_name().unwrap_or_default())
        } else {
            dst.clone()
        };
        if into_self(&src, &target, true) {
            err.push_str(&format!(
                "mv: {} -> {}: cannot move a directory into itself\n",
                src.display(),
                target.display()
            ));
            code = 1;
            continue;
        }
        if let Err(e) = fs::rename(&src, &target) {
            // Copy+delete only across volumes (17 = ERROR_NOT_SAME_DEVICE, 18 = EXDEV); any other
            // failure (locked dir, non-empty target) must not merge or duplicate the tree.
            if !matches!(e.raw_os_error(), Some(17 | 18)) {
                err.push_str(&format!("mv: {} -> {}: {e}\n", src.display(), target.display()));
                code = 1;
                continue;
            }
            if let Err(e2) = move_across(&src, &target) {
                err.push_str(&format!(
                    "mv: {} -> {}: {e}; {e2}\n",
                    src.display(),
                    target.display()
                ));
                code = 1;
                continue;
            }
            let gone = if src.is_dir() {
                fs::remove_dir_all(&src)
            } else {
                fs::remove_file(&src)
            };
            if let Err(e) = gone {
                err.push_str(&format!("mv: {}: copied, but removing the source failed: {e}\n", src.display()));
                code = 1;
            }
        }
    }
    Some(BuiltinOut {
        code,
        stdout: String::new(),
        stderr: err,
        elapsed: Duration::ZERO,
    })
}

fn cmd_touch(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-') || wildcard(a)) {
        return None;
    }
    let readonly = |a: &String| fs::metadata(path_of(cwd, a)).is_ok_and(|m| m.permissions().readonly());
    // A folder cannot be opened for append; the real touch updates its time.
    if args.iter().any(readonly) || args.iter().any(|a| path_of(cwd, a).is_dir()) {
        return None;
    }
    let mut err = String::new();
    let mut code = 0;
    for a in args {
        let path = path_of(cwd, a);
        let res = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|f| f.set_modified(SystemTime::now()));
        if let Err(e) = res {
            err.push_str(&format!("touch: {}: {e}\n", path.display()));
            code = 1;
        }
    }
    Some(BuiltinOut {
        code,
        stdout: String::new(),
        stderr: err,
        elapsed: Duration::ZERO,
    })
}

// ---------------------------------------------------------------- misc

fn cmd_which(args: &[String]) -> Option<BuiltinOut> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-') || a.contains(['\\', '/'])) {
        return None;
    }
    let mut out = String::new();
    let mut code = 0;
    for name in args {
        match resolve::find_on_path(name) {
            Some(p) => out.push_str(&format!("{}\n", p.display())),
            None => {
                out.push_str(&format!("{name}: not found\n"));
                code = 1;
            }
        }
    }
    Some(BuiltinOut {
        code,
        stdout: out,
        stderr: String::new(),
        elapsed: Duration::ZERO,
    })
}

fn cmd_basename(args: &[String]) -> Option<BuiltinOut> {
    // A second operand is a suffix to strip.
    let [a] = args else { return None };
    if a.starts_with('-') {
        return None;
    }
    Some(ok(format!("{}\n", Path::new(a).file_name().unwrap_or_default().to_string_lossy())))
}

fn cmd_dirname(args: &[String]) -> Option<BuiltinOut> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let mut out = String::new();
    for a in args {
        let p = Path::new(a);
        let parent = p.parent().filter(|x| !x.as_os_str().is_empty());
        out.push_str(&format!(
            "{}\n",
            parent.map(|x| x.display().to_string()).unwrap_or_else(|| ".".into())
        ));
    }
    Some(ok(out))
}

fn cmd_realpath(args: &[String], cwd: Option<&Path>) -> Option<BuiltinOut> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let mut out = String::new();
    let mut err = String::new();
    for a in args {
        let p = Path::new(a);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(c) = cwd {
            c.join(p)
        } else {
            p.to_path_buf()
        };
        // GNU prints the path of a file about to be created: only the last component may be missing.
        let resolved = fs::canonicalize(&abs).or_else(|e| match (abs.parent(), abs.file_name()) {
            (Some(dir), Some(name)) if e.kind() == std::io::ErrorKind::NotFound => fs::canonicalize(dir).map(|d| d.join(name)),
            _ => Err(e),
        });
        match resolved {
            Ok(c) => {
                let s = c.display().to_string();
                let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
                out.push_str(&format!("{trimmed}\n"));
            }
            // Like GNU: a failed operand does not hide the ones that resolved.
            Err(e) => {
                let _ = writeln!(err, "realpath: {a}: {e}");
            }
        }
    }
    Some(BuiltinOut { code: i32::from(!err.is_empty()), stdout: out, stderr: err, elapsed: Duration::ZERO })
}

fn cmd_whoami(args: &[String]) -> Option<BuiltinOut> {
    if !args.is_empty() {
        return None;
    }
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok()?;
    let domain = std::env::var("USERDOMAIN").ok().filter(|d| !d.is_empty());
    let line = match domain {
        Some(d) => format!("{d}\\{user}\n"),
        None => format!("{user}\n"),
    };
    Some(ok(line.to_lowercase()))
}

fn cmd_hostname(args: &[String]) -> Option<BuiltinOut> {
    if !args.is_empty() {
        return None;
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()?;
    Some(ok(format!("{host}\n")))
}

fn cmd_seq(args: &[String]) -> Option<BuiltinOut> {
    if args.is_empty() || args.len() > 3 || args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let nums: Vec<f64> = args
        .iter()
        .map(|a| a.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    let (first, step, last) = match nums.as_slice() {
        [last] => (1.0, 1.0, *last),
        [first, last] => (*first, 1.0, *last),
        [first, step, last] => (*first, *step, *last),
        _ => return None,
    };
    if step == 0.0 || !first.is_finite() || !last.is_finite() || !step.is_finite() {
        return None;
    }
    // The epsilon keeps `seq 0.1 0.1 0.3` from losing 0.3 to floating-point division.
    let count = ((last - first) / step + 1e-9).floor() + 1.0;
    if !count.is_finite() || !(0.0..=1_000_000.0).contains(&count) {
        return None;
    }
    if args.iter().any(|a| a.contains(['e', 'E'])) {
        return None;
    }
    let places = args.iter().map(|a| a.split_once('.').map_or(0, |(_, f)| f.len())).max().unwrap_or(0);
    let mut out = String::new();
    for i in 0..count as u64 {
        let _ = writeln!(out, "{:.*}", places, first + step * i as f64);
    }
    Some(ok(out))
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls_sorts_the_folders_named_on_the_line() {
        let d = scratch("ls-operands");
        let t0 = SystemTime::now() - Duration::from_secs(9_000);
        for (i, n) in ["b_new", "a_old"].iter().enumerate() {
            fs::create_dir_all(d.join(n)).unwrap();
            let f = fs::File::create(d.join(n).join("f")).unwrap();
            drop(f);
            let dir = {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(d.join(n)).unwrap()
                }
                #[cfg(not(windows))]
                fs::File::open(d.join(n)).unwrap()
            };
            dir.set_modified(t0 - Duration::from_secs(1_000 * i as u64)).unwrap();
        }
        let ls = |args: &[&str]| run("ls", args, &d).unwrap().stdout;
        assert_eq!(ls(&["-dt", "a_old", "b_new"]), "b_new\na_old\n");
        assert_eq!(ls(&["-dtr", "a_old", "b_new"]), "a_old\nb_new\n");
        assert_eq!(ls(&["-t", "a_old", "b_new"]), "b_new:\nf\n\na_old:\nf\n");
        assert_eq!(ls(&["-r", "a_old", "b_new"]), "b_new:\nf\n\na_old:\nf\n");
        assert_eq!(ls(&["-d", "b_new", "a_old"]), "b_new\na_old\n");
        // Names compare as bytes, as in Git Bash.
        fs::create_dir(d.join("Zed")).unwrap();
        assert_eq!(ls(&["-dr", "Zed", "a_old", "b_new"]), "b_new\na_old\nZed\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn seq_keeps_its_last_value_and_realpath_accepts_a_new_file() {
        let lines = |a: &[&str]| {
            let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            try_exec("seq", &a, None, &[]).unwrap().stdout.lines().count()
        };
        assert_eq!(lines(&["0.1", "0.1", "0.3"]), 3);
        assert_eq!(lines(&["0", "0.1", "0.3"]), 4);
        assert_eq!(lines(&["1", "3"]), 3);
        let here = std::env::current_dir().unwrap();
        let o = try_exec("realpath", &["not-yet-created.txt".into()], Some(&here), &[]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.trim_end().ends_with("not-yet-created.txt"));
        let o = try_exec("realpath", &["no-such-dir\\x.txt".into()], Some(&here), &[]).unwrap();
        assert_eq!(o.code, 1);
        // A failed operand does not hide the one that resolved.
        let o = try_exec("realpath", &[".".into(), "no-such-dir\\x.txt".into()], Some(&here), &[]).unwrap();
        assert_eq!((o.code, o.stdout.lines().count()), (1, 1), "{} | {}", o.stdout, o.stderr);
        assert!(o.stderr.contains("no-such-dir"), "{}", o.stderr);
    }

    #[test]
    fn cp_stamps_the_copy_with_the_current_time() {
        let root = std::env::temp_dir().join(format!("qx-cpmtime-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        fs::write(&a, "x").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        fs::OpenOptions::new().write(true).open(&a).unwrap().set_modified(old).unwrap();
        let o = try_exec("cp", &["a.txt".into(), "b.txt".into()], Some(&root), &[]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        let age = std::time::SystemTime::now().duration_since(fs::metadata(&b).unwrap().modified().unwrap()).unwrap();
        assert!(age < Duration::from_secs(3_600), "copy kept the source time: {age:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cp_and_mv_refuse_to_nest_a_dir_in_itself() {
        let root = std::env::temp_dir().join(format!("qx-nest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("d/sub")).unwrap();
        fs::write(root.join("d/f.txt"), "x").unwrap();
        let d = root.join("d");
        let s = |p: PathBuf| p.to_string_lossy().into_owned();

        assert!(into_self(&d, &d.join("sub"), false));
        assert!(into_self(&d, &d.join("sub/new"), false));
        assert!(into_self(&d, &d, false));
        assert!(!into_self(&d, &d, true));
        assert!(!into_self(&d, &root.join("d2"), false));
        assert!(!into_self(&root.join("missing"), &d, false));

        let out = cmd_cp(&["-r".into(), s(d.clone()), s(d.join("sub"))], None).unwrap();
        assert_eq!(out.code, 1);
        assert!(!d.join("sub/d").exists());
        let out = cmd_mv(&[s(d.clone()), s(d.join("sub"))], None).unwrap();
        assert_eq!(out.code, 1);
        assert!(d.join("f.txt").exists() && !d.join("sub/d").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "qx-builtin-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn ls_lists_and_hides_dotfiles() {
        let d = tmp("ls");
        fs::write(d.join("a.txt"), "a").unwrap();
        fs::write(d.join(".hidden"), "h").unwrap();
        fs::create_dir(d.join("sub")).unwrap();

        let args = vec![".".to_string()];
        let out = cmd_ls(&args, Some(&d), false).unwrap();
        assert_eq!(out.code, 0);
        assert!(out.stdout.contains("a.txt"));
        assert!(out.stdout.contains("sub"));
        assert!(!out.stdout.contains(".hidden"));

        let args = vec!["-a".to_string(), ".".to_string()];
        assert!(cmd_ls(&args, Some(&d), false).unwrap().stdout.contains(".hidden"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn ls_sorts_file_operands_by_size_and_in_reverse() {
        let d = tmp("ls-sort-operands");
        for (f, n) in [("a.log", 3), ("b.log", 1), ("c.log", 2)] {
            fs::write(d.join(f), "x".repeat(n)).unwrap();
        }
        for (flag, want) in [("-S", "a.log\nc.log\nb.log\n"), ("-Sr", "b.log\nc.log\na.log\n"), ("-r", "c.log\nb.log\na.log\n")] {
            let args = [flag, "b.log", "a.log", "c.log"].map(String::from);
            assert_eq!(cmd_ls(&args, Some(&d), false).unwrap().stdout, want, "{flag}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn ls_shows_file_operands_as_typed_keeps_going_after_a_bad_one_and_marks_read_only() {
        let d = tmp("ls-operands");
        fs::create_dir(d.join("a")).unwrap();
        fs::write(d.join("a").join("x.txt"), "x").unwrap();
        fs::write(d.join("y.txt"), "y").unwrap();
        let ro = d.join("ro.txt");
        fs::write(&ro, "r").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();

        let args: Vec<String> = ["a/x.txt", "nope", "y.txt", "a"].map(String::from).to_vec();
        let out = cmd_ls(&args, Some(&d), false).unwrap();
        assert_eq!(out.code, 1);
        assert!(out.stderr.contains("nope"), "{}", out.stderr);
        assert_eq!(out.stdout, "a/x.txt\ny.txt\n\na:\nx.txt\n");
        // A file after a directory still comes first, so it never reads as one of the directory's entries.
        let dir_first: Vec<String> = ["a", "y.txt", "ro.txt"].map(String::from).to_vec();
        assert_eq!(cmd_ls(&dir_first, Some(&d), false).unwrap().stdout, "y.txt\nro.txt\n\na:\nx.txt\n");
        let long: Vec<String> = ["-l", "a", "y.txt", "ro.txt"].map(String::from).to_vec();
        let long = cmd_ls(&long, Some(&d), false).unwrap().stdout;
        assert_eq!(long.matches("(UTC ").count() + long.matches("(times UTC)").count(), 2, "one header per listing: {long}");
        let (files, dir) = long.split_once("\na:\n").unwrap();
        assert!(files.contains("y.txt\n") && files.contains("ro.txt [ro]") && dir.contains("x.txt"), "{long}");

        let long = cmd_ls(&["-l".to_string(), "ro.txt".to_string()], Some(&d), false).unwrap().stdout;
        assert!(long.starts_with("(UTC ") && long.trim_end().ends_with("ro.txt [ro]"), "{long}");
        assert!(!long.contains("-r-"), "{long}");

        let full = cmd_ls(&["-l".to_string(), "ro.txt".to_string()], Some(&d), true).unwrap().stdout;
        assert!(full.starts_with("-r-") && full.contains(" UTC "), "{full}");

        let mut perms = fs::metadata(&ro).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(&ro, perms);
        let _ = fs::remove_dir_all(&d);
    }

    fn rendered(rows: &[(&str, bool, u64, u64, bool)], full: bool) -> String {
        let at = |s: u64| UNIX_EPOCH + std::time::Duration::from_secs(s);
        let style = LongStyle::new(full, rows.iter().map(|r| (r.2, Some(at(r.3)), r.1)));
        let mut out = style.header();
        for r in rows {
            write_entry(&mut out, r.0, r.1, r.2, Some(at(r.3)), r.4, true, &style);
        }
        out
    }

    #[test]
    fn long_listing_states_a_shared_date_once_and_pads_to_the_widest_size() {
        // 2021-01-01 00:00:00 UTC = 1_609_459_200
        let out = rendered(
            &[("a.txt", false, 5, 1_609_459_200, false), ("big.bin", false, 123_456, 1_609_459_200 + 3660, false)],
            false,
        );
        assert_eq!(out, "(UTC 2021-01-01)\n     5 00:00 a.txt\n123456 01:01 big.bin\n");
    }

    #[test]
    fn long_listing_keeps_full_dates_when_they_differ() {
        let out = rendered(
            &[("a", false, 1, 1_609_459_200, false), ("b", false, 22, 1_609_459_200 + 86_400, false)],
            false,
        );
        assert_eq!(out, "(times UTC)\n 1 2021-01-01 00:00 a\n22 2021-01-02 00:00 b\n");
    }

    #[test]
    fn long_listing_marks_dirs_exec_and_read_only_and_full_mode_stays_classic() {
        let rows = [
            ("d", true, 0, 1_609_459_200, false),
            ("r.txt", false, 1, 1_609_459_200, true),
            ("t.exe", false, 2, 1_609_459_200, false),
        ];
        let out = rendered(&rows, false);
        assert_eq!(out, "(UTC 2021-01-01 00:00)\n- d/\n1 r.txt [ro]\n2 t.exe*\n");
        let full = rendered(&rows, true);
        assert_eq!(
            full,
            "drwxr-xr-x          0 2021-01-01 00:00 UTC d\n-r--r--r--          1 2021-01-01 00:00 UTC r.txt\n-rwxr-xr-x          2 2021-01-01 00:00 UTC t.exe\n"
        );
    }

    #[test]
    fn long_listing_dir_rows_show_a_dash_and_do_not_widen_the_column() {
        let out = rendered(
            &[("d", true, 4096, 1_609_459_200, false), ("f", false, 10, 1_609_459_200 + 60, false)],
            false,
        );
        assert_eq!(out, "(UTC 2021-01-01)\n - 00:00 d/\n10 00:01 f\n");
        // With the time in the header too, a name that starts with a number still cannot read as a size.
        let out = rendered(&[("2024 notes", true, 0, 1_609_459_200, false), ("f", false, 3, 1_609_459_200, false)], false);
        assert_eq!(out, "(UTC 2021-01-01 00:00)\n- 2024 notes/\n3 f\n");
    }

    #[test]
    fn long_listing_hoists_a_shared_minute_into_the_header() {
        let out = rendered(
            &[("a", false, 7, 1_609_459_200 + 3660, false), ("b", false, 123, 1_609_459_200 + 3660 + 30, false)],
            false,
        );
        assert_eq!(out, "(UTC 2021-01-01 01:01)\n  7 a\n123 b\n");
        // Same minute on different days still needs per-row dates.
        let mixed = rendered(
            &[("a", false, 1, 1_609_459_200, false), ("b", false, 2, 1_609_459_200 + 86_400, false)],
            false,
        );
        assert!(mixed.starts_with("(times UTC)\n"), "{mixed}");
    }

    #[test]
    fn ls_sample_names_dirs_in_the_omitted_range() {
        let d = tmp("lsdirs");
        for i in 0..300 {
            fs::write(d.join(format!("a{i:03}.txt")), "x").unwrap();
            fs::write(d.join(format!("c{i:03}.rs")), "x").unwrap();
        }
        fs::create_dir(d.join("bdir")).unwrap();
        let out = cmd_ls(&[String::from(".")], Some(&d), false).unwrap().stdout;
        assert!(out.contains("dirs inside: bdir ..."), "{out}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn ls_collects_all_before_truncating() {
        let d = tmp("lsbig");
        for i in 0..250 {
            fs::write(d.join(format!("f{i:03}.txt")), "x").unwrap();
        }
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("sub/inside.txt"), "x").unwrap();

        let out = cmd_ls(&[String::from(".")], Some(&d), false).unwrap().stdout;
        assert!(out.starts_with("[qx] 251 entries (1 dirs, 250 files)"));
        assert!(out.contains("f000.txt"));
        assert!(out.contains("f249.txt"));
        assert!(out.contains("more entries"));
        assert!(out.lines().count() < LS_HEADER_THRESHOLD);

        let rec = cmd_ls(
            &[String::from("-R"), String::from(".")],
            Some(&d),
            false,
        )
        .unwrap()
        .stdout;
        assert!(rec.contains("sub:"));
        assert!(rec.contains("inside.txt"));

        let dirs = cmd_ls(
            &[String::from("-d"), String::from("sub")],
            Some(&d),
            false,
        )
        .unwrap()
        .stdout;
        assert_eq!(dirs, "sub\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn text_commands() {
        let d = tmp("text");
        fs::write(d.join("f.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        let arg = vec!["f.txt".to_string()];

        assert_eq!(cmd_wc(&arg, Some(&d)).unwrap().stdout.trim(), "4 4 19 f.txt");
        assert_eq!(
            cmd_head(&arg, Some(&d), false).unwrap().stdout,
            "one\ntwo\nthree\nfour\n"
        );
        assert_eq!(
            cmd_head(
                &[String::from("-n"), String::from("2"), String::from("f.txt")],
                Some(&d),
                false,
            )
                .unwrap()
                .stdout,
            "one\ntwo\n"
        );
        assert_eq!(
            cmd_head(&[String::from("-n2"), String::from("f.txt")], Some(&d), true)
                .unwrap()
                .stdout,
            "three\nfour\n"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tail_reads_backwards_in_chunks() {
        let d = tmp("tail");
        let path = d.join("many.txt");
        let text: String = (0..20_000).map(|i| format!("line{i}\n")).collect();
        fs::write(&path, text).unwrap();
        assert_eq!(
            read_head_tail(&path, 2, true).unwrap().as_deref(),
            Some("line19998\nline19999\n")
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn head_and_tail_decode_utf16_whole_and_decline_a_window_that_is_too_small() {
        let d = tmp("headtail-utf16");
        let path = d.join("u16.txt");
        // What PowerShell 5.1 `>` writes: BOM, UTF-16LE, CRLF.
        let mut bytes = vec![0xFF, 0xFE];
        for u in "one\r\nt\u{e9}w\u{f6}\r\nthree\r\n".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        assert_eq!(read_head_tail(&path, 2, false).unwrap().as_deref(), Some("one\r\nt\u{e9}w\u{f6}\r\n"));
        assert_eq!(read_head_tail(&path, 2, true).unwrap().as_deref(), Some("t\u{e9}w\u{f6}\r\nthree\r\n"));

        // One 40 MiB line: neither end fits the 32 MiB window, so the real tool must answer.
        let big = d.join("big.txt");
        fs::write(&big, vec![b'x'; 40 * 1024 * 1024]).unwrap();
        assert_eq!(read_head_tail(&big, 5, true).unwrap(), None);
        assert_eq!(read_head_tail(&big, 5, false).unwrap(), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mkdir_cp_mv_rm_roundtrip() {
        let d = tmp("mut");
        let mk = vec!["-p".to_string(), "a/b".to_string()];
        assert_eq!(cmd_mkdir(&mk, Some(&d)).unwrap().code, 0);

        fs::write(d.join("a/b/x.txt"), "x").unwrap();
        let cp = vec!["-r".to_string(), "a/b".to_string(), "c".to_string()];
        assert_eq!(cmd_cp(&cp, Some(&d)).unwrap().code, 0);
        assert!(d.join("c/x.txt").exists());

        let mv = vec!["c".to_string(), "moved".to_string()];
        assert_eq!(cmd_mv(&mv, Some(&d)).unwrap().code, 0);
        assert!(d.join("moved/x.txt").exists());

        let rm = vec!["-rf".to_string(), "a".to_string(), "moved".to_string()];
        assert_eq!(cmd_rm(&rm, Some(&d)).unwrap().code, 0);
        assert!(!d.join("a").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mkdir_of_an_existing_folder_fails_with_a_backslash_path_too() {
        let d = tmp("mkdir-exists");
        fs::create_dir_all(d.join("sub")).unwrap();
        for p in ["sub", r".\sub"] {
            let r = cmd_mkdir(&[p.to_string()], Some(&d)).unwrap();
            assert_eq!(r.code, 1, "{p}: {}", r.stderr);
        }
        // A new nested path with a backslash: cmd's mkdir makes the parents and GNU's refuses, so the real one decides.
        assert!(cmd_mkdir(&[r"p\q".to_string()], Some(&d)).is_none());
        assert!(!d.join("p").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rm_refuses_dangerous_paths() {
        let d = tmp("danger");
        assert!(dangerous(Path::new("C:\\"), None));
        assert!(dangerous(Path::new("."), None));
        assert!(!dangerous(&d, None));
        // the directory the call runs in, which is not the process cwd
        assert!(dangerous(&d, Some(&d)));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_move_across_volumes_never_merges_into_or_half_fills_a_target() {
        let root = tmp("mvacross");
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(src.join("a")).unwrap();
        fs::write(src.join("a").join("f.txt"), "new").unwrap();
        // A non-empty target directory: GNU mv refuses; nothing may be overwritten.
        fs::create_dir_all(dst.join("a")).unwrap();
        fs::write(dst.join("a").join("f.txt"), "old").unwrap();
        fs::write(dst.join("a").join("g.txt"), "keep").unwrap();
        assert!(move_across(&src.join("a"), &dst.join("a")).is_err());
        assert_eq!(fs::read_to_string(dst.join("a").join("f.txt")).unwrap(), "old");
        assert!(fs::read_dir(&dst).unwrap().count() == 1, "no temp left behind");
        // An empty target directory is replaced, as GNU mv does.
        fs::remove_dir_all(dst.join("a")).unwrap();
        fs::create_dir(dst.join("a")).unwrap();
        move_across(&src.join("a"), &dst.join("a")).unwrap();
        assert_eq!(fs::read_to_string(dst.join("a").join("f.txt")).unwrap(), "new");
        // A directory never replaces a file, and a file never replaces a directory.
        fs::write(dst.join("file"), "x").unwrap();
        assert!(move_across(&src.join("a"), &dst.join("file")).is_err());
        assert!(move_across(&src.join("a").join("f.txt"), &dst.join("a")).is_err());
        // A file replaces a file.
        fs::write(src.join("one.txt"), "1").unwrap();
        move_across(&src.join("one.txt"), &dst.join("file")).unwrap();
        assert_eq!(fs::read_to_string(dst.join("file")).unwrap(), "1");
        assert!(fs::read_dir(&dst).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("qx-mv")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rm_refuses_the_call_cwd_and_dot_operands() {
        let root = tmp("rmcwd");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join("f"), "x").unwrap();
        fs::write(sub.join("g"), "x").unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        for operand in [
            ".".to_string(),
            format!("{}{sep}.", sub.display()),
            sub.to_string_lossy().into_owned(),
            "..".to_string(),
            // A trailing separator is still `.`/`..` (a failure here only deletes this temp tree).
            "../".to_string(),
            "..\\".to_string(),
            "./".to_string(),
        ] {
            let out = cmd_rm(&["-rf".into(), operand.clone()], Some(&sub)).unwrap();
            assert_eq!(out.code, 1, "{operand}: {}", out.stderr);
            assert!(root.join("f").exists() && sub.join("g").exists(), "{operand} removed files");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn grep_declines_what_it_cannot_answer_exactly() {
        let d = scratch("grep-decline");
        fs::write(d.join("a.txt"), "foo\nbar\n").unwrap();
        // Multiple `-e` patterns OR together; a second `--include` still declines.
        assert_eq!(run("grep", &["-e", "foo", "-e", "bar", "a.txt"], &d).unwrap().stdout, "foo\nbar\n");
        assert!(run("grep", &["-r", "--include=*.rs", "--include=*.txt", "foo", "."], &d).is_none());
        // -R follows links, which the walk never does.
        assert!(run("grep", &["-Rn", "foo", "."], &d).is_none());
        assert!(run("grep", &["--dereference-recursive", "foo", "."], &d).is_none());
        // A walk cut short (here: deeper than the walk goes) is not an answer.
        let mut deep = d.join("deep");
        for _ in 0..66 {
            deep = deep.join("d");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("x.txt"), "needle\n").unwrap();
        assert!(run("grep", &["-rn", "needle", "deep"], &d).is_none());
        // `-F` splits on newlines too; `always` colours; a NUL past the first block, or bytes
        // that are not UTF-8, make GNU say "Binary file".
        assert!(run("grep", &["-F", "foo\nbar", "a.txt"], &d).is_none());
        assert!(run("grep", &["--color=always", "foo", "a.txt"], &d).is_none());
        assert_eq!(run("grep", &["--color=auto", "foo", "a.txt"], &d).unwrap().stdout, "foo\n");
        fs::write(d.join("nul.txt"), format!("{}a\0b\nfoo\n", "foo x\n".repeat(2000))).unwrap();
        assert!(run("grep", &["foo", "nul.txt"], &d).is_none());
        fs::write(d.join("l1.txt"), b"caf\xe9 foo\n").unwrap();
        assert!(run("grep", &["foo", "l1.txt"], &d).is_none());
        // An MSYS path is not the Windows path qx would read.
        assert!(run("grep", &["foo", "/tmp/a.txt"], &d).is_none());
        // `--include` filters the files named on the line as well.
        let r = run("grep", &["--include=*.rs", "foo", "a.txt"], &d).unwrap();
        assert_eq!((r.code, r.stdout.as_str()), (1, ""));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn grep_takes_flags_after_the_pattern_and_skips_binary_misses() {
        let d = scratch("grep-late");
        fs::create_dir(d.join("src")).unwrap();
        fs::write(d.join("src/a.txt"), "Foo /api/users\nbar\n").unwrap();
        fs::write(d.join("src/blob.bin"), b"\x00\x01\xffzzz").unwrap();
        let out = |args: &[&str]| run("grep", args, &d).map(|o| (o.code, o.stdout));
        // Options after the pattern and operands, as GNU permutes them.
        assert_eq!(out(&["-rn", "foo", "src", "-i"]), Some((0, "src/a.txt:1:Foo /api/users\n".into())));
        // A pattern with a leading slash is text, an operand with one is a path qx cannot place.
        assert_eq!(out(&["-r", "/api/users", "src"]), Some((0, "src/a.txt:Foo /api/users\n".into())));
        assert!(out(&["-r", "api", "/src"]).is_none());
        // A binary file without the needle is a plain miss; with it, or under -v, the real tool answers.
        assert_eq!(out(&["-rc", "bar", "src"]), Some((0, "src/a.txt:1\nsrc/blob.bin:0\n".into())));
        assert!(out(&["-r", "zzz", "src"]).is_none());
        assert!(out(&["-rv", "bar", "src"]).is_none());
        assert!(out(&["-r", "é", "src"]).is_none());
        // A bad second operand declines before anything is walked.
        assert!(out(&["-r", "bar", "src", "missing"]).is_none());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn grep_context_groups_and_flags_follow_gnu() {
        let d = scratch("grep-ctx");
        fs::write(d.join("a.txt"), "alpha\nbeta\nalpha gamma\n").unwrap();
        fs::write(d.join("b.rs"), "let alpha = 1;\nlet gamma = 2;\n").unwrap();
        let out = |args: &[&str]| {
            let o = run("grep", args, &d).expect("built-in declined");
            (o.code, o.stdout)
        };
        // Any context option, even 0, separates non-adjacent groups, and groups of different files.
        assert_eq!(out(&["-0", "alpha", "a.txt"]), (0, "alpha\n--\nalpha gamma\n".into()));
        assert_eq!(
            out(&["-A1", "alpha", "a.txt", "b.rs"]),
            (0, "a.txt:alpha\na.txt-beta\na.txt:alpha gamma\n--\nb.rs:let alpha = 1;\nb.rs-let gamma = 2;\n".into())
        );
        // An explicit -B/-A wins over -C.
        assert_eq!(out(&["-C1", "-B0", "gamma", "a.txt"]), (0, "alpha gamma\n".into()));
        // -q prints nothing, counts included.
        assert_eq!(out(&["-qc", "nope", "a.txt"]), (1, String::new()));
        assert_eq!(out(&["-qc", "alpha", "a.txt"]), (0, String::new()));
        // With no path, -r searches `.` and prints names without a `./` prefix.
        let (code, text) = out(&["-rn", "gamma"]);
        assert!(code == 0 && text.starts_with("a.txt:3:") && !text.contains("./"), "{text}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn cp_r_dot_merges_the_contents_into_an_existing_dir() {
        let d = scratch("cpdot");
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("dst")).unwrap();
        fs::write(d.join("src").join("a.txt"), "a").unwrap();
        let out = run("cp", &["-r", "src/.", "dst"], &d).unwrap();
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(d.join("dst").join("a.txt").exists(), "contents not merged");
        assert!(!d.join("dst").join("src").exists(), "nested one level too deep");
        // a plain directory operand still nests under the destination
        let out = run("cp", &["-r", "src", "dst"], &d).unwrap();
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(d.join("dst").join("src").join("a.txt").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn misc_builtins() {
        assert_eq!(
            try_exec("seq", &[String::from("3")], None, &[]).unwrap().stdout,
            "1\n2\n3\n"
        );
        let stepped = vec![
            String::from("1"),
            String::from("2"),
            String::from("5"),
        ];
        assert_eq!(
            try_exec("seq", &stepped, None, &[]).unwrap().stdout,
            "1\n3\n5\n"
        );
        assert!(!try_exec("hostname", &[], None, &[]).unwrap().stdout.trim().is_empty());
        let me = try_exec("whoami", &[], None, &[]).unwrap().stdout;
        // whoami.exe prints `host\user` in lower case; scripts compare that string.
        assert!(!me.trim().is_empty());
        assert_eq!(me, me.to_lowercase());
        let rp = try_exec("realpath", &[String::from(".")], None, &[]).unwrap();
        assert_eq!(rp.code, 0);
        assert!(rp.stdout.trim().len() > 1);
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qx-bi-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(name: &str, args: &[&str], cwd: &Path) -> Option<BuiltinOut> {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        try_exec(name, &a, Some(cwd), &[])
    }

    #[test]
    fn rm_double_dash_ends_options() {
        let d = scratch("rm-dashdash");
        fs::create_dir_all(d.join("victim")).unwrap();
        fs::write(d.join("victim/keep.txt"), "x").unwrap();
        let o = run("rm", &["--", "-r", "victim"], &d).unwrap();
        assert_eq!(o.code, 1, "{}", o.stderr);
        assert!(d.join("victim/keep.txt").is_file());
        fs::write(d.join("-r"), "x").unwrap();
        assert_eq!(run("rm", &["--", "-r"], &d).unwrap().code, 0);
        assert!(!d.join("-r").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn ls_declines_flags_it_does_not_render_and_reports_walk_errors() {
        let d = scratch("ls-flags");
        fs::create_dir_all(d.join("zdir")).unwrap();
        fs::write(d.join("a.txt"), "x").unwrap();
        assert!(run("ls", &["--group-directories-first"], &d).is_none());
        assert!(run("ls", &["--color=always"], &d).is_none());
        assert!(run("ls", &["--color=never"], &d).is_some());
        let opts = LsOpts {
            full: false,
            all: false,
            long: false,
            recursive: true,
            reverse: false,
            dirs_as_files: false,
            sort: LsSort::Name,
        };
        let mut walk = LsWalk { shown: 0, limit: usize::MAX, capped: false, depth_capped: false, err: String::new() };
        let mut out = String::new();
        assert!(list_recursive(&d.join("gone"), "gone", &opts, &mut out, &mut walk, 0).is_some());
        assert!(out.is_empty(), "{out}");
        assert!(walk.err.contains("gone"), "{}", walk.err);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn text_builtins_keep_line_terminators_byte_exact() {
        let d = scratch("terminators");
        fs::write(d.join("crlf.txt"), "a\r\nb\r\nc").unwrap();
        fs::write(d.join("nonl.txt"), "abc").unwrap();
        let out = |name: &str, args: &[&str]| run(name, args, &d).expect("built-in declined").stdout;
        assert_eq!(out("cat", &["nonl.txt"]), "abc");
        assert_eq!(out("cat", &["nonl.txt", "nonl.txt"]), "abcabc");
        assert_eq!(out("cat", &["-n", "crlf.txt"]), "     1\ta\r\n     2\tb\r\n     3\tc");
        assert_eq!(out("head", &["-n", "1", "crlf.txt"]), "a\r\n");
        assert_eq!(out("head", &["-n", "5", "crlf.txt"]), "a\r\nb\r\nc");
        assert_eq!(out("tail", &["-n", "2", "crlf.txt"]), "b\r\nc");
        assert_eq!(out("grep", &["b", "crlf.txt"]), "b\r\n");
        assert_eq!(out("grep", &["-i", "B", "crlf.txt"]), "b\r\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn wc_words_split_on_vertical_tab_and_decline_non_ascii() {
        let d = scratch("wc-words");
        fs::write(d.join("vt.txt"), "a\x0bb\n").unwrap();
        fs::write(d.join("nbsp.txt"), "a\u{a0}b\n").unwrap();
        assert_eq!(run("wc", &["-w", "vt.txt"], &d).unwrap().stdout, "2 vt.txt\n");
        // GNU splits words on U+00A0 in a UTF-8 locale; the byte scan cannot, so the real wc answers.
        assert!(run("wc", &["-w", "nbsp.txt"], &d).is_none());
        assert!(run("wc", &["nbsp.txt"], &d).is_none());
        assert_eq!(run("wc", &["-l", "nbsp.txt"], &d).unwrap().stdout, "1 nbsp.txt\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mkdir_touch_and_cp_match_the_tools_they_stand_in_for() {
        let d = scratch("mkdir-touch-cp");
        // cmd's mkdir makes the parents of a `\` path and GNU's does not: the real one decides.
        assert!(run("mkdir", &[r"p\q\r"], &d).is_none());
        assert_eq!(run("mkdir", &["-p", "p/q/r"], &d).unwrap().code, 0);
        assert!(d.join("p/q/r").is_dir());
        assert_eq!(run("mkdir", &["x/y"], &d).unwrap().code, 1); // GNU without -p does not
        assert!(run("touch", &["p"], &d).is_none()); // a folder goes to the real touch
        fs::write(d.join("f1"), "x").unwrap();
        let o = run("cp", &["-r", "p", "f1"], &d).unwrap();
        assert_eq!(o.code, 1);
        assert!(o.stderr.contains("cannot overwrite non-directory"), "{}", o.stderr);
        assert_eq!(fs::read_to_string(d.join("f1")).unwrap(), "x");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tail_from_line_and_cmd_switches_and_msys_paths_go_to_the_real_tool() {
        let d = scratch("fallback");
        fs::write(d.join("f.txt"), "a\nb\nc\n").unwrap();
        assert!(run("tail", &["-n", "+2", "f.txt"], &d).is_none());
        assert!(run("tail", &["-n+2", "f.txt"], &d).is_none());
        assert_eq!(run("tail", &["-n", "2", "f.txt"], &d).unwrap().stdout, "b\nc\n");
        for (n, a) in [("dir", "/b"), ("copy", "/y"), ("move", "/y"), ("del", "/q"), ("ls", "/tmp/x"), ("cat", "/tmp/x")] {
            assert!(run(n, &[a], &d).is_none(), "{n} {a}");
        }
        assert_eq!(run("echo", &["/b"], &d).unwrap().stdout, "/b\n");
        assert!(run("echo", &["-e", "a\\nb"], &d).is_none());
    }

    #[test]
    fn head_c_reads_a_byte_window_and_declines_what_it_cannot_say() {
        let d = scratch("bytes");
        fs::write(d.join("f.txt"), "abcdefghij\n").unwrap();
        assert_eq!(run("head", &["-c", "4", "f.txt"], &d).unwrap().stdout, "abcd");
        assert_eq!(run("head", &["-c4", "f.txt"], &d).unwrap().stdout, "abcd");
        assert_eq!(run("head", &["--bytes=3", "f.txt"], &d).unwrap().stdout, "abc");
        assert_eq!(run("tail", &["-c", "4", "f.txt"], &d).unwrap().stdout, "hij\n");
        assert_eq!(run("tail", &["-c", "0", "f.txt"], &d).unwrap().stdout, "");
        // The last window flag on the line wins, as in GNU.
        assert_eq!(run("head", &["-n", "2", "-c", "2", "f.txt"], &d).unwrap().stdout, "ab");
        assert_eq!(run("head", &["-c", "2", "-n", "2", "f.txt"], &d).unwrap().stdout, "abcdefghij\n");
        // Byte counts qx would have to guess at, and windows it cannot render, run for real.
        assert!(run("head", &["-c", "4k", "f.txt"], &d).is_none());
        assert!(run("head", &["-c", "-4", "f.txt"], &d).is_none());
        fs::write(d.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        assert!(run("head", &["-c", "2", "bin.dat"], &d).is_none());
        fs::write(d.join("latin1.dat"), [b'h', 0xFF, 0xFE]).unwrap();
        assert!(run("head", &["-c", "3", "latin1.dat"], &d).is_none());
        // GNU head opens the file even to print nothing of it; tail does not.
        assert_ne!(run("head", &["-c", "0", "nofile"], &d).unwrap().code, 0);
        assert_ne!(run("head", &["-n", "0", "nofile"], &d).unwrap().code, 0);
        assert_eq!(run("tail", &["-c", "0", "nofile"], &d).unwrap().code, 0);
    }

    #[test]
    fn small_emulation_gaps_fall_back() {
        let d = scratch("gaps");
        fs::write(d.join("f.txt"), "a\nb\n").unwrap();
        assert!(run("basename", &["f.txt", ".txt"], &d).is_none());
        assert_eq!(run("basename", &["f.txt"], &d).unwrap().stdout, "f.txt\n");
        assert!(run("ls", &["-lh"], &d).is_none());
        assert!(run("sleep", &["120"], &d).is_none());
        assert!(run("where", &["git"], &d).is_none());
        fs::write(d.join("ro.txt"), "x").unwrap();
        let mut perm = fs::metadata(d.join("ro.txt")).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(d.join("ro.txt"), perm).unwrap();
        assert!(run("touch", &["ro.txt"], &d).is_none());
        assert!(run("touch", &["new.txt"], &d).is_some() && d.join("new.txt").is_file());
    }

    #[test]
    fn wc_names_the_file_and_seq_keeps_the_operands_precision() {
        let d = scratch("wc");
        fs::write(d.join("f.txt"), "a b\nc\n").unwrap();
        assert_eq!(run("wc", &["-l", "f.txt"], &d).unwrap().stdout, "2 f.txt\n");
        assert_eq!(run("seq", &["0.1", "0.1", "0.5"], &d).unwrap().stdout, "0.1\n0.2\n0.3\n0.4\n0.5\n");
        assert_eq!(run("seq", &["3"], &d).unwrap().stdout, "1\n2\n3\n");
        assert!(run("seq", &["1e3"], &d).is_none());
    }

    #[test]
    fn missing_targets_are_errors_not_invented() {
        let d = scratch("missing");
        fs::write(d.join("f.txt"), "x").unwrap();
        let ls = run("ls", &["-R", "nope"], &d).unwrap();
        assert_eq!(ls.code, 1, "{}", ls.stderr);
        let cp = run("cp", &["f.txt", "nodir/x"], &d).unwrap();
        assert_eq!(cp.code, 1);
        assert!(!d.join("nodir").exists());
        fs::create_dir_all(d.join("t")).unwrap();
        assert_eq!(run("cp", &["f.txt", "t"], &d).unwrap().code, 0);
        assert!(d.join("t/f.txt").is_file());
        assert_eq!(run("cp", &["-r", "t", "t2"], &d).unwrap().code, 0);
        assert!(d.join("t2/f.txt").is_file());
        assert_eq!(run("cp", &["-r", "t", "no/t3"], &d).unwrap().code, 1);
    }

    #[test]
    fn rm_f_removes_a_dangling_link_and_cp_r_leaves_linked_trees_alone() {
        let d = scratch("links");
        fs::create_dir_all(d.join("tree/sub")).unwrap();
        fs::write(d.join("target.txt"), "x").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_file;
            if symlink_file(d.join("target.txt"), d.join("link.txt")).is_ok() {
                fs::remove_file(d.join("target.txt")).unwrap();
                assert_eq!(run("rm", &["-f", "link.txt"], &d).unwrap().code, 0);
                assert!(fs::symlink_metadata(d.join("link.txt")).is_err());
            }
        }
        assert!(!has_link(&d.join("tree"), 0));
        // A file link is copied as a link by GNU `cp -r` and listed as one by `ls -l`; the builtins
        // would show or copy its target, so both leave it to the real tool.
        fs::create_dir_all(d.join("ftree")).unwrap();
        fs::write(d.join("ftree/real.txt"), "x").unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(d.join("ftree/real.txt"), d.join("ftree/link.txt")).is_ok() {
            assert!(has_link(&d.join("ftree"), 0));
            assert!(run("cp", &["-r", "ftree", "ftree2"], &d).is_none());
            assert!(!d.join("ftree2").exists());
            assert!(run("ls", &["-l", "ftree"], &d).is_none());
            assert!(run("ls", &["-l", "ftree/link.txt"], &d).is_none());
            assert!(run("ls", &["ftree"], &d).is_some());
        }
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(d.join("tree/sub"), d.join("tree/jump")).is_ok() {
            assert!(has_link(&d.join("tree"), 0));
            assert!(run("cp", &["-r", "tree", "tree2"], &d).is_none());
        }
    }

    /// The built-in has to be indistinguishable from the real grep for every shape it accepts,
    /// so this runs both and compares stdout (sorted: qx emits path order) and the exit code.
    #[test]
    fn grep_matches_the_real_tool_or_declines() {
        let Some(grep) = real_grep() else {
            oracle_missing("no grep.exe next to Git");
            return;
        };
        let d = scratch("grep");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("a.txt"), "alpha\nbeta\nalpha gamma\n").unwrap();
        fs::write(d.join("b.rs"), "let alpha = 1;\nlet gamma = 2;\n").unwrap();
        fs::write(d.join("one.txt"), "x\n").unwrap();
        fs::write(d.join("sub/c.txt"), "alpha\nALPHA\n").unwrap();

        // No binary file yet: a binary match makes the built-in decline (GNU says
        // "Binary file ... matches"), which the recursive cases below must not trip over.
        let taken: Vec<Vec<&str>> = vec![
            vec!["-n", "alpha", "a.txt"],
            vec!["-n", "alpha", "a.txt", "b.rs"],
            vec!["-in", "alpha", "sub/c.txt"],
            vec!["-rn", "alpha", "."],
            vec!["-rn", "alpha", "sub"],
            vec!["-rl", "alpha", "."],
            vec!["-rln", "gamma", "."],
            vec!["-n", "nope", "a.txt"],
            vec!["-rn", "--include=*.rs", "alpha", "."],
            // `-v` must not report the empty line a trailing newline would invent.
            vec!["-vn", "alpha", "a.txt"],
            vec!["-v", "x", "one.txt"],
            vec!["-v", "gamma", "a.txt"],
            vec!["-rlv", "alpha", "."],
            vec!["--invert-match", "alpha", "a.txt"],
            vec!["-q", "alpha", "a.txt"],
            vec!["-q", "nope", "a.txt"],
            vec!["-qv", "alpha", "a.txt"],
            // `-c` prints a count for every searched file, zero included.
            vec!["-c", "alpha", "a.txt"],
            vec!["-c", "nope", "a.txt"],
            vec!["-c", "alpha", "a.txt", "b.rs"],
            vec!["-cv", "alpha", "a.txt"],
            vec!["-rcn", "alpha", "."],
            vec!["-rcl", "alpha", "."],
            vec!["-cl", "alpha", "a.txt", "one.txt"],
            vec!["-e", "alpha", "a.txt"],
            vec!["-ealpha", "a.txt"],
            vec!["-ne", "gamma", "a.txt"],
            vec!["--regexp=beta", "a.txt"],
            // A single file operand is not named, even with -r.
            vec!["-rn", "alpha", "a.txt"],
            // Regex (BRE & ERE), multiple `-e`, `-o`, `-w`, `-h`/`-H`.
            vec!["a.p", "a.txt"],
            vec!["alpha\\|beta", "a.txt"],
            vec!["-E", "alpha|gamma", "a.txt"],
            vec!["-o", "alpha", "a.txt"],
            vec!["-w", "alpha", "a.txt"],
            vec!["-e", "alpha", "-e", "beta", "a.txt"],
            vec!["-h", "alpha", "a.txt", "b.rs"],
            vec!["-H", "alpha", "a.txt"],
        ];
        for case in taken {
            let mine = run("grep", &case, &d).unwrap_or_else(|| panic!("built-in declined {case:?}, a shape it claims"));
            let Some((code, theirs, why)) = real_tool_run(grep, &case, &d) else {
                let _ = fs::remove_dir_all(&d);
                return;
            };
            let mut a: Vec<&str> = mine.stdout.lines().collect();
            let mut b: Vec<&str> = theirs.lines().collect();
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!(a, b, "stdout differs for {case:?} (grep said {why:?})");
            assert_eq!(mine.code, code, "exit differs for {case:?} (grep said {why:?})");
        }

        // Context output is ordered and carries `-`/`--` separators, so compare it byte for byte.
        let ordered: Vec<Vec<&str>> = vec![
            vec!["-A1", "alpha", "a.txt"],
            vec!["-B1", "gamma", "a.txt"],
            vec!["-A1", "-B1", "gamma", "a.txt"],
            vec!["-1", "alpha", "a.txt"],
            vec!["-0", "alpha", "a.txt"],
            vec!["-A0", "alpha", "a.txt"],
            vec!["-B0", "-C1", "gamma", "a.txt"],
            vec!["-C1", "-A0", "gamma", "a.txt"],
            vec!["-nA2", "alpha", "a.txt"],
            vec!["-A1", "alpha", "a.txt", "b.rs"],
            vec!["-A1", "gamma", "a.txt", "b.rs"],
            vec!["-rA1", "alpha", "."],
            vec!["-A1", "nope", "a.txt"],
            vec!["-vA1", "alpha", "a.txt"],
            vec!["-m1", "alpha", "a.txt"],
            vec!["--max-count=1", "alpha", "a.txt"],
            vec!["-m0", "alpha", "a.txt"],
            vec!["-m0", "-c", "alpha", "a.txt"],
            vec!["-m1", "-c", "alpha", "a.txt"],
            vec!["-m1", "-o", "alpha", "a.txt"],
        ];
        for case in ordered {
            let mine = run("grep", &case, &d).unwrap_or_else(|| panic!("built-in declined {case:?}, a context shape it claims"));
            let Some((code, theirs, why)) = real_tool_run(grep, &case, &d) else {
                let _ = fs::remove_dir_all(&d);
                return;
            };
            assert_eq!(mine.stdout, theirs, "stdout differs for {case:?} (grep said {why:?})");
            assert_eq!(mine.code, code, "exit differs for {case:?} (grep said {why:?})");
        }

        // Shapes a literal in-process scan must never guess at.
        fs::write(d.join("bin.dat"), b"alpha\0binary").unwrap();
        let declined: Vec<Vec<&str>> = vec![
            // A directory without -r is an error GNU words better.
            vec!["-cl", "alpha", "."],
            vec!["alpha", "bin.dat"],
            vec![r"\(a\)\1", "a.txt"],
            vec!["[[:alpha:]]", "a.txt"],
            vec!["alpha"],
            vec!["-rn", "alpha", "missing"],
            vec!["-rn", "alpha", "."],
            // `-m` with context differs across GNU grep versions.
            vec!["-m1", "-A2", "alpha", "a.txt"],
            // GNU reads a newline as two patterns.
            vec!["alpha\nbeta", "a.txt"],
        ];
        for case in declined {
            assert!(run("grep", &case, &d).is_none(), "should decline {case:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// The ranges pinned without an oracle, so they are checked where Git's sed cannot start.
    #[test]
    fn sed_prints_line_ranges_without_the_real_tool() {
        let d = scratch("sed-fixed");
        fs::write(d.join("five.txt"), "a\nb\nc\nd\ne\n").unwrap();
        fs::write(d.join("crlf.txt"), "a\r\nb\r\nc\r\n").unwrap();
        fs::write(d.join("nonl.txt"), "x").unwrap();
        fs::write(d.join("big.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
        for (case, want) in [
            (vec!["-n", "2,4p", "five.txt"], "b\nc\nd\n"),
            (vec!["-n", "1,2p", "five.txt", "big.txt"], "a\nb\n"),
            (vec!["-n", "9,10p", "big.txt"], "9\n10\n"),
            // CRLF stays CRLF, as the real sed keeps it.
            (vec!["-n", "2,3p", "crlf.txt"], "b\r\nc\r\n"),
            (vec!["-n", "1p", "nonl.txt"], "x"),
            // GNU sed adds the newline a file lacks once more output follows it.
            (vec!["-n", "1,2p", "nonl.txt", "five.txt"], "x\na\n"),
            (vec!["-n", "1,1p", "nonl.txt", "five.txt"], "x"),
        ] {
            let out = run("sed", &case, &d).expect("built-in declined a range it claims");
            assert_eq!((out.code, out.stdout.as_str()), (0, want), "{case:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// A range at the top of a file past the read cap is answered from a stream that stops at the range.
    #[test]
    fn sed_range_of_a_file_past_the_read_cap_streams_and_stops_early() {
        let d = scratch("sed-large");
        let mut big = b"a\nb\nc\nd\n".to_vec();
        big.resize(READ_CAP as usize + 4096, b'z');
        fs::write(d.join("large.txt"), &big).unwrap();
        let t = std::time::Instant::now();
        let out = run("sed", &["-n", "1,3p", "large.txt"], &d).expect("built-in declined the top of a large file");
        assert_eq!((out.code, out.stdout.as_str()), (0, "a\nb\nc\n"));
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        // A range that needs more than the cap of one line is still the real tool's.
        assert!(run("sed", &["-n", "5p", "large.txt"], &d).is_none());
        let _ = fs::remove_dir_all(&d);
    }

    /// A file past the cap keeps its start and its end: a log's failure is the last line.
    #[test]
    fn cat_of_a_file_past_the_read_cap_keeps_both_ends() {
        let d = scratch("cat-large");
        // Different line lengths put the two cut points at different offsets inside a line.
        for width in [79usize, 97, 1013] {
            let mut big = String::from("first line\n");
            let filler = "x".repeat(width) + "\n";
            while big.len() < READ_CAP as usize + (1 << 20) {
                big.push_str(&filler);
            }
            big.push_str("FAILED: the last line\n");
            fs::write(d.join("large.log"), &big).unwrap();
            let out = run("cat", &["large.log"], &d).expect("cat is a built-in");
            assert_eq!(out.code, 0);
            assert!(out.stdout.starts_with("first line\n"), "start kept (width {width})");
            assert!(out.stdout.ends_with("FAILED: the last line\n"), "end kept (width {width})");
            assert!(out.stdout.contains("bytes omitted"), "the gap is marked (width {width})");
            assert!(out.stdout.len() <= READ_CAP as usize, "{} (width {width})", out.stdout.len());
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn sed_prints_the_range_the_real_tool_prints() {
        let Some(sed) = real_sed() else {
            oracle_missing("no real sed");
            return;
        };
        let d = scratch("sed");
        fs::write(d.join("five.txt"), "a\nb\nc\nd\ne\n").unwrap();
        fs::write(d.join("nonl.txt"), "x").unwrap();
        fs::write(d.join("big.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
        let taken: Vec<Vec<&str>> = vec![
            vec!["-n", "2,4p", "five.txt"],
            vec!["-n", "3p", "five.txt"],
            vec!["-n", "1,99p", "five.txt"],
            vec!["-n", "5,6p", "five.txt"],
            vec!["-n", "1,1p", "five.txt"],
            vec!["-n", "1,2p", "five.txt", "big.txt"],
            vec!["-n", "1p", "nonl.txt"],
            vec!["-n", "1,2p", "nonl.txt", "five.txt"],
            vec!["-n", "9,10p", "big.txt"],
        ];
        for case in taken {
            let mine = run("sed", &case, &d).expect("built-in declined a range it claims");
            // Git's sed is an msys binary that a restricted token cannot start: skip, like grep's oracle.
            let Some((code, theirs, why)) = real_tool_run(sed, &case, &d) else {
                let _ = fs::remove_dir_all(&d);
                return;
            };
            assert_eq!(mine.stdout, theirs, "stdout differs for {case:?} (sed said {why:?})");
            assert_eq!(mine.code, code, "exit differs for {case:?} (sed said {why:?})");
        }
        // Shapes a line-range reader must never guess at.
        let declined: Vec<Vec<&str>> = vec![
            vec!["1,2p", "five.txt"],
            vec!["-n", "$p", "five.txt"],
            vec!["-n", "1,2d", "five.txt"],
            vec!["-E", "-n", "1p", "five.txt"],
            vec!["-n", "1p"],
            vec!["-n", "0,2p", "five.txt"],
            vec!["-n", "3,1p", "five.txt"],
            vec!["-n", "1,2p", "*.txt"],
            vec!["-n", "1,2p", "missing.txt"],
            vec!["-n", "1,2p", "."],
            vec!["-n", "1,2p", "-"],
            vec!["-n", "1,2p", "-i"],
            vec!["-n", "1~2p", "five.txt"],
        ];
        for case in declined {
            assert!(run("sed", &case, &d).is_none(), "built-in took {case:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn sed_on_a_crlf_file_matches_the_end_of_a_line_and_keeps_its_ending() {
        let d = scratch("sed-crlf");
        fs::write(d.join("cr.txt"), "bar foo\r\nfoo bar\r\nfoo").unwrap();
        assert_eq!(run("sed", &["s/foo$/X/", "cr.txt"], &d).unwrap().stdout, "bar X\r\nfoo bar\r\nX");
        run("sed", &["-i", "s/$/;/", "cr.txt"], &d).unwrap();
        assert_eq!(fs::read_to_string(d.join("cr.txt")).unwrap(), "bar foo;\r\nfoo bar;\r\nfoo;");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn patterns_posix_reads_another_way_go_to_the_real_tool() {
        let d = scratch("posix-re");
        fs::write(d.join("t.txt"), "* star\nfoobar\ncategory\n").unwrap();
        // The longest alternative wins, not the first.
        assert!(run("sed", &["-E", "s/foo|foobar/X/", "t.txt"], &d).is_none());
        assert!(run("grep", &["-oE", "cat|category", "t.txt"], &d).is_none());
        assert_eq!(run("grep", &["-oE", "foo|cat", "t.txt"], &d).unwrap().stdout, "foo\ncat\n");
        assert_eq!(run("grep", &["-cE", "cat|category", "t.txt"], &d).unwrap().stdout, "1\n");
        // `^*` is a star at the start of a line.
        assert_eq!(run("grep", &["-c", "^*", "t.txt"], &d).unwrap().stdout, "1\n");
        assert_eq!(run("sed", &["s/^* /- /", "t.txt"], &d).unwrap().stdout, "- star\nfoobar\ncategory\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn sed_subst_and_in_place_match_real_tool_or_decline() {
        let d = scratch("sed-subst");
        fs::write(d.join("a.txt"), "foo 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n").unwrap();
        let cases: Vec<(&[&str], &str)> = vec![
            (&["s/foo/baz/"], "baz 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&["s/foo/baz/g"], "baz 123 baz\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&["s/foo//g"], " 123 \nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&["s|bar|qux|"], "foo 123 foo\nqux 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&[r"s/a\/b/c\/d/"], "foo 123 foo\nbar 456\nFS_NOT_FOUND\" here\nc/d path\n"),
            (&["s/foo/[&]/g"], "[foo] 123 [foo]\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&["s/foo/arr[0/g"], "arr[0 123 arr[0\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&["-E", r"s/.*(FS_[A-Z_]+).*/\1/"], "foo 123 foo\nbar 456\nFS_NOT_FOUND\na/b path\n"),
            (&["s/foo/$&/"], "$foo 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
            (&[r"s/foo/$\&/"], "$& 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        ];
        for (flags, want) in &cases {
            let mut argv: Vec<&str> = flags.to_vec();
            argv.push("a.txt");
            let mine = run("sed", &argv, &d).unwrap_or_else(|| panic!("declined {argv:?}"));
            assert_eq!(mine.code, 0);
            assert_eq!(mine.stdout, *want, "case {argv:?}");
            if let Some(sed) = real_sed() {
                // Pass the script via `-f` so MSYS2's native-argv parser cannot strip backslashes (`\1`, `\/`, `\&`).
                let sp = d.join("script.sed");
                let (opt, script) = if flags[0].starts_with('-') {
                    (Some(flags[0]), flags[1])
                } else {
                    (None, flags[0])
                };
                fs::write(&sp, format!("{script}\n")).unwrap();
                let mut oargv: Vec<&str> = Vec::new();
                if let Some(o) = opt {
                    oargv.push(o);
                }
                oargv.extend(["-f", "script.sed", "a.txt"]);
                if let Some((code, theirs, why)) = real_tool_run(sed, &oargv, &d) {
                    assert_eq!(mine.stdout, theirs, "oracle stdout differs for {argv:?} ({why:?})");
                    assert_eq!(mine.code, code, "oracle exit differs for {argv:?} ({why:?})");
                }
            }
        }
        // In-place substitution writes updated bytes and returns empty stdout.
        let copy = d.join("edit.txt");
        fs::write(&copy, "alpha one\nalpha two\r\n").unwrap();
        let mine = run("sed", &["-i", "s/alpha/omega/g", "edit.txt"], &d).unwrap();
        assert_eq!((mine.code, mine.stdout.as_str()), (0, ""));
        assert_eq!(fs::read_to_string(&copy).unwrap(), "omega one\nomega two\r\n");

        // Filter mode (`sed -E 's/.../'` on stdin).
        let args: Vec<String> = vec!["-E".into(), r"s/.*(FS_[A-Z_]+).*/\1/".into()];
        let f = try_filter("sed", &args, "err FS_STALE\" x\n", &[]).unwrap();
        assert_eq!((f.code, f.stdout.as_str()), (0, "FS_STALE\n"));

        // Declined forms (backup suffix, extra flags, bad backref, unknown escape, address).
        for bad in [
            vec!["-i.bak", "s/a/b/", "a.txt"],
            vec!["-n", "s/a/b/p", "a.txt"],
            vec!["2s/a/b/", "a.txt"],
            vec!["s/a/\\1/", "a.txt"],
            vec!["s/a/\\U&/", "a.txt"],
            vec!["s/a/b/i", "a.txt"],
            vec!["s/a/b/", "missing.txt"],
            vec![r"s|a\|b|X|", "a.txt"],
            vec![r"s+a\+b+X+", "a.txt"],
            vec!["s/foo/[a/b]/", "a.txt"],
            vec!["s[foo[bar[", "a.txt"],
        ] {
            assert!(run("sed", &bad, &d).is_none(), "should decline {bad:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// CI sets QX_REQUIRE_ORACLE=1: there a missing oracle is a failure, not a silent pass.
    fn oracle_missing(why: &str) {
        assert!(std::env::var("QX_REQUIRE_ORACLE").ok().as_deref() != Some("1"), "oracle required: {why}");
        eprintln!("skipped: {why}");
    }

    fn real_grep() -> Option<&'static str> {
        [
            r"C:\Program Files\Git\usr\bin\grep.exe",
            r"C:\Program Files\Git\bin\grep.exe",
        ]
        .into_iter()
        .find(|p| Path::new(p).exists())
    }

    fn real_sed() -> Option<&'static str> {
        [
            r"C:\Program Files\Git\usr\bin\sed.exe",
            r"C:\Program Files\Git\bin\sed.exe",
        ]
        .into_iter()
        .find(|p| Path::new(p).exists())
    }

    /// Git's grep is an msys binary, and under four real-time scanners it sometimes fails to
    /// start at all (`NtCreateDirectoryObject ... 0xC0000022`). Retry with a short backoff,
    /// then report the oracle as unavailable rather than blaming the built-in for it.
    fn real_tool_run(exe: &str, args: &[&str], cwd: &Path) -> Option<(i32, String, String)> {
        let mut last = (0, String::new(), String::new());
        for attempt in 0..3 {
            let out = std::process::Command::new(exe)
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("real tool");
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let flake = stdout.is_empty()
                && ["fatal error", "ntcreatedirectoryobject", "msys"]
                    .iter()
                    .any(|m| stderr.to_ascii_lowercase().contains(m));
            last = (out.status.code().unwrap_or(-1), stdout, stderr);
            if !flake {
                return Some(last);
            }
            std::thread::sleep(std::time::Duration::from_millis(50 * (attempt + 1) as u64));
        }
        oracle_missing(&format!("the real tool could not start here ({})", last.2.trim()));
        None
    }

    #[test]
    fn powershell_cmdlets_run_as_their_posix_twins() {
        let (n, a) = ps_cmdlet("get-content", &["-Path".into(), "f.txt".into(), "-TotalCount".into(), "3".into()]).unwrap();
        assert_eq!((n, a), ("head", vec!["-n".to_string(), "3".into(), "f.txt".into()]));
        assert_eq!(ps_cmdlet("get-content", &["f".into()]).unwrap().0, "cat");
        assert!(ps_cmdlet("get-content", &["f".into(), "-Encoding".into(), "UTF8".into()]).is_none());
        assert_eq!(ps_cmdlet("start-sleep", &["-Milliseconds".into(), "500".into()]).unwrap().1, vec!["0.5".to_string()]);
        assert!(ps_cmdlet("start-sleep", &["-Foo".into()]).is_none());
        let here = Path::new(".");
        assert_eq!(try_exec("Test-Path", &["Cargo.toml".into()], Some(here), &[]).unwrap().stdout, "True\n");
        assert_eq!(try_exec("test-path", &["nope".into(), "-PathType".into(), "Leaf".into()], Some(here), &[]).unwrap().stdout, "False\n");
        // Provider paths belong to the real PowerShell.
        for (p, a) in [("test-path", "env:PATH"), ("ls", "env:"), ("cat", "HKCU:\\Software"), ("Get-Content", "env:PATH")] {
            assert!(try_exec(p, &[a.into()], Some(here), &[]).is_none(), "{p} {a}");
        }
        assert!(try_exec("ls", &[here.to_string_lossy().into_owned()], Some(here), &[]).is_some());
        assert_eq!(try_exec("Write-Output", &["a".into(), "b".into()], None, &[]).unwrap().stdout, "a\nb\n");
        assert!(try_exec("Write-Host", &["-NoNewline".into(), "a".into()], None, &[]).is_none());
    }

    #[test]
    fn remove_item_cmdlet_matches_powershell_semantics_in_process() {
        let d = scratch("ps-remove-item");
        let run_ri = |prog: &str, args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_exec(prog, &a, Some(&d), &[])
        };
        for (name, prog, args) in [
            ("a.txt", "Remove-Item", vec!["a.txt"]),
            ("b.txt", "ri", vec!["-Path", "b.txt"]),
            ("c.txt", "Remove-Item", vec!["-LiteralPath", "c.txt"]),
        ] {
            fs::write(d.join(name), "x\n").unwrap();
            let o = run_ri(prog, &args).expect(name);
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty() && !d.join(name).exists(), "{name}");
        }
        let ro = d.join("ro.txt");
        fs::write(&ro, "ro\n").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();
        let o = run_ri("Remove-Item", &["-Force", "ro.txt"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!ro.exists());

        let miss = run_ri("Remove-Item", &["-Force", "missing.txt"]).unwrap();
        assert_eq!(miss.code, 1);
        assert!(!miss.stderr.is_empty());

        for ea in ["-ErrorAction", "-ea"] {
            for act in ["SilentlyContinue", "Ignore"] {
                let o = run_ri("Remove-Item", &["-Recurse", "-Force", ea, act, "missing_dir"]).unwrap();
                assert_eq!(o.code, 0, "{}", o.stderr);
                assert!(o.stdout.is_empty() && o.stderr.is_empty());
            }
        }

        let nested = d.join("tree").join("sub");
        fs::create_dir_all(&nested).unwrap();
        let nro = nested.join("deep.txt");
        fs::write(&nro, "deep\n").unwrap();
        let mut perms = fs::metadata(&nro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&nro, perms).unwrap();
        let o = run_ri("Remove-Item", &["-Recurse", "-Force", "tree"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!d.join("tree").exists());

        let empty_dir = d.join("empty_dir");
        fs::create_dir(&empty_dir).unwrap();
        let o = run_ri("Remove-Item", &["empty_dir"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!empty_dir.exists());

        let nonempty = d.join("nonempty");
        fs::create_dir(&nonempty).unwrap();
        fs::write(nonempty.join("f.txt"), "1").unwrap();
        assert!(run_ri("Remove-Item", &["nonempty"]).is_none());

        for decline in [
            vec!["-WhatIf", "a.txt"],
            vec!["-Confirm", "a.txt"],
            vec!["-Include", "*.txt", "."],
            vec!["*.tmp"],
            vec!["[a].txt"],
            vec!["a.txt,b.txt"],
            vec!["env:PATH"],
            vec![r"HKCU:\Software"],
            vec!["-ErrorAction", "Stop", "missing.txt"],
        ] {
            assert!(run_ri("Remove-Item", &decline).is_none(), "expected None for {decline:?}");
        }

        let dot = run_ri("Remove-Item", &["."]).unwrap();
        assert_eq!(dot.code, 1);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_item_cmdlet_matches_powershell_semantics_in_process() {
        let d = scratch("ps-copy-item");
        let run_ci = |prog: &str, args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_exec(prog, &a, Some(&d), &[])
        };
        let src = d.join("a.txt");
        fs::write(&src, "hello\n").unwrap();

        for (dst_name, prog, args) in [
            ("b.txt", "Copy-Item", vec!["a.txt", "b.txt"]),
            ("c.txt", "cpi", vec!["-Path", "a.txt", "-Destination", "c.txt"]),
            ("d.txt", "Copy-Item", vec!["-LiteralPath", "a.txt", "-Dest", "d.txt"]),
            ("e.txt", "Copy-Item", vec!["-Destination", "e.txt", "a.txt"]),
            ("f.txt", "Copy-Item", vec!["-Path:a.txt", "-Destination:f.txt"]),
        ] {
            let o = run_ci(prog, &args).expect(dst_name);
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty());
            assert_eq!(fs::read_to_string(d.join(dst_name)).unwrap(), "hello\n");
        }

        // Overwrites existing writable destination without -Force.
        let wr = d.join("writable.txt");
        fs::write(&wr, "old\n").unwrap();
        let o = run_ci("Copy-Item", &["a.txt", "writable.txt"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read_to_string(&wr).unwrap(), "hello\n");

        // Refuses read-only destination without -Force; succeeds with -Force.
        let ro = d.join("ro.txt");
        fs::write(&ro, "old-ro\n").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();
        let fail_ro = run_ci("Copy-Item", &["a.txt", "ro.txt"]).unwrap();
        assert_eq!(fail_ro.code, 1);
        assert_eq!(fs::read_to_string(&ro).unwrap(), "old-ro\n");
        let ok_ro = run_ci("Copy-Item", &["-Force", "a.txt", "ro.txt"]).unwrap();
        assert_eq!(ok_ro.code, 0, "{}", ok_ro.stderr);
        assert!(ok_ro.stdout.is_empty());
        assert_eq!(fs::read_to_string(&ro).unwrap(), "hello\n");

        // File copied into existing directory keeps source file name.
        let sub = d.join("sub");
        fs::create_dir(&sub).unwrap();
        let o = run_ci("Copy-Item", &["a.txt", "sub"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read_to_string(sub.join("a.txt")).unwrap(), "hello\n");

        // Missing source fails by default, succeeds quietly on SilentlyContinue / Ignore.
        let miss = run_ci("Copy-Item", &["missing.txt", "out.txt"]).unwrap();
        assert_eq!(miss.code, 1);
        assert!(!miss.stderr.is_empty());
        for ea in [
            vec!["-ErrorAction", "SilentlyContinue", "missing.txt", "out.txt"],
            vec!["-ea", "Ignore", "missing.txt", "out.txt"],
            vec!["-ea:SilentlyContinue", "missing.txt", "out.txt"],
        ] {
            let o = run_ci("Copy-Item", &ea).unwrap();
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty() && o.stderr.is_empty());
        }

        // Recursive directory copies: new dest vs existing dest, plus -Force over read-only tree file.
        let nested = d.join("tree").join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("deep.txt"), "new-tree\n").unwrap();
        let o = run_ci("Copy-Item", &["-Recurse", "tree", "dst_new"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read_to_string(d.join("dst_new").join("sub").join("deep.txt")).unwrap(), "new-tree\n");

        let existing = d.join("existing_dir");
        fs::create_dir(&existing).unwrap();
        let o = run_ci("Copy-Item", &["-Recurse", "tree", "existing_dir"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        let copied_deep = existing.join("tree").join("sub").join("deep.txt");
        assert_eq!(fs::read_to_string(&copied_deep).unwrap(), "new-tree\n");

        clear_readonly(&copied_deep);
        fs::write(&copied_deep, "stale-ro\n").unwrap();
        let mut perms = fs::metadata(&copied_deep).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&copied_deep, perms).unwrap();
        let o = run_ci("Copy-Item", &["-Recurse", "-Force", "tree", "existing_dir"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read_to_string(&copied_deep).unwrap(), "new-tree\n");

        // Self-copy and missing parent refuse cleanly.
        assert_eq!(run_ci("Copy-Item", &["a.txt", "a.txt"]).unwrap().code, 1);
        assert_eq!(run_ci("Copy-Item", &["-Recurse", "tree", "tree/inside"]).unwrap().code, 1);
        assert_eq!(run_ci("Copy-Item", &["-Force", "a.txt", "nodir/x.txt"]).unwrap().code, 1);

        for decline in [
            vec!["tree", "dst_norec"],
            vec!["a.txt"],
            vec!["-PassThru", "a.txt", "b.txt"],
            vec!["-WhatIf", "a.txt", "b.txt"],
            vec!["-Confirm", "a.txt", "b.txt"],
            vec!["-Filter", "*.txt", "tree", "dst"],
            vec!["-Include", "*.txt", "tree", "dst"],
            vec!["-ErrorAction", "Stop", "missing.txt", "b.txt"],
            vec!["*.txt", "dst"],
            vec!["[a].txt", "dst"],
            vec!["a.txt,b.txt", "dst"],
            vec!["env:PATH", "dst"],
            vec!["-Path:env:PATH", "dst"],
            vec![r"HKCU:\Software", "dst"],
            vec!["-Recurse", ".", "dst"],
            vec!["-Path:/tmp/a", "dst"],
        ] {
            assert!(run_ci("Copy-Item", &decline).is_none(), "expected None for {decline:?}");
        }

        clear_readonly(&ro);
        clear_readonly(&copied_deep);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn move_item_cmdlet_matches_powershell_semantics_in_process() {
        let d = scratch("ps-move-item");
        let run_mi = |prog: &str, args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_exec(prog, &a, Some(&d), &[])
        };
        fs::write(d.join("a.txt"), "hello-mv\n").unwrap();

        for (from, to, prog, args) in [
            ("a.txt", "b.txt", "Move-Item", vec!["a.txt", "b.txt"]),
            ("b.txt", "c.txt", "mi", vec!["-Path", "b.txt", "-Destination", "c.txt"]),
            ("c.txt", "d.txt", "Move-Item", vec!["-LiteralPath", "c.txt", "-Dest", "d.txt"]),
            ("d.txt", "e.txt", "Move-Item", vec!["-Destination", "e.txt", "d.txt"]),
            ("e.txt", "f.txt", "Move-Item", vec!["-Path:e.txt", "-Destination:f.txt"]),
        ] {
            let o = run_mi(prog, &args).expect(to);
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty());
            assert!(!d.join(from).exists(), "{from} should be gone");
            assert_eq!(fs::read_to_string(d.join(to)).unwrap(), "hello-mv\n");
        }

        // Refuses to overwrite existing writable destination unless -Force is set.
        fs::write(d.join("a1.txt"), "new-a1\n").unwrap();
        fs::write(d.join("b1.txt"), "old-b1\n").unwrap();
        let deny_wr = run_mi("Move-Item", &["a1.txt", "b1.txt"]).unwrap();
        assert_eq!(deny_wr.code, 1);
        assert!(d.join("a1.txt").exists());
        assert_eq!(fs::read_to_string(d.join("b1.txt")).unwrap(), "old-b1\n");
        let ok_wr = run_mi("Move-Item", &["-Force", "a1.txt", "b1.txt"]).unwrap();
        assert_eq!(ok_wr.code, 0, "{}", ok_wr.stderr);
        assert!(ok_wr.stdout.is_empty() && !d.join("a1.txt").exists());
        assert_eq!(fs::read_to_string(d.join("b1.txt")).unwrap(), "new-a1\n");

        // Refuses read-only destination without -Force; succeeds with -Force.
        fs::write(d.join("a2.txt"), "new-a2\n").unwrap();
        let ro = d.join("ro.txt");
        fs::write(&ro, "old-ro\n").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();
        let deny_ro = run_mi("Move-Item", &["a2.txt", "ro.txt"]).unwrap();
        assert_eq!(deny_ro.code, 1);
        assert!(d.join("a2.txt").exists());
        assert_eq!(fs::read_to_string(&ro).unwrap(), "old-ro\n");
        let ok_ro = run_mi("Move-Item", &["-Force", "a2.txt", "ro.txt"]).unwrap();
        assert_eq!(ok_ro.code, 0, "{}", ok_ro.stderr);
        assert!(ok_ro.stdout.is_empty() && !d.join("a2.txt").exists());
        assert_eq!(fs::read_to_string(&ro).unwrap(), "new-a2\n");

        // Case-rename succeeds without -Force.
        fs::write(d.join("Foo.txt"), "case\n").unwrap();
        let o = run_mi("Move-Item", &["Foo.txt", "foo.txt"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read_to_string(d.join("foo.txt")).unwrap(), "case\n");

        // File into existing directory.
        let sub = d.join("sub");
        fs::create_dir(&sub).unwrap();
        let o = run_mi("Move-Item", &["f.txt", "sub"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!d.join("f.txt").exists());
        assert_eq!(fs::read_to_string(sub.join("f.txt")).unwrap(), "hello-mv\n");

        // Directory to new path and into existing directory, plus self-move refusal.
        let nested = d.join("tree").join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("deep.txt"), "tree-mv\n").unwrap();
        let o = run_mi("Move-Item", &["tree", "moved_tree"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!d.join("tree").exists());
        assert_eq!(fs::read_to_string(d.join("moved_tree").join("sub").join("deep.txt")).unwrap(), "tree-mv\n");

        let existing = d.join("existing_dir");
        fs::create_dir(&existing).unwrap();
        let o = run_mi("Move-Item", &["moved_tree", "existing_dir"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!d.join("moved_tree").exists());
        assert_eq!(
            fs::read_to_string(existing.join("moved_tree").join("sub").join("deep.txt")).unwrap(),
            "tree-mv\n"
        );
        assert_eq!(run_mi("Move-Item", &["existing_dir", "existing_dir/inside"]).unwrap().code, 1);

        // Missing parent fails even with -Force; missing source obeys -ErrorAction.
        fs::write(d.join("keep.txt"), "k\n").unwrap();
        assert_eq!(run_mi("Move-Item", &["-Force", "keep.txt", "nodir/x.txt"]).unwrap().code, 1);
        assert!(d.join("keep.txt").exists());
        let miss = run_mi("Move-Item", &["missing.txt", "out.txt"]).unwrap();
        assert_eq!(miss.code, 1);
        assert!(!miss.stderr.is_empty());
        for ea in [
            vec!["-ErrorAction", "SilentlyContinue", "missing.txt", "out.txt"],
            vec!["-ea", "Ignore", "missing.txt", "out.txt"],
            vec!["-ea:SilentlyContinue", "missing.txt", "out.txt"],
        ] {
            let o = run_mi("Move-Item", &ea).unwrap();
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty() && o.stderr.is_empty());
        }

        for decline in [
            vec!["a.txt"],
            vec!["-PassThru", "a.txt", "b.txt"],
            vec!["-WhatIf", "a.txt", "b.txt"],
            vec!["-Confirm", "a.txt", "b.txt"],
            vec!["-Recurse", "a.txt", "b.txt"],
            vec!["-Filter", "*.txt", "a.txt", "b.txt"],
            vec!["-Include", "*.txt", "a.txt", "b.txt"],
            vec!["-ErrorAction", "Stop", "missing.txt", "b.txt"],
            vec!["*.txt", "dst"],
            vec!["[a].txt", "dst"],
            vec!["a.txt,b.txt", "dst"],
            vec!["env:PATH", "dst"],
            vec!["-Path:env:PATH", "dst"],
            vec![r"HKCU:\Software", "dst"],
            vec![".", "dst"],
            vec!["-Path:/tmp/a", "dst"],
        ] {
            assert!(run_mi("Move-Item", &decline).is_none(), "expected None for {decline:?}");
        }

        clear_readonly(&ro);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_item_cmdlet_matches_powershell_semantics_in_process() {
        let d = scratch("ps-rename-item");
        let run_rni = |prog: &str, args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_exec(prog, &a, Some(&d), &[])
        };
        fs::write(d.join("a.txt"), "hello-rni\n").unwrap();

        for (from, to, prog, args) in [
            ("a.txt", "b.txt", "Rename-Item", vec!["a.txt", "b.txt"]),
            ("b.txt", "c.txt", "rni", vec!["-Path", "b.txt", "-NewName", "c.txt"]),
            ("c.txt", "d.txt", "Rename-Item", vec!["-LiteralPath", "c.txt", "-NewName", "d.txt"]),
            ("d.txt", "e.txt", "Rename-Item", vec!["-NewName", "e.txt", "d.txt"]),
            ("e.txt", "f.txt", "Rename-Item", vec!["-Path:e.txt", "-NewName:f.txt"]),
        ] {
            let o = run_rni(prog, &args).expect(to);
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty());
            assert!(!d.join(from).exists(), "{from} should be gone");
            assert_eq!(fs::read_to_string(d.join(to)).unwrap(), "hello-rni\n");
        }

        // In-place rename inside a subdirectory updates only the basename inside that folder.
        let sub = d.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("in.txt"), "sub-rni\n").unwrap();
        let o = run_rni("Rename-Item", &["sub/in.txt", "out.txt"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!sub.join("in.txt").exists() && !d.join("out.txt").exists());
        assert_eq!(fs::read_to_string(sub.join("out.txt")).unwrap(), "sub-rni\n");

        // Read-only files rename without -Force.
        let ro = d.join("ro.txt");
        fs::write(&ro, "ro-rni\n").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();
        let o = run_rni("Rename-Item", &["ro.txt", "ro2.txt"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!ro.exists());
        assert_eq!(fs::read_to_string(d.join("ro2.txt")).unwrap(), "ro-rni\n");

        // Directory rename succeeds cleanly.
        let d1 = d.join("d1");
        fs::create_dir(&d1).unwrap();
        fs::write(d1.join("nested.txt"), "dir-rni\n").unwrap();
        let o = run_rni("Rename-Item", &["d1", "d2"]).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(!d1.exists());
        assert_eq!(fs::read_to_string(d.join("d2").join("nested.txt")).unwrap(), "dir-rni\n");

        // Case-rename and same-name rename succeed.
        fs::write(d.join("Foo.txt"), "case-rni\n").unwrap();
        assert_eq!(run_rni("Rename-Item", &["Foo.txt", "foo.txt"]).unwrap().code, 0);
        assert_eq!(run_rni("Rename-Item", &["foo.txt", "foo.txt"]).unwrap().code, 0);
        assert_eq!(fs::read_to_string(d.join("foo.txt")).unwrap(), "case-rni\n");

        // Distinct existing destination refuses EVEN with -Force.
        fs::write(d.join("ex.txt"), "keep-ex\n").unwrap();
        for args in [vec!["f.txt", "ex.txt"], vec!["-Force", "f.txt", "ex.txt"]] {
            let deny = run_rni("Rename-Item", &args).unwrap();
            assert_eq!(deny.code, 1, "expected code 1 for {args:?}");
            assert_eq!(fs::read_to_string(d.join("f.txt")).unwrap(), "hello-rni\n");
            assert_eq!(fs::read_to_string(d.join("ex.txt")).unwrap(), "keep-ex\n");
        }

        // Separators or . / .. in NewName fail cleanly without moving f.txt.
        for bad in [
            vec!["f.txt", r"sub\bad.txt"],
            vec!["-Path", "f.txt", "-NewName", "sub/bad.txt"],
            vec!["f.txt", ".."],
        ] {
            let o = run_rni("Rename-Item", &bad).unwrap();
            assert_eq!(o.code, 1, "expected code 1 for {bad:?}");
            assert!(d.join("f.txt").exists());
        }

        // Missing source fails by default, succeeds silently under SilentlyContinue / Ignore.
        let miss = run_rni("Rename-Item", &["missing.txt", "z.txt"]).unwrap();
        assert_eq!(miss.code, 1);
        assert!(!miss.stderr.is_empty());
        for ea in [
            vec!["-ErrorAction", "SilentlyContinue", "missing.txt", "z.txt"],
            vec!["-ea", "Ignore", "missing.txt", "z.txt"],
            vec!["-ea:SilentlyContinue", "missing.txt", "z.txt"],
        ] {
            let o = run_rni("Rename-Item", &ea).unwrap();
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty() && o.stderr.is_empty());
        }

        for decline in [
            vec!["f.txt"],
            vec!["-Destination", "x.txt", "f.txt"],
            vec!["-Recurse", "f.txt", "x.txt"],
            vec!["-PassThru", "f.txt", "x.txt"],
            vec!["-WhatIf", "f.txt", "x.txt"],
            vec!["-Confirm", "f.txt", "x.txt"],
            vec!["-ErrorAction", "Stop", "missing.txt", "x.txt"],
            vec!["*.txt", "x.txt"],
            vec!["[a].txt", "x.txt"],
            vec!["a.txt,b.txt", "x.txt"],
            vec!["env:PATH", "x"],
            vec!["-Path:env:PATH", "x"],
            vec![r"HKCU:\Software", "x"],
            vec![".", "x"],
            vec!["-Path:/tmp/a", "x"],
        ] {
            assert!(run_rni("Rename-Item", &decline).is_none(), "expected None for {decline:?}");
        }

        clear_readonly(&d.join("ro2.txt"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn new_item_cmdlet_matches_powershell_semantics_in_process() {
        let d = scratch("ps-new-item");
        let run_ni = |prog: &str, args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_exec(prog, &a, Some(&d), &[])
        };

        // Directory creation, including missing parents without -Force.
        let o = run_ni("New-Item", &["-ItemType", "Directory", "d1"]).expect("d1");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(d.join("d1").is_dir());
        assert!(o.stdout.contains("d1"), "stdout={:?}", o.stdout);

        let o = run_ni("New-Item", &["-ItemType", "Directory", r"a\b\c"]).expect("nested");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(d.join("a").join("b").join("c").is_dir());

        // Existing directory fails without -Force and succeeds idempotently with -Force.
        let dup_dir = run_ni("New-Item", &["-ItemType", "Directory", "d1"]).expect("dup dir");
        assert_ne!(dup_dir.code, 0);
        let force_dir = run_ni("New-Item", &["-ItemType", "Directory", "-Force", "d1"]).expect("force dir");
        assert_eq!(force_dir.code, 0, "{}", force_dir.stderr);
        assert!(d.join("d1").is_dir());

        // Short alias, -Type Dir, and -Path + -Name join.
        let o = run_ni("ni", &["-Type", "Dir", "-Path", "d1", "-Name", "child"]).expect("ni dir");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(d.join("d1").join("child").is_dir());

        // -Name alone creates in cwd; omitted -ItemType defaults to File.
        let o = run_ni("New-Item", &["-Name", "only_file.txt", "-ItemType", "File"]).expect("only_file");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(d.join("only_file.txt").is_file());

        let o = run_ni("New-Item", &["f_default.txt"]).expect("f_default");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("f_default.txt")).unwrap(), b"");

        // File with -Value, existing file without/with -Force.
        let o = run_ni("New-Item", &["-ItemType", "File", "-Path", "f_val.txt", "-Value", "hello"]).expect("f_val");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"hello");

        let dup_file = run_ni("New-Item", &["-ItemType", "File", "f_val.txt"]).expect("dup file");
        assert_ne!(dup_file.code, 0);
        assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"hello");

        let ov = run_ni("New-Item", &["-ItemType", "File", "-Force", "f_val.txt", "-Value", "xy"]).expect("ov");
        assert_eq!(ov.code, 0, "{}", ov.stderr);
        assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"xy");

        let trunc = run_ni("New-Item", &["-ItemType", "File", "-Force", "f_val.txt"]).expect("trunc");
        assert_eq!(trunc.code, 0, "{}", trunc.stderr);
        assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"");

        // Read-only existing file with -ItemType File -Force fails (matches PowerShell 5.1).
        let ro = d.join("ro.txt");
        fs::write(&ro, "keep-ro").unwrap();
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();
        let ro_force = run_ni("New-Item", &["-ItemType", "File", "-Force", "ro.txt"]).expect("ro force");
        assert_ne!(ro_force.code, 0);
        assert_eq!(fs::read(&ro).unwrap(), b"keep-ro");

        // File with missing parent fails without -Force and creates parents with -Force.
        let no_par = run_ni("New-Item", &["-ItemType", "File", r"no\sub\f3.txt"]).expect("no parent");
        assert_ne!(no_par.code, 0);
        assert!(!d.join("no").exists());
        let with_par = run_ni("New-Item", &["-ItemType", "File", "-Force", r"no\sub\f3.txt"]).expect("with parent");
        assert_eq!(with_par.code, 0, "{}", with_par.stderr);
        assert!(d.join("no").join("sub").join("f3.txt").is_file());

        // Colon-attached flags work.
        let col = run_ni("New-Item", &["-ItemType:Directory", "-Path:colon_dir"]).expect("colon");
        assert_eq!(col.code, 0, "{}", col.stderr);
        assert!(d.join("colon_dir").is_dir());

        // Untrusted / unsupported forms decline to real PowerShell (None).
        for decline in [
            vec![],
            vec!["-ItemType", "SymbolicLink", "s1"],
            vec!["-ItemType", "HardLink", "h1"],
            vec!["-ItemType", "Junction", "j1"],
            vec!["-ItemType", "Directory", "d_val", "-Value", "x"],
            vec!["-ItemType", "File", "nonascii.txt", "-Value", "héllo"],
            vec!["-WhatIf", "wi.txt"],
            vec!["-Confirm", "cf.txt"],
            vec!["-ErrorAction", "SilentlyContinue", "d1"],
            vec!["-LiteralPath", "lp.txt"],
            vec!["*.txt"],
            vec!["a?.txt"],
            vec!["[a].txt"],
            vec!["a,b"],
            vec!["env:FOO"],
            vec![r"HKCU:\Software"],
            vec!["/tmp/x"],
            vec!["."],
            vec![".."],
            vec!["-Path", "d1", "-Name", r"C:\abs"],
            vec!["-ItemType", "Directory", "-Force", "only_file.txt"],
            vec!["-ItemType", "File", "-Force", "d1"],
        ] {
            assert!(run_ni("New-Item", &decline).is_none(), "expected None for {decline:?}");
        }

        clear_readonly(&ro);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn set_and_add_content_match_powershell_semantics_in_process() {
        let d = scratch("ps-set-add-content");
        let run_c = |prog: &str, args: &[&str]| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_exec(prog, &a, Some(&d), &[])
        };

        // Set-Content defaults to CRLF trailing newline and empty stdout.
        let o = run_c("Set-Content", &["-Path", "a.txt", "-Value", "hello"]).expect("sc basic");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty());
        assert_eq!(fs::read(d.join("a.txt")).unwrap(), b"hello\r\n");

        // -NoNewline omits CRLF; Add-Content appends CRLF after it.
        let o = run_c("Set-Content", &["-Path", "b.txt", "-Value", "hello", "-NoNewline"]).expect("sc nonl");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("b.txt")).unwrap(), b"hello");

        let o = run_c("Add-Content", &["-Path", "b.txt", "-Value", "world"]).expect("ac");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("b.txt")).unwrap(), b"helloworld\r\n");

        // Short alias `ac`, `-LiteralPath`, creating new file with `-NoNewline`.
        let o = run_c("ac", &["-LiteralPath", "c.txt", "-Value", "first", "-NoNewline"]).expect("ac new");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("c.txt")).unwrap(), b"first");

        // Positional args and colon-attached flags (-Path:, -lp:, -Value:).
        let o = run_c("Set-Content", &["pos.txt", "posval"]).expect("pos");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("pos.txt")).unwrap(), b"posval\r\n");

        let o = run_c("Set-Content", &["-Path:col.txt", "-Value:hi"]).expect("col");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("col.txt")).unwrap(), b"hi\r\n");

        let o = run_c("Add-Content", &["-lp:col.txt", "-Value:2"]).expect("lp");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("col.txt")).unwrap(), b"hi\r\n2\r\n");

        // Empty -Value writes only CRLF by default, 0 bytes under -NoNewline.
        let o = run_c("Set-Content", &["-Path", "e1.txt", "-Value", ""]).expect("e1");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("e1.txt")).unwrap(), b"\r\n");

        let o = run_c("Set-Content", &["-Path", "e2.txt", "-Value", "", "-NoNewline"]).expect("e2");
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert_eq!(fs::read(d.join("e2.txt")).unwrap(), b"");

        // Read-only files fail without -Force, succeed with -Force AND stay read-only afterward.
        let ro = d.join("a.txt");
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();

        let no_force = run_c("Set-Content", &["-Path", "a.txt", "-Value", "nope"]).expect("ro noforce");
        assert_ne!(no_force.code, 0);
        assert_eq!(fs::read(&ro).unwrap(), b"hello\r\n");

        let sc_force = run_c("Set-Content", &["-Path", "a.txt", "-Value", "forced", "-Force"]).expect("ro force");
        assert_eq!(sc_force.code, 0, "{}", sc_force.stderr);
        assert!(fs::metadata(&ro).unwrap().permissions().readonly());
        assert_eq!(fs::read(&ro).unwrap(), b"forced\r\n");

        let ac_force = run_c("ac", &["-Path", "a.txt", "-Value", "more", "-Force"]).expect("ac ro force");
        assert_eq!(ac_force.code, 0, "{}", ac_force.stderr);
        assert!(fs::metadata(&ro).unwrap().permissions().readonly());
        assert_eq!(fs::read(&ro).unwrap(), b"forced\r\nmore\r\n");

        // Missing parent directory fails even with -Force (matches PowerShell 5.1).
        for prog in ["Set-Content", "Add-Content"] {
            let miss = run_c(prog, &["-Path", r"no\sub\x.txt", "-Value", "hi", "-Force"]).expect(prog);
            assert_ne!(miss.code, 0);
            assert!(!d.join("no").exists());
        }

        // Untrusted / unsupported / Windows command collision (`sc`!) forms return None.
        let dir = d.join("sub");
        fs::create_dir(&dir).unwrap();
        for (prog, decline) in [
            ("Set-Content", vec!["a.txt"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-Encoding", "UTF8"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-PassThru"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-WhatIf"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-Confirm"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-ErrorAction", "SilentlyContinue"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-Stream", "ads"]),
            ("Set-Content", vec!["-Path", "pos.txt", "-Value", "héllo"]),
            ("Set-Content", vec!["*.txt", "x"]),
            ("Set-Content", vec!["a?.txt", "x"]),
            ("Set-Content", vec!["[a].txt", "x"]),
            ("Set-Content", vec!["a,b", "x"]),
            ("Set-Content", vec!["env:FOO", "x"]),
            ("Set-Content", vec![r"HKCU:\Software", "x"]),
            ("Set-Content", vec!["/tmp/x", "x"]),
            ("Set-Content", vec![".", "x"]),
            ("Set-Content", vec!["..", "x"]),
            ("Set-Content", vec!["pos.txt", "x", "extra"]),
            ("Set-Content", vec!["sub", "x"]),
            ("sc", vec!["-Path", "pos.txt", "-Value", "x"]),
        ] {
            assert!(run_c(prog, &decline).is_none(), "expected None for {prog} {decline:?}");
        }

        clear_readonly(&ro);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn head_tail_shorthand_and_in_memory_pipe_filters_work() {
        let d = scratch("filters");
        fs::write(d.join("nums.txt"), "1\n2\n3\n4\n5\n").unwrap();
        assert_eq!(run("head", &["-2", "nums.txt"], &d).unwrap().stdout, "1\n2\n");
        assert_eq!(run("tail", &["-2", "nums.txt"], &d).unwrap().stdout, "4\n5\n");
        assert_eq!(head_line_limit("head", &["-40".into()]), Some(40));
        assert_eq!(head_line_limit("head", &["-n".into(), "15".into()]), Some(15));
        assert_eq!(head_line_limit("head", &["-10".into(), "file.txt".into()]), None);

        let f = |prog: &str, args: &[&str], stdin: &str| {
            let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
            try_filter(prog, &a, stdin, &[]).unwrap()
        };
        assert_eq!(f("head", &["-2"], "a\nb\nc\n").stdout, "a\nb\n");
        assert_eq!(f("tail", &["-2"], "a\nb\nc\n").stdout, "b\nc\n");
        assert_eq!(f("tail", &["-n", "+2"], "a\nb\nc\n").stdout, "b\nc\n");
        assert_eq!(f("grep", &["-E", "fn |^pub"], "pub struct X;\nlet a = 1;\nfn main()\n").stdout, "pub struct X;\nfn main()\n");
        assert_eq!(f("grep", &["-n", r"foo\|bar"], "x\nfoo\ny\nbar\n").stdout, "2:foo\n4:bar\n");
        assert_eq!(f("grep", &["-v", "x"], "x\ny\n").stdout, "y\n");
        assert_eq!(f("grep", &["-c", "a"], "a\nb\naa\n").stdout, "2\n");
        assert_eq!(f("grep", &["-o", "-E", "[0-9]+"], "a12b34\n").stdout, "12\n34\n");
        assert_eq!(f("grep", &["nope"], "a\nb\n").code, 1);
        assert_eq!(f("wc", &["-l"], "a\nb\nc\n").stdout, "3\n");
        assert_eq!(f("sed", &["-n", "2,3p"], "1\n2\n3\n4\n").stdout, "2\n3\n");
        assert_eq!(f("cut", &["-c1-4"], "abcdef\n123456\n").stdout, "abcd\n1234\n");
        assert_eq!(f("cut", &["-d:", "-f1,3"], "a:b:c\nx:y:z\n").stdout, "a:c\nx:z\n");
        assert_eq!(f("sort", &["-rn"], "2\n10\n1\n").stdout, "10\n2\n1\n");
        assert_eq!(f("sort", &["-u"], "b\na\nb\n").stdout, "a\nb\n");
        assert_eq!(f("uniq", &["-c"], "a\na\nb\n").stdout, "      2 a\n      1 b\n");
        assert_eq!(f("tr", &["a-z", "A-Z"], "hi\n").stdout, "HI\n");
        assert_eq!(f("tr", &["-d", "\r"], "a\r\nb\r\n").stdout, "a\nb\n");
        assert_eq!(f("cat", &[], "hi\n").stdout, "hi\n");
        // Unsupported constructs decline cleanly.
        assert!(try_filter("grep", &[r"\(a\)\1".into()], "aa\n", &[]).is_none());
        assert!(try_filter("grep", &["-E".into(), r"\d+".into()], "123\n", &[]).is_none());
        assert!(try_filter("grep", &["-Eo".into(), "a.*?b".into()], "axbxb\n", &[]).is_none());
        assert!(try_filter("grep", &["-E".into(), "a{,3}".into()], "aa\n", &[]).is_none());
        assert!(try_filter("grep", &["[a-z--c]".into()], "c\n", &[]).is_none());
        assert!(try_filter("sort", &["-k2".into()], "a 2\nb 1\n", &[]).is_none());
        assert!(try_filter("sort", &["-nu".into()], "9007199254740993\n9007199254740992\n", &[]).is_none());
        assert!(try_filter("tr", &["-d".into(), "-s".into()], "test-s\n", &[]).is_none());
        assert!(try_filter("tr", &["a-z".into(), "[A*]".into()], "abc\n", &[]).is_none());
        assert!(try_filter("cut", &["-c".into(), "+1".into()], "abc\n", &[]).is_none());
        assert!(try_filter("tail", &["-n".into(), "++1".into()], "a\nb\n", &[]).is_none());
        assert!(try_filter("wc", &["-l".into(), "-".into()], "a\n", &[]).is_none());
        assert!(try_filter("uniq", &["-".into(), "-".into()], "a\n", &[]).is_none());
        // Regression checks for review fixes:
        assert_eq!(run("grep", &["-l", "1", "nums.txt"], &d).unwrap().stdout, "nums.txt\n");
        assert_eq!(f("grep", &["-w", "-e", "-foo"], "-foo\na-foo\n").stdout, "-foo\n");
        assert_eq!(f("grep", &["-Eo", "z*"], "abc\n").code, 0);
        // GNU grep: explicit -A/-B override -C regardless of flag order; repeated -C uses last value.
        assert_eq!(f("grep", &["-B0", "-C1", "3"], "1\n2\n3\n4\n5\n").stdout, "3\n4\n");
        assert_eq!(f("grep", &["-C1", "-B0", "3"], "1\n2\n3\n4\n5\n").stdout, "3\n4\n");
        assert_eq!(f("grep", &["-C2", "-B1", "3"], "1\n2\n3\n4\n5\n").stdout, "2\n3\n4\n5\n");
        assert_eq!(f("grep", &["-C2", "-C0", "3"], "1\n2\n3\n4\n5\n").stdout, "3\n");
        assert_eq!(f("sort", &["-nu"], "0\n-0\n").stdout, "0\n");
        assert_eq!(f("sort", &["-n"], "+5\n2\n").stdout, "+5\n2\n");
        // Multi-expression sed substitution (`;`-separated, `;` delimiter, literal `;` inside body, and `-i`).
        assert_eq!(
            f("sed", &["s/foo/bar/g; s/baz/qux/"], "foo foo baz baz\n").stdout,
            "bar bar qux baz\n"
        );
        assert_eq!(
            f("sed", &["s/a;b/c;d/g"], "a;b x\n").stdout,
            "c;d x\n"
        );
        assert_eq!(
            f("sed", &["s;a;b;g;s;c;d;"], "a c c\n").stdout,
            "b d c\n"
        );
        assert!(try_filter("sed", &["s/a/b/;; s/c/d/".into()], "a\n", &[]).is_none());
        assert!(try_filter("sed", &["s/a/b/;\u{a0}s/c/d/".into()], "a\n", &[]).is_none());
        // GNU `.` matches a newline an earlier expression inserted.
        assert_eq!(f("sed", &[r"s/,/\n/; s/a.b/Q/"], "a,b\n").stdout, "Q\n");
        let sed_f = d.join("multi.txt");
        fs::write(&sed_f, "top_y=0.5)\ntop_y=0.5, punch\n").unwrap();
        let ms = run(
            "sed",
            &["-i", "s/top_y=0.5)/top_y=0.44)/g; s/top_y=0.5, punch/top_y=0.44, punch/", "multi.txt"],
            &d,
        )
        .unwrap();
        assert_eq!(ms.code, 0);
        assert_eq!(fs::read_to_string(&sed_f).unwrap(), "top_y=0.44)\ntop_y=0.44, punch\n");
        let _ = fs::remove_dir_all(&d);
    }
}
