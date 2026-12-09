//! qx — fast local command executor for coding agents.

mod builtin;
mod client;
mod compact;
mod deploy;
mod digest;
mod doctor;
mod exec;
mod fsops;
#[cfg(test)]
mod fuzz;
mod guard;
mod history;
mod hook;
mod index;
mod mcp;
mod npm;
mod python;
mod redact;
mod resolve;
mod runmem;
mod setup;
mod stats;
#[cfg_attr(test, allow(dead_code))] // `mcp::serve` starts it outside tests only
mod warmup;

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Directory and command text of the captured CLI run in flight, set once after the guard passed so
/// `emit` can write it to the repo history, with the tree fingerprint taken before the run.
static HISTORY: std::sync::OnceLock<(PathBuf, String, Option<String>)> = std::sync::OnceLock::new();

struct RunOpts {
    stream: bool,
    compact: bool,
    max_lines: usize,
    head: usize,
    tail: usize,
    /// --max-lines, --head or --tail was given.
    limited: bool,
    timeout: Option<Duration>,
    cwd: Option<PathBuf>,
    shell: String,
}

impl Default for RunOpts {
    fn default() -> Self {
        Self {
            // A terminal wants live output; an agent wants a captured, compact reply.
            stream: std::io::stdout().is_terminal(),
            compact: true,
            max_lines: 200,
            head: 80,
            tail: 60,
            limited: false,
            timeout: None,
            cwd: None,
            shell: "auto".to_string(),
        }
    }
}

fn main() {
    exec::seal_std_handles();
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(dispatch(&args));
}

/// The first words `dispatch` takes as qx's own commands: `qx which git` is not `which git`.
pub const SUBCOMMANDS: &[&str] = &[
    "help", "version", "doctor", "bench", "deploy", "setup", "hook", "gain", "history", "mcp", "serve", "which", "check",
    "policy", "audit", "proxy", "squeeze", "outline", "slice", "orient", "symbols", "refs", "patch", "verify",
    "diff-symbols", "context", "impact",
];

fn dispatch(args: &[String]) -> i32 {
    let Some(first) = args.first() else {
        print_help();
        return 0;
    };

    match first.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            0
        }
        "-V" | "--version" | "version" => {
            println!("qx {VERSION}");
            0
        }
        "doctor" | "bench" => doctor::run(),
        "deploy" => deploy::run(&args[1..]),
        "setup" => setup::run(&args[1..]),
        "hook" => hook::run(&args[1..]),
        "gain" => gain(&args[1..]),
        "history" => history_cmd(&args[1..]),
        "mcp" | "serve" => mcp::serve(),
        "which" => which(&args[1..]),
        "check" | "policy" => check_cmd(&args[1..]),
        "audit" => audit_cmd(&args[1..]),
        "squeeze" => squeeze_cmd(&args[1..]),
        "outline" => outline_cmd(&args[1..]),
        "slice" => slice_cmd(&args[1..]),
        "orient" => orient_cmd(&args[1..]),
        "symbols" => symbols_cmd(&args[1..]),
        "refs" => refs_cmd(&args[1..]),
        "patch" => patch_cmd(&args[1..]),
        "verify" => verify_cmd(&args[1..]),
        "diff-symbols" => diff_symbols_cmd(&args[1..]),
        "context" => context_cmd(&args[1..]),
        "impact" => impact_cmd(&args[1..]),
        "proxy" => run_cli(&args[1..], true),
        _ => run_cli(args, false),
    }
}

/// Whether output streams live to the terminal: an explicit --stream/--capture decides; otherwise
/// a terminal streams, unless QX_REDACT=1 asks for redaction, which only captured output can get.
fn streams(tty: bool, explicit: Option<bool>, redact: Option<&str>) -> bool {
    explicit.unwrap_or(tty && !matches!(redact, Some("1" | "on")))
}

/// The value after a flag. A missing value, or another `--flag` in its place, is an error: `qx -c --raw`
/// must not run `--raw` as the command, and `--timeout --raw` must not swallow the flag.
fn flag_value<'a>(flag: &str, v: Option<&'a String>, what: &str) -> Result<&'a String, String> {
    v.filter(|v| !v.starts_with("--")).ok_or_else(|| format!("{flag} needs {what}"))
}

/// The number after a flag. `--timeout` (`secs`) also takes `30s`, `5m` and `1h`. A missing or bad value
/// is an error: a silent default would turn `--timeout 5m` into 120 s.
fn flag_num(flag: &str, v: Option<&String>, secs: bool) -> Result<u64, String> {
    let what = if secs { "a number of seconds (or 30s, 5m, 1h)" } else { "a whole number" };
    let v = flag_value(flag, v, what)?;
    let (num, scale) = match v.char_indices().last() {
        Some((i, 's')) if secs => (&v[..i], 1),
        Some((i, 'm')) if secs => (&v[..i], 60),
        Some((i, 'h')) if secs => (&v[..i], 3600),
        _ => (v.as_str(), 1),
    };
    num.parse::<u64>().ok().and_then(|n| n.checked_mul(scale)).ok_or_else(|| format!("{flag} needs {what} (got '{v}')"))
}

/// Seconds left until `deadline` (unix seconds): what a stage of a chained line may still use.
fn secs_until(deadline: u64) -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    deadline.saturating_sub(now)
}

/// The guard's verdict on a CLI command. For `-c` the `NAME=value` words in front of the line are
/// judged too, as the MCP path does: their values reach the child unseen by the line check.
fn cli_decision(shell_cmd: Option<&str>, shell: &str, rest: &[String], cwd: Option<&std::path::Path>) -> guard::Decision {
    let Some(sh) = shell_cmd else {
        return match rest.split_first() {
            Some((prog, args)) => guard::check(prog, args, cwd),
            None => guard::Decision::allow(),
        };
    };
    // Under PowerShell a simple-looking line still means PowerShell (`rd a,b` is Remove-Item on a list).
    let simple = if exec::shell_for(sh, shell) == "powershell" { None } else { exec::split_simple(sh) };
    let mut decision = if let Some((prog, sargs)) = simple {
        guard::check(&prog, &sargs, cwd)
    } else {
        guard::check_shell(sh, shell, cwd)
    };
    guard::merge(&mut decision, guard::check_env(&exec::peel_env(sh).0));
    decision
}

