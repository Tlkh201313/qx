//! Judging one line of shell text, segment by segment.

use super::env::{check_env_pair, ps_env_assignment, qx_switch};
use super::file::{DELETES, destructive};
use super::launch::{TOO_DEEP, cmd_reads_stdin, innermost, is_shell, reads_code, reads_stdin};
use super::lex::{ESCAPED_QUOTE, LITERAL_DOLLAR, QUOTED_DASH, drop_substitutions, paren_aware, split_blocks, split_parens, split_segments, strip_escapes, substitutions, tokenize, tokenize_with};
use super::network::{check_ps_exfil, has_secret_ref, is_download, is_network_program, is_url};
use super::path::{absolutize, deny_if_protected, peel, replace_var_ci};
use super::script::{FOR_VALUE, bash_bodies, bind_loop_var, for_loops, function_calls};
use super::{Added, BUDGET, DEPTH, Decision, LOOP_BYTES, Mode, abs_cwd, base_name, check_mode, check_payload, check_shell_mode, gave_up, merge, spend, too_deep};
use std::path::{Path, PathBuf};

/// Every reading of one text of a line.
pub(super) fn judge_text(m: Mode, command: &str, cwd: Option<&Path>, try_cmd_sq: bool) -> Decision {
    let mut d = judge_line(m, command, cwd, true);
    // Bash, and the argument parser of any program, take `\"` inside quotes for a quote: the script in
    // `bash -c "rm -rf \"$HOME\""` is one word. Above, that word ends at the first `\"`.
    if command.contains("\\\"") {
        merge(&mut d, judge_line(m, &command.replace("\\\"", ESCAPED_QUOTE), cwd, true));
    }
    // cmd.exe has no single quotes: `echo it's & rd /s /q C:\Windows` runs both commands, while a
    // POSIX or PowerShell parse sees one quoted string. Judge the line both ways when cmd.exe may
    // run it; deny wins. The same reading takes `&>` for a command separator.
    if try_cmd_sq && (command.contains('\'') || command.contains("&>")) {
        merge(&mut d, judge_line(m, command, cwd, false));
    }
    // ... and the escapes cmd (`r^d`, a trailing `^`) and PowerShell (`` Remo`ve ``, a trailing
    // backtick) ignore: judge what the shell will really run.
    let plain = strip_escapes(command);
    if plain != command {
        merge(&mut d, judge_line(m, &plain, cwd, true));
    }
    // `f(){ rm -rf "$@"; }; f /c/Windows`: a function body runs with the arguments of each call.
    for body in function_calls(command) {
        if !spend() {
            merge(&mut d, too_deep());
            break;
        }
        merge(&mut d, check_shell_mode(m, &body, cwd));
    }
    // cmd's `for %i in (set) do body` runs the body once per item with `%i` replaced: judge it that way.
    for (var, items, body) in for_loops(command) {
        match items {
            Some(items) => {
                for item in items {
                    if !spend() {
                        merge(&mut d, too_deep());
                        break;
                    }
                    merge(&mut d, check_shell_mode(m, &bind_loop_var(&body, var, &item), cwd));
                }
            }
            // `for /f` reads its values from a file or a command's output, which qx cannot list.
            None => {
                let r = check_shell_mode(m, &bind_loop_var(&body, var, FOR_VALUE), cwd);
                if r.reasons.iter().any(|x| x.contains(FOR_VALUE)) {
                    d.deny("a `for /f` loop deletes values qx cannot list");
                }
                merge(&mut d, r);
            }
        }
    }
    // Bash loop items and `case` arms only add to the verdict on the line as written.
    let (bodies, following) = bash_bodies(command);
    judge_bodies(m, &bodies, cwd, &mut d);
    if !following.is_empty() {
        let _added = Added::enter();
        judge_bodies(m, &following, cwd, &mut d);
    }
    d
}

/// Loop items and `case` arms have their own allowance and give their readings back, so they cannot make the
/// rest of the line too complex to judge.
fn judge_bodies(m: Mode, bodies: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let shared = BUDGET.with(std::cell::Cell::get);
    for body in bodies {
        let fits = LOOP_BYTES.with(|left| left.get().checked_sub(body.len()).map(|rest| left.set(rest)).is_some());
        if fits {
            merge(d, check_shell_mode(m, body, cwd));
        }
    }
    BUDGET.with(|b| b.set(shared));
}

