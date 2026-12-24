//! Reading a command label: its words, what wraps it, and which kind of command it is.

pub(super) fn words(l: &str) -> impl Iterator<Item = &str> {
    l.split_whitespace()
}

/// The command a label is really about: `cd app && CI=1 npx tsc 2>&1 | tail` -> `tsc`.
/// The one `&&`/`;`/`||` segment that is not setup (`cd`, `echo`, ...), the part of it before any
/// pipe, minus env words, `time` and runner wrappers. Empty when the output is not one command's:
/// two real commands share it, or a pipe stage other than head/tail/tee/cat/more/less rewrites it
/// (`cargo test | grep x` shows grep's lines, not a test run).
pub(super) fn core_label(l: &str) -> String {
    let mut segs: Vec<Vec<String>> = vec![vec![String::new()]];
    let (mut q, mut prev) = (None, ' ');
    for c in l.replace("2>&1", "").chars() {
        let sep = q.is_none() && matches!(c, '&' | ';' | '\n' | '|');
        match q {
            Some(e) if c == e => q = None,
            None if c == '"' || c == '\'' => q = Some(c),
            _ => {}
        }
        if sep && c == '|' && prev != '|' {
            segs.last_mut().unwrap().push(String::new()); // next stage of the pipeline
        } else if sep {
            segs.push(vec![String::new()]);
        } else {
            segs.last_mut().unwrap().last_mut().unwrap().push(c);
        }
        prev = c;
    }
    const SETUP: &[&str] = &["cd", "pushd", "popd", "echo", "set", "export", "source", "mkdir", "rem", "true"];
    let first = |s: &str| strip_wrappers(s);
    let real: Vec<&Vec<String>> = segs
        .iter()
        .filter(|st| {
            let c = first(&st[0]);
            !c.is_empty() && !SETUP.contains(&c.split(' ').next().unwrap_or(""))
        })
        .collect();
    match real.as_slice() {
        [] => segs
            .iter()
            .rev()
            .map(|st| first(&st[0]))
            .find(|c| !c.is_empty())
            .unwrap_or_else(|| l.to_string()),
        [one] => {
            let filters_only = one[1..].iter().all(|s| {
                let c = first(s);
                matches!(c.split(' ').next().unwrap_or(""), "" | "head" | "tail" | "tee" | "cat" | "more" | "less")
            });
            if filters_only { first(&one[0]) } else { String::new() }
        }
        _ => String::new(),
    }
}

fn strip_wrappers(seg: &str) -> String {
    let mut w: Vec<&str> = seg.split_whitespace().collect();
    let mut wrapped = false;
    loop {
        let n = match w.as_slice() {
            [a, ..] if wrapped && a.starts_with('-') => 1,
            [a, ..] if crate::exec::assignment_word(a) => 1,
            ["time" | "env" | "npx" | "bunx" | "nohup", ..] => 1,
            ["pnpm" | "yarn" | "npm", "exec" | "dlx", ..] | ["uv" | "poetry" | "pipenv", "run", ..] => 2,
            _ => break,
        };
        if n >= w.len() {
            break;
        }
        wrapped |= !w[0].contains('=') && !w[0].starts_with('-');
        w.drain(..n);
    }
    w.join(" ")
}

/// Git subcommand of a lowercased label, skipping `-c`/`-C <value>`.
pub(super) fn git_sub(l: &str) -> Option<&str> {
    let mut w = words(l);
    if w.next() != Some("git") {
        return None;
    }
    while let Some(x) = w.next() {
        if x == "-c" {
            w.next();
        } else if !x.starts_with('-') {
            return Some(x);
        }
    }
    None
}

/// Words following git subcommand `sub` (skipping `-c`/`-C <value>`), stopping before `--`.
fn git_args_after_sub<'a>(l: &'a str, sub: &str) -> Option<impl Iterator<Item = &'a str>> {
    let mut w = words(l);
    if w.next() != Some("git") {
        return None;
    }
    while let Some(x) = w.next() {
        if matches!(x, "-c" | "-C") {
            w.next();
        } else if !x.starts_with('-') {
            return (x == sub).then(|| w.take_while(|a| *a != "--"));
        }
    }
    None
}

/// Short-form status (`-s`, `--short`, `-sb`), excluding machine-readable `--porcelain` / `-z` / `--verbose`.
pub(super) fn is_git_status_short(l: &str) -> bool {
    let Some(args) = git_args_after_sub(l, "status") else { return false };
    let mut has_short = false;
    for w in args {
        if w.starts_with("--porcelain") || matches!(w, "-z" | "--null" | "-v" | "--verbose" | "--long") {
            return false;
        }
        if w == "-s"
            || w == "--short"
            || (w.starts_with('-')
                && !w.starts_with("--")
                && w.len() > 2
                && w[1..].bytes().all(|b| matches!(b, b's' | b'b'))
                && w[1..].contains('s'))
        {
            has_short = true;
        }
    }
    has_short
}

/// Long-form status only: `-s`, `--short` and `--porcelain` print ` M file` lines the digest has no section for.
pub(super) fn is_git_status(l: &str) -> bool {
    git_sub(l) == Some("status")
        && !words(l).any(|w| {
            w.starts_with("--short") || w.starts_with("--porcelain") || (!w.starts_with("--") && w.starts_with('-') && w.contains('s'))
        })
}

