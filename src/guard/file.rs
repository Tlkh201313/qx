//! Programs that delete, move, link, write or change the rights of files.

use super::lex::{QUOTED_DASH, braces};
use super::path::{absolutize, allowed_root, deny_hardlink, deny_if_protected, deny_move, is_drive_root, norm, peel, protected, under};
use super::ps::{COMMON, ps_items, ps_loose, ps_paths, ps_values};
use super::registry::is_reg_hive;
use super::vars::unresolved_var;
use super::{Call, Decision, Shell, base_name, only_reports, origin, shell};
use std::collections::HashSet;
use std::path::Path;

/// A cmd.exe switch such as `/Y`, `/-Y` or `/Nu`: a slash and one or two letters, optionally after a `-`.
fn cmd_switch(a: &str) -> bool {
    a.strip_prefix('/').is_some_and(|r| {
        let r = r.strip_prefix('-').unwrap_or(r);
        (1..=2).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphabetic())
    })
}

/// The target-directory values and the plain operands of a copy/move line. Only GNU `cp`/`mv` take
/// `-t DIR`; it may sit in a short cluster (`-rt DIR`, `-tDIR`) the way getopt reads one: `t` (or `S`)
/// takes the rest of the cluster, or the next word when nothing follows it.
fn gnu_operands<'a>(name: &str, args: &'a [String]) -> (Vec<&'a str>, Vec<&'a String>) {
    let gnu = matches!(name, "cp" | "mv" | "ln");
    let (mut dirs, mut ops) = (Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            ops.extend(it);
            break;
        }
        if !a.starts_with('-') {
            ops.push(a);
        } else if !gnu {
            continue;
        } else if let Some(v) = a.strip_prefix("--target-directory=") {
            dirs.push(v);
        } else if a == "--target-directory" {
            dirs.extend(it.next().map(String::as_str));
        } else if !a.starts_with("--") {
            let c = &a[1..];
            if let Some(i) = c.find(['t', 'S']) {
                let value = match &c[i + 1..] {
                    "" => it.next().map(String::as_str),
                    rest => Some(rest),
                };
                if c.as_bytes()[i] == b't' {
                    dirs.extend(value);
                }
            }
        }
    }
    (dirs, ops)
}

/// Sources and destinations of PowerShell `Copy-Item`, `Move-Item` and `Rename-Item` calls.
fn ps_copy_move_operands<'a>(values: impl Iterator<Item = (&'static str, &'a str)>, rename: bool) -> (Vec<&'a str>, Vec<&'a str>) {
    let (mut srcs, mut dsts, mut pos) = (Vec::new(), Vec::new(), Vec::new());
    for (name, value) in values {
        match name {
            "" => pos.push(value),
            "destination" | "newname" => dsts.push(value),
            _ => srcs.push(value),
        }
    }
    if !rename && dsts.is_empty() && srcs.is_empty() && pos.len() > 1 {
        dsts.extend(pos.pop());
    }
    // One of the two is named: the words without a name are the other.
    if rename || !dsts.is_empty() || srcs.is_empty() {
        srcs.extend(pos);
    } else {
        dsts.extend(pos);
    }
    (srcs, dsts)
}

fn check_copy_move_item(name: &str, args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let rename = matches!(name, "rename-item" | "rni");
    // `-d` is a path only where there is a `-Destination`: to Rename-Item it is `-Debug`.
    let names: &[&str] = if rename {
        &["path", "literalpath", "lp", "pspath", "newname"]
    } else {
        &["path", "literalpath", "lp", "pspath", "destination"]
    };
    let bound = ps_values(args, names).filter(|(_, value)| !value.is_empty());
    // The old reading took `-Destination` for a path in Rename-Item too, and refuses what it refused.
    let loose_names: &[(&str, usize)] = if rename {
        &[("path", 3), ("literalpath", 3), ("lp", 2), ("pspath", 6), ("destination", 3), ("newname", 7)]
    } else {
        &[("path", 3), ("literalpath", 3), ("lp", 2), ("pspath", 6), ("destination", 3)]
    };
    let loose = ps_loose(args, loose_names, &[COMMON, &["exclude", "filter", "fromsession", "include", "tosession"]], true);
    let mut readings = vec![ps_copy_move_operands(bound, rename), ps_copy_move_operands(loose, rename)];
    readings.dedup();
    for (srcs, dsts) in readings {
        for dst in dsts {
            deny_if_protected(dst, cwd, d);
        }
        if !matches!(name, "copy-item" | "cpi") {
            for s in srcs.into_iter().flat_map(ps_items) {
                deny_move(s, cwd, d);
            }
        }
    }
}

