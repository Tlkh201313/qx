use super::*;

#[test]
fn launchers_find_and_moves_are_judged_by_their_payload() {
    let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
    let run = |prog: &str, args: &str| check_mode(Mode::Safe, prog, &v(args), None);
    for (prog, args) in [
        ("sudo", "rm -rf /"),
        ("sudo", "-u root rm -rf /"),
        // Windows sudo raises a UAC prompt, whatever it runs.
        ("sudo", "ls"),
        ("wsl", "-d Ubuntu -e rm -rf /"),
        ("wsl", "--unregister Ubuntu"),
        ("command", "rm -rf /"),
        ("find", "/ -delete"),
        ("find", r"C:\ -name x -exec rm -rf {} +"),
        ("rm", r"-rf C:\*"),
        ("mv", r"C:\Windows C:\old"),
        ("rm", r"-rf C:\Users"),
    ] {
        assert!(!run(prog, args).allowed(), "{prog} {args}");
    }
    for (prog, args) in [
        ("command", "-v rm"),
        ("wsl", "--list"),
        ("find", ". -name *.pyc -delete"),
        ("find", ". -name *.rs"),
        ("mv", "a.txt ."),
    ] {
        assert!(run(prog, args).allowed(), "{prog} {args}");
    }
    assert!(run("find", ". -name x -delete").level == Level::Warn);
}

