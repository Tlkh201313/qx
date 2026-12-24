//! Languages: which one a file is in, where its code, strings and comments are, and what it declares.

use super::*;

pub(crate) fn lang_for(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" | "pyi" => Some("python"),
        "go" => Some("go"),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some("c_cpp"),
        "cs" => Some("csharp"),
        "java" => Some("java"),
        "kt" | "kts" => Some("kotlin"),
        "swift" => Some("swift"),
        "ps1" | "psm1" | "psd1" => Some("powershell"),
        "md" | "mdx" => Some("markdown"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "json" => Some("json"),
        _ => None,
    }
}

pub(crate) fn extract_symbols(lang: &str, text: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = text.lines().collect();
    match lang {
        "python" => extract_python(&lines),
        "markdown" => extract_markdown(&lines),
        "toml" => extract_toml(&lines),
        "yaml" => extract_yaml(&lines),
        "json" => extract_json(&lines),
        _ => extract_braced(lang, &lines),
    }
}

/// Resolve a symbol query against a file's outline symbols.
/// Exact name match wins over case-insensitive exact match, which wins over substring match.
/// Returns `(matched_symbols, sample_available_names)` for helpful error hints.
pub(crate) fn resolve_symbol_spans(lang: &str, text: &str, query: &str) -> (Vec<Symbol>, Vec<String>) {
    let all = extract_symbols(lang, text);
    let mut hints: Vec<String> = Vec::new();
    for s in &all {
        if !hints.contains(&s.name) {
            hints.push(s.name.clone());
            if hints.len() >= 8 {
                break;
            }
        }
    }
    let mut picked: Vec<Symbol> = all.iter().filter(|s| s.name == query).cloned().collect();
    if picked.is_empty() {
        picked = all.iter().filter(|s| s.name.eq_ignore_ascii_case(query)).cloned().collect();
    }
    if picked.is_empty() {
        let low = query.to_ascii_lowercase();
        picked = all
            .iter()
            .filter(|s| {
                s.name.to_ascii_lowercase().contains(&low) || s.signature.to_ascii_lowercase().contains(&low)
            })
            .cloned()
            .collect();
    }
    // Drop matches strictly nested inside another matched span so we never duplicate lines.
    let kept: Vec<Symbol> = picked
        .iter()
        .enumerate()
        .filter(|(i, s)| {
            !picked
                .iter()
                .enumerate()
                .any(|(j, o)| j != *i && o.start <= s.start && s.end <= o.end && (o.start < s.start || s.end < o.end))
        })
        .map(|(_, s)| s.clone())
        .collect();
    (kept, hints)
}

pub(super) fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// True when whole-word `needle` occurs in the code segment `line[start..end]`.
pub(super) fn seg_has_ident(line: &str, start: usize, end: usize, needle: &str) -> bool {
    line[start..end].match_indices(needle).any(|(off, _)| {
        let (s, e) = (start + off, start + off + needle.len());
        !line[..s].chars().next_back().is_some_and(is_ident_char) && !line[e..].chars().next().is_some_and(is_ident_char)
    })
}

