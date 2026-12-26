//! Build and test output: which lines report a failure and which are routine, and the digest that keeps them.

use super::pytest::fold_pytest;
use super::rustc::{fold_cargo_test, fold_rustc};

fn fail_line(t: &str, build: bool) -> bool {
    if build {
        return t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("error"))
            || t.contains(": error")
            || t.starts_with("Error:")
            || t.starts_with("npm ERR!")
            || t.contains("error TS")
            || t.starts_with("FAILED")
            || t.starts_with("FAIL ")
            || t.starts_with("Build failed")
            || t.starts_with("Failed to compile")
            || t.starts_with("The following tests FAILED");
    }
    t.starts_with("FAILED")
        || t.starts_with("FAIL ")
        || t.starts_with("FAIL\t")
        || t == "FAIL"
        || t.starts_with("FAIL:")
        // node:test `✖ name`, dotnet `Failed Name [3 ms]`, maven `[ERROR] ...`, mocha `1) name`
        || t.starts_with('\u{2716}')
        || t.starts_with("Failed ")
        || t.starts_with("[ERROR]")
        || mocha_item(t)
        || t.starts_with("ERROR:")
        || t.starts_with("ERROR ")
        || t.starts_with("Jest: ")
        || t.starts_with("---- ")
        || t.starts_with("● ")
        || t.starts_with('✕')
        || t.starts_with('×')
        || t.starts_with("--- FAIL:")
        || t.starts_with("panic:")
        || t.starts_with("thread '")
        || t.contains("panicked at")
        || t.starts_with("AssertionError")
        || t.starts_with("assertion")
        || t.contains("assertion failed")
        || t.starts_with("E   ")
        || t.contains("Error:")
        || t.starts_with("error:")
        || t.starts_with("error[")
        || t.starts_with("The following tests FAILED")
        || t.starts_with("test failed")
        || t.starts_with("not ok")
}

