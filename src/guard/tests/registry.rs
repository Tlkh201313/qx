use super::*;

#[test]
fn a_registry_export_cannot_land_in_a_protected_path() {
    all_denied("refusing to write into the Windows directory", &[
        r"reg export HKLM\Software\Microsoft\Windows\CurrentVersion C:\Windows\backup.reg /y",
        r"reg export HKCU\Software C:\Windows\Temp\app.reg",
        r#"reg export HKCU\Software "C:\Windows\app backup.reg""#,
        r"reg export HKLM\Software ..\..\Windows\backup.reg",
    ]);
    all_allowed(&[
        r"reg export HKCU\Software C:\work\proj\app.reg",
        r"reg export HKCU\Software app.reg",
        "reg export /?",
        "reg export",
        r"reg query HKCU\Software",
        r"reg add HKCU\Software\Vendor\Runtime /v x /d y",
    ]);
}

#[test]
fn a_saved_hive_cannot_land_in_a_protected_path() {
    all_denied("refusing to write into the Windows directory", &[
        r"reg save HKLM\Software C:\Windows\software.hiv",
        r"reg save HKLM\Software C:\Windows\Temp\software.hiv /y",
        r#"reg save HKLM\Software "C:\Windows\software.hiv""#,
        r"reg save HKLM\Software ..\..\Windows\software.hiv",
    ]);
    all_allowed(&[
        r"reg save HKLM\Software C:\work\proj\software.hiv",
        r"reg save HKLM\Software software.hiv",
        "reg save /?",
        "reg save",
        r"reg export HKCU\Software C:\work\proj\app.reg",
    ]);
}

#[test]
fn a_registry_restore_cannot_overwrite_a_key() {
    all_denied("overwriting a registry key", &[
        r"reg restore HKLM\Software\Microsoft\ResKit C:\work\proj\NTRKBkUp.hiv",
        r"reg restore HKCU\Software C:\Windows\a.hiv /reg:64",
        r#"reg restore HKLM\Software "C:\work\proj\app backup.hiv""#,
        r"reg restore HKLM\Software ..\..\backup.hiv",
    ]);
    all_allowed(&[
        "reg restore /?",
        "reg restore",
        r"reg restore HKLM\Software",
        r"reg save HKLM\Software C:\work\proj\software.hiv",
        r"reg query HKCU\Software",
    ]);
}

#[test]
fn a_registry_load_cannot_mount_a_hive() {
    all_denied("loading a registry hive", &[
        r"reg load HKLM\TempHive C:\work\proj\TempHive.hiv",
        r"reg load HKU\Temp C:\Windows\a.hiv /reg:64",
        r#"reg load HKLM\TempHive "C:\work\proj\app backup.hiv""#,
        r"reg load HKU\Temp ..\..\backup.hiv",
    ]);
    all_allowed(&[
        "reg load /?",
        "reg load",
        r"reg load HKLM\TempHive",
        "reg restore /?",
        r"reg query HKCU\Software",
    ]);
}

#[test]
fn a_registry_unload_cannot_detach_a_hive() {
    all_denied("unloading a registry hive", &[
        r"reg unload HKLM\TempHive",
        r"reg unload HKU\Temp",
        r#"reg unload "HKLM\Temp Hive""#,
        r"reg unload HKLM\TempHive /reg:64",
    ]);
    all_allowed(&[
        "reg unload /?",
        "reg unload",
        "reg unload /reg:64",
        r"reg load HKLM\TempHive",
        r"reg query HKCU\Software",
    ]);
}

#[test]
fn a_registry_copy_cannot_write_another_key() {
    all_denied("copying a registry key", &[
        r"reg copy HKLM\Software\MyCo HKLM\Software\MyCo2 /s /f",
        r"reg copy HKLM\Software\MyCo\MyApp HKLM\Software\MyCo\SaveMyApp /s",
        r#"reg copy HKLM\Software\MyCo "HKLM\Software\My Co""#,
        r"reg copy \\ZODIAC\HKLM\Software\MyCo HKLM\Software\MyCo1",
    ]);
    all_allowed(&[
        "reg copy /?",
        "reg copy",
        r"reg copy HKLM\Software\MyCo",
        "reg unload /?",
        r"reg query HKCU\Software",
    ]);
}

#[test]
fn a_registry_import_cannot_apply_a_file() {
    all_denied("importing a registry file", &[
        r"reg import C:\work\proj\a.reg",
        r"reg import AppBkUp.reg /reg:64",
        r#"reg import "C:\work\proj\app backup.reg""#,
        r"reg import ..\..\Windows\backup.reg",
    ]);
    all_allowed(&[
        "reg import /?",
        "reg import",
        "reg import /reg:64",
        r"reg compare HKLM\Software\MyCo HKLM\Software\MyCo2",
        r"reg add HKCU\Software\Vendor\Runtime /v x /d y",
    ]);
}

#[test]
fn a_silent_regedit_import_is_denied() {
    all_denied("silently importing a registry file", &[
        r"regedit /s C:\work\proj\a.reg",
        r"regedit C:\work\proj\a.reg /s",
        r"regedit /S C:\work\proj\a.reg",
        r#"regedit /s "C:\work\proj\app backup.reg""#,
    ]);
    all_allowed(&[
        "regedit",
        "regedit /s",
        r"regedit /e C:\work\proj\out.reg HKCU\Software",
        "reg import /?",
    ]);
}

#[test]
fn a_regedit_file_merge_is_denied() {
    all_denied("importing a registry file", &[
        r"regedit C:\work\proj\a.reg",
        "regedit AppBkUp.reg",
        r#"regedit "C:\work\proj\app backup.reg""#,
        r"regedit ..\..\backup.reg",
    ]);
    all_allowed(&[
        "regedit",
        "regedit /m",
        r"regedit /e C:\work\proj\out.reg HKCU\Software",
        r"regedit /a C:\work\proj\out.reg HKCU\Software",
        "reg import /?",
    ]);
}

#[test]
fn a_regedit_export_cannot_land_in_a_protected_path() {
    all_denied("refusing to write into the Windows directory", &[
        r"regedit /e C:\Windows\out.reg HKCU\Software",
        r"regedit /e C:\Windows\Temp\out.reg",
        r"regedit /a C:\Windows\out.reg HKCU\Software",
        r#"regedit /e "C:\Windows\out file.reg" HKCU\Software"#,
        r"regedit /e ..\..\Windows\out.reg HKCU\Software",
    ]);
    all_allowed(&[
        r"regedit /e C:\work\proj\out.reg HKCU\Software",
        r"regedit /a C:\work\proj\out.reg HKCU\Software",
        "regedit /e",
        "regedit",
    ]);
    all_denied("", &[r"regedit C:\work\proj\a.reg"]);
}

#[test]
fn a_registry_flag_change_is_denied() {
    all_denied("changing registry flags", &[
        r"reg flags HKLM\Software\MyCo SET DONT_VIRTUALIZE",
        r"reg flags HKLM\Software\MyCo\MyApp SET DONT_VIRTUALIZE /s",
        r"reg flags HKLM\Software\MyCo set DONT_SILENT_FAIL",
        r"reg flags HKLM\Software\MyCo SET",
    ]);
    all_allowed(&[
        r"reg flags HKLM\Software\MyCo QUERY",
        "reg flags /?",
        "reg flags",
        r"reg add HKCU\Software\Vendor\Runtime /v x /d set",
        r"reg query HKCU\Software",
    ]);
}
