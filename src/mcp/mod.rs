//! MCP (stdio) server exposing `run` (commands) and `fs` (filesystem).
//!
//! Tool names, fallback pointers and output shape come from `client`, so the same
//! server speaks correctly to dsh, Claude Code, Codex, OpenCode, Hermes and pi.

mod args;
mod batch;
mod cancel;
mod cwd;
mod jobs;
mod macros;
mod render;
mod run;
mod schema;
mod shortcut;
#[cfg(test)]
mod tests;

use cancel::{cancel, cancel_all, Gate, Inflight, Pending, SHUTDOWN, SPAWN_GATE};
use run::run_call;
use schema::{fs_schema, run_schema};
use crate::client::{Client, Structured};
use crate::reply::Reply;
use crate::{client, exec, stats};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Bounds the server: concurrent commands, how many more may queue, and how long
/// shutdown waits for them.
struct Limits {
    workers: usize,
    queue: usize,
    drain: Duration,
}

impl Limits {
    fn from_env() -> Self {
        // A set value that does not parse is ignored; say so once instead of silently using the default.
        let num = |key: &str, default: usize| match std::env::var(key) {
            Ok(v) => v.trim().parse::<usize>().unwrap_or_else(|_| {
                eprintln!("[qx] {key}={v:?} is not a number; using {default}");
                default
            }),
            Err(_) => default,
        };
        let workers = num("QX_MCP_WORKERS", 8).clamp(1, 32);
        let queue = num("QX_MCP_QUEUE", 64).min(1024);
        Limits { workers, queue, drain: Duration::from_secs(3) }
    }
}

pub fn serve() -> i32 {
    crate::history::use_thread();
    crate::stats::use_thread();
    // The server outlives its calls, so a parked PowerShell is ready for the next one.
    exec::keep_powershell_warm();
    #[cfg(not(test))]
    crate::warmup::start();
    let stdin = std::io::stdin();
    serve_io(stdin.lock(), std::io::stdout(), Limits::from_env())
}

/// Reads requests from `reader`, answers on `out`. Separated from `serve` so a test can drive it.
fn serve_io<R: BufRead, W: Write + Send + 'static>(mut reader: R, out: W, limits: Limits) -> i32 {
    // One process serves one session, so this starts fresh: a shutdown flag from a previous
    // session must never refuse the first call of this one.
    SHUTDOWN.store(false, Ordering::SeqCst);
    // `QX_CLIENT` (or generic) until `initialize` names the client.
    client::set_current(Client::detect(None, |k| std::env::var(k).ok()));
    let out = Arc::new(Mutex::new(out));
    // The gate bounds spawned processes only (`spawn_slot`): reads, greps and built-ins never queue
    // behind a long build.
    *SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Gate::new(limits.workers));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let limit = limits.workers + limits.queue;

    let mut buf = Vec::new();
    loop {
        buf.clear();
        // One 16 MiB `fs write` request must not leave 16 MiB held for the rest of the session.
        if buf.capacity() > 1 << 20 {
            buf = Vec::new();
        }
        // Bytes, not `lines()`: one invalid UTF-8 byte must not end the session.
        if !matches!(reader.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            break;
        }
        let arrived = std::time::Instant::now();
        let line = String::from_utf8_lossy(&buf);
        if line.trim().is_empty() {
            continue;
        }
        // Parse once here: routing on the decoded method cannot be fooled by text that merely
        // mentions `tools/call` in its params.
        let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
            send(&out, &rpc_error(Value::Null, -32700, "parse error"));
            continue;
        };
        // Only a call runs long. ping, cancel and listing answer at once, even when every worker is busy.
        if route(&req) == Route::Inline {
            if let Some(resp) = respond_value(&req) {
                send(&out, &resp);
            }
            continue;
        }
        // Admission: a call past `workers + queue` is refused at once, so a runaway client cannot
        // queue unbounded work. The wait for a slot happens on the worker thread, so this loop keeps
        // reading (cancel, ping) while every slot is busy.
        // One atomic step: a separate load could see a count other threads had already moved.
        let n = active.fetch_add(1, Ordering::SeqCst) + 1;
        if n > limit {
            active.fetch_sub(1, Ordering::SeqCst);
            let text = format!(
                "qx busy: {} calls already running or queued (limit {}+{}); retry shortly",
                n - 1,
                limits.workers,
                limits.queue
            );
            // Every request that carries an id gets an answer, and a batch stays a batch.
            send_all(&out, &req, &Reply { structured: json!({ "source": "busy" }), ..Reply::error(text) });
            continue;
        }
        let req = Arc::new(req);
        // Registered here, on the reader thread, so a cancel read after this line finds the call.
        let pending = Pending::admit(&req);
        let (out_w, active_w, req_w) = (out.clone(), active.clone(), req.clone());
        // A refused spawn (memory pressure) answers this call instead of unwinding the reader loop.
        let spawned = std::thread::Builder::new().name("qx-call".into()).spawn(move || {
            let (out, active, req) = (out_w, active_w, req_w);
            let _active = Active(active);
            let _pending = pending;
            if SHUTDOWN.load(Ordering::SeqCst) {
                // The client is gone: never start work nobody will read, but still answer
                // every id that was waiting.
                send_all(&out, &req, &Reply::error("qx is shutting down; the call was not run"));
                return;
            }
            let started = arrived.elapsed();
            if let Some(resp) = respond_value(&req) {
                let done = arrived.elapsed();
                send(&out, &resp);
                if trace_calls() {
                    eprintln!("[call] start +{:?} work {:?} total {:?}", started, done - started, arrived.elapsed());
                }
            }
        });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
            send_all(&out, &req, &Reply::error("could not start a worker thread; retry shortly"));
        }
    }

    // The client closed stdin. Stop the work rather than let it run to its own timeout: children
    // die with qx's job object, and a call still waiting for a slot never starts.
    cancel_all();
    let deadline = std::time::Instant::now() + limits.drain;
    while active.load(Ordering::SeqCst) > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    0
}

