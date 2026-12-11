//! "Did you mean": the existing paths closest to one that does not exist.

use std::path::{Path, PathBuf};

pub fn suggest(cwd: &Path, missing: &str, max: usize) -> Vec<String> {
    find(cwd, missing, max, crate::resolve::home_dir().as_deref())
}

fn find(_cwd: &Path, _missing: &str, _max: usize, _home: Option<&Path>) -> Vec<String> {
    Vec::new()
}

pub fn notes(_label: &str, _cwd: Option<&Path>, _code: i32, _outputs: &[&str]) -> String {
    String::new()
}

enum Found<'a> {
    Path(&'a str),
    Unnamed,
}

fn not_found_in(_line: &str) -> Option<Found<'_>> {
    None
}

fn within(_a: &[u8], _b: &[u8], _k: usize, _rows: &mut Vec<u16>) -> Option<usize> {
    None
}

#[allow(dead_code)]
fn unused(_p: PathBuf) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!("qx-near-{}-{}-{tag}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }

    /// A small project whose top holds a `.git`, so a search covers all of it.
    fn tree(tag: &str) -> PathBuf {
        let d = tmp(tag);
        for f in [
            "src/main.rs",
            "src/fsops/read.rs",
            "src/fsops/write.rs",
            "src/util/helper.rs",
            "other/deep/helper.rs",
            "docs/guide.md",
            "README.md",
            ".git/HEAD",
        ] {
            touch(&d, f);
        }
        d
    }

    fn sug(d: &Path, missing: &str) -> Vec<String> {
        find(d, missing, 3, None)
    }

    fn slash(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn a_typo_in_a_file_name_finds_the_file() {
        let d = tree("typo");
        assert_eq!(sug(&d, "src/fsops/raed.rs"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "src/fsops/read.rss"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn the_same_name_with_another_extension_finds_the_file() {
        let d = tree("ext");
        assert_eq!(sug(&d, "src/fsops/read.markdown"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "README"), ["README.md"]);
    }

    #[test]
    fn a_missing_or_extra_folder_level_finds_the_file() {
        let d = tree("levels");
        assert_eq!(sug(&d, "src/read.rs"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "src/fsops/old/read.rs"), ["src/fsops/read.rs"]);
        assert_eq!(sug(&d, "read.rs"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_typo_in_a_folder_name_finds_the_folder_and_the_file_in_it() {
        let d = tree("dirtypo");
        assert_eq!(sug(&d, "src/fsop"), ["src/fsops"]);
        assert_eq!(sug(&d, "src/fsop/read.rs"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn wrong_separators_and_case_still_find_the_file() {
        let d = tree("sepcase");
        assert_eq!(sug(&d, r"src\fsops\Raed.RS"), ["src/fsops/read.rs"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_git_bash_drive_path_is_read_as_the_windows_path() {
        let d = tree("gitbash");
        let s = slash(&d);
        let (drive, rest) = s.split_once(':').expect("a drive path");
        let bash = format!("/{}{}/src/fsops/raed.rs", drive.to_ascii_lowercase(), rest);
        assert_eq!(sug(&d, &bash), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_home_path_is_read_from_the_home_folder() {
        let home = tmp("home");
        touch(&home, "proj/src/fsops/read.rs");
        touch(&home, "proj/.git/HEAD");
        let elsewhere = tmp("home-cwd");
        assert_eq!(find(&elsewhere, "~/proj/src/fsops/raed.rs", 3, Some(&home)), [slash(&home.join("proj/src/fsops/read.rs"))]);
    }

    #[test]
    fn a_home_folder_itself_is_never_walked() {
        let home = tmp("home-bare");
        touch(&home, "AppData/junk.bin");
        let cwd = tmp("home-bare-cwd");
        touch(&cwd, "notes.txt");
        // `~/notes.txt` is missing and its nearest folder is home: the search falls back to the cwd, not the whole home.
        assert_eq!(find(&cwd, "~/notes.txt", 3, Some(&home)), ["notes.txt"]);
        assert!(find(&cwd, "~/junk.bin", 3, Some(&home)).is_empty());
    }

    #[test]
    fn an_existing_path_gets_nothing() {
        let d = tree("exists");
        assert!(sug(&d, "src/main.rs").is_empty());
        assert!(sug(&d, "src/fsops").is_empty());
        assert!(sug(&d, "./src/../src/main.rs").is_empty());
    }

    #[test]
    fn an_unrelated_path_gets_nothing() {
        let d = tree("unrelated");
        assert!(sug(&d, "zzz/qqqq.xyz").is_empty());
        assert!(sug(&d, "src/fsops/x.rs").is_empty());
        assert!(sug(&d, "build/output.bin").is_empty());
    }

    #[test]
    fn same_name_matches_come_nearest_folder_first_and_max_cuts_the_list() {
        let d = tree("nearest");
        assert_eq!(sug(&d, "src/fsops/helper.rs"), ["src/util/helper.rs", "other/deep/helper.rs"]);
        assert_eq!(find(&d, "src/fsops/helper.rs", 1, None), ["src/util/helper.rs"]);
        assert!(find(&d, "src/fsops/helper.rs", 0, None).is_empty());
    }

    #[test]
    fn paths_are_relative_to_the_cwd_when_inside_it_and_absolute_otherwise() {
        let d = tree("relcwd");
        assert_eq!(find(&d.join("src"), "fsops/raed.rs", 3, None), ["fsops/read.rs"]);
        assert_eq!(find(&d.join("src/fsops"), "../util/helpr.rs", 3, None), [slash(&d.join("src/util/helper.rs"))]);
    }

    #[test]
    fn without_a_git_top_the_search_stays_below_the_nearest_existing_folder() {
        let d = tmp("nogit");
        touch(&d, "src/fsops/read.rs");
        touch(&d, "docs/read.rs");
        assert_eq!(sug(&d, "src/read.rs"), ["src/fsops/read.rs"]);
    }

    #[test]
    fn a_folder_git_ignores_is_not_suggested() {
        let d = tmp("ignored");
        if !std::process::Command::new("git").arg("init").arg("-q").arg(&d).output().is_ok_and(|o| o.status.success()) {
            return; // no git on this machine: nothing to check
        }
        fs::write(d.join(".gitignore"), "ignored/\n").unwrap();
        touch(&d, "ignored/read.rs");
        touch(&d, "src/fsops/read.rs");
        assert_eq!(sug(&d, "read.rs"), ["src/fsops/read.rs"]);
    }

    fn full(a: &[u8], b: &[u8]) -> usize {
        let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for (i, row) in d.iter_mut().enumerate() {
            row[0] = i;
        }
        for j in 0..=b.len() {
            d[0][j] = j;
        }
        for i in 1..=a.len() {
            for j in 1..=b.len() {
                let same = a[i - 1].eq_ignore_ascii_case(&b[j - 1]);
                d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(!same));
                if i > 1 && j > 1 && a[i - 1].eq_ignore_ascii_case(&b[j - 2]) && a[i - 2].eq_ignore_ascii_case(&b[j - 1]) {
                    d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
                }
            }
        }
        d[a.len()][b.len()]
    }

    #[test]
    fn the_bounded_distance_agrees_with_the_full_one() {
        let mut seed = 7u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as usize
        };
        let alphabet = b"abAB/.";
        let mut rows = Vec::new();
        let mut hits = 0;
        for _ in 0..5000 {
            let (n, m, k) = (next() % 9, next() % 9, next() % 5);
            let a: Vec<u8> = (0..n).map(|_| alphabet[next() % alphabet.len()]).collect();
            let b: Vec<u8> = (0..m).map(|_| alphabet[next() % alphabet.len()]).collect();
            let want = Some(full(&a, &b)).filter(|d| *d <= k);
            hits += usize::from(want.is_some());
            assert_eq!(within(&a, &b, k, &mut rows), want, "{a:?} {b:?} k={k}");
        }
        assert!(hits > 500, "the sample must hold many near pairs, got {hits}");
    }

    #[test]
    fn a_swap_of_two_neighbours_costs_one_edit() {
        let mut rows = Vec::new();
        assert_eq!(within(b"raed.rs", b"read.rs", 1, &mut rows), Some(1));
        assert_eq!(within(b"READ.rs", b"read.RS", 0, &mut rows), Some(0));
        assert_eq!(within(b"abc", b"xyz", 2, &mut rows), None);
    }

    #[test]
    fn each_not_found_message_names_its_path() {
        let named = [
            ("cat: src/raed.rs: No such file or directory", "src/raed.rs"),
            ("bash: line 1: ./run.sh: No such file or directory", "./run.sh"),
            ("ls: cannot access 'src/my file.rs': No such file or directory", "src/my file.rs"),
            ("tail: cannot open 'x.log' for reading: No such file or directory", "x.log"),
            ("find: 'gone': No such file or directory", "gone"),
            ("sed: can't read nofile.txt: No such file or directory", "nofile.txt"),
            (r"python: can't open file 'C:\work\tool.py': [Errno 2] No such file or directory", r"C:\work\tool.py"),
            ("FileNotFoundError: [Errno 2] No such file or directory: 'data/in.csv'", "data/in.csv"),
            (r"Get-Content : Cannot find path 'C:\work\a.txt' because it does not exist.", r"C:\work\a.txt"),
            (r"Get-Content : Could not find a part of the path 'C:\work\a\b.txt'.", r"C:\work\a\b.txt"),
            ("fatal: pathspec 'src/raed.rs' did not match any files", "src/raed.rs"),
            ("error: pathspec 'x.rs' did not match any file(s) known to git", "x.rs"),
            ("error: could not read 'a/b.txt': No such file or directory", "a/b.txt"),
            (r"Error: ENOENT: no such file or directory, open 'C:\p\x.js'", r"C:\p\x.js"),
        ];
        for (line, path) in named {
            match not_found_in(line) {
                Some(Found::Path(p)) => assert_eq!(p, path, "{line}"),
                _ => panic!("no path found in: {line}"),
            }
        }
        for line in [
            "The system cannot find the path specified.",
            "The system cannot find the file specified.",
            "Error: failed to read config: No such file or directory (os error 2)",
            "No such file or directory",
        ] {
            assert!(matches!(not_found_in(line), Some(Found::Unnamed)), "{line}");
        }
        for line in ["", "test result: FAILED. 1 passed; 1 failed", "cat: x: Permission denied", "warning: LF will be replaced by CRLF in a.rs"] {
            assert!(not_found_in(line).is_none(), "{line}");
        }
    }

    fn small() -> PathBuf {
        let d = tmp("notes");
        for f in ["src/read.rs", "src/write.rs", "src/main.rs", "README.md"] {
            touch(&d, f);
        }
        d
    }

    const CAT: &str = "cat: src/raed.rs: No such file or directory\n";
    const CAT_NOTE: &str = "[qx] src/raed.rs not found; did you mean: src/read.rs\n";

    #[test]
    fn a_failed_command_gets_one_line_per_missing_path() {
        let d = small();
        assert_eq!(notes("cat src/raed.rs", Some(&d), 1, &[CAT]), CAT_NOTE);
        // Either stream may hold the message.
        assert_eq!(notes("cat src/raed.rs", Some(&d), 1, &["", CAT]), CAT_NOTE);
    }

    #[test]
    fn a_leading_cd_moves_the_search_folder() {
        let d = small();
        let elsewhere = tmp("notes-elsewhere");
        let dir = d.display();
        assert_eq!(notes(&format!("cd \"{dir}\" && cat src/raed.rs"), Some(&elsewhere), 1, &[CAT]), CAT_NOTE);
        assert_eq!(notes(&format!("cd \"{dir}\"; cat src/raed.rs"), Some(&elsewhere), 1, &[CAT]), CAT_NOTE);
        // A relative folder is read against the cwd; one that does not exist changes nothing.
        let parent = d.parent().unwrap();
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(notes(&format!("cd {name} && cat src/raed.rs"), Some(parent), 1, &[CAT]), CAT_NOTE);
        assert_eq!(notes("cd nowhere && cat src/raed.rs", Some(&d), 1, &[CAT]), CAT_NOTE);
    }

    #[test]
    fn a_passing_command_or_one_without_a_message_gets_nothing() {
        let d = small();
        assert_eq!(notes("cat src/raed.rs", Some(&d), 0, &[CAT]), "");
        assert_eq!(notes("cargo build", Some(&d), 101, &["error[E0308]: mismatched types\n"]), "");
    }

    #[test]
    fn a_message_for_a_path_that_exists_gets_nothing() {
        let d = small();
        assert_eq!(notes("cat src/read.rs", Some(&d), 1, &["cat: src/read.rs: No such file or directory\n"]), "");
    }

    #[test]
    fn a_path_with_nothing_near_it_gets_nothing() {
        let d = small();
        assert_eq!(notes("cat zzz/qqqq.xyz", Some(&d), 1, &["cat: zzz/qqqq.xyz: No such file or directory\n"]), "");
    }

    #[test]
    fn at_most_two_paths_get_a_line() {
        let d = small();
        let out = "cat: src/raed.rs: No such file or directory\ncat: src/wirte.rs: No such file or directory\ncat: src/mian.rs: No such file or directory\n";
        let got = notes("cat src/raed.rs src/wirte.rs src/mian.rs", Some(&d), 1, &[out]);
        assert_eq!(
            got,
            "[qx] src/raed.rs not found; did you mean: src/read.rs\n[qx] src/wirte.rs not found; did you mean: src/write.rs\n"
        );
    }

    #[test]
    fn a_message_without_a_path_uses_the_paths_in_the_command() {
        let d = small();
        let msg = "The system cannot find the file specified.\n";
        let got = notes(r"type README.md src\raed.rs --flag", Some(&d), 1, &[msg]);
        assert_eq!(got, "[qx] src\\raed.rs not found; did you mean: src/read.rs\n");
        assert_eq!(notes("type README.md", Some(&d), 1, &[msg]), "");
    }
}
