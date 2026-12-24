//! What git ignores, and the cache of git's answer.

use super::*;

pub(super) type IgnoredDirs = std::sync::Arc<std::collections::HashSet<String>>;

pub(super) static IGNORED_CACHE: Mutex<Vec<(PathBuf, Instant, IgnoredDirs)>> = Mutex::new(Vec::new());
pub(super) static IGNORED_INFLIGHT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
pub(super) static IGNORED_WAKE: Condvar = Condvar::new();

/// Forget what git said about ignored folders: an ignore rule changed, so the next walk asks again.
pub(crate) fn drop_ignored_cache() {
    if let Ok(mut cache) = IGNORED_CACHE.lock() {
        cache.clear();
    }
}

/// Whether git ignores the existing folder `rel` below `root`. `None` when git is missing, `root` is no
/// repository, or git takes over three seconds: the caller then has no answer to rely on.
pub(crate) fn git_ignores_dir(root: &Path, rel: &str) -> Option<bool> {
    use std::process::Stdio;
    let mut cmd = crate::resolve::git_cmd(root);
    cmd.args(["-c", "core.fsmonitor=false", "check-ignore", "-q", "--"])
        .arg(rel)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let end = Instant::now() + std::time::Duration::from_secs(3);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Folders below `root` that git ignores (`scratch`, `.worktrees`, `a/out`: `/`-separated, relative to
/// `root`), so a search does not read old copies and build output that `skip_dir` has no name for.
/// Empty when git is missing, `root` is no repository, `root` is itself ignored (it was asked for by
/// name), or git takes over three seconds. A fresh process reuses the answer saved on disk while nothing
/// it rests on has changed (`ignored_dirs_cached`).
pub(super) fn ignored_cache_key(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let norm = s.replace('\\', "/");
    let norm = norm.trim_end_matches('/');
    PathBuf::from(norm.to_ascii_lowercase())
}

pub(crate) fn git_ignored_dirs(root: &Path) -> IgnoredDirs {
    const FRESH: std::time::Duration = std::time::Duration::from_secs(30);
    let key = ignored_cache_key(root);
    let check_cache = || -> Option<IgnoredDirs> {
        let cache = IGNORED_CACHE.lock().ok()?;
        cache.iter().find(|(p, at, _)| *p == key && at.elapsed() < FRESH).map(|(_, _, hit)| hit.clone())
    };
    if let Some(hit) = check_cache() {
        return hit;
    }
    // Single-flight per root so background `index::ensure` and a concurrent `glob`/`grep` never
    // spawn two identical `git ls-files -o -i` processes at once.
    struct InflightGuard(PathBuf);
    impl Drop for InflightGuard {
        fn drop(&mut self) {
            IGNORED_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p != &self.0);
            IGNORED_WAKE.notify_all();
        }
    }
    let _guard = {
        let mut inflight = IGNORED_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        while inflight.contains(&key) {
            inflight = IGNORED_WAKE.wait(inflight).unwrap_or_else(|e| e.into_inner());
            drop(inflight);
            if let Some(hit) = check_cache() {
                return hit;
            }
            inflight = IGNORED_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        }
        inflight.push(key.clone());
        InflightGuard(key.clone())
    };
    if let Some(hit) = check_cache() {
        return hit;
    }
    let found: IgnoredDirs = std::sync::Arc::new(ignored_dirs_cached(root, ignored_cache_dir().as_deref()));
    if let Ok(mut cache) = IGNORED_CACHE.lock() {
        cache.retain(|(p, at, _)| *p != key && at.elapsed() < FRESH);
        if cache.len() >= 8 {
            cache.remove(0);
        }
        cache.push((key, Instant::now(), found.clone()));
    }
    found
}

/// stdout of `git -C root <args>` fed `input`, or None when git is missing, exits with a code not in
/// `answers`, or runs over three seconds.
pub(super) fn git_output(root: &Path, args: &[&str], input: Vec<u8>, answers: &[i32]) -> Option<Vec<u8>> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let mut cmd = crate::resolve::git_cmd(root);
    // `core.fsmonitor` is a command the searched repo names in its own config: not one to run for a search.
    cmd.args(["-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(if input.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        // Written aside, so git filling its output pipe cannot leave both sides waiting.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    let Ok(bytes) = rx.recv_timeout(std::time::Duration::from_secs(3)) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    child.wait().ok().and_then(|s| s.code()).is_some_and(|c| answers.contains(&c)).then_some(bytes)
}

pub(super) fn ask_git_for_ignored_dirs(root: &Path) -> Option<std::collections::HashSet<String>> {
    let bytes = git_output(root, &["ls-files", "-z", "-o", "-i", "--exclude-standard", "--directory"], Vec::new(), &[0])?;
    let mut dirs = std::collections::HashSet::new();
    for entry in bytes.split(|b| *b == 0) {
        let entry = String::from_utf8_lossy(entry);
        // Only a folder git ignores whole is listed with a trailing slash; `./` is `root` itself.
        match entry.strip_suffix('/') {
            Some(".") => return Some(std::collections::HashSet::new()),
            Some(dir) if !dir.is_empty() => {
                dirs.insert(dir.to_string());
            }
            _ => {}
        }
    }
    Some(dirs)
}

/// The folders in `dirs` that a rule names itself. One git listed only because all it holds is ignored is
/// left out, so files that appear inside it still reach `ignore_stamp`. `--no-index` keeps git off the
/// index, which on a large repo can take seconds to check after timestamps change.
pub(super) fn ask_git_for_rule_dirs(root: &Path, dirs: &std::collections::HashSet<String>) -> Option<std::collections::HashSet<String>> {
    if dirs.is_empty() {
        return Some(std::collections::HashSet::new());
    }
    // No trailing slash: `b2/` would match a rule for what the folder holds (`b2/*`). Git looks the folder up
    // on disk to match a folder-only rule (`out/`).
    let mut input = Vec::new();
    for d in dirs {
        input.extend_from_slice(d.as_bytes());
        input.push(0);
    }
    // Exit 1 means no folder matched.
    let bytes = git_output(root, &["check-ignore", "--no-index", "--stdin", "-z"], input, &[0, 1])?;
    Some(bytes.split(|b| *b == 0).filter(|e| !e.is_empty()).map(|e| String::from_utf8_lossy(e).into_owned()).collect())
}

pub(super) fn ignored_cache_dir() -> Option<PathBuf> {
    (!cfg!(test)).then(|| std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from).join("qx").join("ignored"))
}

pub(super) fn ignored_dirs_cached(root: &Path, store: Option<&Path>) -> std::collections::HashSet<String> {
    let ask = || ask_git_for_ignored_dirs(root).unwrap_or_default();
    // These point git at another repository, index or config, which the stamp does not cover.
    const MOVED: [&str; 8] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ];
    if MOVED.iter().any(|v| std::env::var_os(v).is_some()) {
        return ask();
    }
    let Some(top) = root.ancestors().find(|d| is_repo_top(d)) else {
        return std::collections::HashSet::new();
    };
    let Some(store) = store else {
        return ask();
    };
    let mut key = crate::history::Fnv::new();
    key.write(root.to_string_lossy().to_lowercase().as_bytes());
    let file = store.join(format!("{}.txt", key.hex()));
    let mut prior = None;
    if let Some((stamp, dirs, rules)) = read_ignored(&file) {
        match ignore_stamp(root, top, &rules) {
            Some(now) if now == stamp => return dirs,
            now => prior = now.map(|now| (rule_part(&stamp) == rule_part(&now), dirs, rules, now)),
        }
    }
    let Some(dirs) = ask_git_for_ignored_dirs(root) else {
        return std::collections::HashSet::new();
    };
    let (rules, before) = match prior {
        // Under the same rules a folder is named by one or not as before, so the same folders keep theirs.
        Some((true, old_dirs, old_rules, now)) if old_dirs == dirs => (Some(old_rules), Some(now)),
        Some((_, _, old_rules, now)) => {
            let rules = ask_git_for_rule_dirs(root, &dirs);
            let before = (rules.as_ref() == Some(&old_rules)).then_some(now);
            (rules, before)
        }
        None => (ask_git_for_rule_dirs(root, &dirs), None),
    };
    if let Some(rules) = rules {
        // Taken before git looked, a stamp cannot hide a change made while git ran.
        if let Some(stamp) = before.or_else(|| ignore_stamp(root, top, &rules)) {
            write_ignored(&file, &stamp, &dirs, &rules);
        }
    }
    dirs
}

