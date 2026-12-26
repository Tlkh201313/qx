//! Process resolution: find the real executable and skip Windows shims.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Clone)]
pub enum Target {
    /// Executable plus any fixed leading args (e.g. node + script.js).
    Direct { exe: PathBuf, prefix: Vec<String> },
    /// A .cmd/.bat we could not unwrap; must go through cmd.exe.
    Shim(PathBuf),
    /// A PowerShell script.
    Ps1(PathBuf),
    Missing,
}

impl Target {
    /// Re-check the filesystem before trusting a cached resolution, so a
    /// mid-session upgrade/uninstall does not leave a stale path behind.
    fn alive(&self) -> bool {
        match self {
            Target::Direct { exe, prefix } => {
                exe.is_file()
                    && prefix.iter().all(|p| {
                        if p.contains('\\') || p.contains('/') {
                            Path::new(p).is_file()
                        } else {
                            true
                        }
                    })
            }
            Target::Shim(p) | Target::Ps1(p) => p.is_file(),
            Target::Missing => false,
        }
    }
}

fn cache() -> &'static Mutex<HashMap<String, Target>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Target>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cached direct `git.exe` (skips Windows `cmd\git.exe` shim + double process/AV scan).
pub fn git_exe() -> PathBuf {
    match resolve("git", None) {
        Target::Direct { exe, prefix } if prefix.is_empty() => exe,
        _ => PathBuf::from("git"),
    }
}

/// Build a silent, non-locking internal `git -C <cwd>` command using the cached direct binary.
/// For calls whose answer holds no text a pattern picked: see `git_locale`.
pub fn git_cmd(cwd: &Path) -> std::process::Command {
    let mut c = std::process::Command::new(git_exe());
    c.arg("-C")
        .arg(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null());
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
    git_locale(&mut c, &[]);
    c
}

/// With no locale named, Git looks through every Windows locale for the user's (about 10 ms a start). `C.UTF-8`
/// ends the search, and is what Git hands its own helpers then, so they see no change. Git's regular expressions
/// do read the difference: only a call that matches none against text may be given it. So does its compare of names
/// without case, which every call may use: only a PC where that gives the same answer (`locale_folds_alike`) gets it.
pub fn git_locale(cmd: &mut std::process::Command, envs: &[(String, String)]) {
    // The user's own, from the environment or from a `NAME=value` of the call.
    let named = |name: &str| envs.iter().rfind(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| OsString::from(v)).or_else(|| std::env::var_os(name));
    let theirs = ["LC_ALL", "LC_CTYPE", "LANG"].iter().any(|n| named(n).is_some());
    let off = named("QX_GIT_LOCALE").is_some_and(|v| v.eq_ignore_ascii_case("off"));
    if !theirs && !off && locale_folds_alike() {
        cmd.env("LC_CTYPE", "C.UTF-8");
    }
}

/// Whether Git finds the same letters equal without case in the user's locale as in `C.UTF-8`: those of code page 1252
/// (English, western Europe). A Japanese or Russian PC pairs other bytes, so `:(icase)` paths match other files there.
/// A locale without an id of its own (en-150, en-DE) is plain C to Git, found with no search.
pub fn locale_folds_alike() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetACP() -> u32;
        fn GetThreadLocale() -> u32;
        fn GetLocaleInfoW(locale: u32, kind: u32, data: *mut u32, chars: i32) -> i32;
    }
    const ANSI_CODE_PAGE_AS_NUMBER: u32 = 0x2000_1004;
    let mut page = 0u32;
    unsafe {
        let locale = GetThreadLocale();
        !matches!(locale, 0x0C00 | 0x1000) && GetACP() == 1252 && GetLocaleInfoW(locale, ANSI_CODE_PAGE_AS_NUMBER, &mut page, 2) != 0 && page == 1252
    }
}

pub fn resolve(program: &str, cwd: Option<&Path>) -> Target {
    if program.contains(['\\', '/']) || Path::new(program).is_absolute() {
        // Relative to the call's cwd, so the answer is not cacheable by name.
        return resolve_path(program, cwd);
    }
    let key = program.to_ascii_lowercase();
    if let Ok(guard) = cache().lock() {
        if let Some(hit) = guard.get(&key) {
            if hit.alive() {
                return hit.clone();
            }
        }
    }
    let found = match find_on_path(program) {
        Some(p) => classify(p),
        None => {
            // Found only beside the call's folder: that answer belongs to the folder, so it is not cached.
            if let Some(p) = beside_cwd(program, path_dirs(), cwd) {
                return classify(p);
            }
            // Git for Windows ships the coreutils the built-ins only partly cover.
            git_coreutil(program).map_or(Target::Missing, classify)
        }
    };
    if !matches!(found, Target::Missing) {
        if let Ok(mut guard) = cache().lock() {
            if guard.len() < 512 {
                guard.insert(key, found.clone());
            }
        }
    }
    found
}

/// An explicit path: join it onto the call's cwd, then trust only a runnable name. A bare
/// `node` means `node.exe`; the extensionless file beside it is a sh script (os error 193).
fn resolve_path(program: &str, cwd: Option<&Path>) -> Target {
    let mut p = PathBuf::from(program);
    if !p.is_absolute() {
        if let Some(c) = cwd {
            p = c.join(p);
        }
    }
    // cmd.exe reads `./bin/x.cmd` as the switch `/bin`.
    let p = PathBuf::from(p.to_string_lossy().replace('/', "\\"));
    let runnable = |f: &Path| {
        let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        f.is_file() && matches!(ext.as_str(), "exe" | "com" | "cmd" | "bat" | "ps1")
    };
    if runnable(&p) {
        return classify(p);
    }
    for ext in pathext() {
        let mut s = p.clone().into_os_string();
        s.push(&ext);
        let cand = PathBuf::from(s);
        if cand.is_file() {
            return classify(cand);
        }
    }
    Target::Missing
}

/// The absolute PATH entries only: a relative one means a different folder for every call's cwd.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let exts = pathext();
    path_dirs().iter().filter(|d| d.is_absolute()).find_map(|dir| find_in_dir(dir, name, &exts))
}

/// Whether PATH lacks `name`. A search reads PATH folder by folder (2.7 ms for 76 of them) and picking a shell asks
/// about the same few tools on every line, so the answer is kept for the life of the process: "found" as long as that
/// file is there, "missing" for good. Only for a choice where a tool installed later may go unnoticed; anything that
/// starts a program asks `resolve`.
pub fn missing_from_path(name: &str) -> bool {
    static KNOWN: Places = Mutex::new(Vec::new());
    missing(&KNOWN, name, find_on_path)
}

/// Where each tool was found, `None` for nowhere.
type Places = Mutex<Vec<(String, Option<PathBuf>)>>;

fn missing(known: &Places, name: &str, search: impl Fn(&str) -> Option<PathBuf>) -> bool {
    let last = known.lock().ok().and_then(|list| list.iter().find(|(n, _)| n == name).map(|(_, at)| at.clone()));
    match last {
        Some(None) => return true,
        Some(Some(at)) if at.is_file() => return false,
        _ => {}
    }
    let at = search(name);
    let missing = at.is_none();
    if let Ok(mut list) = known.lock() {
        list.retain(|(n, _)| n != name);
        list.push((name.to_string(), at));
    }
    missing
}

