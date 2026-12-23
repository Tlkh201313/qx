//! What a one-liner for an interpreter (`python -c`, `node -e`, `ruby -e`, ..) does to the machine: the commands
//! it runs and the paths it deletes.
//!
//! Every call that starts a process or deletes something warns, unless the text shows all that decides what it
//! does: then it is judged as that command or that path. The proof is on the quiet side. A spelling nobody thought
//! of costs a warning; a list of the ways to hide a command would let it through.

use super::{
    absolutize, base_name, check_mode, check_payload, cmd_reads_stdin, has_secret_ref, innermost, is_drive_root, merge, protected, reads_code,
    split_segments, tokenize, Decision, Mode,
};
use std::path::Path;

/// Stands for the part of a command that is computed. The rest of the guard reads it as a variable it cannot
/// resolve: `rm -rf $computed`.
const HOLE: &str = "$computed";

/// Names that start a process.
const SPAWN: &[&str] =
    &["system", "subprocess", "child_process", "exec", "popen", "spawn", "posix_spawn", "create_subprocess", "shell_exec", "passthru"];
/// The functions of node's `child_process` and of Python's `subprocess`, which code may call by a name of its own.
const NODE_CALLS: &[&str] = &["exec", "execsync", "execfile", "execfilesync", "spawn", "spawnsync", "fork"];
const PYTHON_CALLS: &[&str] = &["run", "call", "check_call", "check_output", "popen", "getoutput", "getstatusoutput"];

/// Programs, beside the shells and interpreters, that run what their arguments say.
const LAUNCHERS: &[&str] = &[
    "cmd", "ssh", "wsl", "docker", "podman", "kubectl", "npx", "npm", "pnpm", "yarn", "bunx", "uv", "uvx", "pipx", "make", "find", "xargs", "awk",
    "watch", "runas", "psexec", "rundll32", "regsvr32", "mshta", "wscript", "cscript", "msiexec", "schtasks", "at", "osascript",
];

/// Names that delete, and whether one call takes a whole tree.
const DELETE: &[(&str, bool)] = &[
    ("rmtree", true),
    ("rm_rf", true),
    ("rm_r", true),
    ("remove_dir_all", true),
    ("rimraf", true),
    ("rmsync", false),
    ("rmdir", false),
    (".rm", false),
    ("unlink", false),
    ("os.remove", false),
];

/// Deleting what one of these lists is deleting a tree, one file at a time.
const LISTS_FILES: &[&str] = &["os.walk", "glob(", "readdir", "iterdir", "scandir", "listdir"];

/// A call with no closing bracket runs to the end of the text, so many of them cost the square of its length.
const MAX_READ: usize = 1 << 20;

const QUOTES: [char; 3] = ['\'', '"', '`'];

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(super) fn check(m: Mode, text: &str, cwd: Option<&Path>, d: &mut Decision) {
    // As long as `text`, so an offset in one is an offset in the other.
    let l = text.to_ascii_lowercase();
    let network = ["fetch(", "requests.", "urllib", "http.client", "socket", "invoke-restmethod", "invoke-webrequest"];
    if network.iter().any(|n| l.contains(n)) && has_secret_ref(&l) {
        d.deny("inline code can upload credentials to the network");
    }
    let mut code = Code { m, text, l: &l, cwd, read: 0, unseen: false };
    code.spawns(d);
    let deletes = code.deletes(d);
    if code.read > MAX_READ {
        d.deny("inline code nests too many calls to judge safely");
    }
    if let Some(why) = deletes {
        d.warn(why);
    } else if code.unseen {
        d.warn("inline code spawns a command qx cannot see (it is computed, not written in the call)");
    }
}

struct Code<'a> {
    m: Mode,
    text: &'a str,
    /// `text` in lower case.
    l: &'a str,
    cwd: Option<&'a Path>,
    /// Bytes given to the lexer so far.
    read: usize,
    /// A command is run that the text does not show.
    unseen: bool,
}

