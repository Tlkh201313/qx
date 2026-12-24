use super::*;

#[test]
fn status_drops_hints_keeps_files() {
    let raw = "On branch main\nYour branch is up to date with 'origin/main'.\n\nChanges not staged for commit:\n  (use \"git add <file>...\" to update what will be committed)\n\tmodified:   src/main.rs\n\nUntracked files:\n  (use \"git add <file>...\" to include in what will be committed)\n\tnew.txt\n\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\n";
    let (out, omitted) = git_status(raw).unwrap();
    assert!(out.starts_with("## main...origin/main\n"));
    assert!(out.contains("src/main.rs"));
    assert!(out.contains("new.txt"));
    assert!(!out.contains("use \"git add"));
    assert!(omitted > 0);
}

#[test]
fn status_uses_the_short_encoding_and_merges_staged_with_modified() {
    let raw = "On branch main\nChanges to be committed:\n  (use \"git restore --staged <file>...\" to unstage)\n\tmodified:   src/core.py\n\tnew file:   src/new_feature.py\n\trenamed:    src/legacy.py -> src/renamed.py\n\tmodified:   src/util.py\n\nChanges not staged for commit:\n  (use \"git add/rm <file>...\" to update what will be committed)\n  (use \"git restore <file>...\" to discard changes in working directory)\n\tmodified:   README.md\n\tmodified:   docs/guide.md\n\tdeleted:    old.txt\n\tmodified:   src/util.py\n\nUntracked files:\n  (use \"git add <file>...\" to include in what will be committed)\n\tbuild.log\n\tnotes.tmp\n\tscratch/\n";
    let (out, _) = git_status(raw).unwrap();
    assert_eq!(
        out,
        "## main\nM  src/core.py\nA  src/new_feature.py\nR  src/legacy.py -> src/renamed.py\nMM src/util.py\n M README.md docs/guide.md\n D old.txt\n?? build.log notes.tmp scratch/\n"
    );
}

#[test]
fn status_header_carries_upstream_ahead_behind_detached_and_no_commits() {
    let head = |raw: &str| git_status(raw).unwrap().0.lines().next().unwrap().to_string();
    assert_eq!(head("On branch main\nYour branch is up to date with 'origin/main'.\n\nnothing to commit, working tree clean\n"), "## main...origin/main");
    assert_eq!(head("On branch main\nYour branch is ahead of 'origin/main' by 2 commits.\n  (use \"git push\" to publish your local commits)\n\nnothing to commit, working tree clean\n"), "## main...origin/main [ahead 2]");
    assert_eq!(head("On branch main\nYour branch is behind 'origin/main' by 1 commit, and can be fast-forwarded.\n  (use \"git pull\" to update your local branch)\n\nnothing to commit, working tree clean\n"), "## main...origin/main [behind 1]");
    assert_eq!(
        head("On branch main\nYour branch and 'origin/main' have diverged,\nand have 2 and 1 different commits each, respectively.\n  (use \"git pull\" to merge the remote branch into yours)\n\nnothing to commit, working tree clean\n"),
        "## main...origin/main [ahead 2, behind 1]"
    );
    assert_eq!(head("On branch main\nYour branch is based on 'origin/gone', but the upstream is gone.\n\nnothing to commit, working tree clean\n"), "## main...origin/gone [gone]");
    assert_eq!(head("HEAD detached at abc1234\nnothing to commit, working tree clean\n"), "## HEAD (detached at abc1234)");
    let (out, _) = git_status("On branch main\n\nNo commits yet\n\nChanges to be committed:\n  (use \"git rm --cached <file>...\" to unstage)\n\tnew file:   a.rs\n").unwrap();
    assert_eq!(out, "## No commits yet on main\nA  a.rs\n");
    let (out, _) = git_status("On branch main\nnothing to commit, working tree clean\n").unwrap();
    assert_eq!(out, "## main\nclean\n");
}

