//! `fsutil`, which has one rule for each thing it can change on a volume.

use super::{Call, Decision, op};

/// `fsutil behavior set <option> <value>`: the option, its highest value, and what setting it changes.
const BEHAVIOR: &[(&str, u128, &str)] = &[
    ("bugcheckoncorrupt", 1, "setting a corrupt-volume bugcheck"),
    ("encryptpagingfile", 1, "setting paging-file encryption"),
    ("disableencryption", 1, "setting file encryption"),
    ("disablecompression", 1, "setting file compression"),
    ("disablecompressionlimit", 1, "setting the compression limit"),
    ("allowextchar", 1, "setting extended short names"),
    ("disabledeletenotify", 1, "setting delete notification"),
    ("disablelastaccess", 3, "setting last access updates"),
    ("disablefilemetadataoptimization", 3, "setting file metadata optimization"),
    ("disablespotcorruptionhandling", 15, "setting spot corruption handling"),
];

/// `fsutil file <verb> ..`: how many operands make the verb a change, whether one of them must be a number, and
/// what it changes.
const FILE: &[(&str, usize, bool, &str)] = &[
    ("seteof", 2, true, "setting a file end"),
    ("setvaliddata", 2, true, "setting valid file data"),
    ("setshortname", 2, false, "setting a short file name"),
    ("createnew", 2, true, "creating a file"),
    ("setcasesensitiveinfo", 1, false, "setting case sensitivity"),
    ("setstrictlysequential", 1, false, "marking a file strictly sequential"),
];

pub(super) fn fsutil_rules(call: &Call, d: &mut Decision) {
    if call.name == "fsutil" {
        if let Some(change) = change(call.args) {
            d.deny(change);
        }
    }
}

/// What the call changes, or `None` when it only reports or lacks what the change needs.
fn change(args: &[String]) -> Option<&'static str> {
    let raw: Vec<&str> = args.iter().map(|a| a.trim_matches('"')).collect();
    let words: Vec<String> = raw.iter().map(|a| op(a)).collect();
    let says = |word: &str| words.iter().any(|w| w == word);
    let switch = |names: &[&str]| raw.iter().any(|a| a.starts_with(['/', '-']) && names.contains(&op(a).as_str()));
    // A word that is neither a switch nor the name of the action.
    let operand = |action: &[&str]| raw.iter().any(|a| !a.starts_with(['/', '-']) && !action.contains(&op(a).as_str()));
    let volume = raw.iter().any(|a| names_volume(a));

    if says("deletejournal") && switch(&["d", "n"]) && operand(&["usn", "deletejournal"]) {
        return Some("deleting a usn journal");
    }
    if says("createjournal") && volume {
        return Some("creating a usn journal");
    }
    if says("enablerangetracking") && volume {
        return Some("changing usn range tracking");
    }
    if says("setzerodata") {
        let mut left: Vec<&str> = words.iter().map(String::as_str).filter(|w| !["file", "setzerodata"].contains(w)).collect();
        let mut take = |part: &str| {
            let all = left.len();
            left.retain(|w| !w.starts_with(part));
            left.len() < all
        };
        if take("offset=") && take("length=") && !left.is_empty() {
            return Some("zeroing file data");
        }
    }
    for &(verb, operands, numbered, change) in FILE {
        let rest = || words.iter().filter(|w| *w != "file" && *w != verb);
        if says(verb) && rest().count() >= operands && (!numbered || rest().any(|w| number(w).is_some())) {
            return Some(change);
        }
    }
    if says("optimizemetadata") && operand(&["file", "optimizemetadata"]) && !switch(&["a"]) {
        return Some("optimizing file metadata");
    }
    if says("repair") && volume && words.iter().any(|w| number(w).is_some()) {
        if says("set") {
            return Some("setting repair state");
        }
        if says("initiate") {
            return Some("initiating a file repair");
        }
    }
    if sets_short_names(&words) {
        return Some("setting 8.3 name creation");
    }
    if says("behavior") && says("set") {
        // `disabledeletenotify` may name the file system before its value.
        let named: Vec<&str> = words.iter().map(String::as_str).filter(|w| !["ntfs", "refs"].contains(w)).collect();
        for &(option, highest, change) in BEHAVIOR {
            if named.windows(2).any(|w| w[0] == option && number(w[1]).is_some_and(|n| n <= highest)) {
                return Some(change);
            }
        }
        if says("symlinkevaluation") && words.iter().any(|w| !["behavior", "set", "symlinkevaluation"].contains(&w.as_str())) {
            return Some("setting symlink evaluation");
        }
    }
    None
}

fn names_volume(word: &str) -> bool {
    word.contains(':') || word.starts_with(r"\\")
}

/// A number as fsutil takes it: decimal, or hexadecimal after `0x`.
fn number(word: &str) -> Option<u128> {
    let (digits, radix) = word.strip_prefix("0x").map_or((word, 10), |hex| (hex, 16));
    let all_digits = !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
    all_digits.then(|| u128::from_str_radix(digits, radix).unwrap_or(u128::MAX))
}

/// `behavior set disable8dot3` and `8dot3name set`, with a state from 0 to 3, or a volume and a bit.
fn sets_short_names(words: &[String]) -> bool {
    let up_to = |at: usize, highest: u128| words.get(at).and_then(|w| number(w)).is_some_and(|n| n <= highest);
    (0..words.len()).any(|i| {
        let value = match words[i].as_str() {
            "disable8dot3" => i + 1,
            "8dot3name" if words.get(i + 1).is_some_and(|w| w == "set") => i + 2,
            _ => return false,
        };
        up_to(value, 3) || words.get(value).is_some_and(|w| names_volume(w)) && up_to(value + 1, 1)
    })
}
