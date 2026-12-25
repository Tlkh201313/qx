//! Quoting arguments for cmd, PowerShell and MSYS programs, and Windows paths inside bash lines.

use super::command::build_shell;
use super::pick::Scan;
use std::path::Path;
use std::process::Command;

/// `cmd [/d] [/s] [/q] /c|/k <text>`: the raw argument string cmd.exe needs. Rust's own quoting turns
/// every inner quote into `\"`, which cmd prints literally. A single text argument is the command line
/// as written; several are joined, with all but the first quoted when they need it.
pub(super) fn cmd_c_line(exe: &Path, args: &[String]) -> Option<String> {
    if !exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("cmd")) {
        return None;
    }
    let mut i = 0;
    while args.get(i).is_some_and(|a| ["/d", "/s", "/q"].iter().any(|f| a.eq_ignore_ascii_case(f))) {
        i += 1;
    }
    let mode = args.get(i).filter(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"))?;
    let rest = &args[i + 1..];
    if rest.is_empty() || rest.iter().any(|a| a.contains(['\n', '\r', '\0'])) {
        return None;
    }
    Some(format!("/d /s {mode} \"{}\"", cmd_line_text(rest)))
}

/// The line `cmd /c` runs for these arguments: a single one is that line as written, several are joined again, with
/// quotes around those that need them (`rd /s /q "C:\Program Files"`). The guard judges this same text.
pub(crate) fn cmd_line_text(args: &[String]) -> String {
    match args {
        [one] => one.clone(),
        many => many
            .iter()
            .enumerate()
            .map(|(n, a)| if n == 0 { a.clone() } else { quote_for_cmd_line(a) })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// `cmd_quote` for a word of a `cmd /c` line the caller wrote: quote what needs it, but leave `%VAR%`
/// alone, since cmd expands it there (the single-argument form already does).
fn quote_for_cmd_line(s: &str) -> String {
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || "&|<>^()\"".contains(c)) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Git's `usr\bin` tools link `msys-2.0.dll`; its `bin\bash.exe` and `bin\sh.exe` are launchers
/// that pass their command line on to `usr\bin`.
pub(crate) fn msys_runtime(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    let shell = exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("bash") || s.eq_ignore_ascii_case("sh"));
    dir.join("msys-2.0.dll").is_file()
        || dir.join("cygwin1.dll").is_file()
        || (shell && dir.join(r"..\usr\bin\msys-2.0.dll").is_file())
}

/// `a` quoted for an MSYS/Cygwin program, or `None` when `Command`'s quoting already survives.
/// Started from a Windows process, that runtime re-parses its command line: `'` quotes too,
/// `\"` outside quotes keeps the backslash, a word holding `* ? [ { ( "` or a leading `~` is
/// globbed (`a{2}` becomes `a2`, `\\` becomes `\`), and a leading `@` names a response file.
/// Inside double quotes only `\\` and `\"` are escapes.
pub(super) fn msys_quote(a: &str) -> Option<String> {
    const RISKY: [char; 13] = [' ', '\t', '\n', '\r', '"', '\'', '*', '?', '[', '{', '}', '(', ')'];
    // shortcut: a drive path (`C:\a b`) keeps `Command`'s quoting, whose backslashes MSYS reads
    // literally, so one holding `"` or ending in `\` still arrives mangled; quote it here if seen.
    // `C:`, `C:\x`, `C:/x`; not a sed script such as `s:a{2}:b:`.
    let b = a.as_bytes();
    let drive = b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b.get(2), None | Some(b'\\' | b'/'));
    if drive || !(a.starts_with(['~', '@']) || a.contains(RISKY)) {
        return None;
    }
    let mut q = String::with_capacity(a.len() + 2);
    q.push('"');
    for ch in a.chars() {
        if matches!(ch, '"' | '\\') {
            q.push('\\');
        }
        q.push(ch);
    }
    q.push('"');
    Some(q)
}

/// `cmd.exe` folds a line over ~8 KiB into "The command line is too long."
const CMD_LINE_CAP: usize = 8_000;

