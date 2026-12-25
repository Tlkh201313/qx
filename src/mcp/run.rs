//! The `run` tool: from a call's fields to one judged command, and running it.

use super::args::{env_arg, flag_arg, fold_shell_program, number_arg, text_arg, Cmd, RUN_KEYS};
use super::batch::{run_cmds_batch, BatchCtx};
use super::cancel::{spawn_slot, Inflight};
use super::cwd::{call_folder, cd_arg, cd_reply, no_cwd_note, or_own_folder, peel_simple_cd};
use super::jobs::{human, job_call, register_job, running_reply, spawn_runner, RunCtx, RunResult, JOB_MAX_MS};
use super::macros::{save_macro, SaveStatus};
use super::shortcut::{drop_reply, list_macros_reply, shortcut, valid_macro_name, Shortcut, RESERVED_VERBS};
use crate::reply::Reply;
use crate::{builtin, client, exec, guard, npm, redact};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_REPEAT_TRACK: usize = 256;
const REPEAT_HINT_MIN_CHARS: usize = 60;

pub(super) fn note_repeat_hint(dir: &Path, cmd: &Cmd, shown: &str) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let chars = shown.chars().count();
    if chars < REPEAT_HINT_MIN_CHARS || redact::redact(shown).1 > 0 {
        return None;
    }
    static SEEN: OnceLock<Mutex<std::collections::HashMap<u64, u8>>> = OnceLock::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (crate::fsops::norm_dir_key(dir), cmd).hash(&mut h);
    let key = h.finish();
    let mut g = SEEN.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= MAX_REPEAT_TRACK && !g.contains_key(&key) {
        g.clear();
    }
    let count = g.entry(key).or_insert(0);
    *count = count.saturating_add(1);
    (*count == 2).then(|| format!("[qx] repeated {chars}c cmd; pass save:\"name\" to reuse as @name\n"))
}

pub(super) fn judge(cmd: &Cmd, cwd: Option<&Path>, env: &[(String, String)]) -> guard::Decision {
    let mut decision = match cmd {
        Cmd::Direct { program, args } => guard::check(program, args, cwd),
        Cmd::Shell { command, shell } => guard::check_shell(command, shell, cwd),
    };
    guard::merge(&mut decision, guard::check_env(env));
    if let Cmd::Shell { command, .. } = cmd {
        guard::merge(&mut decision, guard::check_env(&exec::peel_env(command).0));
    }
    decision
}

pub(super) fn blocked_reply(decision: &guard::Decision) -> Reply {
    let text = format!(
        "[qx guard] BLOCKED: {}\nThe command was not executed. Rewrite it with explicit paths (no pipes into delete, no computed targets), or use the native shell tool if the user really wants it.",
        decision.summary()
    );
    let structured = json!({
        "blocked": true,
        "source": "guard",
        "exit_code": 126,
        "guard_warning": decision.summary()
    });
    Reply { structured, blocked: true, ..Reply::error(text) }
}

/// The reply for a command that was stopped before it could report: `why` ends the text, `source` says who stopped it.
pub(super) fn stopped_reply(why: &str, source: Option<&str>) -> Reply {
    Reply {
        structured: json!({"timed_out": true, "exit_code": 124, "source": source}),
        timed_out: true,
        ..Reply::error(format!("exit_code: 124\ntimed_out: true\n({why})\n"))
    }
}

pub(super) fn run_call(id: &Option<Value>, args: &Value, batch: Option<&BatchCtx>) -> Reply {
    crate::marks::mark("c_start");
    let mut note = None;
    let mut reply = run_call_noting(id, args, batch, &mut note).unwrap_or_else(Reply::error);
    // Here, so no early return can forget it. Only a command that ran has said it already.
    if let Some(n) = note.filter(|n| !reply.text.contains(n)) {
        reply.text.insert_str(0, &n.replacen("ran in", "used", 1));
    }
    if batch.is_none() {
        crate::marks::print();
    }
    reply
}

