//! `git status`: `HEAD` against the index, the index against the files, and the files git does not know.

use super::ignore::{ignored, Rules};
use super::index::{stamp, CachedTree, Entry, Index, Stamp};
use super::objects::Objects;
use super::repo::{is_link, Repo};
use super::{read_if_there, sha1, there, Oid, StatusAsk, Style};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Files whose content had to be read since their times alone do not say they are unchanged. Git writes what it
/// learns into the index, this does not: past a few of them, git's run is the one that makes the next cheap.
const MAX_READ: (usize, u64) = (24, 4 << 20);
/// Trees read to find what is staged, and commits walked to count how far a branch is ahead.
const MAX_TREES: usize = 500;
const MAX_WALK: usize = 200;

struct Found {
    /// What is staged and what is not, by path: `A`, `M`, `D` or a space.
    changes: BTreeMap<String, (char, char)>,
    /// Folders with nothing tracked in them stand for their files, with a `/` at their end.
    untracked: Vec<String>,
}

fn look(repo: &Repo, want_untracked: bool) -> Option<Found> {
    let index = Index::read(&repo.dir.join("index"))?;
    let mut changes: BTreeMap<String, (char, char)> = staged(repo, &index)?.into_iter().map(|(path, how)| (path, (how, ' '))).collect();
    let mut walk = Walk::new(repo, &index, want_untracked)?;
    walk.folder(&mut String::new(), 0..index.entries.len(), false)?;
    let mut untracked = walk.untracked;
    untracked.sort_unstable();
    if differs_in_case_only(&index, &untracked) {
        return None;
    }
    let mut read = Reads::default();
    let facts = facts(repo, &index, &walk.seen);
    for ((entry, seen), fact) in index.entries.iter().zip(&walk.seen).zip(facts) {
        let how = match fact {
            Some(fact) if changed(repo, &index, entry, fact, &mut read)? => 'M',
            Some(_) => continue,
            // Not in its folder's list, or gone since. On the disk after all: under a name in other letters, or
            // made just now.
            None if *seen || there(repo.top.join(&entry.path)) => return None,
            None => 'D',
        };
        changes.entry(entry.path.clone()).or_insert((' ', ' ')).1 = how;
    }
    Some(Found { changes, untracked })
}

/// Whether a name git does not know is that of a tracked file or folder in other letters: git then sees the
/// tracked one, and lists what is new inside it.
fn differs_in_case_only(index: &Index, untracked: &[String]) -> bool {
    let names: HashSet<String> = untracked.iter().map(|u| u.to_lowercase()).collect();
    !names.is_empty()
        && index.entries.iter().any(|e| {
            let path = e.path.to_lowercase();
            names.contains(&path) || path.match_indices('/').any(|(at, _)| names.contains(&path[..=at]))
        })
}

#[derive(Clone, Copy)]
struct Fact {
    size: u64,
    created: Stamp,
    modified: Stamp,
}

/// Size and times of the files that were seen, asked of each file. The folder's listing has them too, but
/// from when the file was last closed: a program that writes and keeps it open would go unseen.
fn facts(repo: &Repo, index: &Index, seen: &[bool]) -> Vec<Option<Fact>> {
    let mut out = vec![None; seen.len()];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let part = seen.len().div_ceil(threads).max(150);
    let ask = |out: &mut [Option<Fact>], from: usize| {
        for (at, fact) in out.iter_mut().enumerate().filter(|(at, _)| seen[from + at]) {
            *fact = fact_of(&repo.top.join(&index.entries[from + at].path));
        }
    };
    std::thread::scope(|s| {
        let mut parts = out.chunks_mut(part).enumerate();
        let first = parts.next();
        for (n, part_out) in parts {
            s.spawn(move || ask(part_out, n * part));
        }
        if let Some((_, part_out)) = first {
            ask(part_out, 0);
        }
    });
    out
}

fn fact_of(file: &Path) -> Option<Fact> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileAttributesExW(name: *const u16, level: i32, data: *mut [u32; 9]) -> i32;
    }
    // Attributes, then created, read, written and size, each in two halves.
    let mut d = [0u32; 9];
    // SAFETY: the name ends with a NUL, and `d` is as large as the call writes.
    if unsafe { GetFileAttributesExW(crate::resolve::wide(file).as_ptr(), 0, &mut d) } == 0 || d[0] & 0x410 != 0 {
        return None;
    }
    let time = |at: usize| stamp(u64::from(d[at + 1]) << 32 | u64::from(d[at]));
    Some(Fact { size: u64::from(d[7]) << 32 | u64::from(d[8]), created: time(1), modified: time(5) })
}

