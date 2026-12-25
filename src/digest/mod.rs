//! Command-aware digests: keep the lines the agent needs, drop the ceremony.
//!
//! This runs before generic compaction. It only fires for known output shapes
//! (git status/diff, tests, builds, grep, JSON) and returns `None` whenever the
//! shape is unclear or the saving is small, so the existing error-aware
//! compaction remains the safety net.

mod diagnostic;
mod diff;
mod git;
mod json;
mod label;
mod paths;
mod pytest;
mod rustc;
mod search;
mod traceback;
#[cfg(test)]
mod tests;

use crate::compact;
use diagnostic::diagnostic;
use diff::{DIFF_WHOLE, git_diff, trim_diff_headers};
use git::{git_log, git_stat, git_status, git_status_short};
use json::json_min;
use label::{core_label, git_sub, is_build, is_diff, is_git_log, is_git_stat, is_git_status, is_git_status_short, is_pathlist, is_runtime, is_search, is_test};
use paths::paths;
use search::{grep, search_names};
use traceback::runtime_digest;
#[cfg(test)]
pub(crate) use diagnostic::routine_line;
pub use paths::shorten_paths;

pub struct Digest {
    pub stdout: String,
    pub stderr: String,
    pub profile: &'static str,
    pub omitted: usize,
    /// True only when useful lines were capped, not when noise was dropped.
    pub clipped: bool,
    /// The command exited 0.
    pub passed: bool,
}

impl Digest {
    /// Whether the full text is worth keeping on disk: useful lines were capped, or lines were left
    /// out of a profile that does more than drop hints (`git status`) or regroup (`paths`). A green
    /// test or build run only loses its `... ok` / `Compiling` lines, which are noise, so it is spooled
    /// only when clipped.
    pub fn lossy(&self) -> bool {
        self.clipped
            || (self.omitted > 0
                && !matches!(self.profile, "git-status" | "paths")
                && !(self.passed && matches!(self.profile, "test" | "build")))
    }
}

/// Line budget `(max, head, tail)` for the plain compaction of a command that `digest` declined: a diff that
/// fits `DIFF_WHOLE` must not be cut at the usual 200 lines, or its middle files vanish.
pub fn plain_budget(label: &str, usual: (usize, usize, usize)) -> (usize, usize, usize) {
    if is_diff(&core_label(&label.to_ascii_lowercase())) {
        (DIFF_WHOLE.max(usual.0), DIFF_WHOLE * 2 / 5, DIFF_WHOLE * 3 / 10)
    } else {
        usual
    }
}

/// What no reader needs, dropped before a digest or a cut looks at the text. One function for every place that
/// shows output, so that they all drop the same.
pub fn drop_noise(label: &str, stdout: &mut String, stderr: &mut String) {
    compact::drop_build_noise(stdout);
    compact::drop_build_noise(stderr);
    drop_git_eol_warnings(label, stderr);
}

/// Git's Windows line-ending warnings are noise, not content.
pub fn drop_git_eol_warnings(label: &str, stderr: &mut String) {
    if git_sub(&core_label(&label.to_ascii_lowercase())).is_some() && stderr.lines().any(eol_warning) {
        *stderr = stderr.lines().filter(|l| !eol_warning(l)).fold(String::new(), |mut s, l| {
            s.push_str(l);
            s.push('\n');
            s
        });
    }
}

/// git >= 2.37: `warning: in the working copy of 'X', LF will be replaced by CRLF the next time Git
/// touches it`; older: `warning: LF will be replaced by CRLF in X.` plus an explanatory line.
fn eol_warning(l: &str) -> bool {
    (l.starts_with("warning: in the working copy of '")
        && (l.contains(", LF will be replaced by CRLF the next time Git touches it")
            || l.contains(", CRLF will be replaced by LF the next time Git touches it")))
        || l.starts_with("warning: LF will be replaced by CRLF in ")
        || l.starts_with("warning: CRLF will be replaced by LF in ")
        || l.starts_with("The file will have its original line endings in your working directory")
}

