//! `context`: files, symbols and their callers packed into a byte budget.

use super::*;

pub(super) const DEFAULT_CONTEXT_BUDGET: usize = 4_096;
pub(super) const MIN_CONTEXT_BUDGET: usize = 512;
pub(super) const MAX_CONTEXT_BUDGET: usize = 65_536;

pub(super) struct ContextResult {
    pub(super) mode: &'static str,
    pub(super) target: String,
    pub(super) budget: usize,
    pub(super) raw_bytes: usize,
    pub(super) text: String,
    pub(super) sections: Vec<String>,
    pub(super) files: Vec<String>,
    pub(super) truncated: bool,
}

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
    let raw_path = path_arg(args).map(str::trim).filter(|s| !s.is_empty());
    let query = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let include = opt_str(args, "include").map(str::trim).filter(|s| !s.is_empty());
    let all = bool_arg(args, "all", false);
    let budget = usize_arg(
        args,
        if args.get("limit").is_some() { "limit" } else { "max_results" },
        DEFAULT_CONTEXT_BUDGET,
        MIN_CONTEXT_BUDGET,
        MAX_CONTEXT_BUDGET,
    )?;
    let res = collect_context(root, raw_path, query, include, budget, all)?;
    let structured = context_json(&res);
    Ok(Reply {
        text: res.text,
        structured,
        ..Reply::default()
    })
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
        let _ = write!(out, "{n}: {line}");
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

