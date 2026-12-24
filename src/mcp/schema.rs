//! What `tools/list` tells the model about `run` and `fs`.

use super::jobs::human;
use crate::client::{Client, Native, Structured};
use crate::client;
use serde_json::{json, Value};
use std::time::Duration;

/// Codex and Claude Code never show the model `structuredContent`, so advertising an
/// `outputSchema` for them would promise data that never arrives. Claude Code hides MCP
/// tools behind its tool search once they pass 10% of the context, and a model that must
/// look qx up first runs `Bash` instead: `anthropic/alwaysLoad` keeps both tools listed.
/// A server entry's own `"alwaysLoad": false` still wins.
fn fit_schema(schema: &mut Value, c: Client) {
    if let Value::Object(m) = schema {
        if c.spec().structured == Structured::Off {
            m.remove("outputSchema");
        }
        if c == Client::ClaudeCode {
            m.insert("_meta".into(), json!({ "anthropic/alwaysLoad": true }));
        }
    }
}

pub(super) const NO_PROJECT_CWD_TEXT: &str = "Your workspace or a folder in it; paths are relative to it.";
const PROJECT_CWD_TEXT: &str = "Working dir. Leave out for the project folder; pass it on every call for any other.";

pub(super) fn run_schema() -> Value {
    let c = client::current();
    let (cwd_text, cd) = match crate::fsops::project() {
        Some(_) => (PROJECT_CWD_TEXT, ""),
        None => (NO_PROJECT_CWD_TEXT, "`@cd <dir>` (default `cwd`; relative fs writes still need one), "),
    };
    let mut schema = json!({
        "name": "run",
        "title": "qx run",
        "description": format!(
            "Fast local command runner (replaces {}). `command` is the plain line, e.g. `python tools/x.py in.txt`: ls/cat/head/tail/wc/grep/sed/sort/cut/mkdir/rm/cp/mv/touch/which and pipes/chains run in-process, anything else in the shell it is written for, so add no `pwsh -Command`/`bash -c`. Inline code: `program`=`python`/`node`, `args`=[`-c`/`-e`, code]. Shortcuts: {}`@verify`/`@verify:fast`/`@test`/`@lint`/`@build`/`@check`/`@fmt`/`@status`/`@diff`/`@log`/`@hist`/`@hist:q`/`@show:k`/`@list`/`@drop:name`, `save` then `@name [args]` (persists, with its `cwd`), `cmds:[..]` (`parallel:true`). Output compacted/redacted; cuts save to `full_output`. Past `timeout_ms` (cap {}), continues as background job (`job`/`wait_ms`/`kill`; `kill_on_timeout` stops it).",
            c.native(Native::Shell),
            cd,
            human(Duration::from_millis(client::current().spec().wait_ms))
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "program": { "type": "string", "description": "Executable for `args`, not a shell." },
                "args": { "type": "array", "items": { "type": "string" }, "description": "Arg array (strings)." },
                "command": { "type": "string", "description": "Plain shell line (pipes/chains)." },
                "shell": { "type": "string", "enum": ["auto", "cmd", "bash", "powershell"], "default": "auto" },
                "cwd": { "type": "string", "description": cwd_text },
                "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Extra env vars." },
                "timeout_ms": { "type": "integer", "default": 120000, "description": "Wait ms before job (1000..3600000)." },
                "kill_on_timeout": { "type": "boolean", "description": "Kill at timeout instead of job." },
                "fresh": { "type": "boolean", "description": "Bypass passing test/lint replay." },
                "mode": { "type": "string", "enum": ["compact", "full"], "default": "compact" },
                "background": { "type": "boolean", "description": "Start as job immediately." },
                "job": { "type": "string", "description": "Job id or `list`." },
                "wait_ms": { "type": "integer", "description": "Wait ms on `job` (default 15000)." },
                "kill": { "type": "boolean", "description": "Kill `job`." },
                "save": { "type": "string", "description": "Save command as @name (persists across sessions)." },
                "cmds": { "type": "array", "items": { "anyOf": [{ "type": "string" }, { "type": "object" }] }, "description": "Batch commands (max 16)." },
                "parallel": { "type": "boolean", "description": "Run `cmds` concurrently (max 4)." },
                "stop_on_error": { "type": "boolean", "description": "Stop `cmds` on first fail (default true)." }
            }
        },
        "outputSchema": {
            "type": "object",
            "properties": {
                "blocked": { "type": "boolean" },
                "source": { "type": "string" },
                "exit_code": { "type": "integer" },
                "duration_ms": { "type": "integer" },
                "elapsed_ms": { "type": "integer" },
                "timed_out": { "type": "boolean" },
                "full_output": { "type": "string" },
                "job": { "type": "string" },
                "running": { "type": "boolean" },
                "truncated": { "type": "boolean" },
                "redactions": { "type": "integer" },
                "profile": { "type": "string" },
                "omitted_lines": { "type": "integer" },
                "stdout": { "type": "string" },
                "stderr": { "type": "string" },
                "guard_warning": { "type": ["string", "null"] },
                "error": { "type": "string" },
                "batch": { "type": "boolean" },
                "count": { "type": "integer" },
                "failed": { "type": "integer" },
                "skipped": { "type": "integer" },
                "items": { "type": "array", "items": { "type": "object" } }
            }
        }
    });
    fit_schema(&mut schema, c);
    schema
}

