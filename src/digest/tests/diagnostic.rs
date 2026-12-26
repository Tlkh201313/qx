use super::*;

#[test]
fn only_build_artifact_arrows_are_routine() {
    assert!(routine_line(r"App -> C:\src\App\bin\Debug\net8.0\App.dll"));
    assert!(!routine_line("answer -> 42"));
    assert!(is_build("cargo build") && is_build("cargo build --release") && !is_build("cargo buildx"));
}

#[test]
fn test_pass_keeps_only_summary() {
    let raw = "running 43 tests\n....................................\ntest result: ok. 43 passed; 0 failed; 0 ignored\n";
    let (out, _, _) = diagnostic(raw, 0, false).unwrap();
    assert_eq!(out.trim(), "test result: ok. 43 passed; 0 failed; 0 ignored");
}

#[test]
fn pytest_failure_keeps_source_line_and_frames() {
    let raw = "collected 2 items\n\n=== FAILURES ===\n____ test_boom ____\n\n    def test_boom():\n        def inner(x):\n            return 1 / x\n>       inner(0)\n\ntest_fail.py:14: \n_ _ _ _ _\n\nx = 0\n\n    def inner(x):\n>       return 1 / x\n               ^^^^^\nE       ZeroDivisionError: division by zero\n\ntest_fail.py:13: ZeroDivisionError\n=== warnings summary ===\ntest_fail.py::test_warn\n  C:\\p\\test_fail.py:5: DeprecationWarning: old api\n=== short test summary info ===\nFAILED test_fail.py::test_boom - ZeroDivisionError\n=== 1 failed, 1 passed in 0.5s ===\n";
    let (out, _, _) = diagnostic(raw, 1, false).unwrap();
    assert!(out.contains("test_boom:") && !out.contains("____"), "{out}");
    assert!(out.contains("> return 1 / x") && out.contains("E ZeroDivisionError"), "{out}");
    assert!(out.contains("test_fail.py:14:") && out.contains("test_fail.py:13: ZeroDivisionError"));
    assert!(out.contains("DeprecationWarning: old api"), "{out}");
    assert!(!out.contains("def inner"));
}

