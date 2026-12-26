//! `@name` lines: built-in verbs, history, saved commands.

use super::args::Cmd;
use super::macros::{drop_macro, list_macro_names, load_macro, macro_store, macros_path, saved_cmd_desc, sync_macros};
use crate::reply::Reply;
use crate::redact;
use serde_json::json;
use std::path::Path;

// `build`, `check` and `fmt` are not reserved: a macro saved under one of those names before they
// became verbs keeps working and wins over the detected command (see `detected_verb`).
pub(super) const RESERVED_VERBS: &[&str] = &["verify", "verify:fast", "test", "lint", "status", "diff", "log", "cd", "hist", "list", "macros"];
const CMD_AT_BUILTINS: &[&str] = &[
    "echo", "cls", "dir", "set", "ver", "rem", "exit", "type", "del", "copy", "move", "md",
    "mkdir", "rd", "rmdir", "call", "for", "if", "goto", "pause", "pushd", "popd", "title",
    "color", "prompt", "path",
];

fn ci_prefix_rest<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    name.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &name[prefix.len()..])
}

fn drop_prefix_rest(name: &str) -> Option<&str> {
    ci_prefix_rest(name, "drop:")
}

/// `@build`, `@check` or `@fmt`, unless a macro saved under that name takes it.
fn detected_verb(name: &str) -> Option<&'static str> {
    let verb = ["build", "check", "fmt"].into_iter().find(|v| v.eq_ignore_ascii_case(name))?;
    load_macro(name).is_none().then_some(verb)
}

pub(super) fn valid_macro_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
        && !RESERVED_VERBS.iter().any(|v| v.eq_ignore_ascii_case(name))
        && drop_prefix_rest(name).is_none()
        && ci_prefix_rest(name, "hist:").is_none()
        && ci_prefix_rest(name, "show:").is_none()
}

pub(super) fn builtin_git_verb(name: &str) -> Option<&'static [&'static str]> {
    match name.to_ascii_lowercase().as_str() {
        "status" => Some(&["status", "-sb"]),
        "diff" => Some(&["diff"]),
        "log" => Some(&["log", "-n", "10", "--oneline", "--decorate=short"]),
        _ => None,
    }
}

pub(super) fn is_cmd_at_builtin(name: &str) -> bool {
    CMD_AT_BUILTINS.iter().any(|b| b.eq_ignore_ascii_case(name))
}

/// `@name` optionally followed by whitespace and trailing arguments (`@diff --stat`, `@test foo::bar`).
/// Declines lines containing shell metacharacters so pipelines, chains, redirects, and expansions
/// still go to `shell_plan` / shell untouched.
pub(super) fn macro_ref_with_args(cmd: &str) -> Option<(&str, &str)> {
    let t = cmd.trim();
    let rest = t.strip_prefix('@')?;
    let (head, tail) = match rest.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if !tail.is_empty() && tail.contains(['|', '>', '<', ';', '&', '`', '$', '%', '\n', '\r']) {
        return None;
    }
    let max_len = if drop_prefix_rest(head).is_some() { 37 } else { 32 };
    (!head.is_empty()
        && head.len() <= max_len
        && head.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':')))
    .then_some((head, tail))
}

type Argv = (String, Vec<String>);

