//! `qx setup claude --fast-hooks`: Claude Code hooks without Git Bash.
//!
//! Claude Code runs a hook whose JSON entry has no `args` ("shell form") as
//! `bash.exe -c "<command>"`, which costs a Git Bash start on every hook run. The exec form
//! (`command` + `args`) starts the program directly. A shell-form hook converts only when Git
//! Bash would have started the very same native program with the very same arguments: the
//! program is looked up the way Git Bash looks it up, and a command that leans on the shell
//! (builtins, expansion, pipes, POSIX paths it rewrites) is left alone.
//!
//! Every converted hook runs through `qx hook exec`, which gives the program the environment
//! Git Bash would have (`PATH`, `HOME`, `MSYSTEM`, ...) and, for a trailing `|| exit 0` or
//! `|| true`, never blocks the tool call. `qx setup --remove` turns them back into shell form.

use super::jsonc::{self, Member};
use crate::client::Client;
use std::ffi::OsString;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// How a shell-form hook runs once it is converted.
#[derive(Debug, PartialEq)]
pub struct Conversion {
    /// The new `command`: qx, which starts the program.
    pub command: String,
    pub args: Vec<String>,
    /// The program the hook starts (an absolute path), for the report line.
    pub program: String,
}

/// One shell-form hook in the settings file, and what converting it would do.
#[derive(Debug)]
pub struct Hook {
    pub event: String,
    pub matcher: String,
    pub command: String,
    /// The `"command"` member's bytes, from its key through its value.
    member: Range<usize>,
    /// Where that member's value starts: what lies between the key and it is the file's colon style.
    value_start: usize,
    pub verdict: Result<Conversion, &'static str>,
}

impl Hook {
    /// `PreToolUse[Bash]`: the event and its matcher, empty when the group has none.
    pub fn label(&self) -> String {
        format!("{}[{}]", self.event, self.matcher)
    }
}

/// Finds the program a hook's first word names, or says why the hook has to keep its shell.
pub type Resolve<'a> = &'a dyn Fn(&str) -> Result<PathBuf, &'static str>;

/// The program Git Bash would start for `word`. Its lookup order is `<git>\ucrt64\bin` (`mingw64` in an older Git),
/// `<git>\usr\bin`, `<home>\bin`, then the Windows PATH (absolute entries only: a relative one
/// means another folder for every cwd). A word with a slash is a path and is used as written.
pub fn git_bash_program(
    word: &str,
    git: Option<&Path>,
    home: Option<&Path>,
    path: &[PathBuf],
) -> Result<PathBuf, &'static str> {
    // Without Git, Claude Code runs the hook through whatever shell it finds, which qx cannot predict.
    let Some(git) = git else { return Err("Git Bash not found") };
    if word.contains(['/', '\\']) {
        let program = PathBuf::from(word);
        return if !program.is_file() {
            Err("program not found")
        } else if inside(&program, git) {
            Err("Git Bash tool")
        } else {
            Ok(program)
        };
    }
    let git_dirs = [git.join(crate::resolve::git_flavor(git)).join("bin"), git.join("usr").join("bin")];
    let dirs = git_dirs
        .iter()
        .cloned()
        .chain(home.map(|h| h.join("bin")))
        .chain(path.iter().filter(|d| d.is_absolute()).cloned());
    for dir in dirs {
        let exact = dir.join(word);
        let hit = if exact.is_file() {
            // bash starts a file by its exact name: only a native one runs without it.
            if !is_native(&exact) {
                return Err("script on PATH");
            }
            exact
        } else {
            let exe = dir.join(format!("{word}.exe"));
            if !exe.is_file() {
                continue;
            }
            exe
        };
        // What Git ships (`bash`, `find`, `sort`, `curl`, `git` itself) is built to run inside Git Bash.
        return if inside(&hit, git) { Err("Git Bash tool") } else { Ok(hit) };
    }
    Err("program not found")
}

fn is_native(file: &Path) -> bool {
    file.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"))
}

/// Whether `path` lies under `root`, the way Windows compares paths.
fn inside(path: &Path, root: &Path) -> bool {
    let lower = |p: &Path| p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let root = lower(root);
    lower(path).strip_prefix(root.trim_end_matches('\\')).is_some_and(|rest| rest.starts_with('\\'))
}

/// The home Git's launcher gives Bash: `HOME`, else the folder of `HOMEDRIVE` and `HOMEPATH` (a server share on some
/// company PCs, `system32` for a service), else `USERPROFILE`. An empty variable counts as none.
pub fn bash_home(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |key: &str| env(key).filter(|v| !v.is_empty());
    let drive_home = || {
        let mut home = env("HOMEDRIVE").unwrap_or_default();
        home.push(set("HOMEPATH")?);
        Some(PathBuf::from(home)).filter(|h| h.is_dir() && !h.file_name().is_some_and(|n| n.eq_ignore_ascii_case("system32")))
    };
    set("HOME").map(PathBuf::from).or_else(drive_home).or_else(|| set("USERPROFILE").map(PathBuf::from))
}

/// [`git_bash_program`] for this machine.
pub fn resolve_program(word: &str) -> Result<PathBuf, &'static str> {
    git_bash_program(
        word,
        crate::resolve::git_root_dir().as_deref(),
        bash_home(&|key: &str| std::env::var_os(key)).as_deref(),
        crate::resolve::path_dirs(),
    )
}

