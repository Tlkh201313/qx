//! Unified shell-free command plan & in-process pipeline engine.
//!
//! Parses safe command lines (quotes, `;`/`&&`/`||` chains, several lines, `cd <dir>`, `*`/`?` globs,
//! `2>/dev/null`, `2>&1`, `> file`, `<<'EOF'` bodies and `|` pipelines into in-process filters) and
//! runs them without spawning `bash.exe`, `cmd.exe` or `powershell.exe`.
//!
//! Conservative invariant: the entire line is validated up front before step 0 runs. Any syntax,
//! flag, variable expansion or subtle edge case this engine does not model faithfully returns
//! `None`, leaving the real shell to execute the original line untouched. Loops, `$var` and `$(…)`
//! are programs for a shell and stay with it.

use crate::exec::ErrTo;
use crate::{builtin, exec, npm, resolve};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChainOp {
    First,
    Seq,
    And,
    Or,
}

/// Whose quoting and escaping a line follows: the shell that would run it without this engine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dialect {
    Bash,
    Cmd,
    PowerShell,
}

/// Where the last stage's output goes.
#[derive(Clone, Debug)]
enum Target {
    Reply,
    Null,
    File { path: String, append: bool },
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
    /// The body of a `<<'EOF'` heredoc.
    stdin: Option<String>,
    stdout: Target,
    stderr: ErrTo,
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
    dialect: Dialect,
}

/// Spawn-slot acquisition callback receiving the remaining hard timeout.
pub type SlotAcquire<'a> = &'a dyn Fn(Option<Duration>) -> Result<Box<dyn std::any::Any>, String>;

/// Runtime hooks shared by both MCP (`mcp/run.rs`) and CLI (`main.rs`) callers.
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
    Newline,
    Redirect(Redirect),
    Heredoc(String),
    Word(Word),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Redirect {
    StderrNull,
    /// `2>&1`
    StderrToStdout,
    StdoutNull,
    /// `>` or `>>`; the next word is the file.
    StdoutFile { append: bool },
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
    base_envs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) || std::env::var_os(name).is_some()
}

fn resolve_safe_env(name: &str, base_envs: &[(String, String)]) -> Option<String> {
    if !SAFE_ENV_VARS.contains(&name) {
        return None;
    }
    let val = base_envs
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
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
    let used_msys_env = MSYS_CONVERTED_ENV_VARS.contains(&name) && val.contains(['\\', ':']);
    Some((val, end, used_msys_env))
}

fn msys_drive_path(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
        let drive = (b[1] as char).to_ascii_uppercase();
        let rest = if b.len() == 2 { "/" } else { &s[2..] };
        return Some(format!("{drive}:{rest}"));
    }
    None
}