impl Code<'_> {
    /// The call whose name ends at byte `at`.
    fn call(&mut self, at: usize) -> Option<Call> {
        if self.read > MAX_READ {
            return None;
        }
        let (call, read) = Call::parse(&self.text[at..])?;
        self.read += read;
        Some(call)
    }

    fn spawns(&mut self, d: &mut Decision) {
        let l = self.l;
        let node = l.contains("child_process");
        // `require('child_process')`, `__import__('subprocess')`: the module may go by any name from here on.
        let mut loaded = false;
        for mark in SPAWN {
            for (i, _) in l.match_indices(mark) {
                let (before, after) = (&l[..i], &l[i + mark.len()..]);
                // `filesystem`, `ctx_execute` and `cursor.execute(` name no process. `/re/.exec(line)` and
                // `db.exec(sql)` start none either: a method called `exec` does so only on a few modules.
                let method = before.ends_with('.')
                    && after.starts_with(['_', '('])
                    && !node
                    && !["os.", "kernel.", "process.", "builtins."].iter().any(|o| before.ends_with(o));
                if before.ends_with(is_word) || (*mark == "exec" && (after.starts_with("ut") || method)) {
                    continue;
                }
                if before.ends_with(QUOTES) && after.starts_with(QUOTES) {
                    loaded = true;
                } else if let Some(call) = self.call(i + mark.len()) {
                    self.judge(&call, d);
                }
            }
        }
        if loaded {
            self.uses(if node { NODE_CALLS } else { PYTHON_CALLS }, true, |_| true, d);
        }
        // `import subprocess as sp`, `from subprocess import run`.
        if let Some((_, rest)) = l.split_once("subprocess as ") {
            let alias = format!("{}.", rest.split(|c| !is_word(c)).next().unwrap_or(""));
            self.uses(PYTHON_CALLS, false, |before| before.ends_with(&alias), d);
        }
        if l.contains("from subprocess import") {
            self.uses(PYTHON_CALLS, false, |before| !before.ends_with('.') && !before.ends_with("def "), d);
        }
    }

    /// Judge the calls of `names`, where `on` accepts the text before the name. With `every`, a name that is passed
    /// on, renamed or never called leaves a command unseen: `promisify(exec)`, `{execSync: run}`, `cp[name](x)`.
    fn uses(&mut self, names: &[&str], every: bool, on: impl Fn(&str) -> bool, d: &mut Decision) {
        let l = self.l;
        let mut called = false;
        for name in names {
            for (i, _) in l.match_indices(name) {
                let (before, after) = (&l[..i], &l[i + name.len()..]);
                if before.ends_with(is_word) || after.starts_with(is_word) || !on(before) {
                    continue;
                }
                if after.trim_start().starts_with('(') {
                    called = true;
                    if let Some(call) = self.call(i + name.len()) {
                        self.judge(&call, d);
                    }
                    continue;
                }
                // `const {exec, spawn} = require(..)` only makes the name.
                let listed = before.trim_end().ends_with(['{', ',']) && after.trim_start().starts_with(['}', ',']);
                let bound = after.split_once('}').is_some_and(|(names, rest)| !names.contains('(') && rest.trim_start().starts_with('='));
                self.unseen |= every && !(listed && bound);
            }
        }
        self.unseen |= every && !called;
    }

    /// Judge one call that starts a process as the command it runs.
    fn judge(&mut self, call: &Call, d: &mut Decision) {
        let (m, cwd) = (self.m, self.cwd);
        if call.toks.is_empty() {
            return; // `platform.system()`
        }
        if !call.literals.is_empty() {
            merge(d, check_payload(m, &call.literals.join(" "), cwd, false));
        }
        let Some(words) = call.words() else {
            self.unseen = true;
            return;
        };
        let Some((first, rest)) = words.split_first() else { return };
        // One string is a line that a shell splits. With a space and more words after it, it may be that line and
        // a callback, or the path of a program: it has to pass as both.
        if rest.is_empty() || first.text.contains(char::is_whitespace) {
            if first.open {
                merge(d, check_payload(m, &first.text, cwd, false));
            }
            self.unseen |= !shows_line(first);
        }
        if !rest.is_empty() {
            let args: Vec<String> = rest.iter().map(|w| w.text.clone()).collect();
            merge(d, check_mode(m, &first.text, &args, cwd));
            self.unseen |= !shows_program(&words);
        }
    }

    /// Judge every path the code deletes. `Some` when it deletes a whole tree, or a path that is not in the text.
    fn deletes(&mut self, d: &mut Decision) -> Option<&'static str> {
        const TREE: &str = "inline code performs recursive deletion";
        let l = self.l;
        let recursive = l.contains("recursive");
        let lists = LISTS_FILES.iter().any(|w| l.contains(w));
        let mut tree = l.contains("rm -rf") || l.contains("del /f");
        let mut unseen = false;
        for (mark, whole_tree) in DELETE {
            for (i, _) in l.match_indices(mark) {
                let (before, after) = (&l[..i], &l[i + mark.len()..]);
                let mut call = self.call(i + mark.len());
                let called = call.is_some();
                // `Path('x').unlink()` has its path in the call before it.
                if call.as_ref().is_some_and(|c| c.toks.is_empty()) {
                    call = before.strip_suffix(").").and_then(|b| b.rfind('(')).and_then(|open| self.call(open));
                }
                // The two shortest marks also sit inside other names: `form_result(1)`, `.rmap(f)`.
                let deletes = match *mark {
                    "rm_r" => !before.ends_with(is_word),
                    ".rm" => !after.strip_prefix("sync").unwrap_or(after).starts_with(is_word),
                    _ => true,
                };
                if deletes {
                    let named = call.as_ref().is_some_and(Call::is_one_literal);
                    tree |= (called && (*whole_tree || recursive)) || (lists && !named);
                    unseen |= called && !named;
                }
                let Some(raw) = call.as_ref().and_then(|c| c.literals.first()) else { continue };
                if raw == "/" || raw == "\\" || is_drive_root(raw) {
                    d.deny("inline code deletes a filesystem root");
                } else if let Some(r) = protected(&absolutize(raw, self.cwd), self.cwd) {
                    d.deny(format!("inline code deletes {r}: {raw}"));
                }
            }
        }
        match (tree, unseen) {
            (true, _) => Some(TREE),
            (_, true) => Some("inline code deletes a path qx cannot see (it is computed, not written in the call)"),
            _ => None,
        }
    }
}

