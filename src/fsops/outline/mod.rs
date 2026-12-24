//! What a file declares: the `outline` op and the CLI's outline and slice, over the modules here.

mod context;
mod diff_symbols;
mod impact;
mod lang;
mod refs;
mod sources;
mod symbols;

use super::*;
use std::fmt::Write as _;
use context::*;
use impact::*;
use lang::*;
use refs::*;
use sources::*;
use symbols::*;
#[cfg(test)]
pub(crate) use context::pack_sections;
pub(super) use context::context;
#[cfg(test)]
pub(crate) use diff_symbols::parse_diff_hunks;
pub(super) use diff_symbols::diff_symbols;
#[cfg(test)]
pub(crate) use impact::{ImpactNode, compute_impact_bfs};
pub(super) use impact::impact;
pub(crate) use lang::{lang_for, resolve_symbol_spans};
#[cfg(test)]
pub(crate) use lang::{code_segments, extract_symbols};
pub(super) use refs::refs;
pub(super) use sources::{cache_dirs, is_code_lang, scan_files};
pub(super) use symbols::symbols;

const DEFAULT_OUTLINE_LIMIT: usize = 200;
const MAX_OUTLINE_LIMIT: usize = 1_000;
const DEFAULT_OUTLINE_FILES: usize = 32;
const MAX_OUTLINE_FILES: usize = 100;
const MAX_SIG_CHARS: usize = 140;

#[derive(Clone, Debug)]
pub(crate) struct Symbol {
    pub start: usize,
    pub end: usize,
    pub depth: usize,
    pub kind: &'static str,
    pub name: String,
    pub signature: String,
}

pub(crate) struct FileOutline {
    pub path: String,
    pub lang: Option<&'static str>,
    pub lines: usize,
    pub raw_bytes: usize,
    pub total_symbols: usize,
    pub shown: Vec<Symbol>,
    pub truncated: bool,
}

pub(super) fn outline(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let filter = opt_str(args, "pattern").map(str::trim).filter(|s| !s.is_empty());
    let limit = usize_arg(args, "limit", DEFAULT_OUTLINE_LIMIT, 1, MAX_OUTLINE_LIMIT)?;
    let max_files = usize_arg(args, "max_results", DEFAULT_OUTLINE_FILES, 1, MAX_OUTLINE_FILES)?;
    let all = bool_arg(args, "all", false);
    let target = root.resolve_read(raw).map_err(|e| e.fb("read"))?;
    let md = fs::metadata(&target)
        .map_err(|e| FsError::io(format!("cannot read \"{raw}\""), e).fb("read"))?;
    if md.is_dir() {
        return Ok(outline_dir(root, &target, filter, limit, max_files, all));
    }
    let fo = outline_single_file(root, &target, raw, filter, limit)?;
    let text = render_file_outline(&fo);
    let structured = json!({
        "op": "outline",
        "path": fo.path,
        "lang": fo.lang.unwrap_or("unknown"),
        "lines": fo.lines,
        "count": fo.total_symbols,
        "shown": fo.shown.len(),
        "truncated": fo.truncated,
        "bytes": fo.raw_bytes,
        "symbols": symbols_json(&fo.shown),
    });
    Ok(Reply { text, structured, raw: fo.raw_bytes, ..Reply::default() })
}

fn outline_dir(
    root: &Root,
    dir: &Path,
    filter: Option<&str>,
    limit: usize,
    max_files: usize,
    all: bool,
) -> Reply {
    let files = outlinable_files(root, dir, all);
    let mut out = String::new();
    let mut file_objs = Vec::new();
    let mut total_symbols = 0usize;
    let mut total_bytes = 0usize;
    let mut shown_files = 0usize;
    let mut truncated = false;
    for path in files {
        if shown_files >= max_files || out.len() >= CLIENT_REPLY_BYTES - 2_000 {
            truncated = true;
            break;
        }
        let disp = root.display(&path);
        let Ok(fo) = outline_single_file(root, &path, &disp, filter, limit) else {
            continue;
        };
        if filter.is_some() && fo.shown.is_empty() {
            continue;
        }
        total_bytes += fo.raw_bytes;
        total_symbols += fo.shown.len();
        shown_files += 1;
        out.push_str(&render_file_outline(&fo));
        out.push('\n');
        file_objs.push(json!({
            "path": fo.path,
            "lang": fo.lang.unwrap_or("unknown"),
            "lines": fo.lines,
            "count": fo.total_symbols,
            "symbols": symbols_json(&fo.shown),
        }));
    }
    if out.is_empty() {
        out = match filter {
            Some(f) => format!("no outline symbols matching \"{f}\" under {}", root.display(dir)),
            None => format!("no supported source files under {}", root.display(dir)),
        };
    } else if truncated {
        let _ = writeln!(out, "[qx] output capped at {shown_files} files; pass a narrower path or pattern");
    }
    Reply {
        text: out.trim_end().to_string(),
        structured: json!({
            "op": "outline",
            "path": root.display(dir),
            "files": shown_files,
            "count": total_symbols,
            "truncated": truncated,
            "bytes": total_bytes,
            "items": file_objs,
        }),
        raw: total_bytes,
        ..Reply::default()
    }
}

