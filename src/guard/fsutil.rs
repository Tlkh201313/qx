//! `fsutil`, which has one rule for each thing it can change on a volume.

use super::{Call, Decision, op};

pub(super) fn file_and_length(args: &[String], verb: &str) -> bool {
    let extra = |a: &String| {
        let name = op(a.trim_matches('"'));
        name.as_str() != "file" && name != verb
    };
    let digits = |a: &String| {
        let name = op(a.trim_matches('"'));
        !name.is_empty() && name.chars().all(|c| c.is_ascii_digit())
    };
    args.iter().filter(|a| extra(a)).count() >= 2 && args.iter().any(|a| extra(a) && digits(a))
}

pub(super) fn repair_volume_and_number(args: &[String], verb: &str) -> bool {
    let volume = args.iter().any(|a| {
        let t = a.trim_matches('"');
        let name = op(t);
        name != "repair" && name != verb && (t.contains(':') || t.starts_with(r"\\"))
    });
    let number = args.iter().any(|a| {
        let name = op(a.trim_matches('"'));
        let digits = !name.is_empty() && name.chars().all(|c| c.is_ascii_digit());
        let hex = name
            .strip_prefix("0x")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_hexdigit()));
        digits || hex
    });
    volume && number
}

pub(super) fn sets_option_bit(args: &[String], option: &str) -> bool {
    let names: Vec<String> = args.iter().map(|a| op(a.trim_matches('"'))).collect();
    names.windows(2).any(|w| w[0] == option && (w[1] == "0" || w[1] == "1"))
}

pub(super) fn sets_delete_notify(args: &[String]) -> bool {
    let names: Vec<String> = args.iter().map(|a| op(a.trim_matches('"'))).collect();
    let bit = |name: &str| name == "0" || name == "1";
    let fs = |name: &str| name == "ntfs" || name == "refs";
    names.windows(2).any(|w| w[0] == "disabledeletenotify" && bit(&w[1]))
        || names.windows(3).any(|w| w[0] == "disabledeletenotify" && fs(&w[1]) && bit(&w[2]))
}

pub(super) fn sets_short_name_creation(args: &[String]) -> bool {
    let names: Vec<String> = args.iter().map(|a| op(a.trim_matches('"'))).collect();
    let state = |name: &str| matches!(name, "0" | "1" | "2" | "3");
    let bit = |name: &str| name == "0" || name == "1";
    let volume = |name: &str| name.contains(':') || name.starts_with(r"\\");
    let behavior = names.windows(2).any(|w| w[0] == "disable8dot3" && state(&w[1]))
        || names.windows(3).any(|w| w[0] == "disable8dot3" && volume(&w[1]) && bit(&w[2]));
    let direct = names.windows(3).any(|w| w[0] == "8dot3name" && w[1] == "set" && state(&w[2]))
        || names
            .windows(4)
            .any(|w| w[0] == "8dot3name" && w[1] == "set" && volume(&w[2]) && bit(&w[3]));
    behavior || direct
}

pub(super) fn sets_state_nibble(args: &[String], option: &str) -> bool {
    let names: Vec<String> = args.iter().map(|a| op(a.trim_matches('"'))).collect();
    names.windows(2).any(|w| {
        w[0] == option
            && matches!(w[1].as_str(), "0" | "1" | "2" | "3" | "0x0" | "0x1" | "0x2" | "0x3")
    })
}

pub(super) fn sets_spot_corruption(args: &[String]) -> bool {
    let names: Vec<String> = args.iter().map(|a| op(a.trim_matches('"'))).collect();
    names.windows(2).any(|w| w[0] == "disablespotcorruptionhandling" && spot_mask(&w[1]))
}

pub(super) fn spot_mask(name: &str) -> bool {
    let value = if let Some(rest) = name.strip_prefix("0x") {
        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_hexdigit()) {
            return false;
        }
        u32::from_str_radix(rest, 16).ok()
    } else if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
        name.parse().ok()
    } else {
        None
    };
    value.is_some_and(|n| n <= 15)
}

pub(super) fn sets_symlink_evaluation(args: &[String]) -> bool {
    args.iter().any(|a| op(a.trim_matches('"')) == "symlinkevaluation")
        && args.iter().any(|a| {
            let name = op(a.trim_matches('"'));
            !matches!(name.as_str(), "behavior" | "set" | "symlinkevaluation")
        })
}