/// What cmd.exe also searches: the call's folder, then PATH's relative entries joined onto it.
/// Tried only after the absolute entries miss, so a file dropped in a project never shadows a real tool.
fn beside_cwd(program: &str, dirs: &[PathBuf], cwd: Option<&Path>) -> Option<PathBuf> {
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().ok()?,
    };
    let exts = pathext();
    std::iter::once(base.clone())
        .chain(dirs.iter().filter(|d| d.is_relative()).map(|d| base.join(d)))
        .find_map(|d| find_in_dir(&d, program, &exts))
}

/// The coreutils Git for Windows ships in `usr\bin`. A built-in that declines its
/// arguments (e.g. `wc -L`) then still has somewhere to go, and a POSIX
/// line qx routed to cmd (`grep -rn x src`) runs instead of "command not found".
/// Deliberately absent: names that would surprise from cmd - `kill`, `ln`, `mount`,
/// `ps`, `ssh`, `bash`, editors.
const COREUTILS: &[&str] = &[
    "awk", "base64", "basename", "cat", "cksum", "cmp", "comm", "cp", "cut", "date", "diff",
    "dirname", "du", "echo", "env", "expand", "expr", "false", "file", "find", "fmt", "fold",
    "grep", "gzip", "head", "iconv", "join", "ls", "md5sum", "mkdir", "mktemp", "mv", "nl",
    "nproc", "numfmt", "od", "paste", "patch", "printf", "pwd", "readlink", "realpath", "rm",
    "rmdir", "sed", "seq", "sha1sum", "sha256sum", "shuf", "sleep", "sort", "split", "stat",
    "sum", "tac", "tail", "tar", "tee", "test", "timeout", "touch", "tr", "true", "truncate",
    "uname", "unexpand", "uniq", "unlink", "unzip", "wc", "which", "xargs", "xxd", "yes",
];

/// Like `resolve`, but a fixed list of extra directories is searched first and is never
/// cached: npm's `node_modules\.bin` belongs to one project, not to the process.
pub fn resolve_in(program: &str, first: &[PathBuf], cwd: Option<&Path>) -> Target {
    if !program.contains(['\\', '/']) && !Path::new(program).is_absolute() {
        let exts = pathext();
        for dir in first {
            if let Some(hit) = find_in_dir(dir, program, &exts) {
                return classify(hit);
            }
        }
    }
    resolve(program, cwd)
}

/// `PATH=<dirs> tool`: the child's PATH replaces the inherited one, so only `dirs` (and the
/// call's folder) can hold the program. Never cached: `dirs` belongs to this one call.
pub fn resolve_only(program: &str, dirs: &[PathBuf], cwd: Option<&Path>) -> Target {
    if program.contains(['\\', '/']) || Path::new(program).is_absolute() {
        return resolve_path(program, cwd);
    }
    let exts = pathext();
    dirs.iter()
        .filter(|d| d.is_absolute())
        .find_map(|d| find_in_dir(d, program, &exts))
        .or_else(|| beside_cwd(program, dirs, cwd))
        .map_or(Target::Missing, classify)
}

/// `<Git>\usr\bin\<name>.exe`, for a name in `COREUTILS` only.
pub fn git_coreutil(name: &str) -> Option<PathBuf> {
    if !COREUTILS.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    msys_exe(name)
}

/// Whether Git's MSYS `usr\bin` holds this program.
pub fn msys_tool(name: &str) -> bool {
    msys_exe(name).is_some()
}

/// `usr\bin\<name>.exe` under the Git for Windows root, when it is there.
fn msys_exe(name: &str) -> Option<PathBuf> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    let exe = git_root_dir()?.join("usr").join("bin").join(format!("{stem}.exe"));
    exe.is_file().then_some(exe)
}

/// The folders Git for Windows has kept its Windows programs in: `ucrt64` since 2.56.0, `mingw64` before,
/// `clangarm64` and `mingw32` on other processors. Upper case, the name is also the `MSYSTEM` of its Bash.
pub const GIT_FLAVORS: [&str; 4] = ["ucrt64", "mingw64", "clangarm64", "mingw32"];

/// Whether `root` is a Git for Windows that keeps its programs in `flavor`. MSYS2 has the same folders, and a `git.exe`
/// in them with its own Git package, but no launcher in `cmd`.
pub fn is_git_flavor(root: &Path, flavor: &str) -> bool {
    root.join(flavor).join("bin").join("git.exe").is_file() && root.join("cmd").join("git.exe").is_file()
}

/// The one of `GIT_FLAVORS` that Git runs from. A new Git installed over an old one leaves both folders.
fn flavor_with_git(root: &Path) -> Option<&'static str> {
    GIT_FLAVORS.into_iter().find(|f| is_git_flavor(root, f))
}

pub fn git_flavor(root: &Path) -> &'static str {
    flavor_with_git(root).unwrap_or("mingw64")
}

/// The folders Git for Windows puts first on PATH: its Windows programs, then its MSYS tools.
pub fn git_dirs(root: &Path) -> [PathBuf; 2] {
    [git_flavor(root), "usr"].map(|d| root.join(d).join("bin"))
}

/// The variables Git's launchers read or replace. One that a call sets itself is for the launcher to work on.
/// `PLINK_PROTOCOL` is not one of them: a call's own value wins either way.
pub const LAUNCHER_VARS: [&str; 8] = ["PATH", "HOME", "HOMEDRIVE", "HOMEPATH", "USERPROFILE", "MSYSTEM", "MSYS", "EXEPATH"];

/// What the launcher `bin\bash.exe` of the Git for Windows at `git` sets for the Bash it starts, on top of the environment
/// `env` reads. A variable the user has set is theirs.
pub fn git_launcher_env(git: &Path, env: &dyn Fn(&str) -> Option<OsString>) -> Vec<(&'static str, OsString)> {
    let set = |key: &str| env(key).filter(|v| !v.is_empty());
    let home = bash_home(env);
    // `<HOME>\bin` goes there whether or not the folder exists.
    let folders = git_dirs(git).into_iter().chain(home.as_ref().map(|h| h.join("bin"))).map(PathBuf::into_os_string);
    let path = folders.chain(set("PATH")).collect::<Vec<_>>().join(OsStr::new(";"));
    let mut out = vec![
        ("PATH", path),
        ("MSYSTEM", git_flavor(git).to_ascii_uppercase().into()),
        ("EXEPATH", git.join("bin").into_os_string()),
    ];
    if set("HOME").is_none() {
        out.extend(home.map(|home| ("HOME", home.into_os_string())));
    }
    if set("PLINK_PROTOCOL").is_none() {
        out.push(("PLINK_PROTOCOL", "ssh".into()));
    }
    // Options for the MSYS runtime, from Git's installer or the user: `MSYS=winsymlinks:nativestrict`.
    let config = std::fs::read(git.join("etc").join("git-bash.config")).unwrap_or_default();
    let config = String::from_utf8_lossy(&config);
    let mut msys: Vec<OsString> = config.lines().filter_map(|line| line.strip_prefix("MSYS=")).map(OsString::from).collect();
    if !msys.is_empty() {
        // Each line goes in front of what is there.
        msys.reverse();
        msys.extend(set("MSYS"));
        out.push(("MSYS", msys.join(OsStr::new(" "))));
    }
    out
}

