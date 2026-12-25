use super::*;

#[test]
fn wide_lines_within_the_line_budget_cannot_push_a_reply_past_the_client_cap() {
    // `call` runs a real tool call, which a server test's `SHUTDOWN` would cancel.
    let _server = server_lock();
    let dir = std::env::temp_dir().join(format!("qx-longline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), (0..150).map(|i| format!("{i} {}\n", "y".repeat(900))).collect::<String>()).unwrap();
    let cwd = dir.to_string_lossy().to_string();
    let r = client::scoped(Client::ClaudeCode, || call(json!({"program":"cmd","args":["/c","type","a.txt"],"cwd":cwd})));
    let text = r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(text.len() < 48_000, "{} bytes", text.len());
    assert!(text.contains("bytes omitted") && text.contains("full output:"), "{} bytes, tail {:?}", text.len(), &text[text.len().saturating_sub(300)..]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn full_mode_returns_what_the_client_accepts_and_caps_the_rest() {
    let _server = server_lock();
    let dir = std::env::temp_dir().join(format!("qx-fullmode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 40 KB in 400 lines: past the old 22 KB cap, under the client's limit.
    std::fs::write(dir.join("a.txt"), (0..400).map(|i| format!("{i:04} {}\n", "z".repeat(94))).collect::<String>()).unwrap();
    std::fs::write(dir.join("b.txt"), (0..800).map(|i| format!("{i:04} {}\n", "z".repeat(94))).collect::<String>()).unwrap();
    let cwd = dir.to_string_lossy().to_string();
    let text_of = |file: &str| {
        let r = client::scoped(Client::ClaudeCode, || {
            call(json!({"program":"cmd","args":["/c","type",file],"cwd":cwd,"mode":"full"}))
        });
        r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().to_string()
    };
    let t = text_of("a.txt");
    assert!(t.contains("0399 ") && !t.contains("bytes omitted"), "40 KB was cut: {} bytes", t.len());
    let t = text_of("b.txt"); // 80 KB: capped under the client limit, tail kept
    assert!(t.len() < crate::fsops::CLIENT_REPLY_BYTES && t.contains("bytes omitted") && t.contains("0799 "), "{} bytes", t.len());
    let _ = std::fs::remove_dir_all(&dir);
}

fn render_text(label: &str, cwd: &std::path::Path, code: i32, so: &str, se: &str) -> String {
    let ctx = RunCtx { label: label.into(), cwd: Some(cwd.to_path_buf()), full: false, guard_warning: None, cwd_note: None, history: None, repeat_hint: None };
    let out = exec::Outcome { code, stdout: so.into(), stderr: se.into(), elapsed: Duration::ZERO, timed_out: false, cut: false };
    render(out, "", &ctx, "").text
}

#[test]
fn a_failed_command_naming_a_missing_path_gets_a_did_you_mean_line() {
    let d = std::env::temp_dir().join(format!("qx-render-near-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("src")).unwrap();
    std::fs::write(d.join("src/read.rs"), "x").unwrap();
    let err = "cat: src/raed.rs: No such file or directory\n";
    let t = render_text("cat src/raed.rs", &d, 1, "", err);
    assert_eq!(t, format!("exit_code: 1\n[stderr]\n{err}[qx] src/raed.rs not found; did you mean: src/read.rs\n"));
    // A passing run, and a missing path with nothing near it, get nothing.
    assert!(!render_text("cat src/raed.rs", &d, 0, "", err).contains("did you mean"));
    assert!(!render_text("cat zzz/qqqq.xyz", &d, 1, "", "cat: zzz/qqqq.xyz: No such file or directory\n").contains("did you mean"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn failing_stdout_only_has_no_stream_header() {
    let d = std::env::temp_dir();
    let t = render_text("somecmd --render-hdr-a", &d, 1, "only out a\n", "");
    assert_eq!(t, "exit_code: 1\nonly out a\n");
    let t = render_text("somecmd --render-hdr-b", &d, 1, "out b\n", "err b\n");
    assert_eq!(t, "exit_code: 1\n[stdout]\nout b\n[stderr]\nerr b\n");
}

#[test]
fn short_runtime_traceback_gets_relative_paths() {
    let d = std::env::temp_dir().join("qx-render-rel");
    let script = d.join("app.py");
    let err = format!(
        "Traceback (most recent call last):\n  File \"{0}\", line 13, in <module>\n    f()\n  File \"{0}\", line 9, in f\n    g()\n  File \"{0}\", line 5, in g\n    1/0\nZeroDivisionError: division by zero\n",
        script.display()
    );
    // The script's own output names absolute paths on purpose: only the traceback is shortened.
    let printed: String = ["a.txt", "b.txt", "c.txt"].iter().map(|f| format!("{}\n", d.join(f).display())).collect();
    let t = render_text("python app.py", &d, 1, &printed, &err);
    assert!(t.contains("File \"app.py\", line 13"), "{t}");
    assert!(!t.contains(&format!("File \"{}", d.display())), "{t}");
    assert!(t.contains(&printed), "{t}");
}

#[test]
fn a_small_output_is_whole_however_many_lines_it_has() {
    let d = std::env::temp_dir();
    let seq: String = (1..=300).map(|i| format!("{i}\n")).collect();
    assert_eq!(render_text("somecmd --render-small-a", &d, 0, &seq, ""), seq);
    assert_eq!(render_text("somecmd --render-small-b", &d, 0, "", &seq), format!("[stderr]\n{seq}"));
    let long: String = (1..=300).map(|i| format!("{i} {}\n", "z".repeat(40 + i % 50))).collect();
    let t = render_text("somecmd --render-small-c", &d, 0, &long, "");
    assert!(t.contains("lines omitted") && t.contains("full output:") && t.len() < 12_000, "{t}");
}
