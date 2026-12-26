use super::*;

/// The verdict on a line PowerShell runs in a project folder.
fn under_powershell(line: &str) -> Decision {
    check_shell_mode_for(Mode::Safe, line, true, Some(Path::new(r"C:\work\proj")))
}

#[test]
fn a_value_belongs_to_the_parameter_before_it() {
    let words = c(&[
        "a", "-Path", "b", "-LiteralPath:c", "-pa:", "d", "-Recurse", "e", "-ErrorAction", "Stop", "-ea:0", "-Force:$true", "f", "--", "-", "-Path",
    ]);
    let read: Vec<_> = ps_values(&words, &["path", "literalpath"]).collect();
    let positional = |word| ("", word);
    assert_eq!(
        read,
        [positional("a"), ("path", "b"), ("literalpath", "c"), ("path", "d"), positional("e"), positional("f"), ("path", "")]
    );
}

#[test]
fn a_parameter_is_no_value_and_a_switch_may_name_its_own() {
    let read = |words: &[&str]| -> Vec<_> { ps_values(&c(words), &["path"]).map(|(name, value)| format!("{name}={value}")).collect() };
    assert_eq!(read(&["-c rd C:/x", "-c,rd", "-ea", "-Path", "d"]), ["=-c rd C:/x", "=-c,rd", "path=d"]);
    assert_eq!(read(&["-Path", "-Recurse", "a", "-p", "--"]), ["path=", "=a", "path="]);
    assert_eq!(read(&["-PassThru:", "$true", "a", "-Force:", "b", "-exc", "c"]), ["=a", "=b"]);
}

#[test]
fn a_list_is_one_word() {
    let lists = |words: &[&str]| ps_lists(&c(words)).unwrap_or_default();
    assert_eq!(lists(&["a,", "b", "c"]), ["a,b", "c"]);
    assert_eq!(lists(&["a", ",b", ",", "c", "d"]), ["a,b,c", "d"]);
    assert_eq!(lists(&["-Path:a,", "-b,", "c", "d,"]), ["-Path:a,-b,c", "d,"]);
    assert_eq!(ps_lists(&c(&["a,b", "c", "d,"])), None);
}

#[test]
fn a_common_parameter_does_not_hide_the_target() {
    all_denied("takes its targets from a pipe", &[
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Force",
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Force -ErrorAction SilentlyContinue",
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Force -ErrorAction:SilentlyContinue -Exclude *.log",
        // `-f` and `-p` start the names of path parameters, and a flag is no path.
        r"Get-ChildItem C:\Windows -Name | xargs rm -f -r",
        r"Get-Content l.txt | xargs rmdir -p -v",
        "Get-Location; git ls-files | xargs rm -f --",
        r"Get-ChildItem C:\Windows -Name | xargs rm -rf -- -1",
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Fi:* -Recurse -Force",
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Recurse -Fil:x",
        r#"Get-ChildItem C:\Windows | Remove-Item -Recurse -Exclude"a b""#,
        r"Get-ChildItem C:\Windows | Remove-Item -Recurse,x",
        r#"powershell -NoProfile -Command "git ls-files | xargs rm -f -r""#,
    ]);
    // The same verdict for the shell qx picks and the one a caller names.
    for shell in ["auto", "powershell"] {
        assert!(!check_shell(r"Get-ChildItem C:\Windows -Name | xargs rm -f -r", shell, Some(Path::new(r"C:\work\proj"))).allowed());
    }
    all_denied("the Windows directory", &[
        r"Start-Process -ErrorAction Stop cmd '/c rd /s /q C:\Windows'",
        r"Copy-Item ./a.bat C:\Windows\b.bat -OutBuffer 1",
        r"Copy-Item ./a.bat C:\Windows\b.bat -iv log",
        r"Remove-Item -ErrorAction SilentlyContinue C:\Windows",
    ]);
    all_allowed(&[r"Remove-Item build -Recurse -Force -ErrorAction SilentlyContinue", r"Copy-Item a.txt b.txt -ErrorAction Stop"]);
}

