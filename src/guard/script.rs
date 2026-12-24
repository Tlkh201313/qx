//! What a shell runs of a longer text: without comments and heredoc bodies, with loops, `case` arms and functions opened up.

use super::lex::{split_segments, tokenize};
use std::sync::OnceLock;

/// `command` without what a shell never runs. An apostrophe in a comment or a heredoc, or an escaped one, opens
/// no quote, but the readings of the line as written take it for one and swallow the lines after it.
pub(super) fn without_unrun_text(command: &str) -> Vec<String> {
    if !(["#", "<<", "@'", "@\"", "\\'", "`'"].iter().any(|t| command.contains(t)) && command.contains(['\'', '"'])) {
        return Vec::new();
    }
    let text = command.replace("\r\n", "\n");
    let mut out: Vec<String> = Vec::new();
    // Bash escapes with `\`, PowerShell with a backtick.
    for escape in ['\\', '`'] {
        for scripts in [true, false] {
            let cleaned = uncommented(&text, escape, scripts);
            if cleaned != text && !out.contains(&cleaned) {
                out.push(cleaned);
            }
        }
    }
    out
}

/// `text` without its comments, its escaped apostrophes, and the text of its heredocs and here-strings. With
/// `scripts` such text stays when a shell reads it.
pub(super) fn uncommented(text: &str, escape: char, scripts: bool) -> String {
    /// Bash itself takes no more heredocs at once. Each end that is missing costs a search through all that follows.
    const MAX_HEREDOCS: usize = 16;
    let width = |s: &str| s.chars().next().map_or(0, char::len_utf8);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // `ansi`: bash's `$'..'`, where the escape works inside single quotes too.
    let (mut quote, mut ansi) = (None, false);
    // In `$(..)`, also inside double quotes, quotes start afresh: what stands around each open one, and its `(`s.
    let (mut around, mut parens) = (Vec::new(), 0usize);
    // Opened on this line: the end word, whether `<<-`, and whether the text stays.
    let mut heredocs: Vec<(&str, bool, bool)> = Vec::new();
    let mut missing = 0;
    let mut code = String::new(); // the current statement without what it quotes
    while let Some(c) = rest.chars().next() {
        let mut len = c.len_utf8();
        match quote {
            _ if c == escape && (quote != Some('\'') || ansi) => {
                if quote != Some('"') && rest[len..].starts_with('\'') {
                    rest = &rest[len + 1..];
                    continue;
                }
                len += width(&rest[len..]);
            }
            None | Some('"') if rest.starts_with("$(") => {
                around.push((quote.take(), parens));
                parens = 0;
                len = 2;
            }
            Some(q) if c == q => (quote, ansi) = (None, false),
            Some(_) => {}
            None => match c {
                '\'' | '"' => (quote, ansi) = (Some(c), c == '\'' && out.ends_with('$')),
                '(' => parens += 1,
                ')' if parens > 0 => parens -= 1,
                ')' => (quote, parens) = around.pop().unwrap_or((None, 0)),
                '#' if out.chars().next_back().is_none_or(|p| p.is_whitespace() || ";&|()".contains(p) || (p == '{' && !out.ends_with("${"))) => {
                    rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
                    continue;
                }
                '<' if rest.starts_with("<#") => {
                    if let Some(end) = rest.find("#>") {
                        out.push(' ');
                        rest = &rest[end + 2..];
                        continue;
                    }
                }
                '<' if rest.starts_with("<<")
                    && !rest.starts_with("<<<")
                    && !out.ends_with('<')
                    && heredocs.len() < MAX_HEREDOCS
                    && missing < MAX_HEREDOCS =>
                {
                    let (word, dash) = rest[2..].strip_prefix('-').map_or((&rest[2..], false), |w| (w, true));
                    // The whole word, not `heredoc_word`'s: `END-OF` and `\EOF` end a heredoc too.
                    let word = word.trim_start_matches([' ', '\t']);
                    // `<<'END OF FILE'`: a quoted word goes to its closing quote.
                    let (end, after) = match word.chars().next() {
                        Some(q @ ('\'' | '"')) => word[1..].split_once(q).unwrap_or_default(),
                        _ => word.split_at(word.find(|c: char| c.is_whitespace() || ";&|<>()".contains(c)).unwrap_or(word.len())),
                    };
                    let end = end.trim_matches(['\'', '"', '\\']);
                    if !end.is_empty() {
                        heredocs.push((end, dash, scripts && is_script(&code, &out, after)));
                    }
                }
                '@' => {
                    if let Some(after) = here_string_end(&rest[1..]).filter(|after| !(scripts && is_script(&code, &out, after))) {
                        out.push_str("''");
                        rest = after;
                        continue;
                    }
                }
                '\n' => {
                    out.push('\n');
                    code.clear();
                    rest = &rest[1..];
                    let keep = heredocs.iter().any(|h| h.2);
                    for (end, dash, _) in heredocs.drain(..).filter(|_| !keep) {
                        match after_heredoc(rest, end, dash) {
                            Some(after) => rest = after,
                            None => missing += 1,
                        }
                    }
                    continue;
                }
                _ => {}
            },
        }
        if quote.is_none() {
            if c == ';' || rest.starts_with("&&") {
                code.clear();
            }
            code.push_str(&rest[..len]);
        }
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    out
}

/// Whether the text of a heredoc or here-string goes to a shell or into a script file. Any other text is data:
/// a note with `Bob's` or a `# title` in it holds no commands. `code` is the statement up to it without what it
/// quotes, `out` all that stands before it, `after` what follows on its line.
pub(super) fn is_script(code: &str, out: &str, after: &str) -> bool {
    use regex::Regex;
    static SHELL: OnceLock<Regex> = OnceLock::new();
    static FILE: OnceLock<Regex> = OnceLock::new();
    let shell = SHELL.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[\s|&(/\\])(?:(?:ba|z|da|k)?sh|cmd|powershell|pwsh|wsl|ssh|eval|source|iex|invoke-expression)(?:\.exe)?(?:[\s|<>)]|$)").unwrap()
    });
    let file = FILE.get_or_init(|| {
        Regex::new(r#"(?i)(?:>|\btee\b(?:\s+-\w+)*|\b(?:set-content|add-content|out-file)\b[^|;]*)\s*["']?[^\s"'<>|;&]*\.(?:sh|bash|ps1|psm1|bat|cmd)\b"#).unwrap()
    });
    let end = [after.find(['\n', ';']), after.find("&&")].into_iter().flatten().min().unwrap_or(after.len());
    let after = &after[..end];
    let line = &out[out.rfind('\n').map_or(0, |i| i + 1)..];
    shell.is_match(&format!("{code} {}", blank_quoted(after))) || file.is_match(&format!("{line} {after}"))
}

