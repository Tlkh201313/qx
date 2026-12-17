//! `qx setup cargo`: faster local Rust builds on Windows, written into cargo's own user config.
//!
//! Cargo fingerprints the linker and the debug level: changing either rebuilds every crate in the
//! target dir. A per-call env from qx would thrash against rust-analyzer and terminal builds that
//! share the dir, so the settings live in `$CARGO_HOME/config.toml`, which all of them read, inside
//! one marked block that `--remove` takes out again.

use super::{Action, Change, Edit};
use crate::client::Client;
use std::path::Path;

/// The first line of the block; an older block is any line that starts with `MARK`.
const BEGIN: &str = "# >>> qx setup cargo: rust-lld and line tables only, for faster local builds (qx setup cargo --remove)";
const MARK: &str = "# >>> qx setup cargo";
const END: &str = "# <<< qx setup cargo";

/// `qx setup cargo [--remove] [--dry-run]`.
pub fn run(args: &[String]) -> i32 {
    let mut action = Action::Install;
    let mut dry = false;
    for arg in args {
        match arg.as_str() {
            "cargo" => {}
            "--remove" => action = Action::Remove,
            "--dry-run" => dry = true,
            other => {
                eprintln!("qx setup cargo: {other} does not go with cargo: qx setup cargo [--remove] [--dry-run]");
                return 2;
            }
        }
    }
    if !cfg!(windows) {
        eprintln!("qx setup cargo: only for Windows MSVC toolchains");
        return 2;
    }
    let arch = match std::env::consts::ARCH {
        "x86" => "i686",
        arch => arch,
    };
    let triple = format!("{arch}-pc-windows-msvc");
    let Some(home) = crate::resolve::cargo_home() else {
        eprintln!("qx setup cargo: no cargo home (set CARGO_HOME or USERPROFILE)");
        return 2;
    };
    if action == Action::Install {
        // Cargo reads `config` and ignores `config.toml` when both exist: a block beside it would do nothing.
        let legacy = home.join("config");
        if legacy.is_file() {
            println!("cargo: refused: cargo reads {}; add these lines to it yourself:\n{}", legacy.display(), settings(&triple, "\n"));
            return 1;
        }
        if let Err(e) = rust_lld(&triple) {
            println!("cargo: refused: {e}");
            return 1;
        }
    }
    let file = home.join("config.toml");
    let current = match super::read_optional(&file) {
        Ok(text) => text,
        Err(e) => {
            println!("cargo: refused: {e}");
            return 1;
        }
    };
    let change = Change { client: Client::Generic, file, edit: edit(current.as_deref(), &triple, action) };
    let shown = change.file.display();
    match &change.edit {
        Edit::Unchanged => println!("cargo: unchanged ({shown})"),
        Edit::Refuse(reason) => {
            println!("cargo: refused: {reason}");
            return 1;
        }
        Edit::Changed(_) if dry => println!("cargo: would update {shown}"),
        // The file held only the block: it goes, and no backup of qx's own lines is left behind.
        Edit::Changed(text) if text.is_empty() && !is_link(&change.file) => match std::fs::remove_file(&change.file) {
            Ok(()) => println!("cargo: removed {shown}"),
            Err(e) => {
                println!("cargo: cannot remove {shown}: {e}");
                return 1;
            }
        },
        Edit::Changed(_) => match super::apply(&change) {
            Ok(()) if action == Action::Install => {
                println!("cargo: updated {shown}");
                println!("cargo: each project rebuilds once on its next build (cargo fingerprints the linker and debug level)");
            }
            Ok(()) => println!("cargo: updated {shown}"),
            Err(e) => {
                println!("cargo: cannot write {shown}: {e}");
                return 1;
            }
        },
    }
    0
}

/// Whether `$CARGO_HOME/config.toml` holds the block, for `qx doctor`.
pub fn installed() -> bool {
    crate::resolve::cargo_home()
        .and_then(|home| std::fs::read_to_string(home.join("config.toml")).ok())
        .is_some_and(|text| text.lines().any(|l| l.starts_with(MARK)))
}

