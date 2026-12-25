//! What read-only git commands answered, kept while nothing they read has changed.
//!
//! The rule for an answer: it was produced by a real run, no change that can matter was queued by the kernel
//! between just before that run and now, and the files outside the watched folders (git's own configuration)
//! are the ones that were there when the repository was checked. Watched are the work tree and the common git
//! folder (`index::Changes`), read by whoever asks, so there is no moment at which a change is known to the
//! disk and not to the asker. What does not matter is a short list: `*.lock` files of git, the index of other
//! worktrees, and what lies below a folder git ignores as a whole. Everything else makes every answer old.
//!
//! Which commands: `allowed` names every option it accepts. Which repositories: `read_facts` names every
//! setting it accepts, and walks the tree once for what leads out of it (junctions, nested repositories).
//! Anything else runs as if this file were not here.
//!
//! When the session is quiet, the answers it asked for and that got old are made again at low priority
//! (`refresh`). Each ask pays for `CREDIT` such runs, so a command nobody repeats stops costing.
//! `QX_GIT_MEMORY=off` turns it off.

use crate::exec::{self, ErrTo, Outcome};
use crate::history::Fnv;
use crate::index::{for_each_change, is_short_name, Batch, Changes, ADDED, MODIFIED, RENAMED_NEW};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const MAX_REPOS: usize = 4;
const MAX_KEPT: usize = 24;
const MAX_ANSWER: usize = 1 << 20;
/// Runs in the quiet that one ask pays for.
const CREDIT: u8 = 3;
/// No call ran for this long: the session is quiet.
const QUIET: Duration = Duration::from_millis(100);
const RUN_LIMIT: Duration = Duration::from_secs(20);
/// Folders looked at for links and nested repositories; a bigger tree is left to git.
const MAX_DIRS: usize = 50_000;
const FINGERPRINT: &str = "\0fingerprint";

static ON: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static NUDGE: OnceLock<Mutex<Sender<()>>> = OnceLock::new();
static REPOS: Mutex<Vec<(PathBuf, Arc<Slot>)>> = Mutex::new(Vec::new());
/// Work trees this file leaves to git, why, and since when; asked again after a minute.
static REFUSED: Mutex<Vec<(PathBuf, String, Instant)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn trace(msg: impl FnOnce() -> String) {
    static WANTED: OnceLock<bool> = OnceLock::new();
    if *WANTED.get_or_init(|| std::env::var_os("QX_GIT_TRACE").is_some()) {
        eprintln!("[gitmem] {}", msg());
    }
}

// ------------------------------------------------------------------- calls

/// The server lives on: remember, and refresh in the quiet.
pub fn start() {
    if std::env::var("QX_GIT_MEMORY").is_ok_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
        return;
    }
    let (nudge, nudged) = channel::<()>();
    let quiet = move || {
        crate::warmup::below_normal();
        while nudged.recv().is_ok() {
            loop {
                match nudged.recv_timeout(QUIET) {
                    Ok(()) => {}
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            refresh();
        }
    };
    if std::thread::Builder::new().name("qx-git".into()).spawn(quiet).is_ok() && NUDGE.set(Mutex::new(nudge)).is_ok() {
        ON.store(true, Ordering::SeqCst);
    }
}

/// Held while a call is answered. Its end is when the quiet begins.
pub struct Call;

impl Call {
    pub fn begin() -> Call {
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Call
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        if let Some(n) = NUDGE.get() {
            let _ = lock(n).send(());
        }
    }
}

/// Who reads git's stdout: the reply, or the next stage of a pipe, whole or its first lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reader {
    Reply,
    Pipe(Option<usize>),
}

#[derive(Clone)]
pub enum Body {
    Text(String),
    Bytes(Vec<u8>),
}

impl Body {
    fn len(&self) -> usize {
        match self {
            Body::Text(t) => t.len(),
            Body::Bytes(b) => b.len(),
        }
    }
}

pub enum Asked {
    /// Not a command this file answers.
    No,
    Hit(Outcome, Body),
    /// Run it, then hand the result to `Pending::keep`.
    Miss(Pending),
}

pub struct Pending {
    slot: Arc<Slot>,
    key: Key,
    seq: u64,
    /// The repository had passed when the run began. A setting could have changed between a run and a later check.
    passed: bool,
}

struct Slot {
    repo: Mutex<Repo>,
    /// A run in the quiet ended.
    done: Condvar,
}

#[derive(Clone, PartialEq)]
struct Key {
    args: Vec<String>,
    cwd: PathBuf,
    reader: Reader,
    /// The paths the command can mean by its words, below the root, with `/`.
    paths: Vec<String>,
}

struct Kept {
    key: Key,
    seq: u64,
    answer: Option<(i32, Body, Option<String>)>,
    credit: u8,
    running: bool,
    took: Duration,
}

/// What `cmd` would answer, if that is known.
pub fn ask(cmd: &Command, reader: Reader, err: ErrTo) -> Asked {
    if !ON.load(Ordering::Relaxed) || !is_git(cmd) {
        return Asked::No;
    }
    ask_git(cmd, reader, err).unwrap_or(Asked::No)
}

fn is_git(cmd: &Command) -> bool {
    let exe = Path::new(cmd.get_program());
    exe.is_absolute() && exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("git.exe"))
}

fn ask_git(cmd: &Command, reader: Reader, err: ErrTo) -> Option<Asked> {
    let args: Vec<String> = cmd.get_args().map(|a| a.to_str().map(String::from)).collect::<Option<_>>()?;
    let call = allowed(&args)?;
    let here = match cmd.get_current_dir() {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir().ok()?,
    };
    let cwd = std::fs::canonicalize(call.dir.map_or(here.clone(), |d| here.join(d))).ok()?;
    let (env, envs) = environment(cmd)?;
    let (slot, root) = slot_for(&cwd, Path::new(cmd.get_program()), env, envs)?;
    let below = cwd.strip_prefix(&root).ok()?.to_str()?.replace('\\', "/");
    let paths = std::iter::once(below.clone()).chain(call.words.iter().map(|w| join(&below, w))).collect();
    look(slot, Key { args, cwd: here, reader, paths }, err)
}

/// The kept value of `history`'s tree fingerprint, or a new one by `make`.
pub fn fingerprint(root: &Path, make: Make) -> Option<String> {
    let asked = || {
        if !ON.load(Ordering::Relaxed) {
            return None;
        }
        let cmd = exec::build_command("git", &[]).ok().filter(is_git)?;
        let cwd = std::fs::canonicalize(root).ok()?;
        let (env, envs) = environment(&cmd)?;
        let (slot, at) = slot_for(&cwd, Path::new(cmd.get_program()), env, envs)?;
        *lock(&FINGERPRINTS) = Some(make);
        (at == cwd).then_some(())?;
        look(slot, Key { args: vec![FINGERPRINT.into()], cwd: root.to_path_buf(), reader: Reader::Reply, paths: vec![] }, ErrTo::Capture)
    };
    match asked() {
        Some(Asked::Hit(o, Body::Text(fp))) if o.code == 0 => Some(fp),
        Some(Asked::Miss(p)) => {
            let fp = make(root);
            if let Some(fp) = &fp {
                p.keep(&Outcome::default(), Body::Text(fp.clone()), ErrTo::Capture);
            }
            fp
        }
        _ => make(root),
    }
}