/// The files in which the index differs from the tree of `HEAD`.
fn staged(repo: &Repo, index: &Index) -> Option<Vec<(String, char)>> {
    let objects = repo.objects()?;
    let tree = objects.commit(&repo.head_oid()?)?.tree;
    let mut c = Compare { objects: &objects, index, same: vec![false; index.entries.len()], head: HashMap::new(), trees: 0 };
    c.folder("", &tree, 0..index.entries.len(), index.tree.as_ref())?;
    let mut out = Vec::new();
    for (entry, _) in index.entries.iter().zip(&c.same).filter(|(_, same)| !**same) {
        match c.head.remove(&entry.path) {
            None => out.push((entry.path.clone(), 'A')),
            Some(was) if was != (entry.mode, entry.oid) => out.push((entry.path.clone(), 'M')),
            Some(_) => {}
        }
    }
    // One added and one gone may be a rename, which takes a look at how alike they are.
    if !c.head.is_empty() && out.iter().any(|(_, how)| *how == 'A') {
        return None;
    }
    out.extend(c.head.into_keys().map(|path| (path, 'D')));
    Some(out)
}

struct Compare<'a> {
    objects: &'a Objects,
    index: &'a Index,
    /// Entries inside a folder whose tree is the one in `HEAD`.
    same: Vec<bool>,
    /// The files of the other folders in `HEAD`.
    head: HashMap<String, (u32, Oid)>,
    trees: usize,
}

impl Compare<'_> {
    fn folder(&mut self, at: &str, tree: &Oid, here: Range<usize>, cached: Option<&CachedTree>) -> Option<()> {
        if cached.and_then(|c| c.files) == Some((here.len(), *tree)) {
            self.same[here].fill(true);
            return Some(());
        }
        self.trees += 1;
        if self.trees > MAX_TREES || crate::exec::should_stop() {
            return None;
        }
        for (mode, name, oid) in self.objects.tree(tree)? {
            match mode {
                0o40000 => {
                    let below = format!("{at}{name}/");
                    let range = self.index.below(here.clone(), &below);
                    let cached = cached.and_then(|c| c.below.iter().find(|(n, _)| *n == name)).map(|(_, c)| c);
                    self.folder(&below, &oid, range, cached)?;
                }
                0o100644 | 0o100755 => drop(self.head.insert(format!("{at}{name}"), (mode, oid))),
                _ => return None,
            }
        }
        Some(())
    }
}

struct Walk<'a> {
    repo: &'a Repo,
    index: &'a Index,
    want_untracked: bool,
    /// The entries whose file is in its folder's listing.
    seen: Vec<bool>,
    untracked: Vec<String>,
    /// The ignore rules in force, the weakest first: the user's, the repository's, then folder by folder.
    rules: Vec<Rules>,
}

struct Item {
    name: String,
    dir: bool,
    link: bool,
}