/// What an `@` line stands for. Where a call or a `cmds` item may use each is the caller's to say. `@cd` is not
/// here: it has to work while the default folder is gone (see `cd_arg`).
pub(super) enum Shortcut<'a> {
    Drop(&'a str),
    /// The filter; empty for all.
    Hist(&'a str),
    Show(&'a str),
    List,
    /// The commands a built-in verb runs here: at least one.
    Verb(Vec<Argv>),
    Saved { name: &'a str, cmd: Cmd, cwd: Option<String> },
}

/// Reads `line` as a shortcut for work in `dir`. `None`: an ordinary line for a shell.
pub(super) fn shortcut<'a>(line: &'a str, dir: &Path) -> Result<Option<Shortcut<'a>>, String> {
    let Some(rest) = line.trim().strip_prefix('@') else { return Ok(None) };
    if let Some(name) = drop_prefix_rest(rest) {
        return Ok(Some(Shortcut::Drop(name)));
    }
    if let Some(key) = ci_prefix_rest(rest, "show:") {
        return Ok(Some(Shortcut::Show(key.trim())));
    }
    if let Some(query) = ci_prefix_rest(rest, "hist:") {
        return if query.len() > 64 { Err("@hist:<query> must be at most 64 bytes".into()) } else { Ok(Some(Shortcut::Hist(query.trim()))) };
    }
    let Some((name, tail)) = macro_ref_with_args(line) else { return Ok(None) };
    if name.eq_ignore_ascii_case("hist") {
        return if tail.is_empty() { Ok(Some(Shortcut::Hist(""))) } else { Err("use @hist:<query> (no space) to filter history".into()) };
    }
    let extra = if tail.is_empty() { Vec::new() } else { crate::guard::args_from_text(tail) };
    if matches!(name, "list" | "macros") {
        return if extra.is_empty() { Ok(Some(Shortcut::List)) } else { Err(format!("@{name} takes no arguments")) };
    }
    if let Some(mut steps) = verb_steps(name, dir) {
        if steps.is_empty() {
            return Err(format!("@{name}: no matching step detected in {} (call `@list` to inspect)", dir.display()));
        }
        if !extra.is_empty() && (steps.len() != 1 || name.starts_with("verify")) {
            return Err(format!("@{name} accepts extra args only when one step is detected (got {})", steps.len()));
        }
        steps[0].1.extend(extra);
        return Ok(Some(Shortcut::Verb(steps)));
    }
    match load_macro(name) {
        Some((Cmd::Shell { .. }, _)) if !extra.is_empty() => {
            Err(format!("@{name} was saved as a shell line; save with `program`+`args` to pass extra arguments"))
        }
        Some((mut cmd, cwd)) => {
            if let Cmd::Direct { args, .. } = &mut cmd {
                args.extend(extra);
            }
            Ok(Some(Shortcut::Saved { name, cmd, cwd }))
        }
        None if !extra.is_empty() || is_cmd_at_builtin(name) => Ok(None),
        None => {
            let saved = list_macro_names();
            let saved = if saved.is_empty() { String::new() } else { format!("; saved: {}", saved.join(", ")) };
            let cd = if crate::fsops::project().is_some() { "" } else { "@cd, " };
            Err(format!("unknown shortcut @{name} (built-in: {cd}@verify, @verify:fast, @test, @lint, @build, @check, @fmt, @status, @diff, @log, @hist, @hist:<q>, @show:<k>, @list, @drop:<name>{saved})"))
        }
    }
}

/// The commands a built-in verb runs in `dir`, none when the project has no such step. `None`: not a verb.
fn verb_steps(name: &str, dir: &Path) -> Option<Vec<Argv>> {
    if let Some(args) = builtin_git_verb(name) {
        return Some(vec![("git".into(), args.iter().map(|a| (*a).to_string()).collect())]);
    }
    let steps = match detected_verb(name) {
        Some(verb) => crate::verify::detect_verb_step(dir, verb).into_iter().collect(),
        // Reads the project's manifests, so only for a name that asks for them.
        None if matches!(name, "verify" | "verify:fast" | "test" | "lint") => filter_verify_steps(name, &crate::verify::detect_verify_plan(dir, false))?,
        None => return None,
    };
    Some(steps.into_iter().map(|s| (s.program, s.args)).collect())
}

pub(super) fn filter_verify_steps(verb: &str, plan: &crate::verify::VerifyPlan) -> Option<Vec<crate::verify::VerifyStep>> {
    use crate::verify::VerifyKind;
    match verb {
        "verify" => Some(plan.steps.clone()),
        "verify:fast" => Some(plan.steps.iter().filter(|s| s.kind != VerifyKind::Test).cloned().collect()),
        "test" => Some(plan.steps.iter().filter(|s| s.kind == VerifyKind::Test).cloned().collect()),
        "lint" => Some(plan.steps.iter().filter(|s| s.kind == VerifyKind::Lint).cloned().collect()),
        _ => None,
    }
}

pub(super) fn list_macros_reply(dir: &Path) -> Reply {
    let plan = crate::verify::detect_verify_plan(dir, false);
    let mut out = String::from("built-in git verbs: @status, @diff, @log (accept extra args)\n");
    let cd = if crate::fsops::project().is_some() { "" } else { "@cd <dir>, " };
    out.push_str(&format!("session/memory verbs: {cd}@hist, @hist:<query>, @show:<key>\n"));
    let path = macros_path();
    let saved = {
        let mut g = macro_store().lock().unwrap_or_else(|e| e.into_inner());
        sync_macros(&mut g, path.as_deref());
        g.entries.clone()
    };
    let mut verbs = String::new();
    for verb in ["verify", "verify:fast", "test", "lint"] {
        let steps = filter_verify_steps(verb, &plan).unwrap_or_default();
        if !steps.is_empty() {
            let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
            verbs.push_str(&format!("  @{verb}: {}\n", labels.join(" && ")));
        }
    }
    // A saved macro of the same name wins over a detected `@build`/`@check`/`@fmt`.
    for verb in ["build", "check", "fmt"] {
        if saved.iter().any(|e| e.name == verb) {
            continue;
        }
        if let Some(st) = crate::verify::detect_verb_step(dir, verb) {
            verbs.push_str(&format!("  @{verb}: {}\n", st.label));
        }
    }
    if verbs.is_empty() {
        out.push_str("built-in project verbs: (no supported manifest in cwd)\n");
    } else {
        out.push_str(&format!("built-in project verbs ({}):\n{verbs}", plan.ecosystems.join(", ")));
    }
    if saved.is_empty() {
        out.push_str("saved macros: (none; pass `save: \"name\"` on any `run` call)\n");
    } else {
        let do_redact = redact::mode() != redact::Mode::Off;
        out.push_str("saved macros (`@drop:<name>` removes one):\n");
        for e in saved {
            let raw_desc = saved_cmd_desc(&e.cmd);
            let desc = if do_redact { redact::redact(&raw_desc).0 } else { raw_desc };
            let tag = if e.persisted { "" } else { " (session)" };
            let cwd_tag = match e.cwd {
                Some(c) => format!(" [in {}]", if do_redact { redact::redact(&c).0 } else { c }),
                None => String::new(),
            };
            out.push_str(&format!("  @{}{tag}: {desc}{cwd_tag}\n", e.name));
        }
    }
    Reply::new(out, json!({"source": "macros", "exit_code": 0}))
}

pub(super) fn drop_reply(name: &str) -> Result<Reply, String> {
    if !valid_macro_name(name) {
        return Err(format!("invalid macro name {name:?} for @drop"));
    }
    if !drop_macro(name)? {
        return Err(format!("unknown saved macro @{name}"));
    }
    Ok(Reply::new(format!("[qx] removed @{name}\n"), json!({"source": "macros", "exit_code": 0})))
}
