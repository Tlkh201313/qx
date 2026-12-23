//! Codex's `~/.codex/config.toml` and Grok's `~/.grok/config.toml`: a line-based block editor.
//!
//! TOML has no stable round-trip crate in this project's dependency budget
//! (`serde_json` only), so the qx tables are treated as text: every table in the
//! `[mcp_servers.qx]` namespace is found wherever it sits, its env keys are kept and
//! the block is regenerated. A shape we do not recognise is refused with a
//! paste-ready snippet rather than rewritten.

use super::{Action, Edit};
use std::path::Path;

/// What differs between the clients that keep their servers in this shape.
pub struct Owner {
    /// The `QX_CLIENT` value.
    client: &'static str,
    /// Keys a fresh entry gets; one the user set stays.
    defaults: &'static [(&'static str, u32)],
}

pub const CODEX: Owner = Owner { client: "codex", defaults: &[("startup_timeout_sec", 20), ("tool_timeout_sec", 600)] };
/// Grok's own limits (30 s to start, 6000 s per call) already fit qx.
pub const GROK: Owner = Owner { client: "grok", defaults: &[] };

/// `[mcp_servers.qx]`, `[mcp_servers."qx"]` and any subtable of either.
fn is_qx_header(trimmed: &str) -> bool {
    trimmed == "[mcp_servers.qx]"
        || trimmed == "[mcp_servers.\"qx\"]"
        || trimmed.starts_with("[mcp_servers.qx.")
        || trimmed.starts_with("[mcp_servers.\"qx\".")
}

fn is_env_header(trimmed: &str) -> bool {
    matches!(trimmed, "[mcp_servers.qx.env]" | "[mcp_servers.\"qx\".env]")
}

/// A header as TOML reads it: no trailing comment, no spaces (`[ mcp_servers . qx ] # note`).
fn norm_header(line: &str) -> String {
    // `'qx'` and `"qx"` are the same key; spaces inside a quoted key are part of it.
    let mut quote = None;
    let mut out = String::new();
    for c in strip_comment(line).chars() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, _) if c.is_whitespace() => continue,
            _ => {}
        }
        out.push(if c == '\'' && quote != Some('"') { '"' } else { c });
    }
    out
}

/// Which lines sit inside a multi-line string (`"""` or `\'\'\'`): their text is a value, not TOML.
/// shortcut: a backslash-escaped `"""` inside a basic string closes it here; rare, upgrade with a real parser.
fn multiline_mask(lines: &[&str]) -> Vec<bool> {
    let mut open: Option<&'static str> = None;
    lines
        .iter()
        .map(|line| {
            let inside = open.is_some();
            let mut rest = *line;
            loop {
                match open {
                    Some(delim) => match rest.find(delim) {
                        Some(i) => {
                            rest = &rest[i + 3..];
                            open = None;
                        }
                        None => break,
                    },
                    None => match multiline_open(rest) {
                        Some((i, delim)) => {
                            rest = &rest[i + 3..];
                            open = Some(delim);
                        }
                        None => break,
                    },
                }
            }
            inside
        })
        .collect()
}

