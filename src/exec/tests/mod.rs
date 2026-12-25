use super::*;
use super::capture::*;
use super::command::*;
use super::env::*;
use super::python_stub::*;
use super::quote::*;
use super::run::*;
use crate::resolve::Target;
use crate::resolve;
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::sync::mpsc;

mod capture;
mod command;
mod env;
mod line;
mod orphaned_pipes;
mod pick;
mod python_stub;
mod quote;
mod run;
mod standard_handles;
mod warm_powershell;

/// Starting a process can take over half a minute while several suites start programs at once (std
/// creates them one at a time), so a limit that must not fire on a call that starts one is this long.
const STARTS: Duration = Duration::from_secs(300);

/// A child that keeps the pipes it inherits open until this is dropped (or `STARTS` passes), for
/// "the call did not wait for it". `line` starts it in the background from cmd.
struct Holder {
    base: PathBuf,
    line: String,
}

impl Holder {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!("qx-hold-{tag}-{}", std::process::id()));
        for ext in ["up", "gone"] {
            let _ = std::fs::remove_file(base.with_extension(ext));
        }
        std::fs::write(base.with_extension("flag"), "").unwrap();
        let script = "import os, time\nhere = os.path.splitext(os.path.abspath(__file__))[0]\nopen(here + '.up', 'w').close()\n\
                      end = time.time() + 300\nwhile os.path.exists(here + '.flag'):\n    if time.time() > end:\n        \
                      open(here + '.gone', 'w').close()\n        break\n    time.sleep(0.05)\n";
        std::fs::write(base.with_extension("py"), script).unwrap();
        let line = format!("start /b python \"{}\"", base.with_extension("py").display());
        Holder { base, line }
    }

    /// It ran, and the call came back while it was still there.
    fn assert_not_waited_for(&self) {
        let t = Instant::now();
        while !self.base.with_extension("up").exists() {
            assert!(t.elapsed() < STARTS, "the background child never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!self.base.with_extension("gone").exists(), "the call waited for the background child to end");
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        for ext in ["flag", "up", "gone", "py"] {
            let _ = std::fs::remove_file(self.base.with_extension(ext));
        }
    }
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("qx-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