type Make = fn(&Path) -> Option<String>;
static FINGERPRINTS: Mutex<Option<Make>> = Mutex::new(None);

fn look(slot: Arc<Slot>, key: Key, err: ErrTo) -> Option<Asked> {
    let begun = Instant::now();
    let mut repo = lock(&slot.repo);
    if let Some(k) = repo.kept.iter().find(|k| k.key == key && k.running) {
        // It is being made right now: started after the last change that was seen, so its answer will do.
        let until = begun + (k.took + Duration::from_millis(30)).min(Duration::from_millis(150));
        while repo.kept.iter().any(|k| k.key == key && k.running) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            repo = slot.done.wait_timeout(repo, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    repo.check();
    if repo.gone {
        drop(repo);
        lock(&REPOS).retain(|(_, s)| !Arc::ptr_eq(s, &slot));
        return None;
    }
    repo.tries = 0;
    let seq = repo.seq;
    let passed = repo.facts.is_some();
    let ready = passed && !repo.names_ignored(&key);
    let at = repo.entry(&key);
    let k = &mut repo.kept[at];
    k.credit = CREDIT;
    if let Some((code, body, stderr)) = k.answer.as_ref().filter(|_| ready && k.seq == seq) {
        // With `2>&1` the order of the two is not known, unless there is only one.
        let stderr = match (err, stderr) {
            (ErrTo::Null, _) => Some(""),
            (ErrTo::Capture, Some(e)) => Some(e.as_str()),
            (ErrTo::Merged, Some(e)) if e.is_empty() => Some(""),
            _ => None,
        };
        if let Some(stderr) = stderr {
            trace(|| format!("hit {:?} in {:?}", key.args, begun.elapsed()));
            let o = Outcome { code: *code, stderr: stderr.into(), elapsed: begun.elapsed(), ..Outcome::default() };
            return Some(Asked::Hit(o, body.clone()));
        }
    }
    trace(|| format!("miss {:?} facts {} seq {seq} in {:?}", key.args, ready, begun.elapsed()));
    drop(repo);
    Some(Asked::Miss(Pending { slot, key, seq, passed }))
}

impl Pending {
    pub fn keep(self, o: &Outcome, body: Body, err: ErrTo) {
        let stderr = match err {
            ErrTo::Capture => Some(o.stderr.clone()),
            ErrTo::Null => None,
            ErrTo::Merged => return,
        };
        if self.passed {
            lock(&self.slot.repo).keep(&self.key, self.seq, o, body, stderr);
        }
    }
}

// -------------------------------------------------------------- repository

struct Repo {
    root: PathBuf,
    exe: PathBuf,
    env: u64,
    envs: Vec<(OsString, OsString)>,
    /// `.git` is a file: the git folder is `git`, inside the common one.
    linked: bool,
    git: PathBuf,
    common: PathBuf,
    /// The work tree, and the common git folder when it lies elsewhere.
    trees: Vec<Tree>,
    /// Moves with every change that can matter. An answer is good for the number it was made at.
    seq: u64,
    /// Moves when what `facts` rest on may have changed.
    rules: u64,
    /// The files outside the watched folders that git reads, as they were when the repository passed.
    facts: Option<Vec<(PathBuf, Stamp)>>,
    /// Folders and files git ignores as a whole. `None`: not known (any more).
    ignored: Option<HashSet<String>>,
    /// They were ignored before the index or a rule changed.
    suspects: HashSet<String>,
    want_ignored: bool,
    /// Every path that changed since `ignored` was last asked for.
    noise: Option<Vec<String>>,
    /// New names nobody has looked at for links yet.
    fresh: Vec<String>,
    tries: u8,
    kept: Vec<Kept>,
    /// The folder at this path is not the watched one any more.
    gone: bool,
}

struct Tree {
    path: PathBuf,
    id: [u32; 3],
    changes: Changes,
    work: bool,
}

enum Job {
    Facts,
    Ignored,
    Answer(Key),
}

fn slot_for(cwd: &Path, exe: &Path, env: u64, envs: Vec<(OsString, OsString)>) -> Option<(Arc<Slot>, PathBuf)> {
    let mut root = None;
    for dir in cwd.ancestors() {
        if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
            root = Some(dir.to_path_buf());
            break;
        }
        // Git also takes a folder that looks like a bare repository.
        if std::fs::symlink_metadata(dir.join("HEAD")).is_ok() {
            return None;
        }
    }
    let root = root?;
    let mut repos = lock(&REPOS);
    if let Some(at) = repos.iter().position(|(r, _)| *r == root) {
        let entry = repos.remove(at);
        let slot = entry.1.clone();
        repos.push(entry);
        drop(repos);
        let repo = lock(&slot.repo);
        let same = repo.env == env && repo.exe == exe;
        drop(repo);
        return same.then_some((slot, root));
    }
    {
        let mut refused = lock(&REFUSED);
        let again = std::env::var("QX_GIT_REFUSED_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(60_000);
        refused.retain(|(_, _, at)| at.elapsed() < Duration::from_millis(again));
        if refused.iter().any(|(r, _, _)| *r == root) {
            return None;
        }
    }
    match Repo::open(&root, exe, env, envs) {
        Ok(repo) => {
            let slot = Arc::new(Slot { repo: Mutex::new(repo), done: Condvar::new() });
            if repos.len() >= MAX_REPOS {
                repos.remove(0);
            }
            repos.push((root.clone(), slot.clone()));
            Some((slot, root))
        }
        Err(why) => {
            refuse(&root, why);
            None
        }
    }
}

fn refuse(root: &Path, why: String) {
    trace(|| format!("left to git: {} ({why})", root.display()));
    lock(&REFUSED).push((root.to_path_buf(), why, Instant::now()));
}

impl Repo {
    fn open(root: &Path, exe: &Path, env: u64, envs: Vec<(OsString, OsString)>) -> Result<Repo, String> {
        let dot = root.join(".git");
        let md = std::fs::symlink_metadata(&dot).map_err(|e| e.to_string())?;
        if md.file_type().is_symlink() {
            return Err(".git is a link".into());
        }
        let linked = md.is_file();
        let one_line = |p: &Path| std::fs::read_to_string(p).map(|t| t.trim_end_matches(['\n', '\r']).to_string());
        let (git, common) = if linked {
            let text = one_line(&dot).map_err(|e| e.to_string())?;
            let git = std::fs::canonicalize(root.join(text.strip_prefix("gitdir: ").ok_or("strange .git file")?)).map_err(|e| e.to_string())?;
            let common = one_line(&git.join("commondir")).map_err(|_| "a git folder without commondir")?;
            let common = std::fs::canonicalize(git.join(common)).map_err(|e| e.to_string())?;
            if !git.starts_with(&common) {
                return Err("git folder outside the common one".into());
            }
            (git, common)
        } else {
            if dot.join("commondir").exists() {
                return Err("commondir in .git".into());
            }
            (dot.clone(), dot)
        };
        let mut trees = vec![Tree::watch(root, true)?];
        if linked && common.starts_with(root) {
            return Err("the common git folder lies inside the work tree".into());
        }
        if linked {
            trees.push(Tree::watch(&common, false)?);
        }
        Ok(Repo {
            root: root.to_path_buf(),
            exe: exe.to_path_buf(),
            env,
            envs,
            linked,
            git,
            common,
            trees,
            seq: 1,
            rules: 0,
            facts: None,
            ignored: None,
            suspects: HashSet::new(),
            want_ignored: false,
            noise: None,
            fresh: Vec::new(),
            tries: 0,
            kept: Vec::new(),
            gone: false,
        })
    }

    /// Take in every change the kernel has queued, then compare the files outside. After this, `seq` is now.
    fn check(&mut self) {
        for at in 0..self.trees.len() {
            loop {
                match self.trees[at].changes.next() {
                    Batch::None => break,
                    Batch::Lost => {
                        trace(|| "changes lost".into());
                        self.forget_rules();
                        self.seq += 1;
                        if !self.trees[at].changes.resume() {
                            self.gone = true;
                            return;
                        }
                    }
                    Batch::Some(bytes) => {
                        let work = self.trees[at].work;
                        for_each_change(&bytes, |action, rel| {
                            self.change(work, action, rel);
                            true
                        });
                    }
                }
            }
        }
        if self.trees.iter().any(|t| os::folder_id(&t.path) != Some(t.id)) {
            self.gone = true;
        }
        if self.facts.as_ref().is_some_and(|f| f.iter().any(|(p, s)| os::stamp(p) != *s)) {
            trace(|| "a file outside changed".into());
            self.forget_rules();
            self.seq += 1;
        }
    }

    /// The repository has to pass again.
    fn forget_rules(&mut self) {
        self.facts = None;
        self.rules += 1;
        self.forget_ignored();
        if let Some(n) = &mut self.noise {
            n.push(String::new()); // matches nothing: what is being asked right now cannot be used
        }
    }

    fn forget_ignored(&mut self) {
        if let Some(set) = self.ignored.take() {
            self.suspects = set;
        }
    }

    fn change(&mut self, work: bool, action: u32, rel: &str) {
        let in_git = if work { if self.linked { None } else { rel.strip_prefix(".git/") } } else { Some(rel) };
        if let Some(g) = in_git {
            if g.ends_with(".lock") {
                return;
            }
            let own = if self.linked { self.git.strip_prefix(&self.common).ok().and_then(|p| p.to_str()).map(|p| p.replace('\\', "/")) } else { None };
            let own_index = own.map_or("index".to_string(), |o| format!("{o}/index"));
            if g == own_index {
                self.forget_ignored();
                if let Some(n) = &mut self.noise {
                    n.push(String::new());
                }
            } else if g == "index" || (g.starts_with("worktrees/") && g.ends_with("/index")) {
                return; // another worktree's
            }
            let last = g.rsplit('/').next().unwrap_or(g);
            if g.starts_with("info") || g.starts_with("hooks") || matches!(g, "objects/info" | "objects/info/alternates") || matches!(last, "config" | "config.worktree" | "commondir" | "gitdir") || is_short_name(last) {
                self.forget_rules();
            }
            self.seq += 1;
            return;
        }
        if work && !self.linked && rel == ".git" && action == MODIFIED {
            return; // a name in it changed, which is told by itself
        }
        if let Some(n) = &mut self.noise {
            if n.len() < 20_000 {
                n.push(rel.to_string());
            }
        }
        if let Some(set) = &self.ignored {
            if ignored_change(set, action, rel) {
                return;
            }
            if set.contains(rel) {
                self.forget_ignored(); // it went, or came back as something else
            }
        } else if ignored_change(&self.suspects, action, rel) {
            self.want_ignored = true;
        }
        let last = rel.rsplit('/').next().unwrap_or(rel);
        if last.eq_ignore_ascii_case(".gitignore") {
            self.forget_ignored();
        }
        if rel.split('/').any(|c| c.eq_ignore_ascii_case(".git")) || is_short_name(last) {
            self.forget_rules();
            self.gone |= rel == ".git";
        }
        if matches!(action, ADDED | RENAMED_NEW) {
            if self.fresh.len() < 256 {
                self.fresh.push(rel.to_string());
            } else {
                self.forget_rules();
            }
        }
        self.seq += 1;
    }

    fn entry(&mut self, key: &Key) -> usize {
        if let Some(at) = self.kept.iter().position(|k| k.key == *key) {
            let k = self.kept.remove(at);
            self.kept.push(k);
        } else {
            if self.kept.len() >= MAX_KEPT {
                self.kept.remove(0);
            }
            self.kept.push(Kept { key: key.clone(), seq: 0, answer: None, credit: 0, running: false, took: Duration::ZERO });
        }
        self.kept.len() - 1
    }

    /// Whether a word of the command is a path whose coming and going is not looked at.
    fn names_ignored(&self, key: &Key) -> bool {
        let known = |p: &str| self.ignored.iter().chain([&self.suspects]).any(|set| set.contains(p) || under(set, p));
        key.paths.iter().any(|p| known(p))
    }

    fn keep(&mut self, key: &Key, seq: u64, o: &Outcome, body: Body, stderr: Option<String>) {
        self.check();
        self.look_at_fresh();
        let good = !self.gone
            && self.facts.is_some()
            && self.seq == seq
            && !o.timed_out
            && !o.cut
            && (matches!(o.code, 0 | 1) || matches!(key.reader, Reader::Pipe(Some(_))))
            && body.len() + o.stderr.len() <= MAX_ANSWER
            && !self.names_ignored(key);
        let at = self.entry(key);
        let k = &mut self.kept[at];
        k.took = o.elapsed;
        if good {
            k.seq = seq;
            k.answer = Some((o.code, body, stderr));
        }
    }

    /// New names since the tree was walked: a link or a nested repository among them ends it.
    fn look_at_fresh(&mut self) {
        for rel in std::mem::take(&mut self.fresh) {
            let full = self.root.join(rel.replace('/', "\\"));
            let Ok(md) = std::fs::symlink_metadata(&full) else { continue }; // gone again
            let none = HashSet::new();
            let skip = self.ignored.as_ref().unwrap_or(&none);
            if os::leads_out(&md) || (md.is_dir() && !skip.contains(&rel) && walk(&self.root, &rel, skip).is_err()) {
                self.forget_rules();
                self.seq += 1;
                return;
            }
        }
    }

    fn next_job(&mut self) -> Option<Job> {
        self.check();
        self.look_at_fresh();
        if self.gone || !self.kept.iter().any(|k| k.credit > 0) {
            return None;
        }
        if self.facts.is_none() || (self.ignored.is_none() && self.want_ignored) {
            self.tries += 1;
            if self.tries > 3 {
                return None;
            }
            return Some(if self.facts.is_none() { Job::Facts } else { Job::Ignored });
        }
        let seq = self.seq;
        let at = self.kept.iter().rposition(|k| k.credit > 0 && !(k.answer.is_some() && k.seq == seq))?;
        let k = &mut self.kept[at];
        k.credit -= 1;
        k.running = true;
        Some(Job::Answer(k.key.clone()))
    }
}

fn under(set: &HashSet<String>, rel: &str) -> bool {
    !set.is_empty() && rel.match_indices('/').any(|(i, _)| set.contains(&rel[..i]))
}

/// A change below an ignored folder, or of what an ignored file or folder holds.
fn ignored_change(set: &HashSet<String>, action: u32, rel: &str) -> bool {
    under(set, rel) || (action == MODIFIED && set.contains(rel))
}

fn join(below: &str, word: &str) -> String {
    let word = word.replace('\\', "/");
    let mut parts: Vec<&str> = below.split('/').filter(|p| !p.is_empty()).collect();
    parts.extend(word.split('/').filter(|p| !p.is_empty() && *p != "."));
    parts.join("/")
}

impl Tree {
    fn watch(path: &Path, work: bool) -> Result<Tree, String> {
        if !os::on_a_local_ntfs_disk(path) {
            return Err("not on a local NTFS disk".into());
        }
        // Also attributes, creation time and access rights: all of them reach git's `stat` or its `open`.
        let changes = Changes::watch(path, 0x4 | 0x40 | 0x100).ok_or("the folder cannot be watched")?;
        let id = os::folder_id_of(changes.handle()).ok_or("the folder has no id")?;
        Ok(Tree { path: path.to_path_buf(), id, changes, work })
    }
}

// --------------------------------------------------------------- the quiet

fn refresh() {
    let slots: Vec<(PathBuf, Arc<Slot>)> = lock(&REPOS).iter().rev().map(|(r, s)| (r.clone(), s.clone())).collect();
    for (root, slot) in slots {
        loop {
            if ACTIVE.load(Ordering::SeqCst) > 0 {
                return; // its end nudges again
            }
            let mut repo = lock(&slot.repo);
            let Some(job) = repo.next_job() else { break };
            let git = Quiet { exe: repo.exe.clone(), envs: repo.envs.clone() };
            let (seq, rules) = (repo.seq, repo.rules);
            if !matches!(job, Job::Answer(_)) {
                repo.noise = Some(Vec::new());
            }
            let (common, own_git) = (repo.common.clone(), repo.git.clone());
            drop(repo);
            match job {
                Job::Answer(key) => {
                    let ran = git.answer(&key);
                    let mut repo = lock(&slot.repo);
                    if let Some((o, body)) = ran {
                        let stderr = Some(o.stderr.clone());
                        repo.keep(&key, seq, &o, body, stderr);
                    }
                    repo.kept.iter_mut().filter(|k| k.key == key).for_each(|k| k.running = false);
                    drop(repo);
                    slot.done.notify_all();
                }
                Job::Facts | Job::Ignored => {
                    let whole = matches!(job, Job::Facts);
                    let found = git.ignored(&root).and_then(|ignored| {
                        let facts = whole.then(|| read_facts(&git, &root, &common, &own_git, &ignored)).transpose()?;
                        Ok((ignored, facts))
                    });
                    let mut repo = lock(&slot.repo);
                    repo.check();
                    let noise = repo.noise.take().unwrap_or_default();
                    match found {
                        Err(why) => {
                            drop(repo);
                            refuse(&root, why);
                            lock(&REPOS).retain(|(_, s)| !Arc::ptr_eq(s, &slot));
                            break;
                        }
                        // Everything that happened meanwhile happened below what is ignored now.
                        Ok((ignored, facts)) => {
                            if repo.rules == rules && noise.len() < 20_000 && noise.iter().all(|p| under(&ignored, p) || ignored.contains(p)) {
                                repo.ignored = Some(ignored);
                                repo.want_ignored = false;
                            } else {
                                repo.suspects = ignored;
                            }
                            if let Some(facts) = facts.filter(|_| repo.rules == rules) {
                                trace(|| format!("passed: {} ({} files outside)", root.display(), facts.len()));
                                repo.facts = Some(facts);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Git, at low priority and without taking the index lock.
struct Quiet {
    exe: PathBuf,
    envs: Vec<(OsString, OsString)>,
}

impl Quiet {
    fn command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(&self.exe);
        c.args(args).current_dir(dir).env_clear().envs(self.envs.iter().map(|(k, v)| (k, v))).env("GIT_OPTIONAL_LOCKS", "0");
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000 | 0x4000); // CREATE_NO_WINDOW | BELOW_NORMAL
        c
    }

    fn answer(&self, key: &Key) -> Option<(Outcome, Body)> {
        let begun = Instant::now();
        if key.args[0] == FINGERPRINT {
            let make = (*lock(&FINGERPRINTS))?;
            let fp = make(&key.cwd)?;
            return Some((Outcome { elapsed: begun.elapsed(), ..Outcome::default() }, Body::Text(fp)));
        }
        let args: Vec<&str> = key.args.iter().map(String::as_str).collect();
        let cmd = self.command(&key.cwd, &args);
        match key.reader {
            Reader::Reply => {
                let mut o = exec::run_io_now(cmd, exec::Io::default(), Some(RUN_LIMIT)).ok()?;
                let text = std::mem::take(&mut o.stdout);
                Some((o, Body::Text(text)))
            }
            Reader::Pipe(lines) => {
                let (o, bytes) = exec::run_piped_now(cmd, exec::Io::default(), lines, Some(RUN_LIMIT)).ok()?;
                Some((o, Body::Bytes(bytes?)))
            }
        }
    }

    fn text(&self, dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let (o, bytes) = exec::run_piped_now(self.command(dir, args), exec::Io::default(), None, Some(RUN_LIMIT)).map_err(|e| e.to_string())?;
        match bytes {
            Some(b) if o.code == 0 && !o.timed_out => Ok(b),
            _ => Err(format!("git {} ended with {}: {}", args[0], o.code, o.stderr.lines().next().unwrap_or(""))),
        }
    }

    /// What git ignores as a whole: it never looks inside, and nothing in it is tracked.
    fn ignored(&self, root: &Path) -> Result<HashSet<String>, String> {
        let list = self.text(root, &["status", "--porcelain", "-z", "--ignored=matching", "--untracked-files=normal"])?;
        let entries = list.split(|&b| b == 0).filter_map(|e| e.strip_prefix(b"!! "));
        Ok(entries.filter_map(|e| std::str::from_utf8(e).ok()).map(|e| e.trim_end_matches('/').to_string()).collect())
    }
}

// ------------------------------------------------------------------- facts

#[derive(PartialEq, Clone, Copy, Debug)]
enum Stamp {
    Absent,
    Is([i64; 4]),
    /// It could not be asked: never equal to what was noted.
    Unknown,
}

/// Every setting and file that decides what git answers, or why this repository is left to git.
fn read_facts(git: &Quiet, root: &Path, common: &Path, own_git: &Path, ignored: &HashSet<String>) -> Result<Vec<(PathBuf, Stamp)>, String> {
    let settings = || Ok::<_, String>((git.text(root, &["config", "--list", "-z", "--show-origin"])?, git.text(root, &["var", "-l"])?));
    let (list, vars) = settings()?;
    let mut files: Vec<PathBuf> = vec![git.exe.clone()];
    let home = env_of(&git.envs, "HOME").or_else(|| env_of(&git.envs, "USERPROFILE")).map(PathBuf::from).ok_or("no home folder")?;
    let vars_text = String::from_utf8_lossy(&vars);
    let mut named = [false; 4];
    for line in vars_text.lines() {
        for (at, name) in ["GIT_CONFIG_SYSTEM=", "GIT_CONFIG_GLOBAL=", "GIT_ATTR_SYSTEM=", "GIT_ATTR_GLOBAL="].iter().enumerate() {
            if let Some(path) = line.strip_prefix(name) {
                named[at] = true;
                let path = absolute(path)?;
                if path.file_name().is_some_and(|n| n == "config" || n == "attributes") {
                    files.push(path.with_file_name("ignore"));
                }
                files.push(path);
            }
        }
    }
    if named != [true; 4] {
        return Err("this git does not name its configuration files".into());
    }
    let mut parts = list.split(|&b| b == 0).map(|b| String::from_utf8_lossy(b));
    while let (Some(origin), Some(entry)) = (parts.next(), parts.next()) {
        let origin = origin.strip_prefix("file:").ok_or("a setting from outside the files")?.to_string();
        let (key, value) = entry.split_once('\n').unwrap_or((&entry, "true"));
        // Git names the repository's own files by a relative path; those are watched.
        let from = Path::new(&origin);
        if from.is_absolute() && !std::fs::canonicalize(from).is_ok_and(|p| p.starts_with(common)) {
            files.push(from.to_path_buf());
        }
        if !config_ok(key, value) {
            return Err(format!("setting {}", key.split('.').next().unwrap_or(key)));
        }
        let include = key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path"));
        if include || matches!(key, "core.excludesfile" | "core.attributesfile" | "mailmap.file") {
            let path = match value.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None if include && !Path::new(value).is_absolute() => root.join(from).with_file_name(value),
                None => absolute(value)?,
            };
            files.push(path);
        }
        if key == "core.hookspath" {
            let dir = value.strip_prefix("~/").map_or_else(|| root.join(value), |rest| home.join(rest));
            files.push(dir.join("post-index-change"));
        }
    }
    files.sort();
    files.dedup();
    let stamps: Vec<(PathBuf, Stamp)> = files.into_iter().map(|f| (f.clone(), os::stamp(&f))).collect();
    if stamps.iter().any(|(_, s)| *s == Stamp::Unknown) {
        return Err("a configuration file cannot be asked".into());
    }
    if stamps.iter().any(|(p, s)| p.ends_with("post-index-change") && *s != Stamp::Absent) || common.join("hooks").join("post-index-change").exists() {
        return Err("a hook runs when the index is written".into());
    }
    // Read again after the stamps: what is known now is what the stamped files say.
    if settings()?.0 != list {
        return Err("the configuration changed meanwhile".into());
    }
    if stamps.iter().any(|(_, s)| os::just_now(s)) {
        // Another write in the same tick of the clock would leave the stamp as it is.
        std::thread::sleep(Duration::from_millis(60));
        if stamps.iter().any(|(p, s)| os::stamp(p) != *s) || settings()?.0 != list {
            return Err("the configuration changed meanwhile".into());
        }
    }
    if common.join("objects").join("info").join("alternates").exists() {
        return Err("objects of another repository".into());
    }
    for part in ["", "objects", "refs", "logs", "info", "worktrees", "refs/heads", "refs/remotes"] {
        for base in [common, own_git] {
            if std::fs::symlink_metadata(base.join(part)).is_ok_and(|m| os::leads_out(&m)) {
                return Err("a link in the git folder".into());
            }
        }
    }
    walk(root, "", ignored)?;
    Ok(stamps)
}

fn env_of(envs: &[(OsString, OsString)], name: &str) -> Option<OsString> {
    envs.iter().find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty()).map(|(_, v)| v.clone())
}

fn absolute(path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path);
    let drive = path.as_bytes().get(1) == Some(&b':');
    (p.is_absolute() && drive).then_some(p).ok_or_else(|| "a configuration path that is not absolute".into())
}

/// Every folder git goes into, for links (what is behind them is not watched) and repositories of their own.
fn walk(root: &Path, from: &str, ignored: &HashSet<String>) -> Result<(), String> {
    let mut stack = vec![from.to_string()];
    let mut seen = 0;
    while let Some(rel) = stack.pop() {
        seen += 1;
        if seen > MAX_DIRS {
            return Err("too many folders".into());
        }
        let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(rel.replace('/', "\\")) };
        let list = match std::fs::read_dir(&dir) {
            Ok(list) => list,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !rel.is_empty() => continue,
            Err(e) => return Err(format!("a folder cannot be read: {e}")),
        };
        for e in list {
            let e = e.map_err(|e| e.to_string())?;
            let name = e.file_name();
            let name = name.to_str().ok_or("a name that is not Unicode")?;
            if name.eq_ignore_ascii_case(".git") {
                if rel.is_empty() {
                    continue;
                }
                return Err("a repository inside the work tree".into());
            }
            let md = e.metadata().map_err(|e| e.to_string())?;
            let child = if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
            if ignored.contains(&child) {
                continue;
            }
            if os::leads_out(&md) {
                return Err("a link to a folder".into());
            }
            if md.is_dir() {
                stack.push(child);
            }
        }
    }
    Ok(())
}

/// The settings that are known to leave a kept answer right: they are read from files that are watched or
/// stamped, start no program for the commands of `allowed`, and make nothing depend on the time.
fn config_ok(key: &str, value: &str) -> bool {
    let Some((section, _)) = key.split_once('.') else { return false };
    let name = key.rsplit('.').next().unwrap_or("");
    let off = matches!(value.to_ascii_lowercase().as_str(), "false" | "0" | "no" | "off" | "");
    match section {
        "user" | "author" | "committer" | "color" | "init" | "pull" | "push" | "fetch" | "rebase" | "credential" | "http" | "https"
        | "alias" | "gui" | "difftool" | "mergetool" | "merge" | "gc" | "maintenance" | "commit" | "tag" | "versionsort" | "rerere"
        | "advice" | "help" | "safe" | "pack" | "receive" | "transfer" | "url" | "branch" | "windows" | "protocol" | "submodule"
        | "gpg" | "lfs" | "pager" | "column" | "ssh" | "sequence" | "clone" | "checkout" | "stash" | "am" | "apply" => true,
        "core" => match name {
            "fsmonitor" | "bare" | "sparsecheckout" | "splitindex" => off,
            _ => matches!(
                name,
                "repositoryformatversion" | "filemode" | "logallrefupdates" | "symlinks" | "ignorecase" | "autocrlf" | "eol" | "safecrlf"
                    | "longpaths" | "fscache" | "editor" | "excludesfile" | "attributesfile" | "quotepath" | "preloadindex" | "untrackedcache"
                    | "abbrev" | "hookspath" | "sshcommand" | "pager" | "whitespace" | "precomposeunicode" | "protectntfs" | "protecthfs"
                    | "hidedotfiles" | "compression" | "loosecompression" | "commentchar" | "askpass" | "trustctime" | "checkstat" | "bigfilethreshold"
                    | "commitgraph" | "multipackindex" | "packedgitlimit" | "deltabasecachelimit" | "fsync" | "fsyncobjectfiles" | "checkroundtripencoding"
            ),
        },
        "remote" => matches!(name, "url" | "pushurl" | "fetch" | "push" | "tagopt" | "prune" | "prunetags" | "gh-resolved" | "pushdefault" | "followremotehead"),
        "diff" => match name {
            "textconv" => key == "diff.astextplain.textconv" && value == "astextplain",
            _ => matches!(
                name,
                "algorithm" | "renames" | "renamelimit" | "mnemonicprefix" | "noprefix" | "colormoved" | "colormovedws" | "tool" | "guitool"
                    | "context" | "interhunkcontext" | "indentheuristic" | "suppressblankempty" | "wserrorhighlight" | "statgraphwidth" | "statnamewidth"
            ),
        },
        "filter" => {
            key.starts_with("filter.lfs.")
                && matches!(value.replace(" --skip", "").as_str(), "git-lfs clean -- %f" | "git-lfs smudge -- %f" | "git-lfs filter-process" | "true" | "false")
        }
        "log" => match name {
            "date" => date_ok(value),
            "showsignature" => off,
            _ => matches!(name, "decorate" | "abbrevcommit" | "follow" | "graphcolors" | "showroot" | "diffmerges" | "mailmap"),
        },
        "format" => name == "pretty" && format_ok(value),
        "status" => matches!(
            name,
            "short" | "branch" | "showstash" | "aheadbehind" | "relativepaths" | "displaycommentprefix" | "showuntrackedfiles" | "renames" | "renamelimit"
        ),
        "index" => matches!(name, "version" | "threads" | "skiphash" | "recordendofindexentries" | "recordoffsettable"),
        "extensions" => matches!(name, "objectformat" | "worktreeconfig" | "refstorage" | "relativeworktrees"),
        "mailmap" => name == "file",
        "include" => name == "path",
        "includeif" => name == "path" && ["includeif.gitdir:", "includeif.gitdir/i:", "includeif.hasconfig:"].iter().any(|c| key.starts_with(c)),
        _ => false,
    }
}

/// Everything git is started with that can change its answer, and one number for it. `None` when a variable is
/// not known to be harmless.
fn environment(cmd: &Command) -> Option<(u64, Vec<(OsString, OsString)>)> {
    const HARMLESS: &[&str] = &[
        "GIT_EDITOR", "GIT_SEQUENCE_EDITOR", "GIT_TERMINAL_PROMPT", "GIT_ASKPASS", "GIT_PAGER", "GIT_SSH", "GIT_SSH_COMMAND", "GIT_OPTIONAL_LOCKS",
        "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL", "GIT_MERGE_AUTOEDIT", "GIT_LFS_SKIP_SMUDGE",
    ];
    let mut h = Fnv::new();
    let mut envs = Vec::with_capacity(64);
    for (k, v) in cmd.get_envs() {
        let name = k.to_string_lossy();
        let gits = k.as_encoded_bytes().get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"GIT_"));
        if gits && !HARMLESS.contains(&name.as_ref()) {
            return None;
        }
        if name.starts_with("QX_") {
            continue;
        }
        h.write(k.as_encoded_bytes());
        h.write(v.map_or(b"", |v| v.as_encoded_bytes()));
        envs.extend(v.map(|v| (k.to_os_string(), v.to_os_string())));
    }
    // Without its own list a child would get this process's: `exec::prepare` always gives one.
    (envs.len() > 3).then(|| (h.finish(), envs))
}

// ---------------------------------------------------------------- commands

struct Asking<'a> {
    /// `-C <dir>`
    dir: Option<&'a str>,
    /// Revisions and paths.
    words: Vec<&'a str>,
}

struct Rule {
    name: &'static str,
    flags: &'static [&'static str],
    /// `--flag=<anything>`
    valued: &'static [&'static str],
    /// `-5`, `-n 5`
    counts: bool,
    words: Words,
}

