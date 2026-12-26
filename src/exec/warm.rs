//! A PowerShell parked past its start-up, waiting for a script.

use super::command::{PS_FLAGS, powershell};
use super::{Outcome, job, orphans};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ENABLED: AtomicBool = AtomicBool::new(false);
static FILLING: AtomicBool = AtomicBool::new(false);
/// Two, so a burst of calls (a model often fires several) does not meet a cold start on the second.
static PARKED: Mutex<Vec<Parked>> = Mutex::new(Vec::new());
const PARKED_TARGET: usize = 2;
/// Tests share one process: only the thread that turned warm mode on takes the parked
/// PowerShell, or a test running alongside takes it from the test that checks it.
#[cfg(test)]
static OWNER: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

const IDLE_PRIORITY_CLASS: u32 = 0x40;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
const NORMAL_PRIORITY_CLASS: u32 = 0x20;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> RawHandle;
    fn GetPriorityClass(process: RawHandle) -> u32;
    fn SetPriorityClass(process: RawHandle, class: u32) -> i32;
}

struct Parked {
    child: Child,
    job: Option<job::Job>,
    /// The environment it started with: only a call that would start the same one may use it.
    env: Vec<(OsString, Option<OsString>)>,
}

/// Reads `<cwd>\n<script>\n#qx-end` as UTF-8 from stdin, then runs the script the way
/// `-Command` would. A missing end marker (qx died mid-write), a bad cwd or a parse error
/// answers `REFUSED`, and qx runs the script cold, so its error reads exactly as before.
/// While parked it formats one item: loading the formatting data is most of a first
/// call's output cost (warm `echo` 187 -> 66 ms, `Get-ChildItem` 263 -> 101 ms).
/// The two modules are named first, the copies a cold start would take: a new user's PowerShell
/// otherwise looks through every installed module to find them.
const BOOT: &str = "Import-Module Microsoft.PowerShell.Management,Microsoft.PowerShell.Utility -ErrorAction Ignore;$null=Get-Item -LiteralPath $PSHOME -ErrorAction Ignore|Out-String;$qxr=New-Object IO.StreamReader([Console]::OpenStandardInput(),(New-Object Text.UTF8Encoding $false));[Console]::OpenStandardError().WriteByte(1);$qxs=$qxr.ReadToEnd();$qxr.Dispose()\n\
    if(!$qxs.EndsWith(\"`n#qx-end\")){[Console]::Error.Write('#qx-refused');exit 125}\n\
    $qxd,$qxs=$qxs.Substring(0,$qxs.Length-8) -split \"`n\",2\n\
    try{if($qxd){Set-Location -LiteralPath $qxd -ErrorAction Stop;[Environment]::CurrentDirectory=$qxd};$qxb=[scriptblock]::Create($qxs)}catch{[Console]::Error.Write('#qx-refused');exit 125}\n\
    . $qxb";
/// The byte `BOOT` writes to stderr when it has started and is about to read its script.
const READY: u8 = 1;
const REFUSED: &str = "#qx-refused";
/// PowerShell saves what a module search found ten seconds later. A call's process has ended by then,
/// so each of a new user's calls would search again (20 s of a core for 260 modules): one throwaway
/// PowerShell per server searches and stays.
const LEARN: &str = "$null=Get-Item -LiteralPath $PSHOME -ErrorAction Ignore|Out-String;Start-Sleep 15";
/// A throwaway that ran longer than this had modules to search.
const SEARCHED: Duration = Duration::from_secs(18);
/// An error raised at the script's top level points at the bootstrap's last line; a cold
/// `-Command` prints no position there.
const BOOT_POSITION: &str = "At line:5 char:1\r\n+ . $qxb\r\n+ ~~~~~~\r\n";

/// `QX_PS_WARM=off` keeps every PowerShell call cold.
pub fn enable() {
    if std::env::var("QX_PS_WARM").ok().as_deref() != Some("off") {
        ENABLED.store(true, Ordering::SeqCst);
        // Start the first one now: the first PowerShell call is otherwise always cold.
        #[cfg(not(test))]
        {
            fill();
            learn_modules();
        }
    }
    #[cfg(test)]
    {
        *OWNER.lock().unwrap() = Some(std::thread::current().id());
    }
}

#[cfg_attr(test, allow(dead_code))]
fn learn_modules() {
    std::thread::spawn(|| {
        let mut c = powershell(LEARN.to_string());
        c.creation_flags(IDLE_PRIORITY_CLASS).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(mut child) = c.spawn() {
            let _ends_with_qx = job::Job::assign(&child);
            let begun = Instant::now();
            let _ = child.wait();
            // The parked hosts read the saved modules before this one saved them: start fresh ones.
            if begun.elapsed() > SEARCHED {
                if let Ok(mut slot) = PARKED.lock() {
                    slot.clear();
                }
                fill();
            }
        }
    });
}

