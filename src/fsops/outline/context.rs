//! `context`: files, symbols and their callers packed into a byte budget.

use super::*;

pub(super) const DEFAULT_CONTEXT_BUDGET: usize = 4_096;
pub(super) const MIN_CONTEXT_BUDGET: usize = 512;
pub(super) const MAX_CONTEXT_BUDGET: usize = 65_536;

pub(super) fn clip_utf8(s: &str, max_bytes: usize) -> &str {
    &s[..floor_boundary(s, max_bytes)]
}

/// Deterministically pack priority-ordered sections into at most `budget.max(64)` bytes,
/// respecting UTF-8 char boundaries and trimming on clean line boundaries whenever possible.
pub(crate) fn pack_sections(header: &str, sections: &[(&str, String)], budget: usize) -> (String, Vec<String>, bool) {
    let cap = budget.max(64);
    let hdr = header.trim_end();
    let mut out = clip_utf8(hdr, cap).to_string();
    let mut included: Vec<String> = Vec::new();
    let mut truncated = out.len() < hdr.len();

    for (title, raw_body) in sections {
        let body = raw_body.trim_end();
        if body.is_empty() {
            continue;
        }
        let prefix = format!("\n\n## {title}\n");
        let needed = prefix.len().saturating_add(body.len());
        if out.len().saturating_add(needed) <= cap {
            out.push_str(&prefix);
            out.push_str(body);
            included.push((*title).to_string());
            continue;
        }

        truncated = true;
        let footer = format!("\n[qx] trimmed at {cap}B budget; raise --budget");
        let avail = cap.saturating_sub(out.len()).saturating_sub(footer.len());
        if avail > prefix.len() {
            let body_cap = avail - prefix.len();
            let raw_slice = clip_utf8(body, body_cap);
            let clean_slice = if raw_slice.len() < body.len() {
                match raw_slice.rfind('\n') {
                    Some(nl) if nl > 0 => &raw_slice[..nl],
                    _ => raw_slice,
                }
            } else {
                raw_slice
            };
            let clean_slice = clean_slice.trim_end();
            if !clean_slice.is_empty() {
                out.push_str(&prefix);
                out.push_str(clean_slice);
                included.push((*title).to_string());
            }
        }
        if out.len().saturating_add(footer.len()) <= cap {
            out.push_str(&footer);
        }
        break;
    }

    debug_assert!(out.len() <= cap);
    (out, included, truncated)
}

pub(in crate::fsops) fn context(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let path = path_arg(args).map(str::trim).filter(|s| !s.is_empty());
    let query = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let budget = usize_arg(
        args,
        if args.get("limit").is_some() { "limit" } else { "max_results" },
        DEFAULT_CONTEXT_BUDGET,
        MIN_CONTEXT_BUDGET,
        MAX_CONTEXT_BUDGET,
    )?;
    let mut packer = Packer {
        root,
        include: opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty()),
        all: bool_arg(args, "all", false),
        budget,
        sections: Vec::new(),
        files: Vec::new(),
        raw_bytes: 0,
        incomplete: false,
    };
    let (mode, target) = packer.gather(path, query)?;
    Ok(packer.reply(mode, &target))
}

/// One `context` reply on its way: where it looks, and what it has gathered.
struct Packer<'a> {
    root: &'a Root,
    include: Option<&'a str>,
    all: bool,
    budget: usize,
    /// Most important first: the budget cuts from the end.
    sections: Vec<(&'static str, String)>,
    files: Vec<String>,
    raw_bytes: usize,
    /// A slice was trimmed, or a scan lost a worker.
    incomplete: bool,
}