/// What follows the PowerShell here-string that `open` (the text after its `@`) starts, if it starts and ends one.
pub(super) fn here_string_end(open: &str) -> Option<&str> {
    let close = match open.chars().next()? {
        '\'' => "\n'@",
        '"' => "\n\"@",
        _ => return None,
    };
    if !open[1..].trim_start_matches([' ', '\t']).starts_with('\n') {
        return None;
    }
    open.find(close).map(|at| &open[at + close.len()..])
}

/// What follows the line that ends a heredoc, if a line does.
pub(super) fn after_heredoc<'a>(body: &'a str, end: &str, dash: bool) -> Option<&'a str> {
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        at += line.len();
        let line = line.strip_suffix('\n').unwrap_or(line);
        if end == if dash { line.trim_start_matches('\t') } else { line } {
            return Some(&body[at..]);
        }
    }
    None
}

/// `for NAME in ITEMS; do`, up to and with the `do`.
pub(super) fn bash_for() -> &'static regex::Regex {
    static FOR: OnceLock<regex::Regex> = OnceLock::new();
    FOR.get_or_init(|| regex::Regex::new(r"\bfor\s+([A-Za-z_]\w*)\s+in\b([^;\n]*)[;\n]\s*do\b").unwrap())
}

/// The words of a blanked line: where each starts, and whether a shell reads it as the start of a command.
pub(super) fn shell_words(shown: &str) -> Vec<(usize, &str, bool)> {
    let bytes = shown.as_bytes();
    let breaks = |i: usize| match bytes[i] {
        b'{' => i == 0 || bytes[i - 1] != b'$',
        c => c.is_ascii_whitespace() || b";&|()<>".contains(&c),
    };
    let (mut out, mut command, mut i) = (Vec::new(), true, 0);
    while i < bytes.len() {
        if breaks(i) {
            command |= b";\n&|({".contains(&bytes[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !breaks(i) {
            i += 1;
        }
        let word = &shown[start..i];
        out.push((start, word, command));
        command &= matches!(word, "do" | "then" | "else");
    }
    out
}

/// Where the `done` of the loop whose body starts at `from` stands.
pub(super) fn loop_end(words: &[(usize, &str, bool)], from: usize) -> Option<usize> {
    let mut open = 1;
    words.iter().filter(|&&(at, _, command)| command && at >= from).find_map(|&(at, word, _)| {
        match word {
            "do" => open += 1,
            "done" => open -= 1,
            _ => {}
        }
        (open == 0).then_some(at)
    })
}

/// The `( .. )` and `$( .. )` groups of a blanked line, as the places of their parentheses.
pub(super) fn subshells(shown: &str) -> Vec<(usize, usize)> {
    let (mut open, mut out) = (Vec::new(), Vec::new());
    for (i, b) in shown.bytes().enumerate() {
        match b {
            b'(' => open.push(i),
            b')' => out.extend(open.pop().map(|from| (from, i))),
            _ => {}
        }
    }
    out
}

/// The `cd`s and assignments that are commands of their own before `at`, each with the name it assigns: a loop
/// body read alone still runs after them.
pub(super) fn carried<'a>(line: &'a str, shown: &str, words: &[(usize, &'a str, bool)], at: usize) -> Vec<(&'a str, Option<&'a str>)> {
    const SEPARATORS: [char; 6] = [';', '\n', '&', '|', '(', ')'];
    let mut out = Vec::new();
    let groups = subshells(shown);
    for (i, &(start, word, command)) in words.iter().enumerate().take_while(|(_, w)| w.0 < at) {
        // A subshell that has ended takes its `cd` and assignments with it.
        if groups.iter().any(|&(open, close)| open < start && start < close && close < at) {
            continue;
        }
        let (mut end, mut name) = (start + word.len(), None);
        if command && word == "cd" {
            for &(next, operand, _) in &words[i + 1..] {
                if shown[end..next].contains(SEPARATORS) {
                    break;
                }
                end = next + operand.len();
                if !operand.starts_with('-') {
                    break;
                }
            }
        } else {
            let alone = || shown[end..].trim_start_matches([' ', '\t', '\r']).chars().next().is_none_or(|c| c != '(' && SEPARATORS.contains(&c));
            if !(command && crate::exec::assignment_word(word) && alone()) {
                continue;
            }
            name = word.split_once('=').map(|(name, _)| name);
        }
        out.push((&line[start..end], name));
    }
    out
}

/// What of `before` a text `uses`, written out to run ahead of it: every `cd`, and each assignment whose name
/// stands as `$NAME` or `${NAME` in the text or in something later that is kept.
pub(super) fn carried_for(before: &[(&str, Option<&str>)], uses: &str) -> String {
    let mut used = uses.to_ascii_lowercase();
    let mut kept = Vec::new();
    for &(command, name) in before.iter().rev() {
        let wanted = name.map(str::to_ascii_lowercase);
        if wanted.is_none_or(|n| used.contains(&format!("${n}")) || used.contains(&format!("${{{n}"))) {
            used.push_str(&command.to_ascii_lowercase());
            kept.push(command);
        }
    }
    kept.iter().rev().map(|command| format!("{command}; ")).collect()
}

/// What Bash runs that the line shows only in parts: the body of `for NAME in ITEMS; do .. done` once per item with
/// `$NAME` filled in, and each arm of a `case` without its pattern.
/// Both follow the `cd`s and assignments made before them. Items that a command prints are not listed.
/// The second list has the arms that follow something; the first has every arm as it stands.
pub(super) fn bash_bodies(line: &str) -> (Vec<String>, Vec<String>) {
    use regex::Regex;
    const MAX_ITEMS: usize = 64;
    static CASE: OnceLock<Regex> = OnceLock::new();
    if !line.contains("done") && !line.contains("esac") {
        return Default::default();
    }
    // A list may go on after a `\` at the end of a line.
    let line = &*line.replace("\\\r\n", " ").replace("\\\n", " ");
    let shown = blank_quoted(line);
    let words = shell_words(&shown);
    let mut out = Vec::new();
    for c in bash_for().captures_iter(&shown) {
        let (name, items) = (&shown[c.get(1).unwrap().range()], &line[c.get(2).unwrap().range()]);
        if items.contains("$(") || items.contains('`') {
            continue;
        }
        let used = Regex::new(&format!(r"\$\{{{name}\b[^}}]*\}}|\${name}\b")).unwrap();
        let (head, from) = (c.get(0).unwrap().start(), c.get(0).unwrap().end());
        let body = &line[from..loop_end(&words, from).unwrap_or(line.len())];
        // Without the variable the body reads the same as in the whole line, which is judged already.
        if !used.is_match(body) {
            continue;
        }
        let before = carried_for(&carried(line, &shown, &words, head), &format!("{items} {body}"));
        out.extend(tokenize(items).iter().take(MAX_ITEMS).map(|item| format!("{before}{}", used.replace_all(body, regex::NoExpand(item)))));
    }
    let mut following = Vec::new();
    for c in CASE.get_or_init(|| Regex::new(r"(?s)\bcase\b.+?\bin\b(.*?)\besac\b").unwrap()).captures_iter(&shown) {
        let mut at = c.get(1).unwrap().start();
        let before = carried(line, &shown, &words, c.get(0).unwrap().start());
        for arm in c[1].split(";;") {
            if let Some(end) = arm.find(')') {
                let body = &line[at + end + 1..at + arm.len()];
                out.push(body.to_string());
                let ahead = carried_for(&before, body);
                if !ahead.is_empty() {
                    following.push(format!("{ahead}{body}"));
                }
            }
            at += arm.len() + 2;
        }
    }
    let mut seen = std::collections::HashSet::new();
    for list in [&mut out, &mut following] {
        list.retain(|body| seen.insert(body.clone()));
    }
    (out, following)
}

/// `s` with its quoted text blanked, byte for byte, so that a pattern finds only what a shell reads as syntax.
/// A quote that never closes blanks nothing.
pub(super) fn blank_quoted(s: &str) -> String {
    let (mut quote, mut escaped, mut out) = (None, false, String::with_capacity(s.len()));
    for b in s.bytes() {
        let plain = quote.is_none() && !escaped && b.is_ascii();
        match (quote, b) {
            _ if escaped => escaped = false,
            (None | Some(b'"'), b'\\') => escaped = true,
            (None, b'\'' | b'"') => quote = Some(b),
            (Some(q), _) if b == q => quote = None,
            _ => {}
        }
        out.push(if plain { b as char } else { '_' });
    }
    if quote.is_some() {
        return s.bytes().map(|b| if b.is_ascii() { b as char } else { '_' }).collect();
    }
    out
}

/// Functions defined in `line` (`name() { .. }`, `function name { .. }`), once per later call of them,
/// with `$@ $* $args $1..$9` in the body replaced by that call's arguments.
pub(super) fn function_calls(line: &str) -> Vec<String> {
    const MAX_CALLS: usize = 16;
    let mut out = Vec::new();
    for (open, _) in line.match_indices('{') {
        let head = line[..open].trim_end();
        let (head, parens) = head.strip_suffix("()").map_or((head, false), |h| (h.trim_end(), true));
        let name_at = head
            .char_indices()
            .rev()
            .find(|&(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '-')))
            .map_or(0, |(i, c)| i + c.len_utf8());
        let (before, name) = head.split_at(name_at);
        if name.is_empty() || !(parens || before.trim_end().to_ascii_lowercase().ends_with("function")) {
            continue;
        }
        let mut depth = 1usize;
        let Some(end) = line[open + 1..].char_indices().find_map(|(j, c)| {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j);
                    }
                }
                _ => {}
            }
            None
        }) else {
            continue;
        };
        let body = &line[open + 1..open + 1 + end];
        for (seg, _) in split_segments(&line[open + 1 + end + 1..], true) {
            let words = tokenize(&seg);
            if words.first().is_some_and(|w| w == name) && out.len() < MAX_CALLS {
                out.push(bind_params(body, &words[1..]));
            }
        }
    }
    out
}

