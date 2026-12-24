use super::*;

#[test]
fn guard_disable_attempts_are_blocked() {
    let cwd = Path::new(r"C:\work\proj");
    assert!(!check_mode(
        Mode::Safe,
        "env",
        &c(&["QX_GUARD=off", "qx", "rm", "-rf", "/"]),
        Some(cwd)
    )
    .allowed());
    assert!(
        !check_shell_mode(Mode::Safe, "set QX_GUARD=off && qx rm -rf /", Some(cwd)).allowed()
    );
}

#[test]
fn qx_switches_cannot_be_assigned() {
    for bad in [
        "QX_REDACT=off echo hi",
        "QX_ALLOW_FORCE_PUSH=1 git push origin main",
        "QX_GUARD=off ls",
        "export QX_GUARD=off",
        "setx QX_REDACT off",
        r#"$env:QX_GUARD = "off""#,
        "env qx_allow_roots=C:/ ls",
    ] {
        assert!(denied(bad), "{bad}");
    }
    let d = check_shell_mode(Mode::Safe, "git push --force", None);
    assert!(d.summary().contains("force push") && !d.summary().contains("QX_"), "{}", d.summary());
    assert!(!denied("grep -rn QX_GUARD=off README.md"));
    assert!(!denied("git commit -m 'document QX_REDACT=off'"));
}

fn env_level(pairs: &[(&str, &str)]) -> Level {
    let v: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    check_env(&v).level
}

#[test]
fn the_environment_of_a_call_cannot_switch_qx_off() {
    for name in ["QX_GUARD", "qx_guard", "QX_REDACT", "QX_ALLOW_OUTSIDE"] {
        assert_eq!(env_level(&[(name, "off")]), Level::Deny, "{name}");
    }
    // Ordinary variables stay open.
    assert_eq!(env_level(&[("RUST_LOG", "debug"), ("CI", "1")]), Level::Allow);
}

#[test]
fn environment_variables_that_run_code_are_warned_about_but_routine_ones_are_not() {
    assert_eq!(env_level(&[("GIT_SSH_COMMAND", "ssh -i key")]), Level::Warn);
    assert_eq!(env_level(&[("NODE_OPTIONS", "--require ./x.js")]), Level::Warn);
    assert_eq!(env_level(&[("NODE_OPTIONS", "-r ./x.js")]), Level::Warn);
    assert_eq!(env_level(&[("NODE_OPTIONS", "--max-old-space-size=4096")]), Level::Allow);
}

#[test]
fn code_running_env_assignments_are_caught_in_all_shell_forms() {
    for warn in [
        "cd sub && GIT_SSH_COMMAND=calc git status",
        "env GIT_SSH_COMMAND=calc git status",
        "env -u FOO GIT_CONFIG_PARAMETERS='core.sshCommand=calc' git status",
        "env NPM_CONFIG_SCRIPT_SHELL=powershell npm test",
        r#"env -S "FOO=1 GIT_SSH_COMMAND=calc git status""#,
        r#"env NODE_OPTIONS="--require ./x.js" node a.js"#,
        "env NODE_OPTIONS='-r ./x.js' node a.js",
        "export GIT_SSH_COMMAND=calc; git status",
        "declare -x GIT_SSH_COMMAND=calc; git status",
        "typeset -x GIT_SSH_COMMAND=calc; git status",
        "set GIT_SSH_COMMAND=calc && git status",
        "set NODE_OPTIONS=-r ./x.js && node a.js",
        "setx GIT_SSH_COMMAND calc",
        r#"setx /M NODE_OPTIONS "--require ./x.js""#,
        "$env:GIT_SSH_COMMAND = 'calc'; git status",
        "$env:GIT_SSH_COMMAND='calc'; git status",
        "${env:GIT_SSH_COMMAND} = 'calc'; git status",
        "$env:NODE_OPTIONS = '-r ./x.js'; node a.js",
        "$x = '--require ./x.js'; $env:NODE_OPTIONS = $x; node a.js",
    ] {
        assert_eq!(level(warn), Level::Warn, "Safe mode expected Warn for: {warn}");
        assert_eq!(
            check_shell_mode(Mode::Strict, warn, Some(Path::new(r"C:\work\proj"))).level,
            Level::Deny,
            "Strict mode expected Deny for: {warn}"
        );
    }
    for bad in [
        r#"env -S "FOO=1 QX_GUARD=off ls""#,
        "env -u QX_GUARD ls",
        "declare -x QX_GUARD=off",
        "setx /M QX_REDACT off",
    ] {
        assert_eq!(level(bad), Level::Deny, "expected Deny for: {bad}");
    }
    for safe in [
        r#"env NODE_OPTIONS="--max-old-space-size=4096" node a.js"#,
        r#"setx NODE_OPTIONS "--max-old-space-size=4096""#,
        "$env:NODE_OPTIONS = '--max-old-space-size=4096'; node a.js",
        "env -u GIT_SSH_COMMAND git status",
        "env grep -rn GIT_SSH_COMMAND=x README.md",
        r#"env git commit -m "GIT_SSH_COMMAND=x""#,
        "export RUST_LOG=debug; cargo test",
        "grep -rn GIT_SSH_COMMAND=x README.md",
        "git commit -m 'GIT_SSH_COMMAND=x'",
        "echo $env:GIT_SSH_COMMAND",
        "set GIT_SSH_COMMAND",
        "set -- GIT_SSH_COMMAND=x",
    ] {
        assert_eq!(level(safe), Level::Allow, "expected Allow for: {safe}");
    }
}
