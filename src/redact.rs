//! Secret redaction for output that goes back to the model.
//!
//! Deliberately conservative: only well-known credential shapes and
//! `key=value` assignments with secret-looking names are touched, so ordinary
//! logs and hashes survive.

const KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "secret_access_key",
    "secret_key",
    "accountkey",
    "sharedaccesskey",
    "_auth",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "access-key",
    "private_key",
    "connectionstring",
    // Joined and hyphenated spellings (`SecretAccessKey`, `privateKey`, `--secret-key`).
    "secretaccesskey",
    "secretkey",
    "secret-key",
    "privatekey",
    "private-key",
    "accesskey",
    "passphrase",
    // Rails and Laravel application keys.
    "secret_key_base",
    "app_key",
    // Application keys of .env files (`RAILS_MASTER_KEY`, `ENCRYPTION_KEY`, `SIGNING_KEY`).
    "master_key",
    "encryption_key",
    "signing_key",
    // Short names that are also ordinary words: see `SHORT_KEYS`.
    "pwd",
    "pass",
];

/// Names so short that they also end other words (`bypass`, `compass`, `OLDPWD`): they count only at
/// a name boundary (start, after a separator, or `dbPass`), never glued to a word or inside an all-caps run.
const SHORT_KEYS: &[&str] = &["pwd", "pass"];

/// Which bytes a token body may hold. A path or a package name must end a token where a real key ends
/// (`i18n/sk-SK/LC_MESSAGES/app.po` is not an `sk-` key): only the wide kinds may hold `/ . + = ~`.
#[derive(Clone, Copy, PartialEq)]
enum Body {
    /// `[A-Za-z0-9_-]`
    Word,
    /// Word, and at least one digit in the body (short prefixes such as `sk-` that open ordinary names).
    WordDigit,
    /// `[A-Za-z0-9]`
    Alnum,
    /// Word and `.`, with a digit (`SG.<id>.<secret>`).
    DottedDigit,
    /// Everything base64 and JWTs use.
    Wide,
}

impl Body {
    fn accepts(self, b: u8) -> bool {
        match self {
            Body::Word | Body::WordDigit => b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'),
            Body::Alnum => b.is_ascii_alphanumeric(),
            Body::DottedDigit => b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'),
            Body::Wide => b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'='),
        }
    }

    fn needs_digit(self) -> bool {
        matches!(self, Body::WordDigit | Body::DottedDigit)
    }

    /// Kinds that scan the same bytes share one cached run.
    fn run_slot(self) -> usize {
        match self {
            Body::Word | Body::WordDigit => 0,
            Body::Alnum => 1,
            Body::DottedDigit => 2,
            Body::Wide => 3,
        }
    }
}

/// (prefix, shortest body, body alphabet)
const PREFIXES: &[(&str, usize, Body)] = &[
    ("sk-", 20, Body::WordDigit),
    ("sk_live_", 16, Body::Word),
    ("sk_test_", 16, Body::Word),
    ("pk_live_", 16, Body::Word),
    ("pk_test_", 16, Body::Word),
    ("rk_live_", 16, Body::Word),
    ("rk_test_", 16, Body::Word),
    ("ghp_", 20, Body::Word),
    ("gho_", 20, Body::Word),
    ("ghu_", 20, Body::Word),
    ("ghs_", 20, Body::Word),
    ("ghr_", 20, Body::Word),
    ("github_pat_", 20, Body::Word),
    ("AKIA", 16, Body::Word),
    ("ASIA", 16, Body::Word),
    ("xoxb-", 10, Body::Word),
    ("xoxp-", 10, Body::Word),
    ("xoxa-", 10, Body::Word),
    ("xoxs-", 10, Body::Word),
    ("xoxe-", 10, Body::Word),
    ("xapp-", 10, Body::WordDigit),
    ("AIza", 30, Body::Word),
    ("ya29.", 30, Body::Wide),
    ("GOCSPX-", 20, Body::Word),
    ("glpat-", 20, Body::Word),
    // GitLab runner, deploy and pipeline-trigger tokens.
    ("glrt-", 20, Body::Word),
    ("gldt-", 20, Body::Word),
    ("glptt-", 20, Body::Word),
    // Groq, xAI, Replicate, Linear: long plain bodies, so `r8_foo` or `lin_api_client` stay readable.
    ("gsk_", 40, Body::Alnum),
    ("xai-", 50, Body::WordDigit),
    ("r8_", 30, Body::Alnum),
    ("lin_api_", 30, Body::Alnum),
    // Real Hugging Face tokens are plain alphanumerics: `hf_hub_download_with_retries` is a name.
    ("hf_", 20, Body::Alnum),
    ("npm_", 20, Body::Alnum),
    ("dop_v1_", 40, Body::Word),
    ("sntrys_", 20, Body::Wide),
    ("SG.", 30, Body::DottedDigit),
    ("hvs.", 24, Body::WordDigit),
    ("hvb.", 24, Body::Word),
    ("shpat_", 20, Body::Alnum),
    ("shpca_", 20, Body::Alnum),
    ("shppa_", 20, Body::Alnum),
    // age / sops private key.
    ("AGE-SECRET-KEY-1", 40, Body::Alnum),
    ("eyJ", 40, Body::Wide),
    // base64 of `-----BEGIN`: kubeconfig `client-key-data`, CI variables (also hides certificates: fail closed).
    ("LS0tLS1CRUdJTi", 40, Body::Wide),
    ("pypi-", 20, Body::Word),
    ("whsec_", 20, Body::Word),
    ("dckr_pat_", 20, Body::Word),
    // Whoever holds a webhook URL can post with it.
    ("hooks.slack.com/services/", 20, Body::Wide),
    ("discord.com/api/webhooks/", 20, Body::Wide),
    ("discordapp.com/api/webhooks/", 20, Body::Wide),
];

use std::borrow::Cow;

/// What `QX_REDACT`, the owner's switch, asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// `off`: never redact.
    Off,
    /// `1` or `on`: redact even what a person reads at a terminal.
    Always,
    /// Redact captured output.
    Captured,
}

impl Mode {
    pub fn parse(setting: Option<&str>) -> Mode {
        match setting {
            Some("off") => Mode::Off,
            Some("1" | "on") => Mode::Always,
            _ => Mode::Captured,
        }
    }
}

pub fn mode() -> Mode {
    Mode::parse(std::env::var("QX_REDACT").ok().as_deref())
}

fn contains_ci(line: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    line.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// A key block that never closes (a source line that merely mentions the header) stops hiding output after this many lines.
const KEY_BLOCK_CAP: usize = 200;

/// Hot path: runs on every captured line, so a clean line allocates nothing.
pub fn redact(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut count = 0usize;
    let mut hidden: Option<usize> = None; // lines swallowed so far inside an open key block
    let mut b64_key = false; // the previous line was a wrapped line of a base64-encoded key
    let mut netrc = false; // inside a `.netrc` entry that spans lines
    let mut lines = input.split('\n').peekable();

    while let Some(line) = lines.next() {
        let nl = if lines.peek().is_some() { "\n" } else { "" };
        // One scan rejects the clean lines. `PRIVATE KEY BLOCK-----` is PGP's spelling.
        let lower = if contains_ci(line, "PRIVATE KEY") { line.to_ascii_lowercase() } else { String::new() };
        let pk = lower.contains("private key-----") || lower.contains("private key block-----");
        let has_begin = pk && key_header(&lower, 0).is_some();
        let has_end = pk && lower.contains("-----end");

        // A header inside an open block is shown too: a search for keys names every file.
        if let Some(n) = hidden.filter(|_| !has_begin) {
            if has_end {
                hidden = None;
                out.push_str(nl);
                continue;
            }
            if n < KEY_BLOCK_CAP {
                hidden = Some(n + 1);
                out.push_str(nl);
                continue;
            }
            hidden = None;
            out.push_str(&format!("[qx] no END line within {KEY_BLOCK_CAP} lines; showing output again\n"));
        }

        // `base64 key.pem` wraps its output: after the line that starts with `LS0tLS1CRUdJTi`
        // (masked below) comes bare key material, which no rule recognizes on its own.
        if b64_key {
            let t = line.trim();
            if is_base64(t) {
                out.push_str("[REDACTED]");
                out.push_str(nl);
                count += 1;
                b64_key = t.len() >= B64_WRAP;
                continue;
            }
            b64_key = false;
        }

        if has_begin {
            // What stands around a key (a diff `+`, a `cat -n` number, the rest of a JSON object) stays, masked
            // like any other text; every key goes, from its header to its END marker.
            let mut at = 0;
            while let Some(begin) = key_header(&lower, at) {
                let mut before = &line[at..begin];
                if hidden.is_some() {
                    // `cat a.pem b` where a.pem is cut short: its last bytes stand before this header, or before
                    // the `{` of a JSON file.
                    before = before.trim_end_matches(is_base64_char);
                    let json = before.trim_start_matches(is_base64_char);
                    before = if json.starts_with('{') { json } else { before };
                }
                if lower[at..begin].contains("-----end") {
                    hidden = None; // the open block ends before this header
                }
                let (before, n) = mask_line(before);
                out.push_str(&before);
                out.push_str("[REDACTED PRIVATE KEY]");
                count += 1 + n;
                let end = lower[begin..].find("-----end").and_then(|e| {
                    let e = begin + e + 8;
                    lower[e..].find("-----").map(|d| e + d + 5)
                });
                // A JSON-encoded key keeps BEGIN and END on one line; a PEM dump
                // spreads them across lines and must stay suppressed until END. A header that
                // is only quoted in source code does not own the lines after it, nor does it end an open block.
                let open = end.is_none() && (hidden.is_some() || starts_block(line, lines.peek().copied()));
                hidden = open.then_some(0);
                at = end.unwrap_or(line.len());
            }
            let (after, n) = mask_line(&line[at..]);
            out.push_str(&after);
            out.push_str(nl);
            count += n;
            continue;
        }

        let (masked, n0) = mask_netrc(line, &mut netrc);
        let (masked, n) = mask_line(&masked);
        count += n0 + n;
        out.push_str(&masked);
        out.push_str(nl);
        b64_key = opens_base64_key(line);
    }
    (out, count)
}

/// Where the next private-key header starts, from `at` on in a lowercased line. A certificate is no secret.
fn key_header(lower: &str, at: usize) -> Option<usize> {
    let private = |(i, header): &(usize, &str)| {
        lower[at + i + header.len()..].split("-----").next().is_some_and(|label| label.contains("private key"))
    };
    lower[at..].match_indices("-----begin").find(private).map(|(i, _)| at + i)
}

/// The narrowest width wrapped base64 comes in (`base64` uses 76, `openssl base64` 64): a shorter
/// line ends the run.
const B64_WRAP: usize = 60;

fn is_base64_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

fn is_base64(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_base64_char)
}