/// `body` with its positional parameters and `$@ $* $args` replaced by `args` (a word with a space is quoted).
pub(super) fn bind_params(body: &str, args: &[String]) -> String {
    let quote = |a: &String| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() };
    let all = args.iter().map(quote).collect::<Vec<_>>().join(" ");
    let mut out = body.replace("\"$@\"", &all).replace("\"$*\"", &all).replace("$@", &all).replace("$*", &all).replace("$args", &all);
    for n in (1..=9).rev() {
        let arg = args.get(n - 1).map(quote).unwrap_or_default();
        out = out.replace(&format!("${{{n}}}"), &arg).replace(&format!("${n}"), &arg);
    }
    out
}

/// Stands in for the values of a `for /f` loop; a delete of it reports this text as unresolved.
pub(super) const FOR_VALUE: &str = "%QX_FOR_VALUE%";

/// cmd `for` loops in a line: the loop variable's letter, the items of the set (`None` for `for /f`,
/// whose values come from a file or command), and the body after `do`. `for /l` counts numbers and
/// is skipped. The body runs to the end of the line, as in cmd.
pub(super) fn for_loops(line: &str) -> Vec<(char, Option<Vec<String>>, String)> {
    const MAX_ITEMS: usize = 64;
    let lower = line.to_ascii_lowercase();
    let b = line.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("for").map(|i| i + from) {
        from = i + 3;
        let starts = i == 0 || matches!(b[i - 1], b' ' | b'\t' | b'(' | b'&' | b'|' | b'@' | b';');
        if !starts || !b.get(i + 3).is_some_and(u8::is_ascii_whitespace) {
            continue;
        }
        let mut rest = &line[i + 3..];
        let word = |rest: &mut &str| -> String {
            let t = rest.trim_start();
            let end = if let Some(q) = t.strip_prefix('"') {
                q.find('"').map_or(t.len(), |j| j + 2)
            } else {
                t.find(char::is_whitespace).unwrap_or(t.len())
            };
            *rest = &t[end..];
            t[..end].to_string()
        };
        let (mut kind, mut root) = (String::new(), None);
        let mut w = word(&mut rest);
        while w.starts_with('/') {
            kind = w.to_ascii_lowercase();
            let next = word(&mut rest);
            match kind.as_str() {
                "/r" if !next.starts_with('%') => root = Some(next.trim_matches('"').to_string()),
                "/f" if next.starts_with('"') => {}
                _ => {
                    w = next;
                    continue;
                }
            }
            w = word(&mut rest);
        }
        let Some(var) = w.strip_prefix("%%").or_else(|| w.strip_prefix('%')).filter(|v| v.chars().count() == 1).and_then(|v| v.chars().next()) else {
            continue;
        };
        if !word(&mut rest).eq_ignore_ascii_case("in") {
            continue;
        }
        let Some(set_start) = rest.trim_start().strip_prefix('(') else {
            continue;
        };
        // The set ends at the first `)` outside quotes (`('dir /b')`, `("a b")`).
        let mut quote = None;
        let Some(close) = set_start.char_indices().find_map(|(j, c)| {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                (None, ')') => return Some(j),
                _ => {}
            }
            None
        }) else {
            continue;
        };
        let set = &set_start[..close];
        let mut after = &set_start[close + 1..];
        if !word(&mut after).eq_ignore_ascii_case("do") {
            continue;
        }
        let body = after.trim_start().to_string();
        let items = match kind.as_str() {
            "/l" => continue,
            "/f" => None,
            _ => {
                // Items split at spaces, `,` `;` `=` outside quotes: `("C:\Program Files")` is one item.
                let (mut parts, mut cur, mut quoted) = (Vec::new(), String::new(), false);
                for c in set.chars().chain(std::iter::once(' ')) {
                    if c == '"' {
                        quoted = !quoted;
                    } else if !quoted && (c.is_whitespace() || matches!(c, ',' | ';' | '=')) {
                        if !cur.is_empty() {
                            parts.push(std::mem::take(&mut cur));
                        }
                    } else {
                        cur.push(c);
                    }
                }
                Some(
                    parts
                        .into_iter()
                        .take(MAX_ITEMS)
                        .map(|s| match &root {
                            Some(r) => format!("{}\\{s}", r.trim_end_matches(['\\', '/'])),
                            None => s,
                        })
                        .collect(),
                )
            }
        };
        out.push((var, items, body));
    }
    out
}