fn outlinable_files(root: &Root, dir: &Path, all: bool) -> Vec<PathBuf> {
    let (buckets, _, _) = walk_live(dir, all, Vec::new, |acc, p, _| {
        if lang_for(p).is_some() {
            acc.push(p.to_path_buf());
        }
    });
    let mut files: Vec<PathBuf> = buckets.into_iter().flatten().collect();
    files.sort_by_key(|a| root.display(a));
    files
}

/// CLI entrypoint backing `qx outline <path>... [--filter TEXT] [--limit N] [--json] [--cwd DIR]`.
pub fn outline_cli(
    paths: &[String],
    cwd: Option<&Path>,
    filter: Option<&str>,
    limit: usize,
    as_json: bool,
) -> Result<(usize, String), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.text())?;
    let filter = filter.map(str::trim).filter(|s| !s.is_empty());
    let limit = limit.clamp(1, MAX_OUTLINE_LIMIT);
    let targets: Vec<String> = if paths.is_empty() { vec![".".to_string()] } else { paths.to_vec() };
    let mut outlines: Vec<FileOutline> = Vec::new();
    for raw in &targets {
        let resolved = root.resolve_read(raw).map_err(|e| e.text())?;
        let md = fs::metadata(&resolved).map_err(|e| format!("cannot read \"{raw}\": {e}"))?;
        if md.is_dir() {
            for p in outlinable_files(&root, &resolved, false).into_iter().take(MAX_OUTLINE_FILES) {
                let disp = root.display(&p);
                if let Some(fo) = outline_single_file(&root, &p, &disp, filter, limit)
                    .ok()
                    .filter(|fo| filter.is_none() || !fo.shown.is_empty())
                {
                    outlines.push(fo);
                }
            }
        } else {
            outlines.push(outline_single_file(&root, &resolved, raw, filter, limit).map_err(|e| e.text())?);
        }
    }
    let raw_bytes: usize = outlines.iter().map(|f| f.raw_bytes).sum();
    let total_symbols: usize = outlines.iter().map(|f| f.shown.len()).sum();
    let rendered = if as_json {
        let files_json: Vec<Value> = outlines
            .iter()
            .map(|fo| {
                json!({
                    "path": fo.path,
                    "lang": fo.lang.unwrap_or("unknown"),
                    "lines": fo.lines,
                    "count": fo.total_symbols,
                    "truncated": fo.truncated,
                    "symbols": symbols_json(&fo.shown),
                })
            })
            .collect();
        serde_json::to_string(&json!({
            "files": files_json,
            "total_symbols": total_symbols,
            "duration_ms": started.elapsed().as_millis() as u64,
        }))
        .map_err(|e| format!("json error: {e}"))?
    } else {
        let mut s = String::new();
        for (i, fo) in outlines.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            s.push_str(&render_file_outline(fo));
        }
        s
    };
    Ok((raw_bytes, rendered))
}

fn outline_single_file(
    root: &Root,
    path: &Path,
    raw: &str,
    filter: Option<&str>,
    limit: usize,
) -> Result<FileOutline, FsError> {
    let (bytes, _version) = read_file(path, "read")?;
    if is_binary(&bytes) {
        return Err(FsError::new("FS_BINARY", format!("cannot outline \"{raw}\": binary data")).fb("read"));
    }
    let text = decode_text(&bytes);
    let line_count = count_lines(text.as_bytes());
    let display = root.display(path);
    let lang = lang_for(path);
    let mut syms = match lang {
        Some(l) => extract_symbols(l, &text),
        None => Vec::new(),
    };
    if let Some(needle) = filter {
        let low = needle.to_ascii_lowercase();
        syms.retain(|s| s.name.to_ascii_lowercase().contains(&low) || s.signature.to_ascii_lowercase().contains(&low));
    }
    let total_symbols = syms.len();
    let truncated = syms.len() > limit;
    syms.truncate(limit);
    Ok(FileOutline {
        path: display,
        lang,
        lines: line_count,
        raw_bytes: bytes.len(),
        total_symbols,
        shown: syms,
        truncated,
    })
}

