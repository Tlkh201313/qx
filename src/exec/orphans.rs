//! Draining the pipes that background processes still hold.

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use std::time::Duration;

#[link(name = "kernel32")]
extern "system" {
    fn PeekNamedPipe(pipe: *mut c_void, buf: *mut c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
}

pub trait Pipe: Read + AsRawHandle + Send {}
impl<T: Read + AsRawHandle + Send> Pipe for T {}

/// The pipes, and whether a thread is draining them.
static ORPHANS: Mutex<(Vec<Box<dyn Pipe>>, bool)> = Mutex::new((Vec::new(), false));

pub fn adopt(pipe: Box<dyn Pipe>) {
    let mut o = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
    o.0.push(pipe);
    if !o.1 {
        o.1 = std::thread::Builder::new().name("qx-orphans".into()).spawn(drain).is_ok();
    }
}

fn drain() {
    const QUICK: Duration = Duration::from_millis(10);
    let mut buf = vec![0u8; 64 * 1024];
    let mut nap = QUICK;
    loop {
        let mut pipes = {
            let mut o = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
            if o.0.is_empty() {
                o.1 = false;
                return;
            }
            std::mem::take(&mut o.0)
        };
        let mut got = false;
        pipes.retain_mut(|p| {
            let mut avail = 0u32;
            let null: *mut c_void = std::ptr::null_mut();
            // SAFETY: `p` owns an open pipe handle; only `avail` is written.
            let open = unsafe { PeekNamedPipe(p.as_raw_handle(), null, 0, null.cast(), &mut avail, null.cast()) } != 0;
            if !open || avail == 0 {
                return open; // a failed peek: every writer is gone
            }
            got = true;
            // Only what is already there, so the read cannot wait on a quiet daemon.
            let n = buf.len().min(avail as usize);
            matches!(p.read(&mut buf[..n]), Ok(k) if k > 0)
        });
        ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).0.append(&mut pipes);
        // A quiet daemon is polled less often.
        nap = if got { QUICK } else { (nap * 2).min(Duration::from_millis(250)) };
        std::thread::sleep(nap);
    }
}

/// No pipe is waiting and no thread is draining.
#[cfg(test)]
pub fn idle() -> bool {
    let o = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
    o.0.is_empty() && !o.1
}
