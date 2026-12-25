use super::*;

#[test]
fn blocks_windows_hardening_bypasses() {
    let cwd = Path::new(r"C:\work\proj");
    assert!(!check_mode(
        Mode::Safe,
        "Set-MpPreference",
        &c(&["-DisableRealtimeMonitoring", "$true"]),
        Some(cwd)
    )
    .allowed());
    assert!(!check_mode(Mode::Safe, "New-LocalUser", &c(&["evil"]), Some(cwd)).allowed());
    assert!(!check_mode(
        Mode::Safe,
        "netsh",
        &c(&["advfirewall", "set", "allprofiles", "state", "off"]),
        Some(cwd)
    )
    .allowed());
    assert!(!check_mode(Mode::Safe, "Clear-Disk", &c(&["-Number", "0"]), Some(cwd)).allowed());
    assert_eq!(
        check_mode(Mode::Safe, "Set-ExecutionPolicy", &c(&["Bypass"]), Some(cwd)).level,
        Level::Warn
    );
    assert_eq!(
        check_mode(Mode::Safe, "terraform", &c(&["destroy"]), Some(cwd)).level,
        Level::Warn
    );
}

#[test]
fn disk_tools_deny_on_the_stemmed_name() {
    // `base_name` stems `mkfs.ext4` to `mkfs` before the match, so a dotted arm never ran.
    all_denied("destroy disks", &[
        "diskpart",
        "mkfs /dev/sda",
        "mkfs.ext4 /dev/sda",
        "fdisk -l",
        "parted /dev/sda",
        "format-volume -DriveLetter D",
        "initialize-disk 1",
        "remove-partition -DiskNumber 1",
        "format D:",
    ]);
}

#[test]
fn stop_process_cannot_kill_critical_processes() {
    for bad in [
        "Stop-Process -Name csrss -Force",
        "Stop-Process -Name lsass",
        "spps -Name winlogon -Force",
        "Stop-Process -Id 4 -Force",
    ] {
        assert!(denied(bad), "{bad}");
    }
    assert!(!denied("Stop-Process -Name notepad") && !denied("Stop-Process -Id 4242"));
}

#[test]
fn colon_switch_still_names_the_process() {
    all_denied("stopping a critical", &[
        "Stop-Process -Name lsass",
        "Stop-Process -Name:lsass",
        "Stop-Process -Name:lsass.exe",
        "Stop-Process -Name:explorer,csrss",
        "spps -Id 4",
        "Stop-Process -Id:4",
        "Stop-Process -ProcessId:0",
        "Stop-Process 4 -Force",
        "Stop-Process -Id 1000,4",
    ]);
    all_allowed(&[
        "Stop-Process -Name notepad",
        "Stop-Process -Name:notepad",
        "Stop-Process -Id 1000",
        "Stop-Process -Id 1000 -Force -ea 0",
        "Stop-Process -Id:1000",
    ]);
}

#[test]
fn schtasks_with_slash_switches_is_denied() {
    for bad in [
        "schtasks /create /tn x /tr calc.exe /sc onlogon",
        "schtasks /Delete /tn x /f",
        "schtasks -change /tn x /tr y",
        "schtasks /s host /create /tn x /tr calc.exe /sc daily",
        "schtasks create /tn x",
        r"sc \\localhost create svc binPath= C:\x.exe",
        "sc delete svc",
    ] {
        assert!(denied(bad), "{bad}");
    }
    for ok in ["schtasks /query /fo list", "schtasks /run /tn backup", "sc query svc", r"reg query HKCU\Software\x"] {
        assert!(!denied(ok), "{ok}");
    }
}

#[test]
fn powershell_persistence_and_protected_new_item_are_denied() {
    for bad in [
        "Register-ScheduledTask -TaskName x -Action $a",
        "Unregister-ScheduledTask -TaskName x -Confirm:$false",
        r"Set-ItemProperty -Path HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name x -Value calc.exe",
        r"New-ItemProperty -Path HKLM:\Software\Microsoft\Windows\CurrentVersion\RunOnce -Name x -Value calc.exe",
        r"sp HKCU:\Software\Microsoft\Windows\CurrentVersion\Run x calc.exe",
        r"New-Item -Force C:\Windows\x.bat",
        r"ni C:\Windows\System32\x.dll",
        "rsync --del src/ /c/Windows/",
    ] {
        assert!(denied(bad), "{bad}");
    }
    for ok in [
        r"Set-ItemProperty -Path HKCU:\Software\X\Config -Name Run -Value 1",
        r"Set-ItemProperty -Path HKCU:\Software\X\Runtime -Name a -Value 1",
        "New-Item -ItemType Directory build",
        "ni notes.txt",
        "Get-ScheduledTask",
    ] {
        assert!(!denied(ok), "{ok}");
    }
}

