//! Pre-execution policy gate.
//!
//! qx is auto-approved in Claude Code, so this is the only thing standing
//! between the model and a destructive command. Rules are static and fast:
//! no process spawning, no network, no daemon.

mod admin;
mod audit;
mod code;
mod dev;
mod env;
mod file;
mod fsutil;
mod launch;
mod lex;
mod line;
mod log;
mod network;
mod path;
mod ps;
mod registry;
mod script;
#[cfg(test)]
mod tests;

use admin::admin_rules;
use code::code_rules;
use dev::dev_rules;
use env::check_env_command;
use file::file_rules;
use fsutil::fsutil_rules;
use launch::{elevates, launch_rules, unwrap_wrapper};
use line::judge_text;
use log::log_rules;
use network::{is_network_program, network_rules, uploads_secret};
use path::{clean, expand_dollar_env, expand_env};
use ps::ps_alias;
use registry::registry_rules;
use script::without_unrun_text;
use std::path::{Path, PathBuf};
pub use audit::record;
pub use env::check_env;
pub use lex::args_from_text;
pub(crate) use path::write_protected;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Safe,
    Strict,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Allow,
    Warn,
    Deny,
}

#[derive(Debug)]
pub struct Decision {
    pub level: Level,
    pub reasons: Vec<String>,
}

impl Decision {
    pub fn allow() -> Self {
        Self {
            level: Level::Allow,
            reasons: Vec::new(),
        }
    }

    pub fn allowed(&self) -> bool {
        self.level != Level::Deny
    }

    pub fn summary(&self) -> String {
        self.reasons.join("; ")
    }

    fn warn(&mut self, reason: impl Into<String>) {
        self.add(Level::Warn, reason.into());
    }

    fn deny(&mut self, reason: impl Into<String>) {
        self.add(Level::Deny, reason.into());
    }

    fn add(&mut self, level: Level, reason: String) {
        if level == Level::Deny {
            self.level = Level::Deny;
        } else if self.level != Level::Deny {
            self.level = Level::Warn;
        }
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }
}

pub fn mode() -> Mode {
    match std::env::var("QX_GUARD").ok().as_deref() {
        Some("off") => Mode::Off,
        Some("strict") => Mode::Strict,
        _ => Mode::Safe,
    }
}

pub fn check(program: &str, args: &[String], cwd: Option<&Path>) -> Decision {
    check_mode(mode(), program, args, cwd)
}

/// `shell` is the caller's shell choice (`auto`, `cmd`, `bash`, `powershell`, or a name models use).
pub fn check_shell(command: &str, shell: &str, cwd: Option<&Path>) -> Decision {
    // Only `,`, `'` and `&>` read differently across PowerShell / Bash / cmd, so other lines skip picking the shell.
    if !command.contains(',') && !command.contains('\'') && !command.contains("&>") {
        return check_payload_kind(mode(), command, cwd, false, true);
    }
    let chosen = crate::exec::shell_for(crate::exec::peel_env(command).1, shell);
    let (ps, try_cmd_sq) = match chosen {
        "powershell" => (true, false),
        "bash" => (false, false),
        _ => (false, true),
    };
    check_payload_kind(mode(), command, cwd, ps, try_cmd_sq)
}

/// Like `check_shell_mode`, for a caller that explicitly knows the host tool is PowerShell or
/// Bash (e.g. `qx hook claude`). Both quote `'...'` and neither splits `&>` like cmd.exe, so the
/// cmd.exe single-quote reading is skipped (avoiding false denies on `sed 's|at ...|...|'`).
pub fn check_shell_mode_for(m: Mode, command: &str, powershell: bool, cwd: Option<&Path>) -> Decision {
    check_payload_kind(m, command, cwd, powershell, false)
}

/// How many launchers, `$(..)` and `-c` payloads deep the guard follows before it gives up and
/// refuses: each level recurses, and a hostile line must not be able to overflow the server's stack.
const MAX_DEPTH: usize = 24;

/// How many line readings one top-level check may spend. Each level is judged under up to three
/// readings and recurses into its `$(..)` and `-c` payloads, so without a shared budget the work
/// doubles per nesting level even though the depth stays under `MAX_DEPTH`.
const MAX_WORK: usize = 2_000;