/// The home Git's launcher gives Bash: `HOME`, else the folder of `HOMEDRIVE` and `HOMEPATH` (a server share on some
/// company PCs, `system32` for a service), else `USERPROFILE`. An empty variable counts as none: the launcher would
/// make the current folder of an empty `HOME`.
pub fn bash_home(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |key: &str| env(key).filter(|v| !v.is_empty());
    let drive_home = || {
        let mut home = env("HOMEDRIVE").unwrap_or_default();
        home.push(set("HOMEPATH")?);
        Some(PathBuf::from(home)).filter(|h| h.is_dir() && !h.file_name().is_some_and(|n| n.eq_ignore_ascii_case("system32")))
    };
    set("HOME").map(PathBuf::from).or_else(drive_home).or_else(|| set("USERPROFILE").map(PathBuf::from))
}

/// The program Git Bash starts for a bare `name` it ships itself: its PATH begins with `ucrt64\bin` or `mingw64\bin`
/// (Windows programs: `git`, `curl`) and `usr\bin` (MSYS programs: `tar`, `find`).
pub fn git_tool(name: &str) -> Option<PathBuf> {
    if name.contains(['/', '\\', ':']) {
        return None;
    }
    let root = git_root_dir()?;
    let exts = pathext();
    git_dirs(&root).iter().find_map(|dir| find_in_dir(dir, name, &exts))
}

/// The Git for Windows root: the nearest ancestor (up to three levels) of the `git`
/// on PATH that holds `usr\bin`, else the root implied by `git_bash()`.
pub(crate) fn git_root_dir() -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(root) = find_on_path("git").and_then(|git| git_root_above(&git)) {
            return Some(root);
        }
        let bash = git_bash()?;
        bash.parent()?.parent().map(Path::to_path_buf)
    })
    .clone()
}

/// The Git for Windows root above a `git.exe`: the nearest ancestor (up to three levels) with `usr\bin`.
fn git_root_above(git: &Path) -> Option<PathBuf> {
    let mut dir = git.parent()?.to_path_buf();
    for _ in 0..3 {
        if dir.join("usr").join("bin").is_dir() {
            return Some(dir);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

/// `bash.exe` inside a Git for Windows root, never WSL's.
fn bash_in(root: &Path) -> Option<PathBuf> {
    [root.join("bin").join("bash.exe"), root.join("usr").join("bin").join("bash.exe")]
        .into_iter()
        .find(|p| p.is_file())
}

/// One PATH directory. A single listing answers every PATHEXT candidate at once (a miss would
/// otherwise cost one stat per extension per directory); anything it cannot answer falls back to stats.
fn find_in_dir(dir: &Path, name: &str, exts: &[String]) -> Option<PathBuf> {
    // Only plain names: the listing pattern is a DOS wildcard, and NTFS case folding / 8.3 aliases
    // are wider than ASCII.
    let plain = !name.is_empty()
        && !name.ends_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if plain {
        if let Ok(entries) = list_prefix(dir, name) {
            return pick_listed(dir, name, exts, &entries);
        }
    }
    stat_dir(dir, name, exts)
}

fn stat_dir(dir: &Path, name: &str, exts: &[String]) -> Option<PathBuf> {
    // A name that already carries a runnable extension means that file, not `tool.exe.com`.
    if runnable_bare(Path::new(name), exts) {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    // Then real Windows executables. Node ships an extensionless `npm` shell script next to
    // npm.cmd; the extensionless file is not runnable.
    for ext in exts {
        let candidate = dir.join(format!("{name}{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// A name that already carries its extension (`npm.cmd`) counts only when that is a real `.exe`/`.com`,
/// a `.ps1`, or a `.cmd`/`.bat` PATHEXT lists. An extensionless `npm` shell script, or `notes.txt`, is no program.
fn runnable_bare(p: &Path, exts: &[String]) -> bool {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "exe" | "com" | "ps1")
        || (matches!(ext.as_str(), "cmd" | "bat") && exts.iter().any(|e| e.trim_start_matches('.') == ext))
}

fn pick_listed(dir: &Path, name: &str, exts: &[String], entries: &[(String, bool)]) -> Option<PathBuf> {
    // A reparse point (symlink, app-execution alias) is only a file if it resolves to one: ask, as is_file did.
    let listed = |file: &str, candidate: &Path| {
        let want = file.to_ascii_lowercase();
        entries.iter().any(|(n, reparse)| *n == want && (!*reparse || candidate.is_file()))
    };
    if runnable_bare(Path::new(name), exts) {
        let direct = dir.join(name);
        if listed(name, &direct) {
            return Some(direct);
        }
    }
    for ext in exts {
        let file = format!("{name}{ext}");
        let candidate = dir.join(&file);
        if listed(&file, &candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Files in `dir` whose name starts with `name`, from one `FindFirstFileExW` listing: lowercased names, and
/// whether each is a reparse point. `Err` means the listing is not trustworthy (any error but "nothing there").
fn list_prefix(dir: &Path, name: &str) -> Result<Vec<(String, bool)>, ()> {
    use std::ffi::c_void;

    #[repr(C)]
    struct FindData {
        attrs: u32,
        times: [u32; 6],
        size: [u32; 2],
        reserved: [u32; 2],
        file_name: [u16; 260],
        alt_name: [u16; 14],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FindFirstFileExW(
            name: *const u16,
            level: i32,
            data: *mut c_void,
            op: i32,
            filter: *const c_void,
            flags: u32,
        ) -> *mut c_void;
        fn FindNextFileW(h: *mut c_void, data: *mut c_void) -> i32;
        fn FindClose(h: *mut c_void) -> i32;
    }
    const FIND_EX_INFO_BASIC: i32 = 1;
    const FIND_EX_SEARCH_NAME_MATCH: i32 = 0;
    const FIND_FIRST_EX_LARGE_FETCH: u32 = 2;
    const ERRORS_FOR_NOTHING_HERE: [i32; 3] = [2, 3, 18]; // FILE_NOT_FOUND, PATH_NOT_FOUND, NO_MORE_FILES

    let pattern = wide(&dir.join(format!("{name}*")));
    // SAFETY: `data` is a zeroed repr(C) WIN32_FIND_DATAW (592 bytes) that outlives both calls, `pattern`
    // is NUL-terminated, and the handle is closed exactly once.
    unsafe {
        let mut data: FindData = std::mem::zeroed();
        let dp = &mut data as *mut FindData as *mut c_void;
        let h = FindFirstFileExW(
            pattern.as_ptr(),
            FIND_EX_INFO_BASIC,
            dp,
            FIND_EX_SEARCH_NAME_MATCH,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        );
        if h as isize == -1 {
            let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return if ERRORS_FOR_NOTHING_HERE.contains(&e) { Ok(Vec::new()) } else { Err(()) };
        }
        let mut out = Vec::new();
        let end = loop {
            if data.attrs & 0x10 == 0 {
                let len = data.file_name.iter().position(|&c| c == 0).unwrap_or(data.file_name.len());
                let file = String::from_utf16_lossy(&data.file_name[..len]).to_ascii_lowercase();
                out.push((file, data.attrs & 0x400 != 0));
            }
            if FindNextFileW(h, dp) == 0 {
                break std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            }
        };
        FindClose(h);
        if end == 18 { Ok(out) } else { Err(()) }
    }
}

/// PATH entries, deduplicated case-insensitively and with the malformed tail
/// produced when an oversized environment block is truncated removed.
pub fn path_dirs() -> &'static [PathBuf] {
    // PATH is read once per process: nothing in qx edits its own environment (children get a copy).
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| split_path_dirs(&std::env::var_os("PATH").unwrap_or_default().to_string_lossy()))
}

fn split_path_dirs(raw: &str) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in std::env::split_paths(raw) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let key = dir
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase();
        // The truncated block runs on into the next variable: an entry that starts `PATHEXT=`
        // ends PATH. A folder such as `C:\tools\pathext=x` is still a folder.
        if key.starts_with("pathext=") {
            break;
        }
        if seen.insert(key) {
            out.push(dir);
        }
    }
    out
}

pub fn pathext_string() -> String {
    match std::env::var("PATHEXT") {
        Ok(v) if !v.is_empty() && !v.to_ascii_lowercase().contains("path=") => v,
        _ => ".COM;.EXE;.BAT;.CMD".to_string(),
    }
}

fn pathext() -> Vec<String> {
    pathext_string()
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

const RUSTUP_TOOLS: &[&str] = &[
    "cargo",
    "rustc",
    "rustdoc",
    "cargo-clippy",
    "cargo-fmt",
    "rustfmt",
    "clippy-driver",
    "rust-analyzer",
];

pub struct RustupTarget {
    pub exe: PathBuf,
    pub bin: PathBuf,
    pub toolchain: String,
}

struct RustupSettings {
    default_toolchain: Option<String>,
    overrides: Vec<String>,
}

/// Resolve a rustup proxy to the real toolchain binary.
///
/// Returns None whenever rustup would have made a context-dependent choice:
/// `+toolchain` arguments, a rust-toolchain file, a directory override, or a
/// missing toolchain. The caller then keeps the proxy, so behavior is unchanged.
pub fn rustup_direct(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    envs: &[(String, String)],
) -> Option<RustupTarget> {
    // `RUSTUP_TOOLCHAIN=nightly cargo build`: the proxy honours the variable, the real binary does not.
    if envs
        .iter()
        .any(|(k, _)| ["RUSTUP_TOOLCHAIN", "RUSTUP_HOME", "CARGO_HOME", "PATH"].iter().any(|n| k.eq_ignore_ascii_case(n)))
    {
        return None;
    }
    let tool = rustup_tool(program)?;
    if args.first().is_some_and(|a| a.starts_with('+')) {
        return None;
    }
    let Target::Direct { exe, prefix } = resolve(program, cwd) else {
        return None;
    };
    if !prefix.is_empty() || !is_rustup_proxy(&exe) {
        return None;
    }
    let cwd = cwd
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())?;
    if has_toolchain_file(&cwd) {
        return None;
    }
    let settings = read_settings();
    if under_override(&cwd, &settings.overrides) {
        return None;
    }

    let toolchain = std::env::var("RUSTUP_TOOLCHAIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or(settings.default_toolchain)?;
    let root = if Path::new(&toolchain).is_absolute() {
        PathBuf::from(&toolchain)
    } else {
        rustup_home()?.join("toolchains").join(&toolchain)
    };
    let bin = root.join("bin");
    let exe = bin.join(format!("{tool}.exe"));
    if !exe.is_file() {
        return None;
    }
    Some(RustupTarget {
        exe,
        bin,
        toolchain,
    })
}

pub(crate) fn rustup_tool(program: &str) -> Option<&'static str> {
    let file = Path::new(program).file_name()?.to_string_lossy();
    let stem = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(&file);
    RUSTUP_TOOLS
        .iter()
        .copied()
        .find(|t| stem.eq_ignore_ascii_case(t))
}

/// A path as it is typed: `canonicalize` gives `\\?\C:\x`, and `\\?\UNC\server\share` for `\\server\share`.
pub(crate) fn plain_path(s: &str) -> Cow<'_, str> {
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")) => Cow::Owned(format!(r"\\{}", &rest[4..])),
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => Cow::Borrowed(rest),
        _ => Cow::Borrowed(s),
    }
}

/// `p` as the NUL-terminated UTF-16 a Windows call takes.
pub(crate) fn wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// `USERPROFILE` on Windows, `HOME` elsewhere: every home-relative path and guard rule goes through here.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|h| !h.is_empty()))
        .map(PathBuf::from)
}

fn rustup_home() -> Option<PathBuf> {
    std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".rustup")))
}