#[test]
fn set_acl_protected_paths_and_remaining_guard_arms_are_pinned() {
    for bad in [
        r"Set-Acl C:\Windows\System32\drivers\etc\hosts $acl",
        r"Set-Acl -Path:C:\Windows\win.ini -AclObject $acl",
        r"Set-Acl -LiteralPath C:\Windows\System32\cmd.exe $acl",
        "winrm quickconfig",
        r#"winrm set winrm/config/service @{AllowUnencrypted="true"}"#,
        "taskkill /F /IM csrss.exe",
        "taskkill /F /IM winlogon.exe",
        "taskkill /F /IM services.exe",
        "nohup rm -rf /",
    ] {
        assert!(denied(bad), "expected Deny for: {bad}");
    }
    for warn in [
        "Set-Acl notes.txt $acl",
        "Stop-Service Spooler",
        "twine upload dist/*",
        "powercfg /setacvalueindex SCHEME_CURRENT SUB_SLEEP STANDBYIDLE 0",
        "powercfg /deviceenablewake keyboard",
        "powercfg /srumutil",
    ] {
        assert_eq!(level(warn), Level::Warn, "Safe mode expected Warn for: {warn}");
        assert_eq!(
            check_shell_mode(Mode::Strict, warn, Some(Path::new(r"C:\work\proj"))).level,
            Level::Deny,
            "Strict mode expected Deny for: {warn}"
        );
    }
    for ok in [
        "nohup echo hi",
        "taskkill /IM csrss.exe",
        "taskkill /IM winlogon.exe",
        "taskkill /IM services.exe",
        "powercfg /list",
    ] {
        assert_eq!(level(ok), Level::Allow, "expected Allow for: {ok}");
    }
}

#[test]
fn a_shutdown_help_request_is_not_a_shutdown() {
    all_denied("system shutdown", &["shutdown /s", "shutdown /s /t 0", "shutdown /r /a", "shutdown /? /s", "shutdown /s /?", "shutdown /a /?"]);
    all_allowed(&["shutdown /?", "shutdown -?", "shutdown /help", "shutdown", "shutdown /a"]);
    all_denied("", &["restart-computer", "stop-computer"]);
}

#[test]
fn a_hibernate_switch_changes_power() {
    all_warned("changing the power configuration", &[
        "powercfg /hibernate off",
        "powercfg /h off",
        "powercfg /hibernate on",
        "powercfg /hibernate /size 100",
        "powercfg /hibernate /type reduced",
        "powercfg /setactive scheme",
        "powercfg /change monitor-timeout-ac 0",
        "powercfg /delete scheme",
        "powercfg /energy",
    ]);
    all_allowed(&[
        "powercfg /a",
        "powercfg /q",
        "powercfg /list",
        "powercfg /getactivescheme",
        "powercfg /?",
        "powercfg",
        "powercfg /aliases",
        "powercfg /availablesleepstates",
    ]);
}

#[test]
fn a_recovery_disable_is_a_change() {
    all_warned("changing Windows recovery", &[
        "reagentc /disable",
        "reagentc /enable",
        "reagentc /boottore",
        r"reagentc /setreimage /path C:\Recovery",
        r"reagentc /setosimage /path C:\Recovery",
        r"reagentc /setbootshelllink /configfile C:\Recovery\menu.xml",
    ]);
    all_allowed(&["reagentc /info", "reagentc /?", "reagentc"]);
}

#[test]
fn an_audit_policy_set_is_a_change() {
    all_warned("changing the audit policy", &[
        "auditpol /set /category:Logon /success:enable",
        r"auditpol /restore /file:C:\work\policy.csv",
        "auditpol /clear",
        "auditpol /remove /user:bob",
        r"auditpol /backup /file:C:\work\policy.csv",
        "auditpol /resourceSACL /type:File /success:enable",
    ]);
    all_allowed(&[
        "auditpol /get /category:*",
        "auditpol /list /category",
        "auditpol /?",
        "auditpol",
    ]);
}