/// `note` is set as soon as the folder is known, under a project only: without one, only a command that
/// ran names its folder. `Err` is qx's own refusal: nothing ran.
fn run_call_noting(id: &Option<Value>, args: &Value, batch: Option<&BatchCtx>, note: &mut Option<String>) -> Result<Reply, String> {
    let folded = fold_shell_program(args);
    let args = folded.as_ref().unwrap_or(args);
    // A misspelt key (`cwdd`, `timeout`) would run the command in the wrong place or for the wrong time.
    if let Some(bad) = args.as_object().and_then(|m| m.keys().find(|k| !RUN_KEYS.contains(&k.as_str()))) {
        return Err(format!("unknown argument `{bad}`; `run` takes: {}", RUN_KEYS.join(", ")));
    }
    // A field of the wrong type is an error: ignoring it would run the command somewhere else
    // (`cwd`), for another time (`timeout_ms`), or as a different command (`program`).
    let env = env_arg(args)?;
    let named_cwd = text_arg(args, &["cwd", "workdir"])?;
    let save = text_arg(args, &["save"])?.map(str::trim).filter(|s| !s.is_empty());
    let timeout_ms = number_arg(args, &["timeout_ms", "timeoutMs"])?.unwrap_or(120_000).clamp(1_000, 3_600_000);
    let wait_ms = number_arg(args, &["wait_ms"])?.unwrap_or(15_000);
    let background = flag_arg(args, &["background", "run_in_background"]);
    let cmds = args.get("cmds").filter(|v| !v.is_null());
    if let Some(job) = text_arg(args, &["job"])?.map(str::trim).filter(|j| !j.is_empty()) {
        if cmds.is_some() {
            return Err("use `job` alone (not with `cmds`)".into());
        }
        return Ok(job_call(id, job, wait_ms, flag_arg(args, &["kill"])));
    }
    if let Some(s) = save.filter(|s| !valid_macro_name(s)) {
        return Err(format!("invalid `save` name {s:?}: use 1..32 of [A-Za-z0-9_:-], not a reserved verb ({})", RESERVED_VERBS.join(", ")));
    }
    let cmd = Cmd::of(args);
    if let Some(cmds) = cmds {
        if save.is_some() || background || !matches!(cmd, Ok(None)) {
            return Err("use `cmds` alone (not with `program`, `args`, `command`, `save`, or `background`)".into());
        }
        let items = cmds.as_array().ok_or("`cmds` must be an array of command strings or objects")?;
        let dir = call_folder(named_cwd)?;
        if let Some(d) = dir.as_ref().filter(|_| named_cwd.is_some()) {
            crate::fsops::note_cwd(d);
        }
        return Ok(run_cmds_batch(id, items, args, &or_own_folder(dir), named_cwd.is_none()));
    }
    let cmd = cmd?;
    let cd_line = match &cmd {
        Some(Cmd::Shell { command, .. }) => cd_arg(command),
        _ => None,
    };
    // A default folder that is gone fails every call but an `@cd <dir>` that moves off it.
    let (mut cwd, default_lost) = match call_folder(named_cwd) {
        Ok(dir) => (dir, false),
        Err(_) if named_cwd.is_none() && cd_line.is_some_and(|arg| !arg.is_empty()) => (None, true),
        Err(why) => return Err(why),
    };
    if let Some(d) = cwd.as_ref().filter(|_| named_cwd.is_some() && batch.is_none()) {
        crate::fsops::note_cwd(d);
    }
    let noting = named_cwd.is_none() && batch.is_none() && !default_lost && crate::fsops::project().is_some();
    if noting {
        *note = no_cwd_note(cwd.clone());
    }
    let alone = save.is_none() && !background;
    if let Some(arg) = cd_line {
        if !alone {
            return Err("@cd cannot be used with `save` or `background`".into());
        }
        return cd_reply(arg, (!default_lost).then(|| or_own_folder(cwd)));
    }

    // Before the guard, so it always judges the real command.
    let here = or_own_folder(cwd.clone());
    let found = match &cmd {
        Some(Cmd::Shell { command, .. }) => shortcut(command, &here)?,
        _ => None,
    };
    let from_shortcut = found.is_some();
    let history = |text: String| Reply::new(text, json!({"source": "history", "exit_code": 0}));
    let cmd = match found {
        None => cmd.ok_or("provide `program` + `args`, `command`, or `cmds`")?,
        Some(Shortcut::Saved { name, cmd: saved, cwd: home }) => {
            // A macro saved with a `cwd` runs there unless this call names its own.
            if let Some(home) = home.filter(|_| named_cwd.is_none()) {
                let dir = PathBuf::from(&home);
                if !dir.is_dir() {
                    return Err(format!("@{name} saved cwd is missing: {home}"));
                }
                cwd = Some(dir);
                if noting {
                    *note = no_cwd_note(cwd.clone());
                }
            }
            match (saved, text_arg(args, &["shell"])?) {
                (Cmd::Shell { command, .. }, Some(shell)) if shell != "auto" => Cmd::Shell { command, shell: shell.to_string() },
                (saved, _) => saved,
            }
        }
        Some(_) if !alone => return Err("`save` and `background` cannot be used with a built-in @verb".into()),
        Some(Shortcut::Drop(name)) => return drop_reply(name),
        Some(Shortcut::Hist(query)) => {
            return Ok(history(crate::history::list(&here, 15, Some(query).filter(|q| !q.is_empty()), false, false)));
        }
        Some(Shortcut::Show(key)) => return crate::history::show(&here, key).map(history).ok_or(format!("no history entry {key}")),
        Some(Shortcut::List) => return Ok(list_macros_reply(&here)),
        Some(Shortcut::Verb(mut steps)) if steps.len() == 1 => {
            let (program, args) = steps.remove(0);
            Cmd::Direct { program, args }
        }
        Some(Shortcut::Verb(steps)) => {
            let steps: Vec<Value> = steps.into_iter().map(|(program, args)| json!({"program": program, "args": args})).collect();
            return Ok(run_cmds_batch(id, &steps, args, &here, named_cwd.is_none()));
        }
    };
    let call = CmdCall { cmd, cwd, env, named_cwd: named_cwd.is_some(), save, from_shortcut, background, timeout_ms };
    Ok(run_command(id, args, batch, call))
}

