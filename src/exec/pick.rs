//! Which shell a command line is written for.

use super::line::{assignment_word, chain_starts};
use crate::resolve;

/// The shell a `command` runs in when the caller asks for `shell`: the names models use map to
/// the shells qx has, and anything else means "decide for me" (`pick_shell`).
pub(crate) fn shell_for(command: &str, shell: &str) -> &'static str {
    let shell = shell.trim().to_ascii_lowercase();
    match shell.strip_suffix(".exe").unwrap_or(&shell) {
        "pwsh" | "powershell" | "ps" | "ps1" => "powershell",
        "sh" | "bash" | "zsh" => "bash",
        "cmd" => "cmd",
        "none" => "none",
        _ => pick_shell(command),
    }
}

/// A command line with its data blanked, so a search for shell syntax finds only syntax: quoted text
/// becomes `_` and heredoc bodies are dropped. A sed script or a grep pattern is full of `|`, `;`,
/// `(` and `$` that say nothing about the shell the line was written for.
pub(super) struct Scan {
    /// Every quoted word blanked.
    pub(super) code: String,
    /// `code` with the text of double quotes kept, where `$name` and `$(…)` still expand. Not when
    /// PowerShell is the program about to read it (`powershell -Command "… $_ …"`): those are its own.
    live: String,
    /// A `\$` or `` \` `` inside double quotes, which only a POSIX shell reads as an escape.
    posix_escape: bool,
    /// `"… \"x\" …"`: PowerShell ends the string at the first inner quote. A pair, since one `\"` can be
    /// the end of a folder (`cd "a\"; ls "b\"`).
    quoted_pair: bool,
}

impl Scan {
    pub(super) fn of(s: &str) -> Scan {
        // `"C:\dir\"` ends in a separator, not in an escaped quote: when the quotes do not close,
        // read the line again without escapes. An apostrophe (`echo it's`) closes neither way.
        Self::read(s, true)
            .or_else(|| Self::read(s, false))
            .unwrap_or_else(|| Scan { code: s.to_string(), live: s.to_string(), posix_escape: false, quoted_pair: false })
    }

    /// `None` when a quote does not close.
    fn read(s: &str, escapes: bool) -> Option<Scan> {
        let mut out = Scan { code: String::with_capacity(s.len()), live: String::with_capacity(s.len()), posix_escape: false, quoted_pair: false };
        let mut heredocs: Vec<String> = Vec::new();
        let mut rest = s;
        while let Some(c) = rest.chars().next() {
            rest = &rest[c.len_utf8()..];
            match c {
                '\\' if escapes && rest.starts_with(['\'', '"']) => {
                    out.both("__");
                    rest = &rest[1..];
                }
                '\'' => {
                    let end = rest.find('\'')?;
                    out.both("'");
                    out.both(&"_".repeat(rest[..end].chars().count()));
                    out.both("'");
                    rest = &rest[end + 1..];
                }
                '"' => {
                    let segment = out.code.rsplit(['|', ';', '&', '\n', '{', '}', '(', ')']).next().unwrap_or("");
                    let nested = is_powershell(first_word(segment)) && !segment.split_whitespace().any(is_file_switch);
                    out.both("\"");
                    let mut inner_quotes = 0;
                    loop {
                        let q = rest.chars().next()?;
                        rest = &rest[q.len_utf8()..];
                        let next = rest.chars().next();
                        match q {
                            '"' => break,
                            '\\' if escapes && matches!(next, Some('"' | '\\' | '$' | '`')) => {
                                out.posix_escape |= matches!(next, Some('$' | '`'));
                                inner_quotes += usize::from(next == Some('"'));
                                out.quoted_pair |= inner_quotes == 2;
                                out.both("__");
                                rest = &rest[1..];
                            }
                            '`' if escapes && next == Some('"') => {
                                out.both("__");
                                rest = &rest[1..];
                            }
                            _ => {
                                out.code.push('_');
                                out.live.push(if nested { '_' } else { q });
                            }
                        }
                    }
                    out.both("\"");
                }
                '<' if rest.starts_with('<') && !rest.starts_with("<<") && !out.code.ends_with('<') => {
                    out.both("<<");
                    rest = &rest[1..];
                    heredocs.extend(heredoc_word(rest).map(|(word, _, _)| word.to_string()));
                }
                '\n' => {
                    out.both("\n");
                    for end in heredocs.drain(..) {
                        rest = heredoc_body(rest, &end).map_or("", |(_, after)| after);
                    }
                }
                _ => {
                    out.code.push(c);
                    out.live.push(c);
                }
            }
        }
        Some(out)
    }

