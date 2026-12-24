//! Which paths are protected, however they are spelled.

use super::line::replace_cmd_var;
use super::{Decision, origin};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

pub(crate) fn write_protected(s: &str) -> Option<&'static str> {
    for (dir, label) in system_dirs() {
        if under(s, dir) {
            return Some(label);
        }
    }
    if s.contains("\\start menu\\programs\\startup") {
        return Some("the startup folder");
    }
    if s.contains("\\.ssh\\") || s.ends_with("\\.ssh") {
        return Some("the SSH directory");
    }
    if s.contains("\\.git\\hooks\\") || s.ends_with("\\.git\\hooks") {
        return Some("git hooks");
    }
    None
}

pub(super) fn deny_if_protected(raw: &str, cwd: Option<&Path>, d: &mut Decision) {
    let p = absolutize(raw, cwd);
    if let Some(r) = write_protected(&norm(&p)) {
        d.deny(format!("refusing to write into {r}: {}", p.display()));
    }
}

pub(super) fn allowed_root(path: &Path) -> bool {
    let Some(roots) = std::env::var_os("QX_ALLOW_ROOTS") else {
        return false;
    };
    let ps = norm(path);
    for r in std::env::split_paths(&roots) {
        let rs = norm(&r);
        if rs.is_empty() {
            continue;
        }
        let win = format!("{rs}\\");
        let unix = format!("{rs}/");
        if ps == rs || ps.starts_with(&win) || ps.starts_with(&unix) {
            return true;
        }
    }
    false
}

fn system_dirs() -> &'static Vec<(String, &'static str)> {
    static DIRS: OnceLock<Vec<(String, &'static str)>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let mut dirs: Vec<(String, &'static str)> = Vec::new();
        for (var, label) in [
            ("SystemRoot", "the Windows directory"),
            ("windir", "the Windows directory"),
            ("ProgramFiles", "a system programs directory"),
            ("ProgramFiles(x86)", "a system programs directory"),
            ("ProgramData", "a system programs directory"),
        ] {
            if let Some(p) = std::env::var_os(var) {
                let s = norm(Path::new(&p));
                if !s.is_empty() && !dirs.iter().any(|(d, _)| d == &s) {
                    dirs.push((s, label));
                }
            }
        }
        if dirs.is_empty() {
            dirs.push(("c:\\windows".to_string(), "the Windows directory"));
            dirs.push((
                "c:\\program files".to_string(),
                "a system programs directory",
            ));
        }
        dirs
    })
}

pub(super) fn under(path: &str, dir: &str) -> bool {
    path == dir || path.starts_with(&format!("{dir}\\")) || path.starts_with(&format!("{dir}/"))
}

pub(super) fn protected(path: &Path, cwd: Option<&Path>) -> Option<&'static str> {
    let s = norm(path);
    if s.is_empty() {
        return Some("an empty path");
    }
    if s.len() == 2 && s.ends_with(':') {
        return Some("a drive root");
    }
    for (dir, label) in system_dirs() {
        if under(&s, dir) {
            return Some(label);
        }
    }
    if let Some(home) = crate::resolve::home_dir() {
        let h = norm(&home);
        if s == h {
            return Some("the home directory");
        }
        if h.starts_with(&(s.clone() + "\\")) || h.starts_with(&(s.clone() + "/")) {
            return Some("a parent of the home directory");
        }
        // Your own data: `~/.ssh`, `~/Documents`, `~/AppData`. What is inside them is ordinary.
        const KEEP: &[&str] = &[".ssh", "documents", "desktop", "downloads", "pictures", "appdata", ".claude", ".cargo", ".config"];
        if s.strip_prefix(&(h + "\\")).is_some_and(|n| KEEP.contains(&n)) && !allowed_root(path) {
            return Some("a folder of your own data in the home directory");
        }
    }
    let parent_of = |inner: &str| inner.starts_with(&(s.clone() + "\\")) || inner.starts_with(&(s.clone() + "/"));
    if let Some(c) = cwd {
        if s == norm(c) {
            return Some("the current directory");
        }
    }
    // After `cd ..` the shell is elsewhere, but the call's own directory is still the workspace.
    // (A caller that passes no cwd, like `find`'s starting points, opts out of workspace rules.)
    if let Some(o) = origin().filter(|_| cwd.is_some()) {
        let os = norm(&o);
        if s == os {
            return Some("the call's working directory");
        }
        if parent_of(&os) {
            return Some("a parent of the call's working directory");
        }
    }
    if let Some(c) = cwd {
        if parent_of(&norm(c)) {
            return Some("a parent of the current directory");
        }
    }
    None
}

