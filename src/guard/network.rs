//! Downloads, and secrets on their way out.

use super::lex::tokenize;
use super::path::deny_if_protected;
use super::{Call, Decision};

/// Destination file or directory for download tools (`-o`/`-O`/`-P`, long flags, PowerShell `-OutFile`).
pub(super) fn download_output_target<'a>(name: &str, a: &'a str, next: Option<&'a str>) -> Option<&'a str> {
    let l = a.to_ascii_lowercase();
    if let Some((flag, v)) = l.split_once('=') {
        if !v.is_empty()
            && (matches!(flag, "--output" | "--output-document" | "--output-dir" | "--directory-prefix")
                || (flag.len() >= 5 && "-outfile".starts_with(flag)))
        {
            return Some(&a[a.len() - v.len()..]);
        }
    }
    if let Some((flag, v)) = l.split_once(':') {
        if !v.is_empty() && flag.len() >= 5 && "-outfile".starts_with(flag) {
            return Some(&a[a.len() - v.len()..]);
        }
    }
    if matches!(l.as_str(), "--output" | "--output-document" | "--output-dir" | "--directory-prefix")
        || (l.len() >= 5 && "-outfile".starts_with(l.as_str()))
    {
        return next;
    }
    let rest = a.strip_prefix('-')?;
    if rest.starts_with('-') || rest.is_empty() {
        return None;
    }
    let (prefix_ok, targets): (&str, &[char]) = match name {
        "curl" => ("sSLfkiv460G#", &['o']),
        "wget" => ("qnvcrkmS46", &['O', 'P']),
        _ => return None,
    };
    for (idx, ch) in rest.char_indices() {
        if targets.contains(&ch) {
            let after = &rest[idx + ch.len_utf8()..];
            return if after.is_empty() { next } else { Some(after) };
        }
        if !prefix_ok.contains(ch) {
            return None;
        }
    }
    None
}

/// A secret path among a network program's arguments, other than the credential it authenticates with.
pub(super) fn uploads_secret(name: &str, args: &[String]) -> bool {
    let auth: &[&str] = if matches!(name, "ssh" | "scp" | "sftp") {
        &["-i"]
    } else {
        &["--cacert", "--cert", "--key", "--capath", "--proxy-cacert", "-E"]
    };
    let mut skip = false;
    args.iter().any(|a| {
        let own = std::mem::take(&mut skip);
        skip = auth.contains(&a.as_str());
        !own && !skip && !is_url(a) && has_secret_ref(a)
    })
}

pub(super) fn is_download(name: &str) -> bool {
    matches!(name, "curl" | "wget" | "http" | "https" | "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod")
}

/// A bitsadmin command that only lists, monitors, or queries jobs, or prints help.
/// A job name may follow the query. A transfer, a setter, or a service repair still warns.
pub(super) fn bitsadmin_reports(args: &[String]) -> bool {
    let mut saw = false;
    let mut i = 0;
    while i < args.len() {
        let s = args[i].trim_matches('"');
        let lower = s.to_ascii_lowercase();
        match lower.as_str() {
            "/?" | "-?" | "/help" | "-help" | "/list" | "/listfiles" | "/info" | "-info" | "/monitor"
            | "-monitor" => saw = true,
            "/allusers" | "/verbose" | "/refresh" | "/rawreturn" | "-rawreturn" | "/wrap" | "-wrap" | "/nowrap"
            | "-nowrap" => {}
            "/util" | "-util" => match args.get(i + 1).map(|a| a.trim_matches('"').to_ascii_lowercase()).as_deref() {
                Some("/version" | "-version" | "/getieproxy" | "-getieproxy" | "/help" | "-help") => {
                    saw = true;
                    i += 1;
                }
                _ => return false,
            },
            other if other.starts_with("/get") || other.starts_with("-get") => saw = true,
            _ if saw && !s.starts_with('/') && !s.starts_with('-') => {}
            _ => return false,
        }
        i += 1;
    }
    saw
}

pub(super) fn is_network_program(name: &str) -> bool {
    matches!(
        name,
        "curl"
            | "wget"
            | "http"
            | "https"
            | "invoke-webrequest"
            | "invoke-restmethod"
            | "iwr"
            | "irm"
            | "nc"
            | "ncat"
            | "netcat"
            | "socat"
            | "telnet"
            | "ssh"
            | "scp"
            | "sftp"
            | "ftp"
    )
}

pub(super) fn is_url(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://") || l.starts_with("ftp://")
}

/// `.env` as a file name (`.env`, `a/.env.local`, `@.env`, `-T.env`), not a property access (`process.env.HOME`).
pub(super) fn names_dotenv(l: &str) -> bool {
    l.match_indices(".env").any(|(i, _)| {
        let pre = &l[..i];
        let short_flag = pre.starts_with('-')
            && !pre.starts_with("--")
            && pre.len() >= 2
            && pre[1..].bytes().all(|b| b.is_ascii_alphabetic());
        let ok_before = short_flag
            || !pre.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'));
        ok_before && !l[i + 4..].starts_with(|c: char| c.is_alphanumeric())
    })
}

pub(super) fn has_secret_ref(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    names_dotenv(&l)
        || [
        ".envrc",
        ".npmrc",
        ".netrc",
        ".git-credentials",
        ".pypirc",
        ".aws/credentials",
        ".aws\\credentials",
        ".kube/config",
        ".kube\\config",
        ".docker/config.json",
        ".docker\\config.json",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        ".ssh/",
        ".ssh\\",
        "credentials.json",
        ".pem",
    ]
    .iter()
    .any(|n| l.contains(n))
}

pub(super) fn check_ps_exfil(text: &str, d: &mut Decision) {
    let l = text.to_ascii_lowercase();
    let upload = l.contains("downloadstring")
        || l.contains("downloadfile")
        || l.contains("uploadfile")
        || l.contains("uploadstring")
        || l.contains("invoke-restmethod")
        || l.contains("invoke-webrequest")
        || l.contains("net.sockets");
    if !upload {
        return;
    }
    let words = tokenize(text);
    if words.iter().any(|w| !is_url(w) && has_secret_ref(w)) {
        d.deny("PowerShell can upload credentials to the network");
    }
}

pub(super) fn network_rules(call: &Call, d: &mut Decision) {
    let Call { name, args, cwd, .. } = *call;
    match name {
        // Downloads write where `-o`/`-O`/`-P`/`--output*`/`--directory-prefix`/`-OutFile` says.
        "curl" | "wget" | "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod" => {
            for (i, a) in args.iter().enumerate() {
                if let Some(t) = download_output_target(name, a, args.get(i + 1).map(String::as_str)) {
                    deny_if_protected(t, cwd, d);
                }
            }
        }
        "mshta" | "rundll32" | "regsvr32" => {
            d.warn("LOLBin commonly abused for download/execution")
        }
        "bitsadmin" if !bitsadmin_reports(args) => {
            d.warn("LOLBin commonly abused for download/execution");
        }
        _ => {}
    }
}