/// `QX_TRACE_CALLS=1`: one stderr line per call with where its time went.
fn trace_calls() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("QX_TRACE_CALLS").is_some())
}

/// Inline answers and worker answers differ only in where they run, never in content: this is the
/// routing rule, so a `tools/call` notification is never handed to a worker.
#[derive(Debug, PartialEq)]
enum Route {
    Inline,
    Worker,
}

fn is_worker(req: &Value) -> bool {
    req.get("method").and_then(Value::as_str) == Some("tools/call") && req.get("id").is_some()
}

fn route(req: &Value) -> Route {
    let worker = match req {
        Value::Array(batch) => batch.iter().any(is_worker),
        one => is_worker(one),
    };
    if worker {
        Route::Worker
    } else {
        Route::Inline
    }
}

/// Answers a request refused before it ran: each `tools/call` with an id gets `reply`, and the other
/// items of a batch (ping, list, cancel) get their normal answer, so a batch stays a batch.
fn send_all<W: Write>(out: &Mutex<W>, req: &Value, reply: &Reply) {
    let answer = |item: &Value| match item.get("id") {
        Some(id) if is_worker(item) => Some(message(Some(id.clone()), reply.clone())),
        _ => guarded(item),
    };
    match req {
        Value::Array(batch) => {
            let replies: Vec<Value> = batch.iter().filter_map(answer).collect();
            if !replies.is_empty() {
                send(out, &Value::Array(replies));
            }
        }
        one => {
            if let Some(resp) = answer(one) {
                send(out, &resp);
            }
        }
    }
}

fn send<W: Write>(out: &Mutex<W>, resp: &Value) {
    if let Ok(s) = serde_json::to_string(resp) {
        // A poisoned lock still holds a usable writer.
        let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(o, "{s}");
        let _ = o.flush();
    }
}

/// Decrements the in-flight counter even if a worker panics, so shutdown
/// cannot hang waiting for a thread that never finished.
struct Active(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One input line to its reply. Malformed input and handler panics still get an
/// answer: a client waiting on an id would otherwise hang forever.
#[cfg(test)]
fn respond(line: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(req) => respond_value(&req),
        Err(_) => Some(rpc_error(Value::Null, -32700, "parse error")),
    }
}

/// The same answer for an already-parsed request, so the server parses each line once.
fn respond_value(req: &Value) -> Option<Value> {
    if let Value::Array(batch) = req {
        if batch.is_empty() {
            return Some(rpc_error(Value::Null, -32600, "invalid request: empty batch"));
        }
        let replies: Vec<Value> = batch.iter().filter_map(guarded).collect();
        return (!replies.is_empty()).then_some(Value::Array(replies));
    }
    guarded(req)
}

fn guarded(req: &Value) -> Option<Value> {
    if !req.is_object() {
        return Some(rpc_error(Value::Null, -32600, "invalid request"));
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(req))).unwrap_or_else(|_| {
        let id = req.get("id").cloned()?;
        if req.get("method").and_then(Value::as_str) == Some("tools/call") {
            return Some(message(Some(id), Reply::error("qx internal error: the command handler panicked")));
        }
        Some(rpc_error(id, -32603, "internal error"))
    })
}

