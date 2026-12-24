//! Windows administration: disks, boot, accounts, services, Defender, the firewall, tasks and processes.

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

/// Index of the wmic verb. Leading switches, the alias, and a where clause are not the verb.
/// `path` and `class` take the next word as the class name.
pub(super) fn wmic_verb_at(args: &[String]) -> Option<usize> {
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

/// `-Name:lsass` is one token. The value is the part after the colon; anything else is the whole word.
pub(super) fn switch_value(a: &str) -> &str {
    let a = a.trim_matches('"');
    match a.strip_prefix('-').and_then(|s| s.split_once(':')) {
        Some((_, v)) => v.trim_matches('"'),
        None => a,
    }
}

pub(super) fn defender_disable_name(name: &str) -> bool {
    matches!(
        name,
        "disablerealtimemonitoring" | "disableioavprotection" | "disablebehaviormonitoring" | "disablerealtime"
    )
}

/// `$false` and `0` leave protection on. Any other value, or none, is treated as turning it off.
pub(super) fn defender_keeps_protection(v: &str) -> bool {
    let v = v.trim_matches(|c: char| c == '"' || c == '\'');
    let v = v.trim_start_matches('$');
    matches!(v.to_ascii_lowercase().as_str(), "false" | "0")
}

/// The policy `Set-ExecutionPolicy` names: a colon value, the argument after `-ExecutionPolicy`, or a bare policy word.
pub(super) fn named_execution_policy(args: &[String]) -> Option<String> {
    let known = |s: &str| {
        matches!(s, "restricted" | "allsigned" | "remotesigned" | "unrestricted" | "bypass" | "default" | "undefined")
    };
    for (i, a) in args.iter().enumerate() {
        let t = a.trim_matches('"');
        if let Some(body) = t.strip_prefix('-') {
            if let Some((name, val)) = body.split_once(':') {
                if name.eq_ignore_ascii_case("executionpolicy") {
                    return Some(val.trim_matches('"').to_ascii_lowercase());
                }
            } else if body.eq_ignore_ascii_case("executionpolicy") {
                if let Some(v) = args.get(i + 1) {
                    return Some(v.trim_matches('"').to_ascii_lowercase());
                }
            }
        } else if known(&t.to_ascii_lowercase()) {
            return Some(t.to_ascii_lowercase());
        }
    }
    None
}

pub(super) fn admin_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, .. } = *call;
    let row = CHANGES.iter().find(|(program, words, ..)| *program == name && says(args, words));
    // `dism /online /add-package /?` prints the help of `/add-package`.
    if let Some(&(.., level, change)) = row.filter(|_| name != "dism" || !says(args, &["?", "help"])) {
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
            let mut deny = false;
            let mut i = 0;
            while i < args.len() {
                let trimmed = args[i].trim_matches('"');
                if let Some(body) = trimmed.strip_prefix('-') {
                    let (name, inline) = match body.split_once(':') {
                        Some((n, v)) => (n, Some(v)),
                        None => (body, None),
                    };
                    if defender_disable_name(&name.to_ascii_lowercase()) {
                        let value = inline.or_else(|| args.get(i + 1).map(|s| s.as_str()));
                        if !value.is_some_and(defender_keeps_protection) {
                            deny = true;
                            break;
                        }
                        if inline.is_none() {
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            if deny {
                d.deny("disabling Windows Defender protection");
            } else {
                d.warn("changing Defender preferences");
            }
        }
        "set-executionpolicy" if named_execution_policy(args).as_deref() != Some("restricted") => {
            d.warn("widening the PowerShell execution policy");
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
            const CRITICAL: &[&str] = &["explorer", "csrss", "winlogon", "wininit", "lsass", "services", "smss", "svchost", "system"];
            let names = args.iter().flat_map(|a| switch_value(a).split(',')).map(str::to_ascii_lowercase);
            let by_name = names.clone().any(|n| CRITICAL.contains(&n.trim_end_matches(".exe")));
            // System, Idle and the kernel's own pids: stopping them takes the machine down.
            let by_id = args.windows(2).any(|w| {
                matches!(w[0].to_ascii_lowercase().as_str(), "-id" | "-processid") && w[1].parse::<u32>().is_ok_and(|n| n <= 4)
            }) || args.iter().any(|a| {
                let t = a.trim_matches('"');
                let Some((name, val)) = t.strip_prefix('-').and_then(|s| s.split_once(':')) else { return false };
                matches!(name.to_ascii_lowercase().as_str(), "id" | "processid")
                    && val.trim_matches('"').parse::<u32>().is_ok_and(|n| n <= 4)
            });
            if by_name || by_id {
                d.deny("stopping a critical Windows process");
            }
        }
        "taskkill" => {
            let j = args.join(" ").to_ascii_lowercase();
            const CRITICAL: &[&str] = &[
                "explorer.exe",
                "csrss.exe",
                "winlogon.exe",
                "wininit.exe",
                "lsass.exe",
                "services.exe",
                "smss.exe",
                "svchost.exe",
            ];
            let force = args.iter().any(|a| matches!(a.to_ascii_lowercase().as_str(), "/f" | "-f"));
            let listed = CRITICAL.iter().any(|p| j.contains(p));
            let system = args.iter().any(|a| matches!(a.to_ascii_lowercase().as_str(), "system" | "system.exe"));
            if force && (listed || system) {
                d.deny("force-killing a critical Windows process");
            }
        }
        _ => {}
    }
}
