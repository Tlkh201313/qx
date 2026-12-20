//! Unified shell-free command plan & in-process pipeline engine.
//!
//! Parses safe POSIX/auto command lines — including single-quoted literals, double-quoted regexes,
//! `;`/`&&`/`||` chains, `cd <dir>`, `2>/dev/null`, `2>&1`, safe single-dir `*`/`?` globs, and
//! `|` pipelines into in-process filters (`head`, `tail`, `grep`, `wc`, `sed`, `cut`, `sort`,
//! `uniq`, `tr`, `cat`) — and runs them without spawning `bash.exe`, `cmd.exe` or `powershell.exe`.
//!
//! Conservative invariant: the entire line is validated up front before step 0 runs. Any syntax,
//! flag, variable expansion, file redirection or subtle edge case this engine does not model
//! faithfully returns `None`, leaving the real shell to execute the original line untouched.

use crate::{builtin, exec, npm};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChainOp {
    First,
    Seq,
    And,
    Or,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StderrMode {
    Keep,
    Drop,
    MergeStdout,
}

#[derive(Clone, Debug)]
struct Word {
    text: String,
    has_unquoted_glob: bool,
    was_quoted: bool,
    /// True when this word expanded `HOME`/`TEMP`/`TMP` on Windows (MSYS2 rewrites those to
    /// POSIX paths like `/c/Users/...` or `/tmp`), so only file-path built-ins may consume it.
    used_msys_env: bool,
}

#[derive(Clone, Debug)]
struct Stage {
    envs: Vec<(String, String)>,
    program: String,
    args: Vec<Word>,
    stderr: StderrMode,
}

impl Stage {
    fn plain_args(&self) -> Vec<String> {
        self.args.iter().map(|w| w.text.clone()).collect()
    }
}

#[derive(Clone, Debug)]
struct Step {
    op_before: ChainOp,
    stages: Vec<Stage>,
}

#[derive(Clone, Debug)]
pub(crate) struct Plan {
    steps: Vec<Step>,
    bash_semantics: bool,
}

/// Spawn-slot acquisition callback receiving the remaining hard timeout.
pub type SlotAcquire<'a> = &'a dyn Fn(Option<Duration>) -> Result<Box<dyn std::any::Any>, String>;

/// Runtime hooks shared by both MCP (`mcp.rs`) and CLI (`main.rs`) callers.
pub struct RunContext<'a> {
    pub shell: &'a str,
    pub base_envs: &'a [(String, String)],
    pub base_cwd: Option<&'a Path>,
    pub hard: Option<Duration>,
    /// Optional spawn-slot gate invoked right before spawning any real OS child process.
    /// Receives the remaining hard timeout so slot waits never exceed the command's budget.
    pub acquire_slot: Option<SlotAcquire<'a>>,
}

#[derive(Debug)]
enum Tok {
    Op(OpKind),
    StderrDrop,
    StderrMerge,
    Word(Word),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OpKind {
    Seq,
    And,
    Or,
    Pipe,
}

const SHELL_KEYWORDS: &[&str] = &[
    "for", "while", "until", "if", "then", "else", "elif", "fi", "do", "done", "case", "esac",
    "in", "function", "export", "set", "unset", "local", "declare", "readonly", "typeset",
    "source", ".", "eval", "exec", "shift", "trap", "alias", "unalias", "ulimit", "umask", "wait",
    "jobs", "fg", "bg", "return", "exit", "test", "[", "[[", "read", "printf", "pushd", "popd",
    "dirs", "hash", "type", "command", "builtin", "time", "!", ":",
];

const SAFE_ENV_VARS: &[&str] = &["TEMP", "TMP", "LOCALAPPDATA", "APPDATA", "USERPROFILE", "HOME"];
/// Env vars MSYS2 rewrites to POSIX paths (`conv_envvars`) when Git Bash starts on Windows.
/// `LOCALAPPDATA`, `APPDATA` and `USERPROFILE` stay verbatim Windows paths in Git Bash.
const MSYS_CONVERTED_ENV_VARS: &[&str] = &["HOME", "TEMP", "TMP"];
const PATH_ONLY_ENV_BUILTINS: &[&str] = &[
    "cd", "ls", "cat", "head", "tail", "wc", "mkdir", "rm", "cp", "mv", "touch", "stat",
];

fn env_is_set(name: &str, base_envs: &[(String, String)]) -> bool {
    base_envs.iter().any(|(k, _)| {
        if cfg!(windows) {
            k.eq_ignore_ascii_case(name)
        } else {
            k == name
        }
    }) || std::env::var_os(name).is_some()
}

fn resolve_safe_env(name: &str, base_envs: &[(String, String)]) -> Option<String> {
    if !SAFE_ENV_VARS.contains(&name) {
        return None;
    }
    let val = base_envs
        .iter()
        .rev()
        .find(|(k, _)| {
            if cfg!(windows) {
                k.eq_ignore_ascii_case(name)
            } else {
                k == name
            }
        })
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(name).ok())?;
    if val.is_empty() || val.contains(['\0', '\r', '\n']) {
        return None;
    }
    Some(val)
}

/// Expand `$NAME` / `${NAME}` strictly for read-only directory vars in `SAFE_ENV_VARS`.
/// Unquoted expansions reject values containing whitespace or shell metachars so Bash
/// word-splitting/globbing never diverges.
fn expand_safe_dollar(
    line: &str,
    start: usize,
    base_envs: &[(String, String)],
    in_dq: bool,
) -> Option<(String, usize, bool)> {
    let bytes = line.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let (name, end) = if bytes.get(start + 1) == Some(&b'{') {
        let close = line[start + 2..].find('}')?;
        let name = &line[start + 2..start + 2 + close];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        (name, start + 2 + close + 1)
    } else {
        let mut j = start + 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        if j == start + 1 {
            return None;
        }
        (&line[start + 1..j], j)
    };
    let val = resolve_safe_env(name, base_envs)?;
    if !in_dq
        && (env_is_set("IFS", base_envs)
            || val.chars().any(|c| {
                c.is_whitespace()
                    || matches!(c, '*' | '?' | '[' | ']' | '\'' | '"' | '`' | '$' | '&' | '|' | ';' | '<' | '>' | '(' | ')')
            }))
    {
        return None;
    }
    let used_msys_env = cfg!(windows) && MSYS_CONVERTED_ENV_VARS.contains(&name) && val.contains(['\\', ':']);
    Some((val, end, used_msys_env))
}

