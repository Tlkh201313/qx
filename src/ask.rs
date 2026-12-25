//! `qx git status` asks a running server one thing: do you hold a valid answer for this command, folder and
//! environment? The server looks into its memory and says the answer or no. It never runs anything for the caller.
//!
//! One pipe per folder a server holds answers for, named after the folder, so a folder no server knows costs one
//! failed open. The caller never waits in the kernel: its question fits the pipe's buffer, and it only peeks for
//! the reply until `PATIENCE` is over. Then it runs git.
//! Both ends check each other. The pipe's rights let only this user in, and nobody below the server's integrity
//! level. The caller reads who made the pipe and at which level before it says a word: another user, or a sandboxed
//! program that took the name first, could otherwise put an answer of its own before an agent.

use crate::exec::Outcome;
use serde_json::{json, Value};
use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_millis(2);
/// The buffer of the pipe, each way. A question or an answer that does not fit is not asked or given.
const ROOM: usize = 64 * 1024;
/// Not in the name of the pipe, so an older or newer qx answers "no" instead of nonsense.
const PROTOCOL: u32 = 1;
const READS: &[&str] = &["status", "log", "diff", "show", "rev-parse", "ls-files"];

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, out: u32, input: u32, wait: u32, attrs: *const c_void) -> Handle;
    fn ConnectNamedPipe(pipe: Handle, overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(pipe: Handle) -> i32;
    fn PeekNamedPipe(pipe: Handle, buf: *mut c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn LoadLibraryW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
}
// kernelbase answers these, always loaded; advapi32 is a DLL more at every start.
#[link(name = "api-ms-win-core-processthreads-l1-1-0", kind = "raw-dylib")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
}
#[link(name = "api-ms-win-security-base-l1-1-0", kind = "raw-dylib")]
extern "system" {
    fn GetTokenInformation(token: Handle, class: i32, info: *mut c_void, size: u32, needed: *mut u32) -> i32;
    fn GetKernelObjectSecurity(object: Handle, what: u32, descriptor: *mut c_void, size: u32, needed: *mut u32) -> i32;
}

/// What is asked. Two equal questions get the same answer from git as long as the repository is the same.
#[derive(PartialEq, Clone)]
pub struct Question(Value);

impl Question {
    /// `None`: not a plain reading git command.
    pub fn of(args: &[String], dir: &Path) -> Option<Question> {
        if !READS.contains(&args.first()?.as_str()) {
            return None;
        }
        let git = crate::resolve::git_exe();
        Some(Question(json!([PROTOCOL, folder(dir), args, git.to_string_lossy().to_ascii_lowercase(), git_env(std::env::vars_os().map(|(k, v)| {
            (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())
        }))])))
    }
}

fn folder(dir: &Path) -> String {
    dir.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase()
}

/// The variables git's answer can depend on, and the home it would use. Git Bash adds others (`SHLVL`, `MSYSTEM`, its
/// folders on PATH), which say nothing about the answer of a git that is already named by its path.
fn git_env(vars: impl Iterator<Item = (String, String)>) -> Vec<String> {
    const NAMES: &[&str] = &["XDG_CONFIG_HOME", "PROGRAMDATA", "LANG", "LANGUAGE", "TZ", "COLUMNS", "NO_COLOR", "MSYS_NO_PATHCONV"];
    // qx sets these for every git it starts when they are missing.
    const OWN: &[(&str, &str)] = &[("GIT_EDITOR", "true"), ("GIT_SEQUENCE_EDITOR", "true"), ("GIT_TERMINAL_PROMPT", "0")];
    let vars: Vec<(String, String)> = vars.map(|(k, v)| (k.to_ascii_uppercase(), v)).collect();
    let get = |name: &str| vars.iter().find(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.clone());
    let home = get("HOME").or_else(|| Some(get("HOMEDRIVE")? + &get("HOMEPATH")?)).or_else(|| get("USERPROFILE"));
    let mut out: Vec<String> = vars
        .iter()
        .filter(|(k, v)| (k.starts_with("GIT_") || k.starts_with("LC_") || NAMES.contains(&k.as_str())) && !OWN.contains(&(k.as_str(), v.as_str())))
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    out.push(format!("~{}", folder(Path::new(&home.unwrap_or_default()))));
    out.sort();
    out
}

fn pipe_name(dir: &Path) -> String {
    // FNV-1a: the same in every process, unlike the standard hasher. A clash only means a "no".
    let hash = folder(dir).bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!(r"\\.\pipe\qx-ask-{hash:016x}")
}

