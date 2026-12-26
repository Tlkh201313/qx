use super::*;

#[test]
fn bash_as_a_program_gets_its_arguments_back_unchanged() {
    if resolve::git_bash().is_none() {
        return;
    }
    let args: Vec<String> = ["-c", "printf %s \"$1\"", "_", "a \"b\" c"].map(String::from).to_vec();
    let o = run_captured(build_command("bash", &args).unwrap(), Some(STARTS)).unwrap();
    assert_eq!(o.stdout, "a \"b\" c", "stderr: {}", o.stderr);
    // A pattern in a drive path is still expanded, the script's name too; in a Bash line it is text.
    let d = scratch("bash-args");
    for (f, text) in [("tool.sh", "echo \"${@##*/}\""), ("a.txt", ""), ("b.txt", "")] {
        std::fs::write(d.join(f), text).unwrap();
    }
    for (script, bash_line, want) in [("t*.sh", false, "a.txt b.txt\n"), ("tool.sh", true, "*.txt\n")] {
        let args = [script, "*.txt"].map(|f| d.join(f).to_string_lossy().replace('\\', "/"));
        let o = run_captured(build_command_in("bash", &args, None, &[], bash_line).unwrap(), Some(STARTS)).unwrap();
        assert_eq!(o.stdout, want, "stderr: {}", o.stderr);
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_caret_that_is_text_reaches_the_program_through_cmd() {
    for (line, want) in [
        ("cd /d d && git show HEAD^", r#"cd /d d && git show "HEAD^""#),
        ("(git log ^main HEAD^2>nul) & x", r#"(git log "^main" "HEAD^2">nul) & x"#),
        (r#"git show "a b^c" HEAD^ |find "^""#, r#"git show "a b^c" "HEAD^" |find "^""#),
        // A quoted part of the word, and a `\` at its end.
        (r#"git show HEAD^:"my file" "HEAD"^"#, r#"git show "HEAD^:my file" "HEAD^""#),
        (r"rg ^fn\s\w+\( a^b\ c", r#"rg "^fn\s\w+\\"( "a^b\\" c"#),
        // cmd's own commands.
        ("cd /d d && echo 2^10 a^|b & git show HEAD^", r#"cd /d d && echo 2^^10 a^|b & git show "HEAD^""#),
        ("call git show HEAD^", "call git show HEAD^^"),
        ("if a^b==ab git show HEAD^", r#"if a^b==ab git show "HEAD^""#),
        // cmd's own escape, and nothing to do.
        ("git show HEAD^ a^&b^c", r#"git show "HEAD^" a^&b^c"#),
        (r#"find "^x" f"#, r#"find "^x" f"#),
    ] {
        assert_eq!(quote_carets(line), want);
    }
    // Git refuses a branch name with a `^` in it: exit 1. `cd /d` leaves the line to cmd.exe.
    let code = |line: &str, shell: &str| run_shell(line, shell, &[], &None, None).unwrap().code;
    assert_eq!(code("cd /d . && git check-ref-format refs/heads/x^", "auto"), 1);
    let in_a_pipe = "(git check-ref-format refs/heads/x^ && echo ok) | findstr ok";
    assert_eq!((code(in_a_pipe, "auto"), code(in_a_pipe, "cmd")), (1, 0));
    assert_eq!(code("git check-ref-format refs/heads/x^", "cmd"), 0);
}

#[test]
fn percent_in_a_cmd_arg_cannot_expand_a_variable() {
    assert_eq!(cmd_quote("%PATH%"), "%^PATH%^");
    assert_eq!(cmd_quote("a b"), "\"a b\"");
    assert_eq!(cmd_quote(""), "\"\"");
}

#[test]
fn msys_tools_get_their_arguments_back_unchanged() {
    // The caller's own pattern in a drive path is the tool's to expand; in a Bash line it is text.
    for a in ["C:/x/*.txt", r"C:\x/?.txt", "C:/x/{a,b}.txt", "C:/x/[ab].txt"] {
        assert!(msys_quote(a, false).is_none() && msys_quote(a, true).is_some(), "{a}");
    }
    let msys_quote = |a| msys_quote(a, false);
    assert_eq!(msys_quote("abc"), None);
    assert_eq!(msys_quote(r"\d+"), None);
    // A sed script that starts like a drive letter is still globbed by MSYS: quote it.
    assert_eq!(msys_quote("s:a{2}:b:").as_deref(), Some(r#""s:a{2}:b:""#));
    // Inside quotes MSYS takes `\\` for `\`, in a drive path too.
    assert_eq!(msys_quote(r"C:\a b").as_deref(), Some(r#""C:\\a b""#));
    assert_eq!(msys_quote(r#""n"\|x"#).as_deref(), Some(r#""\"n\"\\|x""#));
    let printf = Path::new(r"C:\Program Files\Git\usr\bin\printf.exe");
    if !printf.is_file() {
        return; // no Git for Windows here
    }
    let args = ["[%s]\\n", "a{2}", "don't", "f*.txt", "@x", r"a\\b c", r#""n"\|x"#, "~y", "(z)", "C:/x/[ab]{c}", "C:/don't", r"C:\a [b]\"];
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = build_command_in(&printf.to_string_lossy(), &args, None, &[], true).unwrap().output().unwrap();
    let want: String = args[1..].iter().map(|a| format!("[{a}]\n")).collect();
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
    // The line itself is such an argument, also one that starts with a drive path and holds a `*`.
    for line in [r"printf '%s\n' a\\b", r"C:/no-such-qx* || printf '%s\n' a\\b"] {
        let out = build_shell(line, "bash").unwrap().output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a\\b\n", "{line}");
    }
}

#[test]
fn windows_paths_get_forward_slashes_before_bash() {
    let d = scratch("slash-dirs");
    std::fs::create_dir_all(d.join("out")).unwrap();
    std::fs::create_dir_all(d.join("logs")).unwrap();
    let s = |l: &str| slash_windows_paths(l, Some(&d)).into_owned();
    // The five shapes that lost their backslashes under Git Bash.
    assert_eq!(s(r".\cache"), "./cache");
    assert_eq!(s(r"rm -rf .\cache 2>/dev/null"), "rm -rf ./cache 2>/dev/null");
    assert_eq!(s(r"rm -f C:\w\logs\*.tmp"), "rm -f C:/w/logs/*.tmp");
    assert_eq!(s(r"rm -rf out\*"), "rm -rf out/*");
    assert_eq!(s(r"rm -rf .\cache\*"), "rm -rf ./cache/*");
    assert_eq!(s(r"cat C:\Users\U\Cargo.toml | head -3"), "cat C:/Users/U/Cargo.toml | head -3");
    assert_eq!(s(r"cat sub\a.txt | head -1"), "cat sub/a.txt | head -1");
    assert_eq!(s(r"head -1 sub\a.txt; echo done"), "head -1 sub/a.txt; echo done");
    assert_eq!(s(r"grep -c o sub\a.txt || echo none"), "grep -c o sub/a.txt || echo none");
    assert_eq!(s(r"wc -l C:\w\src\*.rs"), "wc -l C:/w/src/*.rs");
    assert_eq!(s(r"ls C:\w\*.tmp"), "ls C:/w/*.tmp");
    assert_eq!(s(r"grep -c name C:\w\Cargo.toml > out.txt"), "grep -c name C:/w/Cargo.toml > out.txt");
    assert_eq!(s(r"ls ..\..\x"), "ls ../../x");
    // A word that starts `.\`, `..\` or `X:\` is a path even when it also holds a `/`.
    assert_eq!(s(r"rm -f .\cache/k.txt"), "rm -f ./cache/k.txt");
    assert_eq!(s(r"ls ..\a/b\c"), "ls ../a/b/c");
    // `\*` after a folder that exists is a path; after anything else it is an escape.
    assert_eq!(s(r"ls logs\*.tmp"), "ls logs/*.tmp");
    assert_eq!(s(r"ls out\.git"), "ls out/.git");
    // Quoted text and real escapes are the user's and stay.
    for same in [
        r"printf '%s\n' a\\b",
        r#"echo "C:\Users\x""#,
        r"echo 'C:\Users\x'",
        r"echo a\ b",
        r"echo \$HOME",
        r#"echo \"q\""#,
        r"echo \n",
        r"find . -name foo\* | head",
        r"echo a\* | cat",
        r"echo a\.b | cat",
        r"ls f\[1\].txt",
        r"grep -rn x --include=a\*",
        "sed s/a\\.b/x/ f",
        "cat <<EOF\nC:\\a\\b\nEOF",
        r"echo $'a\nb'",
        "ls",
    ] {
        assert_eq!(s(same), same, "{same}");
    }
    assert!(matches!(slash_windows_paths("ls -la", None), std::borrow::Cow::Borrowed(_)));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_windows_path_in_a_bash_line_reaches_the_right_file() {
    if resolve::git_bash().is_none() {
        return; // no Git for Windows here
    }
    let d = std::env::temp_dir().join(format!("qx-slash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".cache")).unwrap();
    std::fs::create_dir_all(d.join("cache")).unwrap();
    std::fs::write(d.join(".cache").join("x.txt"), "x").unwrap();
    std::fs::write(d.join("cache").join("y.txt"), "y").unwrap();
    let mut c = build_shell(r"rm -rf .\cache 2>/dev/null; cat cache\y.txt | head -1", "bash").unwrap();
    let out = c.current_dir(&d).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "", "cache is gone, so cat finds nothing");
    assert!(d.join(".cache").join("x.txt").is_file(), ".cache must survive `rm .\\cache`");
    assert!(!d.join("cache").exists(), "`rm -rf .\\cache` removes ./cache");
    // A path that mixes both separators is still the path, not a sibling named `.cache`.
    std::fs::create_dir_all(d.join("cache")).unwrap();
    std::fs::write(d.join("cache").join("k.txt"), "k").unwrap();
    std::fs::write(d.join(".cache").join("k.txt"), "k").unwrap();
    let mut c = build_shell(r"rm -f .\cache/k.txt", "bash").unwrap();
    c.current_dir(&d).output().unwrap();
    assert!(!d.join("cache").join("k.txt").exists(), "`rm .\\cache/k.txt` removes cache/k.txt");
    assert!(d.join(".cache").join("k.txt").is_file(), "and leaves .cache/k.txt");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cmd_shim_refuses_a_newline_in_an_argument() {
    let shim = Target::Shim(PathBuf::from("x.cmd"));
    let args = ["line1\nline2".to_string(), "--dry-run".to_string()];
    let err = command_for("x.cmd", shim, &args, &[], false).expect_err("must refuse, cmd.exe would cut the line");
    assert!(err.contains("newline"), "{err}");
}

#[test]
fn every_cmd_route_refuses_a_line_cmd_would_cut() {
    let long = "x".repeat(9000);
    let shim = Target::Shim(PathBuf::from("x.cmd"));
    assert!(command_for("x.cmd", shim, std::slice::from_ref(&long), &[], false).is_err(), ".cmd shim");
    assert!(build_command("cmd", &["/c".to_string(), format!("echo {long}")]).is_err(), "cmd /c");
    assert!(build_command("dir", &["/b".to_string(), long]).is_err(), "cmd internal");
}

#[test]
fn an_at_sign_argument_is_quoted_for_powershell() {
    assert_eq!(ps_quote("@types"), "'@types'");
    assert_eq!(ps_quote("@args"), "'@args'");
    assert_eq!(ps_quote("a@b.com"), "a@b.com");
}

#[test]
fn cmd_c_with_separate_arguments_still_expands_variables() {
    let args = ["/c".to_string(), "echo".to_string(), "%QX_C_ARG%".to_string()];
    let mut c = build_command("cmd", &args).unwrap();
    c.env("QX_C_ARG", "expanded");
    let o = run_captured(c, Some(STARTS)).unwrap();
    assert_eq!(o.stdout.trim(), "expanded", "stderr: {}", o.stderr);
}

#[test]
fn cmd_quote_neutralises_a_bare_quote() {
    // An odd `"` flips cmd's quote state, and the `&` after it runs as a second command.
    assert_eq!(cmd_quote("a\"b"), "\"a\"\"b\"");
    assert_eq!(cmd_quote("plain"), "plain");
    assert_eq!(cmd_quote("a b"), "\"a b\"");
}

#[test]
fn a_bare_quote_in_an_argument_cannot_start_a_second_command() {
    let args = ["/b".to_string(), "a\"b".to_string(), "c&echo PWNED".to_string()];
    let o = run_captured(build_command("dir", &args).unwrap(), Some(STARTS)).unwrap();
    assert!(
        !o.stdout.contains("PWNED") && !o.stderr.contains("PWNED"),
        "the second command ran: stdout={:?} stderr={:?}",
        o.stdout,
        o.stderr
    );
}

#[test]
fn cmd_c_receives_its_text_unmangled() {
    let args = ["/c".to_string(), "echo \"a b\"".to_string()];
    let o = run_captured(build_command("cmd", &args).unwrap(), Some(STARTS)).unwrap();
    assert_eq!(o.stdout.trim(), "\"a b\"", "stderr: {}", o.stderr);
}