fn run_cli(args: &[String], force_raw: bool) -> i32 {
    let mut o = RunOpts::default();
    // `echo data | qx grep x`: the command reads qx's stdin. At a terminal it already does.
    // Not in tests: they share one process, and a test run's stdin is never a terminal, so this
    // would switch off the parked PowerShell (which refuses a call that reads stdin) for every test.
    #[cfg(not(test))]
    exec::INHERIT_STDIN.store(!std::io::stdin().is_terminal(), std::sync::atomic::Ordering::Relaxed);
    let tty = o.stream;
    let mut explicit_stream: Option<bool> = None;
    if force_raw {
        explicit_stream = Some(false);
        o.compact = false;
    }

    let mut i = 0usize;
    let mut shell_cmd: Option<String> = None;
    let mut deadline: Option<u64> = None;

    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        match a {
            "--stream" => {
                explicit_stream = Some(true);
                i += 1;
            }
            "--capture" => {
                explicit_stream = Some(false);
                i += 1;
            }
            "--raw" | "--full" | "--no-compact" => {
                o.compact = false;
                i += 1;
            }
            "--compact" => {
                o.compact = true;
                i += 1;
            }
            "--max-lines" | "--head" | "--tail" | "--timeout" | "--deadline" => {
                i += 1;
                let n = match flag_num(a, args.get(i), a == "--timeout") {
                    Ok(n) => n,
                    Err(e) => {
                        eprintln!("qx: {e}");
                        return 2;
                    }
                };
                match a {
                    "--timeout" => o.timeout = Some(Duration::from_secs(n)),
                    // The hook gives every stage of a chained line the same end time (unix seconds).
                    "--deadline" => deadline = Some(n),
                    _ => {
                        let n = usize::try_from(n).unwrap_or(usize::MAX);
                        match a {
                            "--max-lines" => o.max_lines = n,
                            "--head" => o.head = n,
                            _ => o.tail = n,
                        }
                        o.limited = true;
                    }
                }
                i += 1;
            }
            "--cwd" | "--shell" | "-c" | "--command" => {
                i += 1;
                let v = match flag_value(a, args.get(i), "a value") {
                    Ok(v) => v.clone(),
                    Err(e) => {
                        eprintln!("qx: {e}");
                        return 2;
                    }
                };
                match a {
                    "--cwd" => o.cwd = Some(std::path::absolute(&v).unwrap_or_else(|_| PathBuf::from(&v))),
                    "--shell" => o.shell = v,
                    // Flags may follow the command line (`qx -c "..." --cwd D`); they still apply.
                    _ => shell_cmd = Some(v),
                }
                i += 1;
            }
            "-h" | "--help" => {
                print_help();
                return 0;
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                eprintln!("qx: unknown flag {a} (put `--` before a program that starts with -)");
                return 2;
            }
            _ => break,
        }
    }

    if let Some(d) = deadline {
        let left = Duration::from_secs(secs_until(d));
        o.timeout = Some(o.timeout.map_or(left, |t| t.min(left)));
    }
    o.stream = streams(tty, explicit_stream, std::env::var("QX_REDACT").ok().as_deref());
    if shell_cmd.is_some() && i < args.len() {
        eprintln!("qx: unexpected arguments after -c: {} (put them inside the quoted command)", args[i..].join(" "));
        return 2;
    }

    // A bad cwd must fail loudly: built-ins would otherwise run against the wrong place.
    if let Some(d) = o.cwd.as_ref().filter(|d| !d.is_dir()) {
        eprintln!("qx: --cwd is not a directory: {}", d.display());
        return 2;
    }

    // Safety gate: qx is auto-approved in Claude Code, so this is the boundary.
    // It runs before built-ins too, because rm/cp/mv are built-ins.
    let guard_command = match &shell_cmd {
        Some(sh) => sh.clone(),
        None => args.get(i..).unwrap_or(&[]).join(" "),
    };
    let decision = cli_decision(shell_cmd.as_deref(), &o.shell, args.get(i..).unwrap_or(&[]), o.cwd.as_deref());
    if !decision.allowed() {
        eprintln!("[qx guard] BLOCKED: {}", decision.summary());
        guard::record("cli", &guard_command, &decision);
        return 126;
    }
    if decision.level == guard::Level::Warn {
        eprintln!("[qx guard] warning: {}", decision.summary());
    }
    guard::record("cli", &guard_command, &decision);

    // A repeat of a passing test/lint run in an unchanged git tree is answered from memory (QX_FRESH=1 runs
    // it for real). Only captured, uncut output is remembered: a terminal run, --raw, --head or --tail would
    // store text that another call would not get.
    if !o.stream && o.compact && !o.limited {
        if let Some(dir) = o.cwd.clone().or_else(|| std::env::current_dir().ok()) {
            let fresh = std::env::var("QX_FRESH").ok().as_deref() == Some("1");
            let fp = match history::before(&dir, &guard_command, fresh) {
                history::Before::Replay(code, text) => {
                    write_out(&text, "");
                    if !text.ends_with('\n') {
                        write_out("\n", "");
                    }
                    stats::record_now(stats::Entry {
                        tool: "cli",
                        key: stats::first_word(&guard_command),
                        ms: 0,
                        code,
                        raw: text.len(),
                        reply: text.len(),
                        flags: "replay",
                    });
                    return code;
                }
                history::Before::Run(fp) => fp,
            };
            let _ = HISTORY.set((dir, guard_command.clone(), fp));
        }
    }

    let (mut cmd, label) = if let Some(sh) = shell_cmd {
        // `CI=1 npm test`: the prefix goes to the child only, never into qx's own environment
        // (that would also reach qx's switches such as QX_REDACT).
        let (mut envs, run) = exec::peel_env(&sh);
        if !o.compact {
            // --raw promises the untouched text: built-ins must not sample their own output either.
            envs.push(("QX_LS_FULL".into(), "1".into()));
        }
        let run = run.to_string();
        // A quoted command with no shell syntax does not need a shell at all.
        if let Some((prog, sargs)) = exec::split_simple(&run) {
            if std::env::var_os("QX_TRACE").is_some() {
                eprintln!("[trace] split: {prog:?} {sargs:?}");
            }
            if let Some(out) = run_builtin(&prog, &sargs, &envs, &o) {
                return emit(out, &o, &sh);
            }
            if let Some(code) = direct_exec(&prog, &sargs, &envs, &o, &sh) {
                return code;
            }
            if let Ok(mut c) = exec::build_command_env(&prog, &sargs, o.cwd.as_deref(), &envs) {
                exec::apply_envs(&mut c, &envs);
                exec::apply_cwd(&mut c, &o.cwd);
                return execute(vec![c], &o, &sh);
            }
        }
        match exec::build_shell_in(&run, &o.shell, o.cwd.as_deref()) {
            Ok(mut c) => {
                exec::apply_envs(&mut c, &envs);
                (c, sh)
            }
            Err(e) => {
                eprintln!("qx: {e}");
                return 2;
            }
        }
    } else {
        let Some(program) = args.get(i) else {
            eprintln!("qx: no command given (try `qx --help`)");
            return 2;
        };
        let rest = &args[i + 1..];
        // The same label the MCP server builds: every flag counts (`-- --nocapture` keeps test output).
        let label = mcp::run_label(Some(program), rest, None);
        if let Some(code) = direct_exec(program, rest, &[], &o, &label) {
            return code;
        }
        let full_env: Vec<(String, String)> = if o.compact { Vec::new() } else { vec![("QX_LS_FULL".into(), "1".into())] };
        if let Some(out) = run_builtin(program, rest, &full_env, &o) {
            return emit(out, &o, &label);
        }
        match exec::build_command_at(program, rest, o.cwd.as_deref()) {
            Ok(c) => (c, label),
            Err(e) => {
                eprintln!("qx: {e}");
                return 127;
            }
        }
    };

    exec::apply_cwd(&mut cmd, &o.cwd);
    execute(vec![cmd], &o, &label)
}

/// A built-in runs in this process, so `--timeout` is its deadline too (a child is killed by it).
fn run_builtin(program: &str, args: &[String], envs: &[(String, String)], o: &RunOpts) -> Option<exec::Outcome> {
    exec::set_deadline(o.timeout.map(|t| Instant::now() + t));
    let b = builtin::try_exec(program, args, o.cwd.as_deref(), envs);
    let stopped = exec::should_stop();
    exec::set_deadline(None);
    let mut out: exec::Outcome = b?.into();
    // A built-in that finished its work right at the deadline did the work: it is reported done.
    if stopped && out.code != 0 {
        out.timed_out = true;
        out.code = 124;
    }
    Some(out)
}

/// `npm run/test/start` and local-bin `npx` without npm's ~100 ms CLI startup.
/// Strictly falls back (None) to the real tool.
fn direct_exec(program: &str, args: &[String], envs: &[(String, String)], o: &RunOpts, label: &str) -> Option<i32> {
    if exec::needs_real_npm(envs) {
        return None;
    }
    let mut cmds = npm::direct(program, args, o.cwd.as_deref())?;
    for c in &mut cmds {
        exec::apply_envs(c, envs);
    }
    Some(execute(cmds, o, label))
}

/// Run commands in order, stopping at the first failure (npm pre/main/post).
fn execute(cmds: Vec<Command>, o: &RunOpts, label: &str) -> i32 {
    if o.stream {
        let start = Instant::now();
        let mut code = 0;
        for mut cmd in cmds {
            code = match exec::run_stream(&mut cmd, o.timeout) {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("qx: {e}");
                    return 127;
                }
            };
            if code != 0 {
                break;
            }
        }
        if let (124, Some(t)) = (code, o.timeout) {
            eprintln!("[qx] timed out after {}s", t.as_secs());
        }
        if std::env::var("QX_TIME").ok().as_deref() == Some("1") {
            eprintln!("[qx] {} ms, exit {}", start.elapsed().as_millis(), code);
        }
        return code;
    }

    match exec::run_chain(cmds, o.timeout) {
        Ok(out) => emit(out, o, label),
        Err(e) => {
            eprintln!("qx: {e}");
            127
        }
    }
}

/// `head` closing the pipe must not panic qx (`print!` does): the write error is the reader's choice.
fn write_out(so: &str, se: &str) {
    if !so.is_empty() {
        let mut out = std::io::stdout();
        let _ = out.write_all(so.as_bytes()).and_then(|()| out.flush());
    }
    if !se.is_empty() {
        let mut err = std::io::stderr();
        let _ = err.write_all(se.as_bytes()).and_then(|()| err.flush());
    }
}

/// Redact on an ANSI-free copy: a colour code between a key and its `=` would hide the secret.
/// With no secret found the original bytes (colour included) are kept.
fn redact_text(s: String) -> (String, usize) {
    if !s.contains('\x1b') {
        return redact::redact(&s);
    }
    let (r, n) = redact::redact(&compact::strip_ansi(&s));
    if n > 0 { (r, n) } else { (s, 0) }
}