/// Whether a command line shows all that decides what it runs. Without a hole it was judged as if typed; with
/// one, it has to be a single plain command.
fn shows_line(line: &Word) -> bool {
    let plain = line.text.replace(HOLE, "");
    if line.open && plain.contains([';', '|', '&', '<', '>', '(', ')', '{', '}', '$', '%', '`', '\n']) {
        return false;
    }
    split_segments(&line.text, false).iter().all(|(segment, _)| {
        let words: Vec<Word> = tokenize(segment).into_iter().map(|t| Word { open: t.contains(HOLE), text: t }).collect();
        words.is_empty() || shows_program(&words)
    })
}

/// The same for a program and its arguments: the program is written out, and when it runs what its arguments say,
/// so are they, up to the script it is given.
fn shows_program(words: &[Word]) -> bool {
    let (program, args) = innermost(&words.iter().map(|w| w.text.clone()).collect::<Vec<_>>());
    if program.contains(['$', '%', '{', '=']) {
        return false;
    }
    let open = words.iter().any(|w| w.open);
    let name = base_name(&program);
    if !reads_code(&name) {
        let hidden = cmd_reads_stdin(&name, &args) || (open && LAUNCHERS.contains(&name.as_str()));
        return !hidden;
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        // It reads its code from a pipe, and the text does not say what is written there.
        [] => false,
        _ if !open => args.iter().any(|a| !a.starts_with('-')) || matches!(args[..], ["--version" | "-V" | "-v" | "--help" | "-h"]),
        ["-m", module, ..] => !module.contains(HOLE),
        [script, ..] => !script.starts_with('-') && !script.contains(HOLE),
    }
}

#[derive(Debug)]
enum Tok {
    /// `open`: the language fills in part of it, as in `f'{x}'`, `` `${x}` `` and `"$x"`.
    Literal { text: String, open: bool },
    Open(char),
    Close,
    Comma,
    Code(String),
}

/// One word of a command. `open` when part of it is computed.
#[derive(Debug, Default)]
struct Word {
    text: String,
    open: bool,
}

/// The arguments of one call, as far as the text shows them.
struct Call {
    /// Every string literal in it, as written.
    literals: Vec<String>,
    toks: Vec<Tok>,
}