/// The command line the digest classifies. Plain words stop after four args (long paths and
/// test names would only confuse the classifier), but every `-flag` counts: `-- --nocapture`
/// and `-s` ask for the output itself.
pub fn run_label(program: Option<&str>, args: &[String], cmdline: Option<&str>) -> String {
    let Some(p) = program else {
        return cmdline.unwrap_or("").to_string();
    };
    let base = p.rsplit(['\\', '/']).next().unwrap_or(p);
    let base = base.len().checked_sub(4).filter(|&i| base.is_char_boundary(i) && base[i..].eq_ignore_ascii_case(".exe")).map_or(base, |i| &base[..i]);
    let mut l = base.to_string();
    for (i, a) in args.iter().enumerate() {
        if !(a.starts_with('-') || (i < 4 && l.len() <= 80)) {
            continue;
        }
        if l.len() >= 400 {
            break;
        }
        l.push(' ');
        l.push_str(a);
    }
    l
}

pub fn digest(label: &str, stdout: &str, stderr: &str, code: i32) -> Option<Digest> {
    let l = core_label(&label.to_ascii_lowercase());
    // Progress bars redrawn with `\r` (tqdm, curl, downloaders) reach the digests as their last frame.
    let ((so, sd), (se, ed)) = (compact::settle_frames(stdout), compact::settle_frames(stderr));
    let (stdout, stderr) = (&*so, &*se);
    // `None` stderr: the digest leaves it alone, so it is shown compacted. Tests and builds merge it.
    let (profile, out, err, omitted, clipped) = if is_git_status_short(&l) {
        let (o, n) = git_status_short(stdout)?;
        ("git-status", o, None, n, false)
    } else if is_git_status(&l) {
        let (o, n) = git_status(stdout)?;
        ("git-status", o, None, n, false)
    } else if is_git_log(&l) {
        let (o, n) = git_log(stdout)?;
        ("git-log", o, None, n, false)
    } else if is_git_stat(&l) {
        let (o, n) = git_stat(stdout)?;
        ("git-stat", o, None, n, false)
    } else if is_diff(&l) {
        // A diff that fits is shown with every hunk header, context, `+` and `-` line: without them the
        // hunk offsets no longer match what is shown. Only its file headers fold, which loses nothing,
        // so it skips the saving gate below; only a minified line past the per-line cap is cut (and
        // spooled). Only a long diff is condensed.
        if stdout.lines().count() <= DIFF_WHOLE {
            let (trimmed, folded) = trim_diff_headers(stdout)?;
            let (o, cut_o) = bound(trimmed, DIFF_WHOLE);
            let (err, cut) = keep_stderr(stderr);
            return Some(Digest { stdout: o, stderr: err, profile: "git-diff", omitted: 0, clipped: sd || ed || cut || cut_o || folded, passed: code == 0 });
        }
        let (o, n, c) = git_diff(stdout)?;
        ("git-diff", o, None, n, c)
    } else if is_pathlist(&l) {
        // Searches and listings first: `rg -n jest` is a search, whatever word it searches for.
        // Sorted output (`rg --files --sort modified`, `dir /b /o:d`, a pipe into `sort`): the order is the answer.
        let sorted = label.contains('|') || l.split_whitespace().any(|w| w.starts_with("--sort") || w.starts_with("/o"));
        let (o, n) = paths(stdout, !sorted)?;
        ("paths", o, None, n, false)
    } else if is_search(&l) {
        let (o, n, c) = grep(stdout, &search_names(&core_label(label)))?;
        ("search", o, None, n, c)
    } else if is_test(&l) {
        if verbatim(&l) {
            return None;
        }
        let merged = merge(stdout, stderr);
        let (o, n, c) = diagnostic(&merged, code, false)?;
        ("test", o, Some(String::new()), n, c)
    } else if is_build(&l) {
        if verbatim(&l) {
            return None;
        }
        let merged = merge(stdout, stderr);
        let (o, n, c) = diagnostic(&merged, code, true)?;
        ("build", o, Some(String::new()), n, c)
    } else if is_runtime(&l) {
        let (o, e, n, c) = runtime_digest(stdout, stderr, code)?;
        ("traceback", o, Some(e), n, c)
    } else if let Some((o, n)) = json_min(&l, stdout) {
        ("json", o, None, n, false)
    } else {
        return None;
    };
    let (err, clipped) = match err {
        Some(e) => (e, clipped),
        None => {
            let (e, cut) = keep_stderr(stderr);
            (e, clipped || cut)
        }
    };
    // A digest is still a reply: a 5000-commit log or a 1 MB JSON line is held to a budget, and
    // anything cut makes it lossy, so the full text is spooled.
    let (out, cut) = bound(out, if profile == "git-diff" { 1500 } else { 400 });
    let clipped = clipped || cut;

    let before = stdout.len() + stderr.len();
    let after = out.len() + err.len();
    // A long test or build log with little to drop stays here: plain compaction would cut its middle.
    let long = matches!(profile, "test" | "build") && stdout.lines().count().max(stderr.lines().count()) > 120;
    if before == 0 || after == 0 || (!long && after.saturating_mul(10) >= before.saturating_mul(9)) {
        return None;
    }
    Some(Digest {
        stdout: out,
        stderr: err,
        profile,
        omitted,
        clipped: clipped || sd || ed,
        passed: code == 0,
    })
}