pub(super) fn fsutil_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, .. } = *call;
    match name {
        "fsutil"
            if args.iter().any(|a| op(a) == "deletejournal")
                && args.iter().any(|a| {
                    let t = a.trim_matches('"');
                    (t.starts_with('/') || t.starts_with('-')) && matches!(op(a).as_str(), "d" | "n")
                })
                && args.iter().any(|a| {
                    let t = a.trim_matches('"');
                    !t.starts_with(['/', '-']) && !matches!(op(a).as_str(), "usn" | "deletejournal")
                }) =>
        {
            d.deny("deleting a usn journal");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "createjournal")
                && args.iter().any(|a| {
                    let t = a.trim_matches('"');
                    let name = op(t);
                    !matches!(name.as_str(), "usn" | "createjournal")
                        && !name.starts_with("m=")
                        && !name.starts_with("a=")
                        && (t.contains(':') || t.starts_with(r"\\"))
                }) =>
        {
            d.deny("creating a usn journal");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "enablerangetracking")
                && args.iter().any(|a| {
                    let t = a.trim_matches('"');
                    let name = op(t);
                    !matches!(name.as_str(), "usn" | "enablerangetracking")
                        && !name.starts_with("c=")
                        && !name.starts_with("s=")
                        && (t.contains(':') || t.starts_with(r"\\"))
                }) =>
        {
            d.deny("changing usn range tracking");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "setzerodata")
                && args.iter().any(|a| op(a.trim_matches('"')).starts_with("offset="))
                && args.iter().any(|a| op(a.trim_matches('"')).starts_with("length="))
                && args.iter().any(|a| {
                    let name = op(a.trim_matches('"'));
                    !matches!(name.as_str(), "file" | "setzerodata")
                        && !name.starts_with("offset=")
                        && !name.starts_with("length=")
                }) =>
        {
            d.deny("zeroing file data");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "seteof") && file_and_length(args, "seteof") =>
        {
            d.deny("setting a file end");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "setvaliddata") && file_and_length(args, "setvaliddata") =>
        {
            d.deny("setting valid file data");
        }
        "fsutil" if args.iter().any(|a| op(a) == "setshortname") => {
            let extras = args.iter().filter(|a| {
                let name = op(a.trim_matches('"'));
                !matches!(name.as_str(), "file" | "setshortname")
            });
            if extras.count() >= 2 {
                d.deny("setting a short file name");
            }
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "createnew") && file_and_length(args, "createnew") =>
        {
            d.deny("creating a file");
        }
        "fsutil" if args.iter().any(|a| op(a) == "setcasesensitiveinfo") => {
            let extras = args.iter().filter(|a| {
                let name = op(a.trim_matches('"'));
                !matches!(name.as_str(), "file" | "setcasesensitiveinfo")
            });
            if extras.count() >= 1 {
                d.deny("setting case sensitivity");
            }
        }
        "fsutil" if args.iter().any(|a| op(a) == "setstrictlysequential") => {
            let extras = args.iter().filter(|a| {
                let name = op(a.trim_matches('"'));
                !matches!(name.as_str(), "file" | "setstrictlysequential")
            });
            if extras.count() >= 1 {
                d.deny("marking a file strictly sequential");
            }
        }
        "fsutil" if args.iter().any(|a| op(a) == "optimizemetadata") => {
            let display = args.iter().any(|a| {
                let t = a.trim_matches('"');
                (t.starts_with('/') || t.starts_with('-')) && op(a) == "a"
            });
            let file = args.iter().any(|a| {
                let t = a.trim_matches('"');
                let name = op(t);
                !matches!(name.as_str(), "file" | "optimizemetadata") && !t.starts_with(['/', '-'])
            });
            if file && !display {
                d.deny("optimizing file metadata");
            }
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "repair")
                && args.iter().any(|a| op(a) == "set")
                && repair_volume_and_number(args, "set") =>
        {
            d.deny("setting repair state");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "repair")
                && args.iter().any(|a| op(a) == "initiate")
                && repair_volume_and_number(args, "initiate") =>
        {
            d.deny("initiating a file repair");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_option_bit(args, "bugcheckoncorrupt") =>
        {
            d.deny("setting a corrupt-volume bugcheck");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_option_bit(args, "encryptpagingfile") =>
        {
            d.deny("setting paging-file encryption");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_option_bit(args, "disableencryption") =>
        {
            d.deny("setting file encryption");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_option_bit(args, "disablecompression") =>
        {
            d.deny("setting file compression");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_option_bit(args, "disablecompressionlimit") =>
        {
            d.deny("setting the compression limit");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_option_bit(args, "allowextchar") =>
        {
            d.deny("setting extended short names");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_delete_notify(args) =>
        {
            d.deny("setting delete notification");
        }
        "fsutil" if sets_short_name_creation(args) => {
            d.deny("setting 8.3 name creation");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_state_nibble(args, "disablelastaccess") =>
        {
            d.deny("setting last access updates");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_state_nibble(args, "disablefilemetadataoptimization") =>
        {
            d.deny("setting file metadata optimization");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_spot_corruption(args) =>
        {
            d.deny("setting spot corruption handling");
        }
        "fsutil"
            if args.iter().any(|a| op(a) == "behavior")
                && args.iter().any(|a| op(a) == "set")
                && sets_symlink_evaluation(args) =>
        {
            d.deny("setting symlink evaluation");
        }
        _ => {}
    }
}