#[test]
fn the_rest_of_an_expression_is_no_target() {
    all_denied("an expression qx cannot evaluate", &[
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Recurse -Exclude (gc keep.txt)",
        r"Get-ChildItem C:\Windows | ri -Filter $(gc a.txt)",
        r"Get-ChildItem C:\Windows | ri -Include @(gc a.txt)",
        r"Get-ChildItem C:\Windows | ri -Credential:(New-Object A 'b c')",
        r"Get-ChildItem C:\Windows | Remove-Item -Recurse -Exclude 'a',(gc keep.txt)",
        r"Get-ChildItem C:\Windows | Remove-Item -Exclude $keep,(gc keep.txt)",
        r"Get-ChildItem C:\Windows | Remove-Item -Exclude a.txt,$(gc keep.txt)",
        r"Get-ChildItem C:\Windows | Remove-Item -Exclude 'x)',(gc keep.txt)",
    ]);
    all_allowed(&[
        r"Remove-Item build -Recurse -Confirm:($false)",
        r#"if (Test-Path "New folder (2)") { Remove-Item "New folder (2)" -Recurse -Force }"#,
    ]);
}

#[test]
fn every_spelling_of_a_parameter_names_it() {
    all_denied("the Windows directory", &[
        r"Start-Process -FilePath:cmd -ArgumentList:'/c rd /s /q C:\Windows'",
        r"Start-Process -WorkingDir C:\x cmd '/c rd /s /q C:\Windows'",
        r"Start-Process -File cmd -Arg '/c rd /s /q C:\Windows' -NoNewWindow -Wait",
        r"Copy-Item -d C:\Windows\x.bat -l ./a.bat",
        r"Move-Item -Path: C:\Windows -Destination: D:\x",
        r"Rename-Item -n x -p C:\Windows",
    ]);
}

#[test]
fn a_switch_does_not_swallow_the_path_after_it() {
    all_denied("the Windows directory", &[
        r"echo x | tee -i C:\Windows\x.txt",
        r"echo x | tee -- -infa C:\Windows\x.txt",
        r"Remove-Item -f C:\Windows",
        r"Remove-Item -r -fo C:\Windows",
        r"New-Item -f C:\Windows\x.bat",
        r"Rename-Item -f C:\Windows x",
        r"Set-Content -NoNewline C:\Windows\x.txt hi",
        r"Out-File -Append C:\Windows\x.txt",
    ]);
}

#[test]
fn text_is_judged_as_a_path_but_not_as_a_list() {
    // Which word is the text is not certain: `-Value:'' C:\Windows\x` looks like `-Value: C:\Windows\x`.
    all_denied("refusing to write into the Windows directory", &[r"Set-Content notes.txt -Value C:\Windows"]);
    for text in [r"Set-Content apps.csv 'node,C:\Program Files\nodejs\node.exe'", r"Add-Content -Path log.txt 'moved a.txt, C:\Windows\Temp\x'"] {
        assert_eq!(under_powershell(text).level, Level::Allow, "{text}: {}", under_powershell(text).summary());
    }
    all_denied("refusing to write into the Windows directory", &[r"Set-Content -Value hi -Path C:\Windows\x.txt", r"Set-Content C:\Windows\x.txt -Value hi"]);
}

#[test]
fn a_list_may_have_a_space_after_the_comma() {
    all_allowed(&[r"Move-Item a.txt, b.txt out", r"Move-Item -Path a.txt, b.txt -Destination out", r"Copy-Item a.txt, b.txt out"]);
    all_denied("the Windows directory", &[
        r"Move-Item a.txt, C:\Windows out",
        r"Move-Item -Path a.txt, C:\Windows -Destination out",
        r"Remove-Item a.txt, C:\Windows",
        r"Remove-Item a.txt, -ea ,C:\Windows",
        r"Copy-Item a.txt, b.txt C:\Windows",
        r"Set-Content a.txt, C:\Windows\x.txt hi",
    ]);
    all_denied("your own data", &[
        r"Move-Item .\notes.txt, $HOME\Documents",
        r"Move-Item .\notes.txt ,$HOME\Documents",
        r"Move-Item -Path .\notes.txt, $HOME\Documents D:\backup",
    ]);
    all_denied("a drive root", &[r"Move-Item -Path a.txt, C:\ D:\x"]);
}

