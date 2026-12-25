use super::*;

#[test]
fn runtime_failure_flags_cut_stdout_as_clipped() {
    // letters, not digits: lines that differ only in digits collapse into one
    let out: String = (0..100u8).map(|i| format!("step {}{}\n", (b'a' + i % 26) as char, (b'a' + i / 26) as char)).collect();
    let tb = "Traceback (most recent call last):\n  File \"a.py\", line 3, in <module>\nValueError: bad\n";
    let (o, _, _, clipped) = runtime_digest(&out, tb, 1).unwrap();
    assert!(clipped && o.contains("lines omitted"), "{o}");
    let (_, _, _, clipped) = runtime_digest("one\n", tb, 1).unwrap();
    assert!(!clipped);
}

#[test]
fn a_traceback_on_stdout_does_not_hide_stderr() {
    let tb = "Traceback (most recent call last):\n  File \"a.py\", line 3, in <module>\n    boom()\nValueError: bad\n";
    let (o, e, _, _) = runtime_digest(tb, "fatal: DB_URL missing in .env\n", 1).unwrap();
    assert!(o.contains("ValueError: bad"), "{o}");
    assert!(e.contains("fatal: DB_URL missing"), "{e}");
}

#[test]
fn python_traceback_keeps_the_log_line_before_it() {
    let raw = "warning: something\nTraceback (most recent call last):\n  File \"a.py\", line 3, in <module>\n    boom()\nValueError: bad\n";
    let (out, _, _) = traceback(raw).unwrap();
    assert!(out.contains("Traceback"));
    assert!(out.contains("ValueError: bad"));
    assert!(out.contains("warning: something"));
}

#[test]
fn node_stack_keeps_the_log_line_before_it() {
    let raw = "log line\nTypeError: x is not a function\n    at foo (a.js:1:2)\n    at bar (b.js:3:4)\n";
    let (out, _, _) = traceback(raw).unwrap();
    assert!(out.contains("TypeError"));
    assert!(out.contains("at foo"));
    assert!(out.contains("log line"));
}

#[test]
fn node_keeps_the_file_and_line_above_the_caret() {
    let raw = "/proj/app.js:3\nconst x = ;\n          ^\n\nSyntaxError: Unexpected token ';'\n    at internalCompileFunction (node:internal/vm:76:18)\n";
    let (out, _, _) = traceback(raw).unwrap();
    assert!(out.starts_with("/proj/app.js:3\nconst x = ;\n"), "{out}");
}

#[test]
fn python_exception_line_survives_whatever_its_name() {
    let raw = "Traceback (most recent call last):\n  File \"a.py\", line 3, in <module>\n    next(it)\nStopIteration\n";
    let (out, _, _) = traceback(raw).unwrap();
    assert!(out.contains("StopIteration"), "{out}");
    let chained = "Traceback (most recent call last):\n  File \"a.py\", line 1, in f\nKeyError: 'k'\n\nDuring handling of the above exception, another exception occurred:\n\nTraceback (most recent call last):\n  File \"a.py\", line 2, in g\nMyAppFailure: gave up\n";
    let (out, _, _) = traceback(chained).unwrap();
    assert!(out.contains("KeyError: 'k'") && out.contains("MyAppFailure: gave up"), "{out}");
    let unit = "FAIL: test_x (t.T)\n----\nTraceback (most recent call last):\n  File \"t.py\", line 3, in test_x\nAssertionError: 1 != 2\n\n----\nRan 1 test in 0.001s\n\nFAILED (failures=1)\n";
    assert!(traceback(unit).is_none());
}

#[test]
fn a_log_line_before_a_python_traceback_is_kept() {
    let se = "INFO:root:connecting\nERROR:root:database refused connection at 10.0.0.7:5432 (attempt 3 of 3)\nTraceback (most recent call last):\n  File \"job.py\", line 9, in <module>\n    run()\nRuntimeError: job aborted\n";
    let (_, e, _, _) = runtime_digest("", se, 1).unwrap();
    assert!(e.contains("ERROR:root:database refused connection"), "{e}");
    assert!(e.contains("RuntimeError: job aborted"), "{e}");
    // Many log lines: the traceback and the nearest lines stay, and the cut says so (so it is spooled).
    let many: String = (0..100u8)
        .map(|i| format!("log {}{} of the batch\n", (b'a' + i % 26) as char, (b'a' + i / 26) as char))
        .collect();
    let (_, e, _, clipped) = runtime_digest("", &format!("{many}{se}"), 1).unwrap();
    assert!(e.contains("database refused") && e.contains("RuntimeError: job aborted"), "{e}");
    assert!(clipped, "a cut that is not flagged is never spooled");
    assert!(e.lines().count() < 100, "{}", e.lines().count());
}

#[test]
fn a_traceback_too_long_to_show_keeps_the_exception_and_the_last_frame() {
    let frames: String = (0..60).map(|i| format!("  File \"C:\\p\\m{i}.py\", line {i}, in f{i}\n    return g(x)\n           ^^^^\n")).collect();
    let raw = format!("Traceback (most recent call last):\n{frames}KeyError: 'customer_id'\n");
    let (out, _, clipped) = traceback(&raw).unwrap();
    assert_has(&out, &["m0.py", "m59.py", "KeyError: 'customer_id'", "lines omitted"]);
    assert!(clipped && out.lines().count() < 160, "{out}");
}
