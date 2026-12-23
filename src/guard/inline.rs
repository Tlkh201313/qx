//! What a one-liner for an interpreter (`python -c`, `node -e`, `ruby -e`, ..) does to the machine: the commands
//! it runs and the paths it deletes.
//!
//! A command written in the call is judged as that command. What the call computes is a `HOLE` in it, which the
//! rest of the guard reads as a variable it cannot resolve (`rm -rf $computed`). A hole where the program should
//! be, or in the code given to another interpreter, leaves a command nobody judged: that is the warning.

use super::{
    base_name, check_mode, check_payload, has_secret_ref, innermost, is_drive_root, merge, protected, reads_code, split_segments, tokenize,
    absolutize, Decision, Mode,
};
use std::path::Path;

const HOLE: &str = "$computed";

/// Names that start a process wherever they are called.
const SPAWN: &[&str] = &["system", "exec", "popen", "spawn", "posix_spawn", "create_subprocess", "shell_exec", "passthru"];
/// Names that do so only as part of Python's `subprocess`, under whatever alias.
const SUBPROCESS: &[&str] = &["run", "call", "check_call", "check_output", "getoutput", "getstatusoutput"];

#[derive(Clone, Copy, PartialEq)]
enum Reach {
    File,
    Tree,
    /// A whole tree with `{recursive: true}`.
    TreeIfAsked,
}

const DELETE: &[(&str, Reach)] = &[
    ("rmtree", Reach::Tree),
    ("rm_rf", Reach::Tree),
    ("rm_r", Reach::Tree),
    ("remove_dir_all", Reach::Tree),
    ("rimraf", Reach::Tree),
    ("rmsync", Reach::TreeIfAsked),
    ("rmdirsync", Reach::TreeIfAsked),
    ("rmdir", Reach::TreeIfAsked),
    (".rm", Reach::TreeIfAsked),
    ("unlink", Reach::File),
    ("unlinksync", Reach::File),
    ("os.remove", Reach::File),
];

/// Deleting what one of these lists is deleting a tree, one file at a time.
const LISTS_FILES: &[&str] = &["os.walk", "glob(", "readdir", "iterdir", "scandir", "listdir"];

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(super) fn check(m: Mode, text: &str, cwd: Option<&Path>, d: &mut Decision) {
    let l = text.to_ascii_lowercase();
    let network = ["fetch(", "requests.", "urllib", "http.client", "socket", "invoke-restmethod", "invoke-webrequest"];
    if network.iter().any(|n| l.contains(n)) && has_secret_ref(&l) {
        d.deny("inline code can upload credentials to the network");
    }
    let unseen = spawns(m, text, &l, cwd, d);
    if deletes(text, &l, cwd, d) {
        d.warn("inline code performs recursive deletion");
    } else if unseen {
        d.warn("inline code spawns a command qx cannot see (it is computed, not written in the call)");
    }
}

/// Judge every command the code runs. True when one of them is not in the text. `l` is `text` in lower case.
fn spawns(m: Mode, text: &str, l: &str, cwd: Option<&Path>, d: &mut Decision) -> bool {
    let node = l.contains("child_process");
    let aliased: &[&str] = if node || l.contains("subprocess") { SUBPROCESS } else { &[] };
    // A shell with no script runs what it reads, and here the code writes that.
    let fed = l.contains("input") || l.contains("stdin");
    let mut unseen = false;
    for mark in SPAWN.iter().chain(aliased) {
        for (i, _) in l.match_indices(mark) {
            let (before, after) = (&l[..i], &l[i + mark.len()..]);
            // `filesystem`, `ctx_execute` and `cursor.execute(` name no process. `/re/.exec(line)` and
            // `db.exec(sql)` start none either: a method called `exec` does so only on a few modules.
            let other_exec = *mark == "exec"
                && (after.starts_with("ut")
                    || after.starts_with('_')
                    || (after.starts_with('(')
                        && before.ends_with('.')
                        && !node
                        && !["os.", "kernel.", "process."].iter().any(|o| before.ends_with(o))));
            if before.ends_with(is_word) || other_exec {
                continue;
            }
            let Some(call) = Call::parse(&text[i + mark.len()..]) else {
                // `const run = require('child_process').execSync;` runs under a name of its own.
                unseen |= before.ends_with("child_process').") || before.ends_with("child_process\").");
                continue;
            };
            if !call.literals.is_empty() {
                merge(d, check_payload(m, &call.literals.join(" "), cwd, false));
            }
            unseen |= match call.command() {
                Command::None => false,
                Command::Line(line) => {
                    if line.contains(HOLE) {
                        merge(d, check_payload(m, &line, cwd, false));
                    }
                    split_segments(&line, false).iter().any(|(seg, _)| hidden(&tokenize(seg), fed))
                }
                Command::Argv(words) => {
                    merge(d, check_mode(m, &words[0], &words[1..], cwd));
                    hidden(&words, fed)
                }
            };
        }
    }
    unseen
}