impl Packer<'_> {
    /// Fills the sections for what was asked, and returns the mode and the name of the target.
    fn gather(&mut self, path: Option<&str>, query: Option<&str>) -> Result<(&'static str, String), FsError> {
        if let Some(p) = path.filter(|&p| p != ".") {
            let file = self.root.resolve_read(p).map_err(|e| e.fb("read"))?;
            let md = fs::metadata(&file).map_err(|e| FsError::io(format!("cannot read \"{p}\""), e).fb("read"))?;
            if md.is_file() {
                return match query {
                    Some(name) => self.file_symbol(&file, p, name),
                    None => self.file(&file, p),
                };
            }
        }
        let Some(query) = query else {
            return self.folder(path.unwrap_or("."));
        };
        // Without a path the query itself may name a file, or `file:symbol`.
        if path.is_none() {
            if let Some((file, name)) = split_file_symbol(self.root, query) {
                return self.file_symbol(&file, query, &name);
            }
            if let Some(file) = self.root.resolve_read(query).ok().filter(|p| p.is_file()) {
                return self.file(&file, query);
            }
        }
        self.symbol(path.unwrap_or("."), query)
    }

    /// A file: its outline and its first lines.
    fn file(&mut self, path: &Path, raw: &str) -> Result<(&'static str, String), FsError> {
        let text = self.read(path, raw)?;
        let shown = self.root.display(path);
        push_unique(&mut self.files, shown.clone());
        if let Some(lang) = lang_for(path) {
            self.outline(lang, &text, 80);
        }
        let total = count_lines(text.as_bytes());
        if total > 0 {
            self.sections.push(("head", format_numbered_span(&text, 1, total.min(80))));
        }
        Ok(("file", shown))
    }

    /// A symbol in a known file: its body, who uses it, and the file's outline.
    fn file_symbol(&mut self, path: &Path, raw: &str, name: &str) -> Result<(&'static str, String), FsError> {
        let text = self.read(path, raw)?;
        let shown = self.root.display(path);
        push_unique(&mut self.files, shown.clone());
        let Some(lang) = lang_for(path) else {
            return Err(FsError::new(
                "FS_UNSUPPORTED",
                format!("no outline grammar for \"{shown}\" to resolve symbol \"{name}\""),
            )
            .fb("read"));
        };
        let (matches, hints) = resolve_symbol_spans(lang, &text, name);
        let Some(first) = matches.first() else {
            let hint = if hints.is_empty() { String::new() } else { format!(" (available: {})", hints.join(", ")) };
            return Err(FsError::new("FS_NOT_FOUND", format!("symbol \"{name}\" not found in \"{shown}\"{hint}")).fb("read"));
        };
        let bodies: Vec<String> =
            matches.iter().take(2).map(|m| numbered_body(&shown, &text, m.start, m.end, &m.signature)).collect();
        let callers = self.callers(&self.root.cwd, ".", &first.name);
        self.slices("slice", &bodies, callers);
        self.outline(lang, &text, 40);
        Ok(("file_symbol", format!("{shown}:{}", first.name)))
    }

    /// A symbol looked up in a folder: its definitions, the first two bodies, and who uses the first.
    fn symbol(&mut self, raw: &str, query: &str) -> Result<(&'static str, String), FsError> {
        let scope = self.root.resolve_read(raw).map_err(|e| e.fb("grep"))?;
        let found = collect_symbols(self.root, &scope, raw, Some(query), self.include, 20, self.all)?;
        self.raw_bytes = self.raw_bytes.saturating_add(found.raw_bytes);
        self.incomplete |= found.failed;
        self.sections.push(("definitions", render_symbols(&found)));
        if let Some(first) = found.shown.first() {
            let mut bodies = Vec::new();
            for hit in found.shown.iter().take(2) {
                push_unique(&mut self.files, hit.path.clone());
                let Ok(file) = self.root.resolve_read(&hit.path) else { continue };
                if let Ok(text) = self.read(&file, &hit.path) {
                    bodies.push(numbered_body(&hit.path, &text, hit.start, hit.end, &hit.signature));
                }
            }
            let callers = self.callers(&scope, raw, &first.name);
            self.slices("slices", &bodies, callers);
        }
        Ok(("symbol", query.to_string()))
    }

    /// A folder: what kind of project it is, and its first symbols when the budget has room for them.
    fn folder(&mut self, raw: &str) -> Result<(&'static str, String), FsError> {
        let scope = self.root.resolve_read(raw).map_err(|e| e.fb("list"))?;
        let (summary, read) = orient::orient_summary_text(self.root, &scope, self.all);
        self.raw_bytes = self.raw_bytes.saturating_add(read);
        self.sections.push(("orient", summary));
        if self.budget >= 1536 {
            if let Ok(found) = collect_symbols(self.root, &scope, raw, None, self.include, 25, self.all) {
                self.incomplete |= found.failed;
                for hit in &found.shown {
                    push_unique(&mut self.files, hit.path.clone());
                }
                if !found.shown.is_empty() || found.failed {
                    self.sections.push(("symbols", render_symbols(&found)));
                }
            }
        }
        Ok(("repo", self.root.display(&scope)))
    }

    fn read(&mut self, path: &Path, raw: &str) -> Result<String, FsError> {
        let (text, len) = read_text_for_context(path, raw)?;
        self.raw_bytes = self.raw_bytes.saturating_add(len);
        Ok(text)
    }

    fn outline(&mut self, lang: &str, text: &str, max_items: usize) {
        let syms = extract_symbols(lang, text);
        if !syms.is_empty() {
            self.sections.push(("outline", format_outline_compact(&syms, max_items)));
        }
    }

    /// Who uses `name` under `scope`, if anyone does.
    fn callers(&mut self, scope: &Path, raw: &str, name: &str) -> Option<String> {
        let found = collect_refs(self.root, scope, raw, name, self.include, 25, self.all).ok()?;
        self.raw_bytes = self.raw_bytes.saturating_add(found.raw_bytes);
        self.incomplete |= found.failed;
        for hit in &found.shown {
            push_unique(&mut self.files, hit.path.clone());
        }
        (!found.shown.is_empty() || found.failed).then(|| render_refs(&found))
    }

    /// Adds the bodies, trimmed when callers need the room, and then the callers.
    fn slices(&mut self, title: &'static str, bodies: &[String], callers: Option<String>) {
        if !bodies.is_empty() {
            let mut text = bodies.join("\n\n").trim_end().to_string();
            if callers.is_some() {
                let (kept, cut) = reserve_slice_budget(&text, self.budget);
                text = kept;
                self.incomplete |= cut;
            }
            self.sections.push((title, text));
        }
        if let Some(callers) = callers {
            self.sections.push(("callers", callers));
        }
    }

    fn reply(self, mode: &str, target: &str) -> Reply {
        let badge = orient::repo_badge(&self.root.cwd);
        let header = format!("[context] {badge} | mode={mode} | target={target} | budget={}B", self.budget);
        let (text, included, cut) = pack_sections(&header, &self.sections, self.budget);
        let structured = json!({
            "op": "context",
            "mode": mode,
            "target": target,
            "budget": self.budget,
            "bytes": text.len(),
            "raw_bytes": self.raw_bytes,
            "estimated_tokens": text.len().div_ceil(4),
            "sections": included,
            "files": self.files.len(),
            "file_paths": self.files,
            "truncated": cut || self.incomplete,
            "text": text,
        });
        Reply { text, structured, ..Reply::default() }
    }
}