/// `CARGO_HOME`, else `~/.cargo`; cargo reads an empty `CARGO_HOME` as unset.
pub(crate) fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".cargo")))
}

fn is_rustup_proxy(exe: &Path) -> bool {
    cargo_home().is_some_and(|h| proxy_of(exe, &h.join("bin")))
}

/// rustup installs each proxy as a hard link (or copy) of `rustup.exe` in `bin`. A custom
/// `cargo.exe` dropped in the same folder is a different program, and its size gives it away.
fn proxy_of(exe: &Path, bin: &Path) -> bool {
    if exe.parent().map(norm_path) != Some(norm_path(bin)) {
        return false;
    }
    let len = |p: &Path| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len());
    len(&bin.join("rustup.exe")).is_some_and(|r| len(exe) == Some(r))
}

fn has_toolchain_file(cwd: &Path) -> bool {
    cwd.ancestors().any(|dir| {
        dir.join("rust-toolchain").is_file() || dir.join("rust-toolchain.toml").is_file()
    })
}

fn read_settings() -> RustupSettings {
    let Some(home) = rustup_home() else {
        return RustupSettings {
            default_toolchain: None,
            overrides: Vec::new(),
        };
    };
    let text = std::fs::read_to_string(home.join("settings.toml")).unwrap_or_default();
    parse_settings(&text)
}