/// Whether Git Bash would rewrite `arg` before a native program sees it: a POSIX path (`/c/x`,
/// `--file=/c/x`, `-I/c/inc`, `@/tmp/y`, a list with a `/`-led element) becomes a Windows one, and
/// two backslashes become one. A URL, a drive path (`C:/x`) and a relative path are left as they
/// are. This errs toward rewriting: a word Git Bash would leave alone may be refused, never the reverse.
fn msys_rewrites(arg: &str) -> bool {
    if arg.contains(r"\\") {
        return true;
    }
    if arg.contains("://") {
        return false;
    }
    let b = arg.as_bytes();
    if b.len() > 2 && b[0] == b'-' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
        return true;
    }
    // A `/` that follows nothing but punctuation starts a path (`/x`, `@/x`, `+/x`, `__/x`), counted
    // from the start of the word and from after its last `=`. A letter, a digit, `.`, `-`, `~`, `*` or `[`
    // before it makes the word something else (`a/b`, `./x`, `~/x`, `-/x`).
    let word_char = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'~' | b'*' | b'[');
    let path_after_punctuation = |from: usize| {
        let rest = &b[from..];
        rest.iter().position(|&c| c == b'/').is_some_and(|slash| !rest[..slash].iter().any(word_char))
    };
    if path_after_punctuation(0) || b.iter().rposition(|&c| c == b'=').is_some_and(|eq| path_after_punctuation(eq + 1)) {
        return true;
    }
    // `X:` before the slash is a drive when the letter stands alone in its element.
    let drive = |colon: usize| {
        colon >= 1 && b[colon - 1].is_ascii_alphabetic() && (colon == 1 || matches!(b[colon - 2], b'=' | b':' | b',' | b';'))
    };
    b.windows(2).enumerate().any(|(i, w)| match (w[0], w[1]) {
        (b'=' | b',', b'/') => true,
        (b':', b'/') => !drive(i),
        _ => false,
    })
}

/// What a hook may start with that is the shell's own, on top of `hook::BASH_WORDS`, whatever program of
/// that name exists.
const SHELL_ONLY_WORDS: &[&str] = &["!", "[", "[[", "compopt"];

/// The shell's never-block endings: a failing hook then exits 0, which Claude Code never reads as a block.
const NEVER_BLOCK: [&str; 2] = ["|| exit 0", "|| true"];

/// Why a character outside quotes means something to a shell, or `None` for a plain one.
fn shell_syntax(c: char, next: Option<&char>) -> Option<&'static str> {
    Some(match c {
        '$' if next == Some(&'(') => "command substitution",
        '$' => "uses $VAR",
        '`' => "backticks",
        '~' => "uses ~",
        '*' | '?' | '[' | ']' => "glob",
        '{' | '}' => "braces",
        ';' => "uses ;",
        '&' => "uses &",
        '|' if next == Some(&'|') => "uses ||",
        '|' => "pipe",
        '<' | '>' => "redirect",
        '(' | ')' => "parens",
        '#' => "comment",
        '\\' => "backslash",
        _ => return None,
    })
}

/// The words of `command` as a shell would pass them, and whether it ended in a never-block suffix.
/// Only plain words and quoted runs are understood; anything else is the reason to leave the hook.
fn tokenize(command: &str) -> Result<(Vec<String>, bool), &'static str> {
    if command.contains(['\n', '\r']) {
        return Err("multi-line");
    }
    let trimmed = command.trim_end_matches([' ', '\t']);
    let suffix = NEVER_BLOCK.iter().find_map(|s| trimmed.strip_suffix(s));
    let mut chars = suffix.unwrap_or(trimmed).chars().peekable();
    let mut words = Vec::new();
    let mut word = String::new();
    // A quoted run makes a word even when it is empty (`""`).
    let mut open = false;
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if open {
                    words.push(std::mem::take(&mut word));
                    open = false;
                }
            }
            '\'' => {
                open = true;
                loop {
                    match chars.next() {
                        None => return Err("unbalanced quote"),
                        Some('\'') => break,
                        Some(c) => word.push(c),
                    }
                }
            }
            '"' => {
                open = true;
                loop {
                    match chars.next() {
                        None => return Err("unbalanced quote"),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('"' | '\\')) => word.push(e),
                            _ => return Err("backslash"),
                        },
                        Some(c @ ('$' | '`')) => return Err(shell_syntax(c, chars.peek()).unwrap_or("uses $VAR")),
                        Some(c) => word.push(c),
                    }
                }
            }
            c => {
                if let Some(reason) = shell_syntax(c, chars.peek()) {
                    return Err(reason);
                }
                open = true;
                word.push(c);
            }
        }
    }
    if open {
        words.push(word);
    }
    Ok((words, suffix.is_some()))
}

/// The exec form of a shell-form `command`, or why a shell has to keep it.
pub fn convert_command(command: &str, qx: &Path, resolve: Resolve) -> Result<Conversion, &'static str> {
    let (words, never_block) = tokenize(command)?;
    let Some((program, rest)) = words.split_first() else { return Err("empty command") };
    if program.is_empty() {
        return Err("empty program");
    }
    if crate::hook::BASH_WORDS.contains(&program.as_str()) || SHELL_ONLY_WORDS.contains(&program.as_str()) {
        return Err("shell builtin");
    }
    let path = resolve(program)?;
    if !path.is_absolute() {
        return Err("program path is relative");
    }
    // A script (`.cmd`, `.bat`) needs a shell to start; only an executable runs the way it was meant to.
    if !is_native(&path) {
        return Err("program is not an .exe");
    }
    if rest.iter().any(|arg| msys_rewrites(arg)) {
        return Err("POSIX path argument");
    }
    let program = path.to_string_lossy().into_owned();
    let mut args: Vec<String> = vec!["hook".into(), "exec".into()];
    if never_block {
        args.push("--never-block".into());
    }
    args.push("--".into());
    args.push(program.clone());
    args.extend_from_slice(rest);
    Ok(Conversion { command: qx.to_string_lossy().into_owned(), args, program })
}