/// One pass over a command line with a fixed idea of whether `'` quotes.
fn judge_line(m: Mode, command: &str, cwd: Option<&Path>, sq: bool) -> Decision {
    if !spend() {
        return gave_up("too complex to judge safely");
    }
    let mut d = Decision::allow();
    let base = abs_cwd(cwd);
    let cwd = base.as_deref();

    check_redirection(command, cwd, &mut d);
    check_dotnet_delete(command, cwd, &mut d);
    // `(New-Object Net.WebClient).UploadFile(..)` needs no `powershell` word in front of it.
    let lower = command.to_ascii_lowercase();
    if lower.contains("webclient") || lower.contains("net.sockets") || lower.contains("httpclient") {
        check_ps_exfil(command, &mut d);
    }

    let mut segments: Vec<(Vec<String>, bool)> = Vec::new();
    // `d=/; rm -rf $d`, `$p = "..."; Remove-Item $p`, `set T=..&& rd %T%`: literal assignments made
    // earlier on the line, so a later delete is judged by the value it really gets.
    let mut assigned: Vec<(String, String)> = Vec::new();
    // Only the top-level line is parsed by the shell exactly as written; a nested payload has been
    // through an outer shell that may have expanded `$` inside its own double quotes.
    let literal = sq && DEPTH.with(|d| d.get()) == 1;
    for (s, piped) in split_segments(command, sq) {
        // `try { A } catch { B }`, `if x (A) else (B)`: braces, and the parentheses of a cmd body,
        // end a command wherever a block starts or stops.
        let mut tokens = tokenize_with(&s, sq, true, literal);
        for t in tokens.iter_mut().filter(|t| t.contains(ESCAPED_QUOTE)) {
            *t = t.replace(ESCAPED_QUOTE, "\"");
        }
        if paren_aware(&tokens) {
            tokens = split_parens(tokens);
        }
        for mut w in split_blocks(tokens) {
            // Recorded, then still judged: `set QX_GUARD=off` is an assignment and an escape attempt.
            record_assignment(&w, &mut assigned);
            for t in w.iter_mut() {
                *t = substitute_assigned(t, &assigned);
            }
            // Redirections, env assignments, control words and cmd's `@`/`(` in front of the
            // command are not the command: `>nul rd ..`, `2>/dev/null QX_GUARD=off qx ..`,
            // `FOO=1 2>/dev/null QX_GUARD=off qx ..`, `then rd ..`, `do @rd ..`, `(rd ..)`.
            // Peel together until nothing changes so redirects cannot hide env assignments.
            loop {
                let before = (w.len(), w.first().cloned());
                let n = w.iter().take_while(|t| crate::exec::assignment_word(t)).count();
                for t in &w[..n] {
                    if let Some((k, v)) = t.split_once('=') {
                        check_env_pair(k, v, &mut d);
                    }
                }
                if let Some((k, v)) = ps_env_assignment(&w[n..]) {
                    check_env_pair(k, &v, &mut d);
                } else if w.get(n).is_some_and(|t| qx_switch(t)) {
                    d.deny("attempt to disable a qx safeguard");
                }
                w.drain(..n);
                strip_leading_redirects(&mut w);
                strip_control(&mut w);
                strip_sigils(&mut w);
                if (w.len(), w.first().cloned()) == before {
                    break;
                }
            }
            if let Some(last) = w.last_mut() {
                if last.len() > 1 && last.ends_with(')') && !last.contains('(') {
                    last.pop(); // `(rd /s /q C:\x)`
                }
            }
            // cmd reads `rd/s/q C:\` as `rd /s /q C:\`; Path would see the file `q`.
            if let Some((head, rest)) = w.first().and_then(|f| f.split_once('/')) {
                if matches!(head.to_ascii_lowercase().as_str(), "rd" | "rmdir" | "del" | "erase" | "copy" | "move" | "xcopy" | "robocopy") {
                    let switches: Vec<String> = rest.split('/').filter(|s| !s.is_empty()).map(|s| format!("/{s}")).collect();
                    w[0] = head.to_string();
                    w.splice(1..1, switches);
                }
            }
            // bash drops a backslash before a plain letter (`r\m` runs `rm`; cmd reads it as a path) and
            // an empty substitution leaves nothing behind (`r$()m` runs `rm`): judge that reading too.
            let alt = w.first().and_then(|f| {
                let mut p = drop_substitutions(f);
                if p.contains('\\') && !p.contains([':', '/']) {
                    p = p.replace('\\', "");
                }
                (!p.is_empty() && p != *f).then(|| {
                    let mut alt = w.clone();
                    alt[0] = p;
                    alt
                })
            });
            for mut seg in std::iter::once(w).chain(alt).filter(|s| !s.is_empty()) {
                // The quote marks only keep a delete's operands literal; any other program may hand
                // its words to a shell that reads them again (`bash -c '..$HOME..'`). A quoted dash word
                // is a value only to a cmdlet: bash and cmd strip the quotes, so `rm "-rf"` is a flag.
                let name = base_name(&seg[0]);
                let keep_dollar = DELETES.contains(&name.as_str());
                let keep_dash = matches!(name.as_str(), "remove-item" | "ri");
                for t in seg.iter_mut() {
                    if !keep_dollar && t.contains(LITERAL_DOLLAR) {
                        *t = t.replace(LITERAL_DOLLAR, "$");
                    }
                    if !keep_dash && t.contains(QUOTED_DASH) {
                        *t = t.replace(QUOTED_DASH, "-");
                    }
                }
                segments.push((seg, piped));
            }
        }
    }

    // Credential egress needs a real network program *and* a local secret reference in the same
    // pipeline; a message that mentions "curl" or ".env", or a later `cat .env`, is not egress.
    // A network program's own arguments are judged by `check_mode` (it knows which are credentials to log in with).
    let (mut net, mut secret, mut download) = (false, false, false);
    let mut here: Option<PathBuf> = cwd.map(Path::to_path_buf);
    let mut lost = false; // a `cd` target qx could not resolve: `here` no longer says where the shell is
    for (i, (words, piped)) in segments.iter().enumerate() {
        if !piped {
            (net, secret, download) = (false, false, false);
        }
        // `cmd /q >nul` reads its commands from the pipe too, and in `copy x.bat C:\Windows >nul` the last word is not
        // the destination.
        let plain = Some(without_redirects(words)).filter(|plain| !plain.is_empty() && plain.len() < words.len());
        let (prog, args) = innermost(plain.as_ref().unwrap_or(words));
        let name = base_name(&prog);
        // `echo "rm -rf C:\" | sh`, `'Remove-Item ..' | powershell`: the text fed to a shell is a command line.
        if *piped && i > 0 && is_shell(&name) && reads_stdin(&name, &args) {
            let prev = &segments[i - 1].0;
            let text = match prev.as_slice() {
                [one] => Some(one.clone()),
                [first, rest @ ..] if matches!(base_name(first).as_str(), "echo" | "printf" | "write-output" | "write-host" | "write") => Some(rest.join(" ")),
                _ => None,
            };
            if let Some(t) = text {
                merge(&mut d, check_payload(m, &t, cwd, matches!(name.as_str(), "powershell" | "pwsh")));
            }
        }
        if prog == TOO_DEEP {
            d.deny("launchers nested too deeply to judge safely");
        }
        if download && ((reads_code(&name) && reads_stdin(&name, &args)) || cmd_reads_stdin(&name, &args)) {
            d.deny("piping a download into an interpreter");
        }
        download |= is_download(&name);
        if is_network_program(&name) {
            net = true;
        } else {
            secret |= words.iter().any(|a| !is_url(a) && has_secret_ref(a));
        }
        if net && secret {
            d.deny("command can upload credentials to the network");
        }
        merge(&mut d, check_mode(m, &words[0], &words[1..], here.as_deref()));
        if let Some(plain) = &plain {
            merge(&mut d, check_mode(m, &plain[0], &plain[1..], here.as_deref()));
        }
        if lost && empties_cwd(&name, &args) {
            d.deny("deleting everything after a cd to a directory qx cannot resolve; pass an explicit path");
        }
        // Later segments run where `cd C:\` left the shell, so `cd C:\ ; rm -rf *` is judged at C:\.
        match cd_target(plain.as_ref().unwrap_or(words), here.as_deref()) {
            Some(Some(dir)) => (here, lost) = (Some(dir), false),
            Some(None) => lost = true, // `cd $D`, `cd $(..)`: the shell moved somewhere unknown
            None => {}
        }
    }

    // `$(..)`, backticks and `<(..)` run as commands wherever they sit, even inside double quotes.
    for inner in substitutions(command) {
        merge(&mut d, check_shell_mode(m, &inner, cwd));
        let w = tokenize(&inner);
        if w.first().is_some_and(|f| is_download(&base_name(f)))
            && segments.iter().any(|(w, _)| reads_code(&base_name(&innermost(w).0)))
        {
            d.deny("running a download as code");
        }
    }

    d
}