/// Print a captured result through the compaction pipeline.
/// Built-ins also land here, with their measured elapsed time.
fn emit(out: exec::Outcome, o: &RunOpts, label: &str) -> i32 {
    let bytes_in = out.stdout.len() + out.stderr.len();
    let mut so = out.stdout;
    let mut se = out.stderr;

    // Secrets never reach the model in captured output. A human at a TTY sees
    // raw output unless QX_REDACT=1; QX_REDACT=off disables it entirely.
    let setting = std::env::var("QX_REDACT").ok();
    let setting = setting.as_deref();
    let do_redact = setting != Some("off") && (matches!(setting, Some("1" | "on")) || !o.stream);
    let mut redactions = 0usize;
    if do_redact {
        let (a, n) = redact_text(so);
        so = a;
        redactions += n;
        let (b, n) = redact_text(se);
        se = b;
        redactions += n;
    }

    if o.stream {
        write_out(&so, &se);
        if redactions > 0 {
            eprintln!("[qx] redacted {redactions} secret(s)");
        }
        return out.code;
    }

    // Compaction or a digest that dropped content leaves the full text on disk, as the MCP path does,
    // so a slow or non-repeatable command never has to be re-run to see what was cut.
    let mut spool = None;
    let mut was_lossy = false;
    if o.compact {
        if so.contains('\x1b') {
            so = compact::strip_ansi(&so);
        }
        if se.contains('\x1b') {
            se = compact::strip_ansi(&se);
        }
        digest::drop_git_eol_warnings(label, &mut se);
        let (kept_so, kept_se, lossy, profile) = match digest::digest(label, &so, &se, out.code) {
            Some(d) => {
                let lossy = d.lossy();
                (d.stdout, d.stderr, lossy, d.profile)
            }
            // Claude Code shows this much of a Bash result itself: cutting below it only hides text,
            // unless the caller asked for a cut with --max-lines, --head or --tail.
            None if !o.limited && claude_shows_whole(so.len() + se.len()) => (std::mem::take(&mut so), std::mem::take(&mut se), false, ""),
            None => {
                let (max, head, tail) = if o.limited { (o.max_lines, o.head, o.tail) } else { digest::plain_budget(label, (o.max_lines, o.head, o.tail)) };
                let (a, cut) = compact::compact(&so, max, head, tail);
                let (b, cut_err) = compact::compact(&se, o.max_lines.min(120), o.head.min(50), o.tail.min(40));
                (a, b, cut | cut_err, "")
            }
        };
        if lossy {
            was_lossy = true;
            spool = compact::spool(&so, &se);
        }
        so = kept_so;
        se = kept_se;
        digest::shorten_paths(profile, label, &mut so, &mut se, o.cwd.as_deref());
    }

    let bytes_out = so.len() + se.len();
    write_out(&so, &se);
    if let Some(p) = &spool {
        eprintln!("[qx] full output: {}", p.display());
    } else if was_lossy {
        eprintln!("[qx] output was cut and could not be saved; re-run with --raw for all of it");
    }
    if out.timed_out {
        eprintln!(
            "[qx] timed out after {}s",
            o.timeout.unwrap_or_default().as_secs()
        );
    }
    if redactions > 0 {
        eprintln!("[qx] redacted {redactions} secret(s)");
    }

    record_stat(label, out.elapsed.as_millis() as u64, out.code, bytes_in, bytes_out);

    if let Some((dir, cmd, fp)) = HISTORY.get().filter(|_| !out.timed_out) {
        let reply = format!("{so}{se}");
        history::record_output(dir, cmd, out.code, out.elapsed.as_millis() as u64, &so, &reply, fp.clone());
    }

    if std::env::var("QX_TIME").ok().as_deref() == Some("1") {
        eprintln!("[qx] {} ms, exit {}", out.elapsed.as_millis(), out.code);
    }
    out.code
}

/// Inside Claude Code's shell (`CLAUDECODE` set), whether `bytes` of output fit the Bash tool's
/// own limit (`BASH_MAX_OUTPUT_LENGTH` characters, 30000 by default). Bytes never undercount.
fn claude_shows_whole(bytes: usize) -> bool {
    std::env::var_os("CLAUDECODE").is_some()
        && bytes <= std::env::var("BASH_MAX_OUTPUT_LENGTH").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000)
}

/// One CLI run into the ledger. Only the command's first word is kept, never its arguments.
fn record_stat(label: &str, ms: u64, code: i32, bytes_in: usize, bytes_out: usize) {
    stats::record_now(stats::Entry {
        tool: "cli",
        key: stats::first_word(label),
        ms,
        code,
        raw: bytes_in,
        reply: bytes_out,
        flags: "",
    });
}

/// `qx gain [--since 7d] [--line|--json]`: what the ledger holds, per tool and command; `--line` is the
/// one-line summary for agent-CLI widgets, `--json` the same figures as an object.
fn gain(rest: &[String]) -> i32 {
    let (mut since, mut fmt, mut bad) = (None, stats::Format::Text, false);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--line" => fmt = stats::Format::Line,
            "--json" => fmt = stats::Format::Json,
            "--since" => match it.next().and_then(|s| stats::parse_since(s)) {
                Some(s) => since = Some(s),
                None => bad = true,
            },
            _ => bad = true,
        }
    }
    if bad {
        eprintln!("usage: qx gain [--since 7d|12h|30m] [--line|--json]");
        return 2;
    }
    stats::report(since.unwrap_or(0), fmt)
}

/// `qx history [-n 20] [--grep TEXT] [--searches] [--show KEY] [--brief]`: what ran in this repo and what
/// came of it, from the per-repo history that answers repeats (see `history`).
fn history_cmd(rest: &[String]) -> i32 {
    let (mut n, mut grep, mut show, mut searches, mut brief, mut bad) = (20usize, None, None, false, false, false);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-n" => match it.next().and_then(|v| v.parse::<usize>().ok()) {
                Some(v) => n = v,
                None => bad = true,
            },
            "--grep" => match it.next() {
                Some(v) => grep = Some(v.as_str()),
                None => bad = true,
            },
            "--show" => match it.next() {
                Some(v) => show = Some(v.as_str()),
                None => bad = true,
            },
            "--searches" => searches = true,
            "--brief" => brief = true,
            _ => bad = true,
        }
    }
    let Some(cwd) = std::env::current_dir().ok().filter(|_| !bad) else {
        eprintln!("usage: qx history [-n 20] [--grep TEXT] [--searches] [--show KEY] [--brief]");
        return 2;
    };
    if let Some(key) = show {
        return match history::show(&cwd, key) {
            Some(text) => {
                write_out(&text, "");
                if !text.ends_with('\n') {
                    write_out("\n", "");
                }
                0
            }
            None => {
                eprintln!("qx: no history entry {key}");
                1
            }
        };
    }
    let text = history::list(&cwd, n, grep, searches, brief);
    write_out(&text, "");
    if !text.ends_with('\n') {
        write_out("\n", "");
    }
    0
}

fn check_cmd(rest: &[String]) -> i32 {
    let json_out = rest.iter().any(|a| a == "--json");
    let rest: Vec<String> = rest
        .iter()
        .filter(|a| a.as_str() != "--json")
        .cloned()
        .collect();
    if rest.is_empty() {
        eprintln!("usage: qx check [--json] <program> [args...]");
        eprintln!("       qx check [--json] \"<full command line>\"");
        return 2;
    }
    let cwd = std::env::current_dir().ok();
    // A one-string line is the same shape as `qx -c`, so `NAME=value` prefixes are judged too.
    let mut decision = if rest.len() == 1 {
        guard::check_shell(&rest[0], "auto", cwd.as_deref())
    } else {
        guard::check(&rest[0], &rest[1..], cwd.as_deref())
    };
    if rest.len() == 1 {
        guard::merge(&mut decision, guard::check_env(&exec::peel_env(&rest[0]).0));
    }
    let label = match decision.level {
        guard::Level::Allow => "ALLOW",
        guard::Level::Warn => "WARN",
        guard::Level::Deny => "DENY",
    };
    if json_out {
        let verdict = label.to_ascii_lowercase();
        let value = serde_json::json!({
            "verdict": verdict,
            "reasons": decision.reasons,
            "mode": match guard::mode() {
                guard::Mode::Safe => "safe",
                guard::Mode::Strict => "strict",
                guard::Mode::Off => "off",
            }
        });
        println!("{value}");
    } else if decision.reasons.is_empty() {
        println!("{label}: ok");
    } else {
        println!("{label}: {}", decision.summary());
    }
    match decision.level {
        guard::Level::Allow => 0,
        guard::Level::Warn => 1,
        guard::Level::Deny => 2,
    }
}

fn audit_cmd(rest: &[String]) -> i32 {
    let n = rest
        .first()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20)
        .max(1);
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return 0;
    };
    let path = PathBuf::from(base).join("qx").join("audit.jsonl");
    let Ok(data) = std::fs::read_to_string(path) else {
        println!("no audit log yet (qx writes one for every warning or block)");
        return 0;
    };
    let lines: Vec<&str> = data.lines().collect();
    for line in lines.iter().rev().take(n).collect::<Vec<_>>().into_iter().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let ts = v.get("ts").and_then(|x| x.as_u64()).unwrap_or(0);
        let verdict = v.get("verdict").and_then(|x| x.as_str()).unwrap_or("?");
        let cmd = v.get("cmd").and_then(|x| x.as_str()).unwrap_or("");
        let reasons = v
            .get("reasons")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        let suffix = if reasons.is_empty() {
            String::new()
        } else {
            format!("  [{reasons}]")
        };
        println!("{ts} {verdict:<5} {cmd}{suffix}");
    }
    0
}

fn which(names: &[String]) -> i32 {
    if names.is_empty() {
        eprintln!("usage: qx which <command>...");
        return 2;
    }
    for name in names {
        if builtin::is_builtin(name) {
            println!("{name} -> qx builtin (in-process, no spawn)");
            continue;
        }
        match resolve::resolve(name, None) {
            resolve::Target::Direct { exe, prefix } => {
                let venv = python::venv_redirect(&exe)
                    .map(|v| format!(" [venv → {}]", v.base.display()))
                    .unwrap_or_default();
                if prefix.is_empty() {
                    println!("{name} -> {}{venv}", exe.display());
                } else {
                    println!("{name} -> {} {}{venv}", exe.display(), prefix.join(" "));
                }
            }
            resolve::Target::Shim(p) => {
                println!("{name} -> {} [shim: needs cmd.exe]", p.display());
            }
            resolve::Target::Ps1(p) => {
                println!("{name} -> {} [PowerShell script]", p.display());
            }
            resolve::Target::Missing => println!("{name} -> not found"),
        }
    }
    0
}