#[cfg(windows)]
fn msys_drive_path(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
        let drive = (b[1] as char).to_ascii_uppercase();
        let rest = if b.len() == 2 { "/" } else { &s[2..] };
        return Some(format!("{drive}:{rest}"));
    }
    None
}

#[cfg(not(windows))]
fn msys_drive_path(_s: &str) -> Option<String> {
    None
}

/// Tokenize a single-line shell command conservatively. Returns `None` on any shell syntax that
/// requires a real shell (variables outside `SAFE_ENV_VARS`, subshells, file redirects, unclosed/ambiguous quotes, etc.).
fn tokenize(
    line: &str,
    auto_shell: bool,
    bash_semantics: bool,
    base_envs: &[(String, String)],
) -> Option<Vec<Tok>> {
    if line.contains(['\n', '\r']) {
        return None;
    }
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut toks = Vec::new();
    while i < n {
        while i < n && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        match bytes[i] {
            b';' => {
                toks.push(Tok::Op(OpKind::Seq));
                i += 1;
                continue;
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                toks.push(Tok::Op(OpKind::And));
                i += 2;
                continue;
            }
            b'&' => return None,
            b'|' if bytes.get(i + 1) == Some(&b'|') => {
                toks.push(Tok::Op(OpKind::Or));
                i += 2;
                continue;
            }
            b'|' => {
                toks.push(Tok::Op(OpKind::Pipe));
                i += 1;
                continue;
            }
            _ => {}
        }

        // Check standalone stderr redirects (`2>/dev/null`, `2>nul`, `2>&1`) before word scan.
        let rest = &line[i..];
        if let Some(len) = stderr_drop_len(rest) {
            toks.push(Tok::StderrDrop);
            i += len;
            continue;
        }
        if let Some(len) = stderr_merge_len(rest) {
            toks.push(Tok::StderrMerge);
            i += len;
            continue;
        }

        let start_i = i;
        // Unquoted `#` at word start begins a shell comment; leave comments to the real shell.
        if bytes[i] == b'#' {
            return None;
        }
        let mut text = String::new();
        let mut has_unquoted_glob = false;
        let mut had_quote = false;
        let mut used_msys_env = false;
        while i < n && !matches!(bytes[i], b' ' | b'\t' | b';' | b'|' | b'&') {
            match bytes[i] {
                b'\'' => {
                    let close = line[i + 1..].find('\'')?;
                    let after = i + 1 + close + 1;
                    // PowerShell treats `''` inside/adjacent single quotes as an escaped quote;
                    // bash concatenates two single-quoted spans. Decline under `auto`.
                    if auto_shell && bytes.get(after) == Some(&b'\'') {
                        return None;
                    }
                    text.push_str(&line[i + 1..i + 1 + close]);
                    had_quote = true;
                    i = after;
                }
                b'"' => {
                    let mut j = i + 1;
                    while j < n && bytes[j] != b'"' {
                        match bytes[j] {
                            b'$' if bash_semantics => {
                                let (val, end, msys) = expand_safe_dollar(line, j, base_envs, true)?;
                                used_msys_env |= msys;
                                text.push_str(&val);
                                j = end;
                            }
                            b'$' | b'`' | b'%' => return None,
                            // Under Bash (`!auto_shell` or `auto` routed to Bash), POSIX decodes
                            // `\"` -> `"` and `\\` -> `\`; `\$` / `` \` `` stay declined.
                            // Other backslashes (`\|`, `\(`, `\w`, `C:\a`) stay verbatim in Bash.
                            b'\\' => match bytes.get(j + 1) {
                                Some(b'"' | b'\\') if bash_semantics => {
                                    text.push(bytes[j + 1] as char);
                                    j += 2;
                                    continue;
                                }
                                Some(b'"' | b'\\' | b'$' | b'`') => return None,
                                _ => {
                                    text.push('\\');
                                    j += 1;
                                    continue;
                                }
                            },
                            _ => {
                                let ch = line[j..].chars().next()?;
                                text.push(ch);
                                j += ch.len_utf8();
                            }
                        }
                    }
                    if j >= n {
                        return None;
                    }
                    had_quote = true;
                    i = j + 1;
                }
                b'\\' => {
                    // Explicit bash/sh interprets every unquoted `\`; under `auto`, reject escapes
                    // before shell metachars, wildcards, comments, or trailing EOF while keeping
                    // Windows path separators (`src\main.rs`) literal.
                    if !auto_shell
                        || matches!(
                            bytes.get(i + 1),
                            None | Some(b' ' | b'\t' | b'\'' | b'"' | b'\\' | b';' | b'|' | b'&' | b'*' | b'?' | b'#')
                        )
                    {
                        return None;
                    }
                    text.push('\\');
                    i += 1;
                }
                b'$' if bash_semantics => {
                    let (val, end, msys) = expand_safe_dollar(line, i, base_envs, false)?;
                    used_msys_env |= msys;
                    text.push_str(&val);
                    i = end;
                }
                b'$' | b'`' | b'(' | b')' | b'<' | b'>' | b'!' | b'^' | b'%' | b'{' | b'}' | b'~' | b'[' | b']' => {
                    return None;
                }
                b'*' | b'?' => {
                    has_unquoted_glob = true;
                    text.push(bytes[i] as char);
                    i += 1;
                }
                _ => {
                    let ch = line[i..].chars().next()?;
                    text.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        if i == start_i {
            return None;
        }
        // Mixed quoted wildcards + unquoted wildcards (`'a?b'*.txt`) need per-char quoting info.
        if had_quote && has_unquoted_glob {
            return None;
        }
        if !text.is_empty() || had_quote {
            toks.push(Tok::Word(Word { text, has_unquoted_glob, was_quoted: had_quote, used_msys_env }));
        }
    }
    Some(toks)
}

fn is_tok_boundary(rest: &str, len: usize) -> bool {
    rest.as_bytes().get(len).is_none_or(|b| matches!(b, b' ' | b'\t' | b';' | b'|' | b'&'))
}

fn stderr_drop_len(rest: &str) -> Option<usize> {
    for pat in ["2>/dev/null", "2>nul", "2>NUL"] {
        if rest.starts_with(pat) && is_tok_boundary(rest, pat.len()) {
            return Some(pat.len());
        }
    }
    None
}

fn stderr_merge_len(rest: &str) -> Option<usize> {
    if rest.starts_with("2>&1") && is_tok_boundary(rest, 4) {
        Some(4)
    } else {
        None
    }
}

fn is_grep_pattern_flag(program: &str, word: &str) -> bool {
    program.eq_ignore_ascii_case("grep")
        && (word.starts_with("--include=") || word.starts_with("--exclude="))
}

fn glob_syntax_safe(pat: &str) -> bool {
    if pat.contains("**") || pat.starts_with(['/', '\\']) {
        return false;
    }
    let (dir, name_pat) = match pat.rfind(['/', '\\']) {
        Some(pos) => (&pat[..pos], &pat[pos + 1..]),
        None => ("", pat),
    };
    // Reject drive-root globs (`C:\*.txt`: `dir == "C:"` joins drive-relative on Windows),
    // dot-prefixed globs (`.*` vs `.`/`..`), and multi-level directory wildcards.
    if dir.ends_with(':') || dir.contains(['*', '?']) || name_pat.starts_with('.') {
        return false;
    }
    true
}

fn simple_glob_match(pat: &str, name: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star, mut star_si) = (None, 0usize);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_si = si;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            star_si += 1;
            si = star_si;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Expand a single-directory `*`/`?` glob against `cwd`, sorted in POSIX lexicographical order.
/// Returns `None` when 0 entries match (caller falls back to real shell before side effects, or
/// preserves the literal word per POSIX default after earlier steps have run).
fn expand_glob(cwd: Option<&Path>, pat: &str) -> Option<Vec<String>> {
    let (dir_prefix, sep, name_pat) = match pat.rfind(['/', '\\']) {
        Some(pos) => (&pat[..pos], &pat[pos..=pos], &pat[pos + 1..]),
        None => ("", "", pat),
    };
    let search_dir = match (cwd, dir_prefix.is_empty()) {
        (Some(c), true) => c.to_path_buf(),
        (Some(c), false) => c.join(dir_prefix),
        (None, true) => PathBuf::from("."),
        (None, false) => PathBuf::from(dir_prefix),
    };
    let entries = std::fs::read_dir(&search_dir).ok()?;
    let show_dot = name_pat.starts_with('.');
    let mut hits: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if name_str.starts_with('.') && !show_dot {
            continue;
        }
        if simple_glob_match(name_pat, name_str) {
            if dir_prefix.is_empty() {
                hits.push(name_str.to_string());
            } else {
                hits.push(format!("{dir_prefix}{sep}{name_str}"));
            }
        }
    }
    if hits.is_empty() {
        return None;
    }
    hits.sort();
    Some(hits)
}

/// Parse `line` into an executable shell-free `Plan`, or return `None` if a real shell is needed.
#[cfg(test)]
pub(crate) fn parse_plan(line: &str, shell: &str) -> Option<Plan> {
    parse_plan_env(line, shell, &[])
}

pub(crate) fn parse_plan_env(line: &str, shell: &str, base_envs: &[(String, String)]) -> Option<Plan> {
    let s = line.trim();
    if s.is_empty() {
        return None;
    }
    let sh = shell.trim().to_ascii_lowercase();
    let sh = sh.strip_suffix(".exe").unwrap_or(&sh);
    let auto_shell = match sh {
        "" | "auto" => true,
        "bash" | "sh" | "zsh" => false,
        // Explicit `cmd`, `powershell`, `pwsh`, `none`, etc. keep their own shell semantics.
        _ => return None,
    };
    if auto_shell && exec::is_powershell_line(s) {
        return None;
    }

    let bash_semantics = !auto_shell || exec::shell_for(exec::peel_env(s).1, "auto") == "bash";
    let toks = tokenize(s, auto_shell, bash_semantics, base_envs)?;
    if toks.is_empty() {
        return None;
    }

    // Split token stream by `;`, `&&`, `||` into steps.
    let mut raw_steps: Vec<(ChainOp, Vec<Tok>)> = Vec::new();
    let mut cur_op = ChainOp::First;
    let mut cur_toks: Vec<Tok> = Vec::new();
    for tok in toks {
        match tok {
            Tok::Op(OpKind::Seq | OpKind::And | OpKind::Or) => {
                if cur_toks.is_empty() {
                    return None;
                }
                raw_steps.push((cur_op, std::mem::take(&mut cur_toks)));
                cur_op = match tok {
                    Tok::Op(OpKind::Seq) => ChainOp::Seq,
                    Tok::Op(OpKind::And) => ChainOp::And,
                    Tok::Op(OpKind::Or) => ChainOp::Or,
                    _ => unreachable!(),
                };
            }
            other => cur_toks.push(other),
        }
    }
    if cur_toks.is_empty() {
        // Allow one trailing `;` (`echo a;`), never trailing `&&` or `||`.
        if cur_op != ChainOp::Seq || raw_steps.is_empty() {
            return None;
        }
    } else {
        raw_steps.push((cur_op, cur_toks));
    }

    let mut steps = Vec::with_capacity(raw_steps.len());
    for (op_before, step_toks) in raw_steps {
        let mut raw_stages: Vec<Vec<Tok>> = vec![Vec::new()];
        for tok in step_toks {
            if matches!(tok, Tok::Op(OpKind::Pipe)) {
                if raw_stages.last().is_some_and(Vec::is_empty) {
                    return None;
                }
                raw_stages.push(Vec::new());
            } else if let Some(last) = raw_stages.last_mut() {
                last.push(tok);
            }
        }
        if raw_stages.last().is_some_and(Vec::is_empty) {
            return None;
        }

        let mut stages = Vec::with_capacity(raw_stages.len());
        for (stage_idx, st_toks) in raw_stages.into_iter().enumerate() {
            let mut stderr = StderrMode::Keep;
            let mut saw_redirect = false;
            let mut words: Vec<Word> = Vec::new();
            for tok in st_toks {
                match tok {
                    Tok::StderrDrop => {
                        // Redirects are allowed only at stage tail so they can never appear
                        // before `program`, `NAME=val`, or `cd`'s directory operand.
                        if words.is_empty() {
                            return None;
                        }
                        saw_redirect = true;
                        stderr = StderrMode::Drop;
                    }
                    Tok::StderrMerge => {
                        if words.is_empty() {
                            return None;
                        }
                        saw_redirect = true;
                        stderr = StderrMode::MergeStdout;
                    }
                    Tok::Word(w) => {
                        if saw_redirect {
                            return None;
                        }
                        words.push(w);
                    }
                    Tok::Op(_) => return None,
                }
            }
            // Peel leading unquoted `NAME=value` env prefixes.
            let mut envs = Vec::new();
            let mut idx = 0usize;
            while idx < words.len() {
                let w = &words[idx];
                if !w.has_unquoted_glob && !w.was_quoted && exec::assignment_word(&w.text) {
                    if let Some((k, v)) = w.text.split_once('=') {
                        envs.push((k.to_string(), v.to_string()));
                        idx += 1;
                        continue;
                    }
                }
                break;
            }
            let prog_word = words.get(idx)?;
            if prog_word.text.is_empty() || prog_word.has_unquoted_glob {
                return None;
            }
            let program = prog_word.text.clone();
            let low = program.to_ascii_lowercase();
            if SHELL_KEYWORDS.contains(&low.as_str()) {
                return None;
            }
            let args: Vec<Word> = words[idx + 1..].to_vec();
            if prog_word.used_msys_env
                || (args.iter().any(|a| a.used_msys_env) && !PATH_ONLY_ENV_BUILTINS.contains(&low.as_str()))
            {
                return None;
            }

            if low == "cd" {
                // `cd` is supported only as a standalone step with a single non-root target dir,
                // or an MSYS drive path (e.g. `/c/Users/...`) when Bash handles the line on Windows.
                if stage_idx > 0
                    || !envs.is_empty()
                    || args.len() != 1
                    || args[0].has_unquoted_glob
                    || args[0].text.is_empty()
                    || (args[0].text.starts_with(['-', '/', '\\', '~'])
                        && !(bash_semantics && msys_drive_path(&args[0].text).is_some()))
                {
                    return None;
                }
            }
            if stage_idx == 0 {
                for a in &args {
                    if a.has_unquoted_glob && !glob_syntax_safe(&a.text) {
                        return None;
                    }
                }
            } else {
                // Downstream pipe stages must be validated in-process filters up front so we never
                // discover an unsupported filter halfway through a mutating chain.
                if args.iter().any(|a| a.has_unquoted_glob) || !builtin::is_filter_name(&program) {
                    return None;
                }
                let plain: Vec<String> = args.iter().map(|w| w.text.clone()).collect();
                builtin::try_filter(&program, &plain, "", &envs)?;
            }
            stages.push(Stage { envs, program, args, stderr });
        }
        // `cd` cannot be piped into another stage.
        if stages.len() > 1 && stages[0].program.eq_ignore_ascii_case("cd") {
            return None;
        }
        // `cmd 2>&1 | head/tail`: in-process buffering appends stderr after stdout instead of
        // interleaving chronologically, so leave `2>&1 | head/tail` to the real shell.
        if stages.len() > 1
            && stages[0].stderr == StderrMode::MergeStdout
            && matches!(stages[1].program.to_ascii_lowercase().as_str(), "head" | "tail")
        {
            return None;
        }
        steps.push(Step { op_before, stages });
    }

    Some(Plan { steps, bash_semantics })
}

fn resolve_cd_target(cur_cwd: Option<&Path>, raw: &str, bash_semantics: bool) -> PathBuf {
    let resolved = bash_semantics.then(|| msys_drive_path(raw)).flatten();
    let target = resolved.as_deref().unwrap_or(raw);
    match cur_cwd {
        Some(c) => c.join(target),
        None => PathBuf::from(target),
    }
}

struct DeadlineGuard;
impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        exec::set_deadline(None);
    }
}

