//! The registry.

use super::path::deny_if_protected;
use super::{Call, Decision, op_word, operands_after, says};

/// `reg <verb> ..`: how many operands make the verb a change, and what it changes.
const REG: &[(&str, usize, &str)] = &[
    ("restore", 2, "overwriting a registry key"),
    ("load", 2, "loading a registry hive"),
    ("unload", 1, "unloading a registry hive"),
    ("copy", 2, "copying a registry key"),
    ("import", 1, "importing a registry file"),
];

/// PowerShell registry drives: `Remove-Item HKLM:\SOFTWARE\x` deletes registry keys.
pub(super) fn is_reg_hive(raw: &str) -> bool {
    let l = raw.to_ascii_lowercase();
    ["hklm:", "hkcu:", "hkcr:", "hku:", "hkcc:", "registry::"].iter().any(|h| l.starts_with(h))
}

/// Whether a key's path has a `Run` or `RunOnce` in it: a whole component, so not `\Runtime`.
fn autostarts(key: &str, separators: &[char]) -> bool {
    key.split(separators).any(|c| c.eq_ignore_ascii_case("run") || c.eq_ignore_ascii_case("runonce"))
}

pub(super) fn registry_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    match name {
        "reg" => {
            match op_word(args).as_deref() {
                // `reg delete /?` prints the help of `delete`.
                Some("delete") if !(args.len() == 2 && args[1] == "/?") => d.deny("deleting registry keys"),
                Some("add") if args.iter().any(|a| autostarts(a, &['\\'])) => d.deny("registry autostart persistence"),
                _ => {}
            }
            for verb in ["export", "save"] {
                if let Some(file) = operands_after(args, &[verb]).get(1) {
                    deny_if_protected(file, cwd, d);
                }
            }
            for &(verb, operands, change) in REG {
                if operands_after(args, &[verb]).len() >= operands {
                    d.deny(change);
                }
            }
            if says(args, &["flags"]) && says(args, &["set"]) {
                d.deny("changing registry flags");
            }
        }
        "regedit" => {
            let operand = args.iter().map(|a| a.trim_matches('"')).find(|a| !a.starts_with(['/', '-']));
            let silent = args.iter().any(|a| matches!(a.trim_matches('"'), "/s" | "/S" | "-s" | "-S"));
            match operand {
                None => {}
                Some(_) if silent => d.deny("silently importing a registry file"),
                Some(file) if says(args, &["e", "a"]) => deny_if_protected(file, cwd, d),
                Some(_) if says(args, &["d"]) => {}
                Some(_) => d.deny("importing a registry file"),
            }
        }
        // `Set-ItemProperty HKCU:\...\Run -Name x -Value calc.exe` is `reg add` with PowerShell's syntax.
        "set-itemproperty" | "new-itemproperty" | "sp"
            if args.iter().any(|a| a.contains(['\\', '/']) && autostarts(a, &['\\', '/'])) =>
        {
            d.deny("registry autostart persistence");
        }
        _ => {}
    }
}
