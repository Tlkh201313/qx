use super::*;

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
    // Ten seconds is the longest the built-in takes; Git's `sleep` runs a longer one. Only the built-in says this.
    let stopped = |r: &Value| r.to_string().contains("qx: stopped");
    let r = client::scoped(Client::Dsh, || {
        call_id(80, json!({"program":"sleep","args":["10"],"timeout_ms":1000,"kill_on_timeout":true}))
    });
    assert!(stopped(&r), "timeout ignored: {r}");
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)), "{r}");
    let worker = std::thread::spawn(|| {
        client::scoped(Client::Dsh, || call_id(81, json!({"program":"sleep","args":["10"],"timeout_ms":90000})))
    });
    wait_for_call(81);
    std::thread::sleep(Duration::from_millis(300));
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":81}}"#).is_none());
    let r = worker.join().unwrap();
    assert!(stopped(&r), "cancel ignored: {r}");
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
fn a_del_handed_to_cmd_takes_only_the_files_it_names() {
    // Runs real children, so it must not overlap a server test that sets `SHUTDOWN`.
    let _server = server_lock();
    let root = std::env::temp_dir().join(format!("qx-mcp-del-{}", std::process::id()));
    // The call runs in `in`. Read by cmd's own rules, `work/q`, `./q` and `../q` empty the folder before
    // the `/q`, and the one file `a;b` or `x,y` is two other files.
    // A folder cmd's `del` is handed asks `Are you sure`, and nobody answers: `work/q/rw` stays.
    const FILES: [&str; 22] = [
        "keep", "q", "in/keep", "in/q", "in/ro", "in/a", "in/b", "in/a;b", "in/x", "in/y", "in/x,y", "in/work/keep", "in/work/q/ro",
        "in/work/q/rw", "in/other/keep", "in/other/q", "in/spare/keep", "in/spare/q/f", "in/p;%QZ%", "in/p;b", "in/k", "in/k,",
    ];
    // What each call removes: nothing but what it names.
    let cases: [(Value, &[&str]); 28] = [
        (json!({"program":"del","args":["-r","work/q"]}), &[]),
        (json!({"command":"del -r work/q"}), &[]),
        (json!({"program":"del","args":["ro","other/q"]}), &["in/other/q"]),
        (json!({"program":"del","args":["./q"]}), &[]),
        (json!({"program":"del","args":["../q"]}), &[]),
        (json!({"program":"del","args":["a;b"]}), &[]),
        // `%QZ%` is part of the name, whatever the call's environment holds.
        (json!({"program":"del","args":["/q","p;%QZ%"],"env":{"QZ":"b"}}), &["in/p;%QZ%"]),
        (json!({"program":"del","args":["x,y","ro"]}), &["in/x,y"]),
        (json!({"program":"rmdir","args":["/s","/q","spare/q"]}), &["in/spare/q/f"]),
        // A typed line keeps cmd's own separators.
        (json!({"command":"del /q a, b"}), &["in/a", "in/b"]),
        (json!({"command":"del a, b"}), &["in/a", "in/b"]),
        (json!({"command":"del /q x,y"}), &["in/x", "in/y"]),
        (json!({"command":"del /q \"x,y\""}), &["in/x,y"]),
        (json!({"command":"del /q a, b && echo done"}), &["in/a", "in/b"]),
        // PowerShell's line (the `;`): its `del` refuses `/q` and takes nothing.
        (json!({"command":"del /q a, b; echo done"}), &[]),
        (json!({"command":"rmdir /s /q spare, other"}), &["in/other/keep", "in/other/q", "in/spare/keep", "in/spare/q/f"]),
        // A list typed in a shell arrives as `a,` and `b`: a separator on the end of an argument is still cmd's,
        // unless there is something of that very name.
        (json!({"program":"del","args":["/q","a,","b"]}), &["in/a", "in/b"]),
        (json!({"program":"del","args":["/q","a;","=b"]}), &["in/a", "in/b"]),
        (json!({"program":"del","args":["/q","a",",","b"]}), &["in/a", "in/b"]),
        (json!({"program":"del","args":["/q","k,"]}), &["in/k,"]),
        (json!({"program":"rmdir","args":["/s","/q","spare,","other"]}), &["in/other/keep", "in/other/q", "in/spare/keep", "in/spare/q/f"]),
        (json!({"program":"move","args":["/y","a,","other"]}), &["in/a"]),
        // Quoted in a typed line, a separator is what cmd makes of it: `"a,"` names no file, `"*,"` only `k,`.
        (json!({"command":"del /q \"a,\""}), &[]),
        (json!({"command":"del /q \"a=\""}), &[]),
        (json!({"command":"del /q \"*,\""}), &["in/k,"]),
        (json!({"command":"del /q \"a,\" && echo done"}), &[]),
        (json!({"command":"rmdir /s /q \"spare,\""}), &[]),
        (json!({"command":"move /y \"a,\" other"}), &[]),
    ];
    let mut wrong = Vec::new();
    for (i, (mut args, gone)) in cases.into_iter().enumerate() {
        let d = root.join(i.to_string());
        for f in FILES {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "x").unwrap();
        }
        for f in ["q", "in/q", "in/ro", "in/a;b", "in/work/q/ro"] {
            let mut p = std::fs::metadata(d.join(f)).unwrap().permissions();
            p.set_readonly(true);
            std::fs::set_permissions(d.join(f), p).unwrap();
        }
        args["cwd"] = json!(d.join("in").to_string_lossy());
        args["timeout_ms"] = json!(60_000);
        args["kill_on_timeout"] = json!(true);
        let r = client::scoped(Client::Dsh, || call(args));
        let lost: Vec<&str> = FILES.into_iter().filter(|f| !d.join(f).exists()).collect();
        if lost != gone {
            wrong.push(format!("case {i} lost {lost:?}, not {gone:?}: {r}"));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_declined_builtin_reaches_git_coreutils() {
    // Runs a real child, so it must not overlap a server test that sets `SHUTDOWN`.
    let _server = server_lock();
    // `wc -L` is a flag the built-in declines: the model must still get an answer.
    if crate::resolve::git_coreutil("wc").is_none() {
        println!("skip: Git for Windows coreutils are not installed here");
        return;
    }
    let d = std::env::temp_dir().join(format!("qx-mcp-coreutil-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("create_dir_all({}): {e}", d.display()));
    std::fs::write(d.join("a.txt"), "abc\n").unwrap();
    let cwd = d.to_string_lossy().to_string();
    let r = client::scoped(Client::Dsh, || {
        call(json!({"program":"wc","args":["-L","a.txt"],"cwd":cwd,"mode":"full"}))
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
    assert_eq!(text.trim(), "3 a.txt");
}