/// MCP revisions qx answers in, newest first. The tools and results here do not differ between them.
const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn handle(req: &Value) -> Option<Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    if method == "notifications/cancelled" {
        if let Some(rid) = req.pointer("/params/requestId") {
            cancel(rid);
        }
        return None;
    }
    // No `id` means a notification: it is never answered, and never run.
    let id = req.get("id").cloned()?;
    match method {
        "initialize" => {
            // Echo a version qx speaks; for any other, answer with the newest and let the client decide.
            let ver = req
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .and_then(|v| PROTOCOL_VERSIONS.iter().find(|p| **p == v))
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            // The client names itself here; from now on every message is written for it.
            client::set_current(Client::detect(
                req.pointer("/params/clientInfo/name").and_then(Value::as_str),
                |k| std::env::var(k).ok(),
            ));
            // Once, before the instructions and the tool list that name it.
            crate::fsops::set_project(crate::fsops::project_folder(
                client::current(),
                std::env::var("CLAUDE_PROJECT_DIR").ok().as_deref(),
                std::env::current_dir().ok().as_deref(),
            ));
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": ver,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "qx", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": client::current().instructions(crate::fsops::project().as_deref())
                }
            }))
        }
        "ping" => Some(ok(Some(id), json!({}))),
        "tools/list" => {
            let mut tools = vec![run_schema(), fs_schema()];
            if client::current() == Client::ClaudeCode {
                // For the mod: `$.mcp.call(.., {asApp: true})` reaches it, the model is never told of it.
                tools.push(json!({ "name": "hook", "description": "For qx's own hook.", "inputSchema": { "type": "object" },
                    "_meta": { "ui": { "visibility": ["app"] } } }));
            }
            Some(ok(Some(id), json!({ "tools": tools })))
        }
        "tools/call" => Some(call_logged(req, Some(id))),
        _ => Some(rpc_error(id, -32601, "method not found")),
    }
}

fn fs_stats_key(args: &Value) -> String {
    if args.get("ops").is_some_and(|v| !v.is_null()) {
        return "batch".to_string();
    }
    let op = crate::fsops::op_of(args);
    if op.is_empty() { "?".to_string() } else { op }
}

/// `call_tool` as a message, plus one ledger line (see `stats`): tool, op or command's first word, time and sizes.
fn call_logged(req: &Value, id: Option<Value>) -> Value {
    // Kept from the model (see `tools/list`): only a hook or qx's mod names it.
    if req.pointer("/params/name").and_then(Value::as_str) == Some("hook") {
        let event = req.pointer("/params/arguments").unwrap_or(&Value::Null);
        // Only a mod can use an answer; a settings hook can do no more than change the line.
        let (line, cwd) = (event["tool_input"]["command"].as_str(), event["cwd"].as_str());
        if let (Some(true), Some(line), Some(cwd)) = (event["answer"].as_bool(), line, cwd) {
            if crate::hook::may_answer(line, Some(std::path::Path::new(cwd))) {
                let reply = run_call(&id, &json!({ "command": line, "cwd": cwd }), None);
                let text = json!({ "ran": reply.text }).to_string();
                return ok(id, json!({ "content": [{ "type": "text", "text": text }] }));
            }
        }
        let said = crate::hook::answer(event);
        let text = said.map_or_else(|| "{}".to_string(), |v| v.to_string());
        return ok(id, json!({ "content": [{ "type": "text", "text": text }] }));
    }
    let started = std::time::Instant::now();
    let reply = call_tool(req, &id);
    if stats::enabled() {
        log_call(req, &reply, started.elapsed());
    }
    message(id, reply)
}

fn log_call(req: &Value, reply: &Reply, took: Duration) {
    let args = req.pointer("/params/arguments").unwrap_or(&Value::Null);
    let (tool, key) = match req.pointer("/params/name").and_then(Value::as_str) {
        Some("fs") => ("fs", fs_stats_key(args)),
        Some("run") => (
            "run",
            if args.get("job").is_some() {
                "job".to_string()
            } else if args.get("cmds").is_some_and(|v| !v.is_null()) {
                "batch".to_string()
            } else {
                stats::first_word(
                    args.get("program").or_else(|| args.get("command")).and_then(Value::as_str).unwrap_or("?"),
                )
            },
        ),
        _ => return,
    };
    let sent = if reply.billed > 0 { reply.billed } else { reply.text.len() };
    stats::record(stats::Entry {
        tool,
        key,
        ms: took.as_millis() as u64,
        code: reply.exit.unwrap_or(i32::from(reply.is_error)),
        raw: if reply.raw > 0 { reply.raw } else { sent },
        reply: sent,
        flags: if reply.text.starts_with("[qx] unchanged since your last ") { "unchanged" } else { "" },
        client: client::current().ledger_key(),
        tool_error: reply.is_error && reply.exit.is_none(),
    });
}

