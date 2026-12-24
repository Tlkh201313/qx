//! In-process filesystem operations for the MCP `fs` tool.
//!
//! The fast paths are deliberately workspace-confined: every path is resolved
//! against an explicit `cwd`, symlinks may not escape that root, and mutations
//! require a prior read of the same version. Writes are atomic (temp + replace)
//! and never touch VCS metadata. When an operation cannot be completed safely,
//! the reply carries a stable code and tells the caller to use the client's own
//! tool instead.

use crate::client::{current, Native};
use crate::reply::{ImageBlock, Reply};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

mod image;
mod mutate;
mod orient;
mod outline;
mod path;
mod read;
mod search;
use mutate::*;
pub use mutate::patch_cli;
use orient::*;
pub use orient::{detect_verb_step, detect_verify_plan, VerifyKind, VerifyPlan, VerifyStep};
use outline::*;
pub use outline::{outline_cli, slice_cli};
use path::*;
use read::*;
use search::*;
pub(crate) use search::{content_forget, drop_ignored_cache, git_ignores_dir, prime, skip_dir_name, vcs_dir_name, walk_every_file, walk_first, walk_live, walk_lost};
#[cfg(test)]
pub(crate) use mutate::line_span_bytes;
#[cfg(test)]
pub(crate) use outline::{
    code_segments, compute_impact_bfs, extract_symbols, pack_sections, parse_diff_hunks, resolve_symbol_spans,
    ImpactNode,
};
#[cfg(test)]
use tests::{invoke, tmp};

const MAX_READ_BYTES: u64 = 32 * 1024 * 1024;
const MAX_WRITE_BYTES: usize = 16 * 1024 * 1024;
const MAX_EDIT_BYTES: usize = 1024 * 1024;
const MAX_GREP_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Past this a file is skipped (and said so); between the two it is streamed.
const MAX_GREP_STREAM_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_WALK_FILES: usize = 200_000;
/// What a reply says when a scan thread panicked and its files are missing from it.
const WORKER_FAILED: &str = "[qx] a scan worker failed; results may be incomplete.\n";

fn is_utf16(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])
}

/// The most files one scan visits. Tests lower it for their own thread: 200,000 files take minutes to make.
fn walk_cap() -> usize {
    #[cfg(test)]
    if let Some(n) = TEST_WALK_CAP.get() {
        return n;
    }
    MAX_WALK_FILES
}

#[cfg(test)]
thread_local! {
    static TEST_WALK_CAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

const MAX_WALK_DEPTH: usize = 64;
const DEFAULT_READ_LINES: usize = 2_000;
const MAX_READ_LINES: usize = 2_000;
const DEFAULT_READ_LINE_CHARS: usize = 2_000;
const MAX_READ_LINE_CHARS: usize = 8_000;
const DEFAULT_READ_BYTES: usize = CLIENT_REPLY_BYTES - 1_000;
/// Claude Code refuses a tool reply of about 50k characters outright; no reply goes past this.
pub(crate) const CLIENT_REPLY_BYTES: usize = 49_000;
const DEFAULT_GLOB_RESULTS: usize = 100;
const MAX_GLOB_RESULTS: usize = 1_000;
const DEFAULT_GREP_MATCHES: usize = 250;
const MAX_GREP_MATCHES: usize = 1_000;
const DEFAULT_GREP_LINE_CHARS: usize = 2_000;
const MAX_LIST_ENTRIES: usize = 500;
const MAX_GREP_CONTEXT: usize = 60;

/// `fallback` of a structured reply when no native tool does better than what qx answered.
pub(crate) const NO_FALLBACK: &str = "none";

#[derive(Debug)]
struct FsError {
    code: &'static str,
    message: String,
    fallback: &'static str,
    /// The folder and the path of a `not found`. The nearest existing paths are looked up in `text`, when the
    /// error is shown: a caller that only probes whether a string is a file drops the error and pays nothing.
    missing: Option<(PathBuf, String)>,
}

impl FsError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            fallback: "tool",
            missing: None,
        }
    }

    /// The message, with `; did you mean: a, b, c` when it is for a path that is not there and something is close to it.
    fn text(&self) -> String {
        let near = match &self.missing {
            Some((cwd, raw)) => crate::near::suggest(cwd, raw, 3),
            None => Vec::new(),
        };
        if near.is_empty() {
            self.message.clone()
        } else {
            format!("{}; did you mean: {}", self.message, near.join(", "))
        }
    }

    fn fb(mut self, fallback: &'static str) -> Self {
        self.fallback = fallback;
        self
    }

    fn arg(message: impl Into<String>) -> Self {
        Self::new("FS_BAD_ARG", message)
    }

    fn io(message: impl Into<String>, error: std::io::Error) -> Self {
        Self::new("FS_IO", format!("{}: {error}", message.into()))
    }

    /// Whether a native tool does what qx refused here. Any other error (a missing path, an ambiguous
    /// `old_string`, a write before a read) fails the same way in the native tool, so the reply names
    /// the fix instead of a detour that costs the model a second failed call.
    ///
    /// The structured `fallback` is always a string (`NO_FALLBACK` here): the output schema says so, and a
    /// client that checks it (the MCP JS SDK) throws the whole reply away over a `null`.
    fn native_can_help(&self) -> bool {
        matches!(
            self.code,
            "FS_OUTSIDE_WORKSPACE"
                | "FS_PROTECTED"
                | "FS_SYMLINK"
                | "FS_BINARY"
                | "FS_TOO_LARGE"
                | "FS_ENCODING"
                | "FS_IMAGE"
                | "FS_UNSUPPORTED"
                | "FS_IO"
        )
    }

    fn reply(&self, op: &str) -> Reply {
        let text = if self.native_can_help() {
            // The pointer must name a tool this client actually has.
            let fallback = match Native::from_name(self.fallback) {
                Some(n) => format!("the native {} tool", current().native(n)),
                None => "the native tool for this operation".to_string(),
            };
            format!("Error: {}\n[qx] code: {}; fallback: use {fallback}.", self.text(), self.code)
        } else {
            format!("Error: {}\n[qx] code: {}", self.text(), self.code)
        };
        Reply {
            text,
            structured: json!({
                "op": op,
                "code": self.code,
                "fallback": if self.native_can_help() { self.fallback } else { NO_FALLBACK },
            }),
            is_error: true,
            ..Reply::default()
        }
    }
}

/// What decides the folder of a call without `cwd`, for `run` and `fs` alike: `pin` or `project` (never
/// both: `@cd` is refused under a project), else `last`, else the server's own folder. A pinned or project folder that is gone is an
/// error. The reply names the folder unless `default_is_quiet`: subagents share this server.
#[derive(Default)]
pub(crate) struct DefaultCwd {
    /// `@cd`.
    pub(crate) pin: Option<PathBuf>,
    /// The folder the client gave; set at `initialize`.
    pub(crate) project: Option<PathBuf>,
    /// The last `cwd` a call named. dsh gives no workspace, so there this is the default.
    pub(crate) last: Option<PathBuf>,
    /// Some call named a folder other than the project. Never reset: that caller may still be there.
    pub(crate) strayed: bool,
}

// Per thread in tests: they run in parallel and would set `strayed` for each other.
#[cfg(test)]
thread_local! {
    /// A worker thread takes over its caller's state.
    pub(crate) static TEST_DEFAULT: std::cell::RefCell<std::sync::Arc<Mutex<DefaultCwd>>> = Default::default();
}

fn with_default<T>(f: impl FnOnce(&mut DefaultCwd) -> T) -> T {
    #[cfg(test)]
    let state = TEST_DEFAULT.with_borrow(Clone::clone);
    #[cfg(not(test))]
    static STATE: Mutex<DefaultCwd> = Mutex::new(DefaultCwd { pin: None, project: None, last: None, strayed: false });
    #[cfg(not(test))]
    let state = &STATE;
    let mut d = state.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut d)
}

/// The project folder, only for Claude Code and only when `CLAUDE_PROJECT_DIR` is the folder the
/// server was started in: a command run from a session inherits the variable, so alone it can name
/// an outer project.
pub(crate) fn project_folder(client: crate::client::Client, env: Option<&str>, start: Option<&Path>) -> Option<PathBuf> {
    let env = Path::new(env.filter(|_| client == crate::client::Client::ClaudeCode)?);
    let start = start?;
    // Compared resolved: a junction or a short name is the same folder.
    let same = env.is_absolute() && std::fs::canonicalize(env).ok()? == std::fs::canonicalize(start).ok()?;
    (same && start.is_dir()).then(|| start.to_path_buf())
}

pub(crate) fn set_project(dir: Option<PathBuf>) {
    with_default(|d| d.project = dir);
}

pub(crate) fn project() -> Option<PathBuf> {
    with_default(|d| d.project.clone())
}

/// Whether running in `dir` without being told needs no note: it is the project folder, no other folder
/// was named, and there is no linked worktree an agent could be working in.
pub(crate) fn default_is_quiet(dir: &Path) -> bool {
    let project = with_default(|d| d.project.clone().filter(|_| !d.strayed));
    if project.is_none_or(|p| norm_dir_key(&p) != norm_dir_key(dir)) {
        return false;
    }
    // A `.git` file is itself a linked worktree (or a submodule). Looked up each time: one can appear.
    let git = dir.ancestors().map(|a| a.join(".git")).find_map(|g| g.metadata().ok().map(|m| (g, m)));
    !git.is_some_and(|(g, m)| m.is_file() || g.join("worktrees").exists())
}

#[cfg(test)]
pub(crate) fn last_cwd() -> Option<PathBuf> {
    with_default(|d| d.last.clone())
}

/// A call named `dir` as its own `cwd` without moving the default.
pub(crate) fn stray(dir: &Path) {
    with_default(|d| {
        if d.project.as_ref().is_some_and(|p| norm_dir_key(p) != norm_dir_key(dir)) {
            d.strayed = true;
        }
    });
}

pub(crate) fn note_cwd(dir: &Path) {
    stray(dir);
    with_default(|d| d.last = Some(dir.to_path_buf()));
    #[cfg(not(test))]
    prime(dir);
}

/// `@cd`: pin the default `cwd`.
pub(crate) fn pin_cwd(dir: &Path) {
    with_default(|d| d.pin = Some(dir.to_path_buf()));
    #[cfg(not(test))]
    prime(dir);
}

/// The folder a call that omits `cwd` runs in, if any. Running anywhere else than a gone pinned or
/// project folder would move the call without a word.
pub(crate) fn default_cwd() -> Result<Option<PathBuf>, String> {
    with_default(|d| match d.pin.as_ref().or(d.project.as_ref()) {
        Some(p) if p.is_dir() => Ok(Some(p.clone())),
        Some(p) if d.pin.is_some() => Err(format!("the folder `@cd` pinned is gone: {}; `@cd` to another", p.display())),
        Some(p) => Err(format!("the project folder is gone: {}; pass `cwd`", p.display())),
        None => Ok(d.last.clone().filter(|p| p.is_dir())),
    })
}

/// A call's own `cwd`, made absolute. A relative one resolves against the folder `@cd` pinned, as a
/// shell resolves it after `cd`, else against qx's own directory.
pub(crate) fn call_cwd(text: &str) -> PathBuf {
    let p = Path::new(text);
    let p = match with_default(|d| d.pin.clone()) {
        Some(b) if p.is_relative() => b.join(p),
        _ => p.to_path_buf(),
    };
    std::path::absolute(&p).unwrap_or(p)
}

/// Tests put the default back the way they found it.
#[cfg(test)]
pub(crate) fn swap_default_cwd(new: DefaultCwd) -> DefaultCwd {
    with_default(|d| std::mem::replace(d, new))
}