/// `test_x.py:14: ` / `pkg/mod.py:13: ZeroDivisionError` (unindented, so the
/// indented warnings-summary paths do not match).
pub(super) fn pytest_frame(t: &str) -> bool {
    if t.starts_with(char::is_whitespace) {
        return false;
    }
    let Some(p) = t.find(".py:") else {
        return false;
    };
    let rest = &t[p + 4..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && rest.as_bytes().get(digits) == Some(&b':')
}

/// `____ test_name ____` heading that opens each failure block.
pub(super) fn pytest_heading(t: &str) -> bool {
    t.starts_with("___") && t.ends_with("___") && t.trim_matches('_').trim().len() > 1
}

/// `go test -v` per-test chatter (`=== RUN   TestX`), not a pytest/jest banner.
fn go_run_marker(t: &str) -> bool {
    ["=== RUN", "=== PAUSE", "=== CONT", "=== NAME"].iter().any(|p| t.starts_with(p))
}

/// `go test -v` logs a failing test's messages between its `=== RUN` and `--- FAIL:`
/// lines, so they sit before the failure line the forward scan starts from.
fn go_detail(lines: &[&str], at: usize, header: &str, keep: &mut [bool]) {
    let name = header.split_whitespace().next().unwrap_or("");
    let Some(run) = (0..at).rev().take(400).find(|&k| {
        lines[k].trim().strip_prefix("=== RUN").is_some_and(|n| n.trim() == name)
    }) else {
        return;
    };
    let msgs = (run + 1..at).filter(|&k| {
        let t = lines[k].trim();
        !t.is_empty() && !t.starts_with("=== ") && !t.starts_with("--- ")
    });
    for k in msgs.take(18) {
        keep[k] = true;
    }
}

/// mocha's numbered failure list: `1) Suite name`.
fn mocha_item(t: &str) -> bool {
    let n = t.bytes().take_while(u8::is_ascii_digit).count();
    n > 0 && t[n..].starts_with(") ")
}

/// mocha's `1 passing (5ms)` / `2 failing` counts.
fn mocha_count(t: &str) -> bool {
    let mut w = t.split_whitespace();
    w.next().is_some_and(|n| n.parse::<u64>().is_ok()) && w.next().is_some_and(|k| matches!(k, "passing" | "failing" | "pending"))
}

pub(super) fn summary_line(t: &str) -> bool {
    t.starts_with("test result:")
        || mocha_count(t)
        // dotnet `Failed!  - Failed: 1, Passed: 1 ...`; node:test `ℹ tests 3` / `ℹ pass 1` / `ℹ fail 2`
        || t.starts_with("Failed!")
        || t.starts_with("Passed!")
        || t.strip_prefix('\u{2139}').is_some_and(|r| {
            let r = r.trim_start();
            r.starts_with("tests ") || r.starts_with("pass ") || r.starts_with("fail ")
        })
        || t.starts_with("Tests:")
        || t.starts_with("Test Suites:")
        || t.starts_with("Snapshots:")
        || (t.starts_with("=== ") && !go_run_marker(t))
        // pytest's closing `===== 1 failed, 2 passed in 0.4s =====`
        || (t.starts_with("===") && ["passed", "failed", "error", "skipped", "no tests ran"].iter().any(|k| t.contains(k)))
        // vitest: `Test Files  1 failed | 2 passed (3)` / `     Tests  1 failed | 4 passed (5)`
        || t.starts_with("Test Files ")
        || t.strip_prefix("Tests ").is_some_and(|r| r.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        || t.starts_with("ok  ")
        || t.starts_with("failures:")
        || t.starts_with("error: test failed")
        // `Finished` is routine: `diagnostic` keeps it only when nothing else survives.
        || t.starts_with("Compiled ")
        || t.starts_with("built in")
        || t.starts_with("Build complete")
        || t.starts_with("Build succeeded")
        || t.starts_with("added ")
        || t.starts_with("removed ")
        || t.starts_with("changed ")
        || t.starts_with("up to date")
        || t.starts_with("Successfully installed")
        || t.starts_with("audited ")
        || t.starts_with("Installed ")
        || t.starts_with("Done in")
        || t.starts_with("Packages:")
        || t.contains("vulnerabilit")
}

/// MSBuild's `    1 Warning(s)` / `    2 Error(s)` with a count above zero.
fn nonzero_tally(t: &str) -> bool {
    (t.ends_with(" Warning(s)") || t.ends_with(" Error(s)"))
        && t.split_whitespace().next().is_some_and(|n| n.parse::<u64>().is_ok_and(|n| n > 0))
}

/// Progress of a quiet run: pytest's and `cargo test -q`'s dots, the latter with ` 87/433` at the end of a row.
fn progress_row(t: &str) -> bool {
    let count = |n: &str| n.split_once('/').is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok());
    let row = t.rsplit_once(' ').filter(|(_, n)| count(n)).map_or(t, |(row, _)| row);
    row.chars().all(|c| matches!(c, '.' | 's' | 'x' | 'S' | 'X')) || (row.contains('.') && row.chars().all(|c| matches!(c, '.' | 'i')))
}

/// Progress and bookkeeping a green test or build run prints: dropping it loses nothing.
pub(crate) fn routine_line(line: &str) -> bool {
    // cargo right-aligns these; at the start of a line they are a script's own words.
    const CARGO: &[&str] = &[
        "Compiling ", "Checking ", "Finished ", "Running ", "Fresh ", "Downloaded ", "Updating ", "Locking ", "Adding ",
        "Blocking ", "Installing ", "Installed ", "Replacing ", "Replaced ", "Doc-tests ",
    ];
    const STARTS: &[&str] = &[
        "Downloading ", "Installing collected packages",
        "running ", "collecting ", "collected ", "platform ", "rootdir:", "cachedir:", "plugins:", "configfile:", "asyncio: mode=",
        "Collecting ", "Using cached ", "Requirement already satisfied", "Building wheel", "Created wheel",
        "Stored in directory", "Preparing metadata", "Getting requirements", "Determining projects to restore",
        "All projects are up-to-date", "Restored ", "Time Elapsed", "Ran all test suites", "Test Suites:", "Tests:", "Tests  ",
        "Snapshots:", "Time:", "Duration", "Test Files", "Start at", "RUN ", "PASS ", "ok ", "--- PASS", "=== RUN",
        "=== PAUSE", "=== CONT", "npm warn deprecated", "up to date", "added ", "removed ", "changed ", "audited ",
        "found 0 vulnerabilities", "To address", "npm audit", "Run `npm audit", "npm fund", "run `npm fund`",
        "Build succeeded", "0 Warning(s)", "0 Error(s)", "\u{2713}", "\u{221a}", "\u{2714}", "\u{2139}", "Passed ",
    ];
    let t = line.trim();
    t.is_empty()
        || (t.starts_with('_') && t.chars().all(|c| c == '_'))
        || progress_row(t)
        || t.ends_with("%]") // pytest's `file.py .... [ 50%]`
        || (t.starts_with("test") && t.ends_with(" ok"))
        // cargo counts these in its result line; one that names why (`ignored, needs network`) stays.
        || (t.starts_with("test ") && t.ends_with(" ... ignored"))
        || t.ends_with(" PASSED")
        || t == "PASSED"
        || t.ends_with("packages are looking for funding")
        || t.starts_with('=')
        || (t.starts_with('-') && t.chars().all(|c| c == '-'))
        // `dotnet build`'s `App -> bin\App.dll`; any other arrow may be a result (`answer -> 42`).
        || t.split_once(" -> ").is_some_and(|(_, out)| out.ends_with(".dll") || out.ends_with(".exe"))
        || STARTS.iter().any(|p| t.starts_with(p))
        || (line.starts_with(' ') && CARGO.iter().any(|p| t.starts_with(p)))
}

fn failure_word(t: &str) -> bool {
    let t = t.to_ascii_lowercase();
    // `fail` only opens a word, so a file named test_fail.py is not a failure.
    ["error", "panic", "exception", "fatal"].iter().any(|w| t.contains(w)) || t.split_whitespace().any(|w| w.starts_with("fail"))
}

/// Remove the indent shared by a run of `>`/`E` lines so `>       assert` reads `> assert`, keeping each
/// line's indent relative to the others (pytest's diffs depend on it). A bare `E` (a blank line of the
/// message) has no indent to share and prints as `E`.
pub(super) fn dedent_run(lines: &[&str], run: &mut Vec<usize>, over: &mut [Option<String>]) {
    let gap = |l: &str| l[1..].len() - l[1..].trim_start_matches(' ').len();
    let min = run.iter().map(|&i| lines[i].trim_end()).filter(|l| l.len() > 1).map(gap).min();
    if let Some(m) = min.filter(|&m| m > 1) {
        for &i in run.iter() {
            let l = lines[i].trim_end();
            over[i] = Some(if l.len() > 1 {
                format!("{}{}{}", &l[..1], " ".repeat(gap(l) - m + 1), l[1..].trim_start_matches(' '))
            } else {
                l.to_string()
            });
        }
    }
    run.clear();
}

pub(super) fn diagnostic(text: &str, code: i32, build: bool) -> Option<(String, usize, bool)> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return None;
    }
    let mut keep = vec![false; lines.len()];
    // Lines that only repeat or decorate something kept (see `fold_*`): dropping them is not a loss.
    let mut noise = vec![false; lines.len()];
    let mut over: Vec<Option<String>> = vec![None; lines.len()];
    fold_rustc(&lines, &mut keep, &mut noise, &mut over);
    fold_cargo_test(&lines, &mut noise);
    fold_pytest(&lines, &mut keep, &mut noise, &mut over);
    // rustc's closing hints repeat the E-codes already on the `error[E....]` headers.
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.starts_with("Some errors have detailed explanations:")
            || t.starts_with("For more information about an error, try `rustc --explain")
            || t.starts_with("For more information about this error, try `rustc --explain")
        {
            noise[i] = true;
        }
    }
    let mut hits = 0usize;
    let mut i = 0usize;
    let mut deprecated: Vec<&str> = Vec::new();

    while i < lines.len() {
        let t = lines[i].trim();
        if fail_line(t, build) {
            hits += 1;
            keep[i] = true;
            if let Some(h) = t.strip_prefix("--- FAIL: ") {
                go_detail(&lines, i, h, &mut keep);
            }
            let mut j = i + 1;
            let mut n = 0usize;
            // Jest and vitest put a blank line between the message, Expected/Received, the code frame
            // and the location; test blocks step over a single blank, build blocks end at it.
            let cap = if build { 18 } else { 30 };
            while j < lines.len() && n < cap {
                let u = lines[j].trim();
                if u.is_empty() {
                    if build || lines.get(j + 1).is_none_or(|v| v.trim().is_empty()) {
                        break;
                    }
                    j += 1;
                    continue;
                }
                if (fail_line(u, build) && j > i + 1) || (!build && (summary_line(u) || u.starts_with("⎯⎯"))) {
                    break;
                }
                keep[j] = true;
                j += 1;
                n += 1;
            }
            i = j;
            continue;
        }
        if t == "failures:" {
            // cargo lists the failed test names indented under this heading.
            let mut k = i + 1;
            while k < lines.len() && k - i <= 80 && lines[k].starts_with("    ") && !lines[k].trim().is_empty() {
                keep[k] = true;
                k += 1;
            }
        }
        if let Some(pkg) = t.strip_prefix("npm warn deprecated ") {
            // The package is the signal; npm's reason text is the noise.
            deprecated.push(pkg.split(": ").next().unwrap_or(pkg));
        } else if t.starts_with("npm warn ") {
            keep[i] = true; // EBADENGINE, peer conflicts: not noise
        }
        if t.starts_with("WARNING in ") {
            // webpack: the block under the heading says what and where.
            let end = (i + 1..lines.len().min(i + 12)).find(|&k| lines[k].trim().is_empty()).unwrap_or(lines.len().min(i + 12));
            keep[i..end].iter_mut().for_each(|k| *k = true);
        }
        // pip's WARNING carries things like "script not on PATH".
        if summary_line(t)
            || t.starts_with("warning:")
            || t.starts_with("WARNING: ")
            || t.starts_with("--> ")
            // located warnings: MSBuild/MSVC `file(3,13): warning CS0168`, gcc/clang `a.c:3:5: warning:`
            || (build && (t.contains("): warning ") || t.contains(": warning:") || t.contains(": warning ")))
            || nonzero_tally(t)
        {
            keep[i] = true;
        }
        i += 1;
    }

    if hits == 0 && code != 0 {
        // Unknown failure shape: let generic compaction rescue it instead.
        return None;
    }

    // A bare pytest `E   ` block loses what an agent needs to open the right
    // place: the failing source line, each `file:line:` frame, the test name.
    if !build && lines.iter().any(|l| l.starts_with("E   ")) {
        for (i, l) in lines.iter().enumerate() {
            let t = l.trim_end();
            if pytest_frame(t) {
                keep[i] = true;
            } else if pytest_heading(t) {
                keep[i] = true;
                if over[i].is_none() {
                    over[i] = Some(format!("{}:", t.trim_matches('_').trim()));
                }
            } else if l.starts_with("E   ") && (i == 0 || !lines[i - 1].starts_with("E   ")) {
                if let Some(src) = (i.saturating_sub(2)..i).rev().find(|&k| lines[k].starts_with("> ")) {
                    keep[src] = true;
                }
            }
        }
    }
    for (k, n) in keep.iter_mut().zip(&noise) {
        *k &= !n;
    }
    // A green cargo run with nothing else to say still shows its `Finished` line.
    if !keep.iter().any(|&k| k) {
        if let Some(k) = lines.iter().rposition(|l| l.trim().starts_with("Finished ")) {
            keep[k] = true;
        }
    }

    // A red run keeps what it cannot call routine and an agent may need: a line at column 0 (a package, a
    // log line, a compiler note) or one that names a failure. Much indented detail is cut, and spooled.
    // They only fill the room the recognised lines leave, failure words first, so they never push a
    // recognised failure out of the 240-line window.
    if code != 0 {
        let mut room = 240usize.saturating_sub(keep.iter().filter(|&&k| k).count());
        for words in [true, false] {
            for (i, l) in lines.iter().enumerate() {
                let t = l.trim();
                let want = if words { failure_word(t) } else { !l.starts_with(char::is_whitespace) };
                if room > 0 && !keep[i] && !noise[i] && !routine_line(l) && want {
                    keep[i] = true;
                    room -= 1;
                }
            }
        }
    }

    let kept = keep.iter().filter(|&&k| k).count();
    if kept == 0 {
        return None;
    }
    // A short cut costs more than it saves: its note, and the call that reads the lines back.
    let cut: Vec<usize> = (0..lines.len()).filter(|&i| !keep[i] && !noise[i] && !routine_line(lines[i])).collect();
    let bytes: usize = cut.iter().map(|&i| lines[i].len()).sum();
    let mut clipped = cut.len() > 20 || bytes > 4_000 || (!cut.is_empty() && kept + cut.len() > 260);
    if !clipped {
        cut.iter().for_each(|&i| keep[i] = true);
    }
    let indices: Vec<usize> = (0..lines.len()).filter(|&i| keep[i]).collect();

    let mut out = String::new();
    // Lines the output shows, or repeats of ones it shows.
    let mut shown = vec![false; lines.len()];
    // msbuild/tsc print each located error again in their summary; the location
    // makes an exact repeat a true duplicate (rustc headers repeat without one).
    let mut seen = std::collections::HashSet::new();
    for (pos, &idx) in indices.iter().enumerate() {
        if pos >= 240 && pos + 20 < indices.len() {
            clipped = true;
            continue;
        }
        shown[idx] = true;
        let t = lines[idx].trim();
        if (t.contains("): error ") || t.contains("): warning ")) && !seen.insert(t) {
            continue;
        }
        out.push_str(over[idx].as_deref().unwrap_or(lines[idx]));
        out.push('\n');
    }
    if !deprecated.is_empty() {
        let shown = deprecated.iter().take(12).copied().collect::<Vec<_>>().join(", ");
        let more = deprecated.len().saturating_sub(12);
        out.push_str(&format!("npm deprecated: {shown}"));
        if more > 0 {
            out.push_str(&format!(" +{more} more"));
        }
        out.push('\n');
    }
    // Only lines that carry content count as omitted: blank, decoration and folded lines do not.
    let omitted = (0..lines.len()).filter(|&i| !shown[i] && !noise[i] && !routine_line(lines[i])).count();
    if clipped {
        out.push_str(&format!("[qx] {omitted} diagnostic lines omitted\n"));
    }
    Some((out, omitted, clipped))
}
