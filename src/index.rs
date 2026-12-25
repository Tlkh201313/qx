//! A live, in-memory list of the files of a workspace, so `glob` and `grep` never walk the disk.
//!
//! Built once with the ordinary parallel walk, then kept exact by a directory-change handle
//! (`ReadDirectoryChangesW`). Nothing runs in the background: the thread that asks for the list first
//! drains the changes the kernel has queued since the last call, and the kernel queues a change before
//! the operation that made it returns. A file a command, an editor or `qx` itself created a moment ago
//! is therefore always in the answer. Anything unexpected (the buffer overflowed, a junction appeared,
//! the root went away) drops the index, and the caller walks the disk until a new one is built.
//!
//! The list is only the files the plain walk would visit (generated directories like `node_modules`
//! and `target` are left out and their names remembered), so `all: true` queries do not use it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// One file: its absolute path, its path below the index root with `/` separators, its mtime and byte size.
#[derive(Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub rel: String,
    pub modified: SystemTime,
    pub len: u64,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    /// Sorted by `rel` (byte order), so every directory is one contiguous range.
    pub files: Vec<Entry>,
    /// Names of generated directories the walk left out.
    pub skipped: std::collections::BTreeSet<String>,
}

impl Snapshot {
    /// The entries below `prefix` (a `/`-separated path below the root; empty is everything).
    pub fn range(&self, prefix: &str) -> &[Entry] {
        if prefix.is_empty() {
            return &self.files;
        }
        let dir = format!("{}/", prefix.trim_end_matches('/'));
        let start = self.files.partition_point(|e| e.rel.as_str() < dir.as_str());
        let len = self.files[start..].iter().take_while(|e| e.rel.starts_with(&dir)).count();
        &self.files[start..start + len]
    }

    fn upsert(&mut self, rel: &str, path: PathBuf, modified: SystemTime, len: u64) {
        match self.files.binary_search_by(|e| e.rel.as_str().cmp(rel)) {
            Ok(i) => {
                self.files[i].modified = modified;
                self.files[i].len = len;
                self.files[i].path = path;
            }
            Err(i) => self.files.insert(i, Entry { path, rel: rel.to_string(), modified, len }),
        }
    }

    /// Remove the file `rel`, or everything below it when it was a directory.
    fn remove(&mut self, rel: &str) {
        if let Ok(i) = self.files.binary_search_by(|e| e.rel.as_str().cmp(rel)) {
            self.files.remove(i);
            return;
        }
        let dir = format!("{rel}/");
        let start = self.files.partition_point(|e| e.rel.as_str() < dir.as_str());
        let len = self.files[start..].iter().take_while(|e| e.rel.starts_with(&dir)).count();
        if len > 0 {
            self.files.drain(start..start + len);
        }
    }
}

/// The files below `root` as of now, and `root` relative to the index root. `None` when no index
/// covers `root` (yet), so the caller walks the disk.
pub fn snapshot(root: &Path) -> Option<(Arc<Snapshot>, String)> {
    imp::snapshot(root)
}

/// Build (or rebuild) the index for `root` now and return once it is usable. Idempotent.
pub fn ensure(root: &Path) {
    imp::ensure(root);
}

pub(crate) use imp::{for_each_change, is_short_name, Batch, Changes, ADDED, MODIFIED, RENAMED_NEW};

mod imp {
    use crate::resolve::wide;
    use super::*;
    use std::ffi::c_void;
    use std::sync::Mutex;

