use super::*;

#[test]
fn ls_sorts_the_folders_named_on_the_line() {
    let d = scratch("ls-operands");
    let t0 = SystemTime::now() - Duration::from_secs(9_000);
    for (i, n) in ["b_new", "a_old"].iter().enumerate() {
        fs::create_dir_all(d.join(n)).unwrap();
        let f = fs::File::create(d.join(n).join("f")).unwrap();
        drop(f);
        let dir = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(d.join(n)).unwrap()
        };
        dir.set_modified(t0 - Duration::from_secs(1_000 * i as u64)).unwrap();
    }
    let ls = |args: &[&str]| run("ls", args, &d).unwrap().stdout;
    assert_eq!(ls(&["-dt", "a_old", "b_new"]), "b_new\na_old\n");
    assert_eq!(ls(&["-dtr", "a_old", "b_new"]), "a_old\nb_new\n");
    assert_eq!(ls(&["-t", "a_old", "b_new"]), "b_new:\nf\n\na_old:\nf\n");
    assert_eq!(ls(&["-r", "a_old", "b_new"]), "b_new:\nf\n\na_old:\nf\n");
    assert_eq!(ls(&["-d", "b_new", "a_old"]), "b_new\na_old\n");
    // Names compare as bytes, as in Git Bash.
    fs::create_dir(d.join("Zed")).unwrap();
    assert_eq!(ls(&["-dr", "Zed", "a_old", "b_new"]), "b_new\na_old\nZed\n");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn ls_lists_and_hides_dotfiles() {
    let d = tmp("ls");
    fs::write(d.join("a.txt"), "a").unwrap();
    fs::write(d.join(".hidden"), "h").unwrap();
    fs::create_dir(d.join("sub")).unwrap();

    let args = vec![".".to_string()];
    let out = cmd_ls(&args, Some(&d), false).unwrap();
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("a.txt"));
    assert!(out.stdout.contains("sub"));
    assert!(!out.stdout.contains(".hidden"));

    let args = vec!["-a".to_string(), ".".to_string()];
    assert!(cmd_ls(&args, Some(&d), false).unwrap().stdout.contains(".hidden"));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn ls_sorts_file_operands_by_size_and_in_reverse() {
    let d = tmp("ls-sort-operands");
    for (f, n) in [("a.log", 3), ("b.log", 1), ("c.log", 2)] {
        fs::write(d.join(f), "x".repeat(n)).unwrap();
    }
    for (flag, want) in [("-S", "a.log\nc.log\nb.log\n"), ("-Sr", "b.log\nc.log\na.log\n"), ("-r", "c.log\nb.log\na.log\n")] {
        let args = [flag, "b.log", "a.log", "c.log"].map(String::from);
        assert_eq!(cmd_ls(&args, Some(&d), false).unwrap().stdout, want, "{flag}");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn ls_shows_file_operands_as_typed_keeps_going_after_a_bad_one_and_marks_read_only() {
    let d = tmp("ls-operands");
    fs::create_dir(d.join("a")).unwrap();
    fs::write(d.join("a").join("x.txt"), "x").unwrap();
    fs::write(d.join("y.txt"), "y").unwrap();
    let ro = d.join("ro.txt");
    fs::write(&ro, "r").unwrap();
    let mut perms = fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro, perms).unwrap();

    let args: Vec<String> = ["a/x.txt", "nope", "y.txt", "a"].map(String::from).to_vec();
    let out = cmd_ls(&args, Some(&d), false).unwrap();
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("nope"), "{}", out.stderr);
    assert_eq!(out.stdout, "a/x.txt\ny.txt\n\na:\nx.txt\n");
    // A file after a directory still comes first, so it never reads as one of the directory's entries.
    let dir_first: Vec<String> = ["a", "y.txt", "ro.txt"].map(String::from).to_vec();
    assert_eq!(cmd_ls(&dir_first, Some(&d), false).unwrap().stdout, "y.txt\nro.txt\n\na:\nx.txt\n");
    let long: Vec<String> = ["-l", "a", "y.txt", "ro.txt"].map(String::from).to_vec();
    let long = cmd_ls(&long, Some(&d), false).unwrap().stdout;
    assert_eq!(long.matches("(UTC ").count() + long.matches("(times UTC)").count(), 2, "one header per listing: {long}");
    let (files, dir) = long.split_once("\na:\n").unwrap();
    assert!(files.contains("y.txt\n") && files.contains("ro.txt [ro]") && dir.contains("x.txt"), "{long}");

    let long = cmd_ls(&["-l".to_string(), "ro.txt".to_string()], Some(&d), false).unwrap().stdout;
    assert!(long.starts_with("(UTC ") && long.trim_end().ends_with("ro.txt [ro]"), "{long}");
    assert!(!long.contains("-r-"), "{long}");

    let full = cmd_ls(&["-l".to_string(), "ro.txt".to_string()], Some(&d), true).unwrap().stdout;
    assert!(full.starts_with("-r-") && full.contains(" UTC "), "{full}");

    let mut perms = fs::metadata(&ro).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    let _ = fs::set_permissions(&ro, perms);
    let _ = fs::remove_dir_all(&d);
}

