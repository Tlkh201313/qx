//! Which calls are running, how a cancel or the client's exit reaches them, and the limit on processes at once.

use super::is_worker;
use super::jobs::cancel_jobs;
use crate::exec;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Set once the client has closed its end: no command may start after it.
pub(super) static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Running `tools/call`s by request id, so `notifications/cancelled` can stop the right one.
pub(super) static INFLIGHT: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

/// Ids of admitted `tools/call`s whose worker has not finished, each with whether a cancel named it
/// before it began (it was still waiting for a worker slot). Only these carry a cancel forward: a
/// late cancel for a finished id must not stop a later call that reuses the id.
static PENDING: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

/// Holds a request's call ids in `PENDING` from admission until its worker is done.
pub(super) struct Pending(Vec<String>);

impl Pending {
    pub(super) fn admit(req: &Value) -> Self {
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

pub(super) struct Inflight {
    pub(super) key: Option<String>,
    pub(super) flag: Option<Arc<AtomicBool>>,
    owns_entry: bool,
}

impl Inflight {
    /// Whether the client cancelled this call (or went away) before it started: it must not run at all.
    pub(super) fn cancelled(&self) -> bool {
        self.flag.as_ref().is_some_and(|f| f.load(Ordering::Relaxed))
    }

    pub(super) fn flag(&self) -> Option<Arc<AtomicBool>> {
        self.flag.clone()
    }

    /// Child view sharing a parent call's cancel flag without registering or clearing `INFLIGHT`.
    pub(super) fn child(flag: Option<Arc<AtomicBool>>) -> Self {
        Inflight { key: None, flag, owns_entry: false }
    }

    /// Registers the calling worker thread's command for cancellation until dropped.
    pub(super) fn begin(id: &Option<Value>) -> Self {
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

pub(super) fn cancel(id: &Value) {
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
pub(super) fn cancel_all() {
    SHUTDOWN.store(true, Ordering::SeqCst);
    cancel_jobs();
    let running = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    for (_, flag) in running.iter() {
        flag.store(true, Ordering::Relaxed);
    }
}

/// The process-spawn gate of the running server (none for the CLI and most tests).
pub(super) static SPAWN_GATE: Mutex<Option<Arc<Gate>>> = Mutex::new(None);

/// A slot for one real process. Waits for a free one until `deadline`, and gives up at once when the
/// call is cancelled; `None` inside `Ok` means there is no gate to wait on. Err is the reply text.
pub(super) fn spawn_slot(deadline: std::time::Instant) -> Result<Option<Slot>, String> {
    let gate = SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(gate) = gate else { return Ok(None) };
    match gate.acquire_until(deadline, &exec::should_stop) {
        Some(slot) => Ok(Some(slot)),
        None if exec::should_stop() => Err("cancelled before it started; not run".to_string()),
        None => Err("every command slot stayed busy until the timeout (long commands are running); not started. Retry, or raise QX_MCP_WORKERS".to_string()),
    }
}

/// Counting gate: at most N processes run at once; the rest wait on their own worker thread.
pub(super) struct Gate {
    pub(super) slots: std::sync::Mutex<usize>,
    pub(super) cv: std::sync::Condvar,
}

impl Gate {
    pub(super) fn new(n: usize) -> std::sync::Arc<Self> {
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

pub(super) struct Slot(std::sync::Arc<Gate>);

impl Drop for Slot {
    fn drop(&mut self) {
        let mut n = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        self.0.cv.notify_one();
    }
}
