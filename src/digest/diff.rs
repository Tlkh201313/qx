//! `git diff`: trimmed headers, and whole-file changes folded.

/// A diff up to this many lines keeps every line; only its file headers fold (see `digest`).
pub(super) const DIFF_WHOLE: usize = 400;

/// The name `diff --git a/X b/X` shows when both sides are the same path. `None` for quoted, prefixed
/// differently (`--no-prefix`, `i/`, `w/`) or differing names: those are kept as git printed them.
fn same_diff_path(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("diff --git a/")?;
    let n = rest.len().checked_sub(3)? / 2;
    (rest.len() == 2 * n + 3 && rest.get(n..n + 3) == Some(" b/") && rest.get(..n) == rest.get(n + 3..)).then(|| &rest[..n])
}

/// Fold the header block that starts at `lines[i]` (a `diff --git` line) into compact lines and return
/// them with the index of the first line after the block. Nothing is lost: the `index` line is a blob
/// hash, `---`/`+++` repeat the path, and mode, rename and similarity info move into the title line:
/// `diff X`, `diff X (deleted 100644)`, `diff A -> B (renamed 95%)`. Lines it cannot place (mode
/// change, copy, odd prefixes) stay as git printed them.
fn fold_diff_header(lines: &[&str], i: usize) -> (Vec<String>, usize) {
    let mut j = i + 1;
    let (mut new_mode, mut del_mode, mut sim) = (None, None, None);
    let (mut from, mut to) = (None, None);
    let (mut minus, mut plus) = (None, None);
    let mut others: Vec<&str> = Vec::new();
    while let Some(&l) = lines.get(j) {
        if let Some(m) = l.strip_prefix("new file mode ") {
            new_mode = Some(m);
        } else if let Some(m) = l.strip_prefix("deleted file mode ") {
            del_mode = Some(m);
        } else if let Some(s) = l.strip_prefix("similarity index ") {
            sim = Some(s);
        } else if let Some(f) = l.strip_prefix("rename from ") {
            from = Some(f);
        } else if let Some(t) = l.strip_prefix("rename to ") {
            to = Some(t);
        } else if l.starts_with("--- ") {
            minus = Some(l);
        } else if l.starts_with("+++ ") {
            plus = Some(l);
        } else if l.starts_with("old mode ")
            || l.starts_with("new mode ")
            || l.starts_with("dissimilarity index ")
            || l.starts_with("copy from ")
            || l.starts_with("copy to ")
        {
            others.push(l);
        } else if !l.starts_with("index ") {
            break;
        }
        j += 1;
    }
    let line = lines[i];
    let renamed = from.zip(to);
    let (a, b) = match (same_diff_path(line), renamed) {
        (Some(p), None) => (p, p),
        (_, Some((f, t))) if new_mode.is_none() && del_mode.is_none() => (f, t),
        _ => {
            // Unplaceable names: only the blob-hash line goes.
            let mut out = vec![line.to_string()];
            out.extend(lines[i + 1..j].iter().filter(|l| !l.starts_with("index ")).map(|l| l.to_string()));
            return (out, j);
        }
    };
    let mut title = if a == b { format!("diff {a}") } else { format!("diff {a} -> {b}") };
    let mut tags: Vec<String> = Vec::new();
    if let Some(m) = new_mode {
        tags.push(format!("new {m}"));
    }
    if let Some(m) = del_mode {
        tags.push(format!("deleted {m}"));
    }
    if renamed.is_some() {
        tags.push(format!("renamed {}", sim.unwrap_or("")).trim_end().to_string());
    }
    if !tags.is_empty() {
        title.push_str(&format!(" ({})", tags.join(", ")));
    }
    let mut out = vec![title];
    out.extend(others.iter().map(|l| l.to_string()));
    let want_minus = if new_mode.is_some() { "--- /dev/null".to_string() } else { format!("--- a/{a}") };
    let want_plus = if del_mode.is_some() { "+++ /dev/null".to_string() } else { format!("+++ b/{b}") };
    for (got, want) in [(minus, want_minus), (plus, want_plus)] {
        if let Some(g) = got.filter(|g| *g != want) {
            out.push(g.to_string());
        }
    }
    (out, j)
}