impl<'a> Walk<'a> {
    fn new(repo: &'a Repo, index: &'a Index, want_untracked: bool) -> Option<Walk<'a>> {
        let mut rules = Vec::new();
        if want_untracked {
            let user = repo.config.last("core.excludesfile").map_or_else(|| repo.config.user.join("ignore"), PathBuf::from);
            for file in [user, repo.common.join("info").join("exclude")] {
                if let Some(text) = read_if_there(&file).ok()? {
                    rules.push(Rules::parse("", &text)?);
                }
            }
        }
        let seen = vec![false; index.entries.len()];
        Some(Walk { repo, index, want_untracked, seen, untracked: Vec::new(), rules })
    }

    fn list(&self, at: &str) -> Option<Vec<Item>> {
        // Git itself cannot open what is deeper.
        if crate::exec::should_stop() || self.repo.top.as_os_str().len() + at.len() > 235 {
            return None;
        }
        let mut items = Vec::new();
        for e in std::fs::read_dir(self.repo.top.join(at)).ok()? {
            let e = e.ok()?;
            let md = e.metadata().ok()?;
            items.push(Item {
                name: e.file_name().into_string().ok()?,
                dir: md.file_attributes() & 0x10 != 0,
                link: is_link(&md),
            });
        }
        Some(items)
    }

    /// Puts the folder's own ignore rules in force; how many lists there were before.
    fn enter(&mut self, at: &str, items: &[Item]) -> Option<usize> {
        let before = self.rules.len();
        if let Some(file) = items.iter().find(|i| i.name.eq_ignore_ascii_case(".gitignore")) {
            if file.link || file.dir {
                return None;
            }
            let text = std::fs::read(self.repo.top.join(at).join(&file.name)).ok()?;
            self.rules.push(Rules::parse(at, &text)?);
        }
        Some(before)
    }

    /// A folder with tracked files in it, `here` in the index. `out`: it is ignored, and with it all that is not tracked.
    fn folder(&mut self, at: &mut String, here: Range<usize>, out: bool) -> Option<()> {
        let items = self.list(at)?;
        let before = if self.want_untracked && !out { self.enter(at, &items)? } else { self.rules.len() };
        let own = at.len();
        for item in &items {
            at.truncate(own);
            if item.name.eq_ignore_ascii_case(".git") {
                // Another repository inside this one.
                if own > 0 {
                    return None;
                }
                continue;
            }
            at.push_str(&item.name);
            if item.dir && !item.link {
                at.push('/');
                let below = self.index.below(here.clone(), at);
                if !below.is_empty() {
                    let gone = out || (self.want_untracked && ignored(&self.rules, &at[..at.len() - 1], true));
                    self.folder(at, below, gone)?;
                    continue;
                }
                at.pop();
            }
            let known = self.index.entries[here.clone()].binary_search_by(|e| e.path.as_str().cmp(at));
            if let Ok(n) = known {
                if item.dir || item.link {
                    return None;
                }
                self.seen[here.start + n] = true;
                continue;
            }
            if !self.want_untracked || out || ignored(&self.rules, at, item.dir && !item.link) {
                continue;
            }
            if item.link {
                return None;
            }
            if !item.dir {
                self.untracked.push(at.clone());
            } else {
                at.push('/');
                if self.holds_any(at)? {
                    self.untracked.push(at.clone());
                }
            }
        }
        at.truncate(own);
        self.rules.truncate(before);
        Some(())
    }

    /// Whether a folder with nothing tracked in it holds a file that is not ignored: only then git names it.
    fn holds_any(&mut self, at: &mut String) -> Option<bool> {
        let items = self.list(at)?;
        if items.iter().any(|i| i.name.eq_ignore_ascii_case(".git")) {
            return None;
        }
        let before = self.enter(at, &items)?;
        let own = at.len();
        let mut any = false;
        for item in &items {
            at.truncate(own);
            at.push_str(&item.name);
            if ignored(&self.rules, at, item.dir && !item.link) {
                continue;
            }
            if item.link {
                return None;
            }
            at.push('/');
            if !item.dir || self.holds_any(at)? {
                any = true;
                break;
            }
        }
        at.truncate(own);
        self.rules.truncate(before);
        Some(any)
    }
}

#[derive(Default)]
struct Reads {
    files: usize,
    bytes: u64,
}

/// Whether the file differs from what the index has. Git's rule: another size is a change; the same size and
/// times are none, unless the file is as young as the index; for the rest the content decides.
fn changed(repo: &Repo, index: &Index, entry: &Entry, file: Fact, read: &mut Reads) -> Option<bool> {
    const EMPTY: Oid = [
        0xe6, 0x9d, 0xe2, 0x9b, 0xb2, 0xd1, 0xd6, 0x43, 0x4b, 0x8b, 0x29, 0xae, 0x77, 0x5a, 0xd8, 0xc2, 0xe4, 0x8c, 0x53, 0x91,
    ];
    let size = u32::try_from(file.size).ok()?;
    // 0 is also what git writes for "look at the content".
    let sized = entry.size != 0 || entry.oid == EMPTY;
    if sized && entry.size != size {
        return Some(true);
    }
    // As young as the index counts in whole seconds, as in git.
    if sized && entry.modified == file.modified && entry.created == file.created && entry.modified.0 < index.written.0 {
        return Some(false);
    }
    (read.files, read.bytes) = (read.files + 1, read.bytes + file.size);
    if read.files > MAX_READ.0 || read.bytes > MAX_READ.1 {
        return None;
    }
    let content = std::fs::read(repo.top.join(&entry.path)).ok()?;
    if content.len() as u64 != file.size {
        return None;
    }
    attributes_allow(repo, index, entry, &content)?;
    if sha1::blob(&content) == entry.oid {
        return Some(false);
    }
    let turns = matches!(repo.config.last("core.autocrlf").map(str::to_ascii_lowercase).as_deref(), Some("true" | "yes" | "on" | "1" | "input"));
    if !turns || !content.contains(&b'\r') {
        return Some(true);
    }
    // Git stores such a file with `\n` alone, unless it takes it for a binary one.
    let text = String::from_utf8(content).ok()?;
    let lines = text.replace("\r\n", "\n");
    if lines.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t')) {
        return None;
    }
    Some(sha1::blob(lines.as_bytes()) != entry.oid)
}