pub(super) fn fs_schema() -> Value {
    let c = client::current();
    let (cwd_text, pass_cwd) = match crate::fsops::project() {
        Some(_) => (PROJECT_CWD_TEXT, ""),
        None => ("Working dir (defaults to last).", " Pass `cwd`."),
    };
    let mut schema = json!({
        "name": "fs",
        "title": "qx fs",
        "description": format!("In-process workspace files & images (replaces {}). ops: read", c.natives(&[Native::Read, Native::Write, Native::Edit, Native::Glob, Native::Grep])) + " (files/dirs/images, `symbol` slice, unchanged stub), image (unchanged/pixel-identical stub=0 tok, 1024px default, `paths` 2..9 tight contact sheet, `diff_crop`/`crop`/`detail=full`), write (prior read to overwrite), edit (unique `old_string` or `symbol`), glob, grep (regex), list, stat, outline, orient, symbols, refs, diff_symbols, context (byte-budgeted bundle), impact (transitive callers + tests), history. Batch via `ops:[..]` (max 32), `paths:[..]`, `edits:[..]`." + pass_cwd,
        "inputSchema": {
            "type": "object",
            "properties": {
                "op": { "type": "string", "enum": ["read", "image", "write", "edit", "glob", "grep", "list", "stat", "outline", "orient", "symbols", "refs", "diff_symbols", "context", "impact", "history"], "description": "Default read; a lone `pattern` is grep, or glob when shaped like `**/*.rs`." },
                "cwd": { "type": "string", "description": cwd_text },
                "path": { "type": "string", "description": "File or dir (default '.'); `f:10-40` or `f:10` reads those lines." },
                "content": { "type": "string" },
                "old_string": { "type": "string" },
                "new_string": { "type": "string" },
                "replace_all": { "type": "boolean" },
                "ops": { "type": "array", "items": { "type": "object" } },
                "paths": { "type": "array", "items": { "type": "string" } },
                "edits": { "type": "array", "items": { "type": "object" } },
                "pattern": { "type": "string", "description": "glob pattern, grep regex, or symbol/rev." },
                "include": { "type": "string", "description": "File glob filter." },
                "offset": { "type": "integer", "description": "1-based start line; -N = last N lines." },
                "limit": { "type": "integer", "description": "Max lines/items (read cap 2000; context bytes; impact depth)." },
                "max_results": { "type": "integer", "description": "Result cap (glob/impact/orient)." },
                "max_matches": { "type": "integer", "description": "grep match cap (default 250)." },
                "max_line_chars": { "type": "integer", "description": "Clip line length (default 2000)." },
                "ignore_case": { "type": "boolean" },
                "fresh": { "type": "boolean", "description": "Bypass unchanged stub." },
                "symbol": { "type": "string", "description": "Slice or replace named symbol." },
                "literal": { "type": "boolean", "description": "Plain-text grep." },
                "all": { "type": "boolean", "description": "Include ignored/generated dirs." },
                "n": { "type": "integer", "description": "history count (default 20)." },
                "grep": { "type": "string", "description": "history substring filter." },
                "searches": { "type": "boolean", "description": "history searches only." },
                "show": { "type": "string", "description": "history entry key." },
                "detail": { "type": "string", "enum": ["low", "medium", "high", "full", "diff"], "description": "image tier (low=768, medium=1024, high/full=1568, diff=auto-crop)." },
                "max_edge": { "type": "integer", "description": "image max long edge px (128..1568)." },
                "crop": { "type": "array", "items": { "type": "integer" }, "description": "image native crop [x,y,w,h]." },
                "diff_crop": { "type": "boolean", "description": "image auto-crop changed bbox." },
                "changed_only": { "type": "boolean", "description": "contact sheet: skip unchanged tiles." }
            },
            "required": []
        },
        "outputSchema": {
            "type": "object",
            "properties": {
                "op": { "type": "string" },
                "path": { "type": "string" },
                "file_path": { "type": "string" },
                "code": { "type": "string" },
                "count": { "type": "integer" },
                "shown": { "type": "integer" },
                "files": { "type": "integer" },
                "lines": { "type": "integer" },
                "total_lines": { "type": "integer" },
                "end_line": { "type": "integer" },
                "truncated": { "type": "boolean" },
                "scan_capped": { "type": "boolean" },
                "skipped_binary": { "type": "integer" },
                "skipped_large": { "type": "integer" },
                "created": { "type": "boolean" },
                "replacements": { "type": "integer" },
                "bytes": { "type": "integer" },
                "duration_ms": { "type": "integer" },
                "failed": { "type": "integer" },
                "skipped": { "type": "integer" },
                "results": { "type": "array", "items": { "type": "object" } },
                "fallback": { "type": "string" }
            }
        }
    });
    fit_schema(&mut schema, c);
    schema
}