/// The `op` named, or the only one the arguments can mean. Models drop `op` from `{paths}`,
/// `{path, edits}` and the like; the call would otherwise fail and be sent again. A grep-only or
/// glob-only key pins what a `pattern` means; without one its shape does.
pub(crate) fn op_of(args: &Value) -> String {
    const GREP_ONLY: &[&str] = &["include", "literal", "max_matches", "context", "-C", "-A", "-B"];
    let has = |k: &str| args.get(k).is_some_and(|v| !v.is_null());
    match args.get("op").and_then(Value::as_str).filter(|o| !o.is_empty()) {
        Some(o) => o.to_string(),
        None if has("edits") || has("old_string") => "edit".into(),
        None if has("content") => "write".into(),
        None if has("pattern") => {
            if GREP_ONLY.iter().any(|k| has(k)) {
                "grep".into()
            } else if has("max_results") {
                "glob".into()
            } else {
                match args["pattern"].as_str() {
                    Some(p) if glob_shaped(p) => "glob".into(),
                    Some(_) => "grep".into(),
                    None => String::new(),
                }
            }
        }
        None if ["detail", "max_edge", "crop", "diff_crop", "changed_only"].iter().any(|k| has(k)) => "image".into(),
        None if args
            .get("paths")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty() && a.iter().all(|v| v.as_str().is_some_and(image::has_image_ext))) =>
        {
            "image".into()
        }
        None if has("paths") || has("path") || has("file_path") => "read".into(),
        None => String::new(),
    }
}

/// A file glob rather than a regex: a `*` that does not repeat a `.` or a class, and no regex-only
/// character or space.
fn glob_shaped(p: &str) -> bool {
    let mut prev = None;
    let star = p.chars().any(|c| {
        let glob = c == '*' && !matches!(prev, Some('.' | ']'));
        prev = Some(c);
        glob
    });
    star && !p.contains(|c: char| c.is_whitespace() || r"\()|^$+".contains(c))
}

/// `globs` as one glob with braces. A comma or a brace without its partner, which would split it wrongly,
/// becomes `?`: that matches it.
fn joined(globs: &[&str]) -> String {
    let one = |g: &str| {
        let paired = g.matches('{').count() == g.matches('}').count();
        let mut depth = 0i32;
        g.chars()
            .map(|c| match c {
                '{' | '}' if !paired => '?',
                '{' => {
                    depth += 1;
                    c
                }
                '}' => {
                    depth -= 1;
                    c
                }
                ',' if depth == 0 => '?',
                _ => c,
            })
            .collect::<String>()
    };
    match globs {
        [g] => g.to_string(),
        many => format!("{{{}}}", many.iter().map(|g| one(g)).collect::<Vec<_>>().join(",")),
    }
}

/// The call under the names the operations read: `glob` is other grep tools' name for `include`, which may
/// be a list, and `paths` may come as a single string. An empty string is an option left out.
fn one_spelling(args: &Value) -> Cow<'_, Value> {
    let given = |k: &str| args.get(k).filter(|v| !v.is_null());
    let include = given("include").or_else(|| given("glob"));
    let globs = include.map(|v| match v.as_array() {
        Some(a) => a.iter().filter_map(Value::as_str).filter(|g| !g.trim().is_empty()).collect::<Vec<_>>(),
        None => v.as_str().into_iter().filter(|g| !g.trim().is_empty()).collect(),
    });
    let respell_include = given("glob").is_some() || include.is_some_and(Value::is_array) || globs.as_ref().is_some_and(Vec::is_empty);
    let ops = given("ops").and_then(Value::as_array).map(|a| a.iter().map(one_spelling).collect::<Vec<_>>());
    let respelled = ops.as_ref().is_some_and(|o| o.iter().any(|i| matches!(i, Cow::Owned(_))));
    if !respell_include && !given("paths").is_some_and(Value::is_string) && !respelled {
        return Cow::Borrowed(args);
    }
    let mut out = args.clone();
    if let Some(globs) = globs.filter(|_| respell_include) {
        out["include"] = if globs.is_empty() { Value::Null } else { json!(joined(&globs)) };
        if let Some(o) = out.as_object_mut() {
            o.remove("glob");
        }
    }
    if let Some(p) = given("paths").filter(|p| p.is_string()) {
        let other = path_arg(args).is_some() || p.as_str().is_none_or(|p| p.trim().is_empty());
        out["paths"] = if other { Value::Null } else { json!([p]) };
    }
    if let Some(ops) = ops {
        out["ops"] = ops.into_iter().map(Cow::into_owned).collect();
    }
    Cow::Owned(out)
}

pub fn call(args: &Value) -> Reply {
    let started = Instant::now();
    let args = &*one_spelling(args);
    // Read before the work, so the note names the folder the call started from.
    let defaulted = matches!(args.get("cwd"), None | Some(Value::Null))
        .then(|| default_cwd().map(|d| d.or_else(|| std::env::current_dir().ok())).ok().flatten())
        .flatten();
    let op = op_of(args);
    let mut reply = match batch_items(args, &op) {
        Some(Ok(items)) => run_batch(&items),
        Some(Err(e)) => e.reply("batch"),
        None => match dispatch(&op, args) {
            Ok(r) => r,
            Err(e) => e.reply(&op),
        },
    };
    if reply.text.len() > CLIENT_REPLY_BYTES {
        let total = reply.text.len();
        let mut cut = CLIENT_REPLY_BYTES;
        while !reply.text.is_char_boundary(cut) {
            cut -= 1;
        }
        reply.text.truncate(cut);
        reply.text.push_str(&format!("\n[qx] reply cut at {cut} of {total} bytes; narrow the pattern or path, or ask for less per call"));
        if let Value::Object(map) = &mut reply.structured {
            map.insert("truncated".to_string(), json!(true));
        }
    }
    let unknown = unknown_keys(args);
    if !unknown.is_empty() {
        reply.text.push_str(&format!("\n[qx] ignored (not fs options): {}", unknown.join(", ")));
    }
    let filters = matches!(op.as_str(), "grep" | "symbols" | "refs" | "context" | "impact") || args.get("ops").is_some_and(|o| !o.is_null());
    if !filters && args.get("include").is_some_and(|v| !v.is_null()) {
        reply.text.push_str(&format!("\n[qx] `{op}` does not read: include"));
    }
    // A guessed op that found nothing may have been the wrong guess.
    let guessed = args.get("op").and_then(Value::as_str).is_none_or(str::is_empty);
    if guessed && matches!(op.as_str(), "grep" | "glob") && !reply.is_error && reply.structured["count"] == 0 {
        let other = if op == "grep" { "glob" } else { "grep" };
        reply.text.push_str(&format!("\n[qx] no `op` given: ran {op}; send `op` to run {other}"));
    }
    // With a project an error names the folder too: a wrong folder is one way to get it.
    let noted = !reply.is_error || project().is_some();
    if let Some(d) = defaulted.filter(|d| noted && !default_is_quiet(d)) {
        reply.text.push_str(&format!("\n[qx] no cwd given: used {}", d.display()));
    }
    if let Value::Object(map) = &mut reply.structured {
        map.insert(
            "duration_ms".to_string(),
            json!(started.elapsed().as_millis() as u64),
        );
        map.entry("fallback").or_insert_with(|| json!(NO_FALLBACK));
    }
    reply
}

/// Every key the `fs` tool reads (its input schema in `mcp/schema.rs`). Anything else is a typo or a
/// guess, and a silently ignored `ignorecase` returns the wrong answer without a sign of it.
const KNOWN_KEYS: &[&str] = &[
    "op", "cwd", "path", "file_path", "content", "old_string", "new_string", "replace_all", "ops", "paths", "edits",
    "pattern", "include", "glob", "offset", "limit", "max_results", "max_matches", "max_line_chars", "ignore_case", "literal",
    "all", "context", "-C", "-A", "-B", "fresh", "symbol", "n", "grep", "searches", "show",
    "detail", "max_edge", "crop", "diff_crop", "changed_only",
];

/// The keys of the call (and of each `ops` item) that no operation reads, in first-seen order.
fn unknown_keys(args: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let items = args.get("ops").and_then(Value::as_array).into_iter().flatten();
    for obj in std::iter::once(args).chain(items).filter_map(Value::as_object) {
        for k in obj.keys() {
            if !KNOWN_KEYS.contains(&k.as_str()) && !out.contains(k) {
                out.push(k.clone());
            }
        }
    }
    out
}

const MAX_BATCH: usize = 32;
/// Past this much combined text a batch stops running further operations: the model asks again for the rest.
const MAX_BATCH_BYTES: usize = CLIENT_REPLY_BYTES - 9_000;

/// `ops: [{op, ...}]` runs several operations in one round trip; `paths: [..]` is the same for one
/// operation on many paths. Each item inherits the call's other arguments (cwd above all).
fn batch_items(args: &Value, op: &str) -> Option<Result<Vec<Value>, FsError>> {
    let inherit = |item: &Value| -> Value {
        let mut m = item.as_object().cloned().unwrap_or_default();
        // An item's own relative `cwd` starts at the folder of the call.
        if let Some(own) = m.get("cwd").and_then(Value::as_str).filter(|c| !c.is_empty()) {
            if let Some(base) = args["cwd"].as_str().map(PathBuf::from).or_else(|| default_cwd().ok().flatten()) {
                m["cwd"] = json!(base.join(own).to_string_lossy());
            }
        }
        if let Some(outer) = args.as_object() {
            for (k, v) in outer {
                if !matches!(k.as_str(), "ops" | "paths" | "op" | "path" | "file_path") && m.get(k).is_none_or(Value::is_null) {
                    m.insert(k.clone(), v.clone());
                }
            }
        }
        Value::Object(m)
    };
    if let Some(ops) = args.get("ops").filter(|v| !v.is_null()) {
        let Some(list) = ops.as_array().filter(|a| !a.is_empty() && a.iter().all(Value::is_object)) else {
            return Some(Err(FsError::arg("ops must be a non-empty array of {op, ...} objects")));
        };
        if list.len() > MAX_BATCH {
            return Some(Err(FsError::arg(format!("ops is capped at {MAX_BATCH} per call"))));
        }
        if list.iter().any(|i| i.get("ops").is_some() || i.get("paths").is_some()) {
            return Some(Err(FsError::arg("ops cannot nest")));
        }
        return Some(Ok(list.iter().map(inherit).collect()));
    }
    // Several images make one contact sheet, unless each is to be cropped.
    let crops = op == "image"
        && (args.get("crop").is_some_and(|v| !v.is_null())
            || bool_arg(args, "diff_crop", false)
            || opt_str(args, "detail").is_some_and(|d| d.eq_ignore_ascii_case("diff")));
    if crops || matches!(op, "read" | "stat" | "outline" | "grep" | "glob" | "list" | "symbols" | "refs" | "context" | "impact") {
        if let Some(paths) = args.get("paths").and_then(Value::as_array).filter(|a| !a.is_empty()) {
            if paths.len() > MAX_BATCH {
                return Some(Err(FsError::arg(format!("paths is capped at {MAX_BATCH} per call"))));
            }
            let own = json!({ "op": op });
            return Some(Ok(paths
                .iter()
                .map(|p| {
                    let mut item = inherit(&own);
                    item["path"] = p.clone();
                    item
                })
                .collect()));
        }
    }
    None
}

/// Why a batch did not run an op, and what the model can do about it.
#[derive(Clone, Copy, PartialEq)]
enum Skip {
    Size,
    Images,
    AfterFailure,
}

impl Skip {
    const ALL: [Skip; 3] = [Skip::AfterFailure, Skip::Size, Skip::Images];

    fn reason(self) -> &'static str {
        match self {
            Skip::Size => "the batch reached its reply size cap",
            Skip::Images => "the batch reached its cap of 8 images",
            Skip::AfterFailure => "an earlier write or edit in this batch failed",
        }
    }

    fn next(self) -> &'static str {
        match self {
            Skip::AfterFailure => "fix that one, then send",
            _ => "send these in another call",
        }
    }
}

