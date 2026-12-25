//! Event logs.

use super::path::deny_if_protected;
use super::ps::ps_values;
use super::{Call, Decision, only_reports, op, operands_after, says};
use std::path::Path;

/// What `Limit-EventLog` sets.
const LIMITS: &[&str] = &["maximumsize", "overflowaction", "retentiondays"];

pub(super) fn log_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    match name {
        "wevtutil" => check_wevtutil(args, cwd, d),
        "clear-eventlog" | "limit-eventlog" if only_reports(args) => {}
        "clear-eventlog" if args.iter().any(|a| !a.starts_with('-')) || ps_values(args, &["logname"]).next().is_some() => {
            d.deny("clearing an event log");
        }
        "limit-eventlog" if ps_values(args, LIMITS).any(|(name, _)| !name.is_empty()) => d.warn("changing an event log"),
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