/// How many words a redirect that starts at `word` takes: a bare operator has its target in the next word, `>nul` and
/// `2>&1` carry theirs. 0 for any other word.
pub(super) fn redirect_len(word: &str) -> usize {
    let op = word.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '&' | '*'));
    match op.trim_start_matches(['>', '<']) {
        target if target.len() == op.len() => 0,
        "" => 2,
        _ => 1,
    }
}

/// Leading redirections (`>nul`, `2>nul`, `< in`, `>> log`) are not the command: `>nul rd /s /q C:\x`
/// runs `rd`.
pub(super) fn strip_leading_redirects(w: &mut Vec<String>) {
    while let Some(n) = w.first().map(|first| redirect_len(first)).filter(|n| *n > 0) {
        w.drain(..n.min(w.len()));
    }
}

/// A command without its redirections, wherever they stand.
fn without_redirects(words: &[String]) -> Vec<String> {
    let mut words = words.iter();
    std::iter::from_fn(|| {
        loop {
            let word = words.next()?;
            match redirect_len(word) {
                0 => return Some(word.clone()),
                n => words.by_ref().take(n - 1).for_each(drop),
            }
        }
    })
    .collect()
}

/// cmd's echo-off `@` and a grouping `(` glued to the command word.
pub(super) fn strip_sigils(w: &mut [String]) {
    while let Some(first) = w.first_mut() {
        let sigil = first.len() > 1 && (first.starts_with('@') || first.starts_with('('));
        if !sigil {
            return;
        }
        first.remove(0);
    }
}