#[test]
fn status_maps_conflicts_to_their_two_letter_codes() {
    let raw = "On branch main\ninteractive rebase in progress; onto abc1234\n";
    assert!(git_status(raw).is_none(), "an unknown notice declines");
    // As git prints a merge with conflicts: the notice stays, its hints go.
    let raw = "On branch main\nYou have unmerged paths.\n  (fix conflicts and run \"git commit\")\n  (use \"git merge --abort\" to abort the merge)\n\nUnmerged paths:\n  (use \"git add <file>...\" to mark resolution)\n\tboth modified:   a.rs\n\tboth added:      b.rs\n\tboth deleted:    c.rs\n\tadded by us:     d.rs\n\tadded by them:   e.rs\n\tdeleted by us:   f.rs\n\tdeleted by them: g.rs\n\tboth modified:   h.rs\n\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\n";
    let (out, _) = git_status(raw).unwrap();
    assert_eq!(out, "## main\nYou have unmerged paths.\nUU a.rs h.rs\nAA b.rs\nDD c.rs\nAU d.rs\nUA e.rs\nDU f.rs\nUD g.rs\n");
}

#[test]
fn a_long_status_group_wraps_with_its_code_repeated_and_loses_no_path() {
    let paths: Vec<String> = (0..200).map(|i| format!("src/deep/module{i}/file_{i}.rs")).collect();
    let raw = format!("On branch main\nChanges not staged for commit:\n{}", paths.iter().map(|p| format!("\tmodified:   {p}\n")).collect::<String>());
    let (out, _) = git_status(&raw).unwrap();
    assert!(out.lines().all(|l| l.len() <= 260 && l.len() < compact::MAX_LINE_CHARS), "{out}");
    assert!(out.lines().skip(1).all(|l| l.starts_with(" M src/")), "{out}");
    assert!(out.lines().count() > 3, "{out}");
    let tokens: Vec<&str> = out.split_whitespace().filter(|t| t.starts_with("src/")).collect();
    assert_eq!(tokens, paths.iter().map(String::as_str).collect::<Vec<_>>());
    let (b, cut) = bound(out, 400);
    assert!(!cut && b.contains("src/deep/module199/file_199.rs"));
}

#[test]
fn status_group_with_a_space_in_a_path_goes_one_path_per_line() {
    let raw = "On branch main\nChanges not staged for commit:\n\tmodified:   ok.rs\n\tmodified:   a b.txt\n\tdeleted:    gone.rs\n\nUntracked files:\n\tx.txt\n\ty.txt\n";
    let (out, _) = git_status(raw).unwrap();
    assert_eq!(out, "## main\n M ok.rs\n M a b.txt\n D gone.rs\n?? x.txt y.txt\n");
}

#[test]
fn git_status_keeps_ignored_files_out_of_untracked() {
    let raw = "On branch main\nUntracked files:\n  (use \"git add <file>...\" to include in what will be committed)\n\tnew.txt\n\nIgnored files:\n  (use \"git add -f <file>...\" to include in what will be committed)\n\ttarget/\n";
    let (out, _) = git_status(raw).unwrap();
    assert!(out.contains("?? new.txt"), "{out}");
    assert!(out.contains("!! target/"), "{out}");
    assert!(!out.contains("Ignored files:"), "{out}");
}

#[test]
fn git_status_keeps_the_kind_of_change() {
    let raw = "On branch main\nChanges to be committed:\n\tnew file:   a.rs\n\trenamed:    b.rs -> c.rs\n\nChanges not staged for commit:\n\tmodified:   d.rs\n\tdeleted:    old.rs\n";
    let (out, _) = git_status(raw).unwrap();
    assert!(out.contains("A  a.rs\nR  b.rs -> c.rs\n"), "{out}");
    assert!(out.contains(" M d.rs\n D old.rs\n"), "{out}");
}