/// Calls `seg(start, end)` for each byte range of `line` outside strings and comments,
/// updating `in_block_comment` across lines.
pub(crate) fn code_segments(lang: &str, line: &str, in_block_comment: &mut bool, mut seg: impl FnMut(usize, usize)) {
    let b = line.as_bytes();
    let n = b.len();
    let ps = lang == "powershell";
    let py = lang == "python";
    let rust = lang == "rust";
    let go = lang == "go";
    let mut i = 0usize;
    let mut seg_start: Option<usize> = None;
    let mut emit = |start: Option<usize>, end: usize| {
        if let Some(s) = start.filter(|&s| s < end && line.is_char_boundary(s) && line.is_char_boundary(end)) {
            seg(s, end);
        }
    };

    while i < n {
        if *in_block_comment {
            let ends = i + 1 < n
                && ((ps && b[i] == b'#' && b[i + 1] == b'>') || (!ps && !py && b[i] == b'*' && b[i + 1] == b'/'));
            if ends {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        let c = b[i];
        // Line comments stop the rest of the line.
        if (py && c == b'#') || (ps && c == b'#' && !(i + 1 < n && b[i + 1] == b'>')) {
            break;
        }
        if !ps && !py && c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            break;
        }
        // Block comment start.
        let starts_block = (ps && c == b'<' && i + 1 < n && b[i + 1] == b'#')
            || (!ps && !py && c == b'/' && i + 1 < n && b[i + 1] == b'*');
        if starts_block {
            emit(seg_start.take(), i);
            *in_block_comment = true;
            i += 2;
            continue;
        }
        // Double-quoted or backtick string literal.
        if c == b'"' || (!ps && c == b'`') {
            emit(seg_start.take(), i);
            let quote = c;
            i += 1;
            while i < n {
                let is_esc = (!ps && b[i] == b'\\' && !(go && quote == b'`')) || (ps && b[i] == b'`');
                if is_esc {
                    i += 2;
                } else if b[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Single-quoted string (with Rust lifetime safety).
        if c == b'\'' {
            if rust {
                if i + 1 < n && b[i + 1] == b'\\' {
                    emit(seg_start.take(), i);
                    i += 2;
                    while i < n && b[i] != b'\'' {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    continue;
                }
                if i + 2 < n && b[i + 2] == b'\'' {
                    emit(seg_start.take(), i);
                    i += 3;
                    continue;
                }
                if seg_start.is_none() {
                    seg_start = Some(i);
                }
                i += 1;
                continue;
            }
            emit(seg_start.take(), i);
            i += 1;
            while i < n {
                if b[i] == b'\\' && !ps {
                    i += 2;
                } else if b[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if seg_start.is_none() {
            seg_start = Some(i);
        }
        i += 1;
    }
    emit(seg_start, i);
}

pub(super) struct LineBraces {
    pub(super) opens: usize,
    pub(super) closes: usize,
    pub(super) saw_semi: bool,
}

/// Braces on the line outside strings and comments, and whether a `;` comes before any `{`.
pub(super) fn scan_brace_line(lang: &str, line: &str, in_block_comment: &mut bool) -> LineBraces {
    let mut lb = LineBraces { opens: 0, closes: 0, saw_semi: false };
    code_segments(lang, line, in_block_comment, |s, e| {
        for c in line[s..e].bytes() {
            match c {
                b'{' => lb.opens += 1,
                b'}' => lb.closes += 1,
                b';' if lb.opens == 0 => lb.saw_semi = true,
                _ => {}
            }
        }
    });
    lb
}

pub(super) struct OpenBlock {
    pub(super) sym_idx: usize,
    pub(super) close_depth: usize,
    pub(super) is_container: bool,
}

pub(super) fn extract_braced(lang: &str, lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut blocks: Vec<OpenBlock> = Vec::new();
    let mut pending: Option<(usize, usize, bool)> = None;
    let mut fn_end_depth: Option<usize> = None;
    let mut depth = 0usize;
    let mut in_block_comment = false;

    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let depth_before = depth;
        let was_in_comment = in_block_comment;
        let lb = scan_brace_line(lang, line, &mut in_block_comment);
        let depth_after = depth_before + lb.opens - lb.closes.min(depth_before + lb.opens);

        if !was_in_comment && fn_end_depth.is_none() {
            if let Some((sym_idx, start_depth, is_container)) = pending {
                if lb.opens > 0 {
                    pending = None;
                    if depth_after <= start_depth {
                        syms[sym_idx].end = line_no;
                    } else {
                        blocks.push(OpenBlock { sym_idx, close_depth: start_depth, is_container });
                        if !is_container {
                            fn_end_depth = Some(start_depth);
                        }
                    }
                } else if lb.saw_semi {
                    pending = None;
                    syms[sym_idx].end = line_no;
                }
            } else {
                let in_class_like = blocks.last().is_some_and(|b| b.is_container);
                if let Some((kind, name, is_container, may_have_body)) = match_braced_decl(lang, line.trim(), depth_before, in_class_like) {
                    let sig = collect_signature(lines, idx, lang);
                    let sym_idx = syms.len();
                    syms.push(Symbol {
                        start: line_no,
                        end: line_no,
                        depth: blocks.len(),
                        kind,
                        name,
                        signature: sig,
                    });
                    if may_have_body {
                        if lb.opens > 0 {
                            if depth_after <= depth_before {
                                syms[sym_idx].end = line_no;
                            } else {
                                blocks.push(OpenBlock { sym_idx, close_depth: depth_before, is_container });
                                if !is_container {
                                    fn_end_depth = Some(depth_before);
                                }
                            }
                        } else if !lb.saw_semi {
                            pending = Some((sym_idx, depth_before, is_container));
                        }
                    }
                }
            }
        }

        depth = depth_after;
        if fn_end_depth.is_some_and(|t| depth <= t) {
            fn_end_depth = None;
        }
        while let Some(top) = blocks.last() {
            if depth <= top.close_depth {
                let b = blocks.pop().unwrap();
                syms[b.sym_idx].end = line_no;
            } else {
                break;
            }
        }
    }
    let last = lines.len().max(1);
    for b in blocks {
        syms[b.sym_idx].end = last;
    }
    syms
}

pub(super) fn match_braced_decl(
    lang: &str,
    trimmed: &str,
    depth: usize,
    in_container: bool,
) -> Option<(&'static str, String, bool, bool)> {
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
        || trimmed.starts_with('@')
    {
        return None;
    }
    match lang {
        "rust" => match_rust(trimmed, depth),
        "typescript" | "javascript" => match_ts_js(trimmed, depth, in_container),
        "go" => match_go(trimmed, depth),
        "powershell" => match_ps(trimmed),
        _ => match_c_family(trimmed, depth, in_container),
    }
}

pub(super) fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    if !rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
        Some(rest.trim_start())
    } else {
        None
    }
}

pub(super) fn ident_prefix(s: &str) -> Option<String> {
    let end = s
        .char_indices()
        .take_while(|(_, c)| c.is_alphanumeric() || matches!(c, '_' | '-' | '$'))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    (end > 0).then(|| s[..end].to_string())
}

pub(super) fn match_rust(t: &str, depth: usize) -> Option<(&'static str, String, bool, bool)> {
    let mut s = t;
    if let Some(after_pub) = strip_word(s, "pub") {
        s = after_pub
            .strip_prefix('(')
            .and_then(|ap| ap.split_once(')').map(|(_, rest)| rest.trim_start()))
            .unwrap_or(after_pub);
    }
    for kw in ["default", "unsafe", "async", "const"] {
        if kw == "const" && strip_word(s, "const").is_some_and(|r| !r.starts_with("fn") && !r.starts_with("unsafe")) {
            break;
        }
        if let Some(rest) = strip_word(s, kw) {
            s = rest;
        }
    }
    if let Some(after_ext) = strip_word(s, "extern") {
        s = after_ext
            .strip_prefix('"')
            .and_then(|q| q.split_once('"').map(|(_, rest)| rest.trim_start()))
            .unwrap_or(after_ext);
    }
    if let Some(r) = strip_word(s, "fn") {
        return Some(("fn", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "struct") {
        return Some(("struct", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "enum") {
        return Some(("enum", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "trait") {
        return Some(("trait", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "impl") {
        let name = r.split('{').next().unwrap_or(r).trim().to_string();
        return (!name.is_empty()).then_some(("impl", name, true, true));
    }
    if let Some(r) = strip_word(s, "mod") {
        return Some(("mod", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "macro_rules!") {
        return Some(("macro", ident_prefix(r.trim_start())?, false, true));
    }
    if let Some(r) = strip_word(s, "type") {
        return Some(("type", ident_prefix(r)?, false, false));
    }
    if depth == 0 {
        if let Some(r) = strip_word(s, "const") {
            return Some(("const", ident_prefix(r)?, false, false));
        }
        if let Some(r) = strip_word(s, "static") {
            let r = strip_word(r, "mut").unwrap_or(r);
            return Some(("static", ident_prefix(r)?, false, false));
        }
    }
    None
}

pub(super) fn match_ts_js(t: &str, depth: usize, in_container: bool) -> Option<(&'static str, String, bool, bool)> {
    let mut s = t;
    for kw in [
        "export", "default", "declare", "abstract", "async", "public", "private", "protected", "readonly", "static",
        "override",
    ] {
        if let Some(rest) = strip_word(s, kw) {
            s = rest;
        }
    }
    if let Some(r) = strip_word(s, "function") {
        let r = r.strip_prefix('*').unwrap_or(r).trim_start();
        return Some(("fn", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "class") {
        return Some(("class", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "interface") {
        return Some(("interface", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "namespace") {
        return Some(("namespace", ident_prefix(r)?, true, true));
    }
    if let Some(r) = strip_word(s, "enum") {
        return Some(("enum", ident_prefix(r)?, false, true));
    }
    if let Some(r) = strip_word(s, "type") {
        return Some(("type", ident_prefix(r)?, false, false));
    }
    if depth == 0 {
        for kw in ["const", "let", "var"] {
            if let Some(r) = strip_word(s, kw) {
                let name = ident_prefix(r)?;
                if r.contains("=>") || r.contains("function") {
                    return Some(("fn", name, false, true));
                }
            }
        }
    }
    if in_container {
        let s = strip_word(s, "get")
            .or_else(|| strip_word(s, "set"))
            .filter(|rest| rest.chars().next().is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '$')))
            .unwrap_or(s);
        let name = ident_prefix(s)?;
        if !matches!(
            name.as_str(),
            "if" | "for" | "while" | "switch" | "catch" | "return" | "new" | "throw" | "else" | "try" | "finally"
        ) && s[name.len()..].trim_start().starts_with(['(', '<'])
            && t.contains('{')
        {
            return Some(("method", name, false, true));
        }
    }
    None
}

pub(super) fn match_go(t: &str, depth: usize) -> Option<(&'static str, String, bool, bool)> {
    if let Some(r) = strip_word(t, "func") {
        let after_recv = if let Some(rest) = r.strip_prefix('(') {
            rest.split_once(')')?.1.trim_start()
        } else {
            r
        };
        return Some(("fn", ident_prefix(after_recv)?, false, true));
    }
    if depth == 0 {
        return strip_word(t, "type").and_then(|r| Some(("type", ident_prefix(r)?, false, true)));
    }
    None
}

pub(super) fn match_ps(t: &str) -> Option<(&'static str, String, bool, bool)> {
    let low = t.to_ascii_lowercase();
    for (kw, kind, is_c) in [
        ("function", "fn", false),
        ("filter", "fn", false),
        ("class", "class", true),
        ("enum", "enum", false),
    ] {
        if let Some(rest) = strip_word(&low, kw) {
            let offset = low.len() - rest.len();
            let name = ident_prefix(&t[offset..])?;
            return Some((kind, name, is_c, true));
        }
    }
    None
}

pub(super) fn match_c_family(t: &str, depth: usize, in_container: bool) -> Option<(&'static str, String, bool, bool)> {
    let mut s = t;
    for kw in [
        "public", "private", "protected", "internal", "static", "final", "abstract", "virtual", "override", "async",
        "extern", "inline", "constexpr", "sealed", "partial", "export", "open", "data",
    ] {
        if let Some(rest) = strip_word(s, kw) {
            s = rest;
        }
    }
    for (kw, kind, is_c) in [
        ("namespace", "namespace", true),
        ("class", "class", true),
        ("struct", "struct", true),
        ("interface", "interface", true),
        ("protocol", "protocol", true),
        ("trait", "trait", true),
        ("record", "record", true),
        ("enum", "enum", false),
        ("fun", "fn", false),
        ("func", "fn", false),
    ] {
        if let Some(r) = strip_word(s, kw) {
            return Some((kind, ident_prefix(r)?, is_c, true));
        }
    }
    if (depth == 0 || in_container) && t.contains('(') && t.ends_with('{') && !t.contains('=') {
        let before = t.split('(').next()?.trim_end();
        let name = before.rsplit(|c: char| !c.is_alphanumeric() && c != '_' && c != '~').next()?;
        if !name.is_empty()
            && !matches!(
                name,
                "if" | "for" | "while" | "switch" | "catch" | "else" | "do" | "try" | "lock" | "using" | "synchronized" | "return"
            )
        {
            return Some(("fn", name.to_string(), false, true));
        }
    }
    None
}

pub(super) fn collect_signature(lines: &[&str], start_idx: usize, lang: &str) -> String {
    let mut raw = String::new();
    for line in lines.iter().skip(start_idx).take(8) {
        let t = line.trim();
        let cut = if lang == "powershell" {
            t.split('#').next().unwrap_or(t)
        } else {
            t.split("//").next().unwrap_or(t)
        }
        .trim();
        if !raw.is_empty() && !cut.is_empty() {
            raw.push(' ');
        }
        if let Some(before) = cut.split('{').next() {
            raw.push_str(before.trim_end());
            if cut.contains('{') || cut.ends_with(';') {
                break;
            }
        }
    }
    let cleaned = raw
        .trim_end_matches(['{', ';', ' '])
        .trim_end_matches("=>")
        .trim()
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(", )", ")")
        .replace(",)", ")");
    clip_ref_line(&cleaned)
}

pub(super) fn extract_python(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut indents: Vec<usize> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        let (kind, rest) = if let Some(r) = strip_word(trimmed, "class") {
            ("class", r)
        } else if let Some(r) = strip_word(trimmed, "def") {
            ("fn", r)
        } else if let Some(r) = strip_word(trimmed, "async").and_then(|r| strip_word(r, "def")) {
            ("fn", r)
        } else {
            continue;
        };
        let Some(name) = ident_prefix(rest) else {
            continue;
        };
        while indents.last().is_some_and(|&prev| indent <= prev) {
            indents.pop();
        }
        let depth = indents.len();
        indents.push(indent);
        let mut end = i + 1;
        for (j, next) in lines.iter().enumerate().skip(i + 1) {
            let nt = next.trim_start();
            if nt.is_empty() || nt.starts_with('#') {
                continue;
            }
            if next.len() - nt.len() <= indent {
                break;
            }
            end = j + 1;
        }
        let mut sig = String::new();
        for l in lines.iter().skip(i).take(6) {
            let t = l.trim();
            if !sig.is_empty() {
                sig.push(' ');
            }
            sig.push_str(t);
            if t.ends_with(':') {
                break;
            }
        }
        let sig = sig.trim_end_matches(':').trim().to_string();
        syms.push(Symbol {
            start: i + 1,
            end,
            depth,
            kind,
            name,
            signature: sig,
        });
    }
    syms
}

pub(super) fn extract_markdown(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut fence: Option<u8> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            let ch = t.as_bytes()[0];
            fence = if fence == Some(ch) { None } else if fence.is_none() { Some(ch) } else { fence };
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let hashes = t.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && t.as_bytes().get(hashes) == Some(&b' ') {
            let title = t[hashes + 1..].trim().to_string();
            if let Some(prev) = syms.last_mut() {
                prev.end = i;
            }
            syms.push(Symbol {
                start: i + 1,
                end: lines.len(),
                depth: hashes - 1,
                kind: "heading",
                name: title,
                signature: t.trim().to_string(),
            });
        }
    }
    syms
}

pub(super) fn extract_toml(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') && !t.starts_with("[[#") {
            let inner = t.trim_matches(['[', ']']).trim();
            if inner.is_empty() {
                continue;
            }
            if let Some(prev) = syms.last_mut() {
                prev.end = i;
            }
            let depth = usize::from(inner.contains('.'));
            syms.push(Symbol {
                start: i + 1,
                end: lines.len(),
                depth,
                kind: "section",
                name: inner.to_string(),
                signature: t.to_string(),
            });
        }
    }
    syms
}

pub(super) fn extract_yaml(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() || line.starts_with([' ', '\t', '#', '-', '.']) {
            continue;
        }
        if let Some((key, _)) = line.split_once(':') {
            let key = key.trim().trim_matches(['"', '\'']);
            if key.is_empty() {
                continue;
            }
            if let Some(prev) = syms.last_mut() {
                prev.end = i;
            }
            syms.push(Symbol {
                start: i + 1,
                end: lines.len(),
                depth: 0,
                kind: "key",
                name: key.to_string(),
                signature: key.to_string(),
            });
        }
    }
    syms
}

pub(super) fn extract_json(lines: &[&str]) -> Vec<Symbol> {
    let mut syms: Vec<Symbol> = Vec::new();
    let mut depth = 0usize;
    let mut in_comment = false;
    for (i, line) in lines.iter().enumerate() {
        let before = depth;
        if before == 1 {
            if let Some((key, after)) = line
                .trim_start()
                .strip_prefix('"')
                .and_then(|rest| rest.split_once('"'))
                .filter(|(_, after)| after.trim_start().starts_with(':'))
            {
                let _ = after;
                if let Some(prev) = syms.last_mut() {
                    prev.end = i;
                }
                syms.push(Symbol {
                    start: i + 1,
                    end: i + 1,
                    depth: 0,
                    kind: "key",
                    name: key.to_string(),
                    signature: key.to_string(),
                });
            }
        }
        let lb = scan_brace_line("json", line, &mut in_comment);
        depth = before + lb.opens - lb.closes.min(before + lb.opens);
    }
    if let Some(last) = syms.last_mut() {
        last.end = lines.len().saturating_sub(1).max(last.start);
    }
    syms
}