/// `find ... -delete` and `find ... -exec rm` remove every match: warn, and deny from a root or system dir.
fn check_find(args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let deletes = args.iter().any(|a| a == "-delete")
        || args.windows(2).any(|w| {
            matches!(w[0].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                && matches!(base_name(&w[1]).as_str(), "rm" | "rmdir" | "del" | "unlink" | "shred")
        });
    if !deletes {
        return;
    }
    d.warn("find deletes every match");
    // Global options come before the starting points: `-H`, `-L`, `-P`, `-O<n>`, `-D <opts>`.
    let mut first = 0;
    while let Some(a) = args.get(first) {
        match a.as_str() {
            "-H" | "-L" | "-P" => first += 1,
            "-D" => first += 2,
            o if o.starts_with("-O") || o.starts_with("-D") => first += 1,
            _ => break,
        }
    }
    for s in args[first.min(args.len())..].iter().take_while(|a| !a.starts_with('-') && !matches!(a.as_str(), "(" | "!")) {
        if s == "/" || s == "\\" || is_drive_root(s) {
            d.deny("refusing to delete a filesystem root");
        // No cwd: `.` and a parent are ordinary starting points for a filtered find.
        } else if let Some(r) = protected(&absolutize(s, cwd), None) {
            d.deny(format!("refusing to delete under {r}: {s}"));
        }
    }
}

fn check_ln(args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let (dirs, ops) = gnu_operands("ln", args);
    for dir in &dirs {
        deny_if_protected(dir, cwd, d);
    }
    if dirs.is_empty() {
        if ops.len() >= 2 {
            deny_if_protected(ops[ops.len() - 1], cwd, d);
        } else if ops.len() == 1 {
            deny_if_protected(".", cwd, d);
        }
    }
    let symbolic = args.iter().take_while(|a| a.as_str() != "--").any(|a| {
        if a == "--symbolic" {
            return true;
        }
        let Some(c) = a.strip_prefix('-').filter(|c| !c.starts_with('-')) else {
            return false;
        };
        let flags = match c.find(['t', 'S']) {
            Some(i) => &c[..i],
            None => c,
        };
        flags.contains('s')
    });
    if !symbolic {
        let srcs = if !dirs.is_empty() || ops.len() == 1 {
            &ops[..]
        } else {
            ops.split_last().map_or(&[][..], |(_, s)| s)
        };
        for s in srcs {
            deny_hardlink(s, cwd, d);
        }
    }
}

fn check_mklink(args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let hardlink = args.iter().any(|a| a.trim_matches('"').eq_ignore_ascii_case("/h"));
    let pos: Vec<&str> = args
        .iter()
        .map(|a| a.trim_matches('"'))
        .filter(|a| !matches!(a.to_ascii_lowercase().as_str(), "/d" | "/h" | "/j"))
        .collect();
    if let Some(link) = pos.first() {
        deny_if_protected(link, cwd, d);
    }
    if hardlink {
        if let Some(target) = pos.get(1) {
            deny_hardlink(target, cwd, d);
        }
    }
}

fn check_new_item<'a>(values: impl Iterator<Item = (&'static str, &'a str)>, cwd: Option<&Path>, d: &mut Decision) {
    let (mut paths, mut names, mut targets, mut hardlink) = (Vec::new(), Vec::new(), Vec::new(), false);
    for (name, value) in values.filter(|(_, value)| !value.is_empty()) {
        match name {
            "name" => names.push(value),
            "itemtype" | "type" => hardlink |= value.eq_ignore_ascii_case("hardlink"),
            "value" | "target" => targets.push(value),
            _ => paths.push(value),
        }
    }
    if paths.is_empty() {
        for n in &names {
            deny_if_protected(n, cwd, d);
        }
    } else {
        for p in paths.iter().flat_map(|p| p.split(',')) {
            deny_if_protected(p, cwd, d);
            if !names.is_empty() {
                let base = absolutize(p, cwd);
                for n in &names {
                    deny_if_protected(n, Some(&base), d);
                }
            }
        }
    }
    if hardlink {
        for v in &targets {
            deny_hardlink(v, cwd, d);
        }
    }
}