#[test]
fn git_log_condenses_and_respects_formats() {
    let raw = "commit e9082e3aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa (HEAD -> main)\nAuthor: qx <qx@local>\nDate:   Tue Oct 14 12:00:00 2026 +0000\n\n    fix guard\n\n    body line\n\ncommit 1111111bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\nAuthor: Ann <a@b.c>\nDate:   Mon Oct 13 09:00:00 2026 +0000\n\n    older\n";
    let (out, _) = git_log(raw).unwrap();
    assert!(out.contains("e9082e3 fix guard (qx, Oct 14 2026) (HEAD -> main) [+1 body lines]"));
    assert!(out.contains("1111111 older (Ann, Oct 13 2026)"));
    assert!(is_git_log("git log -5") && is_git_log("git -c repo log"));
    assert!(!is_git_log("git log --oneline") && !is_git_log("git log -p"));
    assert!(git_log("abc\ndef\n").is_none());
}

#[test]
fn status_short_forms_and_unknown_lines_are_left_alone() {
    for l in ["git status -s", "git status --short", "git status --porcelain", "git status -sb", "git status --porcelain=v2"] {
        assert!(!is_git_status(l), "{l}");
    }
    assert!(is_git_status("git status") && is_git_status("git status -uno"));
    assert!(git_status(" M src/a.rs\n?? b.txt\n").is_none());
    assert!(git_status("On branch main\nYou are currently rebasing.\n\tmodified:   x.rs\n").is_none());
    // A listed path before any section header has no known column.
    assert!(git_status("On branch main\n\tmodified:   x.rs\n").is_none());
}

#[test]
fn status_nothing_added_is_not_an_untracked_file() {
    let raw = "On branch main\nUntracked files:\n  (use \"git add <file>...\" to include in what will be committed)\n\tnew.txt\n\nnothing added to commit but untracked files present (use \"git add\" to track)\n";
    let (out, _) = git_status(raw).unwrap();
    assert!(out.contains("?? new.txt"), "{out}");
    assert!(!out.contains("  nothing added"), "{out}");
}

#[test]
fn git_log_says_a_shared_author_and_date_once() {
    let c = |h: &str, who: &str, day: &str, s: &str| format!("commit {h}aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nAuthor: {who} <x@y.z>\nDate:   {day} 12:00:00 2026 +0000\n\n    {s}\n\n");
    let same = c("1111111", "T", "Tue Oct 14", "one") + &c("2222222", "T", "Tue Oct 14", "two");
    let (out, _) = git_log(&same).unwrap();
    assert!(out.starts_with("all by T, Oct 14 2026\n1111111 one\n2222222 two\n"), "{out}");
    assert!(!out.contains("(T,"), "{out}");
    // A different author or a different day keeps `(who, date)` on every line.
    let other_who = c("1111111", "T", "Tue Oct 14", "one") + &c("2222222", "U", "Tue Oct 14", "two");
    let other_day = c("1111111", "T", "Tue Oct 14", "one") + &c("2222222", "T", "Mon Oct 13", "two");
    for raw in [other_who, other_day] {
        let (out, _) = git_log(&raw).unwrap();
        assert!(!out.contains("all by") && out.contains("1111111 one (T, Oct 14 2026)"), "{out}");
        assert!(out.contains("2222222 two ("), "{out}");
    }
    // One entry has nothing to share.
    let (out, _) = git_log(&c("1111111", "T", "Tue Oct 14", "one")).unwrap();
    assert!(out.starts_with("1111111 one (T, Oct 14 2026)\n"), "{out}");
}

