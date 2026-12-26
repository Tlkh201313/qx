//! The call ledger: one JSON line per `run`/`fs` call in `%LOCALAPPDATA%\qx\stats.jsonl`, read back by
//! `qx gain`. It exists so decisions about speed and tokens come from real calls, not guesses.
//!
//! Private by construction: a line holds the tool, the op or the name of the program, timings and sizes,
//! and the name of the client that called (`c`, absent when unknown). Never arguments, paths or output.
//! In the server a thread of its own writes the lines (see `writer`), so a call never waits for the disk.
//! `QX_STATS=off` turns it off; the file is cut to its newest half past 8 MiB.

use crate::writer::Writer;
use std::io::Write;
use std::path::PathBuf;

const ROTATE_AT: u64 = 8 * 1024 * 1024;
/// The sidecar of totals is written again once the ledger has grown this much past it, some 700 calls. Writing
/// it takes a flush to the disk, and every `qx <cmd>` waits for its log before it ends.
const TOTALS_EVERY: u64 = 64 * 1024;

static LEDGER: Writer<String> = Writer::new("qx-stats", |lines| {
    let Some(path) = path() else { return };
    append(&path, lines.concat().as_bytes());
});

pub struct Entry {
    /// `run` or `fs` for the server, `cli` for `qx <cmd>`.
    pub tool: &'static str,
    /// The `fs` op, or the program the command ran (`first_word`). Nothing after it.
    pub key: String,
    pub ms: u64,
    pub code: i32,
    /// Bytes the call produced before compaction, and bytes of the reply the model reads.
    pub raw: usize,
    pub reply: usize,
    pub flags: &'static str,
    /// The client behind the call, from `Client::ledger_key`; `None` when qx cannot tell.
    pub client: Option<&'static str>,
    /// qx refused the call or could not do it (bad arguments, a missing file, the guard). `code` is then qx's
    /// own; otherwise it is what the command exited with, which says nothing about qx.
    pub tool_error: bool,
}

pub fn enabled() -> bool {
    // The test suite calls the server hundreds of times: it must not write into the user's real ledger.
    !cfg!(test)
        && !std::env::var("QX_STATS").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0")
}

pub(crate) fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()).map(|base| PathBuf::from(base).join("qx"))
}

pub fn path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("stats.jsonl"))
}

/// The program a command line runs, as a bare name: no path, no `.exe`, no arguments.
pub fn first_word(line: &str) -> String {
    let mut rest = line.trim_start();
    // `NAME=value` words in front hold values (a token, a password) and are never the key,
    // including quoted values (`f="/c/Program Files/a.txt"; cmd`) and `&&`/`||`/`|` separators.
    // A `cd <dir> &&` in front would hide which program ran.
    let mut unknown = "?";
    loop {
        if let Some(len) = leading_assignment_len(rest) {
            // Where a value like `$(cat key)`, `${A:-b c}` or `(a b)` ends is not known, so what follows may be part of it.
            let value = &rest[..len];
            if ["$(", "${", "$'", "`", "=(", "<("].iter().any(|open| value.contains(open)) {
                return unknown.to_string();
            }
            rest = rest[len..].trim_start();
            for sep in ["&&", "||", ";", "|", "&"] {
                if let Some(after) = rest.strip_prefix(sep) {
                    rest = after.trim_start();
                    break;
                }
            }
        } else if let Some(len) = leading_cd_len(rest) {
            (rest, unknown) = (&rest[len..], "cd");
        } else {
            break;
        }
    }
    // Only a plain word is taken for the program: any other may hold a value or a part of an argument.
    let rest = rest.trim_start_matches('('); // `(Get-Content a).Count`, `(cd a && b)`
    let word = match rest.chars().next() {
        // A quoted program path may hold spaces: take it whole, up to the closing quote. Any other quoted text may be
        // a secret on its way into a pipe (`'password' | gh auth login`).
        Some(q @ ('"' | '\'')) => {
            let quoted = rest[1..].split(q).next().unwrap_or("");
            let program = quoted.to_ascii_lowercase();
            Some(quoted).filter(|_| unknown == "?" && [".exe", ".cmd", ".bat"].iter().any(|ext| program.ends_with(ext)))
        }
        _ => rest.split(|c: char| c.is_whitespace() || ";&|<>".contains(c)).next().filter(|w| w.chars().all(plain)),
    };
    let Some(word) = word else { return unknown.to_string() };
    // cmd takes `cd\work`, `cd..`, `dir/b` and `echo.text` for its own command and an argument.
    let glued = |own: &&&str| {
        let end = word.as_bytes().get(own.len());
        let ends = matches!(end, Some(b'\\' | b'/')) || matches!(**own, "cd" | "echo") && matches!(end, Some(b'.' | b':'));
        ends && word[..own.len()].eq_ignore_ascii_case(own)
    };
    if let Some(own) = ["cd", "dir", "echo", "type", "del", "rd", "md", "copy", "move"].iter().find(glued) {
        return own.to_string();
    }
    let name = word.rsplit(['\\', '/']).next().unwrap_or(word);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    let key: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).take(32).collect();
    if key.is_empty() { unknown.to_string() } else { key }
}

/// Byte length of a leading shell assignment (`NAME=val`, `NAME="a b"`, `NAME='a b'`).
fn leading_assignment_len(s: &str) -> Option<usize> {
    let eq = s.find('=')?;
    let name = &s[..eq];
    if name.is_empty()
        || !name.as_bytes()[0].is_ascii_alphabetic() && name.as_bytes()[0] != b'_'
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some(eq + 1 + word_len(&s[eq + 1..]))
}

/// A character of a path or a program name that no shell reads as more than itself.
fn plain(c: char) -> bool {
    c.is_alphanumeric() || "_-./\\:~+@".contains(c)
}

/// Byte length of a leading `cd [/d] <dir> &&`. Only a plain folder, bare or wholly in quotes, is stepped over:
/// after any other, a part of a path or of an argument could be taken for the program.
fn leading_cd_len(s: &str) -> Option<usize> {
    let dir = s.strip_prefix("cd ")?.trim_start_matches([' ', '\t']);
    let dir = dir.strip_prefix("/d ").or_else(|| dir.strip_prefix("/D ")).unwrap_or(dir).trim_start_matches([' ', '\t']);
    let after = match dir.chars().next()? {
        q @ ('"' | '\'') => {
            let (folder, after) = dir[1..].split_once(q)?;
            folder.chars().all(|c| plain(c) || matches!(c, ' ' | '\t')).then_some(after)?
        }
        _ => dir.trim_start_matches(plain),
    };
    let command = after.trim_start_matches([' ', '\t']).strip_prefix("&&")?.trim_start();
    Some(s.len() - command.len())
}

