//! Event logs.

use super::path::deny_if_protected;
use super::{Call, Decision, only_reports, op, operands_after, says};
use std::path::Path;

pub(super) fn log_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    // The name of a switch, without the value a colon joins to it.
    let switch = |a: &String| op(a).split(':').next().unwrap_or("").to_string();
    match name {
        "wevtutil" => check_wevtutil(args, cwd, d),
        "clear-eventlog" | "limit-eventlog" if only_reports(args) => {}
        "clear-eventlog"
            if args.iter().any(|a| !a.starts_with(['-', '/']) || op(a).strip_prefix("logname:").is_some_and(|v| !v.is_empty())) =>
        {
            d.deny("clearing an event log");
        }
        "limit-eventlog" if args.iter().any(|a| matches!(switch(a).as_str(), "maximumsize" | "overflowaction" | "retentiondays")) => {
            d.warn("changing an event log");
        }
        _ => {}
    }
}

/// Each verb of `wevtutil` has a short and a long name.
fn check_wevtutil(args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let operands = |verbs: &[&str]| operands_after(args, verbs);
    let config = || args.iter().any(|a| matches!(op(a).split(':').next(), Some("c" | "config")));
    if !operands(&["cl", "clear-log"]).is_empty() {
        d.deny("clearing an event log");
    } else if !operands(&["sl", "set-log"]).is_empty() || says(args, &["sl", "set-log"]) && config() {
        d.warn("changing an event log");
    } else if !operands(&["im", "install-manifest", "um", "uninstall-manifest"]).is_empty() {
        d.warn("changing an event manifest");
    }
    // The file a log is written to.
    if let Some(copy) = operands(&["epl", "export-log"]).get(1) {
        deny_if_protected(copy, cwd, d);
    }
    if let Some(archive) = operands(&["al", "archive-log"]).first() {
        deny_if_protected(archive, cwd, d);
    }
}