/// The answer of a running server, or `None` within `PATIENCE`.
pub fn ask(args: &[String], dir: &Path) -> Option<Outcome> {
    // 0 is SECURITY_ANONYMOUS: whoever holds the other end cannot act as this user.
    let pipe = std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(0).open(pipe_name(dir)).ok()?;
    let begun = Instant::now();
    if !made_by_us(pipe.as_raw_handle()) {
        return None;
    }
    let question = Question::of(args, dir)?.0.to_string();
    // The clock starts now: finding git in a long PATH, which running it needs too, can take the two milliseconds alone.
    let mut talk = Talk { pipe: &pipe, until: Instant::now() + PATIENCE, spin: PATIENCE };
    talk.send(question.as_bytes())?;
    let reply: Value = serde_json::from_slice(&talk.receive()?).ok()?;
    let text = |i: usize| reply.get(i).and_then(Value::as_str).map(str::to_string);
    let code = i32::try_from(reply.get(0)?.as_i64()?).ok()?;
    Some(Outcome { code, stdout: text(1)?, stderr: text(2)?, elapsed: begun.elapsed(), ..Outcome::default() })
}

/// One message each way over a pipe with a buffer: its length, then its bytes. Neither direction can block.
struct Talk<'a> {
    pipe: &'a File,
    until: Instant,
    /// How long to look without pause before napping: a sleep takes a millisecond at least.
    spin: Duration,
}

impl Talk<'_> {
    fn send(&mut self, bytes: &[u8]) -> Option<()> {
        use std::io::Write;
        if bytes.len() + 4 > ROOM {
            return None;
        }
        let mut all = (bytes.len() as u32).to_le_bytes().to_vec();
        all.extend_from_slice(bytes);
        self.pipe.write_all(&all).ok()
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        let len = u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize;
        if len > ROOM { None } else { self.take(len) }
    }

    fn take(&mut self, want: usize) -> Option<Vec<u8>> {
        use std::io::Read;
        let begun = Instant::now();
        while self.waiting()? < want {
            if Instant::now() >= self.until {
                return None;
            }
            if begun.elapsed() < self.spin { std::thread::yield_now() } else { std::thread::sleep(Duration::from_millis(1)) }
        }
        let mut buf = vec![0u8; want];
        self.pipe.read_exact(&mut buf).ok().map(|()| buf)
    }

    /// Bytes that can be read without waiting; `None` once the other end is gone.
    fn waiting(&self) -> Option<usize> {
        let (mut avail, null) = (0u32, std::ptr::null_mut::<u32>());
        // SAFETY: an open pipe; only `avail` is written.
        let open = unsafe { PeekNamedPipe(self.pipe.as_raw_handle(), std::ptr::null_mut(), 0, null, &mut avail, null) } != 0;
        open.then_some(avail as usize)
    }
}

/// Offers `memory` for `dir` to other processes of this user. Runs until the process ends.
pub fn serve(dir: &Path, memory: impl Fn(&Question) -> Option<Outcome> + Send + 'static) -> Option<()> {
    let pipe = File::from(create(&pipe_name(dir))?);
    let answers = move || loop {
        // SAFETY: an open pipe; waits for a caller, and says so when one came first.
        unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) };
        let mut talk = Talk { pipe: &pipe, until: Instant::now() + Duration::from_millis(50), spin: Duration::from_millis(1) };
        if let Some(q) = talk.receive().and_then(|b| serde_json::from_slice(&b).ok()) {
            let reply = memory(&Question(q)).map_or(Value::Null, |o| json!([o.code, o.stdout, o.stderr])).to_string();
            // Too long an answer is no answer.
            if talk.send(reply.as_bytes()).or_else(|| talk.send(b"null")).is_some() {
                // Disconnecting throws away what the caller has not read: it hangs up first, or its time is over.
                while talk.waiting().is_some() && Instant::now() < talk.until {
                    std::thread::yield_now();
                }
            }
        }
        // SAFETY: the same open pipe, free for the next caller after this.
        unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) };
    };
    std::thread::Builder::new().name("qx-ask".into()).spawn(answers).ok().map(|_| ())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The pipe, owned by this user, open to this user alone, closed to every level below this process.
