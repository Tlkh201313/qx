//! Building the `Command` for a program or a shell line.

use super::env::{add_git_tools_last, apply_child_defaults, apply_git_locale, apply_node_cache, git_dirs_of, prepare, prepend_paths};
use super::pick::{Scan, segments, shell_for, verb_noun};
use super::python_stub::{apply_python_fast, is_python};
use super::quote::{cmd_c_line, cmd_fits, cmd_quote, msys_quote, msys_runtime, powershell_call, quote_carets, slash_windows_paths};
use crate::resolve::Target;
use crate::resolve;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn build_command(program: &str, args: &[String]) -> Result<Command, String> {
    build_command_at(program, args, None)
}

pub fn build_command_at(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
) -> Result<Command, String> {
    build_command_env(program, args, cwd, &[])
}

/// `build_command_at` for a call that will also get `envs` (`NAME=value` prefixes): a toolchain
/// variable among them must reach rustup's proxy, so the direct-toolchain shortcut stands aside.
pub fn build_command_env(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    envs: &[(String, String)],
) -> Result<Command, String> {
    build_command_in(program, args, cwd, envs, false)
}

/// `build_command_env`, or for the words of a `bash_line`: Bash's PATH starts with Git's own folders, so
/// its `tar` and `curl` are Git's and not those of System32, and its words are not expanded again.
pub fn build_command_in(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    envs: &[(String, String)],
    bash_line: bool,
) -> Result<Command, String> {
    // `bash` on this PATH is usually the WSL launcher, which fails without a distro; Git Bash is the one meant.
    if matches!(program.to_ascii_lowercase().as_str(), "bash" | "bash.exe" | "sh" | "sh.exe") {
        if let Some(c) = git_bash(args, envs, bash_line) {
            return Ok(c);
        }
    }
    // dsh's own shell tool is called `pwsh` but runs Windows PowerShell 5.1, and models pass that name
    // on to `program`. Where no real pwsh is installed, the same call means the PowerShell that is.
    if matches!(program.to_ascii_lowercase().as_str(), "pwsh" | "pwsh.exe")
        && resolve::find_on_path("pwsh").is_none()
    {
        return build_command_env("powershell", args, cwd, envs);
    }
    if let Some(script) = powershell_script(program, args) {
        return build_shell_in(&script, "powershell", cwd, envs);
    }
    // A cmdlet is not a CreateProcess target; a `.ps1` is handled by `Target::Ps1`.
    if verb_noun(program) {
        return powershell_call(program, args);
    }
    let npmish = npmish(program);
    if let Some(r) = resolve::rustup_direct(program, args, cwd, envs) {
        let mut c = Command::new(r.exe);
        c.args(args);
        prepare(&mut c);
        prepend_paths(&mut c, std::slice::from_ref(&r.bin));
        c.env("RUSTUP_TOOLCHAIN", &r.toolchain);
        apply_child_defaults(&mut c, npmish);
        return Ok(c);
    }
    // `dir /b`, `del /q`: a cmd.exe internal, or a coreutils twin that reads `/b` as a path.
    // `rmdir /s /q t3`: Git's rmdir reads both switches as paths. Only a one-letter `/x` counts, so `rmdir /c/tmp/x` stays POSIX.
    let rmdir_switch = program.eq_ignore_ascii_case("rmdir")
        && args.iter().any(|a| matches!(a.as_bytes(), [b'/', c] if c.is_ascii_alphabetic()));
    if rmdir_switch
        || (cmd_internal(program)
            && (args.iter().any(|a| a.starts_with('/')) || matches!(resolve::resolve(program, cwd), Target::Missing)))
    {
        let mut line = program.to_string();
        for a in args {
            line.push(' ');
            if a.starts_with('/') {
                line.push_str(&cmd_quote(a));
                continue;
            }
            // Anything else is one path. cmd takes a `/` inside it for a switch (`del work/q` empties
            // `work`) and, unless it is quoted, splits it at `,`, `;` and `=`. Those on its ends stay unquoted,
            // to part it from the next name as they did where it was typed, unless that very name is there.
            let path = a.replace('/', "\\");
            let exists = cwd.map_or_else(|| PathBuf::from(&path), |d| d.join(&path)).symlink_metadata().is_ok();
            let (before, name, after) = if exists { ("", path.as_str(), "") } else { cmd_arg_ends(&path) };
            line.push_str(before);
            if !name.is_empty() || path.is_empty() {
                let mut quoted = cmd_quote(name);
                // Only the separators are quoted, not the whole word: inside quotes a `%` cannot be escaped.
                if !quoted.starts_with('"') {
                    for sep in CMD_SEPARATORS {
                        quoted = quoted.replace(sep, &format!("\"{sep}\""));
                    }
                }
                line.push_str(&quoted);
            }
            line.push_str(after);
        }
        let mut c = cmd_exe(&line)?;
        prepare(&mut c);
        apply_child_defaults(&mut c, false);
        return Ok(c);
    }
    // `PATH=<dir> tool`: the child gets that PATH instead of qx's, so it is the only place the program is looked up.
    let mut target = match envs.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("PATH")) {
        Some((_, p)) => resolve::resolve_only(program, &std::env::split_paths(p).collect::<Vec<_>>(), cwd),
        None => match bash_line.then(|| resolve::git_tool(program)).flatten() {
            Some(exe) => Target::Direct { exe, prefix: Vec::new() },
            None => resolve::resolve(program, cwd),
        },
    };
    // `find src -name x` and `sort -n`: System32 ships unrelated tools under those names
    // with different switches, so a POSIX `-flag` picks Git's binary instead.
    if posix_flags(program, args, cwd) {
        if let Some(exe) = resolve::git_coreutil(program) {
            target = Target::Direct { exe, prefix: Vec::new() };
        }
    } else if !bash_line && windows_switches(program, args) {
        if let Some(exe) = system32().map(|d| d.join(program).with_extension("exe")).filter(|e| e.is_file()) {
            target = Target::Direct { exe, prefix: Vec::new() };
        }
    }
    let mut c = command_for(program, target, args, envs, bash_line)?;
    // Not in `command_for`: a step of an npm script does not know the call's `LANG=C` there.
    apply_git_locale(&mut c, args, envs);
    Ok(c)
}

