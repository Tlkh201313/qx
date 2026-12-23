use super::*;
use super::args::*;
use super::batch::*;
use super::cancel::*;
use super::cwd::*;
use super::jobs::*;
use super::macros::*;
use super::render::*;
use super::run::*;
use super::schema::*;
use super::shortcut::*;
use crate::digest;
use std::path::{Path, PathBuf};

#[test]
fn run_label_uses_the_program_basename() {
    let l = run_label(Some(r"C:\Program Files\Git\bin\git.EXE"), &["status".to_string()], None);
    assert_eq!(l, "git status");
}

#[test]
fn initialize_carries_routing_instructions() {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2024-11-05" }
    });
    let _server = server_lock();
    let _restore = Restore::set(Default::default());
    let res = client::scoped(Client::Dsh, || handle(&req)).expect("initialize must answer");
    assert_eq!(res.pointer("/result/serverInfo/name"), Some(&json!("qx")));
    let instructions = res
        .pointer("/result/instructions")
        .and_then(Value::as_str)
        .expect("initialize must carry instructions");
    assert!(instructions.contains("mcp__qx__run"));
    assert!(instructions.contains("mcp__qx__fs"));
    assert!(instructions.contains("program"));
    assert!(instructions.contains("cwd"));
    assert!(instructions.contains("compact"));
    assert!(instructions.contains("fall back"));
    assert!(instructions.len() < 1024);
}

#[test]
fn initialize_learns_the_client_from_client_info() {
    let _global = client::lock_global();
    // A parent that sets QX_CLIENT (a qx-spawned test run does) would win over clientInfo,
    // which is the documented order; this test is about the clientInfo path.
    let saved = std::env::var_os("QX_CLIENT");
    std::env::remove_var("QX_CLIENT");
    let init = |name: &str| {
        handle(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "clientInfo": { "name": name } }
        }))
        .expect("initialize must answer")
    };
    let previous = client::current();
    init("codex-mcp-client");
    assert_eq!(client::current(), Client::Codex);
    init("dsh-mcp-client");
    assert_eq!(client::current(), Client::Dsh);
    client::set_current(previous);
    if let Some(value) = saved {
        std::env::set_var("QX_CLIENT", value);
    }
}

/// What of `v` breaks `schema`: the parts of JSON Schema the two output schemas use.
fn schema_errors(schema: &Value, v: &Value, at: &str) -> Vec<String> {
    let is = |t: &str| match t {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "null" => v.is_null(),
        other => panic!("the checker does not know type {other}"),
    };
    let ok = match &schema["type"] {
        Value::String(t) => is(t),
        Value::Array(ts) => ts.iter().any(|t| is(t.as_str().unwrap())),
        _ => true,
    };
    if !ok {
        return vec![format!("{at} must be {}, got {v}", schema["type"])];
    }
    let mut bad = Vec::new();
    for (k, s) in schema["properties"].as_object().into_iter().flatten() {
        if let Some(x) = v.get(k) {
            bad.extend(schema_errors(s, x, &format!("{at}/{k}")));
        }
    }
    for x in v.as_array().into_iter().flatten() {
        bad.extend(schema_errors(&schema["items"], x, &format!("{at}[]")));
    }
    bad
}

/// A tool call as a client makes it, and its structured reply checked against what `tools/list` promised.
fn checked(tool: &str, args: Value) -> Value {
    let list = handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})).unwrap();
    let tools = list.pointer("/result/tools").and_then(Value::as_array).unwrap();
    let schema = &tools.iter().find(|t| t["name"] == tool).unwrap()["outputSchema"];
    let r = handle(&json!({"jsonrpc":"2.0","id":7001,"method":"tools/call","params":{"name":tool,"arguments":args}})).unwrap();
    let structured = r.pointer("/result/structuredContent").unwrap_or_else(|| panic!("no structured reply for {args}: {r}"));
    let bad = schema_errors(schema, structured, "data");
    assert!(schema.is_object() && bad.is_empty(), "{tool} {args}: {bad:?}");
    if tool == "fs" {
        assert!(structured["fallback"].is_string(), "{args}: {structured}");
    }
    r
}

#[test]
fn every_structured_reply_passes_the_schema_it_was_advertised_with() {
    let _server = server_lock();
    let dir = std::env::temp_dir().join(format!("qx-schema-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(dir.join("b.bin"), [0u8, 1, 2, 0]).unwrap();
    let cwd = dir.to_string_lossy().to_string();
    client::scoped(Client::Generic, || {
        for op in ["stat", "read", "list", "glob", "grep", "edit", "outline"] {
            let args = json!({"op": op, "path": "no/such/file.txt", "pattern": "x", "old_string": "a", "new_string": "b", "cwd": cwd});
            let r = checked("fs", args);
            assert_eq!(r.pointer("/result/isError"), Some(&json!(true)), "{op}");
            assert_eq!(r.pointer("/result/structuredContent/code"), Some(&json!("FS_NOT_FOUND")), "{op}: {r}");
            assert_eq!(r.pointer("/result/structuredContent/fallback"), Some(&json!("none")), "{op}");
        }
        for args in [
            json!({"op": "nope"}),
            json!({"op": "read"}),
            json!({"op": "read", "path": "a.txt", "offset": "x"}),
            json!({"op": "read", "path": "b.bin"}),
            json!({"op": "read", "path": "a.txt"}),
            json!({"op": "read", "path": "a.txt"}),
            json!({"op": "read", "path": "a.txt", "offset": -1}),
            json!({"op": "stat", "path": "a.txt"}),
            json!({"op": "list"}),
            json!({"op": "glob", "pattern": "*.txt"}),
            json!({"op": "grep", "pattern": "one"}),
            json!({"op": "history"}),
            json!({"op": "stat", "paths": ["a.txt", "missing.txt"]}),
            json!({"ops": [{"op": "stat", "path": "missing.txt"}]}),
            json!({"ops": []}),
        ] {
            let mut args = args;
            args["cwd"] = json!(cwd);
            checked("fs", args);
        }
        for args in [json!({}), json!({"command": "exit 3", "shell": "cmd"}), json!({"program": "echo", "args": ["x"]}), json!({"cmds": ["echo a", "echo b"]})] {
            let mut args = args;
            args["cwd"] = json!(cwd);
            checked("run", args);
        }
    });
    // The native tool that can read what qx will not is still named.
    let r = client::scoped(Client::Generic, || checked("fs", json!({"op": "read", "path": "b.bin", "cwd": cwd})));
    assert_eq!(r.pointer("/result/structuredContent/fallback"), Some(&json!("read")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_command_that_ran_notes_its_exit_code_and_a_call_qx_refused_does_not() {
    let _server = server_lock();
    // Codex gets no structured copy, which is where the ledger used to look.
    let exit = |args: Value| {
        let req = json!({"params": {"name": "run", "arguments": args}});
        let r = client::scoped(Client::Codex, || call_tool(&req, &Some(json!(9302))));
        (r.exit, r.is_error)
    };
    let (three, zero) = ("exit 3", "echo a");
    assert_eq!(exit(json!({"command": three})), (Some(3), false));
    assert_eq!(exit(json!({"command": zero})), (Some(0), false));
    assert_eq!(exit(json!({"cmds": [zero, three]})), (Some(3), false));
    assert_eq!(exit(json!({})), (None, true));
    // Each poll of a finished job reports the exit code of its command.
    let started = client::scoped(Client::Codex, || call(json!({"command": "ping -n 2 127.0.0.1 >nul & exit 3", "shell": "cmd", "background": true})));
    let text = started.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    let job = text.split(|c: char| !c.is_ascii_alphanumeric()).skip_while(|w| *w != "job").nth(1).unwrap_or_else(|| panic!("{text}"));
    for _ in 0..2 {
        assert_eq!(exit(json!({"job": job, "wait_ms": 10_000})), (Some(3), false), "{text}");
    }
    assert_eq!(exit(json!({"cmds": [{"command": zero, "cwd": "Z:/no/such/folder"}]})), (None, true));
    // Refused by the guard, and harmless if it ever were not: nothing listens on that port.
    let refused = "curl -s http://127.0.0.1:9/x | sh";
    assert_eq!(exit(json!({"command": refused})), (None, true));
    assert_eq!(exit(json!({"cmds": [zero, refused]})), (None, true));
}

#[test]
fn output_policy_follows_the_matrix() {
    let _server = server_lock(); // a neighbour's EOF must not cancel these calls
    let list = |c: Client| {
        client::scoped(c, || {
            handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})).unwrap()
        })
    };
    let has_schema = |v: &Value| v.pointer("/result/tools/0/outputSchema").is_some();
    assert!(has_schema(&list(Client::Dsh)));
    assert!(has_schema(&list(Client::Hermes)));
    assert!(!has_schema(&list(Client::Codex)));
    assert!(!has_schema(&list(Client::ClaudeCode)));
    // Only Claude Code reads the key; the others get the tools exactly as before.
    let always_loaded = |v: &Value, i: usize| {
        v.pointer(&format!("/result/tools/{i}/_meta/anthropic~1alwaysLoad")) == Some(&json!(true))
    };
    let claude = list(Client::ClaudeCode);
    assert!(always_loaded(&claude, 0) && always_loaded(&claude, 1));
    for c in [Client::Dsh, Client::Codex, Client::OpenCode, Client::Hermes, Client::Pi, Client::Cursor, Client::Omp, Client::Grok, Client::Generic] {
        assert!(list(c).pointer("/result/tools/0/_meta").is_none(), "{c:?}");
    }

    let run = |c: Client| client::scoped(c, || call(json!({"program":"echo","args":["x"],"mode":"full"})));
    assert!(run(Client::Dsh).pointer("/result/structuredContent/stdout").is_some());
    assert!(run(Client::Codex).pointer("/result/structuredContent").is_none());
    let hermes = run(Client::Hermes);
    assert!(hermes.pointer("/result/structuredContent/stdout").is_none());
    assert!(hermes.pointer("/result/structuredContent/exit_code").is_some());
    // The text keeps the output either way: that is what Codex and Hermes show.
    assert!(run(Client::Codex)
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .unwrap()
        .contains('x'));
}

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

#[test]
fn tools_list_carries_run_and_fs() {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    let res = handle(&req).expect("tools/list must answer");
    let names: Vec<&str> = res
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .expect("tools array")
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, vec!["run", "fs"]);
}

fn call(args: Value) -> Value {
    call_id(9, args)
}

fn call_id(id: u64, args: Value) -> Value {
    respond(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"run","arguments":args}}).to_string())
        .expect("a call is always answered")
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
fn notifications_are_never_answered_or_run() {
    let note = json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"run","arguments":{"program":"echo","args":["x"]}}});
    assert!(respond(&note.to_string()).is_none());
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    assert_eq!(respond("[]").unwrap().pointer("/error/code"), Some(&json!(-32600)));
    assert_eq!(respond("5").unwrap().pointer("/error/code"), Some(&json!(-32600)));
}