fn create(name: &str) -> Option<OwnedHandle> {
    #[repr(C)]
    struct Attributes {
        size: u32,
        descriptor: *mut c_void,
        inherit: i32,
    }
    const DUPLEX: u32 = 3;
    const REJECT_REMOTE_CLIENTS: u32 = 8;
    const UNLIMITED: u32 = 255;
    let (user, level) = me()?;
    let sid = |b: &[u8]| {
        let parts = b[8..].chunks_exact(4).map(|p| format!("-{}", u32::from_le_bytes([p[0], p[1], p[2], p[3]])));
        format!("S-1-{}{}", b[7], parts.collect::<String>())
    };
    let rights = format!("O:{0}D:P(A;;GA;;;{0})S:(ML;;NWNRNX;;;S-1-16-{level})", sid(&user));
    type Convert = unsafe extern "system" fn(*const u16, u32, *mut *mut c_void, *mut u32) -> i32;
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the documented signature of a function every Windows has; the text ends in a zero. The descriptor
    // lives as long as the process, like the pipe.
    unsafe {
        let f = GetProcAddress(LoadLibraryW(wide("advapi32.dll").as_ptr()), c"ConvertStringSecurityDescriptorToSecurityDescriptorW".as_ptr().cast());
        if f.is_null() || std::mem::transmute::<*mut c_void, Convert>(f)(wide(&rights).as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) == 0 {
            return None;
        }
    }
    let attrs = Attributes { size: std::mem::size_of::<Attributes>() as u32, descriptor, inherit: 0 };
    // SAFETY: a zero-terminated name and attributes that outlive the call.
    let h = unsafe { CreateNamedPipeW(wide(name).as_ptr(), DUPLEX, REJECT_REMOTE_CLIENTS, UNLIMITED, ROOM as u32, ROOM as u32, 0, (&attrs as *const Attributes).cast()) };
    // SAFETY: checked to be a handle, and nothing else owns it.
    (h as isize != -1).then(|| unsafe { OwnedHandle::from_raw_handle(h) })
}

/// This process's user and integrity level.
fn me() -> Option<(Vec<u8>, u32)> {
    const TOKEN_QUERY: u32 = 8;
    const USER: i32 = 1;
    const INTEGRITY: i32 = 25;
    let mut token = std::ptr::null_mut();
    // SAFETY: a valid out-pointer; the handle is owned right after.
    let token = unsafe { (OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0).then(|| OwnedHandle::from_raw_handle(token)) }?;
    let sid = |class: i32| {
        let mut buf = [0u64; 32];
        let mut needed = 0u32;
        // SAFETY: a buffer of the size named. Both classes give a SID_AND_ATTRIBUTES whose pointer is into the buffer.
        unsafe {
            let ok = GetTokenInformation(token.as_raw_handle(), class, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf) as u32, &mut needed) != 0;
            ok.then(|| {
                let p = buf[0] as *const u8;
                std::slice::from_raw_parts(p, 8 + 4 * usize::from(*p.add(1))).to_vec()
            })
        }
    };
    Some((sid(USER)?, last_part(&sid(INTEGRITY)?)?))
}

fn last_part(sid: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(sid.get(sid.len().checked_sub(4)?..)?.try_into().ok()?))
}

/// Whether this user made the pipe, in a process at least as trusted as this one: its owner, and the level written on it,
/// which nobody can set above his own.
fn made_by_us(pipe: Handle) -> bool {
    const OWNER_AND_LABEL: u32 = 0x1 | 0x10;
    let check = || {
        let mut sd = [0u8; 512];
        let mut needed = 0u32;
        // SAFETY: a buffer of the size named.
        if unsafe { GetKernelObjectSecurity(pipe, OWNER_AND_LABEL, sd.as_mut_ptr().cast(), sd.len() as u32, &mut needed) } == 0 {
            return None;
        }
        // A self-relative descriptor: the offsets of the owner and of the list with the label.
        let at = |i: usize| Some(u32::from_le_bytes(sd.get(i..i + 4)?.try_into().ok()?) as usize);
        let sid = |i: usize| sd.get(i..i + 8 + 4 * usize::from(*sd.get(i + 1)?));
        let (owner, list) = (at(4)?, at(12)?);
        let (user, level) = me()?;
        // The first entry after the 8 bytes of the list: type, flags, size, rights, then the level as a SID.
        const LABEL: u8 = 0x11;
        Some(owner != 0 && list != 0 && sid(owner)? == user && *sd.get(list + 8)? == LABEL && last_part(sid(list + 16)?)? >= level)
    };
    check() == Some(true)
}