/// A line that ends in a full-width base64 run beginning with `-----BEGIN` encoded.
fn opens_base64_key(line: &str) -> bool {
    let t = line.trim_end();
    t.rfind("LS0tLS1CRUdJTi").is_some_and(|i| t.len() - i >= B64_WRAP && is_base64(&t[i..]))
}

/// The rules that need one line only. Bearer first: masking the word "Bearer" as a key value would hide
/// the anchor and leave the actual token exposed.
fn mask_line(line: &str) -> (Cow<'_, str>, usize) {
    let mut out = Cow::Borrowed(line);
    let mut count = 0usize;
    for rule in [mask_auth, mask_cookies, mask_conn_strings, mask_key_values, mask_tokens] {
        let (masked, n) = rule(&out);
        if n > 0 {
            out = Cow::Owned(masked.into_owned());
            count += n;
        }
    }
    (out, count)
}

/// `.netrc`: `machine host login u password p` on one line, or one keyword per line after `machine host`.
/// An entry opens only when the word after the host is a netrc keyword (or nothing): prose that starts
/// with `default` or `machine` is left alone.
fn mask_netrc<'a>(line: &'a str, active: &mut bool) -> (Cow<'a, str>, usize) {
    const KW: [&str; 4] = ["login", "password", "account", "port"];
    let mut it = line.split_ascii_whitespace().peekable();
    let Some(&first) = it.peek() else {
        *active = false;
        return (Cow::Borrowed(line), 0);
    };
    if first == "machine" || first == "default" {
        it.next();
        if first == "machine" {
            it.next(); // the host
        }
        *active = it.peek().is_none_or(|t| KW.contains(t));
    } else if !(*active && KW.contains(&first)) {
        *active = false;
    }
    if !*active {
        return (Cow::Borrowed(line), 0);
    }
    let mut ranges = Vec::new();
    while let Some(kw) = it.next() {
        if !KW.contains(&kw) {
            break;
        }
        if let Some(v) = it.next() {
            if kw == "password" {
                let at = v.as_ptr() as usize - line.as_ptr() as usize;
                ranges.push((at, at + v.len()));
            }
        }
    }
    mask_ranges(line, ranges)
}

/// `Cookie: a=b; c=d` and `"cookie": "a=b"`: every value. `Set-Cookie: a=b; Path=/`: the first value only,
/// the rest are attributes.
fn mask_cookies(line: &str) -> (Cow<'_, str>, usize) {
    let b = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut p = 0usize;
    while p + 6 <= b.len() {
        if !b[p..p + 6].eq_ignore_ascii_case(b"cookie") {
            p += 1;
            continue;
        }
        let set = p >= 4 && b[p - 4..p].eq_ignore_ascii_case(b"set-");
        let mut k = p + 6;
        while k < b.len() && matches!(b[k], b'"' | b'\'' | b'\\' | b' ' | b'\t') {
            k += 1;
        }
        if b.get(k) != Some(&b':') {
            p += 6;
            continue;
        }
        k += 1;
        while k < b.len() && matches!(b[k], b'"' | b'\'' | b'\\' | b' ' | b'\t') {
            k += 1;
        }
        // The header runs to the end of the line, or to the quote that closes it in JSON or a curl command.
        let end = b[k..].iter().position(|c| matches!(c, b'"' | b'\'' | b'\\')).map_or(b.len(), |i| k + i);
        let mut s = k;
        while s < end {
            let e = b[s..end].iter().position(|&c| c == b';').map_or(end, |i| s + i);
            if let Some(eq) = b[s..e].iter().position(|&c| c == b'=') {
                if e > s + eq + 1 {
                    ranges.push((s + eq + 1, e));
                }
            }
            if set {
                break;
            }
            s = e + 1;
            while s < end && b[s] == b' ' {
                s += 1;
            }
        }
        p = end.max(p + 6);
    }
    mask_ranges(line, ranges)
}

/// Whether a PEM `BEGIN` line without an `END` opens a multi-line key: the header ends its line
/// (whatever a dump put before it: `cat -n` numbers, `grep -n` paths, log timestamps), or the next
/// line carries key material (base64 or a `Proc-Type:` header) after any such prefix.
fn starts_block(line: &str, next: Option<&str>) -> bool {
    let base64 = |s: &str| s.len() >= 16 && is_base64(s);
    line.trim_end().ends_with("-----")
        || next.is_some_and(|n| {
            let n = n.trim();
            let last = n.rsplit(|c: char| c.is_whitespace() || c == ':').next().unwrap_or("");
            n.starts_with("Proc-Type:") || base64(n) || base64(last)
        })
}

/// `postgres://user:password@host` -> `postgres://user:***@host`.
fn mask_conn_strings(line: &str) -> (Cow<'_, str>, usize) {
    let bytes = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut search = 0usize;
    while let Some(pos) = line[search..].find("://") {
        let after = search + pos + 3;
        let mut at = None; // the LAST `@` of the authority: a password may contain `@` or `&`
        let mut k = after;
        while k < bytes.len() {
            let b = bytes[k];
            if b == b'@' {
                at = Some(k);
            } else if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'|' | b'/' | b'?') {
                // Userinfo ends at the path: `http://localhost:4873/@scope/pkg` has no password.
                break;
            }
            k += 1;
        }
        if let Some(a) = at {
            if let Some(colon) = line[after..a].find(':') {
                let start = after + colon + 1;
                if a > start {
                    ranges.push((start, a));
                }
            } else if is_url_token(&bytes[after..a]) {
                ranges.push((after, a)); // `https://<PAT>@dev.azure.com/...`: the token is the user
            }
        }
        search = k.max(after); // resume where the scan stopped: no rescanning a long line per `://`
    }
    mask_ranges(line, ranges)
}

/// A user part that is a token: long, with both letters and digits (`git`, `contoso-engineering-team` are names).
fn is_url_token(u: &[u8]) -> bool {
    u.len() >= 32
        && u.iter().all(|c| is_name_byte(*c))
        && u.iter().any(u8::is_ascii_digit)
        && u.iter().any(u8::is_ascii_alphabetic)
}

/// Where a key name may begin: at a word, or inside `PGPASSWORD` (an all-caps name).
fn key_starts(b: &[u8], s: usize, e: usize) -> bool {
    word_starts(b, s) || (b[s - 1].is_ascii_uppercase() && !b[s..e].iter().any(u8::is_ascii_lowercase))
}

/// A word start, `dbPass` (camelCase) included: never inside `bypass`, `COMPASS` or `OLDPWD`.
fn word_starts(b: &[u8], s: usize) -> bool {
    let Some(&prev) = s.checked_sub(1).map(|i| &b[i]) else {
        return true;
    };
    !prev.is_ascii_alphanumeric() || (prev.is_ascii_lowercase() && b[s].is_ascii_uppercase()) || escaped_break(b, s)
}

/// A short key glued to a longer name: `ansible_ssh_pass`, `db-pass`, `dbPass`.
fn compound_key(b: &[u8], key_at: usize) -> bool {
    let Some(&prev) = key_at.checked_sub(1).map(|i| &b[i]) else {
        return false;
    };
    (matches!(prev, b'_' | b'-') && key_at >= 2 && b[key_at - 2].is_ascii_alphanumeric())
        || (prev.is_ascii_lowercase() && b[key_at].is_ascii_uppercase())
}

/// A JSON escape `\n`, `\t` or `\r` just before `s` (an odd run of backslashes): the text after it starts
/// a new word. `C:\nsk-...` is an escaped backslash and the folder `nsk-...`.
fn escaped_break(b: &[u8], s: usize) -> bool {
    if s < 2 || !matches!(b[s - 1], b'n' | b't' | b'r') {
        return false;
    }
    let mut k = s - 1;
    let mut slashes = 0usize;
    while k > 0 && b[k - 1] == b'\\' {
        slashes += 1;
        k -= 1;
    }
    slashes % 2 == 1
}

/// A value that is a filesystem path: what `PWD=` / `pwd:` print, not a password.
fn value_is_path(v: &[u8]) -> bool {
    let v = v.strip_prefix(b"\\\"").or_else(|| v.strip_prefix(b"\"")).or_else(|| v.strip_prefix(b"'")).unwrap_or(v);
    matches!(v.first(), Some(b'/' | b'~'))
        || v.starts_with(b"./")
        || v.starts_with(b"../")
        || v.starts_with(b"\\\\")
        || (v.len() >= 3 && v[0].is_ascii_alphabetic() && v[1] == b':' && matches!(v[2], b'\\' | b'/'))
}

