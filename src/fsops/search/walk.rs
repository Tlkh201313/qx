//! Walking a tree: live or from the index, on several threads, up to a cap.

use super::*;

/// The first line of a search that ran out of its file budget: more may match than what follows.
pub(super) fn capped_note(root: &Root, dir: &Path, scanned: usize) -> String {
    format!("[qx] incomplete: the scan stopped after {scanned} files, so more may match; {}\n", narrower(root, dir))
}

pub(super) const SCAN_CAPPED: &str = "FS_SCAN_CAPPED";

/// The same with nothing found. An error, because "no matches" would be a guess about the files never seen.
pub(super) fn capped_without_a_hit(root: &Root, dir: &Path, scanned: usize) -> FsError {
    FsError::new(
        SCAN_CAPPED,
        format!("nothing matched in the first {scanned} files, where the scan stopped, so the rest is unknown; {}", narrower(root, dir)),
    )
}

/// `search a narrower `path`, such as a, b`: up to five folders in `dir` that hold a user's own files.
pub(super) fn narrower(root: &Root, dir: &Path) -> String {
    let own = |e: &fs::DirEntry| {
        let hidden = {
            use std::os::windows::fs::MetadataExt;
            e.metadata().map_or(true, |m| m.file_attributes() & 0x2 != 0)
        };
        let name = e.file_name().to_string_lossy().into_owned();
        !hidden && !name.starts_with('.') && !skip_dir(&name, false) && e.file_type().is_ok_and(|t| t.is_dir())
    };
    let mut dirs: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().filter(own).map(|e| e.path()).collect();
    dirs.sort();
    let names: Vec<String> = dirs.iter().take(5).map(|d| root.display(d)).collect();
    if names.is_empty() {
        "search a narrower `path`".to_string()
    } else {
        format!("search a narrower `path`, such as {}", names.join(", "))
    }
}

/// Visit every file below `root` - the built-in skip list (`node_modules`, `target`, `.git`)
/// does not apply - until `visit` returns false or the walk cap is hit. Symlinks are not
/// followed: neither is `grep -r`. Returns whether every file was visited: false when `visit`
/// stopped it, a cap or the depth limit cut it, or a directory or entry could not be read.
pub(crate) fn walk_every_file<F: FnMut(&Path) -> bool>(root: &Path, mut visit: F) -> bool {
    // (keep going, nothing skipped so far)
    fn go<F: FnMut(&Path) -> bool>(dir: &Path, depth: usize, count: &mut usize, visit: &mut F, whole: &mut bool) -> bool {
        if depth > MAX_WALK_DEPTH {
            *whole = false;
            return true;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            *whole = false;
            return true;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                *whole = false;
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                *whole = false;
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if !go(&entry.path(), depth + 1, count, visit, whole) {
                    return false;
                }
            } else if ft.is_file() {
                *count += 1;
                if *count > MAX_WALK_FILES || !visit(&entry.path()) {
                    *whole = false;
                    return false;
                }
            }
        }
        true
    }
    let (mut count, mut whole) = (0usize, true);
    go(root, 0, &mut count, &mut visit, &mut whole);
    whole
}

/// What a walk knows about a file it visits: the directory entry of a live walk, or the mtime
/// and byte size the index holds.
pub(crate) enum FileMeta<'a> {
    Live(&'a fs::DirEntry),
    Cached(SystemTime, u64),
}

impl FileMeta<'_> {
    /// The mtime when it came from the index (the one a cached copy of the content is keyed by).
    pub(crate) fn indexed_mtime(&self) -> Option<SystemTime> {
        match self {
            FileMeta::Live(_) => None,
            FileMeta::Cached(t, _) => Some(*t),
        }
    }

    pub(crate) fn modified(&self) -> SystemTime {
        match self {
            FileMeta::Live(e) => e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH),
            FileMeta::Cached(t, _) => *t,
        }
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            FileMeta::Live(e) => e.metadata().map(|m| m.len()).unwrap_or(0),
            FileMeta::Cached(_, len) => *len,
        }
    }

    pub(crate) fn modified_and_len(&self) -> (SystemTime, u64) {
        match self {
            FileMeta::Live(e) => match e.metadata() {
                Ok(m) => (m.modified().unwrap_or(UNIX_EPOCH), m.len()),
                Err(_) => (UNIX_EPOCH, 0),
            },
            FileMeta::Cached(t, len) => (*t, *len),
        }
    }
}