fn render_file_outline(fo: &FileOutline) -> String {
    let mut out = String::new();
    match fo.lang {
        None => {
            let _ = writeln!(out, "{} ({} lines; no structural outline for this file type)", fo.path, fo.lines);
            return out;
        }
        Some(_) if fo.shown.len() < fo.total_symbols => {
            let _ = writeln!(
                out,
                "{} ({} lines, {} of {} symbols)",
                fo.path,
                fo.lines,
                fo.shown.len(),
                fo.total_symbols
            );
        }
        Some(_) => {
            let _ = writeln!(out, "{} ({} lines, {} symbols)", fo.path, fo.lines, fo.total_symbols);
        }
    }
    for s in &fo.shown {
        for _ in 0..s.depth {
            out.push_str("  ");
        }
        if s.start == s.end {
            let _ = writeln!(out, "{}: {}", s.start, s.signature);
        } else {
            let _ = writeln!(out, "{}-{}: {}", s.start, s.end, s.signature);
        }
    }
    if fo.truncated {
        let _ = writeln!(out, "[qx] {} more symbol(s) omitted; raise limit or pass pattern", fo.total_symbols - fo.shown.len());
    }
    out
}

fn symbols_json(syms: &[Symbol]) -> Vec<Value> {
    syms.iter()
        .map(|s| {
            json!({
                "start": s.start,
                "end": s.end,
                "depth": s.depth,
                "kind": s.kind,
                "name": s.name,
                "signature": s.signature,
            })
        })
        .collect()
}

/// CLI entrypoint backing `qx slice <file> <symbol> [--context N] [--limit N] [--json] [--cwd DIR]`.
pub fn slice_cli(
    raw_path: &str,
    symbol: &str,
    cwd: Option<&Path>,
    context: usize,
    limit: usize,
    as_json: bool,
) -> Result<(usize, String), String> {
    let started = Instant::now();
    let base = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    let root = Root::new(&json!({ "cwd": base })).map_err(|e| e.text())?;
    let resolved = root.resolve_read(raw_path).map_err(|e| e.text())?;
    let (bytes, _) = read_file(&resolved, "read").map_err(|e| e.text())?;
    if is_binary(&bytes) {
        return Err(format!("cannot slice \"{raw_path}\": binary data"));
    }
    let text = decode_text(&bytes);
    let total = count_lines(text.as_bytes());
    let display = root.display(&resolved);
    let Some(lang) = lang_for(&resolved) else {
        return Err(format!("no outline grammar for \"{raw_path}\" to resolve symbol \"{symbol}\""));
    };
    let (matches, hints) = resolve_symbol_spans(lang, &text, symbol);
    if matches.is_empty() {
        let hint = if hints.is_empty() {
            String::new()
        } else {
            format!(" (available: {})", hints.join(", "))
        };
        return Err(format!("symbol \"{symbol}\" not found in \"{display}\"{hint}"));
    }
    let lines: Vec<&str> = text.split('\n').take(total).collect();
    let ctx = context.min(50);
    let cap = limit.clamp(1, MAX_READ_LINES);
    let mut rem = cap;
    let mut out = String::new();
    let mut json_matches: Vec<Value> = Vec::new();
    for (idx, sym) in matches.iter().enumerate() {
        if rem == 0 {
            break;
        }
        let lo = sym.start.saturating_sub(ctx).max(1);
        let hi = (sym.end + ctx).min(total).min(lo.saturating_add(rem).saturating_sub(1));
        let mut block = String::new();
        for n in lo..=hi {
            if let Some(line) = lines.get(n - 1) {
                let line = line.strip_suffix('\r').unwrap_or(line);
                if !block.is_empty() {
                    block.push('\n');
                }
                let _ = write!(block, "{n}: {line}");
            }
        }
        rem = rem.saturating_sub(hi.saturating_sub(lo) + 1);
        if as_json {
            json_matches.push(json!({
                "name": sym.name,
                "kind": sym.kind,
                "signature": sym.signature,
                "start": sym.start,
                "end": sym.end,
                "slice_start": lo,
                "slice_end": hi,
                "text": block,
            }));
        } else {
            if idx > 0 {
                out.push('\n');
            }
            if matches.len() == 1 {
                let _ = writeln!(out, "{display}:{lo}-{hi} ({})", sym.signature);
            } else {
                let _ = writeln!(out, "== {lo}-{hi}: {} ==", sym.signature);
            }
            out.push_str(&block);
            out.push('\n');
        }
    }
    let rendered = if as_json {
        serde_json::to_string(&json!({
            "path": display,
            "lang": lang,
            "total_lines": total,
            "query": symbol,
            "matched": matches.len(),
            "matches": json_matches,
            "duration_ms": started.elapsed().as_millis() as u64,
        }))
        .map_err(|e| format!("json error: {e}"))?
    } else {
        out.trim_end().to_string()
    };
    Ok((bytes.len(), rendered))
}

// ------------------------------------------------------------ workspace symbols

// ------------------------------------------------------------ source files

// ------------------------------------------------------------ workspace refs

// ------------------------------------------------------------ semantic diff-symbols

// ------------------------------------------------------------ token-budgeted context packer

// ------------------------------------------------------------ transitive impact blast-radius

// ------------------------------------------------------------------ braced langs

// ------------------------------------------------------------ non-braced langs
