//! Starting a child and waiting for it: pipes, timeouts, cancellation and killing its tree.

use super::capture::{CAPTURE_CAP, Capture, PIPE_CAP, PROGRESS_SLOT, Progress, capture, cut_note, decode_output, snapshot};
use super::env::prepare;
use super::{Outcome, job, orphans, warm};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Block until the child exits or the remaining timeout elapses.
///
/// Polling `try_wait` every 15 ms made short commands (`npm run` scripts,
/// `cmd /c exit`) land on 15 ms boundaries. Waiting on the process handle
/// removes that quantization and wakes as soon as the child is gone.
fn wait_until_exit(child: &std::process::Child, timeout: Option<Duration>) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
    }
    const INFINITE: u32 = u32::MAX;
    let millis = match timeout {
        Some(d) => d.as_millis().min(INFINITE as u128 - 1) as u32,
        None => INFINITE,
    };
    let rc = unsafe { WaitForSingleObject(child.as_raw_handle(), millis) };
    if rc == u32::MAX {
        // WAIT_FAILED: fall back to a short sleep instead of spinning.
        let nap = timeout
            .map(|t| t.min(Duration::from_millis(15)))
            .unwrap_or(Duration::from_millis(15));
        std::thread::sleep(nap);
    }
}

/// Set once by the CLI when its stdin is a pipe or file rather than a terminal.
pub static INHERIT_STDIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Set by the MCP worker running this thread's command; `notifications/cancelled` raises it.
    static CANCEL: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

pub fn set_cancel(flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
    CANCEL.with(|c| *c.borrow_mut() = flag);
}

thread_local! {
    /// When the running call's `timeout_ms` ends, for work done in-process (built-ins).
    static DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

pub fn set_deadline(at: Option<Instant>) {
    DEADLINE.with(|d| d.set(at));
}

/// What is left of the deadline, for the real tool when a built-in used some of the time and then declined.
pub fn time_left() -> Option<Duration> {
    DEADLINE.with(|d| d.get().map(|t| t.saturating_duration_since(Instant::now())))
}

/// The call running on this thread was cancelled or has run out of time: in-process work
/// (a built-in `rm -r`, `cp -r`, `sleep`, a grep walk) stops at its next step.
pub fn should_stop() -> bool {
    CANCEL.with(|c| c.borrow().as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)))
        || DEADLINE.with(|d| d.get().is_some_and(|t| Instant::now() >= t))
}

/// `QX_TRACE=1` prints phase timings to stderr: the first thing to ask when a command
/// feels slow is where its milliseconds went.
fn trace(start: Instant, msg: &str) {
    if std::env::var_os("QX_TRACE").is_some() {
        eprintln!("[trace] {:>6}ms {msg}", start.elapsed().as_millis());
    }
}

/// Wait up to `within` for the child to be reaped; false means it is still running.
fn reap(child: &mut std::process::Child, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

/// Wait for the child; past `timeout` (or once cancelled) kill its whole tree. Returns (exit code, timed out).
pub(super) fn wait_or_kill(
    child: &mut std::process::Child,
    job: Option<job::Job>,
    timeout: Option<Duration>,
) -> std::io::Result<(i32, bool)> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if let Some(j) = &job {
                j.release();
            }
            return Ok((status.code().unwrap_or(1), false));
        }
        let remaining = timeout.map(|t| t.saturating_sub(start.elapsed()));
        let cancel = CANCEL.with(|c| c.borrow().clone());
        let cancelled = cancel.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed));
        if cancelled || remaining.is_some_and(|r| r.is_zero()) {
            trace(start, "kill window reached");
            // TerminateJobObject kills the whole tree in one call (~2 ms). taskkill has to be
            // spawned, which costs 0.3-0.5 s with real-time scanners watching - so it is the
            // fallback for when no job object could be assigned, not the first move.
            if let Some(j) = &job {
                j.terminate(124);
                let _ = child.kill();
                if reap(child, Duration::from_millis(250)) {
                    trace(start, "tree dead");
                    return Ok((124, true));
                }
            }
            let pid = child.id();
            // Enumerate the tree while the root is still alive:
            // after the root exits, taskkill can no longer find
            // children such as `ping`.
            let taskkill = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .map(|p| p.join("System32").join("taskkill.exe"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("taskkill"));
            let mut tk = Command::new(taskkill);
            tk.args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            prepare(&mut tk);
            let _ = tk.status();
            trace(start, "taskkill done");
            if let Some(j) = &job {
                // Catches anything that was created after
                // taskkill took its snapshot.
                j.terminate(124);
            }
            let _ = child.kill();
            // Bounded wait: if a grandchild still holds handles,
            // do not hang the whole qx process.
            reap(child, Duration::from_secs(2));
            trace(start, "tree dead");
            return Ok((124, true));
        }
        // A cancel cannot wake the wait, so a cancellable command is polled.
        let nap = Duration::from_millis(100);
        wait_until_exit(child, if cancel.is_some() { Some(remaining.map_or(nap, |r| r.min(nap))) } else { remaining });
    }
}