/// The members of the object at `start`; none when the value there is not an object.
fn object_members(text: &str, start: usize) -> Result<Vec<Member>, String> {
    if text.as_bytes().get(start) != Some(&b'{') {
        return Ok(Vec::new());
    }
    Ok(jsonc::members(text, start)?.0)
}

/// The elements of the array at `start`; none when the value there is not an array.
fn array_items(text: &str, start: usize) -> Result<Vec<Range<usize>>, String> {
    if text.as_bytes().get(start) != Some(&b'[') {
        return Ok(Vec::new());
    }
    Ok(jsonc::array_at(text, start)?.1)
}

fn string_at(text: &str, m: &Member) -> Option<String> {
    serde_json::from_str(&text[m.value_start..m.value_end]).ok()
}

/// A hook object in the settings file: the event and matcher it sits under, where it opens, and its members.
struct HookObject {
    event: String,
    matcher: String,
    start: usize,
    members: Vec<Member>,
}

/// Every object in a `hooks.<event>[].hooks[]` list, in file order.
fn hook_objects(text: &str) -> Result<Vec<HookObject>, String> {
    let mut found = Vec::new();
    let Some(hooks) = jsonc::member(text, &["hooks"])? else { return Ok(found) };
    for event in object_members(text, hooks.start)? {
        for group in array_items(text, event.value_start)? {
            let group = object_members(text, group.start)?;
            let Some(list) = group.iter().find(|m| m.key == "hooks") else { continue };
            let matcher = group.iter().find(|m| m.key == "matcher").and_then(|m| string_at(text, m)).unwrap_or_default();
            for item in array_items(text, list.value_start)? {
                found.push(HookObject {
                    event: event.key.clone(),
                    matcher: matcher.clone(),
                    start: item.start,
                    members: object_members(text, item.start)?,
                });
            }
        }
    }
    Ok(found)
}

/// Whether one of `keys` appears twice in the object: which value counts is then up to the reader,
/// and qx does not guess.
fn repeats_a_key(members: &[Member], keys: &[&str]) -> bool {
    keys.iter().any(|k| members.iter().filter(|m| m.key == *k).count() > 1)
}

/// Every shell-form hook in the settings `text`, in file order.
pub fn scan(text: &str, qx: &Path, resolve: Resolve) -> Result<Vec<Hook>, String> {
    Ok(hook_objects(text)?.iter().filter_map(|o| shell_hook(text, o, qx, resolve)).collect())
}

/// The hook when its members make it a shell-form command hook: `"type": "command"`, a string
/// `command`, and neither `args` nor `shell`.
fn shell_hook(text: &str, hook: &HookObject, qx: &Path, resolve: Resolve) -> Option<Hook> {
    if repeats_a_key(&hook.members, &["type", "command", "args", "shell"]) {
        return None;
    }
    let find = |key: &str| hook.members.iter().find(|m| m.key == key);
    if find("args").is_some() || find("shell").is_some() || string_at(text, find("type")?)? != "command" {
        return None;
    }
    let command = find("command")?;
    let line = string_at(text, command)?;
    Some(Hook {
        event: hook.event.clone(),
        matcher: hook.matcher.clone(),
        member: command.key_start..command.value_end,
        value_start: command.value_start,
        verdict: convert_command(&line, qx, resolve),
        command: line,
    })
}

/// `text` with every convertible hook in exec form; the other bytes are the ones they were.
/// The new `args` member copies the file's own spacing: the line break and indent before the
/// `command` key, and the way it writes a colon.
pub fn rewrite(text: &str, hooks: &[Hook]) -> String {
    let json = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let mut out = String::with_capacity(text.len() + 256);
    let mut at = 0;
    for hook in hooks {
        let Ok(c) = &hook.verdict else { continue };
        let before = text[..hook.member.start].trim_end();
        let lead = &text[before.len()..hook.member.start];
        let sep = if before.ends_with([',', '{']) { format!(",{lead}") } else { ", ".to_string() };
        let upto = text[..hook.value_start].trim_end();
        let colon = if upto.ends_with(':') { &text[upto.len() - 1..hook.value_start] } else { ": " };
        let items = c.args.iter().map(|a| json(a)).collect::<Vec<_>>().join(if colon.contains(' ') { ", " } else { "," });
        out.push_str(&text[at..hook.member.start]);
        out.push_str(&format!("\"command\"{colon}{}{sep}\"args\"{colon}[{items}]", json(&c.command)));
        at = hook.member.end;
    }
    out.push_str(&text[at..]);
    out
}

/// A hook `--fast-hooks` wrote: qx's `hook exec` entry, and the shell line it came from.
struct ExecHook {
    /// Where its object opens.
    start: usize,
    /// The `command` value, and the `args` member from its key through its value.
    command: Range<usize>,
    args: Range<usize>,
    shell: String,
}

