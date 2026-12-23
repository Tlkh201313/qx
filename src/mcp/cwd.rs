//! The folder a call works in: `cwd`, the session default, `@cd`, and a leading `cd <dir> &&`.

use crate::reply::Reply;
use crate::exec;
use serde_json::json;
use std::path::{Path, PathBuf};

/// The argument of an `@cd` line, empty for a bare `@cd`, whatever characters it holds: an `@cd`
/// line is never handed to a shell (cmd would run `cd` there, pin nothing and exit 0).
pub(super) fn cd_arg(cmdline: &str) -> Option<&str> {
    let rest = cmdline.trim().strip_prefix('@')?;
    let tail = rest.get(2..)?;
    // cmd reads `@cd..`, `@cd\x`, `@cd/d x`, `@cd,x` and `@cd"x"` as `cd` too: anything that cannot
    // go on a macro name (`valid_macro_name`) ends the verb.
    let next = tail.chars().next();
    let is_cd = rest.get(..2).is_some_and(|v| v.eq_ignore_ascii_case("cd"))
        && next.is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':')));
    is_cd.then(|| tail.trim())
}

/// `@cd`'s argument as an existing absolute folder: one literal path, `~` for the home folder, `/c/x`
/// for `C:\x` on Windows. A relative path resolves against `base`, which is `None` only when the
/// default folder is gone.
pub(super) fn resolve_cd_arg(raw: &str, base: Option<&Path>) -> Result<PathBuf, String> {
    if raw.contains(['$', '%', '\0', '\n', '\r']) {
        return Err("@cd takes one literal folder path (no $VAR or %VAR%)".into());
    }
    // cmd's `cd /d <path>` habit: the switch is dropped. A lone `/d` stays the `D:` drive.
    let raw = match raw.get(..2) {
        Some(sw) if sw.eq_ignore_ascii_case("/d") && raw[2..].starts_with(char::is_whitespace) => raw[2..].trim_start(),
        _ => raw,
    };
    let parts = crate::guard::args_from_text(raw);
    let [s] = parts.as_slice() else {
        return Err("@cd takes one folder path (quote a path with spaces)".into());
    };
    let home = || crate::resolve::home_dir().ok_or_else(|| "@cd: no home folder set (USERPROFILE or HOME)".to_string());
    let b = s.as_bytes();
    let p = if s == "~" {
        home()?
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        home()?.join(rest)
    } else if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
        PathBuf::from(format!("{}:\\{}", (b[1] as char).to_ascii_uppercase(), s.get(3..).unwrap_or("")))
    } else {
        PathBuf::from(s)
    };
    let p = match base {
        _ if p.is_absolute() => p,
        Some(base) => base.join(p),
        None => return Err("@cd: the default folder is gone; give an absolute path".into()),
    };
    let p = std::path::absolute(&p).unwrap_or(p);
    if !p.is_dir() {
        return Err(format!("@cd: not a directory: {}", p.display()));
    }
    Ok(p)
}

