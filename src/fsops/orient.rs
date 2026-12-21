//! Fast zero-subprocess repository orientation for `fs op=orient` and `qx orient`.
//!
//! Combines project metadata, inferred build/test/lint/dev commands, language breakdown,
//! directory clusters, entry points, hotspot files, and in-process `.git` branch/SHA
//! reading into one compact (<800 token) reply in a single workspace walk.

use super::*;
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const DEFAULT_TOP_ITEMS: usize = 8;

struct GitInfo {
    branch: String,
    sha: String,
    last_subject: Option<String>,
}

struct ProjectInfo {
    name: String,
    version: Option<String>,
    ecosystems: Vec<&'static str>,
    commands: Vec<(String, String)>,
}

struct FileRec {
    rel: String,
    bytes: u64,
    lang: Option<&'static str>,
}

struct OrientData {
    root_display: String,
    project: ProjectInfo,
    git: Option<GitInfo>,
    total_files: usize,
    total_bytes: u64,
    languages: Vec<(&'static str, usize, u64)>,
    dirs: Vec<(String, usize, &'static str)>,
    entries: Vec<String>,
    hotspots: Vec<(String, u64)>,
}

pub(super) fn orient(root: &Root, args: &Value) -> Result<Reply, FsError> {
    let raw = path_arg(args).unwrap_or(".");
    let all = bool_arg(args, "all", false);
    let top = usize_arg(args, "max_results", DEFAULT_TOP_ITEMS, 1, 32)?;
    let target = root.resolve_read(raw).map_err(|e| e.fb("list"))?;
    let md = fs::metadata(&target).map_err(|e| FsError::io(format!("cannot orient \"{raw}\""), e).fb("list"))?;
    if !md.is_dir() {
        return Err(FsError::arg(format!("orient expects a directory, got file \"{raw}\"")));
    }
    let data = collect_orient(root, &target, all, top);
    let text = render_orient(&data);
    let structured = orient_json(&data);
    Ok(Reply { text, structured, is_error: false, images: Vec::new() })
}

/// Fast one-line repo badge (`name [ecosystems] (branch@sha)`) using only manifest and `.git` reads.
pub(super) fn repo_badge(dir: &Path) -> String {
    let project = inspect_manifests(dir);
    let git = read_git_info(dir);
    let mut s = project.name;
    if let Some(v) = project.version {
        let _ = write!(s, " v{v}");
    }
    if !project.ecosystems.is_empty() {
        let _ = write!(s, " [{}]", project.ecosystems.join(", "));
    }
    if let Some(g) = git {
        let _ = write!(s, " ({}@{})", g.branch, g.sha);
    }
    s
}

/// Compact orient text and raw byte footprint for `fs op=context` repo mode.
pub(super) fn orient_summary_text(root: &Root, dir: &Path, all: bool) -> (String, usize) {
    let data = collect_orient(root, dir, all, DEFAULT_TOP_ITEMS);
    let raw = data.total_bytes.min(usize::MAX as u64) as usize;
    (render_orient(&data), raw)
}

fn collect_orient(root: &Root, dir: &Path, all: bool, top: usize) -> OrientData {
    let git = read_git_info(dir);
    let mut project = inspect_manifests(dir);
    let cache_dirs: Vec<String> = if all {
        Vec::new()
    } else {
        fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                (p.is_dir() && p.join("CACHEDIR.TAG").is_file())
                    .then(|| format!("{}/", e.file_name().to_string_lossy()))
            })
            .collect()
    };
    let (buckets, _skipped) = walk_files(dir, all, Vec::new, |acc, p, meta| {
        let rel = p
            .strip_prefix(dir)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        if cache_dirs.iter().any(|c| rel.starts_with(c)) {
            return;
        }
        let bytes = meta.len();
        let lang = lang_for_orient(p);
        acc.push(FileRec { rel, bytes, lang });
    });

    let mut files: Vec<FileRec> = buckets.into_iter().flatten().collect();
    files.sort_by(|a, b| a.rel.cmp(&b.rel));

