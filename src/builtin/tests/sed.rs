use super::*;

/// The ranges pinned without an oracle, so they are checked where Git's sed cannot start.
#[test]
fn sed_prints_line_ranges_without_the_real_tool() {
    let d = scratch("sed-fixed");
    fs::write(d.join("five.txt"), "a\nb\nc\nd\ne\n").unwrap();
    fs::write(d.join("crlf.txt"), "a\r\nb\r\nc\r\n").unwrap();
    fs::write(d.join("nonl.txt"), "x").unwrap();
    fs::write(d.join("big.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
    for (case, want) in [
        (vec!["-n", "2,4p", "five.txt"], "b\nc\nd\n"),
        (vec!["-n", "1,2p", "five.txt", "big.txt"], "a\nb\n"),
        (vec!["-n", "9,10p", "big.txt"], "9\n10\n"),
        // CRLF stays CRLF, as the real sed keeps it.
        (vec!["-n", "2,3p", "crlf.txt"], "b\r\nc\r\n"),
        (vec!["-n", "1p", "nonl.txt"], "x"),
        // GNU sed adds the newline a file lacks once more output follows it.
        (vec!["-n", "1,2p", "nonl.txt", "five.txt"], "x\na\n"),
        (vec!["-n", "1,1p", "nonl.txt", "five.txt"], "x"),
    ] {
        let out = run("sed", &case, &d).expect("built-in declined a range it claims");
        assert_eq!((out.code, out.stdout.as_str()), (0, want), "{case:?}");
    }
    let _ = fs::remove_dir_all(&d);
}

/// A range at the top of a file past the read cap is answered from a stream that stops at the range.
#[test]
fn sed_range_of_a_file_past_the_read_cap_streams_and_stops_early() {
    let d = scratch("sed-large");
    let mut big = b"a\nb\nc\nd\n".to_vec();
    big.resize(READ_CAP as usize + 4096, b'z');
    fs::write(d.join("large.txt"), &big).unwrap();
    let t = std::time::Instant::now();
    let out = run("sed", &["-n", "1,3p", "large.txt"], &d).expect("built-in declined the top of a large file");
    assert_eq!((out.code, out.stdout.as_str()), (0, "a\nb\nc\n"));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    // A range that needs more than the cap of one line is still the real tool's.
    assert!(run("sed", &["-n", "5p", "large.txt"], &d).is_none());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn sed_prints_the_range_the_real_tool_prints() {
    let Some(sed) = real_sed() else {
        oracle_missing("no real sed");
        return;
    };
    let d = scratch("sed");
    fs::write(d.join("five.txt"), "a\nb\nc\nd\ne\n").unwrap();
    fs::write(d.join("nonl.txt"), "x").unwrap();
    fs::write(d.join("big.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
    let taken: Vec<Vec<&str>> = vec![
        vec!["-n", "2,4p", "five.txt"],
        vec!["-n", "3p", "five.txt"],
        vec!["-n", "1,99p", "five.txt"],
        vec!["-n", "5,6p", "five.txt"],
        vec!["-n", "1,1p", "five.txt"],
        vec!["-n", "1,2p", "five.txt", "big.txt"],
        vec!["-n", "1p", "nonl.txt"],
        vec!["-n", "1,2p", "nonl.txt", "five.txt"],
        vec!["-n", "9,10p", "big.txt"],
    ];
    for case in taken {
        let mine = run("sed", &case, &d).expect("built-in declined a range it claims");
        // Git's sed is an msys binary that a restricted token cannot start: skip, like grep's oracle.
        let Some((code, theirs, why)) = real_tool_run(sed, &case, &d) else {
            let _ = fs::remove_dir_all(&d);
            return;
        };
        assert_eq!(mine.stdout, theirs, "stdout differs for {case:?} (sed said {why:?})");
        assert_eq!(mine.code, code, "exit differs for {case:?} (sed said {why:?})");
    }
    // Shapes a line-range reader must never guess at.
    let declined: Vec<Vec<&str>> = vec![
        vec!["1,2p", "five.txt"],
        vec!["-n", "$p", "five.txt"],
        vec!["-n", "1,2d", "five.txt"],
        vec!["-E", "-n", "1p", "five.txt"],
        vec!["-n", "1p"],
        vec!["-n", "0,2p", "five.txt"],
        vec!["-n", "3,1p", "five.txt"],
        vec!["-n", "1,2p", "*.txt"],
        vec!["-n", "1,2p", "missing.txt"],
        vec!["-n", "1,2p", "."],
        vec!["-n", "1,2p", "-"],
        vec!["-n", "1,2p", "-i"],
        vec!["-n", "1~2p", "five.txt"],
    ];
    for case in declined {
        assert!(run("sed", &case, &d).is_none(), "built-in took {case:?}");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn sed_on_a_crlf_file_matches_the_end_of_a_line_and_keeps_its_ending() {
    let d = scratch("sed-crlf");
    fs::write(d.join("cr.txt"), "bar foo\r\nfoo bar\r\nfoo").unwrap();
    assert_eq!(run("sed", &["s/foo$/X/", "cr.txt"], &d).unwrap().stdout, "bar X\r\nfoo bar\r\nX");
    run("sed", &["-i", "s/$/;/", "cr.txt"], &d).unwrap();
    assert_eq!(fs::read_to_string(d.join("cr.txt")).unwrap(), "bar foo;\r\nfoo bar;\r\nfoo;");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn sed_subst_and_in_place_match_real_tool_or_decline() {
    let d = scratch("sed-subst");
    fs::write(d.join("a.txt"), "foo 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n").unwrap();
    let cases: Vec<(&[&str], &str)> = vec![
        (&["s/foo/baz/"], "baz 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&["s/foo/baz/g"], "baz 123 baz\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&["s/foo//g"], " 123 \nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&["s|bar|qux|"], "foo 123 foo\nqux 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&[r"s/a\/b/c\/d/"], "foo 123 foo\nbar 456\nFS_NOT_FOUND\" here\nc/d path\n"),
        (&["s/foo/[&]/g"], "[foo] 123 [foo]\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&["s/foo/arr[0/g"], "arr[0 123 arr[0\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&["-E", r"s/.*(FS_[A-Z_]+).*/\1/"], "foo 123 foo\nbar 456\nFS_NOT_FOUND\na/b path\n"),
        (&["s/foo/$&/"], "$foo 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
        (&[r"s/foo/$\&/"], "$& 123 foo\nbar 456\nFS_NOT_FOUND\" here\na/b path\n"),
    ];
    for (flags, want) in &cases {
        let mut argv: Vec<&str> = flags.to_vec();
        argv.push("a.txt");
        let mine = run("sed", &argv, &d).unwrap_or_else(|| panic!("declined {argv:?}"));
        assert_eq!(mine.code, 0);
        assert_eq!(mine.stdout, *want, "case {argv:?}");
        if let Some(sed) = real_sed() {
            // Pass the script via `-f` so MSYS2's native-argv parser cannot strip backslashes (`\1`, `\/`, `\&`).
            let sp = d.join("script.sed");
            let (opt, script) = if flags[0].starts_with('-') {
                (Some(flags[0]), flags[1])
            } else {
                (None, flags[0])
            };
            fs::write(&sp, format!("{script}\n")).unwrap();
            let mut oargv: Vec<&str> = Vec::new();
            if let Some(o) = opt {
                oargv.push(o);
            }
            oargv.extend(["-f", "script.sed", "a.txt"]);
            if let Some((code, theirs, why)) = real_tool_run(sed, &oargv, &d) {
                assert_eq!(mine.stdout, theirs, "oracle stdout differs for {argv:?} ({why:?})");
                assert_eq!(mine.code, code, "oracle exit differs for {argv:?} ({why:?})");
            }
        }
    }
    // In-place substitution writes updated bytes and returns empty stdout.
    let copy = d.join("edit.txt");
    fs::write(&copy, "alpha one\nalpha two\r\n").unwrap();
    let mine = run("sed", &["-i", "s/alpha/omega/g", "edit.txt"], &d).unwrap();
    assert_eq!((mine.code, mine.stdout.as_str()), (0, ""));
    assert_eq!(fs::read_to_string(&copy).unwrap(), "omega one\nomega two\r\n");

    // Filter mode (`sed -E 's/.../'` on stdin).
    let args: Vec<String> = vec!["-E".into(), r"s/.*(FS_[A-Z_]+).*/\1/".into()];
    let f = try_filter("sed", &args, "err FS_STALE\" x\n", &[]).unwrap();
    assert_eq!((f.code, f.stdout.as_str()), (0, "FS_STALE\n"));

    // Declined forms (backup suffix, extra flags, bad backref, unknown escape, address).
    for bad in [
        vec!["-i.bak", "s/a/b/", "a.txt"],
        vec!["-n", "s/a/b/p", "a.txt"],
        vec!["2s/a/b/", "a.txt"],
        vec!["s/a/\\1/", "a.txt"],
        vec!["s/a/\\U&/", "a.txt"],
        vec!["s/a/b/i", "a.txt"],
        vec!["s/a/b/", "missing.txt"],
        vec![r"s|a\|b|X|", "a.txt"],
        vec![r"s+a\+b+X+", "a.txt"],
        vec!["s/foo/[a/b]/", "a.txt"],
        vec!["s[foo[bar[", "a.txt"],
    ] {
        assert!(run("sed", &bad, &d).is_none(), "should decline {bad:?}");
    }
    let _ = fs::remove_dir_all(&d);
}

fn real_sed() -> Option<&'static str> {
    [
        r"C:\Program Files\Git\usr\bin\sed.exe",
        r"C:\Program Files\Git\bin\sed.exe",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists())
}

#[test]
fn a_file_without_a_final_newline_does_not_join_the_next_in_sed() {
    let d = scratch("sed-join");
    fs::write(d.join("nonl"), "two").unwrap();
    fs::write(d.join("x"), "x").unwrap();
    fs::write(d.join("b"), "B\n").unwrap();
    fs::write(d.join("empty"), "").unwrap();
    for (args, want) in [
        (&["s/o/0/", "nonl", "empty", "b"][..], "tw0\nB\n"),
        // The emptied last line of `x` is still a line.
        (&["s/x//", "x", "b"], "\nB\n"),
        (&["s/o/0/", "b", "nonl"], "B\ntw0"),
    ] {
        assert_eq!(run("sed", args, &d).unwrap().stdout, want, "{args:?}");
    }
    // `cat` does join them, so `-n` numbers the joined line once.
    assert_eq!(run("cat", &["-n", "nonl", "empty", "b", "x"], &d).unwrap().stdout, "     1\ttwoB\n     2\tx");
    same_as_real(&d, &[("sed", &["s/o/0/", "nonl", "b"]), ("sed", &["s/x//", "x", "b"]), ("cat", &["-n", "nonl", "b"])]);
    let _ = fs::remove_dir_all(&d);
}