    type Handle = *mut c_void;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: Handle,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        // Bound to a completion port, the watch request survives the exit of the thread that issued it;
        // a plain overlapped request is cancelled (error 995) the moment that thread ends, and the
        // server issues it from short-lived worker threads.
        fn CreateIoCompletionPort(file: Handle, port: Handle, key: usize, threads: u32) -> Handle;
        fn GetQueuedCompletionStatus(port: Handle, n: *mut u32, key: *mut usize, ov: *mut *mut Overlapped, ms: u32) -> i32;
        fn ReadDirectoryChangesW(
            dir: Handle,
            buf: *mut c_void,
            len: u32,
            subtree: i32,
            filter: u32,
            returned: *mut u32,
            ov: *mut Overlapped,
            completion: *mut c_void,
        ) -> i32;
        fn CancelIoEx(h: Handle, ov: *mut c_void) -> i32;
    }

    const INVALID_HANDLE: isize = -1;
    const BUFFER_WORDS: usize = 64 * 1024; // 256 KB of change records
    const MAX_ROOTS: usize = 4;
    // FILE_NOTIFY_CHANGE_FILE_NAME | DIR_NAME | SIZE | LAST_WRITE
    const FILTER: u32 = 0x1 | 0x2 | 0x8 | 0x10;

    /// What the kernel writes into while a change request is pending: it must not move.
    struct Pending {
        ov: Overlapped,
        buf: Vec<u32>,
    }

    /// The changes below one folder, as the kernel queues them. Nothing runs until someone asks.
    pub(crate) struct Changes {
        dir: Handle,
        port: Handle,
        pending: Box<Pending>,
        /// A watch request is with the kernel. It ends with exactly one packet, which `next` or `drop` takes.
        armed: bool,
        filter: u32,
    }

    pub(crate) enum Batch {
        /// Nothing changed since the last batch.
        None,
        /// Change records, for `for_each_change`.
        Some(Vec<u8>),
        /// Changes were missed (the buffer overflowed, the folder went): `resume` starts over.
        Lost,
    }

    // The handles belong to one owner at a time (a mutex around it).
    unsafe impl Send for Changes {}

    impl Drop for Changes {
        fn drop(&mut self) {
            unsafe {
                // After an overflow nothing is pending: waiting then would hold the query for the full 2 s.
                if self.armed {
                    CancelIoEx(self.dir, (&mut self.pending.ov as *mut Overlapped).cast());
                    // The buffer stays until the kernel is done with it.
                    let (mut n, mut key, mut pov) = (0u32, 0usize, std::ptr::null_mut());
                    let got = GetQueuedCompletionStatus(self.port, &mut n, &mut key, &mut pov, 2000);
                    if got == 0 && pov.is_null() {
                        let stuck = std::mem::replace(&mut self.pending, Box::new(Pending { ov: Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: std::ptr::null_mut() }, buf: Vec::new() }));
                        Box::leak(stuck);
                    }
                }
                CloseHandle(self.dir);
                CloseHandle(self.port);
            }
        }
    }

    struct Index {
        root: PathBuf,
        snap: Arc<Snapshot>,
        changes: Changes,
        broken: bool,
        /// Cleared once git cannot answer for this root (not a repository, no git): no more asking.
        git_ok: bool,
    }

    impl Drop for Index {
        fn drop(&mut self) {
            // Its changes are no longer seen: content cached under its mtimes cannot be vouched for.
            crate::fsops::content_forget(&self.root, true);
        }
    }

    static REGISTRY: Mutex<Vec<Arc<Mutex<Index>>>> = Mutex::new(Vec::new());
    static BUILDING: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static BUILT: std::sync::Condvar = std::sync::Condvar::new();
    /// Roots whose index build failed or exceeded `MAX_WALK_FILES`: skip re-building for 60 s so
    /// every `note_cwd` does not restart a failing walk that stalls queries in `wait_for_build`.
    static FAILED_BUILDS: Mutex<Vec<(String, std::time::Instant)>> = Mutex::new(Vec::new());
    const FAILED_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

    /// A query that arrives while the index of its tree is being built waits briefly (up to 750 ms):
    /// normal repos finish in 35-450 ms, while huge trees should not freeze urgent queries for 2 s.
    fn wait_for_build(root: &Path) -> bool {
        let want = key(root);
        let covers = |k: &String| want == *k || want.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('\\'));
        let mut building = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
        if !building.iter().any(covers) {
            return false;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(750);
        while building.iter().any(covers) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            building = BUILT.wait_timeout(building, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    fn key(p: &Path) -> String {
        let s = p.to_string_lossy().replace('/', "\\");
        s.strip_prefix("\\\\?\\").unwrap_or(&s).trim_end_matches('\\').to_ascii_lowercase()
    }

    impl Changes {
        /// Watch `root` and everything below it, from now on. `kinds` adds to what the file list needs
        /// (`FILE_NOTIFY_CHANGE_*`).
        pub(crate) fn watch(root: &Path, kinds: u32) -> Option<Changes> {
            let name = wide(root);
            // FILE_LIST_DIRECTORY; share read/write/delete; OPEN_EXISTING; BACKUP_SEMANTICS | OVERLAPPED
            let dir = unsafe { CreateFileW(name.as_ptr(), 0x1, 0x7, std::ptr::null_mut(), 3, 0x0200_0000 | 0x4000_0000, std::ptr::null_mut()) };
            if dir as isize == INVALID_HANDLE || dir.is_null() {
                return None;
            }
            let port = unsafe { CreateIoCompletionPort(dir, std::ptr::null_mut(), 0, 1) };
            if port.is_null() {
                unsafe { CloseHandle(dir) };
                return None;
            }
            let pending = Box::new(Pending {
                ov: Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: std::ptr::null_mut() },
                buf: vec![0u32; BUFFER_WORDS],
            });
            let mut changes = Changes { dir, port, pending, armed: false, filter: FILTER | kinds };
            changes.resume().then_some(changes) // else Drop closes the handles
        }

        /// The watched folder itself, for questions about its handle.
        pub(crate) fn handle(&self) -> *mut c_void {
            self.dir
        }

        /// What the kernel has queued since the last call. Cheap when there is nothing: one wait with no timeout.
        pub(crate) fn next(&mut self) -> Batch {
            let (mut n, mut key, mut pov) = (0u32, 0usize, std::ptr::null_mut());
            let ok = unsafe { GetQueuedCompletionStatus(self.port, &mut n, &mut key, &mut pov, 0) } != 0;
            if pov.is_null() {
                return Batch::None;
            }
            self.armed = false;
            if !ok || n == 0 {
                trace(|| format!("changes: ok={ok} n={n}"));
                return Batch::Lost; // 0 bytes is the kernel's buffer overflow
            }
            let raw = unsafe { std::slice::from_raw_parts(self.pending.buf.as_ptr() as *const u8, n as usize) }.to_vec();
            // Re-arm before the batch is used: changes that land meanwhile are queued, not lost.
            if !self.resume() {
                trace(|| "changes: re-arm failed".to_string());
                return Batch::Lost;
            }
            Batch::Some(raw)
        }

        pub(crate) fn resume(&mut self) -> bool {
            let words = self.pending.buf.len();
            let p = &mut *self.pending;
            p.ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: std::ptr::null_mut() };
            self.armed = unsafe {
                ReadDirectoryChangesW(
                    self.dir,
                    p.buf.as_mut_ptr() as *mut c_void,
                    (words * 4) as u32,
                    1,
                    self.filter,
                    std::ptr::null_mut(),
                    &mut p.ov,
                    std::ptr::null_mut(),
                ) != 0
            };
            self.armed
        }
    }

    pub(crate) const ADDED: u32 = 1;
    const REMOVED: u32 = 2;
    pub(crate) const MODIFIED: u32 = 3;
    const RENAMED_OLD: u32 = 4;
    pub(crate) const RENAMED_NEW: u32 = 5;

    /// Hand each record of a batch to `f` as (action, path below the root with `/`), until it says to stop.
    pub(crate) fn for_each_change(bytes: &[u8], mut f: impl FnMut(u32, &str) -> bool) {
        let mut at = 0usize;
        while at + 12 <= bytes.len() {
            let next = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let action = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            let name_len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
            let name_end = (at + 12 + name_len).min(bytes.len());
            let units: Vec<u16> = bytes[at + 12..name_end].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let rel = String::from_utf16_lossy(&units).replace('\\', "/");
            if !f(action, &rel) || next == 0 {
                break;
            }
            at += next;
        }
    }

    impl Index {
        /// Apply every change the kernel has queued.
        fn drain(&mut self) {
            while !self.broken {
                match self.changes.next() {
                    Batch::None => return,
                    Batch::Lost => self.broken = true,
                    Batch::Some(bytes) => for_each_change(&bytes, |action, rel| {
                        self.change(action, rel);
                        !self.broken
                    }),
                }
            }
        }

        fn change(&mut self, action: u32, rel: &str) {
            if rel.is_empty() {
                return;
            }
            let comps: Vec<&str> = rel.split('/').collect();
            let last = comps.len() - 1;
            // An ignore rule changed, or a name is a short 8.3 alias (which names a file the list holds under
            // its long name): the list cannot follow, so the next query rebuilds it.
            if rel == ".git/info/exclude" || comps[last].eq_ignore_ascii_case(".gitignore") || is_short_name(comps[last]) {
                trace(|| format!("change: rules or alias {rel}"));
                self.broken = true;
                return;
            }
            // A folder that went takes everything cached below it; a file only itself (a lookup, not a scan).
            let gone_tree = matches!(action, REMOVED | RENAMED_OLD) && self.snap.files.binary_search_by(|e| e.rel.as_str().cmp(rel)).is_err();
            // A path inside a generated or VCS directory is not in the list: one name check, no syscall.
            // The last part may be a plain file that only has such a name (`vendor`, `dist`): that one is listed.
            let mut skip_leaf = false;
            for (i, c) in comps.iter().enumerate() {
                if crate::fsops::skip_dir_name(c) {
                    if i != last {
                        return;
                    }
                    skip_leaf = true;
                }
            }
            if skip_leaf {
                if let Some((parent, _)) = rel.rsplit_once('/') {
                    if self.under_ignored(parent) {
                        return;
                    }
                }
                let full = self.root.join(rel.replace('/', "\\"));
                crate::fsops::content_forget(&full, gone_tree);
                match action {
                    REMOVED | RENAMED_OLD => Arc::make_mut(&mut self.snap).remove(rel),
                    ADDED | RENAMED_NEW | MODIFIED => match std::fs::symlink_metadata(&full) {
                        Ok(md) if md.file_type().is_file() => {
                            let modified = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                            Arc::make_mut(&mut self.snap).upsert(rel, full, modified, md.len());
                        }
                        Ok(md) if md.file_type().is_dir() && action != MODIFIED && !crate::fsops::vcs_dir_name(comps[last]) => {
                            Arc::make_mut(&mut self.snap).skipped.insert(comps[last].to_string());
                        }
                        _ => {}
                    },
                    _ => self.broken = true,
                }
                return;
            }
            // A folder git ignores (the walk left it out, and recorded it in `skipped` by its path).
            if self.under_ignored(rel) {
                return;
            }
            let full = self.root.join(rel.replace('/', "\\"));
            // A rewrite that keeps the mtime would otherwise be served from the content cache.
            crate::fsops::content_forget(&full, gone_tree);
            match action {
                REMOVED | RENAMED_OLD => Arc::make_mut(&mut self.snap).remove(rel),
                ADDED | RENAMED_NEW | MODIFIED => {
                    let Ok(md) = std::fs::symlink_metadata(&full) else {
                        return; // gone again; its REMOVED follows
                    };
                    let ft = md.file_type();
                    if ft.is_symlink() || is_reparse(&md) {
                        trace(|| format!("change: link/reparse {rel}"));
                        self.broken = true; // let the walk decide how to treat a junction
                    } else if ft.is_dir() {
                        if action != MODIFIED {
                            self.add_tree(&full, rel);
                        }
                    } else if ft.is_file() {
                        let modified = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                        Arc::make_mut(&mut self.snap).upsert(rel, full, modified, md.len());
                    }
                }
                other => {
                    trace(|| format!("change: unknown action {other} {rel}"));
                    self.broken = true
                }
            }
        }

        /// Whether `rel` is, or lies below, a folder the walk left out and recorded by its path.
        fn under_ignored(&self, rel: &str) -> bool {
            self.snap.skipped.iter().any(|s| rel.strip_prefix(s.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
        }

        /// Ask git whether the folder `rel` is ignored. At most `*budget` asks per call chain (a process each);
        /// `None` when the budget is spent, so the caller falls back to a rebuild.
        fn git_ignores(&mut self, rel: &str, budget: &mut u32) -> Option<bool> {
            if !self.git_ok {
                return Some(false);
            }
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            match crate::fsops::git_ignores_dir(&self.root, rel) {
                Some(v) => Some(v),
                None => {
                    self.git_ok = false; // no git, no repository, or too slow: the walk leaves nothing out either
                    Some(false)
                }
            }
        }

        /// A directory appeared (created, renamed in, or copied whole): list what it holds.
        fn add_tree(&mut self, dir: &Path, rel: &str) {
            let mut budget = 16u32;
            match self.git_ignores(rel, &mut budget) {
                Some(true) => {
                    Arc::make_mut(&mut self.snap).skipped.insert(rel.to_string());
                    return;
                }
                Some(false) => {}
                None => {
                    self.broken = true;
                    return;
                }
            }
            let mut stack = vec![(dir.to_path_buf(), rel.to_string())];
            while let Some((d, r)) = stack.pop() {
                let rd = match std::fs::read_dir(&d) {
                    Ok(rd) => rd,
                    Err(e) => {
                        // Files below it would be missing from the list until the next rebuild.
                        if crate::fsops::walk_lost(&e) {
                            self.broken = true;
                            return;
                        }
                        continue;
                    }
                };
                for e in rd {
                    let Ok(e) = e else {
                        self.broken = true;
                        return;
                    };
                    let Ok(ft) = e.file_type() else {
                        self.broken = true;
                        return;
                    };
                    let name = e.file_name().to_string_lossy().into_owned();
                    let child_rel = format!("{r}/{name}");
                    if ft.is_symlink() {
                        self.broken = true;
                        return;
                    }
                    if ft.is_dir() {
                        if crate::fsops::skip_dir_name(&name) {
                            if !crate::fsops::vcs_dir_name(&name) {
                                Arc::make_mut(&mut self.snap).skipped.insert(name);
                            }
                            continue;
                        }
                        if e.metadata().map(|m| is_reparse(&m)).unwrap_or(true) {
                            self.broken = true;
                            return;
                        }
                        match self.git_ignores(&child_rel, &mut budget) {
                            Some(true) => {
                                Arc::make_mut(&mut self.snap).skipped.insert(child_rel);
                            }
                            Some(false) => stack.push((e.path(), child_rel)),
                            None => {
                                self.broken = true; // too many folders to ask about one by one
                                return;
                            }
                        }
                    } else if ft.is_file() {
                        let (modified, len) = match e.metadata() {
                            Ok(m) => (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()),
                            Err(err) if !crate::fsops::walk_lost(&err) => continue, // gone again; its REMOVED follows
                            Err(_) => {
                                self.broken = true;
                                return;
                            }
                        };
                        Arc::make_mut(&mut self.snap).upsert(&child_rel, e.path(), modified, len);
                    }
                }
            }
        }
    }

    /// An 8.3 alias such as `LONGFI~1.TXT`: the kernel reports it when a file is reached by that name.
    pub(crate) fn is_short_name(name: &str) -> bool {
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
        let Some((head, num)) = stem.rsplit_once('~') else { return false };
        (1..=6).contains(&head.len()) && !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) && ext.len() <= 3
    }

    fn is_reparse(md: &std::fs::Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & 0x400 != 0
    }

    /// Open the change handle first, then walk: a change made during the walk is queued, and applying
    /// it afterwards is harmless (every change is an idempotent insert or remove).
    fn build(root: &Path) -> Option<Index> {
        let mut index = Index { root: root.to_path_buf(), snap: Arc::new(Snapshot::default()), changes: Changes::watch(root, 0)?, broken: false, git_ok: true };
        let (parts, skipped, complete) = crate::fsops::walk_live(root, false, Vec::<Entry>::new, |found, p, meta| {
            let rel = p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
            let (modified, len) = meta.modified_and_len();
            found.push(Entry { path: p.to_path_buf(), rel, modified, len });
        });
        if !complete {
            return None; // a folder could not be read: a list missing its files would stay wrong
        }
        let mut files: Vec<Entry> = parts.into_iter().flatten().collect();
        if files.len() >= crate::fsops::MAX_WALK_FILES {
            return None; // too big to hold exactly: keep walking
        }
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        index.snap = Arc::new(Snapshot { files, skipped: skipped.into_iter().collect() });
        Some(index)
    }

    fn find(root: &Path) -> Option<(Arc<Mutex<Index>>, String)> {
        let want = key(root);
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        // The nearest root that holds the folder: an exact one, else the longest base.
        let mut hit: Option<(usize, String)> = None;
        for (at, ix) in reg.iter().enumerate() {
            let Ok(guard) = ix.lock() else { continue };
            let base = key(&guard.root);
            if want == base {
                hit = Some((at, String::new()));
                break;
            }
            if let Some(rest) = want.strip_prefix(&base).and_then(|r| r.strip_prefix('\\')) {
                // The case of the on-disk path, not of the query, names the prefix.
                let n = rest.len();
                let tail: String = root.to_string_lossy().replace('\\', "/");
                let tail = tail.trim_end_matches('/');
                if tail.len() >= n {
                    let prefix = tail[tail.len() - n..].to_string();
                    if covers_in(&guard, &prefix) && hit.as_ref().is_none_or(|(_, p)| prefix.len() < p.len()) {
                        hit = Some((at, prefix));
                    }
                }
            }
        }
        // A root in use goes to the back, so the one evicted for room is the one used longest ago.
        let (at, prefix) = hit?;
        let ix = reg.remove(at);
        reg.push(ix.clone());
        Some((ix, prefix))
    }

    /// Whether `prefix` (a folder under the index root) is in the index: a folder the walk skipped by
    /// name (node_modules, target) or a hidden one is not.
    fn covers_in(index: &Index, prefix: &str) -> bool {
        let under_ignored = |s: &String| prefix.strip_prefix(s.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        prefix.split('/').all(|c| !c.starts_with('.') && !index.snap.skipped.contains(c)) && !index.snap.skipped.iter().any(under_ignored)
    }

    fn trace(msg: impl FnOnce() -> String) {
        if std::env::var_os("QX_FS_TRACE").is_some() {
            eprintln!("[index] {}", msg());
        }
    }

    pub fn snapshot(root: &Path) -> Option<(Arc<Snapshot>, String)> {
        let found = find(root).or_else(|| if wait_for_build(root) { find(root) } else { None });
        let Some((ix, prefix)) = found else {
            trace(|| format!("miss: no index for {}", root.display()));
            return None;
        };
        let mut guard = ix.lock().ok()?;
        guard.drain();
        if guard.broken {
            trace(|| "broken: rebuilding".to_string());
            let base = guard.root.clone();
            drop(guard);
            crate::fsops::drop_ignored_cache(); // an ignore rule may be why: ask git again
            forget(&base);
            rebuild_in_background(base);
            return None;
        }
        Some((guard.snap.clone(), prefix))
    }

    fn forget(root: &Path) {
        let want = key(root);
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.retain(|ix| ix.lock().map(|g| key(&g.root) != want).unwrap_or(false));
    }

    fn rebuild_in_background(root: PathBuf) {
        let _ = std::thread::Builder::new().name("qx-index".into()).spawn(move || ensure(&root));
    }

    pub fn ensure(root: &Path) {
        if std::env::var("QX_INDEX").ok().as_deref() == Some("off") {
            return;
        }
        // The same spelling the queries use (`Root` canonicalizes), so paths in the list display alike.
        let Ok(root) = std::fs::canonicalize(root) else { return };
        let root = root.as_path();
        let k = key(root);
        // A folder inside an indexed root is served by that index (`find` only names a root that holds it);
        // building its own would evict the root.
        if find(root).is_some() {
            return;
        }
        {
            let mut failed = FAILED_BUILDS.lock().unwrap_or_else(|e| e.into_inner());
            failed.retain(|(_, at)| at.elapsed() < FAILED_COOLDOWN);
            if failed.iter().any(|(f, _)| f == &k) {
                return;
            }
        }
        {
            let mut building = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
            if building.contains(&k) {
                return;
            }
            building.push(k.clone());
        }
        let _done = BuildDone(k.clone());
        let started = std::time::Instant::now();
        let built = build(root);
        trace(|| format!("build {} -> {} in {:?}", root.display(), built.as_ref().map_or(0, |i| i.snap.files.len()), started.elapsed()));
        if let Some(index) = built {
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            if reg.len() >= MAX_ROOTS {
                reg.remove(0);
            }
            reg.push(Arc::new(Mutex::new(index)));
        } else {
            let mut failed = FAILED_BUILDS.lock().unwrap_or_else(|e| e.into_inner());
            if failed.len() >= 32 {
                failed.remove(0);
            }
            failed.push((k, std::time::Instant::now()));
        }
    }

    /// Takes a root off the building list when its build ends, also by a panic: a root left on it would
    /// never be built again, and every query on it would wait the full 750 ms.
    struct BuildDone(String);

    impl Drop for BuildDone {
        fn drop(&mut self) {
            BUILDING.lock().unwrap_or_else(|e| e.into_inner()).retain(|b| b != &self.0);
            BUILT.notify_all();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_build_that_panics_does_not_stay_on_the_building_list() {
            let k = String::from("c:\\qx-test-panicking-root");
            BUILDING.lock().unwrap_or_else(|e| e.into_inner()).push(k.clone());
            let k2 = k.clone();
            let t = std::thread::spawn(move || {
                let _done = BuildDone(k2);
                panic!("build died");
            });
            assert!(t.join().is_err());
            let left = BUILDING.lock().unwrap_or_else(|e| e.into_inner()).contains(&k);
            assert!(!left, "the root is still on the building list");
            assert!(!wait_for_build(Path::new("C:\\qx-test-panicking-root")));
        }

        #[test]
        fn an_index_that_lost_changes_is_dropped_without_waiting() {
            let dir = std::env::temp_dir().join(format!("qx-index-overflow-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let burst = dir.join("a_folder_whose_long_name_fills_the_change_buffer_sooner_than_a_short_one_would");
            std::fs::create_dir_all(&burst).unwrap();
            let mut index = build(&dir).expect("an index was built");
            // Nobody reads the changes meanwhile, so the kernel's 256 KB run out and it reports 0 bytes.
            for i in 0..1500 {
                std::fs::write(burst.join(format!("a_file_whose_name_is_long_for_the_same_reason_{i}.txt")), "").unwrap();
            }
            index.drain();
            assert!(index.broken, "the change buffer did not overflow");
            let t = std::time::Instant::now();
            drop(index);
            assert!(t.elapsed() < std::time::Duration::from_millis(1500), "the drop took {:?}", t.elapsed());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_folder_that_cannot_be_listed_breaks_the_index() {
            let dir = std::env::temp_dir().join(format!("qx-index-addtree-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("f.txt"), "x").unwrap();
            let mut index = build(&dir).expect("an index was built");
            index.git_ok = false; // no git process for this check
            // Gone again before it was listed: its REMOVED follows and the list stays right.
            index.add_tree(&dir.join("gone"), "gone");
            assert!(!index.broken);
            // Any other failure (here a file where a folder was expected) would leave files out.
            index.add_tree(&dir.join("f.txt"), "f.txt");
            assert!(index.broken);
            drop(index);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
