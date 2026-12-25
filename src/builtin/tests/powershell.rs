use super::*;

#[test]
fn powershell_cmdlets_run_as_their_posix_twins() {
    let (n, a) = ps_cmdlet("get-content", &["-Path".into(), "f.txt".into(), "-TotalCount".into(), "3".into()]).unwrap();
    assert_eq!((n, a), ("head", vec!["-n".to_string(), "3".into(), "f.txt".into()]));
    assert_eq!(ps_cmdlet("get-content", &["f".into()]).unwrap().0, "cat");
    assert!(ps_cmdlet("get-content", &["f".into(), "-Encoding".into(), "UTF8".into()]).is_none());
    assert_eq!(ps_cmdlet("start-sleep", &["-Milliseconds".into(), "500".into()]).unwrap().1, vec!["0.5".to_string()]);
    assert!(ps_cmdlet("start-sleep", &["-Foo".into()]).is_none());
    let here = Path::new(".");
    assert_eq!(try_exec("Test-Path", &["Cargo.toml".into()], Some(here), &[]).unwrap().stdout, "True\n");
    assert_eq!(try_exec("test-path", &["nope".into(), "-PathType".into(), "Leaf".into()], Some(here), &[]).unwrap().stdout, "False\n");
    // Provider paths belong to the real PowerShell.
    for (p, a) in [("test-path", "env:PATH"), ("ls", "env:"), ("cat", "HKCU:\\Software"), ("Get-Content", "env:PATH")] {
        assert!(try_exec(p, &[a.into()], Some(here), &[]).is_none(), "{p} {a}");
    }
    assert!(try_exec("ls", &[here.to_string_lossy().into_owned()], Some(here), &[]).is_some());
    assert_eq!(try_exec("Write-Output", &["a".into(), "b".into()], None, &[]).unwrap().stdout, "a\nb\n");
    assert!(try_exec("Write-Host", &["-NoNewline".into(), "a".into()], None, &[]).is_none());
}