/// Every line cmd.exe gets passes here: past its limit the rest of the line, arguments included, is lost.
pub(super) fn cmd_fits(line: &str) -> Result<(), String> {
    let n = line.encode_utf16().count();
    if n > CMD_LINE_CAP {
        return Err(format!(
            "command line is {n} characters; cmd.exe stops near {CMD_LINE_CAP}. \
             Put the long text in a file and pass its path, or call a real executable with `program` + `args`"
        ));
    }
    Ok(())
}

/// Git Bash eats the `\` of an unquoted Windows path: `rm -rf .\cache` deletes `.cache`,
/// `cat C:\a\b` opens `C:ab`, `rm out\*` removes nothing. Turn the `\` of a path-shaped
/// word (`X:\..`, `.\..`, `..\..`, `name\name`, `dir\*`) into `/` before the line reaches bash.
/// Quoted text, `\\`, `\$`, `\"`, `\ ` and the like stay as typed, and so does a word that
/// already has a `/` (a sed script, `a\.b/c`) unless it starts with a drive, `.\` or `..\`.
/// A `\` before `* ? [ { . _ - ~` in any other word is an escape (`find -name foo\*`,
/// `echo a\.b`) unless the text before it is a folder under `cwd` (`out\*`, `dir\.git`).
/// Heredocs and `$'..'` are left alone: their text is data.
pub(super) fn slash_windows_paths<'a>(line: &'a str, cwd: Option<&Path>) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    // A char that can follow a path's `\` (every other escape, `\$ \" \<space>`, is kept).
    fn path_next(c: char) -> bool {
        c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '*' | '?' | '[' | '{' | '~')
    }
    // (char, true when it is bare text of the word: the only place a `\` may be rewritten)
    fn flush(word: &mut Vec<(char, bool)>, out: &mut String, cwd: Option<&Path>) {
        let bare = |i: usize| word.get(i).is_some_and(|&(_, b)| b);
        let is = |i: usize, ch: char| bare(i) && word[i].0 == ch;
        let drive = bare(0)
            && bare(1)
            && bare(2)
            && word[0].0.is_ascii_alphabetic()
            && word[1].0 == ':'
            && matches!(word[2].0, '\\' | '/');
        let anchored = drive || (is(0, '.') && (is(1, '\\') || (is(1, '.') && is(2, '\\'))));
        let convert = anchored || !word.iter().any(|&(c, b)| b && c == '/');
        let is_dir = |p: &str| {
            !p.is_empty() && cwd.map_or_else(|| Path::new(p).is_dir(), |d| d.join(p).is_dir())
        };
        let mut so_far = String::new(); // the word as written to `out`
        for i in 0..word.len() {
            let (c, b) = word[i];
            let hit = convert
                && b
                && c == '\\'
                && i > 0
                && bare(i - 1)
                && (word[i - 1].0.is_alphanumeric() || matches!(word[i - 1].0, '.' | '_' | '-' | ':' | '~'))
                && (anchored || word.get(i + 1).is_some_and(|w| w.0.is_alphanumeric()) || is_dir(&so_far));
            let ch = if hit { '/' } else { c };
            out.push(ch);
            so_far.push(ch);
        }
        word.clear();
    }
    if !line.contains('\\') || line.contains("<<") || line.contains("$'") {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut word: Vec<(char, bool)> = Vec::new();
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                word.push((c, false));
                for q in it.by_ref() {
                    word.push((q, false));
                    if q == '\'' {
                        break;
                    }
                }
            }
            '"' => {
                word.push((c, false));
                while let Some(q) = it.next() {
                    word.push((q, false));
                    if q == '\\' {
                        if let Some(e) = it.next() {
                            word.push((e, false));
                        }
                    } else if q == '"' {
                        break;
                    }
                }
            }
            '\\' => match it.next() {
                Some(e) if path_next(e) => {
                    word.push((c, true));
                    word.push((e, true));
                }
                Some(e) => {
                    word.push((c, false));
                    word.push((e, false));
                }
                None => word.push((c, false)),
            },
            c if c.is_whitespace() || matches!(c, '|' | '&' | ';' | '(' | ')' | '<' | '>') => {
                flush(&mut word, &mut out, cwd);
                out.push(c);
            }
            _ => word.push((c, true)),
        }
    }
    flush(&mut word, &mut out, cwd);
    Cow::Owned(out)
}

/// What a `^` in front of it makes plain text for cmd.
const CARET_ESCAPES: &str = "&|<>()%\"\n";