pub(super) fn collect_context(
    root: &Root,
    raw_path: Option<&str>,
    query: Option<&str>,
    include: Option<&str>,
    budget: usize,
    all: bool,
) -> Result<ContextResult, FsError> {
    let badge = orient::repo_badge(&root.cwd);
    let mut sections: Vec<(&str, String)> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut raw_bytes = 0usize;

    // Resolve file vs file:symbol vs symbol vs repo mode cleanly.
    let explicit_file = match raw_path {
        Some(p) if p != "." => {
            let r = root.resolve_read(p).map_err(|e| e.fb("read"))?;
            let md = fs::metadata(&r).map_err(|e| FsError::io(format!("cannot read \"{p}\""), e).fb("read"))?;
            if md.is_file() { Some((r, p.to_string())) } else { None }
        }
        _ => None,
    };

    let mut slice_trimmed = false;
    let (mode, target_label): (&'static str, String) = if let Some((file_path, raw_p)) = explicit_file {
        if let Some(sym_q) = query {
            pack_file_symbol(root, &file_path, &raw_p, sym_q, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
        } else {
            pack_file(root, &file_path, &raw_p, &mut sections, &mut files, &mut raw_bytes)?
        }
    } else if let Some(q) = query {
        if raw_path.is_none() {
            if let Some((file_path, sym_name)) = split_file_symbol(root, q) {
                pack_file_symbol(root, &file_path, q, &sym_name, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
            } else if let Some(file_path) = root.resolve_read(q).ok().filter(|p| p.is_file()) {
                pack_file(root, &file_path, q, &mut sections, &mut files, &mut raw_bytes)?
            } else {
                pack_symbol_query(root, raw_path.unwrap_or("."), q, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
            }
        } else {
            pack_symbol_query(root, raw_path.unwrap_or("."), q, include, budget, all, &mut sections, &mut files, &mut raw_bytes, &mut slice_trimmed)?
        }
    } else {
        let scope_raw = raw_path.unwrap_or(".");
        let scope_dir = root.resolve_read(scope_raw).map_err(|e| e.fb("list"))?;
        let (orient_txt, orient_raw) = orient::orient_summary_text(root, &scope_dir, all);
        raw_bytes = raw_bytes.saturating_add(orient_raw);
        sections.push(("orient", orient_txt));
        if budget >= 1536 {
            if let Ok(sym_res) = collect_symbols(root, &scope_dir, scope_raw, None, include, 25, all) {
                if !sym_res.shown.is_empty() {
                    for h in &sym_res.shown {
                        push_unique(&mut files, h.path.clone());
                    }
                    sections.push(("symbols", render_symbols(&sym_res)));
                }
            }
        }
        ("repo", root.display(&scope_dir))
    };

    let header = format!("[context] {badge} | mode={mode} | target={target_label} | budget={budget}B");
    let (text, included, packed_trunc) = pack_sections(&header, &sections, budget);
    Ok(ContextResult {
        mode,
        target: target_label,
        budget,
        raw_bytes,
        text,
        sections: included,
        files,
        truncated: packed_trunc || slice_trimmed,
    })
}

pub(super) fn pack_file(
    root: &Root,
    file_path: &Path,
    raw_p: &str,
    sections: &mut Vec<(&'static str, String)>,
    files: &mut Vec<String>,
    raw_bytes: &mut usize,
) -> Result<(&'static str, String), FsError> {
    let (text, bytes_len) = read_text_for_context(file_path, raw_p)?;
    *raw_bytes = raw_bytes.saturating_add(bytes_len);
    let disp = root.display(file_path);
    push_unique(files, disp.clone());
    if let Some(lang) = lang_for(file_path) {
        let syms = extract_symbols(lang, &text);
        if !syms.is_empty() {
            sections.push(("outline", format_outline_compact(&syms, 80)));
        }
    }
    let total = count_lines(text.as_bytes());
    if total > 0 {
        sections.push(("head", format_numbered_span(&text, 1, total.min(80))));
    }
    Ok(("file", disp))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_file_symbol(
    root: &Root,
    file_path: &Path,
    raw_p: &str,
    sym_name: &str,
    include: Option<&str>,
    budget: usize,
    all: bool,
    sections: &mut Vec<(&'static str, String)>,
    files: &mut Vec<String>,
    raw_bytes: &mut usize,
    slice_trimmed: &mut bool,
) -> Result<(&'static str, String), FsError> {
    let (text, bytes_len) = read_text_for_context(file_path, raw_p)?;
    *raw_bytes = raw_bytes.saturating_add(bytes_len);
    let disp = root.display(file_path);
    push_unique(files, disp.clone());
    let Some(lang) = lang_for(file_path) else {
        return Err(FsError::new(
            "FS_UNSUPPORTED",
            format!("no outline grammar for \"{disp}\" to resolve symbol \"{sym_name}\""),
        )
        .fb("read"));
    };
    let (matches, hints) = resolve_symbol_spans(lang, &text, sym_name);
    if matches.is_empty() {
        let hint = if hints.is_empty() {
            String::new()
        } else {
            format!(" (available: {})", hints.join(", "))
        };
        return Err(FsError::new(
            "FS_NOT_FOUND",
            format!("symbol \"{sym_name}\" not found in \"{disp}\"{hint}"),
        )
        .fb("read"));
    }
    let mut slice_buf = String::new();
    for (idx, m) in matches.iter().take(2).enumerate() {
        if idx > 0 {
            slice_buf.push('\n');
        }
        let _ = writeln!(slice_buf, "{disp}:{}-{} ({})", m.start, m.end, m.signature);
        slice_buf.push_str(&format_numbered_span(&text, m.start, m.end));
        slice_buf.push('\n');
    }
    let lookup_name = matches[0].name.as_str();
    let callers_text = collect_refs(root, &root.cwd, ".", lookup_name, include, 25, all)
        .ok()
        .and_then(|refs_res| {
            *raw_bytes = raw_bytes.saturating_add(refs_res.raw_bytes);
            if refs_res.shown.is_empty() {
                None
            } else {
                for h in &refs_res.shown {
                    push_unique(files, h.path.clone());
                }
                Some(render_refs(&refs_res))
            }
        });
    let mut slice_text = slice_buf.trim_end().to_string();
    if callers_text.is_some() {
        let (trimmed, did_trim) = reserve_slice_budget(&slice_text, budget);
        slice_text = trimmed;
        *slice_trimmed |= did_trim;
    }
    sections.push(("slice", slice_text));
    if let Some(ct) = callers_text {
        sections.push(("callers", ct));
    }
    let syms = extract_symbols(lang, &text);
    if !syms.is_empty() {
        sections.push(("outline", format_outline_compact(&syms, 40)));
    }
    Ok(("file_symbol", format!("{disp}:{lookup_name}")))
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

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_symbol_query(
    root: &Root,
    scope_raw: &str,
    query: &str,
    include: Option<&str>,
    budget: usize,
    all: bool,
    sections: &mut Vec<(&'static str, String)>,
    files: &mut Vec<String>,
    raw_bytes: &mut usize,
    slice_trimmed: &mut bool,
) -> Result<(&'static str, String), FsError> {
    let scope_dir = root.resolve_read(scope_raw).map_err(|e| e.fb("grep"))?;
    let sym_res = collect_symbols(root, &scope_dir, scope_raw, Some(query), include, 20, all)?;
    *raw_bytes = raw_bytes.saturating_add(sym_res.raw_bytes);
    sections.push(("definitions", render_symbols(&sym_res)));

    if !sym_res.shown.is_empty() {
        let mut slice_buf = String::new();
        for (idx, hit) in sym_res.shown.iter().take(2).enumerate() {
            push_unique(files, hit.path.clone());
            if let Ok(resolved) = root.resolve_read(&hit.path) {
                if let Ok((text, b_len)) = read_text_for_context(&resolved, &hit.path) {
                    *raw_bytes = raw_bytes.saturating_add(b_len);
                    if idx > 0 {
                        slice_buf.push('\n');
                    }
                    let _ = writeln!(slice_buf, "{}:{}-{} ({})", hit.path, hit.start, hit.end, hit.signature);
                    slice_buf.push_str(&format_numbered_span(&text, hit.start, hit.end));
                    slice_buf.push('\n');
                }
            }
        }

        let top_name = sym_res.shown[0].name.as_str();
        let callers_text = collect_refs(root, &scope_dir, scope_raw, top_name, include, 25, all)
            .ok()
            .and_then(|refs_res| {
                *raw_bytes = raw_bytes.saturating_add(refs_res.raw_bytes);
                if refs_res.shown.is_empty() {
                    None
                } else {
                    for h in &refs_res.shown {
                        push_unique(files, h.path.clone());
                    }
                    Some(render_refs(&refs_res))
                }
            });

        if !slice_buf.is_empty() {
            let mut slice_text = slice_buf.trim_end().to_string();
            if callers_text.is_some() {
                let (trimmed, did_trim) = reserve_slice_budget(&slice_text, budget);
                slice_text = trimmed;
                *slice_trimmed |= did_trim;
            }
            sections.push(("slices", slice_text));
        }
        if let Some(ct) = callers_text {
            sections.push(("callers", ct));
        }
    }
    Ok(("symbol", query.to_string()))
}

pub(super) fn context_json(r: &ContextResult) -> Value {
    json!({
        "op": "context",
        "mode": r.mode,
        "target": r.target,
        "budget": r.budget,
        "bytes": r.text.len(),
        "raw_bytes": r.raw_bytes,
        "estimated_tokens": r.text.len().div_ceil(4),
        "sections": r.sections,
        "files": r.files.len(),
        "file_paths": r.files,
        "truncated": r.truncated,
        "text": r.text,
    })
}