#[test]
fn a_quoted_comma_or_a_switch_with_a_value_hides_no_target() {
    all_denied("refusing to write into the Windows directory", &[
        r"Add-Content -Value 'a,' C:\Windows\System32\drivers\etc\hosts",
        r"Out-File -InputObject 'a,' C:\Windows\x.txt",
        r"Copy-Item 'a,' C:\Windows\x.txt",
        r"Set-Content a.txt,C:\Windows\x.txt hi",
        r"Set-Content 'C:\a,b\..\..\Windows\x.txt' hi",
    ]);
    all_denied("Windows Defender", &["Set-MpPreference -ExclusionPath 'a,' -DisableRealtimeMonitoring $true"]);
    all_denied("your own data", &[r"Move-Item -PassThru: $true $HOME\Documents, a.txt", r"Move-Item -Force: $true $HOME\Documents"]);
}

#[test]
fn a_quoted_word_with_a_dash_is_a_value() {
    all_denied("the Windows directory", &[
        r"Copy-Item -LiteralPath '-x' C:\Windows\b.txt",
        r"cpi -Path '-draft.txt' C:\Windows\b.txt",
        r"Copy-Item -Path -1 C:\Windows\b.txt",
        r"$x = '-x'; Copy-Item -Path $x C:\Windows\b.txt",
        r"Add-Content -Value '-ea' C:\Windows\b.txt",
        r"New-Item -Name '-ea' C:\Windows",
    ]);
    all_denied("your own data", &[r"Move-Item -Destination '-out' ~\Documents", r"Rename-Item -NewName '-out' ~\Documents"]);
    all_allowed(&[r"Copy-Item '-Recurse' a.txt b.txt", r"Add-Content -Path vm.options -Value '-ea'"]);
}

#[test]
fn a_program_started_with_a_list_is_judged() {
    all_denied("the Windows directory", &[
        r#"Start-Process powershell -ArgumentList "-NoProfile", "-Command", "Remove-Item C:\Windows -Recurse -Force""#,
        r"Start-Process cmd -ArgumentList '/c', 'rd /s /q C:\Windows'",
        r"Start-Process cmd -ArgumentList @('/c','rd /s /q C:\Windows')",
        r"Start-Process cmd -ArgumentList @('/c', 'rd /s /q C:\Windows')",
        r"Start-Process powershell '-Command Remove-Item C:\Windows -Recurse'",
    ]);
    assert!(!under_powershell(r"start cmd '/c','rd /s /q C:\Windows'").allowed());
    all_denied("system shutdown", &["Start-Process shutdown -ArgumentList '-s'"]);
    all_allowed(&[r"Start-Process notepad -ArgumentList 'a.txt', 'b.txt'"]);
}

#[test]
fn rename_item_has_no_destination() {
    all_denied("refusing to move", &[r"Rename-Item -d C:\Windows old", r"Rename-Item -De $HOME old", r"rni -d ~\Documents old"]);
}

#[test]
fn a_pattern_to_delete_by_is_a_wildcard() {
    all_warned("wildcard deletion", &[r"Remove-Item .\src -Include *.log -Recurse", r"Remove-Item .\build -Filter * -Recurse"]);
}

