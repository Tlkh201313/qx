//! Programs that run another program or a line of text, and finding what they run.

use super::lex::{split_segments, tokenize, without_redirects};
use super::line::{strip_control, strip_leading_redirects, strip_sigils};
use super::network::check_ps_exfil;
use super::ps::{ps_loose, ps_values};
use super::vars::replace_ci;
use super::{Call, Decision, Depth, MAX_DEPTH, Reading, Shell, base_name, check_nested, merge, op};

/// Programs and switches that raise a Windows UAC prompt. `-Verb RunAs` as two words counts
/// anywhere, so a script block (`ForEach-Object { Start-Process x -Verb RunAs }`) is caught
/// and a quoted mention (`git commit -m "… -Verb RunAs"`) is not.
pub(super) fn elevates(name: &str, args: &[String]) -> bool {
    // `sudo` on Windows is sudo.exe (Windows 11), which raises the same UAC prompt.
    if matches!(name, "runas" | "gsudo" | "elevate" | "sudo") {
        return true;
    }
    if matches!(name, "start-process" | "saps") && args.iter().any(|a| a.to_ascii_lowercase().contains("runas")) {
        return true;
    }
    args.windows(2).any(|w| w[0].eq_ignore_ascii_case("-verb") && w[1].eq_ignore_ascii_case("runas"))
}

/// The command a launcher chain (`sudo env X=1 bash`) finally runs, with its arguments, by its words as written.
pub(super) fn innermost(words: &[String]) -> (String, Vec<String>) {
    let (mut prog, mut args) = (words[0].clone(), words[1..].to_vec());
    for _ in 0..MAX_DEPTH {
        match payloads(&base_name(&prog), &args).into_iter().next() {
            Some((Reading::Written, run)) => (prog, args) = run,
            _ => return (prog, args),
        }
    }
    // A chain this long is not a real command line: refuse it rather than copy arguments forever.
    (TOO_DEEP.to_string(), Vec::new())
}

pub(super) const TOO_DEEP: &str = "<too-deep>";

const POSIX_SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// Programs that read a command line, after `-c` or from stdin.
pub(super) fn is_shell(name: &str) -> bool {
    POSIX_SHELLS.contains(&name) || matches!(name, "cmd" | "powershell" | "pwsh")
}

/// Programs that execute the text they are given (as stdin or an argument).
pub(super) fn reads_code(name: &str) -> bool {
    POSIX_SHELLS.contains(&name)
        || matches!(
            name,
            "eval" | "source" | "." | "node" | "python" | "python3" | "py" | "perl" | "ruby" | "php" | "deno" | "bun" | "powershell" | "pwsh"
        )
}

/// Whether an interpreter fed by a pipe runs that input as code: it has no script operand, or it is
/// told to read stdin (`-` or `/dev/stdin` for any interpreter, `sh -s -- stable`, `bash -xs foo`). Scans every argument,
/// so `sh script.sh -s` is denied too, which is acceptable.
pub(super) fn reads_stdin(name: &str, args: &[String]) -> bool {
    let shell = POSIX_SHELLS.contains(&name);
    args.iter().all(|a| a.starts_with('-'))
        || args.iter().any(|a| {
            matches!(a.as_str(), "-" | "/dev/stdin")
                || a.starts_with("/dev/fd/")
                || a.starts_with("/proc/self/fd/")
                || (shell && a.starts_with('-') && !a.starts_with("--") && a.contains('s') && !a.contains('c'))
        })
}

/// `cmd` runs what it reads on stdin when it is given no command to run: no arguments, or only
/// switches (`cmd /q`, `cmd /c`). `cmd /c dir` has a command, so it is not this. Kept out of
/// `reads_code` because that list also judges any `cmd /c ...` segment next to a `$(download)`.
pub(super) fn cmd_reads_stdin(name: &str, args: &[String]) -> bool {
    name == "cmd" && args.iter().all(|a| a.starts_with('/'))
}

fn shell_payload(args: &[String]) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        let l = a.to_ascii_lowercase();
        // `-lc`, `-ec`, `-ic`: short-flag groups ending in `c` still run the next arg.
        let flag_group = l.len() > 2
            && l.starts_with('-')
            && !l.starts_with("--")
            && l.ends_with('c')
            && l[1..].chars().all(|c| c.is_ascii_alphabetic());
        // Normalize Git Bash's escaped `cmd //c`, `cmd //k`, `cmd //r` as well as `/r`.
        let cmd_sw = l.strip_prefix("//").or_else(|| l.strip_prefix('/'));
        if let Some(sw) = cmd_sw {
            if let Some(rest) = sw.strip_prefix('c').or_else(|| sw.strip_prefix('k')).or_else(|| sw.strip_prefix('r')) {
                if rest.is_empty() {
                    return Some(crate::exec::cmd_line_text(&args[i + 1..]));
                }
                // `cmd /c"rd /s /q C:\"`: no space after /c, so the command line arrives glued to the switch.
                if a.contains(' ') {
                    let tail = &a[a.len() - rest.len()..];
                    return Some(std::iter::once(tail.to_string()).chain(args[i + 1..].iter().cloned()).collect::<Vec<_>>().join(" "));
                }
            }
        }
        if l == "-c" || l == "-command" || flag_group {
            return Some(args[i + 1..].join(" "));
        }
    }
    None
}