fn check_takeown(args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    let mut named = false;
    let mut blocked = false;
    for (i, a) in args.iter().enumerate() {
        let raw = a.trim_matches('"');
        let body = raw.strip_prefix(['/', '-']).unwrap_or(raw);
        let (key, inline) = match body.split_once(':') {
            Some((k, v)) => (k, Some(v.trim_matches('"'))),
            None => (body, None),
        };
        if !key.eq_ignore_ascii_case("f") {
            continue;
        }
        named = true;
        let file = match inline {
            Some(v) if !v.is_empty() => Some(v),
            Some(_) => None,
            None => args.get(i + 1).map(|s| s.trim_matches('"')),
        };
        if let Some(r) = file.and_then(|t| protected(&absolutize(t, cwd), cwd)) {
            d.deny(format!("refusing to take ownership of {r}"));
            blocked = true;
        }
    }
    if named && !blocked {
        d.warn("changing file ownership");
    }
}

fn check_icacls(args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    fn icacls_switch(a: &str) -> Option<String> {
        let s = a.trim_matches('"');
        let body = s.strip_prefix('/').or_else(|| s.strip_prefix('-'))?;
        let key = body.split(':').next().unwrap_or(body);
        (!key.is_empty() && key.bytes().all(|b| b.is_ascii_alphabetic() || b == b'?'))
            .then(|| key.to_ascii_lowercase())
    }
    let (mut target, mut changes, mut i) = (None, false, 0);
    while i < args.len() {
        if let Some(sw) = icacls_switch(&args[i]) {
            if sw == "save" {
                if let Some(out) = args.get(i + 1) {
                    deny_if_protected(out.trim_matches('"'), cwd, d);
                    i += 2;
                    continue;
                }
            } else if matches!(
                sw.as_str(),
                "grant"
                    | "deny"
                    | "remove"
                    | "setowner"
                    | "reset"
                    | "restore"
                    | "inheritance"
                    | "setintegritylevel"
                    | "substitute"
            ) {
                changes = true;
            }
        } else if target.is_none() {
            target = Some(args[i].trim_matches('"'));
        }
        i += 1;
    }
    if changes {
        d.warn("changing file permissions");
        if let Some(t) = target {
            let s = norm(&absolutize(t, cwd));
            if (s.len() == 2 && s.ends_with(':')) || t == "/" || t == "\\" {
                d.deny("refusing to change permissions on a filesystem root");
            } else {
                deny_if_protected(t, cwd, d);
            }
        }
    }
}

const EXPRESSION: &str = "delete target is an expression qx cannot evaluate; pass an explicit path";

