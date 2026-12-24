//! Searching the workspace: what `glob` and `grep` run on, over the modules here.

mod glob;
mod grep;
mod ignored;
mod scan;
mod walk;
#[cfg(test)]
mod testing;

use super::*;
use glob::*;
use grep::*;
use ignored::*;
use scan::*;
use walk::*;
pub(super) use glob::{filter_paths_by_include, glob};
pub(super) use grep::{Matcher, grep};
pub(crate) use ignored::{drop_ignored_cache, find_repo_top, git_ignores_dir};
pub(crate) use scan::content_forget;
pub(crate) use walk::{skip_dir_name, vcs_dir_name, walk_every_file, walk_files, walk_first, walk_live, walk_lost};
pub(super) use walk::fs_threads;

/// OneDrive-style files that exist only in the cloud: reading one downloads it.
fn cloud_placeholder(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
    md.file_attributes() & (0x1000 | 0x40000 | 0x400000) != 0
}

/// Pull a workspace into the OS file cache in the background the first time it is named, so the first
/// glob or grep over it is not a cold disk walk. Bounded in entries and bytes; never blocks a call.
#[cfg_attr(test, allow(dead_code))] // only the warm-up thread calls it, and tests do not start that
pub(crate) fn prime(dir: &Path) {
    // A drive root or the home folder is not a workspace: reading it would walk the whole disk.
    if crate::warmup::off() || dir.parent().is_none() || crate::resolve::home_dir().is_some_and(|h| h == dir) {
        return;
    }
    static SEEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= 8 || seen.iter().any(|d| d == dir) {
            return;
        }
        seen.push(dir.to_path_buf());
    }
    let dir = dir.to_path_buf();
    let _ = std::thread::Builder::new().name("qx-prime".into()).spawn(move || {
        crate::index::ensure(&dir);
        const MAX_ENTRIES: usize = 60_000;
        const MAX_BYTES: u64 = 64 << 20;
        const MAX_FILE: u64 = 256 << 10;
        let (mut entries, mut bytes) = (0usize, 0u64);
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                entries += 1;
                if entries > MAX_ENTRIES || bytes > MAX_BYTES {
                    return;
                }
                let Ok(ft) = e.file_type() else { continue };
                let name = e.file_name().to_string_lossy().into_owned();
                if ft.is_dir() {
                    if !is_vcs_dir(&name) && !skip_dir(&name, false) {
                        stack.push(e.path());
                    }
                } else if ft.is_file() {
                    if let Ok(md) = e.metadata() {
                        if md.len() <= MAX_FILE && !cloud_placeholder(&md) {
                            bytes += md.len();
                            let _ = fs::read(e.path());
                        }
                    }
                }
            }
        }
    });
}

// --------------------------------------------------------------------- glob

// --------------------------------------------------------------------- grep

// ------------------------------------------------------------------- walking

