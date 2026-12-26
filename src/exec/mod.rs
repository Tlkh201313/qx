//! Process execution: direct spawn, shell fallback, capture with timeout.

mod capture;
mod command;
mod env;
mod job;
mod line;
/// Pipes a background descendant still holds after its command returned. One thread drains them
/// all and throws the bytes away: the daemon neither blocks on a full pipe nor fails on a closed
/// one. The thread ends with the last pipe; the next orphan starts a new one.
mod orphans;
mod pick;
mod python_stub;
mod quote;
mod run;
mod std_handles;
/// One powershell.exe already past its startup (0.3 s idle, seconds on a busy machine), parked
/// on stdin until a call hands it a script. Only a long-lived process (the MCP server) parks
/// one. Each runs one script and exits, so no `$env:`, location or variable outlives its call.
mod warm;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use run::wait_or_kill;
pub(crate) use capture::{PIPE_CAP, Progress, decode, decode_output, decode_owned, set_progress_slot};
pub use command::{bash_places_paths, build_command, build_command_at, build_command_env, build_command_in, build_shell, build_shell_in, command_for, needs_real_npm};
pub(crate) use command::{CMD_SEPARATORS, cmd_arg_ends, cmd_cuts_words};
pub use env::{apply_cwd, apply_envs, apply_node_cache, prepare};
pub(crate) use env::apply_child_defaults;
pub use line::{peel_env, split_simple};
pub(crate) use line::assignment_word;
pub(crate) use pick::{heredoc_body, heredoc_word, is_file_switch, is_powershell, is_powershell_line, pick_shell, shell_for};
pub(crate) use python_stub::write_atomic;
pub(crate) use quote::{caret_is_text, cmd_line_text, msys_runtime};
pub use run::{ErrTo, INHERIT_STDIN, Io, OutTo, run_captured, run_io, run_piped, set_cancel, set_deadline, should_stop, time_left};
pub use std_handles::seal_std_handles;
pub use warm::enable as keep_powershell_warm;
pub use warm::top_up as top_up_powershell;

#[derive(Clone, Default)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
    pub timed_out: bool,
    /// The 16 MiB capture limit dropped output.
    pub cut: bool,
}

impl Outcome {
    /// Cut short by a cancel or the call's time limit.
    pub fn stopped(self) -> Outcome {
        Outcome { code: 124, timed_out: true, ..self }
    }

    /// Never started: no process slot came free in time.
    pub fn busy(msg: String) -> Outcome {
        Outcome { stderr: msg, ..Outcome::default() }.stopped()
    }
}

/// Run one `command` through `shell`, with env prefixes, a cwd and one retry for a startup
/// flake that is not the command's fault.
pub fn run_shell(
    command: &str,
    shell: &str,
    envs: &[(String, String)],
    cwd: &Option<PathBuf>,
    timeout: Option<Duration>,
) -> Result<Outcome, String> {
    for attempt in 0..2 {
        let mut cmd = build_shell_in(command, shell, cwd.as_deref(), envs)?;
        apply_envs(&mut cmd, envs);
        apply_cwd(&mut cmd, cwd);
        let out = run_captured(cmd, timeout).map_err(|e| format!("failed to start: {e}"))?;
        if attempt == 0 && msys_startup_flake(&out) {
            continue;
        }
        return Ok(out);
    }
    unreachable!("the loop returns on the second attempt")
}

/// msys bash sometimes cannot create its shared-memory object under a restricted token and
/// dies with 0xC0000142 before running the command. Startup is ~50 ms, so retry once
/// instead of handing the model a cryptic NTSTATUS.
fn msys_startup_flake(o: &Outcome) -> bool {
    const STATUS_DLL_INIT_FAILED: i32 = -1073741502;
    o.code == STATUS_DLL_INIT_FAILED && o.stderr.to_ascii_lowercase().contains("msys")
}

/// Run commands in order and stop at the first failure, like npm's
/// pre/main/post scripts. Output is concatenated; the code is the last one run.
pub fn run_chain(cmds: Vec<Command>, err: ErrTo, timeout: Option<Duration>) -> std::io::Result<Outcome> {
    chain(cmds, timeout, |cmd, left| run_io(cmd, Io { err, ..Io::default() }, left))
}

/// `run_chain` for a pipe, as `run_piped` is `run_io` for one.
pub fn run_chain_piped(cmds: Vec<Command>, err: ErrTo, timeout: Option<Duration>) -> std::io::Result<(Outcome, Option<Vec<u8>>)> {
    let mut all = Some(Vec::new());
    let out = chain(cmds, timeout, |cmd, left| {
        let (o, bytes) = run_piped(cmd, Io { err, ..Io::default() }, None, left)?;
        all = all.take().zip(bytes).map(|(mut all, bytes)| {
            all.extend(bytes);
            all
        });
        Ok(o)
    })?;
    Ok((out, all.filter(|a| a.len() <= PIPE_CAP)))
}

fn chain(
    cmds: Vec<Command>,
    timeout: Option<Duration>,
    mut run: impl FnMut(Command, Option<Duration>) -> std::io::Result<Outcome>,
) -> std::io::Result<Outcome> {
    let start = Instant::now();
    let mut all = Outcome::default();
    for (i, cmd) in cmds.into_iter().enumerate() {
        let o = match run(cmd, timeout.map(|t| t.saturating_sub(start.elapsed()))) {
            Ok(o) => o,
            // Earlier steps already ran: report this one as failed, so no caller falls back to
            // running the whole chain again.
            Err(e) if i > 0 => {
                all.stderr.push_str(&format!("[qx] failed to start: {e}\n"));
                all.code = 1;
                break;
            }
            Err(e) => return Err(e),
        };
        all.stdout.push_str(&o.stdout);
        all.stderr.push_str(&o.stderr);
        all.code = o.code;
        all.timed_out = o.timed_out;
        all.cut |= o.cut;
        if o.code != 0 {
            break;
        }
    }
    all.elapsed = start.elapsed();
    Ok(all)
}

pub fn run_stream(cmd: &mut Command, timeout: Option<Duration>) -> std::io::Result<i32> {
    cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    run_attached(cmd, timeout)
}

/// Start `cmd` with the handles it was given and wait. Its process tree dies with qx (a kill-on-close
/// job), so a caller that is killed on a timeout does not leave the command running.
pub fn run_attached(cmd: &mut Command, timeout: Option<Duration>) -> std::io::Result<i32> {
    let mut child = cmd.spawn()?;
    let job = job::Job::assign(&child);
    Ok(wait_or_kill(&mut child, job, timeout)?.0)
}