/// One command with its folder settled and its shortcuts resolved. `args` still has the plain switches.
struct CmdCall<'a> {
    pub(super) cmd: Cmd,
    pub(super) cwd: Option<PathBuf>,
    pub(super) env: Vec<(String, String)>,
    named_cwd: bool,
    pub(super) save: Option<&'a str>,
    from_shortcut: bool,
    pub(super) background: bool,
    pub(super) timeout_ms: u64,
}

fn run_command(id: &Option<Value>, args: &Value, batch: Option<&BatchCtx>, call: CmdCall) -> Reply {
    let CmdCall { cmd, cwd, mut env, named_cwd, save, from_shortcut, background, timeout_ms } = call;
    let inside_batch = batch.is_some();
    let inflight = match batch {
        Some(b) => Inflight::child(b.parent_cancel.clone()),
        None => Inflight::begin(id),
    };
    // Cancelled while it waited for a worker slot, or the client already left: run nothing.
    // Built-ins would otherwise finish their file changes and a program would be spawned just to be killed.
    if inflight.cancelled() {
        return stopped_reply("cancelled before it started; not run", Some("cancelled"));
    }
    let text = cmd.text();
    let decision = judge(&cmd, cwd.as_deref(), &env);
    guard::record("mcp", &text, &decision);
    crate::marks::mark("c_judged");
    if !decision.allowed() {
        return blocked_reply(&decision);
    }
    // Save only after the guard clears the command; future `@name` calls still re-run the guard.
    let prefix = save.map_or_else(String::new, |name| {
        let home = cwd.as_ref().filter(|_| named_cwd).map(|d| d.to_string_lossy().into_owned());
        match save_macro(name, cmd.clone(), home) {
            SaveStatus::Persisted => format!("[qx] saved @{name} (persisted)\n"),
            SaveStatus::SessionSecret => format!("[qx] saved @{name} (session only: secret detected, not persisted)\n"),
            SaveStatus::SessionOnly(e) if e.is_empty() => format!("[qx] saved @{name}\n"),
            SaveStatus::SessionOnly(e) => format!("[qx] saved @{name} (session only: could not persist: {e})\n"),
        }
    });
    // What the repeat hint and the history file it under: `cd <dir> && x` is `x` in that folder.
    let (filed_dir, filed) = match &cmd {
        Cmd::Shell { command, shell } => peel_simple_cd(command, cwd.as_deref(), shell)
            .map(|(dir, rest)| (dir, Cmd::Shell { command: rest.to_string(), shell: shell.clone() })),
        Cmd::Direct { .. } => None,
    }
    .unwrap_or_else(|| (or_own_folder(cwd.clone()), cmd.clone()));
    let repeat_hint = if !inside_batch && save.is_none() && !from_shortcut && !background {
        note_repeat_hint(&filed_dir, &filed, &text)
    } else {
        None
    };
    // Said on every reply, a replay too, so history keeps it out of what it records.
    let cwd_note = if named_cwd || inside_batch { None } else { no_cwd_note(cwd.clone()) };
    // A repeat of a passing test/lint run in an unchanged tree is answered from memory. `mode: full` and a
    // custom `env` change what comes back, and a background call wants a job: none of them replay or record.
    // Args with whitespace are not told apart once joined (`cat "a b"` vs `cat a b`): no history either.
    let full = args.get("mode").and_then(Value::as_str) == Some("full");
    let spaced = matches!(&cmd, Cmd::Direct { args, .. } if args.iter().any(|a| a.contains(char::is_whitespace)));
    let history = if full || background || spaced || !env.is_empty() {
        None
    } else {
        let filed = filed.text();
        match crate::history::before(&filed_dir, &filed, flag_arg(args, &["fresh"])) {
            crate::history::Before::Replay(code, text) => {
                let text = format!("{prefix}{}{text}{}", cwd_note.unwrap_or_default(), repeat_hint.unwrap_or_default());
                return Reply {
                    is_error: code != 0 && client::exit_is_error(),
                    exit: Some(code),
                    ..Reply::new(text, json!({"source": "replay", "exit_code": code}))
                };
            }
            crate::history::Before::Run(fp) => Some((filed_dir, filed, fp)),
        }
    };

    // The foreground wait never passes dsh's own limit; what is still running then is a job.
    // Batch items never promote to background jobs: timeouts kill them and report exit 124.
    let promote = !inside_batch && std::env::var("QX_PROMOTE").ok().as_deref() != Some("off") && !flag_arg(args, &["kill_on_timeout"]);
    let window = Duration::from_millis(if promote { timeout_ms.min(client::current().spec().wait_ms) } else { timeout_ms });
    let hard = if promote { Duration::from_millis(JOB_MAX_MS) } else { window };
    // mode "full" promises the untouched text: built-ins must not sample their own output either.
    if full {
        env.push(("QX_LS_FULL".into(), "1".into()));
    }
    let ctx = RunCtx {
        label: cmd.label(),
        cwd: cwd.clone(),
        full,
        guard_warning: (decision.level == guard::Level::Warn).then(|| decision.summary()),
        cwd_note,
        history,
        repeat_hint,
    };
    crate::marks::mark("c_ready");
    let rec = spawn_runner(ctx, move || {
        crate::marks::mark("c_thread");
        let done = execute(cmd, env, cwd, window, hard);
        crate::marks::mark("c_ran");
        done
    });

    // `background` still gives a command that ends at once a plain answer.
    let wait = if background { Duration::from_millis(300) } else { window + Duration::from_millis(400) };
    if rec.wait(std::time::Instant::now() + wait, &inflight, true) {
        return rec.report(&prefix);
    }
    if inflight.cancelled() {
        return stopped_reply("cancelled", Some("cancelled"));
    }
    if !promote || !register_job(&rec) {
        // No job to hand over to: stop it, as a timeout always did.
        rec.cancel.store(true, Ordering::Relaxed);
        if rec.wait(std::time::Instant::now() + Duration::from_secs(5), &inflight, true) {
            return rec.report(&prefix);
        }
        return stopped_reply(if inside_batch { "stopped after timeout" } else { "stopped; too many background jobs" }, None);
    }
    let headline = if background {
        format!("job {} started", rec.id())
    } else {
        format!("still running after {}; moved to background job {}", human(rec.started.elapsed()), rec.id())
    };
    let mut reply = running_reply(&rec, &headline);
    reply.text.insert_str(0, rec.ctx.cwd_note.as_deref().unwrap_or(""));
    reply.text.push_str(rec.ctx.repeat_hint.as_deref().unwrap_or(""));
    reply
}

