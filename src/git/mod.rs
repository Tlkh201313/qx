//! Git questions answered by reading the repository, without starting git.
//!
//! Nothing is remembered between two calls, so nothing can be stale: every answer reads `.git` and the
//! folders as they are now, as git would. The answer is git's own, byte for byte, or there is none: a flag,
//! a setting, an index feature or a repository state that is not known here returns `None` and git runs.
//! Nothing is written either; git, when it runs, is what refreshes the index.
//!
//! Answered: `status` (long, `--short`, `--porcelain`, `--branch`), `log --oneline -<n>`, `rev-parse` of
//! `HEAD` and the root, `branch --show-current`, and a `diff` that has nothing to show.

mod ignore;
mod index;
mod objects;
mod repo;
mod sha1;
mod status;
#[cfg(test)]
mod tests;

use crate::exec::Outcome;
use repo::Repo;
use std::path::{Path, PathBuf};

type Oid = [u8; 20];

pub fn answer(args: &[String], cwd: Option<&Path>, envs: &[(String, String)]) -> Option<Outcome> {
    let off = envs.iter().rev().find(|(k, _)| k == "QX_GIT").map(|(_, v)| v.clone()).or_else(|| std::env::var("QX_GIT").ok());
    if off.as_deref() == Some("off") {
        return None;
    }
    let mut dir = cwd.map_or_else(std::env::current_dir, |c| Ok(c.to_path_buf())).ok()?;
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    loop {
        let first: &str = args.first()?;
        match first {
            "-C" if args.len() > 2 && !args[1].is_empty() && !args[1].starts_with('/') => {
                dir.push(args[1]);
                args.drain(..2);
            }
            "--no-pager" | "-P" | "--no-optional-locks" => drop(args.remove(0)),
            _ => break,
        }
    }
    let (verb, rest) = args.split_first()?;
    let ask = Ask::of(verb, rest)?;
    let stdout = ask.answer(&dir, envs)?;
    Some(Outcome { stdout, ..Outcome::default() })
}

#[derive(Debug, PartialEq)]
enum Ask {
    Status(StatusAsk),
    /// `git log --oneline -<n>`
    Log(usize),
    Head { short: bool },
    /// The branch name; `for_abbrev_ref` is how `rev-parse --abbrev-ref HEAD` spells it.
    Branch { for_abbrev_ref: bool },
    Top,
    /// `git diff`, answered only when it prints nothing.
    NoDiff { staged: bool, unstaged: bool },
}

#[derive(Debug, PartialEq, Default, Clone, Copy)]
struct StatusAsk {
    style: Style,
    branch: bool,
    no_untracked: bool,
}

#[derive(Debug, PartialEq, Default, Clone, Copy)]
enum Style {
    #[default]
    Long,
    Short,
    /// `--short` with every path from the root, wherever the command runs.
    Porcelain,
}

impl Ask {
    fn of(verb: &str, args: &[&str]) -> Option<Ask> {
        match verb {
            "status" => {
                let mut ask = StatusAsk::default();
                for a in args {
                    match *a {
                        "--short" | "-s" => ask.style = Style::Short,
                        "--porcelain" | "--porcelain=v1" => ask.style = Style::Porcelain,
                        "--branch" | "-b" => ask.branch = true,
                        "-sb" | "-bs" => (ask.style, ask.branch) = (Style::Short, true),
                        "-uno" | "--untracked-files=no" => ask.no_untracked = true,
                        "-unormal" | "--untracked-files=normal" => ask.no_untracked = false,
                        _ => return None,
                    }
                }
                // The long form then says that untracked files are not listed; two styles in one line: git's to sort out.
                let styles = args.iter().filter(|a| matches!(**a, "--short" | "-s" | "-sb" | "-bs") || a.starts_with("--porcelain")).count();
                (styles <= 1 && !(ask.style == Style::Long && ask.no_untracked)).then_some(Ask::Status(ask))
            }
            "log" => {
                let (mut oneline, mut count) = (false, None);
                let mut it = args.iter();
                while let Some(a) = it.next() {
                    let n = match *a {
                        "--oneline" => {
                            oneline = true;
                            continue;
                        }
                        "-n" => *it.next()?,
                        a => a.strip_prefix("--max-count=").or_else(|| a.strip_prefix("-n")).or_else(|| a.strip_prefix('-'))?,
                    };
                    if count.is_some() || n.is_empty() || n.len() > 3 || !n.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    count = n.parse().ok();
                }
                oneline.then_some(Ask::Log(count.filter(|n| *n > 0)?))
            }
            "rev-parse" => match args {
                ["HEAD"] => Some(Ask::Head { short: false }),
                ["--short", "HEAD"] => Some(Ask::Head { short: true }),
                ["--abbrev-ref", "HEAD"] => Some(Ask::Branch { for_abbrev_ref: true }),
                ["--show-toplevel"] => Some(Ask::Top),
                _ => None,
            },
            "branch" => (args == ["--show-current"]).then_some(Ask::Branch { for_abbrev_ref: false }),
            "diff" => {
                let (mut staged, mut unstaged) = (false, true);
                let (flags, paths) = match args.iter().position(|a| *a == "--") {
                    Some(at) => (&args[..at], &args[at + 1..]),
                    None => (args, &[][..]),
                };
                for a in flags {
                    match *a {
                        "--cached" | "--staged" => (staged, unstaged) = (true, false),
                        "HEAD" if !staged => staged = true,
                        "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status" | "-w" | "--check" => {}
                        _ => return None,
                    }
                }
                // Any path inside the repository shows nothing of nothing; one outside it is an error.
                let inside = |p: &&str| !p.is_empty() && !p.contains("..") && !p.starts_with(['/', '\\', ':']) && p.find(':').is_none();
                paths.iter().all(inside).then_some(Ask::NoDiff { staged, unstaged })
            }
            _ => None,
        }
    }

