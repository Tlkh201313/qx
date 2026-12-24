//! Code inside a command: SQL, and the inline scripts of Python, Node and others.

use super::launch::{inline_code, line_runs_stdin, runs_stdin};
use super::network::has_secret_ref;
use super::path::{absolutize, is_drive_root, protected};
use super::{Call, Decision, Mode, check_mode, check_payload, merge};
use std::path::Path;
use std::sync::OnceLock;

pub(super) fn check_sql(text: &str, d: &mut Decision) {
    let u = text.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    if u.contains("DROP TABLE") || u.contains("DROP DATABASE") || u.contains("DROP SCHEMA") {
        d.deny("SQL DROP is irreversible");
    }
    if u.contains("TRUNCATE ") {
        d.deny("SQL TRUNCATE deletes every row");
    }
    // One statement at a time: a WHERE in another statement protects nothing.
    for s in u.split(';') {
        let s = format!(" {} ", s.trim());
        if s.contains(" DELETE FROM ") && !s.contains(" WHERE ") {
            d.deny("DELETE without WHERE deletes every row");
        }
        // `UPDATE t SET ..`, not `SELECT .. FOR UPDATE` or an upsert's `ON CONFLICT .. DO UPDATE SET`.
        let update = s.match_indices(" UPDATE ").any(|(p, _)| !s[..p].ends_with(" DO") && !s[..p].ends_with(" KEY"));
        if update && s.contains(" SET ") && !s.contains(" WHERE ") {
            d.deny("UPDATE without WHERE rewrites every row");
        }
    }
}

/// Whether `check_sql` finds nothing in the literals of the call that starts `rest`; a template literal is one too.
pub(super) fn harmless_sql(rest: &str) -> bool {
    let mut d = Decision::allow();
    check_sql(&call_literals(&rest.replace('`', "'")).unwrap_or_default().join(" "), &mut d);
    // Read as `'..'` above, a template literal ends at an apostrophe in an SQL comment: check all of its text too.
    if let Some((_, template)) = rest.split_once('`').filter(|(ahead, _)| !ahead.contains([';', ')'])) {
        check_sql(template.split('`').next().unwrap_or_default(), &mut d);
    }
    d.reasons.is_empty()
}