    fn both(&mut self, t: &str) {
        self.code.push_str(t);
        self.live.push_str(t);
    }
}

/// The delimiter after `<<`: the word, whether it was quoted (then the body is literal text), and how
/// many bytes it took. `None` for `<<-` and anything else that is not one plain word.
pub(crate) fn heredoc_word(rest: &str) -> Option<(&str, bool, usize)> {
    let t = rest.trim_start_matches([' ', '\t']);
    let skipped = rest.len() - t.len();
    let (quote, t) = match t.chars().next()? {
        q @ ('\'' | '"') => (Some(q), &t[1..]),
        _ => (None, t),
    };
    let len = t.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(t.len());
    let closed = match quote {
        Some(q) => t[len..].starts_with(q),
        None => true,
    };
    let quotes = if quote.is_some() { 2 } else { 0 };
    (len > 0 && closed).then_some((&t[..len], quote.is_some(), skipped + len + quotes))
}

/// `text` split at the line that is exactly `end`: the body before it, and what follows its newline.
pub(crate) fn heredoc_body<'a>(text: &'a str, end: &str) -> Option<(&'a str, &'a str)> {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.strip_suffix('\n').unwrap_or(line) == end {
            return Some((&text[..at], &text[at + line.len()..]));
        }
        at += line.len();
    }
    None
}

/// `powershell` or `pwsh`, as a bare program name.
pub(crate) fn is_powershell(word: &str) -> bool {
    ["powershell", "powershell.exe", "pwsh", "pwsh.exe"].iter().any(|n| word.eq_ignore_ascii_case(n))
}

/// `powershell -File x.ps1 "$HOME"`: what follows is arguments for the outer shell to expand, not a script.
pub(crate) fn is_file_switch(word: &str) -> bool {
    ["-File", "-f"].iter().any(|n| word.eq_ignore_ascii_case(n))
}

/// True when `s` carries PowerShell-only syntax or parameter names so shell-free POSIX planning
/// leaves it for PowerShell.
pub(crate) fn is_powershell_line(s: &str) -> bool {
    let v = Scan::of(s);
    powershell_syntax(&v) || ps_style_flags(&v.code)
}

/// `auto` picks the shell that can parse the line: PowerShell syntax, else a POSIX
/// utility cmd.exe cannot run, else cmd. Getting this wrong is the usual cause of a
/// wasted "'$x' is not recognized" round trip.
pub(crate) fn pick_shell(s: &str) -> &'static str {
    let v = Scan::of(s);
    let code = v.code.as_str();
    let chained = code.contains("&&") || code.contains("||");
    if posix_compound(code) && !here_string(s) && !ps_assignment(code) && !segments(code).into_iter().any(|seg| verb_noun(first_word(seg))) {
        return "bash";
    }
    if powershell_syntax(&v) {
        return "powershell";
    }
    // `ls -Force | select -first 3`: PowerShell parameters, whatever the first word looks like.
    if ps_style_flags(code) && !chained {
        return "powershell";
    }
    // `cmd //c` is how Git Bash is told to hand `/c` to cmd. Not any `//word`: `cscript //nologo` is Windows' own.
    let msys_cmd = segments(code).iter().any(|seg| {
        let mut words = seg.split_whitespace();
        words.next().is_some_and(|w| ["cmd", "cmd.exe"].iter().any(|c| w.eq_ignore_ascii_case(c))) && words.next().is_some_and(|w| w.starts_with("//"))
    });
    // A line carried on with `\`.
    if msys_cmd || code.contains(" \\\n") {
        return "bash";
    }
    if posix_syntax(s, &v) || missing_posix_tool(code) || posix_tool_backslash_glob(code) || bash_invocation(s) {
        return "bash";
    }
    // Lines cmd.exe would misread: it has no `;`, treats single quotes as ordinary characters
    // (`python -c 'print(1)'` runs with nothing and exits 0) and never expands `$name`. The dsh
    // shell tool is PowerShell, so these are the lines models write for it.
    let ps_like =
        (code.contains(';') && !percent_var(&v.live)) || code.contains('\'') || dollar_name(&v.live) || ps_style_flags(code);
    if ps_like {
        // PowerShell 5.1 has no `&&`, no `<` and no `\"`; bash has them. A bare `"--- part"` is PowerShell's echo.
        let echoes = segments(code).iter().any(|seg| first_word(seg).starts_with(['"', '\'']));
        if (chained || code.contains('<') || (v.quoted_pair && !echoes)) && resolve::git_bash().is_some() {
            "bash"
        } else {
            "powershell"
        }
    } else if code.trim_end().contains('\n') {
        "powershell" // cmd.exe would run only the first line and exit 0
    } else if s.trim_end().contains('\n') {
        // A newline inside quotes (`python -c "⏎…"`): PowerShell 5.1 drops the inner `\"` of such an argument.
        if resolve::git_bash().is_some() { "bash" } else { "powershell" }
    } else {
        "cmd"
    }
}

