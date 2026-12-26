use super::*;

#[test]
fn a_diff_that_fits_is_not_cut_at_the_plain_budget() {
    let (max, head, tail) = plain_budget("git diff", (200, 80, 60));
    assert!(max >= DIFF_WHOLE && head + tail < max);
    let body: String = (0..DIFF_WHOLE).map(|i| format!("+line {i} {}\n", "x".repeat(i % 7))).collect();
    assert!(digest("git diff", &body, "", 0).is_none());
    assert!(!compact::compact(&body, max, head, tail).1);
    assert_eq!(plain_budget("ls", (200, 80, 60)), (200, 80, 60));
}

#[test]
fn diff_drops_context_keeps_changes() {
    let raw = "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n fn keep() {}\n-old\n+new\n tail\n";
    let (out, _, clipped) = git_diff(raw).unwrap();
    assert!(out.contains("@@ -1,3 +1,3 @@"));
    assert!(out.contains("-old"));
    assert!(out.contains("+new"));
    assert!(!out.contains(" fn keep"));
    assert!(!clipped);
}

fn short_diff() -> String {
    let mut s = String::from("diff --git a/README.md b/README.md\nindex e5ad4d9..7a3f716 100644\n--- a/README.md\n+++ b/README.md\n@@ -3,7 +3,7 @@\n # README line 3\n-retries = 3\n+retries = 5\n # README line 7\n");
    s.push_str("diff --git a/old.txt b/old.txt\ndeleted file mode 100644\nindex fe33913..0000000\n--- a/old.txt\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-# old line 1\n-# old line 2\n");
    s.push_str("diff --git a/new.txt b/new.txt\nnew file mode 100755\nindex 0000000..fe33913\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hello\n");
    s
}

#[test]
fn a_short_diff_folds_headers_and_keeps_every_hunk_line() {
    let raw = short_diff();
    let d = digest("git diff", &raw, "", 0).expect("short diff trims");
    let out = &d.stdout;
    assert!(!d.lossy(), "{out}");
    assert!(out.starts_with("diff README.md\n@@ -3,7 +3,7 @@\n # README line 3\n-retries = 3\n+retries = 5\n # README line 7\n"), "{out}");
    assert!(out.contains("diff old.txt (deleted 100644)\n@@ -1,2 +0,0 @@\n-# old line 1\n-# old line 2\n"), "{out}");
    assert!(out.contains("diff new.txt (new 100755)\n@@ -0,0 +1 @@\n+hello\n"), "{out}");
    assert!(!out.contains("index ") && !out.contains("--- ") && !out.contains("+++ ") && !out.contains("diff --git"), "{out}");
}

#[test]
fn a_short_diff_of_a_minified_line_is_still_held_to_the_line_cap() {
    let raw = format!("diff --git a/m.js b/m.js\nindex 1..2 100644\n--- a/m.js\n+++ b/m.js\n@@ -1 +1 @@\n-{}\n+{}\n", "x".repeat(50_000), "y".repeat(50_000));
    let d = digest("git diff", &raw, "", 0).unwrap();
    assert!(d.stdout.len() < 10_000 && d.lossy() && d.stdout.starts_with("diff m.js\n@@ -1 +1 @@\n"), "{}", d.stdout.len());
}

#[test]
fn diff_folds_rename_and_keeps_mode_change_and_odd_headers() {
    let raw = "diff --git a/a.rs b/b.rs\nsimilarity index 95%\nrename from a.rs\nrename to b.rs\nindex 111..222 100644\n--- a/a.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\ndiff --git a/img.png b/img.png\nindex 1..2 100644\nBinary files a/img.png and b/img.png differ\ndiff --git i/odd.txt w/odd.txt\nindex 1..2 100644\n--- i/odd.txt\n+++ w/odd.txt\n@@ -1 +1 @@\n-p\n+q\n";
    let (out, folded) = trim_diff_headers(raw).unwrap();
    assert!(!folded, "headers only: nothing lost");
    assert!(out.starts_with("diff a.rs -> b.rs (renamed 95%)\n@@ -1 +1 @@\n-x\n+y\n"), "{out}");
    assert!(out.contains("diff run.sh\nold mode 100644\nnew mode 100755\n"), "{out}");
    assert!(out.contains("diff img.png\nBinary files a/img.png and b/img.png differ\n"), "{out}");
    assert!(out.contains("diff --git i/odd.txt w/odd.txt\n--- i/odd.txt\n+++ w/odd.txt\n@@ -1 +1 @@\n-p\n+q\n"), "{out}");
}

