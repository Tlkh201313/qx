//! Prototype, not for master: a qx that is already started and waits for one command from the thin client (`client/thin.rs`).
//!
//! `qx _park <tag> once`: runs one command exactly as `qx <command>` would (same `dispatch`, own process, the client's
//! folder, environment, console and std handles), answers with the exit code, starts its successor and ends.
//! `qx _park <tag> loop`: the same process takes one command after the other. Only an upper bound for the race: caches
//! filled from the first caller's environment stay, and one command holds up the next.

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, out: u32, inn: u32, wait: u32, sa: *const Attributes) -> Handle;
    fn ConnectNamedPipe(pipe: Handle, overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(pipe: Handle) -> i32;
    fn GetNamedPipeClientProcessId(pipe: Handle, pid: *mut u32) -> i32;
    fn FlushFileBuffers(h: Handle) -> i32;
    fn ReadFile(h: Handle, buf: *mut u8, len: u32, got: *mut u32, overlapped: *mut c_void) -> i32;
    fn WriteFile(h: Handle, buf: *const u8, len: u32, put: *mut u32, overlapped: *mut c_void) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn GetCurrentProcess() -> Handle;
    fn DuplicateHandle(from: Handle, h: Handle, to: Handle, out: *mut Handle, access: u32, inherit: i32, options: u32) -> i32;
    fn SetStdHandle(which: u32, h: Handle) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn SetCurrentDirectoryW(dir: *const u16) -> i32;
    fn SetEnvironmentStringsW(block: *const u16) -> i32;
    fn AttachConsole(pid: u32) -> i32;
    fn FreeConsole() -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn LocalFree(p: *mut c_void) -> *mut c_void;
}
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(token: Handle, class: i32, info: *mut c_void, len: u32, need: *mut u32) -> i32;
    fn ConvertSidToStringSidW(sid: *const c_void, out: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, rev: u32, out: *mut *mut c_void, len: *mut u32) -> i32;
}

#[repr(C)]
struct Attributes {
    len: u32,
    descriptor: *mut c_void,
    inherit: i32,
}

/// The number of the request being served, 0 while waiting: tells the idle clock and the client watch what they watch.
static SERVING: AtomicU32 = AtomicU32::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// One fact about a process's token, as raw words (`u64`s, so every struct in it is aligned).
fn token(process: Handle, class: i32) -> Option<Vec<u64>> {
    let (mut t, mut need, mut buf) = (std::ptr::null_mut(), 0u32, vec![0u64; 32]);
    // SAFETY: `t`, `need` and `buf` are valid out-pointers of the sizes passed; the token is closed once.
    unsafe {
        if OpenProcessToken(process, 8, &mut t) == 0 {
            return None;
        }
        let ok = GetTokenInformation(t, class, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut need);
        CloseHandle(t);
        (ok != 0).then_some(buf)
    }
}

/// What a process may do, as far as the pipe cares: the logon session (another user, `runas` and an elevated window each
/// have their own), the integrity level, and whether it runs in a sandbox (restricted token or app container).
#[derive(PartialEq, Debug)]
struct Rights {
    session: u64,
    level: u32,
    sandboxed: bool,
}

fn rights(process: Handle) -> Option<Rights> {
    let label = token(process, 25)?; // TokenIntegrityLevel: pointer to a SID, whose last sub-authority is the level
    // SAFETY: the kernel wrote the SID into `label`, which lives until the end of the function.
    let level = unsafe {
        let sid = label[0] as *const u8;
        let count = *sid.add(1) as usize;
        sid.add(8 + 4 * (count - 1)).cast::<u32>().read_unaligned()
    };
    let on = |class| token(process, class).map(|v| v[0] as u32 != 0);
    Some(Rights {
        session: token(process, 10)?[1],          // TokenStatistics.AuthenticationId
        level,
        sandboxed: on(40)? || on(29)?, // TokenIsRestricted, TokenIsAppContainer
    })
}

/// Only this user, and nothing of lower integrity, may open the pipe.
fn owner_only() -> Option<Attributes> {
    // SAFETY: TokenUser starts with a pointer to a SID inside the same buffer; both strings are valid for the calls.
    unsafe {
        let user = token(GetCurrentProcess(), 1)?;
        let mut text = std::ptr::null_mut();
        if ConvertSidToStringSidW(user[0] as *const c_void, &mut text) == 0 {
            return None;
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        let mut descriptor = std::ptr::null_mut();
        let sddl = wide(&format!("D:P(A;;GA;;;{sid})S:(ML;;NWNRNX;;;ME)"));
        (ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) != 0)
            .then_some(Attributes { len: std::mem::size_of::<Attributes>() as u32, descriptor, inherit: 0 })
    }
}