fn is_link(file: &Path) -> bool {
    std::fs::symlink_metadata(file).is_ok_and(|m| m.file_type().is_symlink())
}

/// rustc finds `rust-lld.exe` in its own sysroot; a toolchain without it would fail every link.
fn rust_lld(triple: &str) -> Result<(), String> {
    let mut rustc = crate::exec::build_command("rustc", &["--print".into(), "sysroot".into()])?;
    let out = rustc.output().map_err(|e| format!("rustc --print sysroot: {e}"))?;
    let sysroot = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let lld = Path::new(&sysroot).join("lib").join("rustlib").join(triple).join("bin").join("rust-lld.exe");
    if out.status.success() && lld.is_file() {
        Ok(())
    } else {
        Err(format!("the default toolchain has no {}", lld.display()))
    }
}

/// The settings alone: what a refusal asks the user to merge, without qx's markers around them.
fn settings(triple: &str, eol: &str) -> String {
    let target = format!("[target.{triple}]");
    [target.as_str(), "linker = \"rust-lld.exe\"", "[profile.dev]", "debug = \"line-tables-only\""].join(eol) + eol
}

fn block(triple: &str, eol: &str) -> String {
    format!("{BEGIN}{eol}{}{END}{eol}", settings(triple, eol))
}

/// The new text of `config.toml` (`None`: no file yet).
pub fn edit(text: Option<&str>, triple: &str, a: Action) -> Edit {
    let text = text.unwrap_or("");
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let start = lines.iter().position(|l| l.trim_start_matches('\u{feff}').starts_with(MARK));
    let span = match start {
        Some(s) => match lines[s..].iter().position(|l| l.trim_end() == END) {
            Some(e) => Some((s, s + e)),
            None => return Edit::Refuse(format!("the qx block has no `{END}` line; fix it by hand")),
        },
        None => None,
    };
    let (before, after) = match span {
        Some((s, e)) => (lines[..s].concat(), lines[e + 1..].concat()),
        None => (text.to_string(), String::new()),
    };
    let out = match a {
        Action::Remove => before + &after,
        Action::Install => {
            if let Some(table) = conflict(&format!("{before}\n{after}"), triple) {
                return Edit::Refuse(format!(
                    "{table} is already set in this file; merge these lines into it by hand:\n{}",
                    settings(triple, "\n")
                ));
            }
            let mut out = before;
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(eol);
            }
            out + &block(triple, eol) + &after
        }
    };
    if out == text {
        Edit::Unchanged
    } else {
        Edit::Changed(out)
    }
}