fn parse_settings(text: &str) -> RustupSettings {
    let mut default_toolchain = None;
    let mut overrides = Vec::new();
    let mut in_overrides = false;
    for line in text.lines() {
        let line = crate::setup::toml::strip_comment(line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_overrides = line == "[overrides]";
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = unquote(key);
        if in_overrides {
            if !key.is_empty() {
                overrides.push(norm_path_str(&key));
            }
        } else if key == "default_toolchain" {
            let value = unquote(value);
            if !value.is_empty() {
                default_toolchain = Some(value);
            }
        }
    }
    RustupSettings {
        default_toolchain,
        overrides,
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"'))
            || (s.starts_with('\'') && s.ends_with('\'')))
    {
        let inner = &s[1..s.len() - 1];
        inner.replace("\\\\", "\\").replace("\\\"", "\"")
    } else {
        s.to_string()
    }
}

fn norm_path(p: &Path) -> String {
    norm_path_str(&p.to_string_lossy())
}

fn norm_path_str(s: &str) -> String {
    // rustup and canonicalize hand out `\\?\C:\x`; it is the same place as `C:\x`.
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    let mut s = s.replace('\\', "/").to_ascii_lowercase();
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    s.trim_end_matches('/').to_string()
}

fn under_override(cwd: &Path, overrides: &[String]) -> bool {
    let cwd = norm_path(cwd);
    overrides
        .iter()
        .any(|o| cwd == *o || cwd.starts_with(&format!("{o}/")))
}

fn classify(p: PathBuf) -> Target {
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "ps1" {
        return Target::Ps1(p);
    }

    if ext == "cmd" || ext == "bat" {
        if let Some(t) = node_target(&p) {
            return t;
        }
        if let Some(t) = generic_shim(&p) {
            return t;
        }
        return Target::Shim(p);
    }

    if let Some(t) = de_trampoline(&p) {
        return t;
    }
    // A console-script launcher is `python.exe <launcher>`: exact launcher semantics
    // (sys.argv[0] and sys.path[0] both stay the launcher) in one process fewer.
    if let Some(interpreter) = crate::python::launcher_interpreter(&p) {
        return Target::Direct {
            exe: interpreter,
            prefix: vec![p.to_string_lossy().into_owned()],
        };
    }

    Target::Direct {
        exe: p,
        prefix: Vec::new(),
    }
}

/// Git for Windows ships launchers in `cmd` and `bin` that start the real programs in `ucrt64\bin` or `mingw64\bin`.
/// Going straight there saves a process. Told by the folders, not by the name `Git`: Scoop and a portable Git call theirs otherwise.
fn de_trampoline(p: &Path) -> Option<Target> {
    let dir = p.parent()?;
    if !dir.file_name().is_some_and(|d| d.eq_ignore_ascii_case("cmd") || d.eq_ignore_ascii_case("bin")) {
        return None;
    }
    let root = dir.parent()?;
    let exe = root.join(flavor_with_git(root)?).join("bin").join(p.file_name()?);
    exe.is_file().then(|| Target::Direct { exe, prefix: Vec::new() })
}

/// npm/npx/pnpm/yarn are .cmd trampolines that spawn cmd.exe then node.exe.
/// Run node + the JS entrypoint directly: one spawn instead of three.
fn node_target(shim: &Path) -> Option<Target> {
    let dir = shim.parent()?;
    let stem = shim.file_stem()?.to_str()?.to_ascii_lowercase();

    let mappings: &[(&str, &[&str])] = &[
        ("npm", &["node_modules/npm/bin/npm-cli.js"]),
        ("npx", &["node_modules/npm/bin/npx-cli.js"]),
        ("pnpm", &["node_modules/pnpm/bin/pnpm.cjs", "node_modules/corepack/dist/pnpm.js"]),
        ("yarn", &["node_modules/yarn/bin/yarn.js", "yarn.js"]),
        ("yarnpkg", &["node_modules/yarn/bin/yarn.js", "yarn.js"]),
        ("tsc", &["node_modules/typescript/bin/tsc"]),
        ("tsx", &["node_modules/tsx/dist/cli.mjs"]),
    ];

    let scripts = mappings.iter().find(|(n, _)| *n == stem).map(|(_, s)| *s)?;
    // Only a shim npm or cmd-shim wrote, launching the script mapped here: a hand-made
    // `npm.cmd`/`tsc.cmd` wrapper has logic (or a different script) that must keep running.
    let text = std::fs::read_to_string(shim).ok()?;
    if !(plain_shim(&text) || text.trim_start().starts_with(":: Created by npm, please don't edit manually.")) {
        return None;
    }
    let launches = text.to_ascii_lowercase().replace('/', "\\");

    let node = if dir.join("node.exe").is_file() {
        dir.join("node.exe")
    } else {
        find_on_path("node")?
    };

    // npm/npx shims first try `<global prefix>\node_modules\npm\bin\*-cli.js`
    // and only then fall back to the copy bundled with Node. Skipping that
    // check silently runs a different npm version from the one the shell uses.
    let prefer_global = matches!(stem.as_str(), "npm" | "npx");
    let prefix = if prefer_global { global_prefix() } else { None };

    for rel in scripts {
        let bundled = dir.join(rel.replace('/', "\\"));
        if bundled.is_file() && launches.contains(&rel.replace('/', "\\")) {
            let script = if prefer_global {
                pick_npm_script(bundled, prefix.as_deref(), rel)
            } else {
                bundled
            };
            return Some(Target::Direct {
                exe: node,
                prefix: vec![script.to_string_lossy().into_owned()],
            });
        }
    }
    None
}

/// The global prefix npm would use, in its precedence order: environment,
/// user `.npmrc`, then the Windows default.
fn global_prefix() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("NPM_CONFIG_PREFIX").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    if let Some(home) = home_dir() {
        if let Some(p) = npmrc_prefix(&home.join(".npmrc")) {
            return Some(p);
        }
    }
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("npm"))
}

fn npmrc_prefix(path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut prefix = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("prefix") {
            let value = unquote(value);
            if !value.is_empty() {
                prefix = Some(PathBuf::from(value));
            }
        }
    }
    prefix
}

fn pick_npm_script(bundled: PathBuf, prefix: Option<&Path>, rel: &str) -> PathBuf {
    let Some(prefix) = prefix else {
        return bundled;
    };
    let candidate = prefix.join(rel.replace('/', "\\"));
    if candidate.is_file() {
        candidate
    } else {
        bundled
    }
}

/// True only when every line is the stock cmd-shim boilerplate and exactly one line launches
/// `prog [script] %*`. Anything else (`set FOO_HOME=`, `cd`, `if`, node flags) is script logic
/// that unwrapping would drop, so that file runs through cmd.exe as written.
fn plain_shim(text: &str) -> bool {
    const BOILER: &[&str] = &[
        "@echo off", "echo off", "goto start", ":find_dp0", "set dp0=%~dp0", "exit /b", ":start",
        "setlocal", "call :find_dp0", "endlocal", "if exist \"%dp0%\\node.exe\" (",
        "set \"_prog=%dp0%\\node.exe\"", ") else (", "set \"_prog=node\"",
        "set pathext=%pathext:;.js;=;%", ")",
    ];
    let mut launches = 0;
    for raw in text.lines() {
        let l = raw.trim().to_ascii_lowercase();
        if l.is_empty() || l.starts_with("rem ") || l.starts_with("@rem") || l.starts_with("::") || BOILER.contains(&l.as_str()) {
            continue;
        }
        launches += 1;
        if !l.contains("%*") || !launch_shape(raw.trim()) {
            return false;
        }
    }
    launches == 1
}