/// Nearest enclosing git repository root (normal checkout or linked worktree), pure Rust.
/// Returns `None` when git discovery env vars override the layout so callers fall back to `git`.
pub(crate) fn find_repo_top(dir: &Path) -> Option<PathBuf> {
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_CEILING_DIRECTORIES"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
    {
        return None;
    }
    dir.ancestors().find(|d| is_repo_top(d)).map(Path::to_path_buf)
}

/// Whether git takes `dir/.git`: a folder holding `HEAD`, or a file naming the git folder.
pub(super) fn is_repo_top(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        return dot_git.join("HEAD").is_file();
    }
    fs::read(&dot_git).is_ok_and(|b| b.starts_with(b"gitdir:"))
}

/// The stamp, git's ignored folders, and (each led by `/`) the folders a rule names itself.
pub(super) fn read_ignored(file: &Path) -> Option<(String, std::collections::HashSet<String>, std::collections::HashSet<String>)> {
    let text = fs::read_to_string(file).ok()?;
    let mut lines = text.lines();
    let stamp = lines.next()?.to_string();
    let (mut dirs, mut rules) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    for line in lines {
        match line.strip_prefix('/') {
            Some(rule) => rules.insert(rule.to_string()),
            None => dirs.insert(line.to_string()),
        };
    }
    Some((stamp, dirs, rules))
}