pub(crate) fn skip_dir_name(name: &str) -> bool {
    skip_dir(name, false)
}

pub(crate) fn vcs_dir_name(name: &str) -> bool {
    is_vcs_dir(name)
}

/// `walk_files` that visits no more than `cap` files, in the index or on disk: where a tree is bigger, the
/// walk itself stops, so what it costs is bounded by `cap` and not by the tree.
pub(crate) fn walk_first<S, I, F>(root: &Path, cap: usize, init: I, visit: F) -> Vec<S>
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    if let Some((snap, prefix)) = crate::index::snapshot(root) {
        return walk_snapshot(&snap, &prefix, &[], cap, init, visit).0;
    }
    walk_from(root, false, vec![(root.to_path_buf(), 0)], (MAX_WALK_DEPTH, cap), init, visit).0
}

pub(crate) fn walk_files<S, I, F>(root: &Path, all: bool, init: I, visit: F) -> (Vec<S>, Vec<String>)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    walk_hinted(root, all, &[], init, visit)
}

/// `walk_files` that may start from the workspace index. `hints` are directories below `root`
/// (`/`-separated) that hold every file the caller can match; an empty list means all of `root`.
pub(crate) fn walk_hinted<S, I, F>(root: &Path, all: bool, hints: &[String], init: I, visit: F) -> (Vec<S>, Vec<String>)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    walk_bounded(root, all, hints, None, init, visit)
}

/// `walk_hinted` that also knows how deep a match can lie: `max_depth` is the number of directory
/// levels below `root` whose files can match (`src/*.rs` -> 1). Without an index the live walk then
/// starts in the hinted directories and never descends past that depth, instead of reading the tree.
pub(crate) fn walk_bounded<S, I, F>(
    root: &Path,
    all: bool,
    hints: &[String],
    max_depth: Option<usize>,
    init: I,
    visit: F,
) -> (Vec<S>, Vec<String>)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    if !all {
        if let Some((snap, prefix)) = crate::index::snapshot(root) {
            return walk_snapshot(&snap, &prefix, hints, walk_cap(), init, visit);
        }
    }
    // A hint that steps out of the root (`..`) or is not a plain directory name falls back to the root.
    let usable = !hints.is_empty()
        && hints.iter().all(|h| !h.is_empty() && h.split('/').all(|s| !s.is_empty() && s != "." && s != ".." && !s.contains(':')));
    let starts: Vec<(PathBuf, usize)> = if usable {
        hints.iter().map(|h| (root.join(h), h.split('/').count())).collect()
    } else {
        vec![(root.to_path_buf(), 0)]
    };
    let depth = max_depth.unwrap_or(MAX_WALK_DEPTH).min(MAX_WALK_DEPTH);
    let (parts, skipped, _) = walk_from(root, all, starts, (depth, walk_cap()), init, visit);
    (parts, skipped)
}

pub(super) fn walk_snapshot<S, I, F>(snap: &crate::index::Snapshot, prefix: &str, hints: &[String], cap: usize, init: I, visit: F) -> (Vec<S>, Vec<String>)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    let join = |h: &str| if prefix.is_empty() { h.to_string() } else if h.is_empty() { prefix.to_string() } else { format!("{prefix}/{h}") };
    let mut ranges: Vec<&[crate::index::Entry]> = Vec::new();
    if hints.is_empty() {
        ranges.push(snap.range(prefix));
    } else {
        for h in hints {
            ranges.push(snap.range(&join(h)));
        }
    }
    let all: Vec<&crate::index::Entry> = ranges.into_iter().flatten().take(cap).collect();
    let total = all.len();
    let skipped: Vec<String> = snap.skipped.iter().cloned().collect();
    const CHUNK: usize = 1024;
    let threads = fs_threads().min(total / CHUNK + 1);
    let next = AtomicUsize::new(0);
    let run = || {
        let mut part = init();
        loop {
            let start = next.fetch_add(CHUNK, Ordering::Relaxed);
            if start >= all.len() {
                break;
            }
            for e in &all[start..(start + CHUNK).min(all.len())] {
                visit(&mut part, e.path.as_path(), &FileMeta::Cached(e.modified, e.len));
            }
        }
        part
    };
    let parts = if threads <= 1 {
        vec![run()]
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (1..threads).map(|_| scope.spawn(run)).collect();
            let mut parts = vec![run()];
            for h in handles {
                match h.join() {
                    Ok(part) => parts.push(part),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            parts
        })
    };
    (parts, skipped)
}

