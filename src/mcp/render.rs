//! A finished command's output as the reply the model reads.

use super::cwd::peel_simple_cd;
use super::jobs::RunCtx;
use crate::client::Structured;
use crate::compact::floor_boundary;
use crate::reply::Reply;
use crate::{client, compact, digest, exec, redact, runmem};
use serde_json::{json, Value};
use std::path::Path;

pub(super) fn runmem_key(cwd: Option<&Path>, label: &str) -> String {
    if let Some((dir, rest)) = peel_simple_cd(label, cwd, "auto") {
        return format!("{}\0{rest}", crate::fsops::norm_dir_key(&dir));
    }
    let dir = cwd.map(crate::fsops::norm_dir_key).unwrap_or_default();
    format!("{dir}\0{label}")
}

/// Everything after the command ended: strip, redact, digest or compact, spool what was cut, and
/// write the reply text and its structured copy.
pub(super) fn render(outcome: exec::Outcome, source: &str, ctx: &RunCtx, prefix: &str) -> Reply {
    let (full, cwd, guard_warning) = (ctx.full, ctx.cwd.as_deref(), ctx.guard_warning.clone());
    let label = ctx.label.as_str();
    let raw = outcome.stdout.len() + outcome.stderr.len();
    let strip = |s: String| if s.contains('\x1b') { compact::strip_ansi(&s) } else { s };
    let mut so = strip(outcome.stdout);
    let mut se = strip(outcome.stderr);
    // Redact first, like the CLI: compaction must not cut a secret block in half.
    let mut redactions = 0usize;
    if redact::mode() != redact::Mode::Off {
        let (a, n) = redact::redact(&so);
        so = a;
        redactions += n;
        let (b, n) = redact::redact(&se);
        se = b;
        redactions += n;
    }
    // Before a digest or a cut can drop the message that names the path.
    let near = crate::near::notes(label, cwd, outcome.code, &[&so, &se]);
    let mut truncated = outcome.cut;
    let mut profile = "";
    let mut repeat_note = false;
    let mut omitted = 0usize;
    // Content a digest dropped, as opposed to noise (see `Digest::lossy`): worth a spool file.
    let mut lossy = false;
    let mut spool = None;
    if !full {
        // The text before compaction, kept only so a cut can be spooled to disk.
        let original: (String, String);
        digest::drop_noise(label, &mut so, &mut se);
        if let Some(d) = digest::digest(label, &so, &se, outcome.code) {
            lossy = d.lossy();
            original = (std::mem::replace(&mut so, d.stdout), std::mem::replace(&mut se, d.stderr));
            profile = d.profile;
            omitted = d.omitted;
            truncated |= d.clipped;
        } else {
            // Many short lines: the ones a cut leaves out cost less than the call that reads them back.
            let small = so.len() + se.len() <= 8_000;
            let fit = |text: &str, usual| {
                let (max, head, tail) = if small { (usize::MAX, 0, 0) } else { usual };
                compact::compact(text, max, head, tail)
            };
            let (a, cut) = fit(&so, digest::plain_budget(label, (200, 80, 60)));
            let (b, cut_err) = fit(&se, (120, 50, 40));
            original = (std::mem::replace(&mut so, a), std::mem::replace(&mut se, b));
            truncated |= cut | cut_err;
        }
        digest::shorten_paths(profile, label, &mut so, &mut se, cwd);
        // Long lines (minified code, a JSON blob) pass the line budget yet not the client's reply cap.
        let (cap_so, cap_se) = stream_caps(so.len(), se.len());
        truncated |= cap_text(&mut so, cap_so);
        truncated |= cap_text(&mut se, cap_se);
        // The same text as the last run of this command: a note instead (its spool file, if any, was named then).
        if !runmem::off() {
            let key = runmem_key(cwd, label);
            if let Some(note) = runmem::seen(&key, &so, &se, outcome.code, matches!(profile, "test" | "build")) {
                (so, se, truncated, lossy, redactions) = (note, String::new(), false, false, 0);
                repeat_note = true;
            }
        }
        // A cut or a digest that dropped content must never lose facts for good: the agent can grep the full text.
        if truncated || lossy {
            spool = compact::spool(&original.0, &original.1);
        }
    } else {
        // "Full" is still bounded by what the client accepts (the same limit `fs read` works to). The
        // end is kept (that is where a failure is), the whole text goes to a file.
        let (cap_so, cap_se) = stream_caps(so.len(), se.len());
        if so.len() > cap_so || se.len() > cap_se {
            spool = compact::spool(&so, &se);
            truncated |= cap_text(&mut so, cap_so);
            truncated |= cap_text(&mut se, cap_se);
        }
    }

    // The prefix and the cwd note are about this call, not the command: history records the text without them.
    let mut text = String::new();
    if let Some(w) = &guard_warning {
        text.push_str(&format!("[qx guard] warning: {w}\n"));
    }
    // Success is the common case and is already in structuredContent: spend tokens only on failure.
    if outcome.code != 0 {
        text.push_str(&format!("exit_code: {}\n", outcome.code));
    }
    if outcome.timed_out {
        text.push_str("timed_out: true\n");
    }
    if !so.is_empty() {
        // The lone-stdout header says nothing; it only separates streams when stderr is shown too.
        if !se.is_empty() {
            text.push_str("[stdout]\n");
        }
        text.push_str(&so);
        if !so.ends_with('\n') {
            text.push('\n');
        }
    }
    if !se.is_empty() {
        text.push_str("[stderr]\n");
        text.push_str(&se);
        if !se.ends_with('\n') {
            text.push('\n');
        }
    }
    if so.is_empty() && se.is_empty() {
        text.push_str("(no output)\n");
    }
    // A repeat note says nothing a later replay could show, so only a real reply is remembered.
    if let Some((dir, cmd, fp)) = ctx.history.as_ref().filter(|_| !outcome.timed_out && !repeat_note) {
        let ms = outcome.elapsed.as_millis() as u64;
        crate::history::record_output(dir, cmd, outcome.code, ms, &so, &text, fp.clone());
    }
    text.insert_str(0, &format!("{prefix}{}", ctx.cwd_note.as_deref().unwrap_or("")));
    // First, so a reader knows the text below is not all of it, and still when a client cuts the reply.
    if let Some(p) = &spool {
        text.insert_str(0, &format!("[qx] full output: {}\n", p.display()));
    } else if (truncated || lossy) && !full {
        text.insert_str(0, "[qx] output was cut and could not be saved; re-run with mode:\"full\" for all of it\n");
    }
    if redactions > 0 {
        text.push_str(&format!("[qx] redacted {redactions} secret(s)\n"));
    }
    text.push_str(&near);
    if let Some(hint) = &ctx.repeat_hint {
        text.push_str(hint);
    }
    let mut meta = json!({
        "source": source,
        "exit_code": outcome.code,
        "duration_ms": outcome.elapsed.as_millis() as u64,
    });
    // Only the full structured copy carries the streams (`message` strips them for `Meta` and drops
    // the lot for `Off`), so only then are they moved in rather than copied for nothing.
    if matches!(client::current().spec().structured, Structured::Full) {
        meta["stdout"] = Value::String(so);
        if !se.is_empty() {
            meta["stderr"] = Value::String(se);
        }
    }
    // A key left out means its default (false, 0, "", null): constants cost tokens on every call.
    for (key, value, present) in [
        ("timed_out", json!(true), outcome.timed_out),
        ("truncated", json!(true), truncated),
        ("full_output", json!(spool.as_ref().map(|p| p.display().to_string())), spool.is_some()),
        ("redactions", json!(redactions), redactions > 0),
        ("profile", json!(profile), !profile.is_empty()),
        ("omitted_lines", json!(omitted), omitted > 0),
        ("guard_warning", json!(guard_warning), guard_warning.is_some()),
    ] {
        if present {
            meta[key] = value;
        }
    }
    // A command that ran is not a tool fault: a failing test or an empty `grep` is a result the model
    // reads (dsh turns `isError` into a thrown error, which sends the model looking for a fallback).
    let fault = outcome.timed_out || (outcome.code != 0 && client::exit_is_error());
    Reply {
        text,
        structured: meta,
        is_error: fault,
        // `busy`: the command never got a process slot, so there is no exit code of its own.
        exit: (source != "busy").then_some(outcome.code),
        timed_out: outcome.timed_out,
        raw,
        ..Reply::default()
    }
}