pub(super) fn system32() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32"))
}

/// `find /c /v "" a.txt`, `sort /r`, `timeout /t 5`: only the Windows tool has these. An agent started from
/// Git Bash has Git's tools ahead of System32 on PATH, and Git's `find` reads `/c` as the whole C: drive.
pub(super) fn windows_switches(program: &str, args: &[String]) -> bool {
    let name = program.to_ascii_lowercase();
    let known: &[&str] = match name.strip_suffix(".exe").unwrap_or(&name) {
        "find" => &["/v", "/c", "/n", "/i", "/off", "/offline"],
        "sort" => &["/r", "/reverse", "/o", "/t", "/m", "/l", "/rec"],
        "timeout" => &["/t", "/nobreak"],
        _ => return false,
    };
    args.iter().any(|a| known.iter().any(|k| a.eq_ignore_ascii_case(k)))
}

/// A name Windows also ships, where the arguments show the caller wanted the POSIX tool.
pub(super) fn posix_flags(program: &str, args: &[String], cwd: Option<&Path>) -> bool {
    match program.to_ascii_lowercase().as_str() {
        "find" | "sort" if args.iter().any(|a| a.len() > 1 && a.starts_with('-')) => true,
        // find.exe takes a quoted string, never a directory: `find logs` is the POSIX walk.
        // `find "err" log.txt` is find.exe even when a folder `err` exists: a later operand that is a file.
        "find" => {
            let at = |a: &String| cwd.map_or_else(|| PathBuf::from(a), |c| c.join(a));
            args.first().is_some_and(|a| !a.starts_with('/') && at(a).is_dir()) && !args[1..].iter().any(|a| at(a).is_file())
        }
        // `timeout 30 git status` runs a command; Windows' `timeout 5`, `timeout /t 5` and `timeout 5 /nobreak` only wait.
        "timeout" => {
            args.len() >= 2 && !args[0].starts_with('/') && !args[1].eq_ignore_ascii_case("/nobreak")
        }
        _ => false,
    }
}

fn npmish(program: &str) -> bool {
    crate::npm::is_npm(program) || crate::npm::is_npx(program)
}