/// Stands in for the memory of design A: `QX_ASK_FAKE=<folder>` holds one fixed answer, that of `git status --short`
/// in the folder when the server started. `QX_ASK_HANG=1` never answers.
pub fn serve_fake() {
    let Some(dir) = std::env::var_os("QX_ASK_FAKE").map(std::path::PathBuf::from) else { return };
    let args = ["status".to_string(), "--short".to_string()];
    let Some(known) = Question::of(&args, &dir) else { return };
    let Ok(mut cmd) = crate::exec::build_command_at("git", &args, Some(&dir)) else { return };
    cmd.current_dir(&dir);
    let Ok(answer) = crate::exec::run_captured(cmd, Some(Duration::from_secs(20))) else { return };
    let hang = std::env::var_os("QX_ASK_HANG").is_some();
    let _ = serve(&dir, move |q| {
        if hang {
            std::thread::sleep(Duration::from_secs(3600));
        }
        (*q == known).then(|| answer.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(dir: &Path, args: &[&str]) -> Option<String> {
        ask(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>(), dir).map(|o| o.stdout)
    }

    #[test]
    fn a_server_answers_only_the_question_it_knows_and_never_keeps_the_caller() {
        let dir = |n: &str| std::path::PathBuf::from(format!(r"C:\qx-ask-{}-{n}", std::process::id()));
        let known = Question::of(&["status".into(), "--short".into()], &dir("a")).unwrap();
        serve(&dir("a"), move |q| (*q == known).then(|| Outcome { stdout: " M é.txt\n".into(), ..Outcome::default() })).unwrap();
        let retry = |args: &[&str]| (0..200).find_map(|_| asked(&dir("a"), args).or_else(|| { std::thread::sleep(Duration::from_millis(2)); None }));
        assert_eq!(retry(&["status", "--short"]).as_deref(), Some(" M é.txt\n"));
        for args in [&["status"][..], &["status", "--short", "x"], &["push"], &[]] {
            assert_eq!(asked(&dir("a"), args), None, "{args:?}");
        }
        assert_eq!(asked(&dir("nobody"), &["status", "--short"]), None);
        // A server that never answers costs the patience, not the command.
        serve(&dir("hang"), |_| { std::thread::sleep(Duration::from_secs(60)); None }).unwrap();
        let t = Instant::now();
        assert_eq!(asked(&dir("hang"), &["status", "--short"]), None);
        assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
        // An answer that does not fit is no answer.
        serve(&dir("big"), |_| Some(Outcome { stdout: "x".repeat(ROOM), ..Outcome::default() })).unwrap();
        assert_eq!(asked(&dir("big"), &["status", "--short"]), None);
    }

    /// A pipe of the right name without qx's label on it: made by another program that was first.
    #[test]
    fn a_pipe_that_does_not_say_who_made_it_gets_no_question() {
        let dir = std::path::PathBuf::from(format!(r"C:\qx-ask-{}-squat", std::process::id()));
        let name = wide(&pipe_name(&dir));
        // SAFETY: a zero-terminated name; default rights.
        let h = unsafe { OwnedHandle::from_raw_handle(CreateNamedPipeW(name.as_ptr(), 3, 0, 1, 1024, 1024, 0, std::ptr::null())) };
        assert_eq!(asked(&dir, &["status", "--short"]), None);
        let mut avail = 0u32;
        // SAFETY: an open pipe; only `avail` is written.
        unsafe { PeekNamedPipe(h.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut avail, std::ptr::null_mut()) };
        assert_eq!(avail, 0, "nothing was said to it");
    }

    #[test]
    fn only_what_changes_an_answer_of_git_is_in_the_question() {
        let env = |v: &[(&str, &str)]| git_env(v.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let base = env(&[("USERPROFILE", r"C:\Users\u")]);
        assert_eq!(env(&[("HOME", "C:/Users/u/"), ("SHLVL", "1"), ("MSYSTEM", "UCRT64"), ("GIT_EDITOR", "true")]), base);
        for other in [("GIT_DIR", "x"), ("HOME", r"C:\h"), ("LC_ALL", "C"), ("TZ", "UTC"), ("git_config_global", "x"), ("GIT_EDITOR", "vi")] {
            assert_ne!(env(&[("USERPROFILE", r"C:\Users\u"), other]), base, "{other:?}");
        }
    }
}
