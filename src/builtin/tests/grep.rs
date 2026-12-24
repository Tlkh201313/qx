use super::*;

#[test]
fn grep_declines_what_it_cannot_answer_exactly() {
    let d = scratch("grep-decline");
    fs::write(d.join("a.txt"), "foo\nbar\n").unwrap();
    // Multiple `-e` patterns OR together; a second `--include` still declines.
    assert_eq!(run("grep", &["-e", "foo", "-e", "bar", "a.txt"], &d).unwrap().stdout, "foo\nbar\n");
    assert!(run("grep", &["-r", "--include=*.rs", "--include=*.txt", "foo", "."], &d).is_none());
    // -R follows links, which the walk never does.
    assert!(run("grep", &["-Rn", "foo", "."], &d).is_none());
    assert!(run("grep", &["--dereference-recursive", "foo", "."], &d).is_none());
    // A walk cut short (here: deeper than the walk goes) is not an answer.
    let mut deep = d.join("deep");
    for _ in 0..66 {
        deep = deep.join("d");
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("x.txt"), "needle\n").unwrap();
    assert!(run("grep", &["-rn", "needle", "deep"], &d).is_none());
    // `-F` splits on newlines too; `always` colours; a NUL past the first block, or bytes
    // that are not UTF-8, make GNU say "Binary file".
    assert!(run("grep", &["-F", "foo\nbar", "a.txt"], &d).is_none());
    assert!(run("grep", &["--color=always", "foo", "a.txt"], &d).is_none());
    assert_eq!(run("grep", &["--color=auto", "foo", "a.txt"], &d).unwrap().stdout, "foo\n");
    fs::write(d.join("nul.txt"), format!("{}a\0b\nfoo\n", "foo x\n".repeat(2000))).unwrap();
    assert!(run("grep", &["foo", "nul.txt"], &d).is_none());
    fs::write(d.join("l1.txt"), b"caf\xe9 foo\n").unwrap();
    assert!(run("grep", &["foo", "l1.txt"], &d).is_none());
    // An MSYS path is not the Windows path qx would read.
    assert!(run("grep", &["foo", "/tmp/a.txt"], &d).is_none());
    // `--include` filters the files named on the line as well.
    let r = run("grep", &["--include=*.rs", "foo", "a.txt"], &d).unwrap();
    assert_eq!((r.code, r.stdout.as_str()), (1, ""));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn grep_takes_flags_after_the_pattern_and_skips_binary_misses() {
    let d = scratch("grep-late");
    fs::create_dir(d.join("src")).unwrap();
    fs::write(d.join("src/a.txt"), "Foo /api/users\nbar\n").unwrap();
    fs::write(d.join("src/blob.bin"), b"\x00\x01\xffzzz").unwrap();
    let out = |args: &[&str]| run("grep", args, &d).map(|o| (o.code, o.stdout));
    // Options after the pattern and operands, as GNU permutes them.
    assert_eq!(out(&["-rn", "foo", "src", "-i"]), Some((0, "src/a.txt:1:Foo /api/users\n".into())));
    // A pattern with a leading slash is text, an operand with one is a path qx cannot place.
    assert_eq!(out(&["-r", "/api/users", "src"]), Some((0, "src/a.txt:Foo /api/users\n".into())));
    assert!(out(&["-r", "api", "/src"]).is_none());
    // A binary file without the needle is a plain miss; with it, or under -v, the real tool answers.
    assert_eq!(out(&["-rc", "bar", "src"]), Some((0, "src/a.txt:1\nsrc/blob.bin:0\n".into())));
    assert!(out(&["-r", "zzz", "src"]).is_none());
    assert!(out(&["-rv", "bar", "src"]).is_none());
    assert!(out(&["-r", "é", "src"]).is_none());
    // A bad second operand declines before anything is walked.
    assert!(out(&["-r", "bar", "src", "missing"]).is_none());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn grep_context_groups_and_flags_follow_gnu() {
    let d = scratch("grep-ctx");
    fs::write(d.join("a.txt"), "alpha\nbeta\nalpha gamma\n").unwrap();
    fs::write(d.join("b.rs"), "let alpha = 1;\nlet gamma = 2;\n").unwrap();
    let out = |args: &[&str]| {
        let o = run("grep", args, &d).expect("built-in declined");
        (o.code, o.stdout)
    };
    // Any context option, even 0, separates non-adjacent groups, and groups of different files.
    assert_eq!(out(&["-0", "alpha", "a.txt"]), (0, "alpha\n--\nalpha gamma\n".into()));
    assert_eq!(
        out(&["-A1", "alpha", "a.txt", "b.rs"]),
        (0, "a.txt:alpha\na.txt-beta\na.txt:alpha gamma\n--\nb.rs:let alpha = 1;\nb.rs-let gamma = 2;\n".into())
    );
    // An explicit -B/-A wins over -C.
    assert_eq!(out(&["-C1", "-B0", "gamma", "a.txt"]), (0, "alpha gamma\n".into()));
    // -q prints nothing, counts included.
    assert_eq!(out(&["-qc", "nope", "a.txt"]), (1, String::new()));
    assert_eq!(out(&["-qc", "alpha", "a.txt"]), (0, String::new()));
    // With no path, -r searches `.` and prints names without a `./` prefix.
    let (code, text) = out(&["-rn", "gamma"]);
    assert!(code == 0 && text.starts_with("a.txt:3:") && !text.contains("./"), "{text}");
    let _ = fs::remove_dir_all(&d);
}

/// The built-in has to be indistinguishable from the real grep for every shape it accepts,
/// so this runs both and compares stdout (sorted: qx emits path order) and the exit code.
#[test]
fn grep_matches_the_real_tool_or_declines() {
    let Some(grep) = real_grep() else {
        oracle_missing("no grep.exe next to Git");
        return;
    };
    let d = scratch("grep");
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::write(d.join("a.txt"), "alpha\nbeta\nalpha gamma\n").unwrap();
    fs::write(d.join("b.rs"), "let alpha = 1;\nlet gamma = 2;\n").unwrap();
    fs::write(d.join("one.txt"), "x\n").unwrap();
    fs::write(d.join("sub/c.txt"), "alpha\nALPHA\n").unwrap();

    // No binary file yet: a binary match makes the built-in decline (GNU says
    // "Binary file ... matches"), which the recursive cases below must not trip over.
    let taken: Vec<Vec<&str>> = vec![
        vec!["-n", "alpha", "a.txt"],
        vec!["-n", "alpha", "a.txt", "b.rs"],
        vec!["-in", "alpha", "sub/c.txt"],
        vec!["-rn", "alpha", "."],
        vec!["-rn", "alpha", "sub"],
        vec!["-rl", "alpha", "."],
        vec!["-rln", "gamma", "."],
        vec!["-n", "nope", "a.txt"],
        vec!["-rn", "--include=*.rs", "alpha", "."],
        // `-v` must not report the empty line a trailing newline would invent.
        vec!["-vn", "alpha", "a.txt"],
        vec!["-v", "x", "one.txt"],
        vec!["-v", "gamma", "a.txt"],
        vec!["-rlv", "alpha", "."],
        vec!["--invert-match", "alpha", "a.txt"],
        vec!["-q", "alpha", "a.txt"],
        vec!["-q", "nope", "a.txt"],
        vec!["-qv", "alpha", "a.txt"],
        // `-c` prints a count for every searched file, zero included.
        vec!["-c", "alpha", "a.txt"],
        vec!["-c", "nope", "a.txt"],
        vec!["-c", "alpha", "a.txt", "b.rs"],
        vec!["-cv", "alpha", "a.txt"],
        vec!["-rcn", "alpha", "."],
        vec!["-rcl", "alpha", "."],
        vec!["-cl", "alpha", "a.txt", "one.txt"],
        vec!["-e", "alpha", "a.txt"],
        vec!["-ealpha", "a.txt"],
        vec!["-ne", "gamma", "a.txt"],
        vec!["--regexp=beta", "a.txt"],
        // A single file operand is not named, even with -r.
        vec!["-rn", "alpha", "a.txt"],
        // Regex (BRE & ERE), multiple `-e`, `-o`, `-w`, `-h`/`-H`.
        vec!["a.p", "a.txt"],
        vec!["alpha\\|beta", "a.txt"],
        vec!["-E", "alpha|gamma", "a.txt"],
        vec!["-o", "alpha", "a.txt"],
        vec!["-w", "alpha", "a.txt"],
        vec!["-e", "alpha", "-e", "beta", "a.txt"],
        vec!["-h", "alpha", "a.txt", "b.rs"],
        vec!["-H", "alpha", "a.txt"],
    ];
    for case in taken {
        let mine = run("grep", &case, &d).unwrap_or_else(|| panic!("built-in declined {case:?}, a shape it claims"));
        let Some((code, theirs, why)) = real_tool_run(grep, &case, &d) else {
            let _ = fs::remove_dir_all(&d);
            return;
        };
        let mut a: Vec<&str> = mine.stdout.lines().collect();
        let mut b: Vec<&str> = theirs.lines().collect();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b, "stdout differs for {case:?} (grep said {why:?})");
        assert_eq!(mine.code, code, "exit differs for {case:?} (grep said {why:?})");
    }

    // Context output is ordered and carries `-`/`--` separators, so compare it byte for byte.
    let ordered: Vec<Vec<&str>> = vec![
        vec!["-A1", "alpha", "a.txt"],
        vec!["-B1", "gamma", "a.txt"],
        vec!["-A1", "-B1", "gamma", "a.txt"],
        vec!["-1", "alpha", "a.txt"],
        vec!["-0", "alpha", "a.txt"],
        vec!["-A0", "alpha", "a.txt"],
        vec!["-B0", "-C1", "gamma", "a.txt"],
        vec!["-C1", "-A0", "gamma", "a.txt"],
        vec!["-nA2", "alpha", "a.txt"],
        vec!["-A1", "alpha", "a.txt", "b.rs"],
        vec!["-A1", "gamma", "a.txt", "b.rs"],
        vec!["-rA1", "alpha", "."],
        vec!["-A1", "nope", "a.txt"],
        vec!["-vA1", "alpha", "a.txt"],
        vec!["-m1", "alpha", "a.txt"],
        vec!["--max-count=1", "alpha", "a.txt"],
        vec!["-m0", "alpha", "a.txt"],
        vec!["-m0", "-c", "alpha", "a.txt"],
        vec!["-m1", "-c", "alpha", "a.txt"],
        vec!["-m1", "-o", "alpha", "a.txt"],
    ];
    for case in ordered {
        let mine = run("grep", &case, &d).unwrap_or_else(|| panic!("built-in declined {case:?}, a context shape it claims"));
        let Some((code, theirs, why)) = real_tool_run(grep, &case, &d) else {
            let _ = fs::remove_dir_all(&d);
            return;
        };
        assert_eq!(mine.stdout, theirs, "stdout differs for {case:?} (grep said {why:?})");
        assert_eq!(mine.code, code, "exit differs for {case:?} (grep said {why:?})");
    }

    // Shapes a literal in-process scan must never guess at.
    fs::write(d.join("bin.dat"), b"alpha\0binary").unwrap();
    let declined: Vec<Vec<&str>> = vec![
        // A directory without -r is an error GNU words better.
        vec!["-cl", "alpha", "."],
        vec!["alpha", "bin.dat"],
        vec![r"\(a\)\1", "a.txt"],
        vec!["[[:alpha:]]", "a.txt"],
        vec!["alpha"],
        vec!["-rn", "alpha", "missing"],
        vec!["-rn", "alpha", "."],
        // `-m` with context differs across GNU grep versions.
        vec!["-m1", "-A2", "alpha", "a.txt"],
        // GNU reads a newline as two patterns.
        vec!["alpha\nbeta", "a.txt"],
    ];
    for case in declined {
        assert!(run("grep", &case, &d).is_none(), "should decline {case:?}");
    }
    let _ = fs::remove_dir_all(&d);
}

fn real_grep() -> Option<&'static str> {
    [
        r"C:\Program Files\Git\usr\bin\grep.exe",
        r"C:\Program Files\Git\bin\grep.exe",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists())
}