/// Lines past `cap`, or one longer than a line may be, go through compaction; the flag says
/// something was cut.
fn bound(text: String, cap: usize) -> (String, bool) {
    if text.lines().count() <= cap && !text.lines().any(|l| l.len() > compact::MAX_LINE_CHARS) {
        return (text, false);
    }
    compact::compact(&text, cap, cap * 2 / 5, cap * 3 / 10)
}

/// The caller asked for the output itself: `--nocapture` and `-s` print what the tests print, and
/// `--json` output is for a parser. A passing run's summary-only digest would drop all of it.
fn verbatim(l: &str) -> bool {
    let machine = |w: &str| w.starts_with('-') && ["json", "junit", "tap", "xml"].iter().any(|k| w.contains(k));
    let shows = |w: &str| {
        matches!(
            w,
            "--nocapture" | "--no-capture" | "-s" | "--show-output" | "-v" | "-vv" | "-vvv" | "--verbose" | "--capture=no" | "--capture=tee-sys"
        ) || w.starts_with("--verbose=")
            || w == "--reporter=verbose"
            // `-sv`, `-xvs`: a cluster of short flags that holds -s or -v (not -k/-m/-p/-r, which take a value).
            || (w.len() > 2
                && w.starts_with('-')
                && !w.starts_with("--")
                && w[1..].bytes().all(|c| c.is_ascii_alphabetic())
                && !matches!(w.as_bytes()[1], b'k' | b'm' | b'p' | b'r')
                && w[1..].contains(['s', 'v']))
    };
    let w: Vec<&str> = l.split_whitespace().collect();
    // A failing run that asked for its output (`--nocapture`, `-v`) wants the prints most of all.
    w.iter().any(|x| machine(x))
        || w.iter().any(|x| shows(x))
        || w.windows(2).any(|p| p[0] == "--reporter" && p[1] == "verbose")
}

fn merge(stdout: &str, stderr: &str) -> String {
    if stderr.trim().is_empty() {
        return stdout.to_string();
    }
    if stdout.trim().is_empty() {
        return stderr.to_string();
    }
    let mut s = String::with_capacity(stdout.len() + stderr.len() + 1);
    s.push_str(stdout);
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s.push_str(stderr);
    s
}

/// Compacted stderr and whether lines were cut: a cut must reach `clipped`, or the full text is
/// never spooled and the cut lines are gone for good.
fn keep_stderr(stderr: &str) -> (String, bool) {
    if stderr.trim().is_empty() {
        return (String::new(), false);
    }
    compact::compact(stderr, 120, 50, 40)
}
