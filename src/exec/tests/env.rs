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
fn a_bypassed_git_binary_gets_the_folders_of_its_git() {
    let root = std::env::temp_dir().join(format!("qx-git-dirs-{}", std::process::id()));
    let dirs = |file: &str| git_dirs_of(&Command::new(root.join(file)));
    let usr = root.join("usr").join("bin");
    let launcher = root.join("cmd").join("git.exe");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    for flavor in resolve::GIT_FLAVORS {
        let bin = root.join(flavor).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // A toolchain of MSYS2 is not Git's, with and without a Git package of its own.
        assert_eq!(dirs(&format!("{flavor}/bin/make.exe")), None);
        std::fs::write(bin.join("git.exe"), "x").unwrap();
        assert_eq!(dirs(&format!("{flavor}/bin/make.exe")), None);
        std::fs::write(&launcher, "x").unwrap();
        assert_eq!(dirs(&format!("{flavor}/bin/curl.exe")), Some([bin.clone(), usr.clone()]));
        // A PATH of the call's own comes after them for Git, and stays as it is for a tool in usr\bin.
        let path = |program: PathBuf| {
            let mut c = Command::new(program);
            apply_envs(&mut c, &[("Path".to_string(), "x".to_string())]);
            c.get_envs().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).and_then(|(_, v)| v.map(OsString::from))
        };
        assert_eq!(path(bin.join("git.exe")), Some(format!("{};{};x", bin.display(), usr.display()).into()));
        assert_eq!(path(usr.join("env.exe")), Some("x".into()));
        std::fs::remove_file(&launcher).unwrap();
    }
    std::fs::write(&launcher, "x").unwrap();
    // The coreutils fallback runs from usr\bin and needs the same PATH.
    assert_eq!(dirs("usr/bin/wc.exe"), Some([root.join("ucrt64").join("bin"), usr]));
    assert_eq!(dirs("bin/git.exe"), None);
    let _ = std::fs::remove_dir_all(&root);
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
