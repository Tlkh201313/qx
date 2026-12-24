use super::*;

#[test]
fn path_lists_group_by_directory_without_losing_names() {
    assert!(is_pathlist("find . -name *.rs") && is_pathlist("git ls-files") && is_pathlist("rg --files src"));
    assert!(!is_pathlist("find . -exec rm {} ;") && !is_pathlist("rg fn src") && !is_pathlist("git status"));
    let mut raw: String = (0..20).map(|i| format!("src/mod/f{i}.rs\n")).collect();
    raw.push_str("src/a b.rs\nsrc/c,d.rs\ndocs\\x.md\ndocs\\y.md\nsrc/mod/\nsingle.rs/x\n");
    let (out, hidden) = paths(&raw, true).unwrap();
    assert!(out.starts_with("src/mod/{f0,f1,f2,"), "{out}");
    assert!(out.contains("f19}.rs\n"), "{out}");
    assert!(out.contains("\nsrc/a b.rs\nsrc/c,d.rs\n") && out.contains("docs\\{x.md,y.md}\n"));
    assert!(out.contains("single.rs/x") && out.contains("\nsrc/mod/\n") && hidden == 20);
    assert!(paths("a/b\nc/d\n", true).is_none() && paths(&"plain\n".repeat(20), true).is_none());
}

#[test]
fn paths_of_one_directory_share_one_line_even_when_subdirs_interleave() {
    let mut raw = String::new();
    for (d, names) in [("src", &["a.rs", "b.rs", "c.rs"][..]), ("src/sub", &["m.rs", "n.rs", "o.rs"][..]), ("src", &["d.rs", "e.rs"][..])] {
        for n in names {
            raw.push_str(&format!("{d}/{n}\n"));
        }
    }
    raw.push_str("x/1\nx/2\nx/3\nx/4\nx/5\nx/6\n");
    let (out, _) = paths(&raw, true).unwrap();
    assert!(out.starts_with("src/{a,b,c,d,e}.rs\nsrc/sub/{m,n,o}.rs\n"), "{out}");
    // Sorted output keeps its order: only consecutive paths of one directory share a line.
    let (out, _) = paths(&raw, false).unwrap();
    assert!(out.starts_with("src/{a,b,c}.rs\nsrc/sub/{m,n,o}.rs\nsrc/{d.rs,e.rs}\n"), "{out}");
    let d = digest("rg --files --sort modified", &raw, "", 0).unwrap();
    assert!(d.stdout.starts_with("src/{a,b,c}.rs\nsrc/sub/"), "{}", d.stdout);
}

#[test]
fn paths_do_not_factor_an_extension_that_is_missing_mixed_or_unsafe() {
    let mut raw = String::from("a/Makefile\na/x.rs\na/y.rs\nb/x.rs\nb/y.rs\nb/z.md\nc/.hidden\nc/.other\nc/{q}.rs\nc/r.rs\nc/s.rs\nd/p.rs\nd/q.rs\nd/r.rs\n");
    raw.push_str("e/a.b.rs\ne/c.rs\ne/d.rs\n");
    let (out, _) = paths(&raw, true).unwrap();
    assert!(out.contains("a/{Makefile,x.rs,y.rs}\n"), "{out}");
    assert!(out.contains("b/{x.rs,y.rs,z.md}\n"), "{out}");
    assert!(out.contains("c/.hidden\nc/.other\nc/{q}.rs\nc/r.rs\nc/s.rs\n"), "{out}");
    assert!(out.contains("d/{p,q,r}.rs\n") && out.contains("e/{a.b,c,d}.rs\n"), "{out}");
}

#[test]
fn paths_factor_a_shared_ending_that_starts_at_a_separator() {
    let mut raw: String = ["a-x1.md", "b-x1.md", "c-x1.md"].iter().map(|n| format!("notes/{n}\n")).collect();
    raw.push_str("t/a_test.rs\nt/b_test.rs\nt/c_test.rs\nv/a.rs\nv/ba.rs\nv/ca.rs\nw/x.y\nw/z.y\nw/.y\n");
    let (out, _) = paths(&raw, true).unwrap();
    assert!(out.contains("notes/{a,b,c}-x1.md\n") && out.contains("t/{a,b,c}_test.rs\n"), "{out}");
    // The ending starts at a separator and leaves every stem a name.
    assert!(out.contains("v/{a,ba,ca}.rs\n") && out.contains("w/{x.y,z.y,.y}\n"), "{out}");
}