/// A word the shell passes on as it stands: double-quoted, with what the quotes would act on escaped.
fn quote(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('"');
    for c in word.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn exec_hook(text: &str, hook: &HookObject) -> Option<ExecHook> {
    if repeats_a_key(&hook.members, &["command", "args"]) {
        return None;
    }
    let find = |key: &str| hook.members.iter().find(|m| m.key == key);
    let (command, args) = (find("command")?, find("args")?);
    let exe = string_at(text, command)?;
    if !Path::new(&exe).file_stem().is_some_and(|s| s.eq_ignore_ascii_case("qx")) {
        return None;
    }
    let list: Vec<String> = serde_json::from_str(&jsonc::to_strict_json(&text[args.value_start..args.value_end])).ok()?;
    let [verb, sub, rest @ ..] = list.as_slice() else { return None };
    if verb != "hook" || sub != "exec" {
        return None;
    }
    let (never_block, rest) = match rest {
        [flag, rest @ ..] if flag == "--never-block" => (true, rest),
        _ => (false, rest),
    };
    let [dashes, words @ ..] = rest else { return None };
    if dashes != "--" || words.is_empty() {
        return None;
    }
    let mut shell = words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
    if never_block {
        shell.push_str(" || exit 0");
    }
    Some(ExecHook {
        start: hook.start,
        command: command.value_start..command.value_end,
        args: args.key_start..args.value_end,
        shell,
    })
}

/// `text` with every hook `--fast-hooks` converted back in shell form: each word double-quoted,
/// ` || exit 0` where it never blocked. Other hooks, qx's own among them, stay as they are.
pub fn restore(text: &str) -> Result<String, String> {
    let mut text = text.to_string();
    loop {
        // Each edit moves what follows it, so the hooks are looked up again after every one.
        let objects = hook_objects(&text)?;
        let found = objects.iter().find_map(|o| exec_hook(&text, o));
        let Some(hook) = found else { return Ok(text) };
        let shell = serde_json::to_string(&hook.shell).unwrap_or_default();
        let (command, args) = (hook.command, hook.args);
        // The member that comes later in the file goes first, so the other one's offsets still hold.
        let edited = if args.start > command.start {
            let cut = jsonc::cut(&text, hook.start, args.start, args.end);
            format!("{}{shell}{}", &cut[..command.start], &cut[command.end..])
        } else {
            let swapped = format!("{}{shell}{}", &text[..command.start], &text[command.end..]);
            jsonc::cut(&swapped, hook.start, args.start, args.end)
        };
        if edited == text {
            return Err("a qx hook exec entry could not be rewritten".into());
        }
        text = edited;
    }
}

/// The file beside `file` that holds it as it was before the last conversion.
fn backup_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".fast-hooks.qx-bak");
    file.with_file_name(name)
}

/// Convert the shell-form hooks in `file`; one report line per converted hook. `dry` writes nothing.
/// A conversion first copies the file to `backup_path`: the `.qx-bak` of `qx setup` is the first one
/// ever made, long before this edit.
pub fn convert_file(file: &Path, qx: &Path, resolve: Resolve, dry: bool) -> Result<Vec<String>, String> {
    let Some(text) = super::read_optional(file)? else { return Ok(Vec::new()) };
    let hooks = scan(&text, qx, resolve).map_err(|e| format!("{}: {e}", file.display()))?;
    let lines: Vec<String> = hooks
        .iter()
        .filter_map(|h| {
            let c = h.verdict.as_ref().ok()?;
            Some(format!("claude: hook {}: {} -> exec {}", h.label(), h.command, c.program))
        })
        .collect();
    if lines.is_empty() || dry {
        return Ok(lines);
    }
    // A hook pointed at a qx.exe that is not there would fail on every tool call.
    if !qx.is_file() {
        return Err(format!("{} does not exist: run `qx deploy` first", qx.display()));
    }
    let edited = rewrite(&text, &hooks);
    if super::parse_strict(&edited).is_none() {
        return Err(format!("the edit would leave {} unparseable; edit it by hand", file.display()));
    }
    let backup = backup_path(file);
    std::fs::copy(file, &backup).map_err(|e| format!("cannot write {}: {e}", backup.display()))?;
    let change = super::Change { client: Client::ClaudeCode, file: file.to_path_buf(), edit: super::Edit::Changed(edited) };
    super::apply(&change).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    Ok(lines)
}

