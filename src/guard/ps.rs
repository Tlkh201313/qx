//! The words of a PowerShell command: which are values, and which parameter each belongs to.

/// Parameters whose value names nothing a rule judges: the ones every cmdlet has, with their aliases, and the rest of
/// what the file cmdlets take.
const OTHER: &[&str] = &[
    "ea", "erroraction", "ev", "errorvariable", "wa", "warningaction", "wv", "warningvariable", "infa", "informationaction",
    "iv", "informationvariable", "ob", "outbuffer", "ov", "outvariable", "pv", "pipelinevariable",
    "aclobject", "credential", "encoding", "exclude", "filter", "fromsession", "include", "inputobject", "securitydescriptor",
    "stream", "tosession", "value", "variable", "width",
];

/// Each value in `args` with its parameter: one of `names`, or "" for a positional one. The start of a name will do,
/// as in PowerShell. A parameter without a value has "", and one that is neither in `names` nor in `OTHER` is a
/// switch: the word after it is positional.
pub(super) fn ps_values<'a>(args: &'a [String], names: &'static [&'static str]) -> impl Iterator<Item = (&'static str, &'a str)> {
    let mut words = args.iter().map(String::as_str);
    std::iter::from_fn(move || {
        loop {
            let word = words.next()?;
            let Some(flag) = word.strip_prefix('-') else {
                return Some(("", word));
            };
            // `-Path x`, `-Path:x` and `-Path: x`.
            let (flag, joined) = flag.split_once(':').unwrap_or((flag, ""));
            let flag = flag.to_ascii_lowercase();
            let name = names.iter().copied().find(|name| !flag.is_empty() && name.starts_with(&flag));
            // Too short a start may be a switch (`tee -i`), and then the word after it counts.
            let other = || OTHER.iter().any(|name| *name == flag || flag.len() > 2 && name.starts_with(&flag));
            if name.is_none() && !other() {
                continue;
            }
            let value = if joined.is_empty() { words.next().unwrap_or("") } else { joined };
            if let Some(name) = name {
                return Some((name, value));
            }
        }
    })
}

/// The paths a cmdlet is given: positional words, and the values of its path parameters.
pub(super) fn ps_paths(args: &[String]) -> impl Iterator<Item = &str> {
    // `Remove-Item -Path (Join-Path ..)` is cut at the parenthesis: a path that is not here is no path.
    ps_values(args, &["path", "literalpath", "lp", "pspath", "filepath"])
        .filter(|(name, value)| name.is_empty() || !value.is_empty())
        .map(|(_, value)| value)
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
