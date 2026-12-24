//! JSON: minified, and arrays of records as a table.

/// A JSON array of objects shows at most this many bytes of records (minified JSON; a table of them is
/// smaller), split 3:1 between its first and last records (the tail shows what the list ends with).
pub(super) const JSON_RECORD_BYTES: usize = 2000;

/// A file the agent reads whole is shown by plain compaction up to this many lines; only a longer one
/// (which would be cut to its first and last lines anyway) is shown as records.
pub(super) const JSON_READ_LINES: usize = 200;

/// Whitespace-stripped JSON and, for the first array of objects in it, the byte range of each element.
/// Only whitespace outside strings goes: numbers and key order stay byte-exact.
fn minify_json(t: &str) -> (String, Vec<(usize, usize)>) {
    let mut out = String::with_capacity(t.len());
    let mut recs: Vec<(usize, usize)> = Vec::new();
    let (mut in_str, mut esc) = (false, false);
    let mut depth = 0usize;
    // Depth of the record array while it is open (its elements' commas are at this depth).
    let mut rec_depth: Option<usize> = None;
    let mut found = false;
    for (at, ch) in t.char_indices() {
        if in_str {
            out.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                out.push(ch);
            }
            '[' | '{' => {
                out.push(ch);
                depth += 1;
                if ch == '[' && !found && t[at + 1..].trim_start().starts_with('{') {
                    found = true;
                    rec_depth = Some(depth);
                    recs.push((out.len(), 0));
                }
            }
            ']' | '}' => {
                if ch == ']' && rec_depth == Some(depth) {
                    if let Some(last) = recs.last_mut() {
                        last.1 = out.len();
                    }
                    rec_depth = None;
                }
                depth = depth.saturating_sub(1);
                out.push(ch);
            }
            ',' => {
                if rec_depth == Some(depth) {
                    if let Some(last) = recs.last_mut() {
                        last.1 = out.len();
                    }
                    out.push(ch);
                    recs.push((out.len(), 0));
                } else {
                    out.push(ch);
                }
            }
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    (out, recs)
}

/// Minify a JSON reply. A file the agent asked to read (`cat package.json`) is read to be edited, so it
/// stays whole unless it is long enough for plain compaction to cut it. An array of objects is shown one
/// minified record per line (the text stays valid JSON), so the byte budget keeps more records than the
/// pretty-printed lines would, from the head and the tail; the rest is counted, and spooled by the
/// caller as an omission. Once records are left out (the text is no longer the whole JSON anyway),
/// records of one shape are shown as a table (`json_table`): the keys once, not on every record.
pub(super) fn json_min(label: &str, text: &str) -> Option<(String, usize)> {
    let t = text.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return None;
    }
    let reader = label.split_whitespace().next().unwrap_or("");
    let reads = matches!(reader, "cat" | "type" | "jq" | "get-content" | "gc" | "bat" | "head" | "tail" | "less" | "more");
    if reads && t.lines().count() <= JSON_READ_LINES {
        return None;
    }
    // Validate, then strip whitespace only. A raw value is checked without building the tree, which for
    // a 16 MiB reply would be ten times its size.
    serde_json::from_str::<&serde_json::value::RawValue>(t).ok()?;
    let (out, recs) = minify_json(t);
    if recs.len() < 2 {
        if reads || out.len() + 1 >= t.len() {
            return None;
        }
        return Some((format!("{out}\n"), 0));
    }
    let n = recs.len();
    let len = |k: usize| recs[k].1 - recs[k].0 + 1;
    // The first and the last record always show (a cut one is spooled); more while the budget lasts.
    let (mut head, mut head_used) = (1, len(0));
    while head + 1 < n && head_used + len(head) <= JSON_RECORD_BYTES * 3 / 4 {
        head_used += len(head);
        head += 1;
    }
    let (mut tail, mut tail_used) = (1, len(n - 1));
    while head + tail < n && tail_used + len(n - 1 - tail) <= JSON_RECORD_BYTES / 4 {
        tail_used += len(n - 1 - tail);
        tail += 1;
    }
    let hidden = n - head - tail;
    let shown: Vec<usize> = (0..head).chain(n - tail..n).collect();
    let table = if hidden > 0 { json_table(shown.iter().map(|&k| &out[recs[k].0..recs[k].1])) } else { None };
    let mut s = String::with_capacity(head_used + tail_used + 128);
    s.push_str(&out[..recs[0].0]);
    s.push('\n');
    if let Some((header, _)) = &table {
        s.push_str(header);
    }
    for (i, &k) in shown.iter().enumerate() {
        if k == n - tail && hidden > 0 {
            s.push_str(&format!("[qx] {hidden} of {n} records not shown\n"));
        }
        match &table {
            Some((_, rows)) => s.push_str(&rows[i]),
            None => {
                s.push_str(&out[recs[k].0..recs[k].1]);
                if k + 1 < n {
                    s.push(',');
                }
            }
        }
        s.push('\n');
    }
    s.push_str(&out[recs[n - 1].1..]);
    s.push('\n');
    if s.len() >= t.len() {
        return None;
    }
    Some((s, hidden))
}