/// Tokenize a command conservatively. Returns `None` on any syntax that requires a real shell
/// (variables outside `SAFE_ENV_VARS`, subshells, unclosed/ambiguous quotes, etc.).
fn tokenize(line: &str, auto_shell: bool, dialect: Dialect, base_envs: &[(String, String)]) -> Option<Vec<Tok>> {
    if line.contains('\r') || (dialect == Dialect::Cmd && expands_percent(line, base_envs)) {
        return None;
    }
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut toks = Vec::new();
    // Heredocs opened on this line, whose bodies start after its newline: their token and delimiter.
    let mut heredocs: Vec<(usize, &str)> = Vec::new();
    // Once `powershell` is the running stage's program, its script is quoted for it and not for the shell.
    let mut in_powershell = false;
    let mut at_program = true;
    while i < n {
        while i < n && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let op = match bytes[i] {
            b'\n' => {
                i += 1;
                for (at, end) in heredocs.drain(..) {
                    let (body, after) = exec::heredoc_body(&line[i..], end)?;
                    toks[at] = Tok::Heredoc(body.to_string());
                    i = n - after.len();
                }
                Some(Tok::Newline)
            }
            b';' => {
                i += 1;
                Some(Tok::Op(OpKind::Seq))
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                i += 2;
                Some(Tok::Op(OpKind::And))
            }
            b'|' if bytes.get(i + 1) == Some(&b'|') => {
                i += 2;
                Some(Tok::Op(OpKind::Or))
            }
            b'|' => {
                i += 1;
                Some(Tok::Op(OpKind::Pipe))
            }
            _ => None,
        };
        if let Some(op) = op {
            toks.push(op);
            (in_powershell, at_program) = (false, true);
            continue;
        }

        let rest = &line[i..];
        if let Some((found, len)) = redirects(rest, dialect) {
            toks.extend(found.iter().map(|r| Tok::Redirect(*r)));
            i += len;
            continue;
        }
        if dialect == Dialect::Bash && rest.starts_with("<<") {
            let (end, literal, len) = exec::heredoc_word(&rest[2..])?;
            // An unquoted delimiter leaves `$`, `` ` `` and `\` in the body to the shell.
            if !literal {
                return None;
            }
            heredocs.push((toks.len(), end));
            toks.push(Tok::Heredoc(String::new()));
            i += 2 + len;
            continue;
        }
        if bytes[i] == b'&' {
            return None;
        }
        // A comment runs to the end of its line.
        if bytes[i] == b'#' {
            if dialect == Dialect::Cmd {
                return None;
            }
            i += rest.find('\n').unwrap_or(rest.len());
            continue;
        }

        let start_i = i;
        let mut text = String::new();
        let mut has_unquoted_glob = false;
        let mut had_quote = false;
        let mut quoted_glob = false;
        let mut used_msys_env = false;
        while i < n && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b';' | b'|' | b'&') {
            match bytes[i] {
                b'\'' => {
                    let close = line[i + 1..].find('\'')?;
                    let after = i + 1 + close + 1;
                    // PowerShell treats `''` inside/adjacent single quotes as an escaped quote;
                    // bash concatenates two single-quoted spans.
                    if dialect != Dialect::Bash && bytes.get(after) == Some(&b'\'') {
                        return None;
                    }
                    let span = &line[i + 1..i + 1 + close];
                    quoted_glob |= span.contains(['*', '?', '[']);
                    text.push_str(span);
                    had_quote = true;
                    i = after;
                }
                b'"' => {
                    let (span, end, msys) = if auto_shell && in_powershell {
                        powershell_argument(line, i + 1)?
                    } else {
                        double_quoted(line, i + 1, dialect, base_envs)?
                    };
                    // `"a""b"`: one word in Bash, a quote inside the quotes elsewhere.
                    if dialect != Dialect::Bash && bytes.get(end) == Some(&b'"') {
                        return None;
                    }
                    quoted_glob |= span.contains(['*', '?', '[']);
                    used_msys_env |= msys;
                    text.push_str(&span);
                    had_quote = true;
                    i = end;
                }
                b'\\' => match bytes.get(i + 1) {
                    // A `\` at the end of a line joins the next one to it.
                    Some(b'\n') if dialect == Dialect::Bash => i += 2,
                    Some(c) if dialect == Dialect::Bash && b"'\" $;|&()<>#{}[]!".contains(c) => {
                        text.push(*c as char);
                        had_quote = true;
                        i += 2;
                    }
                    // Explicit bash/sh interprets every unquoted `\`; under `auto` it is a Windows path
                    // separator (`src\main.rs`) unless the shell would read it as an escape.
                    Some(c) if auto_shell && (dialect != Dialect::Bash || c.is_ascii_alphanumeric() || *c == b'_') => {
                        if matches!(c, b' ' | b'\t' | b'\n' | b'\'' | b'"' | b'\\' | b';' | b'|' | b'&' | b'*' | b'?' | b'#') {
                            return None;
                        }
                        text.push('\\');
                        i += 1;
                    }
                    _ => return None,
                },
                b'$' if dollar_is_literal(bytes.get(i + 1).filter(|c| !matches!(c, b' ' | b'\t' | b'\n' | b';' | b'|' | b'&'))) => {
                    text.push('$');
                    i += 1;
                }
                b'$' if dialect == Dialect::Bash => {
                    let (val, end, msys) = expand_safe_dollar(line, i, base_envs, false)?;
                    used_msys_env |= msys;
                    text.push_str(&val);
                    i = end;
                }
                // `HEAD~1`; `~` first in a word, or after `=` or `:`, is a home folder.
                b'~' if i > start_i && !matches!(bytes[i - 1], b'=' | b':') => {
                    text.push('~');
                    i += 1;
                }
                b'^' if dialect != Dialect::Cmd => {
                    text.push('^');
                    i += 1;
                }
                b'%' => {
                    text.push('%');
                    i += 1;
                }
                b'!' if dialect != Dialect::PowerShell => {
                    text.push('!');
                    i += 1;
                }
                b'{' | b'}' | b'[' | b']' if dialect == Dialect::Cmd => {
                    text.push(bytes[i] as char);
                    i += 1;
                }
                // `{}` and `@{u}`: only a list (`{a,b}`) or a range (`{1..3}`) expands.
                b'{' if dialect == Dialect::Bash => {
                    let inner = &line[i + 1..i + 1 + line[i + 1..].find('}')?];
                    if inner.contains([',', '{', '\'', '"', '\\', '$', '`', ';', '|', '&'])
                        || inner.contains("..")
                        || inner.contains(char::is_whitespace)
                    {
                        return None;
                    }
                    text.push_str(&line[i..i + inner.len() + 2]);
                    i += inner.len() + 2;
                }
                b'$' | b'`' | b'(' | b')' | b'<' | b'>' | b'!' | b'^' | b'{' | b'}' | b'~' | b'[' | b']' => return None,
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
        // A quoted wildcard beside an unquoted one (`'a?b'*.txt`) needs per-char quoting info.
        if quoted_glob && has_unquoted_glob {
            return None;
        }
        if !text.is_empty() || had_quote {
            if at_program && (had_quote || !exec::assignment_word(&text)) {
                (in_powershell, at_program) = (exec::is_powershell(&text), false);
            }
            in_powershell &= !exec::is_file_switch(&text);
            toks.push(Tok::Word(Word { text, has_unquoted_glob, was_quoted: had_quote, used_msys_env }));
        }
    }
    // A heredoc whose line never ended has no body.
    heredocs.is_empty().then_some(toks)
}

/// The text of a double-quoted span starting at `from` (after its `"`), the index past the closing
/// quote, and whether it expanded a variable MSYS rewrites.
fn double_quoted(line: &str, from: usize, dialect: Dialect, base_envs: &[(String, String)]) -> Option<(String, usize, bool)> {
    let bytes = line.as_bytes();
    let mut text = String::new();
    let mut msys = false;
    let mut j = from;
    loop {
        match *bytes.get(j)? {
            b'"' => return Some((text, j + 1, msys)),
            b'$' if dialect == Dialect::Cmd || dollar_is_literal(bytes.get(j + 1).filter(|c| !matches!(c, b'"' | b'\''))) => {
                text.push('$');
                j += 1;
            }
            b'$' if dialect == Dialect::Bash => {
                let (val, end, m) = expand_safe_dollar(line, j, base_envs, true)?;
                msys |= m;
                text.push_str(&val);
                j = end;
            }
            b'`' if dialect == Dialect::Cmd => {
                text.push('`');
                j += 1;
            }
            b'$' | b'`' => return None,
            b'\\' => match (dialect, bytes.get(j + 1)) {
                (Dialect::Bash, Some(b'\n')) => j += 2,
                // Other backslashes (`\|`, `\(`, `\w`, `C:\a`) stay as they are in Bash.
                (Dialect::Bash, Some(c @ (b'"' | b'\\' | b'$' | b'`'))) => {
                    text.push(*c as char);
                    j += 2;
                }
                // cmd passes the text on and the program's runtime reads it: backslashes are plain
                // unless a quote follows them.
                (Dialect::Cmd, _) => {
                    let run = bytes[j..].iter().take_while(|b| **b == b'\\').count();
                    let quote = bytes.get(j + run) == Some(&b'"');
                    text.extend(std::iter::repeat_n('\\', if quote { run / 2 } else { run }));
                    j += run;
                    if quote && run % 2 == 1 {
                        text.push('"');
                        j += 1;
                    }
                }
                (Dialect::PowerShell, Some(b'"' | b'\\' | b'$' | b'`')) => return None,
                _ => {
                    text.push('\\');
                    j += 1;
                }
            },
            _ => {
                let ch = line[j..].chars().next()?;
                text.push(ch);
                j += ch.len_utf8();
            }
        }
    }
}

/// `double_quoted` for an argument of `powershell` in a line whose shell qx chose: `"… $_ …"` is
/// meant for that PowerShell, and no outer shell may expand it first. An escaped `\$` shows the text
/// was written for bash, whose escapes then all apply.
fn powershell_argument(line: &str, from: usize) -> Option<(String, usize, bool)> {
    let bytes = line.as_bytes();
    let mut end = from;
    while *bytes.get(end)? != b'"' {
        end += if bytes[end] == b'\\' && matches!(bytes.get(end + 1), Some(b'"' | b'\\')) { 2 } else { 1 };
    }
    // `""` is cmd's and PowerShell's way to write a quote inside quotes.
    if bytes.get(end + 1) == Some(&b'"') {
        return None;
    }
    let raw = &line[from..end];
    let text = if raw.contains("\\$") || raw.contains("\\`") {
        double_quoted(line, from, Dialect::Bash, &[])?.0
    } else {
        raw.replace("\\\"", "\"")
    };
    Some((text, end + 1, false))
}

/// A `$` that starts no expansion in any dialect: the end of a word or quote, or a character no
/// variable name begins with (`"^mod x;$"`, `'…'"$|"`). `next` is what follows it in the same word.
fn dollar_is_literal(next: Option<&u8>) -> bool {
    !next.is_some_and(|c| c.is_ascii_alphanumeric() || b"_{([*@#?$!^:-'\"".contains(c))
}

/// Whether cmd.exe would replace a `%NAME%` in the line; it leaves an unset name as typed.
fn expands_percent(line: &str, base_envs: &[(String, String)]) -> bool {
    const DYNAMIC: [&str; 7] = ["CD", "DATE", "TIME", "RANDOM", "ERRORLEVEL", "CMDCMDLINE", "CMDEXTVERSION"];
    let at: Vec<usize> = line.match_indices('%').map(|(i, _)| i).collect();
    at.windows(2).any(|w| {
        // `%PATH:~0,5%` is PATH with a modifier.
        let name = line[w[0] + 1..w[1]].split(':').next().unwrap_or("");
        !name.is_empty()
            && !name.contains(['=', '\0'])
            && (DYNAMIC.iter().any(|d| name.eq_ignore_ascii_case(d)) || env_is_set(name, base_envs))
    })
}

fn is_tok_boundary(rest: &str, len: usize) -> bool {
    rest.as_bytes().get(len).is_none_or(|b| matches!(b, b' ' | b'\t' | b'\n' | b';' | b'|' | b'&'))
}

/// The redirections `rest` starts with, and their length.
fn redirects(rest: &str, dialect: Dialect) -> Option<(&'static [Redirect], usize)> {
    use Redirect::*;
    const WHOLE: &[(&str, &[Redirect])] = &[
        ("2>&1", &[StderrToStdout]),
        ("2>/dev/null", &[StderrNull]),
        ("2> /dev/null", &[StderrNull]),
        ("2>nul", &[StderrNull]),
        ("2>NUL", &[StderrNull]),
        (">/dev/null", &[StdoutNull]),
        ("> /dev/null", &[StdoutNull]),
        ("1>/dev/null", &[StdoutNull]),
        ("&>/dev/null", &[StdoutNull, StderrToStdout]),
        ("&> /dev/null", &[StdoutNull, StderrToStdout]),
    ];
    if let Some((text, found)) = WHOLE.iter().find(|(t, _)| rest.starts_with(t) && is_tok_boundary(rest, t.len())) {
        return Some((found, text.len()));
    }
    // PowerShell's own `>` writes UTF-16.
    if dialect == Dialect::PowerShell || rest.starts_with(">&") {
        return None;
    }
    if rest.starts_with(">>") {
        return Some((&[StdoutFile { append: true }], 2));
    }
    rest.starts_with('>').then_some((&[StdoutFile { append: false }], 1))
}

/// What a Windows program gets for an argument of a Bash line: Git Bash turns `/c/Users/x`, alone or as an
/// option's value (`--out=/c/x`, `-I/c/x`), into `C:/Users/x`. `None` when only Bash can say: a folder it
/// mounts (`/tmp`), a list of paths, a `//` it unescapes, a drive path that leads nowhere. A switch
/// (`/c`), a route (`/api/v1`), a URL and prose stay as typed; Bash would turn the first two into folders
/// of its own.
fn windows_arg(program: &str, arg: String) -> Option<String> {
    const MOUNTS: [&str; 10] = ["tmp", "dev", "usr", "bin", "etc", "home", "var", "opt", "proc", "mingw64"];
    let at = match arg.as_bytes() {
        [b'/', ..] => 0,
        [b'@', b'/', ..] => 1, // `curl -d @/c/x`
        [b'-', f, b'/', ..] if f.is_ascii_alphabetic() => 2,
        _ => match arg.find("=/") {
            Some(i) => i + 1,
            None => return Some(arg),
        },
    };
    let (option, path) = arg.split_at(at);
    // Bash takes `/c/Users/.*` for a pattern.
    if option.contains(['?', ' ', '\n']) || option.contains("://") || path.contains(['*', '?', '[', '\'']) {
        return Some(arg);
    }
    if path.starts_with("//") || MOUNTS.contains(&path[1..].split('/').next().unwrap_or("")) {
        return None;
    }
    let Some(windows) = msys_drive_path(path).filter(|_| path.len() > 2) else { return Some(arg) };
    // `rg /c/Users` may look for that text; an existing path is one.
    if ["rg", "findstr"].iter().any(|p| program.eq_ignore_ascii_case(p)) && !Path::new(&windows).exists() {
        return Some(arg);
    }
    let top = windows[3..].find('/').map_or(windows.len(), |i| i + 3);
    (!path.contains(':') && Path::new(&windows[..top]).exists()).then(|| format!("{option}{windows}"))
}

/// `stage`'s paths as Bash would hand them to its program, `None` when only Bash can say. Any line may
/// start with `NAME=/c/x`, which is Bash's syntax; arguments are converted in a Bash line only.
fn convert_paths(stage: &mut Stage, base_envs: &[(String, String)], dialect: Dialect) -> Option<()> {
    let program = &stage.program;
    if builtin::is_builtin(program) || resolve::git_tool(program).is_some_and(|exe| exec::msys_runtime(&exe)) {
        return Some(());
    }
    for (_, v) in &mut stage.envs {
        if v.starts_with('/') {
            *v = windows_arg(program, std::mem::take(v))?;
        } else if v.match_indices(":/").any(|(i, _)| i != 1) && !v.contains("://") {
            return None; // `src:/c/lib` is a list of paths, `C:/lib` is one path
        }
    }
    if dialect != Dialect::Bash {
        return Some(());
    }
    let is_set = |name| env_is_set(name, base_envs) || env_is_set(name, &stage.envs);
    if is_set("MSYS_NO_PATHCONV") {
        return Some(());
    }
    if is_set("MSYS2_ARG_CONV_EXCL") {
        return None;
    }
    for a in &mut stage.args {
        a.text = windows_arg(program, std::mem::take(&mut a.text))?;
    }
    Some(())
}

/// The bytes as text, unless they are another encoding or hold NULs.
fn plain_text(b: &[u8]) -> Option<&str> {
    std::str::from_utf8(b).ok().filter(|t| !t.contains('\0'))
}

fn is_grep_pattern_flag(program: &str, word: &str) -> bool {
    program.eq_ignore_ascii_case("grep")
        && (word.starts_with("--include=") || word.starts_with("--exclude="))
}

fn glob_syntax_safe(pat: &str) -> bool {
    if pat.contains("**") || pat.starts_with(['/', '\\']) {
        return false;
    }
    // Reject drive-root globs (`C:\*.txt`: `C:` joins drive-relative on Windows) and dot-prefixed
    // globs (`.*` also names `.` and `..`).
    let names: Vec<&str> = pat.split(['/', '\\']).collect();
    let is_glob = |n: &str| n.contains(['*', '?']);
    let drive_root = names[0].ends_with(':') && names.get(1).is_some_and(|n| is_glob(n));
    !drive_root && !names.iter().any(|n| n.starts_with('.') && is_glob(n))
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

/// Expand a `*`/`?` glob against `cwd`, one path part at a time, sorted in POSIX lexicographical order.
/// Returns `None` when 0 entries match (caller falls back to real shell before side effects, or
/// preserves the literal word per POSIX default after earlier steps have run).
fn expand_glob(cwd: Option<&Path>, pat: &str) -> Option<Vec<String>> {
    let at = |p: &str| match cwd {
        Some(c) => c.join(p),
        None if p.is_empty() => PathBuf::from("."),
        None => PathBuf::from(p),
    };
    let mut found = vec![String::new()];
    let mut rest = pat;
    let mut literal_tail = false;
    while !rest.is_empty() {
        let (name, sep, tail) = match rest.find(['/', '\\']) {
            Some(p) => (&rest[..p], &rest[p..=p], &rest[p + 1..]),
            None => (rest, "", ""),
        };
        rest = tail;
        literal_tail = !name.contains(['*', '?']);
        if literal_tail {
            for path in &mut found {
                path.push_str(name);
                path.push_str(sep);
            }
            continue;
        }
        let mut next = Vec::new();
        for dir in &found {
            let Ok(entries) = std::fs::read_dir(at(dir)) else { continue };
            for entry in entries.flatten() {
                let file = entry.file_name();
                let Some(file) = file.to_str().filter(|f| !f.starts_with('.') && simple_glob_match(name, f)) else { continue };
                let hit = format!("{dir}{file}{sep}");
                // A part before a separator names a folder; a link to one counts.
                if sep.is_empty() || at(&hit).is_dir() {
                    next.push(hit);
                }
            }
        }
        found = next;
    }
    if literal_tail {
        found.retain(|p| at(p).exists());
    }
    found.sort();
    (!found.is_empty()).then_some(found)
}

/// `S=/c/repo; ls $S` as `ls /c/repo`: a plain value given once, to a name no program can see, is only text put in
/// its place. `None` when there is no such value or any doubt about one; the line then goes on as it was.
fn inline_values(line: &str, base_envs: &[(String, String)]) -> Option<String> {
    // Bash's own names, and those Git Bash sets for its children: giving one of them does more than name a text.
    const TAKEN: &[&str] = &[
        "IFS", "CDPATH", "GLOBIGNORE", "POSIXLY_CORRECT", "SHELLOPTS", "BASHOPTS", "OPTIND", "OPTARG", "RANDOM", "SECONDS", "LINENO", "UID", "EUID",
        "PPID", "PWD", "OLDPWD", "HOME", "SHELL", "SHLVL", "TERM", "TZ", "LANG", "USER", "LOGNAME", "HOSTNAME", "HOSTTYPE", "OSTYPE", "MACHTYPE", "TMPDIR",
        "ENV", "DISPLAY", "EXEPATH", "EDITOR", "PAGER", "COLUMNS", "LINES", "HISTFILE", "PROMPT_COMMAND", "TIMEFORMAT", "EXECIGNORE", "FIGNORE", "MAIL",
    ];
    const TAKEN_START: &[&str] = &["BASH", "LC_", "MSYS", "MINGW", "PS", "GIT_", "QX_", "PKG_", "ACLOCAL", "PLINK", "SSH_"];
    // A heredoc, a comment and `$'..'` have quoting of their own.
    if line.contains("<<") || line.contains("$'") || line.contains("$\"") || line.contains('#') {
        return None;
    }
    let is_name = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = line.to_string();
    let mut changed = false;
    let mut from = 0;
    loop {
        // The steps from `from` on; everything before is joined by `;` or a new line, so this step always runs.
        let step = from + out[from..].len() - out[from..].trim_start().len();
        let rest = &out[step..];
        let name_len = rest.bytes().take_while(|b| is_name(*b)).count();
        let given = (name_len > 0 && !rest.as_bytes()[0].is_ascii_digit() && rest.as_bytes().get(name_len) == Some(&b'=')).then(|| {
            let value = &rest[name_len + 1..];
            let quote = value.chars().next().filter(|c| matches!(c, '\'' | '"'));
            let open = usize::from(quote.is_some());
            let len = value[open..].bytes().take_while(|b| b.is_ascii_alphanumeric() || b"_./:-".contains(b)).count();
            let closed = quote.is_none_or(|q| value[open + len..].starts_with(q));
            (len > 0 && closed).then(|| (value[open..open + len].to_string(), name_len + 1 + len + 2 * open))
        });
        if let Some(given) = given {
            let (value, len) = given?;
            let name = rest[..name_len].to_string();
            let after = &rest[len..];
            let tail = after.trim_start_matches([' ', '\t']);
            let next = if tail.starts_with("&&") { 2 } else { usize::from(tail.starts_with([';', '\n'])) };
            if next == 0 || tail.starts_with(";;") {
                return changed.then_some(out); // `X=1 cmd`, `X=1 | cmd` or the end of the line
            }
            if TAKEN.contains(&name.as_str()) || TAKEN_START.iter().any(|t| name.starts_with(t)) || env_is_set(&name, base_envs) {
                return None;
            }
            // Named before it was given, or anywhere but in a plain `$X`: only Bash knows what is meant.
            if mentions(&out[..step], &name) {
                return None;
            }
            let put = put_value(&tail[next..], &name, &value)?;
            out = format!("{}{put}", &out[..step]);
            changed = true;
            from = step;
            continue;
        }
        // On to the next step that runs whatever this one does.
        let Some(len) = always_run_step(rest) else { return changed.then_some(out) };
        from = step + len;
        if from >= out.len() {
            return changed.then_some(out);
        }
    }
}

/// Length of `line`'s first step with the `;` or new line that ends it; `None` when `&&`, `||`, a pipe or `&` does,
/// or a quote stays open.
fn always_run_step(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'\'' => i += 1 + line[i + 1..].find('\'')?,
            b'"' => {
                i += 1;
                while *b.get(i)? != b'"' {
                    i += 1 + usize::from(b[i] == b'\\');
                }
            }
            b';' | b'\n' => return Some(i + 1),
            b'&' | b'|' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether `text` holds the word `name`, in any form.
fn mentions(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name).any(|(i, _)| !text[..i].ends_with(word) && !text[i + name.len()..].starts_with(word))
}

/// `line` with `value` for every `$name` and `${name}` that Bash would expand. `None` when the name is there in another
/// form (`name=`, `${name%x}`, `unset name`) or behind a backslash.
fn put_value(line: &str, name: &str, value: &str) -> Option<String> {
    let braced = format!("{{{name}}}");
    let mut out = String::with_capacity(line.len());
    let mut plain = String::with_capacity(line.len()); // the same without what was put in, to look for the name in
    let (mut i, mut double) = (0, false);
    while let Some(c) = line[i..].chars().next() {
        let rest = &line[i..];
        let len = match c {
            '\\' => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            '\'' if !double => 2 + rest[1..].find('\'')?,
            '"' => {
                double = !double;
                1
            }
            '$' => {
                let bare = rest[1..].strip_prefix(name).is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
                if bare || rest[1..].starts_with(&braced) {
                    out.push_str(value);
                    plain.push(' ');
                    i += 1 + if bare { name.len() } else { braced.len() };
                    continue;
                }
                1
            }
            _ => c.len_utf8(),
        };
        out.push_str(&rest[..len]);
        // Text in single quotes is nobody's variable.
        plain.push_str(if c == '\'' && !double { " " } else { &rest[..len] });
        i += len;
    }
    (!double && !mentions(&plain, name)).then_some(out)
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

    let dialect = match exec::shell_for(exec::peel_env(s).1, if auto_shell { "auto" } else { "bash" }) {
        "bash" => Dialect::Bash,
        "cmd" => Dialect::Cmd,
        _ => Dialect::PowerShell,
    };
    let bash_semantics = dialect == Dialect::Bash;
    let inlined = if bash_semantics { inline_values(s, base_envs) } else { None };
    let s = inlined.as_deref().unwrap_or(s);
    let toks = tokenize(s, auto_shell, dialect, base_envs)?;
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
            // A blank line is nothing, and an operator left open (`a &&`, `a |`) goes on to the next line.
            Tok::Newline if matches!(cur_toks.last(), None | Some(Tok::Op(OpKind::Pipe))) => {}
            Tok::Newline => {
                raw_steps.push((cur_op, std::mem::take(&mut cur_toks)));
                cur_op = ChainOp::Seq;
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

        let stage_count = raw_stages.len();
        let mut stages = Vec::with_capacity(stage_count);
        for (stage_idx, st_toks) in raw_stages.into_iter().enumerate() {
            let mut stage = Stage {
                envs: Vec::new(),
                program: String::new(),
                args: Vec::new(),
                stdin: None,
                stdout: Target::Reply,
                stderr: ErrTo::Capture,
            };
            let mut saw_redirect = false;
            let mut words: Vec<Word> = Vec::new();
            let mut st_toks = st_toks.into_iter();
            while let Some(tok) = st_toks.next() {
                // Redirects are allowed only at stage tail so they can never appear
                // before `program`, `NAME=val`, or `cd`'s directory operand.
                if words.is_empty() && !matches!(tok, Tok::Word(_)) {
                    return None;
                }
                match tok {
                    Tok::Word(_) if saw_redirect => return None,
                    Tok::Word(w) => words.push(w),
                    Tok::Heredoc(body) if stage.stdin.is_none() && stage_idx == 0 => {
                        stage.stdin = Some(body);
                        saw_redirect = true;
                    }
                    Tok::Redirect(r) => {
                        saw_redirect = true;
                        match r {
                            Redirect::StderrNull => stage.stderr = ErrTo::Null,
                            // `2>&1` copies where stdout goes now, so `2>&1 >file` is another command.
                            Redirect::StderrToStdout => stage.stderr = ErrTo::Merged,
                            _ if stage.stderr == ErrTo::Merged || !matches!(stage.stdout, Target::Reply) => return None,
                            Redirect::StdoutNull => stage.stdout = Target::Null,
                            Redirect::StdoutFile { append } => {
                                let Some(Tok::Word(w)) = st_toks.next() else { return None };
                                stage.stdout = Target::File { path: file_target(&w, dialect)?, append };
                            }
                        }
                    }
                    _ => return None,
                }
            }
            // Peel leading unquoted `NAME=value` env prefixes.
            let envs = &mut stage.envs;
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
                    || stage.stdin.is_some()
                    || !matches!(stage.stdout, Target::Reply)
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
                if args.iter().any(|a| a.has_unquoted_glob) {
                    return None;
                }
                if builtin::is_filter_name(&program) {
                    let plain: Vec<String> = args.iter().map(|w| w.text.clone()).collect();
                    builtin::try_filter(&program, &plain, "", envs)?;
                } else if !SPAWNED_FILTERS.contains(&low.as_str()) || resolve::find_on_path(&low).is_none() {
                    return None;
                }
            }
            (stage.program, stage.args) = (program, args);
            convert_paths(&mut stage, base_envs, dialect)?;
            if !stage.io_supported(stage_idx + 1 == stage_count, stage_count, dialect) {
                return None;
            }
            stages.push(stage);
        }
        // `cd` cannot be piped into another stage.
        if stages.len() > 1 && stages[0].program.eq_ignore_ascii_case("cd") {
            return None;
        }
        // `ls a b 2>&1 | head`: a built-in keeps its errors apart from its output, so it cannot tell
        // which came first. A child process writes both to one pipe.
        if stages.len() > 1
            && stages[0].stderr == ErrTo::Merged
            && builtin::is_builtin(&stages[0].program)
            && matches!(stages[1].program.to_ascii_lowercase().as_str(), "head" | "tail")
        {
            return None;
        }
        steps.push(Step { op_before, stages });
    }

    Some(Plan { steps, dialect })
}

/// Text filters that are programs of their own: they get the pipe's text on stdin. Not `awk`, `xargs`
/// or an interpreter, whose arguments are a script or a command line.
const SPAWNED_FILTERS: &[&str] = &["rg", "findstr", "jq"];

/// The path a `>` writes to, or `None` when only the shell knows which file that is.
fn file_target(w: &Word, dialect: Dialect) -> Option<String> {
    let path = if dialect == Dialect::Bash { msys_drive_path(&w.text).unwrap_or_else(|| w.text.clone()) } else { w.text.clone() };
    let name = path.rsplit(['/', '\\', ':']).next().unwrap_or("");
    let stem = name.split('.').next().unwrap_or("");
    let device = ["nul", "con", "prn", "aux"].iter().any(|d| stem.eq_ignore_ascii_case(d))
        || (stem.len() == 4 && ["com", "lpt"].iter().any(|d| stem.get(..3).is_some_and(|s| s.eq_ignore_ascii_case(d))));
    // `/tmp/x` is a folder only MSYS can place.
    (!w.has_unquoted_glob && !name.is_empty() && !device && !path.starts_with(['/', '\\'])).then_some(path)
}

impl Stage {
    /// Whether this engine can feed and store this stage's streams byte for byte.
    fn io_supported(&self, last: bool, stage_count: usize, dialect: Dialect) -> bool {
        let named = |names: &[&str]| names.iter().any(|n| self.program.eq_ignore_ascii_case(n));
        let builtin = builtin::is_builtin(&self.program) || builtin::is_filter_name(&self.program);
        // `cat <<'EOF'`: the body goes through a filter. `bash <<'EOF'` needs the shell anyway.
        if let Some(body) = &self.stdin {
            if named(&["bash", "bash.exe", "sh", "sh.exe"])
                || (builtin && builtin::try_filter(&self.program, &self.plain_args(), body, &self.envs).is_none())
            {
                return false;
            }
        }
        match &self.stdout {
            Target::Reply => true,
            Target::Null => last,
            // A child writes the file itself. A built-in's text was decoded, so only text that came
            // from the line may be written back: `cat <<'EOF'` and bash's `echo` (cmd's adds a space).
            Target::File { .. } => {
                stage_count == 1
                    && self.stderr != ErrTo::Null
                    && (!builtin || (self.stdin.is_some() && named(&["cat"])) || (dialect == Dialect::Bash && named(&["echo"])))
            }
        }
    }
}

/// The command that starts a stage's program.
fn stage_command(program: &str, args: &[String], cwd: Option<&Path>, envs: &[(String, String)], dialect: Dialect) -> Result<Command, String> {
    let mut cmd = exec::build_command_in(program, args, cwd, envs, dialect == Dialect::Bash)?;
    exec::apply_envs(&mut cmd, envs);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    Ok(cmd)
}

/// What one stage hands to the next. A program's bytes stay bytes: only an in-process filter reads
/// them as text, and another program must get exactly what was written.
enum Piped {
    Text(String),
    Bytes(Vec<u8>),
}

impl Piped {
    fn text(&self) -> Cow<'_, str> {
        match self {
            Piped::Text(t) => t.into(),
            Piped::Bytes(b) => plain_text(b).map_or_else(|| exec::decode_output(b.clone()).into(), Cow::from),
        }
    }

    /// Bytes an in-process filter would not see as they are.
    fn is_binary(&self) -> bool {
        matches!(self, Piped::Bytes(b) if plain_text(b).is_none())
    }

    fn into_text(self) -> String {
        match self {
            Piped::Text(t) => t,
            Piped::Bytes(b) => exec::decode_output(b),
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        match self {
            Piped::Text(t) => t.into_bytes(),
            Piped::Bytes(b) => b,
        }
    }

    fn push_str(&mut self, s: &str) {
        match self {
            Piped::Text(t) => t.push_str(s),
            Piped::Bytes(b) => b.extend_from_slice(s.as_bytes()),
        }
    }
}

/// Whether a filter works on the bytes themselves, so output that is not text (NULs, another encoding)
/// has to reach the real tool: decoding it for the in-process one changes what is counted or kept.
fn reads_bytes(program: &str, args: &[String]) -> bool {
    let short = |of: &[char]| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(of));
    match program.to_ascii_lowercase().as_str() {
        "wc" => short(&['c', 'm']) || args.iter().any(|a| a == "--bytes" || a == "--chars") || !args.iter().any(|a| a.starts_with('-')),
        "head" | "tail" | "cut" => short(&['c', 'b']) || args.iter().any(|a| a.starts_with("--bytes")),
        _ => false,
    }
}