pub(super) fn is_git_stat(l: &str) -> bool {
    let Some(args) = git_args_after_sub(l, "diff").or_else(|| git_args_after_sub(l, "show")) else {
        return false;
    };
    let mut has_stat = false;
    for w in args {
        if matches!(
            w,
            "--numstat" | "--shortstat" | "--name-only" | "--name-status" | "-p" | "--patch" | "-u" | "--raw" | "--summary" | "--compact-summary"
        ) || w.starts_with("--format")
            || w.starts_with("--pretty")
            || w.starts_with("--unified")
            || w.starts_with("-u") && w.len() > 2 && w[2..].bytes().all(|b| b.is_ascii_digit())
        {
            return false;
        }
        if w == "--stat" || w.starts_with("--stat=") {
            has_stat = true;
        }
    }
    has_stat
}

/// Default `git log` only: any custom format or patch flag is left alone.
pub(super) fn is_git_log(l: &str) -> bool {
    git_sub(l) == Some("log")
        && !words(l).skip_while(|w| *w != "log").any(|w| {
            matches!(
                w,
                "-p" | "--patch" | "--graph" | "--oneline" | "--stat" | "--numstat" | "--shortstat"
                    | "--name-only" | "--name-status" | "--raw" | "-u" | "-c" | "--cc" | "-m" | "--summary" | "--notes"
                    | "--show-signature"
            ) || w.starts_with("--pretty")
                || w.starts_with("--format")
                || w.starts_with("--date")
                || w.starts_with("-l") // -L<range>:<file> (the label is lowercased)
        })
}

pub(super) fn is_diff(l: &str) -> bool {
    if l.contains(" --stat") || l.contains(" --numstat") || l.contains(" --shortstat") {
        return false;
    }
    if l.contains(" --name-only") || l.contains(" --name-status") {
        return false;
    }
    match git_sub(l) {
        Some("diff") | Some("show") => true,
        Some("stash") => l.contains(" stash show"),
        _ => false,
    }
}

pub(super) fn is_test(l: &str) -> bool {
    // The runner in command position (`pytest`, `python -m pytest`, `yarn jest`, `cargo nextest`),
    // not anywhere: `rg -n jest` searches for the word.
    let runner = |w: &str| matches!(w, "pytest" | "py.test" | "jest" | "vitest" | "nextest");
    let w: Vec<&str> = words(l).take(3).collect();
    let at_front = match w.as_slice() {
        [first, ..] if runner(first) => true,
        ["python" | "python3" | "py", "-m", r, ..] => runner(r),
        ["yarn" | "pnpm" | "bun" | "bunx" | "npx" | "cargo", r, ..] => runner(r),
        _ => false,
    };
    if at_front {
        return true;
    }
    if !words(l).any(|w| w == "test" || w == "tests" || w.starts_with("test:")) {
        return false;
    }
    ["cargo ", "npm ", "pnpm ", "yarn ", "npx ", "go ", "dotnet ", "mvn ", "gradle ", "make ", "python ", "py "]
        .iter()
        .any(|p| l.starts_with(p))
}

pub(super) fn is_build(l: &str) -> bool {
    const BUILDS: &[&str] = &[
        "cargo build",
        "cargo check",
        "cargo clippy",
        "cargo install",
        "go build",
        "go vet",
        "dotnet publish",
        "dotnet restore",
        "msbuild",
        // installs: progress noise, the summary and errors are what matters
        "npm install",
        "npm i",
        "npm ci",
        "npm add",
        "pnpm install",
        "pnpm i",
        "pnpm add",
        "yarn install",
        "yarn add",
        "pip install",
        "pip3 install",
        "python -m pip install",
        "uv pip install",
        "uv sync",
        "poetry install",
        "npm run build",
        "npm build",
        "pnpm build",
        "pnpm run build",
        "yarn build",
        "yarn run build",
        "tsc",
        "vite build",
        "next build",
        "dotnet build",
        "mvn package",
        "mvn install",
        "gradle build",
        "cmake --build",
    ];
    BUILDS
        .iter()
        .any(|p| l.strip_prefix(p).is_some_and(|r| r.is_empty() || r.starts_with(' ')))
}

pub(super) fn is_runtime(l: &str) -> bool {
    let first = l.split_whitespace().next().unwrap_or("");
    matches!(
        first.trim_end_matches(".exe"),
        "python" | "python3" | "py" | "node" | "tsx"
    )
}

/// Commands whose whole output is one path per line.
pub(super) fn is_pathlist(l: &str) -> bool {
    let mut w = words(l);
    match (w.next(), w.next()) {
        (Some("find" | "fd" | "fdfind"), _) => !words(l).any(|x| x.starts_with("-exec") || x == "-ls"),
        (Some("git"), Some("ls-files")) => true,
        (Some("rg" | "grep"), _) => {
            words(l).any(|x| matches!(x, "--files" | "-l" | "--files-with-matches" | "-rl" | "-lr" | "-Rl"))
        }
        (Some("dir"), _) => words(l).any(|x| x == "/b"),
        _ => false,
    }
}

pub(super) fn is_search(l: &str) -> bool {
    if l.starts_with("git grep") {
        return true;
    }
    ["grep", "rg", "findstr"].iter().any(|p| {
        l == *p || l.starts_with(&format!("{p} ")) || l.ends_with(&format!(" {p}"))
    })
}
