use super::*;

#[test]
fn every_folder_given_to_prepend_paths_reaches_the_front_in_order() {
    // Two separate calls used to rebuild PATH from the inherited one, so the first folder was lost.
    let mut c = Command::new("x");
    let (a, b) = (std::path::PathBuf::from(r"C:\qx-test\mingw64\bin"), std::path::PathBuf::from(r"C:\qx-test\usr\bin"));
    prepend_paths(&mut c, &[a.clone(), b.clone()]);
    let path = c.get_envs().find(|(k, _)| *k == "PATH").and_then(|(_, v)| v).expect("PATH set");
    let dirs: Vec<_> = std::env::split_paths(path).collect();
    assert_eq!(dirs[..2], [a.clone(), b]);
    // A folder that is also on the inherited PATH appears once, at the front.
    assert_eq!(dirs.iter().filter(|d| **d == a).count(), 1);
}

#[test]
fn child_environment_keeps_pathext_resolvable() {
    let cmd = build_command(
        "cmd",
        &["/c".to_string(), "where ping".to_string()],
    )
    .unwrap();
    let out = run_captured(cmd, Some(STARTS)).unwrap();
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert!(
        out.stdout.to_ascii_lowercase().contains("ping.exe"),
        "stdout: {}",
        out.stdout
    );
}

#[test]
fn a_bypassed_git_binary_gets_the_git_root_for_its_path() {
    let c = Command::new(r"C:\Program Files\Git\mingw64\bin\git.exe");
    assert_eq!(git_root(&c).as_deref(), Some(Path::new(r"C:\Program Files\Git")));
    assert!(git_root(&Command::new(r"C:\tools\bin\git.exe")).is_none());
    // The coreutils fallback runs from usr\bin and needs the same PATH prepend.
    let wc = Command::new(r"C:\Program Files\Git\usr\bin\wc.exe");
    assert_eq!(git_root(&wc).as_deref(), Some(Path::new(r"C:\Program Files\Git")));
}

#[test]
fn a_powershell_line_finds_gits_tools_and_hands_them_utf8() {
    if resolve::git_root_dir().is_none() {
        return;
    }
    let line = "$x = 'é1','b2','é3'; $x | grep -n 'é' | tail -n 1; (Get-Command sort).CommandType";
    let o = run_captured(build_shell(line, "auto").unwrap(), Some(STARTS)).unwrap();
    assert_eq!((o.code, o.stdout.replace("\r\n", "\n").as_str()), (0, "3:é3\nAlias\n"), "{}", o.stderr);
}

#[test]
fn a_path_prefix_decides_which_program_runs() {
    let a = scratch("rs1a");
    let b = scratch("rs1b");
    std::fs::write(a.join("qxrs1tool.cmd"), "@echo from-A\r\n").unwrap();
    std::fs::write(b.join("qxrs1tool.cmd"), "@echo from-B\r\n").unwrap();
    let run = |dir: &Path| {
        let env = [("PATH".to_string(), dir.to_string_lossy().into_owned())];
        let mut c = build_command_env("qxrs1tool", &[], None, &env).unwrap();
        apply_envs(&mut c, &env);
        String::from_utf8_lossy(&c.output().unwrap().stdout).trim().to_string()
    };
    assert_eq!(run(&a), "from-A");
    assert_eq!(run(&b), "from-B", "not cached from the first call");
    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}