// shortcut: one small file per walked root, never pruned; add an age sweep if the folder grows past a few thousand files.
pub(super) fn write_ignored(file: &Path, stamp: &str, dirs: &std::collections::HashSet<String>, rules: &std::collections::HashSet<String>) {
    let mut text = format!("{stamp}\n");
    for d in dirs {
        text.push_str(d);
        text.push('\n');
    }
    for r in rules {
        text.push('/');
        text.push_str(r);
        text.push('\n');
    }
    if file.parent().is_some_and(|d| fs::create_dir_all(d).is_ok()) {
        let _ = crate::exec::write_atomic(file, &text);
    }
}

pub(super) fn ignore_stamp(root: &Path, top: &Path, rules: &std::collections::HashSet<String>) -> Option<String> {
    #[derive(Default)]
    struct Seen {
        names: u64,
        files: usize,
        ignore_files: Vec<PathBuf>,
    }
    let (parts, _, complete) = walk_pruned(
        root,
        false,
        std::sync::Arc::new(rules.clone()),
        vec![(root.to_path_buf(), 0)],
        (MAX_WALK_DEPTH, MAX_WALK_FILES),
        Seen::default,
        |seen: &mut Seen, path: &Path, _: &FileMeta| {
            let mut name = crate::history::Fnv::new();
            name.write(path.as_os_str().as_encoded_bytes());
            // Summed, so the order the walk threads see files in does not matter.
            seen.names = seen.names.wrapping_add(name.finish());
            seen.files += 1;
            if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".gitignore")) {
                seen.ignore_files.push(path.to_path_buf());
            }
        },
    );
    let (mut names, mut files, mut ignore_files) = (0u64, 0usize, Vec::new());
    for seen in parts {
        names = names.wrapping_add(seen.names);
        files += seen.files;
        ignore_files.extend(seen.ignore_files);
    }
    if !complete || files >= MAX_WALK_FILES {
        return None;
    }
    ignore_files.sort();
    ignore_files.extend(root.ancestors().skip(1).take_while(|d| d.starts_with(top)).map(|d| d.join(".gitignore")));
    let (git_dir, rule_files) = git_rule_files(top);
    ignore_files.extend(rule_files);
    let mut tree = crate::history::Fnv::new();
    tree.write(&names.to_le_bytes());
    tree.write(&files.to_le_bytes());
    // What git tracks decides what it lists too.
    match fs::metadata(git_dir.join("index")) {
        Ok(m) => {
            let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            tree.write(&m.len().to_le_bytes());
            tree.write(&at.to_le_bytes());
        }
        Err(_) => tree.write(b"-"),
    }
    // The walk skips the folders a rule names, so their coming and going is stamped here.
    let present = rules.iter().filter(|r| root.join(r).is_dir()).fold(0u64, |sum, r| {
        let mut h = crate::history::Fnv::new();
        h.write(r.as_bytes());
        sum.wrapping_add(h.finish())
    });
    tree.write(&present.to_le_bytes());
    let mut h = crate::history::Fnv::new();
    for f in &ignore_files {
        h.write(f.as_os_str().as_encoded_bytes());
        match fs::read(f) {
            Ok(bytes) => h.write(&bytes),
            Err(_) => h.write(b"-"),
        }
    }
    for v in ["HOME", "XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_NOSYSTEM"] {
        h.write(std::env::var_os(v).unwrap_or_default().as_encoded_bytes());
    }
    Some(format!("v3:{}:{}", h.hex(), tree.hex()))
}