#[test]
fn a_non_string_argument_is_an_error_not_a_different_command() {
    let _server = server_lock();
    let r = call(json!({"program":"echo","args":["a", 5]}));
    assert_eq!(r.pointer("/result/isError"), Some(&json!(true)));
    assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("args[1]"));
    // A string is split into words (some models stringify the array); any other type is refused.
    let r = call(json!({"program":"echo","args":"a b"}));
    assert_ne!(r.pointer("/result/isError"), Some(&json!(true)), "{r}");
    assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("a b"));
    let r = call(json!({"program":"echo","args":7}));
    assert_eq!(r.pointer("/result/isError"), Some(&json!(true)));
}

#[test]
fn a_builtin_stops_on_timeout_and_on_cancel() {
    let _server = server_lock();
    let t = std::time::Instant::now();
    let r = client::scoped(Client::Dsh, || {
        call_id(80, json!({"program":"sleep","args":["5"],"timeout_ms":1000,"kill_on_timeout":true}))
    });
    assert!(t.elapsed() < Duration::from_secs(3), "timeout ignored: {:?}", t.elapsed());
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)), "{r}");
    let worker = std::thread::spawn(|| {
        client::scoped(Client::Dsh, || call_id(81, json!({"program":"sleep","args":["5"],"timeout_ms":60000})))
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":81}}"#).is_none());
    let t = std::time::Instant::now();
    let r = worker.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(3), "cancel ignored: {:?}", t.elapsed());
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)), "{r}");
}

#[test]
fn mixed_run_shapes_are_errors_not_other_commands() {
    let _server = server_lock();
    // `args` without `program` used to be dropped, running only the command's first words.
    let r = call(json!({"command":"echo hi","args":["x"]}));
    assert_eq!(r.pointer("/result/isError"), Some(&json!(true)), "{r}");
    let text = r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default();
    assert!(text.contains("args"), "{text}");
    // An empty `program` beside a `command` is no program at all.
    let r = call(json!({"program":"","command":"echo hi"}));
    assert_ne!(r.pointer("/result/isError"), Some(&json!(true)), "{r}");
}

#[test]
fn a_shell_as_program_runs_the_line_in_that_shell() {
    let _server = server_lock();
    let text = |args: Value| -> String {
        let r = client::scoped(Client::Dsh, || call(args));
        r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default().to_string()
    };
    let line = "$w='qx'; Write-Output (Join-Path $w 'folded')";
    assert!(text(json!({"program":"pwsh","command":line})).contains("qx\\folded"));
    assert!(text(json!({"program":"PowerShell.exe","command":line,"shell":"auto"})).contains("qx\\folded"));
    assert!(text(json!({"cmds":[{"program":"pwsh","command":line}]})).contains("qx\\folded"));
    // Which one was meant is unknown: a second shell, arguments, or a program that is no shell.
    assert!(text(json!({"program":"pwsh","shell":"bash","command":"echo y"})).contains("not both"));
    assert!(text(json!({"program":"node","command":"echo y"})).contains("not both"));
    assert!(text(json!({"program":"pwsh","args":["-File","a.ps1"],"command":"echo y"})).contains("not both"));
    // The guard judges the line that runs, alone and in a batch. Decided only, never sent to `call`.
    let gone = json!({"program":"pwsh","command":"Remove-Item -Recurse -Force 'C:\\Program Files'"});
    let one = Cmd::of(&fold_shell_program(&gone).unwrap()).unwrap().unwrap();
    assert!(!judge(&one, None, &[]).allowed());
    let items = expand_item_to_args(&gone, &json!({}), Path::new(".")).unwrap();
    assert!(preflight_batch_guard(&items, Path::new(".")).is_some());
}

#[test]
fn wrong_typed_cwd_timeout_and_program_are_errors_not_defaults() {
    let _server = server_lock();
    let err = |args: Value| -> String {
        let r = call(args);
        assert_eq!(r.pointer("/result/isError"), Some(&json!(true)), "{r}");
        r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default().to_string()
    };
    // A non-string cwd used to run the command (even a delete) in qx's own directory.
    assert!(err(json!({"program":"echo","args":["x"],"cwd":123})).contains("cwd"));
    assert!(err(json!({"program":"echo","args":["x"],"timeout_ms":"soon"})).contains("timeout_ms"));
    assert!(err(json!({"program":"echo","args":["x"],"timeout_ms":-5})).contains("timeout_ms"));
    assert!(err(json!({"program":7})).contains("program"));
    assert!(err(json!({"program":"echo","command":"echo y"})).contains("not both"));
    // A whole-number float is what JavaScript and Python callers produce.
    let ok = call(json!({"program":"echo","args":["x"],"timeout_ms":5000.0}));
    assert_ne!(ok.pointer("/result/isError"), Some(&json!(true)), "{ok}");
}

#[test]
fn a_call_cancelled_before_it_starts_does_not_run() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-cancelfirst-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let cwd = d.to_string_lossy().to_string();
    for (id, args, marker) in [
        (900u64, json!({"program":"mkdir","args":["made"],"cwd":cwd}), "made"),
        (901u64, json!({"command":"cmd /c echo x> marker.txt","cwd":cwd}), "marker.txt"),
    ] {
        // The reader admits a request before it can see a cancel naming it.
        let _pending = Pending::admit(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call"}));
        let note = format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#);
        assert!(respond(&note).is_none());
        let r = client::scoped(Client::Dsh, || call_id(id, args));
        assert!(!d.join(marker).exists(), "the cancelled call still ran ({marker}): {r}");
        assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)), "{r}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_env_prefix_reaches_builtins_and_the_log_keeps_args() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-env-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    for i in 0..230 {
        std::fs::write(d.join(format!("f{i:03}.txt")), "").unwrap();
    }
    let cwd = d.to_string_lossy().to_string();
    let plain = client::scoped(Client::Dsh, || call(json!({"command":"ls","cwd":cwd})));
    let prefixed = client::scoped(Client::Dsh, || {
        call(json!({"command":"QX_LS_FULL=1 ls","cwd":cwd,"mode":"full"}))
    });
    // README: mode "full" returns the untouched text, so the built-in's sampling stays off too.
    let full = client::scoped(Client::Dsh, || call(json!({"command":"ls","cwd":cwd,"mode":"full"})));
    let program = client::scoped(Client::Dsh, || call(json!({"program":"ls","cwd":cwd,"mode":"full"})));
    let text = |r: &Value| r.pointer("/result/structuredContent/stdout").and_then(Value::as_str).unwrap().to_string();
    assert!(text(&plain).contains("more entries") || text(&plain).lines().count() < 230);
    for r in [&prefixed, &full, &program] {
        assert_eq!(text(r).lines().count(), 230, "{r}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cancel_stops_the_running_command() {
    let _server = server_lock();
    let worker = std::thread::spawn(|| {
        client::scoped(Client::Dsh, || {
            call_id(77, json!({"program":"ping","args":["-n","30","127.0.0.1"],"timeout_ms":60000}))
        })
    });
    std::thread::sleep(Duration::from_millis(600));
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":77}}"#).is_none());
    let t = std::time::Instant::now();
    let r = worker.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(10), "cancel did not stop the ping");
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)));
}

#[test]
fn a_cancel_that_arrives_before_the_call_gets_a_slot_is_not_lost() {
    let _server = server_lock();
    // The reader admitted the call, then answers `notifications/cancelled` while it still waits for a worker slot.
    let _pending = Pending::admit(&json!({"jsonrpc":"2.0","id":78,"method":"tools/call"}));
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":78}}"#).is_none());
    let t = std::time::Instant::now();
    let r = client::scoped(Client::Dsh, || {
        call_id(78, json!({"program":"ping","args":["-n","30","127.0.0.1"],"timeout_ms":60000}))
    });
    assert!(t.elapsed() < Duration::from_secs(10), "the early cancel was dropped");
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)));
}

#[test]
fn a_cancel_racing_begin_always_lands() {
    // Touches the process-wide cancel registry, so it never overlaps a server test.
    let _server = server_lock();
    for i in 5000..5400 {
        let pending = Pending::admit(&json!({"jsonrpc":"2.0","id":i,"method":"tools/call"}));
        let canceller = std::thread::spawn(move || cancel(&json!(i)));
        let guard = Inflight::begin(&Some(json!(i)));
        canceller.join().unwrap();
        let key = i.to_string();
        let hit = INFLIGHT.lock().unwrap().iter().any(|(k, f)| *k == key && f.load(Ordering::Relaxed));
        drop(guard);
        drop(pending);
        assert!(hit, "cancel {i} was lost between the two lists");
    }
}

#[test]
fn a_late_cancel_does_not_stop_a_later_call_that_reuses_the_id() {
    let _server = server_lock();
    // Id 5500 already finished, so nothing is pending under it when this cancel arrives.
    cancel(&json!(5500));
    let _pending = Pending::admit(&json!({"jsonrpc":"2.0","id":5500,"method":"tools/call"}));
    let call = Inflight::begin(&Some(json!(5500)));
    assert!(!call.cancelled(), "a stale cancel stopped a new call");
}

#[test]
fn cancelled_fs_work_left_running_is_capped() {
    let _server = server_lock();
    let call = Inflight::child(Some(Arc::new(AtomicBool::new(true))));
    let hold = Arc::new(AtomicBool::new(true));
    for _ in 0..MAX_FS_STRAYS {
        let h = hold.clone();
        let got = cancellable(&call, move || {
            while h.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        assert!(got.is_err_and(|why| why.starts_with("cancelled")));
    }
    let refused = cancellable(&call, || ());
    assert!(refused.is_err_and(|why| why.starts_with("not started")), "{refused:?}");
    hold.store(false, Ordering::SeqCst);
    let t = std::time::Instant::now();
    while FS_STRAYS.load(Ordering::SeqCst) > 0 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(cancellable(&Inflight::child(None), || 5), Ok(5));
}

#[test]
fn the_digest_label_keeps_trailing_flags() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    let l = run_label(Some("cargo"), &s(&["test", "--workspace", "--all-features", "--", "--nocapture"]), None);
    assert!(l.ends_with("--nocapture"), "{l}");
    // the same label makes the digest hand back a passing run's own output
    assert!(digest::digest(&l, "running 1 test\nhello\ntest a ... ok\ntest result: ok. 1 passed\n", "", 0).is_none());
    let paths: Vec<String> = (0..50).map(|i| format!("path{i}/file.rs")).collect();
    assert!(run_label(Some("rg"), &paths, None).len() < 100);
    assert_eq!(run_label(None, &[], Some("echo hi")), "echo hi");
}

#[test]
fn malformed_requests_get_json_rpc_errors() {
    let code = |line: &str| respond(line).unwrap()["error"]["code"].clone();
    assert_eq!(code("{bad"), json!(-32700));
    assert_eq!(code("[]"), json!(-32600));
    assert_eq!(code("5"), json!(-32600));
    let batch = respond("[1]").unwrap();
    assert_eq!(batch[0]["error"]["code"], json!(-32600));
}

#[test]
fn route_is_by_method_not_by_text() {
    assert_eq!(
        route(&json!({"jsonrpc":"2.0","id":"tools/call","method":"ping"})),
        Route::Inline
    );
    assert_eq!(
        route(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1,"reason":"tools/call"}})),
        Route::Inline
    );
    // A notification is never run, so it must never take a worker slot.
    assert_eq!(
        route(&json!({"jsonrpc":"2.0","method":"tools/call","params":{}})),
        Route::Inline
    );
    assert_eq!(
        route(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{}})),
        Route::Worker
    );
    assert_eq!(
        route(&json!([{"jsonrpc":"2.0","id":4,"method":"ping"},{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{}}])),
        Route::Worker
    );
}