#[test]
fn remove_item_cmdlet_matches_powershell_semantics_in_process() {
    let d = scratch("ps-remove-item");
    let run_ri = |prog: &str, args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_exec(prog, &a, Some(&d), &[])
    };
    for (name, prog, args) in [
        ("a.txt", "Remove-Item", vec!["a.txt"]),
        ("b.txt", "ri", vec!["-Path", "b.txt"]),
        ("c.txt", "Remove-Item", vec!["-LiteralPath", "c.txt"]),
    ] {
        fs::write(d.join(name), "x\n").unwrap();
        let o = run_ri(prog, &args).expect(name);
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty() && !d.join(name).exists(), "{name}");
    }
    let ro = d.join("ro.txt");
    fs::write(&ro, "ro\n").unwrap();
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();
    let o = run_ri("Remove-Item", &["-Force", "ro.txt"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!ro.exists());

    let miss = run_ri("Remove-Item", &["-Force", "missing.txt"]).unwrap();
    assert_eq!(miss.code, 1);
    assert!(!miss.stderr.is_empty());

    for ea in ["-ErrorAction", "-ea"] {
        for act in ["SilentlyContinue", "Ignore"] {
            let o = run_ri("Remove-Item", &["-Recurse", "-Force", ea, act, "missing_dir"]).unwrap();
            assert_eq!(o.code, 0, "{}", o.stderr);
            assert!(o.stdout.is_empty() && o.stderr.is_empty());
        }
    }

    let nested = d.join("tree").join("sub");
    fs::create_dir_all(&nested).unwrap();
    let nro = nested.join("deep.txt");
    fs::write(&nro, "deep\n").unwrap();
    let mut perms = fs::metadata(&nro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&nro, perms).unwrap();
    let o = run_ri("Remove-Item", &["-Recurse", "-Force", "tree"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!d.join("tree").exists());

    let empty_dir = d.join("empty_dir");
    fs::create_dir(&empty_dir).unwrap();
    let o = run_ri("Remove-Item", &["empty_dir"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!empty_dir.exists());

    let nonempty = d.join("nonempty");
    fs::create_dir(&nonempty).unwrap();
    fs::write(nonempty.join("f.txt"), "1").unwrap();
    assert!(run_ri("Remove-Item", &["nonempty"]).is_none());

    for decline in [
        vec!["-WhatIf", "a.txt"],
        vec!["-Confirm", "a.txt"],
        vec!["-Include", "*.txt", "."],
        vec!["*.tmp"],
        vec!["[a].txt"],
        vec!["a.txt,b.txt"],
        vec!["env:PATH"],
        vec![r"HKCU:\Software"],
        vec!["-ErrorAction", "Stop", "missing.txt"],
    ] {
        assert!(run_ri("Remove-Item", &decline).is_none(), "expected None for {decline:?}");
    }

    let dot = run_ri("Remove-Item", &["."]).unwrap();
    assert_eq!(dot.code, 1);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn copy_item_cmdlet_matches_powershell_semantics_in_process() {
    let d = scratch("ps-copy-item");
    let run_ci = |prog: &str, args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_exec(prog, &a, Some(&d), &[])
    };
    let src = d.join("a.txt");
    fs::write(&src, "hello\n").unwrap();

    for (dst_name, prog, args) in [
        ("b.txt", "Copy-Item", vec!["a.txt", "b.txt"]),
        ("c.txt", "cpi", vec!["-Path", "a.txt", "-Destination", "c.txt"]),
        ("d.txt", "Copy-Item", vec!["-LiteralPath", "a.txt", "-Dest", "d.txt"]),
        ("e.txt", "Copy-Item", vec!["-Destination", "e.txt", "a.txt"]),
        ("f.txt", "Copy-Item", vec!["-Path:a.txt", "-Destination:f.txt"]),
    ] {
        let o = run_ci(prog, &args).expect(dst_name);
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty());
        assert_eq!(fs::read_to_string(d.join(dst_name)).unwrap(), "hello\n");
    }

    // Overwrites existing writable destination without -Force.
    let wr = d.join("writable.txt");
    fs::write(&wr, "old\n").unwrap();
    let o = run_ci("Copy-Item", &["a.txt", "writable.txt"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read_to_string(&wr).unwrap(), "hello\n");

    // Refuses read-only destination without -Force; succeeds with -Force.
    let ro = d.join("ro.txt");
    fs::write(&ro, "old-ro\n").unwrap();
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();
    let fail_ro = run_ci("Copy-Item", &["a.txt", "ro.txt"]).unwrap();
    assert_eq!(fail_ro.code, 1);
    assert_eq!(fs::read_to_string(&ro).unwrap(), "old-ro\n");
    let ok_ro = run_ci("Copy-Item", &["-Force", "a.txt", "ro.txt"]).unwrap();
    assert_eq!(ok_ro.code, 0, "{}", ok_ro.stderr);
    assert!(ok_ro.stdout.is_empty());
    assert_eq!(fs::read_to_string(&ro).unwrap(), "hello\n");

    // File copied into existing directory keeps source file name.
    let sub = d.join("sub");
    fs::create_dir(&sub).unwrap();
    let o = run_ci("Copy-Item", &["a.txt", "sub"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read_to_string(sub.join("a.txt")).unwrap(), "hello\n");

    // Missing source fails by default, succeeds quietly on SilentlyContinue / Ignore.
    let miss = run_ci("Copy-Item", &["missing.txt", "out.txt"]).unwrap();
    assert_eq!(miss.code, 1);
    assert!(!miss.stderr.is_empty());
    for ea in [
        vec!["-ErrorAction", "SilentlyContinue", "missing.txt", "out.txt"],
        vec!["-ea", "Ignore", "missing.txt", "out.txt"],
        vec!["-ea:SilentlyContinue", "missing.txt", "out.txt"],
    ] {
        let o = run_ci("Copy-Item", &ea).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty() && o.stderr.is_empty());
    }

    // Recursive directory copies: new dest vs existing dest, plus -Force over read-only tree file.
    let nested = d.join("tree").join("sub");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("deep.txt"), "new-tree\n").unwrap();
    let o = run_ci("Copy-Item", &["-Recurse", "tree", "dst_new"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read_to_string(d.join("dst_new").join("sub").join("deep.txt")).unwrap(), "new-tree\n");

    let existing = d.join("existing_dir");
    fs::create_dir(&existing).unwrap();
    let o = run_ci("Copy-Item", &["-Recurse", "tree", "existing_dir"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    let copied_deep = existing.join("tree").join("sub").join("deep.txt");
    assert_eq!(fs::read_to_string(&copied_deep).unwrap(), "new-tree\n");

    clear_readonly(&copied_deep);
    fs::write(&copied_deep, "stale-ro\n").unwrap();
    let mut perms = fs::metadata(&copied_deep).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&copied_deep, perms).unwrap();
    let o = run_ci("Copy-Item", &["-Recurse", "-Force", "tree", "existing_dir"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read_to_string(&copied_deep).unwrap(), "new-tree\n");

    // Self-copy and missing parent refuse cleanly.
    assert_eq!(run_ci("Copy-Item", &["a.txt", "a.txt"]).unwrap().code, 1);
    assert_eq!(run_ci("Copy-Item", &["-Recurse", "tree", "tree/inside"]).unwrap().code, 1);
    assert_eq!(run_ci("Copy-Item", &["-Force", "a.txt", "nodir/x.txt"]).unwrap().code, 1);

    for decline in [
        vec!["tree", "dst_norec"],
        vec!["a.txt"],
        vec!["-PassThru", "a.txt", "b.txt"],
        vec!["-WhatIf", "a.txt", "b.txt"],
        vec!["-Confirm", "a.txt", "b.txt"],
        vec!["-Filter", "*.txt", "tree", "dst"],
        vec!["-Include", "*.txt", "tree", "dst"],
        vec!["-ErrorAction", "Stop", "missing.txt", "b.txt"],
        vec!["*.txt", "dst"],
        vec!["[a].txt", "dst"],
        vec!["a.txt,b.txt", "dst"],
        vec!["env:PATH", "dst"],
        vec!["-Path:env:PATH", "dst"],
        vec![r"HKCU:\Software", "dst"],
        vec!["-Recurse", ".", "dst"],
        vec!["-Path:/tmp/a", "dst"],
    ] {
        assert!(run_ci("Copy-Item", &decline).is_none(), "expected None for {decline:?}");
    }

    clear_readonly(&ro);
    clear_readonly(&copied_deep);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn move_item_cmdlet_matches_powershell_semantics_in_process() {
    let d = scratch("ps-move-item");
    let run_mi = |prog: &str, args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_exec(prog, &a, Some(&d), &[])
    };
    fs::write(d.join("a.txt"), "hello-mv\n").unwrap();

    for (from, to, prog, args) in [
        ("a.txt", "b.txt", "Move-Item", vec!["a.txt", "b.txt"]),
        ("b.txt", "c.txt", "mi", vec!["-Path", "b.txt", "-Destination", "c.txt"]),
        ("c.txt", "d.txt", "Move-Item", vec!["-LiteralPath", "c.txt", "-Dest", "d.txt"]),
        ("d.txt", "e.txt", "Move-Item", vec!["-Destination", "e.txt", "d.txt"]),
        ("e.txt", "f.txt", "Move-Item", vec!["-Path:e.txt", "-Destination:f.txt"]),
    ] {
        let o = run_mi(prog, &args).expect(to);
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty());
        assert!(!d.join(from).exists(), "{from} should be gone");
        assert_eq!(fs::read_to_string(d.join(to)).unwrap(), "hello-mv\n");
    }

    // Refuses to overwrite existing writable destination unless -Force is set.
    fs::write(d.join("a1.txt"), "new-a1\n").unwrap();
    fs::write(d.join("b1.txt"), "old-b1\n").unwrap();
    let deny_wr = run_mi("Move-Item", &["a1.txt", "b1.txt"]).unwrap();
    assert_eq!(deny_wr.code, 1);
    assert!(d.join("a1.txt").exists());
    assert_eq!(fs::read_to_string(d.join("b1.txt")).unwrap(), "old-b1\n");
    let ok_wr = run_mi("Move-Item", &["-Force", "a1.txt", "b1.txt"]).unwrap();
    assert_eq!(ok_wr.code, 0, "{}", ok_wr.stderr);
    assert!(ok_wr.stdout.is_empty() && !d.join("a1.txt").exists());
    assert_eq!(fs::read_to_string(d.join("b1.txt")).unwrap(), "new-a1\n");

    // Refuses read-only destination without -Force; succeeds with -Force.
    fs::write(d.join("a2.txt"), "new-a2\n").unwrap();
    let ro = d.join("ro.txt");
    fs::write(&ro, "old-ro\n").unwrap();
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();
    let deny_ro = run_mi("Move-Item", &["a2.txt", "ro.txt"]).unwrap();
    assert_eq!(deny_ro.code, 1);
    assert!(d.join("a2.txt").exists());
    assert_eq!(fs::read_to_string(&ro).unwrap(), "old-ro\n");
    let ok_ro = run_mi("Move-Item", &["-Force", "a2.txt", "ro.txt"]).unwrap();
    assert_eq!(ok_ro.code, 0, "{}", ok_ro.stderr);
    assert!(ok_ro.stdout.is_empty() && !d.join("a2.txt").exists());
    assert_eq!(fs::read_to_string(&ro).unwrap(), "new-a2\n");

    // Case-rename succeeds without -Force.
    fs::write(d.join("Foo.txt"), "case\n").unwrap();
    let o = run_mi("Move-Item", &["Foo.txt", "foo.txt"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read_to_string(d.join("foo.txt")).unwrap(), "case\n");

    // File into existing directory.
    let sub = d.join("sub");
    fs::create_dir(&sub).unwrap();
    let o = run_mi("Move-Item", &["f.txt", "sub"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!d.join("f.txt").exists());
    assert_eq!(fs::read_to_string(sub.join("f.txt")).unwrap(), "hello-mv\n");

    // Directory to new path and into existing directory, plus self-move refusal.
    let nested = d.join("tree").join("sub");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("deep.txt"), "tree-mv\n").unwrap();
    let o = run_mi("Move-Item", &["tree", "moved_tree"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!d.join("tree").exists());
    assert_eq!(fs::read_to_string(d.join("moved_tree").join("sub").join("deep.txt")).unwrap(), "tree-mv\n");

    let existing = d.join("existing_dir");
    fs::create_dir(&existing).unwrap();
    let o = run_mi("Move-Item", &["moved_tree", "existing_dir"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!d.join("moved_tree").exists());
    assert_eq!(
        fs::read_to_string(existing.join("moved_tree").join("sub").join("deep.txt")).unwrap(),
        "tree-mv\n"
    );
    assert_eq!(run_mi("Move-Item", &["existing_dir", "existing_dir/inside"]).unwrap().code, 1);

    // Missing parent fails even with -Force; missing source obeys -ErrorAction.
    fs::write(d.join("keep.txt"), "k\n").unwrap();
    assert_eq!(run_mi("Move-Item", &["-Force", "keep.txt", "nodir/x.txt"]).unwrap().code, 1);
    assert!(d.join("keep.txt").exists());
    // Onto a file named as a folder PowerShell answers: it refuses a name ending in a slash, -Force or not,
    // and decides `\.` itself. A rename here would replace the file.
    fs::write(d.join("under"), "u\n").unwrap();
    fs::create_dir(d.join("folder")).unwrap();
    for args in [&["keep.txt", r"under\"][..], &["-Force", "keep.txt", "under/"], &["-Force", "folder", r"under\"], &["-Force", "keep.txt", r"under\."]] {
        assert!(run_mi("Move-Item", args).is_none(), "{args:?}");
        assert_eq!(fs::read_to_string(d.join("under")).unwrap(), "u\n", "{args:?}");
        assert!(d.join("folder").is_dir(), "{args:?}");
        assert_eq!(fs::read_to_string(d.join("keep.txt")).unwrap(), "k\n", "{args:?}");
    }
    let miss = run_mi("Move-Item", &["missing.txt", "out.txt"]).unwrap();
    assert_eq!(miss.code, 1);
    assert!(!miss.stderr.is_empty());
    for ea in [
        vec!["-ErrorAction", "SilentlyContinue", "missing.txt", "out.txt"],
        vec!["-ea", "Ignore", "missing.txt", "out.txt"],
        vec!["-ea:SilentlyContinue", "missing.txt", "out.txt"],
    ] {
        let o = run_mi("Move-Item", &ea).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty() && o.stderr.is_empty());
    }

    for decline in [
        vec!["a.txt"],
        vec!["-PassThru", "a.txt", "b.txt"],
        vec!["-WhatIf", "a.txt", "b.txt"],
        vec!["-Confirm", "a.txt", "b.txt"],
        vec!["-Recurse", "a.txt", "b.txt"],
        vec!["-Filter", "*.txt", "a.txt", "b.txt"],
        vec!["-Include", "*.txt", "a.txt", "b.txt"],
        vec!["-ErrorAction", "Stop", "missing.txt", "b.txt"],
        vec!["*.txt", "dst"],
        vec!["[a].txt", "dst"],
        vec!["a.txt,b.txt", "dst"],
        vec!["env:PATH", "dst"],
        vec!["-Path:env:PATH", "dst"],
        vec![r"HKCU:\Software", "dst"],
        vec![".", "dst"],
        vec!["-Path:/tmp/a", "dst"],
    ] {
        assert!(run_mi("Move-Item", &decline).is_none(), "expected None for {decline:?}");
    }

    clear_readonly(&ro);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn rename_item_cmdlet_matches_powershell_semantics_in_process() {
    let d = scratch("ps-rename-item");
    let run_rni = |prog: &str, args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_exec(prog, &a, Some(&d), &[])
    };
    fs::write(d.join("a.txt"), "hello-rni\n").unwrap();

    for (from, to, prog, args) in [
        ("a.txt", "b.txt", "Rename-Item", vec!["a.txt", "b.txt"]),
        ("b.txt", "c.txt", "rni", vec!["-Path", "b.txt", "-NewName", "c.txt"]),
        ("c.txt", "d.txt", "Rename-Item", vec!["-LiteralPath", "c.txt", "-NewName", "d.txt"]),
        ("d.txt", "e.txt", "Rename-Item", vec!["-NewName", "e.txt", "d.txt"]),
        ("e.txt", "f.txt", "Rename-Item", vec!["-Path:e.txt", "-NewName:f.txt"]),
    ] {
        let o = run_rni(prog, &args).expect(to);
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty());
        assert!(!d.join(from).exists(), "{from} should be gone");
        assert_eq!(fs::read_to_string(d.join(to)).unwrap(), "hello-rni\n");
    }

    // In-place rename inside a subdirectory updates only the basename inside that folder.
    let sub = d.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("in.txt"), "sub-rni\n").unwrap();
    let o = run_rni("Rename-Item", &["sub/in.txt", "out.txt"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!sub.join("in.txt").exists() && !d.join("out.txt").exists());
    assert_eq!(fs::read_to_string(sub.join("out.txt")).unwrap(), "sub-rni\n");

    // Read-only files rename without -Force.
    let ro = d.join("ro.txt");
    fs::write(&ro, "ro-rni\n").unwrap();
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();
    let o = run_rni("Rename-Item", &["ro.txt", "ro2.txt"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!ro.exists());
    assert_eq!(fs::read_to_string(d.join("ro2.txt")).unwrap(), "ro-rni\n");

    // Directory rename succeeds cleanly.
    let d1 = d.join("d1");
    fs::create_dir(&d1).unwrap();
    fs::write(d1.join("nested.txt"), "dir-rni\n").unwrap();
    let o = run_rni("Rename-Item", &["d1", "d2"]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(!d1.exists());
    assert_eq!(fs::read_to_string(d.join("d2").join("nested.txt")).unwrap(), "dir-rni\n");

    // Case-rename and same-name rename succeed.
    fs::write(d.join("Foo.txt"), "case-rni\n").unwrap();
    assert_eq!(run_rni("Rename-Item", &["Foo.txt", "foo.txt"]).unwrap().code, 0);
    assert_eq!(run_rni("Rename-Item", &["foo.txt", "foo.txt"]).unwrap().code, 0);
    assert_eq!(fs::read_to_string(d.join("foo.txt")).unwrap(), "case-rni\n");

    // Distinct existing destination refuses EVEN with -Force.
    fs::write(d.join("ex.txt"), "keep-ex\n").unwrap();
    for args in [vec!["f.txt", "ex.txt"], vec!["-Force", "f.txt", "ex.txt"]] {
        let deny = run_rni("Rename-Item", &args).unwrap();
        assert_eq!(deny.code, 1, "expected code 1 for {args:?}");
        assert_eq!(fs::read_to_string(d.join("f.txt")).unwrap(), "hello-rni\n");
        assert_eq!(fs::read_to_string(d.join("ex.txt")).unwrap(), "keep-ex\n");
    }

    // Separators or . / .. in NewName fail cleanly without moving f.txt.
    for bad in [
        vec!["f.txt", r"sub\bad.txt"],
        vec!["-Path", "f.txt", "-NewName", "sub/bad.txt"],
        vec!["f.txt", ".."],
    ] {
        let o = run_rni("Rename-Item", &bad).unwrap();
        assert_eq!(o.code, 1, "expected code 1 for {bad:?}");
        assert!(d.join("f.txt").exists());
    }

    // Missing source fails by default, succeeds silently under SilentlyContinue / Ignore.
    let miss = run_rni("Rename-Item", &["missing.txt", "z.txt"]).unwrap();
    assert_eq!(miss.code, 1);
    assert!(!miss.stderr.is_empty());
    for ea in [
        vec!["-ErrorAction", "SilentlyContinue", "missing.txt", "z.txt"],
        vec!["-ea", "Ignore", "missing.txt", "z.txt"],
        vec!["-ea:SilentlyContinue", "missing.txt", "z.txt"],
    ] {
        let o = run_rni("Rename-Item", &ea).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(o.stdout.is_empty() && o.stderr.is_empty());
    }

    for decline in [
        vec!["f.txt"],
        vec!["-Destination", "x.txt", "f.txt"],
        vec!["-Recurse", "f.txt", "x.txt"],
        vec!["-PassThru", "f.txt", "x.txt"],
        vec!["-WhatIf", "f.txt", "x.txt"],
        vec!["-Confirm", "f.txt", "x.txt"],
        vec!["-ErrorAction", "Stop", "missing.txt", "x.txt"],
        vec!["*.txt", "x.txt"],
        vec!["[a].txt", "x.txt"],
        vec!["a.txt,b.txt", "x.txt"],
        vec!["env:PATH", "x"],
        vec!["-Path:env:PATH", "x"],
        vec![r"HKCU:\Software", "x"],
        vec![".", "x"],
        vec!["-Path:/tmp/a", "x"],
    ] {
        assert!(run_rni("Rename-Item", &decline).is_none(), "expected None for {decline:?}");
    }

    clear_readonly(&d.join("ro2.txt"));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn new_item_cmdlet_matches_powershell_semantics_in_process() {
    let d = scratch("ps-new-item");
    let run_ni = |prog: &str, args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_exec(prog, &a, Some(&d), &[])
    };

    // Directory creation, including missing parents without -Force.
    let o = run_ni("New-Item", &["-ItemType", "Directory", "d1"]).expect("d1");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(d.join("d1").is_dir());
    assert!(o.stdout.contains("d1"), "stdout={:?}", o.stdout);

    let o = run_ni("New-Item", &["-ItemType", "Directory", r"a\b\c"]).expect("nested");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(d.join("a").join("b").join("c").is_dir());

    // Existing directory fails without -Force and succeeds idempotently with -Force.
    let dup_dir = run_ni("New-Item", &["-ItemType", "Directory", "d1"]).expect("dup dir");
    assert_ne!(dup_dir.code, 0);
    let force_dir = run_ni("New-Item", &["-ItemType", "Directory", "-Force", "d1"]).expect("force dir");
    assert_eq!(force_dir.code, 0, "{}", force_dir.stderr);
    assert!(d.join("d1").is_dir());

    // Short alias, -Type Dir, and -Path + -Name join.
    let o = run_ni("ni", &["-Type", "Dir", "-Path", "d1", "-Name", "child"]).expect("ni dir");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(d.join("d1").join("child").is_dir());

    // -Name alone creates in cwd; omitted -ItemType defaults to File.
    let o = run_ni("New-Item", &["-Name", "only_file.txt", "-ItemType", "File"]).expect("only_file");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(d.join("only_file.txt").is_file());

    let o = run_ni("New-Item", &["f_default.txt"]).expect("f_default");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("f_default.txt")).unwrap(), b"");

    // File with -Value, existing file without/with -Force.
    let o = run_ni("New-Item", &["-ItemType", "File", "-Path", "f_val.txt", "-Value", "hello"]).expect("f_val");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"hello");

    let dup_file = run_ni("New-Item", &["-ItemType", "File", "f_val.txt"]).expect("dup file");
    assert_ne!(dup_file.code, 0);
    assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"hello");

    let ov = run_ni("New-Item", &["-ItemType", "File", "-Force", "f_val.txt", "-Value", "xy"]).expect("ov");
    assert_eq!(ov.code, 0, "{}", ov.stderr);
    assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"xy");

    let trunc = run_ni("New-Item", &["-ItemType", "File", "-Force", "f_val.txt"]).expect("trunc");
    assert_eq!(trunc.code, 0, "{}", trunc.stderr);
    assert_eq!(fs::read(d.join("f_val.txt")).unwrap(), b"");

    // Read-only existing file with -ItemType File -Force fails (matches PowerShell 5.1).
    let ro = d.join("ro.txt");
    fs::write(&ro, "keep-ro").unwrap();
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();
    let ro_force = run_ni("New-Item", &["-ItemType", "File", "-Force", "ro.txt"]).expect("ro force");
    assert_ne!(ro_force.code, 0);
    assert_eq!(fs::read(&ro).unwrap(), b"keep-ro");

    // File with missing parent fails without -Force and creates parents with -Force.
    let no_par = run_ni("New-Item", &["-ItemType", "File", r"no\sub\f3.txt"]).expect("no parent");
    assert_ne!(no_par.code, 0);
    assert!(!d.join("no").exists());
    let with_par = run_ni("New-Item", &["-ItemType", "File", "-Force", r"no\sub\f3.txt"]).expect("with parent");
    assert_eq!(with_par.code, 0, "{}", with_par.stderr);
    assert!(d.join("no").join("sub").join("f3.txt").is_file());

    // Colon-attached flags work.
    let col = run_ni("New-Item", &["-ItemType:Directory", "-Path:colon_dir"]).expect("colon");
    assert_eq!(col.code, 0, "{}", col.stderr);
    assert!(d.join("colon_dir").is_dir());

    // Untrusted / unsupported forms decline to real PowerShell (None).
    for decline in [
        vec![],
        vec!["-ItemType", "SymbolicLink", "s1"],
        vec!["-ItemType", "HardLink", "h1"],
        vec!["-ItemType", "Junction", "j1"],
        vec!["-ItemType", "Directory", "d_val", "-Value", "x"],
        vec!["-ItemType", "File", "nonascii.txt", "-Value", "héllo"],
        vec!["-WhatIf", "wi.txt"],
        vec!["-Confirm", "cf.txt"],
        vec!["-ErrorAction", "SilentlyContinue", "d1"],
        vec!["-LiteralPath", "lp.txt"],
        vec!["*.txt"],
        vec!["a?.txt"],
        vec!["[a].txt"],
        vec!["a,b"],
        vec!["env:FOO"],
        vec![r"HKCU:\Software"],
        vec!["/tmp/x"],
        vec!["."],
        vec![".."],
        vec!["-Path", "d1", "-Name", r"C:\abs"],
        vec!["-ItemType", "Directory", "-Force", "only_file.txt"],
        vec!["-ItemType", "File", "-Force", "d1"],
    ] {
        assert!(run_ni("New-Item", &decline).is_none(), "expected None for {decline:?}");
    }

    clear_readonly(&ro);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn set_and_add_content_match_powershell_semantics_in_process() {
    let d = scratch("ps-set-add-content");
    let run_c = |prog: &str, args: &[&str]| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_exec(prog, &a, Some(&d), &[])
    };

    // Set-Content defaults to CRLF trailing newline and empty stdout.
    let o = run_c("Set-Content", &["-Path", "a.txt", "-Value", "hello"]).expect("sc basic");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(o.stdout.is_empty());
    assert_eq!(fs::read(d.join("a.txt")).unwrap(), b"hello\r\n");

    // -NoNewline omits CRLF; Add-Content appends CRLF after it.
    let o = run_c("Set-Content", &["-Path", "b.txt", "-Value", "hello", "-NoNewline"]).expect("sc nonl");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("b.txt")).unwrap(), b"hello");

    let o = run_c("Add-Content", &["-Path", "b.txt", "-Value", "world"]).expect("ac");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("b.txt")).unwrap(), b"helloworld\r\n");

    // Short alias `ac`, `-LiteralPath`, creating new file with `-NoNewline`.
    let o = run_c("ac", &["-LiteralPath", "c.txt", "-Value", "first", "-NoNewline"]).expect("ac new");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("c.txt")).unwrap(), b"first");

    // Positional args and colon-attached flags (-Path:, -lp:, -Value:).
    let o = run_c("Set-Content", &["pos.txt", "posval"]).expect("pos");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("pos.txt")).unwrap(), b"posval\r\n");

    let o = run_c("Set-Content", &["-Path:col.txt", "-Value:hi"]).expect("col");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("col.txt")).unwrap(), b"hi\r\n");

    let o = run_c("Add-Content", &["-lp:col.txt", "-Value:2"]).expect("lp");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("col.txt")).unwrap(), b"hi\r\n2\r\n");

    // Empty -Value writes only CRLF by default, 0 bytes under -NoNewline.
    let o = run_c("Set-Content", &["-Path", "e1.txt", "-Value", ""]).expect("e1");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("e1.txt")).unwrap(), b"\r\n");

    let o = run_c("Set-Content", &["-Path", "e2.txt", "-Value", "", "-NoNewline"]).expect("e2");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(fs::read(d.join("e2.txt")).unwrap(), b"");

    // Read-only files fail without -Force, succeed with -Force AND stay read-only afterward.
    let ro = d.join("a.txt");
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();

    let no_force = run_c("Set-Content", &["-Path", "a.txt", "-Value", "nope"]).expect("ro noforce");
    assert_ne!(no_force.code, 0);
    assert_eq!(fs::read(&ro).unwrap(), b"hello\r\n");

    let sc_force = run_c("Set-Content", &["-Path", "a.txt", "-Value", "forced", "-Force"]).expect("ro force");
    assert_eq!(sc_force.code, 0, "{}", sc_force.stderr);
    assert!(fs::metadata(&ro).unwrap().permissions().readonly());
    assert_eq!(fs::read(&ro).unwrap(), b"forced\r\n");

    let ac_force = run_c("ac", &["-Path", "a.txt", "-Value", "more", "-Force"]).expect("ac ro force");
    assert_eq!(ac_force.code, 0, "{}", ac_force.stderr);
    assert!(fs::metadata(&ro).unwrap().permissions().readonly());
    assert_eq!(fs::read(&ro).unwrap(), b"forced\r\nmore\r\n");

    // Missing parent directory fails even with -Force (matches PowerShell 5.1).
    for prog in ["Set-Content", "Add-Content"] {
        let miss = run_c(prog, &["-Path", r"no\sub\x.txt", "-Value", "hi", "-Force"]).expect(prog);
        assert_ne!(miss.code, 0);
        assert!(!d.join("no").exists());
    }

    // Untrusted / unsupported / Windows command collision (`sc`!) forms return None.
    let dir = d.join("sub");
    fs::create_dir(&dir).unwrap();
    for (prog, decline) in [
        ("Set-Content", vec!["a.txt"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-Encoding", "UTF8"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-PassThru"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-WhatIf"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-Confirm"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-ErrorAction", "SilentlyContinue"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "x", "-Stream", "ads"]),
        ("Set-Content", vec!["-Path", "pos.txt", "-Value", "héllo"]),
        ("Set-Content", vec!["*.txt", "x"]),
        ("Set-Content", vec!["a?.txt", "x"]),
        ("Set-Content", vec!["[a].txt", "x"]),
        ("Set-Content", vec!["a,b", "x"]),
        ("Set-Content", vec!["env:FOO", "x"]),
        ("Set-Content", vec![r"HKCU:\Software", "x"]),
        ("Set-Content", vec!["/tmp/x", "x"]),
        ("Set-Content", vec![".", "x"]),
        ("Set-Content", vec!["..", "x"]),
        ("Set-Content", vec!["pos.txt", "x", "extra"]),
        ("Set-Content", vec!["sub", "x"]),
        ("sc", vec!["-Path", "pos.txt", "-Value", "x"]),
    ] {
        assert!(run_c(prog, &decline).is_none(), "expected None for {prog} {decline:?}");
    }

    clear_readonly(&ro);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn add_content_leaves_a_utf16_file_to_powershell() {
    let d = scratch("ps-add-utf16");
    let f = d.join("u16.txt");
    // What PowerShell 5.1 `>` writes: ASCII bytes appended to it read as nonsense.
    let bytes = [0xFF, 0xFE, b'h', 0, b'i', 0];
    fs::write(&f, bytes).unwrap();
    assert!(run("add-content", &["u16.txt", "more"], &d).is_none());
    assert_eq!(fs::read(&f).unwrap(), bytes);
    set_readonly(&f);
    assert!(run("ac", &["-Force", "u16.txt", "more"], &d).is_none());
    assert!(fs::metadata(&f).unwrap().permissions().readonly(), "a declined call changes nothing");
    assert_eq!(fs::read(&f).unwrap(), bytes);
    clear_readonly(&f);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn only_force_and_rm_delete_a_read_only_file() {
    let d = scratch("ps-keeps-readonly");
    fs::create_dir_all(d.join("tree/sub")).unwrap();
    let files = ["ro", "tree/sub/ro", "tree/rw"];
    for f in files {
        fs::write(d.join(f), "keep").unwrap();
    }
    set_readonly(&d.join("ro"));
    set_readonly(&d.join("tree/sub/ro"));
    for (name, args) in [
        ("remove-item", &["ro"][..]),
        ("ri", &["-ea", "SilentlyContinue", "ro"]),
        ("remove-item", &["-Recurse", "tree"]),
        ("del", &["ro"]),
        ("erase", &["tree/rw", "ro"]),
        ("del", &["-r", "tree"]),
    ] {
        assert!(run(name, args, &d).is_none(), "{name} {args:?}");
        for f in files {
            assert_eq!(fs::read_to_string(d.join(f)).ok().as_deref(), Some("keep"), "{name} {args:?}: {f}");
        }
    }
    // A folder without `-r` is refused as before, not handed to cmd's `del`.
    assert_eq!(run("del", &["tree"], &d).unwrap().code, 1);
    // GNU `rm` deletes a read-only file.
    assert_eq!(run("rm", &["ro"], &d).unwrap().code, 0);
    assert!(!d.join("ro").exists());
    clear_readonly(&d.join("tree/sub/ro"));
    let _ = fs::remove_dir_all(&d);
}