/// Byte length of the shell word `s` starts with: up to whitespace or a separator outside quotes. An unclosed quote
/// takes the rest of the line, so a secret value is never logged as a command key.
fn word_len(s: &str) -> usize {
    let mut i = 0;
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                i += 1;
            }
            // `a\ b` is one word: the second half of the value must not pass for the program.
            b'\\' if i + 1 < bytes.len() => i += 2,
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' => break,
            _ => i += 1,
        }
    }
    i
}

/// Open for read+write, denying other writers, so one process never compacts a stale copy over a line
/// another one has just appended. The ledger and the history logs share it. The folder is made when it is
/// missing, not asked for at every call.
pub(crate) fn open_locked(path: &std::path::Path) -> Option<std::fs::File> {
    open_when_free(path, std::fs::OpenOptions::new().read(true).write(true).create(true))
}

/// The same, to add lines at the end and nothing else. Every command ends with this: with
/// Defender on, a changed log takes 6 ms to open for reading and writing, 0.15 ms to open for appending.
pub(crate) fn open_to_append(path: &std::path::Path) -> Option<std::fs::File> {
    open_when_free(path, std::fs::OpenOptions::new().append(true).create(true))
}

fn open_when_free(path: &std::path::Path, opts: &mut std::fs::OpenOptions) -> Option<std::fs::File> {
    // FILE_SHARE_READ: readers can still read while a writer holds the file.
    std::os::windows::fs::OpenOptionsExt::share_mode(opts, 1);
    for _ in 0..200 {
        match opts.open(path) {
            Ok(f) => return Some(f),
            // ERROR_SHARING_VIOLATION: another qx process is appending; it holds the file for moments.
            Err(e) if e.raw_os_error() == Some(32) => std::thread::sleep(std::time::Duration::from_millis(5)),
            // ERROR_PATH_NOT_FOUND: the first log of this user, or the folder was removed.
            Err(e) if e.raw_os_error() == Some(3) => std::fs::create_dir_all(path.parent()?).ok()?,
            Err(_) => return None,
        }
    }
    None
}

/// Append `text`, first keeping only the newest half (from a line boundary) once the file passes
/// `ROTATE_AT`. The file is held without write sharing for the whole step, so one qx process never
/// rotates a stale copy over lines another one has just appended.
fn append(path: &std::path::Path, text: &[u8]) {
    append_limited(path, text, ROTATE_AT);
}

/// `append` with the rotation size as a parameter. Also brings the totals sidecar up to date when it is due,
/// while the ledger handle is held: that makes the read-modify-write of the sidecar safe across processes.
fn append_limited(path: &std::path::Path, text: &[u8], rotate_at: u64) {
    use std::io::{Read, Seek, SeekFrom};
    // `qx gain` can still read while this holds the file.
    let Some(mut f) = open_to_append(path) else { return };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return };
    let counted = read_sidecar(path).and_then(|s| s.at);
    // Near the cut every row is counted at once: an older qx that makes it would take the others with it.
    if len + TOTALS_EVERY < rotate_at && counted.is_some_and(|at| at <= len && len - at < TOTALS_EVERY) {
        let _ = f.write_all(text);
        return;
    }
    drop(f);
    // Looked at again: another process may have been here in between.
    let Some(mut f) = open_locked(path) else { return };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return };
    let (rotate, side) = (len >= rotate_at, read_sidecar(path));
    // The rows the sidecar does not count yet; all of them when there is none.
    let from = side.as_ref().map_or(0, |s| s.at.unwrap_or(len).min(len));
    let mut totals = side.map(|s| s.t).unwrap_or_default();
    let mut data = Vec::new();
    let start = if rotate { 0 } else { from };
    if f.seek(SeekFrom::Start(start)).and_then(|_| f.read_to_end(&mut data)).is_err() {
        let _ = f.seek(SeekFrom::End(0)).and_then(|_| f.write_all(text));
        return;
    }
    totals.add_rows(&data[((from - start) as usize).min(data.len())..]);
    let mut kept_len = len;
    if rotate {
        let half = data.len() / 2;
        let cut = data[half..].iter().position(|&b| b == b'\n').map_or(data.len(), |i| half + i + 1);
        let kept = &data[cut..];
        if f.seek(SeekFrom::Start(0)).and_then(|_| f.write_all(kept)).and_then(|_| f.set_len(kept.len() as u64)).is_ok() {
            kept_len = kept.len() as u64;
        }
    }
    if f.seek(SeekFrom::End(0)).and_then(|_| f.write_all(text)).is_ok() {
        totals.add_rows(text);
        write_totals(path, &totals, kept_len + text.len() as u64);
    }
}

fn line(e: &Entry) -> String {
    let mut v = serde_json::json!({
        "ts": now_secs(), "tool": e.tool, "cmd": e.key, "ms": e.ms, "code": e.code, "in": e.raw, "out": e.reply,
    });
    if !e.flags.is_empty() {
        v["flags"] = serde_json::json!(e.flags);
    }
    if let Some(c) = e.client {
        v["c"] = serde_json::json!(c);
    }
    if e.tool_error {
        v["err"] = serde_json::json!(true);
    }
    format!("{v}\n")
}

/// Queue one entry. Never waits.
pub fn record(e: Entry) {
    if enabled() {
        LEDGER.send(line(&e));
    }
}

/// The server lives on: a thread writes its lines.
pub fn use_thread() {
    LEDGER.use_thread();
}

/// Write what is queued. Call once when the process ends; a later `record` is dropped.
pub fn flush() {
    LEDGER.close();
}

/// One tool's row of the `qx gain` report.
#[derive(Default)]
struct Group {
    pub ms: Vec<u64>,
    pub raw: u64,
    pub reply: u64,
}

/// Commands that read many files to answer one question. The bytes they read are work, not output an
/// agent would have read instead, so they claim no savings. Older ledger rows logged the scan as `in`.
const SCANS: [&str; 5] = ["refs", "impact", "context", "symbols", "orient"];

/// The only fields read from a ledger line.
struct Row {
    ts: u64,
    tool: String,
    cmd: String,
    ms: u64,
    code: i64,
    raw: u64,
    reply: u64,
    unchanged: bool,
    client: Option<String>,
    tool_error: bool,
}

impl Row {
    fn parse(l: &str) -> Option<Row> {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        let s = |k: &str, d: &str| v[k].as_str().unwrap_or(d).to_string();
        let (tool, cmd) = (s("tool", "cli"), s("cmd", "?"));
        let reply = n("out");
        // Rows from before `err` was written: an `fs` call runs no command, so its code is always qx's.
        let tool_error = v["err"] == true || (tool == "fs" && v["code"].as_i64().unwrap_or(0) != 0);
        Some(Row {
            ts: n("ts"),
            // A `run` row names a program; one called `refs` or `context` is no workspace scan.
            raw: if tool != "run" && SCANS.contains(&cmd.as_str()) { reply } else { n("in") },
            tool,
            cmd,
            ms: n("ms"),
            code: v["code"].as_i64().unwrap_or(0),
            reply,
            unchanged: v["flags"] == "unchanged",
            client: v["c"].as_str().map(str::to_string),
            tool_error,
        })
    }