/// `for f in *.c; do …; done`, `if …; then …; fi`, `case … esac`. PowerShell and cmd have their own `for` and
/// `if`, but neither has the closing word.
fn posix_compound(code: &str) -> bool {
    let starts: Vec<&str> = segments(code).into_iter().map(first_word).collect();
    [("do", "done"), ("then", "fi"), ("case", "esac")].iter().any(|(open, close)| starts.contains(open) && starts.contains(close))
}

/// `@'` or `@"` that starts a word and ends a line opens a PowerShell here-string. An apostrophe in its text can end the quote
/// early for `Scan`, which then takes a script that is only being saved for the line's own code.
fn here_string(s: &str) -> bool {
    ["@'", "@\""].iter().any(|open| {
        s.match_indices(open).any(|(i, _)| {
            let starts_word = s[..i].chars().next_back().is_none_or(|c| c.is_whitespace() || "(=,;|&{[+:".contains(c));
            starts_word && s[i + 2..].trim_start_matches([' ', '\t', '\r']).starts_with('\n')
        })
    })
}

/// A line that starts `$name =`: PowerShell assigns there, Bash would run the value of `$name`.
fn ps_assignment(code: &str) -> bool {
    code.lines().any(|line| {
        line.trim_start().strip_prefix('$').is_some_and(|rest| {
            let value = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == ':');
            let after = value.trim_start();
            value.len() < rest.len() && after.starts_with('=') && !after.starts_with("==")
        })
    })
}

/// `%NAME%`: a variable to cmd.exe. `'%d of %d' % x` and `%H:%M` are not.
fn percent_var(s: &str) -> bool {
    let at: Vec<usize> = s.match_indices('%').map(|(i, _)| i).collect();
    at.windows(2).any(|w| {
        let name = &s[w[0] + 1..w[1]];
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
    })
}

/// `$name`: a variable to PowerShell and bash, literal text to cmd.exe.
fn dollar_name(s: &str) -> bool {
    s.as_bytes().windows(2).any(|w| w[0] == b'$' && (w[1].is_ascii_alphabetic() || w[1] == b'_'))
}

/// `ls -Force`, `rm -Recurse`, `cat -Raw`: PowerShell parameters, which a coreutils twin rejects.
/// Its own `powershell -File x.ps1` is a program with an argument, which any shell can start.
fn ps_style_flags(code: &str) -> bool {
    const FLAGS: &[&str] = &[
        "Force", "Recurse", "Raw", "Path", "LiteralPath", "Filter", "Include", "Exclude", "Name",
        "Depth", "File", "Directory", "ErrorAction", "First", "Last", "Skip", "Property",
        "ExpandProperty", "Wait", "PassThru", "Encoding", "Tail", "TotalCount", "Head", "Unique",
        "Descending", "Verbose", "WhatIf", "Confirm", "Value", "Stream", "Delimiter",
    ];
    segments(code).into_iter().any(|seg| {
        !is_powershell(first_word(seg))
            && seg.split_whitespace().any(|w| w.strip_prefix('-').is_some_and(|f| FLAGS.contains(&f)))
    })
}