pub(super) fn split_file_symbol(root: &Root, raw: &str) -> Option<(PathBuf, String)> {
    let (left, right) = raw.rsplit_once(':')?;
    if left.len() <= 1 || right.is_empty() || left.ends_with('/') || left.ends_with('\\') {
        return None;
    }
    let resolved = root.resolve_read(left).ok()?;
    resolved.is_file().then(|| (resolved, right.to_string()))
}

pub(super) fn read_text_for_context(path: &Path, raw: &str) -> Result<(String, usize), FsError> {
    let (bytes, _) = read_file(path, "read")?;
    if is_binary(&bytes) {
        return Err(FsError::new(
            "FS_BINARY",
            format!("cannot pack context for \"{raw}\": binary data"),
        )
        .fb("read"));
    }
    let len = bytes.len();
    Ok((decode_text(&bytes).into_owned(), len))
}

pub(super) fn format_numbered_span(text: &str, lo: usize, hi: usize) -> String {
    let total = count_lines(text.as_bytes());
    let start = lo.max(1);
    let end = hi.min(total);
    let mut out = String::new();
    for (idx, line) in text.split('\n').take(total).enumerate() {
        let n = idx + 1;
        if n < start {
            continue;
        }
        if n > end {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let _ = write!(out, "{n}{}{line}", after_number());
    }
    out
}

pub(super) fn format_outline_compact(syms: &[Symbol], max_items: usize) -> String {
    let mut out = String::new();
    for s in syms.iter().take(max_items) {
        if s.start == s.end {
            let _ = writeln!(out, "{} [{}] {}", s.start, s.kind, s.signature);
        } else {
            let _ = writeln!(out, "{}-{} [{}] {}", s.start, s.end, s.kind, s.signature);
        }
    }
    if syms.len() > max_items {
        let _ = writeln!(out, "... ({} more symbols)", syms.len() - max_items);
    }
    out.trim_end().to_string()
}

pub(super) fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// A symbol's `path:start-end (signature)` line and its numbered lines.
fn numbered_body(path: &str, text: &str, start: usize, end: usize, signature: &str) -> String {
    format!("{path}:{start}-{end} ({signature})\n{}", format_numbered_span(text, start, end))
}

pub(super) fn reserve_slice_budget(slice_text: &str, total_budget: usize) -> (String, bool) {
    let slice_cap = (total_budget * 60) / 100;
    if slice_text.len() <= slice_cap || slice_cap < 128 {
        return (slice_text.to_string(), false);
    }
    let note = "\n... (slice trimmed to reserve room for callers)";
    let keep = slice_cap.saturating_sub(note.len());
    let cut = clip_utf8(slice_text, keep);
    let clean = match cut.rfind('\n') {
        Some(nl) if nl > 0 => &cut[..nl],
        _ => cut,
    };
    (format!("{}{note}", clean.trim_end()), true)
}
