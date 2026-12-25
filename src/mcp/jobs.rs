//! Commands on their own thread, and the ones that outlive the call that started them.

use super::cancel::{Inflight, SHUTDOWN};
use super::render::render;
use crate::reply::Reply;
use crate::{client, compact, exec, redact};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A background job is killed after this long, whatever `timeout_ms` said: that only sets how long
/// the first call waits (`kill_on_timeout` makes it the limit).
pub(super) const JOB_MAX_MS: u64 = 3_600_000;

/// Live background jobs; below the process slots so a few jobs never starve ordinary commands.
const MAX_LIVE_JOBS: usize = 6;

/// A finished job stays pollable this long after its result was first reported.
const JOB_GRACE_MS: u64 = 30_000;

pub(super) type RunResult = Result<(exec::Outcome, &'static str), String>;

/// What `render` needs to turn an outcome into a reply, kept with a job so a later poll renders it
/// exactly as the foreground call would have.
pub(super) struct RunCtx {
    pub(super) label: String,
    pub(super) cwd: Option<std::path::PathBuf>,
    pub(super) full: bool,
    pub(super) guard_warning: Option<String>,
    /// Said when the call named no `cwd`: the command ran in qx's own directory, which is rarely meant.
    pub(super) cwd_note: Option<String>,
    /// Directory and command text to record in the repo history once the command ends; `None` for
    /// calls that must not be remembered (`mode: full`, a custom `env`).
    pub(super) history: Option<(std::path::PathBuf, String, crate::history::Tree)>,
    pub(super) repeat_hint: Option<String>,
}

/// One command running on its own thread. The call that started it waits a while; when the command
/// outlives that wait it keeps running here and the model polls it by id.
pub(super) struct JobRec {
    pub(super) id: std::sync::Mutex<String>,
    pub(super) ctx: RunCtx,
    pub(super) started: std::time::Instant,
    pub(super) cancel: Arc<AtomicBool>,
    /// A caller asked for the end with `kill` while the command ran, so it did not time out.
    stopped: AtomicBool,
    progress: Arc<Mutex<Option<Arc<exec::Progress>>>>,
    pub(super) state: Mutex<JobState>,
    /// Signalled on every change of `state`.
    pub(super) cv: std::sync::Condvar,
}

pub(super) enum JobState {
    Running,
    Done(RunResult),
    /// One call has taken the output (up to 32 MiB) and is making the reply.
    Rendering,
    /// Kept for a second poll (a retry, a parallel call) until `JOB_GRACE_MS` after `at`.
    Reported { reply: Reply, at: std::time::Instant },
}

pub(super) static JOBS: Mutex<Vec<Arc<JobRec>>> = Mutex::new(Vec::new());
static JOB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl JobRec {
    pub(super) fn id(&self) -> String {
        self.id.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_state(&self, state: JobState) {
        *self.state() = state;
        self.cv.notify_all();
    }

    pub(super) fn done(&self) -> bool {
        !matches!(*self.state(), JobState::Running)
    }

    /// The reply of a command that is `done`, made once.
    pub(super) fn report(&self, prefix: &str) -> Reply {
        let mut state = self.state();
        let result = loop {
            match std::mem::replace(&mut *state, JobState::Rendering) {
                JobState::Done(result) => break result,
                JobState::Reported { reply, at } => {
                    // The ledger has the output's size from the first report.
                    let again = Reply { raw: 0, ..reply.clone() };
                    *state = JobState::Reported { reply, at };
                    return again;
                }
                other => {
                    *state = other;
                    state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        drop(state);
        let make = || match result {
            Ok((mut outcome, source)) => {
                outcome.timed_out &= !self.stopped.load(Ordering::Relaxed);
                render(outcome, source, &self.ctx, prefix)
            }
            Err(why) => Reply::error(why),
        };
        // A panic that left the state at `Rendering` would hang every later poll.
        let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make))
            .unwrap_or_else(|_| Reply::error("qx internal error: making the reply panicked"));
        self.set_state(JobState::Reported { reply: reply.clone(), at: std::time::Instant::now() });
        reply
    }

    /// Wait until the command finishes, `until` passes, or the client cancels the waiting call.
    /// With `stop_on_cancel` (the call that started the command) a cancel stops the command and gives
    /// it 3 s to report; a status poll that is cancelled just stops waiting. False means still running.
    pub(super) fn wait(&self, until: std::time::Instant, call: &Inflight, stop_on_cancel: bool) -> bool {
        let mut grace: Option<std::time::Instant> = None;
        let mut state = self.state();
        while matches!(*state, JobState::Running) {
            if call.cancelled() && !stop_on_cancel {
                return false;
            }
            if call.cancelled() && grace.is_none() {
                self.cancel.store(true, Ordering::Relaxed);
                grace = Some(std::time::Instant::now() + Duration::from_secs(3));
            }
            let limit = grace.unwrap_or(until);
            let now = std::time::Instant::now();
            if now >= limit {
                return false;
            }
            let tick = (limit - now).min(Duration::from_millis(100));
            state = self.cv.wait_timeout(state, tick).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}

/// Run `work` on its own thread. Its cancel flag and progress slot belong to the job, so cancelling
/// the original request later does not reach a command that was already handed over.
pub(super) fn spawn_runner(ctx: RunCtx, work: impl FnOnce() -> RunResult + Send + 'static) -> Arc<JobRec> {
    let rec = Arc::new(JobRec {
        id: std::sync::Mutex::new(String::new()),
        ctx,
        started: std::time::Instant::now(),
        cancel: Arc::new(AtomicBool::new(SHUTDOWN.load(Ordering::SeqCst))),
        stopped: AtomicBool::new(false),
        progress: Arc::new(Mutex::new(None)),
        state: Mutex::new(JobState::Running),
        cv: std::sync::Condvar::new(),
    });
    let r = rec.clone();
    let spawned = std::thread::Builder::new().name("qx-run".into()).spawn(move || {
        exec::set_cancel(Some(r.cancel.clone()));
        exec::set_progress_slot(Some(r.progress.clone()));
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err("qx internal error: the command handler panicked".to_string()));
        r.set_state(JobState::Done(res));
    });
    if spawned.is_err() {
        rec.set_state(JobState::Done(Err("could not start a worker thread".to_string())));
    }
    rec
}

/// Make `rec` pollable. False when too many jobs are alive already.
pub(super) fn register_job(rec: &Arc<JobRec>) -> bool {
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
    jobs.retain(|j| !matches!(*j.state(), JobState::Reported { at, .. } if at.elapsed() >= grace));
}

pub(super) fn find_job(id: &str) -> Option<Arc<JobRec>> {
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    sweep_reported(&mut jobs);
    jobs.iter().find(|j| j.id() == id).cloned()
}

/// The client is gone: stop every background job too.
pub(super) fn cancel_jobs() {
    for j in JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        j.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) fn human(d: Duration) -> String {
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
pub(super) fn running_reply(rec: &JobRec, headline: &str) -> Reply {
    let (so, se) = rec.progress.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or_else(
        || (String::new(), String::new()),
        |p| p.peek(64 * 1024),
    );
    let tidy = |s: String| {
        let s = if s.contains('\x1b') { compact::strip_ansi(&s) } else { s };
        let s = if redact::mode() == redact::Mode::Off { s } else { redact::redact(&s).0 };
        compact::compact(&s, 40, 10, 30).0
    };
    let (so, se) = (tidy(so), tidy(se));
    let job = rec.id();
    let mut text = format!(
        "[qx] {headline}\nFollow: {{job:\"{job}\", wait_ms:{}}}; stop: {{job:\"{job}\", kill:true}}\n",
        client::current().spec().wait_ms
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
    Reply::new(text, json!({ "job": job, "running": true, "elapsed_ms": rec.started.elapsed().as_millis() as u64 }))
}

/// `run {job: "j1" | "list", wait_ms?, kill?}`: look at a background job, wait for it, or stop it.
pub(super) fn job_call(id: &Option<Value>, job: &str, wait_ms: u64, kill: bool) -> Reply {
    let call = Inflight::begin(id);
    if job == "list" {
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        sweep_reported(&mut jobs);
        if jobs.is_empty() {
            return Reply::new("[qx] no background jobs", Value::Null);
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
        return Reply::new(text, Value::Null);
    }
    let Some(rec) = find_job(job) else {
        let known: Vec<String> = JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|j| j.id()).collect();
        let known = if known.is_empty() { "none".to_string() } else { known.join(", ") };
        return Reply::error(format!("[qx] no job {job}; known: {known} (jobs are lost when qx restarts)"));
    };
    let until = if kill {
        // Before `cancel`: another poll may be the first to see the end, and makes the one reply for both.
        // Under the lock that ends the job, so a command that has ended is never marked.
        let state = rec.state();
        if matches!(*state, JobState::Running) {
            rec.stopped.store(true, Ordering::Relaxed);
        }
        drop(state);
        rec.cancel.store(true, Ordering::Relaxed);
        std::time::Instant::now() + Duration::from_secs(5)
    } else {
        std::time::Instant::now() + Duration::from_millis(wait_ms.min(client::current().spec().wait_ms))
    };
    if rec.wait(until, &call, kill) {
        let how = if rec.stopped.load(Ordering::Relaxed) { "stopped on request" } else { "finished" };
        return rec.report(&format!("[qx] job {job} {how} after {}\n", human(rec.started.elapsed())));
    }
    let headline = if kill {
        format!("job {job} was asked to stop and has not exited yet ({} so far)", human(rec.started.elapsed()))
    } else {
        format!("job {job} still running ({})", human(rec.started.elapsed()))
    };
    running_reply(&rec, &headline)
}