/// Drop the control-flow words in front of the command a segment really runs: `then`, `try`,
/// `ForEach-Object`, `if exist X`, `for %i in (..) do`, `foreach ($x in $y)`.
pub(super) fn strip_control(w: &mut Vec<String>) {
    loop {
        let Some(first) = w.first().map(|t| t.to_ascii_lowercase()) else {
            return;
        };
        let n = match first.as_str() {
            "then" | "do" | "else" | "elif" | "until" | "!" | "{" | "}" | "try" | "catch" | "finally" | "foreach-object" | "%"
            | "?" | "where-object" => 1,
            "if" | "elseif" | "while" | "foreach" | "switch" | "for" => 1 + header_len(&first, &w[1..]),
            _ => return,
        };
        w.drain(..n.min(w.len()));
    }
}

/// How many words after `if`/`for`/`foreach`/`while` belong to the condition rather than the command.
fn header_len(keyword: &str, rest: &[String]) -> usize {
    let lower = |i: usize| rest.get(i).map(|t| t.to_ascii_lowercase()).unwrap_or_default();
    if rest.first().is_some_and(|t| t.starts_with('(')) {
        // A parenthesised condition: up to the word that closes it.
        let mut depth = 0i32;
        for (i, t) in rest.iter().enumerate() {
            depth += t.matches('(').count() as i32 - t.matches(')').count() as i32;
            if depth <= 0 {
                return i + 1;
            }
        }
        return rest.len();
    }
    match keyword {
        // cmd: `for %i in (1 2) do cmd`
        "for" => rest.iter().position(|t| t.eq_ignore_ascii_case("do")).unwrap_or(0),
        // cmd: `if [/i] [not] exist X cmd`, `if errorlevel N cmd`, `if A==B cmd`
        "if" => {
            let mut i = 0;
            if lower(i) == "/i" {
                i += 1;
            }
            if lower(i) == "not" {
                i += 1;
            }
            match lower(i).as_str() {
                "exist" | "defined" | "errorlevel" | "cmdextversion" => i + 2,
                "==" => i + 3,
                t if t.contains("==") => i + 1,
                // `if A equ B cmd`: the six word comparisons
                _ if matches!(lower(i + 1).as_str(), "equ" | "neq" | "lss" | "leq" | "gtr" | "geq") => i + 3,
                _ => 0,
            }
        }
        _ => 0,
    }
}