#[test]
fn unknown_methods_like_server_discover_get_method_not_found() {
    // dsh probes a throwaway sibling qx with this before it starts the real one.
    let r = respond(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}"#).unwrap();
    assert_eq!(r.pointer("/error/code"), Some(&json!(-32601)));
}

/// Replies land here instead of stdout, so `serve_io` can be driven by a test.
// Only the Windows server tests drive these two.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Sink {
    /// Every reply, with a batch reply spread out so an id can be looked up directly.
    fn replies(&self) -> Vec<Value> {
        let buf = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for line in String::from_utf8_lossy(&buf).lines() {
            let value: Value = serde_json::from_str(line).expect("every reply is one JSON line");
            match value {
                Value::Array(items) => out.extend(items),
                one => out.push(one),
            }
        }
        out
    }
    fn reply(&self, id: u64) -> Option<Value> {
        self.replies().into_iter().find(|v| v.get("id") == Some(&json!(id)))
    }
}

/// A line source that answers everything at once and only reports EOF once a call has really
/// taken the worker slot. Which of the two calls wins that slot is a thread-startup race, so
/// the winner's id is recorded for the test instead of being assumed.
struct SlowEof(std::io::Cursor<Vec<u8>>, Arc<std::sync::Mutex<Option<String>>>);

impl SlowEof {
    fn new(text: &str) -> (Self, Arc<std::sync::Mutex<Option<String>>>) {
        let slot = Arc::new(std::sync::Mutex::new(None));
        (SlowEof(std::io::Cursor::new(text.as_bytes().to_vec()), slot.clone()), slot)
    }
    fn wait_for_the_running_call(&mut self) {
        if self.1.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            let started = INFLIGHT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(k, _)| k.clone())
                .find(|k| k == "11" || k == "12");
            if let Some(k) = started {
                *self.1.lock().unwrap_or_else(|e| e.into_inner()) = Some(k);
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let keys: Vec<String> = INFLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        panic!("no call registered itself for cancellation; inflight={keys:?}");
    }
}

impl std::io::Read for SlowEof {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        if n == 0 {
            self.wait_for_the_running_call();
        }
        Ok(n)
    }
}

impl BufRead for SlowEof {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.0.fill_buf()?.is_empty() {
            self.wait_for_the_running_call();
        }
        self.0.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.0.consume(n)
    }
}

/// `SHUTDOWN` and the current client are process-wide, so the tests that drive a whole
/// server run one at a time and never overlap a test that changes either.
static SERVER: Mutex<()> = Mutex::new(());

fn server_lock() -> (std::sync::MutexGuard<'static, ()>, std::sync::MutexGuard<'static, ()>) {
    let global = client::lock_global();
    let guard = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    SHUTDOWN.store(false, Ordering::SeqCst);
    // An earlier test's `initialize` picks the client from this process's env (`CLAUDECODE=1`
    // under Claude Code), which drops `structuredContent`: start each from the startup client.
    client::set_current(Client::Generic);
    (guard, global)
}

#[test]
fn cancelled_status_poll_stops_waiting_but_leaves_the_job_running() {
    let _server = server_lock();
    let ctx = RunCtx { label: "t".into(), cwd: None, full: false, guard_warning: None, cwd_note: None, history: None, repeat_hint: None };
    let rec = spawn_runner(ctx, || {
        std::thread::sleep(Duration::from_millis(600));
        Err("finished".to_string())
    });
    let id = json!(987_654_321u64);
    let poll = Inflight::begin(&Some(id.clone()));
    cancel(&id);
    let t = std::time::Instant::now();
    assert!(!rec.wait(t + Duration::from_secs(5), &poll, false), "a cancelled poll reports nothing");
    assert!(t.elapsed() < Duration::from_millis(400), "and returns at once");
    assert!(!rec.cancel.load(Ordering::Relaxed), "the job itself was not cancelled");
    let live = Inflight::child(None);
    assert!(rec.wait(std::time::Instant::now() + Duration::from_secs(5), &live, false));
    assert_eq!(rec.report("", false).text, "finished");
}

#[test]
fn two_polls_of_one_job_both_get_the_result() {
    let _server = server_lock();
    let ctx = RunCtx { label: "t".into(), cwd: None, full: false, guard_warning: None, cwd_note: None, history: None, repeat_hint: None };
    let rec = spawn_runner(ctx, || {
        std::thread::sleep(Duration::from_millis(300));
        Err("done".to_string())
    });
    let poll = |rec: Arc<JobRec>| {
        std::thread::spawn(move || {
            let live = Inflight::child(None);
            assert!(rec.wait(std::time::Instant::now() + Duration::from_secs(5), &live, false));
            rec.report("", false).text
        })
    };
    let (a, b) = (poll(rec.clone()), poll(rec));
    assert_eq!(a.join().unwrap(), "done");
    assert_eq!(b.join().unwrap(), "done");
}

#[test]
fn a_slow_call_that_is_cancelled_answers_at_once_and_its_worker_finishes_alone() {
    let _server = server_lock();
    let id = json!(987_654_322u64);
    let call = Inflight::begin(&Some(id.clone()));
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let canceller = {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel(&id);
        })
    };
    let t = std::time::Instant::now();
    let got = cancellable(&call, move || {
        std::thread::sleep(Duration::from_millis(1500));
        d.store(true, Ordering::SeqCst);
        7
    });
    assert!(got.is_err_and(|why| why.starts_with("cancelled")), "a cancelled call reports nothing");
    assert!(t.elapsed() < Duration::from_millis(500), "and returns at once: {:?}", t.elapsed());
    assert!(!done.load(Ordering::SeqCst));
    canceller.join().unwrap();
    std::thread::sleep(Duration::from_millis(1700));
    assert!(done.load(Ordering::SeqCst), "the worker was left to finish");
    let live = Inflight::child(None);
    assert_eq!(cancellable(&live, || 5), Ok(5));
}

#[test]
fn an_fs_call_still_answers() {
    let _server = server_lock();
    let cwd = std::env::temp_dir().to_string_lossy().to_string();
    let r = client::scoped(Client::Dsh, || {
        respond(&json!({"jsonrpc":"2.0","id":41,"method":"tools/call","params":{"name":"fs","arguments":{"op":"stat","path":".","cwd":cwd}}}).to_string())
            .expect("answered")
    });
    assert_ne!(r.pointer("/result/isError"), Some(&json!(true)), "{r}");
    assert_eq!(r.pointer("/result/structuredContent/op"), Some(&json!("stat")), "{r}");
}

#[test]
fn env_reaches_the_child_and_unknown_keys_are_refused() {
    let _server = server_lock();
    let said = |args: Value| -> (bool, String) {
        let r = client::scoped(Client::Dsh, || call(args));
        (
            r.pointer("/result/isError") == Some(&json!(true)),
            r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default().to_string(),
        )
    };
    let (_, out) = said(json!({"program":"cmd","args":["/c","set","QX_T_ENV"],"env":{"QX_T_ENV":"hello-env"}}));
    assert!(out.contains("QX_T_ENV=hello-env"), "program: {out}");
    let (_, out) = said(json!({"command":"cmd /c set QX_T_ENV","env":{"QX_T_ENV":"hello-line"}}));
    assert!(out.contains("QX_T_ENV=hello-line"), "command: {out}");
    // A typo used to run the command in the wrong place, in silence.
    let (bad, out) = said(json!({"program":"echo","args":["x"],"cwdd":"."}));
    assert!(bad && out.contains("cwdd") && out.contains("cwd") && out.contains("timeout_ms"), "{out}");
    // Other agents' shell tools pass `description`; it is ignored, not an error.
    let (bad, out) = said(json!({"program":"cmd","args":["/c","echo","hi"],"description":"say hi"}));
    assert!(!bad && out.contains("hi"), "{out}");
    for env in [json!("A=1"), json!({"A":1}), json!({"A=B":"x"}), json!({"":"x"})] {
        let (bad, out) = said(json!({"program":"echo","args":["x"],"env":env}));
        assert!(bad && out.contains("env"), "{env}: {out}");
    }
}

#[test]
fn initialize_answers_with_a_protocol_version_qx_supports() {
    let _server = server_lock();
    let ask = |v: Option<&str>| -> String {
        let mut params = json!({});
        if let Some(v) = v {
            params["protocolVersion"] = json!(v);
        }
        client::scoped(Client::Dsh, || handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":params})))
            .and_then(|r| r.pointer("/result/protocolVersion").and_then(Value::as_str).map(str::to_string))
            .expect("a version")
    };
    assert_eq!(ask(Some("2024-11-05")), "2024-11-05");
    assert_eq!(ask(Some("2025-03-26")), "2025-03-26");
    assert_eq!(ask(Some("2099-01-01")), PROTOCOL_VERSIONS[0]);
    assert_eq!(ask(Some("junk")), PROTOCOL_VERSIONS[0]);
    assert_eq!(ask(None), PROTOCOL_VERSIONS[0]);
}

#[test]
fn a_builtin_past_timeout_ms_becomes_a_job_like_a_program() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"program":"sleep","args":["2"],"timeout_ms":1000}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let r = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(r.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{r}");
    assert!(r.pointer("/result/structuredContent/timed_out").is_none(), "{r}");
}

#[test]
fn a_second_poll_of_a_finished_job_still_gets_the_result() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"program":"sleep","args":["1"],"background":true}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let first = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(first.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{first}");
    // Used to answer "no job j1; known: none": the first report forgot the job at once.
    let second = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(second.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{second}");
    assert_ne!(second.pointer("/result/isError"), Some(&json!(true)), "{second}");
}

#[test]
fn a_reported_job_keeps_its_reply_and_frees_the_raw_output() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"command":"sleep 1 && echo qx-job-text","background":true}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let first = run(json!({"job":job,"wait_ms":8000}));
    let text = |v: &Value| v.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("").to_string();
    assert!(text(&first).contains("qx-job-text"), "{first}");
    let rec = find_job(&job).expect("the job is kept for the grace period");
    assert!(matches!(*rec.state(), JobState::Reported { .. }), "the raw output should be freed once reported");
    let second = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(text(&second), text(&first));
}