/// Whole-file diffs shrink to what an agent needs: that the file went or came, and how big it is. The
/// caller marks the digest clipped, so the full text is spooled and named. `folded` is the header block
/// `fold_diff_header` made and `at` the index of its hunk header. A deleted file of 6+ lines becomes one
/// line (its content is in git already); a new file of over 20 lines keeps its first 5 lines. Returns the
/// lines to print instead of the header block and the body, and the index after them; `None` leaves the
/// diff as it is (a smaller file, a mode change, a path with spaces, a body that does not match its
/// hunk header).
fn fold_whole_file(folded: &[String], lines: &[&str], at: usize) -> Option<(Vec<String>, usize)> {
    const DELETED_MIN: usize = 6;
    const NEW_MIN: usize = 21;
    const NEW_SHOWN: usize = 5;
    let [title] = folded else { return None };
    let (path, tag) = title.strip_prefix("diff ")?.rsplit_once(" (")?;
    let tag = tag.strip_suffix(')')?;
    if path.is_empty() || path.contains(char::is_whitespace) {
        return None;
    }
    let deleted = match tag.split_once(' ') {
        Some(("deleted", m)) if m.bytes().all(|b| b.is_ascii_digit()) => true,
        Some(("new", m)) if m.bytes().all(|b| b.is_ascii_digit()) => false,
        _ => return None,
    };
    let hunk = *lines.get(at)?;
    let count = if deleted { hunk.strip_prefix("@@ -1,")?.strip_suffix(" +0,0 @@")? } else { hunk.strip_prefix("@@ -0,0 +1,")?.strip_suffix(" @@")? };
    let n: usize = count.parse().ok()?;
    let min = if deleted { DELETED_MIN } else { NEW_MIN };
    if n < min {
        return None;
    }
    let sign = if deleted { '-' } else { '+' };
    let body = lines.get(at + 1..at + 1 + n)?;
    if !body.iter().all(|l| l.starts_with(sign)) {
        return None;
    }
    let mut end = at + 1 + n;
    while lines.get(end).is_some_and(|l| l.starts_with('\\')) {
        end += 1; // `\ No newline at end of file`
    }
    let rep = if deleted {
        vec![format!("deleted {path} ({n} lines)")]
    } else {
        let mut v = vec![title.clone(), hunk.to_string()];
        v.extend(body[..NEW_SHOWN].iter().map(|l| l.to_string()));
        v.push(format!("… {} more lines", n - NEW_SHOWN));
        v
    };
    Some((rep, end))
}

/// The file whose `diff --git` line is `lines[i]`: what to print for its header block, or for all of it when
/// `fold_whole_file` shrinks it, the index of the first line after that, and whether it was shrunk.
fn file_start(lines: &[&str], i: usize) -> (Vec<String>, usize, bool) {
    let (folded, next) = fold_diff_header(lines, i);
    match fold_whole_file(&folded, lines, next) {
        Some((shown, end)) => (shown, end, true),
        None => (folded, next, false),
    }
}

/// A diff short enough to show whole: only its headers are folded, every hunk header, context, `+` and
/// `-` line stays, except a whole-file body that `fold_whole_file` shrinks. `None` when there is nothing
/// to fold or the diff has merge-conflict columns. The flag says a whole-file body was folded, so the
/// full text is worth keeping.
pub(super) fn trim_diff_headers(text: &str) -> Option<(String, bool)> {
    if diff_is_combined(text) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut folded_whole = false;
    while i < lines.len() {
        if lines[i].starts_with("diff --git ") {
            let (shown, end, whole) = file_start(&lines, i);
            folded_whole |= whole;
            for l in shown {
                out.push_str(&l);
                out.push('\n');
            }
            i = end;
        } else {
            out.push_str(lines[i]);
            out.push('\n');
            i += 1;
        }
    }
    (out.len() < text.len()).then_some((out, folded_whole))
}