/// `bash`/`sh` in command position must go to Git Bash, not cmd.exe (where `bash` resolves to
/// `System32\bash.exe`, the WSL launcher). Uses quote-aware splitting so quoted mentions like
/// `git commit -m "fix (bash)"` or `cmd /c "echo hi && bash -c ok"` stay untouched, skips mixed
/// lines led by cmd-only syntax (`set FOO=1`, `%VAR%`), and leaves `sh` alone when a non-WSL `sh`
/// is already on `PATH`.
fn bash_invocation(s: &str) -> bool {
    if resolve::git_bash().is_none() {
        return false;
    }
    let mut found = false;
    for seg in chain_starts(s) {
        let mut quote: Option<u8> = None;
        let mut start = 0usize;
        let bytes = seg.as_bytes();
        let check = |part: &str, matched: &mut bool| -> bool {
            let w = first_word(part).to_ascii_lowercase();
            // Mixed cmd-only prefix (`set FOO=1 && bash ...` or `echo %VAR% && bash ...`): leave on cmd.
            if (w == "set" && part.split_whitespace().nth(1).is_some_and(|a| a.contains('=')))
                || (!matches!(w.as_str(), "bash" | "bash.exe" | "sh" | "sh.exe") && part.contains('%'))
            {
                return false;
            }
            match w.as_str() {
                "bash" | "bash.exe" => *matched = true,
                "sh" | "sh.exe" if resolve::missing_from_path(&w) => *matched = true,
                _ => {}
            }
            true
        };
        for i in 0..bytes.len() {
            let c = bytes[i];
            match (quote, c) {
                (Some(q), _) if c == q => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(c),
                (None, b'|') => {
                    if !check(&seg[start..i], &mut found) {
                        return false;
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        if !check(&seg[start..], &mut found) {
            return false;
        }
    }
    found
}

/// A POSIX utility named in the line that is not on PATH (cmd cannot run it), with Git Bash at hand.
fn missing_posix_tool(code: &str) -> bool {
    segments(code).into_iter().any(|seg| {
        let w = first_word(seg);
        BASH_ONLY.contains(&w) && resolve::missing_from_path(w) && resolve::git_coreutil(w).is_some()
    }) && resolve::git_bash().is_some()
}

/// `ls logs\*.tmp` or `rm -f C:\x\*.tmp` on cmd: Git's tool globs the word itself and reads
/// `\*` as an escaped `*`, so nothing matches. Bash gets the line with `/` (`slash_windows_paths`).
fn posix_tool_backslash_glob(code: &str) -> bool {
    segments(code).into_iter().any(|seg| {
        BASH_ONLY.contains(&first_word(seg))
            && seg.split_whitespace().skip(1).any(|w| w.contains('\\') && w.contains(['*', '?']))
    }) && resolve::git_bash().is_some()
}

/// Command positions: `;`, `&&`, `||`, a newline, a pipe, or the brace/paren that opens a
/// script block. A lone `&` is not a separator — it is the PowerShell call operator.
pub(super) fn segments(s: &str) -> Vec<&str> {
    s.split(['|', ';', '\n', '{', '}', '(', ')'])
        .flat_map(|piece| piece.split("&&"))
        .flat_map(|piece| piece.split("||"))
        .collect()
}

fn first_word(seg: &str) -> &str {
    seg.split_whitespace().next().unwrap_or("")
}

/// PowerShell-only syntax. Quoted text never starts a command segment, so
/// `git commit -m "Add Get-Thing support"` stays on cmd.
fn powershell_syntax(v: &Scan) -> bool {
    /// Variables only PowerShell has: they expand inside double quotes too.
    const VARS: &[&str] = &["$env:", "$LASTEXITCODE", "$null", "$true", "$false"];
    const ANYWHERE: &[&str] = &[
        "$_",
        "]::",
        "@'",
        "@\"",
        "2>$null",
        // Not ` -eq `, ` -lt ` and kin: bash's `test` and `[ ]` use them too.
        " -like ",
        " -match ",
        " -contains ",
    ];
    if VARS.iter().any(|m| v.live.contains(m)) || ANYWHERE.iter().any(|m| v.code.contains(m)) {
        return true;
    }
    // `D=out; $D/run.sh`: only a POSIX shell sets a variable that way, so its `$D` is not PowerShell's.
    let assigns = chain_starts(&v.code).iter().any(|seg| assignment_word(first_word(seg)));
    segments(&v.code).into_iter().any(|seg| {
        let w = first_word(seg);
        // A bare `$` is what the split leaves of bash's `$(…)` and `${…}`.
        if w.is_empty() || w == "$" {
            return false;
        }
        // A cmdlet, a `$variable` in command position (`$x = 1`, `$p.Foo()`), the call
        // operator (`& $exe`), or a block keyword.
        verb_noun(w)
            || (w.starts_with('$') && !assigns)
            || w == "&"
            || matches!(w, "try" | "catch" | "finally" | "foreach" | "trap")
    })
}

/// `Get-Item`, `Invoke-CimMethod`: a cmdlet is `Verb-Noun` with both halves capitalised.
/// `docker-compose`, `git-log` and `rustc-workspace` are not cmdlets.
pub(super) fn verb_noun(w: &str) -> bool {
    let Some((verb, noun)) = w.split_once('-') else {
        return false;
    };
    verb.len() > 2
        && verb.starts_with(|c: char| c.is_ascii_uppercase())
        && verb.chars().all(|c| c.is_ascii_alphabetic())
        && noun.starts_with(|c: char| c.is_ascii_uppercase())
        && noun.chars().all(|c: char| c.is_ascii_alphanumeric())
}

/// Utilities Windows has no command for; a pipeline that runs one is a POSIX pipeline.
/// Not `find`, `sort`, `date` or `mkdir`: cmd has its own (`netstat -ano | find ":3000"`).
const BASH_ONLY: &[&str] = &[
    "awk", "basename", "cat", "chmod", "cp", "cut", "df", "diff", "dirname", "du", "env",
    "grep", "head", "ln", "ls", "md5sum", "mv", "nl", "printf", "pwd", "readlink",
    "realpath", "rev", "rm", "sed", "seq", "sha256sum", "shasum", "sleep", "stat", "tac",
    "tail", "tee", "test", "touch", "tr", "uniq", "uname", "wc", "which", "xargs",
];

fn posix_syntax(s: &str, v: &Scan) -> bool {
    // Only markers cmd.exe cannot handle; plain `&&`, `|` and `2>&1` stay on cmd.
    const LIVE: &[&str] = &["$(", "${", "`"];
    const CODE: &[&str] = &["2>/dev/null", "|&", "<<", "source ", "export ", "~/"];
    // A drive path stays one inside quotes: `cd '/c/work'`.
    const PATHS: &[&str] = &["/c/", "/mnt/"];
    // A Windows path in the line means the caller is not writing POSIX.
    if !v.code.contains('\\')
        && (LIVE.iter().any(|m| v.live.contains(m))
            || CODE.iter().any(|m| v.code.contains(m))
            || PATHS.iter().any(|m| s.contains(m))
            || (v.posix_escape && !dollar_name(&v.live)))
    {
        return true;
    }
    // `A=1 cmd1 && cmd2`: only bash knows an assignment prefix.
    if chain_starts(&v.code).iter().any(|seg| assignment_word(first_word(seg))) {
        return true;
    }
    let chained = v.code.contains(['|', '>', ';']);
    let segs = segments(&v.code);
    segs.iter().any(|seg| chained && BASH_ONLY.contains(&first_word(seg)))
        || (segs.iter().any(|seg| posix_find_or_sort(seg)) && bash_can_run(&segs, v))
}

/// Whether Bash finds every program on the line and nothing on it is cmd's: `cd /d sub; find . -delete`
/// in Bash fails the `cd` and deletes in the wrong folder, and `'b','a' | sort -r` is PowerShell's.
fn bash_can_run(segs: &[&str], v: &Scan) -> bool {
    let cmds_own = |w: &str| matches!(w.as_bytes(), [b'/', c] if c.is_ascii_alphabetic()) || w.to_ascii_lowercase().ends_with(">nul") || w.eq_ignore_ascii_case("nul");
    let grouped = v.code.contains("\\(");
    !percent_var(&v.live)
        && !v.code.split_whitespace().any(cmds_own)
        && segs.iter().all(|seg| match first_word(seg) {
            // What `find`'s own `\(`, `{} +` and `{} \;` leave behind.
            "" | "\\" | "+" | "cd" | "echo" => true,
            w if w.starts_with('-') => grouped,
            w => w.starts_with("./") || resolve::msys_tool(w) || resolve::find_on_path(w).is_some(),
        })
}

/// `find . -type f`, `sort -k2 -nr`: options neither Windows' own `find` and `sort` nor PowerShell's
/// `sort` has (it takes `-u` and `-d`). A model that sees PowerShell answer such a line writes PowerShell for the rest of the session.
fn posix_find_or_sort(seg: &str) -> bool {
    const FIND: &[&str] = &[
        "-name", "-iname", "-path", "-ipath", "-regex", "-type", "-maxdepth", "-mindepth", "-printf", "-print", "-print0",
        "-exec", "-execdir", "-delete", "-prune", "-not", "-size", "-empty", "-newer", "-mtime", "-mmin",
        // `find . \( -name a …`: `segments` cuts at the bracket.
        "\\",
    ];
    let mut words = seg.split_whitespace();
    match words.next() {
        Some("find") => words.any(|w| FIND.contains(&w)),
        Some("sort") => words.any(|w| {
            w.strip_prefix('-').is_some_and(|f| {
                f.starts_with(['k', 't']) && f.len() <= 2 || f.starts_with('k') && f[1..].starts_with(|c: char| c.is_ascii_digit())
                    || !matches!(f, "" | "u" | "d") && f.len() <= 4 && f.chars().all(|c| "bdfghinrRuVz".contains(c))
            })
        }),
        _ => false,
    }
}
