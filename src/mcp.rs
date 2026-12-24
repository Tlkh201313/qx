//! MCP (stdio) server exposing `run` (commands) and `fs` (filesystem).
//!
//! Tool names, fallback pointers and output shape come from `client`, so the same
//! server speaks correctly to dsh, Claude Code, Codex, OpenCode, Hermes and pi.

use crate::client::{self, Client, Native, Structured};
use crate::{builtin, compact, digest, exec, guard, npm, redact, runmem, stats};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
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
    // The server outlives its calls, so a parked PowerShell is ready for the next one.
    #[cfg(windows)]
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
            send_all(&out, &req, |id| {
                tool_result(Some(id), &text, true, json!({ "source": "busy" }))
            });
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
                send_all(&out, &req, |id| {
                    tool_text(Some(id), "qx is shutting down; the call was not run", true)
                });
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
            send_all(&out, &req, |id| tool_text(Some(id), "could not start a worker thread; retry shortly", true));
        }
    }

    // The client closed stdin. Stop the work rather than let it run to its own timeout: children
    // die with qx's job object, and a call still waiting for a slot never starts.
    cancel_all();
    let deadline = std::time::Instant::now() + limits.drain;
    while active.load(Ordering::SeqCst) > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    stats::flush();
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
fn send_all<W: Write>(out: &Mutex<W>, req: &Value, reply: impl Fn(Value) -> Value) {
    let answer = |item: &Value| match item.get("id") {
        Some(id) if is_worker(item) => Some(reply(id.clone())),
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

/// Set once the client has closed its end: no command may start after it.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Running `tools/call`s by request id, so `notifications/cancelled` can stop the right one.
static INFLIGHT: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

/// Ids of admitted `tools/call`s whose worker has not finished, each with whether a cancel named it
/// before it began (it was still waiting for a worker slot). Only these carry a cancel forward: a
/// late cancel for a finished id must not stop a later call that reuses the id.
static PENDING: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

/// Holds a request's call ids in `PENDING` from admission until its worker is done.
struct Pending(Vec<String>);

impl Pending {
    fn admit(req: &Value) -> Self {
        let items = match req {
            Value::Array(batch) => batch.as_slice(),
            one => std::slice::from_ref(one),
        };
        let keys: Vec<String> = items
            .iter()
            .filter(|item| is_worker(item))
            .filter_map(|item| item.get("id"))
            .map(Value::to_string)
            .collect();
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(keys.iter().map(|k| (k.clone(), false)));
        Pending(keys)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        for key in &self.0 {
            if let Some(i) = pending.iter().position(|(k, _)| k == key) {
                pending.swap_remove(i);
            }
        }
    }
}

struct Inflight {
    key: Option<String>,
    flag: Option<Arc<AtomicBool>>,
    owns_entry: bool,
}

impl Inflight {
    /// Whether the client cancelled this call (or went away) before it started: it must not run at all.
    fn cancelled(&self) -> bool {
        self.flag.as_ref().is_some_and(|f| f.load(Ordering::Relaxed))
    }

    fn flag(&self) -> Option<Arc<AtomicBool>> {
        self.flag.clone()
    }

    /// Child view sharing a parent call's cancel flag without registering or clearing `INFLIGHT`.
    fn child(flag: Option<Arc<AtomicBool>>) -> Self {
        Inflight { key: None, flag, owns_entry: false }
    }

    /// Registers the calling worker thread's command for cancellation until dropped.
    fn begin(id: &Option<Value>) -> Self {
        let Some(key) = id.as_ref().map(Value::to_string) else {
            return Inflight { key: None, flag: None, owns_entry: false };
        };
        // Lock order is always INFLIGHT then PENDING, held across check-and-insert, so a cancel
        // lands either in the flag or in the pending entry this reads, never between the two.
        let flag = {
            let mut running = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            let early = PENDING.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(k, c)| *k == key && *c);
            let flag = Arc::new(AtomicBool::new(SHUTDOWN.load(Ordering::SeqCst) || early));
            running.push((key.clone(), flag.clone()));
            flag
        };
        exec::set_cancel(Some(flag.clone()));
        Inflight { key: Some(key), flag: Some(flag), owns_entry: true }
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        if self.owns_entry {
            if let Some(key) = &self.key {
                INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| k != key);
                exec::set_cancel(None);
            }
        }
    }
}

fn cancel(id: &Value) {
    let key = id.to_string();
    let mut found = false;
    let running = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()); // held to the end: see `Inflight::begin`
    for (k, flag) in running.iter() {
        if *k == key {
            flag.store(true, Ordering::Relaxed);
            found = true;
        }
    }
    if !found {
        for (k, early) in PENDING.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
            if *k == key {
                *early = true;
            }
        }
    }
}

/// The client is gone: refuse new work and stop what runs. Children are killed by qx's job object.
fn cancel_all() {
    SHUTDOWN.store(true, Ordering::SeqCst);
    cancel_jobs();
    let running = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    for (_, flag) in running.iter() {
        flag.store(true, Ordering::Relaxed);
    }
}

/// The process-spawn gate of the running server (none for the CLI and most tests).
static SPAWN_GATE: Mutex<Option<Arc<Gate>>> = Mutex::new(None);

/// A slot for one real process. Waits for a free one until `deadline`, and gives up at once when the
/// call is cancelled; `None` inside `Ok` means there is no gate to wait on. Err is the reply text.
fn spawn_slot(deadline: std::time::Instant) -> Result<Option<Slot>, String> {
    let gate = SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(gate) = gate else { return Ok(None) };
    match gate.acquire_until(deadline, &exec::should_stop) {
        Some(slot) => Ok(Some(slot)),
        None if exec::should_stop() => Err("cancelled before it started; not run".to_string()),
        None => Err("every command slot stayed busy until the timeout (long commands are running); not started. Retry, or raise QX_MCP_WORKERS".to_string()),
    }
}

/// Counting gate: at most N processes run at once; the rest wait on their own worker thread.
struct Gate {
    slots: std::sync::Mutex<usize>,
    cv: std::sync::Condvar,
}

impl Gate {
    fn new(n: usize) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            slots: std::sync::Mutex::new(n),
            cv: std::sync::Condvar::new(),
        })
    }

    fn acquire_until(self: &std::sync::Arc<Self>, deadline: std::time::Instant, stop: &dyn Fn() -> bool) -> Option<Slot> {
        let mut n = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        while *n == 0 {
            if stop() || std::time::Instant::now() >= deadline {
                return None;
            }
            n = self.cv.wait_timeout(n, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        }
        *n -= 1;
        Some(Slot(self.clone()))
    }
}

struct Slot(std::sync::Arc<Gate>);

impl Drop for Slot {
    fn drop(&mut self) {
        let mut n = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        self.0.cv.notify_one();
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
            return Some(tool_text(Some(id), "qx internal error: the command handler panicked", true));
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
        "tools/list" => Some(ok(
            Some(id),
            json!({ "tools": [run_schema(), fs_schema()] }),
        )),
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

/// `call_tool` plus one ledger line (see `stats`): tool, op or command's first word, time and sizes.
fn call_logged(req: &Value, id: Option<Value>) -> Value {
    if !stats::enabled() {
        return call_tool(req, id);
    }
    let started = std::time::Instant::now();
    stats::take_raw();
    stats::take_reply();
    stats::take_exit();
    let reply = call_tool(req, id);
    let args = req.pointer("/params/arguments").unwrap_or(&Value::Null);
    let text = |v: &Value| v.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("").to_string();
    let reply_text = text(&reply);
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
        _ => return reply,
    };
    let is_error = reply.pointer("/result/isError") == Some(&json!(true));
    let exit = stats::take_exit();
    let code = exit.unwrap_or(i32::from(is_error));
    let raw = stats::take_raw();
    let reply_override = stats::take_reply();
    let flags = if reply_text.starts_with("[qx] unchanged since your last ") {
        "unchanged"
    } else if reply.pointer("/result/structuredContent/source") == Some(&json!("replay")) {
        "replay"
    } else if reply_text.contains("moved to background job") || reply_text.contains(" started") && args.get("background").is_some() {
        "job"
    } else {
        ""
    };
    let reply_bytes = if reply_override > 0 { reply_override } else { reply_text.len() };
    stats::record(stats::Entry {
        tool,
        key,
        ms: started.elapsed().as_millis() as u64,
        code,
        raw: if raw > 0 { raw } else { reply_bytes },
        reply: reply_bytes,
        flags,
        client: client::current().ledger_key(),
        tool_error: is_error && exit.is_none(),
    });
    reply
}

fn ok(id: Option<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": result })
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Codex and Claude Code never show the model `structuredContent`, so advertising an
/// `outputSchema` for them would promise data that never arrives. Claude Code hides MCP
/// tools behind its tool search once they pass 10% of the context, and a model that must
/// look qx up first runs `Bash` instead: `anthropic/alwaysLoad` keeps both tools listed.
/// A server entry's own `"alwaysLoad": false` still wins.
fn fit_schema(schema: &mut Value, c: Client) {
    if let Value::Object(m) = schema {
        if c.structured() == Structured::Off {
            m.remove("outputSchema");
        }
        if c == Client::ClaudeCode {
            m.insert("_meta".into(), json!({ "anthropic/alwaysLoad": true }));
        }
    }
}

const NO_PROJECT_CWD_TEXT: &str = "Your workspace or a folder in it; paths are relative to it.";
const PROJECT_CWD_TEXT: &str = "Working dir. Leave out for the project folder; pass it on every call for any other.";

fn run_schema() -> Value {
    let c = client::current();
    let (cwd_text, cd) = match crate::fsops::project() {
        Some(_) => (PROJECT_CWD_TEXT, ""),
        None => (NO_PROJECT_CWD_TEXT, "`@cd <dir>` (default `cwd`; relative fs writes still need one), "),
    };
    let mut schema = json!({
        "name": "run",
        "title": "qx run",
        "description": format!(
            "Fast local command runner (replaces {}). `command` is the plain line, e.g. `python tools/x.py in.txt`: ls/cat/head/tail/wc/grep/sed/sort/cut/mkdir/rm/cp/mv/touch/which and pipes/chains run in-process, anything else in the shell it is written for, so add no `pwsh -Command`/`bash -c`. Inline code: `program`=`python`/`node`, `args`=[`-c`/`-e`, code]. Shortcuts: {}`@verify`/`@verify:fast`/`@test`/`@lint`/`@build`/`@check`/`@fmt`/`@status`/`@diff`/`@log`/`@hist`/`@hist:q`/`@show:k`/`@list`/`@drop:name`, `save` then `@name [args]` (persists, with its `cwd`), `cmds:[..]` (`parallel:true`). Output compacted/redacted; cuts save to `full_output`. Past `timeout_ms` (cap {}), continues as background job (`job`/`wait_ms`/`kill`; `kill_on_timeout` stops it).",
            c.native(Native::Shell),
            cd,
            human(Duration::from_millis(soft_ms()))
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "program": { "type": "string", "description": "Executable for `args`, not a shell." },
                "args": { "type": "array", "items": { "type": "string" }, "description": "Arg array (strings)." },
                "command": { "type": "string", "description": "Plain shell line (pipes/chains)." },
                "shell": { "type": "string", "enum": ["auto", "cmd", "bash", "powershell"], "default": "auto" },
                "cwd": { "type": "string", "description": cwd_text },
                "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Extra env vars." },
                "timeout_ms": { "type": "integer", "default": 120000, "description": "Wait ms before job (1000..3600000)." },
                "kill_on_timeout": { "type": "boolean", "description": "Kill at timeout instead of job." },
                "fresh": { "type": "boolean", "description": "Bypass passing test/lint replay." },
                "mode": { "type": "string", "enum": ["compact", "full"], "default": "compact" },
                "background": { "type": "boolean", "description": "Start as job immediately." },
                "job": { "type": "string", "description": "Job id or `list`." },
                "wait_ms": { "type": "integer", "description": "Wait ms on `job` (default 15000)." },
                "kill": { "type": "boolean", "description": "Kill `job`." },
                "save": { "type": "string", "description": "Save command as @name (persists across sessions)." },
                "cmds": { "type": "array", "items": { "anyOf": [{ "type": "string" }, { "type": "object" }] }, "description": "Batch commands (max 16)." },
                "parallel": { "type": "boolean", "description": "Run `cmds` concurrently (max 4)." },
                "stop_on_error": { "type": "boolean", "description": "Stop `cmds` on first fail (default true)." }
            }
        },
        "outputSchema": {
            "type": "object",
            "properties": {
                "blocked": { "type": "boolean" },
                "source": { "type": "string" },
                "exit_code": { "type": "integer" },
                "duration_ms": { "type": "integer" },
                "elapsed_ms": { "type": "integer" },
                "timed_out": { "type": "boolean" },
                "full_output": { "type": "string" },
                "job": { "type": "string" },
                "running": { "type": "boolean" },
                "truncated": { "type": "boolean" },
                "redactions": { "type": "integer" },
                "profile": { "type": "string" },
                "omitted_lines": { "type": "integer" },
                "stdout": { "type": "string" },
                "stderr": { "type": "string" },
                "guard_warning": { "type": ["string", "null"] },
                "error": { "type": "string" },
                "batch": { "type": "boolean" },
                "count": { "type": "integer" },
                "failed": { "type": "integer" },
                "skipped": { "type": "integer" },
                "items": { "type": "array", "items": { "type": "object" } }
            }
        }
    });
    fit_schema(&mut schema, c);
    schema
}

fn fs_schema() -> Value {
    let c = client::current();
    let (cwd_text, pass_cwd) = match crate::fsops::project() {
        Some(_) => (PROJECT_CWD_TEXT, ""),
        None => ("Working dir (defaults to last).", " Pass `cwd`."),
    };
    let mut schema = json!({
        "name": "fs",
        "title": "qx fs",
        "description": format!("In-process workspace files & images (replaces {}). ops: read", c.natives(&[Native::Read, Native::Write, Native::Edit, Native::Glob, Native::Grep])) + " (files/dirs/images, `symbol` slice, unchanged stub), image (unchanged/pixel-identical stub=0 tok, 1024px default, `paths` 2..9 tight contact sheet, `diff_crop`/`crop`/`detail=full`), write (prior read to overwrite), edit (unique `old_string` or `symbol`), glob, grep (regex), list, stat, outline, orient, symbols, refs, diff_symbols, context (byte-budgeted bundle), impact (transitive callers + tests), history. Batch via `ops:[..]` (max 32), `paths:[..]`, `edits:[..]`." + pass_cwd,
        "inputSchema": {
            "type": "object",
            "properties": {
                "op": { "type": "string", "enum": ["read", "image", "write", "edit", "glob", "grep", "list", "stat", "outline", "orient", "symbols", "refs", "diff_symbols", "context", "impact", "history"], "description": "Default read; a lone `pattern` is grep, or glob when shaped like `**/*.rs`." },
                "cwd": { "type": "string", "description": cwd_text },
                "path": { "type": "string", "description": "File or dir (default '.'); `f:10-40` or `f:10` reads those lines." },
                "content": { "type": "string" },
                "old_string": { "type": "string" },
                "new_string": { "type": "string" },
                "replace_all": { "type": "boolean" },
                "ops": { "type": "array", "items": { "type": "object" } },
                "paths": { "type": "array", "items": { "type": "string" } },
                "edits": { "type": "array", "items": { "type": "object" } },
                "pattern": { "type": "string", "description": "glob pattern, grep regex, or symbol/rev." },
                "include": { "type": "string", "description": "File glob filter." },
                "offset": { "type": "integer", "description": "1-based start line; -N = last N lines." },
                "limit": { "type": "integer", "description": "Max lines/items (read cap 2000; context bytes; impact depth)." },
                "max_results": { "type": "integer", "description": "Result cap (glob/impact/orient)." },
                "max_matches": { "type": "integer", "description": "grep match cap (default 250)." },
                "max_line_chars": { "type": "integer", "description": "Clip line length (default 2000)." },
                "ignore_case": { "type": "boolean" },
                "fresh": { "type": "boolean", "description": "Bypass unchanged stub." },
                "symbol": { "type": "string", "description": "Slice or replace named symbol." },
                "literal": { "type": "boolean", "description": "Plain-text grep." },
                "all": { "type": "boolean", "description": "Include ignored/generated dirs." },
                "n": { "type": "integer", "description": "history count (default 20)." },
                "grep": { "type": "string", "description": "history substring filter." },
                "searches": { "type": "boolean", "description": "history searches only." },
                "show": { "type": "string", "description": "history entry key." },
                "detail": { "type": "string", "enum": ["low", "medium", "high", "full", "diff"], "description": "image tier (low=768, medium=1024, high/full=1568, diff=auto-crop)." },
                "max_edge": { "type": "integer", "description": "image max long edge px (128..1568)." },
                "crop": { "type": "array", "items": { "type": "integer" }, "description": "image native crop [x,y,w,h]." },
                "diff_crop": { "type": "boolean", "description": "image auto-crop changed bbox." },
                "changed_only": { "type": "boolean", "description": "contact sheet: skip unchanged tiles." }
            },
            "required": []
        },
        "outputSchema": {
            "type": "object",
            "properties": {
                "op": { "type": "string" },
                "path": { "type": "string" },
                "file_path": { "type": "string" },
                "code": { "type": "string" },
                "count": { "type": "integer" },
                "shown": { "type": "integer" },
                "files": { "type": "integer" },
                "lines": { "type": "integer" },
                "total_lines": { "type": "integer" },
                "end_line": { "type": "integer" },
                "truncated": { "type": "boolean" },
                "scan_capped": { "type": "boolean" },
                "skipped_binary": { "type": "integer" },
                "skipped_large": { "type": "integer" },
                "created": { "type": "boolean" },
                "replacements": { "type": "integer" },
                "bytes": { "type": "integer" },
                "duration_ms": { "type": "integer" },
                "failed": { "type": "integer" },
                "skipped": { "type": "integer" },
                "results": { "type": "array", "items": { "type": "object" } },
                "fallback": { "type": "string" }
            }
        }
    });
    fit_schema(&mut schema, c);
    schema
}