/// A PowerShell command line without `-Command`: the first word that is not an option (or its value) starts the script.
fn ps_script(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let valued = matches!(
            args[i].to_ascii_lowercase().as_str(),
            "-executionpolicy" | "-ep" | "-windowstyle" | "-w" | "-workingdirectory" | "-wd" | "-inputformat" | "-outputformat" | "-configurationname" | "-version"
        );
        i += if valued { 2 } else { 1 };
    }
    args.get(i).map(|_| args[i..].join(" "))
}

pub(super) fn inline_code(name: &str, args: &[String]) -> Option<String> {
    let flags: &[&str] = match name {
        "python" | "python3" | "py" => &["-c"],
        "node" => &["-e", "--eval", "-p", "--print"],
        "perl" | "ruby" => &["-e", "-E"],
        "php" => &["-r"],
        _ => return None,
    };
    // `python -Ic code`, `perl -le code`: a short-flag group that ends in the code flag runs the next argument.
    let grouped = |a: &str| {
        a.len() > 2
            && a.starts_with('-')
            && !a.starts_with("--")
            && a[1..].chars().all(|c| c.is_ascii_alphabetic())
            && flags.iter().any(|f| f.len() == 2 && a.ends_with(&f[1..]))
    };
    let i = args.iter().position(|a| flags.contains(&a.as_str()) || grouped(a))?;
    Some(args[i + 1..].join(" "))
}

pub(super) struct ParsedEnv {
    pub(super) envs: Vec<(String, String)>,
    pub(super) unsets: Vec<String>,
    pub(super) prog: Option<(String, Vec<String>)>,
}

/// Split `env` flags, `-S/--split-string`, unsets, `NAME=VALUE` assignments, and wrapped program.
pub(super) fn env_parse(args: &[String]) -> ParsedEnv {
    // `env -S "rm -rf /"` splits its value into the command's words.
    let mut split = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !a.starts_with('-') || a == "--" {
            split.push(a.clone());
            split.extend(it.cloned());
            break;
        }
        match a.strip_prefix("--split-string").or_else(|| a.strip_prefix("-S")) {
            Some("") => split.extend(it.next().map(|v| tokenize(v)).unwrap_or_default()),
            Some(v) => split.extend(tokenize(v.strip_prefix('=').unwrap_or(v))),
            None => {
                split.push(a.clone());
                // `env -u X -S "rm .."`: the option's value is not the command.
                if matches!(a.as_str(), "-u" | "--unset" | "-C" | "--chdir" | "-a" | "--argv0") {
                    split.extend(it.next().cloned());
                }
            }
        }
    }
    let mut unsets = Vec::new();
    let mut i = 0;
    while i < split.len() && split[i].starts_with('-') {
        let a = split[i].as_str();
        i += 1;
        if a == "--" {
            break;
        }
        if matches!(a, "-u" | "--unset") {
            if let Some(u) = split.get(i) {
                unsets.push(u.clone());
                i += 1;
            }
        } else if let Some(u) = a.strip_prefix("--unset=") {
            unsets.push(u.to_string());
        } else if let Some(u) = a.strip_prefix("-u").filter(|u| !u.is_empty()) {
            unsets.push(u.to_string());
        } else if matches!(a, "-C" | "--chdir" | "-a" | "--argv0") && i < split.len() {
            i += 1;
        }
    }
    let mut envs = Vec::new();
    while let Some((k, v)) = split.get(i).and_then(|w| w.split_once('=')).filter(|(k, _)| !k.is_empty()) {
        envs.push((k.to_string(), v.to_string()));
        i += 1;
    }
    let prog = split.get(i).map(|p| (p.clone(), split[i + 1..].to_vec()));
    ParsedEnv { envs, unsets, prog }
}

/// The index of the first word from `i` on that is no switch of cmd's `start` (`/b`, `/wait`, `/d DIR`).
pub(super) fn after_start_switches(args: &[String], mut i: usize) -> usize {
    while args.get(i).is_some_and(|a| a.starts_with('/') && a.len() <= 8) {
        i += if args[i].eq_ignore_ascii_case("/d") { 2 } else { 1 };
    }
    i
}

/// A program and its arguments.
type Run = (String, Vec<String>);