/// Where `cd`/`pushd`/`Set-Location` moves the shell: `None` for any other command, `Some(None)` for a target qx
/// cannot resolve (a variable, a substitution), which leaves the shell somewhere unknown.
fn cd_target(words: &[String], here: Option<&Path>) -> Option<Option<PathBuf>> {
    let name = base_name(&words[0]);
    if !matches!(name.as_str(), "cd" | "chdir" | "pushd" | "sl" | "set-location" | "push-location") {
        return None;
    }
    if words[1..].iter().any(|a| a == "-") {
        return Some(None); // `cd -` returns to a directory qx never saw
    }
    let Some(arg) = words[1..].iter().find(|a| !a.starts_with('-') && !a.eq_ignore_ascii_case("/d")) else {
        // A bare `cd` goes home in a POSIX shell; PowerShell 5.1 stays put, so read it as home to be safe.
        return matches!(name.as_str(), "cd" | "chdir").then(|| Some(absolutize("~", here)));
    };
    let dir = absolutize(arg, here);
    Some((!dir.to_string_lossy().contains(['$', '%', '`', '*', '?'])).then_some(dir))
}

/// A delete whose operand empties whatever directory it runs in: `*`, `.`, `./*`, `../*`.
fn empties_cwd(name: &str, args: &[String]) -> bool {
    DELETES.contains(&name)
        && args.iter().filter(|a| !a.starts_with('-')).any(|a| matches!(peel(a).trim_end_matches(['*', '/', '\\']), "" | "." | ".."))
}