/// A merge-conflict diff marks each side with a column of its own; this reader knows one.
fn diff_is_combined(text: &str) -> bool {
    text.starts_with("diff --cc") || text.contains("\ndiff --cc ") || text.contains("\n@@@ ") || text.starts_with("@@@ ")
}

pub(super) fn git_diff(text: &str) -> Option<(String, usize, bool)> {
    if diff_is_combined(text) {
        return None;
    }
    let mut out = String::new();
    let mut omitted = 0usize;
    let mut clipped = false;
    let mut in_hunk = false;
    // Up to the first file of each commit: what `git show` and `git log -p` print about the commit,
    // in whatever `--format` was asked for.
    let mut in_message = true;
    // The encoded text below `GIT binary patch`.
    let mut in_binary = false;
    let mut changed = 0usize;
    let mut kept = 0usize;
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    let mut folded_whole = false;

    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.starts_with("diff --git ") {
            in_message = false;
            let (shown, end, whole) = file_start(&lines, i - 1);
            folded_whole |= whole;
            changed += usize::from(whole);
            omitted += (end - (i - 1)).saturating_sub(shown.len());
            for l in shown {
                out.push_str(&l);
                out.push('\n');
            }
            i = end;
            in_hunk = false;
            continue;
        }
        if line.starts_with("@@") {
            if clipped {
                omitted += 1;
                continue;
            }
            out.push_str(line);
            out.push('\n');
            in_hunk = true;
            continue;
        }
        // Inside a hunk `--- x` is the removed line `-- x`, not a file header. A note qx's redaction
        // put there (`[qx] no END line ...`) is not the end of the hunk either.
        if in_hunk && line.starts_with("[qx]") {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_hunk && !matches!(line.as_bytes().first(), None | Some(b' ' | b'+' | b'-' | b'\\')) {
            in_hunk = false; // `commit ...` of the next `git show` entry
            in_message = true;
        }
        let header = [
            "index ", "--- ", "+++ ", "new file mode", "deleted file mode", "old mode", "new mode", "similarity index",
            "dissimilarity index", "rename from", "rename to", "copy from", "copy to", "Binary files ", "GIT binary patch",
        ]
        .iter()
        .any(|h| line.starts_with(h));
        // Below `GIT binary patch` come blocks of `literal N` or `delta N`, encoded lines and a blank one.
        let block_over = i >= 2 && lines[i - 2].is_empty();
        let more = line.is_empty() || !block_over || line.starts_with("literal ") || line.starts_with("delta ");
        in_binary = !in_hunk && (line == "GIT binary patch" || (in_binary && more));
        // A file without hunks (binary, empty, renamed) ends where its header does.
        in_message |= !in_hunk && !header && !in_binary;
        if in_message && !clipped {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if !in_hunk
            && (line.starts_with("index ") || line.starts_with("--- ") || line.starts_with("+++ "))
        {
            omitted += 1;
            continue;
        }
        if in_hunk {
            if line.starts_with('+') || line.starts_with('-') {
                changed += 1;
                if kept >= 1200 {
                    clipped = true;
                    omitted += 1;
                    continue;
                }
                out.push_str(line);
                out.push('\n');
                kept += 1;
                continue;
            }
            if line.starts_with('\\') {
                out.push_str(line);
                out.push('\n');
                continue;
            }
            omitted += 1; // unchanged context
            continue;
        }
        if header && !clipped {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        omitted += 1;
    }

    if changed == 0 {
        return None;
    }
    if clipped {
        out.push_str(&format!("[qx] {omitted} diff lines omitted\n"));
    }
    Some((out, omitted, clipped || folded_whole))
}