/// Runs the ops in order. An op that is not run is reported apart from one that failed: its `results` entry
/// has `skipped` and the `reason`, and the first line of the text names it, so nothing has to be guessed.
fn run_batch(items: &[Value]) -> Reply {
    let n = items.len();
    let mut text = String::new();
    let mut results = Vec::with_capacity(n);
    let mut images: Vec<ImageBlock> = Vec::new();
    let (mut failed, mut stopped) = (0usize, false);
    let mut skipped: Vec<(Skip, usize)> = Vec::new();
    let names: Vec<(String, String)> = items
        .iter()
        .map(|item| {
            let what = path_arg(item).or_else(|| opt_str(item, "pattern")).unwrap_or("");
            (op_of(item), what.to_string())
        })
        .collect();
    // Clipped: a label costs reply room, and its number already says which op it is.
    let label = |i: usize| {
        let (op, what) = &names[i];
        let end = what.char_indices().nth(120).map_or(what.len(), |(at, _)| at);
        format!("{} {op} {}{}", i + 1, what[..end].replace(['\r', '\n'], " "), if end < what.len() { ".." } else { "" })
    };
    const MAX_BATCH_IMAGES: usize = 8;
    let (mut raw, mut billed, mut any_billed) = (0usize, 0usize, false);
    for (i, item) in items.iter().enumerate() {
        let (op, what) = (names[i].0.as_str(), names[i].1.as_str());
        let mutates = matches!(op, "write" | "edit");
        let skip = if stopped {
            Some(Skip::AfterFailure)
        } else if text.len() > MAX_BATCH_BYTES {
            Some(Skip::Size)
        } else if op == "image" && images.len() >= MAX_BATCH_IMAGES {
            Some(Skip::Images)
        } else {
            None
        };
        if let Some(why) = skip {
            results.push(json!({ "op": op, "path": what, "ok": false, "skipped": true, "reason": why.reason() }));
            skipped.push((why, i));
            continue;
        }
        text.push_str(&format!("== {}/{} {} {} ==\n", i + 1, n, op, what));
        let _img_guard = image::BatchImageCapGuard::set(images.len() >= MAX_BATCH_IMAGES);
        // The tail keeps space for the headers and notes, and for the names of every op this one may push out.
        let rest: usize = (i + 1..n).map(|j| label(j).len() + 2).sum();
        let _room = read::ReadRoom::set(CLIENT_REPLY_BYTES.saturating_sub(text.len() + 1_000 + rest));
        let r = match dispatch(op, item) {
            Ok(r) => r,
            Err(e) => e.reply(op),
        };
        drop(_img_guard);
        raw += if r.raw > 0 { r.raw } else { r.text.len() };
        billed += if r.billed > 0 { r.billed } else { r.text.len() };
        any_billed |= r.billed > 0;
        if r.is_error {
            failed += 1;
            stopped = mutates;
        }
        results.push(json!({ "op": op, "path": what, "ok": !r.is_error }));
        for img in r.images {
            if images.len() < MAX_BATCH_IMAGES {
                images.push(img);
            }
        }
        text.push_str(r.text.trim_end());
        text.push_str("\n\n");
    }
    // Without an image the batch counts as its own text.
    if !any_billed {
        (raw, billed) = (0, 0);
    }
    // First, because the reply may be cut at the client cap and because the model has to act on it.
    let mut head = String::new();
    for why in Skip::ALL {
        let ops: Vec<String> = skipped.iter().filter(|(w, _)| *w == why).map(|(_, i)| label(*i)).collect();
        if !ops.is_empty() {
            head.push_str(&format!("[qx] {} of {n} ops not run ({}); {}: {}\n", ops.len(), why.reason(), why.next(), ops.join(", ")));
        }
    }
    if !head.is_empty() {
        text.insert_str(0, &format!("{head}\n"));
    }
    Reply {
        text: text.trim_end().to_string(),
        structured: json!({ "op": "batch", "count": n, "failed": failed, "skipped": skipped.len(), "results": results }),
        // The call failed only when nothing it ran worked; a skipped op is no failure.
        is_error: failed + skipped.len() == n,
        images,
        raw,
        billed,
        ..Reply::default()
    }
}

fn dispatch(op: &str, args: &Value) -> Result<Reply, FsError> {
    // The last cwd of "some" session is a fine place to read from, never to create or change files in.
    if matches!(op, "write" | "edit")
        && matches!(args.get("cwd"), None | Some(Value::Null))
        && path_arg(args).is_some_and(|p| !Path::new(p.trim()).is_absolute() && !p.trim().starts_with('~'))
    {
        return Err(FsError::arg("write and edit with a relative path need `cwd` (or an absolute path)"));
    }
    let root = Root::new(args)?;
    let mut reply = match op {
        "read" => read(&root, args),
        "image" => image::view(&root, args),
        "write" => write(&root, args),
        "edit" => edit(&root, args),
        "glob" => searched(&root, args, "glob", glob),
        "grep" => searched(&root, args, "grep", grep),
        "list" => list(&root, args),
        "stat" => stat(&root, args),
        "outline" => outline(&root, args),
        "orient" => orient(&root, args),
        "symbols" => symbols(&root, args),
        "refs" => refs(&root, args),
        "diff_symbols" => diff_symbols(&root, args),
        "context" => context(&root, args),
        "impact" => impact(&root, args),
        "history" => history_op(&root, args),
        _ => Err(FsError::arg(
            "op must be one of read, image, write, edit, glob, grep, list, stat, outline, orient, symbols, refs, diff_symbols, context, impact, history",
        )),
    }?;
    check_result_mem(op, &root, args, &mut reply);
    Ok(reply)
}

/// The text of one op for the command line, and the bytes it stands in for.
pub fn cli(op: &str, cwd: Option<&Path>, mut args: Value, as_json: bool) -> Result<(usize, String), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    args["cwd"] = json!(base);
    let mut reply = dispatch(op, &args).map_err(|e| e.text())?;
    let counted = |out: String| (if reply.raw > 0 { reply.raw } else { out.len() }, out);
    if !as_json {
        return Ok(counted(reply.text));
    }
    let map = reply.structured.as_object_mut().expect("fs ops reply with an object");
    if matches!(op, "symbols" | "refs") {
        map.remove("op");
        map.remove("bytes");
    }
    map.insert("duration_ms".to_string(), json!(started.elapsed().as_millis() as u64));
    serde_json::to_string(&reply.structured).map(counted).map_err(|e| format!("json error: {e}"))
}

pub(crate) fn norm_dir_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.trim_start_matches("//?/").trim_end_matches('/');
    s.to_ascii_lowercase()
}

fn is_grep_body_line(line: &str) -> bool {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    // Folded match line numbers: `12,40: ...`.
    while i < b.len() && b[i] == b',' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    b[i..].starts_with(b": ") || b[i..].starts_with(b"- ")
}

fn strip_grep_cap_suffix(line: &str) -> &str {
    let Some(inner) = line.strip_suffix(')') else { return line };
    let Some(open) = inner.rfind(" (") else { return line };
    let tag = &inner[open + 2..];
    let Some((a, b)) = tag.split_once(" of ") else { return line };
    if !a.is_empty() && !b.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()) {
        &line[..open]
    } else {
        line
    }
}

/// Compact unique file-path list (<=384 B) saved with `glob`/`grep` history entries so
/// `@hist` / `@show:<key>` point agents at where matches lived without re-searching blindly.
fn compact_search_summary(op: &str, text: &str) -> String {
    const CAP: usize = 384;
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut out = String::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.is_empty()
            || line.starts_with("[qx]")
            || line.starts_with('(')
            || line.starts_with([' ', '\t'])
        {
            continue;
        }
        let path = if op == "grep" {
            if line.starts_with("Found ")
                || line == "No matches found."
                || line == "--"
                || is_grep_body_line(line)
            {
                continue;
            }
            strip_grep_cap_suffix(line)
        } else {
            if line == "No files found." {
                continue;
            }
            line
        };
        if path.is_empty() || !seen.insert(path) {
            continue;
        }
        let add = usize::from(!out.is_empty()) + path.len();
        if out.len() + add > CAP {
            if !out.is_empty() {
                out.push_str("\n…");
            }
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(path);
    }
    out
}

/// Runs a `glob`/`grep` and notes it in the repo history (never replayed: the tree may differ next time).
fn searched(root: &Root, args: &Value, op: &str, run: fn(&Root, &Value) -> Result<Reply, FsError>) -> Result<Reply, FsError> {
    let started = Instant::now();
    let reply = run(root, args)?;
    if !reply.is_error {
        let pattern = opt_str(args, "pattern").unwrap_or("");
        let cmd = match path_arg(args).filter(|_| op == "grep") {
            Some(p) => format!("grep {pattern} {p}"),
            None => format!("{op} {pattern}"),
        };
        let hits = reply.structured["count"].as_u64();
        let summary = compact_search_summary(op, &reply.text);
        crate::history::record(&root.cwd, &cmd, crate::history::Kind::Search, 0, started.elapsed().as_millis() as u64, &summary, hits, None);
    }
    Ok(reply)
}

/// `op=history`: what ran in this repo (`n`, `grep`, `searches`) or one entry in full (`show`).
fn history_op(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let text = match opt_str(args, "show").filter(|k| !k.trim().is_empty()) {
        Some(key) => crate::history::show(&root.cwd, key.trim())
            .ok_or_else(|| FsError::arg(format!("no history entry {}", key.trim())))?,
        None => {
            let n = usize_arg(args, "n", 20, 1, 500)?;
            let grep = opt_str(args, "grep").filter(|g| !g.is_empty());
            crate::history::list(&root.cwd, n, grep, bool_arg(args, "searches", false), false)
        }
    };
    Ok(Reply { text, structured: json!({ "op": "history" }), ..Reply::default() })
}

// ---------------------------------------------------------------- arguments

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, FsError> {
    match args.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Err(FsError::arg(format!("{key} must be a non-empty string"))),
    }
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// Native read/write/edit call the target `file_path`; qx's unified tool
/// calls it `path`. Accept both so a model switching tools does not need a
/// different argument shape.
fn path_arg(args: &Value) -> Option<&str> {
    opt_str(args, "path").or_else(|| opt_str(args, "file_path"))
}

fn req_path(args: &Value) -> Result<&str, FsError> {
    match path_arg(args) {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Err(FsError::arg(
            "path (or file_path) must be a non-empty string",
        )),
    }
}

/// Models send `60`, `"60"` or `60.0` and often a value just outside the range: take what can only
/// mean a number and clamp it. A hard error here costs a whole round trip for no gain.
fn usize_arg(
    args: &Value,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, FsError> {
    let n = match args.get(key) {
        None | Some(Value::Null) => default,
        Some(v) => v
            .as_u64()
            .map(|n| n as usize)
            .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as usize))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<usize>().ok()))
            .ok_or_else(|| FsError::arg(format!("`{key}` must be a whole number, {min} or more (got {v})")))?,
    };
    Ok(n.clamp(min, max))
}

/// `offset: -40` asks `read` for the last 40 lines, as `tail -40` does.
fn tail_arg(args: &Value) -> Option<usize> {
    let v = args.get("offset")?;
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| *n < 0)
        .map(|n| n.unsigned_abs() as usize)
}

