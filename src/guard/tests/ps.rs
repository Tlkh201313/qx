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
fn a_common_parameter_does_not_hide_the_target() {
    all_denied("takes its targets from a pipe", &[
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Force",
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Force -ErrorAction SilentlyContinue",
        r"Get-ChildItem C:\Windows -Recurse | Remove-Item -Force -ErrorAction:SilentlyContinue -Exclude *.log",
    ]);
    all_denied("the Windows directory", &[
        r"Start-Process -ErrorAction Stop cmd '/c rd /s /q C:\Windows'",
        r"Copy-Item ./a.bat C:\Windows\b.bat -OutBuffer 1",
        r"Copy-Item ./a.bat C:\Windows\b.bat -iv log",
        r"Remove-Item -ErrorAction SilentlyContinue C:\Windows",
    ]);
    all_allowed(&[r"Remove-Item build -Recurse -Force -ErrorAction SilentlyContinue", r"Copy-Item a.txt b.txt -ErrorAction Stop"]);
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
        r"Remove-Item -f C:\Windows",
        r"Remove-Item -r -fo C:\Windows",
        r"New-Item -f C:\Windows\x.bat",
        r"Rename-Item -f C:\Windows x",
        r"Set-Content -NoNewline C:\Windows\x.txt hi",
        r"Out-File -Append C:\Windows\x.txt",
    ]);
}

#[test]
fn text_that_names_a_protected_path_is_written_not_opened() {
    all_allowed(&[
        r"Set-Content notes.txt -Value C:\Windows",
        r#"Add-Content -Path log.txt -Value "C:\Program Files\x was found""#,
        r"Out-File -FilePath log.txt -InputObject C:\Windows",
    ]);
    all_denied("refusing to write into the Windows directory", &[r"Set-Content -Value hi -Path C:\Windows\x.txt", r"Set-Content C:\Windows\x.txt -Value hi"]);
}

#[test]
fn a_list_may_have_a_space_after_the_comma() {
    all_allowed(&[r"Move-Item a.txt, b.txt out", r"Move-Item -Path a.txt, b.txt -Destination out", r"Copy-Item a.txt, b.txt out"]);
    all_denied("the Windows directory", &[
        r"Move-Item a.txt, C:\Windows out",
        r"Move-Item -Path a.txt, C:\Windows -Destination out",
        r"Remove-Item a.txt, C:\Windows",
        r"Copy-Item a.txt, b.txt C:\Windows",
    ]);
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
    for ok in ["cp -Path a.txt -Destination b.txt -Force", "mv a.txt b.txt -Force", "ren a.txt b.txt", "kill -Name notepad", "sc query svc"] {
        assert_eq!(under_powershell(ok).level, Level::Allow, "{ok}");
    }
}
