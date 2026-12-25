use super::*;

#[test]
fn routes_each_shell_only_syntax_to_a_shell_that_parses_it() {
    // Each PowerShell line below used to run in cmd.exe and die with
    // "'$x' is not recognized"; `ls | head` used to run in cmd.exe and exit 255.
    for (line, want) in [
        ("$x = 1 + 2; $x", "powershell"),
        ("& $env:ComSpec /c echo hi", "powershell"),
        ("& \"C:\\Program Files\\nodejs\\node.exe\" x.js", "powershell"),
        ("[System.IO.Path]::GetFileName(\"C:\\a\\b.txt\")", "powershell"),
        ("$p = \"abc\"; $p.ToUpper()", "powershell"),
        ("try { throw \"boom\" } catch { $_.Exception.Message }", "powershell"),
        ("foreach ($f in $list) { $f }", "powershell"),
        ("$env:USERPROFILE", "powershell"),
        ("if ($a -eq 1) { 'y' }", "powershell"),
        ("Get-CimInstance Win32_Process | Measure-Object", "powershell"),
        ("Get-Content x.log -Tail 5", "powershell"),
        ("$js = @'\nconsole.log(1)\n'@; node x.mjs", "powershell"),
        ("ls src | head -3", "bash"),
        ("cat Cargo.toml | head -5", "bash"),
        ("grep -n \"fn main\" src/main.rs | head -3", "bash"),
        ("git log --oneline | head -3", "bash"),
        ("find src -name \"*.rs\" | wc -l", "bash"),
        ("echo $(date)", "bash"),
        ("rg -n fn src | wc -l", "bash"),
        ("test $(git status --porcelain | wc -l) -ge 0 && echo ok", "bash"),
        ("$(echo git) --version | cat", "bash"),
        ("wsl bash -c \"echo hi\"", "cmd"),
        ("echo bash", "cmd"),
        ("git commit -m \"fix bash\"", "cmd"),
        ("git commit -m \"fix (bash) on C:\\work\\src\"", "cmd"),
        ("cmd /c \"echo hi && bash -c ok\"", "cmd"),
        ("powershell -NoProfile -Command \"1+1; sh -c x\"", "cmd"),
        ("set FOO=1 && bash -c \"echo ok\"", "cmd"),
        ("echo %USERPROFILE% && bash -c \"echo ok\"", "cmd"),
        ("cargo build --release", "cmd"),
        ("git status --short", "cmd"),
        ("echo one && echo two", "cmd"),
        ("dir /b src | findstr /i main", "cmd"),
        ("tasklist | find /i \"explorer\"", "cmd"),
        ("echo hello > out.txt && type out.txt", "cmd"),
        ("git commit -m \"Add Get-Thing support\"", "cmd"),
        ("docker-compose up", "cmd"),
        ("curl -s -w \"%{http_code}\" http://127.0.0.1:9360/", "cmd"),
        ("echo %USERPROFILE%", "cmd"),
        ("powershell -NoProfile -Command \"1+1\"", "cmd"),
        ("node -e \"console.log(1+1)\"", "cmd"),
        ("python -c \"print(1+1)\"", "cmd"),
        ("cargo build\ncargo test", "powershell"),
        ("cargo build\n", "cmd"),
        // What is inside quotes or a heredoc says nothing about the shell. Each of these went to
        // PowerShell, which has no grep and no sed.
        (r#"sed -n 45,54p a.rs; grep -n "\.0,$\|\.unwrap()$" b.rs | head"#, "bash"),
        (r"git ls-files | grep -viE '^src/|\.ttf$|^Cargo\.(toml|lock)$'", "bash"),
        (r"printf 'a\nb\n' | sed '1d;$d'", "bash"),
        (r#"grep -n "\$env\|\$_" src/guard.rs | head"#, "bash"),
        (r#"sed -i 's|(&format!("SHOW {name}"))|("SELECT f($1)")|' a.rs && cargo fmt"#, "bash"),
        ("node - <<'EOF'\ntry { f() } catch (e) { $x }\nEOF", "bash"),
        ("S=out; $S/run.sh", "bash"),
        (r#"powershell -NoProfile -Command "Get-PSDrive C | Select-Object Used"; grep -n x a | head"#, "bash"),
        // An inner `\"` does not end the string, so its `|` and `;` are text too.
        (r#"python -c "print('a|class=\"x|y\"')""#, "cmd"),
        (r#"python -c "a=\"x\";print(a)""#, "cmd"),
        // The script belongs to the PowerShell it names; an outer one would expand `$_` first.
        (r#"powershell -NoProfile -Command "1..3 | ForEach-Object { $_ + 1 }""#, "cmd"),
        // Double quotes do expand PowerShell's own variables.
        (r#"echo "$env:USERPROFILE\x""#, "powershell"),
        (r#"Get-ChildItem "C:\dir\" | Select-Object Name"#, "powershell"),
    ] {
        assert_eq!(pick_shell(line), want, "{line}");
    }
    assert_eq!(pick_shell("python -c \"\nprint(1)\n\""), if resolve::git_bash().is_some() { "bash" } else { "powershell" });
    assert!(build_shell("echo a\necho b", "cmd").is_err());
}

#[test]
fn a_posix_tool_with_a_backslash_glob_goes_to_bash() {
    if resolve::git_bash().is_none() {
        return;
    }
    for (line, want) in [
        (r"ls C:\work\logs\*.tmp", "bash"),
        (r"rm -f logs\*.tmp", "bash"),
        (r"dir /b C:\work\logs\*.tmp", "cmd"),
        (r"del logs\*.tmp", "cmd"),
        (r#"bash -c "node -e \"console.log(1)\"""#, "bash"),
        (r#"echo hi && bash -c "echo ok""#, "bash"),
        (r#"echo hi | bash -c "cat""#, "bash"),
        (r#"bash -c "date +%Y-%m-%d""#, "bash"),
    ] {
        assert_eq!(pick_shell(line), want, "{line}");
    }
}

#[test]
fn what_only_bash_can_read_goes_to_bash() {
    for line in ["python a.py x \\\n  y", "cmd //c \"echo hi\""] {
        assert_eq!(pick_shell(line), "bash", "{line}");
    }
    for line in [
        "for i in 1 2; do echo $i; done",
        "for f in *.py; do echo \"$f\"; done | sort",
        "for i in 1 2\ndo\n  echo \"n $i\"\ndone",
        "if [ -f a.txt ]; then echo yes; else echo no; fi",
        "if test -d x; then $PY a.py; fi",
        "case abc in a*) echo hit;; esac",
        "until true; do echo x; done; echo end",
        "while read -r l; do echo \"$l\"; done < a.txt",
    ] {
        assert_eq!(pick_shell(line), "bash", "{line}");
    }
    for (line, shell) in [
        ("for %i in (1 2) do @echo %i", "cmd"),
        ("if exist a.txt echo there", "cmd"),
        ("do { 'x' } while ($false)", "powershell"),
        ("foreach ($i in 1..2) { $i }; echo done", "powershell"),
        ("if ($true) { 'yes' } else { 'no' }", "powershell"),
        // Windows' own `find` and `sort`, and PowerShell's.
        ("tasklist | find /i \"explorer\"", "cmd"),
        ("sort /r a.txt", "cmd"),
        ("Get-ChildItem | sort -Descending", "powershell"),
        ("gci; 1..3 | sort -desc", "powershell"),
        ("gc a.txt | sort -u; 'x'", "powershell"),
        ("'b','a','b' | sort -u", "powershell"),
        ("@('b','a','b') | sort -nr", "powershell"),
        ("(gc a.txt) -replace 'b','c' | sort -n", "powershell"),
        ("gci *.txt | % Name | sort -r; 'end'", "powershell"),
        // cmd's own words: Bash would fail them and still run the rest.
        ("cd /d sub; find . -name '*.txt'", "powershell"),
        ("cd /d sub && dir /b a.txt | sort -r", "cmd"),
        ("type a.txt | sort -r", "cmd"),
        ("echo %OS% | sort -r", "cmd"),
        ("find . -name a.txt 2>nul", "cmd"),
        ("sort -r a.txt | find /c \"b\"", "cmd"),
        // A bare string is PowerShell's echo.
        (r#""--- a"; python -c "print(\"x\")""#, "powershell"),
        ("set Q=5&& cscript //nologo n.vbs", "cmd"),
        ("cscript //nologo %TEMP%\\n.vbs", "cmd"),
        ("$x = 1; cscript //nologo n.vbs", "powershell"),
        ("& cscript //nologo n.vbs", "powershell"),
        ("Write-Output C:\\ \\\nWrite-Output b", "powershell"),
    ] {
        assert_eq!(pick_shell(line), shell, "{line}");
    }
    assert_eq!(pick_shell("dir \\\\server\\share"), "cmd");
    // One `\"` ends a folder.
    assert_ne!(pick_shell(r#"cd "a\"; ls "b\""#), "bash");
    if resolve::git_bash().is_some() {
        assert!(bash_places_paths("x /tmp/a", "bash") && !bash_places_paths("x a", "bash") && !bash_places_paths("x /tmp/a", "cmd"));
        assert_eq!(pick_shell("sed 's/^b$/B/' < t.txt"), "bash");
        for line in [
            "find . -maxdepth 4 -printf '%y %s %p\\n' | sort -k3",
            "find . -type f -printf '%s\\t%p\\n' | sort -k2; echo ---; find . -type d | sort",
            "find src -name '*.rs'",
            "cd src && find . \\( -name a -o -name b \\) -print",
            "find . -name '*.rs' -exec wc -l {} + | sort -nr | head -5",
            "git ls-files 'x' | sort -nr",
            r#"python -c "import json; print(' '.join(f\"{x['w']}\" for x in [{'w':'a'}]))"; echo"#,
        ] {
            assert_eq!(pick_shell(line), "bash", "{line}");
        }
    }
    assert_eq!(pick_shell("sort < t.txt"), "cmd");
}

#[test]
fn a_script_in_a_here_string_is_saved_not_run() {
    for line in [
        "@'\n#!/bin/bash\n# don't stop\nfor i in 1 2; do\n  echo ran $i\ndone\n'@ | Set-Content run.sh",
        "$s = @'\n# don't stop\nfor i in 1 2; do echo $i; done\n'@\n$s > run.sh",
        "@'\nit's\nif true; then\n  echo x\nfi\n'@ | Out-File run.sh",
        "@\"\nsay \"hi\nfor i in 1 2; do echo x; done\n\"@ | Set-Content run.sh",
        "# it's\nSet-Content run.sh 'for i in 1 2; do echo x; done'",
        "sc run.sh -Value:@'\n# don't stop\nfor i in 1 2; do\n  echo ran $i\ndone\n'@",
        "# don't\n$s = 'for i in 1 2; do echo $i\ndone'",
    ] {
        assert_eq!(pick_shell(line), "powershell", "{line}");
    }
    if resolve::git_bash().is_some() {
        for line in [
            "for a in \"$@\"\ndo\n  ssh root@\"$a\" ls\ndone",
            "for a in x y; do\n  echo \"root@\"\ndone",
            "for a in x y; do\n  [[ $a = b && $c = d ]] && echo y\ndone",
        ] {
            assert_eq!(pick_shell(line), "bash", "{line}");
        }
    }
}