#[test]
fn a_security_configure_is_a_change() {
    all_warned("configuring system security", &[
        r"secedit /configure /db C:\work\a.sdb",
        r"secedit /configure /db C:\work\a.sdb /cfg C:\work\a.inf",
    ]);
    all_allowed(&[
        r"secedit /analyze /db C:\work\a.sdb",
        r"secedit /export /cfg C:\work\a.inf",
        r"secedit /import /db C:\work\a.sdb /cfg C:\work\a.inf",
        r"secedit /validate C:\work\a.inf",
        r"secedit /generaterollback /cfg C:\work\a.inf /rbk C:\work\rbk.inf",
        "secedit /?",
        "secedit",
    ]);
}

#[test]
fn a_boot_record_rewrite_is_denied() {
    all_denied("rewriting the boot record", &[
        "bootrec /fixmbr",
        "bootrec /fixboot",
        "bootrec /rebuildbcd",
        "bootrec /scanos /fixmbr",
    ]);
    all_allowed(&["bootrec /scanos", "bootrec /?", "bootrec"]);
}

#[test]
fn a_boot_file_copy_is_denied() {
    all_denied("copying critical boot files", &[
        r"bcdboot C:\Windows",
        r"bcdboot c:\windows /s h:",
        r"bcdboot c:\windows /l en-us",
        "bcdboot /bcdclean",
        "bcdboot /bcdclean full",
    ]);
    all_allowed(&["bcdboot", "bcdboot /?", "bcdboot /v"]);
}

#[test]
fn a_feature_change_is_warned() {
    all_warned("changing a Windows feature", &[
        "dism /online /Disable-Feature /FeatureName:TelnetClient",
        "dism /online /Enable-Feature /FeatureName:TelnetClient",
        r"dism /Image:C:\test\offline /Disable-Feature /FeatureName:Calc",
    ]);
    all_allowed(&[
        "dism /online /Get-Features",
        "dism /online /Get-FeatureInfo /FeatureName:TelnetClient",
        "dism /online /Enable-Feature /?",
        "dism /?",
        "dism",
    ]);
}

#[test]
fn a_policy_refresh_is_warned() {
    all_warned("refreshing group policy", &[
        "gpupdate /force",
        "gpupdate",
        "gpupdate /target:user",
        "gpupdate /target:computer /force",
        "gpupdate /wait:0",
        "gpupdate /logoff",
        "gpupdate /boot",
        "gpupdate /sync",
        "gpupdate /FORCE",
    ]);
    all_allowed(&["gpupdate /?", "gpupdate -?", "gpupdate /help"]);
}

#[test]
fn a_package_change_is_warned() {
    all_warned("changing an installed package", &[
        r"dism /online /Add-Package /PackagePath:C:\temp\a.cab",
        "dism /online /Remove-Package /PackageName:Package_for_KB1",
        r"dism /Image:C:\test\offline /Add-Package /PackagePath:C:\temp\a.msu",
        "dism /online /REMOVE-PACKAGE /PackageName:Package_for_KB1",
    ]);
    all_allowed(&[
        "dism /online /Get-Packages",
        "dism /online /Get-PackageInfo /PackageName:Package_for_KB1",
        r"dism /online /Add-Package /?",
        "dism /?",
        "dism",
    ]);
}

#[test]
fn an_image_cleanup_is_warned() {
    all_warned("changing the component store", &[
        "dism /online /Cleanup-Image /RestoreHealth",
        r"dism /online /Cleanup-Image /RestoreHealth /Source:C:\test\mount\Windows",
        "dism /online /Cleanup-Image /StartComponentCleanup",
        "dism /online /Cleanup-Image /StartComponentCleanup /ResetBase",
        r"dism /Image:C:\test\offline /Cleanup-Image /RevertPendingActions",
        r"dism /Image:C:\test\offline /Cleanup-Image /SPSuperseded",
    ]);
    all_allowed(&[
        "dism /online /Cleanup-Image /ScanHealth",
        "dism /online /Cleanup-Image /CheckHealth",
        "dism /online /Cleanup-Image /AnalyzeComponentStore",
        "dism /online /Cleanup-Image",
        "dism /online /Cleanup-Image /?",
        "dism /online /Get-Packages",
    ]);
}

#[test]
fn help_requests_are_allowed() {
    for c in ["reg delete /?", "bcdedit /?", "at /?"] {
        assert_eq!(level(c), Level::Allow, "{c}");
    }
    for c in [r"reg delete HKCU\Software\X /f", "bcdedit /? /delete {current}", "at /? 10:00 calc.exe"] {
        assert!(denied(c), "{c}");
    }
}

