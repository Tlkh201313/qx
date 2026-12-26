//! Python tracebacks and other runtime errors.

use super::keep_stderr;
use super::paths::ends_with_line_number;
use crate::compact;

pub(super) fn traceback(text: &str) -> Option<(String, usize, bool)> {
    let py = text.contains("Traceback (most recent call last):");
    let node = text.contains("\n    at ") || text.contains("\n  at ");
    if !py && !node {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    // unittest frames its own failures (`FAIL: test_x`, `Ran 3 tests`); keep that whole.
    if py && lines.iter().any(|l| l.starts_with("Ran ") && l.contains(" test")) {
        return None;
    }
    let mut keep = vec![false; lines.len()];
    let mut in_py = false;
    let mut frames = false; // a frame was seen, so the next unindented line is the exception
    let mut msg_left = 0usize; // continuation lines of the exception message still to keep
    let mut i = 0usize;
    while i < lines.len() {
        let t = lines[i].trim();
        let indented = lines[i].starts_with(char::is_whitespace);
        keep[i] = if t.starts_with("Traceback (most recent call last):") {
            in_py = true;
            frames = false;
            msg_left = 0;
            true
        } else if in_py {
            let frame = t.starts_with("File \"") || t.starts_with("File '");
            let link = t.starts_with("During handling") || t.starts_with("The above exception");
            frames |= frame;
            if frame || indented || link {
                msg_left = 0;
                true
            } else if is_exception(t) || (frames && !t.is_empty()) {
                // The exception line, whatever its class is called.
                frames = false;
                msg_left = 8;
                true
            } else if msg_left > 0 && !t.is_empty() {
                msg_left -= 1;
                true
            } else {
                msg_left = 0;
                false
            }
        } else if node {
            t.starts_with("Error")
                || t.contains("Error:")
                || t.starts_with("at ")
                || t.starts_with("node:internal")
                || t.starts_with("throw ")
                || t.starts_with("code:")
                || t.starts_with('^')
                || (i + 1 < lines.len() && lines[i + 1].trim().starts_with('^'))
                // `/proj/app.js:3` above the source line and its caret: where the error is.
                || (i + 2 < lines.len() && lines[i + 2].trim().starts_with('^') && ends_with_line_number(t))
                || t.contains("caused by")
        } else {
            false
        };
        i += 1;
    }
    if !keep.contains(&true) {
        return None;
    }
    // The program's own lines around the traceback (a log line naming the cause, a warning) are kept, the
    // first few and the last ones before the failure; a longer run is cut and says so.
    let outside: Vec<usize> = (0..lines.len()).filter(|&i| !keep[i] && !lines[i].trim().is_empty()).collect();
    let (n, mut clipped) = (outside.len(), false);
    for (k, &i) in outside.iter().enumerate() {
        if n <= 40 || k < 10 || k >= n - 30 {
            keep[i] = true;
        } else {
            clipped = true;
        }
    }
    let mut out = String::new();
    let mut kept = 0usize;
    for i in 0..lines.len() {
        if keep[i] {
            if kept < 160 {
                out.push_str(lines[i]);
                out.push('\n');
                kept += 1;
            } else {
                clipped = true;
            }
        }
    }
    Some((out, lines.len().saturating_sub(kept), clipped))
}

fn is_exception(t: &str) -> bool {
    let head = t.split(':').next().unwrap_or("");
    !head.is_empty()
        && head
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
        && (head.ends_with("Error")
            || head.ends_with("Exception")
            || head.ends_with("Interrupt")
            || head.ends_with("Exit"))
}

pub(super) fn runtime_digest(
    stdout: &str,
    stderr: &str,
    code: i32,
) -> Option<(String, String, usize, bool)> {
    if code == 0 {
        return None;
    }
    if let Some((e, n, c)) = traceback(stderr) {
        // A cut of the program's own output counts as clipped, so the caller spools it.
        let (o, cut) = compact::compact(stdout, 20, 0, 20);
        return Some((o, e, n, c || cut));
    }
    let (o, n, c) = traceback(stdout)?;
    let (e, cut) = keep_stderr(stderr);
    Some((o, e, n, c || cut))
}