/// Idle refill: a parked PowerShell that died (or was never started) is replaced before a call needs it.
#[cfg_attr(test, allow(dead_code))] // only the warm-up thread calls it, and tests do not start that
pub fn top_up() {
    if ENABLED.load(Ordering::Relaxed) {
        if let Ok(mut slot) = PARKED.lock() {
            slot.retain_mut(|p| matches!(p.child.try_wait(), Ok(None)));
        }
        fill();
    }
}

fn env_of(cmd: &Command) -> Vec<(OsString, Option<OsString>)> {
    cmd.get_envs().map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string()))).collect()
}

/// The parked PowerShell, already running `cmd`'s script in `cmd`'s cwd, when `cmd` is a
/// plain qx PowerShell call; `None` means start it cold. Every PowerShell call refills the slot.
pub fn take(cmd: &Command) -> Option<(Child, Option<job::Job>)> {
    if !ENABLED.load(Ordering::Relaxed) || super::INHERIT_STDIN.load(Ordering::Relaxed) {
        return None;
    }
    #[cfg(test)]
    if *OWNER.lock().ok()? != Some(std::thread::current().id()) {
        return None;
    }
    let args: Vec<_> = cmd.get_args().collect();
    if cmd.get_program() != "powershell.exe" || args.len() != 5 || args[..4] != PS_FLAGS {
        return None;
    }
    let script = args[4].to_str()?;
    let dir = match cmd.get_current_dir() {
        None => "",
        // A cwd that is not a directory fails to spawn cold; keep that error.
        Some(d) if d.is_dir() => d.to_str().filter(|d| !d.contains('\n'))?,
        Some(_) => return None,
    };
    let env = env_of(cmd);
    let parked = {
        let mut slot = PARKED.lock().ok()?;
        // Died while parked, or parked with an environment a plain call no longer gets (the
        // Python stub could not be written then): drop it, or every call after starts cold.
        let plain_env = env_of(&powershell(String::new()));
        slot.retain_mut(|p| matches!(p.child.try_wait(), Ok(None)) && (p.env == env || p.env == plain_env));
        // A `NAME=v` prefix changes the environment: that call starts cold, the parked ones wait.
        // One still starting is left alone: waiting for it could take longer than a cold start.
        slot.iter().position(|p| p.env == env && ready(p)).map(|i| slot.remove(i))
    };
    fill();
    let mut parked = parked?;
    // SAFETY: the handle belongs to the child held here.
    if unsafe { SetPriorityClass(parked.child.as_raw_handle(), cold_class()) } == 0 {
        return None;
    }
    parked.child.stderr.as_mut()?.read_exact(&mut [0]).ok()?;
    let payload = format!("{dir}\n{script}\n#qx-end");
    let mut stdin = parked.child.stdin.take()?;
    // On its own thread: the wait that enforces the timeout must not sit behind a full pipe.
    std::thread::spawn(move || {
        let _ = stdin.write_all(payload.as_bytes());
    });
    Some((parked.child, parked.job))
}

fn ready(p: &Parked) -> bool {
    let mut first = [0];
    p.child.stderr.as_ref().is_some_and(|e| orphans::waiting(e.as_raw_handle(), &mut first).is_some()) && first == [READY]
}

/// The class a cold child of this process gets: Windows hands idle and below-normal down to a
/// child, and starts the child of any other class at normal.
fn cold_class() -> u32 {
    // SAFETY: the pseudo handle of this process is always valid.
    match unsafe { GetPriorityClass(GetCurrentProcess()) } {
        c @ (IDLE_PRIORITY_CLASS | BELOW_NORMAL_PRIORITY_CLASS) => c,
        _ => NORMAL_PRIORITY_CLASS,
    }
}

/// Park a fresh PowerShell in the background unless one is on its way.
fn fill() {
    if FILLING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        while PARKED.lock().is_ok_and(|s| s.len() < PARKED_TARGET) {
            let mut c = powershell(BOOT.to_string());
            let env = env_of(&c);
            // Idle class until `take`: its start must not slow down a call, or anything else on the PC.
            c.creation_flags(IDLE_PRIORITY_CLASS);
            let Ok(child) = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() else {
                break;
            };
            let job = job::Job::assign(&child);
            if let Ok(mut slot) = PARKED.lock() {
                slot.push(Parked { child, job, env });
            }
        }
        FILLING.store(false, Ordering::SeqCst);
    });
}

/// The bootstrap turned the script down before running any of it.
pub fn refused(o: &Outcome) -> bool {
    o.code == 125 && o.stdout.is_empty() && o.stderr == REFUSED
}

pub fn tidy(stderr: &mut String) {
    if stderr.contains(BOOT_POSITION) {
        *stderr = stderr.replace(BOOT_POSITION, "");
    }
}

#[cfg(test)]
pub fn parked_pid() -> Option<u32> {
    PARKED.lock().ok()?.iter().find(|p| ready(p)).map(|p| p.child.id())
}