enum Words {
    Any,
    None,
    /// The first word is one of these; more may follow.
    First(&'static [&'static str]),
}

const DIFF_FLAGS: &[&str] = &[
    "--stat", "--shortstat", "--numstat", "--name-only", "--name-status", "--summary", "--compact-summary", "--no-color", "--no-ext-diff", "--no-textconv",
    "--word-diff", "--minimal", "--patience", "--histogram", "--patch", "--no-patch", "--ignore-all-space", "--ignore-space-change", "--ignore-blank-lines",
    "--no-renames", "--find-renames", "--binary", "--raw", "--full-index", "--no-prefix", "--function-context", "-p", "-u", "-s", "-w", "-b", "-z", "-R", "-M", "-C", "-W",
    "--cached", "--staged", "--check", "--quiet", "--exit-code", "-q", "--merge-base",
];
const LOG_FLAGS: &[&str] = &[
    "--oneline", "--graph", "--decorate", "--no-decorate", "--all", "--branches", "--tags", "--remotes", "--reverse", "--merges", "--no-merges", "--first-parent",
    "--follow", "--abbrev-commit", "--no-abbrev-commit", "--topo-order", "--date-order", "--author-date-order", "--cherry-pick", "--cherry-mark", "--left-right",
    "--not", "--parents", "--children", "--boundary", "--full-history", "--simplify-merges", "-i", "-m", "-c", "--cc", "-E", "-F", "--count", "--no-notes",
];
const DIFF_VALUED: &[&str] = &["--unified", "--diff-filter", "--word-diff", "--stat", "--stat-width", "--diff-algorithm", "--abbrev", "--find-renames", "--color", "--word-diff-regex", "--dirstat"];
const LOG_VALUED: &[&str] = &["--max-count", "--skip", "--author", "--committer", "--grep", "--decorate", "--branches", "--tags", "--remotes", "--exclude", "--abbrev"];