/// Looks backwards from each `=`/`:` (or the space in `--password x`) for a secret-looking
/// name, so one pass over the line replaces a scan per key.
fn mask_key_values(line: &str) -> (Cow<'_, str>, usize) {
    let b = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    // A flag word opens with `-` after a space or quote (`--password x`, PowerShell's `-Password x`).
    let flags = line.contains("--") || b.windows(2).any(|w| matches!(w[0], b' ' | b'\t' | b'"' | b'\'') && w[1] == b'-');
    // Linear time on hostile lines: separators inside an already-masked value belong to it, a
    // run of spaces is one flag separator, and an unquoted run is scanned once.
    let mut skip_until = 0usize;
    let mut word = (0usize, 0usize);
    // `pass=1024 fail=3` counts tests; `login failed: pass=1024`, `fail2ban` and `max_fail=3` do not.
    let counts = std::cell::LazyCell::new(|| {
        let number = |after: &str| {
            let v = after.trim_start_matches(['"', ':', '=', ' ']);
            v.len() < after.len() && v.starts_with(|c: char| c.is_ascii_digit())
        };
        let low = line.to_ascii_lowercase();
        low.match_indices("fail").any(|(i, w)| (i == 0 || !is_name_byte(b[i - 1])) && number(&low[i + w.len()..]))
    });

    for (p, &sep) in b.iter().enumerate() {
        if p < skip_until {
            continue;
        }
        let flag = sep == b' ' && flags && !(p > 0 && matches!(b[p - 1], b' ' | b'\t'));
        if sep != b'=' && sep != b':' && !flag {
            continue;
        }
        let mut e = p;
        while e > 0 && matches!(b[e - 1], b' ' | b'\t') {
            e -= 1;
        }
        let mut quoted = false;
        if e > 0 && matches!(b[e - 1], b'"' | b'\'') {
            e -= 1; // the key's closing quote: `"password": "x"`
            quoted = true;
            if e > 0 && b[e - 1] == b'\\' {
                e -= 1; // ... inside a JSON string: `{\"password\":\"x\"}`
            }
        }
        let ends_with = |w: &[u8]| e >= w.len() && b[e - w.len()..e].eq_ignore_ascii_case(w);
        let mut short = false;
        let key_at = KEYS.iter().find_map(|k| {
            let kb = k.as_bytes();
            if !ends_with(kb) {
                return None;
            }
            let at = e - kb.len();
            let is_short = SHORT_KEYS.contains(k);
            let ok = match (flag, is_short) {
                (true, true) => flag_word_starts(b, at) && word_starts(b, at),
                (true, false) => flag_word_starts(b, at),
                (false, true) => word_starts(b, at),
                (false, false) => key_starts(b, at, e),
            };
            short = ok && is_short;
            ok.then_some(at)
        })
        // Docker's `"auth": "<base64>"` (a JSON key only: `git auth: done` is prose) and a SAS URL's
        // `&sig=` / `?sig=` (only as a query parameter: `--sig` and `signature=` are not).
        .or_else(|| (quoted && sep == b':' && ends_with(b"\"auth")).then(|| e - 4))
        .or_else(|| (sep == b'=' && e >= 4 && ends_with(b"sig") && matches!(b[e - 4], b'?' | b'&')).then(|| e - 3));
        let Some(key_at) = key_at else {
            continue;
        };
        let name_at = name_start(b, key_at);
        // `auth::token::parses` is a path; in `::set-output name=token::x` the name follows a `=`.
        if sep == b':' && b.get(p + 1) == Some(&b':') && !b[..name_at].ends_with(b"=") {
            continue;
        }
        let arrow = b[p..].starts_with(b"=>");
        // `db_pass=1024` is no count.
        let tally = |v: &[u8]| name_at == key_at && ends_with(b"pass") && v.iter().all(u8::is_ascii_digit);
        let harmless = |v: &[u8]| {
            no_secret(v, if arrow { b':' } else { sep })
                || (tally(v) && *counts)
                // `unrecognized token: "@name"`: a parser quotes source. With a digit it may be a server naming a login token.
                || (sep == b':'
                    && !v.iter().any(u8::is_ascii_digit)
                    && [&b"unexpected token"[..], b"unrecognized token", b"unknown token", b"found token"].iter().any(|w| ends_with(w)))
        };
        // A capitalised `Pass:` / `PASS:` is a test runner's verdict (`--- PASS: TestX`, `Pass: true`);
        // lowercase `pass: x`, `db_pass:`, `dbPass:` and the JSON key `"pass":` are config keys.
        if short && (arrow || sep == b':') && !quoted && !compound_key(b, key_at) && b[key_at..e].iter().any(u8::is_ascii_uppercase) {
            continue;
        }
        let blank = |k: usize| k + b[k..].iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
        // `{\"password\":\"x\"}`: a JSON string inside a string.
        let escaped = |k: usize| b[k..].starts_with(b"\\\"");
        let opens_quote = |k: usize| escaped(k) || matches!(b.get(k), Some(b'"' | b'\''));
        let mut j = blank(p + 1);
        // `"password" => "x"` (Ruby, PHP), `password := "x"` (Go). Without a quote or after a path it is code:
        // `token => token.id`, `Kind::Token => "identifier"`.
        if (arrow || b[p..].starts_with(b":=")) && opens_quote(blank(p + 2)) && !b[..name_at].ends_with(b"::") {
            j = blank(p + 2);
        }
        // `PWD=/c/Users/x`: the shell's working folder.
        if short && value_is_path(&b[j..]) {
            continue;
        }
        if opens_quote(j) {
            // A quoted value is one secret, spaces and `;` included; an unclosed quote runs to the end of
            // the line (fail closed). `password=""` has nothing to mask.
            let start = j + 1 + usize::from(escaped(j));
            let end = if escaped(j) {
                b[start..].windows(2).position(|w| w == b"\\\"").map_or(b.len(), |i| start + i)
            } else {
                let mut k = start;
                while k < b.len() && b[k] != b[j] {
                    k += if b[k] == b'\\' { 2 } else { 1 };
                }
                k.min(b.len())
            };
            if end - start >= 4 && !harmless(&b[start..end]) {
                ranges.push((start, end));
                skip_until = end;
            }
            continue;
        }
        let start = j;
        if word.0 <= start && start < word.1 {
            j = word.1; // inside a run an earlier separator already scanned
        } else {
            while j < b.len() && !matches!(b[j], b' ' | b'\t' | b',' | b';' | b'"' | b'\'' | b'\r' | b'\n' | b'\x0b' | b'\x0c') {
                j += 1;
            }
            word = (start, j);
        }
        // `DB_PASSWORD=ab,cd`: on a line of an .env file or a shell only white space ends the value. The keys in
        // the rest are still judged: `TOKEN=ab;PASSWORD="c d"`. `pass=12,fail=3` is a list of counts.
        let env_line = sep == b'=' && start == p + 1 && matches!(&b[..name_at], b"" | b"export " | b"set ") && !tally(&b[start..j]);
        let end = if env_line { j + b[j..].iter().take_while(|c| !c.is_ascii_whitespace()).count() } else { j };
        // The classifier looks at the start of the value only: scanning all of a long run again for
        // every separator inside it is what made a hostile line quadratic.
        let judged = &b[start..end.min(start + 256)];
        if end - start >= 4 && !is_code_or_prose(b, key_at, sep, start > p + 1, judged, &b[j..]) && !harmless(judged) {
            ranges.push((start, end));
            skip_until = j;
        }
    }

    mask_ranges(line, ranges)
}

/// `--auth-token x`, `-Password x`: the key ends a word that starts with `-` (not `mytoken x` after some flag).
fn flag_word_starts(b: &[u8], key_at: usize) -> bool {
    let w = name_start(b, key_at);
    key_at > w && b[w] == b'-'
}

/// Where the whole name begins that a key ends: `DB_PASSWORD` for `PASSWORD`.
fn name_start(b: &[u8], key_at: usize) -> usize {
    key_at - b[..key_at].iter().rev().take_while(|c| is_name_byte(**c)).count()
}

/// A value that only stands for a secret: no value (`null`), a type, a reference or placeholder
/// (`$(gh auth token)`, `<KEY>`), or the name of what holds it (`self.api_key`, `userPassword`).
/// In doubt the answer is no: a key glued into a word (`mysecretpassword`) is no name.
fn no_secret(v: &[u8], sep: u8) -> bool {
    let v = std::str::from_utf8(v).unwrap_or("").trim_end_matches([')', ',', ';', ']', '}', ':']);
    let low = v.to_ascii_lowercase();
    let empty = matches!(low.as_str(), "none" | "null" | "nil" | "undefined" | "true" | "false");
    let typed = sep != b'='
        && matches!(
            low.split(['[', '<', '(']).next(),
            Some(
                "string" | "str" | "number" | "int" | "integer" | "bool" | "boolean" | "bytes" | "any" | "unknown" | "text"
                    | "varchar" | "object" | "required" | "optional" | "option"
            )
        );
    // No digit: `$UMMER2024` is a password.
    let caps = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_uppercase() || c == b'_');
    // Text of its own may be the secret, so braces may hold names only: not `${X:abc}`, `${X:-abc}`, `${X}abc` or
    // `{{ x | default('abc') }}`. Nor is `$(echo abc)` or `$(cat x)abc` a mere reference.
    let names = |s: &str| s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_. |".contains(&c));
    let reference = v.starts_with("$env:")
        || (v.starts_with("$(") && !v.contains(')') && !low.contains("echo") && !low.contains("printf"))
        || ((v.starts_with("${") || v.starts_with("{{")) && names(v.trim_start_matches(['$', '{']).trim_end_matches([':', '-'])))
        || v.strip_prefix('$').is_some_and(caps)
        || v.strip_prefix('%').and_then(|s| s.strip_suffix('%')).is_some_and(caps);
    // `--token TEXT`, `<your-key>`. A base32 key has 16 capitals or more, and a log prints `<hunter2>`.
    let placeholder = (sep == b' ' && v.len() < 16 && caps(v))
        || (v.starts_with('<') && v.find('>') == Some(v.len() - 1) && !v.bytes().any(|c| c.is_ascii_digit()));
    let name = v.bytes().all(|c| c.is_ascii_alphabetic() || matches!(c, b'_' | b'.'))
        && KEYS.iter().any(|k| low.ends_with(k) && word_starts(v.as_bytes(), v.len() - k.len()));
    empty || typed || reference || placeholder || name
}