/// Whether what these words finally run is not in them: a computed program, or an interpreter whose script or
/// code is computed.
fn hidden(words: &[String], fed: bool) -> bool {
    if words.is_empty() {
        return false;
    }
    let opaque = |w: &str| w.contains(HOLE) || w.starts_with('$');
    let (program, args) = innermost(words);
    let name = base_name(&program);
    if opaque(&program) {
        return true;
    }
    if !reads_code(&name) && name != "cmd" {
        return false;
    }
    for a in &args {
        if opaque(a) {
            return true;
        }
        let option = a.starts_with('-') || (name == "cmd" && a.starts_with('/'));
        if !option {
            return false;
        }
    }
    fed
}

/// Judge every path the code deletes. True when it deletes a whole tree.
fn deletes(text: &str, l: &str, cwd: Option<&Path>, d: &mut Decision) -> bool {
    let mut tree = l.contains("rm -rf") || l.contains("del /f");
    let lists = LISTS_FILES.iter().any(|w| l.contains(w));
    for (mark, reach) in DELETE {
        for (i, _) in l.match_indices(mark) {
            let (before, after) = (&l[..i], &l[i + mark.len()..]);
            let call = Call::parse(&text[i + mark.len()..]);
            // `Path('x').unlink()` has its path in the call before it.
            let on = before.strip_suffix(").").and_then(|b| b.rfind('(')).and_then(|open| Call::parse(&text[open..]));
            let target = [&call, &on].into_iter().flatten().find_map(|c| c.literals.first());
            // Marks match inside a longer name too, for the path alone: a protected one is worth a false match.
            if (mark.starts_with('.') || !before.ends_with(is_word)) && !after.starts_with(is_word) {
                tree |= lists && target.is_none();
                tree |= call.is_some() && (*reach == Reach::Tree || (*reach == Reach::TreeIfAsked && l.contains("recursive")));
            }
            let Some(raw) = target else { continue };
            if raw == "/" || raw == "\\" || is_drive_root(raw) {
                d.deny("inline code deletes a filesystem root");
            } else if let Some(r) = protected(&absolutize(raw, cwd), cwd) {
                d.deny(format!("inline code deletes {r}: {raw}"));
            }
        }
    }
    tree
}

#[derive(Debug)]
enum Tok {
    Literal { text: String, interpolates: bool },
    Open(char),
    Close,
    Comma,
    Code(String),
}

/// The arguments of one call, as far as the text shows them.
struct Call {
    /// Every string literal in it, as written.
    literals: Vec<String>,
    toks: Vec<Tok>,
}

enum Command {
    /// A call without arguments: `platform.system()`.
    None,
    /// One string for a shell to split.
    Line(String),
    Argv(Vec<String>),
}

impl Call {
    /// The call that starts `rest`: `.run(['rm','-rf','/'])`, `('rm -rf x')`, or perl's `system 'rm -rf x';`.
    fn parse(rest: &str) -> Option<Call> {
        let rest = rest.trim_start_matches(|c: char| is_word(c) || c == '.').trim_start();
        let toks = match rest.strip_prefix('(') {
            Some(body) => lex(body, true),
            None if rest.starts_with(['\'', '"']) => lex(rest, false),
            None => return None,
        };
        let literals = toks.iter().filter_map(|t| if let Tok::Literal { text, .. } = t { Some(text.clone()) } else { None }).collect();
        Some(Call { literals, toks })
    }

