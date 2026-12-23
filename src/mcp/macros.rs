//! Saved commands (`save`), in memory and in `macros.json`.

use super::args::Cmd;
use super::shortcut::valid_macro_name;
use crate::{redact, stats};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_MACROS: usize = 64;

#[derive(Clone)]
pub(super) struct MacroEntry {
    pub(super) name: String,
    pub(super) cmd: Cmd,
    /// Optional working directory captured when `save` was called with an explicit `cwd`.
    pub(super) cwd: Option<String>,
    pub(super) persisted: bool,
}

type FileSig = (std::time::SystemTime, u64, u64);

#[derive(Default)]
pub(super) struct MacroStore {
    loaded: Option<(PathBuf, Option<FileSig>)>,
    pub(super) entries: Vec<MacroEntry>,
}

pub(super) enum SaveStatus {
    Persisted,
    SessionOnly(String),
    SessionSecret,
}

pub(super) fn macro_store() -> &'static Mutex<MacroStore> {
    static STORE: OnceLock<Mutex<MacroStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(MacroStore::default()))
}

pub(super) fn macros_path() -> Option<PathBuf> {
    if std::env::var("QX_MACROS").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return None;
    }
    if let Some(p) = std::env::var_os("QX_MACROS_FILE").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if cfg!(test) {
        return None;
    }
    stats::data_dir().map(|d| d.join("macros.json"))
}

fn bytes_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn file_sig(path: &Path) -> Option<FileSig> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md.modified().ok()?;
    let len = md.len();
    let bytes = std::fs::read(path).ok()?;
    Some((mtime, len, bytes_hash(&bytes)))
}

pub(super) fn saved_cmd_desc(cmd: &Cmd) -> String {
    match cmd {
        Cmd::Shell { command, shell } if shell != "auto" => format!("[{shell}] {command}"),
        _ => cmd.text(),
    }
}

pub(super) fn read_macros_file(path: &Path) -> Option<(Vec<MacroEntry>, FileSig)> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md.modified().ok()?;
    let bytes = std::fs::read(path).ok()?;
    let sig = (mtime, md.len(), bytes_hash(&bytes));
    let arr: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_MACROS));
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str).filter(|n| valid_macro_name(n)) else {
            continue;
        };
        let cmd = match item.get("kind").and_then(Value::as_str) {
            Some("direct") => {
                let Some(program) = item.get("program").and_then(Value::as_str).filter(|p| !p.trim().is_empty()) else {
                    continue;
                };
                // Reject entries with non-array or non-string args instead of silently mutating argv.
                let args = match item.get("args") {
                    None | Some(Value::Null) => Some(Vec::new()),
                    Some(args) => args.as_array().and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect()),
                };
                let Some(args) = args else { continue };
                Cmd::Direct { program: program.to_string(), args }
            }
            Some("shell") => {
                let Some(command) = item.get("command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) else {
                    continue;
                };
                let shell = item.get("shell").and_then(Value::as_str).unwrap_or("auto").to_string();
                Cmd::Shell { command: command.to_string(), shell }
            }
            _ => continue,
        };
        let cwd = item
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned);
        out.retain(|e: &MacroEntry| e.name != name);
        if out.len() >= MAX_MACROS {
            out.remove(0);
        }
        out.push(MacroEntry { name: name.to_string(), cmd, cwd, persisted: true });
    }
    Some((out, sig))
}