/// `qx squeeze --label L [--code N] [--cwd DIR] [--max-ratio PCT]`: stdin is the output of command line `L`
/// (an agent's native grep, glob or test run that exited `N`, default 0); the digest of it goes to stdout, with
/// a line naming the file that holds the full text. Input the digest does not shrink is printed as it is, with
/// secrets redacted and colour stripped, and so is a digest that cut lines when no full copy can be saved; one
/// that only regrouped is printed without the route then. Every call is counted in `qx gain`, shrunk or not.
/// With `--cwd DIR` the command also goes into DIR's repo history (`qx history`, never replayed), so commands the
/// agent ran itself are listed with those qx ran.
fn squeeze_cmd(rest: &[String]) -> i32 {
    let (mut label, mut ratio, mut code, mut cwd) = (None, 100u64, 0i32, None);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "--label" => flag_value(a, it.next(), "a command line").map(|v| label = Some(v.clone())),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(v.clone())),
            "--code" => flag_num(a, it.next(), false).map(|n| code = n as u32 as i32),
            "--max-ratio" => flag_num(a, it.next(), false).map(|n| ratio = n.clamp(1, 100)),
            _ => Err(format!("unknown argument {a}")),
        };
        if let Err(e) = bad {
            eprintln!("qx squeeze: {e}");
            return 2;
        }
    }
    let Some(label) = label else {
        eprintln!("qx squeeze: needs --label \"<command line>\"");
        return 2;
    };
    let mut raw = Vec::new();
    if let Err(e) = std::io::stdin().lock().read_to_end(&mut raw) {
        eprintln!("qx squeeze: cannot read stdin: {e}");
        return 1;
    }
    let started = Instant::now();
    let text = clean_text(String::from_utf8_lossy(&raw).into_owned());
    let digest = squeeze(&label, &text, ratio, code);
    let printed = digest.as_deref().unwrap_or(&text);
    write_out(printed, "");
    record_stat(&label, started.elapsed().as_millis() as u64, code, raw.len(), printed.len());
    if let Some(dir) = cwd {
        history::record_output(Path::new(&dir), &label, code, 0, &text, printed, None);
    }
    0
}

/// `qx outline <path>... [--filter TEXT] [--limit N] [--json] [--cwd DIR]`: emit structural
/// symbols with line spans (`start-end: signature`) so agents navigate code without reading full files.
fn outline_cmd(rest: &[String]) -> i32 {
    let mut paths: Vec<String> = Vec::new();
    let mut filter: Option<String> = None;
    let mut limit: usize = 200;
    let mut cwd: Option<PathBuf> = None;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx outline <path>... [--filter TEXT] [--limit N] [--json] [--cwd DIR]");
                return 0;
            }
            "--filter" | "-f" => flag_value(a, it.next(), "a filter string").map(|v| filter = Some(v.clone())),
            "--limit" | "-n" => flag_num(a, it.next(), false).map(|n| limit = n as usize),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ => {
                paths.push(a.clone());
                Ok(())
            }
        };
        if let Err(e) = bad {
            eprintln!("qx outline: {e}");
            return 2;
        }
    }
    let started = Instant::now();
    match fsops::outline_cli(&paths, cwd.as_deref(), filter.as_deref(), limit, as_json) {
        Ok((out, raw_bytes, _)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("outline", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx outline: {e}");
            1
        }
    }
}

/// `qx slice <file> <symbol> [--context N] [--limit N] [--json] [--cwd DIR]` (or `<file>:<symbol>`):
/// slice only the exact line span of the named symbol so agents skip full-file reads.
fn slice_cmd(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut context: usize = 0;
    let mut limit: usize = 500;
    let mut cwd: Option<PathBuf> = None;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx slice <file> <symbol> [--context N] [--limit N] [--json] [--cwd DIR]");
                return 0;
            }
            "--context" | "-C" => flag_num(a, it.next(), false).map(|n| context = n as usize),
            "--limit" | "-n" => flag_num(a, it.next(), false).map(|n| limit = n as usize),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ => {
                positional.push(a.clone());
                Ok(())
            }
        };
        if let Err(e) = bad {
            eprintln!("qx slice: {e}");
            return 2;
        }
    }
    let (file, symbol) = match positional.as_slice() {
        [single] => match single.rsplit_once(':').filter(|(p, s)| p.len() > 1 && !s.is_empty()) {
            Some((p, s)) => (p.to_string(), s.to_string()),
            None => {
                eprintln!("qx slice: needs <file> <symbol> (or <file>:<symbol>)");
                return 2;
            }
        },
        [file, sym] => (file.clone(), sym.clone()),
        _ => {
            eprintln!("qx slice: needs <file> <symbol> (or <file>:<symbol>)");
            return 2;
        }
    };
    let started = Instant::now();
    match fsops::slice_cli(&file, &symbol, cwd.as_deref(), context, limit, as_json) {
        Ok((out, raw_bytes, _)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("slice", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx slice: {e}");
            1
        }
    }
}

/// `qx orient [dir] [--json] [--cwd DIR] [--all]`: one-shot in-process repository orientation
/// (stack, git branch/SHA, build/test commands, languages, directory clusters, entries, hotspots).
fn orient_cmd(rest: &[String]) -> i32 {
    let mut dir: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut all = false;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx orient [dir] [--json] [--cwd DIR] [--all]");
                return 0;
            }
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--json" => {
                as_json = true;
                Ok(())
            }
            "--all" => {
                all = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ if dir.is_none() => {
                dir = Some(a.clone());
                Ok(())
            }
            _ => Err(format!("unexpected extra argument {a}")),
        };
        if let Err(e) = bad {
            eprintln!("qx orient: {e}");
            return 2;
        }
    }
    let started = Instant::now();
    match fsops::orient_cli(dir.as_deref(), cwd.as_deref(), all, as_json) {
        Ok((out, raw_bytes)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("orient", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx orient: {e}");
            1
        }
    }
}

/// `qx symbols [query] [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR] [--all]`:
/// workspace-wide parallel symbol definition search (ranks exact definitions first, skips callsites).
fn symbols_cmd(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut include: Option<String> = None;
    let mut limit: usize = 50;
    let mut cwd: Option<PathBuf> = None;
    let mut all = false;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx symbols [query] [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR] [--all]");
                return 0;
            }
            "--include" | "-i" => flag_value(a, it.next(), "a glob pattern").map(|v| include = Some(v.clone())),
            "--limit" | "-n" => flag_num(a, it.next(), false).map(|n| limit = n as usize),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--all" => {
                all = true;
                Ok(())
            }
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ => {
                positional.push(a.clone());
                Ok(())
            }
        };
        if let Err(e) = bad {
            eprintln!("qx symbols: {e}");
            return 2;
        }
    }
    let (query, dir) = match positional.as_slice() {
        [] => (None, None),
        [q] => (Some(q.as_str()), None),
        [q, d] => (Some(q.as_str()), Some(d.as_str())),
        _ => {
            eprintln!("qx symbols: expected at most [query] [dir]");
            return 2;
        }
    };
    let started = Instant::now();
    match fsops::symbols_cli(query, dir, include.as_deref(), cwd.as_deref(), limit, all, as_json) {
        Ok((out, raw_bytes, _)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("symbols", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx symbols: {e}");
            1
        }
    }
}

/// `qx refs <symbol> [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR] [--all]`:
/// workspace-wide whole-word reference/caller finder with enclosing symbol attribution.
fn refs_cmd(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut include: Option<String> = None;
    let mut limit: usize = 100;
    let mut cwd: Option<PathBuf> = None;
    let mut all = false;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx refs <symbol> [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR] [--all]");
                return 0;
            }
            "--include" | "-i" => flag_value(a, it.next(), "a glob pattern").map(|v| include = Some(v.clone())),
            "--limit" | "-n" => flag_num(a, it.next(), false).map(|n| limit = n as usize),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--all" => {
                all = true;
                Ok(())
            }
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ => {
                positional.push(a.clone());
                Ok(())
            }
        };
        if let Err(e) = bad {
            eprintln!("qx refs: {e}");
            return 2;
        }
    }
    let (query, dir) = match positional.as_slice() {
        [q] => (q.as_str(), None),
        [q, d] => (q.as_str(), Some(d.as_str())),
        _ => {
            eprintln!("qx refs: needs <symbol> [dir]");
            return 2;
        }
    };
    let started = Instant::now();
    match fsops::refs_cli(query, dir, include.as_deref(), cwd.as_deref(), limit, all, as_json) {
        Ok((out, raw_bytes, _)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("refs", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx refs: {e}");
            1
        }
    }
}

