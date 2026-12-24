//! Event logs.

use super::path::deny_if_protected;
use super::{Call, Decision, op};

pub(super) fn log_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    match name {
        "wevtutil"
            if args.iter().enumerate().any(|(i, a)| {
                (op(a) == "cl" || op(a) == "clear-log")
                    && args.iter().skip(i + 1).any(|n| {
                        let raw = n.trim_matches('"');
                        !raw.starts_with(['/', '-'])
                    })
            }) =>
        {
            d.deny("clearing an event log");
        }
        "wevtutil"
            if args.iter().enumerate().any(|(i, a)| {
                let set = op(a) == "sl" || op(a) == "set-log";
                let named = args.iter().skip(i + 1).any(|n| !n.trim_matches('"').starts_with(['/', '-']));
                let config = args.iter().any(|n| {
                    let body = op(n);
                    body == "c" || body == "config" || body.starts_with("c:") || body.starts_with("config:")
                });
                set && (named || config)
            }) =>
        {
            d.warn("changing an event log");
        }
        "wevtutil"
            if args.iter().enumerate().any(|(i, a)| {
                let verb = op(a);
                (verb == "im"
                    || verb == "install-manifest"
                    || verb == "um"
                    || verb == "uninstall-manifest")
                    && args
                        .iter()
                        .skip(i + 1)
                        .any(|n| !n.trim_matches('"').starts_with(['/', '-']))
            }) =>
        {
            d.warn("changing an event manifest");
        }
        "wevtutil"
            if args.iter().any(|a| matches!(op(a).as_str(), "epl" | "export-log")) =>
        {
            let dest = args
                .iter()
                .skip_while(|a| !matches!(op(a).as_str(), "epl" | "export-log"))
                .skip(1)
                .filter(|n| !n.trim_matches('"').starts_with(['/', '-']))
                .nth(1);
            if let Some(dest) = dest {
                deny_if_protected(dest.trim_matches('"'), cwd, d);
            }
        }
        "wevtutil"
            if args.iter().any(|a| matches!(op(a).as_str(), "al" | "archive-log")) =>
        {
            let file = args
                .iter()
                .skip_while(|a| !matches!(op(a).as_str(), "al" | "archive-log"))
                .skip(1)
                .find(|n| !n.trim_matches('"').starts_with(['/', '-']));
            if let Some(file) = file {
                deny_if_protected(file.trim_matches('"'), cwd, d);
            }
        }
        "clear-eventlog"
            if args
                .iter()
                .take_while(|a| *a != "--")
                .any(|a| a.eq_ignore_ascii_case("-whatif") || a.eq_ignore_ascii_case("-whatif:$true")) => {}
        "clear-eventlog"
            if args.iter().any(|a| {
                if a == "--" || a.starts_with(['-', '/']) {
                    return op(a).strip_prefix("logname:").is_some_and(|v| !v.is_empty());
                }
                true
            }) =>
        {
            d.deny("clearing an event log");
        }
        "limit-eventlog"
            if args
                .iter()
                .take_while(|a| *a != "--")
                .any(|a| a.eq_ignore_ascii_case("-whatif") || a.eq_ignore_ascii_case("-whatif:$true")) => {}
        "limit-eventlog"
            if args.iter().any(|a| {
                let body = op(a);
                body == "maximumsize"
                    || body.starts_with("maximumsize:")
                    || body == "overflowaction"
                    || body.starts_with("overflowaction:")
                    || body == "retentiondays"
                    || body.starts_with("retentiondays:")
            }) =>
        {
            d.warn("changing an event log");
        }
        _ => {}
    }
}
