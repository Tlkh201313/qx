use super::*;

#[test]
fn a_log_clear_is_denied() {
    all_denied("clearing an event log", &[
        "wevtutil cl System",
        "wevtutil clear-log Application",
        r"wevtutil cl Application /bu:C:\work\a.evtx",
    ]);
    all_allowed(&[
        "wevtutil cl /?",
        "wevtutil el",
        "wevtutil gli System",
        "wevtutil qe System /c:1",
        "wevtutil /?",
        "wevtutil",
    ]);
}

#[test]
fn a_powershell_log_clear_is_denied() {
    all_denied("clearing an event log", &[
        "Clear-EventLog -LogName System",
        "Clear-EventLog System",
        "Clear-EventLog -LogName:System",
        "Clear-EventLog -LogName System -WhatIf:$false",
    ]);
    all_allowed(&[
        "Clear-EventLog -LogName System -WhatIf",
        "Clear-EventLog -WhatIf:$true System",
        "Get-EventLog -LogName System -Newest 1",
        "Clear-EventLog",
    ]);
}

#[test]
fn a_log_configuration_change_is_warned() {
    all_warned("changing an event log", &[
        "wevtutil sl System /rt:false",
        "wevtutil set-log Application /e:false",
        "wevtutil sl /c:config.xml",
    ]);
    all_denied("", &["wevtutil cl System"]);
    all_allowed(&["wevtutil sl /?", "wevtutil gl System", "wevtutil el"]);
}

#[test]
fn a_log_size_limit_is_a_change() {
    all_warned("changing an event log", &[
        "Limit-EventLog -LogName System -MaximumSize 1028KB",
        "Limit-EventLog System -OverflowAction DoNotOverwrite",
        "Limit-EventLog -LogName System -RetentionDays 7",
        "Limit-EventLog -MaximumSize:1028KB System",
        "Limit-EventLog -LogName System -MaximumSize 1028KB -WhatIf:$false",
    ]);
    all_allowed(&[
        "Limit-EventLog -LogName System -MaximumSize 1028KB -WhatIf",
        "Limit-EventLog -WhatIf:$true -MaximumSize 1028KB System",
        "Limit-EventLog",
        "Get-EventLog -LogName System -Newest 1",
    ]);
}

#[test]
fn an_event_manifest_change_is_warned() {
    all_warned("changing an event manifest", &[
        r"wevtutil im C:\Windows\Temp\events.man",
        r"wevtutil install-manifest C:\Windows\Temp\events.man",
        r#"wevtutil im "C:\Windows\Temp\my manifest.man" /rf:C:\Windows\System32\wevtutil.exe"#,
        "wevtutil IM events.man",
        r"wevtutil um C:\Windows\Temp\events.man",
        r"wevtutil uninstall-manifest C:\Windows\Temp\events.man",
    ]);
    all_allowed(&[
        "wevtutil im /?",
        "wevtutil im",
        "wevtutil um /?",
        r"wevtutil im /rf:C:\Windows\System32\wevtutil.exe",
        r"wevtutil epl System C:\work\proj\export.evtx",
        "wevtutil gli System",
        "wevtutil el",
    ]);
}

#[test]
fn an_exported_log_cannot_land_in_a_protected_path() {
    all_denied("refusing to write into the Windows directory", &[
        r"wevtutil epl System C:\Windows\system.evtx",
        r"wevtutil export-log Security C:\Windows\Temp\security.evtx",
        r"wevtutil epl System C:\Windows\system.evtx /ow:true",
        r"wevtutil epl /lf:true C:\work\proj\in.evtx C:\Windows\out.evtx",
        r"wevtutil epl System ..\..\Windows\system.evtx",
    ]);
    all_allowed(&[
        r"wevtutil epl System C:\work\proj\system.evtx",
        r"wevtutil epl System system.evtx",
        "wevtutil epl /?",
        "wevtutil epl System",
        "wevtutil epl",
        "wevtutil gli System",
    ]);
}

#[test]
fn an_archived_log_cannot_land_in_a_protected_path() {
    all_denied("refusing to write into the Windows directory", &[
        r"wevtutil al C:\Windows\system.evtx",
        r"wevtutil archive-log C:\Windows\Temp\security.evtx",
        r"wevtutil al C:\Windows\system.evtx /l:en-US",
        r#"wevtutil al "C:\Windows\system log.evtx""#,
        r"wevtutil al ..\..\Windows\system.evtx",
    ]);
    all_allowed(&[
        r"wevtutil al C:\work\proj\system.evtx",
        r"wevtutil al system.evtx",
        "wevtutil al /?",
        "wevtutil al",
        "wevtutil gli System",
    ]);
}