/// `qx patch <file> <symbol> [--text STR | --file PATH | --stdin] [--dry-run] [--cwd DIR]`:
/// atomically replace one uniquely matched symbol definition without passing `old_string`.
fn patch_cmd(rest: &[String]) -> i32 {
    let mut positional: Vec<String> = Vec::new();
    let mut text: Option<String> = None;
    let mut from_file: Option<PathBuf> = None;
    let mut from_stdin = false;
    let mut dry_run = false;
    let mut cwd: Option<PathBuf> = None;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx patch <file> <symbol> (--text STR | --file PATH | --stdin) [--dry-run] [--cwd DIR]");
                return 0;
            }
            "--text" | "-t" => flag_value(a, it.next(), "replacement text").map(|v| text = Some(v.clone())),
            "--file" | "-f" => flag_value(a, it.next(), "a file path").map(|v| from_file = Some(PathBuf::from(v))),
            "--stdin" => {
                from_stdin = true;
                Ok(())
            }
            "--dry-run" => {
                dry_run = true;
                Ok(())
            }
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ => {
                positional.push(a.clone());
                Ok(())
            }
        };
        if let Err(e) = bad {
            eprintln!("qx patch: {e}");
            return 2;
        }
    }
    let (file, symbol) = match positional.as_slice() {
        [single] => match single.rsplit_once(':').filter(|(p, s)| p.len() > 1 && !s.is_empty()) {
            Some((p, s)) => (p.to_string(), s.to_string()),
            None => {
                eprintln!("qx patch: needs <file> <symbol> (or <file>:<symbol>)");
                return 2;
            }
        },
        [file, sym] => (file.clone(), sym.clone()),
        _ => {
            eprintln!("qx patch: needs <file> <symbol> (or <file>:<symbol>)");
            return 2;
        }
    };
    let replacement = if let Some(t) = text {
        t
    } else if let Some(p) = from_file {
        match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("qx patch: cannot read {}: {e}", p.display());
                return 1;
            }
        }
    } else if from_stdin || !std::io::stdin().is_terminal() {
        let mut buf = String::new();
        if let Err(e) = std::io::stdin().lock().read_to_string(&mut buf) {
            eprintln!("qx patch: cannot read stdin: {e}");
            return 1;
        }
        buf
    } else {
        eprintln!("qx patch: needs --text STR, --file PATH, or --stdin");
        return 2;
    };
    let started = Instant::now();
    match fsops::patch_cli(&file, &symbol, &replacement, cwd.as_deref(), dry_run) {
        Ok((out, before_bytes, _)) => {
            println!("{out}");
            record_stat("patch", started.elapsed().as_millis() as u64, 0, before_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx patch: {e}");
            1
        }
    }
}

/// `qx verify [dir] [--fast] [--dry-run] [--keep-going] [--fresh] [--json] [--cwd DIR] [--timeout SECS]`:
/// auto-detect project verification commands, guard + run them through qx's digest/redaction/replay pipeline,
/// and return one structured pass/fail report with `file:line` diagnostics on failure.
fn verify_cmd(rest: &[String]) -> i32 {
    let mut dir_arg: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut fast = false;
    let mut dry_run = false;
    let mut keep_going = false;
    let mut fresh = std::env::var("QX_FRESH").ok().as_deref() == Some("1");
    let mut as_json = false;
    let mut timeout = Duration::from_secs(300);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx verify [dir] [--fast] [--dry-run] [--keep-going] [--fresh] [--json] [--cwd DIR] [--timeout SECS]");
                return 0;
            }
            "--fast" => {
                fast = true;
                Ok(())
            }
            "--dry-run" => {
                dry_run = true;
                Ok(())
            }
            "--keep-going" => {
                keep_going = true;
                Ok(())
            }
            "--fresh" => {
                fresh = true;
                Ok(())
            }
            "--json" => {
                as_json = true;
                Ok(())
            }
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--timeout" => flag_num(a, it.next(), true).map(|s| timeout = Duration::from_secs(s.max(1))),
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ if dir_arg.is_none() => {
                dir_arg = Some(a.clone());
                Ok(())
            }
            _ => Err(format!("unexpected extra argument {a}")),
        };
        if let Err(e) = bad {
            eprintln!("qx verify: {e}");
            return 2;
        }
    }
    let base = match cwd {
        Some(c) => c,
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("qx verify: cannot resolve cwd: {e}");
                return 1;
            }
        },
    };
    let target = match dir_arg.as_deref() {
        Some(p) if Path::new(p).is_absolute() => PathBuf::from(p),
        Some(p) => base.join(p),
        None => base,
    };
    if !target.is_dir() {
        eprintln!("qx verify: not a directory: {}", target.display());
        return 2;
    }
    let plan = fsops::detect_verify_plan(&target, fast);
    if plan.steps.is_empty() {
        eprintln!("qx verify: no supported project manifests found in {}", target.display());
        return 2;
    }
    if dry_run {
        if as_json {
            let steps_j: Vec<serde_json::Value> = plan
                .steps
                .iter()
                .map(|s| serde_json::json!({ "label": s.label, "program": s.program, "args": s.args }))
                .collect();
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "dry_run": true,
                    "path": target.display().to_string(),
                    "ecosystems": plan.ecosystems,
                    "steps": steps_j,
                })
            );
        } else {
            println!("[dry-run] verify plan ({}):", plan.ecosystems.join(", "));
            for s in &plan.steps {
                println!("  {}", s.label);
            }
        }
        return 0;
    }

    let started = Instant::now();
    let mut step_results: Vec<serde_json::Value> = Vec::new();
    let mut text_lines: Vec<String> = Vec::new();
    let mut passed_n = 0usize;
    let mut failed_n = 0usize;
    let mut first_fail_code = 0i32;
    let mut first_fail_label = String::new();
    let mut total_raw = 0usize;

    for step in &plan.steps {
        let mut full_argv = Vec::with_capacity(step.args.len() + 1);
        full_argv.push(step.program.clone());
        full_argv.extend(step.args.iter().cloned());
        let decision = cli_decision(None, "auto", &full_argv, Some(&target));
        guard::record("verify", &step.label, &decision);
        if !decision.allowed() {
            failed_n += 1;
            if first_fail_code == 0 {
                first_fail_code = 126;
                first_fail_label = step.label.clone();
            }
            let msg = format!("[qx guard] BLOCKED: {}", decision.summary());
            text_lines.push(format!("  FAIL  {} (blocked, exit 126)\n    {msg}", step.label));
            step_results.push(serde_json::json!({
                "label": step.label,
                "ok": false,
                "exit_code": 126,
                "duration_ms": 0,
                "cached": false,
                "output": msg,
            }));
            if !keep_going {
                break;
            }
            continue;
        }

        let step_start = Instant::now();
        let (code, output, cached, raw_len) = match history::before(&target, &step.label, fresh) {
            history::Before::Replay(c, txt) => (c, txt, true, 0usize),
            history::Before::Run(fp) => {
                let cmds_res = if let Some(direct) = npm::direct(&step.program, &step.args, Some(&target)) {
                    Ok(direct)
                } else {
                    exec::build_command_env(&step.program, &step.args, Some(&target), &[]).map(|mut c| {
                        exec::apply_cwd(&mut c, &Some(target.clone()));
                        vec![c]
                    })
                };
                match cmds_res.and_then(|cmds| exec::run_chain(cmds, Some(timeout)).map_err(|e| e.to_string())) {
                    Ok(out) => {
                        let raw = out.stdout.len() + out.stderr.len();
                        let so = clean_text(out.stdout);
                        let se = clean_text(out.stderr);
                        let body = if let Some(d) = digest::digest(&step.label, &so, &se, out.code) {
                            format!("{}{}", d.stdout, d.stderr)
                        } else {
                            let combined = if se.is_empty() {
                                so.clone()
                            } else if so.is_empty() {
                                se.clone()
                            } else {
                                format!("{so}\n{se}")
                            };
                            compact::compact(&combined, 80, 30, 40).0
                        };
                        let raw_combined = if se.is_empty() { so } else if so.is_empty() { se } else { format!("{so}\n{se}") };
                        let elapsed = step_start.elapsed().as_millis() as u64;
                        let stored = if out.code == 0 && body.len() > 1800 {
                            format!("PASS {}", step.label)
                        } else {
                            body.clone()
                        };
                        history::record_output(&target, &step.label, out.code, elapsed, &raw_combined, &stored, fp);
                        (out.code, body.trim().to_string(), false, raw)
                    }
                    Err(e) => (127, format!("qx verify: {e}"), false, 0),
                }
            }
        };
        let elapsed_ms = step_start.elapsed().as_millis() as u64;
        total_raw = total_raw.saturating_add(raw_len);
        let ok = code == 0;
        if ok {
            passed_n += 1;
            let tag = if cached { " [cached]" } else { "" };
            text_lines.push(format!("  PASS  {} ({:.2}s){tag}", step.label, elapsed_ms as f64 / 1000.0));
        } else {
            failed_n += 1;
            if first_fail_code == 0 {
                first_fail_code = code;
                first_fail_label = step.label.clone();
            }
            let mut block = format!(
                "  FAIL  {} ({:.2}s, exit {code})",
                step.label,
                elapsed_ms as f64 / 1000.0
            );
            if !output.is_empty() {
                for line in output.lines().take(60) {
                    block.push_str("\n    ");
                    block.push_str(line);
                }
            }
            text_lines.push(block);
        }
        step_results.push(serde_json::json!({
            "label": step.label,
            "ok": ok,
            "exit_code": code,
            "duration_ms": elapsed_ms,
            "cached": cached,
            "output": if ok { "" } else { output.as_str() },
        }));
        if !ok && !keep_going {
            break;
        }
    }

    let total_ms = started.elapsed().as_millis() as u64;
    let all_ok = failed_n == 0;
    let rendered = if as_json {
        serde_json::json!({
            "ok": all_ok,
            "dry_run": false,
            "path": target.display().to_string(),
            "ecosystems": plan.ecosystems,
            "passed": passed_n,
            "failed": failed_n,
            "total": plan.steps.len(),
            "duration_ms": total_ms,
            "steps": step_results,
        })
        .to_string()
    } else {
        let header = if all_ok {
            format!("VERIFY PASS ({passed_n}/{} steps, {:.2}s)", plan.steps.len(), total_ms as f64 / 1000.0)
        } else {
            format!(
                "VERIFY FAIL ({passed_n}/{} passed, failed: {first_fail_label}, exit {first_fail_code}, {:.2}s)",
                plan.steps.len(),
                total_ms as f64 / 1000.0
            )
        };
        format!("{header}\n{}", text_lines.join("\n"))
    };
    println!("{rendered}");
    record_stat("verify", total_ms, first_fail_code, total_raw, rendered.len());
    if all_ok { 0 } else { first_fail_code }
}

