use super::*;

#[test]
fn splits_plain_commands() {
    let (p, a) = split_simple("git status --short").unwrap();
    assert_eq!(p, "git");
    assert_eq!(a, ["status", "--short"]);
    // `""` is an argument: `git config user.name ""` clears the value, it does not read it.
    assert_eq!(split_simple(r#"git config user.name """#).unwrap().1, ["config", "user.name", ""]);
    assert_eq!(split_simple(r#"grep "" f"#).unwrap().1, ["", "f"]);
    assert_eq!(split_simple(r#"echo a"" b"#).unwrap().1, ["a", "b"]);
}

#[test]
fn peels_plain_env_assignments_only() {
    let kv = |s: &str| peel_env(s).0;
    let (e, r) = peel_env("RUST_BACKTRACE=1 CI=true cargo test -- --x=1");
    assert_eq!(e, [("RUST_BACKTRACE".into(), "1".into()), ("CI".into(), "true".into())]);
    assert_eq!(r, "cargo test -- --x=1");
    assert_eq!(peel_env("A=\"x y\" B='z' make").0.len(), 2);
    assert_eq!(peel_env("A=\"x y\" B='z' make").1, "make");
    assert_eq!(kv("PYTHONPATH=C:\\src pytest")[0].1, "C:\\src");
    // left to the shell: expansion, operators, no command, not a name
    for s in ["A=$HOME ls", "A=%X% ls", "A=`x` ls", "A=1", "A=1 B=2", "1A=2 ls", "A=\"x\"y ls", "A=\"x ls", "A=*.rs ls", "git commit -m \"a=b\"", "npm test -- --x=1", "é=1 ls"] {
        let (e, r) = peel_env(s);
        assert!(e.is_empty() && r == s, "{s}");
    }
    assert_eq!(peel_env("A=é ls"), (vec![("A".into(), "é".into())], "ls"));
}

#[test]
fn rejects_shell_syntax() {
    assert!(split_simple("echo hi && echo bye").is_none());
    assert!(split_simple("cat x | tail -5").is_none());
    assert!(split_simple("ls *.rs").is_none());
    assert!(split_simple("diff config.{old,new}").is_none());
    assert!(split_simple("cd ..").is_none());
    assert!(split_simple("FOO=1 git status").is_none());
    assert!(split_simple("rm a\\ b").is_none());
    assert!(split_simple("echo 'single quoted'").is_none());
    assert!(split_simple("echo \"unclosed").is_none());
    assert!(split_simple("echo \"a $b\"").is_none());
    assert!(split_simple("echo \"a %b%\"").is_none());
}

#[test]
fn a_cmd_command_with_a_separator_is_not_split_here() {
    // Quoted or not: cmd reads its own quotes, and `del /q "a,"` is not `del a,`.
    let quoted = [r#"del /q "x,y""#, r#"rd /s /q "sub,""#, r#"move /y "a=" b"#];
    for line in ["del /q a.txt, b.txt", "type a,b", "DIR /b sub=tests", "rmdir /s /q sub,tests", "copy /b a+,,"].into_iter().chain(quoted) {
        assert!(split_simple(line).is_none(), "{line}");
    }
    assert_eq!(split_simple(r#"del /q "x y""#).unwrap().1, ["/q", "x y"]);
    assert_eq!(split_simple("git log --format=x,y").unwrap().1, ["log", "--format=x,y"]);
}

/// A double-quoted word is not shell syntax: both cmd and Git Bash strip the quotes,
/// so the line can still run without a shell (and reach an in-process built-in).
#[test]
fn double_quotes_group_one_word_without_a_shell() {
    let (p, a) = split_simple("grep -n \"fn main\" src\\main.rs").unwrap();
    assert_eq!(p, "grep");
    assert_eq!(a, ["-n", "fn main", "src\\main.rs"]);
    let (p, a) = split_simple("echo \"two  spaces\"").unwrap();
    assert_eq!((p.as_str(), a), ("echo", vec!["two  spaces".to_string()]));
}

#[test]
fn an_env_prefix_reaches_the_child_and_never_qx_itself() {
    let (envs, run) = peel_env("QX_TEST_PEEL=1 echo hi");
    assert_eq!((envs.len(), run), (1, "echo hi"));
    let mut c = Command::new("cmd.exe");
    apply_envs(&mut c, &envs);
    assert!(c.get_envs().any(|(k, v)| k == "QX_TEST_PEEL" && v.is_some_and(|v| v == "1")));
    assert!(std::env::var_os("QX_TEST_PEEL").is_none());
    assert!(needs_real_npm(&[("NPM_CONFIG_PREFIX".into(), "x".into())]));
    assert!(needs_real_npm(&[("Path".into(), r"C:\tools".into())]));
    // npm's own folders, which qx would otherwise read from its own env.
    for k in ["HOME", "localappdata", "APPDATA", "PREFIX"] {
        assert!(needs_real_npm(&[(k.into(), r"C:\x".into())]), "{k}");
    }
    assert!(!needs_real_npm(&envs));
}

#[test]
fn a_path_prefix_may_hold_semicolons() {
    let (e, r) = peel_env(r"PATH=C:\a;C:\b tool x");
    assert_eq!(e, vec![("PATH".to_string(), r"C:\a;C:\b".to_string())]);
    assert_eq!(r, "tool x");
    // Any other name keeps `;` for the shell: `A=1;tool` is two statements.
    assert_eq!(peel_env("A=1;tool").0.len(), 0);
}

#[test]
fn an_env_prefix_reaches_only_the_first_command_of_a_chain() {
    if resolve::git_bash().is_none() {
        return;
    }
    let line = "QX_E6=one printenv QX_E6 && printenv QX_E6 || echo none";
    let (e, r) = peel_env(line);
    assert!(e.is_empty() && r == line, "a chained line stays whole for bash");
    let out = build_shell(r, "auto").unwrap().output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"), "one\nnone\n");
    // One command: still peeled, as before.
    assert_eq!(peel_env("A=1 echo x").0.len(), 1);
}