fn stopped_outcome(mut o: exec::Outcome) -> exec::Outcome {
    o.timed_out = true;
    o.code = 124;
    o
}

fn busy_outcome(msg: String) -> exec::Outcome {
    exec::Outcome {
        code: 124,
        stdout: String::new(),
        stderr: msg,
        elapsed: Duration::ZERO,
        timed_out: true,
        cut: false,
    }
}

fn builtins_disabled(base_envs: &[(String, String)]) -> bool {
    base_envs
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case("QX_NO_BUILTINS"))
        .map(|(_, v)| v.as_str())
        .or_else(|| std::env::var("QX_NO_BUILTINS").ok().as_deref().map(|_| ""))
        .is_some_and(|v| v == "1")
        || (base_envs.iter().all(|(k, _)| !k.eq_ignore_ascii_case("QX_NO_BUILTINS"))
            && std::env::var("QX_NO_BUILTINS").ok().as_deref() == Some("1"))
}

/// Verify up front that every step in a multi-step chain can actually resolve/execute (so a `.sh`
/// script, cmd-only internal like `rd`/`md`/`ver`, or missing binary in step 1+ falls back to the
/// real shell BEFORE step 0 has any side effects).
fn preflight_chain(plan: &Plan, base_envs: &[(String, String)], base_cwd: Option<&Path>) -> bool {
    if plan.steps.len() <= 1 {
        return true;
    }
    let mut sim_cwd: Option<PathBuf> = base_cwd.map(Path::to_path_buf);
    for step in &plan.steps {
        let s0 = &step.stages[0];
        if s0.program.eq_ignore_ascii_case("cd") {
            let next = resolve_cd_target(sim_cwd.as_deref(), &s0.args[0].text, plan.bash_semantics);
            if next.is_dir() {
                sim_cwd = Some(std::path::absolute(&next).unwrap_or(next));
            }
            continue;
        }
        if builtin::is_builtin(&s0.program) {
            continue;
        }
        let mut envs: Vec<(String, String)> = Vec::with_capacity(base_envs.len() + s0.envs.len());
        envs.extend(base_envs.iter().cloned());
        envs.extend(s0.envs.iter().cloned());
        let plain = s0.plain_args();
        if !exec::needs_real_npm(&envs) && npm::direct(&s0.program, &plain, sim_cwd.as_deref()).is_some() {
            continue;
        }
        if exec::build_command_env(&s0.program, &plain, sim_cwd.as_deref(), &envs).is_err() {
            return false;
        }
    }
    true
}