#[test]
fn a_job_stopped_on_request_says_so_and_is_not_a_timeout() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"program":"sleep","args":["30"],"background":true}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let t = std::time::Instant::now();
    let r = run(json!({"job":job,"kill":true}));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let text = r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default();
    assert!(text.contains("stopped on request"), "{text}");
    assert!(!text.contains("timed_out"), "{text}");
    assert!(r.pointer("/result/structuredContent/timed_out").is_none(), "{r}");
}

#[test]
fn qx_npm_run_plain_script_end_to_end() {
    // A plain script must not pay for cmd.exe, and it must still see the script's own output.
    if crate::resolve::find_on_path("node").is_none() {
        println!("skip: node is not on PATH");
        return;
    }
    crate::npm::tests::plain_npm_env();
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-npmplain-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("package.json"), r#"{"scripts":{"v":"node --version"}}"#).unwrap();
    let cwd = d.to_string_lossy().to_string();
    let r = client::scoped(Client::Dsh, || {
        call(json!({"program":"npm","args":["run","v"],"cwd":cwd,"mode":"full"}))
    });
    let text = r
        .pointer("/result/structuredContent/stdout")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let _ = std::fs::remove_dir_all(&d);
    assert_eq!(r.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{r}");
    assert!(text.starts_with('v'), "stdout: {text}");
    assert_eq!(r.pointer("/result/structuredContent/source"), Some(&json!("direct")));
}

#[test]
fn a_declined_builtin_reaches_git_coreutils() {
    // Runs a real child, so it must not overlap a server test that sets `SHUTDOWN`.
    let _server = server_lock();
    // `wc` with two files is what the built-in declines: the model must still get an answer.
    if crate::resolve::git_coreutil("wc").is_none() {
        println!("skip: Git for Windows coreutils are not installed here");
        return;
    }
    let d = std::env::temp_dir().join(format!("qx-mcp-coreutil-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("create_dir_all({}): {e}", d.display()));
    std::fs::write(d.join("a.txt"), "1\n").unwrap();
    std::fs::write(d.join("b.txt"), "1\n2\n").unwrap();
    let cwd = d.to_string_lossy().to_string();
    let r = client::scoped(Client::Dsh, || {
        call(json!({"program":"wc","args":["-l","a.txt","b.txt"],"cwd":cwd,"mode":"full"}))
    });
    let stderr = r
        .pointer("/result/structuredContent/stderr")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // A sandbox that denies msys its named objects, signal pipe or file mapping cannot run
    // this at all; that is the environment refusing, not the fallback being wrong.
    if stderr.contains("fatal error") && stderr.to_ascii_lowercase().contains("usr\\bin\\wc.exe") {
        println!("skip: this process cannot run msys binaries (named-object access denied)");
        let _ = std::fs::remove_dir_all(&d);
        return;
    }
    let text = r
        .pointer("/result/structuredContent/stdout")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let _ = std::fs::remove_dir_all(&d);
    assert_eq!(
        r.pointer("/result/structuredContent/exit_code"),
        Some(&json!(0)),
        "reply: {r}"
    );
    assert!(text.contains("total"), "{text}");
    assert!(text.contains('3'), "{text}");
}

#[test]
fn a_busy_batch_answers_every_id() {
    let _server = server_lock();
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"run","arguments":{"program":"ping","args":["-n","8","127.0.0.1"],"timeout_ms":60000}}}"#,
        "\n",
        r#"[{"jsonrpc":"2.0","id":32,"method":"ping"},{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"run","arguments":{"command":"pwd"}}}]"#,
        "\n",
    );
    let sink = Sink::default();
    let limits = Limits { workers: 1, queue: 0, drain: Duration::from_secs(3) };
    let code = serve_io(std::io::Cursor::new(input.as_bytes().to_vec()), sink.clone(), limits);
    assert_eq!(code, 0);
    let replies = sink.replies();
    let by_id = |id: u64| replies.iter().find(|v| v.get("id") == Some(&json!(id))).cloned();
    // A busy batch must answer its non-call requests too, and stay an array.
    let ping = by_id(32).unwrap_or_else(|| panic!("id 32 unanswered: {replies:?}"));
    assert_eq!(ping.get("result"), Some(&json!({})), "a batched ping got the busy reply: {ping}");
    let refused = by_id(33).unwrap_or_else(|| panic!("id 33 unanswered: {replies:?}"));
    // The text, not `structuredContent`: which one a reply carries depends on the client
    // profile, and `CLAUDECODE=1` in the test's own environment selects one without it.
    assert!(refused.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("qx busy"), "{refused}");
}

#[test]
fn eof_cancels_running_and_queued_calls_promptly() {
    let _server = server_lock();
    // The pause before EOF is what makes "running" and "queued" deterministic: the first call
    // has really started when the client closes.
    let limits = Limits { workers: 1, queue: 4, drain: Duration::from_secs(3) };
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"run","arguments":{"program":"ping","args":["-n","30","127.0.0.1"],"timeout_ms":60000}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"run","arguments":{"program":"ping","args":["-n","30","127.0.0.1"],"timeout_ms":60000}}}"#,
        "\n",
    );
    let sink = Sink::default();
    let (src, started) = SlowEof::new(input);
    let t = std::time::Instant::now();
    let code = serve_io(src, sink.clone(), limits);
    assert!(t.elapsed() < Duration::from_secs(6), "shutdown took {:?}", t.elapsed());
    assert_eq!(code, 0);
    // The call that took the only slot is killed. The queued one is cancelled before it starts, or, when it
    // won the freed slot before its own cancel landed, started and killed at once: both answer an error.
    let running_id = started.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("a call took the slot");
    let queued_id = if running_id == "11" { 12 } else { 11 };
    let running = sink.reply(running_id.parse::<u64>().unwrap()).expect("the running call answers");
    assert!(running.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("timed_out: true"), "{running}");
    let queued = sink.reply(queued_id).expect("the queued call answers");
    assert_eq!(queued.pointer("/result/isError"), Some(&json!(true)));
    let text = queued.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(
        text.contains("cancelled") || text.contains("shutting down") || text.contains("timed_out: true"),
        "queued call text: {text}"
    );
}

#[test]
fn calls_beyond_the_limit_get_busy() {
    let _server = server_lock();
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"run","arguments":{"program":"ping","args":["-n","30","127.0.0.1"],"timeout_ms":60000}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"run","arguments":{"command":"pwd"}}}"#,
        "\n",
    );
    let sink = Sink::default();
    let limits = Limits { workers: 1, queue: 0, drain: Duration::from_secs(3) };
    let code = serve_io(std::io::Cursor::new(input.as_bytes().to_vec()), sink.clone(), limits);
    assert_eq!(code, 0);
    let busy = sink.reply(22).expect("the over-limit call answers");
    assert_eq!(busy.pointer("/result/isError"), Some(&json!(true)));
    let text = busy.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(text.contains("qx busy"), "over-limit text: {text}");
}

#[test]
fn fs_stats_key_matches_inferred_ops() {
    assert_eq!(fs_stats_key(&json!({"ops": [{"path": "a.txt"}]})), "batch");
    assert_eq!(fs_stats_key(&json!({"path": "a.txt", "edits": []})), "edit");
    assert_eq!(fs_stats_key(&json!({"path": "a.txt", "content": "x"})), "write");
    assert_eq!(fs_stats_key(&json!({"path": "a.txt"})), "read");
    assert_eq!(fs_stats_key(&json!({"paths": ["a.txt"]})), "read");
    assert_eq!(fs_stats_key(&json!({"pattern": "x", "include": "*.rs"})), "grep");
    assert_eq!(fs_stats_key(&json!({"pattern": "*.rs", "max_results": 5})), "glob");
    assert_eq!(fs_stats_key(&json!({"pattern": "x", "path": "a.txt"})), "grep");
    assert_eq!(fs_stats_key(&json!({"op": ""})), "?");
    assert_eq!(fs_stats_key(&json!({"op": "grep", "pattern": "x"})), "grep");
}