/// An unquoted value that is plainly source or a sentence, not a credential: a path or generic
/// (`std::env::var(`, `Option<String>`), or, after another word and without a digit, a bare type or the
/// start of a sentence (`pub token: String`, `error: invalid secret: expected 32 bytes`). A key that opens
/// a line (`password: Welcome`) is a config entry, so its value is always masked.
fn is_code_or_prose(b: &[u8], key_at: usize, sep: u8, spaced: bool, value: &[u8], rest: &[u8]) -> bool {
    // `::`/`<>` mark code only after `name: ` mid-line or `name = `; a glued `KEY=v` or `--flag v` is config.
    let code_form = match sep {
        b':' => !b[..key_at].trim_ascii_end().is_empty(),
        b'=' => spaced,
        _ => false,
    };
    if code_form && (value.windows(2).any(|w| w == b"::") || value.iter().any(|c| matches!(c, b'<' | b'>'))) {
        return true;
    }
    // `token = jwt.sign({ id }, secret)`, `token: &str`, `key = $env:KEY`, `secret = config.secret`: an
    // expression, a reference or a type, never a credential. Only in the spaced forms: a glued
    // `TOKEN=abc(1)` is a config value.
    // A bare `key = value` line (my.cnf, .ini, .properties) is config; `=` reads as an assignment only
    // when the line looks like source.
    if code_form && looks_like_expression(value) && (sep != b'=' || line_looks_like_code(b, key_at)) {
        return true;
    }
    if sep != b':' || value.iter().any(u8::is_ascii_digit) {
        return false;
    }
    let before = &b[..key_at];
    let after_word = before.last().is_some_and(u8::is_ascii_whitespace)
        && before.trim_ascii_end().last().is_some_and(u8::is_ascii_alphanumeric);
    let camel = value[0].is_ascii_uppercase()
        && value.iter().all(u8::is_ascii_alphabetic)
        && value.iter().any(u8::is_ascii_lowercase);
    // A bounded look-ahead: trimming a long whitespace run once per separator was quadratic.
    let sentence = rest.iter().take(256).find(|c| !c.is_ascii_whitespace()).is_some_and(u8::is_ascii_alphanumeric);
    after_word && (camel || sentence)
}

/// Source rather than config: something before the key (`const `, `$`, `self.`, indentation) that is not a
/// `cat -n` / `grep -n` line number, or a statement end (`;`, `)`, `{`). Bounded: runs per separator.
fn line_looks_like_code(b: &[u8], key_at: usize) -> bool {
    if matches!(b.iter().rev().take(256).find(|c| !c.is_ascii_whitespace()), Some(b';' | b')' | b'{')) {
        return true;
    }
    let before = &b[..key_at];
    if before.len() > 256 {
        return true;
    }
    let t = before.trim_ascii_end();
    if t.is_empty() {
        return !before.is_empty(); // indented body vs. a key that opens the line
    }
    let t = t.strip_suffix(b":").or_else(|| t.strip_suffix(b"-")).unwrap_or(t);
    let digits = t.iter().rev().take_while(|c| c.is_ascii_digit()).count();
    let head = &t[..t.len() - digits];
    let numbered = digits > 0 && (head.iter().all(u8::is_ascii_whitespace) || matches!(head.last(), Some(b':' | b'-')));
    !numbered
}

/// A value that is source code: a call or block (`f(x)`, `{id}`), a reference (`&str`, `*p`, `$env:X`,
/// `%X%`), a dotted path (`config.token`) or `self`.
fn looks_like_expression(v: &[u8]) -> bool {
    if v.iter().any(|c| matches!(c, b'(' | b')' | b'{' | b'}')) {
        return true;
    }
    if matches!(v[0], b'&' | b'*') || (v[0] == b'$' && v.len() > 1) || (v[0] == b'%' && v.ends_with(b"%")) {
        return true;
    }
    if v.eq_ignore_ascii_case(b"self") || v.eq_ignore_ascii_case(b"this") {
        return true;
    }
    // `a.b.c` with identifier parts and a lowercase start. Real tokens with dots (JWTs) have a prefix rule.
    let ident = |s: &[u8]| !s.is_empty() && (s[0].is_ascii_alphabetic() || s[0] == b'_') && s.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_');
    let parts: Vec<&[u8]> = v.split(|c| *c == b'.').collect();
    parts.len() >= 2 && v[0].is_ascii_lowercase() && parts.iter().all(|p| ident(p)) && v.len() < 64
}

fn mask_ranges(line: &str, mut ranges: Vec<(usize, usize)>) -> (Cow<'_, str>, usize) {
    if ranges.is_empty() {
        return (Cow::Borrowed(line), 0);
    }
    ranges.sort();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
        }
        merged.push((s, e));
    }
    let mut out = String::with_capacity(line.len());
    let mut pos = 0usize;
    for (s, e) in &merged {
        out.push_str(&line[pos..*s]);
        out.push_str("***");
        pos = *e;
    }
    out.push_str(&line[pos..]);
    (Cow::Owned(out), merged.len())
}

/// First byte of every entry in `PREFIXES` (a test keeps the two in sync), so
/// most bytes skip the prefix table entirely.
fn is_prefix_start(b: u8) -> bool {
    matches!(b, b's' | b'p' | b'r' | b'g' | b'A' | b'x' | b'y' | b'h' | b'n' | b'd' | b'S' | b'e' | b'L' | b'w' | b'G' | b'l')
}

