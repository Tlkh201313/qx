//! What every child process starts with: environment variables, PATH additions and the working directory.

use crate::guard::sub_index;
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

/// Whether these words of `git` read without matching a regular expression against text or comparing it without case:
/// no search, no `:(icase)` path, and no patch, whose hunk headers come from an expression. An option of `log`, `diff` or `show` that is not listed counts as one that does.
fn matches_no_text(args: &[String]) -> bool {
    const STATS: [&str; 5] = ["--stat", "--shortstat", "--numstat", "--name-only", "--name-status"];
    const PLAIN: [&str; 17] = [
        "--oneline", "--graph", "--all", "--decorate", "--no-decorate", "--abbrev-commit", "--no-merges", "--first-parent",
        "--reverse", "--follow", "--count", "--cached", "--staged", "--no-color", "--no-patch", "-s", "-n",
    ];
    const VALUED: [&str; 7] = ["--stat=", "--format=", "--pretty=", "--date=", "--since=", "--until=", "--max-count="];
    let Some(at) = sub_index(args) else { return false };
    if args.iter().any(|a| a.contains("icase")) {
        return false;
    }
    // After `--` come paths, which these four do not take: they read a revision there.
    let no_paths = matches!(args[at].as_str(), "cat-file" | "describe" | "ls-tree" | "merge-base");
    let words: Vec<&str> = args[at + 1..].iter().map(String::as_str).take_while(|a| no_paths || *a != "--").collect();
    // `:/fix` and `HEAD^{/fix}` name a commit by a search of the messages, also as an end of a range or the value of an option.
    if words.iter().any(|a| a.contains("^{/") || a.contains("=:/") || a.split("..").any(|end| end.trim_start_matches(['.', '^']).starts_with(":/"))) {
        return false;
    }
    let (options, names): (Vec<&str>, Vec<&str>) = words.iter().partition(|a| a.starts_with('-'));
    let count = |a: &str| a.strip_prefix("-n").or_else(|| a.strip_prefix('-')).is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    let plain = || options.iter().all(|a| STATS.contains(a) || PLAIN.contains(a) || VALUED.iter().any(|p| a.starts_with(p)) || count(a));
    let stats = || options.iter().any(|a| STATS.contains(a) || a.starts_with("--stat="));
    match args[at].as_str() {
        "rev-parse" | "merge-base" | "ls-files" | "ls-tree" | "show-ref" | "describe" => true,
        "for-each-ref" => !options.iter().any(|a| a.starts_with("--i")), // --ignore-case
        // `--batch` reads its names from stdin, where one can be a search.
        "cat-file" => !options.iter().any(|a| a.starts_with("--b")),
        // `status -v` prints the patch.
        "status" => !options.iter().any(|a| a.starts_with("--v") || !a.starts_with("--") && a.contains('v')),
        "log" | "rev-list" => plain(),
        "diff" => plain() && stats(),
        // Without a patch: the stat forms, `-s`, or a blob (`REV:path`). `:(top)a` and `C:/a` are paths, and print one.
        "show" => plain() && (stats() || options.iter().any(|a| matches!(*a, "-s" | "--no-patch")) || !names.is_empty() && names.iter().all(|n| n.find(':').is_some_and(|i| i > 1))),
        _ => false,
    }
}

/// Git for Windows' own `git.exe`, about to read: spare it the search for the user's locale.
pub(super) fn apply_git_locale(cmd: &mut Command, args: &[String], envs: &[(String, String)]) {
    let git = Path::new(cmd.get_program()).file_name().is_some_and(|n| n.eq_ignore_ascii_case("git.exe"));
    if git && matches_no_text(args) && git_dirs_of(cmd).is_some() {
        resolve::git_locale(cmd, envs);
    }
}

/// The folders of Git for Windows that belong on the PATH of `cmd`, a program from one of them.
pub(super) fn git_dirs_of(cmd: &Command) -> Option<[PathBuf; 2]> {
    let named = |p: &Path, n: &str| p.file_name().is_some_and(|f| f.eq_ignore_ascii_case(n));
    let bin = Path::new(cmd.get_program()).parent().filter(|p| named(p, "bin"))?;
    let (folder, root) = (bin.parent()?, bin.parent()?.parent()?);
    if named(folder, "usr") {
        return Some(resolve::git_dirs(root));
    }
    // An MSYS2 toolchain has such a folder too. Its `make` must not find `sh` on this PATH: it would run a Makefile
    // written for cmd with it.
    let git = resolve::GIT_FLAVORS.iter().any(|f| named(folder, f) && resolve::is_git_flavor(root, f));
    git.then(|| [bin.to_path_buf(), root.join("usr").join("bin")])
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
    // Git, reached past its launcher, finds no `sh` for an alias or a hook on a PATH of the call's own. The launcher
    // puts Git's folders in front of that one too.
    let own_path = envs.iter().rfind(|(k, _)| k.eq_ignore_ascii_case("PATH"));
    let git = own_path.and_then(|_| git_dirs_of(cmd)).filter(|[bin, _]| Path::new(cmd.get_program()).starts_with(bin));
    if let (Some((_, path)), Some([bin, usr])) = (own_path, git) {
        cmd.env("PATH", format!("{};{};{path}", bin.display(), usr.display()));
    }
}

pub fn apply_cwd(cmd: &mut Command, cwd: &Option<PathBuf>) {
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
}
