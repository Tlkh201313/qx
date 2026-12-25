//! A child's output: capped capture, progress of a running command, and decoding.

use super::run::PipeEnd;
use super::std_handles;
use std::io::Read;
use std::sync::mpsc;

pub(super) const CAPTURE_CAP: usize = 16 * 1024 * 1024;

/// The most `run_piped` holds of the text one stage hands to the next.
pub(crate) const PIPE_CAP: usize = if cfg!(test) { 20 } else { 256 } * 1024 * 1024;

pub(super) struct Capture {
    pub(super) data: std::sync::Mutex<Buf>,
    pub(super) truncated: std::sync::atomic::AtomicBool,
    /// Set by `snapshot`: a daemon still writing to the pipe is drained and discarded, so it
    /// cannot grow a hidden buffer after the call has returned.
    closed: std::sync::atomic::AtomicBool,
    /// Set by `release_reader`: the reader ends before its next read instead of starting one.
    pub(super) stop: std::sync::atomic::AtomicBool,
}

impl Capture {
    fn new() -> Capture {
        Capture {
            data: std::sync::Mutex::new(Buf::default()),
            truncated: std::sync::atomic::AtomicBool::new(false),
            closed: std::sync::atomic::AtomicBool::new(false),
            stop: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// The first bytes up to the head budget, then a ring of the newest ones: a huge log's final error
/// or summary is at its end, so a cut keeps both ends and drops the middle.
#[derive(Default)]
pub(super) struct Buf {
    pub(super) head: Vec<u8>,
    pub(super) tail: std::collections::VecDeque<u8>,
    dropped: usize,
}

/// `capture_from_cap` for a stream that may have gone elsewhere: that one is empty and already done.
pub(super) fn capture(pipe: Option<PipeEnd>, cap: usize, lines: Option<usize>) -> (std::sync::Arc<Capture>, mpsc::Receiver<PipeEnd>) {
    match pipe {
        Some(p) => capture_lines(p, cap, lines.unwrap_or(usize::MAX)),
        None => (std::sync::Arc::new(Capture::new()), mpsc::channel().1),
    }
}

/// Read `r` on a thread of its own. The receiver gets `r` back when the reading ends, so the pipe
/// stays open until the caller drops it (or hands it on, see `release_reader`).
#[cfg(test)]
pub(super) fn capture_from_cap<R: Read + Send + 'static>(r: R, cap: usize) -> (std::sync::Arc<Capture>, mpsc::Receiver<R>) {
    capture_lines(r, cap, usize::MAX)
}

/// `capture_from_cap` that keeps the first `lines` only and then closes `r`, which nobody gets back.
fn capture_lines<R: Read + Send + 'static>(
    mut r: R,
    cap: usize,
    mut lines: usize,
) -> (std::sync::Arc<Capture>, mpsc::Receiver<R>) {
    let sink = std::sync::Arc::new(Capture::new());
    let shared = sink.clone();
    let (tx, rx) = mpsc::channel();
    let tail_cap = cap / 16;
    let head_cap = cap - tail_cap;
    std::thread::spawn(move || {
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if shared.stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            match r.read(&mut chunk) {
                Ok(0) => break,
                Ok(mut n) => {
                    if lines < usize::MAX {
                        for (i, _) in chunk[..n].iter().enumerate().filter(|(_, c)| **c == b'\n') {
                            lines -= 1;
                            if lines == 0 {
                                n = i + 1;
                                break;
                            }
                        }
                    }
                    let Ok(mut b) = shared.data.lock() else {
                        break;
                    };
                    if shared.closed.load(std::sync::atomic::Ordering::Relaxed) {
                        continue; // keep draining so the writer never blocks, but keep nothing
                    }
                    let take = n.min(head_cap.saturating_sub(b.head.len()));
                    b.head.extend_from_slice(&chunk[..take]);
                    if take < n {
                        b.tail.extend(&chunk[take..n]);
                        let excess = b.tail.len().saturating_sub(tail_cap);
                        if excess > 0 {
                            shared.truncated.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        b.tail.drain(..excess);
                        b.dropped += excess;
                    }
                    if lines == 0 {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(r);
    });
    (sink, rx)
}

/// How many bytes at the end of `b` begin a UTF-8 character that does not finish there.
pub(super) fn unfinished_char(b: &[u8]) -> usize {
    let cont = b.iter().rev().take(3).take_while(|&&x| x & 0xC0 == 0x80).count();
    let Some(&lead) = b.len().checked_sub(cont + 1).map(|i| &b[i]) else { return 0 };
    let need = match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    };
    if cont + 1 < need { cont + 1 } else { 0 }
}

/// What a running command has written so far, readable while it runs (unlike `snapshot`, which
/// ends the capture). A background job shows this to the model before the command is done.
pub(crate) struct Progress {
    pub(super) out: std::sync::Arc<Capture>,
    pub(super) err: std::sync::Arc<Capture>,
}

impl Progress {
    /// The last `max_bytes` of each stream, cut at a character boundary, as text.
    pub(crate) fn peek(&self, max_bytes: usize) -> (String, String) {
        (peek_tail(&self.out, max_bytes), peek_tail(&self.err, max_bytes))
    }
}

fn peek_tail(c: &Capture, max_bytes: usize) -> String {
    let Ok(b) = c.data.lock() else { return String::new() };
    let mut all: Vec<u8> = Vec::with_capacity((b.head.len() + b.tail.len()).min(max_bytes * 2));
    let total = b.head.len() + b.tail.len();
    let skip = total.saturating_sub(max_bytes);
    all.extend(b.head.iter().chain(b.tail.iter()).skip(skip));
    drop(b);
    // Start on a character boundary.
    let lead = all.iter().take(3).take_while(|&&x| x & 0xC0 == 0x80).count();
    all.drain(..lead);
    let open = unfinished_char(&all);
    all.truncate(all.len() - open);
    decode_output(all)
}

pub(super) type ProgressSlot = std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<Progress>>>>;

thread_local! {
    /// Where `collect` publishes a running command's `Progress`: set by the MCP runner thread of a
    /// call that may become a background job.
    pub(super) static PROGRESS_SLOT: std::cell::RefCell<Option<ProgressSlot>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_progress_slot(slot: Option<std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<Progress>>>>>) {
    PROGRESS_SLOT.with(|p| *p.borrow_mut() = slot);
}

/// Closing line of a stream the capture limit cut. The end is kept (`Buf`), so say the middle is
/// what is missing: "truncated" read as "the final lines are gone".
pub(super) fn cut_note(stream: &str) -> String {
    format!("\n[qx] {stream} over the 16 MiB capture limit: start and end kept, middle omitted\n")
}

pub(super) fn snapshot(c: &Capture) -> (Vec<u8>, bool) {
    let data = match c.data.lock() {
        Ok(mut b) => {
            c.closed.store(true, std::sync::atomic::Ordering::Relaxed);
            let mut head = std::mem::take(&mut b.head);
            let mut tail: Vec<u8> = b.tail.drain(..).collect();
            let mut dropped = std::mem::take(&mut b.dropped);
            if dropped > 0 && !tail.is_empty() {
                // Resume at a line start, so the first kept line is whole.
                if let Some(nl) = tail.iter().take(4096).position(|&x| x == b'\n') {
                    tail.drain(..=nl);
                    dropped += nl + 1;
                }
                // Else cut on character boundaries: one split character makes `decode_output`
                // read the whole line in the console page, valid UTF-8 included.
                let lead = tail.iter().take(3).take_while(|&&x| x & 0xC0 == 0x80).count();
                tail.drain(..lead);
                let open = unfinished_char(&head);
                head.truncate(head.len() - open);
                dropped += lead + open;
                if !head.ends_with(b"\n") {
                    head.push(b'\n');
                }
                head.extend_from_slice(format!("[qx] {dropped} bytes omitted (capture limit)\n").as_bytes());
            }
            head.extend_from_slice(&tail);
            head
        }
        Err(_) => Vec::new(),
    };
    (
        data,
        c.truncated.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// A child's output. UTF-8 (and UTF-16 with a BOM) as `decode`; a line that is not valid UTF-8
/// came from a tool writing in the console's code page (`dir`, `tree`, localized errors), so it is
/// decoded in that page instead of turning into U+FFFD. Valid UTF-8 lines are never re-read, and a
/// line with other whole UTF-8 characters in it was only cut inside one (`cut -b`, `head -c`).
pub(crate) fn decode_output(bytes: Vec<u8>) -> String {
    if crate::fsops::is_utf16(&bytes) {
        return decode(&bytes);
    }
    let bytes = match String::from_utf8(bytes) {
        Ok(mut s) => {
            if s.contains('\0') {
                s.retain(|c| c != '\0');
            }
            return s;
        }
        Err(e) => e.into_bytes(),
    };
    let mut out = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        match std::str::from_utf8(line) {
            Ok(s) => out.push_str(s),
            Err(_) if line.utf8_chunks().any(|c| !c.valid().is_ascii()) => out.push_str(&String::from_utf8_lossy(line)),
            Err(_) => out.push_str(&std_handles::from_console_page(line)),
        }
    }
    if out.contains('\0') {
        out.retain(|c| c != '\0');
    }
    out
}

pub(crate) fn decode(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let s = String::from_utf8_lossy(bytes);
    if s.contains('\0') { s.replace('\0', "") } else { s.into_owned() }
}

/// `decode` for bytes the caller no longer needs: valid UTF-8 (nearly every file) becomes the string
/// without a second copy.
pub(crate) fn decode_owned(bytes: Vec<u8>) -> String {
    if crate::fsops::is_utf16(&bytes) {
        return decode(&bytes);
    }
    match String::from_utf8(bytes) {
        Ok(mut s) => {
            if s.contains('\0') {
                s.retain(|c| c != '\0');
            }
            s
        }
        Err(e) => decode(e.as_bytes()),
    }
}
