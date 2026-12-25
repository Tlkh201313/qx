//! Where the repository is, whose it is, what its settings say, and its refs.

use super::objects::Objects;
use super::{read_if_there, there, unhex, Oid};
use crate::resolve::{self, Target};
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

pub(super) struct Repo {
    /// The root of the files.
    pub top: PathBuf,
    /// The folder of the call below it: empty, or with a `/` at its end.
    pub prefix: String,
    /// `HEAD` and the index of this worktree.
    pub dir: PathBuf,
    /// Refs, objects and settings, which all worktrees share.
    pub common: PathBuf,
    pub config: Config,
    packed_refs: OnceCell<Option<String>>,
}

/// Variables of git's that change none of the answers here; any other one that is set does, or may.
const HARMLESS: &[&str] = &[
    "GIT_EDITOR", "GIT_SEQUENCE_EDITOR", "GIT_TERMINAL_PROMPT", "GIT_ASKPASS", "GIT_SSH", "GIT_SSH_COMMAND", "GIT_SSH_VARIANT",
    "GIT_OPTIONAL_LOCKS", "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_AUTHOR_DATE", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE", "GIT_PAGER", "GIT_MERGE_AUTOEDIT", "GIT_INSTALL_ROOT", "GIT_LFS_SKIP_SMUDGE", "GIT_LFS_PATH",
];

/// Variables that say where git and its settings are, and in which language it speaks.
const DECIDING: &[&str] = &["PATH", "HOME", "USERPROFILE", "HOMEDRIVE", "HOMEPATH", "XDG_CONFIG_HOME", "PROGRAMDATA"];

