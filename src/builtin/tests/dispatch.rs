use super::*;

#[test]
fn seq_keeps_its_last_value_and_realpath_accepts_a_new_file() {
    let lines = |a: &[&str]| {
        let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        try_exec("seq", &a, None, &[]).unwrap().stdout.lines().count()
    };
    assert_eq!(lines(&["0.1", "0.1", "0.3"]), 3);
    assert_eq!(lines(&["0", "0.1", "0.3"]), 4);
    assert_eq!(lines(&["1", "3"]), 3);
    let here = std::env::current_dir().unwrap();
    let o = try_exec("realpath", &["not-yet-created.txt".into()], Some(&here), &[]).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(o.stdout.trim_end().ends_with("not-yet-created.txt"));
    let o = try_exec("realpath", &["no-such-dir\\x.txt".into()], Some(&here), &[]).unwrap();
    assert_eq!(o.code, 1);
    // A failed operand does not hide the one that resolved.
    let o = try_exec("realpath", &[".".into(), "no-such-dir\\x.txt".into()], Some(&here), &[]).unwrap();
    assert_eq!((o.code, o.stdout.lines().count()), (1, 1), "{} | {}", o.stdout, o.stderr);
    assert!(o.stderr.contains("no-such-dir"), "{}", o.stderr);
}

#[test]
fn misc_builtins() {
    assert_eq!(
        try_exec("seq", &[String::from("3")], None, &[]).unwrap().stdout,
        "1\n2\n3\n"
    );
    let stepped = vec![
        String::from("1"),
        String::from("2"),
        String::from("5"),
    ];
    assert_eq!(
        try_exec("seq", &stepped, None, &[]).unwrap().stdout,
        "1\n3\n5\n"
    );
    assert!(!try_exec("hostname", &[], None, &[]).unwrap().stdout.trim().is_empty());
    let me = try_exec("whoami", &[], None, &[]).unwrap().stdout;
    // whoami.exe prints `host\user` in lower case; scripts compare that string.
    assert!(!me.trim().is_empty());
    assert_eq!(me, me.to_lowercase());
    let rp = try_exec("realpath", &[String::from(".")], None, &[]).unwrap();
    assert_eq!(rp.code, 0);
    assert!(rp.stdout.trim().len() > 1);
}

#[test]
fn small_emulation_gaps_fall_back() {
    let d = scratch("gaps");
    fs::write(d.join("f.txt"), "a\nb\n").unwrap();
    assert!(run("basename", &["f.txt", ".txt"], &d).is_none());
    assert_eq!(run("basename", &["f.txt"], &d).unwrap().stdout, "f.txt\n");
    assert!(run("ls", &["-lh"], &d).is_none());
    assert!(run("sleep", &["120"], &d).is_none());
    assert!(run("where", &["git"], &d).is_none());
    fs::write(d.join("ro.txt"), "x").unwrap();
    let mut perm = fs::metadata(d.join("ro.txt")).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(d.join("ro.txt"), perm).unwrap();
    assert!(run("touch", &["ro.txt"], &d).is_none());
    assert!(run("touch", &["new.txt"], &d).is_some() && d.join("new.txt").is_file());
}

#[test]
fn small_answers_match_the_tools_they_stand_for() {
    let d = scratch("small");
    fs::write(d.join("f"), "x").unwrap();
    // None: the real tool answers.
    for (name, args, want) in [
        ("seq", &["1", "2.5"][..], Some("1\n2\n")),
        ("seq", &["2.5"], Some("1\n2\n")),
        ("seq", &["1.0", "2"], Some("1.0\n2.0\n")),
        ("cat", &["-"], None),
        ("cat", &["f", "-"], None),
        ("wc", &["-l", "-"], None),
        ("basename", &[""], None),
        ("basename", &["/"], None),
        ("basename", &["."], None),
        ("basename", &["a/.."], None),
        ("basename", &["a/."], None),
        ("basename", &["a/b/"], Some("b\n")),
        ("dirname", &["/"], None),
        ("dirname", &["a"], Some(".\n")),
        ("test-path", &[""], None),
    ] {
        assert_eq!(run(name, args, &d).map(|o| o.stdout).as_deref(), want, "{name} {args:?}");
    }
    // GNU `sort -f` folds to upper case, and `-n` settles a tie on the lines as they are.
    for (flags, stdin, want) in [("-f", "_x\nab\nZ1\n", "ab\nZ1\n_x\n"), ("-nf", "a\nA\nb\nB\n", "A\nB\na\nb\n")] {
        assert_eq!(try_filter("sort", &[flags.into()], stdin, &[]).unwrap().stdout, want, "{flags}");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn which_reports_a_missing_name_on_stderr() {
    let o = run("which", &["qx-no-such-program", "cmd"], Path::new(".")).unwrap();
    assert_eq!((o.code, o.stderr.as_str()), (1, "qx-no-such-program: not found\n"));
    assert_eq!(o.stdout.lines().count(), 1, "{}", o.stdout);
}