pub(super) fn destructive(name: &str, args: &[String], cwd: Option<&Path>, d: &mut Decision) {
    // PowerShell reads `a,b` as a list of paths, and runs `rm`/`del`/`rd`/`rmdir`/`erase` as Remove-Item.
    let ps = matches!(name, "remove-item" | "ri") || shell() == Shell::Ps;
    // cmd-style switches (/s /q /f) are not paths, but the value of a parameter is: `rd -Path:/Windows`.
    let switches = matches!(name, "del" | "erase" | "rd" | "rmdir");
    let is_path = |(name, a): &(&str, &str)| !(switches && name.is_empty() && a.starts_with('/'));
    let names: &[(&str, usize)] = if ps { &[("path", 3), ("literalpath", 3), ("lp", 2), ("pspath", 6)] } else { &[] };
    // Each word by itself: which one is the value of another parameter is not certain.
    let words = args.iter().flat_map(|a| ps_loose(std::slice::from_ref(a), names, &[], true)).filter(is_path);
    let words: Vec<&str> = words.map(|(_, a)| a).collect();
    let mut targets: Vec<&str> = if ps { ps_paths(args, &["path", "literalpath", "lp", "pspath"]).filter(is_path).map(|(_, path)| path).collect() } else { Vec::new() };

    // `... | xargs rm -rf` or `... | Remove-Item -Exclude x`: the paths come from a pipe, so none can be checked.
    // `-Recurse,x` and `-Exclude"a b"` look like targets and are none.
    let from_pipe = words.is_empty() || ps && targets.iter().all(|t| t.starts_with('-'));
    // `-Credential:(New-Object A b)`: the rest of the expression looks like a target.
    let cut = |a: &String| a.starts_with('-') && a.matches(['(', '[']).count() > a.matches([')', ']']).count();
    if ps && args.iter().any(cut) {
        d.deny(EXPRESSION);
        return;
    }
    targets.extend(words);
    if from_pipe || targets.contains(&"{}") {
        d.deny("delete takes its targets from a pipe; qx cannot check them, pass explicit paths");
        return;
    }
    let mut seen = HashSet::new();
    targets.retain(|t| seen.insert(*t));
    let targets: Vec<String> = targets
        .iter()
        .flat_map(|t| braces(&t.replace(QUOTED_DASH, "-")))
        .flat_map(|t| if ps { t.split(',').map(String::from).collect() } else { vec![t] })
        .collect();
    for t in &targets {
        // `$(pwd)`, `` `pwd` ``: peeled below to a bare word, but the shell runs it and deletes its output.
        let t_trim = t.trim();
        let sub = t_trim.starts_with("$(") || t_trim.starts_with("@(") || t_trim.starts_with('`');
        let raw = peel(t);
        if sub && !raw.starts_with('$') && !raw.starts_with('~') {
            d.deny(EXPRESSION);
            continue;
        }
        if raw.is_empty() {
            continue;
        }
        // `(Join-Path ..)`, `($env:X + "\x")`: a PowerShell expression, so the real path is unknown.
        if raw.starts_with('(') || raw.starts_with("$(") || raw.starts_with("@(") {
            d.deny(EXPRESSION);
            continue;
        }
        if raw == "/"|| raw == "\\" || is_drive_root(raw) {
            d.deny("refusing to delete a filesystem root");
            continue;
        }
        if is_reg_hive(raw) {
            d.deny("deleting registry keys");
            continue;
        }

        let path = absolutize(raw, cwd);
        if unresolved_var(&path.to_string_lossy()) {
            d.warn(format!("delete target names a variable qx cannot resolve: {raw}"));
            continue;
        }

        if raw.contains('*') || raw.contains('?') {
            let at_root = raw == "/*" || raw == "\\*" || path.parent().is_some_and(|p| is_drive_root(&p.to_string_lossy()));
            // `~/*` and `../*` empty a protected directory; `*.log` or `./*` in the cwd is ordinary cleanup.
            // `cd .. && rm -rf *` empties a parent of the workspace, even though it is "the current directory" by then.
            let empties_protected = path.file_name().is_some_and(|n| n == "*")
                && path.parent().is_some_and(|p| {
                    let p_holds_origin = origin().is_some_and(|o| norm(&o).starts_with(&(norm(p) + "\\")));
                    p_holds_origin || protected(p, cwd).is_some_and(|r| r != "the current directory")
                });
            if at_root || empties_protected || protected(&path, cwd).is_some() {
                d.deny(format!("wildcard deletion in a protected location: {}", path.display()));
            } else {
                d.warn(format!("wildcard deletion: {raw}"));
            }
            continue;
        }

        if let Some(reason) = protected(&path, cwd) {
            d.deny(format!("refusing to delete {reason}: {}", path.display()));
            continue;
        }
        if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".git")) {
            d.warn("deleting .git loses the repository's history");
        }

        if let Some(c) = cwd {
            let ps = norm(&path);
            let cs = norm(c);
            let tmp = norm(&std::env::temp_dir());
            let in_temp = ps.starts_with(&(tmp.trim_end_matches('\\').to_string() + "\\"));
            if !under(&ps, &cs) && !in_temp && !allowed_root(&path) {
                d.warn(format!("deleting outside the workspace: {}", path.display()));
            }
        }
    }
}

/// The programs that delete what they are given: `file_rules` sends them to `destructive`, their operands keep the
/// `LITERAL_DOLLAR` mark, and after a `cd` qx cannot resolve they may not empty the directory.
pub(super) const DELETES: &[&str] = &["rm", "del", "erase", "rd", "rmdir", "remove-item", "ri"];