/// Runs `cmd` on this thread: a program as it is; a line through the planner, else without a shell when it is
/// one plain command, else in its shell. `window` bounds the wait for a process slot, `hard` the run.
fn execute(cmd: Cmd, mut envs: Vec<(String, String)>, cwd: Option<PathBuf>, window: Duration, hard: Duration) -> RunResult {
    let (line, shell) = match cmd {
        Cmd::Direct { program, args } => return run_direct(&program, &args, &envs, cwd.as_deref(), window, hard, "program"),
        Cmd::Shell { command, shell } => (command, shell),
    };
    let acquire = |rem: Option<Duration>| {
        let budget = rem.map_or(window, |r| window.min(r));
        spawn_slot(std::time::Instant::now() + budget).map(|s| Box::new(s) as Box<dyn std::any::Any>)
    };
    let plan_ctx = crate::shell_plan::RunContext {
        shell: &shell,
        base_envs: &envs,
        base_cwd: cwd.as_deref(),
        hard: Some(hard),
        acquire_slot: Some(&acquire),
    };
    if let Some(res) = crate::shell_plan::try_run(&line, &plan_ctx) {
        return res;
    }
    // The guard judged the whole line; env prefixes only change what runs.
    // The call's own `env` first: a prefix written in the line is the more specific one.
    let bash_paths = exec::bash_places_paths(&line, &shell);
    let (peeled, line) = exec::peel_env(&line);
    envs.extend(peeled);
    let direct = exec::split_simple(line)
        .filter(|_| !bash_paths)
        .and_then(|(program, args)| run_direct(&program, &args, &envs, cwd.as_deref(), window, hard, "direct").ok());
    if let Some(done) = direct {
        return Ok(done);
    }
    let _slot = match spawn_slot(std::time::Instant::now() + window) {
        Ok(slot) => slot,
        Err(why) => return Ok((exec::Outcome::busy(why), "busy")),
    };
    exec::run_shell(line, if bash_paths { "bash" } else { &shell }, &envs, &cwd, Some(hard)).map(|o| (o, "shell"))
}