/// Room in a reply for the prefix, section headers and notes around the two output streams.
pub(super) const REPLY_FRAME_BYTES: usize = 1_500;

/// How many bytes stdout and stderr may each keep so both together stay under the client's reply
/// limit (`fsops::CLIENT_REPLY_BYTES`). A short stream leaves its room to the other one. A client that
/// also gets the text in `structuredContent` sees it twice, so it gets half.
fn stream_caps(stdout: usize, stderr: usize) -> (usize, usize) {
    let mut room = crate::fsops::CLIENT_REPLY_BYTES - REPLY_FRAME_BYTES;
    if matches!(client::current().spec().structured, Structured::Full) {
        room /= 2;
    }
    let half = room / 2;
    if stdout <= half {
        (stdout, room - stdout)
    } else if stderr <= half {
        (room - stderr, stderr)
    } else {
        (half, half)
    }
}

/// Keep the first fifth and the last four fifths of `s` within `max` bytes. True when it cut.
pub(super) fn cap_text(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let head_len = max / 5;
    let h = floor_boundary(s, head_len);
    let mut t = s.len() - (max - head_len);
    while !s.is_char_boundary(t) {
        t += 1;
    }
    let cut = t - h;
    *s = format!("{}\n[qx] ... {cut} bytes omitted ...\n{}", &s[..h], &s[t..]);
    true
}