/// `qx diff-symbols [rev] [--staged] [--json] [--cwd DIR]`: semantic git diff mapping changed hunks
/// to exact touched symbols and line deltas so agents review diffs at symbol granularity.
fn diff_symbols_cmd(rest: &[String]) -> i32 {
    let mut rev: Option<String> = None;
    let mut staged = false;
    let mut cwd: Option<PathBuf> = None;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx diff-symbols [rev] [--staged] [--json] [--cwd DIR]");
                return 0;
            }
            "--staged" | "--cached" => {
                staged = true;
                Ok(())
            }
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ if rev.is_none() => {
                rev = Some(a.clone());
                Ok(())
            }
            _ => Err(format!("unexpected extra argument {a}")),
        };
        if let Err(e) = bad {
            eprintln!("qx diff-symbols: {e}");
            return 2;
        }
    }
    let started = Instant::now();
    match fsops::diff_symbols_cli(rev.as_deref(), staged, cwd.as_deref(), as_json) {
        Ok((out, raw_bytes)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("diff-symbols", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx diff-symbols: {e}");
            1
        }
    }
}

/// `qx context [query|file|file:symbol] [--budget N] [--include GLOB] [--all] [--json] [--cwd DIR]`:
/// one-shot token-budgeted AI context packer combining definitions, slices, callers, and outline/orient.
fn context_cmd(rest: &[String]) -> i32 {
    let mut query: Option<String> = None;
    let mut budget: usize = 4_096;
    let mut include: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut all = false;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx context [query|file|file:symbol] [--budget N] [--include GLOB] [--all] [--json] [--cwd DIR]");
                return 0;
            }
            "--budget" | "--limit" => flag_value(a, it.next(), "a byte budget (512..65536)")
                .and_then(|v| v.parse::<usize>().map_err(|_| format!("invalid {a} {v}")))
                .map(|n| budget = n),
            "--include" => flag_value(a, it.next(), "a glob").map(|v| include = Some(v.to_string())),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--all" => {
                all = true;
                Ok(())
            }
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ if query.is_none() => {
                query = Some(a.clone());
                Ok(())
            }
            _ => Err(format!("unexpected extra argument {a}")),
        };
        if let Err(e) = bad {
            eprintln!("qx context: {e}");
            return 2;
        }
    }
    let started = Instant::now();
    match fsops::context_cli(query.as_deref(), budget, include.as_deref(), cwd.as_deref(), all, as_json) {
        Ok((out, raw_bytes)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("context", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx context: {e}");
            1
        }
    }
}

/// `qx impact <symbol|file> [--depth N] [--limit N] [--include GLOB] [--all] [--json] [--cwd DIR]`:
/// transitive caller blast-radius and affected test finder across workspace hops.
fn impact_cmd(rest: &[String]) -> i32 {
    let mut target: Option<String> = None;
    let mut depth: usize = 2;
    let mut limit: usize = 60;
    let mut include: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut all = false;
    let mut as_json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let bad = match a.as_str() {
            "-h" | "--help" => {
                println!("usage: qx impact <symbol|file> [--depth N] [--limit N] [--include GLOB] [--all] [--json] [--cwd DIR]");
                return 0;
            }
            "--depth" => flag_value(a, it.next(), "a hop depth (1..5)")
                .and_then(|v| v.parse::<usize>().map_err(|_| format!("invalid --depth {v}")))
                .map(|n| depth = n),
            "--limit" => flag_value(a, it.next(), "a caller cap (1..200)")
                .and_then(|v| v.parse::<usize>().map_err(|_| format!("invalid --limit {v}")))
                .map(|n| limit = n),
            "--include" => flag_value(a, it.next(), "a glob").map(|v| include = Some(v.to_string())),
            "--cwd" => flag_value(a, it.next(), "a directory").map(|v| cwd = Some(PathBuf::from(v))),
            "--all" => {
                all = true;
                Ok(())
            }
            "--json" => {
                as_json = true;
                Ok(())
            }
            s if s.starts_with('-') => Err(format!("unknown flag {s}")),
            _ if target.is_none() => {
                target = Some(a.clone());
                Ok(())
            }
            _ => Err(format!("unexpected extra argument {a}")),
        };
        if let Err(e) = bad {
            eprintln!("qx impact: {e}");
            return 2;
        }
    }
    let Some(t) = target else {
        eprintln!("qx impact: missing <symbol|file> (try `qx impact --help`)");
        return 2;
    };
    let started = Instant::now();
    match fsops::impact_cli(&t, depth, limit, include.as_deref(), cwd.as_deref(), all, as_json) {
        Ok((out, raw_bytes)) => {
            if !out.is_empty() {
                println!("{out}");
            }
            record_stat("impact", started.elapsed().as_millis() as u64, 0, raw_bytes, out.len());
            0
        }
        Err(e) => {
            eprintln!("qx impact: {e}");
            1
        }
    }
}

/// Secrets redacted and colour stripped, as for a run.
fn clean_text(text: String) -> String {
    let (mut text, _) = if std::env::var("QX_REDACT").ok().as_deref() == Some("off") { (text, 0) } else { redact_text(text) };
    if text.contains('\x1b') {
        text = compact::strip_ansi(&text);
    }
    text
}

/// The digest of `text` (already `clean_text`) as the output of `label` that exited `code`, or `None` to
/// print `text` as it is. A digest counts only when the whole reply (route line included) is at most
/// `ratio` percent of the input.
fn squeeze(label: &str, text: &str, ratio: u64, code: i32) -> Option<String> {
    let fits = |len: usize| (len as u64).saturating_mul(100) <= (text.len() as u64).saturating_mul(ratio);
    let d = digest::digest(label, text, "", code)?;
    let body = format!("{}{}", d.stdout, d.stderr);
    if body.is_empty() || !fits(body.len()) {
        return None;
    }
    // Saved even when the digest dropped nothing (a regrouped path list): the reply names its full text.
    // A digest that lost nothing still stands when the copy cannot be written (no writable temp dir);
    // one that cut lines needs the route.
    let Some(path) = compact::spool(text, "") else { return (!d.lossy()).then_some(body) };
    let sep = if body.ends_with('\n') { "" } else { "\n" };
    let reply = format!("{body}{sep}[qx] full output: {}\n", path.display());
    fits(reply.len()).then_some(reply)
}