#[test]
fn jest_and_vitest_failures_keep_expected_received_and_location() {
    let jest = "FAIL src/add.test.js\n  add\n    ✕ adds one (3 ms)\n\n  ● add › adds one\n\n    expect(received).toBe(expected)\n\n    Expected: 2\n    Received: 3\n\n      4 | test('adds one', () => {\n    > 6 |   expect(add(1, 1)).toBe(2);\n\n      at Object.<anonymous> (src/add.test.js:6:22)\n\nTests:       1 failed, 1 total\n";
    let (out, _, _) = diagnostic(jest, 1, false).unwrap();
    for want in ["● add › adds one", "Expected: 2", "Received: 3", "expect(add(1, 1))", "src/add.test.js:6:22", "Tests:       1 failed"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let vitest = " FAIL  src/a.test.ts > adds\nAssertionError: expected 3 to be 2\n\n- Expected\n+ Received\n\n- 2\n+ 3\n\n ❯ src/a.test.ts:5:15\n\n⎯⎯⎯⎯⎯⎯⎯ Failed Tests 1 ⎯⎯⎯⎯⎯⎯⎯\n\n Test Files  1 failed (1)\n";
    let (out, _, _) = diagnostic(vitest, 1, false).unwrap();
    assert!(out.contains("+ Received") && out.contains("src/a.test.ts:5:15") && out.contains("Test Files"), "{out}");
}

#[test]
fn npm_script_banner_is_not_a_pytest_hit() {
    let raw = "> pkg@1.0.0 test\n> node t.js\n\nok\n";
    assert!(diagnostic(raw, 0, false).is_none_or(|(o, _, _)| !o.contains("node t.js")));
}

#[test]
fn test_fail_keeps_failure_block() {
    let raw = "test a ... ok\ntest b ... FAILED\n\nfailures:\n\n---- b stdout ----\nthread 'b' panicked at src/lib.rs:9:\nassertion failed\n\ntest result: FAILED. 1 passed; 1 failed\n";
    let (out, _, _) = diagnostic(raw, 1, false).unwrap();
    assert!(out.contains("---- b stdout ----"));
    assert!(out.contains("assertion failed"));
    assert!(out.contains("test result: FAILED"));
    assert!(!out.contains("test a ... ok"));
}

#[test]
fn clippy_warnings_show_the_lint_on_the_header_and_drop_the_rest() {
    let raw = "    Checking lintcrate v0.1.0 (C:\\x\\lintcrate)\nwarning: unneeded `return` statement\n --> src\\lib.rs:5:5\n  |\n5 |     return v[0];\n  |     ^^^^^^^^^^^\n  |\n  = help: for further information visit https://rust-lang.github.io/rust-clippy/rust-1.95.0/index.html#needless_return\n  = note: `#[warn(clippy::needless_return)]` on by default\nhelp: remove `return`\n  |\n5 -     return v[0];\n5 +     v[0]\n  |\n\nwarning: writing `&Vec` instead of `&[_]` involves a new object where a slice will do\n --> src\\lib.rs:1:17\n  |\n1 | pub fn first(v: &Vec<i32>) -> i32 {\n  |                 ^^^^^^^^^\n  |\n  = help: for further information visit https://rust-lang.github.io/rust-clippy/rust-1.95.0/index.html#ptr_arg\n  = note: `#[warn(clippy::ptr_arg)]` on by default\nhelp: change this to\n  |\n1 - pub fn first(v: &Vec<i32>) -> i32 {\n1 + pub fn first(v: &[i32]) -> i32 {\n  |\n\nwarning: length comparison to zero\n --> src\\lib.rs:2:8\n  |\n2 |     if v.len() == 0 {\n  |        ^^^^^^^^^^^^ help: using `is_empty` is clearer and more explicit: `v.is_empty()`\n  |\n  = help: for further information visit https://rust-lang.github.io/rust-clippy/rust-1.95.0/index.html#len_zero\n  = note: `#[warn(clippy::len_zero)]` on by default\n\nwarning: `lintcrate` (lib) generated 3 warnings (run `cargo clippy --fix --lib -p lintcrate -- ` to apply 2 suggestions)\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.11s\n";
    let (out, omitted, clipped) = diagnostic(raw, 0, true).unwrap();
    assert_has(&out, &[
        "warning: unneeded `return` statement [clippy::needless_return]",
        "warning: length comparison to zero [clippy::len_zero]",
        "[clippy::ptr_arg]",
        "--> src\\lib.rs:5:5",
        "--> src\\lib.rs:1:17",
        "--> src\\lib.rs:2:8",
        "help: using `is_empty` is clearer and more explicit: `v.is_empty()`",
        "5 +     v[0]",
        "1 + pub fn first(v: &[i32]) -> i32 {",
        "generated 3 warnings",
    ]);
    for gone in ["for further information", "on by default", "Finished", "Checking", "return v[0]", "5 -", "^^^"] {
        assert!(!out.contains(gone), "{gone}: {out}");
    }
    assert!(!clipped && omitted == 0 && !out.contains("omitted"), "{out}");
}

#[test]
fn rustc_warnings_keep_span_labels_and_their_source_line() {
    let raw = "warning: unreachable pattern\n --> src/main.rs:5:9\n  |\n4 |         Some(_) => 1,\n  |         ------- matches all the values already\n5 |         Some(1) => 2,\n  |         ^^^^^^^ no value can reach this\n  |\n  = note: `#[warn(unreachable_patterns)]` on by default\n";
    let (out, _, _) = diagnostic(raw, 0, true).unwrap();
    assert_has(&out, &[
        "[unreachable_patterns]",
        "--> src/main.rs:5:9",
        "4 |         Some(_) => 1,",
        "matches all the values already",
        "5 |         Some(1) => 2,",
        "no value can reach this",
    ]);
    assert!(!out.lines().any(|l| l.trim() == "|"), "{out}");
}

#[test]
fn rustc_warnings_keep_every_marked_line_and_a_changed_line_suggestion() {
    let raw = "warning: fields `a` and `b` are never read\n --> src/main.rs:2:5\n  |\n1 | struct S {\n  |        - fields in this struct\n2 |     a: i32,\n  |     ^\n3 |     b: i32,\n  |     ^\n  |\n  = note: `#[warn(dead_code)]` on by default\n";
    let (out, _, _) = diagnostic(raw, 0, true).unwrap();
    assert_has(&out, &["2 |     a: i32,", "3 |     b: i32,"]);
    let raw = "warning: this `if` statement can be collapsed\n --> src/main.rs:4:5\n  |\n4 | /     if a {\n5 | |         if b {}\n6 | |     }\n  | |_____^\n  |\n  = help: for further information visit https://rust-lang.github.io/x#collapsible_if\n  = note: `#[warn(clippy::collapsible_if)]` on by default\nhelp: collapse nested if block\n  |\n4 ~     if a\n5 ~         && b {}\n  |\n";
    let (out, _, _) = diagnostic(raw, 0, true).unwrap();
    assert_has(&out, &["help: collapse nested if block", "4 ~     if a", "5 ~         && b {}"]);
}

#[test]
fn rustc_warnings_keep_their_lines_when_the_line_numbers_are_padded() {
    for (a, b) in [(8, 9), (9, 10), (99, 100)] {
        let w = b.to_string().len();
        let p = " ".repeat(w);
        let label = format!("warning: unreachable statement\n{p}--> src/main.rs:{b}:5\n{p} |\n{a:<w$} |     return;\n{p} |     ------ any code following this expression is unreachable\n{b} |     foo();\n{p} |     ^^^^^^ unreachable statement\n{p} |\n{p} = note: `#[warn(unreachable_code)]` on by default\n");
        let (out, _, _) = diagnostic(&label, 0, true).unwrap();
        assert_has(&out, &[&format!("{a:<w$} |     return;"), "any code following", &format!("{b} |     foo();")]);
        let fix = format!("warning: this `if` statement can be collapsed\n{p}--> src/main.rs:{a}:5\n{p} |\n{a:<w$} | /     if x {{\n{b} | |         if y {{}}\n{p} | |_____^\n{p} |\nhelp: collapse nested if block\n{p} |\n{a:<w$} ~     if x\n{b} ~         && y {{}}\n{p} |\n");
        let (out, _, _) = diagnostic(&fix, 0, true).unwrap();
        assert_has(&out, &["help: collapse nested if block", &format!("{a:<w$} ~     if x"), &format!("{b} ~         && y {{}}")]);
    }
}

#[test]
fn rustc_warnings_name_the_second_file_of_a_block() {
    let raw = "warning: field `b` is never read\n --> src/lib.rs:9:5\n  |\n7 | struct A {\n  |        - field in this struct\n9 |     b: u8,\n  |     ^\n  |\n ::: src/other.rs:3:1\n  |\n3 | use_a!();\n  | -------- in this macro invocation\n  |\n  = note: `#[warn(dead_code)]` on by default\n";
    let (out, _, _) = diagnostic(raw, 0, true).unwrap();
    assert_has(&out, &["::: src/other.rs:3:1\n3 | use_a!();\n", "in this macro invocation"]);
}

#[test]
fn rustc_pipe_row_help_survives() {
    let raw = "warning: variable does not need to be mutable\n --> src/main.rs:2:9\n  |\n2 |     let mut x = 1;\n  |         ----^\n  |         |\n  |         help: remove this `mut`\n  |\n  = note: `#[warn(unused_mut)]` on by default\n";
    let (out, _, _) = diagnostic(raw, 0, true).unwrap();
    assert_has(&out, &["[unused_mut]", "help: remove this `mut`"]);
}

#[test]
fn clippy_implied_lint_note_names_the_lint() {
    let raw = "error: unneeded `return` statement\n --> a.rs:1:1\n  |\n1 | x\n  |\n  = note: `-D clippy::needless_return` implied by `-D warnings`\n  = help: to override `-D warnings` add `#[allow(clippy::needless_return)]`\n";
    let (out, _, _) = diagnostic(raw, 1, true).unwrap();
    assert!(out.contains("[clippy::needless_return]") && out.contains("--> a.rs:1:1"), "{out}");
    assert!(!out.contains("implied by"), "{out}");
}

#[test]
fn rustc_errors_keep_codes_snippets_and_locations() {
    let raw = "   Compiling errcrate v0.1.0 (C:\\x)\nerror[E0308]: mismatched types\n --> src\\lib.rs:2:18\n  |\n2 |     let n: i32 = s;\n  |            ---   ^ expected `i32`, found `&str`\n  |            |\n  |            expected due to this\n\nerror[E0425]: cannot find function `undefined_fn` in this scope\n --> src\\lib.rs:7:5\n  |\n7 |     undefined_fn(3)\n  |     ^^^^^^^^^^^^ not found in this scope\n\nSome errors have detailed explanations: E0308, E0425.\nFor more information about an error, try `rustc --explain E0308`.\nerror: could not compile `errcrate` (lib) due to 2 previous errors\n";
    let (out, _, _) = diagnostic(raw, 101, true).unwrap();
    assert_has(&out, &[
        "error[E0308]: mismatched types",
        "error[E0425]: cannot find function `undefined_fn` in this scope",
        "--> src\\lib.rs:2:18",
        "--> src\\lib.rs:7:5",
        "expected `i32`, found `&str`",
        "expected due to this",
        "not found in this scope",
        "could not compile `errcrate` (lib) due to 2 previous errors",
    ]);
    assert!(!out.contains("Compiling") && !out.contains("detailed explanations") && !out.contains("--explain"), "{out}");
}

#[test]
fn cargo_test_failure_shows_the_stdout_block_and_the_result_once() {
    let raw = "\nrunning 7 tests\ntest tests::adds_ok_0 ... ok\ntest tests::adds_broken ... FAILED\ntest tests::adds_ok_3 ... ok\n\nfailures:\n\n---- tests::adds_broken stdout ----\n\nthread 'tests::adds_broken' (19364) panicked at src\\lib.rs:41:9:\nassertion `left == right` failed: math is hard\n  left: 4\n right: 5\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n\nfailures:\n    tests::adds_broken\n\ntest result: FAILED. 6 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n   Compiling okcrate v0.1.0 (C:\\x)\n    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.31s\n     Running unittests src\\lib.rs (C:\\x\\okcrate-3.exe)\nerror: test failed, to rerun pass `--lib`\n";
    let (out, omitted, clipped) = diagnostic(raw, 101, false).unwrap();
    assert_has(&out, &[
        "---- tests::adds_broken stdout ----",
        "panicked at src\\lib.rs:41:9",
        "math is hard",
        "left: 4",
        "right: 5",
        "test result: FAILED. 6 passed; 1 failed",
    ]);
    assert_eq!(out.matches("adds_broken").count(), 2, "{out}"); // block heading + panic line
    for gone in ["... FAILED", "RUST_BACKTRACE", "failures:", "error: test failed", "Finished", "Running"] {
        assert!(!out.contains(gone), "{gone}: {out}");
    }
    assert!(!clipped && omitted == 0 && !out.contains("omitted"), "{out}");
}

#[test]
fn cargo_test_without_stdout_block_keeps_the_failed_line_and_binary_clue() {
    let raw = "running 1 test\ntest slow ... FAILED\n\nfailures:\n    slow\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n\ntest result: ok. 3 passed; 0 failed; 0 ignored\nerror: test failed, to rerun pass `--test it`\n";
    let (out, _, _) = diagnostic(raw, 101, false).unwrap();
    assert_has(&out, &["test slow ... FAILED", "failures:", "    slow", "error: test failed, to rerun pass `--test it`"]);
}

#[test]
fn pytest_failure_drops_banners_and_repeated_where_but_keeps_facts() {
    let raw = "============================= test session starts =============================\nplatform win32 -- Python 3.12.6, pytest-9.0.2, pluggy-1.6.0\nrootdir: C:\\x\\py\nplugins: anyio-4.12.1, asyncio-1.3.0\nasyncio: mode=Mode.STRICT, debug=False, asyncio_default_fixture_loop_scope=None\ncollected 24 items\n\ntest_calc.py .......................F                                    [100%]\n\n================================== FAILURES ===================================\n_______________________________ test_total_bad ________________________________\n\n    def test_total_bad():\n>       assert total([1, 2, 3]) == 7\nE       assert 6 == 7\nE        +  where 6 = total([1, 2, 3])\n\ntest_calc.py:75: AssertionError\n=========================== short test summary info ===========================\nFAILED test_calc.py::test_total_bad - assert 6 == 7\n +  where 6 = total([1, 2, 3])\n======================== 1 failed, 23 passed in 0.30s =========================\n";
    let (out, omitted, clipped) = diagnostic(raw, 1, false).unwrap();
    assert_has(&out, &[
        "test_calc.py::test_total_bad:",
        "> assert total([1, 2, 3]) == 7",
        "E assert 6 == 7",
        "E  +  where 6 = total([1, 2, 3])",
        "test_calc.py:75: AssertionError",
        "1 failed, 23 passed in 0.30s",
    ]);
    assert_eq!(out.matches("where 6 = total").count(), 1, "{out}");
    for gone in ["platform", "rootdir", "plugins", "asyncio", "collected", "====", "____", "[100%]", "short test summary"] {
        assert!(!out.contains(gone), "{gone}: {out}");
    }
    assert!(!clipped && omitted == 0 && !out.contains("omitted"), "{out}");
}

#[test]
fn pytest_native_and_short_tracebacks_keep_every_frame_line() {
    let native = "=== FAILURES ===\n____ test_x ____\nTraceback (most recent call last):\n  File \"C:\\\\p\\\\test_x.py\", line 5, in test_x\n    assert f() == 2\nAssertionError: assert 1 == 2\n=== short test summary info ===\nFAILED test_x.py::test_x - AssertionError: assert 1 == 2\n=== 1 failed in 0.1s ===\n";
    let (out, omitted, clipped) = diagnostic(native, 1, false).unwrap();
    assert_has(&out, &["Traceback (most recent call last):", "File \"C:\\\\p\\\\test_x.py\", line 5, in test_x", "    assert f() == 2", "AssertionError: assert 1 == 2"]);
    assert!(!clipped && omitted == 0, "{out}");
    let short = "=== FAILURES ===\n____ test_y ____\ntest_y.py:7: in test_y\n    helper(2)\ntest_y.py:3: in helper\n    assert n == 3\nE   assert 2 == 3\n=== 1 failed in 0.1s ===\n";
    let (out, _, _) = diagnostic(short, 1, false).unwrap();
    assert_has(&out, &["test_y.py:7: in test_y", "    helper(2)", "test_y.py:3: in helper", "    assert n == 3", "E assert 2 == 3"]);
}

#[test]
fn pytest_failed_line_stays_when_its_test_has_no_block_and_e_indent_is_relative() {
    let raw = "=== FAILURES ===\n____ TestC.test_a[1-2] ____\n\n    def test_a(self):\n>       assert x == y\nE       assert 1 == 2\nE         + extra\nE       - more\n\ntest_c.py:9: AssertionError\n=== short test summary info ===\nFAILED test_c.py::TestC::test_a[1-2] - assert 1 == 2\nFAILED test_c.py::test_other - boom\n=== 2 failed in 0.1s ===\n";
    let (out, _, _) = diagnostic(raw, 1, false).unwrap();
    assert_has(&out, &["test_c.py::TestC::test_a[1-2]:", "> assert x == y", "E assert 1 == 2", "E   + extra", "E - more", "FAILED test_c.py::test_other - boom"]);
    assert!(!out.contains("FAILED test_c.py::TestC"), "{out}");
}

#[test]
fn should_panic_and_multiline_summary_failures_show_once() {
    let cargo = "test boom - should panic ... FAILED\n\nfailures:\n\n---- boom stdout ----\n\nthread 'boom' panicked at src/lib.rs:3:5:\nwrong\nnote: panic did not contain expected string\n\nfailures:\n    boom\n\ntest result: FAILED. 0 passed; 1 failed\n";
    let (out, _, _) = diagnostic(cargo, 101, false).unwrap();
    assert!(!out.contains("should panic ... FAILED") && out.contains("---- boom stdout ----"), "{out}");
    let py = "=== FAILURES ===\n____ test_d ____\n>       assert a == b\nE       AssertionError: assert {'b': 2} == {'b': 3}\nE         \nE         Differing items:\nE           {'b': 2} != {'b': 3}\n\ntest_d.py:6: AssertionError\n=== short test summary info ===\nFAILED test_d.py::test_d - AssertionError: assert {'b': 2} == {'b': 3}\n  \n  Differing items:\n    {'b': 2} != {'b': 3}\nSKIPPED [1] test_d.py:9: later\n=== 1 failed, 1 skipped in 0.1s ===\n";
    let (out, omitted, _) = diagnostic(py, 1, false).unwrap();
    assert_eq!(out.matches("Differing items").count(), 1, "{out}");
    // A blank `E` line stays in the run, so the explanation keeps its indent under the message.
    assert_has(&out, &["E AssertionError: assert {'b': 2} == {'b': 3}\nE\nE   Differing items:\nE     {'b': 2} != {'b': 3}\n", "SKIPPED [1] test_d.py:9: later"]);
    assert_eq!(omitted, 0, "{out}");
}

#[test]
fn pytest_captured_stdout_stays() {
    let raw = "=== FAILURES ===\n____ test_p ____\n\n    def test_p():\n        print('hello from test')\n>       assert 0\nE       assert 0\n\ntest_p.py:4: AssertionError\n----- Captured stdout call -----\n  hello from test\n=== 1 failed in 0.1s ===\n";
    let (out, _, _) = diagnostic(raw, 1, false).unwrap();
    assert_has(&out, &["----- Captured stdout call -----", "  hello from test", "test_p.py:4: AssertionError"]);
    assert!(!out.contains("def test_p"), "{out}");
}

#[test]
fn a_passing_build_keeps_its_located_warnings() {
    let out = "  P -> C:\\p\\bin\\P.dll\nC:\\p\\Program.cs(3,13): warning CS0168: The variable 'x' is declared but never used [C:\\p\\P.csproj]\n\nBuild succeeded.\n    1 Warning(s)\n    0 Error(s)\n\nTime Elapsed 00:00:02.08\n";
    let d = digest("dotnet build", out, "", 0).unwrap();
    assert!(d.stdout.contains("warning CS0168") && d.stdout.contains("1 Warning(s)"), "{}", d.stdout);
}

#[test]
fn unittest_errors_keep_their_heading_and_frames() {
    let raw = "E\n======================================================================\nERROR: test_x (app.tests.T)\n----------------------------------------------------------------------\nTraceback (most recent call last):\n  File \"/app/tests.py\", line 5, in test_x\n    1/0\nZeroDivisionError: division by zero\n\n----------------------------------------------------------------------\nRan 1 test in 0.001s\n\nFAILED (errors=1)\n";
    let (out, _, _) = diagnostic(raw, 1, false).unwrap();
    assert!(out.contains("ERROR: test_x (app.tests.T)"), "{out}");
    assert!(out.contains("File \"/app/tests.py\", line 5"), "{out}");
}

#[test]
fn install_output_keeps_summary_and_errors() {
    let ok = "npm warn deprecated a@1\nnpm warn deprecated b@1\nnpm warn deprecated c@1\n\nadded 120 packages, and audited 121 packages in 4s\n\n3 vulnerabilities (1 moderate, 2 high)\n";
    let (out, _, _) = diagnostic(ok, 0, true).unwrap();
    assert!(out.contains("added 120 packages") && out.contains("3 vulnerabilities"));
    assert!(out.contains("npm deprecated: a@1, b@1, c@1"));
    let pip = "Collecting x\n  Downloading x-1.whl (3 kB)\nWARNING: The script x.exe is installed in 'C:\\S' which is not on PATH.\nSuccessfully installed x-1\n";
    let (out, _, _) = diagnostic(pip, 0, true).unwrap();
    assert!(out.contains("not on PATH") && out.contains("Successfully installed x-1"));
    assert!(!out.contains("Downloading"));
    assert!(is_build("npm install left-pad") && is_build("pip install -r req.txt"));
    let bad = "ERROR: Could not find a version that satisfies the requirement nope\n";
    assert!(diagnostic(bad, 1, true).unwrap().0.contains("ERROR: Could not find"));
}

#[test]
fn go_test_v_keeps_failure_messages_and_drops_run_chatter() {
    let mut s = String::new();
    for i in 0..30 {
        s.push_str(&format!("=== RUN   TestOk{i}\n--- PASS: TestOk{i} (0.00s)\n"));
    }
    s.push_str("=== RUN   TestBad\n=== RUN   TestBad/sub\n    calc_test.go:54: got 2 want 3\n--- FAIL: TestBad/sub (0.00s)\n--- FAIL: TestBad (0.00s)\nFAIL\nFAIL\tgotest\t0.031s\nFAIL\n");
    let (out, _, _) = diagnostic(&s, 1, false).unwrap();
    assert!(out.contains("calc_test.go:54: got 2 want 3"), "{out}");
    assert!(out.contains("--- FAIL: TestBad/sub") && out.contains("gotest"));
    assert!(!out.contains("=== RUN") && !out.contains("TestOk"));
}

#[test]
fn located_errors_printed_twice_show_once_but_headers_do_not_merge() {
    let e = "P.cs(1,9): error CS0029: Cannot convert";
    let text = format!("{e} [x.csproj]\nwarning: noise\n{e} [x.csproj]\nBuild FAILED.\n{e} [x.csproj]\n");
    let (out, _, _) = diagnostic(&text, 1, true).unwrap();
    assert_eq!(out.matches("CS0029").count(), 1, "{out}");
    let rustc = "error[E0308]: mismatched types\n --> a.rs:1:1\n\nerror[E0308]: mismatched types\n --> b.rs:2:2\n";
    let (out, _, _) = diagnostic(rustc, 101, true).unwrap();
    assert_eq!(out.matches("E0308").count(), 2);
}

#[test]
fn pytest_and_vitest_summaries_are_kept() {
    assert!(summary_line("===== 1 failed, 2 passed in 0.4s ====="));
    assert!(summary_line("Test Files  1 failed | 2 passed (3)"));
    assert!(summary_line("Tests  1 failed | 4 passed (5)"));
    assert!(!summary_line("Tests are great"));
    assert!(!summary_line("=== RUN   TestX"));
}

/// What the caller sees: the digest's two streams, or `None` (generic compaction keeps the text).
fn reply(d: Option<Digest>) -> Option<String> {
    d.map(|d| format!("{}{}", d.stdout, d.stderr))
}

#[test]
fn go_test_keeps_the_package_that_did_not_build_and_its_compiler_error() {
    let so = "--- FAIL: TestAdd (0.00s)\n    a_test.go:8: got 3, want 4\nFAIL\nFAIL\texample.com/m/a\t0.003s\nok  \texample.com/m/b\t(cached)\nFAIL\texample.com/m/c [build failed]\n";
    let se = "# example.com/m/c [example.com/m/c.test]\nc\\c_test.go:6:14: undefined: nope\n";
    let (out, _, _) = diagnostic(&merge(so, se), 1, false).unwrap();
    for want in ["--- FAIL: TestAdd", "FAIL\texample.com/m/a", "FAIL\texample.com/m/c [build failed]", "c_test.go:6:14: undefined: nope"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    // Whatever the digest does with it, the reply must still say both packages failed.
    if let Some(r) = reply(digest("go test ./...", so, se, 1)) {
        assert!(r.contains("[build failed]") && r.contains("undefined: nope"), "{r}");
    }
}

#[test]
fn node_test_runner_keeps_failing_test_names_and_the_counts() {
    let raw = "\n> demo@1.0.0 test\n> node --test\n\n\u{2714} passes (0.5ms)\n\u{2716} adds numbers (1.2ms)\n  AssertionError [ERR_ASSERTION]: Expected values to be strictly equal:\n  \n  3 !== 4\n  \n      at TestContext.<anonymous> (a.test.js:5:10)\n\u{2716} also fails (0.3ms)\n  Error: nope\n      at TestContext.<anonymous> (a.test.js:9:10)\n\u{2139} tests 3\n\u{2139} suites 0\n\u{2139} pass 1\n\u{2139} fail 2\n\u{2139} cancelled 0\n\u{2139} skipped 0\n\u{2139} todo 0\n\u{2139} duration_ms 45.1\n\n\u{2716} failing tests:\n\ntest at a.test.js:3:1\n\u{2716} adds numbers (1.2ms)\n  AssertionError [ERR_ASSERTION]: Expected values to be strictly equal:\n";
    let (out, _, _) = diagnostic(raw, 1, false).unwrap();
    for want in ["\u{2716} adds numbers", "test at a.test.js:3:1", "\u{2139} tests 3", "\u{2139} fail 2", "a.test.js:5:10"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    assert!(!out.contains("passes (0.5ms)") && !out.contains("duration_ms"), "{out}");
}

#[test]
fn mocha_dotnet_and_maven_failures_keep_names_counts_and_places() {
    let mocha = "\n> demo@1.0.0 test\n> mocha\n\n\n  Calculator\n    \u{2714} adds\n    1) subtracts\n\n\n  1 passing (5ms)\n  1 failing\n\n  1) Calculator\n       subtracts:\n\n      AssertionError: expected 1 to equal 2\n      + expected - actual\n\n      -1\n      +2\n      \n      at Context.<anonymous> (test/calc.js:9:30)\n";
    let (out, _, _) = diagnostic(mocha, 1, false).unwrap();
    for want in ["1) subtracts", "1 failing", "1 passing", "1) Calculator", "test/calc.js:9:30"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let dotnet = "  Passed Adds [2 ms]\n  Failed Subtracts [3 ms]\n  Error Message:\n   Assert.Equal() Failure\n  Stack Trace:\n     at CalcTests.Subtracts() in /src/CalcTests.cs:line 14\n\nFailed!  - Failed:     1, Passed:     1, Skipped:     0, Total:     2\n";
    let (out, _, _) = diagnostic(dotnet, 1, false).unwrap();
    for want in ["Failed Subtracts [3 ms]", "CalcTests.cs:line 14", "Failed!  - Failed:     1"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let mvn = "[INFO] Running com.x.CalcTest\n[ERROR] Tests run: 3, Failures: 1, Errors: 0, Skipped: 0, Time elapsed: 0.05 s <<< FAILURE!\n[ERROR] subtracts  Time elapsed: 0.01 s  <<< FAILURE!\norg.opentest4j.AssertionFailedError: expected: <2> but was: <1>\n\tat com.x.CalcTest.subtracts(CalcTest.java:12)\n[INFO] Results:\n[ERROR] Failures: \n[ERROR]   CalcTest.subtracts:12 expected: <2> but was: <1>\n";
    let (out, _, _) = diagnostic(mvn, 1, false).unwrap();
    for want in ["Tests run: 3, Failures: 1", "CalcTest.java:12", "CalcTest.subtracts:12"] {
        assert!(out.contains(want), "{want}: {out}");
    }
}

#[test]
fn a_red_run_keeps_a_line_nobody_taught_the_digest_to_recognise() {
    // A made-up runner: the only line it knows is `FAILED`, yet the line naming the cause must stay.
    let raw = "   Compiling x v0.1.0\nrunning 2 tests\nFAILED t1\nlib.rs:9:5: left != right (3, 4)\nconnection to db:5432 refused\n\tdetail: error code 7\n";
    let (out, _, _) = diagnostic(raw, 3, false).unwrap();
    for want in ["lib.rs:9:5: left != right", "connection to db:5432 refused", "error code 7"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    assert!(!out.contains("Compiling x"), "{out}");
}

#[test]
fn a_script_line_that_starts_like_a_status_word_stays() {
    let raw = "\n> app@1.0.0 build\n> node build.mjs\n\nRunning codegen for schema.graphql\nUpdating client in src/gen (3 files)\nChecking database schema ... ok\nTests for the plugin are disabled: PLUGIN_TESTS is unset\nerror: expected an indented block\n";
    let (out, _, _) = diagnostic(raw, 1, true).unwrap();
    assert_has(&out, &["Running codegen", "Updating client", "Checking database schema ... ok", "Tests for the plugin"]);
    for l in [
        "   Compiling x v0.1.0", " Downloading crates ...", "  Installing qx v1.0.0", "   Doc-tests qx", "Downloading x-1.whl (3 kB)",
        "Installing collected packages: x", "test a ... ok", "Tests:       1 passed, 1 total", "      Tests  4 passed (5)",
    ] {
        assert!(routine_line(l), "{l}");
    }
}

#[test]
fn a_cut_of_a_few_lines_is_shown_instead() {
    let no_run = "   Compiling qx v1.0.0 (C:\\p\\qx)\n    Finished `test` profile [optimized] target(s) in 17.92s\n  Executable unittests src\\main.rs (target\\debug\\deps\\qx-4b1f.exe)\n";
    let esbuild = "\n> app@0.0.0 build\n> node build.mjs\n\n\u{2718} [ERROR] Could not resolve \"foo\"\n\n    src/index.ts:1:16:\n      1 \u{2502} import foo from \"foo\";\n        \u{2575}                 ~~~~~\n\n1 error\nerror: script \"build\" exited with code 1\n";
    let script = "   Compiling openssl-sys v0.9.99\nerror: failed to run custom build command for `openssl-sys v0.9.99`\n\nCaused by:\n  process didn't exit successfully: `build-script-main` (exit code: 101)\n  --- stdout\n  OPENSSL_DIR unset\n\n  --- stderr\n  Could not find directory of OpenSSL installation, and this `-sys` crate cannot\n  proceed without this knowledge.\n";
    for (raw, code, build, wants) in [
        (no_run, 0, false, &["qx-4b1f.exe"][..]),
        (esbuild, 1, true, &["src/index.ts:1:16:", "import foo from"]),
        (script, 101, true, &["OPENSSL_DIR unset", "Could not find directory of OpenSSL installation"]),
    ] {
        let (out, omitted, clipped) = diagnostic(raw, code, build).unwrap();
        assert_has(&out, wants);
        assert!(!clipped && omitted == 0 && !out.contains("omitted"), "{out}");
    }
    // A longer cut is made, and says so: many lines, or one of minified code.
    for (lines, n) in [("  detail\n".repeat(21), 21), (format!("  {}\n", "z".repeat(5_000)), 1)] {
        let (out, omitted, clipped) = diagnostic(&(lines + "error: boom\n"), 1, true).unwrap();
        assert_eq!((out, omitted, clipped), (format!("error: boom\n[qx] {n} diagnostic lines omitted\n"), n, true));
    }
}

#[test]
fn the_progress_rows_of_a_quiet_cargo_test_are_routine() {
    let dots = ".".repeat(86);
    let raw = format!("\nrunning 433 tests\n{dots}i 87/433\n{dots}. 174/433\n..i.\ntest result: ok. 431 passed; 0 failed; 2 ignored\n");
    let (out, omitted, clipped) = diagnostic(&raw, 0, false).unwrap();
    assert_eq!((out.as_str(), omitted, clipped), ("test result: ok. 431 passed; 0 failed; 2 ignored\n", 0, false));
    assert!(!routine_line("i") && !routine_line("step 3/4"));
}

#[test]
fn ignored_tests_of_a_green_run_are_routine_unless_they_say_why() {
    let raw = "running 3 tests\ntest a ... ok\ntest slow ... ignored\ntest net ... ignored, needs network\n\ntest result: ok. 1 passed; 0 failed; 2 ignored; 0 measured\n";
    let (out, omitted, clipped) = diagnostic(raw, 0, false).unwrap();
    assert!(out.contains("test net ... ignored, needs network") && !out.contains("test slow"), "{out}");
    assert!(out.contains("2 ignored") && omitted == 0 && !clipped, "{omitted} {out}");
    // A result line can end in `ignored` too: it is no row of a test.
    assert!(!routine_line("test result: ok. 2 passed; 1 ignored"));
}

#[test]
fn unknown_lines_of_a_red_run_never_push_out_the_failure() {
    let log = |a: usize, b: usize| (a..b).map(|i| format!("log {i}\n")).collect::<String>();
    let raw = format!("{}thread 't1' panicked at src/lib.rs:9:5\n{}", log(0, 300), log(300, 330));
    let (out, _, clipped) = diagnostic(&raw, 101, false).unwrap();
    assert!(out.contains("panicked at src/lib.rs:9:5"), "{out}");
    assert!(clipped);
}