const RULES: &[Rule] = &[
    Rule {
        name: "status",
        flags: &[
            "-s", "-b", "-sb", "-bs", "-z", "-sz", "--short", "--branch", "--porcelain", "--long", "--show-stash", "--ahead-behind", "--no-ahead-behind", "--renames",
            "--no-renames", "-u", "-uno", "-unormal", "-uall", "--untracked-files", "--no-column",
        ],
        valued: &["--porcelain", "--untracked-files"],
        counts: false,
        words: Words::Any,
    },
    Rule { name: "diff", flags: DIFF_FLAGS, valued: DIFF_VALUED, counts: false, words: Words::Any },
    Rule { name: "log", flags: LOG_FLAGS, valued: LOG_VALUED, counts: true, words: Words::Any },
    Rule { name: "show", flags: LOG_FLAGS, valued: LOG_VALUED, counts: true, words: Words::Any },
    Rule { name: "rev-list", flags: LOG_FLAGS, valued: LOG_VALUED, counts: true, words: Words::Any },
    Rule {
        name: "branch",
        flags: &["-a", "-r", "-v", "-vv", "-av", "-avv", "-l", "--all", "--remotes", "--list", "--verbose", "--show-current", "--merged", "--no-merged", "--no-color", "--no-column"],
        valued: &["--merged", "--no-merged", "--contains", "--sort"],
        counts: false,
        words: Words::None,
    },
    Rule {
        name: "rev-parse",
        flags: &[
            "--short", "--abbrev-ref", "--show-toplevel", "--git-dir", "--git-common-dir", "--absolute-git-dir", "--show-prefix", "--show-cdup", "--is-inside-work-tree",
            "--verify", "--symbolic-full-name", "-q", "--quiet",
        ],
        valued: &["--short"],
        counts: false,
        words: Words::Any,
    },
    Rule {
        name: "ls-files",
        flags: &["-s", "-m", "-d", "-z", "-c", "-t", "--cached", "--stage", "--modified", "--deleted", "--full-name", "--error-unmatch", "--deduplicate"],
        valued: &[],
        counts: false,
        words: Words::Any,
    },
    Rule { name: "ls-tree", flags: &["-r", "-t", "-d", "-l", "-z", "--name-only", "--name-status", "--long", "--full-tree", "--full-name"], valued: &[], counts: false, words: Words::Any },
    Rule { name: "merge-base", flags: &["-a", "--all", "--is-ancestor", "--octopus"], valued: &[], counts: false, words: Words::Any },
    Rule { name: "cat-file", flags: &["-t", "-s", "-p", "-e"], valued: &[], counts: false, words: Words::Any },
    Rule { name: "stash", flags: &["--stat", "-p", "--name-only"], valued: &[], counts: false, words: Words::First(&["list", "show"]) },
    Rule { name: "remote", flags: &["-v", "--verbose"], valued: &[], counts: false, words: Words::First(&["get-url"]) },
    Rule { name: "tag", flags: &["-l", "--list", "-n"], valued: &["--sort"], counts: false, words: Words::None },
];

