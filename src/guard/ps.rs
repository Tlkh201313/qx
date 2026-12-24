//! The words of a PowerShell command: which are values, and which parameter each belongs to.

use super::lex::QUOTED_DASH;
use std::borrow::Cow;
use std::iter::Peekable;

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
/// switch: the word after it is positional. A list is one value, commas included.
pub(super) fn ps_values<'a>(args: &'a [String], names: &'static [&'static str]) -> impl Iterator<Item = (&'static str, Cow<'a, str>)> {
    let mut words = args.iter().map(String::as_str).peekable();
    std::iter::from_fn(move || {
        loop {
            let word = words.next()?;
            // A quoted `-c rd ..` and the list `-c,rd` are values: no parameter has a space or a comma in its name.
            let is_name = |flag: &&str| !flag.split(':').next().unwrap_or("").contains(|c: char| c == ',' || c.is_whitespace());
            let Some(flag) = word.strip_prefix('-').filter(is_name) else {
                return Some(("", list(word, &mut words)));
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
            // `-ErrorAction -Path x` is a mistake: do not let it hide the path.
            let first = if joined.is_empty() { words.next_if(|next| name.is_some() || !next.starts_with('-')).unwrap_or("") } else { joined };
            let value = list(first, &mut words);
            if let Some(name) = name {
                return Some((name, value));
            }
        }
    })
}

/// The value that starts with `first`: a list may have spaces around its commas, `a, b` and `a ,b`.
fn list<'a>(first: &'a str, words: &mut Peekable<impl Iterator<Item = &'a str>>) -> Cow<'a, str> {
    let mut value = Cow::Borrowed(first);
    while let Some(next) = words.next_if(|next| value.ends_with(',') || next.starts_with(',')) {
        value += next;
    }
    if value.contains(QUOTED_DASH) { value.replace(QUOTED_DASH, "-").into() } else { value }
}

/// The items of a value that may be a list.
pub(super) fn ps_items(value: Cow<str>) -> Vec<String> {
    value.split(',').filter(|item| !item.is_empty()).map(String::from).collect()
}

/// The paths a cmdlet is given: positional words, and the values of its path parameters.
pub(super) fn ps_paths(args: &[String]) -> impl Iterator<Item = Cow<'_, str>> {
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
