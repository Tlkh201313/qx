//! GNU basic and extended regular expressions turned into ones the `regex` crate reads.

/// Escapes with identical meaning in GNU grep (BRE/ERE) and Rust `regex`.
/// Perl escapes (`\d`, `\n`, `\r`, `\t`, `\x`, `\A`, `\z`, `\p`) and backrefs (`\1`..`\9`)
/// differ from GNU grep and are declined.
fn is_gnu_escape(ch: char) -> bool {
    matches!(
        ch,
        'w' | 'W' | 's' | 'S' | 'b' | 'B' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' | '\\' | '-'
    )
}

/// Reject Rust `regex` character-class set operators (`--`, `&&`, `~~`), POSIX bracket classes
/// (`[:`, `[.`, `[=`), and backslashes inside `[...]` where POSIX/GNU and Rust `regex` diverge.
fn scan_char_class(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    if i < bytes.len() && bytes[i] == b'^' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        i += 1;
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            return None;
        }
        if b == b'[' && matches!(bytes.get(i + 1), Some(b':' | b'.' | b'=')) {
            return None;
        }
        if matches!(b, b'-' | b'&' | b'~') && bytes.get(i + 1) == Some(&b) {
            return None;
        }
        if b == b']' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Translate a POSIX/GNU Basic Regular Expression (BRE) into Rust `regex` syntax, returning `None`
/// for backreferences, POSIX/Perl/Rust-only constructs or anything ambiguous so real `grep` handles it.
pub(super) fn bre_to_regex(pat: &str) -> Option<String> {
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(pat.len() + 8);
    let mut i = 0;
    let mut at_anchor_start = true;
    while i < bytes.len() {
        let ch = pat[i..].chars().next()?;
        let len = ch.len_utf8();
        match ch {
            '[' => {
                let end = scan_char_class(bytes, i)?;
                out.push_str(&pat[i..end]);
                i = end;
                at_anchor_start = false;
            }
            '\\' => {
                i += 1;
                let next = pat[i..].chars().next()?;
                i += next.len_utf8();
                if !is_gnu_escape(next) {
                    return None;
                }
                match next {
                    '+' | '?' => {
                        // Reject lazy-quantifier sequences (`\+\?`, etc.).
                        if out.ends_with(['*', '+', '?', '}']) {
                            return None;
                        }
                        out.push(next);
                        at_anchor_start = false;
                    }
                    '(' => {
                        if pat[i..].starts_with('?') {
                            return None;
                        }
                        out.push('(');
                        at_anchor_start = true;
                    }
                    '|' => {
                        out.push('|');
                        at_anchor_start = true;
                    }
                    ')' => {
                        out.push(')');
                        at_anchor_start = false;
                    }
                    '{' => {
                        // GNU `\{,n\}` is not valid Rust regex quantifier syntax.
                        if pat[i..].starts_with(',') {
                            return None;
                        }
                        out.push('{');
                        at_anchor_start = false;
                    }
                    '}' => {
                        out.push('}');
                        at_anchor_start = false;
                    }
                    _ => {
                        out.push('\\');
                        out.push(next);
                        at_anchor_start = false;
                    }
                }
            }
            '+' | '?' | '(' | ')' | '{' | '}' | '|' => {
                out.push('\\');
                out.push(ch);
                i += len;
                at_anchor_start = false;
            }
            '^' => {
                if !at_anchor_start {
                    return None;
                }
                out.push('^');
                i += 1;
                // Nothing to repeat yet: `^*` is a line that starts with a star.
                if bytes.get(i) == Some(&b'*') {
                    out.push_str("\\*");
                    i += 1;
                }
                at_anchor_start = false;
            }
            '$' => {
                let at_end = i + 1 == bytes.len()
                    || (i + 2 < bytes.len() && bytes[i + 1] == b'\\' && matches!(bytes[i + 2], b')' | b'|'));
                if !at_end {
                    return None;
                }
                out.push('$');
                i += 1;
                at_anchor_start = false;
            }
            _ => {
                out.push(ch);
                i += len;
                at_anchor_start = false;
            }
        }
    }
    Some(out)
}

/// Guard ERE (`grep -E`) syntax against constructs where GNU grep and Rust `regex` diverge.
pub(super) fn ere_safe(pat: &str) -> bool {
    let bytes = pat.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                let Some(end) = scan_char_class(bytes, i) else { return false };
                i = end;
            }
            b'\\' => {
                let Some(next) = pat[i + 1..].chars().next() else { return false };
                if !is_gnu_escape(next) {
                    return false;
                }
                i += 1 + next.len_utf8();
            }
            b'(' if bytes.get(i + 1) == Some(&b'?') => return false,
            b'^' if matches!(bytes.get(i + 1), Some(b'*' | b'+' | b'?' | b'{')) => return false,
            b'*' | b'+' | b'?' | b'}' if bytes.get(i + 1) == Some(&b'?') => return false,
            b'{' if bytes.get(i + 1) == Some(&b',') => return false,
            _ => i += 1,
        }
    }
    true
}

/// Whether the match this pattern reports is the longest one, as POSIX wants. `regex` takes the first
/// alternative that matches: `foo|foobar` finds `foo` in `foobar`. Plain words are fine unless an
/// earlier one starts a later one; any other alternation is left to the real tool.
pub(super) fn alternation_is_longest(expr: &str) -> bool {
    if !expr.contains('|') {
        return true;
    }
    let words: Vec<String> = expr.split('|').map(str::to_lowercase).collect();
    !words.iter().any(|w| needs_regex(w))
        && !words.iter().enumerate().any(|(i, w)| words[i + 1..].iter().any(|later| later.len() > w.len() && later.starts_with(w)))
}

/// Characters that make the pattern a regex, or (a newline) several patterns. A literal scan
/// must never answer these.
pub(super) fn needs_regex(p: &str) -> bool {
    p.chars().any(|c| ".[]()*+?^${}|\\\n".contains(c))
}
