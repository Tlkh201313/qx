//! Reading a plain command line: `NAME=value` prefixes, chains and words.

use super::pick::pick_shell;
use crate::resolve;

/// Leading `NAME=value` words, read the way POSIX shells do (`CI=1 npm test`),
/// which cmd.exe rejects. Only plain values are peeled: a `$`, `%`, backtick or
/// shell operator in the value stays with the shell. All-assignment input is
/// left whole. shortcut: the env reaches the whole line, not just its first command.
pub fn peel_env(s: &str) -> (Vec<(String, String)>, &str) {
    let mut envs = Vec::new();
    let mut rest = s.trim_start();
    while let Some(eq) = rest.find('=') {
        let name = &rest[..eq];
        if name.is_empty()
            || name.starts_with(|c: char| c.is_ascii_digit())
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            break;
        }
        let after = &rest[eq + 1..];
        let (val, tail) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => match after[1..].find(q) {
                Some(e) => (&after[1..=e], &after[e + 2..]),
                None => break,
            },
            _ => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
        };
        let bare = !after.starts_with(['"', '\'']);
        // `PATH=C:\a;C:\b tool`: `;` is the list separator when every piece is a path, not a second command.
        let path_list = name.eq_ignore_ascii_case("PATH")
            && val.split(';').all(|p| p == "." || (!p.is_empty() && p.contains(['\\', '/', ':'])));
        let bad = |c: char| {
            "$%`&|<>()\n\r".contains(c) || (c == ';' && !path_list) || (bare && "*?\"'".contains(c))
        };
        if val.contains(bad) || !(tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            break;
        }
        envs.push((name.to_string(), val.to_string()));
        rest = tail.trim_start();
    }
    if rest.is_empty() {
        return (Vec::new(), s);
    }
    // `A=1 x && y`: POSIX gives A to x only, but a process env cannot be split over a chain. Bash
    // reads the whole line (`posix_syntax` sends an assignment-led line there), unless PowerShell is the better shell.
    if !envs.is_empty()
        && chain_starts(rest).len() > 1
        && pick_shell(rest) != "powershell"
        && resolve::git_bash().is_some()
    {
        return (Vec::new(), s);
    }
    (envs, rest)
}

/// The pieces of a line between `;`, `&&`, `||`, `&` and newlines outside quotes. A lone `|`, `2>&1`
/// and `&>` do not split.
pub(super) fn chain_starts(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut out, mut start, mut quote, mut i) = (Vec::new(), 0, None, 0);
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        let width = match (quote, c) {
            (Some(q), _) if c == q => {
                quote = None;
                0
            }
            (Some(_), _) => 0,
            (None, b'"' | b'\'') => {
                quote = Some(c);
                0
            }
            (None, b';' | b'\n') => 1,
            (None, b'&') if next == Some(b'&') => 2,
            (None, b'&')
                if next != Some(b'>') && !matches!(i.checked_sub(1).map(|p| b[p]), Some(b'>' | b'<')) =>
            {
                1
            }
            (None, b'|') if next == Some(b'|') => 2,
            _ => 0,
        };
        if width > 0 {
            out.push(&s[start..i]);
            i += width;
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(&s[start..]);
    out
}

/// `NAME=value` as the first word of a command: a POSIX assignment prefix.
pub(crate) fn assignment_word(w: &str) -> bool {
    w.split_once('=').is_some_and(|(n, _)| {
        !n.is_empty()
            && !n.starts_with(|c: char| c.is_ascii_digit())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Tokenize a command line only when it needs no shell at all.
/// Double quotes group one word and are stripped by both cmd and Git Bash, so
/// `grep -n "fn main" src` still reaches the in-process grep. Returns None for
/// anything one shell would still interpret: single quotes (cmd keeps them),
/// pipes, redirects, globs, variables, escapes, or built-ins only a shell can do (cd).
pub fn split_simple(s: &str) -> Option<(String, Vec<String>)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    const SHELL_ONLY: &[char] = &[
        '\'', '|', '&', '>', '<', ';', '$', '`', '(', ')', '*', '?', '%', '!', '^', '\n', '\r', '{',
    ];
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    // `""` is an empty argument (`git config user.name ""`), not nothing.
    let mut had_quote = false;
    // An unquoted `,` or `=` (`;` is refused above).
    let mut cut = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                had_quote = true;
            }
            // `\ `, `\'` and `\"` mean shell quoting rules; a lone `\` (C:\Users\x) is literal.
            '\\' => match chars.peek() {
                Some(' ') | Some('\'') | Some('"') | Some('\\') => return None,
                _ => cur.push('\\'),
            },
            c if SHELL_ONLY.contains(&c) => return None,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() || had_quote {
                    tokens.push(std::mem::take(&mut cur));
                }
                had_quote = false;
            }
            c => {
                cut |= !quoted && matches!(c, ',' | '=');
                cur.push(c);
            }
        }
    }
    if quoted {
        return None;
    }
    if !cur.is_empty() || had_quote {
        tokens.push(cur);
    }
    let mut tokens = tokens.into_iter();
    let prog = tokens.next()?;
    if prog.contains('=')
        || prog.starts_with('~')
        || prog.eq_ignore_ascii_case("cd")
        // `del /q a, b` names two files; split here, `a,` would be one path.
        || (cut && super::cmd_cuts_words(&prog))
    {
        return None;
    }
    let args: Vec<String> = tokens.collect();
    if args.iter().any(|a| a.starts_with('~')) {
        return None;
    }
    Some((prog, args))
}