/// One resolved target to the command that runs it. `build_command_at` and the npm fast
/// path share this, so a script step and a direct call cannot drift apart. `envs` are the
/// call's `NAME=value` prefixes, applied by the caller afterwards.
pub fn command_for(program: &str, target: Target, args: &[String], envs: &[(String, String)], bash_line: bool) -> Result<Command, String> {
    let npmish = npmish(program);
    match target {
        Target::Direct { exe, prefix } => {
            let node = exe
                .file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case("node.exe"))
                .unwrap_or(false);
            let python = is_python(program, &exe);
            let skip_profile = exe
                .file_stem()
                .is_some_and(|s| s.eq_ignore_ascii_case("powershell"))
                && std::env::var("QX_PS_PROFILE").ok().as_deref() != Some("1")
                && !args.iter().any(|a| a.to_ascii_lowercase().starts_with("-nop"));
            // A venv's `python.exe` is a redirector: it re-execs the base interpreter. Running
            // the base directly with `__PYVENV_LAUNCHER__` set is the same session, one process
            // fewer.
            let venv = crate::python::venv_redirect_env(&exe, envs);
            let program = match &venv {
                Some(v) => v.base.as_path(),
                None => exe.as_path(),
            };
            let mut c = Command::new(program);
            add_args(&mut c, &prefix, true);
            if skip_profile {
                // A profile adds 300+ ms and can print into the output.
                c.arg("-NoProfile");
            }
            let raw = cmd_c_line(&exe, args);
            if let Some(r) = &raw {
                cmd_fits(r)?;
            }
            match raw {
                // The text after `/c` is a command line: raw, as `cmd_exe` passes it.
                Some(raw) => {
                    use std::os::windows::process::CommandExt;
                    c.raw_arg(raw);
                }
                _ => add_args(&mut c, args, bash_line),
            }
            prepare(&mut c);
            if let Some(v) = &venv {
                // After `prepare`, which clears the inherited environment: this is what makes
                // the base interpreter report the venv's `sys.prefix` and `sys.executable`.
                c.env("__PYVENV_LAUNCHER__", &v.launcher);
            }
            if node {
                apply_node_cache(&mut c);
            }
            if python {
                apply_python_fast(&mut c);
            }
            if let Some(dirs) = git_dirs_of(&c) {
                // The program was reached past the launcher in Git\cmd, which would have set this PATH.
                prepend_paths(&mut c, &dirs);
            }
            apply_child_defaults(&mut c, npmish);
            Ok(c)
        }
        Target::Shim(p) => {
            // cmd.exe ends the command line at a newline and drops every later argument, exit 0.
            if args.iter().any(|a| a.contains(['\n', '\r'])) {
                return Err(format!(
                    "{program}: a .cmd/.bat file cannot take an argument with a newline (cmd.exe cuts the line there); \
                     put the text in a file and pass the path"
                ));
            }
            let mut line = cmd_quote(&p.to_string_lossy());
            for a in args {
                line.push(' ');
                line.push_str(&cmd_quote(a));
            }
            let mut c = cmd_exe(&line)?;
            prepare(&mut c);
            apply_python_fast(&mut c);
            apply_node_cache(&mut c);
            apply_child_defaults(&mut c, npmish);
            Ok(c)
        }
        Target::Ps1(p) => {
            let mut c = Command::new("powershell.exe");
            let path = p.to_string_lossy().into_owned();
            c.args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                path.as_str(),
            ]);
            c.args(args);
            prepare(&mut c);
            apply_python_fast(&mut c);
            apply_node_cache(&mut c);
            apply_child_defaults(&mut c, npmish);
            Ok(c)
        }
        Target::Missing => Err(not_found(program)),
    }
}

/// The message for a program that could not be resolved. A built-in that declined its
/// arguments is not a typo, so the message says so and names where qx looked.
pub(super) fn not_found(program: &str) -> String {
    if crate::builtin::is_builtin(program) {
        format!(
            "command not found: {program} (the qx built-in does not support these arguments, and no {program}.exe is on PATH or in Git for Windows usr\\bin)"
        )
    } else {
        format!("command not found: {program}")
    }
}

pub(super) fn cmd_internal(program: &str) -> bool {
    ["dir", "type", "del", "erase", "copy", "move"].iter().any(|n| program.eq_ignore_ascii_case(n))
}

/// Where cmd parts words, beside blanks.
pub(crate) const CMD_SEPARATORS: [char; 3] = [',', ';', '='];

/// `arg` as (the separators in front, the name, the separators behind).
pub(crate) fn cmd_arg_ends(arg: &str) -> (&str, &str, &str) {
    let tail = arg.trim_start_matches(CMD_SEPARATORS);
    let name = tail.trim_end_matches(CMD_SEPARATORS);
    (&arg[..arg.len() - tail.len()], name, &tail[name.len()..])
}

/// The commands that may go to cmd with one path per argument. A typed line that gives one of them a `,`, `;`
/// or `=`, quoted or not, is neither split nor planned here: its shell gets it as typed and reads it cmd's way.
pub(crate) fn cmd_cuts_words(program: &str) -> bool {
    cmd_internal(program) || ["rmdir", "rd"].iter().any(|n| program.eq_ignore_ascii_case(n))
}