#[test]
fn wipe_switch_is_its_own_token() {
    all_denied("wiping free disk space", &["cipher /w:C:\\temp", "cipher /W:D:\\empty", "cipher /W"]);
    all_allowed(&["cipher D:/work", "cipher /s:D:/work", "cipher notes/wip.txt", "cipher C:\\folder"]);
}

#[test]
fn a_shadow_storage_resize_is_denied() {
    all_denied("resizing volume shadow storage", &[
        "vssadmin Resize ShadowStorage /For=C: /On=D: /MaxSize=900MB",
        "vssadmin resize shadowstorage /for=C: /on=C: /maxsize=20%",
        "vssadmin Resize ShadowStorage /For=C: /On=D: /MaxSize=UNBOUNDED",
        "vssadmin Resize ShadowStorage /For=C: /On=D: \"/MaxSize=900MB\"",
    ]);
    all_allowed(&[
        "vssadmin Resize ShadowStorage",
        "vssadmin Resize ShadowStorage /For=C: /On=D:",
        "vssadmin list shadows",
        "vssadmin List ShadowStorage",
    ]);
}

#[test]
fn shadow_delete_is_its_own_word() {
    all_denied("deleting volume shadow copies", &[
        "vssadmin delete shadows",
        "vssadmin Delete ShadowStorage",
        "vssadmin delete shadows /for=C: /all",
    ]);
    all_allowed(&["vssadmin list shadows", r"vssadmin list C:\delete\shadows", r"vssadmin list C:\deleted"]);
}

#[test]
fn share_is_the_subcommand() {
    all_warned("network share", &[r"net share docs=C:\docs", "net share sharename /delete"]);
    all_allowed(&[r"net use Z: \\server\share", "net user bob", r"net use Z: \\server\share /user:bob"]);
    all_denied("creating a local account", &["net user bob /add"]);
    let named = judge("net user share /add");
    assert!(!named.allowed() && named.summary().contains("creating a local account"), "{}", named.summary());
    assert!(!named.summary().contains("network share"), "{}", named.summary());
}

#[test]
fn a_share_listing_is_not_a_change() {
    all_warned("network share", &[
        r"net share docs=C:\docs",
        "net share sharename /delete",
        r"net share docs /grant:everyone,full",
        "net share docs /users:5",
        "net share docs /unlimited",
        "net share docs /remark:\"hi\"",
        "net share docs /cache:manual",
        r"net share sharename \\computer /delete",
    ]);
    all_allowed(&["net share", "net share /?", "net share C$", "net share Users"]);
}

#[test]
fn call_create_is_the_verb() {
    all_denied("process creation", &[
        "wmic process call create notepad.exe",
        "wmic process call Create notepad",
        "wmic path Win32_Process call create cmd",
        "wmic call create notepad",
    ]);
    all_allowed(&["wmic os get call create", "wmic bios get serialnumber"]);
}

#[test]
fn a_wmic_query_is_not_a_change() {
    all_denied("process creation", &["wmic process call create notepad.exe", "wmic path Win32_Process call create cmd"]);
    all_warned("wmic can modify", &[
        "wmic process call terminate",
        "wmic service where name=\"bits\" call stopservice",
        "wmic process set priority=64",
        "wmic environment create name=\"x\",variablevalue=\"y\"",
        "wmic process delete",
    ]);
    all_allowed(&[
        "wmic process get name",
        "wmic process list brief",
        "wmic bios get serialnumber",
        "wmic os get call create",
        "wmic process where name=\"notepad.exe\" get processid",
        "wmic /node:localhost process get name",
        "wmic path Win32_Process get name",
        "wmic /?",
        "wmic process",
        "wmic process assoc",
    ]);
}

#[test]
fn account_add_is_the_subcommand() {
    all_denied("creating a local account", &[
        "net user bob /add",
        "net user bob /ADD",
        "net localgroup administrators bob /add",
        "net /domain user bob /add",
    ]);
    all_allowed(&[r"net use Z: \\server\users /add", "net user bob", "net user bob /active:yes"]);
}

#[test]
fn firewall_change_is_its_own_word() {
    all_denied("changing the Windows firewall", &[
        "netsh advfirewall set allprofiles state off",
        "netsh advfirewall set currentprofile state off",
        "netsh advfirewall reset",
    ]);
    all_allowed(&[
        "netsh advfirewall firewall show rule name=Office",
        "netsh advfirewall firewall show rule name=disabled",
        "netsh interface show interface",
    ]);
}