#[test]
fn elevation_requests_are_blocked() {
    let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
    let run = |prog: &str, args: &str| check_mode(Mode::Safe, prog, &v(args), None);
    for (prog, args) in [
        ("start-process", "-Verb RunAs -FilePath powershell"),
        ("Start-Process", "powershell -Verb runas"),
        ("runas", "/user:Administrator cmd"),
        ("gsudo", "cmd"),
    ] {
        assert!(!run(prog, args).allowed(), "{prog} {args}");
    }
    for line in [
        "powershell -Command \"Start-Process powershell -Verb RunAs\"",
        "Start-Process -Verb RunAs cmd",
        "1..3 | ForEach-Object { Start-Process powershell -Verb RunAs }",
    ] {
        assert!(!check_shell_mode(Mode::Safe, line, None).allowed(), "{line}");
    }
    // Starting a normal process is not elevation, and neither is a message about it.
    assert!(run("start-process", "notepad.exe").allowed());
    assert!(check_shell_mode(Mode::Safe, r#"git commit -m "guard: deny Start-Process -Verb RunAs""#, None).allowed());
}

#[test]
fn invoke_expression_is_denied_as_program_too() {
    let payload = vec!["Remove-Item -Recurse -Force $env:USERPROFILE".to_string()];
    assert!(!check_mode(Mode::Safe, "Invoke-Expression", &payload, None).allowed());
}

#[test]
fn looks_inside_shell_wrappers() {
    let cwd = Path::new(r"C:\work\proj");
    assert!(!check_mode(Mode::Safe, "cmd", &c(&["/c", "rd", "/s", "/q", r"C:\"]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "powershell", &c(&["-Command", "Remove-Item -Recurse -Force C:\\Windows"]), Some(cwd)).allowed());
    assert!(check_mode(Mode::Safe, "cmd", &c(&["/c", "git", "status"]), Some(cwd)).allowed());
}

#[test]
fn unwraps_transparent_launchers() {
    let cwd = Path::new(r"C:\work\proj");
    for (p, a) in [
        ("env", vec!["rm", "-rf", "/"]),
        ("xargs", vec!["rm", "-rf", "/"]),
        ("timeout", vec!["5", "rm", "-rf", "/"]),
    ] {
        let args: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        assert!(!check_mode(Mode::Safe, p, &args, Some(cwd)).allowed(), "{p}");
    }
}

#[test]
fn program_word_is_expanded_before_it_is_judged() {
    for bad in [
        r"%ComSpec% /c rd /s /q C:\",
        r"& $env:ComSpec /c rd /s /q C:\",
        r"$env:ComSpec /c rd /s /q C:\",
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied(r"%ComSpec% /c echo hi"));
}

#[test]
fn powershell_spellings_are_judged() {
    for bad in [
        r"Remove-Item -Recurse -Force $Env:USERPROFILE",
        r"Remove-Item -Recurse -Force ${env:USERPROFILE}",
        r"powershell Remove-Item -Recurse -Force C:/Windows",
        r"powershell -NoProfile -ExecutionPolicy Bypass Remove-Item -Recurse -Force C:/Windows",
        "powershell -e AAAA",
        "powershell -ec AAAA",
        "pwsh -enc AAAA",
        r"Remove-Item -Recurse -Force HKLM:\SOFTWARE\Microsoft",
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied("powershell -NoProfile -Command Get-Date"));
    assert!(!denied("powershell -ExecutionPolicy Bypass Get-Date"));
}

#[test]
fn alternate_readings_do_not_multiply_the_work_per_nesting_level() {
    // Each level is judged under up to four readings and recurses into its `$(..)`: without a
    // shared work budget that is 2^depth (18 levels took seconds, 24 would take hours).
    let nested = "echo $(".repeat(18) + "echo 'a'" + &")".repeat(18);
    within(Duration::from_millis(500), || check_shell_mode(Mode::Safe, &nested, None));
}

#[test]
fn start_process_with_a_single_string_argument_list_is_peeled() {
    for bad in [
        r#"Start-Process cmd -ArgumentList "/c rd /s /q C:\Windows""#,
        r#"Start-Process cmd -ArgumentList '/c rd /s /q C:\Windows'"#,
        r#"saps cmd "/c rd /s /q C:\Windows""#,
        r#"saps "-FilePath" cmd "/c rd /s /q C:\Windows""#,
        r#"Start-Process "-FilePath" cmd '-ArgumentList' "/c rd /s /q C:\Windows""#,
        r#"Start-Process powershell -ArgumentList "-Command Remove-Item -Recurse -Force C:\Windows""#,
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied(r#"Start-Process notepad -ArgumentList "notes.txt""#));
}

#[test]
fn a_cmd_c_payload_keeps_quotes_around_spaced_arguments() {
    let proj = Some(Path::new(r"C:\work\proj"));
    let d = check_mode(Mode::Safe, "cmd", &c(&["/c", "rd", "/s", "/q", r"C:\Program Files"]), proj);
    assert!(!d.allowed(), "{}", d.summary());
    assert!(denied(r#"cmd /c rd /s /q "C:\Program Files""#));
    assert!(!denied(r#"cmd /c echo "a b""#));
}

#[test]
fn launchers_start_sudo_options_and_xargs_files_are_peeled() {
    for bad in [
        r"cmd /c start /b cmd /c rd /s /q C:\Windows",
        "sudo --user root rm -rf /",
        r#"Start-Process cmd -ArgumentList '/c','rd /s /q C:\Windows'"#,
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert_eq!(innermost(&c(&["xargs", "-a", "files.txt", "rm", "-rf"])).0, "rm");
    assert!(!denied("start notepad") && !denied("Start-Process notepad"));
}

#[test]
fn deep_nesting_is_judged_without_overflowing_the_stack() {
    // Too deep to judge is not allowed, and must not abort the server.
    let wrappers = "sudo ".repeat(20_000) + "ls";
    assert!(!check_shell_mode(Mode::Safe, &wrappers, None).allowed());
    let env_wrappers = "env ".repeat(20_000) + "ls";
    assert!(!check_shell_mode(Mode::Safe, &env_wrappers, None).allowed());
    let nested = "echo $(".repeat(5_000) + "ls" + &")".repeat(5_000);
    assert!(!check_shell_mode(Mode::Safe, &nested, None).allowed());
    // Ordinary depth is fine.
    assert!(!denied("env env ls"));
}

#[test]
fn windows_sudo_is_an_elevation_request() {
    // Windows 11's sudo.exe raises a UAC prompt an agent cannot answer.
    assert!(denied("sudo winget install x"));
    assert!(denied("sudo --inline cmd /c echo"));
}

#[test]
fn start_switches_after_the_title_and_quoted_angle_brackets_hide_nothing() {
    for bad in [
        r#"start "x" /b cmd /c rd /s /q C:\Windows"#,
        r#"start /min "x" /wait /b cmd /c rd /s /q C:\Windows"#,
        r#"echo "<b>" > C:\Windows\x.txt"#,
        r#"echo "<b>" > "C:\Windows\x.txt""#,
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied(r#"echo "<b>" > index.html"#));
}

#[test]
fn every_spelling_of_encoded_command_is_refused() {
    for bad in ["powershell /enc SQBFAFgA", "pwsh --encodedcommand SQBFAFgA", "powershell \u{2013}e SQBFAFgA", "powershell -EncodedCommand SQBFAFgA"] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied("powershell -ExecutionPolicy Bypass -File build.ps1"));
}

#[test]
fn a_titled_start_cannot_hide_its_payload() {
    for bad in [r#"start "x" cmd /c rd /s /q C:\Windows"#, r#"cmd /c start "x" rd /s /q %USERPROFILE%"#] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied(r#"start "dev server" npm run dev"#));
}

#[test]
fn launchers_and_quoting_tricks_still_reach_the_command() {
    for bad in [
        "stdbuf -o0 rm -rf /c/Windows",
        "stdbuf -o 0 rm -rf /c/Windows",
        "winpty rm -rf /c/Windows",
        "setsid -f rm -rf /c/Windows",
        r#"env -S "rm -rf /c/Windows""#,
        "busybox rm -rf /c/Windows",
        "builtin command rm -rf /c/Windows",
        r"r\m -rf /c/Windows",
        "$'rm' -rf /c/Windows",
        "alias x='rm -rf /c/Windows'; x",
        "f(){ rm -rf /c/Windows; }; f",
        r#"f(){ rm -rf "$@"; }; f /c/Windows"#,
        r#"function f { rm -rf $args }; f C:\Windows"#,
        r#"d() { rm -rf "$1"; }; d /c/Windows"#,
        r#"env -u X -S "rm -rf /c/Windows""#,
        r#"env --unset=X -S "rm -rf /c/Windows""#,
    ] {
        assert!(denied(bad), "{bad}");
    }
    for ok in [
        r"bin\tool --version",
        "alias ll='ls -la'",
        "git commit -S -m x",
        r#"f(){ echo "$@"; }; f hi"#,
        r#"clean() { rm -rf "$1"; }; clean build"#,
        "env -u X ls",
        "${HOME:-x}",
    ] {
        assert!(!denied(ok), "{ok}");
    }
}

#[test]
fn dash_and_ksh_payloads_are_judged() {
    assert!(denied("/bin/dash -c 'rm -rf /'"));
    assert!(denied("ksh -c 'rm -rf /'"));
}

#[test]
fn env_argv0_value_is_not_the_program() {
    assert!(denied("env --argv0 fake rm -rf /"));
    assert!(denied("env -a fake rm -rf /"));
}

#[test]
fn gnu_time_option_values_are_not_the_program() {
    assert!(denied("/usr/bin/time -o qx-time.log rm -rf /"));
    assert!(denied("/usr/bin/time --format %e rm -rf /"));
}

/// The outer shell reads `\$` as `$` and `\"` as `"`: judge the script the inner one gets.
#[test]
fn a_nested_script_is_judged_with_its_escapes_undone() {
    for (line, want) in [
        (r#"powershell -NoProfile -Command "Remove-Item -Recurse -Force $env:USERPROFILE""#, Level::Deny),
        (r#"powershell -NoProfile -Command "Remove-Item -Recurse -Force \$env:USERPROFILE""#, Level::Deny),
        (r#"bash -c "rm -rf \$HOME""#, Level::Deny),
        (r#"bash -c "rm -rf \"\$HOME\"""#, Level::Deny),
        (r#"bash -c "rm -rf \"$HOME\"""#, Level::Deny),
        (r#"bash -c "rm -rf \"/c/Program Files\"""#, Level::Deny),
        (r#"bash -c "cd /tmp && rm -rf \"/c/Windows\"""#, Level::Deny),
        (r#"powershell -NoProfile -Command "Remove-Item -Recurse -Force \"C:\Program Files\"""#, Level::Deny),
        (r#"cmd /c "rd /s /q \"C:\Program Files\"""#, Level::Deny),
        (r#"git commit -m "never run \"rm -rf /\" here""#, Level::Allow),
        (r#"echo "a \"b; c\" d" && ls "C:\my dir\" "C:\Windows\""#, Level::Allow),
        (r#"powershell -NoProfile -Command "Get-Process | Where-Object { \$_.Name -eq 'x' }""#, Level::Allow),
        (r#"bash -c "echo \$HOME""#, Level::Allow),
    ] {
        for shell in ["auto", "bash"] {
            let d = check_shell(line, shell, None);
            assert_eq!(d.level, want, "{shell}: {line}: {}", d.summary());
        }
    }
}
