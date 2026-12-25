use super::*;

#[test]
fn a_bash_loop_is_judged_per_item_and_a_case_per_arm() {
    for deny in [
        "for d in /c/Windows; do rm -rf $d; done",
        "for d in build /c/Windows\ndo\n  rm -rf \"${d}\"\ndone",
        "for d in a 'C:/Program Files'; do echo $d; rm -rf \"$d\"; done",
        "for a in /c; do for b in Windows; do rm -rf $a/$b; done; done",
        "for d in /c/Windows/; do rm -rf ${d%/}; done",
        "case a in a) git push --force;; esac",
        "case $1 in\n  (x|y) echo 1 ;;\n  *) rm -rf /c/Windows ;;\nesac",
    ] {
        assert_eq!(level(deny), Level::Deny, "{deny}");
    }
    for ok in [
        "for i in 1 2 3; do echo $i; done",
        "for f in src/a.rs src/b.rs; do wc -l \"$f\"; done",
        "for d in /c/Windows; do ls $d; done",
        "for d in /c/Windows; do echo $dir; done",
        "git commit -m \"for d in /c/Windows; do rm -rf $d; done\"",
        "case a in a) git push;; *) echo no;; esac",
    ] {
        assert_eq!(level(ok), Level::Allow, "{ok}");
    }
}

fn words(n: usize) -> String {
    (1..=n).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ")
}

#[test]
fn ordinary_loops_are_allowed_and_not_warned() {
    let each = |n: usize| format!("for i in {}; do echo $i; done", words(n));
    let nested = format!("for a in {0}; do for b in {0}; do for c in {0}; do echo $a$b$c; done; done; done", words(12));
    for ok in [
        [each(10), each(10), each(10)].join("; "),
        [each(3), each(3), each(3), each(3), each(3)].join("\n"),
        format!("{0}; echo $(date); {0}", each(25)),
        nested,
        "for f in a.log \\\nb.log; do cat \"$f\"; done".to_string(),
    ] {
        assert_eq!(level(&ok), Level::Allow, "{ok}");
    }
}

#[test]
fn a_loop_over_a_continued_line_is_judged_like_its_one_line_form() {
    for (split, joined) in [
        ("for f in a.log \\\nb.log; do rm -f \"$f\"; done", "for f in a.log b.log; do rm -f \"$f\"; done"),
        ("for d in build \\\r\n/c/Windows; do rm -rf $d; done", "for d in build /c/Windows; do rm -rf $d; done"),
    ] {
        assert_eq!(level(split), level(joined), "{split}");
    }
}

#[test]
fn a_backslash_before_a_newline_hides_nothing_from_the_guard() {
    let lp = "for i in 1 2; do echo $i; done";
    for deny in [
        format!("# clean C:\\build\\\nrm -rf /c/Windows\n{lp}"),
        format!("echo a\\\\\nrm -rf /c/Windows\n{lp}"),
        format!("{lp}\n# force it \\\ngit push --force"),
    ] {
        assert_eq!(level(&deny), Level::Deny, "{deny}");
    }
    assert_eq!(level("for d in build; do\n# out is D:\\out\\\nrm -rf $d\ndone"), Level::Warn);
}

#[test]
fn a_delete_in_a_loop_is_denied_wherever_the_loop_stands() {
    let ten = words(10);
    for deny in [
        format!("for i in {ten}; do echo $i; done; for i in {ten}; do echo $i; done; for d in a /c/Windows; do rm -rf $d; done"),
        "cd /c; for d in Windows; do rm -rf $d; done".to_string(),
        "cd /c && for d in Windows; do rm -rf $d; done".to_string(),
        "t=/c; for d in Windows; do rm -rf $t/$d; done".to_string(),
        "while true; do for d in /c/Windows; do rm -rf $d; done; done".to_string(),
        "for d in /c/Windows; do if true; then rm -rf $d; fi; done; echo ok; ls".to_string(),
    ] {
        assert_eq!(level(&deny), Level::Deny, "{deny}");
    }
}