#[test]
fn show_keeps_the_commit_header_and_body() {
    let raw = "commit d1d3fe3f1d7521048c3411ef8fcc3a8aacbbefa1\nAuthor: T <t@example.test>\nDate:   Wed Nov 18 19:35:24 2026 +0000\n\n    fix(core): switch to safe mode\n    \n    Body: fast mode corrupted the cache under load.\n\ndiff --git a/src/core.py b/src/core.py\nindex e350f92..c549c17 100644\n--- a/src/core.py\n+++ b/src/core.py\n@@ -7,7 +7,7 @@\n # core line 9\n-mode = fast\n+mode = safe\n # core line 11\n";
    let d = digest("git show", raw, "", 0).unwrap();
    assert!(d.stdout.starts_with(&raw[..raw.find("diff --git").unwrap()]), "{}", d.stdout);
    assert!(d.stdout.contains("diff src/core.py\n@@ -7,7 +7,7 @@\n # core line 9\n-mode = fast\n+mode = safe\n # core line 11\n"), "{}", d.stdout);
    assert!(!d.lossy());
}

#[test]
fn git_show_keeps_the_message_whatever_its_format() {
    let hunk = |f: &str| format!("diff --git a/{f} b/{f}\nindex 1..2 100644\n--- a/{f}\n+++ b/{f}\n@@ -1 +1 @@\n-a\n+b\n");
    let raw = format!("abc123 first subject\n{}def456 second subject\nwith a body\n\n{}", hunk("x"), hunk("y"));
    let (out, _, _) = git_diff(&raw).unwrap();
    assert_has(&out, &["abc123 first subject", "def456 second subject", "with a body", "+b"]);
}

#[test]
fn git_show_keeps_the_commit_after_a_file_without_hunks() {
    let hunk = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
    for file in [
        "diff --git a/p b/p\nindex 1..2 100644\nBinary files a/p and b/p differ\n",
        "diff --git a/p b/p\nnew file mode 100644\nindex 0..e\n",
        "diff --git a/p b/q\nsimilarity index 100%\nrename from p\nrename to q\n",
        "diff --git a/p b/p\nindex 1..2 100644\nGIT binary patch\nliteral 3\nKcmZQzXz\n\nliteral 2\nJcmZQz0R\n\n",
    ] {
        let commit = |n: u8, s: &str| format!("commit {n}{n}{n}\nAuthor: a <a@b>\nDate:   now\n\n    subject {s}\n\n");
        let raw = format!("{}{file}\n{}{hunk}", commit(1, "one"), commit(2, "two"));
        let (out, _, _) = git_diff(&raw).unwrap();
        assert_has(&out, &["subject one", "commit 222", "Author: a", "subject two", "+b"]);
        assert!(!out.contains("cmZQz"), "{out}");
        // `--format=%s`: a subject is all there is.
        let (out, _, _) = git_diff(&format!("one\n\n{file}two\n\n{hunk}")).unwrap();
        assert_has(&out, &["one", "two", "+b"]);
    }
}

#[test]
fn a_redaction_note_inside_a_hunk_does_not_end_it() {
    let raw = "diff --git a/c.yml b/c.yml\n--- a/c.yml\n+++ b/c.yml\n@@ -1,1 +1,6 @@\n config:\n+    [REDACTED PRIVATE KEY]\n[qx] no END line within 200 lines; showing output again\n+  password_file: /etc/x\n";
    let (out, _, _) = git_diff(raw).unwrap();
    assert!(out.contains("+  password_file"), "{out}");
}

#[test]
fn diff_keeps_removed_dash_lines_and_skips_conflicts() {
    let raw = "diff --git a/q.sql b/q.sql\nindex 1..2 100644\n--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n--- drop comment\n+++ added plus\n ctx\n";
    let (out, _, _) = git_diff(raw).unwrap();
    assert!(out.contains("--- drop comment") && out.contains("+++ added plus"), "{out}");
    assert!(!out.contains("--- a/q.sql"), "{out}");
    assert!(git_diff("diff --cc f\nindex 1,2..3\n--- a/f\n+++ b/f\n@@@ -1,2 -1,2 +1,3 @@@\n  x\n++<<<<<<< ours\n").is_none());
    let shows = "commit aaa\n\n    one\n\ndiff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\ncommit bbb\n\n    two\n";
    let (out, _, _) = git_diff(shows).unwrap();
    assert!(out.contains("commit bbb") && out.contains("    two"), "{out}");
}