impl Call {
    /// The call that starts `rest`, and how much of it was read: `.run(['rm','-rf','/'])`, `('rm -rf x')`, or
    /// perl's `system 'rm -rf x';`.
    fn parse(rest: &str) -> Option<(Call, usize)> {
        let rest = rest.trim_start_matches(|c: char| is_word(c) || c == '.').trim_start();
        let (toks, read) = match rest.strip_prefix('(') {
            Some(body) => lex(body, true),
            None if rest.starts_with(['\'', '"']) => lex(rest, false),
            None => return None,
        };
        let literals = toks.iter().filter_map(|t| if let Tok::Literal { text, .. } = t { Some(text.clone()) } else { None }).collect();
        Some((Call { literals, toks }, read))
    }

    /// `os.remove('a.txt')`: nothing about the target is left open.
    fn is_one_literal(&self) -> bool {
        matches!(self.toks[..], [Tok::Literal { open: false, .. }])
    }

    /// The words of the command: every argument that is not an option of the call itself. `None` when an option
    /// names another program or shell.
    fn words(&self) -> Option<Vec<Word>> {
        let mut words: Vec<Word> = Vec::new();
        for (n, arg) in split_commas(&self.toks).into_iter().enumerate() {
            if n > 0 && is_callback(arg) {
                continue;
            }
            match arg {
                [] => {}
                // The mode of `popen('sh', 'w')`.
                [Tok::Literal { text, .. }] if n == 1 && matches!(text.as_str(), "r" | "w" | "rb" | "wb") => {}
                [Tok::Code(c), ..] if n > 0 && option(c).is_some() => {
                    if changes_program(arg) {
                        return None;
                    }
                }
                [Tok::Open('{'), inner @ ..] if n > 0 => {
                    if split_commas(inner).into_iter().any(changes_program) {
                        return None;
                    }
                }
                [Tok::Open('[' | '('), ..] => {
                    let mut list = list(arg);
                    // `os.execvp('git', ['git', 'status'])` starts the list with the program's own name.
                    if words.len() == 1 && list.first().is_some_and(|w| base_name(&w.text) == base_name(&words[0].text)) {
                        list.remove(0);
                    }
                    words.append(&mut list);
                }
                _ => words.push(word(arg)),
            }
        }
        Some(words)
    }
}

/// `(err, out) => ..`, `e => ..`, `function (err) {..}`.
fn is_callback(arg: &[Tok]) -> bool {
    arg.iter().any(|t| matches!(t, Tok::Code(c) if c.contains("=>") || c.trim_start().starts_with("function")))
}

/// The name and the value of `cwd=d` or `cwd: d`; the value is empty when it is a token of its own.
fn option(code: &str) -> Option<(&str, &str)> {
    let (name, value) = code.split_once(['=', ':'])?;
    let name = name.trim();
    (!name.is_empty() && name.chars().all(is_word) && !value.starts_with('=')).then_some((name, value.trim()))
}

/// `executable=x`, `{shell: 'zsh'}`. `shell=True` keeps the shell the line is judged for.
fn changes_program(arg: &[Tok]) -> bool {
    let Some(Tok::Code(c)) = arg.first() else { return false };
    option(c).is_some_and(|(name, value)| {
        let on_or_off = arg.len() <= 2 && matches!(value, "True" | "False" | "true" | "false");
        matches!(name, "executable" | "execPath") || (name == "shell" && !on_or_off)
    })
}

/// The items of a `[..]` or `(..)`; what is done to it afterwards (`[..] + rest`) is one computed word.
fn list(arg: &[Tok]) -> Vec<Word> {
    let mut depth = 0usize;
    let end = arg.iter().position(|t| {
        match t {
            Tok::Open(_) => depth += 1,
            Tok::Close => depth -= 1,
            _ => {}
        }
        depth == 0
    });
    let (inside, after) = arg.split_at(end.unwrap_or(arg.len()));
    let mut words: Vec<Word> = split_commas(&inside[1..]).into_iter().filter(|a| !a.is_empty()).map(word).collect();
    if after.len() > 1 {
        words.push(Word { text: HOLE.to_string(), open: true });
    }
    words
}