/// Git Bash with `args`, for a call that will also get `envs`. `bin\bash.exe` is a launcher that sets a few variables
/// and starts `usr\bin\bash.exe`; doing that here saves a process. The launcher's own options (`--cd=`, `--no-cd`, ..), made
/// for shortcuts on the desktop, are not read here: Bash refuses them. `exact`: see `msys_quote`.
pub(super) fn git_bash<S: AsRef<std::ffi::OsStr> + AsRef<str>>(args: &[S], envs: &[(String, String)], exact: bool) -> Option<Command> {
    let launcher = resolve::git_bash()?;
    let root = launcher.parent()?.parent()?;
    let bash = root.join("usr").join("bin").join("bash.exe");
    // `envs` are laid over the variables set here. The launcher would work on them: a PATH of the call's own still gets
    // Git's folders in front.
    let theirs = |key: &str| resolve::LAUNCHER_VARS.iter().any(|v| v.eq_ignore_ascii_case(key));
    let direct = bash.is_file() && !envs.iter().any(|(key, _)| theirs(key));
    let mut c = Command::new(if direct { &bash } else { &launcher });
    add_args(&mut c, args, exact);
    prepare(&mut c);
    if direct {
        let path = c.get_envs().find(|(key, _)| *key == "PATH").and_then(|(_, path)| path.map(OsString::from));
        c.envs(resolve::git_launcher_env(root, &|key| if key == "PATH" { path.clone() } else { std::env::var_os(key) }));
    }
    apply_python_fast(&mut c);
    apply_node_cache(&mut c);
    apply_child_defaults(&mut c, false);
    Some(c)
}

/// Appends `args` so the program parses them back unchanged. `Command` quotes for the MSVC
/// runtime; an MSYS/Cygwin program reads its command line by other rules (`msys_quote`).
fn add_args<S: AsRef<str>>(c: &mut Command, args: &[S], exact: bool) {
    if args.iter().any(|a| msys_quote(a.as_ref(), exact).is_some()) && msys_runtime(Path::new(c.get_program())) {
        use std::os::windows::process::CommandExt;
        for a in args {
            match msys_quote(a.as_ref(), exact) {
                Some(q) => c.raw_arg(q),
                None => c.arg(a.as_ref()),
            };
        }
        return;
    }
    c.args(args.iter().map(AsRef::as_ref));
}

pub fn build_shell(command: &str, shell: &str) -> Result<Command, String> {
    build_shell_in(command, shell, None, &[])
}

/// `build_shell` for a command that will run in `cwd` (None: qx's own folder).
pub fn build_shell_in(command: &str, shell: &str, cwd: Option<&Path>, envs: &[(String, String)]) -> Result<Command, String> {
    match shell_for(command, shell) {
        "bash" => {
            // `ls | head` has no cmd.exe equivalent: bash is the only shell that runs it.
            git_bash(&["-c", slash_windows_paths(command, cwd).as_ref()], envs, true).ok_or_else(|| {
                "this line needs a POSIX utility (ls/cat/grep/head…), but Git Bash was not found; \
                 pass `program` + `args`, or install Git for Windows"
                    .to_string()
            })
        }
        "cmd" => {
            if command.trim_end().contains('\n') {
                return Err("cmd.exe runs only the first line of a multi-line command; use shell=powershell or one line".to_string());
            }
            // Who asks for cmd by name gets cmd's `^`.
            let by_name = ["cmd", "cmd.exe"].iter().any(|name| shell.trim().eq_ignore_ascii_case(name));
            let mut c = cmd_exe(&if by_name { command.into() } else { quote_carets(command) })?;
            prepare(&mut c);
            let windows_twin = segments(&Scan::of(command).code).iter().flat_map(|seg| seg.split('&')).any(|seg| {
                let words: Vec<String> = seg.split_whitespace().map(str::to_string).collect();
                // Any word: `if exist a.txt sort /r a.txt`.
                (0..words.len()).any(|i| windows_switches(&words[i], &words[i + 1..]) && !posix_flags(&words[i], &words[i + 1..], cwd))
            });
            if let Some(dir) = system32().filter(|_| windows_twin) {
                prepend_paths(&mut c, &[dir]);
            }
            apply_python_fast(&mut c);
            apply_node_cache(&mut c);
            apply_child_defaults(&mut c, false);
            Ok(c)
        }
        "powershell" => {
            // The prelude keeps piped output UTF-8 and drops progress-bar noise.
            // Own line, so parse errors point at the command, not the prelude.
            // -Command folds a failing native exit code to 1; hand the real one back. Only when
            // the last statement failed: `git diff --quiet; echo done` succeeds, as cold. And only
            // when no PowerShell error came after it: `cmd /c exit 7; Get-Item missing` is the cmdlet's 1.
            Ok(powershell(format!(
                "$ProgressPreference='SilentlyContinue';try{{[Console]::OutputEncoding=[Text.Encoding]::UTF8;$OutputEncoding=[Text.UTF8Encoding]::new($false)}}catch{{}};$qxe=$Error.Count\n{command}\n$qxok=$?;if(!$qxok){{if($LASTEXITCODE -and $Error.Count -eq $qxe){{exit $LASTEXITCODE}};exit 1}}"
            )))
        }
        // `shell_for` names nothing else.
        _ => Err("shell=none needs program+args".to_string()),
    }
}

