//! `cmds`: several commands in one call.

use super::args::{env_arg, flag_arg, fold_shell_program, text_arg, Cmd};
use super::cancel::Inflight;
use super::cwd::cd_arg;
use super::render::{cap_text, REPLY_FRAME_BYTES};
use super::run::{blocked_reply, judge, run_call, stopped_reply};
use super::shortcut::{shortcut, Shortcut};
use crate::client::Structured;
use crate::reply::Reply;
use crate::{client, compact, guard};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const MAX_BATCH_CMDS: usize = 16;
const MAX_BATCH_PARALLEL: usize = 4;

pub(super) struct BatchCtx {
    pub(super) parent_cancel: Option<Arc<AtomicBool>>,
}

fn inherit_outer_keys(obj: &mut serde_json::Map<String, Value>, outer: &Value) {
    const GROUPS: &[&[&str]] = &[
        &["cwd", "workdir"],
        &["timeout_ms", "timeoutMs"],
        &["shell"],
        &["mode"],
        &["fresh"],
        &["kill_on_timeout"],
        &["env"],
    ];
    for group in GROUPS {
        let has_item_val = group.iter().any(|k| obj.get(*k).is_some_and(|v| !v.is_null()));
        if has_item_val {
            continue;
        }
        for k in *group {
            if let Some(v) = outer.get(*k).filter(|v| !v.is_null()) {
                obj.insert((*k).to_string(), v.clone());
                break;
            }
        }
    }
}