/// How many bytes of Bash loop bodies and `case` arms one top-level check reads beyond the line as written.
const MAX_LOOP_BYTES: usize = 8 * 1024;

thread_local! {
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BUDGET: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_WORK) };
    static LOOP_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_LOOP_BYTES) };
    /// The directory the top-level call runs in. A `cd` later in the line moves the shell, not the
    /// workspace: deleting this directory or a parent of it stays refused wherever the shell went.
    static ORIGIN: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// The line being judged runs under PowerShell: there `rm`, `del`, `rd`, `rmdir` and `erase`
    /// are Remove-Item, which reads `a,b` as a list of paths.
    static POWERSHELL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether cmd.exe's quote-less reading (`'` is literal, `&>` splits) should also be judged.
    static TRY_CMD_SQ: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// The line being judged is one without its comments or heredocs, read after the line as written.
    static ADDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `BUDGET` and `LOOP_BYTES` of whichever of the two is waiting: those readings have their own, so they
    /// take nothing from the line as written.
    static SPARE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((MAX_WORK, MAX_LOOP_BYTES)) };
}

/// The added readings, for as long as it lives. One inside another spends what the outer one spends.
struct Added;

impl Added {
    fn enter() -> Option<Added> {
        (!ADDED.with(|a| a.replace(true))).then(|| {
            swap_allowance();
            Added
        })
    }
}

impl Drop for Added {
    fn drop(&mut self) {
        swap_allowance();
        ADDED.with(|a| a.set(false));
    }
}

fn swap_allowance() {
    let (work, bytes) = SPARE.with(std::cell::Cell::get);
    let other = (BUDGET.with(|b| b.replace(work)), LOOP_BYTES.with(|b| b.replace(bytes)));
    SPARE.with(|s| s.set(other));
}

/// The call's directory as an absolute, cleaned path. A relative `cwd` (a client sending ".") is
/// relative to qx's own directory; joined onto nothing, `..\..\Windows` would collapse to `Windows`.
fn abs_cwd(cwd: Option<&Path>) -> Option<PathBuf> {
    let here = std::env::current_dir().ok();
    let c = match cwd {
        Some(c) if c.is_absolute() => c.to_path_buf(),
        Some(c) => here?.join(c),
        None => here?,
    };
    Some(clean(&c))
}

fn origin() -> Option<PathBuf> {
    ORIGIN.with(|o| o.borrow().clone())
}

/// Pay for one reading of a line; false once the top-level check has used its budget.
fn spend() -> bool {
    BUDGET.with(|b| {
        if b.get() == 0 {
            false
        } else {
            b.set(b.get() - 1);
            true
        }
    })
}

/// One level of recursion; `None` when the limit is reached.
struct Depth;

impl Depth {
    fn enter(cwd: Option<&Path>) -> Option<Depth> {
        DEPTH.with(|d| {
            if d.get() >= MAX_DEPTH {
                None
            } else {
                if d.get() == 0 {
                    // a new top-level check
                    BUDGET.with(|b| b.set(MAX_WORK));
                    LOOP_BYTES.with(|b| b.set(MAX_LOOP_BYTES));
                    SPARE.with(|s| s.set((MAX_WORK, MAX_LOOP_BYTES)));
                    ORIGIN.with(|o| *o.borrow_mut() = abs_cwd(cwd));
                }
                d.set(d.get() + 1);
                Some(Depth)
            }
        })
    }
}

impl Drop for Depth {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Which shell parses the line, for as long as it lives; the outer one comes back after.
struct Shell(bool, bool);

impl Shell {
    fn enter(powershell: bool, try_cmd_sq: bool) -> Shell {
        Shell(
            POWERSHELL.with(|p| p.replace(powershell)),
            TRY_CMD_SQ.with(|c| c.replace(try_cmd_sq)),
        )
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        POWERSHELL.with(|p| p.set(self.0));
        TRY_CMD_SQ.with(|c| c.set(self.1));
    }
}

fn check_payload_kind(m: Mode, line: &str, cwd: Option<&Path>, powershell: bool, try_cmd_sq: bool) -> Decision {
    let _shell = Shell::enter(powershell, try_cmd_sq);
    check_shell_mode_with_cmd(m, line, cwd, try_cmd_sq)
}

/// Judge `line` as text for PowerShell (`powershell`) or for another/unknown shell.
/// Non-PowerShell nested payloads (e.g. `cmd /c ...`) keep cmd.exe dual-reading enabled.
fn check_payload(m: Mode, line: &str, cwd: Option<&Path>, powershell: bool) -> Decision {
    check_nested(m, line, cwd, powershell, !powershell)
}

/// Judge the script one shell hands to another. Written as `-c "… \$HOME …"`, the outer shell takes
/// the `\` away and the inner one expands `$HOME`: judge both readings, deny wins.
fn check_nested(m: Mode, line: &str, cwd: Option<&Path>, powershell: bool, try_cmd_sq: bool) -> Decision {
    let mut d = check_payload_kind(m, line, cwd, powershell, try_cmd_sq);
    if line.contains("\\$") {
        let unescaped = check_payload_kind(m, &line.replace("\\$", "$"), cwd, powershell, try_cmd_sq);
        // Its reasons only when they decide: the same finding worded for two readings is noise.
        if unescaped.level > d.level {
            merge(&mut d, unescaped);
        }
    }
    d
}

fn too_deep() -> Decision {
    gave_up("nested too deeply to judge safely")
}

/// The refusal of a line qx cannot judge to the end. An added reading that gets there says nothing: the line
/// as written is judged without it.
fn gave_up(reason: &str) -> Decision {
    let mut d = Decision::allow();
    if !ADDED.with(std::cell::Cell::get) {
        d.deny(reason);
    }
    d
}

/// One program with its arguments, about to run in `cwd`.
#[derive(Clone, Copy)]
struct Call<'a> {
    m: Mode,
    name: &'a str,
    args: &'a [String],
    cwd: Option<&'a Path>,
}

pub fn check_mode(m: Mode, program: &str, args: &[String], cwd: Option<&Path>) -> Decision {
    let mut d = Decision::allow();
    if m == Mode::Off {
        return d;
    }
    let Some(_level) = Depth::enter(cwd) else {
        return finalize(m, too_deep());
    };

    // Without a cwd, `.` and `..` still mean this process's directory.
    let base = abs_cwd(cwd);
    let cwd = base.as_deref();

    // `%ComSpec% /c ..`, `& $env:ComSpec ..`: the program word is judged by what it names.
    let name = base_name(&expand_env(&expand_dollar_env(program)));

    check_env_command(&name, args, &mut d);

    if name == "wsl" && args.iter().any(|a| a == "--unregister") {
        d.deny("wsl --unregister deletes the distribution and its disk");
    }

    // No agent can answer a UAC prompt: elevation either hangs or pops a dialog on the
    // user's desktop. The human can still run the command themselves.
    if elevates(&name, args) {
        d.deny("requesting elevation (UAC); run it as the current user instead");
    }

    // Judged per program, not per line: a cmdlet can also arrive as `program` + `args`.
    if name == "invoke-expression" || name == "iex" || name.starts_with("iex(") {
        d.deny("Invoke-Expression executes arbitrary code");
    }

    // `start "title" prog`: the tokenizer has dropped the quotes, so a title cannot be told from the
    // program. Judge both readings; deny wins.
    if name == "start" {
        if !spend() {
            merge(&mut d, too_deep());
            return finalize(m, d);
        }
        // Switches may come before and after the title: `start "x" /b cmd ..`.
        let skip = |mut i: usize| {
            while args.get(i).is_some_and(|a| a.starts_with('/') && a.len() <= 8) {
                i += if args[i].eq_ignore_ascii_case("/d") { 2 } else { 1 };
            }
            i
        };
        let i = skip(0);
        for k in [i, skip(i + 1)] {
            if let Some(p) = args.get(k) {
                merge(&mut d, check_mode(m, p, &args[k + 1..], cwd));
            }
        }
        return finalize(m, d);
    }

    // `env`, `xargs`, `timeout`, `nohup`, `sudo`, `wsl`, `command` are transparent wrappers: judge the
    // payload, not the wrapper.
    if let Some((prog, rest)) = unwrap_wrapper(&name, args) {
        merge(&mut d, check_mode(m, &prog, &rest, cwd));
        return finalize(m, d);
    }

    let call = Call { m, name: &name, args, cwd };
    // Under PowerShell `cp` is Copy-Item: judge both, `cp.exe` may be meant.
    let cmdlet = ps_alias(&name).filter(|_| POWERSHELL.with(std::cell::Cell::get));
    for call in std::iter::once(call).chain(cmdlet.map(|name| Call { name, ..call })) {
        for rules in [
            launch_rules,
            file_rules,
            network_rules,
            code_rules,
            dev_rules,
            admin_rules,
            log_rules,
            registry_rules,
            fsutil_rules,
        ] {
            rules(&call, &mut d);
        }
    }

    // Credential egress is only meaningful for a program that actually talks
    // to the network. Scoping it here keeps ordinary commands whose arguments
    // merely mention ".env" (commit messages, grep patterns) unblocked.
    if is_network_program(&name) && uploads_secret(&name, args) {
        d.deny("command can upload credentials to the network");
    }

    finalize(m, d)
}

pub fn check_shell_mode(m: Mode, command: &str, cwd: Option<&Path>) -> Decision {
    check_shell_mode_with_cmd(m, command, cwd, TRY_CMD_SQ.with(std::cell::Cell::get))
}

fn check_shell_mode_with_cmd(m: Mode, command: &str, cwd: Option<&Path>, try_cmd_sq: bool) -> Decision {
    if m == Mode::Off {
        return Decision::allow();
    }
    let Some(_level) = Depth::enter(cwd) else {
        return finalize(m, too_deep());
    };
    let mut d = judge_text(m, command, cwd, try_cmd_sq);
    // These readings only add to the verdict on the line as written.
    let texts = without_unrun_text(command);
    if !texts.is_empty() {
        let _added = Added::enter();
        for text in texts {
            merge(&mut d, judge_text(m, &text, cwd, try_cmd_sq));
        }
    }
    finalize(m, d)
}

fn finalize(m: Mode, mut d: Decision) -> Decision {
    match m {
        Mode::Off => Decision::allow(),
        Mode::Strict => {
            if d.level == Level::Warn {
                d.level = Level::Deny;
                d.reasons.push("strict mode escalates warnings".to_string());
            }
            d
        }
        Mode::Safe => d,
    }
}

pub(crate) fn merge(dst: &mut Decision, src: Decision) {
    for r in src.reasons {
        match src.level {
            Level::Deny => dst.deny(r),
            Level::Warn => dst.warn(r),
            Level::Allow => {}
        }
    }
}

fn base_name(program: &str) -> String {
    Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase()
}

/// A switch word without its one leading `/` or `-`, lowercased: `/Create` is `create`.
fn op(a: &str) -> String {
    a.strip_prefix(['/', '-']).unwrap_or(a).to_ascii_lowercase()
}

/// The operation word of `reg`, `schtasks` and `sc`: the first argument that is not a `\\server`
/// target, read without a leading `/` or `-` (`sc \\host create`, `schtasks /delete`).
fn op_word(args: &[String]) -> Option<String> {
    args.iter().find(|a| !a.starts_with(r"\\")).map(|a| op(a))
}

/// Whether an argument, bare or as a switch, is one of `words`.
fn says(args: &[String], words: &[&str]) -> bool {
    args.iter().any(|a| words.contains(&op(a).as_str()))
}

/// What a command line hands to the first of `verbs`: the words after it that are no switches, without their quotes.
fn operands_after<'a>(args: &'a [String], verbs: &[&str]) -> Vec<&'a str> {
    let after = args.iter().skip_while(|a| !verbs.contains(&op(a).as_str())).skip(1);
    after.map(|a| a.trim_matches('"')).filter(|a| !a.starts_with(['/', '-'])).collect()
}

/// `-WhatIf` only reports what a cmdlet would do; `-WhatIf:$false` and a `-WhatIf` path after `--` do not.
fn only_reports(args: &[String]) -> bool {
    let mut switches = args.iter().take_while(|a| *a != "--");
    switches.any(|a| a.eq_ignore_ascii_case("-whatif") || a.eq_ignore_ascii_case("-whatif:$true"))
}