fn read_exact(pipe: Handle, buf: &mut [u8]) -> bool {
    let mut at = 0;
    while at < buf.len() {
        let mut got = 0;
        // SAFETY: the rest of `buf` is valid for the length passed.
        if unsafe { ReadFile(pipe, buf[at..].as_mut_ptr(), (buf.len() - at) as u32, &mut got, std::ptr::null_mut()) } == 0 || got == 0 {
            return false;
        }
        at += got as usize;
    }
    true
}

/// The arguments of a raw command line, without the program: the rules of the Microsoft C runtime, as `std::env::args` has them.
fn arguments(line: &[u16]) -> Vec<String> {
    const Q: u16 = b'"' as u16;
    const B: u16 = b'\\' as u16;
    let blank = |c: u16| c == b' ' as u16 || c == b'\t' as u16;
    let (mut i, mut quoted) = (0, false);
    while i < line.len() && (quoted || !blank(line[i])) {
        quoted ^= line[i] == Q;
        i += 1;
    }
    let mut all = Vec::new();
    loop {
        while i < line.len() && blank(line[i]) {
            i += 1;
        }
        if i == line.len() {
            return all;
        }
        let (mut word, mut quoted) = (Vec::new(), false);
        while i < line.len() && (quoted || !blank(line[i])) {
            let slashes = line[i..].iter().take_while(|&&c| c == B).count();
            i += slashes;
            if line.get(i) == Some(&Q) {
                word.extend(std::iter::repeat_n(B, slashes / 2));
                if slashes % 2 == 1 {
                    word.push(Q);
                } else if quoted && line.get(i + 1) == Some(&Q) {
                    word.push(Q);
                    i += 1;
                } else {
                    quoted = !quoted;
                }
                i += 1;
            } else {
                word.extend(std::iter::repeat_n(B, slashes));
                if slashes == 0 {
                    word.push(line[i]);
                    i += 1;
                }
            }
        }
        all.push(String::from_utf16_lossy(&word));
    }
}

fn elsewhere() {
    // A waiting process holds its folder open: never one of the user's.
    if let Some(root) = std::env::var_os("SystemRoot") {
        let _ = std::env::set_current_dir(root);
    }
}

fn start(tag: &str, how: &str, idle: u64) {
    if let Ok(me) = std::env::current_exe() {
        let _ = std::process::Command::new(me)
            .args(["_park", tag, how, &idle.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x8) // DETACHED_PROCESS
            .spawn();
    }
}

pub fn serve(args: &[String]) -> i32 {
    let [tag, how, idle] = args else { return 2 };
    let idle: u64 = idle.parse().unwrap_or(60);
    // SAFETY: no preconditions.
    let me = unsafe { GetCurrentProcess() };
    let (Some(mine), Some(sa)) = (rights(me), owner_only()) else { return 3 };
    let name = wide(&format!(r"\\.\pipe\qx-{tag}-{:016x}", mine.session));
    elsewhere();
    // SAFETY: `name` and `sa` live for the call. Duplex, byte mode, no remote clients, any number of waiting processes.
    let pipe = unsafe { CreateNamedPipeW(name.as_ptr(), 3, 8, 255, 65536, 65536, 0, &sa) };
    if pipe as isize == -1 {
        return 4;
    }
    std::thread::spawn(move || {
        let mut seen = u32::MAX;
        loop {
            std::thread::sleep(Duration::from_secs(idle));
            let now = SERVING.load(Ordering::Relaxed);
            if now == seen && now % 2 == 0 {
                std::process::exit(0);
            }
            seen = now;
        }
    });
    loop {
        // SAFETY: a blocking wait on a pipe this function owns; a client that is already there counts as connected.
        unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) };
        SERVING.fetch_add(1, Ordering::Relaxed);
        if how == "stall" {
            std::thread::sleep(Duration::from_secs(60)); // for the test of a server that hangs
        }
        let answered = one(pipe, &mine);
        SERVING.fetch_add(1, Ordering::Relaxed);
        if how == "once" {
            start(tag, how, idle);
            return i32::from(!answered);
        }
        // SAFETY: waits until the client has read the answer, then frees the pipe for the next one.
        unsafe {
            FlushFileBuffers(pipe);
            DisconnectNamedPipe(pipe);
        }
    }
}

