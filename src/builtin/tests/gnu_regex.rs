use super::*;

#[test]
fn patterns_posix_reads_another_way_go_to_the_real_tool() {
    let d = scratch("posix-re");
    fs::write(d.join("t.txt"), "* star\nfoobar\ncategory\n").unwrap();
    // The longest alternative wins, not the first.
    assert!(run("sed", &["-E", "s/foo|foobar/X/", "t.txt"], &d).is_none());
    assert!(run("grep", &["-oE", "cat|category", "t.txt"], &d).is_none());
    assert_eq!(run("grep", &["-oE", "foo|cat", "t.txt"], &d).unwrap().stdout, "foo\ncat\n");
    assert_eq!(run("grep", &["-cE", "cat|category", "t.txt"], &d).unwrap().stdout, "1\n");
    // `^*` is a star at the start of a line.
    assert_eq!(run("grep", &["-c", "^*", "t.txt"], &d).unwrap().stdout, "1\n");
    assert_eq!(run("sed", &["s/^* /- /", "t.txt"], &d).unwrap().stdout, "- star\nfoobar\ncategory\n");
    // POSIX ends the class at the first `]`; the regex crate would open a second class inside it.
    for pat in ["[a[b]c]", "[[a-z]]"] {
        assert!(run("grep", &[pat, "t.txt"], &d).is_none(), "{pat}");
        assert!(run("grep", &["-E", pat, "t.txt"], &d).is_none(), "{pat}");
        assert!(run("sed", &[&format!("s/{pat}/_/"), "t.txt"], &d).is_none(), "{pat}");
    }
    let _ = fs::remove_dir_all(&d);
}