    /// qx's own benchmark and test traffic, which `qx gain` leaves out unless asked.
    fn is_bench(&self) -> bool {
        self.client.as_deref() == Some("bench")
    }
}

/// Running totals of the whole ledger. Also the sidecar file `stats.counted.json`, which keeps all-time
/// figures across rotation (the ledger itself only keeps its newest half).
#[derive(Default, Clone, PartialEq, Debug)]
struct Totals {
    calls: u64,
    /// Every non-zero row: `tool_errors` plus the commands that exited non-zero.
    failed: u64,
    tool_errors: u64,
    raw_bytes: u64,
    reply_bytes: u64,
    cmd_raw_bytes: u64,
    cmd_reply_bytes: u64,
    stub_reads: u64,
}

impl Totals {
    fn add(&mut self, r: &Row) {
        self.calls += 1;
        self.failed += u64::from(r.code != 0);
        self.tool_errors += u64::from(r.code != 0 && r.tool_error);
        self.raw_bytes += r.raw;
        self.reply_bytes += r.reply;
        if r.tool == "run" || r.tool == "cli" {
            self.cmd_raw_bytes += r.raw;
            self.cmd_reply_bytes += r.reply;
        }
        self.stub_reads += u64::from(r.unchanged);
    }

    fn merge(&mut self, o: &Totals) {
        self.calls += o.calls;
        self.failed += o.failed;
        self.tool_errors += o.tool_errors;
        self.raw_bytes += o.raw_bytes;
        self.reply_bytes += o.reply_bytes;
        self.cmd_raw_bytes += o.cmd_raw_bytes;
        self.cmd_reply_bytes += o.cmd_reply_bytes;
        self.stub_reads += o.stub_reads;
    }

    /// Commands that ran and exited non-zero: a failing test, a `grep` with no match.
    fn nonzero_exits(&self) -> u64 {
        self.failed.saturating_sub(self.tool_errors)
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "calls": self.calls, "failed": self.failed, "tool_errors": self.tool_errors, "nonzero_exits": self.nonzero_exits(), "raw_bytes": self.raw_bytes, "reply_bytes": self.reply_bytes,
            "cmd_raw_bytes": self.cmd_raw_bytes, "cmd_reply_bytes": self.cmd_reply_bytes, "stub_reads": self.stub_reads,
        })
    }

    fn from_json(v: &serde_json::Value) -> Option<Totals> {
        let n = |k: &str| v[k].as_u64();
        Some(Totals {
            calls: n("calls")?,
            failed: n("failed")?,
            tool_errors: n("tool_errors").unwrap_or(0),
            raw_bytes: n("raw_bytes")?,
            reply_bytes: n("reply_bytes")?,
            cmd_raw_bytes: n("cmd_raw_bytes")?,
            cmd_reply_bytes: n("cmd_reply_bytes")?,
            stub_reads: n("stub_reads")?,
        })
    }
}

/// Totals of the traffic agents sent and of qx's own benchmark traffic, kept apart so the default
/// figures can leave the second out. The sidecar holds both.
#[derive(Default, Clone, PartialEq, Debug)]
struct Split {
    agents: Totals,
    bench: Totals,
}

impl Split {
    fn add(&mut self, r: &Row) {
        let side = if r.is_bench() { &mut self.bench } else { &mut self.agents };
        side.add(r);
    }

    fn add_rows(&mut self, lines: &[u8]) {
        for r in String::from_utf8_lossy(lines).lines().filter_map(Row::parse) {
            self.add(&r);
        }
    }

    /// The figures `qx gain` shows: agent traffic, plus the bench rows with `--all`.
    fn shown(&self, all: bool) -> Totals {
        let mut t = self.agents.clone();
        if all {
            t.merge(&self.bench);
        }
        t
    }

    fn to_json(&self) -> serde_json::Value {
        let mut v = self.agents.to_json();
        v["bench"] = self.bench.to_json();
        v
    }

    fn from_json(v: &serde_json::Value) -> Option<Split> {
        Some(Split { agents: Totals::from_json(v)?, bench: Totals::from_json(&v["bench"])? })
    }
}

/// What one client sent, for `qx gain --by client`.
#[derive(Default)]
struct Tally {
    calls: u64,
    raw: u64,
    reply: u64,
}

/// What `--by client` calls a row that names no client.
const UNKNOWN: &str = "unknown";

/// Everything one pass over the ledger yields; the text report, `--line` and `--json` all read it.
#[derive(Default)]
struct Scan {
    /// Per command, without the bench rows unless the scan was asked for them.
    groups: std::collections::HashMap<(String, String), Group>,
    clients: std::collections::HashMap<String, Tally>,
    t: Split,
}

/// Aggregate every line at or after `floor` (unix seconds). Bad lines are skipped. `all` keeps the
/// bench rows in `groups`; `t` and `clients` always count them.
fn scan(data: &str, floor: u64, all: bool) -> Scan {
    let mut s = Scan::default();
    for l in data.lines() {
        let Some(r) = Row::parse(l) else { continue };
        if r.ts < floor {
            continue;
        }
        s.t.add(&r);
        let name = r.client.as_deref().unwrap_or(UNKNOWN);
        let c = match s.clients.get_mut(name) {
            Some(c) => c,
            None => s.clients.entry(name.to_string()).or_default(),
        };
        c.calls += 1;
        c.raw += r.raw;
        c.reply += r.reply;
        if r.is_bench() && !all {
            continue;
        }
        let g = s.groups.entry((r.tool, r.cmd)).or_default();
        g.ms.push(r.ms);
        g.raw += r.raw;
        g.reply += r.reply;
    }
    s
}

fn sidecar(ledger: &std::path::Path) -> PathBuf {
    ledger.with_extension("counted.json")
}

/// The sidecar of an older qx, which adds each row of its own to it and knows nothing of `at`. Read once, for the
/// first totals; beside this qx it misses the rows of this one.
fn older_sidecar(ledger: &std::path::Path) -> PathBuf {
    ledger.with_extension("totals.json")
}

/// Sidecar format. 2: `SCANS` claim no savings; an older sidecar still holds the bytes they scanned,
/// so it reads as missing and the next append rebuilds it from the ledger. 3: bench rows are totalled
/// apart from the rest, which a version 2 sidecar mixes.
const TOTALS_V: u64 = 3;