/// The directory every file matching `pattern` lies under, without a wildcard in it.
pub(super) fn literal_dir(pattern: &str) -> String {
    let segs: Vec<&str> = pattern.split('/').collect();
    let mut keep = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        if i + 1 == segs.len() || s.contains(['*', '?', '[', '{', '\\']) {
            break;
        }
        keep.push(*s);
    }
    keep.join("/")
}

/// Visit every file below `root`, skipping the generated directories of `skip_dir`, on up to
/// `fs_threads()` threads. Each thread gets its own `init()` state and `visit` sees only that, so
/// no locking sits on the hot path; the states come back in no particular order. Symlinks are not
/// followed, and the walk stops visiting at `MAX_WALK_FILES` files (which ones is then up to
/// timing). The flag is false when a folder or entry could not be read for a reason other than
/// being gone or forbidden (`walk_lost`), so some files may be missing.
pub(crate) fn walk_live<S, I, F>(root: &Path, all: bool, init: I, visit: F) -> (Vec<S>, Vec<String>, bool)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    walk_from(root, all, vec![(root.to_path_buf(), 0)], (MAX_WALK_DEPTH, MAX_WALK_FILES), init, visit)
}

/// A read error that may have hidden files a later read would see. A folder that is gone or that
/// this user may not list is left out by every walk alike, so it costs nothing to skip.
pub(crate) fn walk_lost(e: &std::io::Error) -> bool {
    !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied)
}

/// `reach` is the deepest folder level whose files are visited and the most files visited.
pub(super) fn walk_from<S, I, F>(root: &Path, all: bool, starts: Vec<(PathBuf, usize)>, reach: (usize, usize), init: I, visit: F) -> (Vec<S>, Vec<String>, bool)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    let starts: Vec<(PathBuf, usize)> = starts.into_iter().filter(|(p, d)| *d <= reach.0 && p.is_dir()).collect();
    if starts.is_empty() {
        return (vec![init()], Vec::new(), true);
    }
    let ignored = if all { IgnoredDirs::default() } else { git_ignored_dirs(root) };
    walk_pruned(root, all, ignored, starts, reach, init, visit)
}

pub(super) fn walk_pruned<S, I, F>(root: &Path, all: bool, ignored: IgnoredDirs, starts: Vec<(PathBuf, usize)>, reach: (usize, usize), init: I, visit: F) -> (Vec<S>, Vec<String>, bool)
where
    S: Send,
    I: Fn() -> S + Sync,
    F: Fn(&mut S, &Path, &FileMeta) + Sync,
{
    let walk = Walk {
        root,
        all,
        limit: reach.0,
        cap: reach.1,
        ignored,
        skipped: Mutex::new(std::collections::BTreeSet::new()),
        state: Mutex::new(WalkState {
            pending: starts.len(),
            dirs: starts.into(),
        }),
        wake: Condvar::new(),
        files: AtomicUsize::new(0),
        lost: AtomicBool::new(false),
    };
    let run = || {
        let mut part = init();
        walk.work(&mut part, &visit);
        part
    };
    let helpers = fs_threads() - 1;
    let parts = if helpers == 0 {
        vec![run()]
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..helpers).map(|_| scope.spawn(run)).collect();
            let mut parts = vec![run()];
            for h in handles {
                match h.join() {
                    Ok(part) => parts.push(part),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            parts
        })
    };
    let skipped = walk.skipped.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect();
    (parts, skipped, !walk.lost.into_inner())
}