/// `None` when `.gitattributes` may have git change the content before it compares it.
fn attributes_allow(repo: &Repo, index: &Index, entry: &Entry, content: &[u8]) -> Option<()> {
    let mut files = vec![repo.common.join("info").join("attributes"), repo.config.user.join("attributes")];
    let mut folder = repo.top.join(&entry.path);
    while folder.pop() && folder.starts_with(&repo.top) {
        files.push(folder.join(".gitattributes"));
    }
    let any_tracked = index.entries.iter().any(|e| e.path.ends_with(".gitattributes"));
    for file in files {
        match read_if_there(&file).ok()? {
            Some(text) => {
                let text = String::from_utf8(text).ok()?;
                if content.contains(&b'\r') || ["filter", "ident", "encoding", "[attr]"].iter().any(|w| text.contains(w)) {
                    return None;
                }
            }
            // Git takes a missing one from the index.
            None if any_tracked && content.contains(&b'\r') => return None,
            None => {}
        }
    }
    Some(())
}

/// `git status`, whole.
pub(super) fn print(repo: &Repo, ask: StatusAsk) -> Option<String> {
    let long = ask.style == Style::Long;
    if repo.config.has("status.") || (long && repo.config.has("advice.status")) {
        return None;
    }
    if long {
        // A merge, rebase, cherry-pick, revert or bisect under way has its own text.
        let under_way = ["MERGE_HEAD", "rebase-merge", "rebase-apply", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG", "sequencer", "MERGE_AUTOSTASH"];
        if under_way.iter().any(|f| there(repo.dir.join(f))) {
            return None;
        }
    }
    let mut out = String::new();
    if long || ask.branch {
        head_line(repo, long, &mut out)?;
    }
    let found = look(repo, !ask.no_untracked)?;
    let prefix = if ask.style == Style::Porcelain { "" } else { &repo.prefix };
    let name = |path: &str| shown(repo, prefix, path, !long);
    if !long {
        for (path, (x, y)) in &found.changes {
            out.push_str(&format!("{x}{y} {}\n", name(path)?));
        }
        for path in &found.untracked {
            out.push_str(&format!("?? {}\n", name(path)?));
        }
        return Some(out);
    }
    let mut part = |title: &str, hints: &[&str], lines: Vec<String>| {
        if !lines.is_empty() {
            let hints: String = hints.iter().map(|h| format!("  ({h})\n")).collect();
            out.push_str(&format!("{title}:\n{hints}{}\n", lines.concat()));
        }
    };
    let row = |how: char, path: &str| {
        let what = match how {
            'A' => "new file:   ",
            'M' => "modified:   ",
            _ => "deleted:    ",
        };
        Some(format!("\t{what}{}\n", name(path)?))
    };
    let rows = |pick: fn(&(char, char)) -> char| -> Option<Vec<String>> {
        found.changes.iter().filter(|(_, c)| pick(c) != ' ').map(|(path, c)| row(pick(c), path)).collect()
    };
    let (staged, unstaged) = (rows(|c| c.0)?, rows(|c| c.1)?);
    let gone = found.changes.values().any(|c| c.1 == 'D');
    let (any_staged, any_unstaged) = (!staged.is_empty(), !unstaged.is_empty());
    part("Changes to be committed", &["use \"git restore --staged <file>...\" to unstage"], staged);
    let add = if gone { "use \"git add/rm <file>...\" to update what will be committed" } else { "use \"git add <file>...\" to update what will be committed" };
    part("Changes not staged for commit", &[add, "use \"git restore <file>...\" to discard changes in working directory"], unstaged);
    let untracked = found.untracked.iter().map(|p| Some(format!("\t{}\n", name(p)?))).collect::<Option<Vec<_>>>()?;
    part("Untracked files", &["use \"git add <file>...\" to include in what will be committed"], untracked);
    out.push_str(match (any_staged, any_unstaged, found.untracked.is_empty()) {
        (true, ..) => "",
        (_, true, _) => "no changes added to commit (use \"git add\" and/or \"git commit -a\")\n",
        (_, _, false) => "nothing added to commit but untracked files present (use \"git add\" to track)\n",
        _ => "nothing to commit, working tree clean\n",
    });
    Some(out)
}

/// The branch and how it stands to the one it follows.
fn head_line(repo: &Repo, long: bool, out: &mut String) -> Option<()> {
    let Some(branch) = repo.branch()? else {
        // The long form says from where, which the reflog knows.
        out.push_str((!long).then_some("## HEAD (no branch)\n")?);
        return Some(());
    };
    let mine = repo.head_oid()?;
    let Some(up) = repo.upstream(&branch)? else {
        out.push_str(&if long { format!("On branch {branch}\n") } else { format!("## {branch}\n") });
        return Some(());
    };
    let short = up.strip_prefix("refs/remotes/")?;
    if repo.ambiguous(&up, short)? {
        return None;
    }
    let (ahead, behind) = distance(repo, mine, repo.find_ref(&up)??)?;
    if !long {
        let how = match (ahead, behind) {
            (0, 0) => String::new(),
            (n, 0) => format!(" [ahead {n}]"),
            (_, n) => format!(" [behind {n}]"),
        };
        out.push_str(&format!("## {branch}...{short}{how}\n"));
        return Some(());
    }
    let commits = |n: usize| format!("{n} commit{}", if n == 1 { "" } else { "s" });
    let how = match (ahead, behind) {
        (0, 0) => format!("up to date with '{short}'.\n"),
        (n, 0) => format!("ahead of '{short}' by {}.\n  (use \"git push\" to publish your local commits)\n", commits(n)),
        (_, n) => format!("behind '{short}' by {}, and can be fast-forwarded.\n  (use \"git pull\" to update your local branch)\n", commits(n)),
    };
    out.push_str(&format!("On branch {branch}\nYour branch is {how}\n"));
    Some(())
}

/// Commits only `mine` has and commits only `theirs` has. Counted where one leads straight to the other, with no
/// merge between them: then none of those between can be on the other side too. The rest is git's.
fn distance(repo: &Repo, mine: Oid, theirs: Oid) -> Option<(usize, usize)> {
    if mine == theirs {
        return Some((0, 0));
    }
    let objects = repo.objects()?;
    let steps = |from: Oid, to: Oid| {
        let mut at = from;
        for n in 1..=MAX_WALK {
            let [parent] = objects.commit(&at)?.parents[..] else { return None };
            if parent == to {
                return Some(n);
            }
            at = parent;
        }
        None
    };
    steps(mine, theirs).map(|n| (n, 0)).or_else(|| steps(theirs, mine).map(|n| (0, n)))
}

/// A path as git prints it: from the folder of the call, quoted where git quotes.
fn shown(repo: &Repo, prefix: &str, path: &str, quote_spaces: bool) -> Option<String> {
    let mut common = 0;
    for part in prefix.split_inclusive('/') {
        if !path[common..].starts_with(part) {
            break;
        }
        common += part.len();
    }
    // The folder the call is made in or one above it, untracked or in the place of a tracked file.
    let around = prefix.strip_prefix(path).is_some_and(|rest| path.ends_with('/') || rest.starts_with('/'));
    if common == path.len() || around {
        return None;
    }
    let path = "../".repeat(prefix[common..].matches('/').count()) + &path[common..];
    let octal = !matches!(repo.config.last("core.quotepath").map(str::to_ascii_lowercase).as_deref(), Some("false" | "no" | "off" | "0"));
    let bytes = octal && !path.is_ascii();
    let spaces = quote_spaces && path.contains(' ');
    if !bytes && !spaces {
        return Some(path);
    }
    let text: String = if bytes { path.bytes().map(|b| if b < 0x80 { char::from(b).to_string() } else { format!("\\{b:03o}") }).collect() } else { path };
    Some(format!("\"{text}\""))
}
