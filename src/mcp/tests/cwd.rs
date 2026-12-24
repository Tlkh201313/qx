use super::*;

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
