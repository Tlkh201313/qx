use super::*;

#[test]
fn parent_escape_without_cwd_reaches_the_real_target() {
    if !runs_on_the_system_drive() {
        println!("skip: not running from the system drive");
        return;
    }
    let up = "..\\".repeat(40) + "windows";
    let p = absolutize(&up, None);
    assert!(protected(&p, None).is_some(), "{}", p.display());
}

#[test]
fn expands_home_and_powershell_env() {
    let cwd = Path::new(r"C:\work\proj");
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", "~"]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", "$env:USERPROFILE"]), Some(cwd)).allowed());
}

#[test]
fn msys_paths_and_hidden_commands_are_judged() {
    for bad in [
        "rm -rf /c/Windows/System32 && echo x",
        "rm -rf /mnt/c/Windows",
        "rm -rf /c",
        "(rm -rf C:/)",
        "echo $(rm -rf C:/)",
        r#"echo "$(rm -rf C:/)""#,
        "echo `rm -rf C:/`",
        "{ rm -rf C:/; }",
        "if true; then rm -rf C:/; fi",
        r#"eval "rm -rf C:/""#,
        "time rm -rf C:/",
        "nice -n 5 rm -rf C:/",
        "ls | (rm -rf C:/)",
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", "."]), None).allowed(), "no cwd still means the cwd");
    assert_eq!(msys_to_windows("/c/Users/x"), r"C:\Users\x");
    assert_eq!(msys_to_windows("/cargo/x"), "/cargo/x");
    assert!(!denied("f(x) && (cd sub && cargo test)"));
}

#[test]
fn home_spellings_resolve_in_any_case() {
    assert!(denied("Remove-Item -Recurse -Force $home"));
    assert!(denied("Remove-Item -Recurse -Force $HOME"));
    assert!(denied("rm -rf $HOME"));
}

#[test]
fn a_cd_does_not_move_the_protection_off_the_workspace() {
    // cwd C:\work\proj: after `cd ..`, deleting the project by name is deleting the workspace.
    for bad in [
        "cd .. && rm -rf proj",
        "cd .. && rm -rf *",
        "pushd .. & rd /s /q proj",
        "Set-Location ..; Remove-Item -Recurse -Force proj",
        r"cd C:\ && rmdir /s /q work",
    ] {
        assert!(denied(bad), "{bad}");
    }
    for ok in ["cd sub && rm -rf build", "cd .. && rm -rf proj-old"] {
        assert!(!denied(ok), "{ok}");
    }
}

#[test]
fn a_relative_cwd_is_relative_to_qx_not_to_nothing() {
    if !runs_on_the_system_drive() {
        println!("skip: not running from the system drive");
        return;
    }
    // `cwd: "."` from a client must not turn `..\..\..\Windows` into a harmless relative `Windows`.
    let line = format!(r"rd /s /q {}Windows", r"..\".repeat(16));
    let with_dot = check_shell_mode(Mode::Safe, &line, Some(Path::new(".")));
    assert!(!with_dot.allowed(), "{}", with_dot.summary());
    let rm = check_mode(Mode::Safe, "rm", &c(&["-rf", &format!("{}Windows", "../".repeat(16))]), Some(Path::new(".")));
    assert!(!rm.allowed(), "{}", rm.summary());
}

/// `C:\PROGRA~1\new.bat` names a file under `C:\Program Files` even though the file does not exist
/// yet, so `canonicalize` cannot expand the short name of the whole path.
#[test]
fn short_name_of_a_new_file_is_still_protected() {
    use std::os::windows::process::CommandExt;
    let Some(pf) = std::env::var_os("ProgramFiles").map(|p| p.to_string_lossy().into_owned()) else {
        return;
    };
    let out = std::process::Command::new("cmd")
        .raw_arg(format!("/d /c for %I in (\"{pf}\") do @echo %~sI"))
        .output()
        .expect("cmd runs");
    let short = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if short.is_empty() || short.eq_ignore_ascii_case(&pf) {
        println!("skip: this volume has no 8.3 names");
        return;
    }
    let id = std::process::id();
    for bad in [
        format!(r"echo x > {short}\qx-new-{id}.bat"),
        format!(r"copy a.bat {short}\qx-new-dir-{id}\a.bat"),
        format!("rd /s /q {short}"),
    ] {
        assert!(denied(&bad), "{bad}");
    }
}

#[test]
fn tilde_user_is_the_home_directory() {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from) else {
        return;
    };
    let Some(name) = home.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    assert!(denied(&format!("rm -rf ~{name}")), "~{name}");
    assert!(denied(&format!("rm -rf ~{name}/")), "~{name}/");
    // No such user: bash keeps the word as a literal relative name.
    assert!(!denied("rm -rf ~qx-no-such-user-dir"));
}

#[test]
fn admin_shares_of_this_machine_are_local_paths() {
    let mut bad = vec![
        r"rm -rf \\localhost\C$\Windows".to_string(),
        r"rm -rf \\127.0.0.1\c$\Windows".into(),
        "rm -rf //localhost/C$/Windows".into(),
        r"rm -rf \\?\UNC\localhost\C$\Windows".into(),
        r"echo x > \\localhost\C$\Windows\x.bat".into(),
        r"rd /s /q \\.\C:\Windows".into(),
    ];
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        bad.push(format!(r"rm -rf \\{host}\C$\Windows"));
    }
    for b in &bad {
        assert!(denied(b), "{b}");
    }
    assert!(!denied(r"rm -rf \\fileserver\share\build"));
}

#[test]
fn cygwin_drive_paths_are_windows_paths() {
    for bad in ["rm -rf /proc/cygdrive/c/Windows", "rm -rf /cygdrive/c/Windows"] {
        assert!(denied(bad), "{bad}");
    }
}

#[test]
fn set_variables_braces_and_streams_are_expanded() {
    if std::env::var_os("LOCALAPPDATA").is_some() {
        let d = check_shell_mode(Mode::Safe, "rm -rf $LOCALAPPDATA/qx-x", Some(Path::new(r"C:\work\proj")));
        assert!(!d.summary().contains("cannot resolve"), "{}", d.summary());
    }
    for bad in [
        "rm -rf /c/{Windows,Users}",
        r"rd /s /q C:\Windows::$INDEX_ALLOCATION",
        r"rm -rf C:\Windows::$INDEX_ALLOCATION",
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied("rm -rf {build,dist}"));
}

#[test]
fn deleting_a_well_known_home_folder_is_denied() {
    for name in [".ssh", "Documents", "Desktop", "Downloads", "Pictures", "AppData", ".claude", ".cargo", ".config"] {
        assert!(denied(&format!("rm -rf ~/{name}")), "{name}");
    }
    assert!(!denied("rm -rf ~/Documents/old-notes"));
    assert!(!denied("rm -rf ~/.cargo/registry/cache"));
}

#[test]
fn the_item_of_a_pipeline_is_not_an_environment_variable() {
    std::env::set_var("_", r"C:\Windows\explorer.exe");
    all_warned("a variable qx cannot resolve", &["Get-ChildItem | ForEach-Object { Remove-Item $_ }"]);
}