    let total_files = files.len();
    let mut total_bytes = 0u64;
    let mut lang_counts: HashMap<&'static str, (usize, u64)> = HashMap::new();
    let mut dir_counts: HashMap<String, (usize, HashMap<&'static str, usize>)> = HashMap::new();
    let mut entries: Vec<String> = Vec::new();
    let mut code_files: Vec<(String, u64)> = Vec::new();
    let mut has_ci = false;

    for f in &files {
        total_bytes = total_bytes.saturating_add(f.bytes);
        if let Some(l) = f.lang {
            let e = lang_counts.entry(l).or_insert((0, 0));
            e.0 += 1;
            e.1 = e.1.saturating_add(f.bytes);
            if is_code_lang(l) {
                code_files.push((f.rel.clone(), f.bytes));
            }
        }
        let cluster = dir_cluster(&f.rel);
        let dc = dir_counts.entry(cluster).or_insert_with(|| (0, HashMap::new()));
        dc.0 += 1;
        if let Some(l) = f.lang {
            *dc.1.entry(l).or_insert(0) += 1;
        }
        if f.rel.starts_with(".github/workflows/") {
            has_ci = true;
        }
        if is_entry_file(&f.rel) && entries.len() < 16 {
            entries.push(f.rel.clone());
        }
    }
    if has_ci && !project.ecosystems.contains(&"ci") {
        project.ecosystems.push("ci");
    }

    let mut languages: Vec<(&'static str, usize, u64)> =
        lang_counts.into_iter().map(|(l, (c, b))| (l, c, b)).collect();
    languages.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(b.0)));
    languages.truncate(6);

    let mut dirs: Vec<(String, usize, &'static str)> = dir_counts
        .into_iter()
        .filter(|(d, _)| d != ".")
        .map(|(d, (c, langs))| {
            let primary = langs
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(l, _)| l)
                .unwrap_or("mixed");
            (d, c, primary)
        })
        .collect();
    dirs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    dirs.truncate(top);

    code_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    code_files.truncate(top.min(6));

    let root_display = root.display(dir);
    OrientData {
        root_display,
        project,
        git,
        total_files,
        total_bytes,
        languages,
        dirs,
        entries,
        hotspots: code_files,
    }
}

fn dir_cluster(rel: &str) -> String {
    let mut parts = rel.split('/');
    let Some(first) = parts.next() else {
        return ".".to_string();
    };
    let Some(second) = parts.next() else {
        return ".".to_string();
    };
    if matches!(first, "src" | "packages" | "apps" | "crates" | "cmd" | "internal" | "lib")
        && parts.next().is_some()
    {
        format!("{first}/{second}/")
    } else {
        format!("{first}/")
    }
}

fn is_entry_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "go.mod"
            | "makefile"
            | "justfile"
            | "dockerfile"
            | "docker-compose.yml"
            | "compose.yml"
            | "readme.md"
            | "src/main.rs"
            | "src/lib.rs"
            | "src/index.ts"
            | "src/index.tsx"
            | "src/index.js"
            | "src/app.ts"
            | "src/app.tsx"
            | "src/main.ts"
            | "src/main.py"
            | "main.go"
            | "app.py"
            | "manage.py"
            | "index.ts"
            | "index.js"
    ) {
        return true;
    }
    lower.starts_with(".github/workflows/") && (lower.ends_with(".yml") || lower.ends_with(".yaml"))
}

fn lang_for_orient(path: &Path) -> Option<&'static str> {
    if let Some(l) = lang_for(path) {
        return Some(l);
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "sh" | "bash" | "zsh" => Some("shell"),
        "bat" | "cmd" => Some("batch"),
        "sql" => Some("sql"),
        "html" | "htm" => Some("html"),
        "css" | "scss" => Some("css"),
        "rb" => Some("ruby"),
        "php" => Some("php"),
        "zig" => Some("zig"),
        _ => None,
    }
}

fn is_code_lang(lang: &str) -> bool {
    !matches!(lang, "markdown" | "toml" | "yaml" | "json")
}