/// Where a multi-line string opens on this line, outside comments and one-line strings.
fn multiline_open(line: &str) -> Option<(usize, &'static str)> {
    let b = line.as_bytes();
    let (mut basic, mut literal) = (false, false);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'#' if !basic && !literal => return None,
            b'\\' if basic => i += 1,
            _ if !basic && !literal && b[i..].starts_with(b"\"\"\"") => return Some((i, "\"\"\"")),
            _ if !basic && !literal && b[i..].starts_with(b"\'\'\'") => return Some((i, "\'\'\'")),
            b'"' if !literal => basic = !basic,
            b'\'' if !basic => literal = !literal,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Every run of lines belonging to a qx table, in file order.
fn qx_tables(lines: &[&str]) -> Vec<(usize, usize)> {
    let mask = multiline_mask(lines);
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !mask[i] && is_qx_header(&norm_header(lines[i])) {
            let mut end = i + 1;
            while end < lines.len() && (mask[end] || !lines[end].trim().starts_with('[')) {
                end += 1;
            }
            // Trailing blank and comment lines introduce the next table: they are not ours,
            // unless that next table is another qx table (`[mcp_servers.qx.env]`).
            let next_is_qx = lines.get(end).is_some_and(|l| is_qx_header(&norm_header(l)));
            while !next_is_qx && end > i + 1 && {
                let t = lines[end - 1].trim();
                !mask[end - 1] && (t.is_empty() || t.starts_with('#'))
            } {
                end -= 1;
            }
            out.push((i, end));
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

pub fn edit(owner: &Owner, text: Option<&str>, exe: &Path, a: Action) -> Edit {
    let Some(text) = text else {
        return match a {
            Action::Remove => Edit::Unchanged,
            Action::Install => Edit::Changed(render(owner, exe, &Kept::default(), "\n")),
        };
    };
    // A BOM is not part of the first line: set it aside and put it back on what is written.
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", text),
    };
    match edit_body(owner, body, exe, a) {
        Edit::Changed(out) if !out.is_empty() => Edit::Changed(format!("{bom}{out}")),
        other => other,
    }
}

fn edit_body(owner: &Owner, text: &str, exe: &Path, a: Action) -> Edit {
    if refuses(text, a) {
        return Edit::Refuse(refusal(owner, exe));
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let trailing_newline = text.ends_with('\n');
    let lines: Vec<&str> = text.lines().collect();
    let tables = qx_tables(&lines);
    let first = tables.first().map(|(start, _)| *start);

    if tables.is_empty() {
        if a == Action::Remove {
            return Edit::Unchanged;
        }
        let mut out: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.extend(render(owner, exe, &Kept::default(), eol).lines().map(str::to_string));
        let refs: Vec<&str> = out.iter().map(String::as_str).collect();
        return verdict(join(&refs, eol, true), text);
    }

    // What the user added to the entry lives in those tables, wherever they are.
    let kept = kept(&lines, &tables);
    let mut out: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    // Remove in reverse so earlier ranges keep their offsets.
    for (start, end) in tables.iter().rev() {
        out.drain(*start..*end);
    }
    let at = first.unwrap_or(0).min(out.len());
    match a {
        Action::Remove => {
            // A blank line that used to separate the block from what followed stays one.
            while at + 1 < out.len() && out[at].trim().is_empty() && out[at + 1].trim().is_empty() {
                out.remove(at);
            }
            // Install put one blank line between the block and what is around it: give it back.
            let blank = |i: usize| out.get(i).is_some_and(|l| l.trim().is_empty());
            if at > 0 && blank(at - 1) && (at >= out.len() || blank(at)) {
                out.remove(at - 1);
            } else if at == 0 && blank(0) {
                out.remove(0);
            }
        }
        Action::Install => {
            let block: Vec<String> = render(owner, exe, &kept, eol).lines().map(str::to_string).collect();
            let block_len = block.len();
            let needs_gap = out.get(at).is_some_and(|l| !l.trim().is_empty());
            for (offset, line) in block.into_iter().enumerate() {
                out.insert(at + offset, line);
            }
            if needs_gap {
                out.insert(at + block_len, String::new());
            }
        }
    }
    let refs: Vec<&str> = out.iter().map(String::as_str).collect();
    verdict(join(&refs, eol, trailing_newline), text)
}

/// The `command` of the qx entry, for `qx doctor`.
pub fn command(text: &str) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = text.lines().collect();
    for (start, end) in qx_tables(&lines) {
        if is_env_header(&norm_header(lines[start])) {
            continue;
        }
        if let Some(value) = lines[start..end]
            .iter()
            .find_map(|line| toml_value(line, "command"))
        {
            return Some(value);
        }
    }
    None
}

/// What a rewrite of the qx entry must not lose.
#[derive(Default)]
struct Kept {
    /// The entry's own keys except `command` and `args` (`enabled`, `cwd`, tuned timeouts, ...).
    main: Vec<String>,
    /// `KEY = "value"` lines under any qx env table.
    env: Vec<String>,
    /// Other qx subtables (`[mcp_servers.qx.tools.run]`), verbatim, blank-separated.
    subs: Vec<String>,
}

/// Brackets an `args = [` value opens minus the ones it closes. shortcut: brackets inside strings
/// are counted too; fine for `args`, which holds plain words.
fn open_brackets(value: &str) -> i32 {
    strip_comment(value).chars().map(|c| match c { '[' => 1, ']' => -1, _ => 0 }).sum()
}

fn kept(lines: &[&str], tables: &[(usize, usize)]) -> Kept {
    let mut out = Kept::default();
    let mask = multiline_mask(lines);
    for (start, end) in tables {
        let header = norm_header(lines[*start]);
        let body = &lines[start + 1..*end];
        if is_env_header(&header) {
            for (k, line) in body.iter().enumerate() {
                // Lines inside a multi-line value belong to the key that opened it.
                if mask[start + 1 + k] {
                    out.env.push(line.to_string());
                    continue;
                }
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') || !t.contains('=') {
                    continue;
                }
                let key = t.split('=').next().unwrap_or("").trim();
                if key != "QX_CLIENT" {
                    out.env.push(t.to_string());
                }
            }
        } else if matches!(header.as_str(), "[mcp_servers.qx]" | "[mcp_servers.\"qx\"]") {
            let mut open = 0;
            for (k, line) in body.iter().enumerate() {
                // Inside a multi-line string every line, blank or not, is part of the value.
                if mask[start + 1 + k] {
                    out.main.push(line.to_string());
                    continue;
                }
                if open > 0 {
                    open += open_brackets(line);
                    continue;
                }
                if line.trim().is_empty() {
                    continue;
                }
                match line.split_once('=').map(|(k, v)| (k.trim(), v)) {
                    Some(("command", _)) => {}
                    Some(("args", v)) => open = open_brackets(v).max(0),
                    _ => out.main.push(line.to_string()),
                }
            }
        } else {
            let mut sub: Vec<&str> = lines[*start..*end].to_vec();
            while sub.last().is_some_and(|l| l.trim().is_empty()) {
                sub.pop();
            }
            out.subs.push(String::new());
            out.subs.extend(sub.into_iter().map(str::to_string));
        }
    }
    out
}

fn render(owner: &Owner, exe: &Path, kept: &Kept, eol: &str) -> String {
    let mut lines = vec![
        "[mcp_servers.qx]".to_string(),
        format!("command = {}", toml_path(exe)),
        "args = [\"mcp\"]".to_string(),
    ];
    lines.extend(kept.main.iter().cloned());
    // A timeout the user tuned stays; a fresh entry gets ours.
    for (key, default) in owner.defaults {
        let set = kept.main.iter().any(|l| l.split_once('=').is_some_and(|(k, _)| k.trim() == *key));
        if !set {
            lines.push(format!("{key} = {default}"));
        }
    }
    lines.extend([String::new(), "[mcp_servers.qx.env]".to_string(), format!("QX_CLIENT = \"{}\"", owner.client)]);
    lines.extend(kept.env.iter().cloned());
    lines.extend(kept.subs.iter().cloned());
    lines.join(eol)
}

/// A TOML literal string keeps Windows paths readable; a path with `'` needs escapes.
fn toml_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.contains('\'') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{s}'")
    }
}