#[test]
fn git_log_with_a_patch_stat_reflog_or_parents_is_left_alone() {
    let head = "commit 1111111111111111111111111111111111111111\nAuthor: A <a@b.c>\nDate:   Mon Oct 19 10:00:00 2026 +0000\n\n    subject one\n";
    let patch = format!("{head}\ndiff --git a/x.txt b/x.txt\nindex 111..222 100644\n--- a/x.txt\n+++ b/x.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n");
    assert!(git_log(&patch).is_none(), "-U1 patch");
    let stat = format!("{head}\n x.txt | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)\n\ndiff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -1 +1 @@\n-b\n+c\n");
    assert!(git_log(&stat).is_none(), "--patch-with-stat");
    let reflog = "commit 1111111111111111111111111111111111111111 (HEAD -> main)\nReflog: HEAD@{0} (A <a@b.c>)\nReflog message: commit: subject one\nAuthor: A <a@b.c>\nDate:   Mon Oct 19 10:00:00 2026 +0000\n\n    subject one\n".to_string();
    assert!(git_log(&reflog).is_none(), "-g");
    let parents = "commit 1111111111111111111111111111111111111111 2222222222222222222222222222222222222222\nAuthor: A <a@b.c>\nDate:   Mon Oct 19 10:00:00 2026 +0000\n\n    subject one\n".to_string();
    assert!(git_log(&parents).is_none(), "--parents");
    // The default shape (decorations, Merge:, message bodies) still condenses.
    let plain = "commit 1111111111111111111111111111111111111111 (HEAD -> main, origin/main)\nMerge: 222 333\nAuthor: A <a@b.c>\nDate:   Mon Oct 19 10:00:00 2026 +0000\n\n    subject one\n\n    body line\n";
    assert!(git_log(plain).is_some());
    // Each of the four commands reaches the reply whole: the digest declines, generic compaction keeps the patch.
    for (label, text) in [("git log -2 -U1", &patch), ("git log -2 --patch-with-stat", &stat), ("git log -g -3", &reflog), ("git log -2 --parents", &parents)] {
        assert!(digest(label, text, "", 0).is_none(), "{label}");
    }
}

#[test]
fn a_status_note_is_not_an_untracked_file() {
    let raw = "On branch main\nChanges not staged for commit:\n  (use \"git add <file>...\" to update what will be committed)\n\tmodified:   a.txt\n\nUntracked files:\n  (use \"git add <file>...\" to include in what will be committed)\n\tnew1.txt\n\tnew2.txt\n\nYour stash currently has 1 entry\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\n";
    let (out, _) = git_status(raw).expect("the stash note is state, not a reason to decline");
    assert!(out.contains("?? new1.txt new2.txt") && !out.contains("new3"), "{out}");
    assert!(out.contains("Your stash currently has 1 entry"), "{out}");
    assert!(!out.contains("  Your stash"), "{out}");
    // A note this digest does not know declines rather than becoming a file.
    let slow = raw.replace("Your stash currently has 1 entry", "It took 5.12 seconds to enumerate untracked files.");
    assert!(git_status(&slow).is_none());
}

#[test]
fn git_status_short_groups_codes_and_skips_porcelain() {
    let raw = "\
## main...origin/main [ahead 1]
 M src/a.rs
 M src/b.rs
 M src/c.rs
 M src/d.rs
?? docs/x.md
?? docs/y.md
?? docs/z.md
M  src/staged.rs
";
    let d = digest("git status -sb", raw, "", 0).unwrap();
    assert_eq!(d.profile, "git-status");
    assert!(!d.lossy(), "grouping short status is lossless");
    assert_eq!(
        d.stdout,
        "## main...origin/main [ahead 1]\n M src/a.rs src/b.rs src/c.rs src/d.rs\n?? docs/x.md docs/y.md docs/z.md\nM  src/staged.rs\n"
    );
    assert!(d.stdout.len() < raw.len());
    // Machine-readable formats and unexpected lines are left untouched.
    assert!(digest("git status --porcelain", raw, "", 0).is_none());
    assert!(digest("git status -s -z", raw, "", 0).is_none());
    assert!(digest("git status -s", "unexpected banner line\n", "", 0).is_none());
    // Spaces and renames stay one per line.
    let spaced = " M a.rs\n M b.rs\n M c.rs\n M d.rs\nR  old name.rs -> new name.rs\n";
    let d2 = digest("git status --short", spaced, "", 0).unwrap();
    assert!(d2.stdout.contains("R  old name.rs -> new name.rs\n"), "{}", d2.stdout);
}

