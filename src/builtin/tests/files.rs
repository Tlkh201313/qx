use super::*;

#[test]
fn only_cp_stamps_a_copy_with_the_current_time() {
    let d = scratch("mtime");
    fs::write(d.join("a"), "x").unwrap();
    let old = SystemTime::now() - Duration::from_secs(86_400);
    fs::OpenOptions::new().write(true).open(d.join("a")).unwrap().set_modified(old).unwrap();
    let time = |f: &str| fs::metadata(d.join(f)).unwrap().modified().unwrap();
    assert_eq!(run("cp", &["a", "cp"], &d).unwrap().code, 0);
    assert!(time("cp").duration_since(old).unwrap() > Duration::from_secs(82_800), "cp kept the source time");
    // cmd's `copy`, Copy-Item and a move to another drive keep the file's own time.
    assert_eq!(run("copy", &["a", "copy"], &d).unwrap().code, 0);
    assert_eq!(run("copy-item", &["a", "item"], &d).unwrap().code, 0);
    move_across(&d.join("a"), &d.join("moved")).unwrap();
    for f in ["copy", "item", "moved"] {
        assert_eq!(time(f), time("a"), "{f}");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn cp_and_mv_refuse_to_nest_a_dir_in_itself() {
    let root = std::env::temp_dir().join(format!("qx-nest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("d/sub")).unwrap();
    fs::write(root.join("d/f.txt"), "x").unwrap();
    let d = root.join("d");
    let s = |p: PathBuf| p.to_string_lossy().into_owned();

    assert!(into_self(&d, &d.join("sub"), false));
    assert!(into_self(&d, &d.join("sub/new"), false));
    assert!(into_self(&d, &d, false));
    assert!(!into_self(&d, &d, true));
    assert!(!into_self(&d, &root.join("d2"), false));
    assert!(!into_self(&root.join("missing"), &d, false));

    let out = cmd_cp(&["-r".into(), s(d.clone()), s(d.join("sub"))], None, true).unwrap();
    assert_eq!(out.code, 1);
    assert!(!d.join("sub/d").exists());
    let out = cmd_mv(&[s(d.clone()), s(d.join("sub"))], None).unwrap();
    assert_eq!(out.code, 1);
    assert!(d.join("f.txt").exists() && !d.join("sub/d").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn mkdir_cp_mv_rm_roundtrip() {
    let d = tmp("mut");
    let mk = vec!["-p".to_string(), "a/b".to_string()];
    assert_eq!(cmd_mkdir(&mk, Some(&d)).unwrap().code, 0);

    fs::write(d.join("a/b/x.txt"), "x").unwrap();
    let cp = vec!["-r".to_string(), "a/b".to_string(), "c".to_string()];
    assert_eq!(cmd_cp(&cp, Some(&d), true).unwrap().code, 0);
    assert!(d.join("c/x.txt").exists());

    let mv = vec!["c".to_string(), "moved".to_string()];
    assert_eq!(cmd_mv(&mv, Some(&d)).unwrap().code, 0);
    assert!(d.join("moved/x.txt").exists());

    let rm = vec!["-rf".to_string(), "a".to_string(), "moved".to_string()];
    assert_eq!(cmd_rm(&rm, Some(&d), false).unwrap().code, 0);
    assert!(!d.join("a").exists());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mkdir_of_an_existing_folder_fails_with_a_backslash_path_too() {
    let d = tmp("mkdir-exists");
    fs::create_dir_all(d.join("sub")).unwrap();
    for p in ["sub", r".\sub"] {
        let r = cmd_mkdir(&[p.to_string()], Some(&d)).unwrap();
        assert_eq!(r.code, 1, "{p}: {}", r.stderr);
    }
    // A new nested path with a backslash: cmd's mkdir makes the parents and GNU's refuses, so the real one decides.
    assert!(cmd_mkdir(&[r"p\q".to_string()], Some(&d)).is_none());
    assert!(!d.join("p").exists());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn rm_refuses_dangerous_paths() {
    let d = tmp("danger");
    assert!(dangerous(Path::new("C:\\"), None));
    assert!(dangerous(Path::new("."), None));
    assert!(!dangerous(&d, None));
    // the directory the call runs in, which is not the process cwd
    assert!(dangerous(&d, Some(&d)));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn a_move_across_volumes_never_merges_into_or_half_fills_a_target() {
    let root = tmp("mvacross");
    let (src, dst) = (root.join("src"), root.join("dst"));
    fs::create_dir_all(src.join("a")).unwrap();
    fs::write(src.join("a").join("f.txt"), "new").unwrap();
    // A non-empty target directory: GNU mv refuses; nothing may be overwritten.
    fs::create_dir_all(dst.join("a")).unwrap();
    fs::write(dst.join("a").join("f.txt"), "old").unwrap();
    fs::write(dst.join("a").join("g.txt"), "keep").unwrap();
    assert!(move_across(&src.join("a"), &dst.join("a")).is_err());
    assert_eq!(fs::read_to_string(dst.join("a").join("f.txt")).unwrap(), "old");
    assert!(fs::read_dir(&dst).unwrap().count() == 1, "no temp left behind");
    // An empty target directory is replaced, as GNU mv does.
    fs::remove_dir_all(dst.join("a")).unwrap();
    fs::create_dir(dst.join("a")).unwrap();
    move_across(&src.join("a"), &dst.join("a")).unwrap();
    assert_eq!(fs::read_to_string(dst.join("a").join("f.txt")).unwrap(), "new");
    // A directory never replaces a file, and a file never replaces a directory.
    fs::write(dst.join("file"), "x").unwrap();
    assert!(move_across(&src.join("a"), &dst.join("file")).is_err());
    assert!(move_across(&src.join("a").join("f.txt"), &dst.join("a")).is_err());
    // A file replaces a file.
    fs::write(src.join("one.txt"), "1").unwrap();
    move_across(&src.join("one.txt"), &dst.join("file")).unwrap();
    assert_eq!(fs::read_to_string(dst.join("file")).unwrap(), "1");
    assert!(fs::read_dir(&dst).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("qx-mv")));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rm_refuses_the_call_cwd_and_dot_operands() {
    let root = tmp("rmcwd");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("f"), "x").unwrap();
    fs::write(sub.join("g"), "x").unwrap();
    let sep = std::path::MAIN_SEPARATOR;
    for operand in [
        ".".to_string(),
        format!("{}{sep}.", sub.display()),
        sub.to_string_lossy().into_owned(),
        "..".to_string(),
        // A trailing separator is still `.`/`..` (a failure here only deletes this temp tree).
        "../".to_string(),
        "..\\".to_string(),
        "./".to_string(),
    ] {
        let out = cmd_rm(&["-rf".into(), operand.clone()], Some(&sub), false).unwrap();
        assert_eq!(out.code, 1, "{operand}: {}", out.stderr);
        assert!(root.join("f").exists() && sub.join("g").exists(), "{operand} removed files");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cp_r_dot_merges_the_contents_into_an_existing_dir() {
    let d = scratch("cpdot");
    fs::create_dir_all(d.join("src")).unwrap();
    fs::create_dir_all(d.join("dst")).unwrap();
    fs::write(d.join("src").join("a.txt"), "a").unwrap();
    let out = run("cp", &["-r", "src/.", "dst"], &d).unwrap();
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(d.join("dst").join("a.txt").exists(), "contents not merged");
    assert!(!d.join("dst").join("src").exists(), "nested one level too deep");
    // a plain directory operand still nests under the destination
    let out = run("cp", &["-r", "src", "dst"], &d).unwrap();
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(d.join("dst").join("src").join("a.txt").exists());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn rm_double_dash_ends_options() {
    let d = scratch("rm-dashdash");
    fs::create_dir_all(d.join("victim")).unwrap();
    fs::write(d.join("victim/keep.txt"), "x").unwrap();
    let o = run("rm", &["--", "-r", "victim"], &d).unwrap();
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert!(d.join("victim/keep.txt").is_file());
    fs::write(d.join("-r"), "x").unwrap();
    assert_eq!(run("rm", &["--", "-r"], &d).unwrap().code, 0);
    assert!(!d.join("-r").exists());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mkdir_touch_and_cp_match_the_tools_they_stand_in_for() {
    let d = scratch("mkdir-touch-cp");
    // cmd's mkdir makes the parents of a `\` path and GNU's does not: the real one decides.
    assert!(run("mkdir", &[r"p\q\r"], &d).is_none());
    assert_eq!(run("mkdir", &["-p", "p/q/r"], &d).unwrap().code, 0);
    assert!(d.join("p/q/r").is_dir());
    assert_eq!(run("mkdir", &["x/y"], &d).unwrap().code, 1); // GNU without -p does not
    assert!(run("touch", &["p"], &d).is_none()); // a folder goes to the real touch
    fs::write(d.join("f1"), "x").unwrap();
    let o = run("cp", &["-r", "p", "f1"], &d).unwrap();
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("cannot overwrite non-directory"), "{}", o.stderr);
    assert_eq!(fs::read_to_string(d.join("f1")).unwrap(), "x");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn missing_targets_are_errors_not_invented() {
    let d = scratch("missing");
    fs::write(d.join("f.txt"), "x").unwrap();
    let ls = run("ls", &["-R", "nope"], &d).unwrap();
    assert_eq!(ls.code, 1, "{}", ls.stderr);
    let cp = run("cp", &["f.txt", "nodir/x"], &d).unwrap();
    assert_eq!(cp.code, 1);
    assert!(!d.join("nodir").exists());
    fs::create_dir_all(d.join("t")).unwrap();
    assert_eq!(run("cp", &["f.txt", "t"], &d).unwrap().code, 0);
    assert!(d.join("t/f.txt").is_file());
    assert_eq!(run("cp", &["-r", "t", "t2"], &d).unwrap().code, 0);
    assert!(d.join("t2/f.txt").is_file());
    assert_eq!(run("cp", &["-r", "t", "no/t3"], &d).unwrap().code, 1);
}

#[test]
fn rm_f_removes_a_dangling_link_and_cp_r_leaves_linked_trees_alone() {
    let d = scratch("links");
    fs::create_dir_all(d.join("tree/sub")).unwrap();
    fs::write(d.join("target.txt"), "x").unwrap();
    use std::os::windows::fs::symlink_file;
    if symlink_file(d.join("target.txt"), d.join("link.txt")).is_ok() {
        fs::remove_file(d.join("target.txt")).unwrap();
        assert_eq!(run("rm", &["-f", "link.txt"], &d).unwrap().code, 0);
        assert!(fs::symlink_metadata(d.join("link.txt")).is_err());
    }
    assert!(!has_link(&d.join("tree"), 0));
    // A file link is copied as a link by GNU `cp -r` and listed as one by `ls -l`; the builtins
    // would show or copy its target, so both leave it to the real tool.
    fs::create_dir_all(d.join("ftree")).unwrap();
    fs::write(d.join("ftree/real.txt"), "x").unwrap();
    if std::os::windows::fs::symlink_file(d.join("ftree/real.txt"), d.join("ftree/link.txt")).is_ok() {
        assert!(has_link(&d.join("ftree"), 0));
        assert!(run("cp", &["-r", "ftree", "ftree2"], &d).is_none());
        assert!(!d.join("ftree2").exists());
        assert!(run("ls", &["-l", "ftree"], &d).is_none());
        assert!(run("ls", &["-l", "ftree/link.txt"], &d).is_none());
        assert!(run("ls", &["ftree"], &d).is_some());
    }
    if std::os::windows::fs::symlink_dir(d.join("tree/sub"), d.join("tree/jump")).is_ok() {
        assert!(has_link(&d.join("tree"), 0));
        assert!(run("cp", &["-r", "tree", "tree2"], &d).is_none());
    }
}

#[test]
fn mv_changes_only_the_case_of_a_folder_or_a_junction() {
    let d = scratch("mv-dircase");
    let names = || fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
    fs::create_dir(d.join("sub")).unwrap();
    fs::create_dir(d.join("fold")).unwrap();
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J", "dl", "sub"]).current_dir(&d).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    for (from, to) in [("dl", "DL"), ("fold", "Fold")] {
        let o = run("mv", &[from, to], &d).unwrap();
        assert!(o.code == 0 && names().iter().any(|n| n == to), "{from} {to}: {} {} {:?}", o.code, o.stderr, names());
    }
    // Written as a folder, it is a move into what the link points to, as with GNU's mv.
    let o = run("mv", &["DL", "dl/"], &d).unwrap();
    assert!(o.code == 0 && d.join("sub/DL").symlink_metadata().is_ok(), "{} {} {:?}", o.code, o.stderr, names());
    // `mv * j`: the link goes into its own target, and the files after it do not become a file `j`, one over the other.
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J", "j", "sub"]).current_dir(&d).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    for f in ["a", "y", "z"] {
        fs::write(d.join(f), f).unwrap();
    }
    let o = run("mv", &["a", "j", "y", "z", "j"], &d).unwrap();
    let left = |f: &str| [d.join(f), d.join("sub").join(f)].iter().any(|p| fs::read_to_string(p).is_ok_and(|t| t == f));
    assert!(o.code == 1 && ["a", "y", "z"].into_iter().all(left), "{} {} {:?}", o.code, o.stderr, names());
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mv_of_two_files_with_one_name_keeps_both() {
    let d = scratch("mv-twins");
    for f in ["x/a", "y/A"] {
        fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
        fs::write(d.join(f), f).unwrap();
    }
    fs::create_dir(d.join("out")).unwrap();
    let o = run("mv", &["x/a", "y/A", "out"], &d).unwrap();
    assert!(o.code == 1 && o.stderr.contains("will not overwrite just-created"), "{} {}", o.code, o.stderr);
    assert_eq!(fs::read_to_string(d.join("out/a")).unwrap(), "x/a");
    assert_eq!(fs::read_to_string(d.join("y/A")).unwrap(), "y/A");
    // An empty folder that was just moved there holds nothing to lose.
    fs::create_dir(d.join("x/d")).unwrap();
    fs::create_dir(d.join("y/d")).unwrap();
    fs::write(d.join("y/d/f"), "f").unwrap();
    let o = run("mv", &["x/d", "y/d", "out"], &d).unwrap();
    assert!(!o.stderr.contains("just-created") && (d.join("out/d/f").is_file() || d.join("y/d/f").is_file()), "{}", o.stderr);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn a_file_number_of_zero_is_no_file_id() {
    let mut info = [0u32; 13];
    info[7] = 7;
    assert_eq!(id_of(&info), None);
    info[12] = 5;
    assert_eq!(id_of(&info), Some((7, 5)));
}

#[test]
fn mv_moves_a_folder_link_as_the_link() {
    let d = scratch("mv-dirlink");
    fs::create_dir(d.join("real")).unwrap();
    fs::write(d.join("b"), "B").unwrap();
    if std::os::windows::fs::symlink_dir(d.join("real"), d.join("dlnk")).is_ok() {
        // As GNU mv: a name that asks for a folder takes no link, a file's own name does.
        for to in ["b/", "new/"] {
            assert_eq!(run("mv", &["dlnk", to], &d).unwrap().code, 1, "{to}");
            assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "B", "{to}");
            assert!(d.join("dlnk").is_symlink() && !d.join("new").exists(), "{to}");
        }
        // `dlnk/` asks for the folder behind the link: GNU moves neither.
        for from in ["dlnk/", r"dlnk\", "dlnk/."] {
            for to in ["b", "new", "real"] {
                assert_eq!(run("mv", &[from, to], &d).unwrap().code, 1, "{from} {to}");
                assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "B", "{from} {to}");
                assert!(d.join("dlnk").is_symlink() && !d.join("new").exists(), "{from} {to}");
            }
        }
        // The folder the link points to takes the link.
        std::os::windows::fs::symlink_dir(d.join("real"), d.join("second")).unwrap();
        let o = run("mv", &["second", "real"], &d).unwrap();
        assert!(o.code == 0 && d.join("real/second").is_symlink() && !d.join("second").is_symlink(), "{}", o.stderr);
        let o = run("mv", &["dlnk", "b"], &d).unwrap();
        assert_eq!(o.code, 0, "{}", o.stderr);
        assert!(d.join("b").is_symlink() && d.join("real").is_dir());
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mv_and_cp_refuse_what_would_lose_a_file() {
    let d = scratch("mv-loses");
    fs::write(d.join("a"), "A").unwrap();
    fs::write(d.join("b"), "B").unwrap();
    let both = || (fs::read_to_string(d.join("a")).unwrap(), fs::read_to_string(d.join("b")).unwrap());
    // A name ending in a slash or `\.` is a folder. Renamed onto `out`, a later `mv b out/` would overwrite it.
    for to in ["out/", r"out\", "out/.", "b/", r"b\", "b/.", r"b\."] {
        for name in ["mv", "cp"] {
            let o = run(name, &["a", to], &d).unwrap();
            assert_eq!(o.code, 1, "{name} a {to}: {}", o.stderr);
            assert_eq!(both(), ("A".into(), "B".into()), "{name} a {to}");
            assert!(!d.join("out").exists(), "{name} a {to}");
        }
    }
    // A source that is not there is reported as missing, whatever the target looks like.
    for to in ["out/", "b/"] {
        let o = run("mv", &["nosuch", to], &d).unwrap();
        assert!(o.code == 1 && o.stderr.contains("(os error 2)"), "{to}: {}", o.stderr);
        assert_eq!(both(), ("A".into(), "B".into()), "{to}");
    }
    // A link to nothing is neither file nor folder, and a rename would still put it on `b`.
    if std::os::windows::fs::symlink_file(d.join("nothing"), d.join("dangling")).is_ok() {
        assert_eq!(run("mv", &["dangling", "b/"], &d).unwrap().code, 1);
        assert_eq!(both(), ("A".into(), "B".into()));
    }
    // Nor is a file written as a folder a source.
    let o = run("mv", &["a/.", "out"], &d).unwrap();
    assert!(o.code == 1 && !d.join("out").exists(), "{}", o.stderr);
    assert_eq!(both(), ("A".into(), "B".into()));
    // A folder takes the slash, as its new name and as a target.
    fs::create_dir(d.join("dir")).unwrap();
    assert_eq!(run("mv", &["dir", "new/"], &d).unwrap().code, 0);
    for (name, to) in [("mv", "a"), ("mv", "a/"), ("mv", r"a\"), ("move", r"a\"), ("mv", r"a\.")] {
        let o = run(name, &["new", to], &d).unwrap();
        assert!(o.code == 1 && o.stderr.contains("cannot overwrite non-directory"), "{name} new {to}: {}", o.stderr);
        assert!(d.join("new").is_dir(), "{name} new {to}");
        assert_eq!(both(), ("A".into(), "B".into()), "{name} new {to}");
    }
    assert_eq!(run("mv", &["a", "new/"], &d).unwrap().code, 0);
    assert_eq!(fs::read_to_string(d.join("new/a")).unwrap(), "A");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mv_refuses_one_file_under_two_names_as_gnu_does() {
    use std::os::windows::fs::symlink_file;
    let d = scratch("mv-same");
    fs::create_dir(d.join("sub")).unwrap();
    fs::write(d.join("a"), "A").unwrap();
    fs::hard_link(d.join("a"), d.join("b")).unwrap();
    fs::hard_link(d.join("a"), d.join("sub/a")).unwrap();
    // `fwd` is written with a `/`: Windows cannot follow that target, Git's tools can.
    let links = symlink_file("a", d.join("fl")).is_ok()
        && symlink_file(r"..\a", d.join("sub/fl")).is_ok()
        && symlink_file("../a", d.join("sub/fwd")).is_ok();
    let mut cases = Vec::new();
    // A link moved onto what it points to would point to itself, and the content would be gone.
    if links {
        cases.extend([("sub/fwd", "a", "a"), ("fl", "a", "a"), ("fl", "A", "A"), ("sub/fl", "a", "a"), ("fl", ".", "./fl"), ("fl", "fl", "fl")]);
    }
    cases.extend([("a", "a", "a"), ("a", "./a", "./a"), ("a", ".", "./a"), ("a", "b", "b"), ("b", "a", "a"), ("a", "sub/", "sub/a")]);
    for (from, to, shown) in cases {
        for name in ["mv", "move"] {
            let o = run(name, &[from, to], &d).unwrap();
            let why = format!("mv: '{from}' and '{shown}' are the same file");
            assert!(o.code == 1 && o.stderr.contains(&why), "{name} {from} {to}: {} {}", o.code, o.stderr);
            for left in ["a", "b", "sub/a"] {
                assert_eq!(fs::read_to_string(d.join(left)).unwrap(), "A", "{name} {from} {to}");
            }
            assert!(!links || d.join("fl").is_symlink() && d.join("sub/fl").is_symlink(), "{name} {from} {to}");
        }
    }
    // One entry named twice, the source written with a folder: GNU's mv does nothing and says nothing.
    for (from, to) in [("./a", "a"), ("./a", "./a"), ("./a", "."), (r".\a", "a"), ("sub/a", "sub"), ("sub/a", "sub/"), ("sub/a", "sub/a")] {
        for name in ["mv", "move"] {
            let o = run(name, &[from, to], &d).unwrap();
            assert!(o.code == 0 && o.stderr.is_empty(), "{name} {from} {to}: {} {}", o.code, o.stderr);
            assert!(d.join("a").is_file() && d.join("sub/a").is_file(), "{name} {from} {to}");
        }
    }
    // Two names of one file stay an error however the source is written.
    assert_eq!(run("mv", &["./a", "b"], &d).unwrap().code, 1);
    // The paths as they read decide, case aside: one file by way of a junction and not is an error.
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J", "j", "sub"]).current_dir(&d).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    for (from, to, code) in [("Sub/a", "sub", 0), ("j/a", "j/a", 0), ("j/a", "j", 0), ("j/a", "sub/a", 1), ("sub/a", "j", 1)] {
        let o = run("mv", &[from, to], &d).unwrap();
        assert_eq!(o.code, code, "mv {from} {to}: {}", o.stderr);
        assert!(d.join("sub/a").is_file(), "mv {from} {to}");
    }
    // A new case for the same name is a rename.
    let o = run("mv", &["a", "A"], &d).unwrap();
    assert_eq!(o.code, 0, "{}", o.stderr);
    let names: Vec<_> = fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(names.iter().any(|n| n == "A") && !names.iter().any(|n| n == "a"), "{names:?}");
    // `b` is another name of what `fl` points to, and no link to it: the link replaces it, as with GNU's mv.
    if links {
        let o = run("mv", &["fl", "b"], &d).unwrap();
        assert!(o.code == 0 && d.join("b").is_symlink(), "{}", o.stderr);
        assert_eq!(fs::read_to_string(d.join("b")).unwrap(), "A");
    }
    let _ = fs::remove_dir_all(&d);
}