#[test]
fn a_deleted_file_body_is_one_line() {
    let deleted: String = "diff --git a/old.txt b/old.txt\ndeleted file mode 100644\nindex fe33913..0000000\n--- a/old.txt\n+++ /dev/null\n@@ -1,40 +0,0 @@\n".to_string()
        + &(1..=40).map(|i| format!("-# old line {i}\n")).collect::<String>();
    let tail = "diff --git a/b.txt b/b.txt\nindex 1..2 100644\n--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-x\n+y\n";
    let raw = format!("{deleted}{tail}");
    let want = "deleted old.txt (40 lines)\ndiff b.txt\n@@ -1 +1 @@\n-x\n+y\n";
    assert_eq!(trim_diff_headers(&raw).unwrap(), (want.to_string(), true));
    let d = digest("git diff", &raw, "", 0).unwrap();
    assert_eq!(d.stdout, want);
    assert!(d.clipped && d.lossy(), "a folded body is lossy, so the caller spools the full text");
    // The condensing path of a long diff folds it the same way, and counts it as a change.
    let (out, omitted, clipped) = git_diff(&raw).unwrap();
    assert!(out.starts_with("deleted old.txt (40 lines)\ndiff b.txt\n") && !out.contains("old line 7"), "{out}");
    assert!(omitted >= 40 && clipped, "{omitted}");
    assert!(git_diff(&deleted).is_some(), "a diff of only a deleted file still has a change");
    // A small deleted file stays whole, and loses nothing.
    let small = "diff --git a/s.txt b/s.txt\ndeleted file mode 100644\nindex fe33913..0000000\n--- a/s.txt\n+++ /dev/null\n@@ -1,3 +0,0 @@\n-a\n-b\n-c\n";
    let (out, folded) = trim_diff_headers(small).unwrap();
    assert!(out.contains("diff s.txt (deleted 100644)\n@@ -1,3 +0,0 @@\n-a\n-b\n-c\n") && !folded);
    // A body that does not match its hunk header is not touched.
    let torn = deleted.replace("-# old line 40\n", "");
    assert!(trim_diff_headers(&torn).unwrap().0.contains("-# old line 39\n"));
}

#[test]
fn a_new_file_over_20_lines_keeps_its_first_5() {
    let new = |n: usize| {
        format!("diff --git a/n.txt b/n.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,{n} @@\n")
            + &(0..n).map(|i| format!("+line {i}\n")).collect::<String>()
    };
    let want = "diff n.txt (new 100644)\n@@ -0,0 +1,30 @@\n+line 0\n+line 1\n+line 2\n+line 3\n+line 4\n… 25 more lines\n";
    assert_eq!(trim_diff_headers(&new(30)).unwrap(), (want.to_string(), true));
    let (out, _, clipped) = git_diff(&new(30)).unwrap();
    assert!(out == want && clipped);
    let (twenty, folded) = trim_diff_headers(&new(20)).unwrap();
    assert!(twenty.contains("+line 19\n") && !twenty.contains("more lines") && !folded, "{twenty}");
}

#[test]
fn a_diff_with_folded_whole_files_is_lossy_and_names_no_route() {
    let deleted = "diff --git a/old.txt b/old.txt\ndeleted file mode 100644\nindex fe33913..0000000\n--- a/old.txt\n+++ /dev/null\n@@ -1,40 +0,0 @@\n".to_string()
        + &(1..=40).map(|i| format!("-# old line {i}\n")).collect::<String>();
    let new = "diff --git a/n.txt b/n.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,51 @@\n".to_string()
        + &(0..51).map(|i| format!("+line {i}\n")).collect::<String>();
    let d = digest("git diff", &format!("{deleted}{new}"), "", 0).unwrap();
    assert!(d.clipped && d.lossy(), "{}", d.stdout);
    assert!(d.stdout.contains("deleted old.txt (40 lines)\n") && d.stdout.contains("… 46 more lines\n"), "{}", d.stdout);
    assert!(!d.stdout.contains("full:"), "{}", d.stdout);
}