fn inspect_manifests(dir: &Path) -> ProjectInfo {
    let fallback_name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo")
        .to_string();
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    let mut ecosystems: Vec<&'static str> = Vec::new();
    let mut cmd_map: BTreeMap<String, Vec<String>> = BTreeMap::new();

    if let Some(cargo) = read_small_text(&dir.join("Cargo.toml")) {
        ecosystems.push("rust");
        let (c_name, c_ver) = parse_toml_package(&cargo);
        if name.is_none() {
            name = c_name;
        }
        if version.is_none() {
            version = c_ver;
        }
        cmd_map.entry("build".into()).or_default().push("cargo build".into());
        cmd_map.entry("test".into()).or_default().push("cargo test".into());
        cmd_map.entry("lint".into()).or_default().push("cargo clippy".into());
    }

    if let Some(pkg) = read_small_text(&dir.join("package.json")) {
        ecosystems.push("node");
        let pm = if dir.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if dir.join("yarn.lock").is_file() {
            "yarn"
        } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
            "bun"
        } else {
            "npm"
        };
        if let Ok(v) = serde_json::from_str::<Value>(&pkg) {
            if name.is_none() {
                name = v.get("name").and_then(Value::as_str).map(String::from);
            }
            if version.is_none() {
                version = v.get("version").and_then(Value::as_str).map(String::from);
            }
            if let Some(scripts) = v.get("scripts").and_then(Value::as_object) {
                for (slot, keys) in [
                    ("dev", &["dev", "start"][..]),
                    ("build", &["build"][..]),
                    ("test", &["test"][..]),
                    ("lint", &["lint", "typecheck", "check"][..]),
                ] {
                    for &k in keys {
                        if let Some(body) = scripts.get(k).and_then(Value::as_str) {
                            let short = clip_inline(body, 48);
                            let run_cmd = if pm == "npm" {
                                format!("npm run {k} ({short})")
                            } else {
                                format!("{pm} {k} ({short})")
                            };
                            cmd_map.entry(slot.into()).or_default().push(run_cmd);
                        }
                    }
                }
            }
        }
    }

    if let Some(py) = read_small_text(&dir.join("pyproject.toml")) {
        ecosystems.push("python");
        let (p_name, p_ver) = parse_toml_package(&py);
        if name.is_none() {
            name = p_name;
        }
        if version.is_none() {
            version = p_ver;
        }
        let test_cmd = if dir.join("uv.lock").is_file() {
            "uv run pytest"
        } else if dir.join("poetry.lock").is_file() {
            "poetry run pytest"
        } else {
            "pytest"
        };
        cmd_map.entry("test".into()).or_default().push(test_cmd.into());
    }

    if let Some(gomod) = read_small_text(&dir.join("go.mod")) {
        ecosystems.push("go");
        if name.is_none() {
            name = gomod
                .lines()
                .find_map(|l| l.trim().strip_prefix("module "))
                .map(|m| m.trim().rsplit('/').next().unwrap_or(m.trim()).to_string());
        }
        cmd_map.entry("build".into()).or_default().push("go build ./...".into());
        cmd_map.entry("test".into()).or_default().push("go test ./...".into());
    }

    if dir.join("Dockerfile").is_file() || dir.join("docker-compose.yml").is_file() || dir.join("compose.yml").is_file() {
        ecosystems.push("docker");
    }

    if let Some(mk) = read_small_text(&dir.join("Makefile")) {
        let targets: Vec<String> = mk
            .lines()
            .filter_map(|l| {
                if l.starts_with([' ', '\t', '#', '.']) || !l.contains(':') {
                    return None;
                }
                let t = l.split(':').next()?.trim();
                (!t.is_empty() && !t.contains([' ', '=', '$', '%'])).then(|| t.to_string())
            })
            .take(6)
            .collect();
        if !targets.is_empty() {
            cmd_map.entry("make".into()).or_default().push(targets.join(", "));
        }
    }

    let order = ["build", "test", "lint", "dev", "make"];
    let mut commands: Vec<(String, String)> = Vec::new();
    for key in order {
        if let Some(vals) = cmd_map.remove(key) {
            commands.push((key.to_string(), vals.join(" | ")));
        }
    }

    ProjectInfo {
        name: name.unwrap_or(fallback_name),
        version,
        ecosystems,
        commands,
    }
}

fn parse_toml_package(text: &str) -> (Option<String>, Option<String>) {
    let mut in_pkg = false;
    let (mut name, mut version) = (None, None);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            let hdr = t.trim_matches(['[', ']']).trim();
            in_pkg = matches!(hdr, "package" | "project");
            continue;
        }
        if !in_pkg {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim();
            let val = v.split('#').next().unwrap_or(v).trim().trim_matches(['"', '\'']);
            if key == "name" && name.is_none() && !val.is_empty() {
                name = Some(val.to_string());
            } else if key == "version" && version.is_none() && !val.is_empty() {
                version = Some(val.to_string());
            }
        }
    }
    (name, version)
}

