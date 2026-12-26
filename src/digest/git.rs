//! `git status`, `git log` and `git diff --stat` digests.

/// Lossless XY-code grouping for `git status -s` / `--short` / `-sb`. Returns `None` on any unexpected line.
pub(super) fn git_status_short(text: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut saw_header = false;
    for raw in text.lines() {
        if raw.trim().is_empty() {
            continue;
        }
        if raw.starts_with("## ") {
            if !entries.is_empty() || saw_header {
                return None;
            }
            out.push_str(raw.trim_end());
            out.push('\n');
            saw_header = true;
            continue;
        }
        let b = raw.as_bytes();
        if b.len() < 4 || b[2] != b' ' {
            return None;
        }
        let xy_ok = |c: u8| matches!(c, b' ' | b'M' | b'A' | b'D' | b'R' | b'C' | b'U' | b'T' | b'?' | b'!');
        if !xy_ok(b[0]) || !xy_ok(b[1]) || (b[0] == b' ' && b[1] == b' ') {
            return None;
        }
        entries.push((raw[..2].to_string(), raw[3..].to_string()));
    }
    if entries.is_empty() && !saw_header {
        return None;
    }
    format_status_groups(entries, &mut out);
    if out.is_empty() {
        return None;
    }
    Some((out, 0))
}

/// Trims alignment padding around `|` in `git diff --stat` / `git show --stat` and condenses
/// `git show --stat` commit headers using the same one-line format as `git_log`.
pub(super) fn git_stat(text: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut omitted = 0usize;
    let mut stat_rows = 0usize;
    let mut in_header = false;
    let mut header_lines: Vec<&str> = Vec::new();
    let flush_header = |hdr: &mut Vec<&str>, out: &mut String, omitted: &mut usize| -> Option<()> {
        if hdr.is_empty() {
            return Some(());
        }
        let joined = hdr.join("\n");
        let (folded, n) = git_log(&joined)?;
        out.push_str(&folded);
        *omitted += n;
        hdr.clear();
        Some(())
    };
    for raw in text.lines() {
        let t = raw.trim();
        if t.is_empty() {
            if in_header {
                header_lines.push(raw);
            }
            continue;
        }
        if raw.starts_with("commit ") && stat_rows == 0 {
            in_header = true;
            header_lines.push(raw);
            continue;
        }
        // Git indents commit body lines by 4 spaces and stat rows by 1 space; never parse body text as a stat row.
        if !in_header || !raw.starts_with("    ") {
            if let Some((left, right)) = raw.split_once(" | ") {
                let path = left.strip_prefix(' ').unwrap_or(left).trim_end();
                let rhs = right.trim();
                let rhs_ok = rhs.starts_with("Bin ")
                    || match rhs.split_once(' ') {
                        Some((n, bars)) => {
                            !n.is_empty()
                                && n.bytes().all(|b| b.is_ascii_digit())
                                && !bars.is_empty()
                                && bars.bytes().all(|b| matches!(b, b'+' | b'-'))
                        }
                        None => !rhs.is_empty() && rhs.bytes().all(|b| b.is_ascii_digit()),
                    };
                if path.is_empty() || !rhs_ok {
                    return None;
                }
                if in_header {
                    flush_header(&mut header_lines, &mut out, &mut omitted)?;
                    in_header = false;
                }
                out.push_str(path);
                out.push_str(" | ");
                out.push_str(rhs);
                out.push('\n');
                stat_rows += 1;
                continue;
            }
        }
        if stat_rows > 0
            && t.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && t.contains(" file")
            && t.contains(" changed")
        {
            out.push_str(t);
            out.push('\n');
            continue;
        }
        if in_header {
            header_lines.push(raw);
            continue;
        }
        return None;
    }
    if in_header || stat_rows == 0 {
        return None;
    }
    Some((out, omitted))
}

struct Commit {
    hash: String,
    deco: String,
    who: String,
    when: String,
    subject: String,
    body: usize,
}