/// Replace a cmd loop variable in `body` with `value`: `%i`, `%%i` and the `%~fi` / `%%~dpnxi`
/// forms (the modifiers only trim the value, so the whole value is the safe reading). The letter is
/// case-sensitive, as in cmd. A value with a space is quoted.
pub(super) fn bind_loop_var(body: &str, var: char, value: &str) -> String {
    const MODS: &str = "fdpnxsatz";
    let value = if value.contains(' ') && !value.starts_with('"') { format!("\"{value}\"") } else { value.to_string() };
    let c: Vec<char> = body.chars().collect();
    let (mut out, mut i) = (String::with_capacity(body.len()), 0);
    while i < c.len() {
        if c[i] == '%' {
            let mut j = i + 1;
            if c.get(j) == Some(&'%') {
                j += 1;
            }
            let end = if c.get(j) == Some(&'~') {
                // The longest run of modifier letters that ends in the variable's letter.
                let run = c[j + 1..].iter().take_while(|&&x| x == var || MODS.contains(x)).count();
                c[j + 1..j + 1 + run].iter().rposition(|&x| x == var).map(|k| j + 1 + k)
            } else {
                (c.get(j) == Some(&var)).then_some(j)
            };
            if let Some(end) = end {
                out.push_str(&value);
                i = end + 1;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}
