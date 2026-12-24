//! Commands implemented natively: no process creation at all.
//!
//! Every handler is conservative: if it sees a flag or shape it does not fully
//! understand it returns `None` and qx falls back to the real executable.

mod files;
mod filter;
mod gnu_regex;
mod grep;
mod ls;
mod powershell;
mod sed;
mod text;

// ---------------------------------------------------------------- tests
#[cfg(test)]
mod tests;

use crate::exec::Outcome;
use crate::resolve;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use files::{cmd_cp, cmd_mkdir, cmd_mv, cmd_rm, cmd_touch, has_readonly};
use grep::cmd_grep;
use ls::cmd_ls;
use powershell::{cmd_copy_item, cmd_move_item, cmd_new_item, cmd_remove_item, cmd_rename_item, cmd_test_path, cmd_write_content, ps_cmdlet};
use sed::cmd_sed;
use text::{cmd_cat, cmd_head, cmd_wc};
pub use filter::{is_filter_name, try_filter};
pub(crate) use ls::format_time;
pub use text::head_line_limit;

/// A `NAME=value` prefix on the command line (`QX_LS_FULL=1 ls`) reaches built-ins like it reaches a child.
fn env_of(envs: &[(String, String)], key: &str) -> Option<String> {
    let mine = envs.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(key));
    mine.map(|(_, v)| v.clone()).or_else(|| std::env::var(key).ok())
}

pub fn try_exec(program: &str, args: &[String], cwd: Option<&Path>, envs: &[(String, String)]) -> Option<Outcome> {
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
        "false" => Some(Outcome { code: 1, ..Outcome::default() }),
        "ls" | "dir" => cmd_ls(args, cwd, env_of(envs, "QX_LS_FULL").is_some()),
        "cat" | "type" => cmd_cat(args, cwd),
        "head" => cmd_head(args, cwd, false),
        "tail" => cmd_head(args, cwd, true),
        "wc" => cmd_wc(args, cwd),
        "grep" => cmd_grep(args, cwd),
        "sed" => cmd_sed(args, cwd),
        "mkdir" => cmd_mkdir(args, cwd),
        // cmd answers "Access is denied" for a read-only file; GNU `rm` deletes it.
        "del" | "erase" if args.iter().any(|a| has_readonly(&path_of(cwd, a))) => None,
        "rm" | "del" | "erase" => cmd_rm(args, cwd),
        "cp" | "copy" => cmd_cp(args, cwd, name == "cp"),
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

fn ok(stdout: String) -> Outcome {
    Outcome { stdout, ..Outcome::default() }
}

/// Exit 1 when anything was written to stderr.
fn done(stdout: String, stderr: String) -> Outcome {
    Outcome { code: i32::from(!stderr.is_empty()), stdout, stderr, ..Outcome::default() }
}

fn fail(msg: String) -> Outcome {
    done(String::new(), format!("{msg}\n"))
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

fn cmd_pwd(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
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

fn cmd_echo(args: &[String]) -> Option<Outcome> {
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

fn cmd_sleep(args: &[String]) -> Option<Outcome> {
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
fn stopped() -> Outcome {
    Outcome { code: 124, stderr: "qx: stopped (cancelled or timed out)\n".to_string(), ..Outcome::default() }
}

// ---------------------------------------------------------------- misc

fn cmd_which(args: &[String]) -> Option<Outcome> {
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
    Some(Outcome { code, stdout: out, ..Outcome::default() })
}

fn cmd_basename(args: &[String]) -> Option<Outcome> {
    // A second operand is a suffix to strip.
    let [a] = args else { return None };
    if a.starts_with('-') {
        return None;
    }
    // For `.`, `..`, `/` and an empty name `file_name` gives nothing, or the part before: GNU does not.
    if matches!(a.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next(), Some(".")) {
        return None;
    }
    Some(ok(format!("{}\n", Path::new(a).file_name()?.to_string_lossy())))
}

fn cmd_dirname(args: &[String]) -> Option<Outcome> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let mut out = String::new();
    for a in args {
        let p = Path::new(a);
        // GNU's `dirname /` is `/`, where there is no parent to print.
        if p.parent().is_none() && a.contains(['/', '\\']) {
            return None;
        }
        let parent = p.parent().filter(|x| !x.as_os_str().is_empty());
        out.push_str(&format!(
            "{}\n",
            parent.map(|x| x.display().to_string()).unwrap_or_else(|| ".".into())
        ));
    }
    Some(ok(out))
}

fn cmd_realpath(args: &[String], cwd: Option<&Path>) -> Option<Outcome> {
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
    Some(done(out, err))
}

fn cmd_whoami(args: &[String]) -> Option<Outcome> {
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

fn cmd_hostname(args: &[String]) -> Option<Outcome> {
    if !args.is_empty() {
        return None;
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()?;
    Some(ok(format!("{host}\n")))
}

fn cmd_seq(args: &[String]) -> Option<Outcome> {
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
    // GNU takes the precision from the first number and the step, never from the last.
    let places = args[..args.len() - 1].iter().map(|a| a.split_once('.').map_or(0, |(_, f)| f.len())).max().unwrap_or(0);
    let mut out = String::new();
    for i in 0..count as u64 {
        let _ = writeln!(out, "{:.*}", places, first + step * i as f64);
    }
    Some(ok(out))
}
