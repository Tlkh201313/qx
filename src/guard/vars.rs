//! Shell variables: reading the assignments on a line and putting values in place of names.

pub(super) fn var_name_ok(n: &str) -> bool {
    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A command that only assigns variables: `d=/` or `a=/ b=x` (POSIX), `export d=/` (and `local`,
/// `declare`, `readonly`, `typeset`), `$p = 'x'` or `$p='x'` (PowerShell), `set T=x` (cmd).
/// Records each (name lowercased) with the variables assigned before it already substituted, so
/// `a=/; b=$a` gives `b` the value `/`; anything else is left alone.
pub(super) fn record_assignment(w: &[String], assigned: &mut Vec<(String, String)>) {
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
pub(super) fn substitute_assigned(word: &str, assigned: &[(String, String)]) -> String {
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

/// Replace `$name` and `${name}` (any case; `name` is lowercase) with `val`, but not `$names`.
fn replace_var_ci(s: &str, name: &str, val: &str) -> String {
    let low = s.to_ascii_lowercase(); // same byte offsets as `s`
    let (mut out, mut i) = (String::with_capacity(s.len()), 0usize);
    while let Some(rel) = low[i..].find('$') {
        let p = i + rel;
        out.push_str(&s[i..p]);
        let rest = &low[p + 1..];
        let braced = rest.strip_prefix('{').and_then(|r| r.strip_prefix(name)).is_some_and(|r| r.starts_with('}'));
        let plain = rest.strip_prefix(name).is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
        if braced {
            out.push_str(val);
            i = p + name.len() + 3;
        } else if plain {
            out.push_str(val);
            i = p + name.len() + 1;
        } else {
            out.push('$');
            i = p + 1;
        }
    }
    out.push_str(&s[i..]);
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

pub(super) fn expand_dollar_env(s: &str) -> String {
    let mut out = s.to_string();
    if !s.contains('$') {
        return out;
    }
    // PowerShell's `$HOME` is the profile directory; so is POSIX's when HOME itself is unset.
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok();
    for (name, value) in [
        ("userprofile", std::env::var("USERPROFILE").ok()),
        ("home", home),
        ("appdata", std::env::var("APPDATA").ok()),
    ] {
        if let Some(v) = value {
            out = replace_var_ci(&out, name, &v);
        }
    }
    let mut search = 0usize;
    loop {
        // ASCII lowercasing keeps byte offsets, so positions carry over to `out`.
        let low = out[search..].to_ascii_lowercase();
        let (rel, open, braced) = match (low.find("${env:"), low.find("$env:")) {
            (Some(b), a) if a.is_none_or(|a| b < a) => (b, 6, true),
            (_, Some(a)) => (a, 5, false),
            _ => break,
        };
        let pos = search + rel;
        let after = &out[pos + open..];
        let mut end = after
            .find(|c: char| if braced { c == '}' } else { !(c.is_ascii_alphanumeric() || c == '_') })
            .unwrap_or(after.len());
        // `$env:ProgramFiles(x86)` is the one name with parentheses; any other `)` closes a group.
        if !braced && after[end..].get(..5).is_some_and(|t| t.eq_ignore_ascii_case("(x86)")) {
            end += 5;
        }
        let name = after[..end].to_string();
        let len = open + end + usize::from(braced && after[end..].starts_with('}'));
        if name.is_empty() {
            search = pos + open;
            continue;
        }
        let val = std::env::var(&name).unwrap_or_default();
        out.replace_range(pos..pos + len, &val);
        search = pos + val.len();
    }
    // Any other set `$NAME`/`${NAME}` in the POSIX spelling of an environment variable (upper case;
    // a lower-case `$path` is more likely a PowerShell variable of the script's own).
    let mut search = 0usize;
    while let Some(rel) = out[search..].find('$') {
        let pos = search + rel;
        let after = &out[pos + 1..];
        let braced = after.starts_with('{');
        let body = if braced { &after[1..] } else { after };
        let end = body.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).unwrap_or(body.len());
        let name = &body[..end];
        let closed = !braced || body[end..].starts_with('}');
        // `$PWD` is the shell's own, not qx's. `$_` is the item of a PowerShell pipeline; Git Bash leaves a `_` in the
        // environment of whatever it starts.
        let ok = closed && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_') && !matches!(name, "PWD" | "OLDPWD" | "_");
        match std::env::var(name).ok().filter(|_| ok) {
            Some(val) => {
                out.replace_range(pos..pos + 1 + usize::from(braced) * 2 + end, &val);
                search = pos + val.len();
            }
            None => search = pos + 1,
        }
    }
    out
}

/// cmd's `%NAME%`, `%NAME:~0,9%` / `%NAME:a=b%` (a substring or replacement of NAME: judged as NAME
/// itself, a superset that only ever denies more) and delayed `!NAME!` when NAME is set.
pub(super) fn expand_env(s: &str) -> String {
    let name_ok = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '(' || c == ')');
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(['%', '!']) {
        let mark = &rest[i..i + 1];
        let after = &rest[i + 1..];
        if let Some(j) = after.find(mark) {
            let inner = &after[..j];
            let name = if mark == "%" { inner.split(':').next().unwrap_or("") } else { inner };
            if name_ok(name) {
                match std::env::var(name) {
                    Ok(v) => {
                        out.push_str(&rest[..i]);
                        out.push_str(&v);
                        rest = &after[j + 1..];
                        continue;
                    }
                    Err(_) if mark == "%" => {
                        out.push_str(&rest[..i + j + 2]);
                        rest = &after[j + 1..];
                        continue;
                    }
                    Err(_) => {}
                }
            }
        }
        out.push_str(&rest[..i + 1]);
        rest = &rest[i + 1..];
    }
    out.push_str(rest);
    out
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
