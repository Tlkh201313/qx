//! A PowerShell parked past its start-up, waiting for a script.

use super::command::{PS_FLAGS, powershell};
use super::{Outcome, job};
use std::ffi::OsString;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static ENABLED: AtomicBool = AtomicBool::new(false);
static FILLING: AtomicBool = AtomicBool::new(false);
/// Two, so a burst of calls (a model often fires several) does not meet a cold start on the second.
static PARKED: Mutex<Vec<Parked>> = Mutex::new(Vec::new());
const PARKED_TARGET: usize = 2;
/// Tests share one process: only the thread that turned warm mode on takes the parked
/// PowerShell, or a test running alongside takes it from the test that checks it.
#[cfg(test)]
static OWNER: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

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
const BOOT: &str = "$null=Get-Item -LiteralPath $PSHOME -ErrorAction Ignore|Out-String;$qxr=New-Object IO.StreamReader([Console]::OpenStandardInput(),(New-Object Text.UTF8Encoding $false));$qxs=$qxr.ReadToEnd();$qxr.Dispose()\n\
    if(!$qxs.EndsWith(\"`n#qx-end\")){[Console]::Error.Write('#qx-refused');exit 125}\n\
    $qxd,$qxs=$qxs.Substring(0,$qxs.Length-8) -split \"`n\",2\n\
    try{if($qxd){Set-Location -LiteralPath $qxd -ErrorAction Stop;[Environment]::CurrentDirectory=$qxd};$qxb=[scriptblock]::Create($qxs)}catch{[Console]::Error.Write('#qx-refused');exit 125}\n\
    . $qxb";
const REFUSED: &str = "#qx-refused";
/// An error raised at the script's top level points at the bootstrap's last line; a cold
/// `-Command` prints no position there.
const BOOT_POSITION: &str = "At line:5 char:1\r\n+ . $qxb\r\n+ ~~~~~~\r\n";

/// `QX_PS_WARM=off` keeps every PowerShell call cold.
pub fn enable() {
    if std::env::var("QX_PS_WARM").ok().as_deref() != Some("off") {
        ENABLED.store(true, Ordering::SeqCst);
        // Start the first one now: the first PowerShell call is otherwise always cold.
        #[cfg(not(test))]
        fill();
    }
    #[cfg(test)]
    {
        *OWNER.lock().unwrap() = Some(std::thread::current().id());
    }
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
        slot.iter().position(|p| p.env == env).map(|i| slot.remove(i))
    };
    fill();
    let mut parked = parked?;
    let payload = format!("{dir}\n{script}\n#qx-end");
    let mut stdin = parked.child.stdin.take()?;
    // On its own thread: the wait that enforces the timeout must not sit behind a full pipe.
    std::thread::spawn(move || {
        let _ = stdin.write_all(payload.as_bytes());
    });
    Some((parked.child, parked.job))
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
    PARKED.lock().ok()?.first().map(|p| p.child.id())
}