/// The part of an `ignore_stamp` that the rules alone decide.
pub(super) fn rule_part(stamp: &str) -> &str {
    stamp.rsplit_once(':').map_or(stamp, |(rules, _)| rules)
}

/// The git folder of the repository at `top`, and the files besides `.gitignore` that hold its ignore rules.
pub(super) fn git_rule_files(top: &Path) -> (PathBuf, Vec<PathBuf>) {
    let dot_git = top.join(".git");
    // A worktree's `.git` is a file naming its git folder, and that folder names the shared one.
    let git_dir = fs::read_to_string(&dot_git)
        .ok()
        .and_then(|s| s.trim().strip_prefix("gitdir:").map(|g| top.join(g.trim())))
        .unwrap_or(dot_git);
    let common = fs::read_to_string(git_dir.join("commondir")).map_or_else(|_| git_dir.clone(), |c| git_dir.join(c.trim()));
    // Git for Windows takes HOME when it is set, else the profile folder.
    let homes: Vec<PathBuf> = std::env::var_os("HOME").map(PathBuf::from).into_iter().chain(crate::resolve::home_dir()).collect();
    let config_homes: Vec<PathBuf> = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(x) => vec![PathBuf::from(x)],
        None => homes.iter().map(|h| h.join(".config")).collect(),
    };
    let mut files = vec![common.join("info").join("exclude"), common.join("config"), git_dir.join("config.worktree")];
    files.extend(homes.iter().map(|h| h.join(".gitconfig")));
    files.extend(config_homes.iter().flat_map(|c| [c.join("git").join("config"), c.join("git").join("ignore")]));
    files.extend(["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"].iter().filter_map(std::env::var_os).map(PathBuf::from));
    files.extend(std::env::var_os("ProgramData").map(|p| PathBuf::from(p).join("Git").join("config")));
    if let Some(git_for_windows) = crate::resolve::find_on_path("git").as_deref().and_then(Path::parent).and_then(Path::parent) {
        files.extend([git_for_windows.join("etc").join("gitconfig"), git_for_windows.join("mingw64").join("etc").join("gitconfig")]);
    }
    let mut named = Vec::new();
    for config in files.iter().filter_map(|f| fs::read_to_string(f).ok()) {
        for (key, value) in config.lines().filter_map(|line| line.split_once('=')) {
            if key.trim().eq_ignore_ascii_case("excludesfile") {
                let value = value.trim().trim_matches('"');
                named.push(match (value.strip_prefix("~/"), homes.first()) {
                    (Some(rest), Some(h)) => h.join(rest),
                    _ => PathBuf::from(value),
                });
            }
        }
    }
    files.extend(named);
    (git_dir, files)
}