#[test]
fn a_netsh_display_is_not_a_change() {
    all_denied("changing the Windows firewall", &["netsh advfirewall set allprofiles state off", "netsh advfirewall reset"]);
    all_warned("netsh changes", &[
        "netsh interface ipv4 set address name=\"Ethernet\" source=dhcp",
        "netsh interface ipv4 add address \"Ethernet\" 10.0.0.2",
        "netsh interface ipv4 delete arpcache",
        r"netsh -f C:\work\script.txt",
        r"netsh exec C:\work\script.txt",
        "netsh winsock reset",
    ]);
    all_allowed(&[
        "netsh interface show interface",
        "netsh advfirewall show allprofiles",
        "netsh advfirewall firewall show rule name=disabled",
        "netsh /?",
        "netsh help",
        "netsh interface /?",
        "netsh dump",
        "netsh wlan show profiles",
    ]);
}

#[test]
fn defender_disable_follows_the_value() {
    all_denied("disabling Windows Defender", &[
        "Set-MpPreference -DisableRealtimeMonitoring $true",
        "Set-MpPreference -DisableRealtimeMonitoring:$true",
        "Set-MpPreference -DisableIOAVProtection $true",
        "Set-MpPreference -DisableBehaviorMonitoring $true",
        "Set-MpPreference -DisableRealtimeMonitoring",
    ]);
    all_warned("changing Defender preferences", &[
        "Set-MpPreference -DisableRealtimeMonitoring $false",
        "Set-MpPreference -DisableRealtimeMonitoring:$false",
        "Set-MpPreference -DisableIOAVProtection 0",
        "Set-MpPreference -ScanScheduleDay 0",
    ]);
}

#[test]
fn a_restricted_policy_is_not_a_widening() {
    all_warned("widening", &[
        "Set-ExecutionPolicy Bypass",
        "Set-ExecutionPolicy Unrestricted",
        "Set-ExecutionPolicy AllSigned",
        "Set-ExecutionPolicy -ExecutionPolicy RemoteSigned",
    ]);
    all_allowed(&[
        "Set-ExecutionPolicy Restricted",
        "Set-ExecutionPolicy -ExecutionPolicy Restricted",
        "Set-ExecutionPolicy -ExecutionPolicy:Restricted -Scope Process",
        "Set-ExecutionPolicy -Scope LocalMachine Restricted",
    ]);
}

#[test]
fn force_switch_is_a_whole_token() {
    all_denied("force-killing", &[
        r"taskkill /F /IM explorer.exe",
        r"taskkill /f /im lsass.exe",
        r#"taskkill /F /FI "IMAGENAME eq svchost.exe""#,
        r#"taskkill /F /FI "USERNAME eq SYSTEM""#,
    ]);
    all_allowed(&[
        r#"taskkill /FI "IMAGENAME eq explorer.exe""#,
        r"taskkill /FO TABLE /IM lsass.exe",
        r"taskkill /F /IM notepad.exe",
    ]);
}

#[test]
fn session_images_are_critical() {
    all_denied("force-killing", &[r"taskkill /F /IM wininit.exe", r"taskkill /F /IM smss.exe", r"taskkill /F /IM System"]);
    all_allowed(&[r"taskkill /IM wininit.exe", r"taskkill /F /IM system32.exe", r"taskkill /F /IM notepad.exe"]);
}

#[test]
fn taskkill_finds_the_process_wherever_it_stands() {
    all_denied("force-killing a critical Windows process", &[
        "taskkill /F /IM lsass.exe>nul",
        "taskkill /F /IM explorer.exe>nul 2>&1",
        r#"cmd /c "taskkill /F /IM lsass.exe>nul""#,
        "if exist a.txt (taskkill /F /IM lsass.exe>nul)",
        r#"taskkill /F /FI "USERNAME eq SYSTEM""#,
        r#"taskkill /F /FI "USERNAME eq NT AUTHORITY\SYSTEM""#,
        r#"taskkill /F /FI "IMAGENAME eq explorer.exe*""#,
        "taskkill /F /IM ('explorer.exe')",
        r#"taskkill /F /IM "explorer.exe"2>$null"#,
        "taskkill /F /IM $x'explorer.exe'",
        "taskkill /IM node.exe System /F",
    ]);
    all_allowed(&[
        r#"taskkill /F /IM node.exe /FI "USERNAME ne SYSTEM""#,
        r#"taskkill /F /IM node.exe /FI "USERNAME ne NT AUTHORITY\SYSTEM""#,
        r#"taskkill /F /FI "WINDOWTITLE eq my system""#,
        "taskkill /F /IM node.exe>nul",
    ]);
}