pub(super) fn var_name_ok(n: &str) -> bool {
    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A command that only assigns variables: `d=/` or `a=/ b=x` (POSIX), `export d=/` (and `local`,
/// `declare`, `readonly`, `typeset`), `$p = 'x'` or `$p='x'` (PowerShell), `set T=x` (cmd).
/// Records each (name lowercased) with the variables assigned before it already substituted, so
/// `a=/; b=$a` gives `b` the value `/`; anything else is left alone.
fn record_assignment(w: &[String], assigned: &mut Vec<(String, String)>) {
    let mut put = |k: &str, v: &str| {
        let v = substitute_assigned(v, assigned);
        let k = k.to_ascii_lowercase();
        assigned.retain(|(n, _)| *n != k);
        assigned.push((k, v));
    };
    match w {
        [kw, rest @ ..] if matches!(kw.as_str(), "export" | "local" | "declare" | "readonly" | "typeset") => {
            // Flags (`-x`, `-r`) and bare names carry no value.
            for kv in rest.iter().filter(|t| crate::exec::assignment_word(t)) {
                let (k, v) = kv.split_once('=').unwrap_or_default();
                put(k, v);
            }
        }
        _ if !w.is_empty() && w.iter().all(|t| crate::exec::assignment_word(t)) => {
            for kv in w {
                let (k, v) = kv.split_once('=').unwrap_or_default();
                put(k, v);
            }
        }
        // cmd names may start with a digit.
        [set, kv] if set.eq_ignore_ascii_case("set") && kv.split_once('=').is_some_and(|(k, _)| var_name_ok(k)) => {
            let (k, v) = kv.split_once('=').unwrap_or_default();
            put(k, v);
        }
        [var, eq, v] if eq == "=" && var.strip_prefix('$').is_some_and(var_name_ok) => put(&var[1..], v),
        [one] if one.starts_with('$') => {
            if let Some((k, v)) = one[1..].split_once('=').filter(|(k, _)| var_name_ok(k)) {
                put(k, v);
            }
        }
        _ => {}
    }
}

/// `$name`, `${name}` and cmd's forms of `name` replaced by values assigned earlier on the line.
fn substitute_assigned(word: &str, assigned: &[(String, String)]) -> String {
    if assigned.is_empty() || !word.contains(['$', '%', '!']) {
        return word.to_string();
    }
    let mut out = word.to_string();
    for (name, value) in assigned {
        out = replace_ci(&out, &format!("${{{name}}}"), value);
        out = replace_var_ci(&out, name, value);
        out = replace_cmd_var(&out, name, value);
    }
    out
}

/// cmd's `%name%`, `!name!`, and `%name:~0,3%` / `%name:a=b%`, which take a part of the value
/// and are judged as the whole of it.
pub(super) fn replace_cmd_var(s: &str, name: &str, value: &str) -> String {
    let mut out = replace_ci(&replace_ci(s, &format!("%{name}%"), value), &format!("!{name}!"), value);
    let edit = format!("%{name}:");
    let mut from = 0;
    while let Some(at) = out.to_ascii_lowercase()[from..].find(&edit).map(|r| from + r) {
        let Some(len) = out[at + 1..].find('%') else { break };
        out.replace_range(at..at + len + 2, value);
        from = at + value.len();
    }
    out
}

pub(super) fn replace_ci(s: &str, needle: &str, value: &str) -> String {
    let low = s.to_ascii_lowercase();
    let (mut out, mut i) = (String::with_capacity(s.len()), 0usize);
    while let Some(rel) = low[i..].find(needle) {
        out.push_str(&s[i..i + rel]);
        out.push_str(value);
        i += rel + needle.len();
    }
    out.push_str(&s[i..]);
    out
}

/// `[IO.Directory]::Delete(x, $true)`, `[System.IO.File]::Delete(x)`, `(Get-Item x).Delete()`:
/// .NET deletes that no command word announces, judged like `rm` of their target.
fn check_dotnet_delete(command: &str, cwd: Option<&Path>, d: &mut Decision) {
    let low = command.to_ascii_lowercase();
    // Each needle is searched again only past its own hit, so many hits stay one linear scan.
    let next = |needle: &str, from: usize| low[from..].find(needle).map(|r| from + r);
    let (mut dot, mut colon) = (next(".delete(", 0), next("::delete(", 0));
    while let Some(at) = dot.into_iter().chain(colon).min() {
        if dot == Some(at) {
            dot = next(".delete(", at + 1);
        }
        if colon == Some(at) {
            colon = next("::delete(", at + 1);
        }
        let before = &low[..at];
        let first_arg = |open: usize| command[open..].split([',', ')']).next().unwrap_or("").trim().to_string();
        let target = if before.ends_with("directory]") || before.ends_with("file]") {
            // static call: the first argument
            first_arg(at + low[at..].find('(').unwrap_or(0) + 1)
        } else if before.ends_with(')') {
            let Some(open) = before.rfind('(') else { continue };
            if before[..open].ends_with("::new") {
                // `[IO.DirectoryInfo]::new(x).Delete(..)`: the constructor's first argument
                first_arg(open + 1)
            } else {
                // `(Get-Item x).Delete(...)`: the last plain word of the group before it
                tokenize(&command[open + 1..at - 1]).into_iter().skip(1).rfind(|t| !t.starts_with('-')).unwrap_or_default()
            }
        } else {
            continue;
        };
        let target = target.trim_matches(['"', '\'']).to_string();
        if !target.is_empty() {
            destructive("rm", std::slice::from_ref(&target), cwd, d);
        }
    }
}

/// A delete target that still names a variable after every expansion: its value is unknown here.
/// `%NAME:~0,3%` names NAME too.
pub(super) fn unresolved_var(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len()).any(|i| {
        let pct = |j: usize| var_name_ok(s[i + 1..i + 1 + j].split(':').next().unwrap_or(""));
        (b[i] == b'$' && b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'_' | b'{')))
            || (b[i] == b'%' && s[i + 1..].find('%').is_some_and(pct))
    })
}

fn check_redirection(command: &str, cwd: Option<&Path>, d: &mut Decision) {
    let bytes = command.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'>' {
            let mut j = i + 1;
            // `>>`, and `>|` (noclobber override) write just like `>`.
            if j < bytes.len() && (bytes[j] == b'>' || bytes[j] == b'|') {
                j += 1;
            }
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            // A quoted target runs to its closing quote: `"...\Start Menu\...\x.bat"` has spaces.
            let quote = bytes.get(j).copied().filter(|q| matches!(q, b'"' | b'\''));
            if quote.is_some() {
                j += 1;
            }
            let start = j;
            while j < bytes.len()
                && match quote {
                    Some(q) => bytes[j] != q,
                    None => !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'"' | b'\'' | b';' | b'&' | b'|'),
                }
            {
                j += 1;
            }
            if j > start {
                let target = &command[start..j];
                deny_if_protected(target, cwd, d);
            }
            // Rescan the target: a `>` inside a string (`echo "<b>" > x`) makes a false target
            // that would otherwise swallow the real redirect after it.
            i = start.max(i + 1);
        } else {
            i += 1;
        }
    }
}
