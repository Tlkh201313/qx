//! Cutting text into commands and words: segments, quotes, blocks, parentheses, braces and substitutions.

use super::{Shell, shell};

/// What cmd and PowerShell make of the escape characters they swallow: `r^d` is `rd`, `` Remo`ve `` is
/// `Remove`, and a `^` or backtick before a line break joins the lines. A backtick next to a space is
/// left alone (a POSIX command substitution).
pub(super) fn strip_escapes(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || *c == '\\' || *c == ':');
    let (mut out, mut i, mut dq) = (String::with_capacity(s.len()), 0usize, false);
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                dq = !dq;
                out.push(c);
            }
            '^' | '`' => {
                let mut j = i + 1;
                if chars.get(j) == Some(&'\r') {
                    j += 1;
                }
                if chars.get(j) == Some(&'\n') {
                    i = j; // line continuation: the break itself goes too
                } else if c == '^' && !dq {
                    if let Some(&next) = chars.get(i + 1) {
                        out.push(next); // `^x` is a plain `x`
                        i += 1;
                    }
                } else if c == '`' && word(out.chars().last().as_ref()) && word(chars.get(i + 1)) {
                    // dropped
                } else {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// cmd cuts the words of its own file commands at an unquoted `,`, `;` or `=`: `del x,C:\Windows` deletes both.
/// The line with those as blanks, from such a command to the next `&`, `|` or line break; None if nothing changes.
pub(super) fn cmd_cut(line: &str) -> Option<String> {
    const FILE_COMMANDS: [&str; 9] = ["del", "erase", "rd", "rmdir", "copy", "move", "ren", "rename", "type"];
    let mut out = String::with_capacity(line.len());
    let (mut word, mut quoted, mut cutting, mut changed) = (String::new(), false, false, false);
    for c in line.chars() {
        let cut = !quoted && matches!(c, ',' | ';' | '=');
        if cut || !quoted && (c.is_whitespace() || matches!(c, '&' | '|' | '(' | ')' | '<' | '>')) {
            // `del/q x`: a switch glued to the name.
            let name = word.split('/').next().unwrap_or_default().trim_start_matches('@');
            cutting |= FILE_COMMANDS.iter().any(|f| name.eq_ignore_ascii_case(f));
            cutting &= !matches!(c, '&' | '|' | '\n');
            word.clear();
        } else if c == '"' {
            quoted = !quoted;
        } else if c != '^' {
            word.push(c);
        }
        changed |= cut && cutting;
        out.push(if cut && cutting { ' ' } else { c });
    }
    changed.then_some(out)
}

/// Cut a command's words at standalone `{` and `}`: each side of a block is its own command. An
/// attached brace (`{Remove-Item`, `C:\x}`) is split off too, but a brace expansion (`{a,b}`) or
/// `${var}` stays whole.
pub(super) fn split_blocks(words: Vec<String>) -> Vec<Vec<String>> {
    let mut pieces = vec![Vec::new()];
    for t in words {
        let expansion = t.contains(',') || t.contains("..") || t.starts_with("${") || t.starts_with("$(");
        let (mut open, mut close) = (false, false);
        let mut body = t.as_str();
        if !expansion && body.len() > 1 && body.starts_with('{') {
            open = true;
            body = &body[1..];
        }
        if !expansion && body.len() > 1 && body.ends_with('}') && !body.contains('{') {
            close = true;
            body = &body[..body.len() - 1];
        }
        // `f(){ rm ..; }`: the body after `f(){` is its own command.
        if !expansion && body.len() > 1 && body.ends_with('{') {
            close = true;
            body = &body[..body.len() - 1];
        }
        let cut = |p: &mut Vec<Vec<String>>| p.push(Vec::new());
        let (opens, closes) = (matches!(t.as_str(), "{" | "("), matches!(t.as_str(), "}" | ")"));
        if open || opens {
            cut(&mut pieces);
        }
        if opens || closes {
            if closes {
                cut(&mut pieces);
            }
            continue;
        }
        pieces.last_mut().expect("never empty").push(body.to_string());
        if close {
            cut(&mut pieces);
        }
    }
    pieces.retain(|p| !p.is_empty());
    pieces
}

/// Whether a segment's parentheses are cmd/PowerShell grouping rather than an argument's own: it starts
/// with `(`, `if`, `for`, `else` or `)`. Only then are attached parentheses split off the words.
pub(super) fn paren_aware(tokens: &[String]) -> bool {
    tokens.first().is_some_and(|f| {
        let f = f.to_ascii_lowercase();
        f.starts_with('(') || matches!(f.trim_start_matches('@'), "if" | "for" | "else" | ")")
    })
}

/// `(rd`, `C:\x)`, `(echo` -> `(` `rd`, `C:\x` `)`, `(` `echo`; a `$(..)` substitution stays whole.
pub(super) fn split_parens(tokens: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        if t.contains("$(") || t.contains("<(") || t.contains(">(") {
            out.push(t);
            continue;
        }
        let core = t.trim_start_matches('(');
        let opens = t.len() - core.len();
        let core = core.trim_end_matches(')');
        let closes = t.len() - opens - core.len();
        out.extend(std::iter::repeat_n("(".to_string(), opens));
        if !core.is_empty() {
            out.push(core.to_string());
        }
        out.extend(std::iter::repeat_n(")".to_string(), closes));
    }
    out
}

/// `w` with its `$(..)`, `${..}` and backtick parts removed: what is left when each expands to nothing.
pub(super) fn drop_substitutions(w: &str) -> String {
    let mut out = String::with_capacity(w.len());
    let mut it = w.chars().peekable();
    while let Some(c) = it.next() {
        let next = it.peek().copied();
        match (c, next) {
            ('`', _) => while it.next().is_some_and(|c| c != '`') {},
            ('$', Some(open @ ('(' | '{'))) => {
                it.next();
                let close = if open == '(' { ')' } else { '}' };
                let mut depth = 1;
                for c in it.by_ref() {
                    if c == open {
                        depth += 1;
                    } else if c == close {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Texts of `$(..)`, `<(..)`, `>(..)` and backtick substitutions, outside single quotes.
pub(super) fn substitutions(s: &str) -> Vec<String> {
    let b: Vec<char> = s.chars().collect();
    let (mut out, mut i, mut single, mut double) = (Vec::new(), 0, false, false);
    while i < b.len() {
        match b[i] {
            // A `'` inside "…" is an apostrophe, and a `"` inside '…' is text: only the outer quote counts.
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '`' if !single => {
                let end = b[i + 1..].iter().position(|&c| c == '`').map_or(b.len(), |j| i + 1 + j);
                out.push(b[i + 1..end].iter().collect());
                i = end;
            }
            '$' | '<' | '>' if !single && b.get(i + 1) == Some(&'(') => {
                let (mut depth, mut j) = (0, i + 1);
                while j < b.len() {
                    match b[j] {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                out.push(b[i + 2..j.min(b.len())].iter().collect());
                i = j;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Bash brace expansion of a word: `/c/{Windows,Users}` is `/c/Windows` and `/c/Users` (capped at 64).
pub(super) fn braces(s: &str) -> Vec<String> {
    let mut out = vec![s.to_string()];
    for _ in 0..4 {
        let mut changed = false;
        let mut next = Vec::new();
        for w in &out {
            match brace_group(w) {
                Some((pre, alts, post)) => {
                    changed = true;
                    next.extend(alts.iter().map(|a| format!("{pre}{a}{post}")));
                }
                None => next.push(w.clone()),
            }
        }
        next.truncate(64);
        out = next;
        if !changed {
            break;
        }
    }
    out
}

/// The first `{a,b}` group of a word (not `${..}`): what comes before, the alternatives, what comes after.
fn brace_group(w: &str) -> Option<(&str, Vec<&str>, &str)> {
    let open = w.char_indices().find(|&(i, c)| c == '{' && !w[..i].ends_with('$'))?.0;
    let (mut depth, mut start, mut parts) = (0usize, open + 1, Vec::new());
    for (i, c) in w.char_indices().skip_while(|&(i, _)| i < open) {
        match c {
            '{' => depth += 1,
            ',' if depth == 1 => {
                parts.push(&w[start..i]);
                start = i + 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    parts.push(&w[start..i]);
                    return (parts.len() > 1).then(|| (&w[..open], parts, &w[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// `line` without its redirects, wherever they stand, so that `rd /s /q C:\x>nul` and `>nul rd ..` read like `rd /s /q C:\x`:
/// with `'` as a quote, and where cmd may run it with `'` as text too. Nothing when it has none.
pub(super) fn without_redirects(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for sq in [true, false] {
        if sq || shell() == Shell::Cmd {
            let plain = drop_redirects(line, sq);
            if plain != line && !out.contains(&plain) {
                out.push(plain);
            }
        }
    }
    out
}

fn drop_redirects(line: &str, sq: bool) -> String {
    let ps = shell() == Shell::Ps;
    let escape = if ps { '`' } else if sq { '\\' } else { '^' };
    let quote = |c: char| c == '"' || sq && c == '\'';
    let ends_word = |c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | ')' | '}');
    let mut chars = line.chars().peekable();
    let mut out = String::with_capacity(line.len());
    let mut open = None;
    let mut word = 0; // where in `out` the word begins
    while let Some(c) = chars.next() {
        if c == escape && open != Some('\'') && (sq || open.is_none()) {
            out.push(c);
            out.extend(chars.next());
            continue;
        }
        if open.is_some() || quote(c) {
            open = if open.is_none() { Some(c) } else { open.filter(|q| *q != c) };
            out.push(c);
            // To PowerShell the 2 in `'a'2>x` is the stream.
            if ps && open.is_none() {
                word = out.len();
            }
            continue;
        }
        // `<(..)` and `>(..)` are commands, not redirects.
        if !matches!(c, '>' | '<') || chars.peek() == Some(&'(') {
            out.push(c);
            if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | '{' | '@') {
                word = out.len();
            }
            continue;
        }
        // `>>x`, `>|x`, `>&2`, `<<<x`, `< <(x)`.
        let mut operator = String::from(c);
        for part in ["><|&", " \t", "><"] {
            while let Some(c) = chars.next_if(|c| part.contains(*c)) {
                operator.push(c);
            }
        }
        // Without a target it is none: in the prose `f (a <b>) at 10` the `at` must not become a command.
        if chars.peek().is_none_or(|c| ends_word(*c)) {
            out.push_str(&operator);
            continue;
        }
        // What stands in front: `2>x`, `*>x` in PowerShell, `&>x` in Bash.
        if out[word..].bytes().all(|b| b.is_ascii_digit()) || ps && &out[word..] == "*" {
            out.truncate(word);
        }
        if sq && out.ends_with('&') {
            out.pop();
        }
        let mut depth = 0;
        while let Some(c) = chars.next_if(|c| depth > 0 || open.is_some() || !ends_word(*c)) {
            match c {
                _ if open.is_some() => open = open.filter(|q| *q != c),
                _ if quote(c) => open = Some(c),
                '(' | '{' => depth += 1,
                ')' | '}' => depth -= 1,
                _ => {}
            }
        }
        // Nor in `f (a > 5) at 10`: what follows a `)` that stands alone is one.
        if chars.peek() == Some(&')') {
            out.truncate(out.trim_end().len());
        } else {
            out.push(' ');
        }
        word = out.len();
    }
    out
}

/// Commands of a shell line, each flagged when a single `|` feeds it from the one before.
/// `( cmd )` groups split like `;`; a `(` after a word (`$(..)`, `f (x)`) stays inside its command.
pub(super) fn split_segments(s: &str, sq: bool) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut groups: Vec<bool> = Vec::new(); // open parens; true = a command group
    let mut piped = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        let sep = match c {
            '\'' if !sq => {
                cur.push(c); // cmd.exe: an apostrophe is just a character
                None
            }
            '\'' | '"' => {
                quote = Some(c);
                cur.push(c);
                None
            }
            // `2>&1`, `>&2`, `&>file`: the `&` belongs to a redirection, it does not end the command.
            // (cmd, `sq == false`, has no `&>`: there `&` ends the command.)
            '&' if cur.ends_with(['>', '<']) || (sq && chars.peek() == Some(&'>')) => {
                cur.push(c);
                None
            }
            '&' | '|' => {
                let pipe = c == '|' && chars.peek() != Some(&'|');
                if chars.peek() == Some(&c) {
                    chars.next();
                }
                Some(pipe)
            }
            ';' | '\n' => Some(false),
            '(' => {
                groups.push(cur.trim().is_empty());
                if cur.trim().is_empty() {
                    Some(false)
                } else {
                    cur.push(c);
                    None
                }
            }
            ')' if groups.pop() == Some(true) => Some(false),
            _ => {
                cur.push(c);
                None
            }
        };
        if let Some(pipe) = sep {
            if !cur.trim().is_empty() {
                out.push((std::mem::take(&mut cur), piped));
                piped = false;
            }
            cur.clear();
            piped |= pipe;
        }
    }
    if !cur.trim().is_empty() {
        out.push((cur, piped));
    }
    out
}

pub(super) fn tokenize(s: &str) -> Vec<String> {
    tokenize_with(s, true, false, false)
}

/// `args` sent as one string: a JSON array (`["a","b"]`, which some models send stringified) or plain
/// words with shell quoting.
pub fn args_from_text(s: &str) -> Vec<String> {
    let t = s.trim();
    if t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Vec<String>>(t) {
            return v;
        }
    }
    tokenize(t)
}

/// Stands for a `$` the shell keeps literal (single-quoted), so no expansion of the guard's touches it.
pub(super) const LITERAL_DOLLAR: char = '\u{E000}';

/// Stands for a quoted `-` that starts a word: PowerShell passes `'-WhatIf'` as a value, not a switch.
pub(super) const QUOTED_DASH: char = '\u{E001}';

/// Stands for a `\"`, so that it splits no word; the words themselves get their `"` back.
pub(super) const ESCAPED_QUOTE: &str = "\u{E002}";

/// Words of a command; `sq` says whether `'` quotes (it does not in cmd.exe). With `marks`, a quoted
/// leading `-` becomes `QUOTED_DASH`, and with `literal` each single-quoted `$` becomes `LITERAL_DOLLAR`.
pub(super) fn tokenize_with(s: &str, sq: bool, marks: bool, literal: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut saw_quote = false;
    for c in s.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if marks && c == '-' && cur.is_empty() {
                    cur.push(QUOTED_DASH);
                } else if marks && literal && q == '\'' && c == '$' {
                    cur.push(LITERAL_DOLLAR);
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' if !sq => cur.push(c),
                '\'' | '"' => {
                    // bash's `$'rm'` is `rm`
                    if c == '\'' && cur.ends_with('$') {
                        cur.pop();
                    }
                    quote = Some(c);
                    saw_quote = true;
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() || saw_quote {
                        out.push(std::mem::take(&mut cur));
                    }
                    saw_quote = false;
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() || (saw_quote && quote.is_none()) {
        out.push(cur);
    }
    out
}