fn bool_arg(args: &Value, key: &str, default: bool) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn a_scan_that_loses_a_worker_says_so_and_keeps_the_rest() {
        if fs_threads() < 2 {
            return;
        }
        let files: Vec<PathBuf> = (0..64).map(|i| PathBuf::from(i.to_string())).collect();
        let (bytes, hits, failed) = scan_files(&files, |p| {
            assert!(p != Path::new("0"), "worker lost on purpose");
            (1, vec![p.to_path_buf()])
        });
        assert!(failed);
        assert!(bytes > 0 && bytes < 64 && hits.len() == bytes);
        assert_eq!(hits.last(), files.last());
    }

    pub(super) fn tmp(name: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "qx-fsops-{}-{}-{name}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(super) fn invoke(dir: &Path, op: &str, extra: Value) -> Reply {
        let mut args = json!({
            "op": op,
            "cwd": dir.to_string_lossy(),
        });
        if let (Value::Object(dst), Value::Object(src)) = (&mut args, extra) {
            for (k, v) in src {
                dst.insert(k, v);
            }
        }
        call(&args)
    }

    #[test]
    fn a_missing_path_names_the_nearest_existing_ones() {
        let dir = tmp("did-you-mean");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/read.rs"), "x\n").unwrap();
        let first = |r: &Reply| r.text.lines().next().unwrap_or_default().to_string();
        let r = invoke(&dir, "read", json!({"path": "src/raed.rs"}));
        assert!(r.is_error && r.structured["code"] == "FS_NOT_FOUND", "{}", r.text);
        assert_eq!(first(&r), "Error: cannot access \"src/raed.rs\": not found; did you mean: src/read.rs");
        let r = invoke(&dir, "edit", json!({"path": "src/raed.rs", "old_string": "a", "new_string": "b"}));
        assert_eq!(first(&r), "Error: cannot access \"src/raed.rs\": not found; did you mean: src/read.rs");
        // Nothing near it: the message is what it was.
        let r = invoke(&dir, "read", json!({"path": "zzz/qqqq.xyz"}));
        assert_eq!(first(&r), "Error: cannot access \"zzz/qqqq.xyz\": not found");
        // The command line says it too.
        let e = outline_cli(&["src/raed.rs".to_string()], Some(&dir), None, 10, false).unwrap_err();
        assert_eq!(e, "cannot access \"src/raed.rs\": not found; did you mean: src/read.rs");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_search_summary_parses_real_grep_and_glob_output() {
        let dir = tmp("search-summary");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "alpha\nneedle one\nneedle one\nbeta\n").unwrap();
        fs::write(dir.join("src/b.rs"), "gamma\nneedle two\n").unwrap();

        let sorted = |s: String| {
            let mut v: Vec<String> = s.lines().map(str::to_string).collect();
            v.sort();
            v
        };
        let gr = invoke(&dir, "grep", json!({"pattern": "needle", "context": 1}));
        assert_eq!(sorted(compact_search_summary("grep", &gr.text)), vec!["src/a.rs", "src/b.rs"], "{}", gr.text);
        assert_eq!(compact_search_summary("grep", "src/x.rs (2 of 5)\n1: foo\n3,4: bar (x2)\n--\n5- ctx: val\nNo matches found.\n"), "src/x.rs");
        assert_eq!(compact_search_summary("grep", "Found 1 match in 1 file\n\nC:\\repo\\b.rs\n9: baz\n"), "C:\\repo\\b.rs");

        let gl = invoke(&dir, "glob", json!({"pattern": "**/*.rs"}));
        assert_eq!(sorted(compact_search_summary("glob", &gl.text)), vec!["src/a.rs", "src/b.rs"], "{}", gl.text);
        let gl_empty = invoke(&dir, "glob", json!({"pattern": "**/*.nope"}));
        assert_eq!(compact_search_summary("glob", &gl_empty.text), "", "{}", gl_empty.text);

        let many: String = (0..100).map(|i| format!("src/long_module_name_{i:03}.rs\n")).collect();
        let capped = compact_search_summary("glob", &many);
        assert!(capped.len() <= 390 && capped.ends_with('…'), "{capped}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_probe_for_a_path_that_is_not_there_never_looks_for_suggestions() {
        // `context parse_line` asks whether `parse_line` is a file and drops the answer: a search per call is waste.
        let dir = tmp("probe-no-suggest");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/read.rs"), "x\n").unwrap();
        let root = Root::new(&json!({"cwd": dir.to_string_lossy()})).unwrap();
        for e in [root.resolve_read("src/raed.rs").unwrap_err(), root.resolve_existing("src/raed.rs").unwrap_err()] {
            assert_eq!(e.message, "cannot access \"src/raed.rs\": not found");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_batch_cut_at_the_output_cap_names_the_ops_it_did_not_run_first() {
        let dir = tmp("batch-cap");
        fs::write(dir.join("big.txt"), ("x".repeat(60) + "\n").repeat(800)).unwrap();
        let mut ops = vec![json!({"op":"read","path":"big.txt"})];
        for i in 0..12 {
            fs::write(dir.join(format!("e{i}.txt")), "a\n").unwrap();
            ops.push(json!({"op":"edit","path":format!("e{i}.txt"),"old_string":"a","new_string":"b"}));
        }
        let r = call(&json!({"cwd": dir.to_string_lossy(), "ops": ops}));
        let first = r.text.lines().next().unwrap();
        assert!(first.starts_with("[qx] 12 of 13 ops not run (the batch reached its reply size cap); send these in another call: 2 edit e0.txt, "), "{first}");
        assert!(first.ends_with("13 edit e11.txt"), "{first}");
        assert_eq!(fs::read_to_string(dir.join("e0.txt")).unwrap(), "a\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_skipped_op_is_reported_apart_from_a_failed_one() {
        let dir = tmp("batch-skips");
        fs::write(dir.join("big.txt"), ("x".repeat(60) + "\n").repeat(800)).unwrap();
        fs::write(dir.join("a.txt"), "a\n").unwrap();
        let run = |ops: Value| call(&json!({"cwd": dir.to_string_lossy(), "ops": ops}));
        let stat = json!({"op": "stat", "path": "a.txt"});

        // Six ops, the first fills the reply: the others are named, with the reason, and nothing "failed".
        let r = run(json!([{"op":"read","path":"big.txt"}, stat, stat, stat, stat, stat]));
        assert!(!r.is_error);
        assert_eq!((&r.structured["failed"], &r.structured["skipped"]), (&json!(0), &json!(5)));
        let results = r.structured["results"].as_array().unwrap();
        assert_eq!(results.len(), 6);
        for x in &results[1..] {
            assert_eq!((&x["path"], &x["skipped"]), (&json!("a.txt"), &json!(true)));
            assert_eq!(x["reason"], "the batch reached its reply size cap");
        }
        assert!(r.text.len() <= CLIENT_REPLY_BYTES && !r.text.contains("reply cut at"), "{} bytes", r.text.len());

        // Long patterns further on do not take the room of the op that runs first.
        let long = json!({"op": "grep", "path": "a.txt", "pattern": "y".repeat(5_000)});
        let r = run(json!([{"op":"read","path":"big.txt"}, long, long, long, long, long, long, long, long, long, long]));
        assert!(r.text.contains("1: xxxx") && r.text.len() <= CLIENT_REPLY_BYTES, "{}", &r.text[..400]);

        // A failed edit stops the ops after it, which are skipped, not failed.
        let bad = json!({"op":"edit","path":"a.txt","old_string":"nope","new_string":"b"});
        let r = run(json!([stat, bad, stat]));
        assert!(!r.is_error && r.text.starts_with("[qx] 1 of 3 ops not run (an earlier write or edit in this batch failed); fix that one, then send: 3 stat a.txt\n"), "{}", r.text);
        // A pattern of two lines does not break the line that names it.
        let two = call(&json!({"cwd": dir, "ops": [{"op": "edit", "path": "a.txt", "old_string": "nope", "new_string": "x"}, {"op": "grep", "pattern": "a\nb"}]}));
        assert!(two.text.contains("then send: 2 grep a b\n"), "{}", two.text);
        assert_eq!((&r.structured["failed"], &r.structured["skipped"]), (&json!(1), &json!(1)));
        // Nothing that ran worked: that is a failed call.
        assert!(run(json!([bad, stat])).is_error);
        // Six small ones all run.
        let r = run(json!([stat, stat, stat, stat, stat, stat]));
        assert!(!r.is_error && r.structured["skipped"] == 0 && r.text.starts_with("== 1/6 stat a.txt =="), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_reply_goes_past_the_cap_claude_code_rejects() {
        let dir = tmp("reply-cap");
        let line = format!("needle {}\n", "x".repeat(1_500));
        // Distinct lines so duplicate folding does not shrink the reply below the cap.
        let distinct: String = (0..200).map(|i| format!("needle {i:03} {}\n", "x".repeat(1_500))).collect();
        fs::write(dir.join("a.txt"), distinct).unwrap();
        let r = invoke(&dir, "grep", json!({"pattern": "needle"}));
        assert!(r.text.len() <= CLIENT_REPLY_BYTES + 200, "{} bytes", r.text.len());
        assert!(r.text.contains("[qx] reply cut at"), "{}", &r.text[r.text.len().saturating_sub(200)..]);
        assert_eq!(r.structured["truncated"], true);
        // A read stops at its own window, under the cap, with the way to go on.
        fs::write(dir.join("b.txt"), line.repeat(200)).unwrap();
        let r = scoped_lean(|| invoke(&dir, "read", json!({"path": "b.txt"})));
        assert!(r.text.len() <= CLIENT_REPLY_BYTES && r.text.contains("offset="), "{} bytes", r.text.len());
        let _ = fs::remove_dir_all(&dir);
    }

    fn scoped_lean<T>(f: impl FnOnce() -> T) -> T {
        crate::client::scoped(crate::client::Client::ClaudeCode, f)
    }

    #[test]
    fn the_project_folder_needs_claude_code_and_two_agreeing_signals() {
        use crate::client::Client;
        let d = tmp("project-folder");
        fs::create_dir_all(d.join("sub")).unwrap();
        let s = d.to_str().unwrap();
        let get = |c, env: Option<&str>| project_folder(c, env, Some(&d));
        assert_eq!(get(Client::ClaudeCode, Some(s)), Some(d.clone()));
        let other = s.replace('\\', "/").to_uppercase();
        assert_eq!(get(Client::ClaudeCode, Some(&other)), Some(d.clone()));
        let (child, parent, gone) = (d.join("sub"), d.parent().unwrap(), d.join("gone"));
        for env in [None, Some(""), Some("sub"), gone.to_str(), parent.to_str(), child.to_str()] {
            assert_eq!(get(Client::ClaudeCode, env), None, "{env:?}");
        }
        assert_eq!(project_folder(Client::ClaudeCode, gone.to_str(), Some(&gone)), None);
        // The same folder by another spelling; the answer is the one the server was started in.
        let dotted = format!("{s}{}.", std::path::MAIN_SEPARATOR);
        assert_eq!(get(Client::ClaudeCode, Some(&dotted)), Some(d.clone()));
        let link = d.with_extension("link");
        let _ = fs::remove_dir(&link);
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&d).output();
        if made.is_ok_and(|o| o.status.success()) {
            assert_eq!(get(Client::ClaudeCode, link.to_str()), Some(d.clone()));
            assert_eq!(project_folder(Client::ClaudeCode, Some(s), Some(&link)), Some(link.clone()));
            let _ = fs::remove_dir(&link);
        } else {
            println!("skip: cannot create a junction here");
        }
        assert_eq!(project_folder(Client::ClaudeCode, Some(s), None), None);
        for c in [Client::Codex, Client::Dsh, Client::Generic] {
            assert_eq!(get(c, Some(s)), None, "{c:?}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_op_is_inferred_only_when_the_arguments_mean_one_thing() {
        let dir = tmp("op-infer");
        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        let cwd = dir.to_string_lossy();
        let r = call(&json!({"cwd": cwd, "paths": ["a.txt"]}));
        assert!(!r.is_error && r.text.contains("1: one"), "{}", r.text);
        let r = call(&json!({"cwd": cwd, "path": "a.txt", "edits": [{"old_string": "two", "new_string": "2"}]}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n2\n");
        let r = call(&json!({"cwd": cwd, "ops": [{"path": "a.txt"}, {"path": "b.txt", "content": "x"}]}));
        assert!(r.text.contains("1: one") && fs::read_to_string(dir.join("b.txt")).unwrap() == "x", "{}", r.text);
        // A lone pattern shaped like a glob lists files.
        let r = call(&json!({"cwd": cwd, "pattern": "*.txt"}));
        assert!(!r.is_error && r.text.contains("a.txt") && !r.text.contains("1: one"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pattern_without_op_never_reads_file_and_infers_only_when_exclusive() {
        let dir = tmp("op-infer-pattern");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(dir.join("sub").join("b.txt"), "two\n").unwrap();
        let cwd = dir.to_string_lossy();
        for path in ["a.txt", "sub"] {
            let r = call(&json!({"cwd": cwd, "pattern": "two", "path": path}));
            assert!(!r.is_error && r.text.contains("two") && !r.text.contains("1: one"), "{path}: {}", r.text);
        }
        let r = call(&json!({"cwd": cwd, "pattern": "two", "path": "a.txt", "include": "*.txt"}));
        assert!(!r.is_error && r.text.contains("two") && !r.text.contains("1: one"), "{}", r.text);
        for extra in [
            json!({"literal": true}),
            json!({"context": 0}),
            json!({"max_matches": 5}),
            json!({"-C": 0}),
        ] {
            let mut req = json!({"cwd": cwd, "pattern": "two"});
            for (k, v) in extra.as_object().unwrap() {
                req[k] = v.clone();
            }
            let r = call(&req);
            assert!(!r.is_error && r.text.contains("two"), "{req}: {}", r.text);
        }
        let r = call(&json!({"cwd": cwd, "pattern": "*.txt", "max_results": 5}));
        assert!(!r.is_error && r.text.contains("a.txt"), "{}", r.text);
        let r = call(&json!({"cwd": cwd, "pattern": "*.txt", "path": "sub", "max_results": 5}));
        assert!(!r.is_error && r.text.contains("b.txt"), "{}", r.text);
        let r = call(&json!({"cwd": cwd, "path": "a.txt", "edits": null, "content": null, "pattern": null}));
        assert!(!r.is_error && r.text.contains("1: one"), "{}", r.text);
        assert_eq!(op_of(&json!({"path": "a.txt", "edits": []})), "edit");
        assert_eq!(op_of(&json!({"path": "a.txt", "content": "x"})), "write");
        assert_eq!(op_of(&json!({"pattern": "x", "include": "*.rs"})), "grep");
        assert_eq!(op_of(&json!({"pattern": "*.rs", "max_results": 10})), "glob");
        assert_eq!(op_of(&json!({"path": "a.txt"})), "read");
        assert_eq!(op_of(&json!({"pattern": "x", "path": "a.txt"})), "grep");
        assert_eq!(op_of(&json!({"pattern": 1})), "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lone_pattern_is_grep_unless_shaped_like_a_glob_and_an_empty_result_says_which_ran() {
        for glob in ["*.rs", "src/**/*.ts", "*.{ts,tsx}", "**/.*", "src/**/*.rs"] {
            assert_eq!(op_of(&json!({"pattern": glob})), "glob", "{glob}");
            assert_eq!(op_of(&json!({"pattern": glob, "op": ""})), "glob", "{glob}");
        }
        for grep in ["foo.*bar", r"fn \w+", "Cargo.toml", "vite.config.*", "[a-z]*", "a b*", r"\d*", "(ab)*", "a|b*", "^a*", "a*$", "ab*+"] {
            assert_eq!(op_of(&json!({"pattern": grep})), "grep", "{grep}");
        }
        let dir = tmp("lone-pattern");
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::write(dir.join("src/deep/a.rs"), "fn foo_then_bar() {}\n").unwrap();
        let cwd = dir.to_string_lossy();
        let run = |extra: Value| {
            let mut args = extra;
            args["cwd"] = json!(cwd);
            call(&args)
        };
        for (pattern, hit) in [("foo.*bar", "foo_then_bar"), (r"fn \w+", "foo_then_bar"), ("src/**/*.rs", "a.rs")] {
            let r = run(json!({"pattern": pattern}));
            assert!(!r.is_error && r.text.contains(hit) && !r.text.contains("no `op` given"), "{pattern}: {}", r.text);
        }
        let r = run(json!({"pattern": "zzz"}));
        assert!(r.text.contains("\n[qx] no `op` given: ran grep; send `op` to run glob"), "{}", r.text);
        let r = run(json!({"pattern": "*.nope", "op": ""}));
        assert!(r.text.contains("\n[qx] no `op` given: ran glob; send `op` to run grep"), "{}", r.text);
        // A named op needs no telling, and a batch counts items, not hits.
        for args in [json!({"op": "grep", "pattern": "zzz"}), json!({"pattern": "zzz", "paths": ["src"]})] {
            let r = run(args);
            assert!(!r.text.contains("no `op` given"), "{}", r.text);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_option_no_operation_reads_is_named_not_silently_dropped() {
        let dir = tmp("unknown-keys");
        fs::write(dir.join("a.txt"), "Needle\n").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"needle","ignorecase":true,"-A":1}));
        assert!(r.text.contains("[qx] ignored (not fs options): ignorecase"), "{}", r.text);
        assert!(!r.text.contains("-A"), "a real option was reported: {}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern":"needle","ignore_case":true}));
        assert!(!r.text.contains("ignored (not fs options)"), "{}", r.text);
        let r = invoke(&dir, "stat", json!({"ops":[{"op":"stat","path":"a.txt","fast":1}]}));
        assert!(r.text.contains("ignored (not fs options): fast"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_ops_paths_and_edits_save_round_trips() {
        let dir = tmp("batch");
        fs::write(dir.join("a.txt"), "alpha\nbeta\n").unwrap();
        fs::write(dir.join("b.txt"), "one\n").unwrap();
        let r = invoke(&dir, "read", json!({"paths":["a.txt","b.txt","missing.txt"]}));
        assert!(!r.is_error && r.text.contains("== 1/3 read a.txt") && r.text.contains("1: one") && r.text.contains("FS_NOT_FOUND"), "{}", r.text);
        assert_eq!(r.structured["failed"], 1);

        // Edits apply in order to the evolving text, and all-or-nothing.
        let r = invoke(&dir, "edit", json!({"path":"a.txt","edits":[
            {"old_string":"alpha","new_string":"A"}, {"old_string":"A\nbeta","new_string":"AB"}]}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "AB\n");
        let r = invoke(&dir, "edit", json!({"path":"a.txt","edits":[
            {"old_string":"AB","new_string":"x"}, {"old_string":"zzz","new_string":"y"}]}));
        assert!(r.is_error && r.text.contains("edits[1]"), "{}", r.text);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "AB\n");

        // A failed write/edit stops the rest of a mixed batch; reads before it still answer.
        let r = call(&json!({"cwd": dir, "ops":[
            {"op":"read","path":"b.txt"}, {"op":"edit","path":"b.txt","old_string":"nope","new_string":"x"},
            {"op":"read","path":"b.txt"}]}) );
        assert!(!r.is_error && r.text.starts_with("[qx] 1 of 3 ops not run"), "{}", r.text);
        let r = call(&json!({"cwd": dir, "ops":[{"op":"read","ops":[]}]}));
        assert!(r.is_error, "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outline_op_extracts_multilang_symbols_spans_filters_and_batches() {
        let dir = tmp("outline");
        fs::write(
            dir.join("sample.rs"),
            "pub const VERSION: &str = \"1\";\n\
             pub struct Engine<'a> {\n\
                 pub name: &'a str,\n\
             }\n\
             impl<'a> Engine<'a> {\n\
                 pub fn run(\n\
                     &self,\n\
                     tag: &'static str,\n\
                 ) -> bool {\n\
                     let _brace = '{';\n\
                     let _s = \"}\";\n\
                     true\n\
                 }\n\
             }\n\
             mod tests {\n\
                 #[test]\n\
                 fn works() {\n\
                     assert!(true);\n\
                 }\n\
             }\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.ts"),
            "export interface User {\n  id: number;\n}\n\
             export class Store {\n  get(id: number): User | null {\n    if (id < 0) { return null; }\n    return null;\n  }\n}\n\
             export async function boot(name: string) {\n  return name;\n}\n\
             export const sum = (a: number, b: number) => {\n  return a + b;\n};\n",
        )
        .unwrap();
        fs::write(
            dir.join("tool.py"),
            "class Runner:\n    def execute(self, cmd):\n        return 0\n\nasync def fetch(url):\n    return url\n",
        )
        .unwrap();
        fs::write(
            dir.join("srv.go"),
            "package main\n\ntype Srv struct {\n\tPort int\n}\n\nfunc (s *Srv) Handle(x int) int {\n\treturn x\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("build.ps1"),
            "function Invoke-Build {\n    param($Target)\n    Write-Output $Target\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("README.md"),
            "# Intro\ntext\n```bash\n# not a heading\n```\n## Usage\nmore\n",
        )
        .unwrap();
        fs::write(dir.join("cfg.toml"), "[package]\nname = \"qx\"\n\n[dependencies]\nregex = \"1\"\n").unwrap();
        fs::write(dir.join("data.json"), "{\n  \"alpha\": 1,\n  \"beta\": {\n    \"nested\": true\n  }\n}\n").unwrap();
        fs::write(dir.join("ci.yaml"), "name: ci\njobs:\n  test:\n    runs-on: windows\n").unwrap();
        fs::write(dir.join("bin.dat"), b"\x00\x01\x02\x03").unwrap();
        fs::write(dir.join("notes.xyz"), "plain line 1\nplain line 2\n").unwrap();

        // Rust: spans, lifetimes, multi-line sigs, nested methods, no local noise.
        let r = invoke(&dir, "outline", json!({ "path": "sample.rs" }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["lang"], "rust");
        assert!(r.text.contains("1: pub const VERSION"), "{}", r.text);
        assert!(r.text.contains("2-4: pub struct Engine<'a>"), "{}", r.text);
        assert!(r.text.contains("5-14: impl<'a> Engine<'a>"), "{}", r.text);
        assert!(r.text.contains("  6-13: pub fn run(&self, tag: &'static str) -> bool"), "{}", r.text);
        assert!(r.text.contains("15-20: mod tests"), "{}", r.text);
        assert!(r.text.contains("  17-19: fn works()"), "{}", r.text);
        assert!(!r.text.contains("_brace"), "{}", r.text);

        // TypeScript: interface, class + method (not `if`), async function, const arrow.
        let r = invoke(&dir, "outline", json!({ "path": "app.ts" }));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("1-3: export interface User"), "{}", r.text);
        assert!(r.text.contains("4-9: export class Store"), "{}", r.text);
        assert!(r.text.contains("  5-8: get(id: number): User | null"), "{}", r.text);
        assert!(r.text.contains("10-12: export async function boot(name: string)"), "{}", r.text);
        assert!(r.text.contains("13-15: export const sum = (a: number, b: number)"), "{}", r.text);
        assert!(!r.text.contains("if (id"), "{}", r.text);

        // Python: indentation-scoped class/method and async def.
        let r = invoke(&dir, "outline", json!({ "path": "tool.py" }));
        assert!(!r.is_error, "{}", r.text);
        assert!(r.text.contains("1-3: class Runner"), "{}", r.text);
        assert!(r.text.contains("  2-3: def execute(self, cmd)"), "{}", r.text);
        assert!(r.text.contains("5-6: async def fetch(url)"), "{}", r.text);

        // Go, PowerShell, Markdown (skipping fenced code), TOML, JSON, YAML.
        let r = invoke(&dir, "outline", json!({ "path": "srv.go" }));
        assert!(!r.is_error && r.text.contains("3-5: type Srv struct") && r.text.contains("7-9: func (s *Srv) Handle(x int) int"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "build.ps1" }));
        assert!(!r.is_error && r.text.contains("1-4: function Invoke-Build"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "README.md" }));
        assert!(!r.is_error && r.text.contains("1-5: # Intro") && r.text.contains("  6-7: ## Usage") && !r.text.contains("not a heading"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "cfg.toml" }));
        assert!(!r.is_error && r.text.contains("[package]") && r.text.contains("[dependencies]"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "data.json" }));
        assert!(!r.is_error && r.text.contains("alpha") && r.text.contains("beta") && !r.text.contains("nested"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "ci.yaml" }));
        assert!(!r.is_error && r.text.contains("name") && r.text.contains("jobs") && !r.text.contains("runs-on"), "{}", r.text);

        // Filter, limit, paths batch, directory outline, fallback, and binary rejection.
        let r = invoke(&dir, "outline", json!({ "path": "sample.rs", "pattern": "RUN" }));
        assert!(!r.is_error && r.text.contains("pub fn run") && !r.text.contains("struct Engine"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "sample.rs", "limit": 2 }));
        assert!(!r.is_error && r.structured["shown"] == 2 && r.structured["truncated"] == true, "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "paths": ["sample.rs", "tool.py"] }));
        assert!(!r.is_error && r.text.contains("== 1/2 outline sample.rs") && r.text.contains("== 2/2 outline tool.py"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": ".", "pattern": "Handle" }));
        assert!(!r.is_error && r.text.contains("srv.go") && r.text.contains("Handle") && !r.text.contains("sample.rs"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "notes.xyz" }));
        assert!(!r.is_error && r.text.contains("2 lines"), "{}", r.text);
        let r = invoke(&dir, "outline", json!({ "path": "bin.dat" }));
        assert!(r.is_error && r.structured["code"] == "FS_BINARY", "{}", r.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_with_symbol_slices_exact_spans_supports_context_multi_match_memory_and_errors() {
        let dir = tmp("read-symbol");
        let rs = "\
pub struct Alpha {
    x: i32,
}

impl Alpha {
    pub fn new() -> Self {
        Self { x: 1 }
    }

    pub fn compute(&self) -> i32 {
        self.x + 41
    }
}

pub struct Beta;
impl Beta {
    pub fn new() -> Self {
        Self
    }
}

fn helper() -> i32 {
    0
}

fn test_compute() {
    assert_eq!(Alpha::new().compute(), 42);
}
";
        fs::write(dir.join("sample.rs"), rs).unwrap();
        fs::write(
            dir.join("tool.py"),
            "class Runner:\n    def execute(self, cmd):\n        return cmd\n\ndef other():\n    return 1\n",
        )
        .unwrap();
        fs::write(dir.join("notes.xyz"), "plain line 1\nplain line 2\n").unwrap();

        // Exact symbol match wins over substring (`compute` does not pull `test_compute` or `helper`).
        let r = invoke(&dir, "read", json!({ "path": "sample.rs", "symbol": "compute" }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["symbol"], "compute");
        assert_eq!(r.structured["matched"], 1);
        assert_eq!(r.structured["start_line"], 10);
        assert_eq!(r.structured["end_line"], 12);
        assert!(r.text.contains("self.x + 41"), "{}", r.text);
        assert!(!r.text.contains("test_compute"), "{}", r.text);
        assert!(!r.text.contains("fn helper"), "{}", r.text);
        assert!(!r.text.contains("ignored (not fs options)"), "{}", r.text);

        // Repeat identical symbol read returns read-memory stub; fresh=true resends.
        let r2 = invoke(&dir, "read", json!({ "path": "sample.rs", "symbol": "compute" }));
        assert!(!r2.is_error && r2.structured["unchanged"] == true, "{}", r2.text);
        let r3 = invoke(&dir, "read", json!({ "path": "sample.rs", "symbol": "compute", "fresh": true }));
        assert!(!r3.is_error && r3.text.contains("self.x + 41"), "{}", r3.text);

        // Context lines expand around the symbol span.
        let rc = invoke(&dir, "read", json!({ "path": "sample.rs", "symbol": "helper", "context": 1 }));
        assert!(!rc.is_error, "{}", rc.text);
        assert_eq!(rc.structured["start_line"], 21);
        assert_eq!(rc.structured["end_line"], 25);
        assert!(rc.text.contains("fn helper"), "{}", rc.text);

        // Multiple exact matches (two `new` methods) return both spans.
        let rm = invoke(&dir, "read", json!({ "path": "sample.rs", "symbol": "new" }));
        assert!(!rm.is_error, "{}", rm.text);
        assert_eq!(rm.structured["matched"], 2);
        assert!(rm.text.contains("Self { x: 1 }") && rm.text.contains("17:"), "{}", rm.text);

        // Case-insensitive match works on Python.
        let rp = invoke(&dir, "read", json!({ "path": "tool.py", "symbol": "EXECUTE" }));
        assert!(!rp.is_error, "{}", rp.text);
        assert!(rp.text.contains("def execute") && !rp.text.contains("def other"), "{}", rp.text);

        // Missing symbol returns FS_NOT_FOUND with available symbol hints.
        let err = invoke(&dir, "read", json!({ "path": "sample.rs", "symbol": "no_such_fn" }));
        assert!(err.is_error && err.structured["code"] == "FS_NOT_FOUND", "{}", err.text);
        assert!(err.text.contains("compute") || err.text.contains("helper"), "{}", err.text);

        // Unsupported file extension returns FS_NOT_FOUND clearly.
        let unsup = invoke(&dir, "read", json!({ "path": "notes.xyz", "symbol": "plain" }));
        assert!(unsup.is_error && unsup.structured["code"] == "FS_NOT_FOUND", "{}", unsup.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn orient_op_summarizes_multilang_repo_git_commands_entries_and_hotspots() {
        let dir = tmp("orient-repo");
        fs::create_dir_all(dir.join(".git/refs/heads/feat")).unwrap();
        fs::create_dir_all(dir.join(".github/workflows")).unwrap();
        fs::create_dir_all(dir.join("src/api")).unwrap();
        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::create_dir_all(dir.join("node_modules/ignored")).unwrap();

        fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feat/cool\n").unwrap();
        fs::write(
            dir.join(".git/refs/heads/feat/cool"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo-app\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{"name":"web-ui","scripts":{"dev":"vite","build":"tsc && vite build","test":"vitest run","lint":"eslint ."}}"#,
        )
        .unwrap();
        fs::write(dir.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
        fs::write(dir.join("README.md"), "# Demo App\n").unwrap();
        fs::write(dir.join("src/main.rs"), format!("fn main() {{\n{}\n}}\n", "    let _ = 1;\n".repeat(120))).unwrap();
        fs::write(dir.join("src/api/routes.ts"), "export const ok = true;\n").unwrap();
        fs::write(dir.join("src/api/auth.ts"), "export function login() { return 1; }\n").unwrap();
        fs::write(dir.join("tests/smoke.py"), "def test_ok():\n    assert True\n").unwrap();
        fs::write(dir.join("node_modules/ignored/junk.js"), "console.log(1);\n").unwrap();

        let r = invoke(&dir, "orient", json!({}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["op"], "orient");
        assert_eq!(r.structured["project"]["name"], "demo-app");
        assert_eq!(r.structured["project"]["version"], "1.2.3");
        assert_eq!(r.structured["git"]["branch"], "feat/cool");
        assert_eq!(r.structured["git"]["sha"], "0123456");
        assert!(r.text.contains("demo-app"), "{}", r.text);
        assert!(r.text.contains("feat/cool"), "{}", r.text);
        assert!(r.text.contains("cargo test"), "{}", r.text);
        assert!(r.text.contains("npm run test") || r.text.contains("vitest run"), "{}", r.text);
        assert!(r.text.contains("src/main.rs"), "{}", r.text);
        assert!(!r.text.contains("node_modules"), "{}", r.text);

        // Worktree `.git` gitdir pointer file resolves branch + packed-refs SHA without spawning git.
        let wt = tmp("orient-wt");
        let real_git = tmp("orient-wt-gitdir");
        fs::create_dir_all(real_git.join("worktrees/w1")).unwrap();
        fs::write(real_git.join("worktrees/w1/commondir"), "../..\n").unwrap();
        fs::write(real_git.join("worktrees/w1/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            real_git.join("packed-refs"),
            "# pack-refs\nfedcba9876543210fedcba9876543210fedcba98 refs/heads/main\n",
        )
        .unwrap();
        fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", real_git.join("worktrees/w1").display()),
        )
        .unwrap();
        fs::write(wt.join("main.go"), "package main\nfunc main() {}\n").unwrap();
        fs::write(wt.join("go.mod"), "module example.com/wt\n\ngo 1.22\n").unwrap();

        let rw = invoke(&wt, "orient", json!({}));
        assert!(!rw.is_error, "{}", rw.text);
        assert_eq!(rw.structured["git"]["branch"], "main");
        assert_eq!(rw.structured["git"]["sha"], "fedcba9");
        assert!(rw.text.contains("go test ./..."), "{}", rw.text);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&real_git);
    }

    #[test]
    fn symbols_op_finds_definitions_ranks_exact_first_filters_by_include_and_skips_callsites() {
        let dir = tmp("symbols-ws");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("web")).unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();

        fs::write(
            dir.join("src/engine.rs"),
            "pub struct Router;\n\nimpl Router {\n    pub fn dispatch(&self) -> i32 {\n        1\n    }\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/caller.rs"),
            "pub fn boot(r: &Router) {\n    // dispatch comment\n    let _ = r.dispatch();\n}\n",
        )
        .unwrap();
        fs::write(dir.join("src/extra.rs"), "pub fn dispatch_fast() -> i32 {\n    2\n}\n").unwrap();
        fs::write(
            dir.join("web/app.ts"),
            "export function dispatchEvent(id: number) {\n    return id;\n}\n",
        )
        .unwrap();
        fs::write(dir.join("node_modules/pkg/index.ts"), "export function dispatch() {}\n").unwrap();

        // Exact match ranks first; callsites and generated dirs are excluded.
        let r = invoke(&dir, "symbols", json!({ "pattern": "dispatch" }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["op"], "symbols");
        assert_eq!(r.structured["count"], 3);
        let syms = r.structured["symbols"].as_array().unwrap();
        assert_eq!(syms[0]["name"], "dispatch");
        assert_eq!(syms[0]["path"], "src/engine.rs");
        assert!(r.text.contains("src/engine.rs:4-6"), "{}", r.text);
        assert!(r.text.contains("dispatch_fast"), "{}", r.text);
        assert!(r.text.contains("dispatchEvent"), "{}", r.text);
        assert!(!r.text.contains("caller.rs"), "{}", r.text);
        assert!(!r.text.contains("node_modules"), "{}", r.text);

        // `include` glob restricts matched files.
        let ri = invoke(&dir, "symbols", json!({ "pattern": "dispatch", "include": "*.rs" }));
        assert!(!ri.is_error, "{}", ri.text);
        assert_eq!(ri.structured["count"], 2);
        assert!(ri.text.contains("src/engine.rs") && ri.text.contains("src/extra.rs"), "{}", ri.text);
        assert!(!ri.text.contains("app.ts"), "{}", ri.text);

        // `limit` caps output while preserving top-ranked exact match.
        let rl = invoke(&dir, "symbols", json!({ "pattern": "dispatch", "limit": 1 }));
        assert!(!rl.is_error, "{}", rl.text);
        assert_eq!(rl.structured["shown"], 1);
        assert_eq!(rl.structured["truncated"], true);
        assert!(rl.text.contains("src/engine.rs:4-6"), "{}", rl.text);

        // Omitted pattern lists definitions in a scoped path.
        let ra = invoke(&dir, "symbols", json!({ "path": "src/engine.rs" }));
        assert!(!ra.is_error, "{}", ra.text);
        assert!(ra.text.contains("Router") && ra.text.contains("dispatch"), "{}", ra.text);

        // Zero matches returns clean non-error empty result.
        let rm = invoke(&dir, "symbols", json!({ "pattern": "no_such_symbol_xyz" }));
        assert!(!rm.is_error && rm.structured["count"] == 0, "{}", rm.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_with_symbol_replaces_atomically_preserves_crlf_supports_batch_and_rejects_ambiguous() {
        let dir = tmp("edit-symbol");
        let initial = "fn alpha() -> i32 {\r\n    1\r\n}\r\n\r\nfn beta() -> i32 {\r\n    2\r\n}\r\n\r\nstruct A;\r\nimpl A {\r\n    fn dup() -> i32 {\r\n        1\r\n    }\r\n}\r\nstruct B;\r\nimpl B {\r\n    fn dup() -> i32 {\r\n        2\r\n    }\r\n}\r\n";
        fs::write(dir.join("lib.rs"), initial).unwrap();

        // Single symbol replace without old_string, preserving CRLF.
        let r = invoke(
            &dir,
            "edit",
            json!({
                "path": "lib.rs",
                "symbol": "alpha",
                "new_string": "fn alpha() -> i32 {\n    10\n}\n"
            }),
        );
        assert!(!r.is_error, "{}", r.text);
        let after = fs::read_to_string(dir.join("lib.rs")).unwrap();
        assert!(after.contains("fn alpha() -> i32 {\r\n    10\r\n}\r\n\r\nfn beta()"), "{after:?}");
        assert!(!after.contains("\n\n"), "CRLF must be preserved: {after:?}");

        // Atomic multi-symbol batch edit shifts lines safely in one call.
        let rb = invoke(
            &dir,
            "edit",
            json!({
                "path": "lib.rs",
                "edits": [
                    { "symbol": "alpha", "new_string": "fn alpha() -> i32 {\n    let v = 100;\n    v\n}" },
                    { "symbol": "beta", "new_string": "fn beta() -> i32 {\n    200\n}" }
                ]
            }),
        );
        assert!(!rb.is_error, "{}", rb.text);
        let after_batch = fs::read_to_string(dir.join("lib.rs")).unwrap();
        assert!(after_batch.contains("let v = 100;") && after_batch.contains("    200\r\n"), "{after_batch:?}");

        // Ambiguous symbol refuses with FS_AMBIGUOUS and leaves file untouched.
        let amb = invoke(&dir, "edit", json!({ "path": "lib.rs", "symbol": "dup", "new_string": "fn dup() -> i32 { 0 }" }));
        assert!(amb.is_error && amb.structured["code"] == "FS_AMBIGUOUS", "{}", amb.text);
        assert_eq!(fs::read_to_string(dir.join("lib.rs")).unwrap(), after_batch);

        // Missing symbol returns FS_NOT_FOUND with available hints.
        let miss = invoke(&dir, "edit", json!({ "path": "lib.rs", "symbol": "nope", "new_string": "fn nope() {}" }));
        assert!(miss.is_error && miss.structured["code"] == "FS_NOT_FOUND", "{}", miss.text);
        assert!(miss.text.contains("alpha") || miss.text.contains("beta"), "{}", miss.text);

        // Failed second item in batch leaves disk completely unchanged (all-or-nothing).
        let fail_batch = invoke(
            &dir,
            "edit",
            json!({
                "path": "lib.rs",
                "edits": [
                    { "symbol": "alpha", "new_string": "fn alpha() -> i32 { 999 }" },
                    { "symbol": "missing_sym", "new_string": "fn x() {}" }
                ]
            }),
        );
        assert!(fail_batch.is_error, "{}", fail_batch.text);
        assert_eq!(fs::read_to_string(dir.join("lib.rs")).unwrap(), after_batch);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_symbol_ops_reject_binary_nuls_and_handle_unicode_identifiers() {
        let dir = tmp("qa-bin-uni");
        let bin_bytes = b"\x00\x01\nfn fake() -> i32 {\n    1\n}\n\x00";
        fs::write(dir.join("bin.rs"), bin_bytes).unwrap();
        fs::write(
            dir.join("uni.rs"),
            "/// 日本語 🚀\r\npub fn greet_世界(msg: &str) -> i32 {\r\n    1\r\n}\r\n",
        )
        .unwrap();
        fs::write(dir.join("uni.py"), "def café():\n    return 2\n").unwrap();

        // Symbol edit must refuse NUL-byte binary files with FS_BINARY and leave bytes intact.
        let rb = invoke(&dir, "edit", json!({ "path": "bin.rs", "symbol": "fake", "new_string": "fn fake() -> i32 { 2 }" }));
        assert!(rb.is_error && rb.structured["code"] == "FS_BINARY", "{}", rb.text);
        assert_eq!(fs::read(dir.join("bin.rs")).unwrap(), bin_bytes);

        // Unicode identifiers work end-to-end across outline, slice, symbols, and symbol edit.
        let ro = invoke(&dir, "outline", json!({ "path": "uni.rs" }));
        assert!(!ro.is_error, "{}", ro.text);
        assert_eq!(ro.structured["symbols"][0]["name"], "greet_世界", "{}", ro.text);

        let rs = invoke(&dir, "read", json!({ "path": "uni.rs", "symbol": "greet_世界" }));
        assert!(!rs.is_error && rs.structured["name"] == "greet_世界", "{}", rs.text);

        let rsym = invoke(&dir, "symbols", json!({ "pattern": "greet_世界" }));
        assert!(!rsym.is_error && rsym.structured["count"] == 1, "{}", rsym.text);

        let re = invoke(
            &dir,
            "edit",
            json!({ "path": "uni.rs", "symbol": "greet_世界", "new_string": "pub fn greet_世界(msg: &str) -> i32 {\n    42\n}" }),
        );
        assert!(!re.is_error, "{}", re.text);
        assert!(fs::read_to_string(dir.join("uni.rs")).unwrap().contains("42\r\n"));

        let rp = invoke(&dir, "read", json!({ "path": "uni.py", "symbol": "café" }));
        assert!(!rp.is_error && rp.structured["name"] == "café", "{}", rp.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refs_op_attributes_callers_enforces_word_boundaries_skips_comments_and_separates_defs() {
        let dir = tmp("refs-ws");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("web")).unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();

        fs::write(
            dir.join("src/core.rs"),
            "pub fn parse(s: &str) -> usize {\n    s.len()\n}\n\npub fn parse_fast(s: &str) -> usize {\n    parse(s)\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/app.rs"),
            "// parse comment must be ignored\npub fn run_app() -> usize {\n    let x = \"parse in string\";\n    parse(x)\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("web/use.ts"),
            "export function boot() {\n    return parse(\"hi\");\n}\n",
        )
        .unwrap();
        fs::write(dir.join("node_modules/pkg/a.ts"), "parse(\"ignored\");\n").unwrap();

        let r = invoke(&dir, "refs", json!({ "pattern": "parse" }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["op"], "refs");
        assert_eq!(r.structured["definitions"], 1, "{}", r.text);
        assert_eq!(r.structured["references"], 3, "{}", r.text);
        assert!(r.text.contains("src/core.rs:1 [def]"), "{}", r.text);
        assert!(r.text.contains("in parse_fast"), "{}", r.text);
        assert!(r.text.contains("in run_app"), "{}", r.text);
        assert!(r.text.contains("in boot"), "{}", r.text);
        assert!(!r.text.contains("comment must be ignored"), "{}", r.text);
        assert!(!r.text.contains("parse in string"), "{}", r.text);
        assert!(!r.text.contains("node_modules"), "{}", r.text);

        let ri = invoke(&dir, "refs", json!({ "pattern": "parse", "include": "*.rs" }));
        assert!(!ri.is_error && ri.structured["references"] == 2, "{}", ri.text);
        assert!(!ri.text.contains("web/use.ts"), "{}", ri.text);

        let rl = invoke(&dir, "refs", json!({ "pattern": "parse", "limit": 2 }));
        assert!(!rl.is_error && rl.structured["shown"] == 2 && rl.structured["truncated"] == true, "{}", rl.text);

        let missing = invoke(&dir, "refs", json!({}));
        assert!(missing.is_error && missing.structured["code"] == "FS_BAD_ARG", "{}", missing.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_plan_detects_rust_node_python_go_and_respects_fast_flag() {
        let dir = tmp("verify-plans");
        let rust_d = dir.join("rs");
        let node_d = dir.join("nd");
        let py_d = dir.join("py");
        let go_d = dir.join("go");
        for d in [&rust_d, &node_d, &py_d, &go_d] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(rust_d.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        fs::write(node_d.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        fs::write(
            node_d.join("package.json"),
            r#"{"scripts":{"typecheck":"tsc --noEmit","lint":"eslint .","test":"vitest run"}}"#,
        )
        .unwrap();
        fs::write(py_d.join("pyproject.toml"), "[project]\nname = \"p\"\n").unwrap();
        fs::write(py_d.join("uv.lock"), "version = 1\n").unwrap();
        fs::write(go_d.join("go.mod"), "module example.com/g\n").unwrap();

        let rp = detect_verify_plan(&rust_d, false);
        assert_eq!(rp.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["cargo check --all-targets", "cargo test --quiet"]);
        assert_eq!(detect_verify_plan(&rust_d, true).steps.len(), 1);

        let np = detect_verify_plan(&node_d, false);
        assert_eq!(np.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["pnpm run typecheck", "pnpm run lint", "pnpm run test"]);
        assert_eq!(detect_verify_plan(&node_d, true).steps.len(), 2);

        let pp = detect_verify_plan(&py_d, false);
        assert_eq!(pp.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["uv run pytest -q"]);

        let gp = detect_verify_plan(&go_d, false);
        assert_eq!(gp.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["go vet ./...", "go test ./..."]);
        assert_eq!(detect_verify_plan(&go_d, true).steps.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_symbols_maps_modified_hunks_to_exact_symbols_supports_staged_rev_and_blocks_flag_injection() {
        let dir = tmp("diff-syms");
        let run_git = |args: &[&str]| {
            let st = std::process::Command::new("git").current_dir(&dir).args(args).status().unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "t@example.com"]);
        run_git(&["config", "user.name", "t"]);
        fs::write(
            dir.join("lib.rs"),
            "pub fn untouched() -> i32 {\n    1\n}\n\npub fn changed() -> i32 {\n    2\n}\n",
        )
        .unwrap();
        run_git(&["add", "lib.rs"]);
        run_git(&["commit", "-q", "-m", "init"]);

        // Edit only `changed`.
        fs::write(
            dir.join("lib.rs"),
            "pub fn untouched() -> i32 {\n    1\n}\n\npub fn changed() -> i32 {\n    let v = 20;\n    v\n}\n",
        )
        .unwrap();

        let r = invoke(&dir, "diff_symbols", json!({}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["op"], "diff_symbols");
        assert_eq!(r.structured["files"], 1);
        assert!(r.text.contains("changed") && !r.text.contains("untouched"), "{}", r.text);

        // Staged diff.
        run_git(&["add", "lib.rs"]);
        let rs = invoke(&dir, "diff_symbols", json!({ "pattern": "--staged" }));
        assert!(!rs.is_error && rs.text.contains("changed") && !rs.text.contains("untouched"), "{}", rs.text);

        // Committed rev diff (`HEAD~1`).
        run_git(&["commit", "-q", "-m", "update changed"]);
        let rr = invoke(&dir, "diff_symbols", json!({ "pattern": "HEAD~1" }));
        assert!(!rr.is_error && rr.text.contains("changed") && !rr.text.contains("untouched"), "{}", rr.text);

        // Hostile flag injection into git diff must be refused.
        let evil = invoke(&dir, "diff_symbols", json!({ "pattern": "--output=evil.txt" }));
        assert!(evil.is_error && evil.structured["code"] == "FS_BAD_ARG", "{}", evil.text);
        assert!(!dir.join("evil.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_packs_symbol_file_and_repo_within_strict_budget_and_rejects_binary() {
        let dir = tmp("ctx-pack");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "/// Computes score for 🌍.\npub fn compute_score(x: i32) -> i32 {\n    let base = x * 2;\n    base + 1\n}\n\npub fn greet_世界(n: i32) -> i32 {\n    compute_score(n)\n}\n\npub fn run_pipeline(v: i32) -> i32 {\n    let a = compute_score(v);\n    greet_世界(a)\n}\n",
        )
        .unwrap();
        fs::write(dir.join("blob.bin"), b"hello\0world\0binary").unwrap();

        // 1. Symbol query mode: definitions + slice + callers, strictly <= budget.
        let r = invoke(&dir, "context", json!({ "pattern": "compute_score", "limit": 1800 }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["op"], "context");
        assert_eq!(r.structured["mode"], "symbol");
        assert_eq!(r.structured["budget"], 1800);
        assert_eq!(r.structured["bytes"], r.text.len());
        assert!(r.text.len() <= 1800, "exceeded budget: {}", r.text.len());
        assert!(r.text.contains("compute_score") && r.text.contains("let base = x * 2;"), "{}", r.text);
        assert!(r.text.contains("run_pipeline"), "missing caller: {}", r.text);

        // 2. Tight budget must strictly hold and mark truncated.
        let tight = invoke(&dir, "context", json!({ "pattern": "compute_score", "limit": 512 }));
        assert!(!tight.is_error, "{}", tight.text);
        assert!(tight.text.len() <= 512, "tight exceeded 512: {}", tight.text.len());
        assert_eq!(tight.structured["truncated"], true);

        // 3. File mode: outline + head lines within budget.
        let rf = invoke(&dir, "context", json!({ "path": "src/lib.rs", "limit": 1500 }));
        assert!(!rf.is_error, "{}", rf.text);
        assert_eq!(rf.structured["mode"], "file");
        assert!(rf.text.len() <= 1500);
        assert!(rf.text.contains("compute_score") && rf.text.contains("run_pipeline"), "{}", rf.text);

        // 4. <file>:<symbol> mode: exact slice + callers within budget.
        let rfs = invoke(&dir, "context", json!({ "pattern": "src/lib.rs:greet_世界", "limit": 1500 }));
        assert!(!rfs.is_error, "{}", rfs.text);
        assert_eq!(rfs.structured["mode"], "file_symbol");
        assert!(rfs.text.len() <= 1500);
        assert!(rfs.text.contains("greet_世界") && rfs.text.contains("run_pipeline"), "{}", rfs.text);

        // 5. Repo overview mode (no query, dir scope).
        let rr = invoke(&dir, "context", json!({ "limit": 1500 }));
        assert!(!rr.is_error, "{}", rr.text);
        assert_eq!(rr.structured["mode"], "repo");
        assert!(rr.text.len() <= 1500);
        assert!(rr.text.contains("demo"), "{}", rr.text);

        // 6. Binary file rejection.
        let bin = invoke(&dir, "context", json!({ "path": "blob.bin" }));
        assert!(bin.is_error && bin.structured["code"] == "FS_BINARY", "{}", bin.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn impact_traces_transitive_callers_detects_tests_handles_cycles_and_file_seeds() {
        let dir = tmp("impact-bfs");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/core.rs"),
            "pub fn leaf_calc(x: i32) -> i32 {\n    x + 1\n}\n\npub fn mid_step(x: i32) -> i32 {\n    leaf_calc(x) * 2\n}\n\npub fn cyc_a(n: i32) -> i32 {\n    if n > 0 { cyc_b(n - 1) } else { leaf_calc(0) }\n}\n\npub fn cyc_b(n: i32) -> i32 {\n    cyc_a(n)\n}\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/app.rs"),
            "pub fn top_entry(x: i32) -> i32 {\n    mid_step(x)\n}\n\n#[test]\nfn checks_top_entry_behavior() {\n    assert_eq!(top_entry(3), 8);\n}\n",
        )
        .unwrap();
        fs::write(dir.join("blob.bin"), b"abc\0def").unwrap();

        // Depth 1: direct callers of leaf_calc -> mid_step and cyc_a (not top_entry).
        let d1 = invoke(&dir, "impact", json!({ "pattern": "leaf_calc", "limit": 1 }));
        assert!(!d1.is_error, "{}", d1.text);
        assert_eq!(d1.structured["op"], "impact");
        assert_eq!(d1.structured["mode"], "symbol");
        assert!(d1.text.contains("mid_step") && d1.text.contains("cyc_a"), "{}", d1.text);
        assert!(!d1.text.contains("top_entry"), "depth 1 should not include hop 2: {}", d1.text);

        // Depth 3: reaches mid_step (1) -> top_entry (2) -> checks_top_entry_behavior (3, detected as #[test]!) and terminates cleanly on cyc_a <-> cyc_b.
        let d3 = invoke(&dir, "impact", json!({ "pattern": "leaf_calc", "limit": 3 }));
        assert!(!d3.is_error, "{}", d3.text);
        assert!(d3.text.contains("top_entry"), "{}", d3.text);
        assert!(d3.text.contains("checks_top_entry_behavior"), "{}", d3.text);
        let tests = d3.structured["affected_tests"].as_array().unwrap();
        assert!(
            tests.iter().any(|t| t["caller"] == "checks_top_entry_behavior"),
            "missing affected test: {:?}",
            tests
        );

        // File mode: seeding from src/core.rs finds top_entry in src/app.rs.
        let fm = invoke(&dir, "impact", json!({ "path": "src/core.rs", "limit": 2 }));
        assert!(!fm.is_error, "{}", fm.text);
        assert_eq!(fm.structured["mode"], "file");
        assert!(fm.text.contains("top_entry"), "{}", fm.text);

        // Binary file rejected cleanly.
        let bin = invoke(&dir, "impact", json!({ "path": "blob.bin" }));
        assert!(bin.is_error && bin.structured["code"] == "FS_BINARY", "{}", bin.text);

        // Missing pattern and directory-only path rejected cleanly.
        let bad = invoke(&dir, "impact", json!({}));
        assert!(bad.is_error && bad.structured["code"] == "FS_BAD_ARG", "{}", bad.text);
        let dir_only = invoke(&dir, "impact", json!({ "path": "src" }));
        assert!(dir_only.is_error && dir_only.structured["code"] == "FS_BAD_ARG", "{}", dir_only.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn impact_file_seeds_every_symbol_and_agrees_with_refs_on_the_caller() {
        let dir = tmp("impact-seeds");
        fs::create_dir_all(dir.join("src")).unwrap();
        let core: String = (1..=30).map(|i| format!("pub fn f{i}() -> i32 {{\n    {i}\n}}\n\n")).collect();
        fs::write(dir.join("src/core.rs"), core).unwrap();
        fs::write(
            dir.join("src/app.rs"),
            "pub struct App;\n\nimpl App {\n    pub fn run(&self) -> i32 {\n        f30()\n    }\n}\n",
        )
        .unwrap();

        // A file seed past the 25th symbol must still find its caller, never a silent "no callers".
        let fm = invoke(&dir, "impact", json!({ "path": "src/core.rs" }));
        assert!(!fm.is_error, "{}", fm.text);
        assert_eq!(fm.structured["seeds"].as_array().unwrap().len(), 30, "{}", fm.text);
        let callers = fm.structured["callers"].as_array().unwrap();
        assert!(callers.iter().any(|c| c["caller"] == "run" && c["via"] == "f30"), "{}", fm.text);

        // impact names the same enclosing symbol refs does for the same line.
        let r = invoke(&dir, "refs", json!({ "pattern": "f30" }));
        let hit = r.structured["items"].as_array().unwrap().iter().find(|h| h["kind"] == "ref").cloned().unwrap();
        assert_eq!(hit["enclosing"], "run", "{}", r.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn impact_keeps_in_file_tests_stops_at_mod_scope_and_scoped_pattern_is_a_symbol() {
        let dir = tmp("impact-scopes");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/core.rs"),
            "pub fn f1() -> i32 {\n    1\n}\n\npub mod config {\n    pub use super::f1;\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_f1() {\n        assert_eq!(super::f1(), 1);\n    }\n}\n",
        )
        .unwrap();
        fs::write(dir.join("src/reader.rs"), "pub fn reader() -> i32 {\n    let config = 5;\n    config + 1\n}\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn helper() {}\n\npub fn uses() {\n    helper();\n}\n").unwrap();
        fs::write(dir.join("helper"), "not code\n").unwrap();

        // File mode seeds only non-test symbols, so the file's own unit test is reported.
        let fm = invoke(&dir, "impact", json!({ "path": "src/core.rs" }));
        assert!(!fm.is_error, "{}", fm.text);
        let tests = fm.structured["affected_tests"].as_array().unwrap();
        assert!(tests.iter().any(|t| t["caller"] == "checks_f1"), "{}", fm.text);

        // A reference inside `mod config` is top-level code, never a name to chase into `reader`.
        let sym = invoke(&dir, "impact", json!({ "pattern": "f1", "limit": 3 }));
        assert!(sym.text.contains("(top-level)") && !sym.text.contains("reader"), "{}", sym.text);

        // With `path` given, `pattern` is a symbol even when a file of that name is in cwd.
        let scoped = invoke(&dir, "impact", json!({ "pattern": "helper", "path": "src" }));
        assert!(!scoped.is_error && scoped.text.contains("uses (via helper)"), "{}", scoped.text);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_scans_read_a_padded_include_as_trimmed_and_an_empty_one_as_none() {
        let dir = tmp("cli-include");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "fn target() {}\nfn uses_it() {\n    target();\n}\n").unwrap();
        for op in ["impact", "context"] {
            let run = |args: Value| cli(op, Some(dir.as_path()), args, false).unwrap().1;
            let globbed = run(json!({ "pattern": "target", "include": "src/*.rs" }));
            assert!(globbed.contains("uses_it"), "{op}: {globbed}");
            assert_eq!(run(json!({ "pattern": "target", "include": "  src/*.rs  " })), globbed, "{op}");
            let all = run(json!({ "pattern": "target" }));
            assert_eq!(run(json!({ "pattern": "target", "include": "" })), all, "{op}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refs_find_a_word_beside_non_ascii_bytes_or_split_by_a_late_nul_but_not_inside_a_word() {
        let dir = tmp("refs-non-ascii");
        fs::write(dir.join("a.rs"), "pub fn target() {}\n").unwrap();
        fs::write(dir.join("utf8.rs"), "fn one() { x·target(); }\nfn two() { étarget(); }\n").unwrap();
        fs::write(dir.join("latin1.rs"), b"fn three() { x\xB7target(); }\n").unwrap();
        let past_sniff = format!("// {}\n", "p".repeat(80)).repeat(110);
        fs::write(dir.join("nul.rs"), format!("{past_sniff}fn four() {{ tar\0get(); }}\n")).unwrap();
        let r = invoke(&dir, "refs", json!({ "pattern": "target" }));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["references"], 3, "{}", r.text);
        assert!(r.text.contains("in one") && r.text.contains("in three") && r.text.contains("in four"), "{}", r.text);
        assert!(!r.text.contains("in two"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_verb_step_infers_build_check_and_fmt() {
        let dir = tmp("verb-steps");
        let rs = dir.join("rs");
        let nd = dir.join("nd");
        let py = dir.join("py");
        let go = dir.join("go");
        for d in [&rs, &nd, &py, &go] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(rs.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        assert_eq!(detect_verb_step(&rs, "build").unwrap().label, "cargo build");
        assert_eq!(detect_verb_step(&rs, "check").unwrap().label, "cargo check --all-targets");
        assert_eq!(detect_verb_step(&rs, "fmt").unwrap().label, "cargo fmt --check");

        fs::write(nd.join("package.json"), r#"{"scripts":{"build":"vite build","format:check":"prettier --check ."}}"#).unwrap();
        fs::write(nd.join("tsconfig.json"), "{}").unwrap();
        assert_eq!(detect_verb_step(&nd, "build").unwrap().label, "npm run build");
        assert!(detect_verb_step(&nd, "check").is_none(), "no local tsc: npx would download one");
        fs::create_dir_all(nd.join("node_modules/.bin")).unwrap();
        fs::write(nd.join("node_modules/.bin/tsc"), "").unwrap();
        assert_eq!(detect_verb_step(&nd, "check").unwrap().label, "npx tsc --noEmit");
        assert_eq!(detect_verb_step(&nd, "fmt").unwrap().label, "npm run format:check");

        fs::write(py.join("pyproject.toml"), "[project]\nname=\"p\"\n[tool.ruff]\nline-length=100\n").unwrap();
        assert_eq!(detect_verb_step(&py, "check").unwrap().label, "ruff check --no-fix");
        assert_eq!(detect_verb_step(&py, "fmt").unwrap().label, "ruff format --check");
        assert!(detect_verb_step(&py, "build").is_none());

        fs::write(go.join("go.mod"), "module ex/g\n").unwrap();
        assert_eq!(detect_verb_step(&go, "build").unwrap().label, "go build ./...");
        assert_eq!(detect_verb_step(&go, "check").unwrap().label, "go vet ./...");
        assert!(detect_verb_step(&go, "fmt").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