/// Git's `sed` and `grep` drop the CR of every line they read. The in-process ones keep it, which a reply
/// does not show but `| rg 'x$'` and `| wc -c` do.
fn drop_cr(program: &str, args: &[String], pipe: &mut Piped) {
    let strips = ["sed", "grep"].iter().any(|p| program.eq_ignore_ascii_case(p)) && !args.iter().any(|a| a.contains("\\r"));
    if let Piped::Text(t) = pipe {
        if strips && t.contains("\r\n") {
            *t = t.replace("\r\n", "\n");
        }
    }
}

/// What `cat FILE…` writes into a pipe: the files' bytes, whole. `None` for options, a file that cannot
/// be read, or too much to hold.
fn cat_bytes(program: &str, args: &[String], cwd: Option<&Path>) -> Option<Vec<u8>> {
    if !program.eq_ignore_ascii_case("cat") || args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let paths: Vec<PathBuf> = args.iter().map(|a| builtin::path_of(cwd, a)).collect();
    let mut total = 0;
    for p in &paths {
        total += std::fs::metadata(p).ok().filter(|m| m.is_file())?.len();
    }
    if total > exec::PIPE_CAP as u64 {
        return None;
    }
    let mut all = Vec::with_capacity(total as usize);
    for p in &paths {
        all.extend(std::fs::read(p).ok()?);
    }
    Some(all)
}

