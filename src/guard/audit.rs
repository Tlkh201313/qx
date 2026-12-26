//! The record of refused and warned commands that `qx audit` shows.

use super::{Decision, Level, Mode, mode};
use serde_json::json;
use std::path::PathBuf;

pub fn record(source: &str, command: &str, d: &Decision) {
    // Unit tests call `check`/`record` directly; keep them out of the user's real audit.jsonl.
    if cfg!(test) {
        return;
    }
    let audit_all = std::env::var("QX_AUDIT").ok().as_deref() == Some("1");
    if d.level == Level::Allow && !audit_all {
        return;
    }
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = PathBuf::from(base).join("qx");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("audit.jsonl");
    let line = json!({
        "ts": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "source": source,
        "cmd": crate::redact::redact(command).0.chars().take(500).collect::<String>(),
        "verdict": match d.level { Level::Allow => "allow", Level::Warn => "warn", Level::Deny => "deny" },
        "reasons": d.reasons,
        "mode": match mode() { Mode::Safe => "safe", Mode::Strict => "strict", Mode::Off => "off" },
    });
    if let Ok(md) = std::fs::metadata(&path) {
        if md.len() > 5 * 1024 * 1024 {
            let _ = std::fs::rename(&path, dir.join("audit.jsonl.1"));
        }
    }
    let Ok(mut payload) = serde_json::to_string(&line) else {
        return;
    };
    payload.push('\n');
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        let _ = f.write_all(payload.as_bytes());
    }
}
