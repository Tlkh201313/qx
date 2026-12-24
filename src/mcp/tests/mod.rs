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
use std::path::{Path, PathBuf};

mod cancel;
mod cwd;
mod jobs;
mod render;
mod run;
mod server;
mod shortcut;

fn call(args: Value) -> Value {
    call_id(9, args)
}

fn call_id(id: u64, args: Value) -> Value {
    respond(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"run","arguments":args}}).to_string())
        .expect("a call is always answered")
}

/// Wait until the call `id` has registered: a cancel sent before that names nothing and is dropped.
fn wait_for_call(id: u64) {
    let key = id.to_string();
    let t = std::time::Instant::now();
    while !INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(k, _)| *k == key) {
        assert!(t.elapsed() < std::time::Duration::from_secs(30), "call {id} never started");
        std::thread::sleep(std::time::Duration::from_millis(5));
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