/// `qx setup claude --fast-hooks [--dry-run]`.
pub fn run(paths: &super::Paths, dry: bool) -> i32 {
    let Some(qx) = crate::deploy::canonical() else {
        eprintln!("qx setup: no cargo bin directory (set CARGO_HOME or USERPROFILE)");
        return 2;
    };
    let file = super::claude_settings(paths);
    match convert_file(&file, &qx, &resolve_program, dry) {
        Ok(lines) => {
            for line in &lines {
                println!("{line}");
            }
            let n = lines.len();
            if dry {
                println!("claude: would convert {n} hook(s) to exec form in {} (dry run, nothing written)", file.display());
            } else if n > 0 {
                println!(
                    "claude: converted {n} hook(s) to exec form in {} (the file before: {})",
                    file.display(),
                    backup_path(&file).display()
                );
            } else {
                println!("claude: converted 0 hook(s) to exec form in {}", file.display());
            }
            0
        }
        Err(e) => {
            println!("claude: refused: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const QX: &str = r"C:\qx\qx.exe";

    /// A fixed lookup: the table tests do not depend on what this machine has installed.
    fn fake(word: &str) -> Result<PathBuf, &'static str> {
        match word {
            "mytool" => Ok(r"C:\bin\mytool.exe".into()),
            "node" => Ok(r"C:\bin\node.exe".into()),
            "x" => Ok(r"C:\bin\x.exe".into()),
            "npx" => Ok(r"C:\bin\npx.cmd".into()),
            "find" => Err("Git Bash tool"),
            w if w.starts_with("C:") && w.ends_with(".exe") => Ok(w.into()),
            _ => Err("program not found"),
        }
    }

    fn convert(command: &str) -> Result<Conversion, &'static str> {
        convert_command(command, Path::new(QX), &fake)
    }

    fn words(c: &Conversion) -> Vec<&str> {
        c.args.iter().map(String::as_str).collect()
    }

    #[test]
    fn every_conversion_runs_through_the_wrapper() {
        let c = convert("mytool hook claude").unwrap();
        assert_eq!(c.command, QX);
        assert_eq!(words(&c), ["hook", "exec", "--", r"C:\bin\mytool.exe", "hook", "claude"]);
        assert_eq!(c.program, r"C:\bin\mytool.exe");
        let c = convert(r#""C:/Program Files/nodejs/node.exe" "C:/h/a b.mjs""#).unwrap();
        assert_eq!(c.command, QX);
        assert_eq!(words(&c), ["hook", "exec", "--", "C:/Program Files/nodejs/node.exe", "C:/h/a b.mjs"]);
    }

    #[test]
    fn never_block_suffix_keeps_the_hook_from_blocking() {
        for command in [
            r#"node "C:/x/y.cjs" pre-bash || exit 0"#,
            r#"node "C:/x/y.cjs" pre-bash || true"#,
            "node \"C:/x/y.cjs\" pre-bash || exit 0 \t ",
        ] {
            let c = convert(command).unwrap();
            assert_eq!(c.command, QX, "{command}");
            assert_eq!(
                words(&c),
                ["hook", "exec", "--never-block", "--", r"C:\bin\node.exe", "C:/x/y.cjs", "pre-bash"],
                "{command}"
            );
            assert_eq!(c.program, r"C:\bin\node.exe");
        }
        let c = convert("x || true").unwrap();
        assert_eq!(words(&c), ["hook", "exec", "--never-block", "--", r"C:\bin\x.exe"]);
        // Only the exact suffix means "never block"; any other `||` is the shell's.
        assert_eq!(convert("x ||  true").unwrap_err(), "uses ||");
        assert_eq!(convert("x || exit 1").unwrap_err(), "uses ||");
    }

    #[test]
    fn quotes_group_words_and_keep_their_text() {
        let c = convert(r#"mytool 'a $b' "c \"d\" \\ e" "" plain"#).unwrap();
        assert_eq!(&words(&c)[4..], ["a $b", r#"c "d" \ e"#, "", "plain"]);
        let c = convert(r#"mytool a"b c"d"#).unwrap();
        assert_eq!(&words(&c)[4..], ["ab cd"]);
        let c = convert("mytool\ta   b").unwrap();
        assert_eq!(&words(&c)[4..], ["a", "b"]);
    }

    #[test]
    fn what_a_shell_would_change_is_left_alone() {
        let cases: &[(&str, &str)] = &[
            ("mytool $HOME", "uses $VAR"),
            (r#"mytool "$HOME""#, "uses $VAR"),
            (r#"mytool "${CLAUDE_PLUGIN_ROOT}/hook.mjs""#, "uses $VAR"),
            ("mytool $(x)", "command substitution"),
            ("mytool `x`", "backticks"),
            (r#"mytool "`x`""#, "backticks"),
            ("mytool a | x", "pipe"),
            ("mytool a || x", "uses ||"),
            ("mytool a; x", "uses ;"),
            ("mytool a && x", "uses &"),
            ("mytool a & x", "uses &"),
            ("mytool > f", "redirect"),
            ("mytool < f", "redirect"),
            ("~/bin/x", "uses ~"),
            ("mytool *.json", "glob"),
            ("mytool a?", "glob"),
            ("mytool [a]", "glob"),
            ("mytool {a,b}", "braces"),
            ("mytool (a)", "parens"),
            ("mytool a # b", "comment"),
            (r"mytool a\ b", "backslash"),
            (r#"mytool "C:\x""#, "backslash"),
            (r#"mytool "oops"#, "unbalanced quote"),
            ("mytool 'oops", "unbalanced quote"),
            ("mytool a\ntool b", "multi-line"),
            ("", "empty command"),
            ("   ", "empty command"),
            ("|| exit 0", "empty command"),
            (r#""" a"#, "empty program"),
            ("nope a", "program not found"),
            ("npx tsc", "program is not an .exe"),
            ("mytool 'a || exit 0", "unbalanced quote"),
            // What the lookup says about the program is the reason.
            ("find . -name x.txt", "Git Bash tool"),
            // Bash builtins and keywords are the shell's own: no program starts them.
            ("echo hi", "shell builtin"),
            ("echo hi || exit 0", "shell builtin"),
            ("pwd", "shell builtin"),
            ("printf x", "shell builtin"),
            ("true", "shell builtin"),
            ("test -f x", "shell builtin"),
            ("exit 1", "shell builtin"),
            ("cd /x", "shell builtin"),
            (". x", "shell builtin"),
            ("source x", "shell builtin"),
            ("export A=1", "shell builtin"),
            ("kill 1", "shell builtin"),
            ("command x", "shell builtin"),
            ("if x", "shell builtin"),
            ("time x", "shell builtin"),
            ("! x", "shell builtin"),
            // Git Bash rewrites a POSIX path for a native program; direct exec would not.
            ("mytool /c/x", "POSIX path argument"),
            ("mytool //x", "POSIX path argument"),
            ("x --file=/c/x", "POSIX path argument"),
            ("node /c/Users/USER/hook.js || exit 0", "POSIX path argument"),
            ("mytool a /tmp/x", "POSIX path argument"),
            ("mytool @/tmp/y", "POSIX path argument"),
            ("mytool x=@/tmp/y", "POSIX path argument"),
            (r"mytool '\\server\share'", "POSIX path argument"),
            (r"mytool 'a\\b'", "POSIX path argument"),
        ];
        for (command, reason) in cases {
            assert_eq!(convert(command).unwrap_err(), *reason, "{command:?}");
        }
    }

    #[test]
    fn windows_paths_and_urls_are_not_posix_paths() {
        let c = convert(r#"mytool C:/x "C:\\x" --f=C:/x https://x ./x a/b -x --y=z"#).unwrap();
        assert_eq!(&words(&c)[4..], ["C:/x", r"C:\x", "--f=C:/x", "https://x", "./x", "a/b", "-x", "--y=z"]);
    }

    #[test]
    fn bash_looks_in_the_bin_folder_of_home_before_userprofile() {
        let root = temp("home");
        for file in ["git/usr/bin/x.exe", "ha/bin/dup.exe", "hb/bin/dup.exe"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let (git, ha, hb) = (root.join("git"), root.join("ha"), root.join("hb"));
        let env = |pairs: Vec<(&'static str, PathBuf)>| {
            move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone().into_os_string())
        };
        let both = env(vec![("HOME", ha.clone()), ("USERPROFILE", hb.clone())]);
        assert_eq!(bash_home(&both), Some(ha.clone()));
        assert_eq!(bash_home(&env(vec![("USERPROFILE", hb.clone())])), Some(hb.clone()));
        assert_eq!(bash_home(&env(vec![("HOME", PathBuf::new()), ("USERPROFILE", hb.clone())])), Some(hb.clone()));
        assert_eq!(bash_home(&env(vec![])), None);
        // `HOMEPATH` counts when the folder is there.
        let by_path = |home: PathBuf| bash_home(&env(vec![("HOMEPATH", home), ("USERPROFILE", hb.clone())]));
        assert_eq!(by_path(ha.clone()), Some(ha.clone()));
        assert_eq!(by_path(root.join("gone")), Some(hb.clone()));
        // The lookup goes by that home, so a hook finds the program bash would.
        let find = |home: Option<PathBuf>| git_bash_program("dup", Some(&git), home.as_deref(), &[]);
        assert_eq!(find(bash_home(&both)), Ok(ha.join("bin").join("dup.exe")));
        assert_eq!(find(Some(hb.clone())), Ok(hb.join("bin").join("dup.exe")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn git_bash_rewrites_these_arguments_and_only_these() {
        for rewritten in [
            "/c/x", "/tmp/x", "//x", "/", "--file=/c/x", "a,/b", "-I/c/inc", "PATH=/a:/b", "/usr/bin:/bin",
            // A path that starts after punctuation, from the start of the word or after the last `=`.
            "@/tmp/y", "+/x", "!/x", "%/x", "^/x", "_/x", "#/x", "$/x", "&/x", "(/x", "{/x", "|/x", ";/x", "</x", "\"/x",
            "__/x", "!!/x", "x=@/tmp/y", "--f=+/x", "a=b=@/y",
            // Two backslashes become one.
            r"\\server\share", r"a\\b", r"C:\\x", r"--f=\\y", r"\\",
            // Punctuation only: Git Bash leaves `@@/x` alone, but the rule is simpler than that exception.
            "@@/x",
        ] {
            assert!(msys_rewrites(rewritten), "{rewritten}");
        }
        for kept in [
            "C:/x", r"C:\x", "--f=C:/x", "https://x", "a=https://x/y", "./x", "a/b", "x:y", "-x", "--flag", "", "a=b", "C:/a;C:/b",
            "-/x", "0/x", "a/x", "~/x", "*/x", "[/x", "a@/x", "-o@/x", "x=a/b", "--include/x", "-ab/x", "-1/x", "D:/x",
            "x:/y", "a;/b", "file:///x", r"a\b", r"--f=C:\y",
        ] {
            assert!(!msys_rewrites(kept), "{kept}");
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-fasthooks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn programs_are_found_the_way_git_bash_finds_them() {
        let root = temp("lookup");
        for file in [
            "git/cmd/git.exe",
            "git/usr/bin/find.exe",
            "git/usr/bin/bash.exe",
            "git/mingw64/bin/curl.exe",
            "tools/node.exe",
            "tools/npx",
            "tools/npx.cmd",
            "tools/find.exe",
            "tools/bash.exe",
            "tools/dup.exe",
            "home/bin/dup.exe",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let (git, home) = (root.join("git"), root.join("home"));
        let path = vec![git.join("cmd"), root.join("tools")];
        let find = |word: &str| git_bash_program(word, Some(&git), Some(&home), &path);
        let node = root.join("tools").join("node.exe");
        assert_eq!(find("node"), Ok(node.clone()));
        assert_eq!(find("node.exe"), Ok(node.clone()));
        // `<home>\bin` comes before the Windows PATH.
        assert_eq!(find("dup"), Ok(root.join("home").join("bin").join("dup.exe")));
        // What Git ships wins over a Windows tool of the same name, and runs differently outside Git Bash.
        for word in ["find", "bash", "curl", "git"] {
            assert_eq!(find(word), Err("Git Bash tool"), "{word}");
        }
        // bash runs an extensionless script before it would look at npx.cmd.
        assert_eq!(find("npx"), Err("script on PATH"));
        assert_eq!(find("nothere"), Err("program not found"));
        // A path is used as written.
        assert_eq!(find(&node.to_string_lossy()), Ok(node));
        assert_eq!(find(&root.join("tools").join("gone.exe").to_string_lossy()), Err("program not found"));
        // Named by its path, a Git tool is still one: started outside Git Bash it globs its own arguments.
        assert_eq!(find(&git.join("usr").join("bin").join("find.exe").to_string_lossy()), Err("Git Bash tool"));
        // Without Git, Claude Code picks some other shell: nothing is known.
        assert_eq!(git_bash_program("node", None, Some(&home), &path), Err("Git Bash not found"));
        // A relative PATH entry means a different folder for every cwd.
        assert_eq!(git_bash_program("node", Some(&git), None, &[PathBuf::from("tools")]), Err("program not found"));
        let _ = std::fs::remove_dir_all(&root);
    }

    const MIXED: &str = r#"{
  "hooks": {
    "Stop": [
      { "hooks": [
        { "type": "command", "command": "C:\\Windows\\System32\\cmd.exe", "args": ["/d", "/c", "x"] },
        { "type": "command", "command": "node \"C:/x/y.cjs\" stop || exit 0", "timeout": 10 }
      ] }
    ],
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [
        { "type": "command", "command": "mytool hook claude" },
        { "type": "command", "command": "x | mytool", "shell": "bash" },
        { "type": "command", "command": "mytool a | x" },
        { "type": "prompt", "prompt": "mytool hook claude" },
        { "type": "command", "command": 7 }
      ] }
    ]
  }
}"#;

    #[test]
    fn only_shell_form_command_hooks_are_found() {
        let hooks = scan(MIXED, Path::new(QX), &fake).unwrap();
        let seen: Vec<(String, &str, bool)> =
            hooks.iter().map(|h| (h.label(), h.command.as_str(), h.verdict.is_ok())).collect();
        assert_eq!(
            seen,
            [
                ("Stop[]".to_string(), r#"node "C:/x/y.cjs" stop || exit 0"#, true),
                ("PreToolUse[Bash]".to_string(), "mytool hook claude", true),
                ("PreToolUse[Bash]".to_string(), "mytool a | x", false),
            ]
        );
        assert_eq!(hooks[2].verdict.as_ref().unwrap_err(), &"pipe");
        assert!(scan("{}", Path::new(QX), &fake).unwrap().is_empty());
        assert!(scan(r#"{"hooks": []}"#, Path::new(QX), &fake).unwrap().is_empty());
        assert!(scan("{ nope", Path::new(QX), &fake).is_err());
    }

    fn crlf(text: &str) -> String {
        text.replace('\n', "\r\n")
    }

    const FOUR: &str = r#"{
    "model": "opus",
    "hooks": {
        "PreToolUse": [
            {
                "matcher": "Bash",
                "hooks": [
                    {
                        "type": "command",
                        "command": "node \"C:/x/y.cjs\" pre-bash || exit 0",
                        "timeout": 5
                    },
                    { "type": "command", "command": "mytool hook claude" },
                    {
                        "type": "command",
                        "command": "mytool a | x"
                    }
                ]
            }
        ]
    },
    "theme": "dark"
}
"#;

    const FOUR_FAST: &str = r#"{
    "model": "opus",
    "hooks": {
        "PreToolUse": [
            {
                "matcher": "Bash",
                "hooks": [
                    {
                        "type": "command",
                        "command": "C:\\qx\\qx.exe",
                        "args": ["hook", "exec", "--never-block", "--", "C:\\bin\\node.exe", "C:/x/y.cjs", "pre-bash"],
                        "timeout": 5
                    },
                    { "type": "command", "command": "C:\\qx\\qx.exe", "args": ["hook", "exec", "--", "C:\\bin\\mytool.exe", "hook", "claude"] },
                    {
                        "type": "command",
                        "command": "mytool a | x"
                    }
                ]
            }
        ]
    },
    "theme": "dark"
}
"#;

    #[test]
    fn rewrite_changes_only_the_converted_hooks() {
        for (src, want) in [(FOUR.to_string(), FOUR_FAST.to_string()), (crlf(FOUR), crlf(FOUR_FAST))] {
            let hooks = scan(&src, Path::new(QX), &fake).unwrap();
            let out = rewrite(&src, &hooks);
            assert_eq!(out, want);
            let (old, new): (Value, Value) = (serde_json::from_str(&src).unwrap(), serde_json::from_str(&out).unwrap());
            assert_eq!((&old["model"], &old["theme"]), (&new["model"], &new["theme"]));
            assert_eq!(old["hooks"]["PreToolUse"][0]["hooks"][2], new["hooks"]["PreToolUse"][0]["hooks"][2]);
            assert_eq!(new["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 5);
            // Converted once, there is nothing left to convert.
            let again = scan(&out, Path::new(QX), &fake).unwrap();
            assert_eq!(again.iter().filter(|h| h.verdict.is_ok()).count(), 0);
        }
    }

    #[test]
    fn rewrite_keeps_comments_and_trailing_commas_and_compact_style() {
        let src = "{\n  // mine\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\":\"command\",\"command\":\"mytool x\",},],},],},\n}\n";
        let hooks = scan(src, Path::new(QX), &fake).unwrap();
        let out = rewrite(src, &hooks);
        assert_eq!(
            out,
            "{\n  // mine\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\":\"command\",\"command\":\"C:\\\\qx\\\\qx.exe\",\"args\":[\"hook\",\"exec\",\"--\",\"C:\\\\bin\\\\mytool.exe\",\"x\"],},],},],},\n}\n"
        );
    }

    #[test]
    fn restore_turns_converted_hooks_back_into_equivalent_shell_form() {
        for src in [FOUR.to_string(), crlf(FOUR)] {
            let fast = rewrite(&src, &scan(&src, Path::new(QX), &fake).unwrap());
            let back = restore(&fast).unwrap();
            let (old, new): (Value, Value) = (serde_json::from_str(&src).unwrap(), serde_json::from_str(&back).unwrap());
            let (old, new) = (&old["hooks"]["PreToolUse"][0]["hooks"], &new["hooks"]["PreToolUse"][0]["hooks"]);
            assert_eq!(new[2], old[2]);
            assert_eq!(new[0]["timeout"], old[0]["timeout"]);
            for i in [0, 1] {
                assert!(new[i].get("args").is_none(), "{back}");
                assert_eq!(new[i]["type"], "command");
            }
            // Every word double-quoted, `\` escaped, and a hook that never blocked still does not.
            assert_eq!(
                new[0]["command"],
                r#""C:\\bin\\node.exe" "C:/x/y.cjs" "pre-bash" || exit 0"#
            );
            assert_eq!(new[1]["command"], r#""C:\\bin\\mytool.exe" "hook" "claude""#);
            // The same program with the same words: converting the shell form again gives the same hooks.
            assert_eq!(rewrite(&back, &scan(&back, Path::new(QX), &fake).unwrap()), fast);
            // Nothing else moved: line ends, indentation and the other members.
            assert_eq!(back.contains("\r\n"), src.contains("\r\n"));
            assert_eq!(back.lines().count(), src.lines().count());
        }
    }

    #[test]
    fn restore_leaves_every_other_hook_alone() {
        let text = r#"{"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "C:\\q\\qx.exe", "args": ["hook", "claude"], "timeout": 10},
            {"type": "command", "command": "C:\\Windows\\System32\\cmd.exe", "args": ["hook", "exec", "--", "x"]},
            {"type": "command", "command": "C:\\q\\qx.exe", "args": ["hook", "exec"]},
            {"type": "command", "command": "mytool a"}
        ]}]}}"#;
        assert_eq!(restore(text).unwrap(), text);
        assert_eq!(restore("{}").unwrap(), "{}");
        assert!(restore("{ nope").is_err());
    }

    #[test]
    fn a_dry_run_writes_nothing_and_each_conversion_keeps_the_file_it_replaced() {
        let dir = temp("file");
        let file = dir.join("settings.json");
        let (qx, fast_bak) = (dir.join("qx.exe"), dir.join("settings.json.fast-hooks.qx-bak"));
        std::fs::write(&qx, b"x").unwrap();
        std::fs::write(&file, FOUR).unwrap();
        // The first `.qx-bak` ever written is some other day's file; it never holds this conversion's input.
        std::fs::write(dir.join("settings.json.qx-bak"), r#"{"old":"october"}"#).unwrap();

        let dry = convert_file(&file, &qx, &fake, true).unwrap();
        assert_eq!(dry.len(), 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FOUR);
        assert!(!fast_bak.exists());

        let lines = convert_file(&file, &qx, &fake, false).unwrap();
        assert_eq!(lines, dry);
        assert_eq!(lines[1], r#"claude: hook PreToolUse[Bash]: mytool hook claude -> exec C:\bin\mytool.exe"#);
        assert!(
            lines[0].starts_with(r#"claude: hook PreToolUse[Bash]: node "C:/x/y.cjs" pre-bash || exit 0 -> exec "#),
            "{lines:?}"
        );
        let converted = std::fs::read_to_string(&file).unwrap();
        assert_ne!(converted, FOUR);
        assert_eq!(std::fs::read_to_string(&fast_bak).unwrap(), FOUR);
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.qx-bak")).unwrap(), r#"{"old":"october"}"#);

        // Nothing left to convert: no write, so the restore point stays the file before the last conversion.
        assert!(convert_file(&file, &qx, &fake, false).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&fast_bak).unwrap(), FOUR);
        // A hook added later is a new conversion with its own restore point.
        let later = converted.replace("mytool a | x", "mytool b");
        std::fs::write(&file, &later).unwrap();
        assert_eq!(convert_file(&file, &qx, &fake, false).unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(&fast_bak).unwrap(), later);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_wrapper_needs_qx_to_exist_a_missing_file_is_nothing() {
        let dir = temp("missing");
        let file = dir.join("settings.json");
        assert!(convert_file(&file, &dir.join("qx.exe"), &fake, false).unwrap().is_empty());
        std::fs::write(&file, FOUR).unwrap();
        let err = convert_file(&file, &dir.join("qx.exe"), &fake, false).unwrap_err();
        assert!(err.contains("qx deploy"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FOUR);
        assert!(!dir.join("settings.json.fast-hooks.qx-bak").exists());
        assert!(convert_file(&file, &dir.join("qx.exe"), &fake, true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