pub(super) struct Walk<'a> {
    pub(super) root: &'a Path,
    /// Also enter the generated directories of `skip_dir` (never VCS metadata).
    pub(super) all: bool,
    /// Deepest directory level whose files are visited (the root is level 0).
    pub(super) limit: usize,
    /// Most files visited; the walk stops reading folders once it is reached.
    pub(super) cap: usize,
    /// Folders below `root` that git ignores (`git_ignored_dirs`); left out like the generated ones.
    pub(super) ignored: IgnoredDirs,
    /// Generated directories left out, so a reply can say what it did not search.
    pub(super) skipped: Mutex<std::collections::BTreeSet<String>>,
    pub(super) state: Mutex<WalkState>,
    pub(super) wake: Condvar,
    pub(super) files: AtomicUsize,
    /// Set when a read failed in a way `walk_lost` says may have hidden files.
    pub(super) lost: AtomicBool,
}

pub(super) struct WalkState {
    /// Oldest first, so the walk goes level by level: when it runs out of files, what it saw is the top of
    /// the tree, where a user's own files are, and not the bottom of one deep cache.
    pub(super) dirs: std::collections::VecDeque<(PathBuf, usize)>,
    /// Directories queued or being read; the walk is over when it reaches zero.
    pub(super) pending: usize,
}

/// Marks one directory as read, even when `visit` panics, so no thread waits on it forever.
pub(super) struct DirDone<'a>(&'a Walk<'a>);

impl Drop for DirDone<'_> {
    fn drop(&mut self) {
        let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending -= 1;
        if st.pending == 0 {
            self.0.wake.notify_all();
        }
    }
}

impl Walk<'_> {
    pub(super) fn work<S, F: Fn(&mut S, &Path, &FileMeta)>(&self, part: &mut S, visit: &F) {
        loop {
            let (dir, depth) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(next) = st.dirs.pop_front() {
                        break next;
                    }
                    if st.pending == 0 {
                        return;
                    }
                    st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            let _done = DirDone(self);
            self.read(&dir, depth, part, visit);
        }
    }

    pub(super) fn read<S, F: Fn(&mut S, &Path, &FileMeta)>(&self, dir: &Path, depth: usize, part: &mut S, visit: &F) {
        if depth > self.limit || self.files.load(Ordering::Relaxed) >= self.cap {
            return;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                if walk_lost(&e) {
                    self.lost.store(true, Ordering::Relaxed);
                }
                return;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                self.lost.store(true, Ordering::Relaxed);
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                self.lost.store(true, Ordering::Relaxed);
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if skip_dir(&name, self.all) {
                    if !is_vcs_dir(&name) {
                        self.skipped.lock().unwrap_or_else(|e| e.into_inner()).insert(name);
                    }
                    continue;
                }
                if !self.ignored.is_empty() {
                    let path = entry.path();
                    let rel = path.strip_prefix(self.root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                    if self.ignored.contains(&rel) {
                        self.skipped.lock().unwrap_or_else(|e| e.into_inner()).insert(rel);
                        continue;
                    }
                }
                if depth >= self.limit {
                    continue;
                }
                if let Some(child) = child_dir(&entry, self.root) {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.dirs.push_back((child, depth + 1));
                    st.pending += 1;
                    self.wake.notify_one();
                }
            } else if ft.is_file() {
                if self.files.fetch_add(1, Ordering::Relaxed) >= self.cap {
                    return;
                }
                visit(part, &entry.path(), &FileMeta::Live(&entry));
            }
        }
    }
}

/// Resolve a traversed child directory only when it can leave the root. On
/// Windows a normal directory is already canonical because its parent was;
/// junctions/reparse points are the only case that needs `canonicalize`.
pub(super) fn child_dir(entry: &fs::DirEntry, root: &Path) -> Option<PathBuf> {
    let path = entry.path();
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let attrs = entry.metadata().ok()?.file_attributes();
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Some(path);
    }
    let canonical = fs::canonicalize(&path).ok()?;
    canonical.starts_with(root).then_some(canonical)
}