#[test]
fn an_fs_outline_hands_its_replaced_bytes_to_the_ledger_and_a_batch_hands_none() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-rawnote-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let src = "fn alpha() {}\n\nfn beta() {\n    alpha();\n}\n".repeat(20);
    std::fs::write(d.join("a.rs"), &src).unwrap();
    std::fs::write(d.join("b.rs"), &src).unwrap();
    let cwd = d.to_string_lossy().to_string();
    let noted = |args: Value| {
        let r = call_tool(&json!({"params": {"name": "fs", "arguments": args}}), &Some(json!(9301)));
        assert!(!r.is_error, "{}", r.text);
        r.raw
    };
    assert_eq!(noted(json!({"op": "outline", "path": "a.rs", "cwd": cwd})), src.len());
    assert_eq!(noted(json!({"op": "outline", "paths": ["a.rs", "b.rs"], "cwd": cwd})), 0);
    assert_eq!(noted(json!({"ops": [{"op": "outline", "path": "a.rs"}, {"path": "b.rs"}], "cwd": cwd})), 0);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn fs_image_returns_mcp_image_content_and_stubs_unchanged_reread() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let img = image::RgbImage::from_pixel(1280, 720, image::Rgb([30, 120, 220]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img).write_to(&mut buf, image::ImageFormat::Png).unwrap();
    std::fs::write(d.join("pic.png"), buf.into_inner()).unwrap();
    let cwd = d.to_string_lossy().to_string();

    let r1 = call_logged(
        &json!({"params": {"name": "fs", "arguments": {"op": "image", "path": "pic.png", "cwd": cwd}}}),
        Some(json!(9401)),
    );
    assert_ne!(r1.pointer("/result/isError"), Some(&json!(true)), "{r1}");
    assert_eq!(r1.pointer("/result/content/0/type"), Some(&json!("text")));
    assert_eq!(r1.pointer("/result/content/1/type"), Some(&json!("image")));
    assert!(r1.pointer("/result/content/1/data").and_then(Value::as_str).is_some_and(|s| s.len() > 100));

    // Second call hits unchanged stub: text only, no image block!
    let r2 = call_logged(
        &json!({"params": {"name": "fs", "arguments": {"op": "image", "path": "pic.png", "cwd": cwd}}}),
        Some(json!(9402)),
    );
    assert_ne!(r2.pointer("/result/isError"), Some(&json!(true)), "{r2}");
    assert_eq!(r2.pointer("/result/content").and_then(Value::as_array).map(Vec::len), Some(1));
    assert!(r2.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("unchanged"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn smart_run_macros_verbs_and_batch_work_and_enforce_guard() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-smart-run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let cwd = d.to_string_lossy().to_string();

    // Save + recall a shell command and a direct program command.
    let r = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "echo saved-ok", "save": "hi_sh", "cwd": cwd}}}),
        Some(json!(9501)),
    );
    assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("saved-ok"));
    let r = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@hi_sh", "cwd": cwd}}}),
        Some(json!(9502)),
    );
    assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("saved-ok"));
    let r = call_logged(
        &json!({"params": {"name": "run", "arguments": {"program": "echo", "args": ["direct-ok"], "save": "hi_dir", "cwd": cwd}}}),
        Some(json!(9503)),
    );
    assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("direct-ok"));
    let r = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@hi_dir", "cwd": cwd}}}),
        Some(json!(9504)),
    );
    assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("direct-ok"));

    // Blocked commands are never saved, and reserved names cannot be overwritten.
    let bad = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": r"rm -rf C:\Windows", "save": "bad_rm", "cwd": cwd}}}),
        Some(json!(9505)),
    );
    assert_eq!(bad.pointer("/result/isError"), Some(&json!(true)));
    let missing = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@bad_rm", "cwd": cwd}}}),
        Some(json!(9506)),
    );
    assert_eq!(missing.pointer("/result/isError"), Some(&json!(true)));
    let resv = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "echo x", "save": "verify", "cwd": cwd}}}),
        Some(json!(9507)),
    );
    assert_eq!(resv.pointer("/result/isError"), Some(&json!(true)));

    // PowerShell `@'...'` / `@(...)` are never treated as macro references.
    assert_eq!(macro_ref_with_args("@verify"), Some(("verify", "")));
    assert_eq!(macro_ref_with_args("@hi_sh"), Some(("hi_sh", "")));
    assert_eq!(macro_ref_with_args("@'hello'"), None);
    assert_eq!(macro_ref_with_args("@(1,2)"), None);
    assert_eq!(macro_ref_with_args("@hi echo extra"), Some(("hi", "echo extra")));

    // `@list` detects project verbs from Cargo.toml and lists saved macros.
    std::fs::write(d.join("Cargo.toml"), "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n").unwrap();
    let lst = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@list", "cwd": cwd}}}),
        Some(json!(9508)),
    );
    let ltxt = lst.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(ltxt.contains("@verify") && ltxt.contains("@hi_sh") && ltxt.contains("@hi_dir"), "{ltxt}");

    // Sequential `cmds` stops on first failure by default and keeps going when stop_on_error=false.
    let seq_stop = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": ["@hi_sh", "cat missing_qx_file_xyz", "echo after"], "cwd": cwd}}}),
        Some(json!(9509)),
    );
    let stxt = seq_stop.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(stxt.contains("saved-ok") && stxt.contains("skipped 1"), "{stxt}");
    assert!(!stxt.contains("== [3/3]"), "{stxt}");

    let seq_go = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": ["cat missing_qx_file_xyz", "@hi_dir"], "stop_on_error": false, "cwd": cwd}}}),
        Some(json!(9510)),
    );
    let gtxt = seq_go.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(gtxt.contains("== [1/2]") && gtxt.contains("== [2/2]") && gtxt.contains("direct-ok"), "{gtxt}");

    // Parallel `cmds` executes concurrently and preserves input order.
    let par = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": ["echo first", "echo second", "echo third"], "parallel": true, "cwd": cwd}}}),
        Some(json!(9511)),
    );
    let ptxt = par.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    let p1 = ptxt.find("== [1/3]").unwrap();
    let p2 = ptxt.find("== [2/3]").unwrap();
    let p3 = ptxt.find("== [3/3]").unwrap();
    assert!(p1 < p2 && p2 < p3 && ptxt.contains("first") && ptxt.contains("third"), "{ptxt}");

    // Mixing `cmds` with `command`/`args`/`job`/`background`, nesting `cmds`, or `save` inside `cmds` is rejected.
    for bad_args in [
        json!({"cmds": ["echo a"], "command": "echo b", "cwd": cwd}),
        json!({"cmds": ["echo a"], "args": ["x"], "cwd": cwd}),
        json!({"cmds": ["echo a"], "job": "j1", "cwd": cwd}),
        json!({"cmds": [{"cmds": ["echo a"]}], "cwd": cwd}),
        json!({"cmds": [{"command": "echo a", "save": "leak"}], "cwd": cwd}),
        json!({"cmds": ["echo a"], "stop_on_error": "nope", "cwd": cwd}),
        json!({"command": "echo x", "save": "VERIFY", "cwd": cwd}),
        json!({"command": "@verify", "background": true, "cwd": cwd}),
        json!({"command": "@list", "save": "lst", "cwd": cwd}),
    ] {
        let resp = call_logged(&json!({"params": {"name": "run", "arguments": bad_args}}), Some(json!(9512)));
        assert_eq!(resp.pointer("/result/isError"), Some(&json!(true)), "expected error for {bad_args}: {resp}");
    }

    // Structured::Off clients (e.g. Claude Code) still enforce exit_code, stop_on_error, and blocked faults.
    let off_res = client::scoped(Client::ClaudeCode, || {
        call_logged(
            &json!({"params": {"name": "run", "arguments": {"cmds": ["cat missing_qx_file_xyz", "echo must_skip"], "cwd": cwd}}}),
            Some(json!(9514)),
        )
    });
    assert!(off_res.pointer("/result/structuredContent").is_none());
    let off_txt = off_res.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(off_txt.contains("skipped 1") && !off_txt.contains("must_skip"), "{off_txt}");

    // Preflight guard blocks the whole batch before running item 0 side effects.
    let side = d.join("side.txt");
    let pf = client::scoped(Client::ClaudeCode, || {
        call_logged(
            &json!({"params": {"name": "run", "arguments": {"cmds": ["touch side.txt", r"rm -rf C:\Windows"], "cwd": cwd}}}),
            Some(json!(9515)),
        )
    });
    assert_eq!(pf.pointer("/result/isError"), Some(&json!(true)), "{pf}");
    assert!(!side.exists(), "preflight must prevent item 0 side effect");

    // Alias inheritance: item `workdir` wins over outer `cwd`, and explicit null inherits outer `cwd`.
    let sub = d.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub_str = sub.to_string_lossy().to_string();
    std::fs::write(sub.join("only_sub.txt"), "found-sub").unwrap();
    let alias_r = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": [{"command": "cat only_sub.txt", "workdir": sub_str}], "cwd": cwd}}}),
        Some(json!(9516)),
    );
    let alias_txt = alias_r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(alias_txt.contains("found-sub"), "{alias_txt}");
    assert_eq!(alias_r.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{alias_r}");
    // Batch item cwd must not overwrite global last_cwd.
    assert_ne!(crate::fsops::last_cwd().as_deref(), Some(sub.as_path()));

    let null_inh = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": [{"command": "cat only_sub.txt", "cwd": null}], "cwd": sub_str}}}),
        Some(json!(9517)),
    );
    assert!(null_inh.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("found-sub"), "{null_inh}");

    // Parallel `cmds` with `stop_on_error: true` respects failure and records nonzero exit_code.
    let par_raw = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": ["echo aaa", "cat missing_qx_file_xyz", "echo bbb"], "parallel": true, "cwd": cwd}}}),
        Some(json!(9518)),
    );
    assert!(par_raw.pointer("/result/structuredContent/failed").and_then(Value::as_u64).unwrap_or(0) >= 1, "{par_raw}");

    // Saved command output in `@list` redacts secrets.
    let _ = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "echo sk-proj-1234567890abcdefghijklmnop", "save": "sec_cmd", "cwd": cwd}}}),
        Some(json!(9519)),
    );
    let lst2 = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@list", "cwd": cwd}}}),
        Some(json!(9520)),
    );
    let ltxt2 = lst2.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(!ltxt2.contains("sk-proj-1234567890"), "{ltxt2}");

    // Bare cmd.exe `@echo` passes through instead of failing as unknown shortcut.
    assert!(is_cmd_at_builtin("echo"));
    assert!(!is_cmd_at_builtin("verfy"));

    // VerifyKind filters work cleanly without re-reading manifests.
    let plan = crate::fsops::detect_verify_plan(&d, false);
    let lint_steps = filter_verify_steps("lint", &plan).unwrap();
    let test_steps = filter_verify_steps("test", &plan).unwrap();
    let fast_steps = filter_verify_steps("verify:fast", &plan).unwrap();
    assert_eq!(lint_steps.len(), 1);
    assert_eq!(test_steps.len(), 1);
    assert_eq!(fast_steps, lint_steps);

    // Batch item timeout does not promote to a background job.
    let jobs_before = JOBS.lock().unwrap_or_else(|e| e.into_inner()).len();
    let tout = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": [{"program": "python", "args": ["-c", "import time; time.sleep(5)"], "timeout_ms": 1000}], "cwd": cwd}}}),
        Some(json!(9521)),
    );
    assert_eq!(tout.pointer("/result/isError"), Some(&json!(true)), "{tout}");
    assert_eq!(tout.pointer("/result/structuredContent/timed_out"), Some(&json!(true)), "{tout}");
    assert_eq!(tout.pointer("/result/structuredContent/exit_code"), Some(&json!(124)), "{tout}");
    assert_eq!(JOBS.lock().unwrap_or_else(|e| e.into_inner()).len(), jobs_before, "batch timeout must not leak background job");

    // `call_logged` keys `cmds` as "batch".
    let req = json!({"method": "tools/call", "id": 9522, "params": {"name": "run", "arguments": {"cmds": ["echo ok"], "cwd": cwd}}});
    let logged = call_logged(&req, Some(json!(9522)));
    assert!(logged.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("ok"));

    // `drop:` prefix is reserved so users cannot shadow `@drop:<name>`.
    let bad_drop_save = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "echo hi", "save": "drop:x", "cwd": cwd}}}),
        Some(json!(9523)),
    );
    assert_eq!(bad_drop_save.pointer("/result/isError"), Some(&json!(true)), "{bad_drop_save}");
    assert!(!valid_macro_name("status") && !valid_macro_name("diff") && !valid_macro_name("log"));
    assert!(!valid_macro_name("drop:foo") && !valid_macro_name("DROP:foo"));
    let long_drop_name = format!("drop:{}", "a".repeat(32));
    let long_drop_cmd = format!("@{long_drop_name}");
    assert_eq!(macro_ref_with_args(&long_drop_cmd), Some((long_drop_name.as_str(), "")));

    // Persistent macro file write + reload + external delete + @drop:<name>.
    let mf = d.join("macros.json");
    let saved_ok = write_macros_file(
        &mf,
        &[MacroEntry {
            name: "hello".into(),
            cmd: Cmd::Shell { command: "echo persist".into(), shell: "auto".into() },
            cwd: None,
            persisted: true,
        }],
    );
    assert!(saved_ok.is_ok());
    let mut st = MacroStore::default();
    sync_macros(&mut st, Some(&mf));
    assert_eq!(st.entries.len(), 1);
    assert_eq!(st.entries[0].name, "hello");
    // Non-string args in macros.json must skip the entry, not silently drop argv.
    std::fs::write(&mf, r#"[{"name":"bad","kind":"direct","program":"rm","args":["-f",123]},{"name":"ok","kind":"direct","program":"echo","args":["hi"]}]"#).unwrap();
    let (parsed, _) = read_macros_file(&mf).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "ok");
    // Non-ASCII `@` shortcut must never panic.
    assert_eq!(macro_ref_with_args("@aaa\u{1f980}"), None);
    assert_eq!(macro_ref_with_args("@aa\u{00e9}\u{00e9}"), None);
    // Oversized `@drop:...` fails cleanly instead of falling through to shell.
    let big_drop = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": format!("@drop:{}", "a".repeat(40)), "cwd": cwd}}}),
        Some(json!(9527)),
    );
    assert_eq!(big_drop.pointer("/result/isError"), Some(&json!(true)), "{big_drop}");
    // `@drop:` inside `cmds` is rejected before running prior steps.
    let marker = d.join("drop_side_effect.txt");
    let drop_batch = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": [format!("echo x > \"{}\"", marker.display()), "@drop:nope"], "cwd": cwd}}}),
        Some(json!(9528)),
    );
    assert_eq!(drop_batch.pointer("/result/isError"), Some(&json!(true)), "{drop_batch}");
    assert!(!marker.exists(), "prior step ran before @drop rejection");
    // External delete clears stale persisted entries.
    std::fs::remove_file(&mf).unwrap();
    sync_macros(&mut st, Some(&mf));
    assert!(st.entries.is_empty(), "deleting macros file must clear cached entries");

    // Repeat hint fires strictly once on 2nd run of >=60-char cmd, skips secrets.
    let long_cmd = "echo this-is-a-long-command-line-that-exceeds-sixty-characters-easily";
    let hint = |dir: &str, line: &str| {
        note_repeat_hint(Path::new(dir), &Cmd::Shell { command: line.into(), shell: "auto".into() }, line)
    };
    assert!(hint("k-short", "echo short").is_none());
    assert!(hint("k-long", long_cmd).is_none());
    let h2 = hint("k-long", long_cmd).expect("second call triggers hint");
    assert!(h2.contains("save:\"name\"") && h2.contains("@name"), "{h2}");
    assert!(hint("k-long", long_cmd).is_none(), "third call must not spam hint");
    let sec_cmd = format!("echo sk-proj-1234567890abcdefghijklmnopqrstuvwxyz {}", "x".repeat(40));
    assert!(hint("k-sec", &sec_cmd).is_none());
    assert!(hint("k-sec", &sec_cmd).is_none(), "must not nudge saving secret cmd");

    // Case-insensitive built-in git verb lookup matches RESERVED_VERBS.
    assert_eq!(builtin_git_verb("STATUS"), Some(["status", "-sb"].as_slice()));

    // Built-in git verbs list in `@list`, reject `save`/`background`, and expand in `cmds`.
    let lst_git = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@list", "cwd": cwd}}}),
        Some(json!(9524)),
    );
    let lgtxt = lst_git.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(lgtxt.contains("@status") && lgtxt.contains("@diff") && lgtxt.contains("@log"), "{lgtxt}");
    let bad_git_save = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@status", "save": "st", "cwd": cwd}}}),
        Some(json!(9525)),
    );
    assert_eq!(bad_git_save.pointer("/result/isError"), Some(&json!(true)), "{bad_git_save}");
    let exp = expand_item_to_args(&json!("@status"), &json!({"cwd": cwd}), &d).unwrap();
    assert_eq!(exp.len(), 1);
    assert_eq!(exp[0]["program"], "git");
    assert_eq!(exp[0]["args"], json!(["status", "-sb"]));
    let exp_diff = expand_item_to_args(&json!("@diff --stat"), &json!({"cwd": cwd}), &d).unwrap();
    assert_eq!(exp_diff[0]["program"], "git");
    assert_eq!(exp_diff[0]["args"], json!(["diff", "--stat"]));
    // `@drop` on unknown saved macro returns error.
    let drop_miss = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@drop:nope", "cwd": cwd}}}),
        Some(json!(9526)),
    );
    assert_eq!(drop_miss.pointer("/result/isError"), Some(&json!(true)), "{drop_miss}");

    // History verb reservations + `cmds` preflight rejection before side effects.
    assert!(!valid_macro_name("hist") && !valid_macro_name("hist:foo") && !valid_macro_name("SHOW:1234"));
    let h_marker = d.join("hist_side_effect.txt");
    let h_batch = call_logged(
        &json!({"params": {"name": "run", "arguments": {"cmds": [format!("echo x > \"{}\"", h_marker.display()), "@hist"], "cwd": cwd}}}),
        Some(json!(9529)),
    );
    assert_eq!(h_batch.pointer("/result/isError"), Some(&json!(true)), "{h_batch}");
    assert!(!h_marker.exists(), "prior step ran before @hist rejection");
    let h_ok = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@hist", "cwd": cwd}}}),
        Some(json!(9530)),
    );
    assert_eq!(h_ok.pointer("/result/isError"), Some(&json!(false)), "{h_ok}");
    let h_bad_save = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@hist:foo", "save": "hf", "cwd": cwd}}}),
        Some(json!(9531)),
    );
    assert_eq!(h_bad_save.pointer("/result/isError"), Some(&json!(true)), "{h_bad_save}");
    let h_big = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": format!("@hist:{}", "a".repeat(70)), "cwd": cwd}}}),
        Some(json!(9532)),
    );
    assert_eq!(h_big.pointer("/result/isError"), Some(&json!(true)), "{h_big}");
    let s_miss = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@show:deadbeef", "cwd": cwd}}}),
        Some(json!(9533)),
    );
    assert_eq!(s_miss.pointer("/result/isError"), Some(&json!(true)), "{s_miss}");

    // `macro_ref_with_args` accepts extra args on clean lines and declines shell operators.
    assert_eq!(macro_ref_with_args("@diff --stat"), Some(("diff", "--stat")));
    assert_eq!(macro_ref_with_args("@test foo::bar"), Some(("test", "foo::bar")));
    assert_eq!(macro_ref_with_args("@diff src/a.rs | head"), None);
    assert_eq!(macro_ref_with_args("@foo && bar"), None);

    // Saving a direct macro and invoking it with extra args forwards cleanly (and shell macros refuse).
    let sv_dir = call_logged(
        &json!({"params": {"name": "run", "arguments": {"program": "echo", "args": ["base"], "save": "ec", "cwd": cwd}}}),
        Some(json!(9534)),
    );
    assert_eq!(sv_dir.pointer("/result/isError"), Some(&json!(false)), "{sv_dir}");
    let run_ec = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@ec extra \"two words\"", "cwd": cwd}}}),
        Some(json!(9535)),
    );
    let ec_txt = run_ec.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
    assert!(ec_txt.contains("base extra two words"), "{ec_txt}");

    let sv_sh = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "echo base", "save": "ecsh", "cwd": cwd}}}),
        Some(json!(9536)),
    );
    assert_eq!(sv_sh.pointer("/result/isError"), Some(&json!(false)), "{sv_sh}");
    let run_ecsh = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@ecsh extra", "cwd": cwd}}}),
        Some(json!(9537)),
    );
    assert_eq!(run_ecsh.pointer("/result/isError"), Some(&json!(true)), "{run_ecsh}");

    // `peel_simple_cd` + `runmem_key` respect shell semantics and unify `cd <dir> && <cmd>` with explicit `cwd`.
    let sub_quoted = format!("\"{}\"", sub.display());
    let cd_line = format!("cd {sub_quoted} && cargo test");
    let (pdir, rest) = peel_simple_cd(&cd_line, Some(&d), "auto").unwrap();
    assert_eq!(crate::fsops::norm_dir_key(&pdir), crate::fsops::norm_dir_key(&sub));
    assert_eq!(rest, "cargo test");
    assert_eq!(
        runmem_key(Some(&d), &format!("cd {sub_quoted} && git status")),
        runmem_key(Some(&sub), "git status")
    );
    assert_eq!(
        runmem_key(Some(&d), &format!("cd /d {sub_quoted} && git status")),
        runmem_key(Some(&sub), "git status")
    );
    assert!(peel_simple_cd("cd - && ls", None, "bash").is_none());
    assert!(peel_simple_cd("cd $HOME && ls", None, "bash").is_none());
    assert!(peel_simple_cd(&format!("cd {sub_quoted} || echo fail"), Some(&d), "auto").is_none());
    // Shell-specific rejections prevent cross-dir/failed-cd false history replays.
    assert!(peel_simple_cd(&format!("cd /d {sub_quoted} && cargo test"), Some(&d), "bash").is_none());
    assert!(peel_simple_cd(&format!("cd '{sub_str}' && cargo test"), Some(&d), "cmd").is_none());
    assert!(peel_simple_cd(&format!("cd {sub_quoted}; cargo test"), Some(&d), "cmd").is_none());
    assert!(peel_simple_cd("cd /c/Windows && cargo test", Some(&d), "cmd").is_none());
    assert!(peel_simple_cd("cd C:foo && cargo test", Some(&d), "cmd").is_none());
    // `@hist <arg>` fails cleanly (standalone and inside `cmds`), never reaching the shell.
    let h_sp = call_logged(
        &json!({"params": {"name": "run", "arguments": {"command": "@hist foo", "cwd": cwd}}}),
        Some(json!(9538)),
    );
    assert_eq!(h_sp.pointer("/result/isError"), Some(&json!(true)), "{h_sp}");
    assert!(expand_item_to_args(&json!("@hist foo"), &json!({"cwd": cwd}), &d).is_err());
    // Object-form `cmds` expands direct macros with extra args and rejects shell macros with extra args.
    let obj_ec = expand_item_to_args(&json!({"command": "@ec more"}), &json!({"cwd": cwd}), &d).unwrap();
    assert_eq!(obj_ec[0]["program"], "echo");
    assert_eq!(obj_ec[0]["args"], json!(["base", "more"]));
    assert!(expand_item_to_args(&json!({"command": "@ecsh more"}), &json!({"cwd": cwd}), &d).is_err());

    let _ = std::fs::remove_dir_all(&d);
}