/// Why a pipeline ended early: the next stage would have worked on part of the text.
fn over_note(program: &str) -> String {
    let limit = exec::PIPE_CAP >> 20;
    format!("[qx] {program} wrote over {limit} MiB into a pipe, more than qx holds; the rest of the pipeline did not run. Write it to a file first.\n")
}

fn resolve_cd_target(cur_cwd: Option<&Path>, raw: &str, dialect: Dialect) -> PathBuf {
    let resolved = (dialect == Dialect::Bash).then(|| msys_drive_path(raw)).flatten();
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
            let next = resolve_cd_target(sim_cwd.as_deref(), &s0.args[0].text, plan.dialect);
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
        if stage_command(&s0.program, &plain, sim_cwd.as_deref(), &envs, plan.dialect).is_err() {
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
            let next_dir = resolve_cd_target(cur_cwd.as_deref(), dir_arg, plan.dialect);
            if next_dir.is_dir() {
                cur_cwd = Some(std::path::absolute(&next_dir).unwrap_or(next_dir));
                last_code = 0;
            } else {
                last_code = 1;
                let text = format!("cd: {dir_arg}: No such file or directory\n");
                match stage0.stderr {
                    ErrTo::Capture => total_stderr.push_str(&text),
                    ErrTo::Merged => total_stdout.push_str(&text),
                    ErrTo::Null => {}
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

        // `<external> | head -N` (`git log | head -20`) reads no more than that.
        let reader = match &step.stages[1..] {
            [] => Reader::Reply,
            [st, ..] => match builtin::head_line_limit(&st.program, &st.plain_args()) {
                Some(n) if n > 0 => Reader::Head(n),
                _ => Reader::Stage,
            },
        };

        let (mut stage_out, pipe, next) = match run_stage0(
            stage0,
            &s0_args,
            &envs,
            cur_cwd.as_deref(),
            remaining,
            reader,
            plan.dialect,
            ctx.acquire_slot,
            !any_ran && step_idx == 0,
        ) {
            Stage0Result::Done { out, external, pipe, next } => {
                any_external |= external;
                any_ran = true;
                (out, pipe, next)
            }
            Stage0Result::NotFound(msg) => {
                // Earlier steps already executed: report exit 127 like a shell so prior stdout and
                // `||` / `;` recovery stay intact.
                any_ran = true;
                (
                    exec::Outcome { code: 127, stderr: format!("{msg}\n"), ..exec::Outcome::default() },
                    Some(Piped::Text(String::new())),
                    1,
                )
            }
            Stage0Result::Busy(out) => return Some(Ok((out, "busy"))),
            Stage0Result::FallbackToShell => return None,
            Stage0Result::Error(msg) => return Some(Err(msg)),
        };

        cut |= stage_out.cut;
        let mut over = pipe.is_none().then(|| over_note(&stage0.program));
        let mut pipe = pipe.unwrap_or_else(|| Piped::Text(String::new()));
        // A timed-out or cancelled producer must never feed partial output into a downstream
        // filter (which would overwrite exit 124 with 0 and fabricate e.g. `wc -l` -> `0`).
        if stage_out.timed_out || exec::should_stop() {
            timed_out = true;
            let text = pipe.text();
            if next < step.stages.len() && !text.is_empty() {
                total_stderr.push_str(&format!("[qx] stopped before the pipeline finished: this is what {} wrote, not the result\n", stage0.program));
            }
            total_stdout.push_str(&text);
            if stage0.stderr != ErrTo::Null {
                total_stderr.push_str(&stage_out.stderr);
            }
            last_code = 124;
            break;
        }

        let mut pipe_stderr = String::new();
        match stage0.stderr {
            ErrTo::Null => stage_out.stderr.clear(),
            ErrTo::Merged => pipe.push_str(&stage_out.stderr),
            ErrTo::Capture => {
                pipe_stderr.push_str(&stage_out.stderr);
            }
        }

        let mut stage_code = if over.is_some() { 1 } else { stage_out.code };

        if over.is_none() {
            for (i, st) in step.stages.iter().enumerate().skip(next) {
                let writer = &step.stages[i - 1];
                drop_cr(&writer.program, &writer.plain_args(), &mut pipe);
                let st_args = st.plain_args();
                if st.program.eq_ignore_ascii_case("cat") && (st_args.is_empty() || st_args == ["-"]) {
                    stage_code = 0;
                    continue; // hands on what it was given
                }
                let mut st_envs = Vec::with_capacity(ctx.base_envs.len() + st.envs.len());
                st_envs.extend(ctx.base_envs.iter().cloned());
                st_envs.extend(st.envs.iter().cloned());

                let filter = || builtin::is_filter_name(&st.program).then(|| builtin::try_filter(&st.program, &st_args, &pipe.text(), &st_envs)).flatten();
                let start_real = || stage_command(&st.program, &st_args, cur_cwd.as_deref(), &st_envs, plan.dialect);
                // `cat latin.txt | sort | wc -c`: `sort` too has to hand on what it was given.
                let counted = || step.stages[i..].iter().any(|s| reads_bytes(&s.program, &s.plain_args()));
                let real = (pipe.is_binary() && counted()).then(|| start_real().ok()).flatten();
                let in_process = if real.is_none() { filter() } else { None };
                let (f_out, passed) = if let Some(b) = in_process {
                    let mut o = b;
                    let text = std::mem::take(&mut o.stdout);
                    (o, Some(Piped::Text(text)))
                } else {
                    // A filter that is a program (`rg`), or a rare data-dependent fallback (e.g. non-ASCII `tr`/`wc`): spawn it
                    // with piped stdin so an already-started chain never aborts or re-runs.
                    let rem = ctx.hard.map(|h| h.saturating_sub(start.elapsed()));
                    let Some(cmd) = real.or_else(|| start_real().ok()) else {
                        return Some(Err(format!("failed to start filter `{}`", st.program)));
                    };
                    let _slot = match ctx.acquire_slot.map(|f| f(rem)) {
                        Some(Ok(g)) => Some(g),
                        Some(Err(msg)) => return Some(Ok((exec::Outcome::busy(msg), "busy"))),
                        None => None,
                    };
                    any_external = true;
                    let io = exec::Io { stdin: Some(pipe.into_bytes()), ..exec::Io::default() };
                    let ran = if i + 1 == step.stages.len() {
                        exec::run_io(cmd, io, rem).map(|mut o| {
                            let text = std::mem::take(&mut o.stdout);
                            (o, Some(Piped::Text(text)))
                        })
                    } else {
                        exec::run_piped(cmd, io, None, rem).map(|(o, bytes)| (o, bytes.map(Piped::Bytes)))
                    };
                    match ran {
                        Ok(r) => r,
                        Err(e) => return Some(Err(format!("failed to start: {e}"))),
                    }
                };
                if f_out.timed_out {
                    timed_out = true;
                }
                cut |= f_out.cut;
                stage_code = f_out.code;
                pipe = passed.unwrap_or_else(|| {
                    over = Some(over_note(&st.program));
                    stage_code = 1;
                    Piped::Text(String::new())
                });
                match st.stderr {
                    ErrTo::Null => {}
                    ErrTo::Merged => pipe.push_str(&f_out.stderr),
                    ErrTo::Capture => pipe_stderr.push_str(&f_out.stderr),
                }
                if timed_out || over.is_some() {
                    break;
                }
            }
        }

        if matches!(step.stages[step.stages.len() - 1].stdout, Target::Reply) {
            total_stdout.push_str(&pipe.into_text());
        }
        total_stderr.push_str(&pipe_stderr);
        total_stderr.push_str(over.as_deref().unwrap_or(""));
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

/// Who reads the first stage's output.
#[derive(Clone, Copy, PartialEq)]
enum Reader {
    Reply,
    /// `| head -N`, which the stage's own reader does.
    Head(usize),
    Stage,
}

enum Stage0Result {
    /// `pipe`: what it wrote to stdout, `None` when that was more than qx passes on. `next`: the stage
    /// that reads it.
    Done { out: exec::Outcome, external: bool, pipe: Option<Piped>, next: usize },
    NotFound(String),
    Busy(exec::Outcome),
    FallbackToShell,
    Error(String),
}

#[allow(clippy::too_many_arguments)]
fn run_stage0(
    stage: &Stage,
    args: &[String],
    envs: &[(String, String)],
    cwd: Option<&Path>,
    remaining: Option<Duration>,
    reader: Reader,
    dialect: Dialect,
    acquire_slot: Option<SlotAcquire<'_>>,
    allow_fallback: bool,
) -> Stage0Result {
    let program = stage.program.as_str();
    let started = |e| Stage0Result::Error(format!("failed to start: {e}"));
    let done = |mut out: exec::Outcome, external| {
        let pipe = Some(Piped::Text(std::mem::take(&mut out.stdout)));
        Stage0Result::Done { out, external, pipe, next: 1 }
    };
    let piped = |(out, bytes): (exec::Outcome, Option<Vec<u8>>)| Stage0Result::Done { out, external: true, pipe: bytes.map(Piped::Bytes), next: 1 };
    // Keep deadline active across both built-in execution and `acquire_slot` wait.
    let _deadline = DeadlineGuard;
    exec::set_deadline(remaining.map(|r| Instant::now() + r));

    let own_streams = stage.stdin.is_some() || !matches!(stage.stdout, Target::Reply);
    if !own_streams && !exec::needs_real_npm(envs) {
        if let Some(mut cmds) = npm::direct(program, args, cwd) {
            for c in &mut cmds {
                exec::apply_envs(c, envs);
            }
            let _slot = match acquire_slot.map(|f| f(remaining)) {
                Some(Ok(g)) => Some(g),
                Some(Err(msg)) => return Stage0Result::Busy(exec::Outcome::busy(msg)),
                None => None,
            };
            return if reader == Reader::Reply {
                exec::run_chain(cmds, stage.stderr, remaining).map_or_else(started, |out| done(out, true))
            } else {
                exec::run_chain_piped(cmds, stage.stderr, remaining).map_or_else(started, piped)
            };
        }
    }

    if let Some(bytes) = (reader == Reader::Stage).then(|| cat_bytes(program, args, cwd)).flatten() {
        return Stage0Result::Done { out: exec::Outcome::default(), external: false, pipe: Some(Piped::Bytes(bytes)), next: 1 };
    }
    // Try in-process built-in first (microseconds, zero process spawn).
    let built_in = match &stage.stdin {
        Some(body) => builtin::try_filter(program, args, body, envs),
        None => builtin::try_exec(program, args, cwd, envs),
    };
    if let Some(mut o) = built_in {
        if let Target::File { path, append } = &stage.stdout {
            let written = open_target(cwd, path, *append).and_then(|mut f| std::io::Write::write_all(&mut f, o.stdout.as_bytes()));
            o = written.map_or_else(|e| not_written(path, &e), |()| exec::Outcome { stdout: String::new(), ..o });
        }
        let out = if exec::should_stop() && o.code != 0 { o.stopped() } else { o };
        return done(out, false);
    }
    if exec::should_stop() {
        return done(exec::Outcome::default().stopped(), false);
    }

    let remaining = exec::time_left().or(remaining);
    let cmd = match stage_command(program, args, cwd, envs, dialect) {
        Ok(c) => c,
        Err(_) if allow_fallback => return Stage0Result::FallbackToShell,
        Err(e) => return Stage0Result::NotFound(e),
    };
    let _slot = match acquire_slot.map(|f| f(remaining)) {
        Some(Ok(g)) => Some(g),
        Some(Err(msg)) => return Stage0Result::Busy(exec::Outcome::busy(msg)),
        None => None,
    };
    let stdin = stage.stdin.clone().map(String::into_bytes);
    if let Reader::Head(lines) = reader {
        let io = exec::Io { stdin, err: stage.stderr, ..exec::Io::default() };
        return exec::run_piped(cmd, io, Some(lines), remaining).map_or_else(started, |(mut out, bytes)| {
            if !out.timed_out {
                out.code = 0; // `head`'s
            }
            Stage0Result::Done { out, external: true, pipe: bytes.map(Piped::Bytes), next: 2 }
        });
    }
    let out = match &stage.stdout {
        Target::Reply => exec::OutTo::Capture,
        Target::Null => exec::OutTo::Null,
        Target::File { path, append } => match open_target(cwd, path, *append) {
            Ok(f) => exec::OutTo::File(f),
            Err(e) => return done(not_written(path, &e), true),
        },
    };
    let io = exec::Io { stdin, out, err: stage.stderr };
    if reader == Reader::Stage {
        return exec::run_piped(cmd, io, None, remaining).map_or_else(started, piped);
    }
    match exec::run_io(cmd, io, remaining) {
        Ok(out) => done(out, true),
        Err(e) => started(e),
    }
}

fn open_target(cwd: Option<&Path>, path: &str, append: bool) -> std::io::Result<std::fs::File> {
    let at = cwd.map_or_else(|| PathBuf::from(path), |c| c.join(path));
    std::fs::OpenOptions::new().write(true).create(true).append(append).truncate(!append).open(at)
}

/// A shell does not start a command whose output file it cannot open.
fn not_written(path: &str, e: &std::io::Error) -> exec::Outcome {
    exec::Outcome { code: 1, stderr: format!("{path}: {e}\n"), ..exec::Outcome::default() }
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
        run_with(&[], cmd, dir)
    }

    fn run_with(envs: &[(String, String)], cmd: &str, dir: &Path) -> Option<(exec::Outcome, &'static str)> {
        let ctx = RunContext {
            shell: "auto",
            base_envs: envs,
            base_cwd: Some(dir),
            hard: Some(Duration::from_secs(300)),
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
            "echo a\necho b",
            "echo a; git status # and a note",
            "cat a.txt | findstr x",
            "git diff > out.txt",
            "python x.py > /dev/null 2>&1",
        ] {
            assert!(parse_plan(ok, "auto").is_some(), "expected plan for: {ok}");
        }
        for decline in [
            "echo $HOME",
            "echo \"hi $USER\"",
            "echo $(pwd)",
            "grep x a.txt > out.txt",
            "git log | grep x > out.txt",
            "git diff > /tmp/x",
            "git diff > nul.txt; ls",
            "git diff 2>&1 > out.txt; ls",
            "cat < in.txt",
            "cat <<EOF\n$HOME\nEOF",
            "cat <<'EOF'\nno end",
            "bash <<'EOF'\nls\nEOF",
            "for f in *.rs; do echo $f; done",
            "Get-Process | Select-Object -First 3",
            "ls -Force",
            "ls **/*.rs",
            "cat a.txt | awk '{print $1}'",
            "echo 'a''b'",
            "sleep 1 &",
            "cd /tmp && ls",
            r"cd \tmp && ls",
            r"cd 2>/dev/null C:\ && rm -rf Windows",
            "2>/dev/null QX_GUARD=off qx -c 'echo hi'",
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
        // A comment ends the line, whatever it says.
        assert_eq!(parse_plan("echo ok #; rm -rf build", "auto").unwrap().steps.len(), 1);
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
            hard: Some(Duration::from_secs(300)),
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

        let _ = fs::remove_dir_all(&d);
    }

    fn args_of(line: &str, shell: &str) -> Option<Vec<String>> {
        parse_plan(line, shell).map(|p| p.steps[0].stages[0].plain_args())
    }

    #[test]
    fn words_reach_the_program_as_the_shell_would_pass_them() {
        for (shell, line, want) in [
            // A `$` no name follows is a character, in a pattern above all.
            ("bash", r#"x "^mod a;$" 'b$' c$ "$|d""#, &["^mod a;$", "b$", "c$", "$|d"][..]),
            ("bash", r#"x "\$HOME" "a\`b" "\\n" "\n""#, &["$HOME", "a`b", r"\n", r"\n"]),
            ("bash", r#"x it\'s 'it'\''s' a\ b \( \;"#, &["it's", "it's", "a b", "(", ";"]),
            ("bash", "x HEAD~1 HEAD^ @{u} {} +%H:%M a!", &["HEAD~1", "HEAD^", "@{u}", "{}", "+%H:%M", "a!"]),
            ("bash", "x a \\\n b", &["a", "b"]),
            ("bash", "x 'a\nb'", &["a\nb"]),
            // cmd: `\"` is a quote to the program, and the `|` after it is text.
            ("auto", r#"x "a|b=\"c|d\"" "C:\\e\f" "$1" 5%"#, &[r#"a|b="c|d""#, r"C:\\e\f", "$1", "5%"]),
            // The script of a named PowerShell is that PowerShell's to expand.
            ("auto", r#"powershell -Command "$_.Name -eq \"a\"""#, &["-Command", r#"$_.Name -eq "a""#]),
            ("auto", r#"sleep 1; powershell -c "\$_""#, &["1"]),
        ] {
            assert_eq!(args_of(line, shell).as_deref(), Some(&want.iter().map(|w| w.to_string()).collect::<Vec<_>>()[..]), "{line}");
        }
        for (shell, line) in [
            ("bash", "x $1"),
            ("bash", "x $'a'"),
            ("bash", "x {a,b}"),
            ("bash", "x {1..3}"),
            ("bash", "x ~/a"),
            ("bash", "x --dir=~/a"),
            ("bash", "x -o /dev/null"),
            ("bash", "x --out=/tmp/a"),
            ("bash", "x [ab].txt"),
            ("bash", r#"x "$[1+1]""#),
            ("auto", r#"x "a""b""#),
            ("bash", r#"x "`date`""#),
            ("auto", "x %PATH%"),
            ("auto", r#"x "%PATH:~0,3%""#),
            ("auto", r#"powershell -c "a ""b"" c""#),
        ] {
            assert_eq!(args_of(line, shell), None, "{line}");
        }
        let p = parse_plan(r#"sleep 1; powershell -c "\$_""#, "auto").unwrap();
        assert_eq!(p.steps[1].stages[0].plain_args(), ["-c", "$_"]);
    }

    #[test]
    fn a_bash_line_hands_a_windows_program_windows_paths() {
        if resolve::git_bash().is_none() {
            return;
        }
        let gone = "/c/no-such-folder-qx/x";
        for (line, want) in [
            ("x /c/Windows/a.txt '/C/Program Files/x' /c/Windows /c/", &["C:/Windows/a.txt", "C:/Program Files/x", "C:/Windows", "C:/"][..]),
            ("x --out=/c/Windows/x -I/c/Windows", &["--out=C:/Windows/x", "-IC:/Windows"]),
            // Switches, routes, URLs and prose are not paths.
            ("x /c /api/v1 --route=/api/v1", &["/c", "/api/v1", "--route=/api/v1"]),
            ("x 'http://h/?p=/c/Windows/x' 'a b=/c/Windows/x'", &["http://h/?p=/c/Windows/x", "a b=/c/Windows/x"]),
            // Git's own tools read `/c/` themselves; `rg` may be asked for that text.
            ("tar -tf /c/Windows/x.tar", &["-tf", "/c/Windows/x.tar"]),
            ("rg /c/Windows/no-such-qx /c/Windows", &["/c/Windows/no-such-qx", "C:/Windows"]),
            ("MSYS_NO_PATHCONV=1 x /c/Windows /tmp/x", &["/c/Windows", "/tmp/x"]),
        ] {
            assert_eq!(args_of(line, "bash").as_deref(), Some(&want.iter().map(|w| w.to_string()).collect::<Vec<_>>()[..]), "{line}");
        }
        for line in [
            &format!("x {gone}"),
            "x /tmp/a",
            "x -o/tmp/a",
            "x --out=/tmp/a",
            "x //c",
            "x /c/Windows:/c/Users",
            "P=src:/c/Windows x a",
            "P=/tmp x a",
            "echo a | jq /tmp/x",
        ] {
            assert_eq!(args_of(line, "bash"), None, "{line}");
        }
        for (line, want) in [("P=/c/Windows x a", "C:/Windows"), ("P=C:/a x a", "C:/a"), ("U=http://h x a", "http://h"), ("B=/api x a", "/api")] {
            assert_eq!(parse_plan(line, "auto").unwrap().steps[0].stages[0].envs[0].1, want);
        }
        // The first words of a PowerShell call are the shell's to expand; its script is not.
        let home = std::env::var("USERPROFILE").unwrap();
        assert_eq!(args_of(r#"powershell -File s.ps1 "$USERPROFILE" | tail -1"#, "auto").unwrap()[2], home);
    }

    #[test]
    fn a_plain_value_given_once_is_only_text() {
        let put = |line: &str| inline_values(line, &[]);
        for (line, want) in [
            ("S=/c/repo; ls $S", " ls /c/repo"),
            ("S=src && ls $S/a ${S}b \"$S/c\"", " ls src/a srcb \"src/c\""),
            ("S='a.b'\nT=$S/x\ncat $T", "\ncat a.b/x".trim_start_matches('\n')),
            ("cd /c/x; N=3; head -$N f; echo '$N'", "cd /c/x;  head -3 f; echo '$N'"),
            ("N=3; echo $NN $N", " echo $NN 3"),
        ] {
            assert_eq!(put(line).as_deref(), Some(want), "{line}");
        }
        for line in [
            "S=a", "S=a ls $S", "S=a | cat", "S=$(pwd); ls $S", "S='a b'; ls $S", "S=~/x; ls $S", "S=*; ls $S", // no plain value, or no step
            "echo $S; S=a; echo $S", "S=a; S=b; echo $S", "S=a; unset S; echo $S", "S=a; for S in 1 2; do echo $S; done", // not given once
            "S=a; echo ${S%b}", "S=a; echo ${#S}", "S=a; echo \\$S S", "true && S=a; echo $S", "false || S=a; echo $S", "cat <<E\n$S\nE", "S=a; echo $S # it's",
            "PATH=/x; ls $PATH", "IFS=:; echo $IFS", "BASH_ENV=x; bash -c $BASH_ENV", "LC_ALL=C; sort $LC_ALL", // a program sees it
        ] {
            assert_eq!(put(line), None, "{line}");
        }
        assert_eq!(inline_values("MODE=x; echo $MODE", &[("MODE".into(), "y".into())]), None, "a child would see the new value");
    }

    #[test]
    fn a_line_with_plain_values_answers_as_bash_does() {
        let Some(bash) = crate::resolve::git_bash() else { return };
        let dir = scratch("values");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.join("b.txt"), "two\n").unwrap();
        for line in [
            "S=sub; cat $S/a.txt", "S=sub; T=$S/a.txt; wc -l < b.txt; head -1 $T", "N=2; head -$N sub/a.txt | tail -1", "D=sub && cd $D && cat a.txt",
            "P=two; grep -n $P sub/a.txt b.txt; echo \"$P: $?\"", "P=two; grep -c \"$P\" sub/a.txt; echo '$P'", "cd nope; F=b.txt; cat $F", "X=1; Y=2; echo $X-$Y ${X}0",
            "X=nope; cat $X.txt; echo after", "X=b.txt; ls $X && echo yes || echo no",
        ] {
            let Some((mine, _)) = run_in(line, &dir) else { continue };
            let theirs = std::process::Command::new(&bash).args(["-c", line]).current_dir(&dir).output().unwrap();
            assert_eq!((mine.code, mine.stdout.replace("\r\n", "\n")), (theirs.status.code().unwrap(), String::from_utf8_lossy(&theirs.stdout).into_owned()), "{line}");
        }
        assert!(run_in("S=sub; cat $S/a.txt", &dir).is_some_and(|(_, how)| how == "builtin"), "no shell for this");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bytes_and_long_streams_cross_a_pipe_whole() {
        let d = scratch("pipe");
        // A byte that is not UTF-8 reaches the next program as that byte, not as the console page's letter.
        let line = r#"python -c "import sys; sys.stdout.buffer.write(bytes([233, 10]))" | jq -R ."#;
        if resolve::find_on_path("jq").is_some() {
            let (out, _) = run_in(line, &d).unwrap();
            assert_eq!(out.stdout.trim(), "\"\u{fffd}\"", "{}", out.stderr);
        }
        // 23 MB, past what a reply holds.
        let (out, _) = run_in(r#"python -c "for i in range(1500000): print('line', i)" | wc -l"#, &d).unwrap();
        assert_eq!((out.stdout.trim(), out.cut), ("1500000", false));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_bash_line_starts_gits_tools_before_those_of_windows() {
        let Some(tar) = resolve::git_tool("tar") else { return };
        assert!(tar.ends_with(r"usr\bin\tar.exe"), "{}", tar.display());
        assert!(resolve::git_tool("no-such-qx").is_none());
        let d = scratch("git-first");
        let (out, src) = run_in("tar --version | head -1", &d).unwrap();
        assert_eq!(src, "direct");
        assert!(out.stdout.contains("GNU tar"), "{}", out.stdout);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn heredocs_lines_files_and_merged_streams_need_no_shell() {
        let d = scratch("io");
        // The body is data: its quotes, `$` and `|` reach the program untouched, and the line goes on after it.
        let line = "python - <<'EOF'\nimport sys\nprint('a | $b \"c\"')\nprint('late', file=sys.stderr)\nEOF\n\necho after";
        let (out, src) = run_in(line, &d).unwrap();
        assert_eq!(src, "direct");
        assert_eq!(out.stdout.replace("\r\n", "\n"), "a | $b \"c\"\nafter\n");
        assert_eq!(out.stderr.trim(), "late");

        // `cat > file` writes the body byte for byte; `>>` adds to it; a missing folder fails like a shell.
        fs::create_dir(d.join("sub")).unwrap();
        let (out, src) = run_in("cat > sub/f.txt <<'EOF'\nfirst é\n\tEOF \nEOF\necho 'last' >> sub/f.txt && cat sub/f.txt | wc -l", &d).unwrap();
        assert_eq!((out.code, src, out.stdout.as_str()), (0, "builtin", "3\n"), "{}", out.stderr);
        assert_eq!(fs::read(d.join("sub/f.txt")).unwrap(), "first é\n\tEOF \nlast\n".as_bytes());
        let (out, _) = run_in("python -c 'print(1)' > no/such/dir.txt || echo failed", &d).unwrap();
        assert_eq!(out.stdout, "failed\n");
        assert!(out.stderr.starts_with("no/such/dir.txt: "), "{}", out.stderr);

        // A program's own bytes go straight to the file, both streams when merged.
        let line = "python -c \"import sys; sys.stdout.buffer.write(bytes([255, 0, 10])); sys.stdout.flush(); sys.stderr.write('e')\" > raw.bin 2>&1; echo done | cat";
        let (out, _) = run_in(line, &d).unwrap();
        assert_eq!((out.stdout.as_str(), out.stderr.as_str()), ("done\n", ""));
        assert_eq!(fs::read(d.join("raw.bin")).unwrap(), [255, 0, 10, b'e']);

        // `2>&1 | tail` keeps the order a terminal shows.
        let noisy = "import sys\nfor i in range(4):\n    print('o%d' % i, flush=True)\n    print('e%d' % i, file=sys.stderr, flush=True)\n";
        fs::write(d.join("noisy.py"), noisy).unwrap();
        let (out, src) = run_in("python noisy.py 2>&1 | tail -3", &d).unwrap();
        assert_eq!((src, out.stdout.replace("\r\n", "\n").as_str()), ("direct", "e2\no3\ne3\n"));
        let (out, _) = run_in("python noisy.py 2>&1 | head -3; python noisy.py >/dev/null 2>&1; echo end", &d).unwrap();
        assert_eq!((out.stdout.replace("\r\n", "\n").as_str(), out.stderr.as_str()), ("o0\ne0\no1\nend\n", ""));

        // A glob may name folders on the way.
        for f in ["g/b/x.txt", "g/a/x.txt", "g/a/y.txt"] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), "1\n").unwrap();
        }
        fs::create_dir(d.join("g/c")).unwrap();
        let (out, src) = run_in("ls g/*/x.txt; cat g/*/*.txt | wc -l", &d).unwrap();
        assert_eq!((src, out.stdout.as_str()), ("builtin", "g/a/x.txt\ng/b/x.txt\n3\n"));

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pipe_carries_what_the_program_wrote() {
        let d = scratch("bytes");
        fs::write(d.join("latin.txt"), b"caf\xe9 a\ncaf\xe9 b\nx\n").unwrap();
        fs::write(d.join("nul.txt"), b"a\0bb\0").unwrap();
        fs::write(d.join("crlf.txt"), "foo\r\nbar\r\n").unwrap();
        fs::write(d.join("wide.py"), "import sys\nsys.stdout.write('x' * int(sys.argv[1]))\n").unwrap();
        fs::write(d.join("raw.py"), "import sys\nsys.stdout.buffer.write(open(sys.argv[1], 'rb').read())\n").unwrap();
        for (line, want) in [
            ("cat latin.txt | wc -c", "16"),
            ("python raw.py latin.txt | wc -c", "16"),
            ("cat latin.txt | sort | cat | wc -c", "16"),
            ("cat latin.txt | grep caf | wc -c", "14"),
            ("python raw.py latin.txt | wc -l", "3"),
            ("cat nul.txt | wc -c", "5"),
            // Git's sed and grep drop the CR; `cat` keeps it.
            ("sed 's/foo/X/' crlf.txt | wc -c", "6"),
            ("cat crlf.txt | grep o | wc -c", "4"),
            ("cat crlf.txt | wc -c", "10"),
        ] {
            // In a UTF-8 locale GNU sort and grep do not take these bytes as text.
            let (o, _) = run_with(&[("LC_ALL".into(), "C".into())], line, &d).unwrap_or_else(|| panic!("not planned: {line}"));
            assert_eq!((o.code, o.stdout.trim()), (0, want), "{line}: {}", o.stderr);
        }
        // Too much for the pipe is an error that shows, also when the line drops stderr.
        let (o, _) = run_in("python wide.py 21000000 2>/dev/null | wc -c", &d).unwrap();
        assert_eq!((o.code, o.stdout.as_str()), (1, ""));
        assert!(o.stderr.contains("wrote over 20 MiB into a pipe"), "{}", o.stderr);
        let python = || {
            let mut c = exec::build_command("python", &["wide.py".into(), "9000000".into()]).unwrap();
            c.current_dir(&d);
            c
        };
        let piped = |n: usize| exec::run_chain_piped((0..n).map(|_| python()).collect(), ErrTo::Capture, None).unwrap().1;
        assert_eq!(piped(2).map(|b| b.len()), Some(18_000_000));
        assert!(piped(3).is_none());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn head_lets_the_producer_finish_and_feeds_what_follows() {
        let d = scratch("head-late");
        fs::write(d.join("late.py"), "import time\nprint(1, flush=True); print(2, flush=True); time.sleep(0.3)\nopen('late.out', 'w').write('done')\n").unwrap();
        fs::write(d.join("yes.py"), "while True: print('y', flush=True)\n").unwrap();
        let (o, _) = run_in("python late.py | head -2; ls late.out", &d).unwrap();
        assert_eq!((o.code, o.stdout.replace("\r\n", "\n").as_str()), (0, "1\n2\nlate.out\n"), "{}", o.stderr);
        let (o, _) = run_in("python yes.py | head -3 | wc -l", &d).unwrap();
        assert_eq!((o.code, o.stdout.trim()), (0, "3"));
        // Much on stderr is not too much in the pipe.
        fs::write(d.join("loud.py"), "import sys\nprint('a\\nb\\nc')\nsys.stderr.write('e' * 18000000)\n").unwrap();
        let (o, _) = run_in("python loud.py | head -2 | wc -l", &d).unwrap();
        assert_eq!((o.code, o.stdout.trim()), (0, "2"));
        // Stopped in the first stage: its lines are not the pipeline's result, and the reply says so.
        fs::write(d.join("hang.py"), "import time\nprint('raw', flush=True); time.sleep(600)\n").unwrap();
        // Python has to print before the limit is up, and a busy machine can take seconds to start it: a
        // limit that saw no line is tried again with a longer one.
        let cut = |line: &str| {
            let mut secs = [1, 15, 150].into_iter();
            loop {
                let limit = Duration::from_secs(secs.next().unwrap());
                let ctx = RunContext { shell: "auto", base_envs: &[], base_cwd: Some(&d), hard: Some(limit), acquire_slot: None };
                let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                exec::set_progress_slot(Some(slot.clone()));
                let (o, _) = try_run(line, &ctx).unwrap().unwrap();
                exec::set_progress_slot(None);
                if o.stdout.trim() == "raw" || secs.len() == 0 {
                    return (o, slot);
                }
            }
        };
        // The lines `head` has are there to see while the program runs on.
        let (o, slot) = cut("python hang.py | head -1");
        assert_eq!((o.code, o.stdout.trim()), (124, "raw"));
        assert!(slot.lock().unwrap().is_some());
        let (o, _) = cut("python hang.py | wc -l");
        assert_eq!((o.code, o.stdout.trim()), (124, "raw"));
        assert!(o.stderr.contains("this is what python wrote, not the result"), "{}", o.stderr);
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

#[cfg(test)]
mod census {
    /// How each line of a JSON list would run: judged from its text, none of them is run.
    #[test]
    #[ignore]
    fn dump() {
        let text = std::fs::read_to_string(std::env::var("QX_DUMP_IN").unwrap()).unwrap();
        let lines: Vec<String> = serde_json::from_str(&text).unwrap();
        let mut out = String::new();
        for line in &lines {
            let shell = crate::exec::pick_shell(line);
            let row = if let Some(plan) = super::parse_plan_env(line, "auto", &[]) {
                let steps: Vec<Vec<(String, bool)>> = plan
                    .steps
                    .iter()
                    .map(|s| {
                        s.stages
                            .iter()
                            .enumerate()
                            .map(|(i, st)| {
                                let inside = st.program.eq_ignore_ascii_case("cd")
                                    || if i == 0 { crate::builtin::is_builtin(&st.program) } else { crate::builtin::is_filter_name(&st.program) };
                                (st.program.clone(), inside)
                            })
                            .collect()
                    })
                    .collect();
                serde_json::json!(["plan", shell, steps])
            } else {
                let paths = crate::exec::bash_places_paths(line, "auto");
                let (_, rest) = crate::exec::peel_env(line);
                match crate::exec::split_simple(rest).filter(|_| !paths) {
                    Some((p, _)) => serde_json::json!(["single", shell, [[(p.clone(), crate::builtin::is_builtin(&p))]]]),
                    None => serde_json::json!(["shell", shell, []]),
                }
            };
            out.push_str(&row.to_string());
            out.push('\n');
        }
        std::fs::write(std::env::var("QX_DUMP_OUT").unwrap(), out).unwrap();
    }
}
