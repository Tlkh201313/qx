//! pi: its own MCP client from 0.99 on, a qx extension before that.
//!
//! pi 0.85 (what this machine has) has no MCP configuration at all, so `qx setup pi`
//! installs a small extension that speaks the protocol itself. Version detection
//! reads pi's own `package.json`: guessing from a config path would silently install
//! the wrong half.

use super::jsonc::{member as jsonc_member, set_member, to_strict_json};
use super::{Action, Edit, Paths};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The version whose built-in MCP client replaces the extension.
const BUILTIN_MCP: (u32, u32) = (0, 99);

const EXTENSION: &str = include_str!("../../integrations/pi/qx.js");
const BRIDGE: &str = include_str!("../../integrations/pi/qx/bridge.js");
const BRIDGE_PACKAGE: &str = "{\n  \"type\": \"module\"\n}\n";

pub fn pi_version() -> Option<(u32, u32)> {
    let crate::resolve::Target::Direct { prefix, .. } = crate::resolve::resolve("pi", None) else {
        return None;
    };
    let mut dir = Path::new(prefix.first()?).parent()?.to_path_buf();
    loop {
        if let Ok(text) = std::fs::read_to_string(dir.join("package.json")) {
            if let Ok(pkg) = serde_json::from_str::<Value>(&text) {
                let named = pkg
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.contains("pi-coding-agent") || n == "pi");
                if named {
                    return pkg
                        .get("version")
                        .and_then(Value::as_str)
                        .and_then(minor_of);
                }
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn minor_of(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Some((major, minor))
}

fn extension_dir(p: &Paths) -> PathBuf {
    p.home.join(".pi").join("agent").join("extensions")
}

fn mcp_file(p: &Paths) -> PathBuf {
    p.home.join(".pi").join("agent").join("mcp.json")
}

/// One `(file, edit)` per config file this client needs.
pub fn edit_pi(
    version: Option<(u32, u32)>,
    p: &Paths,
    exe: &Path,
    a: Action,
) -> Vec<(PathBuf, Edit)> {
    let Some(version) = version else {
        return vec![(
            mcp_file(p),
            Edit::Refuse("pi not found: install it first, or run `qx setup pi` from a shell where `pi` resolves".into()),
        )];
    };
    if version >= BUILTIN_MCP {
        let file = mcp_file(p);
        // Keep the env keys a user already set on the qx entry.
        let existing = std::fs::read_to_string(&file).ok().and_then(|text| {
            let range = jsonc_member(&text, &["mcpServers", "qx"]).ok()??;
            serde_json::from_str::<Value>(&to_strict_json(&text[range])).ok()
        });
        let mut env = serde_json::Map::new();
        if let Some(Value::Object(map)) = existing.as_ref().and_then(|e| e.get("env")) {
            for (k, v) in map {
                env.insert(k.clone(), v.clone());
            }
        }
        env.insert("QX_CLIENT".to_string(), json!("pi"));
        let entry = super::overlay(existing.as_ref(), json!({
            "command": exe.to_string_lossy(),
            "args": ["mcp"],
            "env": env,
            "exposure": "direct",
            "timeout": 600,
        }));
        let edit = match std::fs::read_to_string(&file) {
            Ok(text) => match a {
                Action::Install => match set_member(&text, &["mcpServers", "qx"], &entry) {
                    Ok(out) if out == text => Edit::Unchanged,
                    Ok(out) => {
                        // Never write a config that will not parse.
                        if serde_json::from_str::<Value>(&to_strict_json(&out)).is_err() {
                            Edit::Refuse(format!("{} would not parse after the edit", file.display()))
                        } else {
                            Edit::Changed(out)
                        }
                    }
                    Err(e) => Edit::Refuse(e),
                },
                Action::Remove => match super::jsonc::remove_member(&text, &["mcpServers", "qx"]) {
                    Ok(out) if out == text => Edit::Unchanged,
                    // `mcpServers` left empty goes too; a section the user left empty stays (text unchanged above).
                    Ok(out) => match super::jsonc::prune_empty(&out, &["mcpServers"]) {
                        Ok(out) => Edit::Changed(out),
                        Err(e) => Edit::Refuse(e),
                    },
                    Err(e) => Edit::Refuse(e),
                },
            },
            // Only a file that is not there is "absent"; one that cannot be read (UTF-16, locked)
            // may hold the user's other servers and must not be replaced.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match a {
                Action::Remove => Edit::Unchanged,
                Action::Install => Edit::Changed(
                    set_member("{}", &["mcpServers", "qx"], &entry).unwrap_or_default(),
                ),
            },
            Err(e) => Edit::Refuse(format!("cannot read {}: {e}", file.display())),
        };
        // The extension this build replaced would register the same tools a second time.
        // Keep it while the MCP entry cannot be written, or pi loses qx entirely.
        let refused = matches!(edit, Edit::Refuse(_));
        let mut out = vec![(file, edit)];
        if !refused {
            out.extend(legacy_files(p, exe).into_iter().filter(|(file, _)| file.is_file()).map(|(file, _)| (file, Edit::Changed(String::new()))));
        }
        return out;
    }

    // pi older than 0.99: the extension, its bridge and the ESM marker beside them.
    legacy_files(p, exe)
        .into_iter()
        .map(|(file, wanted)| {
            let edit = super::edit_generated(&file, wanted, a);
            (file, edit)
        })
        .collect()
}

/// The pre-0.99 extension, its bridge and the ESM marker beside them, with the text qx writes.
fn legacy_files(p: &Paths, exe: &Path) -> [(PathBuf, String); 3] {
    let dir = extension_dir(p);
    [
        (dir.join("qx.js"), super::fill_exe(EXTENSION, exe)),
        (dir.join("qx").join("bridge.js"), BRIDGE.to_string()),
        (dir.join("qx").join("package.json"), BRIDGE_PACKAGE.to_string()),
    ]
}

/// Whether `content` is exactly what qx writes for one of its pre-0.99 files, whatever exe path
/// it names. Used to skip a `.qx-bak` of a file qx made and never saw edited.
pub fn is_generated(content: &str) -> bool {
    content == BRIDGE || content == BRIDGE_PACKAGE || super::generated_from(EXTENSION, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(tag: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("qx-pi-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Paths {
            home: root.clone(),
            dsh_home: root.join("dsh"),
            hermes_home: root.join("hermes"),
            codex_home: root.join("codex"),
            grok_home: root.join("grok"),
            claude_config_dir: None,
            omp_agent_dir: root.join(".omp").join("agent"),
        }
    }

    #[test]
    fn pi_new_versions_get_mcp_json() {
        let p = paths("new");
        let exe = Path::new(r"C:\q\qx.exe");
        let out = edit_pi(Some((1, 3)), &p, exe, Action::Install);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, mcp_file(&p));
        let Edit::Changed(text) = &out[0].1 else {
            panic!("expected a change");
        };
        let v: Value = serde_json::from_str(&to_strict_json(text)).unwrap();
        assert_eq!(v["mcpServers"]["qx"]["exposure"], "direct");
        assert_eq!(v["mcpServers"]["qx"]["timeout"], 600);
        assert_eq!(v["mcpServers"]["qx"]["env"]["QX_CLIENT"], "pi");
        let _ = std::fs::remove_dir_all(&p.home);
    }

    #[test]
    fn pi_keeps_legacy_extension_when_mcp_json_is_unreadable() {
        let p = paths("unreadable");
        let exe = Path::new(r"C:\q\qx.exe");
        // A directory where mcp.json should be: reading it fails, but not with NotFound.
        std::fs::create_dir_all(mcp_file(&p)).unwrap();
        let legacy = extension_dir(&p).join("qx.js");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "x").unwrap();
        let out = edit_pi(Some((1, 3)), &p, exe, Action::Install);
        assert_eq!(out.len(), 1, "legacy files must not be deleted");
        assert!(matches!(out[0].1, Edit::Refuse(_)));
        let _ = std::fs::remove_dir_all(&p.home);
    }

    #[test]
    fn pi_old_versions_get_the_extension() {
        let p = paths("old");
        let exe = Path::new(r"C:\q\qx.exe");
        let out = edit_pi(Some((0, 85)), &p, exe, Action::Install);
        assert_eq!(out.len(), 3);
        let qx = out
            .iter()
            .find(|(f, _)| f.ends_with("qx.js"))
            .map(|(_, e)| e)
            .expect("qx.js");
        let text = match qx {
            Edit::Changed(text) => text.clone(),
            _ => panic!("qx.js must be written"),
        };
        assert!(text.contains("registerTool"), "{text}");
        assert!(text.contains("mcp__qx__run"), "{text}");
        assert!(!text.contains("__QX_EXE__"), "the exe placeholder must be replaced");
        assert!(text.contains(r"C:\\q\\qx.exe"), "the exe must be JSON-escaped: {text}");
        let bridge = out
            .iter()
            .find(|(f, _)| f.ends_with("bridge.js"))
            .map(|(_, e)| e)
            .expect("bridge.js");
        match bridge {
            Edit::Changed(text) => assert!(!text.contains("__QX_EXE__")),
            _ => panic!("bridge.js must be written"),
        }
        // A second run is a no-op.
        for (file, edit) in out {
            if let Edit::Changed(text) = edit {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, text).unwrap();
            }
        }
        let again = edit_pi(Some((0, 85)), &p, exe, Action::Install);
        assert!(again.iter().all(|(_, e)| matches!(e, Edit::Unchanged)), "second run rewrote files");
        let _ = std::fs::remove_dir_all(&p.home);
    }

    #[test]
    fn pi_099_removes_the_extension_it_replaces() {
        let p = paths("upgrade");
        let exe = Path::new(r"C:\q\qx.exe");
        for (file, text) in legacy_files(&p, exe) {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
        }
        for action in [Action::Install, Action::Remove] {
            let gone = edit_pi(Some((1, 3)), &p, exe, action)
                .into_iter()
                .filter(|(_, e)| matches!(e, Edit::Changed(t) if t.is_empty()))
                .count();
            assert_eq!(gone, 3, "{action:?} must remove all three legacy files");
        }
        let _ = std::fs::remove_dir_all(&p.home);
    }

    #[test]
    fn an_unreadable_mcp_json_is_refused_not_overwritten() {
        let p = paths("utf16");
        let file = mcp_file(&p);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // UTF-16LE with a BOM: not valid UTF-8, and holds other servers the user cares about.
        let bytes: Vec<u8> = vec![0xFF, 0xFE, b'{', 0, b'}', 0];
        std::fs::write(&file, &bytes).unwrap();
        for action in [Action::Install, Action::Remove] {
            let out = edit_pi(Some((1, 3)), &p, Path::new(r"C:\q\qx.exe"), action);
            assert!(matches!(out[0].1, Edit::Refuse(_)), "an unreadable config must be refused");
        }
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&p.home);
    }

    #[test]
    fn pi_missing_is_refused() {
        let p = paths("none");
        let out = edit_pi(None, &p, Path::new(r"C:\q\qx.exe"), Action::Install);
        assert_eq!(out.len(), 1);
        match &out[0].1 {
            Edit::Refuse(reason) => assert!(reason.contains("pi not found"), "{reason}"),
            _ => panic!("a missing pi must be refused"),
        }
        let _ = std::fs::remove_dir_all(&p.home);
    }

    #[test]
    fn is_generated_recognises_only_what_qx_writes() {
        let exe = Path::new(r"C:\q\qx.exe");
        let p = paths("gen");
        for (_, text) in legacy_files(&p, exe) {
            assert!(is_generated(&text));
        }
        assert!(is_generated(&EXTENSION.replace("__QX_EXE__", r"D:\other\qx.exe")), "any exe path is ours");
        assert!(!is_generated(""));
        assert!(!is_generated("// the user's own edit\n"));
        assert!(!is_generated(&format!("{BRIDGE}// edited\n")));
        assert!(!is_generated(&EXTENSION.replace("__QX_EXE__", "x").replace("registerTool", "register")));
        let _ = std::fs::remove_dir_all(&p.home);
    }
}