#[test]
fn a_cd_in_a_subshell_does_not_reach_a_later_loop() {
    let bare = "for d in Windows; do rm -rf $d; done";
    for before in ["(cd /c && ls); ", "top=$(cd /c && pwd); "] {
        assert_eq!(level(&format!("{before}{bare}")), level(bare), "{before}");
    }
    assert_eq!(level(&format!("(cd /c; {bare})")), Level::Deny);
}

#[test]
fn a_long_loop_is_judged_quickly() {
    let lines: String = (0..200).map(|i| format!("rm -f out/file{i}.txt\n")).collect();
    let body: String = (0..100).map(|i| format!("echo $i out/file{i}.txt\n")).collect();
    for script in [
        format!("for i in {}; do echo $i; done\n{lines}", words(60)),
        format!("for i in {}; do\n{body}done", words(60)),
    ] {
        assert_eq!(within(Duration::from_secs(2), || level(&script)), Level::Allow);
    }
}

/// The verdict `qx check` and the Bash and PowerShell hooks give: no cmd.exe reading, which reads `'` as text.
fn hook_level(cmd: &str, powershell: bool) -> Level {
    check_shell_mode_for(Mode::Safe, cmd, powershell, Some(Path::new(r"C:\work\proj"))).level
}

#[test]
fn a_quote_in_a_comment_or_a_heredoc_hides_nothing_that_follows_it() {
    for deny in HIDDEN_AFTER_TEXT_THAT_RUNS_NOTHING {
        let crlf = deny.replace('\n', "\r\n");
        for text in [deny, crlf.as_str()] {
            assert_eq!(level(text), Level::Deny, "{text:?}");
            assert_eq!(hook_level(text, false), Level::Deny, "bash: {text:?}");
            assert_eq!(hook_level(text, true), Level::Deny, "powershell: {text:?}");
        }
        if !deny.contains(['"', '\\', '$']) {
            let wrapped = format!("bash -c \"{deny}\"");
            assert_eq!(level(&wrapped), Level::Deny, "{wrapped:?}");
        }
    }
}

#[test]
fn a_case_arm_runs_after_the_cd_and_assignments_before_the_case() {
    for deny in ["cd /c; case a in a) rm -rf Windows;; esac", "t=/c; case a in a) rm -rf $t/Windows;; esac"] {
        assert_eq!(level(deny), Level::Deny, "{deny}");
    }
    assert_eq!(level("(cd /c); case a in a) rm -rf Windows;; esac"), level("case a in a) rm -rf Windows;; esac"));
}

#[test]
fn text_that_only_looks_like_a_comment_or_heredoc_is_not_warned() {
    for ok in [
        "git commit -m \"fix: don't # not a comment\"",
        "git commit -m \"fix: guard\n\n# don't\nrm -rf /c/Windows was allowed\"",
        "git commit -m 'note <<EOF\nrm -rf /c/Windows\nEOF'",
        "git commit -m \"say \\\"# hi\\\"\nrm -rf /c/Windows was allowed\"",
        "git commit -m \"$(cat <<'EOF'\nfix: don't hide \"# x\" text\n\nIt's done.\nEOF\n)\"",
        "python -c \"print('a # b')\"",
        "echo 'it'\\''s # fine'",
        "echo $'it\\'s # fine'",
        "grep -n '# don' a.txt",
        "curl https://x.io/#frag -H 'a: b'",
        "echo $# ${#x} a#b \"x\"",
        "python - <<'PY'\n# it's a comment\nprint(\"a # b\")  # don't\nPY",
        "sed 's/#.*//' a.txt",
        "echo $((1<<2)) \"x\"",
        "cat <<< \"it's # here\"",
        "# don't stop\nls",
        "Write-Host \"# not `\"a`\" comment\" # don't",
        "$a = @'\n# it's <<x\n'@\nWrite-Host $a",
    ] {
        assert_eq!(hook_level(ok, false), Level::Allow, "{ok:?}");
    }
}