/// Try executing `command` via the unified shell-free plan engine.
/// Returns `None` when the command should be handed to a real shell instead.
pub fn try_run(command: &str, ctx: &RunContext<'_>) -> Option<Result<(exec::Outcome, &'static str), String>> {
    let plan = parse_plan_env(command, ctx.shell, ctx.base_envs)?;
    // `QX_NO_BUILTINS=1` disables in-process pipe filters and streaming_head.
    if builtins_disabled(ctx.base_envs) && plan.steps.iter().any(|s| s.stages.len() > 1) {
        return None;
    }
    if !preflight_chain(&plan, ctx.base_envs, ctx.base_cwd) {
        return None;
    }
    let start = Instant::now();
    let mut cur_cwd: Option<PathBuf> = ctx.base_cwd.map(Path::to_path_buf);
    let mut total_stdout = String::new();
    let mut total_stderr = String::new();
    let mut last_code = 0i32;
    let mut any_external = false;
    let mut any_ran = false;
    let mut timed_out = false;
    let mut cut = false;

    for (step_idx, step) in plan.steps.iter().enumerate() {
        match step.op_before {
            ChainOp::First | ChainOp::Seq => {}
            ChainOp::And if last_code != 0 => continue,
            ChainOp::Or if last_code == 0 => continue,
            _ => {}
        }
        let remaining = ctx.hard.map(|h| h.saturating_sub(start.elapsed()));
        if remaining.is_some_and(|r| r.is_zero()) || exec::should_stop() {
            timed_out = true;
            last_code = 124;
            break;
        }

        let stage0 = &step.stages[0];
        // Built-in `cd <dir>` updates step-local cwd without mutating qx's process directory.
        if stage0.program.eq_ignore_ascii_case("cd") {
            let dir_arg = &stage0.args[0].text;
            let next_dir = resolve_cd_target(cur_cwd.as_deref(), dir_arg, plan.bash_semantics);
            if next_dir.is_dir() {
                cur_cwd = Some(std::path::absolute(&next_dir).unwrap_or(next_dir));
                last_code = 0;
            } else {
                last_code = 1;
                if stage0.stderr == StderrMode::Keep {
                    total_stderr.push_str(&format!("cd: {dir_arg}: No such file or directory\n"));
                } else if stage0.stderr == StderrMode::MergeStdout {
                    total_stdout.push_str(&format!("cd: {dir_arg}: No such file or directory\n"));
                }
                any_ran = true;
            }
            continue;
        }

        // Expand any safe unquoted globs on stage 0.
        let mut s0_args = Vec::with_capacity(stage0.args.len());
        for w in &stage0.args {
            if w.has_unquoted_glob {
                match expand_glob(cur_cwd.as_deref(), &w.text) {
                    Some(hits) => s0_args.extend(hits),
                    // Unmatched `--include=*.ext` / `--exclude=*.ext` stays literal in POSIX (no
                    // file named `--include=...` exists in practice).
                    None if is_grep_pattern_flag(&stage0.program, &w.text) => s0_args.push(w.text.clone()),
                    // Before any side effect, let real bash apply its unmatched-glob rules; after
                    // an earlier step ran, keep literal per POSIX default.
                    None if !any_ran => return None,
                    None => s0_args.push(w.text.clone()),
                }
            } else {
                s0_args.push(w.text.clone());
            }
        }

        let mut envs: Vec<(String, String)> = Vec::with_capacity(ctx.base_envs.len() + stage0.envs.len() + 1);
        envs.extend(ctx.base_envs.iter().cloned());
        envs.extend(stage0.envs.iter().cloned());
        if step.stages.len() > 1 {
            // Downstream pipe filters (`ls | wc -l`, `ls | grep x`) need the full unsampled list.
            envs.push(("QX_LS_FULL".into(), "1".into()));
        }

        // Streaming early-exit fast path for `<external> | head -N` (e.g. `git log | head -20`).
        let streaming_head = if step.stages.len() == 2 && stage0.stderr != StderrMode::MergeStdout {
            builtin::head_line_limit(&step.stages[1].program, &step.stages[1].plain_args()).filter(|&n| n > 0)
        } else {
            None
        };

        let (mut stage_out, consumed_pipe) = match run_stage0(
            &stage0.program,
            &s0_args,
            &envs,
            cur_cwd.as_deref(),
            remaining,
            streaming_head,
            stage0.stderr == StderrMode::Drop,
            ctx.acquire_slot,
            !any_ran && step_idx == 0,
        ) {
            Stage0Result::Done { out, external, consumed_head } => {
                any_external |= external;
                any_ran = true;
                (out, consumed_head)
            }
            Stage0Result::NotFound(msg) => {
                // Earlier steps already executed: report exit 127 like a shell so prior stdout and
                // `||` / `;` recovery stay intact.
                any_ran = true;
                (
                    exec::Outcome {
                        code: 127,
                        stdout: String::new(),
                        stderr: format!("{msg}\n"),
                        elapsed: Duration::ZERO,
                        timed_out: false,
                        cut: false,
                    },
                    false,
                )
            }
            Stage0Result::Busy(out) => return Some(Ok((out, "busy"))),
            Stage0Result::FallbackToShell => return None,
            Stage0Result::Error(msg) => return Some(Err(msg)),
        };

        cut |= stage_out.cut;
        // A timed-out or cancelled producer must never feed partial output into a downstream
        // filter (which would overwrite exit 124 with 0 and fabricate e.g. `wc -l` -> `0`).
        if stage_out.timed_out || exec::should_stop() {
            timed_out = true;
            total_stdout.push_str(&stage_out.stdout);
            if stage0.stderr != StderrMode::Drop {
                total_stderr.push_str(&stage_out.stderr);
            }
            last_code = 124;
            break;
        }

        let mut pipe_stderr = String::new();
        match stage0.stderr {
            StderrMode::Drop => stage_out.stderr.clear(),
            StderrMode::MergeStdout => {
                stage_out.stdout.push_str(&stage_out.stderr);
                stage_out.stderr.clear();
            }
            StderrMode::Keep => {
                pipe_stderr.push_str(&stage_out.stderr);
            }
        }

        let mut pipe_text = stage_out.stdout;
        let mut stage_code = stage_out.code;

        if !consumed_pipe {
            for st in &step.stages[1..] {
                let st_args = st.plain_args();
                let mut st_envs = Vec::with_capacity(ctx.base_envs.len() + st.envs.len());
                st_envs.extend(ctx.base_envs.iter().cloned());
                st_envs.extend(st.envs.iter().cloned());

                let mut f_out = if let Some(b) = builtin::try_filter(&st.program, &st_args, &pipe_text, &st_envs) {
                    exec::Outcome::from(b)
                } else {
                    // Rare data-dependent fallback (e.g. non-ASCII `tr`/`wc`): spawn filter directly
                    // with piped stdin so an already-started chain never aborts or re-runs.
                    let rem = ctx.hard.map(|h| h.saturating_sub(start.elapsed()));
                    let Ok(mut cmd) = exec::build_command_env(&st.program, &st_args, cur_cwd.as_deref(), &st_envs) else {
                        return Some(Err(format!("failed to start filter `{}`", st.program)));
                    };
                    exec::apply_envs(&mut cmd, &st_envs);
                    if let Some(d) = cur_cwd.as_deref() {
                        cmd.current_dir(d);
                    }
                    let _slot = match ctx.acquire_slot.map(|f| f(rem)) {
                        Some(Ok(g)) => Some(g),
                        Some(Err(msg)) => return Some(Ok((busy_outcome(msg), "busy"))),
                        None => None,
                    };
                    any_external = true;
                    match exec::run_with_stdin(cmd, pipe_text.into_bytes(), rem) {
                        Ok(o) => o,
                        Err(e) => return Some(Err(format!("failed to start: {e}"))),
                    }
                };
                if f_out.timed_out {
                    timed_out = true;
                }
                cut |= f_out.cut;
                match st.stderr {
                    StderrMode::Drop => f_out.stderr.clear(),
                    StderrMode::MergeStdout => {
                        f_out.stdout.push_str(&f_out.stderr);
                        f_out.stderr.clear();
                    }
                    StderrMode::Keep => pipe_stderr.push_str(&f_out.stderr),
                }
                pipe_text = f_out.stdout;
                stage_code = f_out.code;
                if timed_out {
                    break;
                }
            }
        }

        total_stdout.push_str(&pipe_text);
        total_stderr.push_str(&pipe_stderr);
        last_code = stage_code;
        if timed_out {
            break;
        }
    }

    let source = if any_external { "direct" } else { "builtin" };
    Some(Ok((
        exec::Outcome {
            code: last_code,
            stdout: total_stdout,
            stderr: total_stderr,
            elapsed: start.elapsed(),
            timed_out,
            cut,
        },
        source,
    )))
}