/// The user's profile costs 300+ ms and changes output. `-NonInteractive` turns a prompt into an
/// error instead of a hang. Not `-EncodedCommand`: with captured output it writes errors as CLIXML.
pub(super) const PS_FLAGS: [&str; 4] = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"];

/// The one way qx starts powershell.exe, so a parked one (see `warm`) matches a cold one.
pub(super) fn powershell(script: String) -> Command {
    let mut c = Command::new("powershell.exe");
    c.args(PS_FLAGS).arg(script);
    prepare(&mut c);
    add_git_tools_last(&mut c);
    apply_python_fast(&mut c);
    apply_node_cache(&mut c);
    apply_child_defaults(&mut c, false);
    c
}

/// The script of `powershell [-NoProfile …] -Command <script>`, when nothing else is asked of that
/// PowerShell: qx then runs it as it runs any PowerShell line, on the parked host. Another switch
/// (`-ExecutionPolicy`, `-File`, `-Version`) or a script on stdin (`-`) needs a process of its own.
pub(super) fn powershell_script(program: &str, args: &[String]) -> Option<String> {
    if !["powershell", "powershell.exe"].iter().any(|n| program.eq_ignore_ascii_case(n))
        || std::env::var("QX_PS_PROFILE").ok().as_deref() == Some("1")
    {
        return None;
    }
    let is = |a: &str, names: &[&str]| names.iter().any(|n| a.eq_ignore_ascii_case(n));
    let at = args.iter().position(|a| !is(a, &["-NoProfile", "-nop", "-NoLogo", "-NonInteractive", "-noni"]))?;
    let script = args[at + 1..].join(" ");
    (is(&args[at], &["-Command", "-c"]) && !script.trim().is_empty() && script != "-").then_some(script)
}

/// The one way qx starts cmd.exe. The line goes in as raw command-line text: `Command`'s own
/// quoting turns inner quotes into `\"`, which cmd hands to node/python as literal backslashes.
/// `/s` plus the outer quotes make cmd strip exactly that outer pair, so a quoted
/// `"C:\Program Files\x.exe" "a b"` survives.
fn cmd_exe(line: &str) -> Result<Command, String> {
    cmd_fits(line)?;
    let mut c = Command::new("cmd.exe");
    use std::os::windows::process::CommandExt;
    c.raw_arg(format!("/d /s /c \"{line}\""));
    Ok(c)
}

/// An env prefix `npm::direct` cannot honour, so the command goes to real npm: it reads npm_*
/// settings from the process env, a `PATH=` would replace the PATH it builds (local bins first),
/// and the folders npm and pnpm find their config, cache and global installs in come from qx's
/// own env.
pub fn needs_real_npm(envs: &[(String, String)]) -> bool {
    const FOLDERS: [&str; 7] = ["HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "PREFIX", "XDG_CONFIG_HOME", "PATHEXT"];
    envs.iter().any(|(k, _)| {
        k.to_ascii_lowercase().starts_with("npm_") || k.eq_ignore_ascii_case("PATH") || FOLDERS.iter().any(|f| k.eq_ignore_ascii_case(f))
    })
}

/// Whether a line the planner declined must go to Bash even if `split_simple` can read it: it holds a
/// path, and only Bash knows its `/tmp`.
pub fn bash_places_paths(line: &str, shell: &str) -> bool {
    line.contains('/') && shell_for(line, shell) == "bash" && resolve::git_bash().is_some()
}