/// The command line the digest classifies. Plain words stop after four args (long paths and
/// test names would only confuse the classifier), but every `-flag` counts: `-- --nocapture`
/// and `-s` ask for the output itself.
pub(crate) fn run_label(program: Option<&str>, args: &[String], cmdline: Option<&str>) -> String {
    let Some(p) = program else {
        return cmdline.unwrap_or("").to_string();
    };
    let base = p.rsplit(['\\', '/']).next().unwrap_or(p);
    let base = base.len().checked_sub(4).filter(|&i| base.is_char_boundary(i) && base[i..].eq_ignore_ascii_case(".exe")).map_or(base, |i| &base[..i]);
    let mut l = base.to_string();
    for (i, a) in args.iter().enumerate() {
        if !(a.starts_with('-') || (i < 4 && l.len() <= 80)) {
            continue;
        }
        if l.len() >= 400 {
            break;
        }
        l.push(' ');
        l.push_str(a);
    }
    l
}

/// A foreground call waits at most this long: dsh gives up on a tool call at 300 s, and an answer
/// that arrives after that is lost, so a command still running here becomes a background job.
const SOFT_MS_DEFAULT: u64 = 270_000;
/// Claude Code moves an MCP call still running after 120 s into a task that dies with the session:
/// answer with a job handle before that happens.
const SOFT_MS_CLAUDE: u64 = 100_000;

fn soft_ms() -> u64 {
    match client::current() {
        Client::ClaudeCode => SOFT_MS_CLAUDE,
        _ => SOFT_MS_DEFAULT,
    }
}
/// A background job is killed after this long, whatever `timeout_ms` said: that only sets how long
/// the first call waits (`kill_on_timeout` makes it the limit).
const JOB_MAX_MS: u64 = 3_600_000;
/// Live background jobs; below the process slots so a few jobs never starve ordinary commands.
const MAX_LIVE_JOBS: usize = 6;
/// A finished job stays pollable this long after its result was first reported.
const JOB_GRACE_MS: u64 = 30_000;

type RunResult = Result<(exec::Outcome, &'static str), String>;

/// What `render` needs to turn an outcome into a reply, kept with a job so a later poll renders it
/// exactly as the foreground call would have.
#[derive(Clone)]
struct RunCtx {
    label: String,
    cwd: Option<std::path::PathBuf>,
    full: bool,
    guard_warning: Option<String>,
    /// Said when the call named no `cwd`: the command ran in qx's own directory, which is rarely meant.
    cwd_note: Option<String>,
    /// Directory and command text to record in the repo history once the command ends; `None` for
    /// calls that must not be remembered (`mode: full`, a custom `env`).
    history: Option<(std::path::PathBuf, String, Option<String>)>,
    repeat_hint: Option<String>,
}

/// One command running on its own thread. The call that started it waits a while; when the command
/// outlives that wait it keeps running here and the model polls it by id.
struct JobRec {
    id: std::sync::Mutex<String>,
    ctx: RunCtx,
    started: std::time::Instant,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Option<Arc<exec::Progress>>>>,
    result: Mutex<Option<RunResult>>,
    cv: std::sync::Condvar,
    /// When a poll first reported the result: a second poll (a retry, a parallel call) still gets it until
    /// `JOB_GRACE_MS` later, then the job is forgotten.
    reported: Mutex<Option<std::time::Instant>>,
    /// The reply the first poll rendered, and the exit code of the command. A repeat poll answers from it, so the raw output (up to
    /// 32 MiB) is freed after the first report instead of being cloned and rendered again.
    rendered: Mutex<Option<(Value, i32)>>,
}

static JOBS: Mutex<Vec<Arc<JobRec>>> = Mutex::new(Vec::new());
static JOB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl JobRec {
    fn id(&self) -> String {
        self.id.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn done(&self) -> bool {
        self.result.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// The reply an earlier poll rendered, as the answer to call `id`.
    fn reply_again(&self, id: &Option<Value>) -> Option<Value> {
        let (mut reply, code) = self.rendered.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        stats::note_exit(code);
        reply["id"] = json!(id);
        Some(reply)
    }

    /// Wait until the command finishes, `until` passes, or the client cancels the waiting call.
    /// With `stop_on_cancel` (the call that started the command) a cancel stops the command and gives
    /// it 3 s to report; a status poll that is cancelled just stops waiting. `None` means still running.
    fn wait(&self, until: std::time::Instant, call: &Inflight, stop_on_cancel: bool) -> Option<RunResult> {
        let mut grace: Option<std::time::Instant> = None;
        let mut guard = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            // Cloned, not taken: a second poll of the same job (a retry, a parallel call) gets the result too.
            if let Some(r) = guard.as_ref() {
                return Some(r.clone());
            }
            if call.cancelled() && !stop_on_cancel {
                return None;
            }
            if call.cancelled() && grace.is_none() {
                self.cancel.store(true, Ordering::Relaxed);
                grace = Some(std::time::Instant::now() + Duration::from_secs(3));
            }
            let limit = grace.unwrap_or(until);
            let now = std::time::Instant::now();
            if now >= limit {
                return None;
            }
            guard = self
                .cv
                .wait_timeout(guard, (limit - now).min(Duration::from_millis(100)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// Run `work` on its own thread. Its cancel flag and progress slot belong to the job, so cancelling
/// the original request later does not reach a command that was already handed over.
fn spawn_runner(ctx: RunCtx, work: impl FnOnce() -> RunResult + Send + 'static) -> Arc<JobRec> {
    let rec = Arc::new(JobRec {
        id: std::sync::Mutex::new(String::new()),
        ctx,
        started: std::time::Instant::now(),
        cancel: Arc::new(AtomicBool::new(SHUTDOWN.load(Ordering::SeqCst))),
        progress: Arc::new(Mutex::new(None)),
        result: Mutex::new(None),
        cv: std::sync::Condvar::new(),
        reported: Mutex::new(None),
        rendered: Mutex::new(None),
    });
    let r = rec.clone();
    let spawned = std::thread::Builder::new().name("qx-run".into()).spawn(move || {
        exec::set_cancel(Some(r.cancel.clone()));
        exec::set_progress_slot(Some(r.progress.clone()));
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err("qx internal error: the command handler panicked".to_string()));
        *r.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
        r.cv.notify_all();
    });
    if spawned.is_err() {
        *rec.result.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Err("could not start a worker thread".to_string()));
    }
    rec
}

/// Make `rec` pollable. False when too many jobs are alive already.
fn register_job(rec: &Arc<JobRec>) -> bool {
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    sweep_reported(&mut jobs);
    // Results nobody fetched are dropped oldest first, so the list cannot grow without bound.
    while jobs.iter().filter(|j| j.done()).count() > 16 {
        if let Some(i) = jobs.iter().position(|j| j.done()) {
            jobs.remove(i);
        }
    }
    if jobs.iter().filter(|j| !j.done()).count() >= MAX_LIVE_JOBS {
        return false;
    }
    let n = JOB_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    *rec.id.lock().unwrap_or_else(|e| e.into_inner()) = format!("j{n}");
    jobs.push(rec.clone());
    true
}

/// Drop jobs whose result was reported more than `JOB_GRACE_MS` ago. Called with the list locked.
fn sweep_reported(jobs: &mut Vec<Arc<JobRec>>) {
    let grace = Duration::from_millis(JOB_GRACE_MS);
    jobs.retain(|j| j.reported.lock().unwrap_or_else(|e| e.into_inner()).is_none_or(|t| t.elapsed() < grace));
}

fn find_job(id: &str) -> Option<Arc<JobRec>> {
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    sweep_reported(&mut jobs);
    jobs.iter().find(|j| j.id() == id).cloned()
}

/// The client is gone: stop every background job too.
fn cancel_jobs() {
    for j in JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        j.cancel.store(true, Ordering::Relaxed);
    }
}

fn human(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// The reply for a command that is still running: its newest output and how to follow it up.
fn running_reply(id: Option<Value>, rec: &JobRec, headline: &str) -> Value {
    let (so, se) = rec.progress.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or_else(
        || (String::new(), String::new()),
        |p| p.peek(64 * 1024),
    );
    let tidy = |s: String| {
        let s = if s.contains('\x1b') { compact::strip_ansi(&s) } else { s };
        let s = if std::env::var("QX_REDACT").ok().as_deref() == Some("off") { s } else { redact::redact(&s).0 };
        compact::compact(&s, 40, 10, 30).0
    };
    let (so, se) = (tidy(so), tidy(se));
    let job = rec.id();
    let mut text = format!(
        "[qx] {headline}\nFollow: {{job:\"{job}\", wait_ms:{}}}; stop: {{job:\"{job}\", kill:true}}\n",
        soft_ms()
    );
    if !so.is_empty() {
        text.push_str("\n[stdout, newest]\n");
        text.push_str(&so);
        if !so.ends_with('\n') {
            text.push('\n');
        }
    }
    if !se.is_empty() {
        text.push_str("\n[stderr, newest]\n");
        text.push_str(&se);
        if !se.ends_with('\n') {
            text.push('\n');
        }
    }
    tool_result(
        id,
        &text,
        false,
        json!({ "job": job, "running": true, "elapsed_ms": rec.started.elapsed().as_millis() as u64 }),
    )
}

/// `run {job: "j1" | "list", wait_ms?, kill?}`: look at a background job, wait for it, or stop it.
fn job_call(id: Option<Value>, job: &str, wait_ms: u64, kill: bool) -> Value {
    let call = Inflight::begin(&id);
    if job == "list" {
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        sweep_reported(&mut jobs);
        if jobs.is_empty() {
            return tool_text(id, "[qx] no background jobs", false);
        }
        let mut text = String::new();
        for j in jobs.iter() {
            text.push_str(&format!(
                "{} {} {} {}\n",
                j.id(),
                if j.done() { "finished" } else { "running" },
                human(j.started.elapsed()),
                j.ctx.label.chars().take(100).collect::<String>()
            ));
        }
        return tool_text(id, &text, false);
    }
    let Some(rec) = find_job(job) else {
        let known: Vec<String> = JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|j| j.id()).collect();
        return tool_text(
            id,
            &format!("[qx] no job {job}; known: {} (jobs are lost when qx restarts)", if known.is_empty() { "none".into() } else { known.join(", ") }),
            true,
        );
    };
    // A second poll of a reported job (a retry, a parallel call) gets the reply the first one rendered.
    if let Some(v) = rec.reply_again(&id) {
        return v;
    }
    // A job that was still running when asked to stop was stopped by the caller, not by a timeout.
    let stopping = kill && !rec.done();
    let until = if kill {
        rec.cancel.store(true, Ordering::Relaxed);
        std::time::Instant::now() + Duration::from_secs(5)
    } else {
        std::time::Instant::now() + Duration::from_millis(wait_ms.min(soft_ms()))
    };
    match rec.wait(until, &call, kill) {
        Some(mut res) => {
            // Lost a race with a parallel poll that rendered and freed the raw output meanwhile.
            if let Some(v) = rec.reply_again(&id) {
                return v;
            }
            rec.reported.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(std::time::Instant::now);
            if stopping {
                if let Ok((o, _)) = &mut res {
                    o.timed_out = false;
                }
            }
            let how = if stopping { "stopped on request" } else { "finished" };
            let prefix = format!("[qx] job {job} {how} after {}\n", human(rec.started.elapsed()));
            let code = res.as_ref().map_or(1, |(o, _)| o.code);
            let reply = finish(id, res, &rec.ctx, &prefix);
            // Keep the rendered reply first, then let go of the raw output: a poll that finds the reply
            // never reads the output, and one that raced past the check above re-checks after `wait`.
            *rec.rendered.lock().unwrap_or_else(|e| e.into_inner()) = Some((reply.clone(), code));
            if let Some(Ok((o, _))) = rec.result.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                o.stdout = String::new();
                o.stderr = String::new();
            }
            reply
        }
        None => {
            let headline = if kill {
                format!("job {job} was asked to stop and has not exited yet ({} so far)", human(rec.started.elapsed()))
            } else {
                format!("job {job} still running ({})", human(rec.started.elapsed()))
            };
            running_reply(id, &rec, &headline)
        }
    }
}

fn finish(id: Option<Value>, res: RunResult, ctx: &RunCtx, prefix: &str) -> Value {
    match res {
        Ok((outcome, source)) => render(id, outcome, source, ctx, prefix),
        Err(e) => tool_text(id, &e, true),
    }
}

/// A string argument under any of the names a model may use (dsh's own shell tool says `workdir`).
fn text_arg<'a>(args: &'a Value, keys: &[&str]) -> Result<Option<&'a str>, String> {
    for key in keys {
        match args.get(*key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => return Ok(Some(s.as_str())),
            Some(other) => return Err(format!("`{key}` must be a string, got {other}")),
        }
    }
    Ok(None)
}

/// Whole numbers arrive as `5000`, `5000.0` or `"5000"`; anything else is an error, because guessing
/// a time limit is worse than asking.
fn number_arg(args: &Value, keys: &[&str]) -> Result<Option<u64>, String> {
    for key in keys {
        let Some(v) = args.get(*key).filter(|v| !v.is_null()) else { continue };
        let whole = v
            .as_u64()
            .or_else(|| v.as_f64().filter(|f| *f >= 0.0 && f.fract() == 0.0 && *f < 1e15).map(|f| f as u64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
        return match whole {
            Some(n) => Ok(Some(n)),
            None => Err(format!("`{key}` must be a whole number, got {v}")),
        };
    }
    Ok(None)
}

fn flag_arg(args: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| match args.get(*k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

/// Every key `run` reads, with the alternate spellings clients use (see `text_arg`, `number_arg`).
const RUN_KEYS: &[&str] = &[
    "program", "args", "command", "shell", "cwd", "workdir", "env", "timeout_ms", "timeoutMs", "kill_on_timeout", "mode",
    "background", "run_in_background", "job", "wait_ms", "kill", "fresh",
    "save", "cmds", "parallel", "stop_on_error",
    // Other agents' shell tools carry it; a note about the command, harmless to ignore.
    "description",
];

const MAX_MACROS: usize = 64;
const MAX_BATCH_CMDS: usize = 16;
const MAX_BATCH_PARALLEL: usize = 4;
const MAX_REPEAT_TRACK: usize = 256;
const REPEAT_HINT_MIN_CHARS: usize = 60;
// `build`, `check` and `fmt` are not reserved: a macro saved under one of those names before they
// became verbs keeps working and wins over the detected command (see `detected_verb`).
const RESERVED_VERBS: &[&str] = &["verify", "verify:fast", "test", "lint", "status", "diff", "log", "cd", "hist", "list", "macros"];
const CMD_AT_BUILTINS: &[&str] = &[
    "echo", "cls", "dir", "set", "ver", "rem", "exit", "type", "del", "copy", "move", "md",
    "mkdir", "rd", "rmdir", "call", "for", "if", "goto", "pause", "pushd", "popd", "title",
    "color", "prompt", "path",
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum SavedCmd {
    Direct { program: String, args: Vec<String> },
    Shell { command: String, shell: String },
}

#[derive(Clone, Copy, Default)]
struct StepMeta {
    exit_code: i32,
    blocked: bool,
    timed_out: bool,
    raw_bytes: usize,
    /// A batch step qx did not run (the guard, bad arguments, a missing folder): `exit_code` is qx's own.
    refused: bool,
}

impl StepMeta {
    fn exit(code: i32) -> Self {
        Self { exit_code: code, ..Self::default() }
    }
}

struct BatchCtx {
    parent_cancel: Option<Arc<AtomicBool>>,
}

#[derive(Clone)]
struct MacroEntry {
    name: String,
    cmd: SavedCmd,
    /// Optional working directory captured when `save` was called with an explicit `cwd`.
    cwd: Option<String>,
    persisted: bool,
}

/// The argument of an `@cd` line, empty for a bare `@cd`, whatever characters it holds: an `@cd`
/// line is never handed to a shell (cmd would run `cd` there, pin nothing and exit 0).
fn cd_arg(cmdline: &str) -> Option<&str> {
    let rest = cmdline.trim().strip_prefix('@')?;
    let tail = rest.get(2..)?;
    // cmd reads `@cd..`, `@cd\x`, `@cd/d x`, `@cd,x` and `@cd"x"` as `cd` too: anything that cannot
    // go on a macro name (`valid_macro_name`) ends the verb.
    let next = tail.chars().next();
    let is_cd = rest.get(..2).is_some_and(|v| v.eq_ignore_ascii_case("cd"))
        && next.is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':')));
    is_cd.then(|| tail.trim())
}

/// `@cd`'s argument as an existing absolute folder: one literal path, `~` for the home folder, `/c/x`
/// for `C:\x` on Windows. A relative path resolves against `base`, which is `None` only when the
/// default folder is gone.
fn resolve_cd_arg(raw: &str, base: Option<&Path>) -> Result<PathBuf, String> {
    if raw.contains(['$', '%', '\0', '\n', '\r']) {
        return Err("@cd takes one literal folder path (no $VAR or %VAR%)".into());
    }
    // cmd's `cd /d <path>` habit: the switch is dropped. A lone `/d` stays the `D:` drive.
    let raw = match raw.get(..2) {
        Some(sw) if sw.eq_ignore_ascii_case("/d") && raw[2..].starts_with(char::is_whitespace) => raw[2..].trim_start(),
        _ => raw,
    };
    let parts = crate::guard::args_from_text(raw);
    let [s] = parts.as_slice() else {
        return Err("@cd takes one folder path (quote a path with spaces)".into());
    };
    let home = || crate::resolve::home_dir().ok_or_else(|| "@cd: no home folder set (USERPROFILE or HOME)".to_string());
    let b = s.as_bytes();
    let p = if s == "~" {
        home()?
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        home()?.join(rest)
    } else if cfg!(windows) && b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
        PathBuf::from(format!("{}:\\{}", (b[1] as char).to_ascii_uppercase(), s.get(3..).unwrap_or("")))
    } else {
        PathBuf::from(s)
    };
    let p = match base {
        _ if p.is_absolute() => p,
        Some(base) => base.join(p),
        None => return Err("@cd: the default folder is gone; give an absolute path".into()),
    };
    let p = std::path::absolute(&p).unwrap_or(p);
    if !p.is_dir() {
        return Err(format!("@cd: not a directory: {}", p.display()));
    }
    Ok(p)
}

type FileSig = (std::time::SystemTime, u64, u64);

#[derive(Default)]
struct MacroStore {
    loaded: Option<(PathBuf, Option<FileSig>)>,
    entries: Vec<MacroEntry>,
}

enum SaveStatus {
    Persisted,
    SessionOnly(String),
    SessionSecret,
}

fn macro_store() -> &'static Mutex<MacroStore> {
    static STORE: OnceLock<Mutex<MacroStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(MacroStore::default()))
}