pub(super) fn check_code(m: Mode, text: &str, cwd: Option<&Path>, d: &mut Decision) {
    let l = text.to_ascii_lowercase();
    let network = l.contains("fetch(")
        || l.contains("requests.")
        || l.contains("urllib")
        || l.contains("http.client")
        || l.contains("socket")
        || l.contains("invoke-restmethod")
        || l.contains("invoke-webrequest");
    if network && has_secret_ref(&l) {
        d.deny("inline code can upload credentials to the network");
    }
    // A call that runs a command line is judged as that line; a call that deletes, by the path it is given.
    const SPAWN: &[&str] = &[
        "system", "subprocess", "child_process", "execsync", "exec", "popen", "spawn", "posix_spawn", "shell_exec", "passthru",
    ];
    const DELETE: &[&str] = &["rmtree", "rmsync", "rmdirsync", "unlink", "rm_rf", "rm_r", "rmdir", "os.remove", "remove_dir_all", "rimraf"];
    let (mut spawn, mut deletes) = (false, l.contains("rm -rf") || l.contains("del /f"));
    let written_out = written_out_calls(m, text, cwd, d);
    let mut handles = std::collections::HashMap::new();
    // The name that `exec` is called on, when it is a plain one.
    let mut on_database = |i: usize| {
        let Some(owner) = text[..i].strip_suffix('.') else { return false };
        let before = owner.trim_end_matches(is_name_char);
        let name = &owner[before.len()..];
        !name.is_empty() && !before.ends_with('.') && *handles.entry(name).or_insert_with(|| is_database(text, name))
    };
    for (marks, runs) in [(SPAWN, true), (DELETE, false)] {
        for mk in marks {
            for (i, _) in l.match_indices(mk) {
                // A spawn call starts a word: `filesystem`, `ctx_execute` and `cursor.execute(` name no
                // process. Delete marks keep matching anywhere; they guard protected paths.
                if runs
                    && (l[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                        || (*mk == "exec" && l[i + mk.len()..].starts_with("ut")))
                {
                    continue;
                }
                let Some(lits) = call_literals(&text[i + mk.len()..]) else { continue };
                if runs {
                    // `exec_module` loads a Python file; `db.exec(sql)` runs SQL, unless the SQL written there destroys data.
                    let rest = &text[i + mk.len()..];
                    let no_process = *mk == "exec" && (l[i + mk.len()..].starts_with("_module(") || (on_database(i) && harmless_sql(rest)));
                    spawn |= !no_process && !written_out.iter().any(|call| call.contains(&i));
                    if !lits.is_empty() {
                        merge(d, check_payload(m, &lits.join(" "), cwd, false));
                    }
                    continue;
                }
                deletes = true;
                let Some(raw) = lits.first().map(String::as_str) else { continue };
                if raw == "/" || raw == "\\" || is_drive_root(raw) {
                    d.deny("inline code deletes a filesystem root");
                } else if let Some(r) = protected(&absolutize(raw, cwd), cwd) {
                    d.deny(format!("inline code deletes {r}: {raw}"));
                }
            }
        }
    }
    if deletes {
        d.warn("inline code performs recursive deletion");
    } else if spawn {
        d.warn("inline code spawns a subprocess");
    }
}

/// Python calls whose text is the whole command: `subprocess.run(['git', 'status'], text=True)`, `os.system('dir')`.
/// Each is judged as that command, so it needs no warning of its own. The pattern takes literals and options that
/// cannot change what runs, and nothing else: a name, an f-string, `+`, `if`, `env=` or `input=` does not match,
/// and that call is warned about as before. Neither does a literal with a character that Python, a shell or `xargs`
/// may replace (`\`, `$`, a backtick, `%`, `!`, `^`, `{`, `}`): what is judged has to be the text that runs. A call
/// that starts a shell or interpreter reading stdin is judged and still warned about, and so is every call in code
/// that may give `os` or `subprocess` another name.
pub(super) fn written_out_calls(m: Mode, text: &str, cwd: Option<&Path>, d: &mut Decision) -> Vec<std::ops::Range<usize>> {
    use regex::Regex;
    static CALL: OnceLock<Regex> = OnceLock::new();
    static REBOUND: OnceLock<Regex> = OnceLock::new();
    if !text.contains("subprocess.") && !text.contains("os.") {
        return Vec::new();
    }
    // The folder, the search path or the function itself may be another one by the time of the call, and a function
    // that is passed on (`map(subprocess.run, ..)`) runs what this text does not show.
    let rebound = REBOUND.get_or_init(|| {
        Regex::new(concat!(
            r"chdir|environ|putenv|[gs]etattr|eval\(|__import__|importlib|\bas\s+(?:subprocess|os|sys)\b",
            r"|\b(?:subprocess|os|sys)(?:\.\w+)?\s*=[^=]",
            // `import subprocess as sp`, `from os import system`, `s = subprocess`.
            r"|\b(?:subprocess|os|sys)\s+as\b|\bfrom\s+(?:subprocess|os)\s+import\b",
            r"|=\s*(?:subprocess|os)\s*(?:[;,)\]}#\n]|$)",
            r"|\b(?:subprocess\.[a-z]\w*|os\.(?:system|popen))\b\s*(?:[^\s(]|$)",
        ))
        .unwrap()
    });
    if rebound.is_match(text) {
        return Vec::new();
    }
    let call = CALL.get_or_init(|| {
        let s = r#"r?(?:'[^'\\\n$`%!^{}]*'|"[^"\\\n$`%!^{}]*")"#;
        let option = format!(
            r"(?:capture_output|text|check|universal_newlines)\s*=\s*(?:True|False)|shell\s*=\s*(?:(?P<shell>True)|False)|(?:encoding|errors)\s*=\s*{s}|cwd\s*=\s*(?P<cwd>{s})|timeout\s*=\s*[0-9.]+|(?:stdout|stderr)\s*=\s*subprocess\.[A-Z]+"
        );
        let words = format!(r"(?P<line>{s})|\[\s*(?P<list>(?:sys\.executable|{s})(?:\s*,\s*{s})*)\s*,?\s*\]");
        Regex::new(&format!(r"\b(?:subprocess\.(?:run|call|check_call|check_output|Popen)|os\.(?:system|popen))\(\s*(?:{words})(?:\s*,\s*(?:{option}))*\s*,?\s*\)")).unwrap()
    });
    let literals = |s: &str| call_literals(&format!("({s})")).unwrap_or_default();
    let mut found = Vec::new();
    for c in call.captures_iter(text) {
        let at = c.get(0).unwrap().range();
        // `my.subprocess.run(..)` is somebody else's.
        if text[..at.start].ends_with('.') {
            continue;
        }
        let dir = c.name("cwd").and_then(|s| literals(s.as_str()).pop()).map(|dir| cwd.unwrap_or(Path::new("")).join(dir));
        let cwd = dir.as_deref().or(cwd);
        let list = c.name("list");
        let mut words = literals(list.or(c.name("line")).unwrap().as_str());
        if let Some(list) = list {
            if list.as_str().starts_with("sys.") {
                words.insert(0, "python".to_string());
            }
            merge(d, check_mode(m, &words[0], &words[1..], cwd));
        }
        // One string, or a list with `shell=True`: a shell reads the line.
        let shell = list.is_none() || c.name("shell").is_some();
        if shell {
            merge(d, check_payload(m, &words.join(" "), cwd, false));
        }
        // A shell or an interpreter without a script runs what it is sent, which this text does not show.
        // A list is also read by its words: with `shell=True` the joined line breaks a path with a space apart.
        let sent = (shell && line_runs_stdin(&words.join(" "))) || (list.is_some() && runs_stdin(&words));
        if !sent {
            found.push(at);
        }
    }
    found
}

/// Whether `name` is a SQLite handle all through `text`, so the argument of its `exec` is SQL: the text loads a known
/// SQLite module, makes the handle once with `name = new DatabaseSync(..)`, and otherwise only calls its methods.
pub(super) fn is_database(text: &str, name: &str) -> bool {
    use regex::Regex;
    static MODULE: OnceLock<Regex> = OnceLock::new();
    static MADE: OnceLock<Regex> = OnceLock::new();
    static METHOD: OnceLock<Regex> = OnceLock::new();
    let module = MODULE.get_or_init(|| Regex::new(r#"(?:require\(|import\(|\bfrom)\s*['"](?:node:sqlite|better-sqlite3)['"]"#).unwrap());
    let made = MADE.get_or_init(|| Regex::new(r"^\s*=\s*new\s+(?:\w+\.)*Database(?:Sync)?\s*\((?:[^()]|\([^()]*\))*\)\s*(?:[;,\n]|$)").unwrap());
    let method = METHOD.get_or_init(|| Regex::new(r"^\.\w+\s*\(").unwrap());
    let mut makers = 0;
    for (i, _) in text.match_indices(name) {
        let (left, right) = (&text[..i], &text[i + name.len()..]);
        // `app.db` and `this.db` are other names.
        if left.ends_with(is_name_char) || left.ends_with('.') || right.starts_with(is_name_char) || method.is_match(right) {
            continue;
        }
        if !made.is_match(right) {
            return false;
        }
        makers += 1;
    }
    makers == 1 && module.is_match(text)
}

pub(super) fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$')
}

/// The string literals of the call that starts `rest` (`.run(['rm','-rf','/'])`, `('rm -rf x')`, or
/// perl's paren-less `system 'rm -rf x';`); `None` when no call follows.
pub(super) fn call_literals(rest: &str) -> Option<Vec<String>> {
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.').trim_start();
    let (body, paren) = match rest.strip_prefix('(') {
        Some(b) => (b, true),
        None if rest.starts_with(['\'', '"']) => (rest, false),
        None => return None,
    };
    let (mut depth, mut out, mut chars) = (usize::from(paren), Vec::new(), body.chars());
    while let Some(c) = chars.next() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if paren && depth == 0 {
                    break;
                }
            }
            ';' | '\n' if !paren && depth == 0 => break,
            '\'' | '"' => {
                let mut lit = String::new();
                while let Some(x) = chars.next() {
                    if x == c {
                        break;
                    }
                    if x == '\\' {
                        // `\\` and `\'` are escapes; `C:\Windows` keeps its backslash.
                        match chars.next() {
                            Some(n) if n == c || n == '\\' => lit.push(n),
                            Some(n) => lit.extend(['\\', n]),
                            None => lit.push('\\'),
                        }
                        continue;
                    }
                    lit.push(x);
                }
                out.push(lit);
            }
            _ => {}
        }
    }
    Some(out)
}

pub(super) fn code_rules(call: &Call, d: &mut Decision) {
    let Call { m, name, args, cwd } = *call;
    match name {
        "psql" | "mysql" | "mariadb" | "sqlite3" | "sqlcmd" => check_sql(&args.join(" "), d),
        "python" | "python3" | "py" | "node" | "perl" | "ruby" | "php" => {
            if let Some(code) = inline_code(name, args) {
                check_code(m, &code, cwd, d);
            }
        }
        _ => {}
    }
}
