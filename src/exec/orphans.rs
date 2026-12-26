//! Draining the pipes that background processes still hold.

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::sync::Mutex;
use std::time::Duration;

#[link(name = "kernel32")]
extern "system" {
    fn PeekNamedPipe(pipe: *mut c_void, buf: *mut c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
}

/// How many bytes wait in `pipe`, the first of them copied to `first` and left in the pipe.
/// `None` once every writer is gone.
pub fn waiting(pipe: RawHandle, first: &mut [u8]) -> Option<u32> {
    let (mut read, mut avail) = (0u32, 0u32);
    // SAFETY: the pipe handle is open, and `first` bounds what is copied.
    let open = unsafe { PeekNamedPipe(pipe, first.as_mut_ptr().cast(), first.len() as u32, &mut read, &mut avail, std::ptr::null_mut()) };
    (open != 0).then_some(avail)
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
            let Some(avail) = waiting(p.as_raw_handle(), &mut []) else {
                return false;
            };
            if avail == 0 {
                return true;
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