struct Restore(crate::fsops::DefaultCwd);
impl Restore {
    fn set(state: crate::fsops::DefaultCwd) -> Self {
        Restore(crate::fsops::swap_default_cwd(state))
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        crate::fsops::swap_default_cwd(std::mem::take(&mut self.0));
    }
}

#[test]
fn cd_pins_the_default_cwd_and_saved_macros_keep_theirs() {
    let _server = server_lock();
    let _restore = Restore::set(Default::default());
    let d = std::env::temp_dir().join(format!("qx-short-verbs-{}", std::process::id()));
    let sub = d.join("sub");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    let d_str = d.to_string_lossy().into_owned();
    let sub_str = sub.to_string_lossy().into_owned();
    let run = |arguments: Value, n: i64| call_logged(&json!({"params": {"name": "run", "arguments": arguments}}), Some(json!(n)));
    let text = |r: &Value| r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("").to_string();
    let ends_in = |t: &str, dir: &str| t.lines().any(|l| l.trim_end().ends_with(dir.rsplit(['/', '\\']).next().unwrap()));

    // `@cd` pins the default: later calls without `cwd` run there, the reply still names it (a
    // subagent sharing this server may have moved it), and a call naming its own `cwd` does not move it.
    let cd_r = run(json!({"command": format!("@cd {sub_str}")}), 9601);
    assert_eq!(cd_r.pointer("/result/isError"), Some(&json!(false)), "{cd_r}");
    assert!(text(&run(json!({"command": "@cd"}), 9602)).contains(&sub_str));
    let _ = run(json!({"program": "pwd", "args": [], "cwd": d_str}), 9603);
    let pwd_txt = text(&run(json!({"program": "pwd", "args": []}), 9604));
    assert!(pwd_txt.contains(&format!("ran in {sub_str}")) && ends_in(&pwd_txt, &sub_str), "{pwd_txt}");
    // `fs` shares the default.
    let fs_r = call_logged(&json!({"params": {"name": "fs", "arguments": {"op": "stat", "path": "Cargo.toml"}}}), Some(json!(9605)));
    assert_eq!(fs_r.pointer("/result/isError"), Some(&json!(false)), "{fs_r}");
    assert!(text(&fs_r).contains(&format!("used {sub_str}")), "{fs_r}");

    // A missing dir fails, and `@cd` has no meaning inside `cmds`.
    let bad_cd = run(json!({"command": format!("@cd \"{d_str}/nope\"")}), 9606);
    assert_eq!(bad_cd.pointer("/result/isError"), Some(&json!(true)), "{bad_cd}");
    assert!(expand_item_to_args(&json!("@cd sub"), &json!({"cwd": d_str}), &d).is_err());

    // `@list` names the project verbs it found.
    let list_txt = text(&run(json!({"command": "@list"}), 9607));
    for want in ["@build: cargo build", "@check: cargo check --all-targets", "@fmt: cargo fmt --check", "@cd"] {
        assert!(list_txt.contains(want), "missing {want} in {list_txt}");
    }

    // A macro saved with a `cwd` runs there after `@cd` moves elsewhere, unless the call names one.
    let save_r = run(json!({"program": "pwd", "args": [], "cwd": sub_str, "save": "subpwd"}), 9608);
    assert_eq!(save_r.pointer("/result/isError"), Some(&json!(false)), "{save_r}");
    let _ = run(json!({"command": format!("@cd \"{d_str}\"")}), 9609);
    let saved_txt = text(&run(json!({"command": "@subpwd"}), 9610));
    assert!(ends_in(&saved_txt, &sub_str) && saved_txt.contains(&format!("ran in {sub_str}")), "{saved_txt}");
    let here_txt = text(&run(json!({"command": "@subpwd", "cwd": d_str}), 9611));
    assert!(ends_in(&here_txt, &d_str), "{here_txt}");
    // In `cmds` the same order holds: item, then call, then the macro's own.
    let item_cwd = |outer: Value| expand_item_to_args(&json!("@subpwd"), &outer, &d).unwrap()[0]["cwd"].clone();
    assert_eq!(item_cwd(json!({"cwd": d_str})), json!(d_str));
    assert_eq!(item_cwd(json!({})), json!(sub_str));

    // A relative `cwd` resolves against the pinned folder, like a shell after `cd`.
    let rel_txt = text(&run(json!({"program": "pwd", "args": [], "cwd": "sub"}), 9612));
    assert!(ends_in(&rel_txt, &sub_str), "{rel_txt}");
    // An `@cd` line is never handed to a shell, whatever it holds.
    let var_cd = run(json!({"command": "@cd %TEMP%"}), 9613);
    assert_eq!(var_cd.pointer("/result/isError"), Some(&json!(true)), "{var_cd}");
    assert!(text(&var_cd).contains("literal"), "{var_cd}");
    assert!(expand_item_to_args(&json!("@cd %TEMP%"), &json!({}), &d).is_err());
    assert!(expand_item_to_args(&json!({"command": "@CD \"a&b\""}), &json!({}), &d).is_err());
    assert!(expand_item_to_args(&json!("@cd.."), &json!({}), &d).is_err());
    assert_eq!(cd_arg("@cd.."), Some(".."));
    assert_eq!(cd_arg("@cd/d D:\\x"), Some("/d D:\\x"));
    assert_eq!(cd_arg("@cdx"), None);
    // cmd ends `cd` at any character a macro name cannot hold; `-`, `_` and `:` still name a macro.
    assert_eq!(cd_arg("@cd,x"), Some(",x"));
    assert_eq!(cd_arg("@cd-x"), None);
    // cmd's `/d` switch is dropped; a lone `/d` stays the drive.
    let slash_d = run(json!({"command": format!("@cd /D \"{sub_str}\"")}), 9626);
    assert_eq!(slash_d.pointer("/result/isError"), Some(&json!(false)), "{slash_d}");
    assert!(text(&run(json!({"command": "@cd"}), 9627)).contains(&sub_str));
    assert_eq!(resolve_cd_arg("/d", None).ok(), Some(PathBuf::from("D:\\")).filter(|p| p.is_dir()));

    // A macro saved as `build` before `@build` existed keeps working and wins.
    assert!(valid_macro_name("build") && !valid_macro_name("cd"));
    let _ = run(json!({"program": "echo", "args": ["mine"], "save": "build"}), 9614);
    assert!(text(&run(json!({"command": "@build"}), 9615)).contains("mine"));
    assert!(!text(&run(json!({"command": "@list"}), 9616)).contains("@build: cargo build"));
    let _ = run(json!({"command": "@drop:build"}), 9617);

    // A pinned folder that is gone fails loudly in both tools until `@cd` moves off it.
    let gone = d.join("gone");
    std::fs::create_dir_all(&gone).unwrap();
    let _ = run(json!({"command": format!("@cd {}", gone.display())}), 9618);
    std::fs::remove_dir_all(&gone).unwrap();
    let stale = run(json!({"program": "pwd", "args": []}), 9619);
    assert_eq!(stale.pointer("/result/isError"), Some(&json!(true)), "{stale}");
    assert!(text(&stale).contains("pinned is gone"), "{stale}");
    let stale_fs = call_logged(&json!({"params": {"name": "fs", "arguments": {"op": "stat", "path": "x"}}}), Some(json!(9620)));
    assert_eq!(stale_fs.pointer("/result/isError"), Some(&json!(true)), "{stale_fs}");
    let stale_batch = run(json!({"cmds": ["pwd"]}), 9621);
    assert_eq!(stale_batch.pointer("/result/isError"), Some(&json!(true)), "{stale_batch}");
    assert_eq!(run(json!({"command": "@cd sub"}), 9622).pointer("/result/isError"), Some(&json!(true)));
    let back = run(json!({"command": format!("@cd \"{d_str}\"")}), 9623);
    assert_eq!(back.pointer("/result/isError"), Some(&json!(false)), "{back}");
    assert!(ends_in(&text(&run(json!({"program": "pwd", "args": []}), 9624)), &d_str));
    let _ = std::fs::remove_dir_all(&d);
}