/// Records of one shape as a table: a header line `[qx] records as rows: id,name,address.zip`, then one
/// row per record of its minified JSON values (`1,"ann","Z1"`). Every record must be an object with
/// the same keys in the same order; an object value is flattened one level (`address.zip`), and a
/// column with one value in each of 3+ rows is said once in the header: `(every row shown: tags=[])`.
/// `None` keeps the records as JSON lines.
fn json_table<'a>(records: impl Iterator<Item = &'a str>) -> Option<(String, Vec<String>)> {
    let mut rows: Vec<Vec<(String, &str)>> = Vec::new();
    for r in records {
        let mut cells = Vec::new();
        for (k, v) in json_members(r)? {
            match json_members(v).filter(|m| !m.is_empty()) {
                Some(sub) => cells.extend(sub.into_iter().map(|(s, sv)| (format!("{k}.{s}"), sv))),
                None => cells.push((k.to_string(), v)),
            }
        }
        if rows.first().is_some_and(|f| f.len() != cells.len() || f.iter().zip(&cells).any(|(a, b)| a.0 != b.0)) {
            return None;
        }
        rows.push(cells);
    }
    let first = rows.first()?;
    let fixed: Vec<bool> = (0..first.len()).map(|c| rows.len() >= 3 && rows.iter().all(|r| r[c].1 == first[c].1)).collect();
    if fixed.iter().all(|&f| f) {
        return None;
    }
    let pick = |row: &[(String, &'a str)], want: bool| -> Vec<(String, &'a str)> {
        row.iter().zip(&fixed).filter(|(_, f)| **f == want).map(|(c, _)| c.clone()).collect()
    };
    let cols: Vec<String> = pick(first, false).into_iter().map(|(k, _)| k).collect();
    let mut header = format!("[qx] records as rows: {}", cols.join(","));
    let same: Vec<String> = pick(first, true).into_iter().map(|(k, v)| format!("{k}={v}")).collect();
    if !same.is_empty() {
        header.push_str(&format!(" (every row shown: {})", same.join(", ")));
    }
    header.push('\n');
    let rows = rows.iter().map(|r| pick(r, false).into_iter().map(|(_, v)| v).collect::<Vec<_>>().join(",")).collect();
    Some((header, rows))
}

/// The `"key":value` members of a minified JSON object; `None` when `t` is not an object or a key is
/// not a plain name a table header can show (empty, escaped, or holding `,.=` or a space).
pub(super) fn json_members(t: &str) -> Option<Vec<(&str, &str)>> {
    let body = t.strip_prefix('{')?.strip_suffix('}')?;
    let mut members = Vec::new();
    if body.is_empty() {
        return Some(members);
    }
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    let mut cuts = Vec::new();
    for (i, c) in body.bytes().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.checked_sub(1)?,
            b',' if depth == 0 => cuts.push(i),
            _ => {}
        }
    }
    cuts.push(body.len());
    let mut from = 0;
    for to in cuts {
        let m = body[from..to].strip_prefix('"')?;
        let q = m.find('"')?;
        let (key, value) = (&m[..q], m[q + 1..].strip_prefix(':')?);
        if key.is_empty() || key.contains(['\\', ',', '.', '=', ' ']) || value.is_empty() {
            return None;
        }
        members.push((key, value));
        from = to + 1;
    }
    Some(members)
}