/// `commit <sha>/Author/Date/message` -> `sha7 subject (who, date) (refs) [+N body lines]`. The 7-char
/// hashes and the body markers say what was condensed; the caller spools the full text.
pub(super) fn git_log(text: &str) -> Option<(String, usize)> {
    let mut commits: Vec<Commit> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("commit ") {
            // `--parents` puts more hashes here; only a decoration may follow the hash.
            let mut w = rest.split_whitespace();
            w.next();
            if w.next().is_some_and(|x| !x.starts_with('(')) {
                return None;
            }
            commits.push(Commit {
                hash: rest.split_whitespace().next().unwrap_or("").chars().take(7).collect(),
                deco: rest.find('(').map(|i| rest[i..].to_string()).unwrap_or_default(),
                who: String::new(),
                when: String::new(),
                subject: String::new(),
                body: 0,
            });
            continue;
        }
        let c = commits.last_mut()?; // text before the first commit: not default log shape
        if let Some(a) = line.strip_prefix("Author:") {
            c.who = a.split('<').next().unwrap_or("").trim().to_string();
        } else if let Some(d) = line.strip_prefix("Date:") {
            // "Tue Oct 14 12:00:00 2026 +0000" -> "Oct 14 2026"
            let p: Vec<&str> = d.split_whitespace().collect();
            if p.len() >= 5 {
                c.when = format!("{} {} {}", p[1], p[2], p[4]);
            }
        } else if let Some(t) = line.strip_prefix("    ") {
            if c.subject.is_empty() {
                c.subject = t.trim().to_string();
            } else if !t.trim().is_empty() {
                c.body += 1;
            }
        } else if !(line.is_empty() || line.starts_with("Merge:") || line.starts_with("    ")) {
            // A patch, stat, reflog or other line this shape does not know: leave the text whole.
            return None;
        }
    }
    if commits.is_empty() || commits.iter().any(|c| c.hash.is_empty() || c.subject.is_empty()) {
        return None;
    }
    // One author and one day on every entry (a solo branch, a fresh clone's recent history) is said
    // once in a header; entries that differ keep their own `(who, date)`.
    let same = commits.len() >= 2
        && !commits[0].who.is_empty()
        && !commits[0].when.is_empty()
        && commits.iter().all(|c| c.who == commits[0].who && c.when == commits[0].when);
    let mut out = String::new();
    if same {
        out.push_str(&format!("all by {}, {}\n", commits[0].who, commits[0].when));
    }
    for c in &commits {
        if same {
            out.push_str(&format!("{} {}", c.hash, c.subject));
        } else {
            out.push_str(&format!("{} {} ({}, {})", c.hash, c.subject, c.who, c.when));
        }
        if !c.deco.is_empty() {
            out.push(' ');
            out.push_str(&c.deco);
        }
        if c.body > 0 {
            out.push_str(&format!(" [+{} body lines]", c.body));
        }
        out.push('\n');
    }
    let omitted = text.lines().count().saturating_sub(commits.len());
    Some((out, omitted))
}

/// The entry of a long-format status as `(code, path)`. The code is one letter (`M A D R C T`) whose
/// column (index or worktree) the section decides, or a full two-letter code that does not depend on
/// it: a conflict, or `??` for `?? path`. For a rename or copy the path reads `old -> new`.
fn status_path(t: &str) -> Option<(&'static str, String)> {
    if let Some(p) = t.strip_prefix("?? ") {
        return Some(("??", p.trim().to_string()));
    }
    for (k, code) in [
        ("both modified:", "UU"),
        ("both deleted:", "DD"),
        ("both added:", "AA"),
        ("added by us:", "AU"),
        ("added by them:", "UA"),
        ("deleted by us:", "DU"),
        ("deleted by them:", "UD"),
        ("modified:", "M"),
        ("new file:", "A"),
        ("deleted:", "D"),
        ("renamed:", "R"),
        ("copied:", "C"),
        ("typechange:", "T"),
        ("unmerged:", "UU"),
    ] {
        if let Some(p) = t.strip_prefix(k) {
            return Some((code, p.trim().to_string()));
        }
    }
    None
}

