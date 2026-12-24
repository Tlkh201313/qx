//! What every child process starts with: environment variables, PATH additions and the working directory.

use crate::resolve;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Hand children a clean, bounded environment.
///
/// Windows caps the environment block it will pass to a child. This machine's
/// PATH is thousands of characters of duplicated entries; when the block is
/// truncated, `PATHEXT` is lost and `cmd /c <tool>` starts answering
/// "not recognized". Deduplicating PATH keeps the block well under the limit,
/// and rebuilding it prevents a malformed tail from leaking into children.
pub fn prepare(cmd: &mut Command) {
    const ESSENTIAL: &[&str] = &[
        "SystemRoot",
        "windir",
        "SystemDrive",
        "ComSpec",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
    ];

    let inherited: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    cmd.env_clear();

    let path = std::env::join_paths(resolve::path_dirs()).unwrap_or_else(|_| {
        OsString::from(r"C:\Windows\System32;C:\Windows")
    });
    cmd.env("PATH", path);
    cmd.env("PATHEXT", resolve::pathext_string());
    for key in ESSENTIAL {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    for (key, value) in inherited {
        let name = key.to_string_lossy();
        if name.is_empty()
            || name.starts_with('=')
            || name.eq_ignore_ascii_case("PATH")
            || name.eq_ignore_ascii_case("PATHEXT")
            || ESSENTIAL.iter().any(|e| name.eq_ignore_ascii_case(e))
        {
            continue;
        }
        cmd.env(key, value);
    }
}

/// Node 22+ can reuse compiled bytecode across runs. Keep it in qx's own dir
/// and never override a cache the caller already chose.
pub fn apply_node_cache(cmd: &mut Command) {
    if std::env::var_os("NODE_COMPILE_CACHE").is_some() {
        return;
    }
    if std::env::var("QX_NODE_CACHE").ok().as_deref() == Some("off") {
        return;
    }
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    if let Some(base) = var("LOCALAPPDATA").or_else(|| var("TEMP")) {
        cmd.env("NODE_COMPILE_CACHE", base.join("qx").join("node-cache"));
    }
}

/// Child-only defaults for agent work. Never set on qx itself: `npm` chooses
/// its fast path by reading qx's environment, and a user's explicit value wins.
pub(crate) fn apply_child_defaults(cmd: &mut Command, npm: bool) {
    const COMMON: &[(&str, &str)] = &[
        ("CARGO_TERM_COLOR", "never"),
        ("CARGO_TERM_PROGRESS_WHEN", "never"),
        // An agent has no terminal, so a pager or editor prompt is a hang waiting to happen.
        ("GIT_EDITOR", "true"),
        ("GIT_SEQUENCE_EDITOR", "true"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("PIP_DISABLE_PIP_VERSION_CHECK", "1"),
        ("PYTHONIOENCODING", "utf-8"),
    ];
    const NPM: &[(&str, &str)] = &[
        ("NPM_CONFIG_FUND", "false"),
        ("NPM_CONFIG_UPDATE_NOTIFIER", "false"),
    ];
    for (key, value) in COMMON {
        if std::env::var_os(key).is_none() {
            cmd.env(key, value);
        }
    }
    if npm {
        for (key, value) in NPM {
            if std::env::var_os(key).is_none() {
                cmd.env(key, value);
            }
        }
    }
}

/// Put `front` at the head of the child's PATH, in that order, ahead of the inherited folders (a
/// folder already on PATH moves up instead of repeating). One call for all folders: PATH is rebuilt
/// from the inherited one each time, so a second call would drop the first call's folders.
pub(super) fn prepend_paths(cmd: &mut Command, front: &[std::path::PathBuf]) {
    let key = |d: &std::path::Path| d.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let keys: Vec<String> = front.iter().map(|d| key(d)).collect();
    let mut dirs = front.to_vec();
    dirs.extend(resolve::path_dirs().iter().filter(|d| !keys.contains(&key(d))).cloned());
    if let Ok(path) = std::env::join_paths(dirs) {
        cmd.env("PATH", path);
    }
}

/// PowerShell has no `head`, `tail`, `grep` or `sed`: `cargo build 2>&1 | tail -3; $x = …` finds Git's.
/// Last on PATH, so its aliases and every program found before keep their meaning.
pub(super) fn add_git_tools_last(cmd: &mut Command) {
    let Some(tools) = resolve::git_root_dir().map(|git| git.join("usr").join("bin")) else { return };
    let dirs = resolve::path_dirs();
    if !dirs.contains(&tools) {
        if let Ok(path) = std::env::join_paths(dirs.iter().chain([&tools])) {
            cmd.env("PATH", path);
        }
    }
}

/// The Git for Windows root when `cmd` runs a binary from its `mingw64\bin` or `usr\bin`.
pub(super) fn git_root(cmd: &Command) -> Option<PathBuf> {
    let bin = Path::new(cmd.get_program()).parent()?;
    let named = |p: &Path, n: &str| p.file_name().is_some_and(|f| f.eq_ignore_ascii_case(n));
    if named(bin, "bin") {
        // The coreutils fallback runs <root>\usr\bin\x.exe, which needs the same PATH.
        if let Some(usr) = bin.parent().filter(|p| named(p, "usr")) {
            return usr.parent().map(Path::to_path_buf);
        }
    }
    let mingw = bin.parent()?;
    (named(bin, "bin") && named(mingw, "mingw64")).then(|| mingw.parent().map(Path::to_path_buf))?
}

/// Give a child the `NAME=value` prefix of its command line. qx's own environment is never touched.
pub fn apply_envs(cmd: &mut Command, envs: &[(String, String)]) {
    let disable_node_cache = envs
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case("QX_NODE_CACHE"))
        .is_some_and(|(_, v)| v.eq_ignore_ascii_case("off"));
    let explicit_node_cache = envs
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("NODE_COMPILE_CACHE"));
    if disable_node_cache && !explicit_node_cache && std::env::var_os("NODE_COMPILE_CACHE").is_none() {
        cmd.env_remove("NODE_COMPILE_CACHE");
    }
    cmd.envs(envs.iter().map(|(k, v)| (k, v)));
}

pub fn apply_cwd(cmd: &mut Command, cwd: &Option<PathBuf>) {
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
}