/// Where a child's stdout goes.
#[derive(Default)]
pub enum OutTo {
    #[default]
    Capture,
    Null,
    File(std::fs::File),
}

/// Where a child's stderr goes. `Merged` is `2>&1`: the same pipe or file as stdout, so the two
/// arrive in the order they were written.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrTo {
    #[default]
    Capture,
    Null,
    Merged,
}

/// The streams of one child. No `stdin` means none: an MCP server has none to give, and the CLI
/// forwards its own (`echo x | qx grep x`).
#[derive(Default)]
pub struct Io {
    pub stdin: Option<Vec<u8>>,
    pub out: OutTo,
    pub err: ErrTo,
}

pub(super) type PipeEnd = Box<dyn orphans::Pipe>;

/// A started child and the read ends of the streams it writes to qx.
pub(super) struct Started {
    child: std::process::Child,
    job: Option<job::Job>,
    out: Option<PipeEnd>,
    err: Option<PipeEnd>,
}

impl Started {
    fn of(mut child: std::process::Child, job: Option<job::Job>) -> Started {
        let out = child.stdout.take().map(|p| Box::new(p) as PipeEnd);
        let err = child.stderr.take().map(|p| Box::new(p) as PipeEnd);
        Started { child, job, out, err }
    }
}

/// One anonymous pipe: its read end, and a write end to hand to a child.
fn pipe() -> std::io::Result<(std::fs::File, std::os::windows::io::OwnedHandle)> {
    use std::ffi::c_void;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn CreatePipe(read: *mut *mut c_void, write: *mut *mut c_void, attrs: *const c_void, size: u32) -> i32;
    }
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both out-pointers are valid; null attributes make handles no child inherits.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 64 * 1024) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreatePipe succeeded, so both are open handles nothing else owns.
    Ok(unsafe { (std::fs::File::from(OwnedHandle::from_raw_handle(read)), OwnedHandle::from_raw_handle(write)) })
}

/// Start `cmd` with `io`. Takes `cmd` by value: it holds qx's copies of the write ends, and a reader
/// sees the end of a pipe only once they are closed.
pub(super) fn start(mut cmd: Command, io: Io) -> std::io::Result<Started> {
    let mut merged: Option<PipeEnd> = None;
    match (io.out, io.err) {
        (OutTo::File(f), err) => {
            cmd.stderr(match err {
                ErrTo::Capture => Stdio::piped(),
                ErrTo::Null => Stdio::null(),
                ErrTo::Merged => f.try_clone()?.into(),
            });
            cmd.stdout(f);
        }
        (OutTo::Null, err) => {
            cmd.stdout(Stdio::null()).stderr(if err == ErrTo::Capture { Stdio::piped() } else { Stdio::null() });
        }
        (OutTo::Capture, ErrTo::Merged) => {
            let (read, write) = pipe()?;
            cmd.stdout(write.try_clone()?).stderr(write);
            merged = Some(Box::new(read));
        }
        (OutTo::Capture, err) => {
            cmd.stdout(Stdio::piped()).stderr(if err == ErrTo::Null { Stdio::null() } else { Stdio::piped() });
        }
    }
    let feed = io.stdin.is_some();
    cmd.stdin(if feed {
        Stdio::piped()
    } else if INHERIT_STDIN.load(std::sync::atomic::Ordering::Relaxed) {
        Stdio::inherit()
    } else {
        Stdio::null()
    });
    let mut child = cmd.spawn()?;
    drop(cmd);
    let job = job::Job::assign(&child);
    if let (Some(mut stdin), Some(bytes)) = (child.stdin.take(), io.stdin) {
        // On its own thread: a child that prints before it has read everything must not deadlock.
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&bytes);
        });
    }
    let mut started = Started::of(child, job);
    started.out = merged.or(started.out);
    Ok(started)
}

/// Run with captured stdout/stderr. Necessary for compaction and MCP replies.
pub fn run_captured(cmd: Command, timeout: Option<Duration>) -> std::io::Result<Outcome> {
    run_io(cmd, Io::default(), timeout)
}

/// Run `cmd` with its streams where `io` says; what is captured comes back in the `Outcome`.
pub fn run_io(cmd: Command, io: Io, timeout: Option<Duration>) -> std::io::Result<Outcome> {
    let begun = Instant::now();
    if io.stdin.is_none() && matches!(io.out, OutTo::Capture) && io.err == ErrTo::Capture {
        if let Some((child, job)) = warm::take(&cmd) {
            let mut o = collect(Started::of(child, job), timeout, begun)?;
            if !warm::refused(&o) {
                warm::tidy(&mut o.stderr);
                return Ok(o);
            }
            trace(begun, "parked PowerShell refused the script; running it cold");
        }
    }
    let started = start(cmd, io)?;
    collect(started, timeout.map(|t| t.saturating_sub(begun.elapsed())), begun)
}

