//! Prototype, not for master: the smallest qx.exe that can hand its command to a qx that is already started (`src/park.rs`).
//! No C runtime and no DLL but kernel32 and ntdll, which every process has anyway. With no waiting qx, or one it may not
//! use, it starts `qx-full.exe` beside itself with the same line, so the answer never depends on the server.
//!
//! QX_TAG=park rustc --edition 2021 -O -C panic=abort -C strip=symbols thin.rs \
//!   -C link-args="/ENTRY:start /SUBSYSTEM:CONSOLE /NODEFAULTLIB kernel32.lib ntdll.lib"
#![no_std]
#![no_main]

use core::ffi::c_void;
use core::ptr::null_mut;

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn ExitProcess(code: u32) -> !;
    fn GetStdHandle(which: u32) -> Handle;
    fn GetCommandLineW() -> *mut u16;
    fn GetEnvironmentStringsW() -> *const u16;
    fn GetCurrentDirectoryW(len: u32, buf: *mut u16) -> u32;
    fn GetModuleFileNameW(module: Handle, buf: *mut u16, len: u32) -> u32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *const c_void, how: u32, flags: u32, t: Handle) -> Handle;
    fn ReadFile(h: Handle, buf: *mut c_void, len: u32, got: *mut u32, overlapped: *mut c_void) -> i32;
    fn WriteFile(h: Handle, buf: *const c_void, len: u32, put: *mut u32, overlapped: *mut c_void) -> i32;
    fn PeekNamedPipe(pipe: Handle, buf: *mut c_void, len: u32, got: *mut u32, there: *mut u32, left: *mut u32) -> i32;
    fn GetTickCount64() -> u64;
    fn Sleep(ms: u32);
    fn CloseHandle(h: Handle) -> i32;
    fn GetNamedPipeServerProcessId(pipe: Handle, pid: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn GetCurrentProcess() -> Handle;
    fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn CreateProcessW(app: *const u16, line: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, dir: *const u16, si: *mut StartupInfo, pi: *mut ProcessInfo) -> i32;
    fn GetStartupInfoW(si: *mut StartupInfo);
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
}
#[link(name = "ntdll")]
extern "system" {
    fn NtOpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn NtQueryInformationToken(token: Handle, class: i32, info: *mut c_void, len: u32, need: *mut u32) -> i32;
}

#[repr(C)]
struct StartupInfo {
    size: u32,
    rest: [u64; 12],
}
#[repr(C)]
struct ProcessInfo {
    process: Handle,
    thread: Handle,
    ids: [u32; 2],
}

/// What the compiler expects of a C runtime. The volatile loops keep it from turning them into calls of themselves.
mod runtime {
    #[no_mangle]
    static _fltused: i32 = 0;
    #[no_mangle]
    extern "C" fn __CxxFrameHandler3() {}
    #[no_mangle]
    unsafe extern "C" fn memset(to: *mut u8, v: i32, n: usize) -> *mut u8 {
        for i in 0..n {
            to.add(i).write_volatile(v as u8);
        }
        to
    }
    #[no_mangle]
    unsafe extern "C" fn memcpy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
        for i in 0..n {
            to.add(i).write_volatile(*from.add(i));
        }
        to
    }
    #[no_mangle]
    unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
        for i in 0..n {
            let (x, y) = (a.add(i).read_volatile(), b.add(i).read_volatile());
            if x != y {
                return i32::from(x) - i32::from(y);
            }
        }
        0
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(125) }
}

/// The logon session of a process; `None` when it may not be asked.
unsafe fn session(process: Handle) -> Option<u64> {
    let (mut token, mut need, mut facts) = (null_mut(), 0u32, [0u64; 7]);
    if NtOpenProcessToken(process, 8, &mut token) < 0 {
        return None;
    }
    (NtQueryInformationToken(token, 10, facts.as_mut_ptr().cast(), 56, &mut need) >= 0).then_some(facts[1])
}

unsafe fn length(s: *const u16) -> usize {
    let mut n = 0;
    while s.add(n).read_volatile() != 0 {
        n += 1;
    }
    n
}

unsafe fn copy(from: *const u16, to: *mut u16, n: usize) {
    for i in 0..n {
        to.add(i).write_volatile(*from.add(i));
    }
}