#[test]
fn git_stat_trims_padding_and_folds_show_header() {
    let raw = "\
 crates/api/src/very_long_filename_one.rs       | 12 +++++++-----
 crates/api/src/two.rs                          |  4 ++--
 crates/api/src/three.rs                        |  2 +-
 3 files changed, 10 insertions(+), 8 deletions(-)
";
    let d = digest("git diff --stat", raw, "", 0).unwrap();
    assert_eq!(d.profile, "git-stat");
    assert!(!d.lossy(), "padding trim loses no content");
    assert_eq!(
        d.stdout,
        "crates/api/src/very_long_filename_one.rs | 12 +++++++-----\ncrates/api/src/two.rs | 4 ++--\ncrates/api/src/three.rs | 2 +-\n3 files changed, 10 insertions(+), 8 deletions(-)\n"
    );
    let show = "\
commit abcdef1234567890abcdef1234567890abcdef12 (HEAD -> main)
Author: Alice <alice@example.com>
Date:   Tue Oct 14 12:00:00 2026 +0000

    fix: tighten parser

    Extra body line one.
    Extra body line two.

 src/long_module_name_here.rs   | 8 ++++----
 src/other.rs                   | 2 +-
 2 files changed, 5 insertions(+), 5 deletions(-)
";
    let ds = digest("git show HEAD --stat", show, "", 0).unwrap();
    assert_eq!(ds.profile, "git-stat");
    assert!(ds.lossy(), "condensed commit header/body must spool");
    assert!(ds.stdout.starts_with("abcdef1 fix: tighten parser (Alice, Oct 14 2026) (HEAD -> main) [+2 body lines]\n"), "{}", ds.stdout);
    assert!(ds.stdout.contains("src/long_module_name_here.rs | 8 ++++----\n"), "{}", ds.stdout);
    // Combined --stat -p or unexpected lines are left alone.
    assert!(digest("git diff --stat -p", raw, "", 0).is_none());
    assert!(digest("git diff --stat", "not a stat output\n", "", 0).is_none());
    // Commit body lines containing ` | ` must not be misparsed as file stat rows.
    let body_pipe = "\
commit abcdef1234567890abcdef1234567890abcdef12
Author: Alice <alice@example.com>
Date:   Tue Oct 14 12:00:00 2026 +0000

    feat: notes

    endpoint | 12 ms
    Notes: | 0 errors

 src/long_module_name_here.rs   | 8 ++++----
 1 file changed, 4 insertions(+), 4 deletions(-)
";
    let db = digest("git show HEAD --stat", body_pipe, "", 0).unwrap();
    assert!(db.stdout.starts_with("abcdef1 feat: notes (Alice, Oct 14 2026) [+2 body lines]\n"), "{}", db.stdout);
    assert!(!db.stdout.contains("endpoint | 12 ms"), "{}", db.stdout);
    // `-C status` must not confuse subcommand scanning; duplicate `## ` rejected.
    assert!(is_git_status_short("git -c color.ui=false -C status status -sb"));
    assert!(!is_git_status_short("git status -- -s"));
    assert!(digest("git status -sb", "## a\n## b\n", "", 0).is_none());
    // Trailing filename spaces in short status and leading filename spaces in stat stay intact.
    let trailing = " M a.rs \n M b.rs \n M c.rs \n M d.rs \n";
    let (ts, _) = git_status_short(trailing).unwrap();
    assert!(ts.contains("a.rs \n"), "{ts:?}");
    assert!(digest("git status -s", trailing, "", 0).is_none(), "no saving when unjoinable");
    let leading = "  lead.rs                     | 4 ++--\n  other.rs                    | 2 +-\n 2 files changed, 3 insertions(+), 3 deletions(-)\n";
    let dl = digest("git diff --stat", leading, "", 0).unwrap();
    assert!(dl.stdout.starts_with(" lead.rs | 4 ++--\n"), "{:?}", dl.stdout);
}
