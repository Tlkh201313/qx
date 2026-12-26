use super::*;

#[test]
fn a_named_powershell_runs_its_script_once_and_as_written() {
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        run_captured(build_command("powershell", &args).unwrap(), Some(STARTS)).unwrap()
    };
    let o = run(&["-NoProfile", "-Command", "1..3 | ForEach-Object { $_ + 1 }"]);
    assert_eq!((o.code, o.stdout.replace("\r\n", "\n").as_str()), (0, "2\n3\n4\n"), "{}", o.stderr);
    // Its words are joined, and a failing program's exit code comes back.
    assert_eq!(run(&["-c", "cmd", "/c", "exit 7"]).code, 7);
    // Anything else asked of that process keeps a process of its own.
    for own in [&["-NoProfile", "-File", "x.ps1"][..], &["-ExecutionPolicy", "Bypass", "-Command", "1"], &["-Command", "-"], &["-NoProfile"]] {
        let args: Vec<String> = own.iter().map(|a| a.to_string()).collect();
        assert_eq!(powershell_script("powershell", &args), None, "{own:?}");
    }
}

#[test]
fn runs_a_cmdlet_given_as_program_through_powershell() {
    let c = build_command_at("Get-ChildItem", &["src".into(), "a b".into()], None).unwrap();
    assert!(c
        .get_program()
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("powershell"));
    let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args[args.len() - 2], "-Command");
    assert!(args.last().unwrap().contains("\nGet-ChildItem src 'a b'\n"));
    assert_eq!(ps_quote("-Path"), "-Path");
    assert_eq!(ps_quote("a b"), "'a b'");
    assert_eq!(ps_quote("it's"), "'it''s'");
    // A normal executable is not hijacked by the cmdlet rule.
    let git = build_command_at("git", &["status".into()], None).unwrap();
    assert!(!git
        .get_program()
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("powershell"));
}

/// `find src -name x` and `sort -n` mean the POSIX tools; System32 ships unrelated
/// programs under both names, so a `-flag` has to pick Git's binary.
#[test]
fn posix_switches_pick_git_tools_over_the_windows_twins() {
    let Some(find) = resolve::git_coreutil("find") else {
        return;
    };
    let args: Vec<String> = ["src", "-name", "*.rs"].iter().map(|s| s.to_string()).collect();
    let c = build_command_at("find", &args, None).unwrap();
    assert_eq!(Path::new(c.get_program()), find);
    let c = build_command_at("sort", &["-n".to_string(), "x.txt".to_string()], None).unwrap();
    let prog = c.get_program().to_string_lossy().to_lowercase();
    assert!(prog.contains("usr\\bin\\sort.exe"), "{prog}");
    // Without a POSIX switch the PATH winner stays the winner.
    // Under Git Bash, Git's `usr\bin` is itself ahead of System32 on PATH.
    let c = build_command_at("sort", &["x.txt".to_string()], None).unwrap();
    assert_eq!(Some(Path::new(c.get_program())), resolve::find_on_path("sort").as_deref());
}

#[test]
fn bash_without_its_launcher_sees_what_the_launcher_sets() {
    let Some(launcher) = resolve::git_bash() else { return };
    let vars = |mut c: Command, envs: &[(String, String)]| {
        apply_envs(&mut c, envs);
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut vars: Vec<String> = text.lines().filter(|l| !l.starts_with("_=")).map(str::to_string).collect();
        vars.sort();
        vars
    };
    for (envs, direct) in [
        (vec![], true),
        (vec![("PLINK_PROTOCOL", "x"), ("A", "b")], true),
        (vec![("Path", r"C:\Windows")], false),
        (vec![("HOME", r"C:\qx-none"), ("MSYSTEM", "MSYS")], false),
    ] {
        let envs: Vec<(String, String)> = envs.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
        let ours = git_bash(&["-c", "env"], &envs, true).unwrap();
        assert_eq!(Path::new(ours.get_program()) != launcher, direct, "{envs:?}");
        let mut theirs = Command::new(&launcher);
        theirs.args(["-c", "env"]);
        prepare(&mut theirs);
        apply_python_fast(&mut theirs);
        apply_node_cache(&mut theirs);
        apply_child_defaults(&mut theirs, false);
        assert_eq!(vars(ours, &envs), vars(theirs, &envs), "{envs:?}");
    }
}

#[test]
fn not_found_names_the_builtin_limit() {
    // A declined built-in is not a typo: say which built-in declined and where qx looked.
    let wc = not_found("wc");
    assert!(wc.contains("qx built-in"), "{wc}");
    assert!(wc.contains("usr\\bin"), "{wc}");
    assert_eq!(not_found("zzz-nope"), "command not found: zzz-nope");
}

#[test]
fn cmd_internals_run_through_cmd_not_as_missing_programs() {
    assert!(cmd_internal("DIR") && cmd_internal("del") && !cmd_internal("ls"));
    assert!(build_command_at("qx-no-such-program", &[], None).is_err());
    let c = build_command_at("dir", &["/b".to_string()], None).unwrap();
    assert!(c.get_program().to_string_lossy().eq_ignore_ascii_case("cmd.exe"));
}