#[test]
fn many_commented_lines_are_judged_quickly() {
    let script: String = (0..300).map(|i| format!("echo \"x\" # it's line {i}\n")).collect();
    assert_eq!(within(Duration::from_secs(1), || level(&script)), Level::Allow);
}

#[test]
fn what_stands_before_a_case_takes_no_arm_away() {
    let long = format!(
        "T='{}'\ncase $1 in a0) echo 0;; a1) echo 1;; a2) echo 2;; a3) echo 3;; clean) rm -rf /c/Windows;; esac",
        "x".repeat(1700)
    );
    assert_eq!(level(&long), Level::Deny);
    let sets: String = (0..25).map(|i| format!("v{i}=value{i}\n")).collect();
    let arms: String = (0..9).map(|i| format!("a{i}) echo $v{i};; ")).collect();
    assert_eq!(level(&format!("{sets}case $1 in {arms}clean) rm -rf /c/Windows;; esac")), Level::Deny);
    // Only what the arm can use is carried, and that goes through other assignments and `cd`s.
    for deny in [
        "a=/c; b=$a/Windows; case x in x) rm -rf $b;; esac",
        "d=/c; cd $d; case x in x) rm -rf Windows;; esac",
        "d=/c; d=${d}/Windows; for x in 1; do rm -rf $d$x/..; done",
        "t=/c/Windows; for d in $t; do rm -rf $d; done",
    ] {
        assert_eq!(level(deny), Level::Deny, "{deny}");
    }
}

#[test]
fn a_case_inside_a_loop_takes_no_item_away() {
    let list = "target dist build out coverage .cache node_modules tmp logs bench .next .turbo docs/book e2e/out site vendor /c/Windows";
    let arms = "target) echo \"the next cargo build is a full one\" ;;\n    node_modules) echo \"run npm ci after this\" ;;\n    \
                dist|build) echo \"run npm run build after this\" ;;\n    *) echo \"$d\" ;;";
    for (ahead, last) in [
        ("cd app", "cp a.txt \"$d\""),
        ("cd app", "rm -rf \"$d\""),
        ("cd \"$(git rev-parse --show-toplevel)\"", "cp a.txt \"$d\""),
    ] {
        let script = format!("{ahead}\nfor d in {list}; do\n  case \"$d\" in\n    {arms}\n  esac\n  {last}\ndone");
        assert_eq!(level(&script), Level::Deny, "{script}");
    }
}

#[test]
fn an_escaped_apostrophe_hides_nothing_that_follows_it() {
    for deny in [
        "git commit -m 'it'\\''s done'\nrm -rf /c/Windows",
        "echo it\\'s\nrm -rf /c/Windows",
        "echo $'it\\'s'\nrm -rf /c/Windows",
        "sed 's/'\\''//g' a.txt\nrm -rf /c/Windows",
        "awk -F\\' '{print $2}' a.txt && git push --force",
    ] {
        assert_eq!(hook_level(deny, false), Level::Deny, "{deny:?}");
    }
    for allow in [
        "git commit -m 'it'\\''s refused: rm -rf /c/Windows'",
        "dir 'C:\\Windows\\'\ngit commit -m 'why rm -rf /c/Windows is refused'",
        "echo \"it\\'s\" 'rm -rf /c/Windows'",
    ] {
        assert_eq!(hook_level(allow, false), Level::Allow, "{allow:?}");
    }
}