/// Run without a shell: the npm fast path, a built-in, then the real program.
/// `plain` names the source when the real program ran. Err is the message for the agent.
fn run_direct(
    program: &str,
    args: &[String],
    envs: &[(String, String)],
    cwd: Option<&std::path::Path>,
    timeout: Duration,
    hard: Duration,
    plain: &'static str,
) -> Result<(exec::Outcome, &'static str), String> {
    let started = |e| format!("failed to start: {e}");
    if !exec::needs_real_npm(envs) {
        if let Some(mut cmds) = npm::direct(program, args, cwd) {
            for c in &mut cmds {
                exec::apply_envs(c, envs);
            }
            let _slot = match spawn_slot(std::time::Instant::now() + timeout) {
                Ok(s) => s,
                Err(msg) => return Ok((exec::Outcome::busy(msg), "busy")),
            };
            return exec::run_chain(cmds, exec::ErrTo::Capture, Some(hard)).map(|o| (o, "direct")).map_err(started);
        }
    }
    // Built-ins run in this thread and stop at the same `hard` limit as a child: past `timeout`
    // the call turns into a job and the work goes on, it is not cut at the first answer.
    struct Deadline;
    impl Drop for Deadline {
        fn drop(&mut self) {
            exec::set_deadline(None);
        }
    }
    let _deadline = Deadline;
    exec::set_deadline(Some(std::time::Instant::now() + hard));
    if let Some(o) = builtin::try_exec(program, args, cwd, envs) {
        // A built-in that finished its work right at the deadline did the work: report it done.
        return Ok((if exec::should_stop() && o.code != 0 { o.stopped() } else { o }, "builtin"));
    }
    // A built-in that declined because it was stopped must not start the real tool instead.
    if exec::should_stop() {
        return Ok((exec::Outcome::default().stopped(), "builtin"));
    }
    let hard = exec::time_left().unwrap_or(hard);
    let mut cmd = exec::build_command_env(program, args, cwd, envs)?;
    exec::apply_envs(&mut cmd, envs);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let _slot = match spawn_slot(std::time::Instant::now() + timeout) {
        Ok(s) => s,
        Err(msg) => return Ok((exec::Outcome::busy(msg), "busy")),
    };
    exec::run_captured(cmd, Some(hard)).map(|o| (o, plain)).map_err(started)
}