pub(super) fn write_macros_file(path: &Path, entries: &[MacroEntry]) -> std::io::Result<Option<FileSig>> {
    use std::io::Write;
    use std::sync::atomic::AtomicU32;
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let arr: Vec<Value> = entries
        .iter()
        .filter(|e| e.persisted)
        .map(|e| {
            let mut obj = match &e.cmd {
                Cmd::Direct { program, args } => json!({
                    "name": e.name, "kind": "direct", "program": program, "args": args
                }),
                Cmd::Shell { command, shell } => json!({
                    "name": e.name, "kind": "shell", "command": command, "shell": shell
                }),
            };
            if let Some(cwd) = &e.cwd {
                obj["cwd"] = Value::String(cwd.clone());
            }
            obj
        })
        .collect();
    let body = serde_json::to_vec(&arr).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("macros.json"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    let mut f = opts.open(&tmp)?;
    let write_res = f.write_all(&body).and_then(|()| f.flush());
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                let retryable = matches!(e.raw_os_error(), Some(5 | 32)) || e.kind() == std::io::ErrorKind::PermissionDenied;
                last_err = Some(e);
                if !retryable || attempt == 2 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    if let Some(e) = last_err {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(std::fs::metadata(path).ok().and_then(|m| m.modified().ok().map(|t| (t, m.len(), bytes_hash(&body)))))
}

pub(super) fn sync_macros(g: &mut MacroStore, path: Option<&Path>) {
    let Some(p) = path else {
        g.loaded = None;
        return;
    };
    let switched = g.loaded.as_ref().is_some_and(|(lp, _)| lp != p);
    let sig = file_sig(p);
    if !switched && g.loaded.as_ref().is_some_and(|(_, ls)| *ls == sig) {
        return;
    }
    if sig.is_none() {
        g.entries.retain(|e| !e.persisted);
        g.loaded = Some((p.to_path_buf(), None));
        return;
    }
    if let Some((disk_entries, disk_sig)) = read_macros_file(p) {
        // Keep session-only entries (e.g. secret-bearing or failed-persist) while refreshing persisted entries.
        let session_only: Vec<MacroEntry> = g.entries.iter().filter(|e| !e.persisted).cloned().collect();
        let mut merged = disk_entries;
        for se in session_only {
            merged.retain(|e| e.name != se.name);
            merged.push(se);
        }
        g.entries = merged;
        g.loaded = Some((p.to_path_buf(), Some(disk_sig)));
    } else if switched {
        // Path changed and failed to read: drop stale persisted entries from the old path and retry next call.
        g.entries.retain(|e| !e.persisted);
        g.loaded = None;
    }
}

pub(super) fn save_macro(name: &str, cmd: Cmd, cwd: Option<String>) -> SaveStatus {
    let path = macros_path();
    let has_secret = redact::redact(&saved_cmd_desc(&cmd)).1 > 0
        || cwd.as_deref().is_some_and(|c| redact::redact(c).1 > 0);
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    let mut entry = MacroEntry { name: name.to_string(), cmd, cwd, persisted: true };
    let status = match &path {
        None => SaveStatus::SessionOnly(String::new()),
        Some(_) if has_secret => SaveStatus::SessionSecret,
        Some(p) => {
            let mut next = g.entries.clone();
            next.retain(|e| e.name != name);
            if next.iter().filter(|e| e.persisted).count() >= MAX_MACROS {
                if let Some(pos) = next.iter().position(|e| e.persisted) {
                    next.remove(pos);
                }
            }
            next.push(entry.clone());
            match write_macros_file(p, &next) {
                Ok(sig) => {
                    g.entries = next;
                    g.loaded = Some((p.clone(), sig));
                    return SaveStatus::Persisted;
                }
                Err(e) => SaveStatus::SessionOnly(e.to_string()),
            }
        }
    };
    entry.persisted = false;
    g.entries.retain(|e| e.name != name);
    if g.entries.len() >= MAX_MACROS {
        g.entries.remove(0);
    }
    g.entries.push(entry);
    status
}

pub(super) fn drop_macro(name: &str) -> Result<bool, String> {
    let path = macros_path();
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    let Some(pos) = g.entries.iter().position(|e| e.name == name) else {
        return Ok(false);
    };
    let was_persisted = g.entries[pos].persisted;
    let mut next = g.entries.clone();
    next.remove(pos);
    if was_persisted {
        if let Some(p) = &path {
            let sig = write_macros_file(p, &next).map_err(|e| format!("failed to remove @{name} from disk: {e}"))?;
            g.loaded = Some((p.clone(), sig));
        }
    }
    g.entries = next;
    Ok(true)
}

pub(super) fn load_macro(name: &str) -> Option<(Cmd, Option<String>)> {
    let path = macros_path();
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    g.entries.iter().find(|e| e.name == name).map(|e| (e.cmd.clone(), e.cwd.clone()))
}

pub(super) fn list_macro_names() -> Vec<String> {
    let path = macros_path();
    let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
    sync_macros(&mut g, path.as_deref());
    g.entries.iter().map(|e| format!("@{}", e.name)).collect()
}
