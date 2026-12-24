//! The registry.

use super::path::deny_if_protected;
use super::{Call, Decision, op, op_word};

/// PowerShell registry drives: `Remove-Item HKLM:\SOFTWARE\x` deletes registry keys.
pub(super) fn is_reg_hive(raw: &str) -> bool {
    let l = raw.to_ascii_lowercase();
    ["hklm:", "hkcu:", "hkcr:", "hku:", "hkcc:", "registry::"].iter().any(|h| l.starts_with(h))
}

pub(super) fn registry_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    match name {
        "reg" => {
            let w = op_word(args);
            // `reg delete /?` prints the help of `delete`.
            if w.as_deref() == Some("delete") && !(args.len() == 2 && args[1] == "/?") {
                d.deny("deleting registry keys");
            }
            // Whole path components: `\Runtime` is not `\Run`.
            if w.as_deref() == Some("add")
                && args.iter().any(|a| a.to_ascii_lowercase().split('\\').any(|c| c == "run" || c == "runonce"))
            {
                d.deny("registry autostart persistence");
            }
            if args.iter().any(|a| op(a) == "export") {
                let file = args
                    .iter()
                    .skip_while(|a| op(a) != "export")
                    .skip(1)
                    .filter(|a| !a.starts_with(['/', '-']))
                    .nth(1);
                if let Some(file) = file {
                    deny_if_protected(file.trim_matches('"'), cwd, d);
                }
            }
            if args.iter().any(|a| op(a) == "save") {
                let file = args
                    .iter()
                    .skip_while(|a| op(a) != "save")
                    .skip(1)
                    .filter(|a| !a.starts_with(['/', '-']))
                    .nth(1);
                if let Some(file) = file {
                    deny_if_protected(file.trim_matches('"'), cwd, d);
                }
            }
            if args.iter().any(|a| op(a) == "restore")
                && args
                    .iter()
                    .skip_while(|a| op(a) != "restore")
                    .skip(1)
                    .filter(|a| !a.starts_with(['/', '-']))
                    .nth(1)
                    .is_some()
            {
                d.deny("overwriting a registry key");
            }
            if args.iter().any(|a| op(a) == "load")
                && args
                    .iter()
                    .skip_while(|a| op(a) != "load")
                    .skip(1)
                    .filter(|a| !a.starts_with(['/', '-']))
                    .nth(1)
                    .is_some()
            {
                d.deny("loading a registry hive");
            }
            if args.iter().any(|a| op(a) == "unload")
                && args
                    .iter()
                    .skip_while(|a| op(a) != "unload")
                    .skip(1)
                    .any(|a| !a.starts_with(['/', '-']))
            {
                d.deny("unloading a registry hive");
            }
            if args.iter().any(|a| op(a) == "copy")
                && args
                    .iter()
                    .skip_while(|a| op(a) != "copy")
                    .skip(1)
                    .filter(|a| !a.starts_with(['/', '-']))
                    .nth(1)
                    .is_some()
            {
                d.deny("copying a registry key");
            }
            if args.iter().any(|a| op(a) == "import")
                && args
                    .iter()
                    .skip_while(|a| op(a) != "import")
                    .skip(1)
                    .any(|a| !a.starts_with(['/', '-']))
            {
                d.deny("importing a registry file");
            }
            if args.iter().any(|a| op(a) == "flags") && args.iter().any(|a| op(a) == "set") {
                d.deny("changing registry flags");
            }
        }
        "regedit"
            if args.iter().any(|a| {
                let t = a.trim_matches('"');
                (t.starts_with('/') || t.starts_with('-')) && op(a) == "s"
            }) && args.iter().any(|a| {
                let t = a.trim_matches('"');
                !t.starts_with(['/', '-'])
            }) =>
        {
            d.deny("silently importing a registry file");
        }
        "regedit"
            if args.iter().any(|a| {
                let t = a.trim_matches('"');
                !t.starts_with(['/', '-'])
            }) && !args.iter().any(|a| matches!(op(a).as_str(), "e" | "a" | "d")) =>
        {
            d.deny("importing a registry file");
        }
        "regedit"
            if args.iter().any(|a| {
                let t = a.trim_matches('"');
                (t.starts_with('/') || t.starts_with('-')) && matches!(op(a).as_str(), "e" | "a")
            }) =>
        {
            let file = args.iter().find(|a| {
                let t = a.trim_matches('"');
                !t.starts_with(['/', '-'])
            });
            if let Some(file) = file {
                deny_if_protected(file.trim_matches('"'), cwd, d);
            }
        }
        // `Set-ItemProperty HKCU:\...\Run -Name x -Value calc.exe` is `reg add` with PowerShell's syntax.
        "set-itemproperty" | "new-itemproperty" | "sp" => {
            let autostart = |a: &String| {
                let l = a.to_ascii_lowercase();
                l.contains(['\\', '/']) && l.split(['\\', '/']).any(|c| c == "run" || c == "runonce")
            };
            if args.iter().any(autostart) {
                d.deny("registry autostart persistence");
            }
        }
        _ => {}
    }
}
