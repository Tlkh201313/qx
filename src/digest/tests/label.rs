use super::*;

#[test]
fn the_digest_label_keeps_trailing_flags() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    let l = run_label(Some("cargo"), &s(&["test", "--workspace", "--all-features", "--", "--nocapture"]), None);
    assert!(l.ends_with("--nocapture"), "{l}");
    // the same label makes the digest hand back a passing run's own output
    assert!(digest(&l, "running 1 test\nhello\ntest a ... ok\ntest result: ok. 1 passed\n", "", 0).is_none());
    let paths: Vec<String> = (0..50).map(|i| format!("path{i}/file.rs")).collect();
    assert!(run_label(Some("rg"), &paths, None).len() < 100);
    assert_eq!(run_label(None, &[], Some("echo hi")), "echo hi");
}

#[test]
fn an_invalid_assignment_word_is_not_stripped() {
    assert_eq!(core_label("1X=foo cargo test"), "1X=foo cargo test");
    assert_eq!(core_label("CI=1 cargo test"), "cargo test");
}

#[test]
fn searching_for_a_runner_name_is_a_search_not_a_test_run() {
    let mut out: String = (0..40).map(|i| format!("src/a{i}.test.js:1:import {{ jest }} from '@jest/globals';\n")).collect();
    out.push_str("src/z.test.js:9:  expect(f).toThrow('Error: boom');\n");
    for label in ["rg -n jest", "grep -rn pytest .", "git grep vitest"] {
        if let Some(d) = digest(label, &out, "", 0) {
            assert_ne!(d.profile, "test", "{label}");
        }
    }
    assert!(is_test("python -m pytest -q") && is_test("npx jest") && is_test("cargo test"));
    assert!(is_test("npm run test:unit") && is_test("make tests"));
    assert!(!is_test("python report.py test") && !is_test("py report.py test"));
}

#[test]
fn git_status_sees_global_options() {
    assert!(is_git_status("git -c repo status"));
    assert!(!is_git_status("git commit -m status"));
    assert!(is_diff("git -c repo diff"));
}

#[test]
fn core_label_finds_the_command_behind_the_ceremony() {
    for (label, core) in [
        ("cd app && cargo build", "cargo build"),
        ("cd app; ci=1 npx -y tsc --noemit 2>&1 | tail -30", "tsc --noemit"),
        ("time rust_backtrace=1 cargo test -- --nocapture", "cargo test -- --nocapture"),
        ("uv run pytest -q", "pytest -q"),
        ("pnpm exec eslint . || true", "eslint ."),
        ("echo hi && git status", "git status"),
        ("git commit -m \"a && b\"", "git commit -m \"a && b\""),
        ("git log | grep x", ""),
        ("npx", "npx"),
        ("   ", "   "),
    ] {
        assert_eq!(core_label(label), core, "{label}");
    }
    assert!(is_build(&core_label("cd x && npm run build")));
    assert!(is_test(&core_label("ci=1 npm test")));
}

#[test]
fn requested_and_machine_output_is_not_digested() {
    let mut pass = String::from("running 30 tests\n");
    for i in 0..30 {
        pass.push_str(&format!("test t{i} ... ok\n"));
    }
    pass.push_str("test result: ok. 30 passed; 0 failed\n");
    let green = digest("cargo test", &pass, "", 0).unwrap();
    assert!(!green.lossy(), "a green run drops only `... ok` noise: no spool file");
    let mut red = pass.replace("test t3 ... ok", "test t3 ... FAILED");
    red.push_str("---- t3 stdout ----\nthread 't3' panicked at src/lib.rs:3:5:\nassertion failed: x\n\nfailures:\n    t3\n");
    let d = digest("cargo test", &red, "", 101).unwrap();
    assert!(!d.lossy() && d.omitted == 0, "the FAILED line and failures list repeat the stdout block: nothing lost");
    for l in ["cargo test -- --nocapture", "pytest -s", "cargo test --message-format=json", "vitest --reporter=json", "go test -v ./..."] {
        assert!(digest(l, &pass, "", 0).is_none(), "{l}");
    }

    let mut install = String::from("npm warn EBADENGINE Unsupported engine\nnpm warn deprecated old@1: gone\n");
    for i in 0..30 {
        install.push_str(&format!("npm http fetch GET 200 https://registry/pkg{i} 12ms\n"));
    }
    install.push_str("added 3 packages in 2s\n");
    let d = digest("npm install", &install, "", 0).unwrap();
    assert!(d.stdout.contains("EBADENGINE") && d.stdout.contains("added 3 packages") && d.stdout.contains("old@1"), "{}", d.stdout);

    let mut pack = String::from("WARNING in ./src/a.js\nModule not found: x\n  at ./src/a.js 3:1\n\n");
    for i in 0..30 {
        pack.push_str(&format!("asset chunk{i}.js 12 KiB\n"));
    }
    pack.push_str("webpack compiled with 1 warning\n");
    let d = digest("npm run build", &pack, "", 0).unwrap();
    assert!(d.stdout.contains("Module not found: x") && d.stdout.contains("at ./src/a.js"), "{}", d.stdout);
    assert!(!is_build("make"));
}

#[test]
fn a_pipe_to_a_real_filter_or_two_commands_are_not_one_profile() {
    assert_eq!(core_label("cargo test | grep foo"), "");
    assert_eq!(core_label("cargo test 2>&1 | tail -5"), "cargo test");
    assert_eq!(core_label("cargo build; cargo test"), "");
    assert_eq!(core_label("cd x && cargo test | head"), "cargo test");
}

#[test]
fn git_log_with_other_dates_or_ranges_is_left_alone() {
    for l in ["git log --date=relative", "git log -l1,5:f.rs", "git log --summary", "git log -m", "git log --cc"] {
        assert!(!is_git_log(l), "{l}");
    }
    assert!(is_git_log("git log -5"));
}