/// Exit code of the command, or `None` when no waiting qx took it and nothing has run yet.
unsafe fn ask() -> Option<u32> {
    let mine = session(GetCurrentProcess())?;
    let mut name = [0u16; 64];
    let mut n = 0;
    for part in [r"\\.\pipe\qx-", env!("QX_TAG"), "-"] {
        for b in part.bytes() {
            *name.get_mut(n)? = b as u16;
            n += 1;
        }
    }
    for i in (0..16).rev() {
        *name.get_mut(n)? = b"0123456789abcdef"[(mine >> (4 * i)) as usize & 15] as u16;
        n += 1;
    }
    // SECURITY_SQOS_PRESENT, level identification: a stranger that made this pipe first cannot act as this user.
    let pipe = CreateFileW(name.as_ptr(), 0xC000_0000, 0, null_mut(), 3, 0x0011_0000, null_mut());
    if pipe as isize == -1 {
        return None;
    }
    let mut pid = 0;
    GetNamedPipeServerProcessId(pipe, &mut pid);
    let server = OpenProcess(0x1000, 0, pid);
    if server.is_null() || session(server) != Some(mine) {
        return None;
    }
    let (line, env) = (GetCommandLineW(), GetEnvironmentStringsW());
    let line_len = length(line);
    let mut env_len = 0;
    while *env.add(env_len) != 0 {
        env_len += length(env.add(env_len)) + 1;
    }
    env_len += 1;
    let dir_room = GetCurrentDirectoryW(0, null_mut()) as usize;
    let size = 40 + 2 * (dir_room + line_len + env_len);
    let head = VirtualAlloc(null_mut(), size, 0x3000, 4).cast::<u64>();
    if head.is_null() {
        return None;
    }
    for i in 0..3 {
        *head.add(i) = GetStdHandle(-10i32 as u32 - i as u32) as u64;
    }
    let (lens, text) = (head.add(3).cast::<u32>(), head.add(5).cast::<u16>());
    if GetCurrentDirectoryW(dir_room as u32, text) as usize + 1 != dir_room {
        return None;
    }
    *lens = dir_room as u32;
    *lens.add(1) = line_len as u32;
    *lens.add(2) = env_len as u32;
    copy(line, text.add(dir_room), line_len);
    copy(env, text.add(dir_room + line_len), env_len);
    let (mut put, mut got, mut code) = (0, 0, 0u32);
    if WriteFile(pipe, head.cast(), size as u32, &mut put, null_mut()) == 0 {
        // Refused before it was read whole: nothing ran.
        return None;
    }
    // Two words before anything runs: it is ready (2, not 1: refused), and yes, go on. Nobody ready in time: nothing ran.
    let (since, mut there) = (GetTickCount64(), 0);
    while there == 0 {
        if PeekNamedPipe(pipe, null_mut(), 0, null_mut(), &mut there, null_mut()) == 0 || GetTickCount64() - since > 250 {
            CloseHandle(pipe);
            return None;
        }
        Sleep(0);
    }
    if ReadFile(pipe, (&mut code as *mut u32).cast(), 1, &mut got, null_mut()) == 0 || code != 2 || WriteFile(pipe, (&code as *const u32).cast(), 1, &mut put, null_mut()) == 0 {
        CloseHandle(pipe);
        return None;
    }
    if ReadFile(pipe, (&mut code as *mut u32).cast(), 4, &mut got, null_mut()) == 0 || got != 4 {
        // It may have run in part, so it is not run again.
        let why = b"qx: the waiting qx ended without an answer\n";
        WriteFile(GetStdHandle(-12i32 as u32), why.as_ptr().cast(), why.len() as u32, &mut put, null_mut());
        code = 125;
    }
    Some(code)
}

unsafe fn full() -> u32 {
    let mut path = [0u16; 1024];
    let mut n = GetModuleFileNameW(null_mut(), path.as_mut_ptr(), 1000) as usize;
    while n > 0 && path[n - 1] != b'\\' as u16 {
        n -= 1;
    }
    for b in "qx-full.exe\0".bytes() {
        path[n] = b as u16;
        n += 1;
    }
    let mut si = StartupInfo { size: 104, rest: [0; 12] };
    let mut pi = ProcessInfo { process: null_mut(), thread: null_mut(), ids: [0; 2] };
    GetStartupInfoW(&mut si);
    if CreateProcessW(path.as_ptr(), GetCommandLineW(), null_mut(), null_mut(), 1, 0, null_mut(), null_mut(), &mut si, &mut pi) == 0 {
        return 127;
    }
    let mut code = 127;
    WaitForSingleObject(pi.process, u32::MAX);
    GetExitCodeProcess(pi.process, &mut code);
    code
}

#[no_mangle]
pub unsafe extern "system" fn start() -> ! {
    let code = match ask() {
        Some(code) => code,
        None => full(),
    };
    ExitProcess(code)
}