/// What the sidecar holds: the totals of the first `at` bytes of the ledger and of all rows rotated away.
struct Sidecar {
    t: Split,
    /// `None`: an older qx wrote it, when no other had written to the ledger yet, and counted every row.
    at: Option<u64>,
}

fn read_sidecar(ledger: &std::path::Path) -> Option<Sidecar> {
    // One that is there and cannot be read is no reason to start from the older one again.
    let text = match std::fs::read(sidecar(ledger)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::read(older_sidecar(ledger)),
        read => read,
    };
    let v: serde_json::Value = serde_json::from_slice(&text.ok()?).ok()?;
    if v["v"] != TOTALS_V {
        return None;
    }
    let (mut t, at) = (Split::from_json(&v)?, v["at"].as_u64());
    // A sidecar an older qx wrote has no `tool_errors`. The rows still in the ledger supply them; rebuilding
    // the whole sidecar instead would lose the all-time figures of the rows rotated away.
    if v["tool_errors"].is_null() {
        let data = std::fs::read(ledger).unwrap_or_default();
        let counted = at.map_or(data.len(), |at| data.len().min(at as usize));
        let kept = scan(&String::from_utf8_lossy(&data[..counted]), 0, true).t;
        t.agents.tool_errors = kept.agents.tool_errors.min(t.agents.failed);
        t.bench.tool_errors = kept.bench.tool_errors.min(t.bench.failed);
    }
    Some(Sidecar { t, at })
}

/// The sidecar's totals and the rows written since.
fn read_totals(ledger: &std::path::Path) -> Option<Split> {
    use std::io::{Read, Seek, SeekFrom};
    let Sidecar { mut t, at } = read_sidecar(ledger)?;
    if let Some(at) = at {
        let mut rows = Vec::new();
        let read = std::fs::File::open(ledger).and_then(|mut f| f.seek(SeekFrom::Start(at)).and_then(|_| f.read_to_end(&mut rows)));
        if read.is_ok() {
            t.add_rows(&rows);
        }
    }
    Some(t)
}