/// `[endlocal & goto ... &] ["prog"|node] ["script"] %*`, nothing else.
fn launch_shape(line: &str) -> bool {
    let line = line.trim_start_matches('@');
    let lead = line.find('"').unwrap_or(line.len());
    let (pre, rest) = line.split_at(lead);
    let pre = pre.trim().to_ascii_lowercase();
    if !(pre.is_empty() || pre == "endlocal & goto #_undefined_# 2>nul || title %comspec% &" || pre == "node") {
        return false;
    }
    let mut toks: Vec<(String, bool)> = Vec::new();
    let (mut cur, mut was_quoted, mut quoted) = (String::new(), false, false);
    for ch in rest.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() || was_quoted {
                    toks.push((std::mem::take(&mut cur), was_quoted));
                    was_quoted = false;
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() || was_quoted {
        toks.push((cur, was_quoted));
    }
    let n = toks.len();
    (1..=3).contains(&n)
        && toks[n - 1] == ("%*".to_string(), false)
        && toks[..n - 1].iter().all(|t| t.1)
        && (n > 1 || pre == "node")
}

/// Any npm/Scoop-style .cmd shim: read it, find the real script/executable it
/// launches, and skip cmd.exe. Covers every Node CLI, not just the ones above.
fn generic_shim(shim: &Path) -> Option<Target> {
    let text = std::fs::read_to_string(shim).ok()?;
    if text.len() > 64 * 1024 || !plain_shim(&text) {
        return None;
    }
    let dir = shim.parent()?;
    let mut js: Option<PathBuf> = None;
    let mut exe: Option<PathBuf> = None;

    // Only the launch line: every quoted word on it must be accounted for below, or unwrapping
    // would silently drop an argument (`"%~dp0python.exe" "%~dp0script.py" %*`).
    let launch = text.lines().find(|l| l.contains("%*"))?;
    for token in launch.split('"').skip(1).step_by(2) {
        let raw = token.trim();
        if raw.is_empty() || raw.contains("%*") || raw.eq_ignore_ascii_case("%_prog%") {
            continue;
        }
        if !(raw.contains("%~dp0") || raw.contains("%dp0%")) {
            return None; // a fixed argument such as "serve"
        }
        let cleaned = raw.replace("%~dp0", "").replace("%dp0%", "");
        let cleaned = cleaned.trim_start_matches(['\\', '/']);
        if cleaned.contains('%') {
            return None; // unresolved variable
        }
        let lower = cleaned.to_ascii_lowercase();
        let is_js = lower.ends_with(".js") || lower.ends_with(".cjs") || lower.ends_with(".mjs");
        let is_exe = lower.ends_with(".exe");
        if !is_js && !is_exe {
            return None; // a script this unwrapper cannot run (`.py`, ...)
        }
        let candidate = dir.join(cleaned.replace('/', "\\"));
        if !candidate.is_file() {
            return None;
        }
        if is_exe {
            // Skip the interpreter itself; we want the payload.
            if lower.ends_with("node.exe") || lower.ends_with("cmd.exe") {
                continue;
            }
            if exe.is_none() {
                exe = Some(candidate);
            }
        } else {
            // Last JS path in the file is the one actually executed.
            js = Some(candidate);
        }
    }

    if let Some(script) = js {
        let prefix = vec![script.to_string_lossy().into_owned()];
        // A non-node exe that takes the script (`bun.exe cli.js`) keeps its own interpreter.
        if let Some(e) = exe {
            return Some(Target::Direct { exe: e, prefix });
        }
        let node = if dir.join("node.exe").is_file() {
            dir.join("node.exe")
        } else {
            find_on_path("node")?
        };
        return Some(Target::Direct { exe: node, prefix });
    }
    exe.map(|e| Target::Direct {
        exe: e,
        prefix: Vec::new(),
    })
}

/// Locate Git Bash without going through WSL's system32\bash.exe (cached with liveness check).
pub fn git_bash() -> Option<PathBuf> {
    static BASH: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    let lock = BASH.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(p) = guard.as_ref() {
            if p.is_file() {
                return Some(p.clone());
            }
        }
    }
    const CANDIDATES: &[&str] = &[
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ];
    let found = CANDIDATES
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .or_else(|| find_on_path("git").and_then(|git| git_root_above(&git)).and_then(|root| bash_in(&root)));
    if let Ok(mut guard) = lock.lock() {
        *guard = found.clone();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_value_drops_trailing_comment() {
        let s = parse_settings("default_toolchain = \"stable\" # active\n");
        assert_eq!(s.default_toolchain.as_deref(), Some("stable"));
    }

    #[test]
    fn a_verbatim_path_is_the_same_place_as_the_plain_one() {
        assert_eq!(norm_path_str(r"\\?\C:\Users\Me\"), norm_path_str(r"c:/users/me"));
    }

    #[test]
    fn a_plain_path_is_one_every_program_can_open() {
        for (path, plain) in [
            (r"\\?\C:\a\b.txt", r"C:\a\b.txt"),
            (r"\\?\UNC\srv\share\a.txt", r"\\srv\share\a.txt"),
            (r"\\?\unc\srv\share", r"\\srv\share"),
        ] {
            assert_eq!(plain_path(path), plain);
        }
        for same in [r"C:\a", r"\\srv\share", r"a\b", "", r"\\?\", r"\\?\Volume{1b3b1146-4076-11e1-84aa-806e6f6e6963}\a", r"\\?\UNCle\a"] {
            assert_eq!(plain_path(same), same);
        }
    }
    use std::fs;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("qx-resolve-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn directory_listing_finds_what_per_extension_stats_find() {
        let exts = pathext();
        let d = tmp("listing");
        for f in ["tool.exe", "tool.cmd", "only.CMD", "bare.exe", "script", "shy.com"] {
            fs::write(d.join(f), "x").unwrap();
        }
        fs::create_dir(d.join("dirname.exe")).unwrap();
        for name in ["tool", "TOOL", "only", "bare.exe", "script", "dirname", "shy", "missing"] {
            assert_eq!(find_in_dir(&d, name, &exts), stat_dir(&d, name, &exts), "{name}");
        }
        assert_eq!(find_in_dir(&d.join("nope"), "tool", &exts), None);
        let _ = fs::remove_dir_all(&d);
        // and on the real PATH, for names that exist on most machines and one that does not
        for name in ["cmd", "powershell", "where", "git", "cargo", "qx", "no-such-program-zz"] {
            for dir in path_dirs() {
                assert_eq!(find_in_dir(dir, name, &exts), stat_dir(dir, name, &exts), "{name} in {}", dir.display());
            }
        }
    }

    #[test]
    fn a_git_launcher_is_skipped_in_any_install_folder() {
        let root = tmp("launcher").join("current");
        let put = |file: &str| {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), "x").unwrap();
        };
        ["bin/git.exe", "bin/bash.exe", "usr/bin/git.exe"].into_iter().for_each(put);
        let real = |p: &str| match de_trampoline(&root.join(p)) {
            Some(Target::Direct { exe, .. }) => Some(exe),
            _ => None,
        };
        // A toolchain with two programs of one name and no Git: they are two programs.
        ["bin/gdb.exe", "mingw64/bin/gdb.exe"].into_iter().for_each(put);
        assert_eq!(real("bin/gdb.exe"), None);
        // MSYS2 with its own Git package.
        put("clangarm64/bin/git.exe");
        assert_eq!(real("bin/git.exe"), None);
        put("cmd/git.exe");
        for flavor in ["mingw64", "ucrt64"] {
            // The second time it is a new Git over the old one.
            put(&format!("{flavor}/bin/git.exe"));
            for launcher in ["cmd/git.exe", "bin/git.exe", "CMD/git.exe"] {
                assert_eq!(real(launcher), Some(root.join(flavor).join("bin").join("git.exe")), "{launcher}");
            }
        }
        for program in ["mingw64/bin/git.exe", "usr/bin/git.exe", "bin/bash.exe"] {
            assert_eq!(real(program), None, "{program}");
        }
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn the_launcher_adds_its_config_file_to_msys() {
        let git = tmp("config");
        let msys = |own: Option<&str>| {
            let own = own.map(OsString::from);
            let vars = git_launcher_env(&git, &|key| if key == "MSYS" { own.clone() } else { None });
            vars.into_iter().find(|(key, _)| *key == "MSYS").map(|(_, v)| v)
        };
        assert_eq!(msys(Some("own")), None);
        fs::create_dir_all(git.join("etc")).unwrap();
        fs::write(git.join("etc/git-bash.config"), "# x\r\nMSYS=a\r\nMSYS=b:c\n").unwrap();
        assert_eq!(msys(None), Some("b:c a".into()));
        assert_eq!(msys(Some("own")), Some("b:c a own".into()));
        let _ = fs::remove_dir_all(&git);
    }

    #[test]
    fn parses_standard_npm_shim() {
        let d = tmp("shim");
        let script = d.join("node_modules").join("pkg").join("bin").join("cli.js");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "console.log(1)").unwrap();
        let shim = d.join("tool.cmd");
        fs::write(
            &shim,
            "@ECHO off\n\"%_prog%\"  \"%dp0%\\node_modules\\pkg\\bin\\cli.js\" %*\n",
        )
        .unwrap();

        match generic_shim(&shim) {
            Some(Target::Direct { exe, prefix }) => {
                assert!(exe.to_string_lossy().to_ascii_lowercase().ends_with("node.exe"));
                assert_eq!(prefix.len(), 1);
                assert!(prefix[0].ends_with("cli.js"));
            }
            _ => panic!("shim was not unwrapped"),
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn resolves_real_program_twice() {
        let first = resolve("cmd", None);
        assert!(matches!(first, Target::Direct { .. }));
        let second = resolve("cmd", None);
        assert!(matches!(second, Target::Direct { .. }));
    }

    #[test]
    fn path_dirs_have_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for dir in path_dirs() {
            let key = dir
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_ascii_lowercase();
            assert!(seen.insert(key), "duplicate path dir: {}", dir.display());
        }
    }

    #[test]
    fn prefers_last_js_target() {
        let d = tmp("lastjs");
        fs::create_dir_all(d.join("node_modules").join("pkg").join("bin")).unwrap();
        fs::write(d.join("first.js"), "").unwrap();
        fs::write(d.join("last.js"), "").unwrap();
        let shim = d.join("tool.cmd");
        fs::write(
            &shim,
            "@echo off\n@rem \"%~dp0\\first.js\"\n\"%~dp0\\last.js\" %*\n",
        )
        .unwrap();
        match generic_shim(&shim) {
            Some(Target::Direct { prefix, .. }) => assert!(prefix[0].ends_with("last.js")),
            _ => panic!("not unwrapped"),
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn npmrc_prefix_is_read() {
        let d = tmp("npmrcprefix");
        let f = d.join(".npmrc");
        fs::write(&f, "strict-ssl=false\nprefix=C:\\Users\\me\\AppData\\Roaming\\npm\n").unwrap();
        assert_eq!(
            npmrc_prefix(&f).unwrap(),
            PathBuf::from(r"C:\Users\me\AppData\Roaming\npm")
        );
        fs::write(&f, "prefix=\"C:/tools/npm\"\n").unwrap();
        assert_eq!(npmrc_prefix(&f).unwrap(), PathBuf::from("C:/tools/npm"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn npm_prefers_global_prefix_cli() {
        let d = tmp("globalnpm");
        let rel = "node_modules/npm/bin/npm-cli.js";
        let bundled = d.join("nodejs").join(rel.replace('/', "\\"));
        fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        fs::write(&bundled, "").unwrap();
        let prefix = d.join("roaming").join("npm");
        assert_eq!(
            pick_npm_script(bundled.clone(), Some(&prefix), rel),
            bundled
        );
        assert_eq!(pick_npm_script(bundled.clone(), None, rel), bundled);
        let global = prefix.join(rel.replace('/', "\\"));
        fs::create_dir_all(global.parent().unwrap()).unwrap();
        fs::write(&global, "").unwrap();
        assert_eq!(
            pick_npm_script(bundled, Some(&prefix), rel),
            global
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn parses_rustup_settings_and_overrides() {
        let text = r#"
version = "12"
default_toolchain = "stable-x86_64-pc-windows-msvc"
[overrides]
"C:\\work\\old" = "1.88-x86_64-pc-windows-msvc"
"#;
        let s = parse_settings(text);
        assert_eq!(
            s.default_toolchain.as_deref(),
            Some("stable-x86_64-pc-windows-msvc")
        );
        assert!(under_override(
            Path::new(r"C:\WORK\old\sub"),
            &s.overrides
        ));
        assert!(!under_override(
            Path::new(r"C:\work\older"),
            &s.overrides
        ));
        assert_eq!(
            rustup_tool(r"C:\Users\USER\.cargo\bin\cargo.exe"),
            Some("cargo")
        );
    }

    #[test]
    fn explicit_paths_resolve_against_the_call_cwd_and_pathext() {
        let d = tmp("explicit");
        fs::create_dir_all(d.join("bin")).unwrap();
        fs::write(d.join("bin").join("x.cmd"), "@echo hi\r\n").unwrap();
        fs::write(d.join("bin").join("x"), "#!/bin/sh\n").unwrap();
        fs::write(d.join("node.exe"), "").unwrap();
        match resolve("./bin/x.cmd", Some(&d)) {
            Target::Shim(p) => assert!(!p.to_string_lossy().contains('/'), "{}", p.display()),
            _ => panic!("relative .cmd must resolve against the cwd"),
        }
        match resolve("bin/x", Some(&d)) {
            Target::Shim(p) => assert!(p.to_string_lossy().ends_with("x.cmd")),
            _ => panic!("PATHEXT comes before the bare name"),
        }
        let bare = d.join("node").to_string_lossy().into_owned();
        assert!(matches!(resolve(&bare, None), Target::Direct { .. }));
        fs::remove_file(d.join("bin").join("x.cmd")).unwrap();
        assert!(matches!(resolve("bin/x", Some(&d)), Target::Missing), "never the sh script");
    }

    #[test]
    fn a_shim_with_script_logic_is_not_unwrapped() {
        let d = tmp("logic");
        fs::write(d.join("foo.exe"), "").unwrap();
        let shim = d.join("foo.cmd");
        let set = |body: &str| fs::write(&shim, body).unwrap();
        set("@echo off\r\n\"%~dp0foo.exe\" %*\r\n");
        assert!(generic_shim(&shim).is_some());
        for logic in [
            "@echo off\r\nset FOO_HOME=%~dp0data\r\n\"%~dp0foo.exe\" %*\r\n",
            "@echo off\r\ncd /d %~dp0\r\n\"%~dp0foo.exe\" %*\r\n",
            "@echo off\r\n\"%~dp0foo.exe\" --flag %*\r\n",
            "@echo off\r\nif exist x (echo y)\r\n\"%~dp0foo.exe\" %*\r\n",
        ] {
            set(logic);
            assert!(generic_shim(&shim).is_none(), "{logic}");
        }
    }

    #[test]
    fn the_rustup_shortcut_yields_to_a_toolchain_env_prefix() {
        // `RUSTUP_TOOLCHAIN=nightly cargo build` must reach the proxy, which honours the variable;
        // the shortcut would have run the default toolchain's cargo.
        let none: &[(String, String)] = &[];
        if rustup_direct("cargo", &[], None, none).is_none() {
            println!("skip: no rustup default toolchain resolves here");
            return;
        }
        for name in ["RUSTUP_TOOLCHAIN", "rustup_home", "Cargo_Home"] {
            let envs = [(name.to_string(), "x".to_string())];
            assert!(rustup_direct("cargo", &[], None, &envs).is_none(), "{name}");
        }
        let unrelated = [("RUST_LOG".to_string(), "debug".to_string())];
        assert!(rustup_direct("cargo", &[], None, &unrelated).is_some());
    }

    #[test]
    fn a_bare_name_that_already_carries_cmd_or_bat_resolves() {
        let d = tmp("bare-ext");
        fs::write(d.join("tool.cmd"), "@echo hi\r\n").unwrap();
        fs::write(d.join("tool2.bat"), "@echo hi\r\n").unwrap();
        fs::write(d.join("plain"), "#!/bin/sh\n").unwrap();
        fs::write(d.join("notes.txt"), "x").unwrap();
        let exts = pathext();
        for (name, file) in [("tool.cmd", "tool.cmd"), ("tool2.bat", "tool2.bat")] {
            assert_eq!(find_in_dir(&d, name, &exts), Some(d.join(file)), "find_in_dir {name}");
            assert_eq!(stat_dir(&d, name, &exts), Some(d.join(file)), "stat_dir {name}");
        }
        // an extensionless sh script and a non-executable extension are still not programs
        assert_eq!(find_in_dir(&d, "plain", &exts), None);
        assert_eq!(find_in_dir(&d, "notes.txt", &exts), None);
        assert_eq!(stat_dir(&d, "plain", &exts), None);
    }

    #[test]
    fn a_shim_with_a_quoted_script_it_cannot_run_is_not_unwrapped() {
        let d = tmp("quoted");
        for f in ["python.exe", "script.py", "foo.exe", "bun.exe", "cli.js"] {
            fs::write(d.join(f), "").unwrap();
        }
        let shim = d.join("t.cmd");
        for body in [
            "@\"%~dp0python.exe\" \"%~dp0script.py\" %*\r\n",
            "@\"%~dp0foo.exe\" \"serve\" %*\r\n",
        ] {
            fs::write(&shim, body).unwrap();
            assert!(generic_shim(&shim).is_none(), "{body}");
        }
        // a non-node exe that takes a script keeps its own interpreter
        fs::write(&shim, "@\"%~dp0bun.exe\" \"%~dp0cli.js\" %*\r\n").unwrap();
        match generic_shim(&shim) {
            Some(Target::Direct { exe, prefix }) => {
                assert_eq!(exe, d.join("bun.exe"));
                assert_eq!(prefix, vec![d.join("cli.js").to_string_lossy().into_owned()]);
            }
            _ => panic!("bun.exe + cli.js must stay bun.exe"),
        }
    }

    #[test]
    fn git_bash_is_found_from_the_git_on_path() {
        let root = tmp("gitroot");
        fs::create_dir_all(root.join("cmd")).unwrap();
        fs::create_dir_all(root.join("usr").join("bin")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("cmd").join("git.exe"), "").unwrap();
        fs::write(root.join("bin").join("bash.exe"), "").unwrap();
        assert_eq!(git_root_above(&root.join("cmd").join("git.exe")), Some(root.clone()));
        assert_eq!(bash_in(&root), Some(root.join("bin").join("bash.exe")));
        fs::remove_file(root.join("bin").join("bash.exe")).unwrap();
        fs::write(root.join("usr").join("bin").join("bash.exe"), "").unwrap();
        assert_eq!(bash_in(&root), Some(root.join("usr").join("bin").join("bash.exe")));
    }

    #[test]
    fn coreutil_fallback_is_limited_to_coreutils() {
        // Only names Git for Windows actually ships in usr\bin, so a typo never resolves.
        assert!(git_coreutil("git").is_none());
        assert!(git_coreutil("notepad").is_none());
        assert!(git_coreutil("node").is_none());
        if let Some(wc) = git_coreutil("WC") {
            assert!(wc.is_file());
            assert!(wc.to_string_lossy().to_ascii_lowercase().ends_with(r"usr\bin\wc.exe"));
        }
    }

    #[test]
    fn a_coreutil_resolves_when_the_path_has_none() {
        // A name qx declines as a built-in and that is absent from PATH still resolves when Git
        // ships it; the resolve() fallback is what a declined built-in relies on.
        if git_coreutil("wc").is_none() {
            println!("skip: Git for Windows coreutils are not installed here");
            return;
        }
        let direct = find_on_path("wc");
        if direct.is_none() {
            assert!(matches!(resolve("wc", None), Target::Direct { .. }));
        }
    }

    #[test]
    fn a_bare_name_resolves_in_the_call_folder_and_relative_path_entries() {
        let d = tmp("cwdtool");
        fs::create_dir_all(d.join("rel")).unwrap();
        fs::write(d.join("qxcwdtool.exe"), "").unwrap();
        fs::write(d.join("rel").join("qxreltool.cmd"), "@echo hi\r\n").unwrap();
        match resolve("qxcwdtool", Some(&d)) {
            Target::Direct { exe, .. } => assert_eq!(exe, d.join("qxcwdtool.exe")),
            _ => panic!("a program in the call's folder must resolve"),
        }
        assert!(matches!(resolve("qxcwdtool", None), Target::Missing), "never cached for another folder");
        assert_eq!(
            beside_cwd("qxreltool", &[PathBuf::from("rel")], Some(&d)),
            Some(d.join("rel").join("qxreltool.cmd"))
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_replacement_path_is_the_only_one_searched() {
        let d = tmp("onlypath");
        fs::write(d.join("qxonlytool.cmd"), "@echo hi\r\n").unwrap();
        let dirs = [d.clone()];
        assert!(matches!(resolve_only("cmd", &dirs, Some(&d)), Target::Missing), "cmd.exe is not on that PATH");
        assert!(matches!(resolve_only("qxonlytool", &dirs, None), Target::Shim(_)));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_name_with_its_extension_means_that_file() {
        let d = tmp("exact-ext");
        for f in ["tool.exe", "tool.exe.com", "s.ps1"] {
            fs::write(d.join(f), "x").unwrap();
        }
        let exts = pathext();
        assert_eq!(find_in_dir(&d, "tool.exe", &exts), Some(d.join("tool.exe")));
        assert_eq!(stat_dir(&d, "tool.exe", &exts), Some(d.join("tool.exe")));
        assert_eq!(find_in_dir(&d, "s.ps1", &exts), Some(d.join("s.ps1")));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hand_made_npm_wrapper_is_not_bypassed() {
        let d = tmp("npmwrap");
        let cli = d.join("node_modules").join("npm").join("bin").join("npm-cli.js");
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::write(&cli, "").unwrap();
        fs::write(d.join("node.exe"), "").unwrap();
        let shim = d.join("npm.cmd");
        let launch = "\"%~dp0\\node.exe\" \"%~dp0\\node_modules\\npm\\bin\\npm-cli.js\" %*\r\n";
        fs::write(&shim, format!("@echo off\r\nset NODE_OPTIONS=--max-old-space-size=8192\r\n{launch}")).unwrap();
        assert!(node_target(&shim).is_none(), "the wrapper's own setting would be lost");
        fs::write(&shim, format!(":: Created by npm, please don't edit manually.\r\n@ECHO OFF\r\n{launch}")).unwrap();
        assert!(matches!(node_target(&shim), Some(Target::Direct { .. })));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn only_a_copy_of_rustup_is_a_proxy() {
        let bin = tmp("proxy");
        fs::write(bin.join("rustup.exe"), "rustup-bytes").unwrap();
        fs::write(bin.join("cargo.exe"), "rustup-bytes").unwrap();
        fs::write(bin.join("rustc.exe"), "custom").unwrap();
        assert!(proxy_of(&bin.join("cargo.exe"), &bin));
        assert!(!proxy_of(&bin.join("rustc.exe"), &bin));
        let _ = fs::remove_dir_all(&bin);
    }

    #[test]
    fn a_tool_is_searched_for_again_only_when_its_file_is_gone() {
        let dir = tmp("missing");
        let tool = dir.join("ls.exe");
        fs::write(&tool, "x").unwrap();
        let searches = std::cell::Cell::new(0);
        let known: Places = Mutex::new(Vec::new());
        let ask = || {
            missing(&known, "ls", |_| {
                searches.set(searches.get() + 1);
                tool.is_file().then(|| tool.clone())
            })
        };
        assert_eq!((ask(), ask(), searches.get()), (false, false, 1));
        fs::remove_file(&tool).unwrap();
        assert_eq!((ask(), ask(), searches.get()), (true, true, 2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_an_entry_starting_pathext_ends_path() {
        let dirs = split_path_dirs(r"C:\tools\pathext=helpers;C:\b;PATHEXT=.COM;.EXE");
        assert_eq!(dirs, vec![PathBuf::from(r"C:\tools\pathext=helpers"), PathBuf::from(r"C:\b")]);
    }
}
