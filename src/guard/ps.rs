//! The words of a PowerShell command: which are values, and which parameter each belongs to.

/// Parameters whose value is no path to judge: the ones every cmdlet has, with their aliases, and the rest of what the
/// file cmdlets take.
const OTHER: &[&str] = &[
    "ea", "erroraction", "ev", "errorvariable", "wa", "warningaction", "wv", "warningvariable", "infa", "informationaction",
    "iv", "informationvariable", "ob", "outbuffer", "ov", "outvariable", "pv", "pipelinevariable",
    "aclobject", "credential", "encoding", "exclude", "filter", "fromsession", "include", "inputobject", "securitydescriptor",
    "stream", "tosession", "value", "variable", "width",
];

/// The name in a word PowerShell takes for a parameter. A quoted `-c rd ..`, the list `-c,rd` and `-1` are values: no
/// name has a space or a comma, or starts with a digit.
fn parameter(word: &str) -> Option<&str> {
    word.strip_prefix('-').filter(|flag| {
        let name = flag.split(':').next().unwrap_or("");
        !name.starts_with(|c: char| c.is_ascii_digit()) && !name.contains(|c: char| c == ',' || c.is_whitespace())
    })
}

/// Each value in `args` with its parameter: one of `names`, or "" for a positional one. The start of a name will do,
/// as in PowerShell. A parameter without a value has "", and one that is neither in `names` nor in `OTHER` is a
/// switch: the word after it is positional.
pub(super) fn ps_values<'a>(args: &'a [String], names: &'static [&'static str]) -> impl Iterator<Item = (&'static str, &'a str)> {
    let mut words = args.iter().map(String::as_str).peekable();
    std::iter::from_fn(move || {
        loop {
            let word = words.next()?;
            let Some(flag) = parameter(word) else {
                return Some(("", word));
            };
            // `-Path x`, `-Path:x` and `-Path: x`.
            let (flag, joined) = flag.split_once(':').map_or((flag, None), |(flag, value)| (flag, Some(value)));
            let flag = flag.to_ascii_lowercase();
            let name = names.iter().copied().find(|name| !flag.is_empty() && name.starts_with(&flag));
            // Too short a start may be a switch (`tee -i`, `rm -fr`), and then the word after it counts.
            let other = || OTHER.iter().any(|name| *name == flag || flag.len() > 2 && name.starts_with(&flag));
            if name.is_none() && !other() {
                // `-PassThru: $true`
                if joined == Some("") {
                    words.next_if(|next| matches!(next.to_ascii_lowercase().as_str(), "$true" | "$false"));
                }
                continue;
            }
            // `-Path -Recurse` is a mistake to PowerShell: the second one is no value.
            let value = match joined {
                Some(value) if !value.is_empty() => value,
                _ => words.next_if(|next| parameter(next).is_none()).unwrap_or(""),
            };
            if let Some(name) = name {
                return Some((name, value));
            }
        }
    })
}

/// The value parameters every file rule knew before `ps_values`, for `ps_loose`. Each one more would hide the word after it.
pub(super) const COMMON: &[&str] = &[
    "credential", "ea", "erroraction", "errorvariable", "ev", "informationaction", "outvariable", "ov", "pipelinevariable", "pv", "wa",
    "warningaction",
];

/// The values in `args` read a second way. Without its quotes `-Filter:'' x` looks like `-Filter: x`, and the value `'-x'`
/// like a switch, so `ps_values` can be wrong about a word. Here `-Name:` never takes the next word, and `-Name` always
/// does. `names` has the fewest letters that stand for each parameter. Only those in `skipped`, by their whole name, hide
/// a value, and `-Name:value` counts only if `joined`. A rule that lets some of the words pass judges both readings.
pub(super) fn ps_loose<'a>(
    args: &'a [String],
    names: &'static [(&'static str, usize)],
    skipped: &'static [&'static [&'static str]],
    joined: bool,
) -> impl Iterator<Item = (&'static str, &'a str)> {
    let mut words = args.iter().map(String::as_str);
    std::iter::from_fn(move || {
        loop {
            let word = words.next()?;
            let Some(flag) = word.strip_prefix('-') else {
                return Some(("", word));
            };
            let (flag, glued) = flag.split_once(':').map_or((flag, None), |(flag, value)| (flag, Some(value)));
            let flag = flag.to_ascii_lowercase();
            let name = names.iter().find(|(name, fewest)| flag.len() >= *fewest && name.starts_with(&flag)).map(|(name, _)| *name);
            let value = match glued {
                Some(value) => Some(value).filter(|value| joined && !value.is_empty()),
                None if name.is_some() || skipped.iter().any(|names| names.contains(&flag.as_str())) => words.next(),
                None => None,
            };
            if let (Some(name), Some(value)) = (name, value) {
                return Some((name, value));
            }
        }
    })
}

/// `args` with each list in one word, as PowerShell reads `a, b` and `a ,b`; `None` when that changes nothing. A quoted
/// `'a,'` looks the same here and is no list, so the words as written are to be judged too.
pub(super) fn ps_lists(args: &[String]) -> Option<Vec<String>> {
    let mut joined: Vec<String> = Vec::with_capacity(args.len());
    for word in args {
        match joined.last_mut() {
            Some(list) if list.ends_with(',') || word.starts_with(',') => list.push_str(word),
            _ => joined.push(word.clone()),
        }
    }
    (joined.len() < args.len()).then_some(joined)
}

/// The items of a value that may be a list.
pub(super) fn ps_items(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').filter(|item| !item.is_empty())
}

/// The paths a cmdlet is given: positional words, and the values of its path parameters. Those are `names`: `-Fi` is
/// `-FilePath` to Out-File and `-Filter` to Remove-Item.
pub(super) fn ps_paths<'a>(args: &'a [String], names: &'static [&'static str]) -> impl Iterator<Item = (&'static str, &'a str)> {
    // `Remove-Item -Path (Join-Path ..)` is cut at the parenthesis: a path that is not here is no path.
    ps_values(args, names).filter(|(name, value)| name.is_empty() || !value.is_empty())
}

/// The cmdlet behind a short name that is a program of its own outside PowerShell.
pub(super) fn ps_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "cp" | "copy" => "copy-item",
        "mv" | "move" => "move-item",
        "ren" => "rename-item",
        "sc" => "set-content",
        "kill" => "stop-process",
        _ => return None,
    })
}