pub(super) fn file_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    match name {
        "remove-item" | "ri" if only_reports(args) => {}
        _ if DELETES.contains(&name) => destructive(name, args, cwd, d),
        "find" => check_find(args, cwd, d),
        "cp" | "copy" | "mv" | "move" | "ren" | "rename" => {
            // cmd's `copy`/`move` take `/Y`-style switches after the destination; for `cp`/`mv`
            // `/c` is a Git Bash drive root, so only these two names skip them.
            let cmd_style = matches!(name, "copy" | "move");
            if let Some(dst) = args.iter().rev().find(|a| !(a.starts_with('-') || cmd_style && cmd_switch(a))) {
                deny_if_protected(dst, cwd, d);
            }
            // GNU `-t DIR`, `-rtDIR` and `--target-directory[=]DIR` name the destination too.
            let (dirs, ops) = gnu_operands(name, args);
            for dir in &dirs {
                deny_if_protected(dir, cwd, d);
            }
            // Moving a protected path away destroys it just like deleting it (cmd's `/Y` is a switch).
            let rename = matches!(name, "ren" | "rename");
            if rename || matches!(name, "mv" | "move") {
                let pos: Vec<&String> = ops
                    .into_iter()
                    .filter(|a| !((a.starts_with('/') && a.len() == 2) || (cmd_style && cmd_switch(a))))
                    .collect();
                // With `-t DIR` every operand is a source; otherwise the last one is the destination.
                // A rename's new name is a bare name: judge every operand.
                let srcs = if rename || !dirs.is_empty() { &pos[..] } else { pos.split_last().map_or(&[][..], |(_, s)| s) };
                for s in srcs {
                    deny_move(s, cwd, d);
                }
            }
        }
        "copy-item" | "cpi" | "move-item" | "mi" | "rename-item" | "rni" => check_copy_move_item(name, args, cwd, d),
        "ln" => check_ln(args, cwd, d),
        "mklink" if !args.iter().any(|a| a.trim_matches('"') == "/?") => check_mklink(args, cwd, d),
        "set-content" | "add-content" | "ac" | "out-file" | "tee" | "tee-object" | "set-acl" | "clear-content" | "clc" => {
            match name {
                "set-acl" => d.warn("changing file permissions"),
                // In place: no recycle bin, no undo.
                "clear-content" | "clc" => d.warn("Clear-Content empties files"),
                _ => {}
            }
            // Only the path may be a list, named or else the first word: in `a.csv 'x,C:\y'` the second one is text.
            let mut values: Vec<_> = ps_paths(args, &["path", "literalpath", "lp", "pspath", "filepath"]).collect();
            values.sort_by_key(|(name, _)| name.is_empty());
            let list = values.first().into_iter().flat_map(|(_, value)| ps_items(value));
            for path in list.chain(values.iter().map(|(_, value)| *value)) {
                deny_if_protected(path, cwd, d);
            }
            // Text may name a protected path too, but which word is the text is not certain.
            for path in args.iter().filter(|a| !a.starts_with('-')) {
                deny_if_protected(path, cwd, d);
            }
        }
        "new-item" | "ni" => {
            const NAMES: &[&str] = &["path", "literalpath", "lp", "pspath", "name", "itemtype", "type", "value", "target"];
            check_new_item(ps_values(args, NAMES), cwd, d);
            const LOOSE: &[(&str, usize)] = &[
                ("path", 2), ("literalpath", 3), ("lp", 2), ("pspath", 6), ("name", 1), ("itemtype", 2), ("type", 2), ("value", 3), ("target", 3),
            ];
            check_new_item(ps_loose(args, LOOSE, &[COMMON, &["warningvariable", "wv"]], true), cwd, d);
        }
        "xcopy" | "robocopy" => {
            let paths: Vec<&String> = args
                .iter()
                .filter(|a| !a.starts_with('/') && !a.starts_with('-'))
                .collect();
            if let Some(dst) = paths.get(1) {
                deny_if_protected(dst, cwd, d);
            }
            let wipe = args.iter().any(|a| matches!(a.to_ascii_lowercase().as_str(), "/mir" | "/purge"));
            if wipe {
                match paths.get(1).and_then(|dst| protected(&absolutize(dst, cwd), cwd)) {
                    Some(r) => d.deny(format!("robocopy /mir or /purge would empty {r}")),
                    None => d.warn("robocopy /mir or /purge deletes files in the destination"),
                }
            }
        }
        "chmod" => {
            if let Some(mode) = args.iter().find(|a| !a.starts_with('-') && !a.starts_with('/')) {
                let mode = mode.to_ascii_lowercase();
                if mode.contains("777") || mode.contains("a+rwx") {
                    d.warn("world-writable permissions");
                }
            }
        }
        "takeown" => check_takeown(args, cwd, d),
        // `dd of=\\.\PhysicalDrive0` overwrites a disk; `of=` a system file overwrites it.
        "dd" => {
            for v in args.iter().filter_map(|a| a.strip_prefix("of=")) {
                let l = v.to_ascii_lowercase().replace('/', "\\");
                if l.starts_with(r"\\.\") || (l.starts_with(r"\dev\") && !matches!(l.as_str(), r"\dev\null" | r"\dev\stdout" | r"\dev\stderr")) {
                    d.deny(format!("dd writes to a raw device: {v}"));
                } else {
                    deny_if_protected(v, cwd, d);
                }
            }
        }
        "rsync" if args.iter().any(|a| a.starts_with("--delete") || a == "--del" || a == "--remove-source-files") => {
            match args.iter().rfind(|a| !a.starts_with('-')).map(|t| absolutize(t, cwd)) {
                Some(p) if protected(&p, cwd).is_some() => d.deny(format!("rsync --delete removes files in {}", p.display())),
                _ => d.warn("rsync --delete removes files from the destination"),
            }
        }
        "icacls" => check_icacls(args, cwd, d),
        _ => {}
    }
}
