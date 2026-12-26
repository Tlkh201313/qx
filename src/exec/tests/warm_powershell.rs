use super::*;

#[test]
fn a_parked_powershell_answers_like_a_cold_one() {
    let dir = std::env::temp_dir().join(format!("qx-warm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Each script first writes `pid=<its PowerShell>;` to stderr, the same way in both runs.
    let raw = |script: &str| {
        let mut c = build_shell(script, "powershell").unwrap();
        apply_cwd(&mut c, &Some(dir.clone()));
        let o = run_captured(c, Some(STARTS)).unwrap();
        (o.code, o.stdout, o.stderr)
    };
    let run = |script: &str| {
        let (code, out, err) = raw(&format!("[Console]::Error.Write(\"pid=$PID;\"); {script}"));
        let (pid, rest) = err.split_once(';').unwrap();
        (pid[4..].parse::<u32>().unwrap(), (code, out, rest.to_string()))
    };
    let wait_parked = |overall: Instant| {
        let deadline = (Instant::now() + STARTS / 2).min(overall);
        while warm::parked_pid().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        warm::parked_pid()
    };
    // A parked one that went stale (its environment no longer matches) is dropped and
    // refilled, so wait and try again.
    let parked = |script: &str, overall: Instant| {
        while Instant::now() < overall {
            let pid = wait_parked(overall);
            let (ran_on, out) = run(script);
            if pid == Some(ran_on) {
                return out;
            }
        }
        panic!("never ran on the parked PowerShell in time");
    };
    let cases = [
        "echo a; Write-Error 'e1'; echo b",
        "Write-Output 'caf\u{e9} \u{4e2d}'; (Get-Location).Path; [Environment]::CurrentDirectory",
        "cmd /c exit 7",
        "throw 'boom'",
        "$x = 1\nif ($x) {\n  'multi'\n}",
    ];
    let cold: Vec<_> = cases.iter().map(|c| run(c).1).collect();
    // A parse error is refused unrun and answered by a cold start, word for word.
    let cold_parse = raw("echo (");
    assert!(cold_parse.2.contains("Missing closing ')'"), "{}", cold_parse.2);
    warm::enable();
    raw("exit 0"); // runs cold and parks the first one
    // One time limit for all the retries, counted from here: the cold runs above are not what it bounds.
    let overall = Instant::now() + STARTS * 2;
    for (c, want) in cases.iter().zip(&cold) {
        assert_eq!(&parked(c, overall), want, "{c}");
    }
    wait_parked(overall);
    assert_eq!(raw("echo ("), cold_parse);
    let _ = std::fs::remove_dir_all(&dir);
}