fn read_git_info(start: &Path) -> Option<GitInfo> {
    let mut cur = Some(start);
    let mut git_entry: Option<(PathBuf, PathBuf)> = None;
    for _ in 0..6 {
        let Some(d) = cur else { break };
        let candidate = d.join(".git");
        if candidate.is_dir() {
            git_entry = Some((candidate.clone(), candidate));
            break;
        }
        if let Some(target) = candidate
            .is_file()
            .then(|| read_small_text(&candidate))
            .flatten()
            .and_then(|raw| {
                raw.lines()
                    .next()
                    .and_then(|l| l.trim().strip_prefix("gitdir:"))
                    .map(|s| s.trim().to_string())
            })
        {
            let gitdir = if Path::new(&target).is_absolute() {
                PathBuf::from(&target)
            } else {
                d.join(&target)
            };
            let common = read_small_text(&gitdir.join("commondir"))
                .and_then(|c| c.lines().next().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
                .map(|rel| {
                    if Path::new(&rel).is_absolute() {
                        PathBuf::from(rel)
                    } else {
                        gitdir.join(rel)
                    }
                })
                .unwrap_or_else(|| gitdir.clone());
            git_entry = Some((gitdir, common));
            break;
        }
        cur = d.parent();
    }
    let (gitdir, common) = git_entry?;
    let head = read_small_text(&gitdir.join("HEAD"))?;
    let first = head.lines().next()?.trim();
    let (branch, full_sha) = if let Some(refname) = first.strip_prefix("ref:") {
        let refname = refname.trim();
        let branch = refname.strip_prefix("refs/heads/").unwrap_or(refname).to_string();
        let sha = resolve_git_ref(&gitdir, &common, refname).unwrap_or_default();
        (branch, sha)
    } else {
        ("HEAD (detached)".to_string(), first.to_string())
    };
    let sha: String = full_sha.chars().take(7).collect();
    let last_subject = read_last_commit_subject(&gitdir.join("logs/HEAD"));
    Some(GitInfo { branch, sha, last_subject })
}

fn resolve_git_ref(gitdir: &Path, common: &Path, refname: &str) -> Option<String> {
    for base in [gitdir, common] {
        let p = base.join(refname);
        if let Some(line) = read_small_text(&p)
            .and_then(|text| text.lines().next().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
        {
            return Some(line);
        }
    }
    let packed = read_small_text(&common.join("packed-refs"))?;
    for line in packed.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('^') {
            continue;
        }
        if let Some((sha, _)) = t.split_once(' ').filter(|(_, name)| name.trim() == refname) {
            return Some(sha.trim().to_string());
        }
    }
    None
}

fn read_last_commit_subject(log_path: &Path) -> Option<String> {
    let text = read_small_text(log_path)?;
    for line in text.lines().rev() {
        let Some((_, msg)) = line.split_once('\t') else { continue };
        let msg = msg.trim();
        if msg.starts_with("checkout:") || msg.starts_with("branch:") || msg.starts_with("reset:") {
            continue;
        }
        let subject = msg.split_once(": ").map(|(_, s)| s.trim()).unwrap_or(msg);
        if !subject.is_empty() {
            return Some(clip_inline(subject, 72));
        }
    }
    None
}

fn read_small_text(path: &Path) -> Option<String> {
    let md = fs::metadata(path).ok()?;
    if !md.is_file() || md.len() > MAX_MANIFEST_BYTES as u64 {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn clip_inline(s: &str, max: usize) -> String {
    let single = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.len() <= max {
        single
    } else {
        let mut end = max.saturating_sub(3);
        while !single.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &single[..end])
    }
}

fn human_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn render_orient(d: &OrientData) -> String {
    let mut out = String::new();
    let ver = d
        .project
        .version
        .as_deref()
        .map(|v| format!(" v{v}"))
        .unwrap_or_default();
    let eco = if d.project.ecosystems.is_empty() {
        String::new()
    } else {
        format!(" | {}", d.project.ecosystems.join(", "))
    };
    let _ = writeln!(
        out,
        "repo: {}{ver} ({} files, {}){eco}",
        d.project.name,
        d.total_files,
        human_bytes(d.total_bytes)
    );
    if let Some(g) = &d.git {
        let sha = if g.sha.is_empty() {
            String::new()
        } else {
            format!(" @ {}", g.sha)
        };
        let subj = g
            .last_subject
            .as_deref()
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        let _ = writeln!(out, "git: {}{sha}{subj}", g.branch);
    }
    if !d.project.commands.is_empty() {
        let _ = writeln!(out, "commands:");
        for (slot, cmd) in &d.project.commands {
            let _ = writeln!(out, "  {slot}: {cmd}");
        }
    }
    if !d.languages.is_empty() {
        let items: Vec<String> = d
            .languages
            .iter()
            .map(|(l, c, _)| format!("{l} ({c})"))
            .collect();
        let _ = writeln!(out, "languages: {}", items.join(", "));
    }
    if !d.dirs.is_empty() {
        let items: Vec<String> = d
            .dirs
            .iter()
            .map(|(dir, c, l)| format!("{dir} ({c}, {l})"))
            .collect();
        let _ = writeln!(out, "dirs: {}", items.join(", "));
    }
    if !d.entries.is_empty() {
        let _ = writeln!(out, "entries: {}", d.entries.join(", "));
    }
    if !d.hotspots.is_empty() {
        let items: Vec<String> = d
            .hotspots
            .iter()
            .map(|(p, b)| format!("{p} ({})", human_bytes(*b)))
            .collect();
        let _ = writeln!(out, "hotspots: {}", items.join(", "));
    }
    out.trim_end().to_string()
}

fn orient_json(d: &OrientData) -> Value {
    let cmds: serde_json::Map<String, Value> = d
        .project
        .commands
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let langs: Vec<Value> = d
        .languages
        .iter()
        .map(|(l, c, b)| json!({ "lang": l, "files": c, "bytes": b }))
        .collect();
    let dirs: Vec<Value> = d
        .dirs
        .iter()
        .map(|(dir, c, l)| json!({ "dir": dir, "files": c, "lang": l }))
        .collect();
    let hotspots: Vec<Value> = d
        .hotspots
        .iter()
        .map(|(p, b)| json!({ "path": p, "bytes": b }))
        .collect();
    let git = d.git.as_ref().map(|g| {
        json!({
            "branch": g.branch,
            "sha": g.sha,
            "last_subject": g.last_subject,
        })
    });
    json!({
        "op": "orient",
        "path": d.root_display,
        "files": d.total_files,
        "bytes": d.total_bytes,
        "project": {
            "name": d.project.name,
            "version": d.project.version,
            "ecosystems": d.project.ecosystems,
            "commands": cmds,
        },
        "git": git,
        "languages": langs,
        "dirs": dirs,
        "entries": d.entries,
        "hotspots": hotspots,
    })
}

// ------------------------------------------------------------------ verify plan

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyKind {
    Lint,
    Test,
    Build,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyStep {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    pub kind: VerifyKind,
}

#[derive(Clone, Debug)]
pub struct VerifyPlan {
    pub ecosystems: Vec<&'static str>,
    pub steps: Vec<VerifyStep>,
}

fn make_step(program: &str, args: &[&str], kind: VerifyKind) -> VerifyStep {
    let args_vec: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let label = if args_vec.is_empty() {
        program.to_string()
    } else {
        format!("{program} {}", args_vec.join(" "))
    };
    VerifyStep {
        label,
        program: program.to_string(),
        args: args_vec,
        kind,
    }
}

fn node_pm_and_scripts(dir: &Path) -> Option<(&'static str, serde_json::Map<String, Value>)> {
    let pkg = read_small_text(&dir.join("package.json"))?;
    let pm = if dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        "bun"
    } else {
        "npm"
    };
    let scripts = serde_json::from_str::<Value>(&pkg)
        .ok()
        .and_then(|v| v.get("scripts").and_then(Value::as_object).cloned())
        .unwrap_or_default();
    Some((pm, scripts))
}

fn has_ruff_config(dir: &Path) -> bool {
    dir.join("ruff.toml").is_file()
        || dir.join(".ruff.toml").is_file()
        || read_small_text(&dir.join("pyproject.toml")).is_some_and(|t| t.contains("[tool.ruff]"))
}

/// Deterministically infer one project command for `@build`, `@check`, or `@fmt`.
pub fn detect_verb_step(dir: &Path, verb: &str) -> Option<VerifyStep> {
    match verb {
        "build" => {
            if dir.join("Cargo.toml").is_file() {
                return Some(make_step("cargo", &["build"], VerifyKind::Build));
            }
            if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
                if scripts.get("build").and_then(Value::as_str).is_some() {
                    return Some(make_step(pm, &["run", "build"], VerifyKind::Build));
                }
            }
            if dir.join("go.mod").is_file() {
                return Some(make_step("go", &["build", "./..."], VerifyKind::Build));
            }
            None
        }
        "check" => {
            if dir.join("Cargo.toml").is_file() {
                return Some(make_step("cargo", &["check", "--all-targets"], VerifyKind::Lint));
            }
            if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
                for key in ["typecheck", "check"] {
                    if scripts.get(key).and_then(Value::as_str).is_some() {
                        return Some(make_step(pm, &["run", key], VerifyKind::Lint));
                    }
                }
                // Only a local TypeScript: without one, npx would fetch the unrelated `tsc` package.
                let bin = dir.join("node_modules").join(".bin");
                if dir.join("tsconfig.json").is_file() && (bin.join("tsc").is_file() || bin.join("tsc.cmd").is_file()) {
                    return Some(make_step("npx", &["tsc", "--noEmit"], VerifyKind::Lint));
                }
            }
            if has_ruff_config(dir) {
                return if dir.join("uv.lock").is_file() {
                    Some(make_step("uv", &["run", "ruff", "check", "--no-fix"], VerifyKind::Lint))
                } else {
                    Some(make_step("ruff", &["check", "--no-fix"], VerifyKind::Lint))
                };
            }
            if dir.join("go.mod").is_file() {
                return Some(make_step("go", &["vet", "./..."], VerifyKind::Lint));
            }
            None
        }
        "fmt" => {
            if dir.join("Cargo.toml").is_file() {
                return Some(make_step("cargo", &["fmt", "--check"], VerifyKind::Lint));
            }
            if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
                if scripts.get("format:check").and_then(Value::as_str).is_some() {
                    return Some(make_step(pm, &["run", "format:check"], VerifyKind::Lint));
                }
            }
            if has_ruff_config(dir) {
                return if dir.join("uv.lock").is_file() {
                    Some(make_step("uv", &["run", "ruff", "format", "--check"], VerifyKind::Lint))
                } else {
                    Some(make_step("ruff", &["format", "--check"], VerifyKind::Lint))
                };
            }
            // No Go arm: `gofmt -l` exits 0 even when it lists unformatted files.
            None
        }
        _ => None,
    }
}

