//! Windows administration: disks, boot, accounts, services, Defender, the firewall, tasks and processes.

use super::ps::{ps_items, ps_values};
use super::{Call, Decision, Level, op, op_word, says};

/// Programs that change something when one of these words, bare or as a switch, is among their arguments: how bad
/// that is and what it changes. The first row that fits speaks.
const CHANGES: &[(&str, &[&str], Level, &str)] = &[
    ("reagentc", &["disable", "enable", "boottore", "setreimage", "setosimage", "setbootshelllink"], Level::Warn, "changing Windows recovery"),
    ("auditpol", &["set", "backup", "restore", "clear", "remove", "resourcesacl"], Level::Warn, "changing the audit policy"),
    ("secedit", &["configure"], Level::Warn, "configuring system security"),
    ("bootrec", &["fixmbr", "fixboot", "rebuildbcd"], Level::Deny, "rewriting the boot record"),
    ("dism", &["disable-feature", "enable-feature"], Level::Warn, "changing a Windows feature"),
    ("dism", &["add-package", "remove-package"], Level::Warn, "changing an installed package"),
    (
        "dism",
        &["revertpendingactions", "spsuperseded", "startcomponentcleanup", "resetbase", "restorehealth"],
        Level::Warn,
        "changing the component store",
    ),
    (
        "powercfg",
        &[
            "change", "x", "changename", "duplicatescheme", "delete", "d", "deletesetting", "setactive", "s",
            "setacvalueindex", "setdcvalueindex", "import", "export", "setsecuritydescriptor", "hibernate", "h",
            "deviceenablewake", "devicedisablewake", "requestsoverride", "energy", "batteryreport", "sleepstudy",
            "srumutil", "systemsleepdiagnostics", "systempowerreport", "powerthrottling", "provisioningxml", "pxml",
        ],
        Level::Warn,
        "changing the power configuration",
    ),
];

/// Processes Windows does not run without, `.exe` left out.
const CRITICAL: &[&str] = &["explorer", "csrss", "winlogon", "wininit", "lsass", "services", "smss", "svchost", "system"];

/// Index of the wmic verb. Leading switches, the alias, and a where clause are not the verb.
/// `path` and `class` take the next word as the class name.
fn wmic_verb_at(args: &[String]) -> Option<usize> {
    const VERBS: &[&str] = &["get", "list", "call", "set", "create", "delete", "assoc"];
    let is_verb = |s: &str| VERBS.iter().any(|v| s.eq_ignore_ascii_case(v));
    let mut i = 0;
    while args.get(i).is_some_and(|a| a.starts_with('/') || a.starts_with('-')) {
        i += 1;
    }
    if let Some(a) = args.get(i) {
        if !is_verb(a) {
            let meta = a.eq_ignore_ascii_case("path") || a.eq_ignore_ascii_case("class");
            i += 1;
            if meta {
                i += 1;
            }
        }
    }
    if args.get(i).is_some_and(|a| a.eq_ignore_ascii_case("where")) {
        i += 1;
        while args.get(i).is_some_and(|a| !is_verb(a) && !a.starts_with('/') && !a.starts_with('-')) {
            i += 1;
        }
    }
    args.get(i).filter(|a| is_verb(a)).map(|_| i)
}