/// `'origin/main'` out of a branch sentence.
fn quoted(s: &str) -> Option<&str> {
    let a = s.find('\'')? + 1;
    let b = a + s[a..].find('\'')?;
    Some(&s[a..b])
}

/// `Your branch is ahead of 'origin/main' by 2 commits.` -> `("origin/main", Some("ahead 2"))`; `None` for
/// a sentence this reader does not know. A diverged branch gets its counts from the following line.
fn branch_line(t: &str) -> Option<(String, Option<String>)> {
    let rest = t.strip_prefix("Your branch ")?;
    let up = quoted(rest)?.to_string();
    let by = || rest.split(" by ").nth(1)?.split_whitespace().next()?.parse::<usize>().ok();
    let track = if rest.starts_with("is up to date") {
        None
    } else if rest.starts_with("is ahead of ") {
        Some(format!("ahead {}", by()?))
    } else if rest.starts_with("is behind ") {
        Some(format!("behind {}", by()?))
    } else if rest.starts_with("is based on ") && rest.contains("upstream is gone") {
        Some("gone".to_string())
    } else if rest.contains("have diverged") {
        Some("diverged".to_string())
    } else {
        return None;
    };
    Some((up, track))
}

/// Lossless rewrite of the long `git status` into the short `-sb` encoding every agent reads: a `## branch`
/// header, then one line per `XY` code (index column, worktree column) listing its paths.
pub(super) fn git_status(text: &str) -> Option<(String, usize)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Sec {
        Staged,
        Unstaged,
        Untracked,
        Ignored,
        Unmerged,
    }
    let mut branch: Option<String> = None;
    let mut detached: Option<String> = None;
    let mut no_commits = false;
    let mut upstream: Option<(String, Option<String>)> = None;
    let mut state: Vec<String> = Vec::new();
    // `(code, path)` in order of first appearance; a path staged and also modified is one entry (`MM`).
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut staged: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut cur: Option<Sec> = None;
    let mut omitted = 0usize;

    for raw in text.lines() {
        let t = raw.trim();
        if t.is_empty() {
            omitted += 1;
            continue;
        }
        if let Some(b) = t.strip_prefix("On branch ") {
            branch = Some(b.to_string());
            continue;
        }
        if let Some(d) = t.strip_prefix("HEAD detached ") {
            detached = Some(format!("detached {d}")); // `at abc123` or `from abc123`
            continue;
        }
        if t == "No commits yet" || t == "Initial commit" {
            no_commits = true;
            continue;
        }
        if t.starts_with("Your branch ") {
            match branch_line(t) {
                Some(u) => upstream = Some(u),
                None => state.push(t.trim_end_matches('.').to_string()),
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("and have ") {
            if let Some((_, track)) = upstream.as_mut() {
                let mut w = rest.split_whitespace();
                if let (true, Some(a), Some("and"), Some(b)) = (track.as_deref() == Some("diverged"), w.next(), w.next(), w.next()) {
                    if a.parse::<usize>().is_ok() && b.parse::<usize>().is_ok() {
                        *track = Some(format!("ahead {a}, behind {b}"));
                        continue;
                    }
                }
            }
        }
        let section = match t {
            "Changes to be committed:" => Some(Sec::Staged),
            "Changes not staged for commit:" => Some(Sec::Unstaged),
            "Untracked files:" => Some(Sec::Untracked),
            "Ignored files:" => Some(Sec::Ignored), // `git status --ignored`
            "Unmerged paths:" => Some(Sec::Unmerged),
            _ => None,
        };
        if section.is_some() {
            cur = section;
            continue;
        }
        if t.starts_with("nothing to commit") {
            state.push("clean".to_string());
            continue;
        }
        // Both say what the `??` lines or the absent `A`/`M` lines already show.
        if t.starts_with("nothing added to commit")
            || t.starts_with("no changes added to commit")
            || t.starts_with("(use \"")
            || t.starts_with("(commit or discard")
            || t.starts_with("(fix conflicts")
        {
            omitted += 1;
            continue;
        }
        // `--show-stash`, and the merge notices: state, not a file of the section above. A merge in
        // progress must stay visible even once its `UU` lines are gone.
        if t.starts_with("Your stash currently has ") || t == "You have unmerged paths." || t.starts_with("All conflicts fixed but you are still merging") {
            state.push(t.to_string());
            continue;
        }
        // git indents a listed path with one TAB; any other line here is a note this digest does not know.
        if matches!(cur, Some(Sec::Untracked | Sec::Ignored)) && raw.starts_with('\t') {
            let code = if cur == Some(Sec::Ignored) { "!!" } else { "??" };
            entries.push((code.to_string(), t.to_string()));
            continue;
        }
        if let Some((code, path)) = status_path(t) {
            let letter = code.as_bytes()[0] as char;
            let code = match (code.len(), cur) {
                (2, _) => code.to_string(),
                (_, Some(Sec::Staged)) => format!("{letter} "),
                (_, Some(Sec::Unstaged)) => format!(" {letter}"),
                // A bare entry outside any section: the column is unknown, so do not guess.
                _ => return None,
            };
            // A change made after staging belongs on the line of its staged entry (`MM`).
            if cur == Some(Sec::Unstaged) {
                if let Some(&i) = staged.get(&path) {
                    if entries[i].0.ends_with(' ') {
                        entries[i].0 = format!("{}{letter}", &entries[i].0[..1]);
                        continue;
                    }
                }
            }
            if cur == Some(Sec::Staged) {
                // The worktree side names the renamed file by its new path.
                let key = path.rsplit_once(" -> ").map_or(path.as_str(), |(_, n)| n).to_string();
                staged.insert(key, entries.len());
            }
            entries.push((code, path));
            continue;
        }
        // A line this digest does not know (a rebase notice, ` M file`) is not ours to drop.
        return None;
    }

    let mut out = String::new();
    let head = match (&detached, &branch) {
        (Some(d), _) => Some(format!("## HEAD ({d})")),
        (None, Some(b)) if no_commits => Some(format!("## No commits yet on {b}")),
        (None, Some(b)) => Some(format!("## {b}")),
        _ => None,
    };
    if no_commits && (detached.is_some() || branch.is_none()) {
        state.push("No commits yet".to_string());
    }
    if let Some(mut h) = head {
        if detached.is_none() {
            if let Some((up, track)) = &upstream {
                h.push_str("...");
                h.push_str(up);
                if let Some(t) = track {
                    h.push_str(&format!(" [{t}]"));
                }
            }
        }
        out.push_str(&h);
        out.push('\n');
    }
    for s in state {
        out.push_str(&s);
        out.push('\n');
    }
    format_status_groups(entries, &mut out);
    if out.is_empty() {
        return None;
    }
    Some((out, omitted))
}

/// Group `(XY, path)` entries by code onto ~200-char lines; renames and paths with spaces stay one per line.
fn format_status_groups(entries: Vec<(String, String)>, out: &mut String) {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for (code, path) in entries {
        match groups.iter().position(|(c, _)| *c == code) {
            Some(i) => groups[i].1.push(path),
            None => groups.push((code, vec![path])),
        }
    }
    for (code, paths) in groups {
        // A rename (`old -> new`) or any path with whitespace would not survive a space-joined list.
        let joinable = paths.iter().all(|p| !p.is_empty() && !p.contains(char::is_whitespace));
        if !joinable {
            for p in &paths {
                out.push_str(&format!("{code} {p}\n"));
            }
            continue;
        }
        // Wrapped at ~200 chars so no line reaches the per-line cap, which would cut the list; every
        // line repeats its code, so each stands on its own.
        let mut cur = String::new();
        for p in &paths {
            if !cur.is_empty() && cur.len() + p.len() + 1 > 200 {
                out.push_str(&cur);
                out.push('\n');
                cur.clear();
            }
            if cur.is_empty() {
                cur = format!("{code} {p}");
            } else {
                cur.push(' ');
                cur.push_str(p);
            }
        }
        out.push_str(&cur);
        out.push('\n');
    }
}