/// What a transparent launcher runs, so `env rm -rf /` is judged as `rm -rf /`: a command for each reading of its
/// words that finds another one, the words as written first.
pub(super) fn payloads<'a>(name: &str, args: &'a [String]) -> Vec<(Reading, Run)> {
    if !matches!(name, "start-process" | "saps") {
        return unwrap_wrapper(name, args).map(|run| (Reading::Written, run)).into_iter().collect();
    }
    const NAMES: &[&str] = &[
        "filepath", "argumentlist", "args", "workingdirectory", "windowstyle", "verb", "environment",
        "redirectstandardoutput", "redirectstandarderror", "redirectstandardinput",
    ];
    const LOOSE: &[(&str, usize)] = &[("filepath", 8), ("argumentlist", 12), ("args", 4)];
    const SKIPPED: &[&str] = &[
        "credential", "redirectstandarderror", "redirectstandardinput", "redirectstandardoutput", "verb", "windowstyle", "workingdirectory",
    ];
    // `@('/c','rd ..')` is the list `'/c','rd ..'`, but `@(gc list.txt)` is what a command prints.
    let bare = |value: &'a str| value.strip_prefix("@(").map_or(value, |list| list.strip_suffix(')').unwrap_or(list));
    let bound = ps_values(args, NAMES).map(|(name, value)| (name, bare(value)));
    let written = started(ps_loose(args, LOOSE, &[SKIPPED], false));
    let bound = started(bound).filter(|run| written.as_ref() != Some(run));
    let written = written.map(|run| (Reading::Written, run));
    written.into_iter().chain(bound.map(|run| (Reading::Bound, run))).collect()
}

/// The program and the arguments of `Start-Process cmd -ArgumentList '/c','..'`, which runs `cmd /c ..`.
fn started<'a>(values: impl Iterator<Item = (&'static str, &'a str)>) -> Option<Run> {
    // `-ArgumentList '/c','rd ..'` is a comma list; `-ArgumentList "/c rd .."` is one string the program splits
    // itself.
    let split = |v: &str| {
        let parts = v.split(',').map(|s| s.trim().trim_matches(['\'', '"']).to_string()).collect::<Vec<_>>();
        match parts.as_slice() {
            [one] if one.contains(char::is_whitespace) => tokenize(one),
            _ => parts,
        }
    };
    let (mut prog, mut list) = (None, Vec::new());
    for (name, value) in values.filter(|(_, value)| !value.is_empty()) {
        match name {
            "filepath" => prog = Some(value.to_string()),
            "argumentlist" | "args" => list = split(value),
            "" if prog.is_none() => prog = Some(value.to_string()),
            "" if list.is_empty() => list = split(value),
            _ => {}
        }
    }
    Some((prog?, list))
}

fn unwrap_wrapper(name: &str, args: &[String]) -> Option<Run> {
    match name {
        "env" => env_parse(args).prog,
        "xargs" => after_flags(
            args,
            &["-n", "-L", "-P", "-s", "-I", "-d", "-E", "-a", "--arg-file", "--max-args", "--max-lines", "--max-procs", "--delimiter"],
            &["--"],
        ),
        // cmd: `start [/b] [/wait] [/d dir] prog args` and `call prog args`.
        "start" | "call" => {
            let i = after_start_switches(args, 0);
            let prog = args.get(i)?.clone();
            Some((prog, args[i + 1..].to_vec()))
        }
        "timeout" => {
            let (_duration, rest) = after_flags(args, &["-s", "--signal", "-k", "--kill-after"], &["--"])?;
            Some((rest.first()?.clone(), rest[1..].to_vec()))
        }
        "nohup" | "winpty" | "setsid" | "busybox" | "builtin" => after_flags(args, &[], &["--"]),
        // GNU `time -o FILE -f FORMAT prog`.
        "time" => after_flags(args, &["-o", "--output", "-f", "--format"], &["--"]),
        "stdbuf" => after_flags(args, &["-i", "-o", "-e", "--input", "--output", "--error"], &["--"]),
        "nice" => after_flags(args, &["-n", "--adjustment"], &["--"]),
        "sudo" | "doas" => after_flags(
            args,
            &[
                "-u", "-g", "-h", "-p", "-C", "-D", "-R", "-T", "-U", "-r", "-t", "--user", "--group", "--host", "--prompt",
                "--chdir", "--other-user", "--role", "--type", "--close-from",
            ],
            &["--"],
        ),
        "wsl" => after_flags(args, &["-d", "--distribution", "-u", "--user", "--cd"], &["-e", "--exec", "--"]),
        // `command -v rm` only looks a program up.
        "command" | "exec" if !args.iter().any(|a| a == "-v" || a == "-V") => after_flags(args, &[], &["--"]),
        _ => None,
    }
}