/// Peels a single leading `cd [/d] <existing-dir> &&|; <rest>` solely for memory/history keying,
/// respecting the resolved shell's exact `cd` semantics. Guard and execution always see the original line.
pub(super) fn peel_simple_cd<'a>(cmd: &'a str, base_cwd: Option<&Path>, shell: &str) -> Option<(PathBuf, &'a str)> {
    let mut s = cmd.trim_start();
    if !s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("cd")) {
        return None;
    }
    s = &s[2..];
    if !s.starts_with(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    s = s.trim_start();
    let eff = if shell == "auto" { exec::pick_shell(cmd) } else { shell };
    let is_cmd = eff.eq_ignore_ascii_case("cmd");
    let is_bash = eff.eq_ignore_ascii_case("bash");
    let mut has_slash_d = false;
    if is_cmd
        && s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("/d"))
        && s.as_bytes().get(2).is_some_and(u8::is_ascii_whitespace)
    {
        has_slash_d = true;
        s = s[2..].trim_start();
    }
    let (raw_dir, mut after) = match s.chars().next()? {
        '"' => {
            let close = s[1..].find('"')?;
            (&s[1..1 + close], &s[2 + close..])
        }
        '\'' if !is_cmd => {
            let close = s[1..].find('\'')?;
            (&s[1..1 + close], &s[2 + close..])
        }
        '\'' => return None,
        _ => {
            let end = s.find(|c: char| c.is_ascii_whitespace() || matches!(c, '&' | ';' | '|'))?;
            (&s[..end], &s[end..])
        }
    };
    if raw_dir.is_empty() || raw_dir == "-" || raw_dir.contains(['$', '%', '`', '*', '?', '\0']) {
        return None;
    }
    // Reject Windows drive-relative paths (`C:foo`), which resolve against per-drive cwd instead of `base_cwd`.
    if raw_dir.len() >= 2
        && raw_dir.as_bytes()[0].is_ascii_alphabetic()
        && raw_dir.as_bytes()[1] == b':'
        && !raw_dir.as_bytes().get(2).is_some_and(|b| matches!(b, b'\\' | b'/'))
    {
        return None;
    }
    after = after.trim_start();
    let rest = if let Some(r) = after.strip_prefix("&&") {
        r.trim_start()
    } else if !is_cmd {
        after.strip_prefix(';')?.trim_start()
    } else {
        return None;
    };
    if rest.is_empty() {
        return None;
    }
    let dir_owned: PathBuf = if is_bash
        && raw_dir.len() >= 3
        && raw_dir.as_bytes()[0] == b'/'
        && raw_dir.as_bytes()[1].is_ascii_alphabetic()
        && raw_dir.as_bytes()[2] == b'/'
    {
        let drive = raw_dir.as_bytes()[1].to_ascii_uppercase() as char;
        PathBuf::from(format!("{drive}:{}", &raw_dir[2..]))
    } else {
        PathBuf::from(raw_dir)
    };
    // `cmd.exe` without `/d` does not change drive letter.
    if is_cmd && !has_slash_d && dir_owned.is_absolute() {
        let cur = base_cwd.map(PathBuf::from).or_else(|| std::env::current_dir().ok())?;
        let drive_of = |p: &Path| {
            let s = crate::fsops::norm_dir_key(p);
            (s.len() >= 2 && s.as_bytes()[1] == b':').then(|| s.as_bytes()[0])
        };
        if drive_of(&dir_owned) != drive_of(&cur) {
            return None;
        }
    }
    let abs = if dir_owned.is_absolute() {
        dir_owned
    } else {
        base_cwd?.join(dir_owned)
    };
    let abs = std::path::absolute(&abs).ok()?;
    abs.is_dir().then_some((abs, rest))
}

/// The folder a call works in: the one it names, else the session default (see `fsops::default_cwd`).
pub(super) fn call_folder(named: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(dir) = named.map(crate::fsops::call_cwd) else { return crate::fsops::default_cwd() };
    // A bad cwd must fail loudly: built-ins would otherwise run against the wrong place.
    if !dir.is_dir() {
        return Err(format!("cwd is not a directory: {}", dir.display()));
    }
    Ok(Some(dir))
}

/// `dir`, else qx's own folder.
pub(super) fn or_own_folder(dir: Option<PathBuf>) -> PathBuf {
    dir.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."))
}

/// The note a call without `cwd` carries, unless running in `dir` needs none.
pub(super) fn no_cwd_note(dir: Option<PathBuf>) -> Option<String> {
    let dir = or_own_folder(dir);
    (!crate::fsops::default_is_quiet(&dir)).then(|| format!("[qx] no cwd given: ran in {}\n", dir.display()))
}

/// `@cd` alone names the folder; with an argument it moves the default there. `base` is `None` when that is gone.
pub(super) fn cd_reply(arg: &str, base: Option<PathBuf>) -> Result<Reply, String> {
    let target = if arg.is_empty() {
        or_own_folder(base)
    } else if crate::fsops::project().is_some() {
        return Err("@cd is off here: agents share this server, so it would move their calls too; pass `cwd` on the call".into());
    } else {
        let target = resolve_cd_arg(arg, base.as_deref())?;
        crate::fsops::pin_cwd(&target);
        target
    };
    let text = format!("[qx] cwd: {}\n", target.display());
    Ok(Reply::new(text, json!({"source": "cwd", "cwd": target.to_string_lossy(), "exit_code": 0})))
}