/// One `cmds` item as the plain calls it stands for: a string is a `command`, and a shortcut becomes what it runs.
pub(super) fn expand_item_to_args(item: &Value, outer: &Value, dir: &Path) -> Result<Vec<Value>, String> {
    let folded = fold_shell_program(item);
    let mut obj = match folded.as_ref().unwrap_or(item) {
        Value::String(line) => serde_json::Map::from_iter([("command".to_string(), json!(line))]),
        Value::Object(map) => map.clone(),
        _ => return Err("each item in `cmds` must be a command string or object".into()),
    };
    for bad in ["cmds", "job", "background", "run_in_background", "parallel", "stop_on_error", "save"] {
        if obj.get(bad).is_some_and(|v| !v.is_null()) {
            return Err(format!("`{bad}` is not allowed inside `cmds` items"));
        }
    }
    inherit_outer_keys(&mut obj, outer);
    let has = |obj: &serde_json::Map<String, Value>, k: &str| obj.get(k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    let line = obj.get("command").and_then(Value::as_str).filter(|_| !has(&obj, "program")).unwrap_or_default().to_string();
    if cd_arg(&line).is_some() {
        return Err("@cd is not allowed inside `cmds`; pass `cwd` on the call or item".into());
    }
    let own_dir = ["cwd", "workdir"].iter().find_map(|k| obj.get(*k)?.as_str()).map(crate::fsops::call_cwd);
    let direct = |mut obj: serde_json::Map<String, Value>, program: String, args: Vec<String>| {
        obj.remove("command");
        obj.insert("program".into(), json!(program));
        obj.insert("args".into(), json!(args));
        Value::Object(obj)
    };
    Ok(match shortcut(&line, own_dir.as_deref().unwrap_or(dir))? {
        None | Some(Shortcut::List) => vec![Value::Object(obj)],
        Some(Shortcut::Drop(_)) => return Err("@drop:<name> is not allowed inside `cmds`".into()),
        Some(Shortcut::Hist(_) | Shortcut::Show(_)) => return Err("@hist/@show are not allowed inside `cmds`".into()),
        Some(Shortcut::Verb(steps)) => steps.into_iter().map(|(program, args)| direct(obj.clone(), program, args)).collect(),
        Some(Shortcut::Saved { cmd, cwd, .. }) => {
            // Its saved `cwd` applies only when neither the item nor the call names one.
            if let Some(cwd) = cwd.filter(|_| own_dir.is_none()) {
                obj.insert("cwd".into(), json!(cwd));
            }
            vec![match cmd {
                Cmd::Direct { program, args } => direct(obj, program, args),
                Cmd::Shell { command, shell } => {
                    obj.insert("command".into(), json!(command));
                    if !has(&obj, "shell") || obj["shell"] == "auto" {
                        obj.insert("shell".into(), json!(shell));
                    }
                    Value::Object(obj)
                }
            }]
        }
    })
}

/// Every step is judged before the first one runs. A malformed step is refused when its turn comes.
pub(super) fn preflight_batch_guard(items: &[Value], default_dir: &Path) -> Option<Reply> {
    for item in items {
        let (Ok(Some(cmd)), Ok(env)) = (Cmd::of(item), env_arg(item)) else { continue };
        let own_dir = text_arg(item, &["cwd", "workdir"]).ok().flatten().map(crate::fsops::call_cwd);
        let decision = judge(&cmd, Some(own_dir.as_deref().unwrap_or(default_dir)), &env);
        if !decision.allowed() {
            guard::record("mcp", &cmd.text(), &decision);
            return Some(blocked_reply(&decision));
        }
    }
    None
}

fn batch_item_label(v: &Value) -> String {
    if let Some(p) = v.get("program").and_then(Value::as_str) {
        let mut s = p.to_string();
        if let Some(arr) = v.get("args").and_then(Value::as_array) {
            for a in arr.iter().filter_map(Value::as_str) {
                s.push(' ');
                s.push_str(a);
            }
        }
        return s.chars().take(80).collect();
    }
    v.get("command").and_then(Value::as_str).unwrap_or("").chars().take(80).collect()
}

pub(super) fn run_cmds_batch(id: &Option<Value>, items: &[Value], outer: &Value, dir: &Path, outer_no_cwd: bool) -> Reply {
    if items.is_empty() {
        return Reply::error("`cmds` must not be empty");
    }
    if items.len() > MAX_BATCH_CMDS {
        return Reply::error(format!("`cmds` supports at most {MAX_BATCH_CMDS} items (got {})", items.len()));
    }
    let stop_on_error = match outer.get("stop_on_error") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        Some(other) => return Reply::error(format!("`stop_on_error` must be a boolean, got {other}")),
    };
    let mut expanded: Vec<Value> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        // An item's own relative `cwd` starts at the batch's folder. Before the call's keys are inherited.
        let mut item = item.clone();
        for k in ["cwd", "workdir"] {
            if let Some(c) = item.get(k).and_then(Value::as_str).filter(|c| !c.is_empty()) {
                if let Ok(p) = std::path::absolute(dir.join(c)) {
                    item[k] = json!(p.to_string_lossy());
                }
            }
        }
        match expand_item_to_args(&item, outer, dir) {
            Ok(mut xs) => expanded.append(&mut xs),
            Err(e) => return Reply::error(format!("cmds[{i}]: {e}")),
        }
        if expanded.len() > MAX_BATCH_CMDS {
            return Reply::error(format!("expanded `cmds` exceeds {MAX_BATCH_CMDS} steps"));
        }
    }
    // An item's own folder does not move the default, but it shows some agent works there.
    for m in &expanded {
        if let Some(cwd) = ["cwd", "workdir"].iter().find_map(|k| m[*k].as_str()) {
            crate::fsops::stray(&crate::fsops::call_cwd(cwd));
        }
    }
    // Every step runs where the batch was judged, even if an `@cd` moves the default mid-batch.
    let mut used_dir = false;
    for m in expanded.iter_mut().filter_map(Value::as_object_mut) {
        if ["cwd", "workdir"].iter().all(|k| m.get(*k).is_none_or(Value::is_null)) {
            used_dir = true;
            m.insert("cwd".into(), Value::String(dir.to_string_lossy().into_owned()));
        }
    }
    if let Some(blocked) = preflight_batch_guard(&expanded, dir) {
        return blocked;
    }
    let parallel = flag_arg(outer, &["parallel"]);
    let inflight = Inflight::begin(id);
    if inflight.cancelled() {
        let mut reply = stopped_reply("cancelled before it started; not run", Some("cancelled"));
        reply.structured["batch"] = json!(true);
        return reply;
    }
    let cli = client::current();
    let parent_cancel = inflight.flag();
    let total = expanded.len();
    struct Step {
        label: String,
        ms: u64,
        reply: Reply,
    }
    let exec_one = |item: &Value| -> Step {
        let t0 = std::time::Instant::now();
        let batch_ctx = BatchCtx { parent_cancel: parent_cancel.clone() };
        let reply = run_call(&None, item, Some(&batch_ctx));
        Step { label: batch_item_label(item), ms: t0.elapsed().as_millis() as u64, reply }
    };

    let slots: Vec<Mutex<Option<Step>>> = (0..total).map(|_| Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let work = || loop {
        if inflight.cancelled() || stopped.load(Ordering::Relaxed) {
            break;
        }
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(item) = expanded.get(i) else { break };
        let step = exec_one(item);
        if stop_on_error && step.reply.failed() {
            stopped.store(true, Ordering::Relaxed);
        }
        *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(step);
    };
    if parallel && total > 1 {
        std::thread::scope(|scope| {
            for _ in 0..total.min(MAX_BATCH_PARALLEL) {
                scope.spawn(|| client::scoped(cli, work));
            }
        });
    } else {
        work();
    }
    let results: Vec<Option<Step>> = slots.into_iter().map(|s| s.into_inner().unwrap_or(None)).collect();

    let skipped = results.iter().filter(|r| r.is_none()).count();
    let mut out = String::new();
    if outer_no_cwd && used_dir && !crate::fsops::default_is_quiet(dir) {
        out.push_str(&format!("[qx] no cwd given: ran in {}\n", dir.display()));
    }
    let ran = || results.iter().flatten();
    let first_fail_code = ran().map(|s| s.reply.code()).find(|c| *c != 0).unwrap_or(0);
    let any_blocked = ran().any(|s| s.reply.blocked);
    let any_refused = ran().any(|s| s.reply.refused());
    let any_timed_out = ran().any(|s| s.reply.timed_out);
    let mut items_j = Vec::with_capacity(total);
    for (i, step) in results.iter().enumerate() {
        let Some(Step { label, ms, reply }) = step else { continue };
        let code = reply.code();
        out.push_str(&format!("== [{}/{total}] {label} (exit {code}, {ms}ms) ==\n", i + 1));
        let body = reply.text.trim_end();
        if !body.is_empty() {
            out.push_str(body);
            out.push('\n');
        }
        items_j.push(json!({"label": label, "exit_code": code, "duration_ms": ms, "blocked": reply.blocked}));
    }
    if skipped > 0 {
        out.push_str(&format!("[qx] skipped {skipped} remaining command(s)\n"));
    }
    let mut room = crate::fsops::CLIENT_REPLY_BYTES - REPLY_FRAME_BYTES;
    if matches!(cli.spec().structured, Structured::Full) {
        room /= 2;
    }
    let mut truncated = false;
    let mut spool = None;
    if out.len() > room {
        spool = compact::spool(&out, "");
        truncated = cap_text(&mut out, room);
        if let Some(p) = &spool {
            // A step that was cut on its own is in this file as it was cut.
            let steps = if out.contains("[qx] full output: ") { " (all steps; one that was cut names its own file)" } else { "" };
            out.insert_str(0, &format!("[qx] full output: {}{steps}\n", p.display()));
        }
    }
    let fault = any_refused || any_timed_out || (first_fail_code != 0 && client::exit_is_error());
    let mut extra = json!({
        "batch": true,
        "source": if parallel { "batch-parallel" } else { "batch" },
        "count": items_j.len(),
        "failed": ran().filter(|s| s.reply.failed()).count(),
        "skipped": skipped,
        "exit_code": first_fail_code,
        "duration_ms": ran().map(|s| s.ms).sum::<u64>(),
        "items": items_j,
    });
    if truncated {
        extra["truncated"] = json!(true);
    }
    if let Some(p) = spool {
        extra["full_output"] = json!(p.display().to_string());
    }
    if any_blocked {
        extra["blocked"] = json!(true);
    }
    if any_timed_out {
        extra["timed_out"] = json!(true);
    }
    Reply {
        text: out,
        structured: extra,
        is_error: fault,
        exit: (!any_refused).then_some(first_fail_code),
        blocked: any_blocked,
        timed_out: any_timed_out,
        raw: ran().map(|s| s.reply.raw).sum(),
        ..Reply::default()
    }
}