pub(super) fn is_drive_root(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || (b.len() == 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/'))
}

/// An operand without PowerShell grouping: `($env:X)`, `$($env:X)` and `@(x)` are just `$env:X` and `x`.
/// Only a pair that wraps the whole operand goes, so `C:\Program Files (x86)` stays intact.
pub(super) fn peel(raw: &str) -> &str {
    let mut s = raw.trim();
    while let Some(open) = ["$(", "@(", "("].iter().find(|p| s.starts_with(**p)).map(|p| p.len() - 1) {
        let mut depth = 0usize;
        let closes_last = s.char_indices().skip(open).find_map(|(i, c)| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => return None,
            }
            (depth == 0).then_some(i)
        }) == Some(s.len() - 1);
        if !closes_last {
            break;
        }
        s = s[open + 1..s.len() - 1].trim();
    }
    s
}

pub(super) fn absolutize(raw: &str, cwd: Option<&Path>) -> PathBuf {
    let raw = peel(raw);
    // NTFS streams: `C:\Windows::$INDEX_ALLOCATION` and `x:s:$DATA` name `C:\Windows` and `x`.
    let raw = match raw.get(2..).and_then(|t| t.find(":$")) {
        Some(i) => {
            let head = &raw[..2 + i];
            head.rfind(':').filter(|&j| j > 1).map_or(head, |j| &raw[..j])
        }
        None => raw,
    };
    let mut expanded = expand_dollar_env(&expand_home(raw));
    // cmd's dynamic `%CD%` is the directory the line runs in; no environment holds it.
    if std::env::var_os("CD").is_none() {
        if let Some(here) = cwd.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok()) {
            expanded = replace_cmd_var(&expanded, "cd", &here.to_string_lossy());
        }
    }
    let mut expanded = msys_to_windows(&expand_env(&expanded));
    if expanded.starts_with("//") && !expanded.starts_with("///") {
        expanded = expanded.replace('/', "\\"); // `//host/share` is UNC
    }
    let p = PathBuf::from(&expanded);
    let joined = if p.is_absolute() {
        p
    } else if let Some(c) = cwd {
        c.join(p)
    } else {
        // Without a base, `clean` would drop leading `..` and aim `..\..\Windows` at the wrong place.
        std::env::current_dir().unwrap_or_default().join(p)
    };
    clean(&joined)
}

/// Git Bash and WSL spell `C:\Users` as `/c/Users` or `/mnt/c/Users`; the real target is the Windows path.
pub(super) fn msys_to_windows(s: &str) -> String {
    // Cygwin and MSYS also spell it `/cygdrive/c` and `/proc/cygdrive/c`.
    let rest = ["/proc/cygdrive", "/cygdrive", "/mnt"].iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s);
    match rest.as_bytes() {
        [b'/', d, tail @ ..] if d.is_ascii_alphabetic() && matches!(tail.first(), None | Some(b'/')) => {
            format!("{}:\\{}", (*d as char).to_ascii_uppercase(), rest[2..].trim_start_matches('/').replace('/', "\\"))
        }
        _ => s.to_string(),
    }
}