fn print_help() {
    println!(
        r#"qx {VERSION} — fast local command executor

USAGE
  qx [flags] <program> [args...]     direct exec, shims bypassed
  qx [flags] -c "<command line>"     shell string (auto: powershell, Git Bash, or cmd)
  qx mcp                             MCP stdio server (tools: run, fs)
  qx doctor                          diagnose why commands are slow
  qx deploy [--to PATH] [--dry-run]  install this build as the canonical qx.exe
  qx setup [all|CLIENT...] [--dry-run] [--remove]
                                     register qx in each agent CLI's config
  qx hook claude                     Claude Code PreToolUse hook (`qx setup` registers it)
  qx which <command>...              show the real binary that will run
  qx squeeze --label "<cmd line>" [--code N] [--cwd DIR] [--max-ratio PCT]
                                     digest stdin as the output of that command, which exited N (a search, path list, test or build run shrinks, cuts name the full text); else stdin with secrets redacted and colour stripped. Counted in `qx gain`; --cwd DIR also lists the command in `qx history`
  qx outline <path>... [--filter TEXT] [--limit N] [--json] [--cwd DIR]
                                     code skeleton (functions, types, methods, headings) with start-end line spans
  qx slice <file> <symbol> [--context N] [--limit N] [--json] [--cwd DIR]
                                     slice only the named symbol's exact line span (also `<file>:<symbol>`)
  qx orient [dir] [--json] [--cwd DIR] [--all]
                                     one-shot repo orientation (stack, git, commands, dirs, entries, hotspots)
  qx symbols [query] [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR]
                                     workspace-wide jump-to-definition search (ranked, skips callsites)
  qx refs <symbol> [dir] [--include GLOB] [--limit N] [--json] [--cwd DIR]
                                     workspace-wide caller/reference finder with enclosing symbol (skips comments/strings)
  qx patch <file> <symbol> (--text STR | --file PATH | --stdin) [--dry-run] [--cwd DIR]
                                     atomically replace one symbol definition without old_string (also `<file>:<symbol>`)
  qx verify [dir] [--fast] [--dry-run] [--keep-going] [--fresh] [--json] [--cwd DIR]
                                     auto-detect and run project check/lint/test steps with digest, redaction, and git-tree replay
  qx diff-symbols [rev] [--staged] [--json] [--cwd DIR]
                                     semantic git diff mapping changed hunks to exact touched symbols and line deltas
  qx context [query|file|file:symbol] [--budget N] [--include GLOB] [--all] [--json] [--cwd DIR]
                                     one-shot token-budgeted AI context bundle (definitions, slices, callers, outline/orient)
  qx impact <symbol|file> [--depth N] [--limit N] [--include GLOB] [--all] [--json] [--cwd DIR]
                                     transitive caller blast-radius and affected test finder across workspace hops
  qx gain [--since 7d] [--line|--json]  calls, timings and output savings per tool; --line: one-line summary (QX_STATS=off stops recording)
  qx history [-n 20] [--grep TEXT] [--searches] [--show KEY] [--brief]
                                     commands already run in this repo, with exit code and age (a repeat of a passing test/lint run on an unchanged tree is answered from memory, reply included; QX_FRESH=1 reruns)
  qx check <program|command>         dry-run the safety gate
  qx audit [N]                       review recent warnings/blocks

FLAGS
  --stream            live output, no capture (default when stdout is a TTY)
  --capture           buffer output (default when piped)
  --raw               no compaction
  --max-lines N       compaction threshold (default 200)
  --head N            lines kept at the start (default 80)
  --tail N            lines kept at the end (default 60)
  --timeout SECS      kill after N seconds (30, 30s, 5m, 1h)
  --deadline EPOCH    kill at this unix time (the hook shares one end time across a chained line)
  --cwd DIR           working directory
  --shell cmd|bash|powershell    shell for -c (default auto: cmdlet or $variable
                                 syntax -> powershell, a POSIX utility in a pipeline
                                 -> Git Bash, else cmd)

SAFETY GATE
  QX_GUARD=safe|strict|off   default safe (deny catastrophic, warn risky)
  QX_REDACT=1|off            1: redact at a terminal too (output is captured); off: never
  QX_ALLOW_ROOTS=C:\a;C:\b   extra roots where deletion is normal
  QX_ALLOW_FORCE_PUSH=1      permit git push --force
  QX_AUDIT=1                 log every command, not only warnings/blocks
  QX_NPM_FAST=off            disable the npm run/test/start fast path
  QX_NODE_CACHE=off          disable Node's compile cache
  QX_PYTHON_FAST=1|off       default skips startup hooks keeping system certs; 1 drops certs (fastest), off disables
  QX_PS_PROFILE=1            keep the PowerShell profile (qx adds -NoProfile by default)
  QX_MCP_WORKERS=N           parallel MCP processes (default 8, max 32)
  QX_MCP_QUEUE=N             calls allowed to wait for a slot (default 64, max 1024)
  QX_WARM=off                no startup warm-up; QX_PS_WARM=off: no parked PowerShell
  QX_INDEX=off               no workspace file index for fs glob/grep
  QX_FS_THREADS=N            fs grep scan threads (default CPUs/2 up to 8; max 32)
  QX_TRACE=1                 print phase timings and the -c split to stderr

BUILT-INS (no process spawn)
  pwd echo true false sleep clear cls
  ls dir cat type head tail wc grep sed
  mkdir rm del erase cp copy mv move touch
  which basename dirname realpath
  whoami hostname seq
  start-sleep get-content gc test-path write-output write-host (PowerShell spellings)
  grep takes literal patterns, -i -n -l -r -v -q -c -A/-B/-C -F -e PAT; else the real grep.
  sed answers sed -n 'A,Bp' line ranges; `where` is always the real where.exe.
  head -c N / tail -c N read one byte window when it is text; binary runs the real tool.
  Unknown flags fall back to the real executable.

EXAMPLES
  qx git status
  qx cargo test --quiet
  qx npm run build
  qx npx tsc --noEmit
  qx -c "npm run build 2>&1 | tail -30"
  qx mcp
"#
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn check_warns_on_a_prefix_the_run_path_warns_on() {
        let line = "GIT_SSH_COMMAND=ssh git --version";
        assert_eq!(check_cmd(&s(&[line])), 1);
        assert_eq!(check_cmd(&s(&["--json", line])), 1);
        assert_eq!(check_cmd(&s(&["git --version"])), 0);
        assert_eq!(check_cmd(&s(&["QX_GUARD=off ls"])), 2);
    }

    #[test]
    fn flags_after_dash_c_are_honoured_and_strays_refused() {
        // `--cwd` after `-c` used to be dropped, so the command ran somewhere else.
        let missing = std::env::temp_dir().join("qx-no-such-dir-for-cli-test");
        assert_eq!(run_cli(&s(&["--capture", "-c", "exit 3", "--cwd", &missing.to_string_lossy()]), false), 2);
        assert_eq!(run_cli(&s(&["--capture", "-c", "exit 0", "stray"]), false), 2);
        assert_eq!(run_cli(&s(&["--capture", "-c", "exit 3"]), false), 3);
    }

    #[test]
    fn a_string_flag_without_its_value_is_an_error() {
        // `qx -c --raw` used to run `--raw` as the command.
        for bad in [&["-c", "--raw"][..], &["-c"], &["--shell", "--capture", "-c", "exit 0"], &["--cwd", "--raw", "-c", "exit 0"]] {
            let mut a = s(&["--capture"]);
            a.extend(s(bad));
            assert_eq!(run_cli(&a, false), 2, "{bad:?}");
        }
    }

    #[test]
    fn a_dash_c_env_prefix_is_judged_by_the_guard() {
        // `GIT_EXTERNAL_DIFF` makes an allowed `git diff` run any program; the line check alone never sees it.
        let d = cli_decision(Some("GIT_EXTERNAL_DIFF=x git diff"), "auto", &[], None);
        assert!(d.level != guard::Level::Allow, "{}", d.summary());
    }

    #[test]
    fn a_simple_line_under_powershell_is_judged_as_powershell() {
        // `rd` is Remove-Item in PowerShell, which takes `a,b` as two paths.
        let d = cli_decision(Some(r"rd x,C:\Windows"), "powershell", &[], None);
        assert_eq!(d.level, guard::Level::Deny, "{}", d.summary());
    }

    #[test]
    fn a_bad_flag_number_is_an_error_not_a_default() {
        let n = |flag: &str, v: &str, secs| flag_num(flag, Some(&v.to_string()), secs);
        assert_eq!(n("--timeout", "30", true), Ok(30));
        assert_eq!(n("--timeout", "30s", true), Ok(30));
        assert_eq!(n("--timeout", "5m", true), Ok(300));
        assert_eq!(n("--timeout", "1h", true), Ok(3600));
        assert_eq!(n("--head", "20", false), Ok(20));
        for (flag, v, secs) in [("--timeout", "0.5", true), ("--timeout", "abc", true), ("--head", "5m", false), ("--head", "-1", false)] {
            let e = n(flag, v, secs).unwrap_err();
            assert!(e.starts_with(flag) && e.contains(&format!("got '{v}'")), "{e}");
        }
        assert!(flag_num("--timeout", None, true).unwrap_err().contains("needs a number of seconds"));
        // `--timeout --raw cmd` must not swallow --raw as the number.
        assert!(flag_num("--timeout", Some(&"--raw".to_string()), true).is_err());
        // Through the command line: exit 2 before anything runs; the accepted forms still run.
        for bad in [&["--timeout", "0.5"][..], &["--timeout", "--raw"], &["--head"], &["--tail", "x"], &["--deadline", "soon"]] {
            let mut a = s(bad);
            a.extend(s(&["--capture", "-c", "exit 3"]));
            assert_eq!(run_cli(&a, false), 2, "{bad:?}");
        }
        assert_eq!(run_cli(&s(&["--capture", "--timeout", "5m", "-c", "exit 3"]), false), 3);
    }

    #[test]
    fn a_deadline_cuts_a_command_short_and_a_past_one_stops_it_at_once() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let t = std::time::Instant::now();
        let code = run_cli(&s(&["--capture", "--deadline", &(now + 2).to_string(), "ping", "-n", "9", "127.0.0.1"]), false);
        assert_eq!(code, 124);
        assert!(t.elapsed().as_secs() < 6, "{:?}", t.elapsed());
        assert_eq!(secs_until(0), 0);
        assert_eq!(run_cli(&s(&["--capture", "--deadline", "1", "-c", "exit 0"]), false), 124);
        // Plenty of time left: the command runs as before.
        assert_eq!(run_cli(&s(&["--capture", "--deadline", &(now + 600).to_string(), "-c", "exit 3"]), false), 3);
    }

    #[test]
    fn a_builtin_run_from_the_command_line_stops_at_the_timeout_flag() {
        let d = std::env::temp_dir().join("qx-cli-builtin-timeout-test");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a")).unwrap();
        fs::write(d.join("a").join("f"), "x").unwrap();
        let cwd = d.to_string_lossy().to_string();
        assert_eq!(run_cli(&s(&["--capture", "--cwd", &cwd, "cp", "-r", "a", "kept"]), false), 0);
        assert!(d.join("kept").join("f").exists());
        // A timeout already over: the copy stops before it starts instead of running without a limit.
        assert_eq!(run_cli(&s(&["--capture", "--timeout", "0", "--cwd", &cwd, "cp", "-r", "a", "never"]), false), 124);
        assert!(!d.join("never").join("f").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_explicit_redact_request_captures_instead_of_streaming() {
        // At a terminal, QX_REDACT=1 can only be honoured on captured output.
        assert!(!streams(true, None, Some("1")));
        assert!(!streams(true, None, Some("on")));
        assert!(streams(true, None, None));
        assert!(streams(true, None, Some("off")));
        assert!(streams(true, Some(true), Some("1")), "an explicit --stream wins");
        assert!(!streams(false, None, None));
    }

    #[test]
    fn squeeze_shrinks_a_search_and_names_the_full_text() {
        let text: String = (1..=60).map(|n| format!("src/mod{}/file.rs:{n}:    let value = compute_something({n}, other_argument);\n", n % 4)).collect();
        let out = squeeze("rg -n compute_something", &text, 100, 0).expect("a search of 60 hits shrinks");
        assert!(out.len() < text.len(), "{out}");
        let route = out.lines().find(|l| l.starts_with("[qx] full output: ")).expect(&out);
        let spooled = fs::read_to_string(route.trim_start_matches("[qx] full output: ")).unwrap();
        assert_eq!(spooled, text);
    }

    #[test]
    fn squeeze_shrinks_a_path_list_and_keeps_a_route() {
        let text: String = (1..=80).map(|n| format!("./src/deep/dir{}/module_{n}.rs\n", n % 2)).collect();
        let out = squeeze("find . -name *.rs", &text, 100, 0).expect("a path list shrinks");
        assert!(out.len() < text.len(), "{out}");
        assert!(out.lines().any(|l| l.starts_with("[qx] full output: ")), "{out}");
    }

    #[test]
    fn squeeze_leaves_small_unparsable_and_over_ratio_input_alone() {
        let small = "src/a.rs:1:fn a() {}\nsrc/b.rs:2:fn b() {}\n";
        assert_eq!(squeeze("rg -n fn", small, 100, 0), None);
        let prose = "no matches here\n".repeat(100);
        assert_eq!(squeeze("rg -n x", &prose, 100, 0), None);
        let text: String = (1..=60).map(|n| format!("src/mod{}/file.rs:{n}:    let value = compute_something({n}, other_argument);\n", n % 4)).collect();
        assert_eq!(squeeze("rg -n compute_something", &text, 1, 0), None);
    }

    #[test]
    fn squeeze_passes_the_exit_code_to_the_digest() {
        // A column-0 line that is neither a failure nor progress: a red run keeps it, a green run drops it.
        let mut text: String = (0..60).map(|i| format!("test case_{i} ... ok\n")).collect();
        text.push_str("\nfailures:\n\n---- case_bad stdout ----\nthread 'case_bad' panicked at src/lib.rs:9:5:\nboom\n\nfailures:\n    case_bad\n\nharness note: seed_marker_7\ntest result: FAILED. 60 passed; 1 failed; 0 filtered out\n");
        let red = squeeze("cargo test", &text, 100, 101).expect("a failed test run shrinks");
        let green = squeeze("cargo test", &text, 100, 0).expect("the same text still shrinks");
        assert!(red.contains("panicked at") && green.contains("panicked at"), "{red}\n{green}");
        assert!(red.contains("seed_marker_7") && !green.contains("seed_marker_7"), "{red}\n{green}");
    }

    #[test]
    fn outline_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"outline"));
        let args: Vec<String> = ["outline", "src/runmem.rs", "--filter", "seen", "--json"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&args), 0);
        let bad: Vec<String> = ["outline", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
    }

    #[test]
    fn slice_cli_subcommand_parses_flags_colon_shorthand_and_json() {
        assert!(SUBCOMMANDS.contains(&"slice"));
        let args: Vec<String> = ["slice", "src/runmem.rs", "seen", "--json"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&args), 0);
        let colon: Vec<String> = ["slice", "src/runmem.rs:table", "--context", "1"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&colon), 0);
        let bad: Vec<String> = ["slice", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
        let missing: Vec<String> = ["slice", "src/runmem.rs"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&missing), 2);
    }

    #[test]
    fn orient_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"orient"));
        let args: Vec<String> = ["orient", "--json"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&args), 0);
        let text: Vec<String> = ["orient", "."].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&text), 0);
        let bad: Vec<String> = ["orient", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
    }

    #[test]
    fn symbols_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"symbols"));
        let args: Vec<String> = ["symbols", "write_protected", "src", "--json"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&args), 0);
        let inc: Vec<String> = ["symbols", "orient_cli", "--include", "*.rs", "--limit", "5"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&inc), 0);
        let bad: Vec<String> = ["symbols", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
    }

    #[test]
    fn patch_cli_subcommand_supports_dry_run_text_colon_shorthand_and_flags() {
        assert!(SUBCOMMANDS.contains(&"patch"));
        let dir = std::env::temp_dir().join(format!("qx-patch-cli-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("demo.rs");
        let initial = "fn greet() -> &'static str {\n    \"old\"\n}\n";
        fs::write(&file, initial).unwrap();
        let cwd_s = dir.to_string_lossy().to_string();

        let dry: Vec<String> = [
            "patch",
            "demo.rs",
            "greet",
            "--text",
            "fn greet() -> &'static str {\n    \"new\"\n}",
            "--dry-run",
            "--cwd",
            &cwd_s,
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        assert_eq!(dispatch(&dry), 0);
        assert_eq!(fs::read_to_string(&file).unwrap(), initial);

        let real: Vec<String> = [
            "patch",
            "demo.rs:greet",
            "--text",
            "fn greet() -> &'static str {\n    \"new\"\n}",
            "--cwd",
            &cwd_s,
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        assert_eq!(dispatch(&real), 0);
        assert!(fs::read_to_string(&file).unwrap().contains("\"new\""));

        let bad: Vec<String> = ["patch", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refs_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"refs"));
        let args: Vec<String> = ["refs", "resolve_symbol_spans", "src", "--json"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&args), 0);
        let inc: Vec<String> = ["refs", "write_protected", "src", "--include", "*.rs", "--limit", "10"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&inc), 0);
        let bad: Vec<String> = ["refs", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
        let missing: Vec<String> = ["refs"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&missing), 2);
    }

    #[test]
    fn verify_cli_subcommand_detects_stacks_runs_real_pass_fail_and_respects_flags() {
        assert!(SUBCOMMANDS.contains(&"verify"));
        let dry: Vec<String> = ["verify", "--dry-run", "--json"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&dry), 0);

        let dir = std::env::temp_dir().join(format!("qx-verify-cli-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir_s = dir.to_string_lossy().to_string();

        // Empty repo with no manifest returns exit 2 cleanly.
        let empty: Vec<String> = ["verify", &dir_s, "--dry-run"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&empty), 2);

        // Real Node project: passing verify returns 0.
        fs::write(
            dir.join("package.json"),
            r#"{"name":"vdemo","scripts":{"check":"node -e \"console.log('chk ok')\"","test":"node -e \"console.log('tst ok')\""}}"#,
        )
        .unwrap();
        let pass: Vec<String> = ["verify", &dir_s, "--fresh", "--json"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&pass), 0);

        // Failing test script returns non-zero; --fast skips test and returns 0.
        fs::write(
            dir.join("package.json"),
            r#"{"name":"vdemo","scripts":{"check":"node -e \"console.log('chk ok')\"","test":"node -e \"console.error('error: fail at a.js:3'); process.exit(1)\""}}"#,
        )
        .unwrap();
        let fail: Vec<String> = ["verify", &dir_s, "--fresh"].iter().map(|s| (*s).to_string()).collect();
        assert_ne!(dispatch(&fail), 0);
        let fast: Vec<String> = ["verify", &dir_s, "--fast", "--fresh"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&fast), 0);

        let bad: Vec<String> = ["verify", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_symbols_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"diff-symbols"));
        let args: Vec<String> = ["diff-symbols", "--staged", "--json"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&args), 0);
        let text: Vec<String> = ["diff-symbols", "HEAD"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&text), 0);
        let bad: Vec<String> = ["diff-symbols", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
    }

    #[test]
    fn context_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"context"));
        let args: Vec<String> = ["context", "diff_symbols", "--budget", "2048", "--json"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&args), 0);
        let text: Vec<String> = ["context", "src/main.rs", "--budget", "1024"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&text), 0);
        let bad: Vec<String> = ["context", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
    }

    #[test]
    fn impact_cli_subcommand_parses_flags_and_outputs_text_or_json() {
        assert!(SUBCOMMANDS.contains(&"impact"));
        let args: Vec<String> = ["impact", "pack_sections", "--depth", "2", "--json"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&args), 0);
        let text: Vec<String> = ["impact", "pack_sections", "--depth", "1"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(dispatch(&text), 0);
        let bad: Vec<String> = ["impact", "--bogus"].iter().map(|s| (*s).to_string()).collect();
        assert_eq!(dispatch(&bad), 2);
    }
}