#[test]
fn braces_in_a_directory_name_keep_paths_plain() {
    let raw: String = (0..14).map(|i| format!("a,b/f{i}.txt\n")).collect();
    let (out, _) = paths(&raw, true).unwrap();
    assert!(out.contains("a,b/f0.txt") && !out.contains('{'), "{out}");
}

#[test]
fn git_ls_files_groups_folders_even_with_root_files_between() {
    let mut raw = String::from(".gitignore\nCargo.toml\nREADME.md\n");
    raw.extend((0..4).map(|i| format!("docs/review/r{i}.md\n")));
    raw.extend((0..6).map(|i| format!("src/m{i}.rs\n")));
    let expect = ".gitignore\nCargo.toml\nREADME.md\ndocs/review/{r0,r1,r2,r3}.md\nsrc/{m0,m1,m2,m3,m4,m5}.rs\n";
    let d = digest("git ls-files", &raw, "", 0).expect("the path digest fires");
    assert_eq!((d.profile, d.stdout.as_str()), ("paths", expect));
    // Root names have no folder to share: they stay plain lines, never `{a,b}`.
    assert!(!d.stdout.starts_with('{') && !d.stdout.contains("\n{"), "{}", d.stdout);
    // Mostly plain names are still not a path list.
    assert!(paths(&format!("{}a/b\n", "plain\n".repeat(20)), true).is_none());
}

/// Every path a `paths` digest line stands for: `dir/{a,b}.rs` -> `dir/a.rs`, `dir/b.rs`.
fn expand_paths(out: &str) -> Vec<String> {
    let mut all = Vec::new();
    for l in out.lines() {
        match (l.find('{'), l.rfind('}')) {
            (Some(a), Some(b)) => all.extend(l[a + 1..b].split(',').map(|n| format!("{}{n}{}", &l[..a], &l[b + 1..]))),
            _ => all.push(l.to_string()),
        }
    }
    all.sort();
    all
}

/// A `find` listing of a TypeScript tree: root files beside 60 folders of 1-30 files, every third
/// folder with nested subfolders. About 1300 lines, like a real `find . -name '*.ts'`.
fn ts_tree(prefix: &str) -> String {
    let mut raw = String::new();
    for d in 0..60 {
        if d % 4 == 0 {
            raw.push_str(&format!("{prefix}root-file-{d}.ts\n"));
        }
        for n in 0..1 + (d * 7) % 30 {
            raw.push_str(&format!("{prefix}feature-area-{d}/module-{n}-handler.ts\n"));
        }
        if d % 3 == 0 {
            for s in 0..3 {
                for n in 0..8 {
                    raw.push_str(&format!("{prefix}feature-area-{d}/nested-{s}/part-{n}.ts\n"));
                }
            }
        }
    }
    raw
}

#[test]
fn a_long_find_listing_with_or_without_dot_slash_groups_by_directory_losslessly() {
    for prefix in ["./", ""] {
        let raw = ts_tree(prefix);
        assert!(raw.lines().count() > 1000, "{}", raw.lines().count());
        let d = digest("find . -name '*.ts'", &raw, "", 0).expect(prefix);
        assert_eq!(d.profile, "paths");
        assert!(!d.lossy() && !d.clipped, "{prefix}: a regrouped list loses nothing");
        assert!(d.stdout.len() * 2 < raw.len(), "{prefix}: {} of {} bytes\n{}", d.stdout.len(), raw.len(), d.stdout);
        let mut want: Vec<String> = raw.lines().map(str::to_string).collect();
        want.sort();
        assert_eq!(expand_paths(&d.stdout), want, "{prefix}: every path comes back from the groups");
        // One line per folder (plus the root files): the folder name is said once, not per file.
        assert!(d.stdout.lines().count() < 150, "{}", d.stdout);
        assert!(d.stdout.contains(&format!("{prefix}feature-area-21/{{module-0,module-1,")), "{}", d.stdout);
    }
}