#[test]
fn a_program_called_with_an_argument_list_gets_it_as_typed() {
    let args = ["-c", "print(__import__('sys').argv[1:])", "/c/Windows/x", "/c"].map(String::from);
    let o = run_captured(build_command("python", &args).unwrap(), None).unwrap();
    assert_eq!(o.stdout.trim(), "['/c/Windows/x', '/c']");
}

#[test]
fn find_with_a_string_and_a_file_stays_find_exe_even_if_a_folder_has_that_name() {
    let d = scratch("find-route");
    std::fs::create_dir_all(d.join("err")).unwrap();
    std::fs::write(d.join("l.txt"), "x").unwrap();
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(!posix_flags("find", &a(&["err", "l.txt"]), Some(&d)), "find \"err\" l.txt searches the file");
    assert!(posix_flags("find", &a(&["err"]), Some(&d)), "find err walks the folder");
    assert!(posix_flags("find", &a(&["err", "err"]), Some(&d)), "two folders are a walk");
    assert!(posix_flags("find", &a(&["err", "-name", "x"]), Some(&d)));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn timeout_n_cmd_runs_cmd_under_a_deadline() {
    if resolve::git_coreutil("timeout").is_none() {
        return; // no Git for Windows here
    }
    let args = ["30".to_string(), "git".to_string(), "--version".to_string()];
    let out = build_command("timeout", &args).unwrap().output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("git version"), "{out:?}");
    // Windows' own `timeout 1` / `timeout /t 1` still go to timeout.exe.
    assert!(!posix_flags("timeout", &["1".to_string()], None));
    assert!(!posix_flags("timeout", &["/t".to_string(), "1".to_string()], None));
    assert!(!posix_flags("timeout", &["5".to_string(), "/nobreak".to_string()], None));
}

