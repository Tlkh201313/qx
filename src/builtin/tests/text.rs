use super::*;

#[test]
fn text_commands() {
    let d = tmp("text");
    fs::write(d.join("f.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    let arg = vec!["f.txt".to_string()];

    assert_eq!(cmd_wc(&arg, Some(&d)).unwrap().stdout, " 4  4 19 f.txt\n");
    assert_eq!(
        cmd_head(&arg, Some(&d), false).unwrap().stdout,
        "one\ntwo\nthree\nfour\n"
    );
    assert_eq!(
        cmd_head(
            &[String::from("-n"), String::from("2"), String::from("f.txt")],
            Some(&d),
            false,
        )
            .unwrap()
            .stdout,
        "one\ntwo\n"
    );
    assert_eq!(
        cmd_head(&[String::from("-n2"), String::from("f.txt")], Some(&d), true)
            .unwrap()
            .stdout,
        "three\nfour\n"
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn tail_reads_backwards_in_chunks() {
    let d = tmp("tail");
    let path = d.join("many.txt");
    let text: String = (0..20_000).map(|i| format!("line{i}\n")).collect();
    fs::write(&path, text).unwrap();
    assert_eq!(
        read_head_tail(&path, 2, true).unwrap().as_deref(),
        Some("line19998\nline19999\n")
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn head_and_tail_decode_utf16_whole_and_decline_a_window_that_is_too_small() {
    let d = tmp("headtail-utf16");
    let path = d.join("u16.txt");
    // What PowerShell 5.1 `>` writes: BOM, UTF-16LE, CRLF.
    let mut bytes = vec![0xFF, 0xFE];
    for u in "one\r\nt\u{e9}w\u{f6}\r\nthree\r\n".encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(&path, bytes).unwrap();
    assert_eq!(read_head_tail(&path, 2, false).unwrap().as_deref(), Some("one\r\nt\u{e9}w\u{f6}\r\n"));
    assert_eq!(read_head_tail(&path, 2, true).unwrap().as_deref(), Some("t\u{e9}w\u{f6}\r\nthree\r\n"));

    // One 40 MiB line: neither end fits the 32 MiB window, so the real tool must answer.
    let big = d.join("big.txt");
    fs::write(&big, vec![b'x'; 40 * 1024 * 1024]).unwrap();
    assert_eq!(read_head_tail(&big, 5, true).unwrap(), None);
    assert_eq!(read_head_tail(&big, 5, false).unwrap(), None);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn text_builtins_keep_line_terminators_byte_exact() {
    let d = scratch("terminators");
    fs::write(d.join("crlf.txt"), "a\r\nb\r\nc").unwrap();
    fs::write(d.join("nonl.txt"), "abc").unwrap();
    let out = |name: &str, args: &[&str]| run(name, args, &d).expect("built-in declined").stdout;
    assert_eq!(out("cat", &["nonl.txt"]), "abc");
    assert_eq!(out("cat", &["nonl.txt", "nonl.txt"]), "abcabc");
    assert_eq!(out("cat", &["-n", "crlf.txt"]), "     1\ta\r\n     2\tb\r\n     3\tc");
    assert_eq!(out("head", &["-n", "1", "crlf.txt"]), "a\r\n");
    assert_eq!(out("head", &["-n", "5", "crlf.txt"]), "a\r\nb\r\nc");
    assert_eq!(out("tail", &["-n", "2", "crlf.txt"]), "b\r\nc");
    assert_eq!(out("grep", &["b", "crlf.txt"]), "b\r\n");
    assert_eq!(out("grep", &["-i", "B", "crlf.txt"]), "b\r\n");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn wc_words_split_on_vertical_tab_and_decline_non_ascii() {
    let d = scratch("wc-words");
    fs::write(d.join("vt.txt"), "a\x0bb\n").unwrap();
    fs::write(d.join("nbsp.txt"), "a\u{a0}b\n").unwrap();
    assert_eq!(run("wc", &["-w", "vt.txt"], &d).unwrap().stdout, "2 vt.txt\n");
    // GNU splits words on U+00A0 in a UTF-8 locale; the byte scan cannot, so the real wc answers.
    assert!(run("wc", &["-w", "nbsp.txt"], &d).is_none());
    assert!(run("wc", &["nbsp.txt"], &d).is_none());
    assert_eq!(run("wc", &["-l", "nbsp.txt"], &d).unwrap().stdout, "1 nbsp.txt\n");
    // A run of control bytes is no word to GNU.
    fs::write(d.join("ctl.txt"), "a \x1b b\n\x01\0\n").unwrap();
    assert_eq!(run("wc", &["-w", "ctl.txt"], &d).unwrap().stdout, "2 ctl.txt\n");
    same_as_real(&d, &[("wc", &["-w", "ctl.txt", "vt.txt"]), ("wc", &["ctl.txt"])]);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn tail_from_line_and_cmd_switches_and_msys_paths_go_to_the_real_tool() {
    let d = scratch("fallback");
    fs::write(d.join("f.txt"), "a\nb\nc\n").unwrap();
    assert!(run("tail", &["-n", "+2", "f.txt"], &d).is_none());
    assert!(run("tail", &["-n+2", "f.txt"], &d).is_none());
    assert_eq!(run("tail", &["-n", "2", "f.txt"], &d).unwrap().stdout, "b\nc\n");
    for (n, a) in [("dir", "/b"), ("copy", "/y"), ("move", "/y"), ("del", "/q"), ("ls", "/tmp/x"), ("cat", "/tmp/x")] {
        assert!(run(n, &[a], &d).is_none(), "{n} {a}");
    }
    assert_eq!(run("echo", &["/b"], &d).unwrap().stdout, "/b\n");
    assert!(run("echo", &["-e", "a\\nb"], &d).is_none());
}

#[test]
fn head_c_reads_a_byte_window_and_declines_what_it_cannot_say() {
    let d = scratch("bytes");
    fs::write(d.join("f.txt"), "abcdefghij\n").unwrap();
    assert_eq!(run("head", &["-c", "4", "f.txt"], &d).unwrap().stdout, "abcd");
    assert_eq!(run("head", &["-c4", "f.txt"], &d).unwrap().stdout, "abcd");
    assert_eq!(run("head", &["--bytes=3", "f.txt"], &d).unwrap().stdout, "abc");
    assert_eq!(run("tail", &["-c", "4", "f.txt"], &d).unwrap().stdout, "hij\n");
    assert_eq!(run("tail", &["-c", "0", "f.txt"], &d).unwrap().stdout, "");
    // The last window flag on the line wins, as in GNU.
    assert_eq!(run("head", &["-n", "2", "-c", "2", "f.txt"], &d).unwrap().stdout, "ab");
    assert_eq!(run("head", &["-c", "2", "-n", "2", "f.txt"], &d).unwrap().stdout, "abcdefghij\n");
    // Byte counts qx would have to guess at, and windows it cannot render, run for real.
    assert!(run("head", &["-c", "4k", "f.txt"], &d).is_none());
    assert!(run("head", &["-c", "-4", "f.txt"], &d).is_none());
    fs::write(d.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
    assert!(run("head", &["-c", "2", "bin.dat"], &d).is_none());
    fs::write(d.join("latin1.dat"), [b'h', 0xFF, 0xFE]).unwrap();
    assert!(run("head", &["-c", "3", "latin1.dat"], &d).is_none());
    // GNU head opens the file even to print nothing of it; tail does not.
    assert_ne!(run("head", &["-c", "0", "nofile"], &d).unwrap().code, 0);
    assert_ne!(run("head", &["-n", "0", "nofile"], &d).unwrap().code, 0);
    assert_eq!(run("tail", &["-c", "0", "nofile"], &d).unwrap().code, 0);
}

#[test]
fn wc_names_the_file_and_seq_keeps_the_operands_precision() {
    let d = scratch("wc");
    fs::write(d.join("f.txt"), "a b\nc\n").unwrap();
    assert_eq!(run("wc", &["-l", "f.txt"], &d).unwrap().stdout, "2 f.txt\n");
    assert_eq!(run("seq", &["0.1", "0.1", "0.5"], &d).unwrap().stdout, "0.1\n0.2\n0.3\n0.4\n0.5\n");
    assert_eq!(run("seq", &["3"], &d).unwrap().stdout, "1\n2\n3\n");
    assert!(run("seq", &["1e3"], &d).is_none());
}

/// A file past the cap keeps its start and its end: a log's failure is the last line.
#[test]
fn cat_of_a_file_past_the_read_cap_keeps_both_ends() {
    let d = scratch("cat-large");
    // Different line lengths put the two cut points at different offsets inside a line.
    for width in [79usize, 97, 1013] {
        let mut big = String::from("first line\n");
        let filler = "x".repeat(width) + "\n";
        while big.len() < READ_CAP as usize + (1 << 20) {
            big.push_str(&filler);
        }
        big.push_str("FAILED: the last line\n");
        fs::write(d.join("large.log"), &big).unwrap();
        let out = run("cat", &["large.log"], &d).expect("cat is a built-in");
        assert_eq!(out.code, 0);
        assert!(out.stdout.starts_with("first line\n"), "start kept (width {width})");
        assert!(out.stdout.ends_with("FAILED: the last line\n"), "end kept (width {width})");
        assert!(out.stdout.contains("bytes omitted"), "the gap is marked (width {width})");
        assert!(out.stdout.len() <= READ_CAP as usize, "{} (width {width})", out.stdout.len());
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn head_tail_shorthand_and_in_memory_pipe_filters_work() {
    let d = scratch("filters");
    fs::write(d.join("nums.txt"), "1\n2\n3\n4\n5\n").unwrap();
    assert_eq!(run("head", &["-2", "nums.txt"], &d).unwrap().stdout, "1\n2\n");
    assert_eq!(run("tail", &["-2", "nums.txt"], &d).unwrap().stdout, "4\n5\n");
    assert_eq!(head_line_limit("head", &["-40".into()]), Some(40));
    assert_eq!(head_line_limit("head", &["-n".into(), "15".into()]), Some(15));
    assert_eq!(head_line_limit("head", &["-10".into(), "file.txt".into()]), None);

    let f = |prog: &str, args: &[&str], stdin: &str| {
        let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        try_filter(prog, &a, stdin, &[]).unwrap()
    };
    assert_eq!(f("head", &["-2"], "a\nb\nc\n").stdout, "a\nb\n");
    assert_eq!(f("tail", &["-2"], "a\nb\nc\n").stdout, "b\nc\n");
    assert_eq!(f("tail", &["-n", "+2"], "a\nb\nc\n").stdout, "b\nc\n");
    assert_eq!(f("grep", &["-E", "fn |^pub"], "pub struct X;\nlet a = 1;\nfn main()\n").stdout, "pub struct X;\nfn main()\n");
    assert_eq!(f("grep", &["-n", r"foo\|bar"], "x\nfoo\ny\nbar\n").stdout, "2:foo\n4:bar\n");
    assert_eq!(f("grep", &["-v", "x"], "x\ny\n").stdout, "y\n");
    assert_eq!(f("grep", &["-c", "a"], "a\nb\naa\n").stdout, "2\n");
    assert_eq!(f("grep", &["-o", "-E", "[0-9]+"], "a12b34\n").stdout, "12\n34\n");
    assert_eq!(f("grep", &["nope"], "a\nb\n").code, 1);
    assert_eq!(f("wc", &["-l"], "a\nb\nc\n").stdout, "3\n");
    assert_eq!(f("sed", &["-n", "2,3p"], "1\n2\n3\n4\n").stdout, "2\n3\n");
    assert_eq!(f("cut", &["-c1-4"], "abcdef\n123456\n").stdout, "abcd\n1234\n");
    assert_eq!(f("cut", &["-d:", "-f1,3"], "a:b:c\nx:y:z\n").stdout, "a:c\nx:z\n");
    assert_eq!(f("sort", &["-rn"], "2\n10\n1\n").stdout, "10\n2\n1\n");
    assert_eq!(f("sort", &["-u"], "b\na\nb\n").stdout, "a\nb\n");
    assert_eq!(f("uniq", &["-c"], "a\na\nb\n").stdout, "      2 a\n      1 b\n");
    assert_eq!(f("tr", &["a-z", "A-Z"], "hi\n").stdout, "HI\n");
    assert_eq!(f("tr", &["-d", "\r"], "a\r\nb\r\n").stdout, "a\nb\n");
    assert_eq!(f("cat", &[], "hi\n").stdout, "hi\n");
    // Unsupported constructs decline cleanly.
    assert!(try_filter("grep", &[r"\(a\)\1".into()], "aa\n", &[]).is_none());
    assert!(try_filter("grep", &["-E".into(), r"\d+".into()], "123\n", &[]).is_none());
    assert!(try_filter("grep", &["-Eo".into(), "a.*?b".into()], "axbxb\n", &[]).is_none());
    assert!(try_filter("grep", &["-E".into(), "a{,3}".into()], "aa\n", &[]).is_none());
    assert!(try_filter("grep", &["[a-z--c]".into()], "c\n", &[]).is_none());
    assert!(try_filter("sort", &["-k2".into()], "a 2\nb 1\n", &[]).is_none());
    assert!(try_filter("sort", &["-nu".into()], "9007199254740993\n9007199254740992\n", &[]).is_none());
    assert!(try_filter("tr", &["-d".into(), "-s".into()], "test-s\n", &[]).is_none());
    assert!(try_filter("tr", &["a-z".into(), "[A*]".into()], "abc\n", &[]).is_none());
    assert!(try_filter("cut", &["-c".into(), "+1".into()], "abc\n", &[]).is_none());
    assert!(try_filter("tail", &["-n".into(), "++1".into()], "a\nb\n", &[]).is_none());
    assert!(try_filter("wc", &["-l".into(), "-".into()], "a\n", &[]).is_none());
    assert!(try_filter("uniq", &["-".into(), "-".into()], "a\n", &[]).is_none());
    // Regression checks for review fixes:
    assert_eq!(run("grep", &["-l", "1", "nums.txt"], &d).unwrap().stdout, "nums.txt\n");
    assert_eq!(f("grep", &["-w", "-e", "-foo"], "-foo\na-foo\n").stdout, "-foo\n");
    assert_eq!(f("grep", &["-Eo", "z*"], "abc\n").code, 0);
    // GNU grep: explicit -A/-B override -C regardless of flag order; repeated -C uses last value.
    assert_eq!(f("grep", &["-B0", "-C1", "3"], "1\n2\n3\n4\n5\n").stdout, "3\n4\n");
    assert_eq!(f("grep", &["-C1", "-B0", "3"], "1\n2\n3\n4\n5\n").stdout, "3\n4\n");
    assert_eq!(f("grep", &["-C2", "-B1", "3"], "1\n2\n3\n4\n5\n").stdout, "2\n3\n4\n5\n");
    assert_eq!(f("grep", &["-C2", "-C0", "3"], "1\n2\n3\n4\n5\n").stdout, "3\n");
    assert_eq!(f("sort", &["-nu"], "0\n-0\n").stdout, "0\n");
    assert_eq!(f("sort", &["-n"], "+5\n2\n").stdout, "+5\n2\n");
    // Multi-expression sed substitution (`;`-separated, `;` delimiter, literal `;` inside body, and `-i`).
    assert_eq!(
        f("sed", &["s/foo/bar/g; s/baz/qux/"], "foo foo baz baz\n").stdout,
        "bar bar qux baz\n"
    );
    assert_eq!(
        f("sed", &["s/a;b/c;d/g"], "a;b x\n").stdout,
        "c;d x\n"
    );
    assert_eq!(
        f("sed", &["s;a;b;g;s;c;d;"], "a c c\n").stdout,
        "b d c\n"
    );
    assert!(try_filter("sed", &["s/a/b/;; s/c/d/".into()], "a\n", &[]).is_none());
    assert!(try_filter("sed", &["s/a/b/;\u{a0}s/c/d/".into()], "a\n", &[]).is_none());
    // GNU `.` matches a newline an earlier expression inserted.
    assert_eq!(f("sed", &[r"s/,/\n/; s/a.b/Q/"], "a,b\n").stdout, "Q\n");
    let sed_f = d.join("multi.txt");
    fs::write(&sed_f, "top_y=0.5)\ntop_y=0.5, punch\n").unwrap();
    let ms = run(
        "sed",
        &["-i", "s/top_y=0.5)/top_y=0.44)/g; s/top_y=0.5, punch/top_y=0.44, punch/", "multi.txt"],
        &d,
    )
    .unwrap();
    assert_eq!(ms.code, 0);
    assert_eq!(fs::read_to_string(&sed_f).unwrap(), "top_y=0.44)\ntop_y=0.44, punch\n");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn wc_pads_and_totals_as_gnu_does() {
    let d = scratch("wc-files");
    fs::write(d.join("a.txt"), "x\ny\n").unwrap();
    fs::write(d.join("b.txt"), "z\n".repeat(1200)).unwrap();
    fs::write(d.join("c.txt"), "ab cd\n".repeat(40)).unwrap();
    fs::write(d.join("e.txt"), "").unwrap();
    fs::create_dir(d.join("sub")).unwrap();
    for (args, want) in [
        (&["-l", "a.txt", "b.txt"][..], "   2 a.txt\n1200 b.txt\n1202 total\n"),
        (&["-l", "e.txt", "e.txt"], "0 e.txt\n0 e.txt\n0 total\n"),
        (&["c.txt"], " 40  80 240 c.txt\n"),
        (&["-w", "-l", "c.txt"], " 40  80 c.txt\n"),
        (&["-c", "c.txt"], "240 c.txt\n"),
    ] {
        assert_eq!(run("wc", args, &d).expect("built-in declined").stdout, want, "{args:?}");
    }
    // The real tool words its own errors, and reads stdin for `-`.
    for args in [&["-l", "a.txt", "nope"][..], &["sub"], &["-l", "a.txt", "sub"], &["-l", "a.txt", "-"]] {
        assert!(run("wc", args, &d).is_none(), "{args:?}");
    }
    assert_eq!(run("wc", &["-l", "nope"], &d).unwrap().code, 1);
    same_as_real(&d, &[
        ("wc", &["c.txt"]),
        ("wc", &["-lw", "c.txt"]),
        ("wc", &["a.txt", "b.txt", "e.txt"]),
        ("wc", &["-c", "a.txt", "b.txt"]),
        ("wc", &["-l", "e.txt", "e.txt"]),
    ]);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn reading_a_folder_says_it_is_one() {
    let d = scratch("folder-read");
    fs::create_dir(d.join("sub")).unwrap();
    for (name, args) in [("cat", &["sub"][..]), ("head", &["sub"]), ("head", &["-c", "1", "sub"]), ("tail", &["-n", "1", "sub"])] {
        let o = run(name, args, &d).unwrap();
        assert_eq!(o.code, 1, "{name} {args:?}");
        assert!(o.stderr.contains("sub: Is a directory"), "{name} {args:?}: {}", o.stderr);
    }
    let _ = fs::remove_dir_all(&d);
}
