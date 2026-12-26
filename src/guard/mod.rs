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
mod vars;

use admin::admin_rules;
use code::code_rules;
use dev::dev_rules;
pub(crate) use dev::sub_index;
use env::check_env_command;
use file::file_rules;
use fsutil::fsutil_rules;
use launch::{after_start_switches, elevates, launch_rules, payloads};
use lex::{QUOTED_DASH, cmd_cut, without_redirects};
use line::judge_text;
use log::log_rules;
use network::{is_network_program, network_rules, uploads_secret};
use path::{clean, forget_lookups};
use ps::{ps_alias, ps_lists};
use registry::registry_rules;
use script::without_unrun_text;
use vars::{expand_dollar_env, expand_env};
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
        let reason = reason.replace(QUOTED_DASH, "-");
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
    let chosen = crate::exec::shell_for(crate::exec::peel_env(command).1, shell);
    let kind = match chosen {
        "powershell" => Shell::Ps,
        "bash" => Shell::Posix,
        _ => Shell::Cmd,
    };
    check_payload_kind(mode(), command, cwd, kind)
}

/// Like `check_shell_mode`, for a caller that explicitly knows the host tool is PowerShell or
/// Bash (e.g. `qx hook claude`). Both quote `'...'` and neither splits `&>` like cmd.exe, so the
/// cmd.exe single-quote reading is skipped (avoiding false denies on `sed 's|at ...|...|'`).
pub fn check_shell_mode_for(m: Mode, command: &str, powershell: bool, cwd: Option<&Path>) -> Decision {
    check_payload_kind(m, command, cwd, if powershell { Shell::Ps } else { Shell::Posix })
}

/// How many launchers, `$(..)` and `-c` payloads deep the guard follows before it gives up and
/// refuses: each level recurses, and a hostile line must not be able to overflow the server's stack.
const MAX_DEPTH: usize = 24;

/// How many line readings one top-level check may spend on each kind of `Reading`. Each level is judged
/// up to four ways and recurses into its `$(..)` and `-c` payloads, so without a shared budget the
/// work doubles per nesting level even though the depth stays under `MAX_DEPTH`.
const MAX_WORK: usize = 2_000;

/// How many bytes of Bash loop bodies and `case` arms one top-level check reads beyond the line as written, for each
/// kind of `Reading`.
const MAX_LOOP_BYTES: usize = 8 * 1024;

thread_local! {
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BUDGET: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_WORK) };
    static LOOP_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_LOOP_BYTES) };
    /// The directory the top-level call runs in. A `cd` later in the line moves the shell, not the
    /// workspace: deleting this directory or a parent of it stays refused wherever the shell went.
    static ORIGIN: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// The shell that parses the line being judged.
    static SHELL: std::cell::Cell<Shell> = const { std::cell::Cell::new(Shell::Cmd) };
    /// Which reading of the line is being judged.
    static READING: std::cell::Cell<Reading> = const { std::cell::Cell::new(Reading::Written) };
    /// `BUDGET` and `LOOP_BYTES` of the readings that wait. Each has its own, so that one takes nothing from another.
    static SPARE: std::cell::Cell<[(usize, usize); READINGS]> = const { std::cell::Cell::new([(MAX_WORK, MAX_LOOP_BYTES); READINGS]) };
}

/// The line as written, and what is read after it and can only add to its verdict.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Reading {
    Written,
    /// Without its comments and heredocs, or what follows a loop.
    Added,
    /// Without its redirects.
    Plain,
    /// With its words bound to parameters and lists as PowerShell does it.
    Bound,
}

const READINGS: usize = Reading::Bound as usize + 1;

/// An added reading, for as long as it lives; the outer one comes back after. One inside another spends what the
/// outer one spends, unless it is a later kind.
struct Added(Reading);

impl Added {
    fn enter(reading: Reading) -> Option<Added> {
        let outer = READING.with(std::cell::Cell::get);
        (reading > outer).then(|| {
            switch(reading);
            Added(outer)
        })
    }
}

impl Drop for Added {
    fn drop(&mut self) {
        switch(self.0);
    }
}