/// `run_io` for a stage another one reads: its stdout comes back apart from the `Outcome`, as the
/// bytes the program wrote. `None` when they passed `PIPE_CAP`: half a stream must not pass for all of it.
/// With `lines` it is `cmd | head -n <lines>`: the pipe closes after that many. As in a shell, the program
/// then ends at its next write, and one that has other work left finishes it.
pub fn run_piped(cmd: Command, io: Io, lines: Option<usize>, timeout: Option<Duration>) -> std::io::Result<(Outcome, Option<Vec<u8>>)> {
    let begun = Instant::now();
    let started = start(cmd, io)?;
    let (o, bytes, cut) = collect_bytes(started, PIPE_CAP, lines, timeout.map(|t| t.saturating_sub(begun.elapsed())), begun)?;
    Ok((o, (!cut).then_some(bytes)))
}

/// Capture a started child's output until it exits, the timeout passes or the call is cancelled.
/// A stream that went elsewhere reads as empty.
fn collect(started: Started, timeout: Option<Duration>, start: Instant) -> std::io::Result<Outcome> {
    let (mut o, bytes, cut) = collect_bytes(started, CAPTURE_CAP, None, timeout, start)?;
    o.stdout = decode_output(bytes);
    if cut {
        o.stdout.push_str(&cut_note("stdout"));
        o.cut = true;
    }
    Ok(o)
}

/// `collect` with up to `cap` bytes of stdout, or its first `lines`, left as they came, and whether the cap
/// dropped any.
pub(super) fn collect_bytes(
    started: Started,
    cap: usize,
    lines: Option<usize>,
    timeout: Option<Duration>,
    start: Instant,
) -> std::io::Result<(Outcome, Vec<u8>, bool)> {
    let Started { mut child, job, out, err } = started;
    let pipes = {
        let raw = |p: &Option<PipeEnd>| p.as_ref().map(|p| (**p).as_raw_handle());
        (raw(&out), raw(&err))
    };
    let (out_sink, out_done) = capture(out, cap, lines);
    let (err_sink, err_done) = capture(err, CAPTURE_CAP, None);
    PROGRESS_SLOT.with(|p| {
        if let Some(slot) = p.borrow().as_ref() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(std::sync::Arc::new(Progress { out: out_sink.clone(), err: err_sink.clone() }));
        }
    });

    let (code, timed_out) = wait_or_kill(&mut child, job, timeout)?;
    trace(start, "child reaped");

    // Grandchildren can hold the pipe open; don't block forever, but keep any
    // partial output the readers already captured.
    let drain = Instant::now() + Duration::from_millis(250);
    let out_end = out_done.recv_timeout(drain.saturating_duration_since(Instant::now()));
    let err_end = err_done.recv_timeout(drain.saturating_duration_since(Instant::now()));
    // A reader still waiting would hold its thread for as long as the daemon lives.
    if let (Err(mpsc::RecvTimeoutError::Timeout), Some(pipe)) = (&out_end, pipes.0) {
        release_reader(&out_sink, &out_done, pipe);
    }
    if let (Err(mpsc::RecvTimeoutError::Timeout), Some(pipe)) = (&err_end, pipes.1) {
        release_reader(&err_sink, &err_done, pipe);
    }
    drop((out_end, err_end)); // the pipes whose readers finished close here
    let (so, so_cut) = snapshot(&out_sink);
    let (se, se_cut) = snapshot(&err_sink);

    let mut stderr = decode_output(se);
    if se_cut {
        stderr.push_str(&cut_note("stderr"));
    }

    let o = Outcome { code, stdout: String::new(), stderr, elapsed: start.elapsed(), timed_out, cut: se_cut };
    Ok((o, so, so_cut))
}

/// Free a reader that a background descendant (`start /b server`) keeps waiting on a pipe it
/// holds open: the thread ends, and the pipe goes to the shared drainer, so the daemon can still
/// write to it.
fn release_reader(c: &Capture, done: &mpsc::Receiver<PipeEnd>, pipe: std::os::windows::io::RawHandle) {
    #[link(name = "kernel32")]
    extern "system" {
        fn CancelIoEx(file: *mut std::ffi::c_void, overlapped: *mut std::ffi::c_void) -> i32;
    }
    c.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    // A read the reader starts between two cancels is caught by the next one.
    for _ in 0..40 {
        // SAFETY: the reader owns the pipe until it sends it back, and a sent one waits in `done`,
        // so the handle is open. A null OVERLAPPED cancels every read on it.
        unsafe { CancelIoEx(pipe, std::ptr::null_mut()) };
        match done.recv_timeout(Duration::from_millis(5)) {
            Ok(p) => {
                orphans::adopt(p);
                return;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}