/// Most of these fool `ps_values`, and PowerShell opens the protected path in most of them.
#[test]
fn a_word_that_can_be_read_two_ways_is_judged_both_ways() {
    all_denied("the Windows directory", &[
        r"Set-Content -Value:'' C:\Windows\System32\drivers\etc\hosts",
        r"$e = ''; Set-Content -Value:$e C:\Windows\x.txt",
        r"Set-Content -Value ''C:\Windows\x.txt",
        r"Add-Content -Value: -ea C:\Windows\x",
        r"Out-File -InputObject:'' C:\Windows\x.txt",
        r"Set-Content -Path (Write-Output -InputObject C:\Windows\x.txt) -Value hi",
        r"New-Item -Value:'' C:\Windows\x.txt",
        r"New-Item -Name -enc C:\Windows",
        r"New-Item -Filter C:\Windows\x.txt",
        r"New-Item -ev '-Value' C:\Windows\x.txt",
        r"Copy-Item '' C:\Windows\x.txt",
        r"Copy-Item -OutVariable '' a C:\Windows\x.txt",
        r"$e = ''; Copy-Item -LiteralPath $e C:\Windows\x.txt",
        r"Copy-Item a -Filter:'' C:\Windows\b.txt",
        r"Copy-Item a -Filter -value C:\Windows\b.txt",
        r"Copy-Item -LiteralPath -draft C:\Windows\b.txt",
        r"Copy-Item -LiteralPath --help C:\Windows\b.txt",
        r"Copy-Item -Path -* C:\Windows",
        r"Copy-Item a (echo -InputObject C:\Windows\b.txt)",
        r"powershell -Command Copy-Item -LiteralPath '-x' C:\Windows\b.txt",
        r"Move-Item -- -infa C:\Windows\b.txt",
        r"Move-Item -'infa' C:\Windows\b.txt",
        r"Start-Process -OutBuffer:'' cmd '/c rd /s /q C:\Windows'",
        r"Start-Process cmd '/c','rd /s /q C:\Windows' -FilePath:C:\",
        r"Copy-Item -NewName a C:\Windows",
        r#"Start-Process powershell -ArgumentList "-NoProfile -Command Set-Content -Value '' C:\Windows\x.txt""#,
    ]);
    all_denied("your own data", &[
        r"Rename-Item -NewName -value ~\Documents",
        r"Rename-Item 'a b' -NewNam ~\Documents",
        r"Move-Item ~\Documents -LiteralPath",
        r"Move-Item ~\Documents -Path: +a",
        r"cd ~\Projects; Push-Location .. -StackName '-s'; Remove-Item -Recurse Documents",
        r"Remove-Item -Recurse -Force -Exclude:'' ~\Documents -fi *",
    ]);
    all_denied("an expression qx cannot evaluate", &["Start-Process rm @(gc list.txt)", "Start-Process rm -ArgumentList @(gc list.txt)"]);
    all_denied("clearing an event log", &["Clear-EventLog -OutBuffer:'' System"]);
    all_denied("Windows Defender", &["Set-MpPreference -OutBuffer:'' -DisableRealtimeMonitoring 1"]);
}

#[test]
fn a_delete_under_powershell_may_be_the_program() {
    for bad in [r"rm.exe -r build -iv 'C:\Windows' -f", r"rm.exe build -rf -iv C:\Windows", r"rm build, '-ov' ,C:\Windows", r"rm -Path:C:\Windows -Recurse"] {
        assert!(!under_powershell(bad).allowed(), "{bad}");
    }
    for ok in ["rm -Path:build -Recurse", "rm build -Recurse -Force -ErrorAction SilentlyContinue", "rm a.txt, b.txt", "rm -fr build", "rd build"] {
        assert_eq!(under_powershell(ok).level, Level::Allow, "{ok}: {}", under_powershell(ok).summary());
    }
}

#[test]
fn a_short_name_is_the_cmdlet_under_powershell() {
    for bad in [
        r"cp -Destination C:\Windows\x.bat -Path ./a.bat",
        r"copy ./a.bat -Destination:C:\Windows\x.bat",
        r"mv -Path:C:\Windows\System32 D:\x",
        r"move -Destination D:\x -LiteralPath C:\Windows",
        r"ren -NewName x -Path:C:\Windows",
        r"sc C:\Windows\x.txt hi",
        "kill -Name lsass",
        "sc delete svc",
        r"cp -t C:\Windows a.txt",
    ] {
        assert!(!under_powershell(bad).allowed(), "{bad}");
    }
    // The shell qx would pick for the line, and the one a caller names, read it the same way.
    let cwd = Path::new(r"C:\work\proj");
    for bad in [
        r"Get-Location; cp -Destination C:\Windows\x.bat -Path ./a.bat",
        r"Get-Location; mv -Path:C:\Windows\System32 D:\x",
        "Get-Location; kill -Name lsass",
        r"Get-Location; sc C:\Windows\x.txt hi",
        r"Get-ChildItem C:\Windows -Recurse | rm -Force -ErrorAction SilentlyContinue",
    ] {
        assert!(!check_shell(bad, "auto", Some(cwd)).allowed(), "{bad}");
        assert!(!check_shell(bad, "powershell", Some(cwd)).allowed(), "{bad}");
    }
    for ok in ["cp -Path a.txt -Destination b.txt -Force", "mv a.txt b.txt -Force", "ren a.txt b.txt", "kill -Name notepad", "sc query svc"] {
        assert_eq!(under_powershell(ok).level, Level::Allow, "{ok}");
    }
}