    fn command(&self) -> Command {
        let args = split_commas(&self.toks);
        let Some(first) = args.first().filter(|a| !a.is_empty()) else { return Command::None };
        let mut words = if matches!(first[0], Tok::Open('[' | '(')) { list(first) } else { vec![word(first)] };
        // `spawn('sh', ['-c', cmd])`, `system('rm', '-rf', d)`: the words go on until an option or a callback.
        for arg in &args[1..] {
            match arg {
                [Tok::Open('['), ..] => words.extend(list(arg)),
                [Tok::Literal { .. }] => words.push(word(arg)),
                [Tok::Code(c)] if c.trim().chars().all(|c| is_word(c) || c == '.') => words.push(HOLE.to_string()),
                _ => break,
            }
        }
        let is_line = !matches!(first[0], Tok::Open(_)) && words[0].contains(char::is_whitespace);
        match words.len() {
            0 => Command::None,
            1 => Command::Line(words.swap_remove(0)),
            _ if is_line => Command::Line(words.swap_remove(0)),
            _ => Command::Argv(words),
        }
    }
}

/// The items of a `[..]` or `(..)`; what is added to it afterwards (`[..] + rest`) is one computed word.
fn list(arg: &[Tok]) -> Vec<String> {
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
    let mut words: Vec<String> = split_commas(&inside[1..]).into_iter().filter(|a| !a.is_empty()).map(word).collect();
    if after.len() > 1 {
        words.push(HOLE.to_string());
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
fn word(arg: &[Tok]) -> String {
    let mut out = String::new();
    let hole = |out: &mut String| {
        if !out.ends_with(HOLE) {
            out.push_str(HOLE);
        }
    };
    for (i, t) in arg.iter().enumerate() {
        match t {
            Tok::Literal { text, interpolates } => {
                let next = if let Some(Tok::Code(c)) = arg.get(i + 1) { c.trim_start() } else { "" };
                out.push_str(&with_holes(text, *interpolates || next.starts_with(".format"), next.starts_with('%')));
            }
            Tok::Code(c) => match c.trim() {
                // `shutil.which('bash')` names its program.
                "" | "+" | "." | ".split" | ".strip" | "shutil.which" => {}
                "sys.executable" if arg.len() == 1 => out.push_str("python"),
                "process.execPath" if arg.len() == 1 => out.push_str("node"),
                _ => hole(&mut out),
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

/// The tokens up to the end of the call: its closing bracket, or for a call without brackets the statement's end.
fn lex(body: &str, bracketed: bool) -> Vec<Tok> {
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
                // Ruby's `"#{x}"` and a template's `${x}` need no prefix.
                let interpolates = c == '`' || (is_prefix && prefix.contains('f')) || (c == '"' && text.contains("#{"));
                toks.push(Tok::Literal { text, interpolates });
            }
            '(' | '[' | '{' => {
                flush(&mut code, &mut toks);
                toks.push(Tok::Open(c));
                depth += 1;
            }
            ')' | ']' | '}' => {
                flush(&mut code, &mut toks);
                if depth == 0 {
                    return toks;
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
    toks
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
            r#"python -c "import subprocess; print(subprocess.PIPE)""#,
            r#"python -c "import os; os.system(r'echo hi'); os.system(f'echo {x}')""#,
            r#"node -e "require('child_process').execSync('git status')""#,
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
        ] {
            assert!(says(c, "recursive deletion"), "{c}: {:?}", judge(Mode::Safe, c).reasons);
        }
        for c in [
            r#"python -c "import os; os.remove('a.txt'); os.rmdir('d')""#,
            r#"node -e "require('fs').unlinkSync('a.txt'); require('fs').rmSync('b.txt')""#,
            r#"python -c "import pathlib; pathlib.Path('a').unlink(); form_result(1)""#,
            r#"python -c "import os; os.remove(p)""#,
        ] {
            assert_eq!(judge(Mode::Strict, c).level, Level::Allow, "{c}: {:?}", judge(Mode::Strict, c).reasons);
        }
        for c in [
            r#"python -c "import os; os.remove('C:/Windows/x.dll')""#,
            r#"python -c "import pathlib; pathlib.Path('C:/Windows/x.dll').unlink()""#,
        ] {
            assert_eq!(judge(Mode::Safe, c).level, Level::Deny, "{c}: {:?}", judge(Mode::Safe, c).reasons);
        }
    }
}