/// The parts of a git command line this file may answer, or `None` for one with anything it does not know.
fn allowed(args: &[String]) -> Option<Asking<'_>> {
    let (mut at, mut dir) = (0, None);
    let sub = loop {
        match args.get(at)?.as_str() {
            "--no-pager" | "--no-optional-locks" => at += 1,
            "-C" if dir.is_none() => {
                dir = Some(args.get(at + 1)?.as_str());
                at += 2;
            }
            sub => break sub,
        }
    };
    let rule = RULES.iter().find(|r| r.name == sub)?;
    let logs = matches!(rule.name, "log" | "show" | "rev-list");
    let mut words = Vec::new();
    let mut rest = args[at + 1..].iter();
    let mut only_paths = false;
    while let Some(a) = rest.next() {
        let a = a.as_str();
        if only_paths || !a.starts_with('-') || a == "-" {
            if !word_ok(a) {
                return None;
            }
            words.push(a);
            continue;
        }
        if a == "--" {
            only_paths = true;
            continue;
        }
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if rule.counts && a == "-n" {
            if !number(rest.next()?) {
                return None;
            }
            continue;
        }
        let known = rule.flags.contains(&a)
            || (logs && DIFF_FLAGS.contains(&a))
            || (rule.counts && (number(&a[1..]) || a.strip_prefix("-n").is_some_and(number)))
            || ((logs || sub == "diff") && (a.strip_prefix("-U").is_some_and(number) || (a.len() > 2 && (a.starts_with("-S") || a.starts_with("-G")))))
            || a.split_once('=').is_some_and(|(flag, value)| {
                rule.valued.contains(&flag)
                    || (logs && DIFF_VALUED.contains(&flag))
                    || (logs && matches!(flag, "--format" | "--pretty") && format_ok(value))
                    || (logs && flag == "--date" && date_ok(value))
            });
        if !known {
            return None;
        }
    }
    let fits = match rule.words {
        Words::Any => true,
        Words::None => words.is_empty(),
        Words::First(of) => words.first().map_or(sub == "remote", |w| of.contains(w)),
    };
    // `git stash list` is `git log -g`, which dates its entries when asked to.
    fits.then_some(Asking { dir, words })
}