pub(super) fn is_vcs_dir(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), ".git" | ".hg" | ".svn")
}

/// Whether a path or glob has a segment that is one of the skipped generated directories.
pub(super) fn names_skipped_dir(s: &str) -> bool {
    s.split(['/', '\\']).any(|seg| !is_vcs_dir(seg) && skip_dir(seg, false))
}

pub(super) fn skip_dir(name: &str, all: bool) -> bool {
    if is_vcs_dir(name) {
        return true;
    }
    if all {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".nuxt"
            | ".output"
            | "vendor"
            | "__pycache__"
            | ".venv"
            | "venv"
            | "coverage"
            | ".cache"
            | ".turbo"
    )
}

pub(in crate::fsops) fn fs_threads() -> usize {
    // Several threads stop at the lowered cap at another file each time.
    #[cfg(test)]
    if crate::fsops::TEST_WALK_CAP.get().is_some() {
        return 1;
    }
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        std::env::var("QX_FS_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                let cpus = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4);
                (cpus / 2).clamp(1, 8)
            })
            .clamp(1, 32)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walk_that_cannot_read_a_folder_says_files_may_be_missing() {
        let dir = tmp("walk-lost");
        fs::write(dir.join("f.txt"), "x").unwrap();
        let (_, _, complete) = walk_live(&dir, false, || (), |_, _, _| {});
        assert!(complete);
        fn nothing(_: &mut (), _: &Path, _: &FileMeta) {}
        let walk = Walk {
            root: &dir,
            all: true,
            limit: MAX_WALK_DEPTH,
            cap: MAX_WALK_FILES,
            ignored: IgnoredDirs::default(),
            skipped: Mutex::new(Default::default()),
            state: Mutex::new(WalkState { dirs: Default::default(), pending: 0 }),
            wake: Condvar::new(),
            files: AtomicUsize::new(0),
            lost: AtomicBool::new(false),
        };
        // A folder that is gone is left out by every walk alike.
        walk.read(&dir.join("gone"), 0, &mut (), &nothing);
        assert!(!walk.lost.load(Ordering::Relaxed));
        // Any other failure (here a file where a folder was expected) may hide files.
        walk.read(&dir.join("f.txt"), 0, &mut (), &nothing);
        assert!(walk.lost.load(Ordering::Relaxed));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capped_walk_visits_no_more_files_than_the_cap() {
        let dir = tmp("walk-first-cap");
        for d in 0..6 {
            fs::create_dir_all(dir.join(format!("d{d}"))).unwrap();
            for f in 0..10 {
                fs::write(dir.join(format!("d{d}/f{f}.txt")), "x").unwrap();
            }
        }
        let count = |cap| walk_first(&dir, cap, || 0usize, |n, _, _| *n += 1).into_iter().sum::<usize>();
        assert_eq!(count(25), 25);
        assert_eq!(count(60), 60);
        assert_eq!(count(1000), 60);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_and_grep_visit_every_file_of_a_wide_tree_once() {
        let dir = tmp("wide-tree");
        for a in 0..6 {
            for b in 0..6 {
                let leaf = dir.join(format!("a{a}/b{b}/c"));
                fs::create_dir_all(&leaf).unwrap();
                for f in 0..3 {
                    fs::write(leaf.join(format!("f{f}.txt")), "needle\n").unwrap();
                }
            }
        }
        let r = invoke(&dir, "glob", json!({"pattern":"**/*.txt","max_results":1000}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["count"], 108);
        assert_eq!(r.structured["scanned"], 108);
        let listed: std::collections::HashSet<&str> = r.text.lines().collect();
        assert_eq!(listed.len(), 108, "{}", r.text);

        let r = invoke(&dir, "grep", json!({"pattern":"needle","max_matches":1000}));
        assert!(!r.is_error, "{}", r.text);
        assert_eq!(r.structured["count"], 108);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "micro-benchmark: cargo test --release bench_fs -- --ignored --nocapture"]
    fn bench_fs() {
        let cwd = std::env::current_dir().unwrap();
        let time = |name: &str, args: Value| {
            for _ in 0..200 {
                let _ = call(&args);
            }
            let n = 2000;
            let t = Instant::now();
            for _ in 0..n {
                let _ = call(&args);
            }
            println!("{name:<14} {:>8.1} us/call", t.elapsed().as_secs_f64() * 1e6 / n as f64);
        };
        let c = cwd.to_string_lossy().to_string();
        time("stat", json!({"op":"stat","cwd":c,"path":"Cargo.toml"}));
        time("read", json!({"op":"read","cwd":c,"path":"Cargo.toml"}));
        time("list src", json!({"op":"list","cwd":c,"path":"src"}));
        time("glob src/*.rs", json!({"op":"glob","cwd":c,"pattern":"src/*.rs"}));
        time("grep src", json!({"op":"grep","cwd":c,"pattern":"fn \\w+_schema","path":"src"}));
        let r = Root::new(&json!({"cwd": c})).unwrap();
        let t = Instant::now();
        for _ in 0..2000 {
            let _ = Root::new(&json!({"cwd": c}));
        }
        println!("Root::new      {:>8.1} us", t.elapsed().as_secs_f64() * 1e6 / 2000.0);
        let t = Instant::now();
        for _ in 0..2000 {
            let _ = r.resolve_read("Cargo.toml");
        }
        println!("resolve_read   {:>8.1} us", t.elapsed().as_secs_f64() * 1e6 / 2000.0);
        let t = Instant::now();
        for _ in 0..2000 {
            let _ = fs::metadata("Cargo.toml");
        }
        println!("fs::metadata   {:>8.1} us", t.elapsed().as_secs_f64() * 1e6 / 2000.0);
        let t = Instant::now();
        for _ in 0..2000 {
            let _ = fs::canonicalize("Cargo.toml");
        }
        println!("canonicalize   {:>8.1} us", t.elapsed().as_secs_f64() * 1e6 / 2000.0);
    }

    #[test]
    fn a_bounded_live_glob_finds_what_a_full_walk_finds() {
        let dir = tmp("bounded");
        for p in ["a.rs", "src/a.rs", "src/deep/b.rs", "src/deep/er/c.rs", "lib/x/d.rs", "docs/e.md", "src-x/y.rs"] {
            let f = dir.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "x").unwrap();
        }
        let canon = fs::canonicalize(&dir).unwrap();
        let names = |pat: &str| {
            let mut v: Vec<String> = invoke(&dir, "glob", json!({"pattern": pat}))
                .text.lines().filter(|l| !l.starts_with("[qx]") && *l != "No files found.").map(String::from).collect();
            v.sort();
            v
        };
        assert_eq!(names("src/*.rs"), ["src/a.rs"]);
        assert_eq!(names("src/*/*.rs"), ["src/deep/b.rs"]);
        assert_eq!(names("src/**/*.rs"), ["src/a.rs", "src/deep/b.rs", "src/deep/er/c.rs"]);
        assert_eq!(names("{src,lib}/*/*.rs"), ["lib/x/d.rs", "src/deep/b.rs"]);
        assert_eq!(names("*.rs"), ["a.rs", "lib/x/d.rs", "src-x/y.rs", "src/a.rs", "src/deep/b.rs", "src/deep/er/c.rs"]);
        assert_eq!(names("nope/*.rs"), Vec::<String>::new());
        // `src-x` sorts between `src` and `src/deep`: the nested hint must still be dropped, not walked twice.
        assert_eq!(names("{src,src-x,src/deep}/*.rs"), ["src-x/y.rs", "src/a.rs", "src/deep/b.rs"]);
        // The walker itself: starts in the hinted directory and stops at the depth asked for.
        let seen = std::sync::Mutex::new(Vec::new());
        let _ = walk_bounded(&canon, false, &["src".to_string()], Some(1), || (), |_, p, _| {
            seen.lock().unwrap().push(p.strip_prefix(&canon).unwrap().to_string_lossy().replace('\\', "/"));
        });
        assert_eq!(seen.into_inner().unwrap(), ["src/a.rs"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
