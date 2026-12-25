use super::*;

#[test]
fn run_label_uses_the_program_basename() {
    let l = run_label(Some(r"C:\Program Files\Git\bin\git.EXE"), &["status".to_string()], None);
    assert_eq!(l, "git status");
}

#[test]
fn a_cut_stderr_marks_the_digest_lossy_so_it_is_spooled() {
    let files: String = (0..300).map(|i| format!("src/deep/dir/file{i}.rs\n")).collect();
    let noisy: String = (0..400).map(|i| format!("find: cannot read dir{i}: Permission denied\n")).collect();
    let d = digest("find src -name *.rs", &files, &noisy, 1).expect("the path digest fires");
    assert_eq!(d.profile, "paths");
    assert!(d.lossy(), "stderr was cut but the digest is not spooled");
    // The same digest with a short stderr loses nothing, so nothing is spooled.
    let d = digest("find src -name *.rs", &files, "find: one warning\n", 1).unwrap();
    assert!(!d.lossy());
}

const CRLF_WARN: &str = "warning: in the working copy of 'README.md', LF will be replaced by CRLF the next time Git touches it\nwarning: in the working copy of 'src/util.py', CRLF will be replaced by LF the next time Git touches it\n";

#[test]
fn git_line_ending_warnings_are_dropped_from_git_commands_only() {
    let mut err = format!("{CRLF_WARN}fatal: pathspec 'x' did not match\n");
    drop_git_eol_warnings("git add x", &mut err);
    assert_eq!(err, "fatal: pathspec 'x' did not match\n");
    // Other commands keep their stderr as is.
    let mut other = CRLF_WARN.to_string();
    drop_git_eol_warnings("echo hi", &mut other);
    assert_eq!(other, CRLF_WARN);
}

#[test]
fn old_git_line_ending_warnings_are_filtered_too() {
    let old = "warning: CRLF will be replaced by LF in a.txt.\nThe file will have its original line endings in your working directory\nwarning: LF will be replaced by CRLF in b.txt.\nThe file will have its original line endings in your working directory\nfatal: boom\n";
    let mut old = old.to_string();
    drop_git_eol_warnings("git add .", &mut old);
    assert_eq!(old, "fatal: boom\n");
}

#[test]
fn digest_replies_stay_within_the_output_budget() {
    // 1 MB of pretty JSON minifies to one huge line; 5000 commits condense to 5000 lines.
    let items: Vec<serde_json::Value> = (0..12_000).map(|i| serde_json::json!({"name": format!("pod-{i}"), "ready": true})).collect();
    let json = serde_json::to_string_pretty(&items).unwrap();
    let d = digest("curl http://x", &json, "", 0).unwrap();
    assert!(d.stdout.lines().all(|l| l.len() <= 4200) && d.lossy(), "json line of {} chars", d.stdout.len());
    let log: String = (0..5000)
        .map(|i| format!("commit {i:040x}\nAuthor: a <a@b.c>\nDate:   Tue Oct 14 12:00:00 2026 +0000\n\n    change {i}\n\n"))
        .collect();
    let d = digest("git log", &log, "", 0).unwrap();
    assert!(d.stdout.lines().count() <= 450 && d.lossy(), "{} lines", d.stdout.lines().count());
}

#[test]
fn requested_test_output_survives_a_green_run() {
    let pass = "test_a.py::test_x hello-from-print\nPASSED\n===== 1 passed in 0.01s =====\n";
    for label in ["pytest -sv", "pytest -xvs", "pytest --capture=tee-sys", "vitest --reporter=verbose", "jest --verbose=true", "cargo nextest run --no-capture"] {
        assert!(digest(label, pass, "", 0).is_none(), "{label}");
    }
    // jest prints console.log of a passing test with no flag at all: dropping it must spool.
    let jest = "PASS src/a.test.js\n  console.log\n    hello-from-log\n\n      at Object.<anonymous> (src/a.test.js:3:11)\n\nTest Suites: 1 passed, 1 total\nTests:       1 passed, 1 total\nSnapshots:   0 total\nTime:        0.5 s\nRan all test suites.\n";
    if let Some(d) = digest("npx jest", jest, "", 0) {
        assert!(d.stdout.contains("hello-from-log") || d.lossy(), "{}", d.stdout);
    }
    // Progress noise alone is not worth a spool file.
    let noise: String = (0..50).map(|i| format!("test_a.py::test_{i} PASSED\n")).collect::<String>() + "===== 50 passed in 0.10s =====\n";
    let d = digest("pytest -k smoke", &noise, "", 0).unwrap();
    assert!(!d.lossy(), "{}", d.stdout);
}

#[test]
fn a_cut_stderr_marks_the_digest_lossy() {
    let err: String = (0..300).map(|i| format!("warning: could not open directory 'd{i}/': Permission denied\n")).collect();
    let d = digest("git status", "On branch main\nnothing to commit, working tree clean\n", &err, 0).unwrap();
    assert!(d.lossy(), "{}", d.stderr);
}

#[test]
fn a_long_build_log_with_little_to_drop_is_not_left_to_a_plain_cut() {
    let errors: String = (0..20)
        .map(|i| format!("error[E0308]: mismatched types\n   --> src/m{i}.rs:{i}:18\n    |\n{i}  |     let n: i32 = value_{i};\n    |                  ^^^^^^^ expected `i32`\n    |\n    = note: {i} of 20\n\n"))
        .collect();
    let d = digest("cargo build", "", &errors, 101).unwrap();
    assert!(!d.lossy() && (0..20).all(|i| d.stdout.contains(&format!("value_{i};"))), "{}", d.stdout);
}