fn split_commas(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut depth = 0usize;
    toks.split(|t| {
        match t {
            Tok::Open(_) => depth += 1,
            Tok::Close => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && matches!(t, Tok::Comma)
    })
    .collect()
}

/// One argument as the text it will be, with a hole for each part that is computed.
fn word(arg: &[Tok]) -> Word {
    let mut out = Word::default();
    for (i, t) in arg.iter().enumerate() {
        match t {
            Tok::Literal { text, open } => {
                let next = if let Some(Tok::Code(c)) = arg.get(i + 1) { c.trim_start() } else { "" };
                let text = with_holes(text, *open || next.starts_with(".format"), next.starts_with('%'));
                out.open |= *open || text.contains(HOLE);
                out.text.push_str(&text);
            }
            Tok::Code(c) => match c.trim() {
                // `shutil.which('bash')` names its program.
                "" | "+" | "." | ".split" | ".strip" | "shutil.which" => {}
                "sys.executable" if arg.len() == 1 => out.text.push_str("python"),
                "process.execPath" if arg.len() == 1 => out.text.push_str("node"),
                _ => {
                    out.open = true;
                    if !out.text.ends_with(HOLE) {
                        out.text.push_str(HOLE);
                    }
                }
            },
            Tok::Open(_) | Tok::Close | Tok::Comma => {}
        }
    }
    out
}

/// `text` with a hole for every `{x}`, `${x}` and `#{x}` (`braces`), and for every `%s` and `%(x)s` (`percent`).
fn with_holes(text: &str, braces: bool, percent: bool) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        let len = match c {
            // `{{` is a brace.
            '{' if braces && !rest.starts_with('{') => rest.find('}').map(|e| e + 1),
            '%' if percent && rest.starts_with('(') => rest.find(')').map(|e| e + 2),
            '%' if percent && !rest.starts_with('%') => rest.find(|c: char| c.is_ascii_alphabetic()).map(|e| e + 1),
            _ => None,
        };
        let Some(len) = len else {
            out.push(c);
            if braces && c == '{' {
                rest = rest.strip_prefix('{').unwrap_or(rest);
            }
            continue;
        };
        if out.ends_with(['$', '#']) {
            out.pop();
        }
        out.push_str(HOLE);
        rest = rest.get(len..).unwrap_or("");
    }
    out
}

/// The tokens up to the end of the call (its closing bracket, or for a call without brackets the statement's end)
/// and the number of bytes that took.
fn lex(body: &str, bracketed: bool) -> (Vec<Tok>, usize) {
    let (mut toks, mut code, mut depth) = (Vec::new(), String::new(), 0usize);
    let mut chars = body.chars();
    let flush = |code: &mut String, toks: &mut Vec<Tok>| {
        if !code.trim().is_empty() {
            toks.push(Tok::Code(std::mem::take(code)));
        }
        code.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' | '`' => {
                // `f'..'`, `rb".."`: the prefix belongs to the literal.
                let name = code.len() - code.trim_end_matches(is_word).len();
                let prefix = code.split_off(code.len() - name).to_ascii_lowercase();
                let is_prefix = prefix.len() <= 2 && prefix.chars().all(|p| "rbfu".contains(p));
                if !is_prefix {
                    code.push_str(&prefix);
                }
                flush(&mut code, &mut toks);
                let text = literal(&mut chars, c);
                // Perl, PHP and Ruby fill in `"$x"` and `"#{x}"`, node a template's `${x}`.
                let open = (is_prefix && prefix.contains('f') && text.contains('{'))
                    || (c == '`' && text.contains("${"))
                    || (c == '"' && (text.contains('$') || text.contains("#{")));
                toks.push(Tok::Literal { text, open });
            }
            '(' | '[' | '{' => {
                flush(&mut code, &mut toks);
                toks.push(Tok::Open(c));
                depth += 1;
            }
            ')' | ']' | '}' => {
                flush(&mut code, &mut toks);
                if depth == 0 {
                    break;
                }
                depth -= 1;
                toks.push(Tok::Close);
            }
            ',' => {
                flush(&mut code, &mut toks);
                toks.push(Tok::Comma);
            }
            ';' | '\n' if !bracketed && depth == 0 => break,
            _ => code.push(c),
        }
    }
    flush(&mut code, &mut toks);
    (toks, body.len() - chars.as_str().len())
}