impl Repo {
    pub(super) fn open(dir: &Path, envs: &[(String, String)]) -> Option<Repo> {
        let ours = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?.to_ascii_uppercase(), v)));
        let call = envs.iter().map(|(k, v)| (k.to_ascii_uppercase(), v.into()));
        for (key, value) in ours.chain(call) {
            let git = key.starts_with("GIT_") && !HARMLESS.contains(&key.as_str());
            let words = matches!(key.as_str(), "LANG" | "LANGUAGE") || key.starts_with("LC_");
            let english = value.to_str().is_some_and(|v| matches!(v, "" | "C" | "POSIX" | "C.UTF-8") || v.starts_with("en"));
            if git || (words && !english) {
                return None;
            }
        }
        if envs.iter().any(|(k, _)| DECIDING.iter().any(|d| k.eq_ignore_ascii_case(d))) {
            return None;
        }

        let here = long_path(dir)?;
        let mut top = here.clone();
        let (dir, file) = loop {
            let at = top.join(".git");
            match std::fs::symlink_metadata(&at) {
                Ok(md) if is_link(&md) => return None,
                Ok(md) if md.is_dir() => break (at, None),
                Ok(_) => {
                    let text = String::from_utf8(std::fs::read(&at).ok()?).ok()?;
                    let to = text.strip_prefix("gitdir: ")?.trim_end_matches(['\n', '\r']);
                    break (top.join(to), Some(at));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
            // Inside a git folder, or a repository without files.
            if there(top.join("HEAD")) || !top.pop() {
                return None;
            }
        };
        let common = match read_if_there(&dir.join("commondir")).ok()? {
            Some(to) => dir.join(std::str::from_utf8(&to).ok()?.trim_end()),
            None => dir.clone(),
        };
        if !common.join("objects").is_dir() || !common.join("refs").is_dir() {
            return None;
        }
        // Git asks for `safe.directory` when another user owns one of these.
        if !owner::is_me(&top) || !owner::is_me(&dir) || !file.is_none_or(|f| owner::is_me(&f)) {
            return None;
        }
        let prefix = here.strip_prefix(&top).ok()?.to_str()?.replace('\\', "/");
        let prefix = if prefix.is_empty() { prefix } else { prefix + "/" };
        if !prefix.is_empty() && !is_real(&here) {
            return None;
        }
        let config = Config::load(&common)?;
        Some(Repo { top, prefix, dir, common, config, packed_refs: OnceCell::new() })
    }

    pub(super) fn objects(&self) -> Option<Objects> {
        if self.packed_refs()?.contains(" refs/replace/") {
            return None;
        }
        Objects::open(&self.common)
    }

    /// The branch `HEAD` names, or `None` inside for a commit of its own.
    pub(super) fn branch(&self) -> Option<Option<String>> {
        let head = String::from_utf8(std::fs::read(self.dir.join("HEAD")).ok()?).ok()?;
        let head = head.strip_suffix('\n')?;
        if unhex(head).is_some() {
            return Some(None);
        }
        let name = head.strip_prefix("ref: refs/heads/")?;
        // Reftable repositories hold a `.invalid` here.
        let plain = !name.is_empty() && !name.starts_with('.') && !name.contains(|c: char| c.is_control() || c.is_whitespace() || c == '\\');
        plain.then(|| Some(name.to_string()))
    }

    pub(super) fn head_oid(&self) -> Option<Oid> {
        match self.branch()? {
            Some(name) => self.find_ref(&format!("refs/heads/{name}"))?,
            None => unhex(std::fs::read_to_string(self.dir.join("HEAD")).ok()?.trim_end()),
        }
    }

    /// The commit a shared ref holds; `Some(None)` when there is no such ref.
    pub(super) fn find_ref(&self, name: &str) -> Option<Option<Oid>> {
        match std::fs::read(self.common.join(name)) {
            Ok(text) => return Some(Some(unhex(std::str::from_utf8(&text).ok()?.trim_end())?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // A folder stands where the file would be: `refs/heads/a` beside a branch `a/b`.
            Err(_) if self.common.join(name).is_dir() => {}
            Err(_) => return None,
        }
        let packed = self.packed_refs()?;
        let ends = format!(" {name}");
        let line = packed.lines().find(|l| l.ends_with(&ends) && l.len() == 40 + ends.len());
        Some(match line {
            Some(l) => Some(unhex(&l[..40])?),
            None => None,
        })
    }

    fn packed_refs(&self) -> Option<&str> {
        let read = || String::from_utf8(read_if_there(&self.common.join("packed-refs")).ok()?.unwrap_or_default()).ok();
        self.packed_refs.get_or_init(read).as_deref()
    }

    /// Whether `short` could also mean another ref than `full`: git then prints a longer name.
    pub(super) fn ambiguous(&self, full: &str, short: &str) -> Option<bool> {
        if there(self.dir.join(short)) || there(self.common.join(short)) {
            return Some(true);
        }
        for rule in ["refs/", "refs/tags/", "refs/heads/", "refs/remotes/"] {
            let name = format!("{rule}{short}");
            if name != full && self.find_ref(&name)?.is_some() {
                return Some(true);
            }
        }
        let head = format!("refs/remotes/{short}/HEAD");
        Some(there(self.common.join(&head)) || self.find_ref(&head)?.is_some())
    }

    /// The ref the branch follows, from its settings; `Some(None)` when it follows none.
    pub(super) fn upstream(&self, branch: &str) -> Option<Option<String>> {
        let remote = self.config.all(&format!("branch.{branch}.remote"));
        let merge = self.config.all(&format!("branch.{branch}.merge"));
        let (remote, merge) = match (&remote[..], &merge[..]) {
            ([], []) | ([_], []) => return Some(None),
            ([r], [m]) => (*r, *m),
            _ => return None,
        };
        if remote == "." {
            return None;
        }
        let name = merge.strip_prefix("refs/heads/")?;
        let specs = self.config.all(&format!("remote.{remote}.fetch"));
        let [spec] = specs[..] else { return None };
        let plain = [format!("+refs/heads/*:refs/remotes/{remote}/*"), format!("+refs/heads/{name}:refs/remotes/{remote}/{name}")];
        plain.iter().any(|p| p == spec).then(|| Some(format!("refs/remotes/{remote}/{name}")))
    }
}

/// `dir` with the names its folders really have, as git finds out where it runs.
fn long_path(dir: &Path) -> Option<PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLongPathNameW(short: *const u16, long: *mut u16, len: u32) -> u32;
    }
    let dir = std::path::absolute(dir).ok()?;
    let mut long = [0u16; 512];
    let n = unsafe { GetLongPathNameW(resolve::wide(&dir).as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    let long = String::from_utf16(long.get(..n).filter(|_| n > 0)?).ok()?;
    let b = long.as_bytes();
    // A share or a `\\?\` path; a folder so deep that its files pass what git can open.
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || &b[1..3] != b":\\" || b.len() > 150 {
        return None;
    }
    Some(PathBuf::from(if b.len() > 3 { long.trim_end_matches('\\') } else { &long }))
}

/// Whether `p` is spelled as the disk has it, through no link and no `subst` drive.
pub(super) fn is_real(p: &Path) -> bool {
    let real = std::fs::canonicalize(p).ok();
    real.and_then(|r| Some(r.to_str()?.strip_prefix(r"\\?\")? == p.to_str()?)).unwrap_or(false)
}

pub(super) fn is_link(md: &std::fs::Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(md) & 0x400 != 0
}

/// Every setting that is set, in the order git reads them: keys in lower case but for the name in quotes.
pub(super) struct Config {
    set: Vec<(String, String)>,
    /// `~/.config/git`, where the user's own ignore rules are unless a setting names another file.
    pub user: PathBuf,
}

/// Sections whose settings change no answer here, whatever they say.
const NO_MATTER: &[&str] = &[
    "add", "alias", "am", "apply", "author", "blame", "branch", "checkout", "clean", "clone", "codex", "commit", "committer", "credential",
    "delta", "difftool", "feature", "fetch", "filter", "fsck", "gc", "ghq", "github", "gitk", "gpg", "grep", "gui", "help", "http", "https", "hub",
    "index", "init", "instaweb", "interactive", "lfs", "maintenance", "man", "merge", "mergetool", "pack", "pager", "protocol", "pull", "push",
    "rebase", "receive", "remote", "rerere", "safe", "sendemail", "sequence", "ssh", "stash", "submodule", "tag", "transfer", "uploadpack", "url",
    "user", "versionsort", "web", "windows", "browser", "log", "status", "advice", "format",
];

const DIFF: &[&str] = &[
    "algorithm", "colormoved", "colormovedws", "context", "guitool", "indentheuristic", "interhunkcontext", "mnemonicprefix", "noprefix",
    "renamelimit", "submodule", "tool", "wserrorhighlight",
];

const CORE: &[&str] = &[
    "autocrlf", "bigfilethreshold", "commentchar", "commitgraph", "compression", "deltabasecachelimit", "editor", "eol", "excludesfile", "fscache",
    "fsync", "fsyncmethod", "fsyncobjectfiles", "hidedotfiles", "hookspath", "logallrefupdates", "longpaths", "loosecompression", "multipackindex",
    "packedgitlimit", "packedgitwindowsize", "pager", "precomposeunicode", "preloadindex", "protecthfs", "protectntfs", "quotepath", "safecrlf",
    "sshcommand", "symlinks", "untrackedcache", "whitespace", "askpass", "gitproxy", "sharedrepository", "unsetenvvars", "restrictinheritedhandles",
];

impl Config {
    fn load(common: &Path) -> Option<Config> {
        // The git this call would start decides which system settings count.
        let Target::Direct { exe, prefix } = resolve::resolve("git", None) else { return None };
        let root = resolve::git_root_above(&exe).filter(|_| prefix.is_empty())?;
        let env = |k: &str| std::env::var_os(k);
        let home = resolve::bash_home(&env)?;
        let xdg = env("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map_or_else(|| home.join(".config"), PathBuf::from).join("git");
        if env("PROGRAMDATA").is_some_and(|d| there(PathBuf::from(d).join("Git").join("config"))) {
            return None;
        }
        let mut config = Config { set: Vec::new(), user: xdg.clone() };
        config.add(&std::fs::read(root.join("etc").join("gitconfig")).ok()?)?;
        for file in [xdg.join("config"), home.join(".gitconfig")] {
            if let Some(text) = read_if_there(&file).ok()? {
                config.add(&text)?;
            }
        }
        config.add(&std::fs::read(common.join("config")).ok()?)?;
        config.known().then_some(config)?.at_home(&home)
    }

    /// `core.excludesFile` with its `~/` resolved, as `core.excludesfile` for `last`.
    fn at_home(mut self, home: &Path) -> Option<Config> {
        for (_, v) in self.set.iter_mut().filter(|(k, _)| k == "core.excludesfile") {
            if let Some(rest) = v.strip_prefix("~/") {
                *v = home.join(rest).to_str()?.to_string();
            }
            if !v.is_empty() && !Path::new(v.as_str()).is_absolute() {
                return None;
            }
        }
        Some(self)
    }

    /// Whether every setting is one whose effect on the answers here is none, or known.
    fn known(&self) -> bool {
        self.set.iter().all(|(key, value)| {
            let (section, name) = key.split_once('.').unwrap_or((key, ""));
            let value = value.to_ascii_lowercase();
            let (yes, no) = (matches!(value.as_str(), "true" | "yes" | "on" | "1"), matches!(value.as_str(), "false" | "no" | "off" | "0"));
            match (section, name) {
                ("core", "repositoryformatversion") => matches!(value.as_str(), "0" | "1"),
                ("core", "ignorecase") => yes,
                ("core", "filemode" | "bare" | "sparsecheckout" | "sparsecheckoutcone") => no,
                ("core", "fsmonitor") => no || value.is_empty(),
                ("core", name) => CORE.contains(&name),
                // `copies` shows in a status too.
                ("diff", "renames") => yes || no,
                // One driver's settings only show in a diff's text.
                ("diff", name) => name.contains('.') || DIFF.contains(&name),
                ("color", _) => matches!(value.as_str(), "auto" | "true" | "false" | "never") || name.contains('.'),
                ("extensions", "objectformat") => value == "sha1",
                ("extensions", "refstorage") => value == "files",
                ("extensions", "worktreeconfig") => no,
                ("extensions", name) => matches!(name, "noop" | "partialclone" | "preciousobjects" | "relativeworktrees"),
                (section, _) => NO_MATTER.contains(&section),
            }
        }) && self.last("core.ignorecase").is_some()
            && self.last("core.filemode").is_some()
    }

    pub(super) fn last(&self, key: &str) -> Option<&str> {
        self.set.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub(super) fn all(&self, key: &str) -> Vec<&str> {
        self.set.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    }

    pub(super) fn has(&self, start: &str) -> bool {
        self.set.iter().any(|(k, _)| k.starts_with(start))
    }

    /// Reads one file as git does. `None` for one git would refuse, and for one that names another file.
    fn add(&mut self, text: &[u8]) -> Option<()> {
        let text = std::str::from_utf8(text).ok()?.replace("\r\n", "\n");
        if text.contains('\r') {
            return None;
        }
        let mut it = text.strip_prefix('\u{feff}').unwrap_or(&text).chars().peekable();
        let mut section = String::new();
        while let Some(c) = it.next() {
            match c {
                c if c.is_ascii_whitespace() => {}
                '#' | ';' => while it.next_if(|c| *c != '\n').is_some() {},
                '[' => {
                    section.clear();
                    while let Some(c) = it.next_if(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.')) {
                        section.push(c.to_ascii_lowercase());
                    }
                    while it.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
                    if it.next_if_eq(&'"').is_some() {
                        section.push('.');
                        loop {
                            match it.next()? {
                                '"' => break,
                                '\n' => return None,
                                '\\' => section.push(it.next()?),
                                c => section.push(c),
                            }
                        }
                    }
                    if section.is_empty() || it.next()? != ']' || section.starts_with("include") || section.starts_with("trace2") {
                        return None;
                    }
                }
                c if c.is_ascii_alphabetic() && !section.is_empty() => {
                    let mut key = format!("{section}.{}", c.to_ascii_lowercase());
                    while let Some(c) = it.next_if(|c| c.is_ascii_alphanumeric() || *c == '-') {
                        key.push(c.to_ascii_lowercase());
                    }
                    while it.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
                    let value = match it.next() {
                        None | Some('\n') => "true".to_string(),
                        Some('=') => value(&mut it)?,
                        Some(_) => return None,
                    };
                    self.set.push((key, value));
                }
                _ => return None,
            }
        }
        Some(())
    }
}

/// The text after a `=` to the end of its line, quotes and escapes resolved.
fn value(it: &mut impl Iterator<Item = char>) -> Option<String> {
    let (mut out, mut quoted, mut end) = (String::new(), false, 0);
    while let Some(c) = it.next() {
        match c {
            '\n' if quoted => return None,
            '\n' => break,
            '#' | ';' if !quoted => {
                it.by_ref().find(|c| *c == '\n');
                break;
            }
            '"' => quoted = !quoted,
            '\\' => {
                match it.next()? {
                    '\n' => continue,
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{8}'),
                    c @ ('\\' | '"') => out.push(c),
                    _ => return None,
                }
                end = out.len();
                continue;
            }
            ' ' | '\t' if !quoted => {
                if !out.is_empty() {
                    out.push(c);
                }
                continue;
            }
            c => out.push(c),
        }
        end = out.len();
    }
    // Spaces at the end count only in quotes.
    out.truncate(end);
    (!quoted).then_some(out)
}

mod owner {
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::OnceLock;

    // Answered by kernelbase, which every process has: advapi32.dll would be loaded at every start.
    #[link(name = "api-ms-win-security-base-l1-1-0", kind = "raw-dylib")]
    extern "system" {
        fn GetFileSecurityW(name: *const u16, what: u32, sd: *mut c_void, len: u32, needed: *mut u32) -> i32;
        fn GetSecurityDescriptorOwner(sd: *const c_void, owner: *mut *const c_void, defaulted: *mut i32) -> i32;
        fn GetTokenInformation(token: *mut c_void, class: i32, info: *mut c_void, len: u32, needed: *mut u32) -> i32;
        fn EqualSid(a: *const c_void, b: *const c_void) -> i32;
    }
    #[link(name = "api-ms-win-core-processthreads-l1-1-0", kind = "raw-dylib")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    /// The user, and whom Windows makes the owner of what the user creates (the administrators, for one of them).
    /// Each starts with the pointer to its SID, which lies in the same buffer.
    static ME: OnceLock<Option<[Box<[usize; 32]>; 2]>> = OnceLock::new();

    fn me() -> Option<[Box<[usize; 32]>; 2]> {
        let mut token = std::ptr::null_mut();
        // SAFETY: the token is closed below; both buffers hold more than the 68 bytes a SID can have.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), 8, &mut token) == 0 {
                return None;
            }
            let ask = |class: i32| {
                let (mut buf, mut needed) = (Box::new([0usize; 32]), 0);
                (GetTokenInformation(token, class, buf.as_mut_ptr().cast(), 256, &mut needed) != 0).then_some(buf)
            };
            let both = ask(1).zip(ask(4));
            CloseHandle(token);
            both.map(|(user, owner)| [user, owner])
        }
    }

    pub fn is_me(path: &Path) -> bool {
        let Some(mine) = ME.get_or_init(me) else { return false };
        let (mut sd, mut needed) = ([0usize; 64], 0);
        let (mut owner, mut defaulted) = (std::ptr::null(), 0);
        // SAFETY: `owner` points into `sd`, the others into `ME`, which is never moved.
        unsafe {
            GetFileSecurityW(crate::resolve::wide(path).as_ptr(), 1, sd.as_mut_ptr().cast(), 512, &mut needed) != 0
                && GetSecurityDescriptorOwner(sd.as_ptr().cast(), &mut owner, &mut defaulted) != 0
                && !owner.is_null()
                && mine.iter().any(|m| EqualSid(owner, m[0] as *const c_void) != 0)
        }
    }
}