/// Write the sidecar through a temp file and a rename, so a reader never sees half of it. Errors are
/// ignored: totals are a convenience, never a reason to fail a call.
fn write_totals(ledger: &std::path::Path, t: &Split, at: u64) {
    let side = sidecar(ledger);
    let tmp = side.with_extension("tmp");
    let mut v = t.to_json();
    v["v"] = TOTALS_V.into();
    v["at"] = at.into();
    if let Ok(body) = serde_json::to_vec(&v) {
        let written = std::fs::File::create(&tmp).and_then(|mut f| {
            use std::io::Write;
            f.write_all(&body)?;
            // On disk before the rename, so a crash leaves the old sidecar or the whole new one.
            f.sync_all()
        });
        if written.and_then(|()| std::fs::rename(&tmp, &side)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// What `qx gain` prints.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Text,
    Line,
    Json,
    /// The text report's per-client table.
    Clients,
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Short count: `999`, `1.5k`, `12.3k`, `690k`, `1.8M`. One decimal below 100 of a unit, none above.
fn humanize(n: u64) -> String {
    fn unit(v: f64, suffix: &str) -> String {
        if v < 99.95 {
            let s = format!("{v:.1}");
            format!("{}{suffix}", s.strip_suffix(".0").unwrap_or(&s))
        } else {
            format!("{v:.0}{suffix}")
        }
    }
    if n < 1000 {
        n.to_string()
    } else if n < 999_500 {
        unit(n as f64 / 1e3, "k")
    } else {
        unit(n as f64 / 1e6, "M")
    }
}

/// Signed change from `raw` to `reply` in whole percent: `−62%` saved, `+5%` grown, `0%` even.
fn delta(raw: u64, reply: u64) -> String {
    let pct = ((reply as f64 - raw as f64) * 100.0 / raw.max(1) as f64).round() as i64;
    match pct {
        0 => "0%".into(),
        p if p < 0 => format!("\u{2212}{}%", -p),
        p => format!("+{p}%"),
    }
}

/// The one-line summary every agent-CLI widget shows. Tokens are bytes / 4.
fn format_line(t: &Totals) -> String {
    if t.calls == 0 {
        return "qx \u{25b8} no calls yet".into();
    }
    let mut out = format!("qx \u{25b8} {} \u{b7} {}\u{2192}{} tok", delta(t.raw_bytes, t.reply_bytes), humanize(t.raw_bytes / 4), humanize(t.reply_bytes / 4));
    if t.cmd_raw_bytes > 0 {
        out += &format!(" \u{b7} cmds {}", delta(t.cmd_raw_bytes, t.cmd_reply_bytes));
    }
    if t.stub_reads > 0 {
        out += &format!(" \u{b7} {} stub reads", t.stub_reads);
    }
    out + &format!(" \u{b7} {} calls", humanize(t.calls))
}

fn format_json(t: &Totals, since_secs: u64) -> String {
    let mut v = t.to_json();
    v["since_secs"] = since_secs.into();
    v.to_string()
}

/// Unix seconds a window of `since_secs` starts at (0: the whole ledger).
fn floor_of(since_secs: u64) -> u64 {
    if since_secs == 0 { 0 } else { now_secs().saturating_sub(since_secs) }
}

/// The figures behind `--line` and `--json`. With no window they come from the sidecar of running
/// totals (cheap, and not cut by rotation); a missing sidecar falls back to a scan.
fn totals_for(ledger: Option<&std::path::Path>, since_secs: u64, all: bool) -> Totals {
    let side = if since_secs == 0 { ledger.and_then(read_totals) } else { None };
    side.unwrap_or_else(|| {
        let data = ledger.and_then(|p| std::fs::read_to_string(p).ok());
        scan(data.as_deref().unwrap_or(""), floor_of(since_secs), all).t
    })
    .shown(all)
}

/// One row per client, the benchmark's last, as the `--by client` table.
fn format_clients(clients: &std::collections::HashMap<String, Tally>) -> String {
    let mut rows: Vec<_> = clients.iter().collect();
    rows.sort_by(|(an, a), (bn, b)| (*an == "bench").cmp(&(*bn == "bench")).then(b.calls.cmp(&a.calls)).then(an.cmp(bn)));
    let mut out = format!("  {:<14} {:>7} {:>12} {:>12} {:>6}\n", "client", "calls", "bytes in", "bytes out", "saved");
    for (name, t) in rows {
        let saved = if t.raw == 0 { 0 } else { (i128::from(t.raw) - i128::from(t.reply)) * 100 / i128::from(t.raw) };
        out += &format!("  {:<14} {:>7} {:>12} {:>12} {:>5}%\n", name, t.calls, t.raw, t.reply, saved);
    }
    out
}

/// Read the ledger from `since_secs` ago (0: everything) and print it as `fmt`; `all` counts the
/// bench rows too. Returns the exit code. `Line` and `Json` never fail: a missing ledger reads as no calls.
pub fn report(since_secs: u64, fmt: Format, all: bool) -> i32 {
    let ledger = path();
    if matches!(fmt, Format::Line | Format::Json) {
        let t = totals_for(ledger.as_deref(), since_secs, all);
        println!("{}", if fmt == Format::Line { format_line(&t) } else { format_json(&t, since_secs) });
        return 0;
    }
    let Some(ledger) = ledger else {
        println!("stats path unavailable");
        return 0;
    };
    let Ok(data) = std::fs::read_to_string(&ledger) else {
        println!("no stats yet: the qx server records every call from now on (QX_STATS=off stops it)");
        return 0;
    };
    let Scan { groups, clients, t } = scan(&data, floor_of(since_secs), all);
    let window = if since_secs == 0 { String::new() } else { format!(" (last {})", human(since_secs)) };
    if fmt == Format::Clients {
        println!("qx gain by client{window}");
        print!("{}", format_clients(&clients));
        return 0;
    }
    let shown = t.shown(all);
    let Totals { calls, tool_errors, raw_bytes: raw, reply_bytes: reply, stub_reads: unchanged, .. } = shown;
    let total_ms: u64 = groups.values().map(|g| g.ms.iter().sum::<u64>()).sum();
    println!("qx gain{window}");
    println!("  calls      : {calls}");
    println!("  qx errors  : {tool_errors} (qx refused the call or could not do it)");
    println!("  exit codes : {} commands exited non-zero (their own result, not a qx error)", shown.nonzero_exits());
    println!("  exec time  : {:.1}s", total_ms as f64 / 1000.0);
    println!("  output     : {} KiB -> {} KiB ({}% saved)", raw / 1024, reply / 1024, ((raw.saturating_sub(reply)) * 100).checked_div(raw).unwrap_or(0));
    if unchanged > 0 {
        println!("  re-reads   : {unchanged} answered with a one-line stub");
    }
    if !all && t.bench.calls > 0 {
        println!("  bench      : {} calls of qx's own benchmarks left out (--all counts them)", t.bench.calls);
    }
    let mut rows: Vec<_> = groups.into_iter().collect();
    // Most reply bytes first: that is what the model pays for.
    rows.sort_by_key(|(_, g)| std::cmp::Reverse(g.reply));
    println!("  {:<4} {:<14} {:>6} {:>9} {:>9} {:>11}", "tool", "key", "calls", "median ms", "p90 ms", "reply KiB");
    for ((tool, key), mut g) in rows.into_iter().take(15) {
        let mut sorted = g.ms.clone();
        sorted.sort_unstable();
        let p90 = sorted[(sorted.len() * 9 / 10).min(sorted.len() - 1)];
        println!("  {:<4} {:<14} {:>6} {:>9} {:>9} {:>11.1}", tool, key, g.ms.len(), median(&mut g.ms), p90, g.reply as f64 / 1024.0);
    }
    0
}

fn human(secs: u64) -> String {
    match secs {
        s if s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s % 3_600 == 0 => format!("{}h", s / 3_600),
        s => format!("{}m", s / 60),
    }
}

/// Median of a non-empty slice (sorts it).
fn median(v: &mut [u64]) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// Parse `7d`, `12h`, `30m` or a bare number of days into seconds.
pub fn parse_since(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, unit) = match s.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => (&s[..i], c.to_ascii_lowercase()),
        _ => (s, 'd'),
    };
    let n: u64 = num.parse().ok()?;
    n.checked_mul(match unit {
        'd' => 86_400,
        'h' => 3_600,
        'm' => 60,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_overflow_is_none() {
        assert_eq!(parse_since("18446744073709551615d"), None);
    }

    #[test]
    fn the_key_is_only_a_bare_program_name() {
        assert_eq!(first_word(r#""C:\Program Files\Git\bin\git.exe" push origin main"#), "git");
        assert_eq!(first_word("git status --short"), "git");
        assert_eq!(first_word(r"C:\tools\rg.exe -n secret"), "rg");
        assert_eq!(first_word("   "), "?");
        assert_eq!(first_word("ls;pwd"), "ls");
        assert_eq!(first_word("echo>S3CRET.txt"), "echo");
        assert_eq!(first_word("(Get-Content S3CRET).Count"), "Get-Content");
        // An argument glued to one of cmd's own commands.
        for (line, key) in [(r"cd\S3CRET", "cd"), ("CD..", "cd"), ("dir/b", "dir"), ("echo.S3CRET", "echo"), ("echo/S3CRET", "echo"), ("type.exe", "type")] {
            assert_eq!(first_word(line), key, "{line:?}");
        }
        for line in [
            r"C:\tools\a=b.exe --version", "T=<(cat S3CRET | x)", "('S3CRET')",
            "V=$(echo S3CRET | base64)", "T=$(cat S3CRET.txt)", "V=(a S3CRET)", "V=${U:-a S3CRET}", "V=`cat S3CRET x` echo",
            r#"$env:T="S3CRET"; gh pr list"#, "$'S3CRET' | cat", "#S3CRET", "<<<S3CRET cat", "(T=S3CRET make)",
            "@('S3CRET','b') | ForEach-Object { $_ }", r#"[IO.Path]::GetFileName("C:\w\S3CRET")"#,
        ] {
            assert_eq!(first_word(line), "?", "{line:?}");
        }
        // Quoted text that names no program file is not recorded: it may be a secret, with a `/` in it or not.
        for line in ["'hunter2pass' | gh auth login --with-token", r#""a/S3CRET" | findstr zz"#, r#"T=1 "S3CRET"#] {
            assert_eq!(first_word(line), "?", "{line:?}");
        }
        // A value assigned in front is never recorded, not even in part.
        assert_eq!(first_word("TOKEN=abc123 API_KEY=zzz ls -la"), "ls");
        assert_eq!(first_word("TOKEN=abc123"), "?");
        assert_eq!(first_word(r#"TOKEN="abc123"#), "?");
        assert_eq!(first_word("FOO=a&&git status"), "git");
        assert_eq!(first_word("FOO=a||git status"), "git");
        assert_eq!(first_word("FOO=a|cat"), "cat");
        assert_eq!(first_word(r#"f="/c/Program Files/LibreOffice/share/registry/main.xcd"; grep foo "$f""#), "grep");
        assert_eq!(first_word(r"sw=[System.Diagnostics.Stopwatch]::StartNew(); git status"), "git");
        // `cd <dir> && x` ran x. Only a plain folder and a plain word after `&&` are read; else the key is `cd`.
        assert_eq!(first_word("cd . && echo hi"), "echo");
        assert_eq!(first_word(r#"cd /d "C:\a b\x" && cargo test"#), "cargo");
        assert_eq!(first_word("cd ~/r\u{e9}pos && cd 'my app' && ./gradlew build"), "gradlew");
        assert_eq!(first_word("cd x && T=1 git status"), "git");
        // An escaped blank keeps one value in one word, with a `cd` or without.
        for line in [r"cd x && T=a\ S3CRET echo a", r"T=a\ S3CRET echo a"] {
            assert_eq!(first_word(line), "echo", "{line:?}");
        }
        // Each of these once gave a part of a folder, of an argument or of a value as the key.
        for line in [
            r"cd C:\work;S3CRET && echo a",
            "cd x;S3CRET && echo a",
            "cd ${D:-/c/my;S3CRET} && echo a",
            r#"cd "$(echo ";S3CRET")" && echo a"#,
            r#"cd "$(echo "&S3CRET")"; echo a"#,
            "cd '/c/my';S3CRET",
            r#"cd x; "S3CRET" | echo"#,
            "cd x; (#S3CRET",
            "cd x && ^S3CRET",
            "cd {a;S3CRET}",
            "cd (a;S3CRET)",
            "cd `a;S3CRET`",
            "cd a<b;S3CRET",
            "cd x && T=$(cat S3CRET) echo a",
            "cd x && T=$(echo S3CRET | base64) echo a",
            "cd x && T=`echo S3CRET x` echo a",
            "cd x && T=${U:-a S3CRET b} echo a",
            r#"cd x && T="$(cat "S3CRET k")" echo a"#,
            "cd x<<E\nS3CRET\nE",
            r"cd x;\;S3CRET",
            "cd x &&& S3CRET",
            "cd x,y;S3CRET",
            r#"cd "a`";S3CRET" && echo a"#,
            r#"cd "a\";S3CRET" && echo a"#,
            "cd 'my app;S3CRET' && echo a",
            "cd 'a';S3CRET && echo a",
            "cd app; 'hunter2pass' | gh auth login --with-token",
            r#"cd app; "hunter2pass" | findstr zz"#,
            "cd work;sub && cd",
            "cd work;sub & findstr /c:x nofile",
            "cd x<<E\n",
            "cd a;cd b\ngit status",
            r#"cd /d "C:\R&D\x" && cargo test"#,
        ] {
            assert_eq!(first_word(line), "cd", "{line:?}");
        }
        // A folder in double quotes ends at the next quote, also after a `\`.
        for line in ["cd \"C:\\my app\\\" && echo \"; S3CRET\"", "cd \"C:\\my app\\\" && echo \"\nS3CRET\""] {
            assert_eq!(first_word(line), "echo", "{line:?}");
        }
        // Where the folder ends is not plain: a part of it, or of an argument, would become the key.
        for line in [r"cd C:\R^&D\plans && echo a", r"cd R\&D/plans && echo a", r"cd C:\O'Brien && echo 'it; S3CRET'", r#"cd ~/"R&D"; make"#, "cd x;#S3CRET", "cd a`;S3CRET; echo a"] {
            assert_eq!(first_word(line), "cd", "{line:?}");
        }
        assert_eq!(first_word(r#"cd x && $env:TOKEN="abc123"; gh pr list"#), "cd");
        for alone in ["cd x", "cd \"C:\\a b\"\n", "cd x;", "cd x || echo no", "cd \"R&D && x"] {
            assert_eq!(first_word(alone), "cd", "{alone:?}");
        }
    }

    #[test]
    fn a_line_carries_sizes_and_timings_but_nothing_else() {
        let l = line(&Entry { tool: "run", key: "git".into(), ms: 12, code: 0, raw: 900, reply: 80, flags: "", client: None, tool_error: false });
        let v: serde_json::Value = serde_json::from_str(l.trim()).unwrap();
        assert_eq!(v["tool"], "run");
        assert_eq!(v["cmd"], "git");
        assert_eq!(v["in"], 900);
        assert_eq!(v["out"], 80);
        assert!(v.get("flags").is_none());
        assert!(l.ends_with('\n'));
    }

    #[test]
    fn since_accepts_days_hours_and_minutes() {
        assert_eq!(parse_since("7d"), Some(7 * 86_400));
        assert_eq!(parse_since("12h"), Some(12 * 3_600));
        assert_eq!(parse_since("30m"), Some(1_800));
        assert_eq!(parse_since("2"), Some(2 * 86_400));
        assert_eq!(parse_since("x"), None);
        assert_eq!(parse_since("5w"), None);
    }

    fn ledger_row(tool: &str, raw: u64, reply: u64, flags: &str, ts: u64) -> String {
        format!("{{\"ts\":{ts},\"tool\":\"{tool}\",\"cmd\":\"x\",\"ms\":1,\"code\":0,\"in\":{raw},\"out\":{reply},\"flags\":\"{flags}\"}}\n")
    }

    fn temp_ledger(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-stats-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("stats.jsonl")
    }

    /// Every row of `data`, bench ones included.
    fn totals(data: &str, floor: u64) -> Totals {
        scan(data, floor, true).t.shown(true)
    }

    #[test]
    fn counts_are_humanized() {
        assert_eq!(humanize(999), "999");
        assert_eq!(humanize(1500), "1.5k");
        assert_eq!(humanize(12_345), "12.3k");
        assert_eq!(humanize(690_000), "690k");
        assert_eq!(humanize(1_800_000), "1.8M");
    }

    #[test]
    fn the_line_shows_savings_and_hides_zero_stub_reads() {
        let data = ledger_row("run", 4000, 1000, "", 1) + &ledger_row("fs", 4000, 4000, "unchanged", 1);
        let line = format_line(&totals(&data, 0));
        assert_eq!(line, "qx \u{25b8} \u{2212}38% \u{b7} 2k\u{2192}1.2k tok \u{b7} cmds \u{2212}75% \u{b7} 1 stub reads \u{b7} 2 calls");
        let none = format_line(&totals(&ledger_row("run", 4000, 1000, "", 1), 0));
        assert_eq!(none, "qx \u{25b8} \u{2212}75% \u{b7} 1k\u{2192}250 tok \u{b7} cmds \u{2212}75% \u{b7} 1 calls");
    }

    #[test]
    fn an_empty_ledger_has_no_calls_yet() {
        assert_eq!(format_line(&totals("", 0)), "qx \u{25b8} no calls yet");
        assert_eq!(format_line(&totals("not json\n", 0)), "qx \u{25b8} no calls yet");
    }

    #[test]
    fn since_drops_older_lines() {
        let data = ledger_row("run", 100, 10, "", 50) + &ledger_row("run", 200, 20, "", 150);
        let t = totals(&data, 100);
        assert_eq!((t.calls, t.raw_bytes, t.reply_bytes), (1, 200, 20));
    }

    #[test]
    fn two_appends_add_up_and_the_first_seeds_existing_history_once() {
        let p = temp_ledger("seed");
        std::fs::write(&p, ledger_row("run", 100, 10, "", 1)).unwrap();
        append(&p, ledger_row("run", 200, 20, "", 2).as_bytes());
        append(&p, ledger_row("fs", 300, 30, "unchanged", 3).as_bytes());
        let t = read_totals(&p).unwrap().shown(true);
        assert_eq!((t.calls, t.raw_bytes, t.reply_bytes, t.cmd_raw_bytes, t.stub_reads), (3, 600, 60, 300, 1));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_call_adds_its_line_only_and_the_totals_still_count_it() {
        let p = temp_ledger("due");
        let row = ledger_row("run", 100, 10, "", 1);
        append(&p, row.as_bytes());
        let first = std::fs::read(sidecar(&p)).unwrap();
        append(&p, row.as_bytes());
        assert_eq!(std::fs::read(sidecar(&p)).unwrap(), first, "the sidecar was written for one more call");
        assert_eq!(read_totals(&p).unwrap().shown(true).calls, 2);
        // Past TOTALS_EVERY it is written again, and no row is counted twice.
        append(&p, row.repeat(TOTALS_EVERY as usize / row.len() + 1).as_bytes());
        append(&p, row.as_bytes());
        assert_ne!(std::fs::read(sidecar(&p)).unwrap(), first);
        append(&p, row.as_bytes());
        let rows = std::fs::read_to_string(&p).unwrap().lines().count() as u64;
        assert_eq!(read_totals(&p).unwrap().shown(true).calls, rows);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn no_row_is_missed_beside_an_older_qx() {
        let p = temp_ledger("older");
        let row = ledger_row("run", 100, 10, "", 1);
        // It has counted 5000 rows and its ledger is cut since. Each call appends its row and adds it to its totals.
        let mut theirs = Split::default();
        theirs.agents.calls = 5000;
        let mut older_call = || {
            std::fs::OpenOptions::new().append(true).create(true).open(&p).unwrap().write_all(row.as_bytes()).unwrap();
            theirs.add_rows(row.as_bytes());
            let mut v = theirs.to_json();
            v["v"] = TOTALS_V.into();
            std::fs::write(older_sidecar(&p), v.to_string()).unwrap();
        };
        for round in 1..=5 {
            older_call();
            for _ in 0..3 {
                append(&p, row.as_bytes());
            }
            assert_eq!(read_totals(&p).unwrap().shown(true).calls, 5000 + 4 * round);
        }
        // It cuts the ledger. All rows but its own last one were counted before.
        let limit = std::fs::metadata(&p).unwrap().len() + TOTALS_EVERY / 2;
        append_limited(&p, row.as_bytes(), limit);
        std::fs::write(&p, row.repeat(5)).unwrap();
        append_limited(&p, row.as_bytes(), limit);
        assert_eq!(read_totals(&p).unwrap().shown(true).calls, 5000 + 4 * 5 + 2);
        // Its totals are not taken up again when the newer ones cannot be read.
        std::fs::remove_file(sidecar(&p)).unwrap();
        std::fs::create_dir(sidecar(&p)).unwrap();
        assert_eq!(read_totals(&p), None);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn rotation_does_not_lower_the_totals() {
        let p = temp_ledger("rotate");
        let row = ledger_row("run", 100, 10, "", 1);
        for _ in 0..10 {
            append_limited(&p, row.as_bytes(), 500);
        }
        let t = read_totals(&p).unwrap().shown(true);
        assert_eq!((t.calls, t.raw_bytes), (10, 1000));
        assert!(std::fs::metadata(&p).unwrap().len() < 10 * row.len() as u64, "the ledger was not cut");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    fn scan_row(tool: &str, cmd: &str, raw: u64, reply: u64) -> String {
        format!("{{\"ts\":1,\"tool\":\"{tool}\",\"cmd\":\"{cmd}\",\"ms\":1,\"code\":0,\"in\":{raw},\"out\":{reply}}}\n")
    }

    #[test]
    fn workspace_scans_claim_no_savings_even_in_old_rows() {
        // Old `qx impact` rows logged every byte scanned as `in`: one call claimed 7 MB saved.
        let data = scan_row("cli", "impact", 7_000_000, 2000) + &scan_row("fs", "refs", 50_000, 100) + &ledger_row("run", 4000, 1000, "", 1);
        // A `run` of a program that happens to be called `context` (ConTeXt) keeps its savings.
        let data = data + &scan_row("run", "context", 50_000, 2000);
        let t = totals(&data, 0);
        assert_eq!((t.raw_bytes, t.reply_bytes, t.cmd_raw_bytes, t.cmd_reply_bytes), (56_100, 5100, 56_000, 5000));
    }

    #[test]
    fn a_sidecar_from_before_the_scan_fix_is_rebuilt_from_the_ledger() {
        let p = temp_ledger("legacy");
        std::fs::write(&p, scan_row("cli", "impact", 7_000_000, 2000)).unwrap();
        let old = r#"{"calls":1,"failed":0,"raw_bytes":7000000,"reply_bytes":2000,"cmd_raw_bytes":7000000,"cmd_reply_bytes":2000,"stub_reads":0}"#;
        std::fs::write(sidecar(&p), old).unwrap();
        append(&p, ledger_row("run", 400, 100, "", 2).as_bytes());
        let t = read_totals(&p).unwrap().shown(true);
        assert_eq!((t.calls, t.raw_bytes, t.reply_bytes), (2, 2400, 2100));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_json_object_carries_the_window() {
        let v: serde_json::Value = serde_json::from_str(&format_json(&totals(&ledger_row("run", 8, 4, "", 1), 0), 604_800)).unwrap();
        assert_eq!((v["calls"].as_u64(), v["raw_bytes"].as_u64(), v["since_secs"].as_u64()), (Some(1), Some(8), Some(604_800)));
    }

    fn client_row(client: Option<&str>, tool: &str, raw: u64, reply: u64) -> String {
        let c = client.map(|c| format!(",\"c\":\"{c}\"")).unwrap_or_default();
        format!("{{\"ts\":1,\"tool\":\"{tool}\",\"cmd\":\"x\",\"ms\":1,\"code\":0,\"in\":{raw},\"out\":{reply}{c}}}\n")
    }

    /// Two bench reads, two Claude Code calls, one omp call and one row from before rows had a client.
    fn mixed_ledger() -> String {
        client_row(Some("bench"), "fs", 48_001, 48_001)
            + &client_row(Some("bench"), "fs", 48_001, 48_001)
            + &client_row(Some("claude-code"), "fs", 3000, 1000)
            + &client_row(Some("claude-code"), "run", 1000, 500)
            + &client_row(Some("omp"), "run", 1000, 200)
            + &client_row(None, "run", 500, 100)
    }

    fn figures(t: Totals) -> (u64, u64, u64) {
        (t.calls, t.raw_bytes, t.reply_bytes)
    }

    #[test]
    fn a_line_names_the_client_only_when_it_is_known() {
        let row = |client| {
            let e = Entry { tool: "run", key: "git".into(), ms: 1, code: 0, raw: 9, reply: 3, flags: "", client, tool_error: false };
            serde_json::from_str::<serde_json::Value>(line(&e).trim()).unwrap()
        };
        assert_eq!(row(Some("bench"))["c"], "bench");
        assert_eq!(row(Some("claude-code"))["c"], "claude-code");
        assert!(row(None).get("c").is_none());
    }

    #[test]
    fn totals_leave_bench_out_and_all_puts_it_back() {
        let s = scan(&mixed_ledger(), 0, false);
        // The old row has no client and stays in the default figures.
        assert_eq!(figures(s.t.shown(false)), (4, 5500, 1800));
        assert_eq!(figures(s.t.shown(true)), (6, 101_502, 97_802));
        let rows = |s: &Scan| s.groups.values().map(|g| g.ms.len()).sum::<usize>();
        assert_eq!(rows(&s), 4);
        assert_eq!(rows(&scan(&mixed_ledger(), 0, true)), 6);
    }

    #[test]
    fn by_client_has_a_row_per_client_with_unknown_in_order_and_bench_last() {
        let table = format_clients(&scan(&mixed_ledger(), 0, false).clients);
        let rows: Vec<Vec<&str>> = table.lines().skip(1).map(|l| l.split_whitespace().collect()).collect();
        assert_eq!(
            rows,
            [
                ["claude-code", "2", "4000", "1500", "62%"],
                ["omp", "1", "1000", "200", "80%"],
                ["unknown", "1", "500", "100", "80%"],
                ["bench", "2", "96002", "96002", "0%"],
            ]
        );
    }

    #[test]
    fn the_widget_and_json_figures_leave_bench_out_unless_asked() {
        let p = temp_ledger("widget");
        std::fs::write(&p, mixed_ledger()).unwrap();
        append(&p, client_row(Some("bench"), "run", 100, 100).as_bytes());
        let (default, all) = (totals_for(Some(&p), 0, false), totals_for(Some(&p), 0, true));
        assert_eq!(figures(default.clone()), (4, 5500, 1800));
        assert_eq!(figures(all.clone()), (7, 101_602, 97_902));
        assert!(format_line(&default).ends_with("4 calls"));
        // Without the sidecar the same figures come from a scan of the ledger.
        std::fs::remove_file(sidecar(&p)).unwrap();
        assert_eq!((totals_for(Some(&p), 0, false), totals_for(Some(&p), 0, true)), (default, all));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_sidecar_from_before_the_bench_split_is_rebuilt_from_the_ledger() {
        let p = temp_ledger("split");
        std::fs::write(&p, mixed_ledger()).unwrap();
        append(&p, client_row(Some("omp"), "run", 10, 10).as_bytes());
        // Format 2 held one set of totals for every row; this stands in for it, with wrong figures.
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(sidecar(&p)).unwrap()).unwrap();
        v["v"] = 2.into();
        v["calls"] = 999.into();
        std::fs::write(sidecar(&p), v.to_string()).unwrap();
        append(&p, client_row(Some("bench"), "run", 5, 5).as_bytes());
        let t = read_totals(&p).unwrap();
        assert_eq!((t.agents.calls, t.bench.calls), (5, 3));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_qx_error_and_a_commands_exit_code_are_counted_apart() {
        let row = |tool, code, tool_error| line(&Entry { tool, key: "x".into(), ms: 1, code, raw: 1, reply: 1, flags: "", client: None, tool_error });
        // The last row is an old one: an `fs` failure with no `err`.
        let data = row("run", 0, false) + &row("run", 1, false) + &row("cli", 101, false) + &row("run", 1, true) + &row("fs", 1, true)
            + "{\"ts\":1,\"tool\":\"fs\",\"cmd\":\"read\",\"ms\":1,\"code\":1,\"in\":1,\"out\":1}\n";
        let t = totals(&data, 0);
        assert_eq!((t.calls, t.failed, t.tool_errors, t.nonzero_exits()), (6, 5, 3, 2));
        let v: serde_json::Value = serde_json::from_str(&format_json(&t, 0)).unwrap();
        assert_eq!((v["tool_errors"].as_u64(), v["nonzero_exits"].as_u64(), v["failed"].as_u64()), (Some(3), Some(2), Some(5)));
    }

    #[test]
    fn a_sidecar_without_qx_errors_keeps_its_totals_and_gets_them_from_the_ledger() {
        let p = temp_ledger("errors");
        std::fs::write(&p, client_row(None, "fs", 5, 5).replace("\"code\":0", "\"code\":1")).unwrap();
        append(&p, client_row(None, "run", 5, 5).as_bytes());
        // What an older qx leaves behind, with calls the ledger no longer holds.
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(sidecar(&p)).unwrap()).unwrap();
        v["calls"] = 999.into();
        v["failed"] = 40.into();
        v.as_object_mut().unwrap().remove("tool_errors");
        std::fs::write(sidecar(&p), v.to_string()).unwrap();
        append(&p, client_row(None, "run", 5, 5).as_bytes());
        let t = read_totals(&p).unwrap().agents;
        assert_eq!((t.calls, t.failed, t.tool_errors), (1000, 40, 1));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn the_median_of_an_odd_and_even_list() {
        assert_eq!(median(&mut [5, 1, 9]), 5);
        assert_eq!(median(&mut [4, 1, 9, 2]), 4);
    }

    #[test]
    fn a_rotation_waits_for_another_writer_and_keeps_its_line() {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("qx-stats-rotate-{}.jsonl", std::process::id()));
        let row = "x".repeat(99) + "\n";
        std::fs::write(&path, row.repeat((ROTATE_AT / 100 + 1) as usize)).unwrap();
        // Another qx process holds the ledger mid-append, as `append` does.
        let mut other = std::fs::OpenOptions::new().read(true).write(true).share_mode(1).open(&path).unwrap();
        let p = path.clone();
        let ours = std::thread::spawn(move || append(&p, b"ours\n"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        other.seek(SeekFrom::End(0)).unwrap();
        other.write_all(b"theirs\n").unwrap();
        drop(other);
        ours.join().unwrap();
        let data = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(sidecar(&path));
        assert!(data.ends_with("theirs\nours\n"), "another process's line was lost");
        assert!((data.len() as u64) < ROTATE_AT, "the file was not rotated");
    }
}