fn expand_home(s: &str) -> String {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return s.to_string();
    };
    let home = home.to_string_lossy();
    let home = home.trim_end_matches(['\\', '/']);
    if s == "~" {
        return home.to_string();
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        return format!("{home}\\{rest}");
    }
    // `~name` is that user's home, a sibling of ours (Git Bash turns `~USER` into the home folder).
    // Bash leaves `~nosuchuser` as a literal name, so only a folder that exists counts.
    if let Some(after) = s.strip_prefix('~') {
        let (name, rest) = after.split_once(['/', '\\']).unwrap_or((after, ""));
        let plain = name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if let Some(dir) = Path::new(home).parent().map(|p| p.join(name)).filter(|d| plain && d.is_dir()) {
            let dir = dir.to_string_lossy();
            return if rest.is_empty() { dir.into_owned() } else { format!("{dir}\\{rest}") };
        }
    }
    s.to_string()
}

/// Replace `$name` and `${name}` (any case; `name` is lowercase) with `val`, but not `$names`.
pub(super) fn replace_var_ci(s: &str, name: &str, val: &str) -> String {
    let low = s.to_ascii_lowercase(); // same byte offsets as `s`
    let (mut out, mut i) = (String::with_capacity(s.len()), 0usize);
    while let Some(rel) = low[i..].find('$') {
        let p = i + rel;
        out.push_str(&s[i..p]);
        let rest = &low[p + 1..];
        let braced = rest.strip_prefix('{').and_then(|r| r.strip_prefix(name)).is_some_and(|r| r.starts_with('}'));
        let plain = rest.strip_prefix(name).is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
        if braced {
            out.push_str(val);
            i = p + name.len() + 3;
        } else if plain {
            out.push_str(val);
            i = p + name.len() + 1;
        } else {
            out.push('$');
            i = p + 1;
        }
    }
    out.push_str(&s[i..]);
    out
}

pub(super) fn expand_dollar_env(s: &str) -> String {
    let mut out = s.to_string();
    if !s.contains('$') {
        return out;
    }
    // PowerShell's `$HOME` is the profile directory; so is POSIX's when HOME itself is unset.
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok();
    for (name, value) in [
        ("userprofile", std::env::var("USERPROFILE").ok()),
        ("home", home),
        ("appdata", std::env::var("APPDATA").ok()),
    ] {
        if let Some(v) = value {
            out = replace_var_ci(&out, name, &v);
        }
    }
    let mut search = 0usize;
    loop {
        // ASCII lowercasing keeps byte offsets, so positions carry over to `out`.
        let low = out[search..].to_ascii_lowercase();
        let (rel, open, braced) = match (low.find("${env:"), low.find("$env:")) {
            (Some(b), a) if a.is_none_or(|a| b < a) => (b, 6, true),
            (_, Some(a)) => (a, 5, false),
            _ => break,
        };
        let pos = search + rel;
        let after = &out[pos + open..];
        let mut end = after
            .find(|c: char| if braced { c == '}' } else { !(c.is_ascii_alphanumeric() || c == '_') })
            .unwrap_or(after.len());
        // `$env:ProgramFiles(x86)` is the one name with parentheses; any other `)` closes a group.
        if !braced && after[end..].get(..5).is_some_and(|t| t.eq_ignore_ascii_case("(x86)")) {
            end += 5;
        }
        let name = after[..end].to_string();
        let len = open + end + usize::from(braced && after[end..].starts_with('}'));
        if name.is_empty() {
            search = pos + open;
            continue;
        }
        let val = std::env::var(&name).unwrap_or_default();
        out.replace_range(pos..pos + len, &val);
        search = pos + val.len();
    }
    // Any other set `$NAME`/`${NAME}` in the POSIX spelling of an environment variable (upper case;
    // a lower-case `$path` is more likely a PowerShell variable of the script's own).
    let mut search = 0usize;
    while let Some(rel) = out[search..].find('$') {
        let pos = search + rel;
        let after = &out[pos + 1..];
        let braced = after.starts_with('{');
        let body = if braced { &after[1..] } else { after };
        let end = body.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).unwrap_or(body.len());
        let name = &body[..end];
        let closed = !braced || body[end..].starts_with('}');
        // `$PWD` is the shell's own, not qx's. `$_` is the item of a PowerShell pipeline; Git Bash leaves a `_` in the
        // environment of whatever it starts.
        let ok = closed && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_') && !matches!(name, "PWD" | "OLDPWD" | "_");
        match std::env::var(name).ok().filter(|_| ok) {
            Some(val) => {
                out.replace_range(pos..pos + 1 + usize::from(braced) * 2 + end, &val);
                search = pos + val.len();
            }
            None => search = pos + 1,
        }
    }
    out
}