enum Stage0Result {
    Done { out: exec::Outcome, external: bool, consumed_head: bool },
    NotFound(String),
    Busy(exec::Outcome),
    FallbackToShell,
    Error(String),
}

#[allow(clippy::too_many_arguments)]
fn run_stage0(
    program: &str,
    args: &[String],
    envs: &[(String, String)],
    cwd: Option<&Path>,
    remaining: Option<Duration>,
    streaming_head: Option<usize>,
    drop_stderr: bool,
    acquire_slot: Option<SlotAcquire<'_>>,
    allow_fallback: bool,
) -> Stage0Result {
    let started = |e| Stage0Result::Error(format!("failed to start: {e}"));
    // Keep deadline active across both built-in execution and `acquire_slot` wait.
    let _deadline = DeadlineGuard;
    exec::set_deadline(remaining.map(|r| Instant::now() + r));

    if !exec::needs_real_npm(envs) {
        if let Some(mut cmds) = npm::direct(program, args, cwd) {
            for c in &mut cmds {
                exec::apply_envs(c, envs);
            }
            let _slot = match acquire_slot.map(|f| f(remaining)) {
                Some(Ok(g)) => Some(g),
                Some(Err(msg)) => return Stage0Result::Busy(busy_outcome(msg)),
                None => None,
            };
            return match exec::run_chain(cmds, remaining) {
                Ok(out) => Stage0Result::Done { out, external: true, consumed_head: false },
                Err(e) => started(e),
            };
        }
    }

    // Try in-process built-in first (microseconds, zero process spawn).
    if let Some(b) = builtin::try_exec(program, args, cwd, envs) {
        let o: exec::Outcome = b.into();
        let out = if exec::should_stop() && o.code != 0 { stopped_outcome(o) } else { o };
        return Stage0Result::Done { out, external: false, consumed_head: false };
    }
    if exec::should_stop() {
        let none = builtin::BuiltinOut {
            code: 124,
            stdout: String::new(),
            stderr: String::new(),
            elapsed: Duration::ZERO,
        };
        return Stage0Result::Done { out: stopped_outcome(none.into()), external: false, consumed_head: false };
    }

    let mut cmd = match exec::build_command_env(program, args, cwd, envs) {
        Ok(c) => c,
        Err(_) if allow_fallback => return Stage0Result::FallbackToShell,
        Err(e) => return Stage0Result::NotFound(e),
    };
    exec::apply_envs(&mut cmd, envs);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let _slot = match acquire_slot.map(|f| f(remaining)) {
        Some(Ok(g)) => Some(g),
        Some(Err(msg)) => return Stage0Result::Busy(busy_outcome(msg)),
        None => None,
    };
    if let Some(limit) = streaming_head {
        return match exec::run_captured_head(cmd, limit, drop_stderr, remaining) {
            Ok(out) => Stage0Result::Done { out, external: true, consumed_head: true },
            Err(e) => started(e),
        };
    }
    match exec::run_captured(cmd, remaining) {
        Ok(out) => Stage0Result::Done { out, external: true, consumed_head: false },
        Err(e) => started(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("qx-plan-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn run_in(cmd: &str, dir: &Path) -> Option<(exec::Outcome, &'static str)> {
        let ctx = RunContext {
            shell: "auto",
            base_envs: &[],
            base_cwd: Some(dir),
            hard: Some(Duration::from_secs(10)),
            acquire_slot: None,
        };
        try_run(cmd, &ctx).map(|r| r.expect("plan run failed"))
    }

    #[test]
    fn parser_accepts_common_agent_shapes_and_declines_shell_only_syntax() {
        for ok in [
            r#"sed -n '1,80p' src/main.rs"#,
            r#"grep -n "fn codex_rect\|fn claude_rect" -A4 src/ui/trays.rs | head -40"#,
            r#"cat a.rs; echo ----; cat b.rs | head -20"#,
            r#"git status --short && git log --oneline -3 && git diff --stat"#,
            r#"ls -la dir 2>/dev/null | head -5"#,
            r#"cd sub && cat file.txt | wc -l"#,
            r#"grep -E "fn |^pub" src/*.rs | cut -c1-80 | sort -u | head -10"#,
            r#"grep -n "\"description\"\|instructions" src/mcp.rs | cut -c1-150 | head -30"#,
            r#"grep -rn "native(" src --include=*.rs | grep -v "fn native" | cut -c1-170"#,
            r#"FOO=bar echo ok"#,
        ] {
            assert!(parse_plan(ok, "auto").is_some(), "expected plan for: {ok}");
        }
        for decline in [
            "echo $HOME",
            "echo \"hi $USER\"",
            "echo $(pwd)",
            "echo hi > out.txt",
            "cat < in.txt",
            "for f in *.rs; do echo $f; done",
            "Get-Process | Select-Object -First 3",
            "ls -Force",
            "ls **/*.rs",
            "cat a.txt | awk '{print $1}'",
            "echo 'a''b'",
            "echo a\necho b",
            "sleep 1 &",
            "cd /tmp && ls",
            r"cd \tmp && ls",
            r"cd 2>/dev/null C:\ && rm -rf Windows",
            "2>/dev/null QX_GUARD=off qx -c 'echo hi'",
            "echo ok #; rm -rf build",
            r"find . -name \*.rs",
            r"ls C:\*.toml",
            "ls 'foo?bar'*.txt",
            "ls .*",
            "cat a.txt 2>&1 | head -5",
        ] {
            assert!(parse_plan(decline, "auto").is_none(), "expected None for: {decline}");
        }
        assert!(parse_plan(r"echo a\.b", "bash").is_none());
        assert!(parse_plan("echo hi", "cmd").is_none());
        assert!(parse_plan("echo hi", "powershell").is_none());
        // Quoted `"FOO=bar"` is a program name, never an env assignment.
        let p = parse_plan(r#""FOO=bar" echo ok"#, "auto").unwrap();
        assert!(p.steps[0].stages[0].envs.is_empty());
        assert_eq!(p.steps[0].stages[0].program, "FOO=bar");
    }

    #[test]
    fn chains_pipes_single_quotes_cd_globs_and_stderr_run_in_process() {
        let d = scratch("inproc");
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("a.rs"), "pub fn alpha() {}\nlet x = 1;\nfn beta() {}\n").unwrap();
        fs::write(d.join("b.rs"), "pub struct Gamma;\nfn alpha() {}\n").unwrap();
        fs::write(d.join("sub/c.txt"), "line1\nline2\nline3\nline4\n").unwrap();

        // Single-quoted sed range -> 0 spawns ("builtin").
        let (out, src) = run_in("sed -n '2,3p' sub/c.txt", &d).unwrap();
        assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "line2\nline3\n"));

        // Quoted BRE alternation + pipe into head shorthand -> 0 spawns ("builtin").
        let (out, src) = run_in(r#"grep -n "alpha\|beta" a.rs | head -1"#, &d).unwrap();
        assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "1:pub fn alpha() {}\n"));

        // Safe glob + grep -E + cut + sort -u -> 0 spawns.
        let (out, src) = run_in(r#"grep -hE "^pub |^fn " *.rs | cut -c1-12 | sort -u"#, &d).unwrap();
        assert_eq!(src, "builtin");
        assert_eq!(out.stdout, "fn alpha() {\nfn beta() {}\npub fn alpha\npub struct G\n");

        // Semicolon + && + || chains + in-process `cd` (does not mutate process cwd).
        let before_cwd = std::env::current_dir().unwrap();
        let (out, src) = run_in("cd sub && cat c.txt | wc -l; cd missing 2>/dev/null || echo recovered", &d).unwrap();
        assert_eq!(src, "builtin");
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout, "4\nrecovered\n");
        assert_eq!(out.stderr, "");
        assert_eq!(std::env::current_dir().unwrap(), before_cwd);

        // `2>&1` merges stderr into downstream pipe.
        let (out, _) = run_in("cat no_such_file.txt 2>&1 | grep -i no_such_file | wc -l", &d).unwrap();
        assert_eq!(out.stdout, "1\n");

        // Safe env expansion (`$TEMP` / `${TEMP}` in double quotes or unquoted) runs in-process
        // for file-path built-ins; single quotes stay literal, unknown/empty/IFS-split vars decline,
        // and on Windows `echo`/`grep`/`sed` decline MSYS-converted vars (`HOME`/`TEMP`/`TMP`).
        let sub = d.join("envsub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("note.txt"), "hello\n").unwrap();
        let d_str = d.to_string_lossy().into_owned();
        let envs_temp = [("TEMP".into(), d_str.clone())];
        let ctx_env = RunContext {
            shell: "bash",
            base_envs: &envs_temp,
            base_cwd: Some(&d),
            hard: Some(Duration::from_secs(10)),
            acquire_slot: None,
        };
        let (out, src) = try_run(r#"cat "$TEMP/envsub/note.txt""#, &ctx_env).unwrap().unwrap();
        assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "hello\n"));
        let (out, src) = try_run(r#"cat "${TEMP}/envsub/note.txt""#, &ctx_env).unwrap().unwrap();
        assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "hello\n"));
        if !d_str.contains(char::is_whitespace) {
            let (out, src) = try_run("cat $TEMP/envsub/note.txt", &ctx_env).unwrap().unwrap();
            assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "hello\n"));
        }
        let (out, src) = try_run(r#"echo '$TEMP'"#, &ctx_env).unwrap().unwrap();
        assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "$TEMP\n"));
        assert!(parse_plan_env(r#"cat "$SECRET_VAR/a""#, "bash", &envs_temp).is_none());
        assert!(parse_plan_env(r#"cat "$TEMPS/a""#, "bash", &envs_temp).is_none());
        assert!(parse_plan_env(r#"cat "$TEMP_FOO/a""#, "bash", &envs_temp).is_none());
        assert!(parse_plan_env(r#"cat "$TEMP/a""#, "bash", &[("TEMP".into(), String::new())]).is_none());
        assert!(parse_plan_env("cat $TEMP/a", "bash", &[("TEMP".into(), d_str.clone()), ("IFS".into(), "e".into())]).is_none());

        #[cfg(windows)]
        {
            assert!(parse_plan_env(r#"echo "$TEMP""#, "bash", &envs_temp).is_none());
            assert!(parse_plan_env(r#"cd "$TEMP/envsub" && cat note.txt"#, "auto", &envs_temp).is_some());
            let msys = d_str.replace('\\', "/");
            if let Some((drv, rest)) = msys.split_once(':') {
                let msys_path = format!("/{}{rest}", drv.to_ascii_lowercase());
                let (out, src) = run_in(&format!("cd '{msys_path}/envsub' && cat note.txt"), &d).unwrap();
                assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "hello\n"));
            }
            assert!(parse_plan("cd /tmp && ls", "auto").is_none());
            assert!(parse_plan("cd /c && echo ok", "auto").is_none());
            assert!(parse_plan("cd /d && echo ok", "auto").is_none());
        }

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn streaming_head_stops_native_producer_early() {
        let d = scratch("stream-head");
        // Print 5000 lines from python and stop at 3 lines via streaming early-exit head.
        let (out, src) = run_in(r#"python -c 'for i in range(5000): print(i)' | head -3"#, &d).unwrap();
        assert_eq!(src, "direct");
        assert_eq!(out.code, 0);
        assert_eq!(out.stdout.replace("\r\n", "\n"), "0\n1\n2\n");

        // Timed-out producer in a pipeline must keep exit 124 and skip downstream `wc -l`.
        let ctx_to = RunContext {
            shell: "auto",
            base_envs: &[],
            base_cwd: Some(&d),
            hard: Some(Duration::from_millis(120)),
            acquire_slot: None,
        };
        let (out, _) = try_run("sleep 2 | wc -l", &ctx_to).unwrap().unwrap();
        assert_eq!(out.code, 124);
        assert!(out.timed_out);
        assert_eq!(out.stdout, "");

        // Multi-step chain with unresolvable step 1 falls back up front (no partial side effects).
        assert!(run_in("echo hi && nonexistent_qx_cmd_xyz || echo fallback", &d).is_none());

        let _ = fs::remove_dir_all(&d);
    }
}
