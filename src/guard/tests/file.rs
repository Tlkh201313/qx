use super::*;

#[test]
fn blocks_catastrophic_deletes() {
    let cwd = Path::new(r"C:\work\proj");
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", "/"]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", r"C:\"]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", "%USERPROFILE%"]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", "."]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "rm", &c(&["-rf", ".."]), Some(cwd)).allowed());
    assert!(!check_mode(Mode::Safe, "del", &c(&["/s", "/q", r"C:\Windows\*"]), Some(cwd)).allowed());
}

#[test]
fn command_substitution_as_delete_target_is_denied() {
    for bad in ["rm -rf $(pwd)", "rm -rf `pwd`", "rm -rf $(git rev-parse --show-toplevel)", "Remove-Item -Recurse $(Get-Location)"] {
        assert!(denied(bad), "{bad}");
    }
}

#[test]
fn find_options_before_the_start_do_not_hide_it() {
    let proj = Some(Path::new(r"C:\work\proj"));
    for args in [vec!["-L", "/", "-delete"], vec!["-H", r"C:\", "-delete"], vec!["-P", "-D", "stat", "/", "-delete"]] {
        assert!(!check_mode(Mode::Safe, "find", &c(&args), proj).allowed(), "{args:?}");
    }
}

#[test]
fn dotnet_file_apis_are_judged_like_deletes() {
    for bad in [
        "[IO.Directory]::Delete($HOME, $true)",
        r#"[System.IO.Directory]::Delete("C:\Windows\System32", $true)"#,
        r#"(Get-Item C:\Windows).Delete($true)"#,
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied(r#"[IO.File]::Delete("build\out.txt")"#));
    assert!(!denied("$list.Delete(3)"));
}

#[test]
fn renaming_a_protected_folder_is_denied() {
    for bad in [
        r"ren C:\Windows Windows.old",
        r"rename C:\Windows x",
        r"Rename-Item C:\Windows x",
        r"Rename-Item -NewName x -Path C:\Windows",
        r"rni C:\Windows x",
    ] {
        assert!(denied(bad), "{bad}");
    }
    for ok in ["ren old.txt new.txt", "Rename-Item a.txt b.txt"] {
        assert!(!denied(ok), "{ok}");
    }
}

#[test]
fn powershell_named_and_colon_path_params_are_judged() {
    for bad in [
        r"Copy-Item -Destination C:\Windows\x.bat ./a.bat",
        r"Copy-Item -Dest C:\Windows\x.bat -Path ./a.bat",
        r"Copy-Item ./a.bat -Destination:C:\Windows\x.bat",
        r"cpi -Path ./a.bat C:\Windows\x.bat",
        r"Move-Item -Destination ./out -Path C:\Windows\System32",
        r"Move-Item -Dest ./out -LiteralPath C:\Windows\System32",
        r"Move-Item -Path:C:\Windows\System32 ./out",
        r"mi -Path ./a.txt,C:\Windows\System32 -Destination ./out",
        r"Move-Item -Destination:C:\Windows\x.bat -Path ./a.bat",
        r"Rename-Item -Path:C:\Windows\System32\x evil",
        r"rni -LiteralPath:C:\Windows\System32\x evil",
        r"New-Item -Path:C:\Windows\x.bat -ItemType File",
        r"ni -LiteralPath:C:\Windows\System32\x.dll",
        r"Set-Content -Path:C:\Windows\x.bat hi",
        r"Add-Content -LiteralPath:C:\Windows\x.bat hi",
        r"ac C:\Windows\x.bat hi",
        r"ac -Path:C:\Windows\x.bat hi",
        r"Out-File -FilePath:C:\Windows\x.bat",
        r"Tee-Object -FilePath:C:\Windows\x.bat",
        r"Clear-Content -Path:C:\Windows\win.ini",
        r"clc -LiteralPath:C:\Windows\win.ini",
        r"Remove-Item -Path:C:\Windows ./tmp",
        r"Remove-Item -LiteralPath:C:\Windows ./tmp",
    ] {
        assert!(denied(bad), "expected Deny for: {bad}");
    }
    // The words cmd reads as switches, `/s`, are paths behind a parameter.
    for bad in ["rd -Path:/Windows -Recurse -Force # clean up", "del -LiteralPath:/Windows/* -Force -Ex foo", "erase -PSPath:/ -Recurse -Fi *.log"] {
        assert_eq!(check_shell_mode_for(Mode::Safe, bad, true, Some(Path::new(r"C:\work\proj"))).level, Level::Deny, "{bad}");
        assert!(denied(&format!("powershell -NoProfile -Command \"{bad}\"")), "{bad}");
    }
    for ok in [
        r"Copy-Item -Path C:\Windows\win.ini -Destination ./local.ini",
        r"Copy-Item -Destination ./out -Path ./a.txt",
        r"Move-Item -Destination ./out -Path ./a.txt",
        r"Rename-Item -Path ./a.txt -NewName b.txt",
        r"New-Item -ItemType:Directory build",
        r"Set-Content -Path:notes.txt -Value:hello",
        r"Out-File -FilePath:out.log -Encoding:utf8",
        r"Remove-Item -Path:./tmp -Force:$true",
    ] {
        assert_eq!(level(ok), Level::Allow, "expected Allow for: {ok}");
    }
    assert_eq!(level(r"Clear-Content -Path:notes.txt"), Level::Warn);
}

#[test]
fn dd_onto_a_disk_or_system_file_is_denied() {
    for bad in [r"dd if=/dev/zero of=\\.\PhysicalDrive0", "dd if=/dev/zero of=/dev/sda", r"dd if=x of=C:\Windows\System32\x.dll"] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied("dd if=/dev/zero of=blank.img bs=1M count=1"));
}

#[test]
fn takeown_of_a_protected_path_is_denied() {
    assert!(denied(r"takeown /f C:\Windows /r /d y"));
    assert_eq!(level(r"takeown /f build\x.txt"), Level::Warn);
}

#[test]
fn an_ownership_help_request_is_not_a_change() {
    all_denied("refusing to take ownership", &[r"takeown /f C:\Windows /r /d y", r"takeown /? /f C:\Windows"]);
    all_warned("changing file ownership", &[r"takeown /f C:\work\notes.txt"]);
    all_allowed(&["takeown /?", "takeown -?"]);
}

#[test]
fn a_bare_takeown_only_prints_usage() {
    all_denied("refusing to take ownership", &[r"takeown /f C:\Windows /r /d y"]);
    all_warned("", &[r"takeown /f C:\work\notes.txt"]);
    all_allowed(&["takeown"]);
}

#[test]
fn an_admin_switch_without_a_file_is_not_a_change() {
    all_denied("refusing to take ownership", &[r"takeown /f C:\Windows /a", r"takeown /a /f C:\Windows /r", r"takeown /F:C:\Windows"]);
    all_warned("changing file ownership", &[r"takeown /f C:\work\notes.txt /a", r"takeown /a /f C:\work\notes.txt", "takeown /f", r"takeown /F:C:\work\notes.txt"]);
    all_allowed(&["takeown /a", "takeown /A", "takeown -a", "takeown /a /r", r"takeown /FC:\work\notes.txt"]);
}

#[test]
fn remove_item_whatif_only_reports() {
    assert_eq!(level(r"Remove-Item -Recurse -WhatIf C:\Windows"), Level::Allow);
    assert_eq!(level(r"ri -WhatIf:$true -Recurse C:\Windows"), Level::Allow);
    for c in [
        r"Remove-Item -Recurse -WhatIf:$false C:\Windows",
        r"Remove-Item -Recurse C:\Windows -- -WhatIf",
        r"del /s /q C:\Windows -WhatIf",
        // A quoted `-WhatIf` is a path, not the switch.
        r"Remove-Item '-WhatIf' C:\Windows",
        r#"Remove-Item "-WhatIf" C:\Windows"#,
        r"Remove-Item -Path '-WhatIf',C:\Windows",
        r#"powershell -c "Remove-Item '-WhatIf' C:\Windows""#,
    ] {
        assert!(denied(c), "{c}");
    }
}

#[test]
fn a_quoted_flag_outside_powershell_is_still_a_flag() {
    for (quoted, plain) in [
        (r#"rm "-rf" C:\Windows"#, r"rm -rf C:\Windows"),
        ("rm '-rf' ~/Documents", "rm -rf ~/Documents"),
        (r#"rd "/s" "/q" C:\Windows"#, r"rd /s /q C:\Windows"),
    ] {
        assert_eq!(level(quoted), level(plain), "{quoted}");
        assert!(denied(quoted), "{quoted}");
    }
}

#[test]
fn mode_is_the_first_operand() {
    all_warned("world-writable", &["chmod 777 dir", "chmod -R 0777 dir", "chmod a+rwx file", "chmod 1777 dir"]);
    all_allowed(&["chmod 644 file777", "chmod 755 a+rwx", "chmod 644 file"]);
}

#[test]
fn a_permission_display_is_not_a_change() {
    all_warned("changing file permissions", &[
        r"icacls C:\work\proj /grant Everyone:F",
        r"icacls C:\work\proj /deny Everyone:F",
        r"icacls C:\work\proj /remove Everyone",
        r"icacls C:\work\proj /grant:r Everyone:F",
        r"icacls C:\work\proj /reset",
        r"icacls C:\work\proj /restore acl.txt",
        r"icacls C:\work\proj /setowner Administrators",
        r"icacls C:\work\proj /inheritance:r",
        r"icacls C:\work\proj /setintegritylevel L",
    ]);
    all_allowed(&[r"icacls C:\work\proj", "icacls /?", r"icacls C:\work\proj /T", r"icacls C:\grant\notes", r"icacls C:\work\proj /verify"]);
}

#[test]
fn icacls_mutations_and_save_on_protected_paths_are_denied() {
    for bad in [
        r"icacls C:\Windows\System32\drivers\etc\hosts /grant Everyone:F",
        r"icacls C:\Windows /reset /T",
        r"icacls C:\Windows /setowner Administrators",
        r"icacls C:\Windows /deny Everyone:F",
        r"icacls C:\Windows /restore acl.txt",
        r"icacls C:\Windows /inheritance:r",
        r"icacls C:\Windows /substitute S-1-1-0 S-1-5-11",
        r"icacls /c/Windows /grant Everyone:F",
        r"icacls C:\ /grant Everyone:F",
        r"icacls ~/.ssh /grant Everyone:F",
        r"icacls C:\work\proj /save C:\Windows\evil.acl",
        r"icacls /save C:\Windows\evil.acl C:\work\proj",
    ] {
        assert!(denied(bad), "expected Deny for: {bad}");
    }
    assert_eq!(level(r"icacls C:\work\proj /substitute S-1-1-0 S-1-5-11"), Level::Warn);
    for ok in [
        r"icacls C:\Windows",
        r"icacls C:\Windows /verify",
        r"icacls C:\work\proj /save acl.txt",
    ] {
        assert_eq!(level(ok), Level::Allow, "expected Allow for: {ok}");
    }
}

#[test]
fn mirror_switch_is_its_own_token() {
    all_warned("deletes files in the destination", &[r"robocopy C:\src D:\dst /MIR", r"robocopy C:\src D:\dst /PURGE", r"xcopy C:\src D:\dst /purge"]);
    all_allowed(&[r"robocopy C:\src D:/mirror", r"xcopy C:\a D:/mirror", r"robocopy C:\src D:\dst"]);
    all_denied("would empty", &[r"robocopy C:\src C:\Windows /MIR"]);
}

#[test]
fn a_delete_alias_under_powershell_takes_a_comma_list() {
    // PowerShell runs `rm`, `del`, `rd`, `rmdir` and `erase` as Remove-Item: `x,C:\Windows` deletes both.
    for (line, shell) in [(r"rm x,C:\Windows", "powershell"), (r"rd x,C:\Windows; echo done", "auto")] {
        assert!(!check_shell(line, shell, None).allowed(), "{line} ({shell})");
    }
    assert!(denied(r#"powershell -c "del x,C:\Windows""#));
    // cmd's `%X:~0,3%` keeps its comma, also when cmd runs inside a PowerShell line.
    for (line, shell) in [
        ("rd /s /q %QX_UNSET_VAR:~0,3%", "cmd"),
        ("rd /s /q %QX_UNSET_VAR:~0,3%", "auto"),
        (r#"cmd /c "rd /s /q %QX_UNSET_VAR:~0,3%""#, "powershell"),
    ] {
        assert_eq!(check_shell(line, shell, None).level, Level::Warn, "{line} ({shell})");
    }
}

#[test]
fn a_cmd_file_command_is_judged_at_its_own_separators() {
    for bad in [
        r"del /q x,C:\Windows\win.ini",
        r"rmdir /s /q x,C:\Windows & echo ok",
        r"rd /s /q x;C:\Windows",
        r"erase x=C:\Windows\win.ini",
        r"DEL,x,C:\Windows\win.ini",
        r"rd/s/q x,C:\Windows",
        r"echo a & @del x,C:\Windows\win.ini>nul",
        r"if exist x d^el x,C:\Windows\win.ini",
        r"cmd /c del x,C:\Windows\win.ini",
        r#"cmd /c "rd /s /q x,C:\Windows""#,
        r"copy a.txt,C:\Windows\x.dll",
        r"move x,C:\Windows\win.ini out",
        r"ren x,C:\Windows\win.ini y",
    ] {
        assert!(denied(bad), "expected Deny for: {bad}");
    }
    assert!(!check_shell(r"del /q x,C:\Windows\win.ini", "cmd", None).allowed());
    // Names with a comma, parts inside the workspace, and other programs' words stay as they were.
    all_allowed(&[
        "del /q a.txt,b.txt",
        r#"del "a, b.txt""#,
        "copy a.txt,b.txt",
        r"del x & git log --format=%H,C:\Windows",
        r"echo del x,C:\Windows\win.ini.bak | findstr del",
    ]);
}

#[test]
fn a_cmd_file_command_given_as_arguments_is_judged_without_the_separators_on_their_ends() {
    // `program` + `args` reaches cmd's own command, which takes `C:\Windows,` for `C:\Windows`.
    let judged = |program: &str, args: &[&str]| check_mode(Mode::Safe, program, &c(args), Some(Path::new(r"C:\work\proj")));
    for (program, args) in [
        ("rmdir", &["/s", "/q", r"C:\Windows,"][..]),
        ("del", &["/q", ".,"]),
        ("del", &["/q", r",C:\Windows\win.ini"]),
        ("DEL", &["/q", ";C:/Windows/win.ini"]),
        ("copy", &["a.txt", r"C:\Windows,"]),
        ("move", &["a.txt", r"C:\Windows;"]),
    ] {
        assert!(!judged(program, args).allowed(), "{program} {args:?}");
    }
    for (program, args) in [("del", &["/q", "a.txt,", "b.txt"][..]), ("del", &["/q", "a.txt", ",", "b.txt"]), ("move", &["a.txt,", "out"])] {
        assert_eq!(judged(program, args).level, Level::Allow, "{program} {args:?}");
    }
}

#[test]
fn ln_and_mklink_deny_protected_links_and_hardlink_sources_and_allow_safe_forms() {
    all_denied("refusing to write into", &[
        r"ln -s ./src C:\Windows\System32\x.dll",
        r"ln -sf ./src ~/.ssh/authorized_keys",
        r"ln -sf ./src .git/hooks/pre-commit",
        r"ln -t .git/hooks ./pre-commit",
        r"ln -sft.git/hooks ./pre-commit",
        r"ln --target-directory=.git/hooks ./pre-commit",
        r"ln -sf -- ./src .git/hooks/pre-commit",
        r"cd .git/hooks && ln -s ./pre-commit",
        r"mklink C:\Windows\System32\evil.dll C:\tmp\x.dll",
        r"cmd /c mklink /D C:\Windows\evil C:\tmp",
        r"cmd /c mklink /J .git\hooks C:\tmp\hooks",
        r"cmd /c mklink /J C:\Users\USER\.ssh C:\tmp\ssh",
        r#"mklink "C:\Users\USER\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\evil.bat" C:\tmp\evil.bat"#,
        r"cp evil.sh .git/hooks",
        r"Copy-Item evil.sh -Destination .git\hooks",
    ]);
    all_denied("refusing to hardlink", &[
        r"ln C:\Windows\System32\drivers\etc\hosts ./hosts",
        r"ln -f ~/.ssh/id_rsa ./key",
        r"ln -t ./out .git/hooks/pre-commit",
        r"ln -t./s C:\Windows\System32\drivers\etc\hosts",
        r"ln -S.s C:\Windows\System32\drivers\etc\hosts ./h",
        r"ln -f -- C:\Windows\System32\drivers\etc\hosts ./-s",
        r"mklink /H ./hosts C:\Windows\System32\drivers\etc\hosts",
        r"mklink /H ./key ~/.ssh/id_rsa",
        r"mklink /H ./hook .git\hooks\pre-commit",
    ]);
    all_allowed(&[
        r"ln --help",
        r"ln -s ./a ./b",
        r#"ln -sf "C:\Program Files\Python312\python.exe" ./.venv/python.exe"#,
        r"ln --symbolic C:\Windows\System32\drivers\etc\hosts ./hosts_link",
        r"ln ./a.txt ./b.txt",
        r"ln -t ./sub ./a.txt ./b.txt",
        r"mklink /?",
        r"mklink ./link.txt ./target.txt",
        r#"mklink /D ./py "C:\Program Files\Python312""#,
        r"mklink /J ./junc ./target_dir",
        r"mklink /H ./copy.txt ./orig.txt",
    ]);
}

#[test]
fn new_item_split_path_name_and_hardlink_are_denied_and_safe_values_allowed() {
    all_denied("refusing to write into", &[
        r"New-Item -Path C:\ -Name Windows\System32\evil.dll",
        r"New-Item -Name:C:\Windows\System32\evil.dll",
        r"New-Item -Path .git -Name hooks\pre-commit",
        r"New-Item -Path .git -Name hooks -ItemType Directory",
        r"ni -Path:.\.git -Name:hooks\pre-commit",
        r"ni .git -Name hooks\pre-commit",
        r"New-Item -Path .git\sub -Name ..\hooks\pre-commit",
        r#"New-Item -Path "C:\Users\USER\AppData\Roaming\Microsoft\Windows\Start Menu\Programs" -Name Startup\evil.bat"#,
        r"New-Item -Path ~ -Name .ssh\authorized_keys",
        r"New-Item -Path a,C:\Windows\x.txt",
    ]);
    all_denied("refusing to hardlink", &[
        r"New-Item -ItemType HardLink -Path ./hosts -Value C:\Windows\System32\drivers\etc\hosts",
        r"New-Item -ItemType HardLink -Path ./hosts -Value:C:\Windows\System32\drivers\etc\hosts",
        r"ni -Type:HardLink -Path ./key -Target:~/.ssh/id_rsa",
        r"New-Item -ItemType HardLink -Path ./hook -Value .git\hooks\pre-commit",
    ]);
    all_allowed(&[
        r"New-Item -Path src -Name foo.rs -ItemType File",
        r#"New-Item -Path ./note.txt -Value "see C:\Windows\System32""#,
        r#"New-Item -ItemType SymbolicLink -Path ./py -Value "C:\Program Files\Python312\python.exe""#,
        r"New-Item -ItemType HardLink -Path ./copy.txt -Value ./orig.txt",
    ]);
}