#[test]
fn text_that_no_shell_reads_is_not_judged_as_commands() {
    let message = |body: &str| format!("git commit -m \"$(cat <<'EOF'\n{body}\nEOF\n)\"");
    for allow in [
        message("`parse`'s loop stops in `next` at the first blank line."),
        message("# It's done\n\nrm -rf /c/Windows was allowed").replace("git commit -m", "gh pr create --title \"fix bash loops\" --body"),
        "cat > notes.md <<'EOF'\n# Bob's list\n- `run` output\nat the first line\nEOF\ngit status".to_string(),
    ] {
        assert_eq!(hook_level(&allow, false), Level::Allow, "{allow:?}");
    }
    for deny in [
        "bash <<'EOF'\n# don't\nrm -rf /c/Windows\nEOF",
        "cat <<'EOF' | sh\n# don't\nrm -rf /c/Windows\nEOF",
        "out=\"$(ssh host <<'EOF'\n# don't\nrm -rf /c/Windows\nEOF\n)\"",
        "cat > \"$DIR/clean.sh\" <<'EOF'\n# don't\nrm -rf /c/Windows\nEOF",
        "@'\n# don't\nrm -rf /c/Windows\n'@ | bash",
        "@'\n# don't\nRemove-Item -Recurse -Force C:\\Windows\n'@ | Set-Content clean.ps1",
        "cat <<A <<'B' > x.md\nit's\nA\nit's\nB\nrm -rf /c/Windows",
    ] {
        assert_eq!(hook_level(deny, false), Level::Deny, "{deny:?}");
    }
}

#[test]
fn heredocs_without_an_end_do_not_stall_the_check() {
    let many = format!("echo $(x \\\"\\\"^x'' #\nx {}{}\n)", "<<a".repeat(5000), "\n".repeat(15001));
    let lines = format!("# it's\n{}", "cat <<a\n".repeat(4000));
    for text in [many, lines] {
        within(Duration::from_secs(2), || hook_level(&text, false));
    }
}

#[test]
fn the_readings_without_comments_take_nothing_from_the_line_as_written() {
    const DELETE: &str = "for d in /c/Windows; do rm -rf \"$d\"; done";
    // Sized to fit the allowance once per reading of the line as written, and not once more.
    let words: String = (0..30).map(|i| format!("w{i:02} ")).collect();
    let in_substitution = format!("n=$(\n# it's the same list\nfor f in {words}; do echo $f{}; done\n)\n{DELETE}", " pad".repeat(20));
    assert_eq!(hook_level(&in_substitution, false), Level::Deny);
    let called = format!("f() {{\n# it's a loop\nfor x in 0 1 2 3 4 5 6 7 8 9 10 11; do echo $x{}; done\n}}\nf\nf\nf\n{DELETE}", " pad".repeat(25));
    assert_eq!(hook_level(&called, false), Level::Deny);
    // `build, test` may be a PowerShell list, so the payload is judged a second time.
    let words: String = (0..40).map(|i| format!("a{i} ")).collect();
    let list = format!("timeout 60 bash -c 'for f in {words}; do echo \"$f\" {}; done' build, test; {DELETE}", "x".repeat(150));
    assert_eq!(hook_level(&list, false), Level::Deny);
    // Only PowerShell finds the program in `-FilePath:bash`. The 64 bodies use up one allowance to the byte.
    let words: String = (10..74).map(|i| format!("{i} ")).collect();
    let full = format!("for f in {words}; do echo $f {}; done", "x".repeat(117));
    for line in [
        format!("Start-Process -FilePath:bash -ArgumentList '-c','{full}'; {DELETE}"),
        format!("echo '{full}' | Start-Process -FilePath:bash; {DELETE}"),
    ] {
        assert_eq!(hook_level(&line, false), Level::Deny);
    }
    let lists = format!("# don't\n{}bash -c \"rm -rf /c/Windows\"", "bash -c ls a, b\n".repeat(1100));
    assert_eq!(hook_level(&lists, false), Level::Deny);
}