fn ok(id: Option<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": result })
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Filesystem calls still running after their caller was cancelled and stopped waiting. Capped so
/// repeated cancelled scans cannot pile up threads and disk work without limit.
static FS_STRAYS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

const MAX_FS_STRAYS: usize = 4;

/// Held by a `cancellable` thread and, on cancel, by its waiter: whichever lets go second
/// settles the stray count, so a thread that ends before the waiter counts it is never leaked.
struct Stray(Arc<AtomicBool>);

impl Drop for Stray {
    fn drop(&mut self) {
        if self.0.swap(true, Ordering::SeqCst) {
            FS_STRAYS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Run `work` on its own thread and wait for it, but stop waiting at once when the call is cancelled.
/// The thread is left to finish alone. Err says why there is no value.
fn cancellable<T: Send + 'static>(call: &Inflight, work: impl FnOnce() -> T + Send + 'static) -> Result<T, &'static str> {
    use std::sync::mpsc::RecvTimeoutError;
    if FS_STRAYS.load(Ordering::SeqCst) >= MAX_FS_STRAYS {
        return Err("not started: earlier cancelled fs calls are still running; retry shortly");
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let done = Arc::new(AtomicBool::new(false));
    let stray = Stray(done.clone());
    #[cfg(test)]
    let default = crate::fsops::TEST_DEFAULT.with_borrow(Clone::clone);
    std::thread::Builder::new()
        .name("qx-fs".into())
        .spawn(move || {
            #[cfg(test)]
            crate::fsops::TEST_DEFAULT.set(default);
            let _stray = stray;
            let _ = tx.send(work());
        })
        .map_err(|_| "could not start a worker thread")?;
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Disconnected) => return Err("panicked"),
            Err(RecvTimeoutError::Timeout) if call.cancelled() => {
                FS_STRAYS.fetch_add(1, Ordering::SeqCst);
                drop(Stray(done));
                return Err("cancelled; it may still finish in the background");
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn call_tool(req: &Value, id: &Option<Value>) -> Reply {
    let name = req.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
    // Borrowed, since a write's `content` can be megabytes. Only `fs` copies it, for its own thread.
    static NO_ARGS: OnceLock<Value> = OnceLock::new();
    let args = req.pointer("/params/arguments").unwrap_or_else(|| NO_ARGS.get_or_init(|| json!({})));
    if name == "fs" {
        // On its own thread, so a cancel is answered at once; `fsops` has no cancel hook, so the work
        // (a big grep, a write) finishes alone.
        let call = Inflight::begin(id);
        if call.cancelled() {
            return fs_error("[qx] cancelled before it started; not run");
        }
        let args = args.clone();
        return match cancellable(&call, move || crate::fsops::call(&args)) {
            Ok(mut reply) => {
                // A stub stands in for the whole file (or an unchanged read-only op): credit those bytes.
                let s = &reply.structured;
                let whole_read = s.get("op") == Some(&json!("read"))
                    && s.get("start_line") == Some(&json!(1))
                    && s.get("end_line") == s.get("total_lines");
                let other_mem = s.get("op") != Some(&json!("read")) && s.get("op") != Some(&json!("image"));
                if s.get("unchanged") == Some(&json!(true)) && (whole_read || other_mem) {
                    if let Some(b) = s.get("bytes").and_then(Value::as_u64) {
                        reply.raw = b as usize;
                    }
                }
                reply
            }
            Err(why) => fs_error(format!("[qx] fs call {why}")),
        };
    }
    if name != "run" {
        return Reply::error("unknown tool (expected `run` or `fs`)");
    }
    run_call(id, args, None)
}

/// An `fs` call that never reached `fsops`: its structured reply has the same `fallback` as any other.
fn fs_error(text: impl Into<String>) -> Reply {
    Reply { structured: json!({ "fallback": crate::fsops::NO_FALLBACK }), ..Reply::error(text) }
}

/// The JSON-RPC message for a tool's answer, in the shape this client reads.
fn message(id: Option<Value>, reply: Reply) -> Value {
    let mut structured = match reply.structured {
        // A key left out means its default. A null would break the output schema, and a client that
        // checks it then throws the whole reply away.
        Value::Object(m) => m.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => serde_json::Map::new(),
    };
    let mut content = vec![json!({ "type": "text", "text": reply.text })];
    for img in reply.images {
        content.push(json!({
            "type": "image",
            "data": img.data,
            "mimeType": img.mime_type,
        }));
    }
    let mut result = json!({
        "content": content,
        "isError": reply.is_error
    });
    // The output policy decides whether the JSON copy exists at all: dsh, Claude Code and Hermes
    // reject a result that has a schema but no `structuredContent`, and Hermes prints both copies.
    match client::current().spec().structured {
        Structured::Off => {}
        Structured::Meta => {
            structured.remove("stdout");
            structured.remove("stderr");
            result["structuredContent"] = structured.into();
        }
        Structured::Full => result["structuredContent"] = structured.into(),
    }
    ok(id, result)
}