/// Reads a request, runs it, answers with the exit code.
fn one(pipe: Handle, mine: &Rights) -> bool {
    let mut head = [0u8; 40];
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out-pointer.
    if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0 {
        return false;
    }
    // SAFETY: PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE; checked for null below.
    let client = unsafe { OpenProcess(0x0040 | 0x1000 | 0x0010_0000, 0, pid) };
    // The command would run with this process's rights: only a client that has the same ones may send it.
    if client.is_null() || rights(client).as_ref() != Some(mine) {
        // One byte instead of an exit code: nothing ran, the client may start its own qx.
        // SAFETY: one valid byte.
        unsafe { WriteFile(pipe, [1u8].as_ptr(), 1, &mut pid, std::ptr::null_mut()) };
        return false;
    }
    if !read_exact(pipe, &mut head) {
        return false;
    }
    let u32_at = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap()) as usize;
    let (dir, line, env) = (u32_at(24), u32_at(28), u32_at(32));
    let mut body = vec![0u16; dir + line + env];
    // SAFETY: the same memory seen as bytes.
    if !read_exact(pipe, unsafe { std::slice::from_raw_parts_mut(body.as_mut_ptr().cast(), body.len() * 2) }) {
        return false;
    }
    // The client goes on only if it hears this soon, and this process only if the client is still there: so a command never
    // runs twice, and a waiting qx that hangs costs the client a moment and not the command.
    let mut go = [2u8];
    // SAFETY: one valid byte.
    unsafe { WriteFile(pipe, go.as_ptr(), 1, &mut 0, std::ptr::null_mut()) };
    if !read_exact(pipe, &mut go) {
        return false;
    }
    let mut std_handles = [std::ptr::null_mut(); 3];
    // SAFETY: `client` is a live process handle; `dir` and `env` end with the zeros the client sent. The handles made here
    // are this process's own, not inheritable, and closed below.
    unsafe {
        FreeConsole();
        AttachConsole(pid);
        for (i, out) in std_handles.iter_mut().enumerate() {
            let theirs = u64::from_le_bytes(head[i * 8..i * 8 + 8].try_into().unwrap()) as Handle;
            if !theirs.is_null() && theirs as isize != -1 {
                DuplicateHandle(client, theirs, GetCurrentProcess(), out, 0, 0, 2);
            }
            SetStdHandle(-10i32 as u32 - i as u32, *out);
        }
        SetEnvironmentStringsW(body[dir + line..].as_ptr());
        SetCurrentDirectoryW(body.as_ptr());
    }
    // A client that is killed takes its command with it: this process ends, and its job closes on what it started.
    let (watched, turn) = (client as usize, SERVING.load(Ordering::Relaxed));
    std::thread::spawn(move || {
        // SAFETY: the handle is closed only here.
        unsafe {
            WaitForSingleObject(watched as Handle, u32::MAX);
            CloseHandle(watched as Handle);
        }
        if SERVING.load(Ordering::Relaxed) == turn && ANSWERED.load(Ordering::Relaxed) != turn {
            std::process::exit(1);
        }
    });
    let code = crate::dispatch(&arguments(&body[dir..dir + line]));
    let _ = (std::io::stdout().flush(), std::io::stderr().flush());
    elsewhere();
    ANSWERED.store(turn, Ordering::Relaxed);
    let mut put = 0;
    // SAFETY: whoever reads the client's output waits for its end, so this process lets go of it before it answers.
    unsafe {
        for (i, h) in std_handles.iter().enumerate() {
            SetStdHandle(-10i32 as u32 - i as u32, std::ptr::null_mut());
            if !h.is_null() {
                CloseHandle(*h);
            }
        }
        WriteFile(pipe, code.to_le_bytes().as_ptr(), 4, &mut put, std::ptr::null_mut()) != 0
    }
}

/// The last request that got its answer.
static ANSWERED: AtomicU32 = AtomicU32::new(0);

#[cfg(test)]
mod tests {
    /// The parser against the one in std, which reads this very process's line: a child echoes what it was given.
    #[test]
    fn a_raw_line_splits_as_the_c_runtime_splits_it() {
        let split = |s: &str| super::arguments(&s.encode_utf16().collect::<Vec<_>>());
        for (line, want) in [
            (r#""C:\a b\qx.exe" -c "a | b" x"#, &["-c", "a | b", "x"][..]),
            (r#"qx  a\b "c\\" d\"e "" f""g"#, &["a\\b", "c\\", "d\"e", "", "fg"]),
            (r#"qx "a""b" \\server\x "\"q\"""#, &["a\"b", r"\\server\x", "\"q\""]),
            ("qx", &[]),
            ("qx   ", &[]),
        ] {
            assert_eq!(split(line), want, "{line}");
        }
    }
}
