//! Git, containers, cloud tools and package publishing.

use super::{Call, Decision};

/// Subcommand after global options, skipping option values (`git -C dir push`, `kubectl -n ns delete`).
pub(super) fn sub_command(args: &[String]) -> Option<String> {
    sub_index(args).map(|i| args[i].to_ascii_lowercase())
}

/// Position of `sub_command`'s word in `args`.
pub(super) fn sub_index(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(
            a,
            "-C" | "-c"
                | "-n"
                | "-s"
                | "--namespace"
                | "--git-dir"
                | "--work-tree"
                | "--super-prefix"
                | "--config-env"
                | "--context"
                | "--kubeconfig"
                | "--server"
                | "--cluster"
                | "--user"
                | "--token"
                | "--as"
                | "--as-group"
                | "--as-uid"
                | "--cache-dir"
                | "--certificate-authority"
                | "--client-certificate"
                | "--client-key"
                | "--tls-server-name"
                | "--request-timeout"
        ) {
            i += 2;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            return Some(i);
        }
    }
    None
}

pub(super) fn first_word(args: &[String]) -> Option<String> {
    args.iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.to_ascii_lowercase())
}

/// A short-option group such as `-f`, `-uf` or `-df` that contains `c`.
pub(super) fn short_flag(a: &str, c: char) -> bool {
    a.starts_with('-') && !a.starts_with("--") && a.contains(c)
}

pub(super) fn check_git(args: &[String], d: &mut Decision) {
    let joined = args.join(" ").to_ascii_lowercase();
    let at = sub_index(args);
    let sub = at.map(|i| args[i].to_ascii_lowercase());

    // `--dry-run`, and `-n` where git means the same (push, clean, `reflog expire|delete`), only
    // reports. The last of `--dry-run`/`--no-dry-run` wins and words after `--` are paths.
    if matches!(sub.as_deref(), Some("push" | "clean" | "reflog")) {
        let flags = at.map_or(&args[..0], |i| &args[i + 1..]);
        let mut dry = false;
        let mut it = flags.iter().take_while(|a| *a != "--");
        while let Some(a) = it.next() {
            if a.starts_with("--no-d") && "--no-dry-run".starts_with(a.as_str()) {
                dry = false;
            } else if a == "--dry-run" {
                dry = true;
            } else if matches!(a.as_str(), "--push-option" | "--repo" | "--receive-pack" | "--exec" | "--exclude") {
                it.next(); // its value, even `-n`
            } else if a.starts_with('-') && !a.starts_with("--") {
                // In a short group `-o` (push) and `-e` (clean) take the rest, or the next word, as their value.
                let (group, next_is_value) = match a[1..].find(['o', 'e']) {
                    Some(j) => (&a[1..1 + j], j + 2 == a.len()),
                    None => (&a[1..], false),
                };
                dry |= group.contains('n');
                if next_is_value {
                    it.next();
                }
            }
        }
        if dry {
            return;
        }
    }

    match sub.as_deref() {
        Some("push") => {
            // `+main` is a force-push refspec; `--mirror` force-updates and deletes every remote ref.
            let force = args.iter().any(|a| a == "--force" || a == "--mirror" || short_flag(a, 'f') || a.starts_with('+'));
            if force && std::env::var("QX_ALLOW_FORCE_PUSH").ok().as_deref() != Some("1") {
                d.deny("force push rewrites remote history");
            }
            // `--delete`, `-d`, and a refspec with an empty source (`:main`) delete remote branches.
            let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
            if joined.contains("--delete") || args.iter().any(|a| short_flag(a, 'd')) || pos.iter().skip(2).any(|a| a.starts_with(':')) {
                d.warn("deleting a remote branch");
            }
        }
        Some("reset")
            if joined.contains("--hard") => {
                d.warn("git reset --hard discards uncommitted work");
            }
        Some("clean") if args.iter().any(|a| a == "--force" || short_flag(a, 'f')) => {
            d.warn("git clean permanently deletes untracked files");
        }
        Some("branch") => {
            let delete = args.iter().any(|a| {
                a == "--delete" || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains(['d', 'D']))
            });
            if delete {
                d.warn("deleting a branch");
            }
        }
        Some("checkout") | Some("restore")
            if args.iter().any(|a| a == "." || a == "--") => {
                d.warn("discards working-tree changes");
            }
        Some("stash") if args.iter().any(|a| a == "clear" || a == "drop") => d.warn("drops stashed work for good"),
        Some("reflog") if args.iter().any(|a| a == "expire" || a == "delete") => d.warn("expires reflog entries, the way back to lost commits"),
        Some("filter-branch" | "filter-repo") => d.warn("rewrites the repository's history"),
        Some("gc") if joined.contains("--prune=now") => d.warn("prunes unreachable commits for good"),
        Some("config")
            if joined.contains("--global") => {
                d.warn("modifies global git configuration");
            }
        _ => {}
    }
}

pub(super) fn dev_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, .. } = *call;
    match name {
        "git" => check_git(args, d),
        "docker" => {
            let pair = |a: &str, b: &str| {
                args.windows(2).any(|p| p[0].eq_ignore_ascii_case(a) && p[1].eq_ignore_ascii_case(b))
            };
            if pair("system", "prune")
                || pair("volume", "rm")
                || pair("volume", "prune")
                || args.iter().any(|a| a.eq_ignore_ascii_case("rmi"))
            {
                d.warn("removes containers, images, or volumes");
            }
        }
        "kubectl"
            if sub_command(args).as_deref() == Some("delete") => {
                d.warn("deletes cluster resources");
            }
        "terraform"
            if first_word(args).as_deref() == Some("destroy") => {
                d.warn("destroys infrastructure");
            }
        "aws" => {
            let op = args
                .windows(2)
                .find(|w| w[0].eq_ignore_ascii_case("s3"))
                .map(|w| w[1].to_ascii_lowercase());
            if op.as_deref() == Some("rb") && args.iter().any(|a| a.eq_ignore_ascii_case("--force")) {
                d.warn("deletes an S3 bucket and its contents");
            }
            if op.as_deref() == Some("rm") && args.iter().any(|a| a.eq_ignore_ascii_case("--recursive")) {
                d.warn("recursively deletes S3 objects");
            }
        }
        "npm" | "cargo"
            if args.join(" ").to_ascii_lowercase().split_whitespace().any(|w| w == "publish") && !args.iter().any(|a| a == "--dry-run") => {
                d.warn("publishing a package is irreversible");
            }
        "twine" => d.warn("uploading a package is irreversible"),
        _ => {}
    }
}