/// The payload after a launcher's own flags; `valued` flags consume the next word, `stop` ends the flags.
fn after_flags(args: &[String], valued: &[&str], stop: &[&str]) -> Option<(String, Vec<String>)> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let a = args[i].as_str();
        i += 1;
        if stop.contains(&a) {
            break;
        }
        if valued.contains(&a) {
            i += 1;
        }
    }
    let prog = args.get(i)?.clone();
    Some((prog, args[i + 1..].to_vec()))
}

/// Whether `words` start a shell or an interpreter that reads its commands from stdin, behind any launcher.
pub(super) fn runs_stdin(words: &[String]) -> bool {
    if words.is_empty() {
        return false;
    }
    let (prog, args) = innermost(words);
    let name = base_name(&prog);
    // `bash -c 'cat x.sh | bash'`: a shell's own command text may start one too.
    (reads_code(&name) && reads_stdin(&name, &args))
        || cmd_reads_stdin(&name, &args)
        || (is_shell(&name) && shell_payload(&args).is_some_and(|line| line_runs_stdin(&line)))
}

/// The same for a line a shell reads: any of its commands, with `'` read as a quote (sh) and as text (cmd).
pub(super) fn line_runs_stdin(line: &str) -> bool {
    // Too many shells inside one another: say that one may.
    let Some(_level) = Depth::enter(None) else {
        return true;
    };
    let mut segments = [split_segments(line, true), split_segments(line, false)].concat();
    // Both readings mostly agree, and reading a segment twice at every level would double the work each time.
    segments.sort();
    segments.dedup();
    let starts_one = |text: &str| {
        let mut words = tokenize(text);
        words.drain(..words.iter().take_while(|w| crate::exec::assignment_word(w)).count());
        strip_leading_redirects(&mut words);
        strip_control(&mut words);
        strip_sigils(&mut words);
        // `bash 2>&1`, `bash <<< ls`: a redirection and what follows it are not a script to run.
        let redirect = |w: &String| w.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&').starts_with(['<', '>']);
        if let Some(i) = words.iter().position(redirect) {
            words.truncate(i);
        }
        runs_stdin(&words)
    };
    segments.iter().any(|(segment, _)| starts_one(segment) || without_redirects(segment).iter().any(|plain| starts_one(plain)))
}

pub(super) fn launch_rules(call: &Call, d: &mut Decision) {
    let Call { m, name, args, cwd } = *call;
    match name {
        // `forfiles /p DIR /m MASK /c "cmd /c del @path"` runs the payload once per file under DIR.
        "forfiles" => {
            let (mut dir, mut mask, mut payload) = (".".to_string(), "*".to_string(), None);
            let mut it = args.iter();
            while let Some(a) = it.next() {
                let slot = match op(a).as_str() {
                    "p" => &mut dir,
                    "m" => &mut mask,
                    "c" => {
                        payload = it.next().cloned();
                        continue;
                    }
                    _ => continue,
                };
                if let Some(v) = it.next() {
                    *slot = v.clone();
                }
            }
            if let Some(p) = payload {
                let target = format!("\"{}\\{mask}\"", dir.trim_end_matches(['\\', '/']));
                let p = ["@path", "@relpath", "@file", "@fname"].iter().fold(p, |p, v| replace_ci(&p, v, &target));
                merge(d, check_nested(m, &p, cwd, Shell::Cmd));
            }
        }
        "powershell" | "pwsh" => {
            // PowerShell takes -e, -ec and any prefix of -EncodedCommand, introduced by `-`, `--`, `/`
            // or a typographic dash.
            if args.iter().any(|a| {
                let l = a.to_lowercase();
                let core = ["--", "-", "/", "\u{2013}", "\u{2014}", "\u{2015}"]
                    .iter()
                    .find_map(|p| l.strip_prefix(p))
                    .unwrap_or("");
                core == "ec" || (!core.is_empty() && "encodedcommand".starts_with(core))
            }) {
                d.deny("encoded PowerShell hides its payload");
            }
            if let Some(payload) = shell_payload(args).or_else(|| ps_script(args)) {
                merge(d, check_nested(m, &payload, cwd, Shell::Ps));
                check_ps_exfil(&payload, d);
            }
        }
        "cmd" => {
            if let Some(payload) = shell_payload(args) {
                merge(d, check_nested(m, &payload, cwd, Shell::Cmd));
            }
        }
        _ if POSIX_SHELLS.contains(&name) => {
            if let Some(payload) = shell_payload(args) {
                merge(d, check_nested(m, &payload, cwd, Shell::Posix));
            }
        }
        "eval" => merge(d, check_nested(m, &args.join(" "), cwd, Shell::Cmd)),
        // `alias x='rm -rf /'` runs its value whenever `x` is typed.
        "alias" => {
            for v in args.iter().filter_map(|a| a.split_once('=').map(|(_, v)| v)) {
                merge(d, check_nested(m, v, cwd, Shell::Cmd));
            }
        }
        _ => {}
    }
}