fn macros_path() -> Option<PathBuf> {
    if std::env::var("QX_MACROS").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return None;
    }
    if let Some(p) = std::env::var_os("QX_MACROS_FILE").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if cfg!(test) {
        return None;
    }
    stats::data_dir().map(|d| d.join("macros.json"))
}

fn bytes_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn file_sig(path: &Path) -> Option<FileSig> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md.modified().ok()?;
    let len = md.len();
    let bytes = std::fs::read(path).ok()?;
    Some((mtime, len, bytes_hash(&bytes)))
}

fn saved_cmd_desc(cmd: &SavedCmd) -> String {
    match cmd {
        SavedCmd::Direct { program, args } => {
            if args.is_empty() { program.clone() } else { format!("{program} {}", args.join(" ")) }
        }
        SavedCmd::Shell { command, shell } => {
            if shell == "auto" { command.clone() } else { format!("[{shell}] {command}") }
        }
    }
}

fn read_macros_file(path: &Path) -> Option<(Vec<MacroEntry>, FileSig)> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md.modified().ok()?;
    let bytes = std::fs::read(path).ok()?;
    let sig = (mtime, md.len(), bytes_hash(&bytes));
    let arr: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_MACROS));
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str).filter(|n| valid_macro_name(n)) else {
            continue;
        };
        let cmd = match item.get("kind").and_then(Value::as_str) {
            Some("direct") => {
                let Some(program) = item.get("program").and_then(Value::as_str).filter(|p| !p.trim().is_empty()) else {
                    continue;
                };
                // Reject entries with non-array or non-string args instead of silently mutating argv.
                let args: Vec<String> = match item.get("args") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => {
                        let mut parsed = Vec::with_capacity(a.len());
                        let mut ok = true;
                        for x in a {
                            match x.as_str() {
                                Some(s) => parsed.push(s.to_string()),
                                None => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if !ok {
                            continue;
                        }
                        parsed
                    }
                    Some(_) => continue,
                };
                SavedCmd::Direct { program: program.to_string(), args }
            }
            Some("shell") => {
                let Some(command) = item.get("command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) else {
                    continue;
                };
                let shell = item.get("shell").and_then(Value::as_str).unwrap_or("auto").to_string();
                SavedCmd::Shell { command: command.to_string(), shell }
            }
            _ => continue,
        };
        let cwd = item
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned);
        out.retain(|e: &MacroEntry| e.name != name);
        if out.len() >= MAX_MACROS {
            out.remove(0);
        }
        out.push(MacroEntry { name: name.to_string(), cmd, cwd, persisted: true });
    }
    Some((out, sig))
}

fn write_macros_file(path: &Path, entries: &[MacroEntry]) -> std::io::Result<Option<FileSig>> {
    use std::io::Write;
    use std::sync::atomic::AtomicU32;
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let arr: Vec<Value> = entries
        .iter()
        .filter(|e| e.persisted)
        .map(|e| {
            let mut obj = match &e.cmd {
                SavedCmd::Direct { program, args } => json!({
                    "name": e.name, "kind": "direct", "program": program, "args": args
                }),
                SavedCmd::Shell { command, shell } => json!({
                    "name": e.name, "kind": "shell", "command": command, "shell": shell
                }),
            };
            if let Some(cwd) = &e.cwd {
                obj["cwd"] = Value::String(cwd.clone());
            }
            obj
        })
        .collect();
    let body = serde_json::to_vec(&arr).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("macros.json"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    let write_res = f.write_all(&body).and_then(|()| f.flush());
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                let retryable = cfg!(windows)
                    && matches!(e.raw_os_error(), Some(5 | 32))
                    || e.kind() == std::io::ErrorKind::PermissionDenied;
                last_err = Some(e);
                if !retryable || attempt == 2 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    if let Some(e) = last_err {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(std::fs::metadata(path).ok().and_then(|m| m.modified().ok().map(|t| (t, m.len(), bytes_hash(&body)))))
}

fn sync_macros(g: &mut MacroStore, path: Option<&Path>) {
    let Some(p) = path else {
        g.loaded = None;
        return;
    };
    let switched = g.loaded.as_ref().is_some_and(|(lp, _)| lp != p);
    let sig = file_sig(p);
    if !switched && g.loaded.as_ref().is_some_and(|(_, ls)| *ls == sig) {
        return;
    }
    if sig.is_none() {
        g.entries.retain(|e| !e.persisted);
        g.loaded = Some((p.to_path_buf(), None));
        return;
    }
    if let Some((disk_entries, disk_sig)) = read_macros_file(p) {
        // Keep session-only entries (e.g. secret-bearing or failed-persist) while refreshing persisted entries.
        let session_only: Vec<MacroEntry> = g.entries.iter().filter(|e| !e.persisted).cloned().collect();
        let mut merged = disk_entries;
        for se in session_only {
            merged.retain(|e| e.name != se.name);
            merged.push(se);
        }
        g.entries = merged;
        g.loaded = Some((p.to_path_buf(), Some(disk_sig)));
    } else if switched {
        // Path changed and failed to read: drop stale persisted entries from the old path and retry next call.
        g.entries.retain(|e| !e.persisted);
        g.loaded = None;
    }
}

fn ci_prefix_rest<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    name.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &name[prefix.len()..])
}

fn drop_prefix_rest(name: &str) -> Option<&str> {
    ci_prefix_rest(name, "drop:")
}

fn is_history_verb(name: &str) -> bool {
    name.eq_ignore_ascii_case("hist")
        || ci_prefix_rest(name, "hist:").is_some()
        || ci_prefix_rest(name, "show:").is_some()
}

/// `@build`, `@check` or `@fmt`, unless a macro saved under that name takes it.
fn detected_verb(name: &str) -> Option<&'static str> {
    let verb = ["build", "check", "fmt"].into_iter().find(|v| v.eq_ignore_ascii_case(name))?;
    load_macro(name).is_none().then_some(verb)
}

fn valid_macro_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
        && !RESERVED_VERBS.iter().any(|v| v.eq_ignore_ascii_case(name))
        && drop_prefix_rest(name).is_none()
        && ci_prefix_rest(name, "hist:").is_none()
        && ci_prefix_rest(name, "show:").is_none()
}

fn builtin_git_verb(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    match name.to_ascii_lowercase().as_str() {
        "status" => Some(("git", &["status", "-sb"])),
        "diff" => Some(("git", &["diff"])),
        "log" => Some(("git", &["log", "-n", "10", "--oneline", "--decorate=short"])),
        _ => None,
    }
}

fn is_cmd_at_builtin(name: &str) -> bool {
    CMD_AT_BUILTINS.iter().any(|b| b.eq_ignore_ascii_case(name))
}

/// `@name` optionally followed by whitespace and trailing arguments (`@diff --stat`, `@test foo::bar`).
/// Declines lines containing shell metacharacters so pipelines, chains, redirects, and expansions
/// still go to `shell_plan` / shell untouched.
fn macro_ref_with_args(cmd: &str) -> Option<(&str, &str)> {
    let t = cmd.trim();
    let rest = t.strip_prefix('@')?;
    let (head, tail) = match rest.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if !tail.is_empty() && tail.contains(['|', '>', '<', ';', '&', '`', '$', '%', '\n', '\r']) {
        return None;
    }
    let max_len = if drop_prefix_rest(head).is_some() { 37 } else { 32 };
    (!head.is_empty()
        && head.len() <= max_len
        && head.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':')))
    .then_some((head, tail))
}

/// Peels a single leading `cd [/d] <existing-dir> &&|; <rest>` solely for memory/history keying,
/// respecting the resolved shell's exact `cd` semantics. Guard and execution always see the original line.
fn peel_simple_cd<'a>(cmd: &'a str, base_cwd: Option<&Path>, shell: &str) -> Option<(PathBuf, &'a str)> {
    let mut s = cmd.trim_start();
    if !s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("cd")) {
        return None;
    }
    s = &s[2..];
    if !s.starts_with(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    s = s.trim_start();
    let eff = if shell == "auto" { exec::pick_shell(cmd) } else { shell };
    let is_cmd = eff.eq_ignore_ascii_case("cmd");
    let is_bash = eff.eq_ignore_ascii_case("bash");
    let mut has_slash_d = false;
    if is_cmd
        && s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("/d"))
        && s.as_bytes().get(2).is_some_and(u8::is_ascii_whitespace)
    {
        has_slash_d = true;
        s = s[2..].trim_start();
    }
    let (raw_dir, mut after) = match s.chars().next()? {
        '"' => {
            let close = s[1..].find('"')?;
            (&s[1..1 + close], &s[2 + close..])
        }
        '\'' if !is_cmd => {
            let close = s[1..].find('\'')?;
            (&s[1..1 + close], &s[2 + close..])
        }
        '\'' => return None,
        _ => {
            let end = s.find(|c: char| c.is_ascii_whitespace() || matches!(c, '&' | ';' | '|'))?;
            (&s[..end], &s[end..])
        }
    };
    if raw_dir.is_empty() || raw_dir == "-" || raw_dir.contains(['$', '%', '`', '*', '?', '\0']) {
        return None;
    }
    // Reject Windows drive-relative paths (`C:foo`), which resolve against per-drive cwd instead of `base_cwd`.
    if cfg!(windows)
        && raw_dir.len() >= 2
        && raw_dir.as_bytes()[0].is_ascii_alphabetic()
        && raw_dir.as_bytes()[1] == b':'
        && !raw_dir.as_bytes().get(2).is_some_and(|b| matches!(b, b'\\' | b'/'))
    {
        return None;
    }
    after = after.trim_start();
    let rest = if let Some(r) = after.strip_prefix("&&") {
        r.trim_start()
    } else if !is_cmd {
        after.strip_prefix(';')?.trim_start()
    } else {
        return None;
    };
    if rest.is_empty() {
        return None;
    }
    let dir_owned: PathBuf = if is_bash
        && cfg!(windows)
        && raw_dir.len() >= 3
        && raw_dir.as_bytes()[0] == b'/'
        && raw_dir.as_bytes()[1].is_ascii_alphabetic()
        && raw_dir.as_bytes()[2] == b'/'
    {
        let drive = raw_dir.as_bytes()[1].to_ascii_uppercase() as char;
        PathBuf::from(format!("{drive}:{}", &raw_dir[2..]))
    } else {
        PathBuf::from(raw_dir)
    };
    // `cmd.exe` without `/d` does not change drive letter.
    if is_cmd && !has_slash_d && cfg!(windows) && dir_owned.is_absolute() {
        let cur = base_cwd.map(PathBuf::from).or_else(|| std::env::current_dir().ok())?;
        let drive_of = |p: &Path| {
            let s = crate::fsops::norm_dir_key(p);
            (s.len() >= 2 && s.as_bytes()[1] == b':').then(|| s.as_bytes()[0])
        };
        if drive_of(&dir_owned) != drive_of(&cur) {
            return None;
        }
    }
    let abs = if dir_owned.is_absolute() {
        dir_owned
    } else {
        base_cwd?.join(dir_owned)
    };
    let abs = std::path::absolute(&abs).ok()?;
    abs.is_dir().then_some((abs, rest))
}

fn runmem_key(cwd: Option<&Path>, label: &str) -> String {
    if let Some((dir, rest)) = peel_simple_cd(label, cwd, "auto") {
        return format!("{}\0{rest}", crate::fsops::norm_dir_key(&dir));
    }
    let dir = cwd.map(crate::fsops::norm_dir_key).unwrap_or_default();
    format!("{dir}\0{label}")
}