    fn answer(&self, dir: &Path, envs: &[(String, String)]) -> Option<String> {
        let repo = Repo::open(dir, envs)?;
        match *self {
            Ask::Status(ask) => status::print(&repo, ask),
            Ask::Log(n) => log_oneline(&repo, n),
            Ask::Head { short } => {
                let oid = repo.head_oid()?;
                let text = if short { repo.objects()?.abbrev(&oid)? } else { hex(&oid) };
                Some(text + "\n")
            }
            Ask::Branch { for_abbrev_ref } => match (repo.branch()?, for_abbrev_ref) {
                (Some(name), false) => Some(format!("{name}\n")),
                (None, false) => Some(String::new()),
                (Some(name), true) => {
                    repo.head_oid()?;
                    (!repo.ambiguous(&format!("refs/heads/{name}"), &name)?).then(|| format!("{name}\n"))
                }
                (None, true) => repo.head_oid().map(|_| "HEAD\n".to_string()),
            },
            Ask::Top => repo::is_real(&repo.top).then(|| Some(format!("{}\n", slashed(&repo.top)?)))?,
            Ask::NoDiff { staged, unstaged } => {
                let found = status::look(&repo, status::Want { staged, unstaged, untracked: false })?;
                found.changes.is_empty().then(String::new)
            }
        }
    }
}

/// `git log --oneline -<n>`: the newest commit of those at hand, then its parents join them, by date.
fn log_oneline(repo: &Repo, n: usize) -> Option<String> {
    if repo.config.has("log.") || repo.config.has("format.") {
        return None;
    }
    let objects = repo.objects()?;
    let head = repo.head_oid()?;
    let mut seen = std::collections::HashSet::from([head]);
    let mut queue = vec![(objects.commit(&head)?, head)];
    let mut out = String::new();
    for _ in 0..n {
        if queue.is_empty() {
            break;
        }
        let (commit, oid) = queue.remove(0);
        out.push_str(&objects.abbrev(&oid)?);
        out.push(' ');
        out.push_str(&commit.subject()?);
        out.push('\n');
        for parent in commit.parents {
            if seen.insert(parent) {
                let c = objects.commit(&parent)?;
                // Behind every commit of the same date.
                let at = queue.partition_point(|(q, _)| q.date >= c.date);
                queue.insert(at, (c, parent));
            }
        }
    }
    Some(out)
}

fn hex(oid: &[u8]) -> String {
    oid.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Oid> {
    let b = s.as_bytes();
    if b.len() != 40 || !b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut oid = [0; 20];
    for (at, byte) in oid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(oid)
}

/// A Windows path as git prints it.
fn slashed(p: &Path) -> Option<String> {
    Some(p.to_str()?.replace('\\', "/"))
}

/// The bytes of a small file; `Ok(None)` when it is not there. `Err` for anything else.
fn read_if_there(p: &Path) -> Result<Option<Vec<u8>>, ()> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

fn there(p: PathBuf) -> bool {
    // Anything but "not found" counts as there: the caller then leaves the answer to git.
    !matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}
