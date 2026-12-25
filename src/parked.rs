//! The real git, started before it is asked.
//!
//! Most of a short git command is its start: the process, its DLLs, the scanner. A server keeps a git here for
//! each of the last few questions, past all of that and stopped before it opens a repository. When the same
//! question comes again that git goes on, and reads config, index and files then: its answer is as fresh as
//! the answer of a git started at that moment, whatever changed in between. Nothing is remembered or watched.
//!
//! The stop is git's own. With `GIT_TRACE2_PERF=//./pipe/<name>` it writes three lines before it looks at its
//! arguments (`version`, `start`, its ancestry), and a write to a pipe without a buffer waits for its reader.
//! qx reads two and leaves git in the third; closing the pipe lets it go, and git drops the trace. A git that
//! does anything else (too old, other lines) is ended, and the command starts as always.
//! It is parked in the Windows folder and gets `-C <folder>`: a process keeps its own folder from being deleted.
//! `QX_GIT_PARK=off` turns it off.

use crate::exec::job::Job;
use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Gits kept, one per question; the one asked longest ago goes first.
const KEEP: usize = 3;
/// One that nobody asked for this long is ended.
const MAX_IDLE: Duration = Duration::from_secs(600);
/// Commands that only read, so even a git that did not stop does no harm.
const READS: &[&str] = &["status", "log", "diff", "show", "rev-parse", "ls-files"];
const GATE: [&str; 3] = ["| version ", "| start ", "windows/ancestry"];

static ENABLED: AtomicBool = AtomicBool::new(false);
/// `QX_GIT_PARK=all` parks every command of `READS`, for tests. Counted over 2420 of them in real use: a `status` is
/// asked again in the same folder 9 times in 10, a `log` or `diff` 1 time in 10, and a git nobody asks is a start for nothing.
static ALL: AtomicBool = AtomicBool::new(false);
static PARKED: Mutex<Vec<Parked>> = Mutex::new(Vec::new());
/// Hits, misses, gits that did not stop where they must.
pub static COUNTS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

/// All that decides what a git started now would do, apart from what it reads itself.
#[derive(Clone, PartialEq)]
pub struct Question {
    program: PathBuf,
    /// Size and time of `program`: a parked git of a version since replaced is not used.
    stamp: (u64, SystemTime),
    args: Vec<OsString>,
    dir: PathBuf,
    env: Vec<(OsString, OsString)>,
}

struct Parked {
    question: Question,
    child: Child,
    /// Closing it ends the git, also when qx itself is killed.
    job: Job,
    pipes: [OwnedHandle; 2],
    since: Instant,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, out: u32, input: u32, wait: u32, attrs: *const c_void) -> *mut c_void;
    fn PeekNamedPipe(pipe: *mut c_void, buf: *mut c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
    fn ReadFile(file: *mut c_void, buf: *mut c_void, size: u32, read: *mut u32, overlapped: *mut c_void) -> i32;
}

pub fn enable() {
    let set = std::env::var("QX_GIT_PARK").unwrap_or_default();
    ALL.store(set == "all", Ordering::SeqCst);
    ENABLED.store(set != "off", Ordering::SeqCst);
}

/// `cmd` as a question a parked git can answer. `None`: not a plain reading git command of a server.
pub fn question(cmd: &Command) -> Option<Question> {
    if !ENABLED.load(Ordering::Relaxed) || crate::exec::INHERIT_STDIN.load(Ordering::Relaxed) {
        return None;
    }
    let program = Path::new(cmd.get_program());
    let verb = cmd.get_args().next()?.to_str()?;
    let kept = verb == "status" || ALL.load(Ordering::Relaxed) && READS.contains(&verb);
    if !kept || !program.is_absolute() || !program.file_name()?.eq_ignore_ascii_case("git.exe") {
        return None;
    }
    // `--output=<file>` writes, and git takes a shortened `--out` for it.
    if cmd.get_args().any(|a| a.to_string_lossy().starts_with("--ou")) {
        return None;
    }
    let dir = cmd.get_current_dir().map(Path::to_path_buf).or_else(|| std::env::current_dir().ok())?;
    if !dir.is_absolute() || dir.as_os_str().to_string_lossy().starts_with(r"\\") {
        return None;
    }
    let env: Vec<_> = cmd.get_envs().filter_map(|(k, v)| Some((k.to_os_string(), v?.to_os_string()))).collect();
    let named = |k: &OsStr, name: &str| k.to_string_lossy().to_ascii_uppercase().starts_with(name);
    // Without `prepare` these are only the additions to qx's own environment. A trace someone else asked for is theirs.
    if !env.iter().any(|(k, _)| named(k, "SYSTEMROOT")) || env.iter().any(|(k, _)| named(k, "GIT_TRACE")) {
        return None;
    }
    let meta = std::fs::metadata(program).ok()?;
    Some(Question {
        program: program.to_path_buf(),
        stamp: (meta.len(), meta.modified().ok()?),
        args: cmd.get_args().map(OsStr::to_os_string).collect(),
        dir,
        env,
    })
}