fn rendered(rows: &[(&str, bool, u64, u64, bool)], full: bool) -> String {
    let at = |s: u64| UNIX_EPOCH + std::time::Duration::from_secs(s);
    let style = LongStyle::new(full, rows.iter().map(|r| (r.2, Some(at(r.3)), r.1)));
    let mut out = style.header();
    for r in rows {
        write_entry(&mut out, r.0, r.1, r.2, Some(at(r.3)), r.4, true, &style);
    }
    out
}

#[test]
fn long_listing_states_a_shared_date_once_and_pads_to_the_widest_size() {
    // 2021-01-01 00:00:00 UTC = 1_609_459_200
    let out = rendered(
        &[("a.txt", false, 5, 1_609_459_200, false), ("big.bin", false, 123_456, 1_609_459_200 + 3660, false)],
        false,
    );
    assert_eq!(out, "(UTC 2021-01-01)\n     5 00:00 a.txt\n123456 01:01 big.bin\n");
}

#[test]
fn long_listing_keeps_full_dates_when_they_differ() {
    let out = rendered(
        &[("a", false, 1, 1_609_459_200, false), ("b", false, 22, 1_609_459_200 + 86_400, false)],
        false,
    );
    assert_eq!(out, "(times UTC)\n 1 2021-01-01 00:00 a\n22 2021-01-02 00:00 b\n");
}

#[test]
fn long_listing_marks_dirs_exec_and_read_only_and_full_mode_stays_classic() {
    let rows = [
        ("d", true, 0, 1_609_459_200, false),
        ("r.txt", false, 1, 1_609_459_200, true),
        ("t.exe", false, 2, 1_609_459_200, false),
    ];
    let out = rendered(&rows, false);
    assert_eq!(out, "(UTC 2021-01-01 00:00)\n- d/\n1 r.txt [ro]\n2 t.exe*\n");
    let full = rendered(&rows, true);
    assert_eq!(
        full,
        "drwxr-xr-x          0 2021-01-01 00:00 UTC d\n-r--r--r--          1 2021-01-01 00:00 UTC r.txt\n-rwxr-xr-x          2 2021-01-01 00:00 UTC t.exe\n"
    );
}

#[test]
fn long_listing_dir_rows_show_a_dash_and_do_not_widen_the_column() {
    let out = rendered(
        &[("d", true, 4096, 1_609_459_200, false), ("f", false, 10, 1_609_459_200 + 60, false)],
        false,
    );
    assert_eq!(out, "(UTC 2021-01-01)\n - 00:00 d/\n10 00:01 f\n");
    // With the time in the header too, a name that starts with a number still cannot read as a size.
    let out = rendered(&[("2024 notes", true, 0, 1_609_459_200, false), ("f", false, 3, 1_609_459_200, false)], false);
    assert_eq!(out, "(UTC 2021-01-01 00:00)\n- 2024 notes/\n3 f\n");
}