/// The rest of a literal after its opening `quote`. `\\` and `\'` are escapes; `C:\Windows` keeps its backslash.
fn literal(chars: &mut std::str::Chars, quote: char) -> String {
    let mut out = String::new();
    while let Some(c) = chars.next().filter(|c| *c != quote) {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(n) if n == quote || n == '\\' => out.push(n),
            Some(n) => out.extend(['\\', n]),
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{check_shell_mode, Level};
    use super::*;

    fn judge(m: Mode, c: &str) -> Decision {
        check_shell_mode(m, c, Some(Path::new(r"C:\work\proj")))
    }

    fn says(c: &str, what: &str) -> bool {
        judge(Mode::Safe, c).reasons.iter().any(|r| r.contains(what))
    }

    #[test]
    fn a_command_the_code_computes_is_warned_about_and_refused_in_strict_mode() {
        for c in [
            r#"python -c "import os,sys; os.system(sys.argv[1])""#,
            r#"python -c "import os; os.execv(p, a)""#,
            r#"python -c "import os; os.system(cmd + ' 2>&1')""#,
            r#"python -c "import os; os.system(' '.join(cmd))""#,
            r#"python -c "import os; os.system(f'{cmd}')""#,
            r#"python -c "import os; os.system(f'git status; {cmd}')""#,
            r#"python -c "import os; os.system('%s -rf x' % prog)""#,
            r#"python -c "import os; os.system('%(p)s -rf x' % d)""#,
            r#"python -c "import os; os.system('{} -rf x'.format(prog))""#,
            r#"python -c "import subprocess; subprocess.run(cmd, cwd='x')""#,
            r#"python -c "import subprocess; subprocess.run([exe,'/s','/q',d])""#,
            r#"python -c "import subprocess; subprocess.run([*cmd,'--yes'])""#,
            r#"python -c "import subprocess,sys; subprocess.run(['bash','-c',sys.argv[1]])""#,
            r#"python -c "import subprocess,sys; subprocess.run(['cmd','/c',sys.argv[1]])""#,
            r#"python -c "import subprocess,shutil; subprocess.run([shutil.which('bash'),'-c',c])""#,
            r#"python -c "import subprocess,sys; subprocess.run([sys.executable,'-c',code])""#,
            r#"python -c "import subprocess; subprocess.run(['env','A=1',prog])""#,
            r#"python -c "import subprocess; subprocess.run(['bash'], input=script)""#,
            r#"python -c "import subprocess as sp; sp.run(cmd)""#,
            r#"python -c "sp=__import__('subprocess'); sp.run(cmd)""#,
            r#"python -c "from subprocess import check_output as run; run(cmd)""#,
            r#"python -c "import asyncio; asyncio.create_subprocess_exec(prog, 'x')""#,
            r#"python -c "__import__('subprocess').run(cmd)""#,
            r#"node -e "require('child_process').execSync(process.argv[1])""#,
            r#"node -e "const cp=require('child_process'); cp.exec(line)""#,
            r#"node -e "const {exec}=require('x'); exec(line)""#,
            r#"node -e "const run=require('child_process').execSync; run(cmd)""#,
            r#"node -e "const go=require('child_process').execSync; go(cmd)""#,
            r#"node -e "require('child_process').spawn('sh',['-c',cmd])""#,
            r#"ruby -e "Kernel.exec(c)""#,
            // The option of an interpreter may take a value of its own.
            r#"python -c "import subprocess; subprocess.run(['powershell','-NoProfile','-ExecutionPolicy','Bypass','-Command',cmd])""#,
            r#"python -c "import subprocess; subprocess.run(['bash','-o','pipefail','-c',cmd])""#,
            r#"python -c "import subprocess,sys; subprocess.run([sys.executable,'-X','utf8','-c',code])""#,
            r#"python -c "import subprocess; subprocess.run(['cmd','/c','call',bat])""#,
            r#"python -c "import subprocess; subprocess.run(['C:/Program Files/Git/bin/bash.exe','-c',cmd])""#,
            r#"python -c "import subprocess; subprocess.run(['ssh',host,cmd])""#,
            r#"python -c "import subprocess; subprocess.run(['git'], executable=x)""#,
            r#"python -c "import os; os.popen('sh','w').write(cmd)""#,
            r#"python -c "import os; os.system('FOO=1 ' + cmd)""#,
            r#"python -c "import os; os.system('echo $(' + cmd + ')')""#,
            r#"python -c "import os,sys; os.execvp('bash',['bash','-c',sys.argv[1]])""#,
            r#"ruby -e "system('bash','-c',ARGV[0])""#,
            r#"perl -e 'system("bash","-c",$ARGV[0])'"#,
            r#"perl -e 'system("$cmd -rf x")'"#,
            r#"php -r 'exec("{$c}");'"#,
            r#"node -e "require('child_process').spawnSync('bash', process.argv.slice(1))""#,
            r#"node -e "require('child_process').spawn('git', ['log'], {shell: sh})""#,
            r#"node -e "const {exec}=require('child_process'); const p=require('util').promisify(exec); p(cmd)""#,
            r#"node -e "const {execSync:r}=require('child_process'); r(cmd)""#,
            r#"node -e "const cp=require('child_process'); const r=cp.execSync; r(cmd)""#,
            r#"node -e "const cp=require('child_process'); cp[name](cmd)""#,
            r#"node -e "const {execSync}=require('child_process'); cmds.forEach(execSync)""#,
            r#"node -e "require('child_process').fork(script)""#,
        ] {
            assert!(says(c, "a command qx cannot see"), "{c}: {:?}", judge(Mode::Safe, c).reasons);
            assert_eq!(judge(Mode::Strict, c).level, Level::Deny, "{c}");
        }
    }

    #[test]
    fn a_command_written_in_the_call_is_judged_as_that_command() {
        for (c, level) in [
            (r#"node -e "require('child_process').execSync('rm -rf /c/Windows')""#, Level::Deny),
            (r#"node -e 'require("child_process").execSync(`rm -rf /c/Windows`)'"#, Level::Deny),
            (r#"python -c "__import__('subprocess').run(['rm','-rf','/c/Windows'])""#, Level::Deny),
            (r#"python -c "import subprocess as sp; sp.run(['rm','-rf','/c/Windows'])""#, Level::Deny),
            (r#"python -c "__import__('os').system('rm -rf /c/Windows')""#, Level::Deny),
            (r#"python -c "import subprocess; subprocess.run(['bash','-c','rm -rf /c/Windows'])""#, Level::Deny),
            (r#"python -c "import os; os.system('git reset --hard')""#, Level::Warn),
            (r#"python -c "import os; os.execvp('git',['git','reset','--hard'])""#, Level::Warn),
            (r#"python -c "import subprocess; subprocess.run(['rm','-r',d])""#, Level::Deny),
            (r#"python -c "import os; os.system(f'del /q {d}')""#, Level::Deny),
        ] {
            assert_eq!(judge(Mode::Safe, c).level, level, "{c}: {:?}", judge(Mode::Safe, c).reasons);
            assert_eq!(judge(Mode::Strict, c).level, Level::Deny, "{c}");
        }
        for c in [
            r#"python -c "import os; os.system('echo hi')""#,
            r#"python -c "import subprocess; subprocess.run(['git','status'])""#,
            r#"python -c "import subprocess; subprocess.run(['git','log',rev], cwd=d)""#,
            r#"python -c "import subprocess; subprocess.run('git status'.split())""#,
            r#"python -c "import subprocess,shutil; subprocess.run([shutil.which('bash'),'-c','pwd; ls -a'])""#,
            r#"python -c "import subprocess; subprocess.run(['bash','-c','git status'])""#,
            r#"python -c "import subprocess,sys; print(subprocess.check_output([sys.executable, 'x.py', a], text=True))""#,
            r#"python -c "import subprocess,sys; subprocess.run([sys.executable, '-m', 'pytest', path], check=True)""#,
            r#"python -c "import subprocess; subprocess.run('git status', shell=True)""#,
            r#"python -c "import subprocess; subprocess.run(['node','--version'])""#,
            r#"python -c "import subprocess as sp; sp.run(['git','status']); model.run(None, feeds)""#,
            r#"python -c "import asyncio; p=asyncio.create_subprocess_exec('git','status'); asyncio.run(p)""#,
            r#"python -c "import subprocess; print(subprocess.PIPE)""#,
            r#"python -c "import os; os.system(r'echo hi'); os.system(f'echo {x}')""#,
            r#"node -e "require('child_process').execSync('git status')""#,
            r#"node -e "const {execSync, spawn}=require('child_process'); execSync('git status'); spawn('git', ['log', rev])""#,
            r#"node -e "require('child_process').execFileSync('git', ['log', rev], {stdio: 'pipe'})""#,
            r#"node -e "require('child_process').exec('git status', (e, out) => console.log(out))""#,
            r#"node -e "const m=/a(b)/.exec(line); console.log(m)""#,
            r#"node -e "db.exec(sql); db.exec('PRAGMA user_version')""#,
            r#"python -c "import platform; print(platform.system())""#,
            r#"python -c "spec.loader.exec_module(mod)""#,
            r#"python -c "print('mcp__ctx_execute')""#,
            r#"python -c "import sqlite3; c=sqlite3.connect('a.db'); c.execute('select 1')""#,
            r#"python -c "print('filesystem', 'ecosystem')""#,
            r#"python -c "p='a.rs'; s=open(p).read().replace('x','y'); open(p,'w').write(s)""#,
        ] {
            assert_eq!(judge(Mode::Strict, c).level, Level::Allow, "{c}: {:?}", judge(Mode::Strict, c).reasons);
        }
    }

    #[test]
    fn deleting_a_tree_warns_and_deleting_a_named_file_does_not() {
        for c in [
            r#"python -c "import shutil; shutil.rmtree(d)""#,
            r#"python -c "import os; [os.remove(os.path.join(r,x)) for r,d,f in os.walk('.') for x in f]""#,
            r#"python -c "from pathlib import Path; [p.unlink() for p in Path('.').rglob('*')]""#,
            r#"node -e "require('fs').rmSync(d, {recursive: true})""#,
            r#"node -e "require('fs').rm(d, {recursive: true}, cb)""#,
            r#"node -e "require('fs').promises.rmdir('src',{recursive:true})""#,
            r#"node -e "const fs=require('fs'); fs.readdirSync('.').forEach(fs.unlinkSync)""#,
            r#"ruby -e "FileUtils.rm_rf(d)""#,
            r#"python -c "import os; [os.remove(f'{r}/{x}') for r,d,f in os.walk('.') for x in f]""#,
            r#"python -c "import os; [os.remove(os.path.join('src',f)) for f in os.listdir('src')]""#,
            r#"node -e "const fs=require('fs'); for (const f of fs.readdirSync('src')) fs.unlinkSync('src/'+f)""#,
        ] {
            assert!(says(c, "recursive deletion"), "{c}: {:?}", judge(Mode::Safe, c).reasons);
        }
        for c in [
            r#"python -c "import os; os.remove('a.txt'); os.rmdir('d')""#,
            r#"node -e "require('fs').unlinkSync('a.txt'); require('fs').rmSync('b.txt')""#,
            r#"python -c "import pathlib; pathlib.Path('a').unlink(); form_result(1)""#,
        ] {
            assert_eq!(judge(Mode::Strict, c).level, Level::Allow, "{c}: {:?}", judge(Mode::Strict, c).reasons);
        }
        for c in [r#"python -c "import os; os.remove(p)""#, r#"node -e "require('fs').unlinkSync(process.argv[1])""#] {
            assert!(says(c, "a path qx cannot see"), "{c}: {:?}", judge(Mode::Safe, c).reasons);
        }
        for c in [
            r#"python -c "import os; os.remove('C:/Windows/x.dll')""#,
            r#"python -c "import pathlib; pathlib.Path('C:/Windows/x.dll').unlink()""#,
        ] {
            assert_eq!(judge(Mode::Safe, c).level, Level::Deny, "{c}: {:?}", judge(Mode::Safe, c).reasons);
        }
    }

    #[test]
    fn odd_text_is_judged_without_a_panic_or_a_long_wait() {
        let started = std::time::Instant::now();
        let odd = ["system(".repeat(5_000), format!("system({}", "[".repeat(30_000)), format!("exec(['é','ü'+'{}", "ß".repeat(500)), "%(system('%' % ".repeat(900)];
        for code in &odd {
            check(Mode::Safe, code, None, &mut Decision::allow());
        }
        let mut d = Decision::allow();
        check(Mode::Safe, &odd[0], None, &mut d);
        assert_eq!(d.level, Level::Deny);
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
