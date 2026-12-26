use super::*;
use super::files::*;
use super::ls::*;
use super::powershell::*;
use super::text::*;
use std::time::{SystemTime, UNIX_EPOCH};

mod dispatch;
mod files;
mod gnu_regex;
mod grep;
mod ls;
mod powershell;
mod sed;
mod text;

fn tmp(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "qx-builtin-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("qx-bi-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn set_readonly(p: &Path) {
    let mut perms = fs::metadata(p).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(p, perms).unwrap();
}

fn run(name: &str, args: &[&str], cwd: &Path) -> Option<Outcome> {
    let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    try_exec(name, &a, Some(cwd), &[])
}

/// CI sets QX_REQUIRE_ORACLE=1: there a missing oracle is a failure, not a silent pass.
fn oracle_missing(why: &str) {
    assert!(std::env::var("QX_REQUIRE_ORACLE").ok().as_deref() != Some("1"), "oracle required: {why}");
    eprintln!("skipped: {why}");
}

/// The built-in and Git's own tool print the same for each case.
fn same_as_real(d: &Path, cases: &[(&str, &[&str])]) {
    for (name, args) in cases {
        let Some(exe) = crate::resolve::git_coreutil(name) else { return oracle_missing("no real tool") };
        let mine = run(name, args, d).expect("built-in declined");
        let Some((code, theirs, why)) = real_tool_run(&exe.to_string_lossy(), args, d) else { return };
        assert_eq!((mine.code, mine.stdout), (code, theirs), "{name} {args:?} (real said {why:?})");
    }
}

/// Git's grep is an msys binary, and under four real-time scanners it sometimes fails to
/// start at all (`NtCreateDirectoryObject ... 0xC0000022`). Retry with a short backoff,
/// then report the oracle as unavailable rather than blaming the built-in for it.
fn real_tool_run(exe: &str, args: &[&str], cwd: &Path) -> Option<(i32, String, String)> {
    let mut last = (0, String::new(), String::new());
    for attempt in 0..3 {
        let out = std::process::Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("real tool");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let flake = stdout.is_empty()
            && ["fatal error", "ntcreatedirectoryobject", "msys"]
                .iter()
                .any(|m| stderr.to_ascii_lowercase().contains(m));
        last = (out.status.code().unwrap_or(-1), stdout, stderr);
        if !flake {
            return Some(last);
        }
        std::thread::sleep(std::time::Duration::from_millis(50 * (attempt + 1) as u64));
    }
    oracle_missing(&format!("the real tool could not start here ({})", last.2.trim()));
    None
}