/// The first table or key in `text` that the block would define a second time. TOML forbids that, and
/// cargo would then refuse every build. Quotes and spaces in keys are dropped before comparing.
fn conflict(text: &str, triple: &str) -> Option<String> {
    let owned = [format!("target.{triple}"), "profile.dev".to_string()];
    let clashes = |path: &str| {
        owned.iter().any(|o| path == o || path.starts_with(&format!("{o}.")) || o.starts_with(&format!("{path}.")))
    };
    let mut table = String::new();
    for line in text.lines() {
        let line = super::toml::strip_comment(line.trim_start_matches('\u{feff}')).trim();
        let bare: String = line.chars().filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\'')).collect();
        let path = if let Some(header) = bare.strip_prefix('[') {
            table = header.trim_start_matches('[').trim_end_matches(']').to_string();
            table.clone()
        } else if let Some((key, _)) = bare.split_once('=') {
            if table.is_empty() { key.to_string() } else { format!("{table}.{key}") }
        } else {
            continue;
        };
        if clashes(&path) {
            return Some(format!("`{}`", line.split(['=', '#']).next().unwrap_or(line).trim()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "x86_64-pc-windows-msvc";

    fn changed(e: Edit) -> String {
        match e {
            Edit::Changed(s) => s,
            other => panic!("expected a change, got {other:?}"),
        }
    }

    #[test]
    fn install_appends_the_block_and_remove_gives_back_the_users_bytes() {
        let user = "[http]\r\ncheck-revoke = false\r\n\r\n[profile.fast]\r\ninherits = \"release\"\r\n";
        let installed = changed(edit(Some(user), T, Action::Install));
        assert!(installed.starts_with(user));
        assert!(installed.contains("[target.x86_64-pc-windows-msvc]\r\nlinker = \"rust-lld.exe\"\r\n"));
        assert!(installed.contains("[profile.dev]\r\ndebug = \"line-tables-only\"\r\n"));
        assert!(!installed.replace("\r\n", "").contains('\n'), "a CRLF file stays CRLF");
        assert!(matches!(edit(Some(&installed), T, Action::Install), Edit::Unchanged));
        assert_eq!(changed(edit(Some(&installed), T, Action::Remove)), user);
    }

    #[test]
    fn no_file_gets_the_block_alone_and_remove_empties_it() {
        let installed = changed(edit(None, T, Action::Install));
        assert!(installed.starts_with(BEGIN));
        assert_eq!(changed(edit(Some(&installed), T, Action::Remove)), "");
        assert!(matches!(edit(None, T, Action::Remove), Edit::Unchanged));
        assert!(matches!(edit(Some("[http]\n"), T, Action::Remove), Edit::Unchanged));
    }

    #[test]
    fn a_table_the_block_would_define_again_is_refused() {
        for user in [
            "[profile.dev]\nopt-level = 1\n",
            "[target.x86_64-pc-windows-msvc]\nrustflags = [\"-Ctarget-cpu=native\"]\n",
            "[target.'x86_64-pc-windows-msvc']\nlinker = \"link.exe\"\n",
            "[ profile . dev ] # spaced\n",
            "profile.dev.debug = 0\n",
            "[profile]\ndev = { debug = 0 }\n",
            "[target]\nx86_64-pc-windows-msvc.linker = \"link.exe\"\n",
            "[profile.dev.package.\"*\"]\ndebug = false\n",
        ] {
            match edit(Some(user), T, Action::Install) {
                // Pasted into the user's own tables, qx's markers would claim the user's lines.
                Edit::Refuse(r) => assert!(r.contains("linker = \"rust-lld.exe\"") && !r.contains(MARK), "{r}"),
                other => panic!("{user}: expected a refusal, got {other:?}"),
            }
        }
    }

    #[test]
    fn other_profiles_targets_and_comments_are_no_conflict() {
        for user in [
            "[profile.release]\nlto = true\n",
            "[profile.fast]\ninherits = \"release\"\ndebug = 0\n",
            "[target.'cfg(windows)']\nrustflags = []\n",
            "[target.aarch64-pc-windows-msvc]\nlinker = \"x\"\n",
            "# [profile.dev] only in a comment\n",
            "[build]\ntarget-dir = \"profile.dev\"\n",
        ] {
            assert!(matches!(edit(Some(user), T, Action::Install), Edit::Changed(_)), "{user}");
        }
    }

    #[test]
    fn an_older_block_is_replaced_where_it_stands() {
        let old = "[http]\nx = 1\n# >>> qx setup cargo: old\n[profile.dev]\ndebug = 0\n# <<< qx setup cargo\n[net]\nretry = 3\n";
        let out = changed(edit(Some(old), T, Action::Install));
        assert!(out.starts_with(&format!("[http]\nx = 1\n{BEGIN}")), "{out}");
        assert!(out.ends_with(&format!("{END}\n[net]\nretry = 3\n")), "{out}");
        assert!(!out.contains("debug = 0"));
    }

    #[test]
    fn a_block_without_its_end_line_is_refused_not_guessed() {
        let broken = "# >>> qx setup cargo\n[profile.dev]\ndebug = 0\n";
        assert!(matches!(edit(Some(broken), T, Action::Install), Edit::Refuse(_)));
        assert!(matches!(edit(Some(broken), T, Action::Remove), Edit::Refuse(_)));
    }

    #[test]
    fn a_file_without_a_final_newline_gets_one_before_the_block() {
        let out = changed(edit(Some("[http]\nx = 1"), T, Action::Install));
        assert!(out.starts_with(&format!("[http]\nx = 1\n{BEGIN}")), "{out}");
    }
}