/// Deterministically infer build/typecheck/lint/test verification steps from workspace manifests.
pub fn detect_verify_plan(dir: &Path, fast: bool) -> VerifyPlan {
    let mut ecosystems: Vec<&'static str> = Vec::new();
    let mut steps: Vec<VerifyStep> = Vec::new();

    if dir.join("Cargo.toml").is_file() {
        ecosystems.push("rust");
        steps.push(make_step("cargo", &["check", "--all-targets"], VerifyKind::Lint));
        if !fast {
            steps.push(make_step("cargo", &["test", "--quiet"], VerifyKind::Test));
        }
    }

    if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
        ecosystems.push("node");
        if !scripts.is_empty() {
            let mut added_static = false;
            for key in ["typecheck", "check"] {
                if scripts.get(key).and_then(Value::as_str).is_some() {
                    steps.push(make_step(pm, &["run", key], VerifyKind::Lint));
                    added_static = true;
                    break;
                }
            }
            if scripts.get("lint").and_then(Value::as_str).is_some() {
                steps.push(make_step(pm, &["run", "lint"], VerifyKind::Lint));
                added_static = true;
            }
            if !added_static && scripts.get("build").and_then(Value::as_str).is_some() {
                steps.push(make_step(pm, &["run", "build"], VerifyKind::Build));
            }
            if !fast
                && scripts
                    .get("test")
                    .and_then(Value::as_str)
                    .is_some_and(|body| !body.contains("no test specified"))
            {
                if pm == "npm" {
                    steps.push(make_step("npm", &["test"], VerifyKind::Test));
                } else {
                    steps.push(make_step(pm, &["run", "test"], VerifyKind::Test));
                }
            }
        }
    }

    if dir.join("pyproject.toml").is_file() || dir.join("pytest.ini").is_file() {
        ecosystems.push("python");
        if !fast {
            if dir.join("uv.lock").is_file() {
                steps.push(make_step("uv", &["run", "pytest", "-q"], VerifyKind::Test));
            } else if dir.join("poetry.lock").is_file() {
                steps.push(make_step("poetry", &["run", "pytest", "-q"], VerifyKind::Test));
            } else {
                steps.push(make_step("pytest", &["-q"], VerifyKind::Test));
            }
        }
    }

    if dir.join("go.mod").is_file() {
        ecosystems.push("go");
        steps.push(make_step("go", &["vet", "./..."], VerifyKind::Lint));
        if !fast {
            steps.push(make_step("go", &["test", "./..."], VerifyKind::Test));
        }
    }

    VerifyPlan { ecosystems, steps }
}