/// Whether the folder part of a pattern lies in or under a folder git ignores: it is asked for by name.
pub(super) fn names_ignored_dir(root: &Path, pattern: &str) -> bool {
    let dir = literal_dir(pattern);
    if dir.is_empty() {
        return false;
    }
    let ignored = git_ignored_dirs(root);
    if ignored.is_empty() {
        return false;
    }
    let mut prefix = String::new();
    for seg in dir.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        if ignored.contains(&prefix) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::search::testing::*;

    fn git_init(dir: &Path) -> bool {
        std::process::Command::new("git").arg("init").arg("-q").arg(dir).output().is_ok_and(|o| o.status.success())
    }

    /// `ignored_dirs_cached`, sorted. Git running over its three seconds reads as "nothing ignored" and
    /// saves nothing, so an empty answer is asked for again.
    fn saved_ignored(root: &Path, store: &Path) -> Vec<String> {
        let mut dirs: Vec<String> = Vec::new();
        for _ in 0..5 {
            dirs = ignored_dirs_cached(root, Some(store)).into_iter().collect();
            if !dirs.is_empty() {
                break;
            }
        }
        dirs.sort();
        dirs
    }

    /// Git gets three seconds before a search goes without its answer, and keeps that empty answer for
    /// thirty. A busy machine can take longer, so ask until git has had its say.
    fn git_answers(root: &Path, ignored: &str) {
        let t = Instant::now();
        while !git_ignored_dirs(root).contains(ignored) {
            assert!(t.elapsed() < std::time::Duration::from_secs(200), "git never named {ignored}");
            let key = ignored_cache_key(root);
            IGNORED_CACHE.lock().unwrap().retain(|(p, _, _)| *p != key);
        }
    }

    #[test]
    fn search_skips_folders_git_ignores_and_says_so() {
        let dir = tmp("git-ignored");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return; // no git on this machine: nothing to check
        }
        fs::create_dir_all(dir.join("out/deep")).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join(".gitignore"), "out/\n").unwrap();
        fs::write(dir.join("out/deep/x.rs"), "needle\n").unwrap();
        fs::write(dir.join("src/a.rs"), "needle\n").unwrap();
        git_answers(&fs::canonicalize(&dir).unwrap(), "out");

        let r = invoke(&dir, "grep", json!({"pattern":"needle"}));
        assert!(r.text.contains("src/a.rs") && !r.text.contains("out/deep/x.rs"), "{}", r.text);
        assert!(!r.text.contains("not searched:"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern":"absent-word"}));
        assert!(r.text.contains("not searched:") && r.text.contains("out"), "{}", r.text);
        let r = invoke(&dir, "glob", json!({"pattern":"**/*.rs"}));
        assert!(r.text.contains("src/a.rs") && !r.text.contains("out/deep/x.rs"), "{}", r.text);
        // Asking for everything, or naming the folder, still looks inside it.
        let r = invoke(&dir, "grep", json!({"pattern":"needle","all":true}));
        assert!(r.text.contains("out/deep/x.rs"), "{}", r.text);
        let r = invoke(&dir, "grep", json!({"pattern":"needle","include":"out/**/*.rs"}));
        assert!(r.text.contains("out/deep/x.rs"), "{}", r.text);
        let r = invoke(&dir, "glob", json!({"pattern":"out/**/*.rs"}));
        assert!(r.text.contains("out/deep/x.rs"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_skip_note_counts_only_what_was_skipped() {
        let dir = tmp("skip-note");
        fs::write(dir.join("a.txt"), "needle\n").unwrap();
        fs::write(dir.join("b.bin"), b"needle\0\0\0").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"needle"}));
        assert!(r.text.contains("[qx] skipped 1 binary file(s)."), "{}", r.text);
        assert!(!r.text.contains("0 large") && !r.text.contains("0 unreadable"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_outside_a_git_repo_skips_nothing_extra() {
        let dir = tmp("no-git");
        fs::create_dir_all(dir.join("out")).unwrap();
        fs::write(dir.join(".gitignore"), "out/\n").unwrap();
        fs::write(dir.join("out/x.rs"), "needle\n").unwrap();
        let r = invoke(&dir, "grep", json!({"pattern":"needle"}));
        assert!(r.text.contains("out/x.rs"), "{}", r.text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_ignored_dirs_come_from_disk_until_a_folder_or_an_ignore_rule_changes() {
        let dir = tmp("ignored-cache");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let store = tmp("ignored-cache-store");
        fs::create_dir_all(dir.join("out")).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join(".gitignore"), "out/\ngen/\n").unwrap();
        fs::write(dir.join("out/o.rs"), "x\n").unwrap();
        fs::write(dir.join("src/a.rs"), "x\n").unwrap();
        let ask = || saved_ignored(&dir, &store);
        assert_eq!(ask(), ["out"]);
        let saved = fs::read_dir(&store).unwrap().next().unwrap().unwrap().path();
        let text = fs::read_to_string(&saved).unwrap();
        fs::write(&saved, format!("{text}planted\n")).unwrap();
        assert_eq!(ask(), ["out", "planted"]);
        fs::write(dir.join("src/a.rs.tmp"), "y\n").unwrap();
        fs::rename(dir.join("src/a.rs.tmp"), dir.join("src/a.rs")).unwrap();
        assert_eq!(ask(), ["out", "planted"]);
        fs::create_dir_all(dir.join("gen")).unwrap();
        fs::write(dir.join("gen/g.rs"), "x\n").unwrap();
        assert_eq!(ask(), ["gen", "out"]);
        fs::write(dir.join(".gitignore"), "out/\ngen/\nsrc/\n").unwrap();
        assert_eq!(ask(), ["gen", "out", "src"]);
        fs::remove_dir_all(dir.join("gen")).unwrap();
        assert_eq!(ask(), ["out", "src"]);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&store);
    }

    #[test]
    fn a_folder_git_lists_for_its_contents_alone_is_asked_about_again_when_its_files_change() {
        let dir = tmp("ignored-contents");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let store = tmp("ignored-contents-store");
        fs::create_dir_all(dir.join("d")).unwrap();
        fs::create_dir_all(dir.join("e")).unwrap();
        fs::write(dir.join(".gitignore"), "*.gen.rs\n").unwrap();
        fs::write(dir.join("d/x.gen.rs"), "x\n").unwrap();
        fs::write(dir.join("e/keep.rs"), "x\n").unwrap();
        fs::write(dir.join("e/y.gen.rs"), "x\n").unwrap();
        let ask = || saved_ignored(&dir, &store);
        assert_eq!(ask(), ["d"]);
        fs::write(dir.join("d/real.rs"), "x\n").unwrap();
        assert!(ask().is_empty());
        fs::remove_file(dir.join("e/keep.rs")).unwrap();
        assert_eq!(ask(), ["e"]);
        let rules = dir.join(".gitignore");
        let at = fs::metadata(&rules).unwrap().modified().unwrap();
        fs::write(&rules, "d/\n*.ge*\n").unwrap();
        fs::File::options().write(true).open(&rules).unwrap().set_modified(at).unwrap();
        assert_eq!(ask(), ["d", "e"]);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&store);
    }

    #[test]
    fn a_change_to_the_index_alone_asks_git_again() {
        let dir = tmp("ignored-index");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let store = tmp("ignored-index-store");
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::write(dir.join(".gitignore"), "*.gen.rs\n").unwrap();
        fs::write(dir.join("logs/a.gen.rs"), "x\n").unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().is_ok_and(|o| o.status.success());
        let ask = || saved_ignored(&dir, &store);
        assert!(git(&["add", "-f", "logs/a.gen.rs"]));
        assert!(ask().is_empty());
        assert!(git(&["rm", "-q", "--cached", "logs/a.gen.rs"]));
        assert_eq!(ask(), ["logs"]);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&store);
    }

    #[test]
    fn a_dot_git_folder_git_passes_over_leaves_the_rules_of_the_repository_above_in_force() {
        let dir = tmp("ignored-bogus-git");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let store = tmp("ignored-bogus-git-store");
        let inner = dir.join("inner");
        fs::create_dir_all(inner.join(".git")).unwrap();
        fs::create_dir_all(inner.join("x")).unwrap();
        fs::create_dir_all(inner.join("y")).unwrap();
        fs::write(inner.join("x/x.rs"), "x\n").unwrap();
        fs::write(inner.join("y/y.rs"), "x\n").unwrap();
        fs::write(dir.join(".gitignore"), "inner/x/\n").unwrap();
        let ask = || saved_ignored(&inner, &store);
        assert_eq!(ask(), ["x"]);
        fs::write(dir.join(".gitignore"), "inner/y/\n").unwrap();
        assert_eq!(ask(), ["y"]);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&store);
    }

    #[test]
    fn a_rule_for_what_a_folder_holds_leaves_the_folder_itself_stamped() {
        let dir = tmp("ignored-holds");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let store = tmp("ignored-holds-store");
        fs::create_dir_all(dir.join("b2/other")).unwrap();
        fs::write(dir.join(".gitignore"), "b2/*\n!b2/keep/\n").unwrap();
        fs::write(dir.join("b2/other/o.rs"), "x\n").unwrap();
        let ask = || saved_ignored(&dir, &store);
        assert_eq!(ask(), ["b2", "b2/other"]);
        fs::create_dir_all(dir.join("b2/keep")).unwrap();
        fs::write(dir.join("b2/keep/k.rs"), "x\n").unwrap();
        assert_eq!(ask(), ["b2/other"]);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&store);
    }

    #[test]
    fn outside_a_repository_no_ignored_folders_are_asked_for_or_saved() {
        let dir = tmp("ignored-no-repo");
        let store = tmp("ignored-no-repo-store");
        fs::create_dir_all(dir.join("out")).unwrap();
        fs::write(dir.join(".gitignore"), "out/\n").unwrap();
        assert!(ignored_dirs_cached(&dir, Some(&store)).is_empty());
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&store);
    }

    #[test]
    fn the_index_leaves_out_what_git_ignores_also_a_folder_made_or_ignored_after_it_started() {
        let _turn = index_turn();
        let dir = tmp("index-gitignore");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return; // no git on this machine: nothing to check
        }
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join(".gitignore"), "gen/\n").unwrap();
        fs::write(dir.join("src/a.rs"), "needle\n").unwrap();
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        assert!(crate::index::snapshot(&canon).is_some(), "an index was built");
        let grep = || invoke(&dir, "grep", json!({"pattern": "needle"})).text;
        // A folder git ignores, made after the index started.
        fs::create_dir_all(dir.join("gen/deep")).unwrap();
        fs::write(dir.join("gen/deep/x.rs"), "needle\n").unwrap();
        let r = grep();
        assert!(r.contains("src/a.rs") && !r.contains("gen/deep/x.rs"), "{r}");
        // A folder that is searched until the ignore file is edited.
        fs::create_dir_all(dir.join("late")).unwrap();
        fs::write(dir.join("late/y.rs"), "needle\n").unwrap();
        assert!(grep().contains("late/y.rs"));
        fs::write(dir.join(".gitignore"), "gen/\nlate/\n").unwrap();
        let r = grep();
        assert!(r.contains("src/a.rs") && !r.contains("late/y.rs"), "{r}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The indexed `glob` and `grep` answer what a walk of the disk finds, after the changes the index
    /// has to read from names alone: a file called `vendor`, a short 8.3 name, a folder git ignores.
    #[test]
    fn indexed_glob_and_grep_equal_a_walk_after_changes_to_names_and_ignore_rules() {
        let _turn = index_turn();
        let dir = tmp("index-vs-walk");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return; // no git on this machine: nothing to check
        }
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join(".gitignore"), "gen/\n").unwrap();
        fs::write(dir.join("src/a.rs"), "needle\n").unwrap();
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        assert!(crate::index::snapshot(&canon).is_some(), "an index was built");
        let all = [
            "src/a.rs", "vendor", "src/dist", "gen/x.rs", "late/y.rs", "longfilename.txt", "lib/z.rs",
        ];
        fs::write(dir.join("vendor"), "needle\n").unwrap();
        fs::write(dir.join("src/dist"), "needle\n").unwrap();
        fs::create_dir_all(dir.join("gen")).unwrap();
        fs::write(dir.join("gen/x.rs"), "needle\n").unwrap();
        fs::create_dir_all(dir.join("late")).unwrap();
        fs::write(dir.join("late/y.rs"), "needle\n").unwrap();
        fs::write(dir.join("longfilename.txt"), "needle\n").unwrap();
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::write(dir.join("lib/z.rs"), "needle\n").unwrap();
        fs::write(dir.join(".gitignore"), "gen/\nlate/\n").unwrap();
        fs::remove_file(dir.join("src/a.rs")).unwrap();
        let short = dir.join("LONGFI~1.TXT");
        fs::remove_file(if short.exists() { short } else { dir.join("longfilename.txt") }).unwrap();

        let globbed = invoke(&dir, "glob", json!({"pattern": "**/*"})).text;
        let mut got: Vec<&str> = globbed.lines().filter(|l| all.contains(l)).collect();
        got.sort();
        let (parts, _, _) = walk_live(&canon, false, Vec::<String>::new, |v, p, _| {
            v.push(p.strip_prefix(&canon).unwrap().to_string_lossy().replace('\\', "/"));
        });
        let mut want: Vec<String> = parts.into_iter().flatten().filter(|r| !r.starts_with('.')).collect();
        want.sort();
        assert_eq!(got, want, "glob: {globbed}");
        let grepped = invoke(&dir, "grep", json!({"pattern": "needle"})).text;
        for f in all {
            assert_eq!(grepped.contains(&format!("{f}:")) || grepped.contains(&format!("{f}\n")), want.iter().any(|w| w == f), "{f} in grep: {grepped}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // ---- batch 4 / FS7 ----

    #[test]
    fn git_ignored_dirs_does_not_run_the_repos_fsmonitor_command() {
        let dir = tmp("fsmonitor");
        if !git_init(&dir) {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
        let marker = dir.join("MARKER.txt");
        let hook = format!("echo ran > \"{}\"", marker.to_string_lossy().replace('\\', "/"));
        git(&["config", "core.fsmonitor", &hook]);
        fs::write(dir.join("b.txt"), "x\n").unwrap();
        let _ = git_ignored_dirs(&dir);
        assert!(!marker.exists(), "the searched repo's core.fsmonitor command ran");
        let _ = fs::remove_dir_all(&dir);
    }
}