/// Whether each unquoted `^` of `line` is text (`HEAD^`, `HEAD^{tree}`, `^main`) and none is cmd's escape (`^&`).
pub(crate) fn caret_is_text(line: &str) -> bool {
    line.contains('^') && {
        let code = Scan::of(line).code;
        let mut after = code.split('^').skip(1).peekable();
        after.peek().is_some() && after.all(|rest| !rest.starts_with(|c| CARET_ESCAPES.contains(c)))
    }
}

/// `line` for cmd.exe, which drops a `^` in front of text: `git show HEAD^` would answer for HEAD. Quotes around the word
/// keep it, also in a pipe, where cmd reads the line twice. cmd's own `echo` and `set` would print the quotes, and `call`
/// doubles a `^` in them: there `^^` stands for it. A word with cmd's escape in it (`^&`) stays as it is.
pub(super) fn quote_carets(line: &str) -> std::borrow::Cow<'_, str> {
    if !line.contains('^') {
        return line.into();
    }
    let (mut out, mut rest) = (String::with_capacity(line.len() + 8), line);
    // Whether the next word names a command, and whether the command is one of the three.
    let (mut starts, mut own) = (true, false);
    while !rest.is_empty() {
        let (len, caret) = cmd_word(rest);
        let (word, after) = rest.split_at(len);
        if starts && !word.is_empty() {
            own = ["echo", "set", "call"].iter().any(|c| word.trim_start_matches('@').eq_ignore_ascii_case(c));
            starts = false;
        }
        // The two sides of `if a==b` are compared with their quotes; `\"` is a quote the program is to see.
        if !caret || word.contains("==") || word.contains("\\\"") || own && word.contains('"') {
            out += word;
        } else if own {
            out += &word.replace('^', "^^");
        } else {
            let text = word.replace('"', "");
            // `\"` would not end the word.
            let slashes = text.len() - text.trim_end_matches('\\').len();
            out += &format!("\"{text}{}\"", "\\".repeat(slashes));
        }
        let end = after.chars().next();
        out.extend(end);
        starts |= end.is_some_and(|c| "&|()\n".contains(c));
        rest = &after[end.map_or(0, char::len_utf8)..];
    }
    out.into()
}

/// How long the word at the start of `line` is as cmd reads it, and whether it holds a `^` that is text and none that is
/// cmd's escape.
fn cmd_word(line: &str) -> (usize, bool) {
    let (mut quoted, mut text, mut escape) = (false, false, false);
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '^' if chars.peek().is_some_and(|(_, next)| CARET_ESCAPES.contains(*next)) => {
                escape = true;
                chars.next();
            }
            '^' => text = true,
            _ if c.is_whitespace() || "&|<>()".contains(c) => return (i, text && !escape),
            _ => {}
        }
    }
    (line.len(), text && !escape)
}

/// Run a cmdlet given as `program`. Arguments become single-quoted literals, so `$var`,
/// quotes and redirection inside them are never re-evaluated.
pub(super) fn powershell_call(program: &str, args: &[String]) -> Result<Command, String> {
    let mut script = program.to_string();
    for a in args {
        script.push(' ');
        script.push_str(&ps_quote(a));
    }
    build_shell(&script, "powershell")
}

/// Bare words stay bare (`-Path`, `src`); anything else is single-quoted, the one form
/// PowerShell never expands.
pub(super) fn ps_quote(s: &str) -> String {
    // `@name` is splatting, so a leading `@` is quoted; one inside a word (`a@b`) is plain.
    let bare = !s.is_empty()
        && !s.starts_with('@')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./\\:@".contains(c));
    if bare {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

pub(super) fn cmd_quote(s: &str) -> String {
    if s.is_empty() {
        return "\"\"".to_string();
    }
    // A bare `"` must be quoted too: left alone it flips cmd's quote state and a later `&` runs.
    if s.chars()
        .any(|c| c.is_whitespace() || "&|<>^()\"".contains(c))
    {
        // shortcut: a `%VAR%` inside a quoted arg is still expanded by cmd.exe; no escape exists there.
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        // `%^PATH%` names no variable, so cmd leaves it alone, then drops the caret.
        s.replace('%', "%^")
    }
}
