//! Reading a `run` call's fields: a field of the wrong type is an error, never a default.

use crate::exec;
use serde_json::{json, Value};

/// The command line the digest classifies. Plain words stop after four args (long paths and
/// test names would only confuse the classifier), but every `-flag` counts: `-- --nocapture`
/// and `-s` ask for the output itself.
pub(crate) fn run_label(program: Option<&str>, args: &[String], cmdline: Option<&str>) -> String {
    let Some(p) = program else {
        return cmdline.unwrap_or("").to_string();
    };
    let base = p.rsplit(['\\', '/']).next().unwrap_or(p);
    let base = base.len().checked_sub(4).filter(|&i| base.is_char_boundary(i) && base[i..].eq_ignore_ascii_case(".exe")).map_or(base, |i| &base[..i]);
    let mut l = base.to_string();
    for (i, a) in args.iter().enumerate() {
        if !(a.starts_with('-') || (i < 4 && l.len() <= 80)) {
            continue;
        }
        if l.len() >= 400 {
            break;
        }
        l.push(' ');
        l.push_str(a);
    }
    l
}

/// A string argument under any of the names a model may use (dsh's own shell tool says `workdir`).
pub(super) fn text_arg<'a>(args: &'a Value, keys: &[&str]) -> Result<Option<&'a str>, String> {
    for key in keys {
        match args.get(*key) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => return Ok(Some(s.as_str())),
            Some(other) => return Err(format!("`{key}` must be a string, got {other}")),
        }
    }
    Ok(None)
}

/// Whole numbers arrive as `5000`, `5000.0` or `"5000"`; anything else is an error, because guessing
/// a time limit is worse than asking.
pub(super) fn number_arg(args: &Value, keys: &[&str]) -> Result<Option<u64>, String> {
    for key in keys {
        let Some(v) = args.get(*key).filter(|v| !v.is_null()) else { continue };
        let whole = v
            .as_u64()
            .or_else(|| v.as_f64().filter(|f| *f >= 0.0 && f.fract() == 0.0 && *f < 1e15).map(|f| f as u64))
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
        return match whole {
            Some(n) => Ok(Some(n)),
            None => Err(format!("`{key}` must be a whole number, got {v}")),
        };
    }
    Ok(None)
}

pub(super) fn flag_arg(args: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| match args.get(*k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

/// Every key `run` reads, with the alternate spellings clients use (see `text_arg`, `number_arg`).
pub(super) const RUN_KEYS: &[&str] = &[
    "program", "args", "command", "shell", "cwd", "workdir", "env", "timeout_ms", "timeoutMs", "kill_on_timeout", "mode",
    "background", "run_in_background", "job", "wait_ms", "kill", "fresh",
    "save", "cmds", "parallel", "stop_on_error",
    // Other agents' shell tools carry it; a note about the command, harmless to ignore.
    "description",
];

/// What a call runs, and what a macro saves.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Cmd {
    Direct { program: String, args: Vec<String> },
    Shell { command: String, shell: String },
}

impl Cmd {
    /// The command of a call or of one `cmds` item. An empty `program` or `command` is an absent one.
    pub(super) fn of(args: &Value) -> Result<Option<Cmd>, String> {
        let text = |key: &str| text_arg(args, &[key]).map(|t| t.filter(|t| !t.trim().is_empty()).map(str::to_string));
        let (program, command, list) = (text("program")?, text("command")?, args_list(args)?);
        match (program, command) {
            (Some(_), Some(_)) => Err("give `program` + `args`, or `command`, not both".into()),
            (Some(program), None) => Ok(Some(Cmd::Direct { program, args: list })),
            // `{"command":"git stash","args":["pop"]}` would otherwise run `git stash`.
            (None, _) if !list.is_empty() => {
                Err("`args` go with `program`; with `command`, put the arguments in the command line".into())
            }
            (None, Some(command)) => {
                let shell = args.get("shell").and_then(Value::as_str).unwrap_or("auto").to_string();
                Ok(Some(Cmd::Shell { command, shell }))
            }
            (None, None) => Ok(None),
        }
    }

    /// One line for the guard's log, the history and the reader. Not for running: arguments are joined unquoted.
    pub(super) fn text(&self) -> String {
        match self {
            Cmd::Direct { program, args } => std::iter::once(program).chain(args).map(String::as_str).collect::<Vec<_>>().join(" "),
            Cmd::Shell { command, .. } => command.clone(),
        }
    }

    pub(super) fn label(&self) -> String {
        match self {
            Cmd::Direct { program, args } => run_label(Some(program), args, None),
            Cmd::Shell { command, .. } => run_label(None, &[], Some(command)),
        }
    }
}

/// `{"program":"pwsh","command":"<line>"}` names the shell the line is for: the same call as
/// `{"shell":"powershell","command":"<line>"}`. Any other program beside a `command` stays an error,
/// since nothing says which of the two should run.
pub(super) fn fold_shell_program(call: &Value) -> Option<Value> {
    let text = |k: &str| call.get(k).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
    let shell = match text("program")?.to_ascii_lowercase().trim_end_matches(".exe") {
        "pwsh" | "powershell" => "powershell",
        "bash" | "sh" => "bash",
        "cmd" => "cmd",
        _ => return None,
    };
    text("command")?;
    if args_list(call).map_or(true, |l| !l.is_empty()) {
        return None;
    }
    if text("shell").is_some_and(|s| s != "auto" && exec::shell_for("", s) != shell) {
        return None;
    }
    let mut call = call.as_object()?.clone();
    call.remove("program");
    call.insert("shell".into(), json!(shell));
    Some(Value::Object(call))
}

fn args_list(args: &Value) -> Result<Vec<String>, String> {
    match args.get("args") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => {
            let mut list = Vec::with_capacity(a.len());
            for (i, x) in a.iter().enumerate() {
                match x.as_str() {
                    Some(s) => list.push(s.to_string()),
                    None => return Err(format!("args[{i}] must be a string, got {x}")),
                }
            }
            Ok(list)
        }
        Some(Value::String(s)) => Ok(crate::guard::args_from_text(s)),
        Some(_) => Err("`args` must be an array of strings".into()),
    }
}

/// `env`: an object of strings. A name with `=` or nothing in it cannot be an environment variable.
pub(super) fn env_arg(args: &Value) -> Result<Vec<(String, String)>, String> {
    let m = match args.get("env") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(other) => return Err(format!("`env` must be an object of strings, got {other}")),
    };
    m.iter()
        .map(|(k, v)| match v.as_str() {
            _ if k.is_empty() || k.contains(['=', '\0']) => Err(format!("`env` name {k:?} is not a valid variable name")),
            Some(s) if !s.contains('\0') => Ok((k.clone(), s.to_string())),
            _ => Err(format!("`env.{k}` must be a string, got {v}")),
        })
        .collect()
}