fn save_macro(name: &str, cmd: SavedCmd, cwd: Option<String>) -> SaveStatus {
    let path = macros_path();
    let has_secret = redact::redact(&saved_cmd_desc(&cmd)).1 > 0
        || cwd.as_deref().is_some_and(|c| redact::redact(c).1 > 0);
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    let Some(p) = &path else {
        g.entries.retain(|e| e.name != name);
        if g.entries.len() >= MAX_MACROS {
            g.entries.remove(0);
        }
        g.entries.push(MacroEntry { name: name.to_string(), cmd, cwd, persisted: false });
        return SaveStatus::SessionOnly(String::new());
    };
    if has_secret {
        g.entries.retain(|e| e.name != name);
        if g.entries.len() >= MAX_MACROS {
            g.entries.remove(0);
        }
        g.entries.push(MacroEntry { name: name.to_string(), cmd, cwd, persisted: false });
        return SaveStatus::SessionSecret;
    }
    let mut next = g.entries.clone();
    next.retain(|e| e.name != name);
    if next.iter().filter(|e| e.persisted).count() >= MAX_MACROS {
        if let Some(pos) = next.iter().position(|e| e.persisted) {
            next.remove(pos);
        }
    }
    next.push(MacroEntry { name: name.to_string(), cmd: cmd.clone(), cwd: cwd.clone(), persisted: true });
    match write_macros_file(p, &next) {
        Ok(sig) => {
            g.entries = next;
            g.loaded = Some((p.clone(), sig));
            SaveStatus::Persisted
        }
        Err(e) => {
            g.entries.retain(|x| x.name != name);
            if g.entries.len() >= MAX_MACROS {
                g.entries.remove(0);
            }
            g.entries.push(MacroEntry { name: name.to_string(), cmd, cwd, persisted: false });
            SaveStatus::SessionOnly(e.to_string())
        }
    }
}

fn drop_macro(name: &str) -> Result<bool, String> {
    let path = macros_path();
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    let Some(pos) = g.entries.iter().position(|e| e.name == name) else {
        return Ok(false);
    };
    let was_persisted = g.entries[pos].persisted;
    let mut next = g.entries.clone();
    next.remove(pos);
    if was_persisted {
        if let Some(p) = &path {
            let sig = write_macros_file(p, &next).map_err(|e| format!("failed to remove @{name} from disk: {e}"))?;
            g.loaded = Some((p.clone(), sig));
        }
    }
    g.entries = next;
    Ok(true)
}

fn load_macro(name: &str) -> Option<(SavedCmd, Option<String>)> {
    let path = macros_path();
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    g.entries.iter().find(|e| e.name == name).map(|e| (e.cmd.clone(), e.cwd.clone()))
}

fn list_macro_names() -> Vec<String> {
    let path = macros_path();
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    g.entries.iter().map(|e| format!("@{}", e.name)).collect()
}

fn note_repeat_hint(key_text: &str, display_cmd: &str) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let chars = display_cmd.chars().count();
    if chars < REPEAT_HINT_MIN_CHARS || redact::redact(display_cmd).1 > 0 {
        return None;
    }
    static SEEN: OnceLock<Mutex<std::collections::HashMap<u64, u8>>> = OnceLock::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key_text.hash(&mut h);
    let key = h.finish();
    let mut g = SEEN.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= MAX_REPEAT_TRACK && !g.contains_key(&key) {
        g.clear();
    }
    let count = g.entry(key).or_insert(0);
    *count = count.saturating_add(1);
    (*count == 2).then(|| format!("[qx] repeated {chars}c cmd; pass save:\"name\" to reuse as @name\n"))
}

fn filter_verify_steps(verb: &str, plan: &crate::fsops::VerifyPlan) -> Option<Vec<crate::fsops::VerifyStep>> {
    use crate::fsops::VerifyKind;
    match verb {
        "verify" => Some(plan.steps.clone()),
        "verify:fast" => Some(plan.steps.iter().filter(|s| s.kind != VerifyKind::Test).cloned().collect()),
        "test" => Some(plan.steps.iter().filter(|s| s.kind == VerifyKind::Test).cloned().collect()),
        "lint" => Some(plan.steps.iter().filter(|s| s.kind == VerifyKind::Lint).cloned().collect()),
        _ => None,
    }
}

fn list_macros_reply(id: Option<Value>, dir: &Path) -> Value {
    let plan = crate::fsops::detect_verify_plan(dir, false);
    let mut out = String::from("built-in git verbs: @status, @diff, @log (accept extra args)\n");
    let cd = if crate::fsops::project().is_some() { "" } else { "@cd <dir>, " };
    out.push_str(&format!("session/memory verbs: {cd}@hist, @hist:<query>, @show:<key>\n"));
    let path = macros_path();
    let saved = {
        let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
        sync_macros(&mut g, path.as_deref());
        g.entries.clone()
    };
    let mut verbs = String::new();
    for verb in ["verify", "verify:fast", "test", "lint"] {
        let steps = filter_verify_steps(verb, &plan).unwrap_or_default();
        if !steps.is_empty() {
            let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
            verbs.push_str(&format!("  @{verb}: {}\n", labels.join(" && ")));
        }
    }
    // A saved macro of the same name wins over a detected `@build`/`@check`/`@fmt`.
    for verb in ["build", "check", "fmt"] {
        if saved.iter().any(|e| e.name == verb) {
            continue;
        }
        if let Some(st) = crate::fsops::detect_verb_step(dir, verb) {
            verbs.push_str(&format!("  @{verb}: {}\n", st.label));
        }
    }
    if verbs.is_empty() {
        out.push_str("built-in project verbs: (no supported manifest in cwd)\n");
    } else {
        out.push_str(&format!("built-in project verbs ({}):\n{verbs}", plan.ecosystems.join(", ")));
    }
    if saved.is_empty() {
        out.push_str("saved macros: (none; pass `save: \"name\"` on any `run` call)\n");
    } else {
        let do_redact = std::env::var("QX_REDACT").ok().as_deref() != Some("off");
        out.push_str("saved macros:\n");
        for e in saved {
            let raw_desc = saved_cmd_desc(&e.cmd);
            let desc = if do_redact { redact::redact(&raw_desc).0 } else { raw_desc };
            let tag = if e.persisted { "" } else { " (session)" };
            let cwd_tag = match e.cwd {
                Some(c) => format!(" [in {}]", if do_redact { redact::redact(&c).0 } else { c }),
                None => String::new(),
            };
            out.push_str(&format!("  @{}{tag}: {desc}{cwd_tag}\n", e.name));
        }
    }
    tool_result(id, &out, false, json!({"source": "macros", "exit_code": 0}))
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

/// A saved macro as a `cmds` item. Its saved `cwd` applies only when neither the item nor the call names one.
fn saved_to_obj(
    saved: SavedCmd,
    saved_cwd: Option<String>,
    mut obj: serde_json::Map<String, Value>,
    outer: &Value,
) -> serde_json::Map<String, Value> {
    obj.remove("command");
    inherit_outer_keys(&mut obj, outer);
    if let Some(c) = saved_cwd.filter(|_| ["cwd", "workdir"].iter().all(|k| obj.get(*k).is_none_or(Value::is_null))) {
        obj.insert("cwd".into(), Value::String(c));
    }
    match saved {
        SavedCmd::Direct { program, args } => {
            obj.insert("program".into(), Value::String(program));
            obj.insert("args".into(), json!(args));
        }
        SavedCmd::Shell { command, shell } => {
            obj.insert("command".into(), Value::String(command));
            if obj.get("shell").and_then(Value::as_str).unwrap_or("auto") == "auto" && shell != "auto" {
                obj.insert("shell".into(), Value::String(shell));
            }
        }
    }
    obj
}

/// `{"program":"pwsh","command":"<line>"}` names the shell the line is for: the same call as
/// `{"shell":"powershell","command":"<line>"}`. Any other program beside a `command` stays an error,
/// since nothing says which of the two should run.
fn fold_shell_program(call: &Value) -> Option<Value> {
    let text = |k: &str| call.get(k).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
    let shell = match text("program")?.to_ascii_lowercase().trim_end_matches(".exe") {
        "pwsh" | "powershell" => "powershell",
        "bash" | "sh" => "bash",
        "cmd" => "cmd",
        _ => return None,
    };
    text("command")?;
    if args_list(call).map_or(true, |l| !l.is_empty()) {
        return None;
    }
    if text("shell").is_some_and(|s| s != "auto" && exec::shell_for("", s) != shell) {
        return None;
    }
    let mut call = call.as_object()?.clone();
    call.remove("program");
    call.insert("shell".into(), json!(shell));
    Some(Value::Object(call))
}

fn expand_item_to_args(item: &Value, outer: &Value, dir: &Path) -> Result<Vec<Value>, String> {
    let folded = fold_shell_program(item);
    let item = folded.as_ref().unwrap_or(item);
    let mut obj = match item {
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(after_at) = trimmed.strip_prefix('@') {
                if drop_prefix_rest(after_at).is_some() {
                    return Err("@drop:<name> is not allowed inside `cmds`".into());
                }
                if is_history_verb(after_at) {
                    return Err("@hist/@show are not allowed inside `cmds`".into());
                }
            }
            if cd_arg(s).is_some() {
                return Err("@cd is not allowed inside `cmds`; pass `cwd` on the call or item".into());
            }
            if let Some((name, tail)) = macro_ref_with_args(s) {
                if name.eq_ignore_ascii_case("hist") && !tail.is_empty() {
                    return Err("use @hist:<query> (no space) to filter history".into());
                }
                let extra_args = if tail.is_empty() { Vec::new() } else { crate::guard::args_from_text(tail) };
                if let Some(verb) = detected_verb(name) {
                    let Some(st) = crate::fsops::detect_verb_step(dir, verb) else {
                        return Err(format!("no @{verb} step detected in {}", dir.display()));
                    };
                    let mut argv = st.args;
                    argv.extend(extra_args);
                    let mut m = serde_json::Map::new();
                    m.insert("program".into(), Value::String(st.program));
                    m.insert("args".into(), json!(argv));
                    inherit_outer_keys(&mut m, outer);
                    return Ok(vec![Value::Object(m)]);
                }
                if let Some(steps) = filter_verify_steps(name, &crate::fsops::detect_verify_plan(dir, false)) {
                    if steps.is_empty() {
                        return Err(format!("no @{name} steps detected in {}", dir.display()));
                    }
                    if !extra_args.is_empty() && (!matches!(name, "test" | "lint") || steps.len() != 1) {
                        return Err(format!("@{name} accepts extra args only when one step is detected (got {})", steps.len()));
                    }
                    return Ok(steps
                        .into_iter()
                        .map(|st| {
                            let mut argv = st.args;
                            argv.extend(extra_args.iter().cloned());
                            let mut m = serde_json::Map::new();
                            m.insert("program".into(), Value::String(st.program));
                            m.insert("args".into(), json!(argv));
                            inherit_outer_keys(&mut m, outer);
                            Value::Object(m)
                        })
                        .collect());
                }
                if let Some((prog, args)) = builtin_git_verb(name) {
                    let mut argv: Vec<String> = args.iter().map(|x| (*x).to_string()).collect();
                    argv.extend(extra_args);
                    let mut m = serde_json::Map::new();
                    m.insert("program".into(), Value::String(prog.to_string()));
                    m.insert("args".into(), json!(argv));
                    inherit_outer_keys(&mut m, outer);
                    return Ok(vec![Value::Object(m)]);
                }
                if let Some((saved, saved_cwd)) = load_macro(name) {
                    if !extra_args.is_empty() {
                        match saved {
                            SavedCmd::Direct { program, mut args } => {
                                args.extend(extra_args);
                                let m = saved_to_obj(SavedCmd::Direct { program, args }, saved_cwd, serde_json::Map::new(), outer);
                                return Ok(vec![Value::Object(m)]);
                            }
                            SavedCmd::Shell { .. } => {
                                return Err(format!("@{name} was saved as a shell line; save with `program`+`args` to pass extra arguments"));
                            }
                        }
                    }
                    let m = saved_to_obj(saved, saved_cwd, serde_json::Map::new(), outer);
                    return Ok(vec![Value::Object(m)]);
                }
            }
            let mut m = serde_json::Map::new();
            m.insert("command".into(), Value::String(s.clone()));
            m
        }
        Value::Object(map) => {
            for bad in ["cmds", "job", "background", "run_in_background", "parallel", "stop_on_error", "save"] {
                if map.get(bad).is_some_and(|v| !v.is_null()) {
                    return Err(format!("`{bad}` is not allowed inside `cmds` items"));
                }
            }
            let mut m = map.clone();
            if m.get("program").and_then(Value::as_str).is_none_or(|p| p.trim().is_empty()) {
                if let Some(s) = m.get("command").and_then(Value::as_str) {
                    if cd_arg(s).is_some() {
                        return Err("@cd is not allowed inside `cmds`; pass `cwd` on the call or item".into());
                    }
                    let trimmed = s.trim();
                    if let Some(after_at) = trimmed.strip_prefix('@') {
                        if drop_prefix_rest(after_at).is_some() {
                            return Err("@drop:<name> is not allowed inside `cmds`".into());
                        }
                        if is_history_verb(after_at) {
                            return Err("@hist/@show are not allowed inside `cmds`".into());
                        }
                    }
                    if let Some((name, tail)) = macro_ref_with_args(s) {
                        if name.eq_ignore_ascii_case("hist") {
                            return Err(if tail.is_empty() {
                                "@hist/@show are not allowed inside `cmds`".into()
                            } else {
                                "use @hist:<query> (no space) to filter history".into()
                            });
                        }
                        if matches!(
                            name.to_ascii_lowercase().as_str(),
                            "verify" | "verify:fast" | "test" | "lint" | "status" | "diff" | "log"
                        ) || detected_verb(name).is_some()
                        {
                            return Err(format!("pass \"@{name}\" as a string item in `cmds` to expand it"));
                        }
                        if let Some((saved, saved_cwd)) = load_macro(name) {
                            if !tail.is_empty() {
                                let extra_args = crate::guard::args_from_text(tail);
                                m = match saved {
                                    SavedCmd::Direct { program, mut args } => {
                                        args.extend(extra_args);
                                        saved_to_obj(SavedCmd::Direct { program, args }, saved_cwd, m, outer)
                                    }
                                    SavedCmd::Shell { .. } => {
                                        return Err(format!("@{name} was saved as a shell line; save with `program`+`args` to pass extra arguments"));
                                    }
                                };
                            } else {
                                m = saved_to_obj(saved, saved_cwd, m, outer);
                            }
                        }
                    }
                }
            }
            m
        }
        _ => return Err("each item in `cmds` must be a command string or object".into()),
    };
    inherit_outer_keys(&mut obj, outer);
    Ok(vec![Value::Object(obj)])
}

fn judge_call(
    program: Option<&str>,
    list: &[String],
    cmdline: Option<&str>,
    shell: &str,
    cwd: Option<&Path>,
    user_env: &[(String, String)],
) -> (guard::Decision, String) {
    let guard_cmd = match program {
        Some(p) => std::iter::once(p).chain(list.iter().map(String::as_str)).collect::<Vec<_>>().join(" "),
        None => cmdline.unwrap_or("").to_string(),
    };
    let mut decision = if let Some(p) = program {
        guard::check(p, list, cwd)
    } else if let Some(c) = cmdline {
        guard::check_shell(c, shell, cwd)
    } else {
        guard::Decision::allow()
    };
    guard::merge(&mut decision, guard::check_env(user_env));
    if let Some(c) = cmdline.filter(|_| program.is_none()) {
        guard::merge(&mut decision, guard::check_env(&exec::peel_env(c).0));
    }
    (decision, guard_cmd)
}

fn args_list(args: &Value) -> Result<Vec<String>, String> {
    match args.get("args") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => {
            let mut list = Vec::with_capacity(a.len());
            for (i, x) in a.iter().enumerate() {
                match x.as_str() {
                    Some(s) => list.push(s.to_string()),
                    None => return Err(format!("args[{i}] must be a string, got {x}")),
                }
            }
            Ok(list)
        }
        Some(Value::String(s)) => Ok(crate::guard::args_from_text(s)),
        Some(_) => Err("`args` must be an array of strings".into()),
    }
}