fn toml_value(line: &str, key: &str) -> Option<String> {
    let (k, v) = line.split_once('=')?;
    if k.trim() != key {
        return None;
    }
    let v = strip_comment(v).trim();
    if let Some(rest) = v.strip_prefix('\'') {
        return Some(rest.split('\'').next()?.to_string());
    }
    let rest = v.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

pub(crate) fn strip_comment(line: &str) -> &str {
    let mut in_basic = false;
    let mut in_literal = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' if !in_literal => in_basic = !in_basic,
            '\'' if !in_basic => in_literal = !in_literal,
            '#' if !in_basic && !in_literal => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Inline tables and dotted keys hide the entry inside one line: refuse, never guess.
fn refuses(text: &str, action: Action) -> bool {
    let mut in_mcp_servers = false;
    let mut in_qx_table = false;
    let lines: Vec<&str> = text.lines().collect();
    let mask = multiline_mask(&lines);
    for (line, _) in lines.iter().zip(&mask).filter(|(_, inside)| !**inside) {
        let t = strip_comment(line).trim();
        if t.starts_with('[') {
            let header = norm_header(t);
            in_mcp_servers = header == "[mcp_servers]";
            in_qx_table = is_qx_header(&header) && !is_env_header(&header);
            continue;
        }
        // `'qx'` and `"qx"` are the same key.
        let squashed: String = t.chars().filter(|c| !c.is_whitespace()).map(|c| if c == '\'' { '"' } else { c }).collect();
        // An env written inline (`env = { .. }`) or dotted (`env.K = ..`) in the qx table would be
        // regenerated away with the table.
        // Removing the whole table drops nothing the user did not ask to drop.
        if action == Action::Install && in_qx_table && (squashed.starts_with("env=") || squashed.starts_with("env.")) {
            return true;
        }
        // Another server whose name merely starts with `qx` is not ours.
        if squashed.starts_with("mcp_servers={")
            || ["mcp_servers.qx.", "mcp_servers.qx=", "mcp_servers.\"qx\""].iter().any(|p| squashed.starts_with(p))
        {
            return true;
        }
        if in_mcp_servers && ["qx={", "qx.", "\"qx\"=", "\"qx\"."].iter().any(|p| squashed.starts_with(p)) {
            return true;
        }
    }
    false
}

fn refusal(owner: &Owner, exe: &Path) -> String {
    format!(
        "config.toml uses an inline table or dotted key qx will not rewrite. Paste this instead:\n{}",
        render(owner, exe, &Kept::default(), "\n")
    )
}

fn verdict(out: String, original: &str) -> Edit {
    if out == original {
        Edit::Unchanged
    } else {
        Edit::Changed(out)
    }
}

fn join(lines: &[&str], eol: &str, trailing_newline: bool) -> String {
    let mut out = lines.join(eol);
    if trailing_newline && !out.is_empty() {
        out.push_str(eol);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\q\qx.exe";

    fn edit_codex(text: Option<&str>, exe: &Path, a: Action) -> Edit {
        edit(&CODEX, text, exe, a)
    }

    #[test]
    fn grok_gets_its_own_client_key_and_keeps_what_the_user_set() {
        let exe = Path::new(EXE);
        let fresh = changed(edit(&GROK, None, exe, Action::Install));
        assert_eq!(fresh, "[mcp_servers.qx]\ncommand = 'C:\\q\\qx.exe'\nargs = [\"mcp\"]\n\n[mcp_servers.qx.env]\nQX_CLIENT = \"grok\"");
        // The entry as Grok users have it today: a rewrite changes the exe and nothing else.
        let src = "[ui]\ntheme = \"dark\"\n\n[mcp_servers.qx]\ncommand = 'old.exe'\nargs = [\"mcp\"]\nenabled = true\n\n[mcp_servers.qx.env]\nQX_CLIENT = \"grok\"\n\n[mcp_servers.other]\ncommand = 'o'\n";
        let out = changed(edit(&GROK, Some(src), exe, Action::Install));
        assert_eq!(out, src.replace("old.exe", EXE));
        assert!(matches!(edit(&GROK, Some(&out), exe, Action::Install), Edit::Unchanged));
        let removed = changed(edit(&GROK, Some(&out), exe, Action::Remove));
        assert_eq!(removed, "[ui]\ntheme = \"dark\"\n\n[mcp_servers.other]\ncommand = 'o'\n");
        assert_eq!(command(&out).as_deref(), Some(EXE));
    }

    fn changed(edit: Edit) -> String {
        match edit {
            Edit::Changed(text) => text,
            Edit::Refuse(reason) => panic!("refused: {reason}"),
            Edit::Unchanged => panic!("expected a change"),
        }
    }

    fn count(haystack: &str, needle: &str) -> usize {
        haystack.matches(needle).count()
    }

    #[test]
    fn a_quoted_key_with_a_space_is_another_server() {
        let src = "[mcp_servers.\"q x\"]\ncommand = 'other'\n";
        assert!(matches!(edit_codex(Some(src), Path::new(EXE), Action::Remove), Edit::Unchanged));
    }

    #[test]
    fn a_multiline_env_value_is_kept_whole() {
        let src = "[mcp_servers.qx]\ncommand = 'old.exe'\n\n[mcp_servers.qx.env]\nCERT = \"\"\"\nline one\n\n  line two\n\"\"\"\n";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        assert!(out.contains("CERT = \"\"\"\nline one\n\n  line two\n\"\"\""), "{out}");
    }

    #[test]
    fn codex_appends_and_preserves_unrelated_bytes() {
        let src = "# >>> caveman\nmodel = \"x\"\n\n[mcp_servers.caveman]\ncommand = 'c'\n# --- end\n";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        assert!(out.starts_with(src), "{out}");
        assert!(
            out.contains("[mcp_servers.qx]\ncommand = 'C:\\q\\qx.exe'\nargs = [\"mcp\"]\nstartup_timeout_sec = 20\ntool_timeout_sec = 600\n"),
            "{out}"
        );
        assert!(out.contains("[mcp_servers.qx.env]\nQX_CLIENT = \"codex\"\n"), "{out}");
        let again = edit_codex(Some(&out), Path::new(EXE), Action::Install);
        assert!(matches!(again, Edit::Unchanged), "second run rewrote the file:\n{out}");
    }

    #[test]
    fn codex_replaces_its_block_and_keeps_env() {
        let src = "\
model = \"x\"

[mcp_servers.qx]
command = 'old.exe'
args = [\"mcp\"]

[mcp_servers.qx.env]
QX_GUARD = \"safe\"

[profiles.fast]
model = \"y\"
";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        assert!(out.contains("command = 'C:\\q\\qx.exe'"), "{out}");
        assert!(out.contains("QX_GUARD = \"safe\""), "{out}");
        assert!(out.contains("QX_CLIENT = \"codex\""), "{out}");
        assert!(out.contains("[profiles.fast]\nmodel = \"y\""), "{out}");
        assert!(out.starts_with("model = \"x\"\n"), "{out}");
        assert_eq!(count(&out, "[mcp_servers.qx.env]"), 1, "{out}");
        assert!(
            matches!(edit_codex(Some(&out), Path::new(EXE), Action::Install), Edit::Unchanged),
            "second run rewrote the file:\n{out}"
        );
        assert_eq!(command(&out).as_deref(), Some(EXE));
    }

    #[test]
    fn codex_handles_quoted_env_tables_and_env_before_the_block() {
        // Valid TOML the old line scan missed: a quoted header, and the env table first.
        let quoted = "\
[mcp_servers.\"qx\"]
command = 'old'
[mcp_servers.\"qx\".env]
HTTP_PROXY = \"http://proxy\"
";
        let out = changed(edit_codex(Some(quoted), Path::new(EXE), Action::Install));
        assert_eq!(count(&out, ".env]"), 1, "{out}");
        assert!(out.contains("HTTP_PROXY = \"http://proxy\""), "{out}");
        assert!(out.contains("QX_CLIENT = \"codex\""), "{out}");

        let env_first = "\
[mcp_servers.qx.env]
HTTP_PROXY = \"http://proxy\"

[mcp_servers.qx]
command = 'old'

[profiles.fast]
model = \"y\"
";
        let out = changed(edit_codex(Some(env_first), Path::new(EXE), Action::Install));
        assert_eq!(count(&out, "[mcp_servers.qx.env]"), 1, "{out}");
        assert!(out.contains("HTTP_PROXY"), "{out}");
        assert!(out.contains("[profiles.fast]\nmodel = \"y\""), "{out}");
    }

    #[test]
    fn codex_refuses_unknown_shapes() {
        for src in [
            "mcp_servers = { qx = { command = 'x' } }\n",
            "[mcp_servers]\nqx = { command = 'x' }\n",
            "[mcp_servers]\nqx.command = 'x'\n",
            "mcp_servers.qx.command = 'x'\n",
        ] {
            match edit_codex(Some(src), Path::new(EXE), Action::Install) {
                Edit::Refuse(reason) => {
                    assert!(reason.contains("[mcp_servers.qx]"), "{src}: {reason}")
                }
                other => panic!(
                    "{src} was not refused (unchanged: {})",
                    matches!(other, Edit::Unchanged)
                ),
            }
        }
    }

    #[test]
    fn codex_never_silently_drops_an_inline_env() {
        let src = "[mcp_servers.qx]\ncommand = 'old'\nenv = { QX_GUARD = \"safe\" }\n";
        match edit_codex(Some(src), Path::new(EXE), Action::Install) {
            Edit::Refuse(reason) => assert!(reason.contains("[mcp_servers.qx]"), "{reason}"),
            Edit::Changed(out) => assert!(out.contains("QX_GUARD"), "the user's env was dropped:\n{out}"),
            Edit::Unchanged => {}
        }
    }

    #[test]
    fn codex_remove_works_when_install_would_refuse_an_inline_env() {
        let src = "[mcp_servers.qx]\ncommand = 'x'\nenv = { QX_GUARD = \"strict\" }\n\n[profiles.fast]\nmodel = \"y\"\n";
        assert!(matches!(edit_codex(Some(src), Path::new(EXE), Action::Install), Edit::Refuse(_)));
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Remove));
        assert!(!out.contains("mcp_servers.qx"), "{out}");
        assert!(out.contains("[profiles.fast]\nmodel = \"y\""), "{out}");
    }

    #[test]
    fn codex_leaves_the_next_tables_comments_alone() {
        let src = "[mcp_servers.qx]\ncommand = 'x'\n\n# >>> caveman >>>\n[mcp_servers.caveman]\ncommand = 'c'\n";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        assert!(out.contains("# >>> caveman >>>\n[mcp_servers.caveman]\ncommand = 'c'"), "{out}");
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Remove));
        assert!(out.contains("# >>> caveman >>>\n[mcp_servers.caveman]\ncommand = 'c'"), "{out}");
        assert!(!out.contains("mcp_servers.qx"), "{out}");
    }

    #[test]
    fn codex_recognises_a_header_with_a_comment_or_spaces() {
        for src in ["[mcp_servers.qx] # mine\ncommand = 'old'\n", "[ mcp_servers . qx ]\ncommand = 'old'\n"] {
            let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
            assert_eq!(count(&out, "[mcp_servers.qx]"), 1, "{src} -> {out}");
            assert!(!out.contains("command = 'old'"), "{src} -> {out}");
        }
    }

    #[test]
    fn codex_install_keeps_the_users_own_keys_and_subtables() {
        let src = "\
[mcp_servers.qx]
command = 'old.exe'
args = [
  \"mcp\",
]
enabled = false
cwd = 'D:\\work'
tool_timeout_sec = 90

[mcp_servers.qx.tools.run]
approval_mode = \"approve\"

[mcp_servers.qx.env]
QX_GUARD = \"safe\"

[profiles.fast]
model = \"y\"
";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        for keep in ["enabled = false", "cwd = 'D:\\work'", "tool_timeout_sec = 90", "[mcp_servers.qx.tools.run]\napproval_mode = \"approve\"", "QX_GUARD = \"safe\"", "[profiles.fast]\nmodel = \"y\""] {
            assert!(out.contains(keep), "{keep} lost:\n{out}");
        }
        assert!(out.contains("command = 'C:\\q\\qx.exe'\nargs = [\"mcp\"]\n"), "{out}");
        assert!(!out.contains("old.exe") && !out.contains("tool_timeout_sec = 600"), "{out}");
        assert_eq!(count(&out, "args ="), 1, "{out}");
        assert!(
            matches!(edit_codex(Some(&out), Path::new(EXE), Action::Install), Edit::Unchanged),
            "second run rewrote the file:\n{out}"
        );
    }

    #[test]
    fn codex_recognises_a_single_quoted_key() {
        let src = "[mcp_servers.'qx']\ncommand = 'old'\n";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        assert_eq!(count(&out, "[mcp_servers."), 2, "{out}");
        assert!(!out.contains("'old'"), "{out}");
    }

    #[test]
    fn codex_remove() {
        let src = "\
[mcp_servers.qx]
command = 'x'

[mcp_servers.qx.env]
QX_CLIENT = \"codex\"

[profiles.fast]
model = \"y\"
";
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Remove));
        assert!(!out.contains("mcp_servers.qx"), "{out}");
        assert!(out.contains("[profiles.fast]\nmodel = \"y\""), "{out}");
        assert!(matches!(edit_codex(Some(&out), Path::new(EXE), Action::Remove), Edit::Unchanged));
    }

    #[test]
    fn a_bom_before_the_qx_header_does_not_add_a_second_table() {
        let src = "\u{feff}[mcp_servers.qx]\ncommand = 'old'\nargs = [\"mcp\"]\n";
        assert_eq!(command(src).as_deref(), Some("old"));
        let out = changed(edit_codex(Some(src), Path::new(EXE), Action::Install));
        assert!(out.starts_with('\u{feff}'), "the BOM stays: {out:?}");
        assert_eq!(count(&out, "[mcp_servers.qx]\n"), 1, "{out}");
        assert!(out.contains(r"command = 'C:\q\qx.exe'"), "{out}");
        let removed = changed(edit_codex(Some(&out), Path::new(EXE), Action::Remove));
        assert!(!removed.contains("mcp_servers.qx"), "{removed}");
    }

    #[test]
    fn a_qx_header_inside_a_multiline_string_is_text_not_a_table() {
        let exe = Path::new(EXE);
        let src = "[notes]\ntext = \"\"\"\n[mcp_servers.qx]\ncommand = 'inside'\n\"\"\"\nlit = '''\n[mcp_servers.qx.env]\n'''\nafter = 1\n";
        assert_eq!(command(src), None);
        assert!(matches!(edit_codex(Some(src), exe, Action::Remove), Edit::Unchanged));
        let out = changed(edit_codex(Some(src), exe, Action::Install));
        assert!(out.starts_with(src), "the strings keep their bytes: {out}");
        assert_eq!(count(&out, "\n[mcp_servers.qx]\ncommand = 'C:"), 1, "{out}");

        // A string value inside the real qx table (header-like line, blank line) survives a rewrite.
        let src = "[mcp_servers.qx]\ncommand = 'old'\nnote = \"\"\"\n[mcp_servers.other]\n\n\"\"\"\nenabled = false\n";
        let out = changed(edit_codex(Some(src), exe, Action::Install));
        assert!(out.contains("note = \"\"\"\n[mcp_servers.other]\n\n\"\"\"\n"), "{out}");
        assert!(out.contains("enabled = false"), "{out}");
        assert_eq!(count(&out, "[mcp_servers.qx]\n"), 1, "{out}");
    }

    #[test]
    fn another_server_whose_name_starts_with_qx_is_not_refused() {
        let exe = Path::new(EXE);
        let src = "mcp_servers.qxother.command = 'o'\n";
        let out = changed(edit_codex(Some(src), exe, Action::Install));
        assert!(out.starts_with(src), "{out}");
        assert_eq!(count(&out, "[mcp_servers.qx]\n"), 1, "{out}");
        assert!(matches!(edit_codex(Some(src), exe, Action::Remove), Edit::Unchanged));
        // The qx entry itself written as dotted keys or an inline table is still refused.
        for hidden in ["mcp_servers.qx.command = 'o'\n", "mcp_servers.\"qx\" = { command = 'o' }\n", "mcp_servers.qx = {}\n"] {
            assert!(matches!(edit_codex(Some(hidden), exe, Action::Install), Edit::Refuse(_)), "{hidden}");
        }
    }
}