/// A revision or a path inside the work tree. Not one that depends on the time (`@{yesterday}`) or leads out
/// (then `git diff a b` compares files anywhere).
fn word_ok(w: &str) -> bool {
    let b = w.as_bytes();
    let drive = b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b.get(2), None | Some(b'\\' | b'/'));
    let up = w == ".." || w.split(['/', '\\']).any(|p| p == "..");
    !(w.is_empty() || w == "-" || w.contains("@{") || w.starts_with(['/', '\\', '~']) || w.starts_with(":/") || drive || up || w.contains(|c: char| c.is_control()))
}

fn date_ok(value: &str) -> bool {
    matches!(value, "iso" | "iso8601" | "iso-strict" | "iso8601-strict" | "short" | "raw" | "unix" | "rfc" | "rfc2822" | "default") || value.starts_with("format:")
}

/// A `--format` without a relative date, a signature check, or anything else not listed.
fn format_ok(value: &str) -> bool {
    if matches!(value, "oneline" | "short" | "medium" | "full" | "fuller" | "reference" | "raw") {
        return true;
    }
    let text = value.strip_prefix("format:").or_else(|| value.strip_prefix("tformat:")).unwrap_or(value);
    if text == value && !value.contains('%') {
        return false; // the name of a setting
    }
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        let good = match chars.next() {
            Some('a' | 'c') => matches!(chars.next(), Some('n' | 'N' | 'e' | 'E' | 'l' | 'L' | 'd' | 'D' | 't' | 'i' | 'I' | 's')),
            Some('g') => matches!(chars.next(), Some('d' | 'D' | 's')),
            Some(c) => "HhTtPpDdSsfbBNneC%x".contains(c),
            None => false,
        };
        if !good {
            return false;
        }
    }
    true
}