#[test]
fn long_listing_hoists_a_shared_minute_into_the_header() {
    let out = rendered(
        &[("a", false, 7, 1_609_459_200 + 3660, false), ("b", false, 123, 1_609_459_200 + 3660 + 30, false)],
        false,
    );
    assert_eq!(out, "(UTC 2021-01-01 01:01)\n  7 a\n123 b\n");
    // Same minute on different days still needs per-row dates.
    let mixed = rendered(
        &[("a", false, 1, 1_609_459_200, false), ("b", false, 2, 1_609_459_200 + 86_400, false)],
        false,
    );
    assert!(mixed.starts_with("(times UTC)\n"), "{mixed}");
}

#[test]
fn ls_sample_names_dirs_in_the_omitted_range() {
    let d = tmp("lsdirs");
    for i in 0..300 {
        fs::write(d.join(format!("a{i:03}.txt")), "x").unwrap();
        fs::write(d.join(format!("c{i:03}.rs")), "x").unwrap();
    }
    fs::create_dir(d.join("bdir")).unwrap();
    let out = cmd_ls(&[String::from(".")], Some(&d), false).unwrap().stdout;
    assert!(out.contains("dirs inside: bdir ..."), "{out}");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn ls_collects_all_before_truncating() {
    let d = tmp("lsbig");
    for i in 0..250 {
        fs::write(d.join(format!("f{i:03}.txt")), "x").unwrap();
    }
    fs::create_dir(d.join("sub")).unwrap();
    fs::write(d.join("sub/inside.txt"), "x").unwrap();

    let out = cmd_ls(&[String::from(".")], Some(&d), false).unwrap().stdout;
    assert!(out.starts_with("[qx] 251 entries (1 dirs, 250 files)"));
    assert!(out.contains("f000.txt"));
    assert!(out.contains("f249.txt"));
    assert!(out.contains("more entries"));
    assert!(out.lines().count() < LS_HEADER_THRESHOLD);

    let rec = cmd_ls(
        &[String::from("-R"), String::from(".")],
        Some(&d),
        false,
    )
    .unwrap()
    .stdout;
    assert!(rec.contains("sub:"));
    assert!(rec.contains("inside.txt"));
    // Past the cap, a full listing is not cut but left to the real tool.
    let often = [vec!["-R"], vec!["."; 9]].concat().iter().map(|a| a.to_string()).collect::<Vec<_>>();
    assert!(cmd_ls(&often[..3], Some(&d), true).is_some());
    assert!(cmd_ls(&often, Some(&d), true).is_none());

    let dirs = cmd_ls(
        &[String::from("-d"), String::from("sub")],
        Some(&d),
        false,
    )
    .unwrap()
    .stdout;
    assert_eq!(dirs, "sub\n");
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn ls_declines_flags_it_does_not_render_and_reports_walk_errors() {
    let d = scratch("ls-flags");
    fs::create_dir_all(d.join("zdir")).unwrap();
    fs::write(d.join("a.txt"), "x").unwrap();
    assert!(run("ls", &["--group-directories-first"], &d).is_none());
    assert!(run("ls", &["--color=always"], &d).is_none());
    assert!(run("ls", &["--color=never"], &d).is_some());
    let opts = LsOpts {
        full: false,
        all: false,
        long: false,
        recursive: true,
        reverse: false,
        dirs_as_files: false,
        sort: LsSort::Name,
    };
    let mut walk = LsWalk { shown: 0, limit: usize::MAX, capped: false, depth_capped: false, err: String::new() };
    let mut out = String::new();
    assert!(list_recursive(&d.join("gone"), "gone", &opts, &mut out, &mut walk, 0).is_some());
    assert!(out.is_empty(), "{out}");
    assert!(walk.err.contains("gone"), "{}", walk.err);
    let _ = fs::remove_dir_all(&d);
}
