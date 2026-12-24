//! Source files: which ones a workspace question reads, and the threads that read them.

use super::*;

/// Build directories directly under `dir`, marked by CACHEDIR.TAG, as `name/` prefixes; none with `all`.
pub(in crate::fsops) fn cache_dirs(dir: &Path, all: bool) -> Vec<String> {
    if all {
        return Vec::new();
    }
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.is_dir() && p.join("CACHEDIR.TAG").is_file()).then(|| format!("{}/", e.file_name().to_string_lossy()))
        })
        .collect()
}

/// A language with callers to look for, not prose or data.
pub(in crate::fsops) fn is_code_lang(lang: &str) -> bool {
    !matches!(lang, "markdown" | "toml" | "yaml" | "json")
}

/// `target` itself if it is a file with a grammar, else every file under it in a language `keep`
/// accepts, minus build directories (unless `all`); narrowed by `include`.
pub(super) fn source_files(
    root: &Root,
    target: &Path,
    is_file: bool,
    include: Option<&str>,
    all: bool,
    keep: fn(&str) -> bool,
) -> Result<Vec<PathBuf>, FsError> {
    let mut files: Vec<PathBuf> = if is_file {
        lang_for(target).map(|_| target.to_path_buf()).into_iter().collect()
    } else {
        let cache_dirs = cache_dirs(target, all);
        let (buckets, _skipped) = walk_files(target, all, Vec::new, |acc, p, _| {
            if !lang_for(p).is_some_and(keep) {
                return;
            }
            if !cache_dirs.is_empty() {
                let rel = p.strip_prefix(target).unwrap_or(p).to_string_lossy().replace('\\', "/");
                if cache_dirs.iter().any(|c| rel.starts_with(c)) {
                    return;
                }
            }
            acc.push(p.to_path_buf());
        });
        buckets.into_iter().flatten().collect()
    };
    if let Some(inc) = include {
        filter_paths_by_include(&mut files, if is_file { root.cwd.as_path() } else { target }, inc)?;
    }
    Ok(files)
}

/// Tests put a file of this name in a tree to lose the worker that reads it.
#[cfg(test)]
pub(in crate::fsops) const LOSE_WORKER: &str = "lose-this-worker.rs";

/// Language and bytes of a file worth reading for symbols: it has a grammar, is a regular file
/// within the grep size cap and is not binary.
pub(super) fn read_source(path: &Path) -> Option<(&'static str, Vec<u8>)> {
    #[cfg(test)]
    assert!(!path.ends_with(LOSE_WORKER), "worker lost on purpose");
    let lang = lang_for(path)?;
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_GREP_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    (!is_binary(&bytes)).then_some((lang, bytes))
}

/// Runs `scan` on every file, on up to `fs_threads()` threads: bytes read and hits, both in the
/// order of `files`, and whether a worker panicked (its files are then missing).
pub(in crate::fsops) fn scan_files<T: Send>(
    files: &[PathBuf],
    scan: impl Fn(&Path) -> (usize, Vec<T>) + Sync,
) -> (usize, Vec<T>, bool) {
    let run = |slice: &[PathBuf]| {
        let (mut bytes, mut hits) = (0usize, Vec::new());
        for p in slice {
            let (b, mut h) = scan(p);
            bytes = bytes.saturating_add(b);
            hits.append(&mut h);
        }
        (bytes, hits)
    };
    let threads = if files.len() <= 8 { 1 } else { fs_threads().min(files.len()) };
    if threads <= 1 {
        let (bytes, hits) = run(files);
        return (bytes, hits, false);
    }
    let run = &run;
    std::thread::scope(|s| {
        // Collect all spawned handles before joining so chunks execute in parallel.
        #[allow(clippy::needless_collect)]
        let handles: Vec<_> =
            files.chunks(files.len().div_ceil(threads)).map(|slice| s.spawn(move || run(slice))).collect();
        let (mut bytes, mut hits, mut failed) = (0usize, Vec::new(), false);
        for handle in handles {
            match handle.join() {
                Ok((b, mut h)) => {
                    bytes = bytes.saturating_add(b);
                    hits.append(&mut h);
                }
                Err(_) => failed = true,
            }
        }
        (bytes, hits, failed)
    })
}

/// Adds grep's note to a reply whose scan lost a worker.
pub(super) fn note_failed(mut text: String, failed: bool) -> String {
    if failed {
        text.push('\n');
        text.push_str(WORKER_FAILED.trim_end());
    }
    text
}