fn blocked_reply(id: Option<Value>, decision: &guard::Decision) -> (Value, StepMeta) {
    let reply = tool_result(
        id,
        &format!(
            "[qx guard] BLOCKED: {}\nThe command was not executed. Rewrite it with explicit paths (no pipes into delete, no computed targets), or use the native shell tool if the user really wants it.",
            decision.summary()
        ),
        true,
        json!({
            "blocked": true,
            "source": "guard",
            "exit_code": 126,
            "guard_warning": decision.summary()
        }),
    );
    (reply, StepMeta { exit_code: 126, blocked: true, ..StepMeta::default() })
}

fn preflight_batch_guard(id: &Option<Value>, items: &[Value], default_dir: &Path) -> Option<(Value, StepMeta)> {
    for item in items {
        let user_env = env_arg(item).ok()?;
        let program = text_arg(item, &["program"]).ok().flatten().filter(|p| !p.trim().is_empty());
        let cmdline = text_arg(item, &["command"]).ok().flatten().filter(|c| !c.trim().is_empty());
        let list = args_list(item).ok()?;
        let shell = item.get("shell").and_then(Value::as_str).unwrap_or("auto");
        let cwd_buf = text_arg(item, &["cwd", "workdir"])
            .ok()
            .flatten()
            .map(crate::fsops::call_cwd);
        let cwd_ref = cwd_buf.as_deref().or(Some(default_dir));
        let (decision, guard_cmd) = judge_call(program, &list, cmdline, shell, cwd_ref, &user_env);
        if !decision.allowed() {
            guard::record("mcp", &guard_cmd, &decision);
            return Some(blocked_reply(id.clone(), &decision));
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

fn run_cmds_batch(id: Option<Value>, items: &[Value], outer: &Value, dir: &Path, outer_no_cwd: bool) -> (Value, StepMeta) {
    if items.is_empty() {
        return (tool_text(id, "`cmds` must not be empty", true), StepMeta::exit(1));
    }
    if items.len() > MAX_BATCH_CMDS {
        return (
            tool_text(id, &format!("`cmds` supports at most {MAX_BATCH_CMDS} items (got {})", items.len()), true),
            StepMeta::exit(1),
        );
    }
    let stop_on_error = match outer.get("stop_on_error") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        Some(other) => {
            return (tool_text(id, &format!("`stop_on_error` must be a boolean, got {other}"), true), StepMeta::exit(1));
        }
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
            Err(e) => return (tool_text(id, &format!("cmds[{i}]: {e}"), true), StepMeta::exit(1)),
        }
        if expanded.len() > MAX_BATCH_CMDS {
            return (tool_text(id, &format!("expanded `cmds` exceeds {MAX_BATCH_CMDS} steps"), true), StepMeta::exit(1));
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
    if let Some(blocked) = preflight_batch_guard(&id, &expanded, dir) {
        return blocked;
    }
    let parallel = flag_arg(outer, &["parallel"]);
    let inflight = Inflight::begin(&id);
    if inflight.cancelled() {
        let reply = tool_result(
            id,
            "exit_code: 124\ntimed_out: true\n(cancelled before it started; not run)\n",
            true,
            json!({"timed_out": true, "exit_code": 124, "source": "cancelled", "batch": true}),
        );
        return (reply, StepMeta { exit_code: 124, timed_out: true, ..StepMeta::default() });
    }
    let cli = client::current();
    let parent_cancel = inflight.flag();
    let total = expanded.len();
    type BatchResult = (String, StepMeta, u64, String);
    let exec_one = |item: &Value| -> BatchResult {
        let lbl = batch_item_label(item);
        let t0 = std::time::Instant::now();
        let batch_ctx = BatchCtx { parent_cancel: parent_cancel.clone() };
        stats::take_exit();
        let (resp, mut meta) = run_call_inner(None, item, Some(&batch_ctx));
        meta.refused = stats::take_exit().is_none() && meta.exit_code != 0 && !meta.timed_out;
        let ms = t0.elapsed().as_millis() as u64;
        let text = resp
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end()
            .to_string();
        (lbl, meta, ms, text)
    };

    let mut results: Vec<Option<BatchResult>> = vec![None; total];
    if parallel && total > 1 {
        let workers = total.min(MAX_BATCH_PARALLEL);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let stopped = AtomicBool::new(false);
        let slots: Vec<Mutex<Option<BatchResult>>> = (0..total).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let expanded = &expanded;
                let next = &next;
                let stopped = &stopped;
                let slots = &slots;
                let inflight = &inflight;
                scope.spawn(move || {
                    client::scoped(cli, || loop {
                        if inflight.cancelled() || (stop_on_error && stopped.load(Ordering::Relaxed)) {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = expanded.get(idx) else { break };
                        let r = exec_one(item);
                        if stop_on_error && (r.1.exit_code != 0 || r.1.blocked || r.1.timed_out) {
                            stopped.store(true, Ordering::Relaxed);
                        }
                        *slots[idx].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                    });
                });
            }
        });
        for (i, slot) in slots.into_iter().enumerate() {
            results[i] = slot.into_inner().unwrap_or(None);
        }
    } else {
        for (i, item) in expanded.iter().enumerate() {
            if inflight.cancelled() {
                break;
            }
            let r = exec_one(item);
            let failed = r.1.exit_code != 0 || r.1.blocked || r.1.timed_out;
            results[i] = Some(r);
            if failed && stop_on_error {
                break;
            }
        }
    }

    let skipped = results.iter().filter(|r| r.is_none()).count();
    let mut out = String::new();
    if outer_no_cwd && used_dir && !crate::fsops::default_is_quiet(dir) {
        out.push_str(&format!("[qx] no cwd given: ran in {}\n", dir.display()));
    }
    let mut items_j = Vec::with_capacity(total);
    let mut failed_n = 0usize;
    let mut any_blocked = false;
    let mut any_refused = false;
    let mut any_timed_out = false;
    let mut first_fail_code = 0i32;
    let mut total_ms = 0u64;
    let mut total_raw = 0usize;
    for (i, res) in results.into_iter().enumerate() {
        let Some((lbl, meta, ms, body)) = res else { continue };
        total_ms = total_ms.saturating_add(ms);
        total_raw = total_raw.saturating_add(meta.raw_bytes);
        any_blocked |= meta.blocked;
        any_refused |= meta.refused;
        any_timed_out |= meta.timed_out;
        let code = meta.exit_code;
        if code != 0 || meta.blocked || meta.timed_out {
            failed_n += 1;
            if first_fail_code == 0 {
                first_fail_code = if code != 0 { code } else if meta.timed_out { 124 } else { 126 };
            }
        }
        out.push_str(&format!("== [{}/{total}] {lbl} (exit {code}, {ms}ms) ==\n", i + 1));
        if !body.is_empty() {
            out.push_str(&body);
            out.push('\n');
        }
        items_j.push(json!({"label": lbl, "exit_code": code, "duration_ms": ms, "blocked": meta.blocked}));
    }
    if skipped > 0 {
        out.push_str(&format!("[qx] skipped {skipped} remaining command(s)\n"));
    }
    stats::note_raw(total_raw);
    // One exit code for the call, not that of whichever step ended last on this thread.
    stats::take_exit();
    if !any_refused {
        stats::note_exit(first_fail_code);
    }
    let mut room = crate::fsops::CLIENT_REPLY_BYTES - REPLY_FRAME_BYTES;
    if matches!(cli.structured(), Structured::Full) {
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
    let fault = any_refused || any_timed_out || (first_fail_code != 0 && cli.exit_is_error());
    let mut extra = json!({
        "batch": true,
        "source": if parallel { "batch-parallel" } else { "batch" },
        "count": items_j.len(),
        "failed": failed_n,
        "skipped": skipped,
        "exit_code": first_fail_code,
        "duration_ms": total_ms,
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
    (
        tool_result(id, &out, fault, extra),
        StepMeta { exit_code: first_fail_code, blocked: any_blocked, timed_out: any_timed_out, raw_bytes: total_raw, refused: any_refused },
    )
}

/// `env`: an object of strings. A name with `=` or nothing in it cannot be an environment variable.
fn env_arg(args: &Value) -> Result<Vec<(String, String)>, String> {
    let m = match args.get("env") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(other) => return Err(format!("`env` must be an object of strings, got {other}")),
    };
    m.iter()
        .map(|(k, v)| match v.as_str() {
            _ if k.is_empty() || k.contains(['=', '\0']) => Err(format!("`env` name {k:?} is not a valid variable name")),
            Some(s) if !s.contains('\0') => Ok((k.clone(), s.to_string())),
            _ => Err(format!("`env.{k}` must be a string, got {v}")),
        })
        .collect()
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

fn call_tool(req: &Value, id: Option<Value>) -> Value {
    let name = req.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
    // Borrowed: a write's `content` can be megabytes, and cloning it per call bought nothing.
    static NO_ARGS: OnceLock<Value> = OnceLock::new();
    let args = req.pointer("/params/arguments").unwrap_or_else(|| NO_ARGS.get_or_init(|| json!({})));
    if name == "fs" {
        // On its own thread, so a cancel is answered at once; `fsops` has no cancel hook, so the work
        // (a big grep, a write) finishes alone.
        let call = Inflight::begin(&id);
        if call.cancelled() {
            return fs_error(id, "[qx] cancelled before it started; not run");
        }
        let args = args.clone();
        return match cancellable(&call, move || {
            stats::take_raw();
            stats::take_reply();
            let reply = crate::fsops::call(&args);
            (reply, stats::take_raw(), stats::take_reply())
        }) {
            Ok((reply, raw, reply_override)) => {
                stats::note_raw(raw);
                if reply_override > 0 {
                    stats::note_reply(reply_override);
                }
                // A stub stands in for the whole file (or an unchanged read-only op): credit those bytes.
                let s = &reply.structured;
                let whole_read = s.get("op") == Some(&json!("read"))
                    && s.get("start_line") == Some(&json!(1))
                    && s.get("end_line") == s.get("total_lines");
                let other_mem = s.get("op") != Some(&json!("read")) && s.get("op") != Some(&json!("image"));
                if s.get("unchanged") == Some(&json!(true)) && (whole_read || other_mem) {
                    if let Some(b) = s.get("bytes").and_then(Value::as_u64) {
                        stats::note_raw(b as usize);
                    }
                }
                tool_result_with_images(id, &reply.text, &reply.images, reply.is_error, reply.structured)
            }
            Err(why) => fs_error(id, &format!("[qx] fs call {why}")),
        };
    }
    if name != "run" {
        return tool_text(id, "unknown tool (expected `run` or `fs`)", true);
    }
    run_call(id, args)
}

fn run_call(id: Option<Value>, args: &Value) -> Value {
    run_call_inner(id, args, None).0
}

fn run_call_inner(id: Option<Value>, args: &Value, batch: Option<&BatchCtx>) -> (Value, StepMeta) {
    let mut note = None;
    let (mut reply, meta) = run_call_noting(id, args, batch, &mut note);
    // Here, so no early return can forget it. Only a command that ran has said it already.
    if let (Some(n), Some(Value::String(t))) = (note, reply.pointer_mut("/result/content/0/text")) {
        if !t.contains(&n) {
            t.insert_str(0, &n.replacen("ran in", "used", 1));
        }
    }
    (reply, meta)
}

/// The note a call without `cwd` carries, unless running in `dir` needs none.
fn no_cwd_note(dir: Option<PathBuf>) -> Option<String> {
    dir.or_else(|| std::env::current_dir().ok())
        .filter(|d| !crate::fsops::default_is_quiet(d))
        .map(|d| format!("[qx] no cwd given: ran in {}\n", d.display()))
}

/// `note` is set as soon as the folder is known, under a project only: without one, only a command that
/// ran names its folder.
fn run_call_noting(id: Option<Value>, args: &Value, batch: Option<&BatchCtx>, note: &mut Option<String>) -> (Value, StepMeta) {
    let inside_batch = batch.is_some();
    let err = |id, msg: &str| (tool_text(id, msg, true), StepMeta::exit(1));
    let folded = fold_shell_program(args);
    let args = folded.as_ref().unwrap_or(args);
    // A misspelt key (`cwdd`, `timeout`) would run the command in the wrong place or for the wrong time.
    if let Some(bad) = args.as_object().and_then(|m| m.keys().find(|k| !RUN_KEYS.contains(&k.as_str()))) {
        return err(id, &format!("unknown argument `{bad}`; `run` takes: {}", RUN_KEYS.join(", ")));
    }
    let user_env = match env_arg(args) {
        Ok(e) => e,
        Err(e) => return err(id, &e),
    };

    // A field of the wrong type is an error: ignoring it would run the command somewhere else
    // (`cwd`), for another time (`timeout_ms`), or as a different command (`program`).
    let (program, cmdline, cwd_text, save_name) = match (
        text_arg(args, &["program"]),
        text_arg(args, &["command"]),
        text_arg(args, &["cwd", "workdir"]),
        text_arg(args, &["save"]),
    ) {
        (Ok(p), Ok(c), Ok(d), Ok(s)) => (p, c, d, s),
        (Err(e), _, _, _) | (_, Err(e), _, _) | (_, _, Err(e), _) | (_, _, _, Err(e)) => return err(id, &e),
    };
    let (timeout_arg, wait_arg) = match (number_arg(args, &["timeout_ms", "timeoutMs"]), number_arg(args, &["wait_ms"])) {
        (Ok(t), Ok(w)) => (t, w),
        (Err(e), _) | (_, Err(e)) => return err(id, &e),
    };
    let has_cmds = args.get("cmds").is_some_and(|v| !v.is_null());
    if let Some(job) = text_arg(args, &["job"]).ok().flatten().filter(|j| !j.trim().is_empty()) {
        if inside_batch {
            return err(id, "`job` is not allowed inside `cmds` items");
        }
        if has_cmds {
            return err(id, "use `job` alone (not with `cmds`)");
        }
        let reply = job_call(id, job.trim(), wait_arg.unwrap_or(15_000), flag_arg(args, &["kill"]));
        let code = reply.pointer("/result/structuredContent/exit_code").and_then(Value::as_i64).unwrap_or(0) as i32;
        return (reply, StepMeta::exit(code));
    }
    let save_name = save_name.filter(|s| !s.trim().is_empty()).map(str::trim);
    if let Some(s) = save_name {
        if inside_batch {
            return err(id, "`save` is not allowed inside `cmds` items");
        }
        if !valid_macro_name(s) {
            return err(
                id,
                &format!("invalid `save` name {s:?}: use 1..32 of [A-Za-z0-9_:-], not a reserved verb ({})", RESERVED_VERBS.join(", ")),
            );
        }
    }
    // A dropped non-string argument would silently run a different command.
    let list = match args_list(args) {
        Ok(l) => l,
        Err(e) => return err(id, &e),
    };
    // An empty `program` or `command` is an absent one.
    let program = program.filter(|p| !p.trim().is_empty());
    let cmdline = cmdline.filter(|c| !c.trim().is_empty());
    let background = flag_arg(args, &["background", "run_in_background"]);
    if let Some(cmds_val) = args.get("cmds").filter(|v| !v.is_null()) {
        if inside_batch {
            return err(id, "nested `cmds` is not supported");
        }
        if program.is_some() || cmdline.is_some() || !list.is_empty() || save_name.is_some() || background {
            return err(id, "use `cmds` alone (not with `program`, `args`, `command`, `save`, or `background`)");
        }
        let Some(items) = cmds_val.as_array() else {
            return err(id, "`cmds` must be an array of command strings or objects");
        };
        let dir = match cwd_text.map(crate::fsops::call_cwd) {
            Some(d) if !d.is_dir() => return err(id, &format!("cwd is not a directory: {}", d.display())),
            Some(d) => {
                crate::fsops::note_cwd(&d);
                d
            }
            None => match crate::fsops::default_cwd() {
                Ok(d) => d.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from(".")),
                Err(msg) => return err(id, &msg),
            },
        };
        return run_cmds_batch(id, items, args, &dir, cwd_text.is_none());
    }
    if program.is_some() && cmdline.is_some() {
        return err(id, "give `program` + `args`, or `command`, not both");
    }
    let shell = args.get("shell").and_then(|v| v.as_str()).unwrap_or("auto");

    if program.is_none() && !list.is_empty() {
        // `{"command":"git stash","args":["pop"]}` would otherwise run `git stash`.
        return err(id, "`args` go with `program`; with `command`, put the arguments in the command line");
    }
    // Absolute from here on: the guard, the built-ins and the child all mean the same directory.
    let cwd = cwd_text.map(crate::fsops::call_cwd);
    // A bad cwd must fail loudly: built-ins would otherwise run against the wrong place.
    if let Some(d) = cwd.as_ref().filter(|d| !d.is_dir()) {
        return err(id, &format!("cwd is not a directory: {}", d.display()));
    }
    // No `cwd`: the session default (see `fsops::default_cwd`), else qx's own directory.
    let explicit_cwd = cwd.is_some();
    let mut default_err = None;
    let mut cwd = match cwd {
        Some(d) => {
            if !inside_batch {
                crate::fsops::note_cwd(&d);
            }
            Some(d)
        }
        None => crate::fsops::default_cwd().unwrap_or_else(|msg| {
            default_err = Some(msg);
            None
        }),
    };
    // A default folder that is gone fails every call but an `@cd <dir>` that moves off it.
    let cd_line = if program.is_none() { cmdline.and_then(cd_arg) } else { None };
    if let Some(msg) = default_err.as_ref().filter(|_| cd_line.is_none_or(str::is_empty)) {
        return err(id, msg);
    }
    let noting = cwd_text.is_none() && !inside_batch && default_err.is_none() && crate::fsops::project().is_some();
    if noting {
        *note = no_cwd_note(cwd.clone());
    }
    if let Some(arg) = cd_line {
        if save_name.is_some() || background || inside_batch {
            return err(id, "@cd cannot be used with `save`, `background`, or inside `cmds`");
        }
        let base = if default_err.is_some() { None } else { cwd.clone().or_else(|| std::env::current_dir().ok()) };
        let target = if arg.is_empty() {
            base.unwrap_or_else(|| PathBuf::from("."))
        } else if crate::fsops::project().is_some() {
            return err(id, "@cd is off here: agents share this server, so it would move their calls too; pass `cwd` on the call");
        } else {
            match resolve_cd_arg(arg, base.as_deref()) {
                Ok(t) => {
                    crate::fsops::pin_cwd(&t);
                    t
                }
                Err(msg) => return err(id, &msg),
            }
        };
        let text = format!("[qx] cwd: {}\n", target.display());
        return (tool_result(id, &text, false, json!({"source": "cwd", "cwd": target.to_string_lossy(), "exit_code": 0})), StepMeta::exit(0));
    }

    // Expand `@verb` / `@cd` / `@drop:name` / saved `@name` shortcuts BEFORE guard so guard always checks the real command.
    let mut expanded_direct: Option<(String, Vec<String>)> = None;
    let mut expanded_shell: Option<(String, String)> = None;
    let mut was_shortcut = false;
    if program.is_none() {
        if let Some(after_at) = cmdline.map(str::trim).and_then(|t| t.strip_prefix('@')) {
            if let Some(target) = drop_prefix_rest(after_at) {
                if save_name.is_some() || background || inside_batch {
                    return err(id, "@drop:<name> cannot be used with `save`, `background`, or inside `cmds`");
                }
                if !valid_macro_name(target) {
                    return err(id, &format!("invalid macro name {target:?} for @drop"));
                }
                return match drop_macro(target) {
                    Ok(true) => (tool_result(id, &format!("[qx] removed @{target}\n"), false, json!({"source": "macros", "exit_code": 0})), StepMeta::exit(0)),
                    Ok(false) => err(id, &format!("unknown saved macro @{target}")),
                    Err(msg) => err(id, &msg),
                };
            }
            if is_history_verb(after_at) {
                if save_name.is_some() || background || inside_batch {
                    return err(id, "@hist/@show cannot be used with `save`, `background`, or inside `cmds`");
                }
                let dir = cwd.clone().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."));
                if after_at.eq_ignore_ascii_case("hist") {
                    let out = crate::history::list(&dir, 15, None, false, false);
                    return (tool_result(id, &out, false, json!({"source": "history", "exit_code": 0})), StepMeta::exit(0));
                }
                if let Some(q) = ci_prefix_rest(after_at, "hist:") {
                    if q.len() > 64 {
                        return err(id, "@hist:<query> must be at most 64 bytes");
                    }
                    let filter = (!q.trim().is_empty()).then_some(q.trim());
                    let out = crate::history::list(&dir, 15, filter, false, false);
                    return (tool_result(id, &out, false, json!({"source": "history", "exit_code": 0})), StepMeta::exit(0));
                }
                if let Some(k) = ci_prefix_rest(after_at, "show:") {
                    return match crate::history::show(&dir, k.trim()) {
                        Some(out) => (tool_result(id, &out, false, json!({"source": "history", "exit_code": 0})), StepMeta::exit(0)),
                        None => err(id, &format!("no history entry {}", k.trim())),
                    };
                }
            }
        }
        if let Some((name, tail)) = cmdline.and_then(macro_ref_with_args) {
            if name.eq_ignore_ascii_case("hist") && !tail.is_empty() {
                return err(id, "use @hist:<query> (no space) to filter history");
            }
            let extra_args = if tail.is_empty() { Vec::new() } else { crate::guard::args_from_text(tail) };
            let dir = cwd.clone().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."));
            if matches!(name, "list" | "macros") {
                if !extra_args.is_empty() {
                    return err(id, &format!("@{name} takes no arguments"));
                }
                if save_name.is_some() || background {
                    return err(id, "`save` and `background` cannot be used with @list");
                }
                return (list_macros_reply(id, &dir), StepMeta::exit(0));
            }
            if let Some(verb) = detected_verb(name) {
                if save_name.is_some() || background {
                    return err(id, "cannot use `save` or `background` with a built-in @verb");
                }
                let Some(st) = crate::fsops::detect_verb_step(&dir, verb) else {
                    return err(id, &format!("@{verb}: no matching step detected in {} (call `@list` to inspect)", dir.display()));
                };
                let mut argv = st.args;
                argv.extend(extra_args);
                expanded_direct = Some((st.program, argv));
                was_shortcut = true;
            } else if let Some((prog, gargs)) = builtin_git_verb(name) {
                if save_name.is_some() || background {
                    return err(id, "cannot use `save` or `background` with a built-in @verb");
                }
                let mut argv: Vec<String> = gargs.iter().map(|s| (*s).to_string()).collect();
                argv.extend(extra_args);
                expanded_direct = Some((prog.to_string(), argv));
                was_shortcut = true;
            } else if let Some(steps) = filter_verify_steps(name, &crate::fsops::detect_verify_plan(&dir, false)) {
                if save_name.is_some() || background {
                    return err(id, "cannot use `save` or `background` with a built-in @verb");
                }
                if inside_batch {
                    return err(id, &format!("cannot nest @{name} inside a batch item"));
                }
                if steps.is_empty() {
                    return err(id, &format!("@{name}: no matching steps detected in {} (call `@list` to inspect)", dir.display()));
                }
                if !extra_args.is_empty() {
                    if !matches!(name, "test" | "lint") || steps.len() != 1 {
                        return err(id, &format!("@{name} accepts extra args only when one step is detected (got {})", steps.len()));
                    }
                    let mut argv = steps[0].args.clone();
                    argv.extend(extra_args);
                    expanded_direct = Some((steps[0].program.clone(), argv));
                    was_shortcut = true;
                } else {
                    let step_vals: Vec<Value> = steps
                        .into_iter()
                        .map(|s| json!({"program": s.program, "args": s.args}))
                        .collect();
                    return run_cmds_batch(id, &step_vals, args, &dir, cwd_text.is_none());
                }
            } else {
                match load_macro(name) {
                    Some((saved, saved_cwd)) => {
                        if matches!(saved, SavedCmd::Shell { .. }) && !extra_args.is_empty() {
                            return err(id, &format!("@{name} was saved as a shell line; save with `program`+`args` to pass extra arguments"));
                        }
                        // A macro saved with a `cwd` runs there unless this call names its own.
                        if let Some(sc) = saved_cwd.filter(|_| !explicit_cwd) {
                            let d = PathBuf::from(&sc);
                            if !d.is_dir() {
                                return err(id, &format!("@{name} saved cwd is missing: {sc}"));
                            }
                            cwd = Some(d);
                            if noting {
                                *note = no_cwd_note(cwd.clone());
                            }
                        }
                        match saved {
                            SavedCmd::Direct { program: p, args: mut a } => {
                                a.extend(extra_args);
                                expanded_direct = Some((p, a));
                            }
                            SavedCmd::Shell { command: c, shell: sh } => expanded_shell = Some((c, sh)),
                        }
                        was_shortcut = true;
                    }
                    None if extra_args.is_empty() && is_cmd_at_builtin(name) => {}
                    None if !extra_args.is_empty() => {}
                    None => {
                        let saved = list_macro_names();
                        let extra = if saved.is_empty() { String::new() } else { format!("; saved: {}", saved.join(", ")) };
                        let cd = if crate::fsops::project().is_some() { "" } else { "@cd, " };
                        return err(
                            id,
                            &format!("unknown shortcut @{name} (built-in: {cd}@verify, @verify:fast, @test, @lint, @build, @check, @fmt, @status, @diff, @log, @hist, @hist:<q>, @show:<k>, @list, @drop:<name>{extra})"),
                        );
                    }
                }
            }
        }
    }
    let (program, list, cmdline, shell): (Option<&str>, Vec<String>, Option<&str>, &str) = match (&expanded_direct, &expanded_shell) {
        (Some((p, a)), _) => (Some(p.as_str()), a.clone(), None, shell),
        (None, Some((c, sh))) => (None, Vec::new(), Some(c.as_str()), if shell == "auto" { sh.as_str() } else { shell }),
        (None, None) => (program, list, cmdline, shell),
    };
    let timeout_ms = timeout_arg.unwrap_or(120_000).clamp(1_000, 3_600_000);
    let full = args.get("mode").and_then(|v| v.as_str()) == Some("full");
    let kill_on_timeout = flag_arg(args, &["kill_on_timeout"]);
    let label = run_label(program, &list, cmdline);

    let inflight = match batch {
        Some(b) => Inflight::child(b.parent_cancel.clone()),
        None => Inflight::begin(&id),
    };
    // Cancelled while it waited for a worker slot, or the client already left: run nothing.
    // Built-ins would otherwise finish their file changes and a program would be spawned just to be killed.
    if inflight.cancelled() {
        let reply = tool_result(
            id,
            "exit_code: 124\ntimed_out: true\n(cancelled before it started; not run)\n",
            true,
            json!({"timed_out": true, "exit_code": 124, "source": "cancelled"}),
        );
        return (reply, StepMeta { exit_code: 124, timed_out: true, ..StepMeta::default() });
    }
    let (decision, guard_cmd) = judge_call(program, &list, cmdline, shell, cwd.as_deref(), &user_env);
    let guard_cmd = guard_cmd.as_str();
    if !decision.allowed() {
        guard::record("mcp", guard_cmd, &decision);
        return blocked_reply(id, &decision);
    }
    let guard_warning = if decision.level == guard::Level::Warn {
        Some(decision.summary())
    } else {
        None
    };
    guard::record("mcp", guard_cmd, &decision);
    if program.is_none() && cmdline.is_none() {
        return err(id, "provide `program` + `args`, `command`, or `cmds`");
    }
    // Save only after the guard clears the command; future `@name` calls still re-run the guard.
    let saved_prefix = if let Some(s) = save_name {
        let saved = match program {
            Some(p) => SavedCmd::Direct { program: p.to_string(), args: list.clone() },
            None => SavedCmd::Shell { command: cmdline.unwrap_or("").to_string(), shell: shell.to_string() },
        };
        let saved_cwd = explicit_cwd
            .then(|| cwd.as_ref().map(|d| d.to_string_lossy().into_owned()))
            .flatten();
        match save_macro(s, saved, saved_cwd) {
            SaveStatus::Persisted => format!("[qx] saved @{s} (persisted)\n"),
            SaveStatus::SessionSecret => format!("[qx] saved @{s} (session only: secret detected, not persisted)\n"),
            SaveStatus::SessionOnly(e) if e.is_empty() => format!("[qx] saved @{s}\n"),
            SaveStatus::SessionOnly(e) => format!("[qx] saved @{s} (session only: could not persist: {e})\n"),
        }
    } else {
        String::new()
    };
    let peeled_cd = if program.is_none() {
        cmdline.and_then(|c| peel_simple_cd(c, cwd.as_deref(), shell))
    } else {
        None
    };
    let repeat_hint = if !inside_batch && save_name.is_none() && !was_shortcut && !background {
        let key_text = match peeled_cd {
            Some((ref pdir, rest)) => serde_json::json!([
                crate::fsops::norm_dir_key(pdir),
                shell,
                Option::<&str>::None,
                Vec::<String>::new(),
                Some(rest),
            ])
            .to_string(),
            None => serde_json::json!([
                cwd.as_deref().map(crate::fsops::norm_dir_key).unwrap_or_default(),
                shell,
                program,
                list,
                cmdline,
            ])
            .to_string(),
        };
        note_repeat_hint(&key_text, guard_cmd)
    } else {
        None
    };
    // A repeat of a passing test/lint run in an unchanged tree is answered from memory. `mode: full` and a
    // custom `env` change what comes back, and a background call wants a job: none of them replay or record.
    // Args with whitespace are not told apart once joined (`cat "a b"` vs `cat a b`): no history either.
    let spaced = program.is_some() && list.iter().any(|a| a.contains(char::is_whitespace));
    let history = if full || background || spaced || !user_env.is_empty() {
        None
    } else if let Some((pdir, rest)) = peeled_cd {
        Some((pdir, rest.to_string()))
    } else {
        cwd.clone().or_else(|| std::env::current_dir().ok()).map(|d| (d, guard_cmd.to_string()))
    };
    // Said on every reply, a replay too, so history keeps it out of what it records.
    let cwd_note = if cwd_text.is_none() && !inside_batch {
        no_cwd_note(cwd.clone())
    } else {
        None
    };
    let history = match history {
        Some((dir, cmd)) => match crate::history::before(&dir, &cmd, flag_arg(args, &["fresh"])) {
            crate::history::Before::Replay(code, text) => {
                let fault = code != 0 && client::current().exit_is_error();
                stats::note_exit(code);
                let mut full_text = format!("{saved_prefix}{}{text}", cwd_note.as_deref().unwrap_or(""));
                if let Some(hint) = &repeat_hint {
                    full_text.push_str(hint);
                }
                return (
                    tool_result(id, &full_text, fault, json!({"source": "replay", "exit_code": code})),
                    StepMeta::exit(code),
                );
            }
            crate::history::Before::Run(fp) => Some((dir, cmd, fp)),
        },
        None => None,
    };

    // The foreground wait never passes dsh's own limit; what is still running then is a job.
    // Batch items never promote to background jobs: timeouts kill them and report exit 124.
    let promote = !inside_batch && std::env::var("QX_PROMOTE").ok().as_deref() != Some("off") && !kill_on_timeout;
    let window = Duration::from_millis(if promote { timeout_ms.min(soft_ms()) } else { timeout_ms });
    let hard = if promote { Duration::from_millis(JOB_MAX_MS) } else { window };
    // mode "full" promises the untouched text: built-ins must not sample their own output either.
    let mut full_env = user_env;
    if full {
        full_env.push(("QX_LS_FULL".into(), "1".into()));
    }
    let ctx = RunCtx {
        label,
        cwd: cwd.clone(),
        full,
        guard_warning,
        cwd_note,
        history,
        repeat_hint,
    };
    let (program, cmdline) = (program.map(str::to_string), cmdline.map(str::to_string));
    let shell = shell.to_string();
    let rec = spawn_runner(
        ctx.clone(),
        move || {
            if let Some(p) = program {
                run_direct(&p, &list, &full_env, cwd.as_deref(), window, hard, "program")
            } else {
                let c = cmdline.unwrap_or_default();
                let acquire = |rem: Option<Duration>| {
                    let budget = rem.map_or(window, |r| window.min(r));
                    spawn_slot(std::time::Instant::now() + budget)
                        .map(|s| Box::new(s) as Box<dyn std::any::Any>)
                };
                let plan_ctx = crate::shell_plan::RunContext {
                    shell: &shell,
                    base_envs: &full_env,
                    base_cwd: cwd.as_deref(),
                    hard: Some(hard),
                    acquire_slot: Some(&acquire),
                };
                if let Some(res) = crate::shell_plan::try_run(&c, &plan_ctx) {
                    res
                } else {
                    // The guard judged the whole line; env prefixes only change what runs.
                    // The call's own `env` first: a prefix written in the line is the more specific one.
                    let bash_paths = exec::bash_places_paths(&c, &shell);
                    let (peeled, c) = exec::peel_env(&c);
                    let mut envs = full_env;
                    envs.extend(peeled);
                    let direct = exec::split_simple(c)
                        .filter(|_| !bash_paths)
                        .and_then(|(prog, sargs)| run_direct(&prog, &sargs, &envs, cwd.as_deref(), window, hard, "direct").ok());
                    match direct {
                        Some(x) => Ok(x),
                        None => {
                            let _slot = match spawn_slot(std::time::Instant::now() + window) {
                                Ok(s) => s,
                                Err(msg) => return Ok((busy_outcome(msg), "busy")),
                            };
                            let shell = if bash_paths { "bash" } else { &shell };
                            exec::run_shell(c, shell, &envs, &cwd, Some(hard)).map(|o| (o, "shell"))
                        }
                    }
                }
            }
        },
    );

    let meta_of = |res: &RunResult| match res {
        Ok((o, _)) => StepMeta {
            exit_code: o.code,
            timed_out: o.timed_out,
            raw_bytes: o.stdout.len() + o.stderr.len(),
            ..StepMeta::default()
        },
        Err(_) => StepMeta::exit(1),
    };
    // `background` still gives a command that ends at once a plain answer.
    let wait = if background { Duration::from_millis(300) } else { window + Duration::from_millis(400) };
    match rec.wait(std::time::Instant::now() + wait, &inflight, true) {
        Some(res) => {
            let meta = meta_of(&res);
            (finish(id, res, &ctx, &saved_prefix), meta)
        }
        None if inflight.cancelled() => (
            tool_result(
                id,
                "exit_code: 124\ntimed_out: true\n(cancelled)\n",
                true,
                json!({"timed_out": true, "exit_code": 124, "source": "cancelled"}),
            ),
            StepMeta { exit_code: 124, timed_out: true, ..StepMeta::default() },
        ),
        None => {
            if !promote || !register_job(&rec) {
                // No job to hand over to: stop it, as a timeout always did.
                rec.cancel.store(true, Ordering::Relaxed);
                let until = std::time::Instant::now() + Duration::from_secs(5);
                return match rec.wait(until, &inflight, true) {
                    Some(res) => {
                        let meta = meta_of(&res);
                        (finish(id, res, &ctx, &saved_prefix), meta)
                    }
                    None => (
                        tool_result(
                            id,
                            if inside_batch {
                                "exit_code: 124\ntimed_out: true\n(stopped after timeout)\n"
                            } else {
                                "exit_code: 124\ntimed_out: true\n(stopped; too many background jobs)\n"
                            },
                            true,
                            json!({"timed_out": true, "exit_code": 124}),
                        ),
                        StepMeta { exit_code: 124, timed_out: true, ..StepMeta::default() },
                    ),
                };
            }
            let headline = if background {
                format!("job {} started", rec.id())
            } else {
                format!("still running after {}; moved to background job {}", human(rec.started.elapsed()), rec.id())
            };
            let mut reply = running_reply(id, &rec, &headline);
            if let Some(Value::String(t)) = reply.pointer_mut("/result/content/0/text") {
                t.insert_str(0, ctx.cwd_note.as_deref().unwrap_or(""));
                t.push_str(ctx.repeat_hint.as_deref().unwrap_or(""));
            }
            (reply, StepMeta::default())
        }
    }
}

/// Everything after the command ended: strip, redact, digest or compact, spool what was cut, and
/// write the reply text and its structured copy.
fn render(id: Option<Value>, outcome: exec::Outcome, source: &str, ctx: &RunCtx, prefix: &str) -> Value {
    let (full, cwd, guard_warning) = (ctx.full, ctx.cwd.as_deref(), ctx.guard_warning.clone());
    let label = ctx.label.as_str();
    stats::note_raw(outcome.stdout.len() + outcome.stderr.len());
    // `busy`: the command never got a process slot, so there is no exit code of its own.
    if source != "busy" {
        stats::note_exit(outcome.code);
    }
    let strip = |s: String| if s.contains('\x1b') { compact::strip_ansi(&s) } else { s };
    let mut so = strip(outcome.stdout);
    let mut se = strip(outcome.stderr);
    // Redact first, like the CLI: compaction must not cut a secret block in half.
    let mut redactions = 0usize;
    if std::env::var("QX_REDACT").ok().as_deref() != Some("off") {
        let (a, n) = redact::redact(&so);
        so = a;
        redactions += n;
        let (b, n) = redact::redact(&se);
        se = b;
        redactions += n;
    }
    // Before a digest or a cut can drop the message that names the path.
    let near = crate::near::notes(label, cwd, outcome.code, &[&so, &se]);
    let mut truncated = outcome.cut;
    let mut profile = "";
    let mut repeat_note = false;
    let mut omitted = 0usize;
    // Content a digest dropped, as opposed to noise (see `Digest::lossy`): worth a spool file.
    let mut lossy = false;
    let mut spool = None;
    if !full {
        // The text before compaction, kept only so a cut can be spooled to disk.
        let original: (String, String);
        compact::drop_build_noise(&mut se);
        compact::drop_build_noise(&mut so);
        digest::drop_git_eol_warnings(label, &mut se);
        if let Some(d) = digest::digest(label, &so, &se, outcome.code) {
            lossy = d.lossy();
            original = (std::mem::replace(&mut so, d.stdout), std::mem::replace(&mut se, d.stderr));
            profile = d.profile;
            omitted = d.omitted;
            truncated |= d.clipped;
        } else {
            let (max, head, tail) = digest::plain_budget(label, (200, 80, 60));
            let (a, cut) = compact::compact(&so, max, head, tail);
            let (b, cut_err) = compact::compact(&se, 120, 50, 40);
            original = (std::mem::replace(&mut so, a), std::mem::replace(&mut se, b));
            truncated |= cut | cut_err;
        }
        digest::shorten_paths(profile, label, &mut so, &mut se, cwd);
        // Long lines (minified code, a JSON blob) pass the line budget yet not the client's reply cap.
        let (cap_so, cap_se) = stream_caps(so.len(), se.len());
        truncated |= cap_text(&mut so, cap_so);
        truncated |= cap_text(&mut se, cap_se);
        // The same text as the last run of this command: a note instead (its spool file, if any, was named then).
        if !runmem::off() {
            let key = runmem_key(cwd, label);
            if let Some(note) = runmem::seen(&key, &so, &se, outcome.code, matches!(profile, "test" | "build")) {
                (so, se, truncated, lossy, redactions) = (note, String::new(), false, false, 0);
                repeat_note = true;
            }
        }
        // A cut or a digest that dropped content must never lose facts for good: the agent can grep the full text.
        if truncated || lossy {
            spool = compact::spool(&original.0, &original.1);
        }
    } else {
        // "Full" is still bounded by what the client accepts (the same limit `fs read` works to). The
        // end is kept (that is where a failure is), the whole text goes to a file.
        let (cap_so, cap_se) = stream_caps(so.len(), se.len());
        if so.len() > cap_so || se.len() > cap_se {
            spool = compact::spool(&so, &se);
            truncated |= cap_text(&mut so, cap_so);
            truncated |= cap_text(&mut se, cap_se);
        }
    }

    // The prefix and the cwd note are about this call, not the command: history records the text without them.
    let mut text = String::new();
    if let Some(w) = &guard_warning {
        text.push_str(&format!("[qx guard] warning: {w}\n"));
    }
    // Success is the common case and is already in structuredContent: spend tokens only on failure.
    if outcome.code != 0 {
        text.push_str(&format!("exit_code: {}\n", outcome.code));
    }
    if outcome.timed_out {
        text.push_str("timed_out: true\n");
    }
    if !so.is_empty() {
        // The lone-stdout header says nothing; it only separates streams when stderr is shown too.
        if !se.is_empty() {
            text.push_str("[stdout]\n");
        }
        text.push_str(&so);
        if !so.ends_with('\n') {
            text.push('\n');
        }
    }
    if !se.is_empty() {
        text.push_str("[stderr]\n");
        text.push_str(&se);
        if !se.ends_with('\n') {
            text.push('\n');
        }
    }
    if so.is_empty() && se.is_empty() {
        text.push_str("(no output)\n");
    }
    // A repeat note says nothing a later replay could show, so only a real reply is remembered.
    if let Some((dir, cmd, fp)) = ctx.history.as_ref().filter(|_| !outcome.timed_out && !repeat_note) {
        let ms = outcome.elapsed.as_millis() as u64;
        crate::history::record_output(dir, cmd, outcome.code, ms, &so, &text, fp.clone());
    }
    text.insert_str(0, &format!("{prefix}{}", ctx.cwd_note.as_deref().unwrap_or("")));
    // First, so a reader knows the text below is not all of it, and still when a client cuts the reply.
    if let Some(p) = &spool {
        text.insert_str(0, &format!("[qx] full output: {}\n", p.display()));
    } else if (truncated || lossy) && !full {
        text.insert_str(0, "[qx] output was cut and could not be saved; re-run with mode:\"full\" for all of it\n");
    }
    if redactions > 0 {
        text.push_str(&format!("[qx] redacted {redactions} secret(s)\n"));
    }
    text.push_str(&near);
    if let Some(hint) = &ctx.repeat_hint {
        text.push_str(hint);
    }
    let mut meta = json!({
        "source": source,
        "exit_code": outcome.code,
        "duration_ms": outcome.elapsed.as_millis() as u64,
    });
    // Only the full structured copy carries the streams (`tool_result` strips them for `Meta` and drops
    // the lot for `Off`), so only then are they moved in rather than copied for nothing.
    if matches!(client::current().structured(), Structured::Full) {
        meta["stdout"] = Value::String(so);
        if !se.is_empty() {
            meta["stderr"] = Value::String(se);
        }
    }
    // A key left out means its default (false, 0, "", null): constants cost tokens on every call.
    for (key, value, present) in [
        ("timed_out", json!(true), outcome.timed_out),
        ("truncated", json!(true), truncated),
        ("full_output", json!(spool.as_ref().map(|p| p.display().to_string())), spool.is_some()),
        ("redactions", json!(redactions), redactions > 0),
        ("profile", json!(profile), !profile.is_empty()),
        ("omitted_lines", json!(omitted), omitted > 0),
        ("guard_warning", json!(guard_warning), guard_warning.is_some()),
    ] {
        if present {
            meta[key] = value;
        }
    }
    // A command that ran is not a tool fault: a failing test or an empty `grep` is a result the model
    // reads (dsh turns `isError` into a thrown error, which sends the model looking for a fallback).
    let fault = outcome.timed_out || (outcome.code != 0 && client::current().exit_is_error());
    tool_result(id, &text, fault, meta)
}

/// Room in a reply for the prefix, section headers and notes around the two output streams.
const REPLY_FRAME_BYTES: usize = 1_500;

/// How many bytes stdout and stderr may each keep so both together stay under the client's reply
/// limit (`fsops::CLIENT_REPLY_BYTES`). A short stream leaves its room to the other one. A client that
/// also gets the text in `structuredContent` sees it twice, so it gets half.
fn stream_caps(stdout: usize, stderr: usize) -> (usize, usize) {
    let mut room = crate::fsops::CLIENT_REPLY_BYTES - REPLY_FRAME_BYTES;
    if matches!(client::current().structured(), Structured::Full) {
        room /= 2;
    }
    let half = room / 2;
    if stdout <= half {
        (stdout, room - stdout)
    } else if stderr <= half {
        (room - stderr, stderr)
    } else {
        (half, half)
    }
}

/// Keep the first fifth and the last four fifths of `s` within `max` bytes. True when it cut.
fn cap_text(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let head_len = max / 5;
    let mut h = head_len;
    while !s.is_char_boundary(h) {
        h -= 1;
    }
    let mut t = s.len() - (max - head_len);
    while !s.is_char_boundary(t) {
        t += 1;
    }
    let cut = t - h;
    *s = format!("{}\n[qx] ... {cut} bytes omitted ...\n{}", &s[..h], &s[t..]);
    true
}

/// Run without a shell: the npm fast path, a built-in, then the real program.
/// `plain` names the source when the real program ran. Err is the message for the agent.
fn run_direct(
    program: &str,
    args: &[String],
    envs: &[(String, String)],
    cwd: Option<&std::path::Path>,
    timeout: Duration,
    hard: Duration,
    plain: &'static str,
) -> Result<(exec::Outcome, &'static str), String> {
    let started = |e| format!("failed to start: {e}");
    if !exec::needs_real_npm(envs) {
        if let Some(mut cmds) = npm::direct(program, args, cwd) {
            for c in &mut cmds {
                exec::apply_envs(c, envs);
            }
            let _slot = match spawn_slot(std::time::Instant::now() + timeout) {
                Ok(s) => s,
                Err(msg) => return Ok((busy_outcome(msg), "busy")),
            };
            return exec::run_chain(cmds, exec::ErrTo::Capture, Some(hard)).map(|o| (o, "direct")).map_err(started);
        }
    }
    // Built-ins run in this thread and stop at the same `hard` limit as a child: past `timeout`
    // the call turns into a job and the work goes on, it is not cut at the first answer.
    struct Deadline;
    impl Drop for Deadline {
        fn drop(&mut self) {
            exec::set_deadline(None);
        }
    }
    let _deadline = Deadline;
    exec::set_deadline(Some(std::time::Instant::now() + hard));
    let stopped = |mut o: exec::Outcome| {
        o.timed_out = true;
        o.code = 124;
        o
    };
    if let Some(b) = builtin::try_exec(program, args, cwd, envs) {
        let o: exec::Outcome = b.into();
        // A built-in that finished its work right at the deadline did the work: report it done.
        return Ok((if exec::should_stop() && o.code != 0 { stopped(o) } else { o }, "builtin"));
    }
    // A built-in that declined because it was stopped must not start the real tool instead.
    if exec::should_stop() {
        let none = builtin::BuiltinOut { code: 124, stdout: String::new(), stderr: String::new(), elapsed: Duration::ZERO };
        return Ok((stopped(none.into()), "builtin"));
    }
    let hard = exec::time_left().unwrap_or(hard);
    let mut cmd = exec::build_command_env(program, args, cwd, envs)?;
    exec::apply_envs(&mut cmd, envs);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let _slot = match spawn_slot(std::time::Instant::now() + timeout) {
        Ok(s) => s,
        Err(msg) => return Ok((busy_outcome(msg), "busy")),
    };
    exec::run_captured(cmd, Some(hard)).map(|o| (o, plain)).map_err(started)
}

/// A call that never got a process slot: reported like a timeout, with the reason, and never run.
fn busy_outcome(msg: String) -> exec::Outcome {
    exec::Outcome { code: 124, stdout: String::new(), stderr: msg, elapsed: Duration::ZERO, timed_out: true, cut: false }
}

fn tool_text(id: Option<Value>, text: &str, is_error: bool) -> Value {
    tool_result(id, text, is_error, json!({}))
}

/// An `fs` call that never reached `fsops`: its structured reply has the same `fallback` as any other.
fn fs_error(id: Option<Value>, text: &str) -> Value {
    tool_result(id, text, true, json!({ "fallback": crate::fsops::NO_FALLBACK }))
}

fn tool_result(id: Option<Value>, text: &str, is_error: bool, extra: Value) -> Value {
    tool_result_with_images(id, text, &[], is_error, extra)
}

fn tool_result_with_images(
    id: Option<Value>,
    text: &str,
    images: &[crate::fsops::ImageBlock],
    is_error: bool,
    extra: Value,
) -> Value {
    let mut structured = json!({});
    if let Value::Object(src) = extra {
        if let Value::Object(dst) = &mut structured {
            // A key left out means its default. A null would break the output schema, and a client that
            // checks it then throws the whole reply away.
            for (k, v) in src.into_iter().filter(|(_, v)| !v.is_null()) {
                dst.insert(k, v);
            }
        }
    }
    let mut content = vec![json!({ "type": "text", "text": text })];
    for img in images {
        content.push(json!({
            "type": "image",
            "data": img.data,
            "mimeType": img.mime_type,
        }));
    }
    let mut result = json!({
        "content": content,
        "isError": is_error
    });
    // The output policy decides whether the JSON copy exists at all: dsh, Claude Code and Hermes
    // reject a result that has a schema but no `structuredContent`, and Hermes prints both copies.
    match client::current().structured() {
        Structured::Off => {}
        Structured::Meta => {
            if let Value::Object(m) = &mut structured {
                m.remove("stdout");
                m.remove("stderr");
            }
            result["structuredContent"] = structured;
        }
        Structured::Full => result["structuredContent"] = structured,
    }
    ok(id, result)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            stats::take_exit();
            let r = client::scoped(Client::Codex, || call(args));
            (stats::take_exit(), r.pointer("/result/isError") == Some(&json!(true)))
        };
        let (three, zero) = if cfg!(windows) { ("exit 3", "echo a") } else { ("sh -c 'exit 3'", "echo a") };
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
        let r = render(Some(json!(1)), out, "", &ctx, "");
        r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().to_string()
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

    #[cfg(windows)]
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
        let one = fold_shell_program(&gone).unwrap();
        let line = one["command"].as_str();
        assert!(!judge_call(None, &[], line, one["shell"].as_str().unwrap(), None, &[]).0.allowed());
        let items = expand_item_to_args(&gone, &json!({}), Path::new(".")).unwrap();
        assert!(preflight_batch_guard(&None, &items, Path::new(".")).is_some());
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

    #[cfg(windows)]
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

    #[cfg(windows)]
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

    #[cfg(windows)]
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
    #[cfg_attr(not(windows), allow(dead_code))]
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

    #[cfg_attr(not(windows), allow(dead_code))]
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
    #[cfg_attr(not(windows), allow(dead_code))]
    struct SlowEof(std::io::Cursor<Vec<u8>>, Arc<std::sync::Mutex<Option<String>>>);

    #[cfg_attr(not(windows), allow(dead_code))]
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
        let got = rec.wait(t + Duration::from_secs(5), &poll, false);
        assert!(got.is_none(), "a cancelled poll reports nothing");
        assert!(t.elapsed() < Duration::from_millis(400), "and returns at once");
        assert!(!rec.cancel.load(Ordering::Relaxed), "the job itself was not cancelled");
        let live = Inflight::child(None);
        let r = rec.wait(std::time::Instant::now() + Duration::from_secs(5), &live, false);
        assert_eq!(r.map(|x| x.err()), Some(Some("finished".to_string())));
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
                rec.wait(std::time::Instant::now() + Duration::from_secs(5), &live, false).map(|r| r.err())
            })
        };
        let (a, b) = (poll(rec.clone()), poll(rec));
        assert_eq!(a.join().unwrap(), Some(Some("done".to_string())));
        assert_eq!(b.join().unwrap(), Some(Some("done".to_string())));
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
        let held = match rec.result.lock().unwrap().as_ref() {
            Some(Ok((o, _))) => o.stdout.len() + o.stderr.len(),
            _ => panic!("a finished command"),
        };
        assert_eq!(held, 0, "the raw output should be freed once reported");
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

    #[cfg(windows)]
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

    #[cfg(windows)]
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

    #[cfg(windows)]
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

    #[cfg(windows)]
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

    #[cfg(windows)]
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
            stats::take_raw();
            let r = call_tool(&json!({"params": {"name": "fs", "arguments": args}}), Some(json!(9301)));
            assert_ne!(r.pointer("/result/isError"), Some(&json!(true)), "{r}");
            stats::take_raw()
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

        let r1 = call_tool(
            &json!({"params": {"name": "fs", "arguments": {"op": "image", "path": "pic.png", "cwd": cwd}}}),
            Some(json!(9401)),
        );
        assert_ne!(r1.pointer("/result/isError"), Some(&json!(true)), "{r1}");
        assert_eq!(r1.pointer("/result/content/0/type"), Some(&json!("text")));
        assert_eq!(r1.pointer("/result/content/1/type"), Some(&json!("image")));
        assert!(r1.pointer("/result/content/1/data").and_then(Value::as_str).is_some_and(|s| s.len() > 100));

        // Second call hits unchanged stub: text only, no image block!
        let r2 = call_tool(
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
        let r = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "echo saved-ok", "save": "hi_sh", "cwd": cwd}}}),
            Some(json!(9501)),
        );
        assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("saved-ok"));
        let r = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@hi_sh", "cwd": cwd}}}),
            Some(json!(9502)),
        );
        assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("saved-ok"));
        let r = call_tool(
            &json!({"params": {"name": "run", "arguments": {"program": "echo", "args": ["direct-ok"], "save": "hi_dir", "cwd": cwd}}}),
            Some(json!(9503)),
        );
        assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("direct-ok"));
        let r = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@hi_dir", "cwd": cwd}}}),
            Some(json!(9504)),
        );
        assert!(r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("direct-ok"));

        // Blocked commands are never saved, and reserved names cannot be overwritten.
        let bad = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": r"rm -rf C:\Windows", "save": "bad_rm", "cwd": cwd}}}),
            Some(json!(9505)),
        );
        assert_eq!(bad.pointer("/result/isError"), Some(&json!(true)));
        let missing = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@bad_rm", "cwd": cwd}}}),
            Some(json!(9506)),
        );
        assert_eq!(missing.pointer("/result/isError"), Some(&json!(true)));
        let resv = call_tool(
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
        let lst = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@list", "cwd": cwd}}}),
            Some(json!(9508)),
        );
        let ltxt = lst.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
        assert!(ltxt.contains("@verify") && ltxt.contains("@hi_sh") && ltxt.contains("@hi_dir"), "{ltxt}");

        // Sequential `cmds` stops on first failure by default and keeps going when stop_on_error=false.
        let seq_stop = call_tool(
            &json!({"params": {"name": "run", "arguments": {"cmds": ["@hi_sh", "cat missing_qx_file_xyz", "echo after"], "cwd": cwd}}}),
            Some(json!(9509)),
        );
        let stxt = seq_stop.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
        assert!(stxt.contains("saved-ok") && stxt.contains("skipped 1"), "{stxt}");
        assert!(!stxt.contains("== [3/3]"), "{stxt}");

        let seq_go = call_tool(
            &json!({"params": {"name": "run", "arguments": {"cmds": ["cat missing_qx_file_xyz", "@hi_dir"], "stop_on_error": false, "cwd": cwd}}}),
            Some(json!(9510)),
        );
        let gtxt = seq_go.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
        assert!(gtxt.contains("== [1/2]") && gtxt.contains("== [2/2]") && gtxt.contains("direct-ok"), "{gtxt}");

        // Parallel `cmds` executes concurrently and preserves input order.
        let par = call_tool(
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
            let resp = call_tool(&json!({"params": {"name": "run", "arguments": bad_args}}), Some(json!(9512)));
            assert_eq!(resp.pointer("/result/isError"), Some(&json!(true)), "expected error for {bad_args}: {resp}");
        }

        // Structured::Off clients (e.g. Claude Code) still enforce exit_code, stop_on_error, and blocked faults.
        let off_res = client::scoped(Client::ClaudeCode, || {
            call_tool(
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
            call_tool(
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
        let alias_r = call_tool(
            &json!({"params": {"name": "run", "arguments": {"cmds": [{"command": "cat only_sub.txt", "workdir": sub_str}], "cwd": cwd}}}),
            Some(json!(9516)),
        );
        let alias_txt = alias_r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
        assert!(alias_txt.contains("found-sub"), "{alias_txt}");
        assert_eq!(alias_r.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{alias_r}");
        // Batch item cwd must not overwrite global last_cwd.
        assert_ne!(crate::fsops::last_cwd().as_deref(), Some(sub.as_path()));

        let null_inh = call_tool(
            &json!({"params": {"name": "run", "arguments": {"cmds": [{"command": "cat only_sub.txt", "cwd": null}], "cwd": sub_str}}}),
            Some(json!(9517)),
        );
        assert!(null_inh.pointer("/result/content/0/text").and_then(Value::as_str).unwrap().contains("found-sub"), "{null_inh}");

        // Parallel `cmds` with `stop_on_error: true` respects failure and records nonzero exit_code.
        let par_raw = call_tool(
            &json!({"params": {"name": "run", "arguments": {"cmds": ["echo aaa", "cat missing_qx_file_xyz", "echo bbb"], "parallel": true, "cwd": cwd}}}),
            Some(json!(9518)),
        );
        assert!(par_raw.pointer("/result/structuredContent/failed").and_then(Value::as_u64).unwrap_or(0) >= 1, "{par_raw}");

        // Saved command output in `@list` redacts secrets.
        let _ = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "echo sk-proj-1234567890abcdefghijklmnop", "save": "sec_cmd", "cwd": cwd}}}),
            Some(json!(9519)),
        );
        let lst2 = call_tool(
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
        let tout = call_tool(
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
        let bad_drop_save = call_tool(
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
                cmd: SavedCmd::Shell { command: "echo persist".into(), shell: "auto".into() },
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
        let big_drop = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": format!("@drop:{}", "a".repeat(40)), "cwd": cwd}}}),
            Some(json!(9527)),
        );
        assert_eq!(big_drop.pointer("/result/isError"), Some(&json!(true)), "{big_drop}");
        // `@drop:` inside `cmds` is rejected before running prior steps.
        let marker = d.join("drop_side_effect.txt");
        let drop_batch = call_tool(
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
        assert!(note_repeat_hint("k-short", "echo short").is_none());
        assert!(note_repeat_hint("k-long", long_cmd).is_none());
        let h2 = note_repeat_hint("k-long", long_cmd).expect("second call triggers hint");
        assert!(h2.contains("save:\"name\"") && h2.contains("@name"), "{h2}");
        assert!(note_repeat_hint("k-long", long_cmd).is_none(), "third call must not spam hint");
        let sec_cmd = format!("echo sk-proj-1234567890abcdefghijklmnopqrstuvwxyz {}", "x".repeat(40));
        assert!(note_repeat_hint("k-sec", &sec_cmd).is_none());
        assert!(note_repeat_hint("k-sec", &sec_cmd).is_none(), "must not nudge saving secret cmd");

        // Case-insensitive built-in git verb lookup matches RESERVED_VERBS.
        assert_eq!(builtin_git_verb("STATUS"), Some(("git", ["status", "-sb"].as_slice())));

        // Built-in git verbs list in `@list`, reject `save`/`background`, and expand in `cmds`.
        let lst_git = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@list", "cwd": cwd}}}),
            Some(json!(9524)),
        );
        let lgtxt = lst_git.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
        assert!(lgtxt.contains("@status") && lgtxt.contains("@diff") && lgtxt.contains("@log"), "{lgtxt}");
        let bad_git_save = call_tool(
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
        let drop_miss = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@drop:nope", "cwd": cwd}}}),
            Some(json!(9526)),
        );
        assert_eq!(drop_miss.pointer("/result/isError"), Some(&json!(true)), "{drop_miss}");

        // History verb reservations + `cmds` preflight rejection before side effects.
        assert!(!valid_macro_name("hist") && !valid_macro_name("hist:foo") && !valid_macro_name("SHOW:1234"));
        let h_marker = d.join("hist_side_effect.txt");
        let h_batch = call_tool(
            &json!({"params": {"name": "run", "arguments": {"cmds": [format!("echo x > \"{}\"", h_marker.display()), "@hist"], "cwd": cwd}}}),
            Some(json!(9529)),
        );
        assert_eq!(h_batch.pointer("/result/isError"), Some(&json!(true)), "{h_batch}");
        assert!(!h_marker.exists(), "prior step ran before @hist rejection");
        let h_ok = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@hist", "cwd": cwd}}}),
            Some(json!(9530)),
        );
        assert_eq!(h_ok.pointer("/result/isError"), Some(&json!(false)), "{h_ok}");
        let h_bad_save = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@hist:foo", "save": "hf", "cwd": cwd}}}),
            Some(json!(9531)),
        );
        assert_eq!(h_bad_save.pointer("/result/isError"), Some(&json!(true)), "{h_bad_save}");
        let h_big = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": format!("@hist:{}", "a".repeat(70)), "cwd": cwd}}}),
            Some(json!(9532)),
        );
        assert_eq!(h_big.pointer("/result/isError"), Some(&json!(true)), "{h_big}");
        let s_miss = call_tool(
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
        let sv_dir = call_tool(
            &json!({"params": {"name": "run", "arguments": {"program": "echo", "args": ["base"], "save": "ec", "cwd": cwd}}}),
            Some(json!(9534)),
        );
        assert_eq!(sv_dir.pointer("/result/isError"), Some(&json!(false)), "{sv_dir}");
        let run_ec = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "@ec extra \"two words\"", "cwd": cwd}}}),
            Some(json!(9535)),
        );
        let ec_txt = run_ec.pointer("/result/content/0/text").and_then(Value::as_str).unwrap();
        assert!(ec_txt.contains("base extra two words"), "{ec_txt}");

        let sv_sh = call_tool(
            &json!({"params": {"name": "run", "arguments": {"command": "echo base", "save": "ecsh", "cwd": cwd}}}),
            Some(json!(9536)),
        );
        assert_eq!(sv_sh.pointer("/result/isError"), Some(&json!(false)), "{sv_sh}");
        let run_ecsh = call_tool(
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
        if cfg!(windows) {
            assert_eq!(
                runmem_key(Some(&d), &format!("cd /d {sub_quoted} && git status")),
                runmem_key(Some(&sub), "git status")
            );
        }
        assert!(peel_simple_cd("cd - && ls", None, "bash").is_none());
        assert!(peel_simple_cd("cd $HOME && ls", None, "bash").is_none());
        assert!(peel_simple_cd(&format!("cd {sub_quoted} || echo fail"), Some(&d), "auto").is_none());
        // Shell-specific rejections prevent cross-dir/failed-cd false history replays.
        assert!(peel_simple_cd(&format!("cd /d {sub_quoted} && cargo test"), Some(&d), "bash").is_none());
        assert!(peel_simple_cd(&format!("cd '{sub_str}' && cargo test"), Some(&d), "cmd").is_none());
        assert!(peel_simple_cd(&format!("cd {sub_quoted}; cargo test"), Some(&d), "cmd").is_none());
        assert!(peel_simple_cd("cd /c/Windows && cargo test", Some(&d), "cmd").is_none());
        if cfg!(windows) {
            assert!(peel_simple_cd("cd C:foo && cargo test", Some(&d), "cmd").is_none());
        }
        // `@hist <arg>` fails cleanly (standalone and inside `cmds`), never reaching the shell.
        let h_sp = call_tool(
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
        let run = |arguments: Value, n: i64| call_tool(&json!({"params": {"name": "run", "arguments": arguments}}), Some(json!(n)));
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
        let fs_r = call_tool(&json!({"params": {"name": "fs", "arguments": {"op": "stat", "path": "Cargo.toml"}}}), Some(json!(9605)));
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
        assert_eq!(resolve_cd_arg("/d", None).ok(), cfg!(windows).then(|| PathBuf::from("D:\\")).filter(|p| p.is_dir()));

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
        let stale_fs = call_tool(&json!({"params": {"name": "fs", "arguments": {"op": "stat", "path": "x"}}}), Some(json!(9620)));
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
        let r = call_tool(&json!({"params": {"name": name, "arguments": arguments}}), Some(json!(9700)));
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
}