fn switch(to: Reading) {
    let from = READING.with(|r| r.replace(to));
    let mut left = SPARE.with(std::cell::Cell::get);
    let (work, bytes) = left[to as usize];
    left[from as usize] = (BUDGET.with(|b| b.replace(work)), LOOP_BYTES.with(|b| b.replace(bytes)));
    SPARE.with(|s| s.set(left));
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
                    SPARE.with(|s| s.set([(MAX_WORK, MAX_LOOP_BYTES); READINGS]));
                    ORIGIN.with(|o| *o.borrow_mut() = abs_cwd(cwd));
                    forget_lookups();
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shell {
    /// PowerShell: `rm`, `del`, `rd`, `rmdir` and `erase` are Remove-Item there, which reads `a,b` as a list of paths.
    Ps,
    /// bash or sh.
    Posix,
    /// cmd.exe, or a shell qx does not know: cmd's quote-less reading (`'` is literal, `&>` splits) is judged too.
    Cmd,
}

fn shell() -> Shell {
    SHELL.with(std::cell::Cell::get)
}

/// Judging under one shell, for as long as it lives; the outer one comes back after.
struct Under(Shell);

impl Under {
    fn enter(shell: Shell) -> Under {
        Under(SHELL.with(|s| s.replace(shell)))
    }
}

impl Drop for Under {
    fn drop(&mut self) {
        SHELL.with(|s| s.set(self.0));
    }
}

fn check_payload_kind(m: Mode, line: &str, cwd: Option<&Path>, shell: Shell) -> Decision {
    let _under = Under::enter(shell);
    check_shell_mode(m, line, cwd)
}

/// Judge the script one shell hands to another. Written as `-c "… \$HOME …"`, the outer shell takes
/// the `\` away and the inner one expands `$HOME`: judge both readings, deny wins.
fn check_nested(m: Mode, line: &str, cwd: Option<&Path>, shell: Shell) -> Decision {
    let mut d = check_payload_kind(m, line, cwd, shell);
    if line.contains("\\$") {
        let unescaped = check_payload_kind(m, &line.replace("\\$", "$"), cwd, shell);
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
    if READING.with(std::cell::Cell::get) == Reading::Written {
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

    if let Some(lists) = ps_lists(args) {
        let _bound = Added::enter(Reading::Bound);
        merge(&mut d, check_mode(m, program, &lists, cwd));
    }

    // `%ComSpec% /c ..`, `& $env:ComSpec ..`: the program word is judged by what it names.
    let name = base_name(&expand_env(&expand_dollar_env(program)));

    // These words may go to cmd's own `del`, `move`, .. (`exec::build_command`), where a separator on the end of
    // one parts it from the next: `C:\Windows,` is `C:\Windows` there.
    if crate::exec::cmd_cuts_words(&name) {
        let parted: Vec<String> = args
            .iter()
            .map(|a| if a.starts_with('/') { a.clone() } else { crate::exec::cmd_arg_ends(&a.replace('/', "\\")).1.to_string() })
            .filter(|a| !a.is_empty())
            .collect();
        if parted != args {
            let _added = Added::enter(Reading::Added);
            merge(&mut d, check_mode(m, program, &parted, cwd));
        }
    }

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
        // Under PowerShell it is Start-Process.
        if shell() == Shell::Ps {
            let _bound = Added::enter(Reading::Bound);
            merge(&mut d, check_mode(m, "start-process", args, cwd));
        }
        // Switches may come before and after the title: `start "x" /b cmd ..`.
        let i = after_start_switches(args, 0);
        for k in [i, after_start_switches(args, i + 1)] {
            if let Some(p) = args.get(k) {
                merge(&mut d, check_mode(m, p, &args[k + 1..], cwd));
            }
        }
        return finalize(m, d);
    }

    // `env`, `xargs`, `timeout`, `nohup`, `sudo`, `wsl`, `command` are transparent wrappers: judge the
    // payload, not the wrapper.
    let payloads = payloads(&name, args);
    if !payloads.is_empty() {
        for (reading, (prog, rest)) in payloads {
            let _added = Added::enter(reading);
            merge(&mut d, check_mode(m, &prog, &rest, cwd));
        }
        return finalize(m, d);
    }

    let call = Call { m, name: &name, args, cwd };
    // Under PowerShell `cp` is Copy-Item: judge both, `cp.exe` may be meant.
    let cmdlet = ps_alias(&name).filter(|_| shell() == Shell::Ps);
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
    if m == Mode::Off {
        return Decision::allow();
    }
    let Some(_level) = Depth::enter(cwd) else {
        return finalize(m, too_deep());
    };
    let mut d = judge_text(m, command, cwd);
    let mut added = without_unrun_text(command);
    // The line as written is judged above with each word whole; cmd's own commands also get its parts.
    if shell() == Shell::Cmd {
        added.extend(cmd_cut(command));
    }
    // `rd /s /q C:\Windows>nul`: a redirect glued to a word hides it.
    let mut plain: Vec<String> = std::iter::once(command).chain(added.iter().map(String::as_str)).flat_map(without_redirects).collect();
    plain.sort();
    plain.dedup();
    for (reading, texts) in [(Reading::Added, added), (Reading::Plain, plain)] {
        let _added = Added::enter(reading);
        for text in texts {
            merge(&mut d, judge_text(m, &text, cwd));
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