/// The git parked for `q`, let go: it answers now.
pub fn take(q: &Question) -> Option<(Child, Option<Job>)> {
    let found = {
        let mut parked = PARKED.lock().unwrap_or_else(|e| e.into_inner());
        parked.iter().position(|p| p.question == *q).map(|i| parked.remove(i))
    };
    // In a folder that is gone, git started there and git told `-C` say different things.
    let held = found.filter(|_| q.dir.is_dir()).and_then(|mut p| p.at_gate(GATE[2]).map(|_| p));
    COUNTS[usize::from(held.is_none())].fetch_add(1, Ordering::Relaxed);
    let Parked { child, job, pipes, .. } = held?;
    drop(pipes);
    Some((child, Some(job)))
}

/// `q` was just answered: has a git ready for when it is asked again.
pub fn again(q: Question) {
    let _ = std::thread::Builder::new().name("qx-park".into()).spawn(move || {
        // One at a time, and a burst of the same question parks one git.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let has = |parked: &Vec<Parked>| parked.iter().any(|p| p.question == q);
        if has(&PARKED.lock().unwrap_or_else(|e| e.into_inner())) {
            return;
        }
        let Some(new) = Parked::start(q.clone()) else {
            COUNTS[2].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let mut parked = PARKED.lock().unwrap_or_else(|e| e.into_inner());
        parked.push(new);
        if parked.len() > KEEP {
            parked.remove(0);
        }
    });
}

/// Idle tick: ends what nobody asked for in a while, and what died.
pub fn expire() {
    let mut parked = PARKED.lock().unwrap_or_else(|e| e.into_inner());
    parked.retain_mut(|p| p.since.elapsed() < MAX_IDLE && matches!(p.child.try_wait(), Ok(None)));
}

impl Parked {
    fn start(question: Question) -> Option<Parked> {
        use std::hash::{BuildHasher, Hasher};
        // Random, so that no other program can have the name first; the first instance fails if one has.
        let id = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let name = format!("qx-git-{}-{id:016x}", std::process::id());
        // Git asks first whether the target is a folder, which uses up one instance.
        let pipes = [pipe(&name, true)?, pipe(&name, false)?];
        let mut c = Command::new(&question.program);
        c.arg("-C").arg(&question.dir).args(&question.args);
        c.env_clear().envs(question.env.iter().map(|(k, v)| (k, v))).env("GIT_TRACE2_PERF", format!("//./pipe/{name}"));
        c.current_dir(std::env::var_os("SystemRoot")?);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().ok()?;
        let Some(job) = Job::assign(&child) else {
            let _ = child.kill();
            return None;
        };
        let mut p = Parked { question, child, job, pipes, since: Instant::now() };
        for line in GATE {
            let (pipe, len) = p.wait_for(line)?;
            if line != GATE[2] {
                let mut buf = vec![0u8; len];
                let mut got = 0u32;
                // SAFETY: an open pipe, and a buffer of the size named. The bytes are there, so this does not wait.
                unsafe { ReadFile(p.pipes[pipe].as_raw_handle(), buf.as_mut_ptr().cast(), len as u32, &mut got, std::ptr::null_mut()) };
            }
        }
        Some(p)
    }

    /// Waits until git is stuck in a write and that write is `line`; anything else ends it.
    fn wait_for(&mut self, line: &str) -> Option<(usize, usize)> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end && matches!(self.child.try_wait(), Ok(None)) {
            if let Some((pipe, text)) = self.pending() {
                return text.contains(line).then_some((pipe, text.len()));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    fn at_gate(&mut self, line: &str) -> Option<()> {
        (matches!(self.child.try_wait(), Ok(None)) && self.pending()?.1.contains(line)).then_some(())
    }

    /// The pipe git is writing to and the line it cannot get rid of.
    fn pending(&self) -> Option<(usize, String)> {
        let mut buf = [0u8; 8192];
        self.pipes.iter().enumerate().find_map(|(i, pipe)| {
            let mut got = 0u32;
            let null = std::ptr::null_mut();
            // SAFETY: an open pipe, and a buffer of the size named.
            unsafe { PeekNamedPipe(pipe.as_raw_handle(), buf.as_mut_ptr().cast(), buf.len() as u32, &mut got, null, null) };
            // Trace lines are ASCII but for names in them, and only the length and the ASCII parts are used.
            (got > 0).then(|| (i, buf[..got as usize].iter().map(|&b| if b.is_ascii() { b as char } else { '?' }).collect()))
        })
    }
}

/// One instance of a pipe that only the same user can write to and that keeps nothing: a write waits for its reader.
fn pipe(name: &str, first: bool) -> Option<OwnedHandle> {
    const INBOUND: u32 = 1;
    const FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const REJECT_REMOTE_CLIENTS: u32 = 8;
    let wide: Vec<u16> = format!(r"\\.\pipe\{name}").encode_utf16().chain([0]).collect();
    let open = INBOUND | if first { FIRST_PIPE_INSTANCE } else { 0 };
    // SAFETY: a zero-terminated name; no attributes means a handle no child inherits, and Windows' default rights:
    // others may read, which an inbound pipe does not allow, and not write.
    let h = unsafe { CreateNamedPipeW(wide.as_ptr(), open, REJECT_REMOTE_CLIENTS, 2, 0, 0, 0, std::ptr::null()) };
    // SAFETY: checked to be a handle, and nothing else owns it.
    (h as isize != -1).then(|| unsafe { OwnedHandle::from_raw_handle(h) })
}