#[test]
fn windows_switches_pick_the_windows_tool_even_when_gits_come_first_on_path() {
    let d = scratch("wintwin");
    std::fs::write(d.join("s.txt"), "a\r\nb\r\n").unwrap();
    let out = |mut c: Command| {
        let o = c.current_dir(&d).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).split_whitespace().collect::<Vec<_>>().join(" "))
    };
    // The PATH is checked too: the output alone is right wherever System32 already comes first.
    let front = |line: &str| {
        let c = build_shell_in(line, "cmd", Some(&d), &[]).unwrap();
        let path = c.get_envs().find(|(k, _)| *k == "PATH").and_then(|(_, v)| v).unwrap().to_owned();
        std::env::split_paths(&path).next().unwrap()
    };
    for line in ["find /c /v \"\" s.txt", "type s.txt | find.exe /C \"a\"", "if exist s.txt sort /r s.txt", "echo a & timeout /t 1"] {
        assert_eq!(Some(front(line)), system32(), "{line}");
    }
    assert_eq!(front("find . -name /c"), resolve::path_dirs()[0]);
    let args = ["/r".to_string(), "s.txt".to_string()];
    let c = build_command_env("sort", &args, Some(&d), &[]).unwrap();
    assert_eq!(Some(PathBuf::from(c.get_program())), system32().map(|s| s.join("sort.exe")));
    assert_eq!(out(build_command_env("sort", &args, Some(&d), &[]).unwrap()), (Some(0), "b a".to_string()));
    for line in ["sort /r s.txt", "type s.txt | sort /R", "echo b& sort /r s.txt >o.txt& find /v \"b\" o.txt >nul& type s.txt|find \"a\""] {
        let (code, text) = out(build_shell_in(line, "cmd", Some(&d), &[]).unwrap());
        assert_eq!((code, text.starts_with('b')), (Some(0), true), "{line}: {text}");
    }
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(!windows_switches("find", &a(&["/c/tmp", "x"])) && !windows_switches("grep", &a(&["/c"])));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rmdir_with_a_slash_flag_goes_to_cmd() {
    let d = scratch("rmdir");
    std::fs::create_dir_all(d.join("t3").join("deep")).unwrap();
    std::fs::write(d.join("t3").join("deep").join("f.txt"), "x").unwrap();
    let args = ["/s".to_string(), "/q".to_string(), "t3".to_string()];
    let out = build_command_env("rmdir", &args, Some(&d), &[]).unwrap().current_dir(&d).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!d.join("t3").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn find_with_only_a_directory_is_posix_find() {
    let d = scratch("findd");
    std::fs::create_dir_all(d.join("logs")).unwrap();
    std::fs::write(d.join("logs").join("a.log"), "x").unwrap();
    if resolve::git_coreutil("find").is_none() {
        return;
    }
    let out = build_command_env("find", &["logs".to_string()], Some(&d), &[]).unwrap().current_dir(&d).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("a.log"), "{out:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn powershell_hands_back_the_real_exit_code() {
    for (cmd, want) in [
        ("cmd /c exit 7", 7),
        ("Get-Item C:\\qx-no-such-zz -ErrorAction Stop", 1),
        ("Write-Output ok", 0),
        // A native failure earlier in the script is not the script's status.
        ("cmd /c exit 7; Write-Output ok", 0),
        // Nor is it once a cmdlet failed after it.
        ("cmd /c exit 7; Get-Item C:\\qx-no-such-zz", 1),
    ] {
        let o = run_captured(build_shell(cmd, "powershell").unwrap(), Some(STARTS)).unwrap();
        assert_eq!(o.code, want, "{cmd}");
        assert!(!o.stderr.contains("CLIXML"), "{cmd}: errors must stay plain text: {}", o.stderr);
    }
}

/// Git looks through every Windows locale for the user's unless `LC_CTYPE` names one. A call that matches no
/// pattern against text is handed one.
#[test]
fn git_is_handed_a_locale_only_where_no_pattern_reads_it() {
    if resolve::git_root_dir().is_none() || ["LC_ALL", "LC_CTYPE", "LANG", "QX_GIT_LOCALE"].iter().any(|n| std::env::var_os(n).is_some()) {
        return;
    }
    let git = |line: &str, envs: &[(String, String)], bash_line: bool| {
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        let c = build_command_in("git", &args, None, envs, bash_line).unwrap();
        c.get_envs().find(|(k, _)| *k == "LC_CTYPE").and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    };
    let want = resolve::locale_folds_alike().then(|| "C.UTF-8".to_string());
    for line in [
        "status --short", "-C x status --short", "--no-pager log --oneline -5", "-c core.quotepath=off ls-files",
        "diff --stat", "diff --cached --name-only HEAD~1", "log -n 5 --format=%h -- :/src", "show HEAD:src/main.rs",
        "log --oneline C:/src", "show -s --format=%B HEAD", "show --stat HEAD", "rev-parse --show-toplevel", "merge-base main HEAD",
    ] {
        for bash_line in [false, true] {
            assert_eq!(git(line, &[], bash_line), want, "{line}");
        }
    }
    // A commit, an alias, and whatever searches text or prints a patch, whose hunk headers come from a pattern.
    for line in [
        "commit -m x", "push", "st", "grep -i x", "blame a.txt", "diff", "diff HEAD~1", "diff --stat -p", "show HEAD",
        "show HEAD:a.txt HEAD", "show C:/r/a.txt", "show :(top)a.txt", "log -p -1", "log --oneline -Gfix", "log --grep=fix", "log -L1,2:a.txt",
        "log --oneline :/fix", "log --oneline HEAD~3..:/fix",
        "rev-list ^:/fix HEAD", "rev-parse HEAD^{/fix}", "for-each-ref --contains=:/fix", "cat-file --batch", "cat-file -t -- HEAD^{/fix}", "status -v", "status --verbose", "--version",
    ] {
        assert_eq!(git(line, &[], false), None, "{line}");
    }
    // The user's own choice stands, and so does the switch.
    for (name, value) in [("LANG", "C"), ("Lc_All", "C"), ("LC_CTYPE", "C"), ("QX_GIT_LOCALE", "off")] {
        assert_eq!(git("status", &[(name.into(), value.into())], false), None, "{name}={value}");
    }
    // An npm script's step is built before the call's own `LANG=C` is known.
    let step = command_for("git", resolve::resolve("git", None), &["status".to_string()], &[], false).unwrap();
    assert!(!step.get_envs().any(|(k, _)| k == "LC_CTYPE"));
}

/// Asks the installed Git: names that differ in one byte of 0x80 to 0xBF, the only ones two valid names of one
/// length can pair without case.
#[test]
fn git_pairs_the_same_names_without_case_under_the_locale_it_is_handed() {
    if resolve::git_root_dir().is_none() || !resolve::locale_folds_alike() {
        return;
    }
    let d = scratch("git-fold");
    let git = |args: &[String], locale: Option<&str>| {
        let mut c = Command::new(resolve::git_exe());
        c.arg("-C").arg(&d).args(args);
        for name in ["LC_ALL", "LC_CTYPE", "LANG"] {
            c.env_remove(name);
        }
        c.envs(locale.map(|l| ("LC_CTYPE", l)));
        let o = c.output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    };
    let words = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
    let names: Vec<String> = (0x4E80..0x4EC0).map(|c| char::from_u32(c).unwrap().to_string()).collect();
    git(&words("init -q"), None);
    let mut add = words("update-index --add");
    for n in &names {
        add.extend(["--cacheinfo".to_string(), format!("100644,{},{n}", "1".repeat(40))]);
    }
    git(&add, None);
    for sixteen in names.chunks(16) {
        let mut ask = words("ls-files -z --");
        ask.extend(sixteen.iter().map(|n| format!(":(icase){n}")));
        let (own, given) = (git(&ask, None), git(&ask, Some("C.UTF-8")));
        assert!(own.len() >= 16 * 4, "every name asked for is listed");
        assert_eq!(own, given);
    }
    let _ = std::fs::remove_dir_all(&d);
}