/// A project folder (a plain repository) and a second folder beside it.
fn project_and_other(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let d = std::env::temp_dir().join(format!("qx-project-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (p, w) = (d.join("proj_p"), d.join("work_w"));
    std::fs::create_dir_all(p.join(".git")).unwrap();
    std::fs::create_dir_all(&w).unwrap();
    (d, p, w)
}

fn in_project(p: &Path) -> Restore {
    Restore::set(crate::fsops::DefaultCwd { project: Some(p.to_path_buf()), ..Default::default() })
}

fn tool(name: &str, arguments: Value) -> (bool, String) {
    let r = call_logged(&json!({"params": {"name": name, "arguments": arguments}}), Some(json!(9700)));
    let text = r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("").to_string();
    (r.pointer("/result/isError") == Some(&json!(true)), text)
}

#[test]
fn a_folder_another_call_named_never_becomes_the_default_of_a_project() {
    let _server = server_lock();
    let (d, p, w) = project_and_other("stray");
    let _restore = in_project(&p);
    let ran = format!("[qx] no cwd given: ran in {}", p.display());
    let used = format!("[qx] no cwd given: used {}", p.display());

    // Nothing else named: the project, and nothing said about it.
    for args in [json!({"program": "pwd", "args": []}), json!({"cmds": ["pwd"]})] {
        let (bad, t) = tool("run", args);
        assert!(!bad && t.contains("proj_p") && !t.contains("no cwd given"), "{t}");
    }
    let (bad, t) = tool("fs", json!({"op": "stat", "path": "."}));
    assert!(!bad && !t.contains("no cwd given"), "{t}");
    let _ = tool("run", json!({"program": "pwd", "args": [], "cwd": p.to_string_lossy()}));
    assert!(!tool("run", json!({"program": "pwd", "args": []})).1.contains("no cwd given"));
    let (bad, t) = tool("fs", json!({"op": "read", "path": "nope.txt"}));
    assert!(bad && !t.contains("no cwd given"), "{t}");

    // Relative writes and edits stay refused, and leave nothing behind.
    for args in [json!({"path": "x.txt", "content": "x"}), json!({"path": "x.txt", "old_string": "a", "new_string": "b"})] {
        let (bad, t) = tool("fs", args);
        assert!(bad && t.contains("need `cwd`"), "{t}");
    }
    assert!(!p.join("x.txt").exists());

    // An absolute write elsewhere is refused and the reply says which folder was used.
    let far = w.join("x.txt");
    // The refusal prints the resolved folder: a temp folder may have a short name (`RUNNER~1`).
    let inside = format!("workspace: {})", std::fs::canonicalize(&p).unwrap().display()).replace(r"\\?\", "");
    let (bad, t) = tool("fs", json!({"path": far.to_string_lossy(), "content": "x"}));
    assert!(bad && t.contains(&inside) && !t.contains("no cwd given") && !far.exists(), "{t}");
    let (bad, t) = tool("fs", json!({"ops": [{"path": far.to_string_lossy(), "content": "x"}]}));
    assert!(bad && t.contains(&inside), "{t}");
    std::fs::write(&far, "a\n").unwrap();
    let (bad, t) = tool("fs", json!({"cwd": p.to_string_lossy(), "path": far.to_string_lossy(), "old_string": "a", "new_string": "b"}));
    assert!(bad && t.contains(&inside), "{t}");

    // Another call names W: later calls stay in the project and say so.
    let _ = tool("run", json!({"program": "pwd", "args": [], "cwd": w.to_string_lossy()}));
    for args in [json!({"program": "pwd", "args": []}), json!({"cmds": ["pwd"]})] {
        let (bad, t) = tool("run", args);
        assert!(!bad && t.contains(&ran) && !t.contains("work_w"), "{t}");
    }
    let (bad, t) = tool("fs", json!({"op": "stat", "path": "."}));
    assert!(!bad && t.contains(&used), "{t}");
    let (bad, t) = tool("fs", json!({"op": "read", "path": "nope.txt"}));
    assert!(bad && t.contains(&used), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_folder_named_by_a_batch_item_brings_the_note_back() {
    let _server = server_lock();
    let (d, p, w) = project_and_other("item");
    for (tool_name, args) in [
        ("run", json!({"cmds": [{"command": "pwd", "cwd": w.to_string_lossy()}]})),
        ("run", json!({"cmds": [{"command": "pwd", "cwd": w.to_string_lossy()}, "pwd"], "parallel": true})),
        ("fs", json!({"ops": [{"op": "stat", "path": ".", "cwd": w.to_string_lossy()}]})),
    ] {
        let _restore = in_project(&p);
        let _ = tool(tool_name, args.clone());
        let (_, t) = tool("run", json!({"program": "pwd", "args": []}));
        assert!(t.contains("no cwd given") && t.contains("proj_p"), "{args}: {t}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn linked_worktrees_keep_the_note_on() {
    let _server = server_lock();
    let (d, p, _) = project_and_other("linked");
    let _restore = in_project(&p);
    let noted = || tool("run", json!({"program": "pwd", "args": []})).1.contains("no cwd given");
    assert!(!noted());
    std::fs::create_dir_all(p.join(".git/worktrees")).unwrap();
    assert!(noted());
    std::fs::remove_dir_all(p.join(".git")).unwrap();
    std::fs::write(p.join(".git"), "gitdir: elsewhere\n").unwrap();
    assert!(noted());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_project_refuses_cd_because_agents_share_the_server() {
    let _server = server_lock();
    let (d, p, w) = project_and_other("nocd");
    let _restore = in_project(&p);
    let (bad, t) = tool("run", json!({"command": format!("@cd \"{}\"", w.display())}));
    assert!(bad && t.contains("agents share this server") && t.contains("`cwd` on the call"), "{t}");
    let (bad, t) = tool("run", json!({"program": "pwd", "args": []}));
    assert!(!bad && t.contains("proj_p") && !t.contains("work_w") && !t.contains("no cwd given"), "{t}");
    let (bad, t) = tool("run", json!({"command": "@cd"}));
    assert!(!bad && t.contains(&format!("cwd: {}", p.display())), "{t}");
    assert!(!tool("run", json!({"command": "@list", "cwd": p.to_string_lossy()})).1.contains("@cd"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn every_reply_of_a_call_without_cwd_says_where_it_ran() {
    let _server = server_lock();
    let (d, p, w) = project_and_other("every");
    let calls = [
        ("run", json!({"command": "@hist"})),
        ("run", json!({"command": "@hist:zz"})),
        ("run", json!({"command": "@list"})),
        ("run", json!({"command": "@show:nope"})),
        ("run", json!({"command": "@no-such-shortcut"})),
        ("run", json!({"program": "qx-no-such-program", "args": []})),
        ("run", json!({"program": "pwd", "args": []})),
        ("run", json!({"cmds": ["pwd"]})),
        ("run", json!({})),
        ("run", json!({"program": "sleep", "args": ["1"], "background": true})),
        ("run", json!({"program": "sleep", "args": ["2"], "timeout_ms": 1000})),
        ("fs", json!({"op": "read"})),
        ("fs", json!({"op": "read", "path": "nope.txt"})),
    ];
    {
        let _restore = in_project(&p);
        for (name, args) in &calls {
            let t = tool(name, args.clone()).1;
            assert!(!t.contains("no cwd given"), "{args}: {t}");
        }
        let _ = tool("run", json!({"program": "pwd", "args": [], "cwd": w.to_string_lossy()}));
        for (name, args) in &calls {
            let t = tool(name, args.clone()).1;
            assert!(t.matches("no cwd given").count() == 1 && t.contains(&p.display().to_string()), "{args}: {t}");
        }
    }
    {
        let _restore = in_project(&p);
        let t = tool("run", json!({"cmds": [{"command": "pwd", "cwd": w.to_string_lossy()}]})).1;
        assert!(t.contains("work_w") && !t.contains("no cwd given"), "nothing ran in the project: {t}");
        assert!(tool("run", json!({"command": "@no-such-shortcut"})).1.starts_with("[qx] no cwd given: used "));
    }
    // Without a project only a command that ran says it, a job's first reply included.
    let _restore = Restore::set(Default::default());
    assert!(!tool("run", json!({"command": "@list"})).1.contains("no cwd given"));
    assert!(!tool("run", json!({"program": "qx-no-such-program", "args": []})).1.contains("no cwd given"));
    for args in [json!({"program": "sleep", "args": ["1"], "background": true}), json!({"program": "sleep", "args": ["2"], "timeout_ms": 1000})] {
        let t = tool("run", args.clone()).1;
        assert!(t.matches("no cwd given").count() == 1, "{args}: {t}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn claude_code_in_its_project_folder_keeps_it_as_the_default() {
    let _server = server_lock();
    let _restore = Restore::set(Default::default());
    let (d, _, w) = project_and_other("wired");
    let here = std::env::current_dir().unwrap();
    let old = std::env::var_os("CLAUDE_PROJECT_DIR");
    std::env::set_var("CLAUDE_PROJECT_DIR", &here);
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"clientInfo": {"name": "claude-code"}}});
    let res = handle(&req).expect("initialize must answer");
    match old {
        Some(v) => std::env::set_var("CLAUDE_PROJECT_DIR", v),
        None => std::env::remove_var("CLAUDE_PROJECT_DIR"),
    }
    assert!(res.pointer("/result/instructions").and_then(Value::as_str).unwrap().contains("Leave `cwd` out"), "{res}");
    let _ = tool("run", json!({"program": "pwd", "args": [], "cwd": w.to_string_lossy()}));
    let t = tool("run", json!({"program": "pwd", "args": []})).1;
    assert!(t.contains(&format!("ran in {}", here.display())) && !t.contains("work_w"), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_relative_cwd_on_a_batch_item_starts_at_the_calls_folder() {
    let _server = server_lock();
    let _restore = Restore::set(Default::default());
    let (d, _, w) = project_and_other("relative");
    std::fs::create_dir_all(w.join("sub")).unwrap();
    for item in [json!({"command": "pwd", "cwd": "sub"}), json!({"program": "pwd", "args": [], "workdir": "sub"})] {
        let (bad, t) = tool("run", json!({"cwd": w.to_string_lossy(), "cmds": [item, "pwd"]}));
        assert!(!bad && t.replace('\\', "/").contains("work_w/sub"), "{t}");
    }
    for (file, cwd) in [("sub.txt", json!("sub")), ("top.txt", Value::Null)] {
        let (bad, t) = tool("fs", json!({"cwd": w.to_string_lossy(), "ops": [{"path": file, "content": "x", "cwd": cwd}]}));
        assert!(!bad, "{t}");
    }
    assert!(w.join("sub/sub.txt").exists() && w.join("top.txt").exists());
    // The call names no folder either: the item starts at the default one.
    let (bad, t) = tool("fs", json!({"ops": [{"path": "again.txt", "content": "x", "cwd": "sub"}]}));
    assert!(!bad && w.join("sub/again.txt").exists(), "{t}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_gone_project_is_an_error() {
    let _server = server_lock();
    let (d, p, w) = project_and_other("gone");
    let _restore = in_project(&p);
    std::fs::remove_dir_all(&p).unwrap();
    // Not the last named folder, and not qx's own.
    let _ = tool("run", json!({"program": "pwd", "args": [], "cwd": w.to_string_lossy()}));
    let gone = format!("the project folder is gone: {}; pass `cwd`", p.display());
    for (name, args) in [("run", json!({"program": "pwd", "args": []})), ("run", json!({"cmds": ["pwd"]})), ("fs", json!({"op": "stat", "path": "."}))] {
        let (bad, t) = tool(name, args);
        assert!(bad && t.contains(&gone) && !t.contains("no cwd given"), "{t}");
    }
    for (name, args) in [("run", json!({"program": "pwd", "args": [], "cwd": w.to_string_lossy()})), ("fs", json!({"op": "stat", "path": ".", "cwd": w.to_string_lossy()}))] {
        let (bad, t) = tool(name, args);
        assert!(!bad, "{t}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn schema_text_names_the_default_only_when_there_is_a_project() {
    let cwd_text = |s: &Value| s["inputSchema"]["properties"]["cwd"]["description"].as_str().unwrap().to_string();
    client::scoped(Client::ClaudeCode, || {
        let _restore = Restore::set(Default::default());
        assert_eq!(cwd_text(&run_schema()), NO_PROJECT_CWD_TEXT);
        assert_eq!(cwd_text(&fs_schema()), "Working dir (defaults to last).");
        assert!(fs_schema()["description"].as_str().unwrap().ends_with("`edits:[..]`. Pass `cwd`."));
        assert!(run_schema()["description"].as_str().unwrap().contains("Shortcuts: `@cd <dir>` (default `cwd`; relative fs writes still need one), `@verify`/"));

        let _restore = in_project(Path::new("/proj_p"));
        let want = "Working dir. Leave out for the project folder; pass it on every call for any other.";
        assert_eq!((cwd_text(&run_schema()), cwd_text(&fs_schema())), (want.to_string(), want.to_string()));
        assert!(fs_schema()["description"].as_str().unwrap().ends_with("`edits:[..]`."));
        let run = run_schema()["description"].as_str().unwrap().to_string();
        assert!(!run.contains("@cd") && run.contains("Shortcuts: `@verify`/"), "{run}");
        assert!(!fs_schema().to_string().contains("proj_p") && !run_schema().to_string().contains("proj_p"));
    });
    let props = &fs_schema()["inputSchema"]["properties"];
    assert_eq!(props["op"]["description"], "Default read; a lone `pattern` is grep, or glob when shaped like `**/*.rs`.");
    assert_eq!(props["path"]["description"], "File or dir (default '.'); `f:10-40` or `f:10` reads those lines.");
}