fn mask_tokens(line: &str) -> (Cow<'_, str>, usize) {
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut copied = 0usize;
    let mut count = 0usize;
    let mut i = 0usize;
    // The body run last scanned per alphabet (start, end, last digit): every prefix inside a run
    // ends at the same place, so a line of `npm_.npm_.…` is scanned once, not once per prefix.
    let mut runs = [(0usize, 0usize, None::<usize>); 4];

    while i < bytes.len() {
        if is_prefix_start(bytes[i]) {
            // `risk-assessment` is not an `sk-` key: a token starts at a word edge.
            let edge = i == 0 || !is_name_byte(bytes[i - 1]) || escaped_break(bytes, i);
            // The table scan is the costly part: run it only at a word edge.
            if let Some((plen, min, body)) = if edge { prefix_at(bytes, i) } else { None } {
                let from = i + plen;
                let slot = body.run_slot();
                if !(runs[slot].0 <= from && from <= runs[slot].1) {
                    let mut j = from;
                    let mut digit = None;
                    while j < bytes.len() && body.accepts(bytes[j]) {
                        if bytes[j].is_ascii_digit() {
                            digit = Some(j);
                        }
                        j += 1;
                    }
                    runs[slot] = (from, j, digit);
                }
                let (_, j, digit) = runs[slot];
                // `eyJ` opens ordinary base64 JSON too: a JWT has a header and a payload.
                let jwt = bytes[i] != b'e' || {
                    let mut parts = bytes[from..j].split(|&c| c == b'.');
                    parts.next().is_some_and(|p| !p.is_empty()) && parts.next().is_some_and(|p| !p.is_empty())
                };
                if jwt && j - from >= min && (!body.needs_digit() || digit.is_some_and(|d| d >= from)) {
                    out.push_str(&line[copied..from]);
                    out.push_str("***");
                    count += 1;
                    copied = j;
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    if count == 0 {
        return (Cow::Borrowed(line), 0);
    }
    out.push_str(&line[copied..]);
    (Cow::Owned(out), count)
}

fn prefix_at(bytes: &[u8], i: usize) -> Option<(usize, usize, Body)> {
    for (p, min, body) in PREFIXES {
        let pb = p.as_bytes();
        if i + pb.len() <= bytes.len() && &bytes[i..i + pb.len()] == pb {
            return Some((pb.len(), *min, *body));
        }
    }
    None
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// `Bearer <token>` anywhere in the line, and `Basic <base64>` when the line is an Authorization header.
fn mask_auth(line: &str) -> (Cow<'_, str>, usize) {
    let bytes = line.as_bytes();
    let basic = contains_ci(line, "authorization");
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (scheme, min) in [("bearer ", 12), ("basic ", 8)] {
        if scheme == "basic " && !basic {
            continue;
        }
        let n = scheme.len();
        // `pallbearer` is not a scheme: a scheme starts at a word edge.
        let edge = |p: usize| p == 0 || !bytes[p - 1].is_ascii_alphanumeric();
        // In an Authorization header any credential is one, however short.
        let min = if basic { 1 } else { min };
        for pos in (0..bytes.len().saturating_sub(n - 1)).filter(|&p| edge(p) && bytes[p..p + n].eq_ignore_ascii_case(scheme.as_bytes())) {
            let start = pos + n;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_graphic() && !matches!(bytes[end], b'"' | b'\'') {
                end += 1;
            }
            if end - start >= min {
                ranges.push((start, end));
            }
        }
    }
    if basic {
        // Any other scheme (`Token x`, `Bot x`, `ApiKey x`, ...) in the header or its JSON / curl spelling.
        let mut p = 0usize;
        while p + 13 <= bytes.len() {
            if !bytes[p..p + 13].eq_ignore_ascii_case(b"authorization") {
                p += 1;
                continue;
            }
            let skip = |mut k: usize| {
                while k < bytes.len() && matches!(bytes[k], b'"' | b'\'' | b'\\' | b' ' | b'\t') {
                    k += 1;
                }
                k
            };
            let mut k = skip(p + 13);
            p += 13;
            if bytes.get(k) != Some(&b':') {
                continue;
            }
            k = skip(k + 1);
            let scheme_end = k + bytes[k..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
            let scheme = &bytes[k..scheme_end];
            if scheme.is_empty() || bytes.get(scheme_end) != Some(&b' ') || scheme.eq_ignore_ascii_case(b"bearer") || scheme.eq_ignore_ascii_case(b"basic") {
                continue;
            }
            let start = scheme_end + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_graphic() && !matches!(bytes[end], b'"' | b'\'' | b'\\') {
                end += 1;
            }
            // A digit rules out prose (`Authorization: Requested resource unavailable`).
            if end - start >= 8 && bytes[start..end].iter().any(u8::is_ascii_digit) {
                ranges.push((start, end));
            }
            p = end.max(p);
        }
    }
    mask_ranges(line, ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_api_keys() {
        let (s, n) = redact("OPENAI_KEY=sk-abcdefghijklmnopqrstuvwxyz0123\n");
        assert!(s.contains("OPENAI_KEY="));
        assert!(!s.contains("abcdefghijklmnopqrstuvwxyz"));
        assert_eq!(n, 1);
    }

    #[test]
    fn masks_password_assignment() {
        let (s, n) = redact("password=hunter2hunter2\nuser=bob\n");
        assert!(!s.contains("hunter2hunter2"));
        assert!(s.contains("user=bob"));
        assert_eq!(n, 1);
    }

    #[test]
    fn masks_bearer_tokens() {
        let (s, n) = redact("Authorization: Bearer abcdefghijklmnopqrstuvwxyz\n");
        assert!(!s.contains("abcdefghijklmnopqrstuvwxyz"));
        assert!(n >= 1);
    }

    #[test]
    fn audit_redaction_cases() {
        // Text after an inline key stays.
        let (s, _) = redact(r#"{"k":"-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----\n","result":42}"#);
        assert!(s.contains(r#""result":42"#) && !s.contains("MIIE"), "{s}");
        // Short credentials in an Authorization header and short cookies are masked.
        for (line, secret) in [("Authorization: Bearer abc", "abc"), ("Authorization: Basic dTpw", "dTpw"), ("Cookie: sid=abc", "abc")] {
            assert!(!redact(line).0.contains(secret), "{line}");
        }
        // `;` may sit in a URI password.
        assert!(!redact("postgres://alice:pa;ss@db/app").0.contains("pa;ss"));
        // `bearer` inside a word is not a scheme.
        assert_eq!(redact("pallbearer responsibilities include lifting").0, "pallbearer responsibilities include lifting");
        // `eyJ` base64 JSON without JWT dots stays; a JWT is masked.
        let b64 = "eyJuYW1lIjoiYWxpY2UiLCJyb2xlIjoiYWRtaW4iLCJ0ZWFtIjoiY29yZSJ9";
        assert_eq!(redact(b64).0, b64);
        assert!(!redact("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig").0.contains("eyJzdWIi"));
    }

    #[test]
    fn masks_private_key_blocks() {
        let input = "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----\nafter\n";
        let (s, n) = redact(input);
        assert!(!s.contains("MIIEow"));
        assert!(s.contains("before"));
        assert!(s.contains("after"));
        assert_eq!(n, 1);
    }

    #[test]
    fn masks_single_line_json_private_key() {
        let input =
            "{\"private_key\": \"-----BEGIN PRIVATE KEY-----\\nMIIEvQ\\n-----END PRIVATE KEY-----\\n\"}\nnext\n";
        let (s, n) = redact(input);
        assert!(!s.contains("MIIEvQ"));
        assert!(s.contains("next"));
        assert_eq!(n, 1);
    }

    #[test]
    fn masks_connection_string_passwords() {
        let (s, n) = redact("postgres://alice:s3cr3tpassword@db.example:5432/app\n");
        assert!(s.contains("alice"));
        assert!(!s.contains("s3cr3tpassword"));
        assert_eq!(n, 1);
    }

    #[test]
    fn masks_jwts() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let (s, _) = redact(&format!("token={jwt}\n"));
        assert!(!s.contains(jwt));
    }

    #[test]
    fn leaves_normal_output_alone() {
        let input = "Compiling tokenizers v0.15.2\nprice: 10.50\nrisk-assessment done\n";
        let (s, n) = redact(input);
        assert_eq!(s, input);
        assert_eq!(n, 0);
    }

    #[test]
    fn prefix_start_table_matches_prefixes() {
        for (p, ..) in PREFIXES {
            assert!(is_prefix_start(p.as_bytes()[0]), "{p}");
        }
    }

    #[test]
    fn key_value_forms() {
        let (s, n) = redact("PASSWORD = hunter2xyz and client_secret:\"abcd1234\" x-token=abc key: value\nnopassword=abcdefgh\n");
        assert_eq!(n, 2, "{s}");
        assert!(s.contains("PASSWORD = ***") && s.contains("client_secret:\"***\""));
        assert!(s.contains("nopassword=abcdefgh")); // key must start at a word boundary
        assert!(s.contains("x-token=abc")); // value under 4 bytes is not a secret
    }

    #[test]
    fn masks_json_and_compound_secret_keys() {
        for (line, secret) in [
            (r#"{"password": "hunter2hunter2", "user": "bob"}"#, "hunter2hunter2"),
            (r#"{"api_key":"abcdef0123456789"}"#, "abcdef0123456789"),
            ("PGPASSWORD=hunter2xyz psql", "hunter2xyz"),
            ("DJANGO_SECRET_KEY=abcd1234wxyz", "abcd1234wxyz"),
            (r#"{"accessToken":"abcd1234wxyz"}"#, "abcd1234wxyz"),
            ("//registry.npmjs.org/:_authToken=abcd1234wxyz", "abcd1234wxyz"),
            ("//registry.npmjs.org/:_auth=abcd1234wxyz", "abcd1234wxyz"),
            ("Authorization: Basic dXNlcjpwYXNzd29yZA==", "dXNlcjpwYXNzd29yZA=="),
            ("DefaultEndpointsProtocol=https;AccountKey=abcd1234wxyz==;", "abcd1234wxyz"),
            ("Endpoint=sb://x;SharedAccessKey=abcd1234wxyz", "abcd1234wxyz"),
            ("mytool --password hunter2xyz --verbose", "hunter2xyz"),
        ] {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line} -> {s}");
        }
        assert_eq!(redact("Basic usage of the tool: see docs").0, "Basic usage of the tool: see docs");
        assert!(redact("nopassword=abcdefgh").0.contains("abcdefgh"));
    }

    #[test]
    fn paths_branches_and_env_names_are_not_secrets() {
        for ok in [
            "On branch feature/risk-assessment-engine-refactor",
            "src/disk-usage-monitor-service.ts",
            "npm_package_dependencies_left_pad_version=1.3.0",
            "PWD=/c/Users/x/project",
            "fetching http://localhost:4873/@scope/pkg/-/pkg-1.0.0.tgz",
        ] {
            assert_eq!(redact(ok), (ok.to_string(), 0), "{ok}");
        }
        assert!(!redact("export NPM=npm_abcdefghijklmnopqrstuvwxyz0123456789").0.contains("abcdefghijklmnop"));
        assert!(!redact("url sk-abcdefghijklmnopqrstuvwxyz0123").0.contains("abcdefghijklmnop"));
    }

    #[test]
    fn a_key_header_in_source_does_not_hide_the_rest() {
        let (s, _) = redact("let hdr = \"BEGIN PRIVATE KEY\";\nnext line\n");
        assert!(s.contains("next line"));
        let open = format!("-----BEGIN PRIVATE KEY-----\n{}tail-marker\n", "AAAA\n".repeat(300));
        let (s, n) = redact(&open);
        assert_eq!(n, 1);
        assert!(s.matches("AAAA").count() == 100 && s.contains("no END line") && s.contains("tail-marker"), "{s}");
    }

    #[test]
    fn pgp_blocks_and_quoted_values_are_masked_whole() {
        let pgp = "-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQdGBGabcdef\n-----END PGP PRIVATE KEY BLOCK-----\nafter\n";
        let (s, n) = redact(pgp);
        assert!(n == 1 && !s.contains("lQdGBG") && s.contains("after"), "{s}");
        for (line, secret) in [
            (r#"password="correct horse; battery""#, "horse"),
            (r#"password = "correct horse battery staple""#, "staple"),
            ("secret='my long passphrase here'", "passphrase"),
            (r#"mytool --password "correct horse" --v"#, "horse"),
            (r#"{"token": "ab cd\" ef gh"}"#, "ef gh"),
            ("password=\"unclosed secret words", "words"),
        ] {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line} -> {s}");
        }
        assert_eq!(redact(r#"password="" next=abcdefgh"#).1, 0); // an empty quoted value masks nothing
    }

    #[test]
    fn source_code_and_error_text_after_a_key_name_survive() {
        for ok in [
            "pub token: String,",
            "pub password: Option<String>,",
            "let secret = std::env::var(\"SECRET_KEY\")?;",
            "error: invalid secret: expected 32 bytes",
            "Unexpected token: ExpiredSignature",
        ] {
            assert_eq!(redact(ok), (ok.to_string(), 0), "{ok}");
        }
        // a key that opens the line, or a value with a digit, is still a credential
        // glued `KEY=value` and `--flag value` are config even when the value holds `::` or `<>`
        for line in [
            "password: Welcome",
            "  token: abcdefgh",
            "db password: hunter2xyz",
            "api secret=Welcome",
            "password=a>b1234",
            "DB_PASSWORD=Ab12<Cd34xyz",
            "token=a::b1234",
            "api_key=abcd>efghijkl",
            "x --password a>b1234",
            "password: a>b1234",
        ] {
            let (s, n) = redact(line);
            assert!(n == 1 && s.contains("***"), "{line} -> {s}");
        }
    }

    #[test]
    fn every_bearer_is_masked_and_long_urls_are_linear() {
        let (s, n) = redact("a Bearer aaaaaaaaaaaaaaaa b Bearer bbbbbbbbbbbbbbbb");
        assert!(n == 2 && !s.contains("aaaaaaaa") && !s.contains("bbbbbbbb"), "{s}");
        let long = "://".repeat(100_000);
        let t = std::time::Instant::now();
        let _ = redact(&long);
        assert!(t.elapsed().as_secs() < 2, "quadratic scan: {:?}", t.elapsed());
    }

    #[test]
    fn masks_joined_secret_names() {
        for (line, secret) in [
            (r#"{"SecretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"}"#, "wJalrXUtnFEMI"),
            ("secretKey: 'abcd1234wxyz'", "abcd1234wxyz"),
            ("privateKey=abcd1234wxyz", "abcd1234wxyz"),
            ("accessKey=abcd1234wxyz", "abcd1234wxyz"),
            ("PASSPHRASE=hunter2xyz", "hunter2xyz"),
        ] {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line} -> {s}");
        }
    }

    #[test]
    fn masks_secrets_inside_escaped_json_strings() {
        let line = r#"{\"password\":\"hunter2hunter2\",\"user\":\"bob\"}"#;
        let (s, n) = redact(line);
        assert!(n >= 1 && !s.contains("hunter2hunter2") && s.contains("bob"), "{s}");
    }

    #[test]
    fn masks_flags_whose_name_ends_in_a_secret_word() {
        for (line, secret) in [
            ("mytool --auth-token abcd1234wxyz", "abcd1234wxyz"),
            ("mysql --db-password hunter2xyz --verbose", "hunter2xyz"),
        ] {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line} -> {s}");
        }
        // a word that merely ends in a key name is not a flag
        assert_eq!(redact("run --x mytoken abcd1234wxyz").1, 0);
    }

    #[test]
    fn repeated_keys_and_space_runs_are_linear() {
        let t = std::time::Instant::now();
        let _ = redact(&"token=".repeat(40_000));
        let _ = redact(&format!("--{}x", " ".repeat(100_000)));
        assert!(t.elapsed().as_secs() < 1, "quadratic scan: {:?}", t.elapsed());
    }

    #[test]
    fn masks_url_passwords_that_contain_at_or_ampersand() {
        for (line, secret) in [
            ("mongodb://admin:p@ssw0rdSecret@db.example/app", "ssw0rdSecret"),
            ("postgres://u:pa&ss1234@h/db", "pa&ss1234"),
            // `#` is a legal password character; it must not end the userinfo scan.
            ("postgres://app:s3cr#etPass@db/x", "s3cr#etPass"),
        ] {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line} -> {s}");
        }
        // no password: nothing to mask
        assert_eq!(redact("ssh://git@github.com:22/org/repo").1, 0);
        // a fragment after a host with no password is not a password either
        assert_eq!(redact("https://example.com/docs#section").1, 0);
    }

    #[test]
    fn wrapped_base64_of_a_key_is_hidden_to_its_last_line() {
        let first = format!("LS0tLS1CRUdJTi{}", "A".repeat(62));
        let text = format!("{first}\n{}\nd0VBQVFB\ndone\n", "QUFC".repeat(19));
        let (s, n) = redact(&text);
        assert!(!s.contains("QUFC") && !s.contains("d0VBQVFB") && !s.contains("AAAA"), "{s}");
        assert_eq!((s.lines().last(), n), (Some("done"), 3));
        // A key on one line (kubeconfig) does not hide the line after it unless that is base64.
        let (s, _) = redact(&format!("client-key-data: {first}\nuser: me\n"));
        assert!(s.ends_with("user: me\n"), "{s}");
    }

    #[test]
    fn common_credential_files_are_masked() {
        for (line, secret) in [
            ("    client-key-data: LS0tLS1CRUdJTiBSU0EgUFJJVkFURSBLRVktLS0tLQpNSUlFb3dJQkFBS0NBUUVB", "LS0tLS1CRUdJTiBSU0EgUFJJVkFU"),
            (r#"{"auths":{"r.io":{"auth":"dXNlcjpwYXNzd29yZA=="}}}"#, "dXNlcjpwYXNzd29yZA"),
            ("SECRET_KEY_BASE=0123456789abcdef0123456789abcdef", "0123456789abcdef0123"),
            ("APP_KEY=base64:Zm9vYmFyYmF6cXV4cXV1eHF1dXhxdXV4cXV1", "Zm9vYmFyYmF6cXV4"),
            ("https://acct.blob.core.windows.net/c/x?sv=2022-11-02&sig=AbCdEf0123456789AbCdEf0123%3D", "AbCdEf0123456789"),
            ("TWINE_PASSWORD=pypi-AgEIcHlwaS5vcmcCJGE0ZjU2ZjFjLWE5ZWQ", "AgEIcHlwaS5vcmcCJGE0"),
            ("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw", "MfKQ9r8GKYqrTwjUPD8I"),
            ("dckr_pat_2b3e36beeb386dfdaacb9b46004ccb7c", "2b3e36beeb386dfdaacb"),
        ] {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line} -> {s}");
        }
        // `auth` is only a secret as a JSON value; prose and flags around it stay.
        assert_eq!(redact("git auth: done").1, 0);
        assert_eq!(redact("see ?q=x&signature=y and &sig=z").1, 0);
    }

    #[test]
    fn token_and_whitespace_runs_stay_linear() {
        let t = std::time::Instant::now();
        let _ = redact(&"npm_.".repeat(200_000));
        let _ = redact(&format!("x{}{}z", "\x0ctoken:a".repeat(50_000), " ".repeat(500_000)));
        assert!(t.elapsed().as_secs() < 2, "quadratic scan: {:?}", t.elapsed());
    }

    #[test]
    fn a_begin_line_keeps_its_prefix() {
        let (s, _) = redact("+    -----BEGIN RSA PRIVATE KEY-----\n+    MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0t\n+    -----END RSA PRIVATE KEY-----\n+  password_file: /etc/x\n");
        assert!(s.starts_with("+    [REDACTED PRIVATE KEY]"), "{s:?}");
        assert!(!s.contains("MIIEow") && s.contains("password_file"), "{s:?}");
    }

    #[test]
    fn a_private_key_dumped_with_a_per_line_prefix_is_still_hidden() {
        // `cat -n`, `grep -n` / `rg -n` and `docker logs -t` all put something before every line.
        let body = "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV6ffAt0gun";
        for (begin, mid, end) in [
            ("     1\t-----BEGIN RSA PRIVATE KEY-----", format!("     2\t{body}"), "     3\t-----END RSA PRIVATE KEY-----"),
            ("k.pem:1:-----BEGIN RSA PRIVATE KEY-----", format!("k.pem:2:{body}"), "k.pem:3:-----END RSA PRIVATE KEY-----"),
            (
                "2026-10-21T22:00:00.1Z -----BEGIN PRIVATE KEY-----",
                format!("2026-10-21T22:00:01.2Z {body}"),
                "2026-10-21T22:00:02.3Z -----END PRIVATE KEY-----",
            ),
        ] {
            let input = format!("{begin}\n{mid}\n{end}\nafter\n");
            let (s, n) = redact(&input);
            assert!(
                n >= 1 && !s.contains(body) && !s.contains("-----END") && s.contains("after"),
                "{input:?} -> {s:?}"
            );
        }
    }

    /// No exemption for what looks like code (`"cookie": dict(size=(1, 2))`): a cookie jar prints the same way.
    #[test]
    fn a_cookie_is_masked_whatever_its_name_holds() {
        for line in [
            "Cookie: session[token]=q7Zk2mXw9",
            "map[Accept:[*/*] Cookie:[sid=q7Zk2mXw9] Host:[x]]",
            "Cookie: [JSESSIONID=q7Zk2mXw9; Path=/]",
            "Set-Cookie:[sid=q7Zk2mXw9; Path=/]",
            "cookie: {sid=q7Zk2mXw9}",
            r#""cookie": "user[id]=q7Zk2mXw9; b=2""#,
            r#""cookie": "f(x)=q7Zk2mXw9""#,
            "Cookie: f(x)=q7Zk2mXw9",
            "{'cookie': RequestsCookieJar(sid=q7Zk2mXw9)}",
            r#""Cookie": Some(sid=q7Zk2mXw9)"#,
            r#""set-cookie": HeaderValue(sid=q7Zk2mXw9; Path=/)"#,
            r#""Cookie": dict(sid=q7Zk2mXw9)"#,
        ] {
            assert!(!redact(line).0.contains("q7Zk2mXw9"), "{line}");
        }
    }

    #[test]
    fn values_classed_as_code_do_not_make_the_scan_quadratic() {
        // Each `token:<` is judged "code", so none is masked and none skips the rest of the run.
        let t = std::time::Instant::now();
        let _ = redact(&format!("x {}", "token:<".repeat(40_000)));
        assert!(t.elapsed().as_secs() < 1, "quadratic scan: {:?}", t.elapsed());
    }

    #[test]
    fn a_pem_header_in_source_does_not_swallow_the_lines_after_it() {
        let input = "let hdr = \"-----BEGIN PRIVATE KEY-----\";\nerror[E0308]: mismatched types\n  --> src/a.rs:1:1\n";
        let (s, _) = redact(input);
        assert!(s.contains("error[E0308]: mismatched types") && s.contains("--> src/a.rs:1:1"), "{s}");
        // a real block is still masked whole
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\nafter\n";
        let (s, n) = redact(pem);
        assert!(n == 1 && !s.contains("MIIEvQ") && s.contains("after"), "{s}");
    }

    /// Every case: the line is masked and the secret is gone.
    fn assert_masked(cases: &[(&str, &str)]) {
        for (line, secret) in cases {
            let (s, n) = redact(line);
            assert!(n >= 1 && !s.contains(secret), "{line:?} -> {s:?}");
        }
    }

    /// Every case: the line comes back unchanged.
    fn assert_untouched(cases: &[&str]) {
        for ok in cases {
            assert_eq!(redact(ok), (ok.to_string(), 0), "{ok:?}");
        }
    }

    #[test]
    fn short_password_names_are_masked_only_as_whole_name_parts() {
        // R1: `pass`, `pwd` and the application-key names of .env files, connection strings and JSON.
        assert_masked(&[
            ("DB_PASS=hunter2xyz", "hunter2xyz"),
            ("SMTP_PASS=hunter2xyz", "hunter2xyz"),
            ("MYSQL_PWD=hunter2xyz", "hunter2xyz"),
            ("Server=db1;Uid=sa;Pwd=hunter2xyz;", "hunter2xyz"),
            ("DRIVER={SQL};UID=sa;PWD=hunter2xyz;", "hunter2xyz"),
            (r#"{"pwd": "hunter2xyz"}"#, "hunter2xyz"),
            ("RAILS_MASTER_KEY=0123456789abcdef", "0123456789abcdef"),
            ("ENCRYPTION_KEY=abcd1234wxyz", "abcd1234wxyz"),
            ("SIGNING_KEY=abcd1234wxyz", "abcd1234wxyz"),
            ("ansible_ssh_pass: hunter2xyz", "hunter2xyz"),
            ("pass: hunter2xyz", "hunter2xyz"),
            ("pwd: hunter2xyz", "hunter2xyz"),
            ("https://x.example/login?user=bob&pass=hunter2xyz", "hunter2xyz"),
            ("dbPass=hunter2xyz", "hunter2xyz"),
            ("mytool --pass hunter2xyz", "hunter2xyz"),
        ]);
        // Words that only contain the name, the shell's working folder, and test-runner verdicts.
        assert_untouched(&[
            "bypass=abcdefgh",
            "BYPASS=abcdefgh",
            "COMPASS=north-east",
            "compass: north-east",
            "mytool --bypass abcdefgh",
            "PWD=/c/Users/x/project",
            "OLDPWD=/c/Users/x/other",
            r#"{"pwd": "/home/x/project"}"#,
            "pwd: C:\\Users\\x\\project",
            "--- PASS: TestParseConfig (0.00s)",
            "PASS: tests/run-all.sh",
            "Pass: true",
            "  pass: ./build/out.o",
            "pwd: ../src/lib",
            // Names that open like a prefix rule but hold no digit: a package or a sentence.
            "see xapp-server-monitoring-tool-docs",
            "hvs.configuration_reader_module_v",
            "Authorization: Requested resource unavailable",
            "Authorization: Required parameter missing",
        ]);
    }

    #[test]
    fn an_escaped_newline_or_tab_is_a_token_edge() {
        // R2: a JSON log line or API reply keeps `\n` as two bytes; the `n` is not part of the token.
        assert_masked(&[
            (r#"{"text":"first\nghp_0123456789abcdefghijklmnopqrstuvwxyz"}"#, "0123456789abcdefghij"),
            (r#"{"msg":"key:\tsk-proj-AbCdEf0123456789abcdEFGH"}"#, "AbCdEf0123456789"),
            (r#"{"a":"x\r\npassword=hunter2xyz"}"#, "hunter2xyz"),
        ]);
        // An escaped backslash before `n` is a path (`C:\\nsk-...` is the folder `nsk-...`).
        assert_untouched(&[r#"{"p":"C:\\nsk-abc0123456789abcdefghij"}"#]);
    }

    #[test]
    fn paths_that_start_like_a_token_prefix_are_shown() {
        // R3: a locale folder, package names and a doc file are not keys.
        assert_untouched(&[
            "i18n/sk-SK/LC_MESSAGES/app.po",
            "node_modules/sk-spinner/dist/sk-spinner.min.css",
            "node_modules/sk-very-long-package-name-here/index.js",
            "vendor/hf_transfer-0.1.6/src/download.rs",
            "src/hf_hub_download_with_retries.py",
            "docs/SG.Core.Services.Messaging.Internal.md",
        ]);
        // Real-shaped keys of the same prefixes are still masked.
        assert_masked(&[
            ("key sk-proj-AbCdEf0123456789_abcdEFGH-ijkl", "AbCdEf0123456789"),
            ("key sk-ant-api03-AbCdEf0123456789abcdEFGHijkl", "AbCdEf0123456789"),
            (concat!("key hf_", "AbCdEfGhIjKlMnOpQrStUvWxYzAbCdEfGh"), "AbCdEfGhIjKlMnOp"),
            (concat!("key SG.", "AbCdEfGhIjKlMn0pQrStUv.AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEfG"), "AbCdEfGhIjKlMn0p"),
            ("key npm_AbCdEf0123456789AbCdEf0123456789AbCd", "AbCdEf0123456789"),
        ]);
        // A token ends where its alphabet ends: the path after it stays readable.
        let (s, _) = redact("ghp_0123456789abcdefghijklmnopqrstuvwxyz.json");
        assert_eq!(s, "ghp_***.json");
    }

    #[test]
    fn newer_provider_tokens_are_masked_but_names_that_share_the_prefix_are_not() {
        assert_masked(&[
            (concat!("key gsk_", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEfGhIjKlMn"), "AbCdEfGhIjKlMnOpQrSt"),
            (concat!("key xai-", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCdEfGhIjKlMnOpQrStUvWxYz"), "AbCdEfGhIjKlMnOpQrSt"),
            (concat!("key r8_", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789Ab"), "AbCdEfGhIjKlMnOpQrSt"),
            (concat!("key lin_api_", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789AbCd"), "AbCdEfGhIjKlMnOpQrSt"),
            (concat!("key glrt-", "AbCdEfGhIjKlMnOpQrStUvWxYz"), "AbCdEfGhIjKlMnOpQrSt"),
            (concat!("key gldt-", "AbCdEfGhIjKlMnOpQrStUvWxYz"), "AbCdEfGhIjKlMnOpQrSt"),
            (concat!("key glptt-", "0123456789abcdef0123456789abcdef01234567"), "0123456789abcdef0123"),
        ]);
        // Names and paths that only start the same way stay readable.
        assert_untouched(&[
            "r8_foo_bar_baz",
            "lin_api_client_config",
            "src/gsk_utils.rs",
            "xai-grok-model-name-without-a-long-key-body",
            "glrt-short",
            "use gsk_client::Builder;",
        ]);
    }

    #[test]
    fn credentials_without_an_equals_sign_are_masked() {
        // R4: .netrc, any Authorization scheme, PowerShell parameters, cookies, a token as the URL user.
        assert_masked(&[
            ("machine api.example.com login bob password hunter2xyz", "hunter2xyz"),
            ("default login bob password hunter2xyz", "hunter2xyz"),
            ("Authorization: Token abcd1234wxyz5678", "abcd1234wxyz5678"),
            (r#"curl -H "Authorization: Bot abcd1234wxyz5678" https://x"#, "abcd1234wxyz5678"),
            (r#"{"Authorization": "token abcd1234wxyz5678"}"#, "abcd1234wxyz5678"),
            ("New-Thing -User bob -Password hunter2xyz", "hunter2xyz"),
            ("Connect-Thing -ApiKey abcd1234wxyz -Verbose", "abcd1234wxyz"),
            ("Connect-Thing -AccessToken abcd1234wxyz", "abcd1234wxyz"),
            ("> Cookie: sessionid=abcd1234wxyz; csrftoken=efgh5678wxyz", "1234"),
            (r#"{"cookie": "sessionid=abcd1234wxyz"}"#, "abcd1234wxyz"),
            ("< Set-Cookie: sessionid=abcd1234wxyz; Path=/; HttpOnly", "abcd1234wxyz"),
            ("https://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrst@dev.azure.com/org/_git/repo", "abcdefghijklmnop"),
        ]);
        let (s, _) = redact("> Cookie: sessionid=abcd1234wxyz; csrftoken=efgh5678wxyz");
        assert_eq!(s, "> Cookie: sessionid=***; csrftoken=***");
        let (s, _) = redact("< Set-Cookie: sessionid=abcd1234wxyz; Path=/; Expires=Wed, 21 Oct 2026 07:28:00 GMT");
        assert_eq!(s, "< Set-Cookie: sessionid=***; Path=/; Expires=Wed, 21 Oct 2026 07:28:00 GMT");
        // .netrc spread over lines (Heroku writes it this way).
        let (s, n) = redact("machine api.heroku.com\n  login me@example.com\n  password 01234567-89ab-cdef\n");
        assert!(n == 1 && !s.contains("01234567") && s.contains("login me@example.com"), "{s}");
        assert_untouched(&[
            "password reset link sent to bob",
            "Password expired; ask an admin",
            "https://contoso-engineering-team@dev.azure.com/contoso/_git/repo",
            "git clone https://git@github.com/org/repo",
            "- password: see the vault entry",
            "Get-Thing -Name token -Verbose",
            "run -x mytoken abcd1234wxyz",
        ]);
    }

    #[test]
    fn newer_token_prefixes_are_masked() {
        // concat! splits the made-up tokens so GitHub push protection does not flag them.
        // R5: Slack app and refresh tokens, Google OAuth client secret, Vault, Stripe restricted test key,
        // Shopify, age private key.
        assert_masked(&[
            (concat!("xapp-", "1-A0123456789-0123456789012-abcdef0123456789"), "0123456789012"),
            (concat!("xoxe-", "1-abcdef0123456789abcdef"), "abcdef0123456789"),
            (concat!("xoxe.xoxp-", "1-abcdef0123456789abcdef"), "abcdef0123456789"),
            ("GOCSPX-AbCdEf0123456789_abcdEFGHij", "AbCdEf0123456789"),
            ("hvs.CAESIAbCdEf0123456789abcdEFGHijklMNOP", "AbCdEf0123456789"),
            ("hvb.AAAAAQAbCdEf0123456789abcdEFGHijklMNOP", "AbCdEf0123456789"),
            ("rk_test_AbCdEf0123456789abcd", "AbCdEf0123456789"),
            (concat!("shpat_", "0123456789abcdef0123456789abcdef"), "0123456789abcdef"),
            ("AGE-SECRET-KEY-1QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7LQPZRY9X8GF2TVDW0S3JN54KHCE", "QPZRY9X8GF2TVDW0"),
        ]);
    }

    #[test]
    fn an_ini_value_is_not_read_as_code() {
        // R6: a bare `key = value` line is config (my.cnf, .ini, .properties).
        assert_masked(&[
            ("password = $ecretValue1", "ecretValue1"),
            ("password = abc(secret)99", "secret)99"),
            ("password = hunter.two.three", "hunter.two.three"),
            ("     3\tpassword = hunter.two.three", "hunter.two.three"),
            ("db.ini:3:password = hunter.two.three", "hunter.two.three"),
        ]);
        // Source lines stay readable: a statement end, a declaration, a member or variable, an indented body.
        assert_untouched(&[
            "token = jwt.sign({ id }, secret)",
            "const secret = config.secret;",
            "    secret = settings.secret_key",
            "self.token = config.token",
            "$password = $env:DB_PASSWORD",
            "token := os.Getenv(\"TOKEN\")",
            "local token = cfg.token",
        ]);
    }

    #[test]
    fn mixed_token_alphabets_stay_linear() {
        let t = std::time::Instant::now();
        let _ = redact(&"eyJ.SG.".repeat(100_000));
        let _ = redact(&"/sk-a".repeat(100_000));
        let _ = redact(&"-Password ".repeat(50_000));
        let _ = redact(&"Cookie: a=b; ".repeat(50_000));
        let _ = redact(&"Authorization: ".repeat(50_000));
        assert!(t.elapsed().as_secs() < 2, "quadratic scan: {:?}", t.elapsed());
    }

    /// Source, messages and counts that only name a secret.
    #[test]
    fn text_that_only_names_a_secret_is_shown() {
        assert_untouched(&[
            // A type.
            "  password: string;",
            "    token: Optional[str] = None",
            "  password: String,",
            "src/user.ts:12:  password: string;",
            "export interface A { token: string; password: string }",
            r#"  "token": "string","#,
            "    --password string   the password to use",
            // No value.
            "def login(user, password=None):",
            "password: null",
            "token: undefined",
            "  password: true",
            // Another name for the same secret.
            "    return Client(api_key=api_key)",
            "    c = Client(api_key=self.api_key)",
            "login(user=user, password=password)",
            "  token: token,",
            "    secret=settings.SECRET,",
            "      password: req.body.password,",
            "  privateKey: PrivateKey;",
            "PASSWORD=db_password",
            "password: 'userPassword'",
            // A reference or a placeholder.
            "password: ${DB_PASSWORD}",
            "DB_PASSWORD=${DB_PASSWORD:-}",
            "TOKEN=$(gh auth token)",
            r#"TOKEN="$(gh auth token --user bob)""#,
            r#"export API_KEY="$API_KEY""#,
            r#"password="{{ vault_password }}""#,
            r#"token: "${{ secrets.GITHUB_TOKEN }}""#,
            r#"$h = @{ token = "$env:GH_TOKEN" }"#,
            "PASSWORD=%DB_PASSWORD%",
            "API_KEY=<your-api-key>",
            "--token <TOKEN>   the API token",
            "  --token TEXT  Token to use",
            // A parser's word for a piece of source.
            r#"sqlite3.OperationalError: unrecognized token: "@name""#,
            "SyntaxError: Unexpected token: 'export'",
            "error: expected one of `;`, found token: `foo`",
            // Counts.
            "pass: 1024 fail: 3",
            "PASS=1024 FAIL=3",
            r#"{"fail":3,"pass":1024,"skip":0}"#,
            "pass=1024;fail=3",
            "pass=12,failed=3,skip=1",
            // Paths.
            "test auth::token::parses ... FAILED",
            "use crate::secret::Store;",
        ]);
    }

    /// Values close to the ones above that may be a secret.
    #[test]
    fn a_value_in_doubt_stays_masked() {
        assert_masked(&[
            // The name of a key inside a word is no name.
            ("POSTGRES_PASSWORD=mysecretpassword", "mysecret"),
            ("JWT_SECRET=supersecret", "supersecret"),
            ("JWT_SECRET=SUPERSECRET", "SUPERSECRET"),
            ("PASSWORD=changemepass", "changeme"),
            // An open or a filled bracket is no placeholder.
            ("DB_PASSWORD=<Xk93jdQ", "Xk93jdQ"),
            ("user=<bob> password=<hunter2xyz>", "hunter2xyz"),
            ("Password: <b>hunterxyz</b>", "hunterxyz"),
            // Text inside or after a reference.
            ("DB_PASSWORD=${DB_PASSWORD:-hunter2xyz}", "hunter2xyz"),
            (r#"DB_PASSWORD="${DB_PASSWORD:-hunter2xyz}""#, "hunter2xyz"),
            (r#"password: "{{ db_password | default('hunter2xyz') }}""#, "hunter2xyz"),
            (r#"SECRET="$(echo hunter2xyz | base64)""#, "hunter2xyz"),
            (r#"SECRET="${PREFIX}hunter2xyz""#, "hunter2xyz"),
            (r#"SECRET="$(cat prefix)hunter2xyz""#, "hunter2xyz"),
            ("spring.datasource.password=${DB_PASSWORD:hunter2xyz}", "hunter2xyz"),
            (r#"password: "${DB_PASSWORD:hunter2xyz}""#, "hunter2xyz"),
            ("password: ${DB_PASSWORD+hunter2xyz}", "hunter2xyz"),
            ("PASSWORD=$UMMER2024", "UMMER2024"),
            // 16 capitals are a base32 key, not a placeholder.
            ("mytool --secret ABCDEFGHIJKLMNOP", "ABCDEFGH"),
            // Not a parser, a count or a path.
            ("401: unknown token: abcd1234wxyz", "abcd1234wxyz"),
            ("login failed: user=bob pass=12345678", "12345678"),
            ("fail2ban: user=bob pass=12345678", "12345678"),
            ("db_pass: 12345678 # fail 3", "12345678"),
            (r#"{"pass":"12345678","max_fail":3}"#, "12345678"),
            ("::set-output name=token::abcd1234wxyz", "abcd1234wxyz"),
        ]);
    }

    #[test]
    fn a_quoted_value_after_an_arrow_or_walrus_is_masked() {
        assert_masked(&[
            (r#""password" => "hunter2xyz""#, "hunter2xyz"),
            (r#":password=>"hunter2xyz""#, "hunter2xyz"),
            ("'api_key' => 'abcd1234wxyz',", "abcd1234wxyz"),
            (r#"password := "hunter2xyz""#, "hunter2xyz"),
            // Without a quote the second byte belongs to the value.
            ("PASSWORD=>hunter2xyz", "hunter2xyz"),
            ("API_KEY:=abcd1234wxyz", "abcd1234wxyz"),
        ]);
        assert_untouched(&["token => token.id", "token := newToken(ctx, id)", "'password' => 'required',", r#"Kind::Password => "user-entry","#]);
    }

    #[test]
    fn a_glued_value_on_an_env_line_runs_to_white_space() {
        for open in ["", "export ", "set "] {
            for cut in [",", ";", "'", "\""] {
                let line = format!("{open}DB_PASSWORD=abcd{cut}hunter2xyz next");
                assert_eq!(redact(&line), (format!("{open}DB_PASSWORD=*** next"), 1), "{line}");
            }
        }
        assert_eq!(redact("TOKEN=abcd;PASSWORD=\"correct horse battery\" next").0, "TOKEN=***\" next");
        // Anywhere else a comma ends it: an argument list goes on.
        assert_eq!(redact("f(password=hunter2xyz,user=bob)").0, "f(password=***,user=bob)");
    }

    #[test]
    fn webhook_urls_are_masked() {
        let body = "Zz9".repeat(8);
        for (host, id) in [("hooks.slack.com/services/", "T0123ABCD/B0123ABCD/"), ("discord.com/api/webhooks/", "1234567890/"), ("discordapp.com/api/webhooks/", "1234567890/")] {
            assert_eq!(redact(&format!("curl https://{host}{id}{body} -d x")), (format!("curl https://{host}*** -d x"), 1));
        }
        assert_untouched(&["see https://hooks.slack.com/services/T000/B000/XXX"]);
    }

    #[test]
    fn a_search_for_key_headers_shows_every_file() {
        let hdr = "-----BEGIN PRIVATE KEY-----";
        let hits: String = (0..5).map(|i| format!("src/f{i}.pem:1:{hdr}\n")).collect();
        let (s, n) = redact(&hits);
        assert_eq!((s, n), ((0..5).map(|i| format!("src/f{i}.pem:1:[REDACTED PRIVATE KEY]\n")).collect(), 5));
        // A quoted header inside an open block does not end the block.
        let (s, _) = redact(&format!("{hdr}\nlet h = \"{hdr}\";\nshort\nlines\n"));
        assert!(!s.contains("short") && !s.contains("lines"), "{s}");
    }

    /// `cat a.pem b.pem` where a.pem has no newline at its end, whole or cut short.
    #[test]
    fn a_key_that_starts_on_the_last_line_of_another_is_hidden() {
        let json = r#"MIIElast{"cert":"-----END CERTIFICATE-----","key":""#;
        for last in ["-----END PRIVATE KEY-----", "MIIElast", "     3\tMIIElast+/=", json] {
            let (s, n) = redact(&format!(
                "-----BEGIN PRIVATE KEY-----\nMIIEfirst\n{last}-----BEGIN PRIVATE KEY-----\nMIIEsecond\n-----END PRIVATE KEY-----\nafter\n"
            ));
            assert!(n == 2 && !s.contains("MIIE") && s.ends_with("after\n"), "{s}");
        }
    }

    /// `cat key.pem next` where key.pem has no newline at its end.
    #[test]
    fn what_follows_the_end_of_a_key_on_its_line_hides_nothing() {
        for (next, shown) in [
            ("-----BEGIN CERTIFICATE-----\nMIICcert\n-----END CERTIFICATE-----", "\nMIICcert\n-----END CERTIFICATE-----"),
            ("A -----BEGIN PRIVATE KEY----- line", "-----END PRIVATE KEY-----A [REDACTED PRIVATE KEY]"),
        ] {
            let (s, _) = redact(&format!("-----BEGIN PRIVATE KEY-----\nMIIEkey\n-----END PRIVATE KEY-----{next}\nafter\n"));
            assert_eq!(s, format!("[REDACTED PRIVATE KEY]\n\n{shown}\nafter\n"));
        }
    }

    #[test]
    fn every_private_key_on_a_line_is_hidden() {
        let block = |kind: &str| format!("-----BEGIN {kind}-----\\nMIIE\\n-----END {kind}-----");
        let line = |key: &str, old: &str| format!(r#"{{"cert":"{}","key":"{key}","old":"{old}","n":1}}"#, block("CERTIFICATE"));
        let hidden = "[REDACTED PRIVATE KEY]";
        assert_eq!(redact(&line(&block("PRIVATE KEY"), &block("RSA PRIVATE KEY"))), (line(hidden, hidden), 2));
    }
}