mod os {
    use super::Stamp;
    use crate::resolve::wide;
    use std::ffi::c_void;
    use std::path::Path;

    type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        fn GetFileInformationByHandle(h: Handle, info: *mut u32) -> i32;
        fn GetFileInformationByHandleEx(h: Handle, class: i32, info: *mut c_void, size: u32) -> i32;
        fn GetVolumeInformationByHandleW(h: Handle, name: *mut u16, name_len: u32, serial: *mut u32, component: *mut u32, flags: *mut u32, fs: *mut u16, fs_len: u32) -> i32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }

    struct Open(Handle);

    impl Drop for Open {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    /// For questions only: neither read nor write access, so it disturbs nobody and nothing is scanned.
    fn open(path: &Path) -> std::io::Result<Open> {
        let name = wide(path);
        let h = unsafe { CreateFileW(name.as_ptr(), 0x80, 0x7, std::ptr::null_mut(), 3, 0x0200_0000, std::ptr::null_mut()) };
        if h.is_null() || h as isize == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Open(h))
    }

    /// When the file was made, written and changed in any way (which no program sets), and its attributes.
    pub(super) fn stamp(path: &Path) -> Stamp {
        let file = match open(path) {
            Ok(f) => f,
            Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => return Stamp::Absent,
            Err(_) => return Stamp::Unknown,
        };
        let mut info = [0i64; 5]; // FILE_BASIC_INFO: creation, access, write, change, attributes
        if unsafe { GetFileInformationByHandleEx(file.0, 0, info.as_mut_ptr().cast(), 40) } == 0 {
            return Stamp::Unknown;
        }
        Stamp::Is([info[0], info[2], info[3], info[4] & 0xffff_ffff])
    }

    pub(super) fn just_now(s: &Stamp) -> bool {
        let Stamp::Is(times) = s else { return false };
        // 100 ns since 1601.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as i64) + 116_444_736_000_000_000;
        now - times[2] < 500_000
    }

    /// Volume and file number: the same as long as it is the same folder, whatever it is called.
    pub(super) fn folder_id_of(h: Handle) -> Option<[u32; 3]> {
        let mut info = [0u32; 13]; // BY_HANDLE_FILE_INFORMATION
        (unsafe { GetFileInformationByHandle(h, info.as_mut_ptr()) } != 0).then_some([info[7], info[11], info[12]])
    }

    pub(super) fn folder_id(path: &Path) -> Option<[u32; 3]> {
        folder_id_of(open(path).ok()?.0)
    }

    /// Only there every change is told, at once.
    pub(super) fn on_a_local_ntfs_disk(path: &Path) -> bool {
        let text = path.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        if text.as_bytes().get(1) != Some(&b':') {
            return false;
        }
        let drive: Vec<u16> = text[..2].encode_utf16().chain([u16::from(b'\\'), 0]).collect();
        const FIXED: u32 = 3;
        let Ok(dir) = open(path) else { return false };
        let mut fs = [0u16; 16];
        let none = std::ptr::null_mut();
        let ok = unsafe { GetVolumeInformationByHandleW(dir.0, none, 0, none.cast(), none.cast(), none.cast(), fs.as_mut_ptr(), 16) } != 0;
        ok && String::from_utf16_lossy(&fs).trim_end_matches('\0') == "NTFS" && unsafe { GetDriveTypeW(drive.as_ptr()) } == FIXED
    }

    /// A folder that is somewhere else: a junction, a mounted disk, a link.
    pub(super) fn leads_out(md: &std::fs::Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        let a = md.file_attributes();
        a & 0x400 != 0 && a & 0x10 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn may(line: &str) -> bool {
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        allowed(&args).is_some()
    }

    #[test]
    fn only_commands_that_read_and_depend_on_nothing_else_are_kept() {
        for yes in [
            "status", "status --short", "status -sb -- src", "--no-pager log --oneline -5", "log -n 3 --stat", "log --format=%h|%an|%ad --date=short", "diff", "diff --stat HEAD~1 -- src/a.rs",
            "diff --cached", "show HEAD:src/a.rs", "show --stat", "branch --show-current", "branch -vv", "rev-parse HEAD", "-C sub status -s", "stash list", "remote -v", "remote", "tag",
            "log main..origin/main", "ls-files -m",
        ] {
            assert!(may(yes), "{yes}");
        }
        for no in [
            "", "commit -m x", "add .", "status --ignored", "stash", "stash pop", "branch new", "branch -D x", "tag v1", "remote add a b", "remote show origin", "log --since=2.days", "log --format=%ar",
            "log --date=relative", "log --pretty=mine", "log HEAD@{yesterday}", "log --show-signature", "log --format=%G?", "diff --no-index a b", "diff ../a b", "diff C:/a D:/b", "diff --ext-diff",
            "-c core.pager=x status", "diff --output=x", "log --output=x", "fetch", "status --shor", "config user.name x", "blame a", "worktree list", "log --stdin", "show --textconv",
        ] {
            assert!(!may(no), "{no}");
        }
    }

    #[test]
    fn a_change_inside_an_ignored_folder_is_not_one_and_the_folder_itself_is() {
        let set: HashSet<String> = ["target".to_string(), "a/b".to_string(), "x.log".to_string()].into();
        for (action, rel, want) in [
            (ADDED, "target/debug/x", true), (MODIFIED, "target", true), (ADDED, "target", false), (MODIFIED, "targets/x", false), (MODIFIED, "a/b/c", true), (MODIFIED, "a", false),
            (MODIFIED, "x.log", true), (ADDED, "x.log", false),
        ] {
            assert_eq!(ignored_change(&set, action, rel), want, "{rel}");
        }
    }

    #[test]
    fn settings_that_start_programs_or_look_elsewhere_are_refused() {
        for (key, value, want) in [
            ("core.autocrlf", "true", true), ("core.fsmonitor", "true", false), ("core.fsmonitor", "false", true), ("diff.external", "x", false), ("diff.word.textconv", "x", false),
            ("filter.lfs.clean", "git-lfs clean -- %f", true), ("filter.lfs.clean", "evil", false), ("filter.crypt.clean", "x", false), ("log.date", "relative", false), ("log.date", "iso", true),
            ("log.showsignature", "true", false), ("remote.origin.promisor", "true", false), ("includeif.onbranch:x.path", "y", false), ("pretty.mine", "%ar", false), ("nonsense.x", "y", false),
            ("core.worktree", "../x", false), ("trace2.eventtarget", "x", false),
        ] {
            assert_eq!(config_ok(key, value), want, "{key}={value}");
        }
    }
}
