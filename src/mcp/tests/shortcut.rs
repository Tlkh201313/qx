use super::*;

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
    assert!(ltxt.contains("@verify") && ltxt.contains("@hi_sh") && ltxt.contains("@hi_dir") && ltxt.contains("@drop:<name>"), "{ltxt}");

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
    let plan = crate::verify::detect_verify_plan(&d, false);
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