// --------------------------------------------------------------------- glob

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::search::testing::*;

    #[test]
    fn a_folder_inside_an_indexed_root_reuses_that_index() {
        let _turn = index_turn();
        let dir = tmp("index-sub");
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        fs::write(dir.join("src/deep/a.rs"), "fn a() {}\n").unwrap();
        fs::write(dir.join("node_modules/pkg/x.rs"), "fn x() {}\n").unwrap();
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        // Naming a sub-folder builds nothing new: its queries are answered from the root's index.
        crate::index::ensure(&canon.join("src"));
        let (_, prefix) = crate::index::snapshot(&canon.join("src")).expect("served by the root index");
        assert_eq!(prefix, "src");
        // A folder the root walk skipped is not in that index: it gets its own.
        crate::index::ensure(&canon.join("node_modules"));
        let (snap, prefix) = crate::index::snapshot(&canon.join("node_modules")).expect("own index");
        assert_eq!(prefix, "");
        assert!(snap.files.iter().any(|e| e.rel.ends_with("x.rs")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_workspace_index_follows_every_change_at_once() {
        let _turn = index_turn();
        let dir = tmp("index");
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        fs::write(dir.join("src/a.rs"), "fn alpha() {}\n").unwrap();
        fs::write(dir.join("src/deep/b.rs"), "fn beta() {}\n").unwrap();
        fs::write(dir.join("node_modules/pkg/x.rs"), "fn hidden() {}\n").unwrap();
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        assert!(crate::index::snapshot(&canon).is_some(), "an index was built");
        let glob = |p: &str| invoke(&dir, "glob", json!({"pattern": p})).text;
        let names = |p: &str| {
            let mut v: Vec<String> = glob(p).lines().filter(|l| !l.starts_with("[qx]")).map(String::from).collect();
            v.sort();
            v
        };
        assert_eq!(names("**/*.rs"), ["src/a.rs", "src/deep/b.rs"]);
        // New file, new directory with files, a copy, a rename, a delete: each visible on the next call.
        fs::write(dir.join("src/c.rs"), "fn gamma() {}\n").unwrap();
        assert_eq!(names("src/*.rs"), ["src/a.rs", "src/c.rs"]);
        fs::create_dir_all(dir.join("lib/inner")).unwrap();
        fs::write(dir.join("lib/inner/d.rs"), "fn delta() {}\n").unwrap();
        assert_eq!(names("lib/**/*.rs"), ["lib/inner/d.rs"]);
        fs::rename(dir.join("src/deep"), dir.join("moved")).unwrap();
        assert_eq!(names("**/*.rs"), ["lib/inner/d.rs", "moved/b.rs", "src/a.rs", "src/c.rs"]);
        fs::remove_file(dir.join("src/a.rs")).unwrap();
        fs::remove_dir_all(dir.join("lib")).unwrap();
        assert_eq!(names("**/*.rs"), ["moved/b.rs", "src/c.rs"]);
        // A generated directory stays out, and an empty reply says so.
        assert!(glob("**/*.nothing").contains("node_modules"), "{}", glob("**/*.nothing"));
        assert!(!glob("**/*.rs").contains("node_modules/pkg"));
        // Grep reads what the files hold now, including a rewrite of a file it has already searched.
        let g = |pat: &str| invoke(&dir, "grep", json!({"pattern": pat})).text;
        assert!(g("gamma").contains("src/c.rs"), "{}", g("gamma"));
        fs::write(dir.join("src/c.rs"), "fn omega() {}\n").unwrap();
        assert!(g("gamma").contains("No matches"), "{}", g("gamma"));
        assert!(g("omega").contains("src/c.rs"), "{}", g("omega"));
        // A search that names the generated directory goes to the disk, not the index.
        assert!(invoke(&dir, "glob", json!({"pattern": "node_modules/**/*.rs"})).text.contains("node_modules/pkg/x.rs"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_index_equals_a_fresh_walk_after_random_changes() {
        let _turn = index_turn();
        let dir = tmp("index-stress");
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut dirs: Vec<PathBuf> = vec![dir.clone()];
        for step in 0..400 {
            let d = dirs[next(dirs.len() as u64) as usize].clone();
            match next(6) {
                0 | 1 => {
                    let _ = fs::write(d.join(format!("f{}.rs", next(40))), format!("x{step}"));
                }
                2 => {
                    let n = d.join(format!("d{}", next(12)));
                    if fs::create_dir_all(&n).is_ok() {
                        dirs.push(n);
                    }
                }
                3 => {
                    let _ = fs::remove_file(d.join(format!("f{}.rs", next(40))));
                }
                4 => {
                    if dirs.len() > 1 {
                        let i = 1 + next(dirs.len() as u64 - 1) as usize;
                        let gone = dirs.remove(i);
                        let _ = fs::remove_dir_all(&gone);
                        dirs.retain(|p| !p.starts_with(&gone));
                    }
                }
                _ => {
                    if dirs.len() > 2 {
                        let i = 1 + next(dirs.len() as u64 - 1) as usize;
                        let from = dirs[i].clone();
                        let to = dir.join(format!("m{step}"));
                        if fs::rename(&from, &to).is_ok() {
                            dirs.retain(|p| !p.starts_with(&from));
                            dirs.push(to);
                        }
                    }
                }
            }
            if step % 40 == 39 {
                let mut want: Vec<String> = Vec::new();
                let (parts, _, _) = walk_live(&canon, false, Vec::<String>::new, |v, p, _| {
                    v.push(p.strip_prefix(&canon).unwrap().to_string_lossy().replace('\\', "/"));
                });
                for p in parts {
                    want.extend(p);
                }
                want.sort();
                // None is a correct answer (the walk serves): a watcher overflow can mark the index
                // broken. Rebuild and compare that.
                let (snap, _) = crate::index::snapshot(&canon)
                    .or_else(|| {
                        crate::index::ensure(&canon);
                        crate::index::snapshot(&canon)
                    })
                    .expect("index answers after a rebuild");
                let got: Vec<String> = snap.files.iter().map(|e| e.rel.clone()).collect();
                assert_eq!(got, want, "after step {step}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_named_like_a_generated_folder_is_indexed_and_its_deletion_follows() {
        let _turn = index_turn();
        let dir = tmp("index-vendor-file");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "").unwrap();
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        let rels = || -> Vec<String> {
            let (snap, _) = crate::index::snapshot(&canon).expect("index stays valid");
            snap.files.iter().map(|e| e.rel.clone()).collect()
        };
        fs::write(dir.join("vendor"), "x").unwrap();
        fs::write(dir.join("src/dist"), "x").unwrap();
        assert_eq!(rels(), ["src/a.rs", "src/dist", "vendor"]);
        fs::remove_file(dir.join("vendor")).unwrap();
        assert_eq!(rels(), ["src/a.rs", "src/dist"]);
        // A folder of that name is still left out, with what it holds.
        fs::create_dir_all(dir.join("vendor")).unwrap();
        fs::write(dir.join("vendor/x.rs"), "").unwrap();
        assert_eq!(rels(), ["src/a.rs", "src/dist"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_by_a_short_8_3_name_does_not_leave_the_file_in_the_index() {
        let _turn = index_turn();
        let dir = tmp("index-short");
        fs::write(dir.join("a.rs"), "").unwrap();
        fs::write(dir.join("longfilename.txt"), "").unwrap();
        let short = dir.join("LONGFI~1.TXT");
        if !short.exists() {
            let _ = fs::remove_dir_all(&dir);
            return; // 8.3 names are off on this volume: nothing to check
        }
        crate::index::ensure(&dir);
        let canon = fs::canonicalize(&dir).unwrap();
        assert!(crate::index::snapshot(&canon).is_some(), "an index was built");
        fs::remove_file(&short).unwrap();
        // The kernel reports the short name, which names no entry: the index is dropped, not left wrong.
        let r = invoke(&dir, "glob", json!({"pattern": "**/*.txt"}));
        assert!(!r.text.contains("longfilename"), "{}", r.text);
        crate::index::ensure(&dir);
        let (snap, _) = crate::index::snapshot(&canon).expect("rebuilt");
        let rels: Vec<&str> = snap.files.iter().map(|e| e.rel.as_str()).collect();
        assert_eq!(rels, ["a.rs"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The server builds the index on one worker thread and re-arms and reads it from others, each gone
    /// a moment later. A watch tied to its issuing thread dies with it (error 995) and the index is
    /// then rebuilt on every call: this is what made globs and greps slow for real sessions.
    #[test]
    fn the_index_outlives_the_threads_that_built_and_read_it() {
        let _turn = index_turn();
        let dir = tmp("index-threads");
        fs::write(dir.join("a.rs"), "x").unwrap();
        let canon = fs::canonicalize(&dir).unwrap();
        let d = dir.clone();
        std::thread::spawn(move || crate::index::ensure(&d)).join().unwrap();
        for round in 0..6 {
            fs::write(dir.join(format!("n{round}.rs")), "y").unwrap();
            let c = canon.clone();
            let got = std::thread::spawn(move || {
                crate::index::snapshot(&c).map(|(s, _)| s.files.iter().map(|e| e.rel.clone()).collect::<Vec<_>>())
            })
            .join()
            .unwrap()
            .expect("index still valid after the threads that used it exited");
            assert!(got.contains(&format!("n{round}.rs")) && got.contains(&"a.rs".to_string()), "round {round}: {got:?}");
            assert_eq!(got.len(), round + 2, "round {round}: {got:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