#[test]
fn a_long_markdown_body_is_not_too_complex() {
    for line in [
        "- say \"it's {i}\" then `alpha{i}` and `beta{i}` # note",
        "- a 6\" pipe # it's `alpha{i}` `beta{i}`",
        "- `alpha{i}` is 6\" and `beta{i}` # done",
    ] {
        for lines in [86, 300] {
            let body: Vec<String> = (0..lines).map(|i| line.replace("{i}", &i.to_string())).collect();
            let command = format!("gh pr create --title t --body \"$(cat <<'EOF'\n{}\nEOF\n)\"", body.join("\n"));
            let verdict = within(Duration::from_secs(2), || hook_level(&command, false));
            assert_eq!(verdict, Level::Allow, "{lines} of {line}");
        }
    }
}

#[test]
fn a_heredoc_in_a_substitution_in_quotes_hides_nothing_that_follows_it() {
    for deny in [
        "git commit -m \"$(cat <<'EOF'\nfix: say \"can't open\"\nEOF\n)\" && git push --force",
        "git commit -m \"$(cat <<'EOF'\nfix: say \"can't open\" (again\nEOF\n)\"\nrm -rf /c/Windows",
        "x=\"$( (ls) # don't\n)\"\nrm -rf /c/Windows",
        "cat <<'END OF FILE'\nit's\nEND OF FILE\nrm -rf /c/Windows",
        "cat <<\"END OF FILE\" > a\nit's\nEND OF FILE\nrm -rf /c/Windows",
    ] {
        assert_eq!(hook_level(deny, false), Level::Deny, "{deny:?}");
    }
}

#[test]
fn a_commit_message_from_a_heredoc_is_not_warned() {
    let message = |body: &str| format!("git commit -m \"$(cat <<'EOF'\n{body}\nEOF\n)\"");
    for body in [
        "fix: it's done",
        "fix: say \"can't open\" and `run` (twice)\n\n## Why\n\nIt's $(not) run \"# here\" either.\n\n# Verification\n- don't",
        "guard: it's refused\n\nrm -rf /c/Windows was allowed",
        "guard: refuse it\n\nit's about `rm -rf /c/Windows` here\nrm -rf /c/Windows was allowed",
    ] {
        assert_eq!(hook_level(&message(body), false), Level::Allow, "{body:?}");
    }
}

#[test]
fn cmd_for_loops_judge_each_item_in_place_of_the_variable() {
    for bad in [
        r"for /d %i in (C:\Users\*) do rd /s /q %i",
        r"for /d %i in (C:\Windows) do rd /s /q %i",
        r"for %i in (C:\Windows\*) do del /q %i",
        r"for /D %%G in (C:\Users\*) do @rd /s /q %%G",
        r"for /r C:\Windows %i in (*) do del /q %i",
        r"for /d %i in (a C:\Windows) do (rd /s /q %~fi)",
        r"for /d %i in (C:\Users\*) do @(rd /s /q %i)",
        r#"for /d %i in ("C:\Program Files") do rd /s /q %i"#,
        r"@(rd /s /q C:\Windows)",
        r"echo a & @(rd /s /q C:\Windows)",
        r"echo start & for /d %i in (C:\Windows) do rd /s /q %i",
        "for /f %i in (list.txt) do rd /s /q %i",
        r#"for /f "delims=" %i in ('dir /b /ad') do rd /s /q %i"#,
        r#"forfiles /p C:\Windows /c "cmd /c del @path""#,
        r#"forfiles /P C:\Users /S /C "cmd /c rd /s /q @path""#,
    ] {
        assert!(denied(bad), "{bad}");
    }
    for ok in [
        "for %i in (a b) do echo %i",
        "for /d %i in (build dist) do rd /s /q %i",
        r#"for /f "tokens=*" %i in ('git branch') do echo %i"#,
        "for /l %i in (1,1,3) do echo %i",
        r#"forfiles /p logs /m *.log /c "cmd /c echo @file""#,
    ] {
        assert!(!denied(ok), "{ok}");
    }
}