pub(super) fn admin_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, .. } = *call;
    let row = CHANGES.iter().find(|(program, words, ..)| *program == name && says(args, words));
    // `dism /online /add-package /?` prints the help of `/add-package`.
    let help = || args.iter().any(|a| a.starts_with(['/', '-']) && matches!(op(a).as_str(), "?" | "help"));
    if let Some(&(.., level, change)) = row.filter(|_| name != "dism" || !help()) {
        d.add(level, change.to_string());
    }
    match name {
        "format" | "diskpart" | "mkfs" | "fdisk" | "parted" | "clear-disk" | "format-volume" | "initialize-disk" | "remove-partition" => {
            d.deny(format!("{name} can destroy disks or boot configuration"));
        }
        // No argument, `/enum` and `/v` only list the boot entries.
        "bcdedit" if !args.iter().all(|a| matches!(a.to_ascii_lowercase().as_str(), "/enum" | "/v" | "all" | "active" | "/?")) => {
            d.deny("bcdedit can destroy disks or boot configuration");
        }
        "new-localuser" | "remove-localuser" | "add-localgroupmember" | "enable-psremoting" | "winrm" => {
            d.deny(format!("{name} changes local accounts or remote access"));
        }
        "set-mppreference" => {
            const PROTECTIONS: &[&str] = &["disablerealtimemonitoring", "disableioavprotection", "disablebehaviormonitoring"];
            // `$false` and `0` leave protection on. Any other value, or none, is treated as turning it off.
            let keeps = |v: &str| matches!(v.trim_matches(['"', '\'', '$']).to_ascii_lowercase().as_str(), "false" | "0");
            let turns_off = |(i, word): (usize, &String)| {
                let Some(flag) = word.trim_matches('"').strip_prefix('-').map(str::to_ascii_lowercase) else {
                    return false;
                };
                let (name, value) = flag.split_once(':').unwrap_or((&flag, args.get(i + 1).map_or("", String::as_str)));
                !name.is_empty() && PROTECTIONS.iter().any(|p| p.starts_with(name)) && !keeps(value)
            };
            if args.iter().enumerate().any(turns_off) {
                d.deny("disabling Windows Defender protection");
            } else {
                d.warn("changing Defender preferences");
            }
        }
        "set-executionpolicy" => {
            let policy = ps_values(args, &["executionpolicy", "scope"]).find(|(name, _)| *name != "scope");
            if !policy.is_some_and(|(_, policy)| policy.trim_matches('"').eq_ignore_ascii_case("restricted")) {
                d.warn("widening the PowerShell execution policy");
            }
        }
        "stop-service" | "set-service" | "restart-service" => d.warn("changing a Windows service"),
        "netsh" => {
            let word = |names: &[&str]| args.iter().any(|a| names.contains(&a.to_ascii_lowercase().as_str()));
            let script = args.iter().any(|a| matches!(a.to_ascii_lowercase().split(':').next(), Some("-f" | "/f")));
            let changes = word(&["set", "add", "delete", "reset", "enable", "disable", "off", "install", "uninstall", "exec", "start", "stop"]);
            let display = word(&["show", "dump"]) || says(args, &["?", "help"]);
            if word(&["advfirewall"]) && word(&["set", "off", "disable", "reset"]) {
                d.deny("changing the Windows firewall");
            } else if !display || changes || script {
                d.warn("netsh changes network/system configuration");
            }
        }
        "bcdboot" if args.iter().any(|a| !a.trim_matches('"').starts_with(['/', '-']) || op(a) == "bcdclean") => {
            d.deny("copying critical boot files");
        }
        "gpupdate" if args.is_empty() || args.iter().any(|a| !matches!(op(a).as_str(), "?" | "help")) => {
            d.warn("refreshing group policy");
        }
        // `shutdown /a` aborts one; `/a` next to `/s /r ..` (or inside a `/c` comment) is still a shutdown.
        // No arguments, or only `/?`, displays help. The tool says those are the same.
        "shutdown" if args.iter().all(|a| a.eq_ignore_ascii_case("/a") || a.eq_ignore_ascii_case("-a")) && !args.is_empty() => {}
        "shutdown" if args.iter().all(|a| matches!(op(a).as_str(), "?" | "help")) => {}
        "shutdown" | "restart-computer" | "stop-computer" => {
            d.deny("system shutdown/restart is not an agent action");
        }
        "register-scheduledtask" | "set-scheduledtask" | "unregister-scheduledtask" => d.deny("scheduled-task persistence"),
        "schtasks" => {
            // The operation is a switch (`/create`, `-delete`) that may follow `/s host`.
            let switch = |a: &String| (a.starts_with('/') || a.starts_with('-')) && matches!(op(a).as_str(), "create" | "delete" | "change");
            if args.iter().any(switch) || matches!(op_word(args).as_deref(), Some("create" | "delete" | "change")) {
                d.deny("scheduled-task persistence");
            }
        }
        "sc" if matches!(op_word(args).as_deref(), Some("create" | "delete" | "config")) => {
            d.deny("service create/delete/config");
        }
        "vssadmin" if args.iter().any(|a| a.eq_ignore_ascii_case("delete")) => {
            d.deny("deleting volume shadow copies");
        }
        "vssadmin" if args.iter().any(|a| a.eq_ignore_ascii_case("resize")) => {
            let named = |key: &str| args.iter().any(|a| op(a.trim_matches('"')).split('=').next() == Some(key));
            if named("for") && named("on") && named("maxsize") {
                d.deny("resizing volume shadow storage");
            }
        }
        "cipher" if args.iter().any(|a| a.to_ascii_lowercase().split(':').next() == Some("/w")) => {
            d.deny("wiping free disk space");
        }
        // `at 10:00 x.exe` schedules a task like `schtasks /create`; a bare `at` only lists jobs, `at /?` prints help.
        "at" if !(args.is_empty() || args.len() == 1 && args[0] == "/?") => d.deny("scheduled-task persistence"),
        "wmic" => match wmic_verb_at(args) {
            Some(i)
                if args[i].eq_ignore_ascii_case("call")
                    && args.get(i + 1).is_some_and(|a| a.eq_ignore_ascii_case("create")) =>
            {
                d.deny("wmic process creation");
            }
            Some(i) if matches!(args[i].to_ascii_lowercase().as_str(), "get" | "list" | "assoc") => {}
            None => {}
            _ => d.warn("wmic can modify the system"),
        },
        "net" => {
            let sub = args.iter().find(|a| !a.starts_with('/') && !a.starts_with('-'));
            let adds = args.iter().any(|a| a.eq_ignore_ascii_case("/add"));
            if adds && sub.is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "user" | "localgroup")) {
                d.deny("creating a local account or elevating one");
            }
            const SHARE: &[&str] = &["grant", "users", "unlimited", "remark", "cache"];
            let changes_share = |a: &String| {
                let l = a.to_ascii_lowercase();
                let switch = l.strip_prefix(['/', '-']);
                l.contains('=') || switch.is_some_and(|b| b == "delete" || SHARE.iter().any(|s| b.starts_with(s)))
            };
            if sub.is_some_and(|a| a.eq_ignore_ascii_case("share")) && args.iter().any(changes_share) {
                d.warn("creating or removing a network share");
            }
        }
        "stop-process" | "spps" => {
            // A name counts whatever parameter it belongs to; the 0 of `-ErrorAction 0` is no process.
            let mut names = args.iter().flat_map(|a| match a.split_once(':') {
                Some((flag, value)) if flag.trim_matches('"').starts_with('-') => ps_items(value),
                _ => ps_items(a),
            });
            let mut ids = ps_values(args, &["name", "processname", "id", "processid"]).flat_map(|(_, value)| ps_items(value));
            let critical = |v: &str| CRITICAL.contains(&v.trim_matches('"').to_ascii_lowercase().trim_end_matches(".exe"));
            // System, Idle and the kernel's own pids: stopping them takes the machine down.
            if names.any(critical) || ids.any(|v| v.trim_matches('"').parse::<u32>().is_ok_and(|pid| pid <= 4)) {
                d.deny("stopping a critical Windows process");
            }
        }
        "taskkill" if says(args, &["f"]) => {
            // The name may stand inside a filter, with a star behind it: `/FI "IMAGENAME eq svchost.exe*"`.
            let line = args.join(" ").to_ascii_lowercase();
            let words: Vec<&str> = line.split(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))).filter(|w| !w.is_empty()).collect();
            // Inside a filter `system` is also a plain word: a window title, or the user it spares.
            let system = |i| matches!(words[i..], ["username" | "imagename", "eq", "system", ..] | ["username", "eq", "nt", "authority", "system", ..]);
            let critical = |i| system(i) || words[i].strip_suffix(".exe").is_some_and(|name| CRITICAL.contains(&name));
            if says(args, &["system"]) || (0..words.len()).any(critical) {
                d.deny("force-killing a critical Windows process");
            }
        }
        _ => {}
    }
}