/// cmd's `%NAME%`, `%NAME:~0,9%` / `%NAME:a=b%` (a substring or replacement of NAME: judged as NAME
/// itself, a superset that only ever denies more) and delayed `!NAME!` when NAME is set.
pub(super) fn expand_env(s: &str) -> String {
    let name_ok = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '(' || c == ')');
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(['%', '!']) {
        let mark = &rest[i..i + 1];
        let after = &rest[i + 1..];
        if let Some(j) = after.find(mark) {
            let inner = &after[..j];
            let name = if mark == "%" { inner.split(':').next().unwrap_or("") } else { inner };
            if name_ok(name) {
                match std::env::var(name) {
                    Ok(v) => {
                        out.push_str(&rest[..i]);
                        out.push_str(&v);
                        rest = &after[j + 1..];
                        continue;
                    }
                    Err(_) if mark == "%" => {
                        out.push_str(&rest[..i + j + 2]);
                        rest = &after[j + 1..];
                        continue;
                    }
                    Err(_) => {}
                }
            }
        }
        out.push_str(&rest[..i + 1]);
        rest = &rest[i + 1..];
    }
    out.push_str(rest);
    out
}

pub(super) fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `canonicalize` the longest part of `p` that exists and append the rest: a file not yet made under
/// `C:\PROGRA~1` is still under `C:\Program Files`. A UNC path is left as written (no network calls).
fn canonical(p: &Path) -> PathBuf {
    let cleaned = clean(p);
    let s = cleaned.to_string_lossy();
    if s.starts_with(r"\\") || s.starts_with("//") {
        return cleaned;
    }
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    let mut tail = Vec::new();
    let mut cur = cleaned.as_path();
    while let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
        tail.push(name);
        if let Ok(mut c) = std::fs::canonicalize(parent) {
            c.extend(tail.iter().rev());
            return c;
        }
        cur = parent;
    }
    cleaned
}

pub(super) fn norm(p: &Path) -> String {
    let canon = canonical(p);
    let mut s = canon.to_string_lossy().to_ascii_lowercase();
    if s.starts_with("//") {
        s = s.replace('/', "\\");
    }
    if let Some(rest) = s.strip_prefix(r"\\?\unc\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix(r"\\.\")) {
        s = rest.to_string();
    }
    // `\\localhost\C$\Windows` is `C:\Windows`: an admin share of this machine is a local path.
    let local = s.strip_prefix(r"\\").and_then(|r| r.split_once('\\')).and_then(|(host, rest)| {
        let own = std::env::var("COMPUTERNAME").is_ok_and(|n| n.eq_ignore_ascii_case(host));
        let b = rest.as_bytes();
        let share = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b'$' && matches!(b.get(2), None | Some(b'\\'));
        ((own || matches!(host, "localhost" | "127.0.0.1" | ".")) && share).then(|| format!("{}:{}", b[0] as char, &rest[2..]))
    });
    if let Some(l) = local {
        s = l;
    }
    s.trim_end_matches(['\\', '/']).to_string()
}
