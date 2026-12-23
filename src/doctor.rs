//! Environment diagnostics: why is a command slow on this machine?

use crate::exec;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const AV_DIRS: &[(&str, &str)] = &[
    ("Avast", r"C:\Program Files\Avast Software"),
    ("Malwarebytes", r"C:\Program Files\Malwarebytes"),
    ("Bitdefender agent", r"C:\Program Files\Bitdefender Agent"),
    ("Kaspersky", r"C:\Program Files (x86)\Kaspersky Lab"),
    ("ESET", r"C:\Program Files\ESET"),
    ("Sophos", r"C:\Program Files\Sophos"),
    ("CrowdStrike", r"C:\Program Files\CrowdStrike"),
    ("SentinelOne", r"C:\Program Files\SentinelOne"),
    ("McAfee", r"C:\Program Files\McAfee"),
    ("Norton", r"C:\Program Files\Norton"),
];

pub fn run() -> i32 {
    println!("qx {} — environment check\n", env!("CARGO_PKG_VERSION"));

    // 1. Spawn latency: the single best indicator of machine health.
    let mut samples = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "exit 0"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::exec::prepare(&mut cmd);
        let _ = cmd.status();
        samples.push(t.elapsed());
    }
    // The first spawn is cold (loader, AV scan); the median is the steady state.
    samples.sort();
    let ms = samples[samples.len() / 2].as_millis();

    let (tag, verdict) = if ms < 150 {
        ("OK", "process creation is healthy")
    } else if ms < 600 {
        ("SLOW", "process creation is slow; commands will feel laggy")
    } else {
        (
            "CRITICAL",
            "process creation is severely degraded (normal is 20-80 ms)",
        )
    };
    println!("[{tag}] cold spawn (cmd /d /c exit): {} ms median", ms);
    println!("       {verdict}");

    // 2. Real-time scanners.
    let mut avs: Vec<&str> = Vec::new();
    for (name, dir) in AV_DIRS {
        if Path::new(dir).exists() {
            avs.push(name);
        }
    }
    if !avs.is_empty() {
        println!("\n[!] antivirus installs detected: {}", avs.join(", "));
        println!("    Windows Defender is installed on every Windows machine.");
        println!("    More than one real-time scanner multiplies process-creation cost.");
    } else {
        println!("\n[ok] no third-party antivirus directories found");
    }

    // 3. Shells. WSL bash + login profiles are the classic one-minute command.
    println!("\n[shells]");
    match crate::resolve::git_bash() {
        Some(p) => println!("  git bash : {}  (use this, non-login)", p.display()),
        None => println!("  git bash : not found"),
    }
    let wsl = Path::new(r"C:\Windows\System32\bash.exe");
    if wsl.exists() {
        println!("  wsl bash : present — avoid `bash -l`/`bash -lc` (profile startup)");
    }
    if let Some(n) = crate::resolve::find_on_path("node") {
        println!("  node     : {}", n.display());
    }

    // 4. Shim bypass status.
    println!("\n[resolution]");
    for name in ["git", "npm", "npx", "pnpm", "yarn"] {
        match crate::resolve::resolve(name, None) {
            crate::resolve::Target::Direct { exe, prefix } => {
                let extra = if prefix.is_empty() {
                    String::new()
                } else {
                    format!(" + {}", prefix.join(" "))
                };
                println!("  {name:<5} -> {}{}", exe.display(), extra);
            }
            crate::resolve::Target::Shim(p) => {
                println!("  {name:<5} -> {} [shim, still needs cmd.exe]", p.display())
            }
            crate::resolve::Target::Ps1(p) => {
                println!("  {name:<5} -> {} [PowerShell script]", p.display())
            }
            crate::resolve::Target::Missing => println!("  {name:<5} -> not found"),
        }
    }

    println!(
        "\n[builtins] {} commands run in-process (ls, cat, head, tail, wc, grep, mkdir, rm, cp, mv, touch, realpath, whoami, hostname, seq, ...)",
        crate::builtin::NAMES.len()
    );
    let guard_mode = match std::env::var("QX_GUARD").ok().as_deref() {
        Some("off") => "off",
        Some("strict") => "strict",
        _ => "safe",
    };
    println!("[guard] this shell: {guard_mode} (each client uses its own QX_GUARD) — deny catastrophic, warn risky, audit to %LOCALAPPDATA%\\qx\\audit.jsonl");
    println!("[redact] on for command output, captured and MCP (QX_REDACT=off disables); fs returns files as written");

    // 5. Python startup. Site-packages `.pth` hooks run on every launch.
    python_startup();

    // 6. Rust builds: linker and debug level live in cargo's own config, which `qx setup cargo` edits.
    if cfg!(windows) && crate::resolve::find_on_path("cargo").is_some() {
        use crate::setup::cargo::State;
        match crate::setup::cargo::state() {
            State::On => println!("\n[cargo] fast local builds: on (rust-lld, line tables only; `qx setup cargo --remove` undoes it)"),
            State::Ignored => println!("\n[cargo] the qx block in config.toml does nothing: cargo reads the legacy `config` file beside it"),
            State::Off => println!("\n[cargo] no qx block in cargo's config: `qx setup cargo` links with rust-lld and keeps line tables only, for faster builds"),
        }
    }

    // 7. Self test.
    let t = Instant::now();
    if let Ok(cmd) = exec::build_command("git", &["--version".to_string()]) {
        let mut c = cmd;
        let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    println!("\n[qx] git --version via direct exec: {} ms", t.elapsed().as_millis());

    install_section();
    clients_section();
    claude_hooks_section();
    claude_plugin_hooks_section();
    opencode_plugins_section();
    gemini_hooks_section();

    if ms >= 600 {
        println!("\nWhat to do:");
        println!("  1. Keep ONE real-time antivirus. Remove or fully disable the others.");
        println!("  2. Add folder exclusions for your code dirs, ~/.cargo, and node_modules.");
        println!("  3. Never use `bash -lc` — the login profile is what turns 7 s into 60 s.");
        println!("  4. Route commands through `qx` or the `qx mcp` server, not a shell wrapper.");
    }
    0
}

/// Canonical binary plus the stale copies an old install style left behind.
fn install_section() {
    let paths = crate::setup::Paths::from_env();
    let Some(canonical) = crate::deploy::canonical() else {
        println!("\n[install] no cargo bin directory (set CARGO_HOME or USERPROFILE)");
        return;
    };
    let running = std::env::current_exe().ok();
    let state = match (&running, canonical.exists()) {
        (Some(exe), true) => match crate::deploy::same_bytes(exe, &canonical) {
            Ok(true) => "ok".to_string(),
            Ok(false) => "STALE (run `qx deploy`)".to_string(),
            Err(e) => format!("cannot compare: {e}"),
        },
        (Some(_), false) => "MISSING (run `qx deploy`)".to_string(),
        (None, _) => "unknown".to_string(),
    };
    println!("\n[install] canonical: {} [{state}]", canonical.display());
    if let Some(exe) = &running {
        if exe != &canonical {
            println!("          running from: {}", exe.display());
        }
    }
    let stale = stale_dsh_binaries(&paths);
    if !stale.is_empty() {
        println!(
            "          {} stale copy/copies in {} (one canonical qx.exe is enough)",
            stale.len(),
            paths.dsh_home.join("bin").display()
        );
    }
}

/// `dsh_home\bin\qx*.exe` files. dsh used to need a versioned copy per build; deploy makes
/// them unnecessary, and each stale copy is a different qx behavior under a client.
fn stale_dsh_binaries(p: &crate::setup::Paths) -> Vec<PathBuf> {
    let dir = p.dsh_home.join("bin");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|path| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            path.is_file() && crate::setup::yaml::is_qx_build(&name)
        })
        .collect()
}

/// One line per client qx can register: where the config is and which binary it points at.
fn clients_section() {
    let paths = crate::setup::Paths::from_env();
    let canonical = crate::deploy::canonical();
    let mut drift = 0;
    println!("\n[clients]");
    for client in crate::client::Client::ALL {
        let status = crate::setup::status(client, &paths);
        let file = status
            .file
            .as_ref()
            .map(|f| f.display().to_string())
            .unwrap_or_else(|| "-".to_string());
        let command = status.command.clone();
        let same = match (&command, &canonical) {
            (Some(c), Some(expected)) => crate::setup::same_path(c, expected),
            (Some(_), None) => true,
            (None, _) => false,
        };
        let state = if command.is_none() {
            "not registered"
        } else if same {
            "ok"
        } else {
            drift += 1;
            "points at another binary"
        };
        println!("  {:<12} {:<11} {}", status.client.spec().key, state, file);
        for note in &status.notes {
            println!("               note: {note}");
        }
    }
    if drift > 0 {
        println!("  {drift} client(s) point at a binary that is not the canonical one: run `qx setup all`");
    }
}

/// Windows: Claude Code starts Git Bash for every hook written in shell form. Also warns while
/// rtk's own hook is configured.
fn claude_hooks_section() {
    if !cfg!(windows) {
        return;
    }
    let paths = crate::setup::Paths::from_env();
    if paths.home.as_os_str().is_empty() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(crate::setup::claude_settings(&paths)) else { return };
    // Only the wrapper form names qx, and which hooks qualify does not depend on where it is.
    let qx = crate::deploy::canonical().unwrap_or_default();
    let lines = claude_hooks_report(&text, &qx, &crate::setup::fast_hooks::resolve_program);
    if !lines.is_empty() {
        println!();
        for line in lines {
            println!("{line}");
        }
    }
}

/// The `[claude hooks]` lines for the settings `text`: the rtk warning, and the hooks that run in
/// shell form. None when there is nothing to say.
fn claude_hooks_report(text: &str, qx: &Path, resolve: crate::setup::fast_hooks::Resolve) -> Vec<String> {
    use crate::setup::fast_hooks::scan;
    let hooks = scan(text, qx, resolve).unwrap_or_default();
    let rtk = has_rtk_hook(text);
    if hooks.is_empty() && !rtk {
        return Vec::new();
    }
    let mut lines = vec!["[claude hooks]".to_string()];
    if rtk {
        // Claude Code applies one hook's rewrite per call, so one of the two hooks is dead weight.
        lines.push("  rtk hook: qx and rtk both rewrite Bash commands; remove one (rtk init -g --uninstall)".to_string());
    }
    if hooks.is_empty() {
        return lines;
    }
    let fixable = hooks.iter().filter(|h| h.verdict.is_ok()).count();
    lines.push(format!("  {} hook(s) run in shell form: Claude Code starts Git Bash for each run", hooks.len()));
    if fixable > 0 {
        lines.push(format!("  {fixable} can skip it: run `qx setup claude --fast-hooks`"));
    }
    for hook in &hooks {
        if let Err(reason) = &hook.verdict {
            let command = if hook.command.chars().count() > 60 {
                format!("{}...", hook.command.chars().take(57).collect::<String>())
            } else {
                hook.command.clone()
            };
            lines.push(format!("    {} {command}: {reason}", hook.label()));
        }
    }
    lines
}

/// Whether the settings hold rtk's hook: a shell-form command naming `rtk hook claude` (or the
/// older `rtk-rewrite` script), or an exec-form `rtk` run with `hook claude`.
fn has_rtk_hook(text: &str) -> bool {
    use serde_json::Value;
    let Ok(settings) = serde_json::from_str::<Value>(&crate::setup::jsonc::to_strict_json(text)) else { return false };
    let is_rtk = |hook: &Value| {
        let Some(command) = hook["command"].as_str() else { return false };
        let Some(args) = hook["args"].as_array() else {
            return command.contains("rtk hook claude") || command.contains("rtk-rewrite");
        };
        let file = command.rsplit(['/', '\\']).next().unwrap_or(command).to_ascii_lowercase();
        let stem = file.strip_suffix(".exe").unwrap_or(&file);
        stem == "rtk" && args.first().and_then(Value::as_str) == Some("hook") && args.get(1).and_then(Value::as_str) == Some("claude")
    };
    let events = settings["hooks"].as_object().into_iter().flat_map(|events| events.values());
    let groups = events.flat_map(|groups| groups.as_array().into_iter().flatten());
    groups.flat_map(|group| group["hooks"].as_array().into_iter().flatten()).any(is_rtk)
}

/// OpenCode plugins run inside its tool loop. One that hooks tool calls (`"tool.execute.before"` in
/// the v1 API, `tool.hook("execute.before", …)` in v2) and starts a process synchronously there, with
/// no early `tool !== "x") return`, makes every qx call wait for that process to start and exit.
fn opencode_plugins_section() {
    let home = crate::setup::Paths::from_env().home;
    if home.as_os_str().is_empty() {
        return;
    }
    let base = home.join(".config").join("opencode");
    for line in opencode_plugins_report(&[base.join("plugins"), base.join("plugin")]) {
        println!("{line}");
    }
}

/// `cond` split on `sep` outside parentheses, each part trimmed and freed of parentheses that wrap it whole.
fn split_top<'a>(cond: &'a str, sep: &str) -> Vec<&'a str> {
    let unwrap = |mut s: &'a str| loop {
        s = s.trim();
        let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) else { return s };
        // `(a) && (b)` starts and ends with a parenthesis that are not a pair.
        let mut depth = 0i32;
        if inner.chars().any(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth < 0
        }) {
            return s;
        }
        s = inner;
    };
    let (mut parts, mut depth, mut start) = (Vec::new(), 0i32, 0);
    let bytes = cond.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && bytes[i..].starts_with(sep.as_bytes()) => {
                parts.push(unwrap(&cond[start..i]));
                i += sep.len();
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(unwrap(&cond[start..]));
    parts
}

fn opencode_plugins_report(dirs: &[PathBuf]) -> Vec<String> {
    // Early returns decide which tools a hook runs on. `if (A || B) return` returns when any part is
    // true, so it spares qx when one part is true for both qx tools: `input.tool !== "bash"`, or
    // several such tests joined by `&&`, none naming a qx tool; `input.tool.startsWith("qx_")`; or
    // `input.tool === "qx_run"` and `=== "qx_fs"` as two parts. Anything else in a part (`!force`)
    // may let the hook run on qx.
    let early = regex::Regex::new(r#"if\s*\(([^{};]*?)\)\s*\{?\s*return"#).expect("valid regex");
    let tool_ne = regex::Regex::new(r#"^[\w.]*\.tool\s*!==?\s*["']([^"']+)["']$"#).expect("valid regex");
    let tool_eq = regex::Regex::new(r#"^[\w.]*\.tool\s*===?\s*["'](qx_run|qx_fs)["']$"#).expect("valid regex");
    let tool_prefix = regex::Regex::new(r#"^[\w.]*\.tool\.startsWith\(\s*["']qx_["']\s*\)$"#).expect("valid regex");
    let spares_qx = |cond: &str| {
        let parts = split_top(cond, "||");
        let not_qx = |part: &str| {
            split_top(part, "&&")
                .iter()
                .all(|t| tool_ne.captures(t).is_some_and(|c| !c[1].starts_with("qx_")))
        };
        let names = |part: &&str| tool_eq.captures(part).map(|c| c[1].to_string());
        let named: Vec<String> = parts.iter().filter_map(names).collect();
        parts.iter().any(|p| not_qx(p) || tool_prefix.is_match(p))
            || (named.iter().any(|n| n == "qx_run") && named.iter().any(|n| n == "qx_fs"))
    };
    let mut hits = Vec::new();
    for entry in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !path.is_file() || !matches!(ext, "js" | "mjs" | "ts") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let hooks_tools = text.contains("execute.before") || text.contains("execute.after");
        let sync_spawn = ["execFileSync", "execSync", "spawnSync"].iter().any(|s| text.contains(s));
        let spared = early.captures_iter(&text).any(|c| spares_qx(&c[1]));
        if !hooks_tools || !sync_spawn || spared {
            continue;
        }
        let rewrites = ["output.output =", "output.output +=", ".result = "].iter().any(|s| text.contains(s));
        hits.push(format!("  {}{}", path.display(), if rewrites { " (can rewrite qx's reply)" } else { "" }));
    }
    if hits.is_empty() {
        return Vec::new();
    }
    hits.sort();
    let mut lines = vec![
        String::new(),
        "[opencode plugins]".to_string(),
        format!("  {} plugin(s) start a process synchronously on every tool call, qx's included:", hits.len()),
    ];
    lines.extend(hits);
    lines
}

/// Scan enabled Claude Code plugin hook manifests for synchronous shell-form hooks (which pay a
/// Git Bash startup on every matching tool call on Windows).
fn claude_plugin_hooks_section() {
    if !cfg!(windows) {
        return;
    }
    let paths = crate::setup::Paths::from_env();
    if paths.home.as_os_str().is_empty() {
        return;
    }
    let claude_dir = paths.claude_config_dir.clone().unwrap_or_else(|| paths.home.join(".claude"));
    let lines = claude_plugin_hooks_report(&claude_dir);
    if !lines.is_empty() {
        println!();
        for line in lines {
            println!("{line}");
        }
    }
}

fn claude_plugin_hooks_report(claude_dir: &Path) -> Vec<String> {
    use serde_json::Value;
    let mut findings = HookScan::default();
    let mut seen_files = std::collections::HashSet::new();

    let installed_path = claude_dir.join("plugins").join("installed_plugins.json");
    let installed_doc = std::fs::read_to_string(&installed_path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&crate::setup::jsonc::to_strict_json(&t)).ok());

    let settings = std::fs::read_to_string(claude_dir.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&crate::setup::jsonc::to_strict_json(&t)).ok());

    if let Some(plugins_map) = installed_doc.as_ref().and_then(|d| d["plugins"].as_object()) {
        // Respect `enabledPlugins` from settings.json when present; otherwise scan all installed entries.
        let enabled_map = settings.as_ref().and_then(|d| d.get("enabledPlugins").and_then(Value::as_object));
        let mut active: Vec<(String, PathBuf)> = Vec::new();
        let mut seen_roots = std::collections::HashSet::new();
        for (id, installs) in plugins_map {
            if let Some(enabled) = &enabled_map {
                if enabled.get(id).and_then(Value::as_bool) != Some(true) {
                    continue;
                }
            }
            let Some(entries) = installs.as_array() else { continue };
            for entry in entries {
                let Some(root_str) = entry.get("installPath").and_then(Value::as_str) else {
                    continue;
                };
                let root = PathBuf::from(root_str);
                let key = root.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                if root.is_dir() && seen_roots.insert(key) {
                    active.push((id.clone(), root));
                }
            }
        }
        active.sort();
        for (id, root) in active {
            scan_plugin_root(&root, &id, &mut seen_files, &mut findings);
        }
    } else {
        // Fallback when `installed_plugins.json` is absent: inspect plugin roots directly.
        let cache = claude_dir.join("plugins").join("cache");
        let scan_base = if cache.is_dir() { cache.as_path() } else { claude_dir };
        let mut roots = Vec::new();
        collect_plugin_roots(scan_base, 0, &mut roots);
        roots.sort();
        for root in roots {
            let label = root
                .strip_prefix(scan_base)
                .unwrap_or(&root)
                .to_string_lossy()
                .replace('\\', "/");
            scan_plugin_root(&root, &label, &mut seen_files, &mut findings);
        }
    }

    // The user's own hooks can select qx too; their shell form is `claude_hooks_section`'s report.
    if let Some(events) = settings.as_ref().and_then(|d| d.get("hooks").and_then(Value::as_object)) {
        let mut user = HookScan::default();
        scan_hook_events(events, "settings.json", &mut user);
        findings.on_qx.extend(user.on_qx);
    }

    let HookScan { mut sync_shell, mut on_qx } = findings;
    let mut lines = Vec::new();
    if !sync_shell.is_empty() {
        sync_shell.sort();
        lines.push("[claude plugin hooks]".to_string());
        lines.push(format!(
            "  {} synchronous shell-form plugin hook(s) start Git Bash on every matching call (consider exec-form `args` or `\"async\": true`):",
            sync_shell.len()
        ));
        lines.extend(sync_shell.into_iter().take(12));
    }
    if !on_qx.is_empty() {
        on_qx.sort();
        on_qx.dedup();
        lines.push("[claude hooks on qx]".to_string());
        lines.push(format!(
            "  {} synchronous hook(s) run on every qx call; a PostToolUse one can replace qx's reply (exclude qx in its matcher, e.g. `mcp__(?!qx__).*`):",
            on_qx.len()
        ));
        lines.extend(on_qx.into_iter().take(12));
    }
    lines
}

fn scan_plugin_root(
    plugin_root: &Path,
    label_prefix: &str,
    seen_files: &mut std::collections::HashSet<String>,
    findings: &mut HookScan,
) {
    use serde_json::Value;
    let manifest = plugin_root.join(".claude-plugin").join("plugin.json");
    if let Ok(text) = std::fs::read_to_string(&manifest) {
        if let Ok(doc) = serde_json::from_str::<Value>(&crate::setup::jsonc::to_strict_json(&text)) {
            match doc.get("hooks") {
                Some(Value::Object(events)) => {
                    let label = format!("{label_prefix}/.claude-plugin/plugin.json");
                    scan_hook_events(events, &label, findings);
                }
                Some(Value::String(rel)) => {
                    let file = resolve_plugin_hook_path(plugin_root, rel);
                    let label = format!("{label_prefix}/{}", rel.trim_start_matches("./"));
                    scan_hook_file(&file, &label, seen_files, findings);
                }
                Some(Value::Array(items)) => {
                    for item in items {
                        match item {
                            Value::String(rel) => {
                                let file = resolve_plugin_hook_path(plugin_root, rel);
                                let label = format!("{label_prefix}/{}", rel.trim_start_matches("./"));
                                scan_hook_file(&file, &label, seen_files, findings);
                            }
                            Value::Object(events) => {
                                let label = format!("{label_prefix}/.claude-plugin/plugin.json");
                                scan_hook_events(events, &label, findings);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Claude Code always auto-loads `<plugin>/hooks/hooks.json` when present.
    let default_hooks = plugin_root.join("hooks").join("hooks.json");
    if default_hooks.is_file() {
        let label = format!("{label_prefix}/hooks/hooks.json");
        scan_hook_file(&default_hooks, &label, seen_files, findings);
    }
}

fn resolve_plugin_hook_path(plugin_root: &Path, rel: &str) -> PathBuf {
    let cleaned = rel.trim().trim_start_matches("./").trim_start_matches(".\\");
    let p = PathBuf::from(cleaned);
    if p.is_absolute() { p } else { plugin_root.join(p) }
}

fn scan_hook_file(
    file: &Path,
    label_file: &str,
    seen_files: &mut std::collections::HashSet<String>,
    findings: &mut HookScan,
) {
    let key = file.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if !seen_files.insert(key) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(file) else { return };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&crate::setup::jsonc::to_strict_json(&text)) else {
        return;
    };
    if let Some(events) = doc["hooks"].as_object() {
        scan_hook_events(events, label_file, findings);
    }
}

fn scan_hook_events(
    events: &serde_json::Map<String, serde_json::Value>,
    label_file: &str,
    findings: &mut HookScan,
) {
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else { continue };
        let tool_event = matches!(event.as_str(), "PreToolUse" | "PostToolUse");
        for group in groups {
            let matcher = group["matcher"].as_str().unwrap_or("");
            let Some(hooks) = group["hooks"].as_array() else { continue };
            for hook in hooks {
                if hook.get("async").and_then(serde_json::Value::as_bool) == Some(true) {
                    continue;
                }
                if tool_event && matcher_selects_qx(matcher) {
                    findings.on_qx.push(format!("  {label_file} {event}[{matcher}]"));
                }
                if hook.get("args").and_then(serde_json::Value::as_array).is_some() {
                    continue;
                }
                let Some(cmd) = hook
                    .get("command")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let short = if cmd.chars().count() > 64 {
                    format!("{}...", cmd.chars().take(61).collect::<String>())
                } else {
                    cmd.to_string()
                };
                findings.sync_shell.push(format!("  {label_file} {event}[{matcher}]: {short}"));
            }
        }
    }
}

/// What a scan of Claude Code hook files found.
#[derive(Default)]
struct HookScan {
    /// Synchronous shell-form hooks: each starts Git Bash on every matching call.
    sync_shell: Vec<String>,
    /// Synchronous tool hooks whose matcher selects qx's tools: each adds its run time to every
    /// qx call, and a PostToolUse one can replace qx's reply (context-mode swaps any MCP reply over
    /// 4 KB for a search pointer, which sends the model back to its native Read).
    on_qx: Vec<String>,
}

/// Whether a Claude Code hook matcher selects qx's MCP tools. Claude Code reads "" and "*" as every
/// tool, a plain `A|B` list as exact names, and anything else as a JavaScript regex. When the
/// `regex` crate cannot compile a matcher (look-ahead/look-behind/backref), return `false` only
/// when the whole matcher is proven to exclude both `mcp__qx__run` and `mcp__qx__fs` via balanced
/// top-level negative look-aheads; otherwise conservatively return `true`.
fn matcher_selects_qx(matcher: &str) -> bool {
    const QX_TOOLS: [&str; 2] = ["mcp__qx__run", "mcp__qx__fs"];
    if matcher.is_empty() || matcher == "*" {
        return true;
    }
    if matcher.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '|') {
        return matcher.split('|').any(|name| QX_TOOLS.contains(&name));
    }
    match regex::Regex::new(matcher) {
        Ok(re) => QX_TOOLS.iter().any(|t| re.is_match(t)),
        Err(_) => !proven_excludes_qx(matcher),
    }
}

/// Conservatively recognize top-level exclusion matchers of the forms:
/// - `^(?!<alts>)...$` where every `mcp__qx__run`/`mcp__qx__fs` is rejected at position 0,
/// - `mcp__(?!<alts>).*$` where `qx__run`/`qx__fs` are rejected right after `mcp__`,
/// - `^(<branch>|<branch>...)$` where every outer branch individually excludes qx.
fn proven_excludes_qx(matcher: &str) -> bool {
    const QX_TOOLS: [&str; 2] = ["mcp__qx__run", "mcp__qx__fs"];
    let s = matcher.trim();
    // Unwrap outer `^(...)$` if it wraps the entire matcher cleanly.
    if let Some(inner) = s.strip_prefix("^(").and_then(|t| t.strip_suffix(")$")) {
        if find_matching_paren(s, 1) == Some(s.len() - 2) {
            let branches = split_top_level_alt(inner);
            if !branches.is_empty() && branches.iter().all(|b| branch_excludes_qx(b, &QX_TOOLS)) {
                return true;
            }
        }
    }
    branch_excludes_qx(s, &QX_TOOLS)
}

fn branch_excludes_qx(branch: &str, qx_tools: &[&str]) -> bool {
    if let Ok(re) = regex::Regex::new(branch) {
        return qx_tools.iter().all(|t| !re.is_match(t));
    }
    // Single `^` prefix + negative lookahead: `^(?!...)...`
    if let Some(rest) = branch.strip_prefix("^(") {
        if rest.starts_with("?!") {
            if let Some(end) = find_matching_paren(branch, 1) {
                let inner = &branch[4..end];
                if inner.contains("(?") || inner.contains('\\') {
                    return false;
                }
                let tail = &branch[end + 1..];
                if tail.contains("(?") {
                    return false;
                }
                return qx_tools.iter().all(|t| lookahead_blocks_all(inner, t));
            }
        }
    }
    // `mcp__(?!...)...` (optionally anchored with `^`)
    let no_caret = branch.strip_prefix('^').unwrap_or(branch);
    if let Some(rest) = no_caret.strip_prefix("mcp__(") {
        if rest.starts_with("?!") {
            if let Some(end) = find_matching_paren(no_caret, 5) {
                let inner = &no_caret[8..end];
                if inner.contains("(?") || inner.contains('\\') {
                    return false;
                }
                let tail = &no_caret[end + 1..];
                if tail.contains("(?") {
                    return false;
                }
                return qx_tools
                    .iter()
                    .filter_map(|t| t.strip_prefix("mcp__"))
                    .all(|suffix| lookahead_blocks_all(inner, suffix));
            }
        }
    }
    false
}

/// True only when the negative-lookahead body `inner` definitely matches at the start of `target`.
fn lookahead_blocks_all(inner: &str, target: &str) -> bool {
    let alts = split_top_level_alt(inner);
    alts.iter().any(|alt| {
        if let Ok(re) = regex::Regex::new(&format!("^(?:{alt})")) {
            re.is_match(target)
        } else {
            false
        }
    })
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = open_idx;
    let mut in_class = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            in_class = true;
        } else if bytes[i] == b']' && in_class {
            in_class = false;
        } else if !in_class {
            if bytes[i] == b'(' {
                depth += 1;
            } else if bytes[i] == b')' {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_alt(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_class = false;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            in_class = true;
        } else if bytes[i] == b']' && in_class {
            in_class = false;
        } else if !in_class {
            match bytes[i] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'|' if depth == 0 => {
                    out.push(&s[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

fn collect_plugin_roots(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    if dir.join(".claude-plugin").join("plugin.json").is_file()
        || dir.join("hooks").join("hooks.json").is_file()
    {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.')) {
                continue;
            }
            collect_plugin_roots(&p, depth + 1, out);
        }
    }
}

/// Flag duplicate hook entries in `~/.gemini/settings.json` (accumulated plugin hooks multiply
/// shell startup latency on every SessionStart/AfterAgent/SessionEnd).
fn gemini_hooks_section() {
    let paths = crate::setup::Paths::from_env();
    if paths.home.as_os_str().is_empty() {
        return;
    }
    let file = paths.home.join(".gemini").join("settings.json");
    let Ok(text) = std::fs::read_to_string(&file) else { return };
    let lines = gemini_hooks_report(&text);
    if !lines.is_empty() {
        println!();
        for line in lines {
            println!("{line}");
        }
    }
}

fn gemini_hooks_report(text: &str) -> Vec<String> {
    use serde_json::Value;
    let Ok(doc) = serde_json::from_str::<Value>(&crate::setup::jsonc::to_strict_json(text)) else {
        return Vec::new();
    };
    let Some(events) = doc["hooks"].as_object() else {
        return Vec::new();
    };
    let mut dup_lines = Vec::new();
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else { continue };
        let mut seen = std::collections::HashSet::new();
        let mut dups = 0usize;
        for group in groups {
            let matcher = group["matcher"].as_str().unwrap_or("");
            let Some(hooks) = group["hooks"].as_array() else { continue };
            for hook in hooks {
                let Some(cmd) = hook.get("command").and_then(Value::as_str) else { continue };
                let args_key = hook.get("args").map(Value::to_string).unwrap_or_default();
                if !seen.insert((matcher.to_string(), cmd.to_string(), args_key)) {
                    dups += 1;
                }
            }
        }
        if dups > 0 {
            dup_lines.push(format!("  {event}: {dups} duplicate hook entry(s)"));
        }
    }
    if dup_lines.is_empty() {
        return Vec::new();
    }
    dup_lines.sort();
    let mut lines = vec![
        "[gemini hooks]".to_string(),
        "  duplicate hooks in ~/.gemini/settings.json re-run the same command multiple times:".to_string(),
    ];
    lines.extend(dup_lines);
    lines
}

struct ImportTime {
    indent: usize,
    name: String,
    cum: u64,
}

fn python_startup() {
    let args = vec![
        "-X".to_string(),
        "importtime".to_string(),
        "-c".to_string(),
        "pass".to_string(),
    ];
    let Ok(mut cmd) = exec::build_command("python", &args) else {
        println!("\n[python] not found");
        return;
    };
    // Measure the real startup cost even when QX_PYTHON_FAST=1 would skip the
    // hook being diagnosed.
    match std::env::var_os("PYTHONPATH") {
        Some(v) => cmd.env("PYTHONPATH", v),
        None => cmd.env_remove("PYTHONPATH"),
    };
    let out = match exec::run_captured(cmd, Some(Duration::from_secs(20))) {
        Ok(o) => o,
        Err(e) => {
            println!("\n[python] could not run importtime: {e}");
            return;
        }
    };
    let text = if out.stderr.contains("import time:") {
        &out.stderr
    } else {
        &out.stdout
    };
    let imports = parse_importtime(text);
    let Some(site) = imports.iter().find(|i| i.name == "site").map(|i| i.cum) else {
        println!("\n[python] no importtime data");
        return;
    };
    println!("\n[python] site import: {:.0} ms", site as f64 / 1000.0);
    if site < 100_000 {
        println!("  below the 100 ms threshold; no .pth action needed");
        return;
    }

    let dirs = site_packages_dirs();
    let pths = pth_files(&dirs);
    if pths.is_empty() {
        println!("  no site-packages .pth files with import lines");
    } else {
        println!("  .pth files with import lines:");
        for (name, modules) in pths.iter().take(12) {
            if modules.is_empty() {
                println!("    {name}: (imports via exec)");
            } else {
                println!("    {name}: {}", modules.join(", "));
            }
        }
        if pths.len() > 12 {
            println!("    ... {} more", pths.len() - 12);
        }
    }

    if let Some((us, chain)) = heaviest_chain(&imports) {
        let shown = if chain.len() > 5 {
            &chain[chain.len() - 5..]
        } else {
            &chain[..]
        };
        println!(
            "  heaviest chain: {} ({:.1} ms)",
            shown.join(" -> "),
            us as f64 / 1000.0
        );
    }
    let mut top: Vec<&ImportTime> = imports.iter().filter(|i| i.name != "site").collect();
    top.sort_by_key(|i| std::cmp::Reverse(i.cum));
    if !top.is_empty() {
        let names: Vec<String> = top
            .iter()
            .take(4)
            .map(|i| format!("{} {:.1} ms", i.name, i.cum as f64 / 1000.0))
            .collect();
        println!("  top imports: {}", names.join(", "));
    }
    if let Some(i) = imports
        .iter()
        .filter(|i| i.name.starts_with("__editable__"))
        .max_by_key(|i| i.cum)
    {
        println!(
            "  editable install finder: {} ({:.1} ms; functional, fast mode keeps it)",
            i.name,
            i.cum as f64 / 1000.0
        );
    }
    println!("  (diagnostic only; qx never edits or deletes site-packages)");
    match std::env::var("QX_PYTHON_FAST").ok().as_deref() {
        Some("1") => println!(
            "  QX_PYTHON_FAST=1: max speed; qx-launched Python skips the pip-system-certs and pynvml hooks, so system-cert injection for requests/urllib3 is disabled."
        ),
        Some("tls") => println!(
            "  QX_PYTHON_FAST=tls: qx-launched Python skips the pip-system-certs and pynvml startup hooks but keeps system-cert injection; pip's --trusted-host adapters are patched lazily."
        ),
        Some("off" | "0") => println!(
            "  QX_PYTHON_FAST=off: hooks run untouched. Unset it to get the default tls mode (startup hooks skipped, system certs kept)."
        ),
        _ => println!(
            "  default (tls): qx-launched Python skips the heavy startup hooks and keeps system certs. QX_PYTHON_FAST=1 is faster but drops the cert hook; =off disables."
        ),
    }

    match pip_version() {
        // pip's truststore needs Python 3.10+, whatever the pip version says.
        Some((v, py)) => match pip_uses_system_store(&v).map(|s| s && py.is_none_or(|p| p >= (3, 10))) {
            Some(true) => {
                println!("  pip {v}: uses the system trust store by default (>= 24.2)");
                println!(
                    "  recommendation: pip-system-certs is redundant for pip itself. Do not remove it blindly: it also patches requests/urllib3 for other tools, and removal can break TLS behind a proxy or corporate AV. Test in a copy first."
                );
            }
            Some(false) => {
                println!("  pip {v}: does not use the system trust store by default");
                println!(
                    "  recommendation: leave pip-system-certs alone; removing it may break TLS behind a proxy or corporate AV."
                );
            }
            None => {
                println!(
                    "  recommendation: verify pip uses the system trust store before removing pip-system-certs; removal may break TLS behind a proxy or corporate AV."
                );
            }
        },
        None => println!(
            "  recommendation: pip not detected; removing pip-system-certs may break TLS behind a proxy or corporate AV."
        ),
    }
}

fn parse_importtime(text: &str) -> Vec<ImportTime> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_end().strip_prefix("import time:") else {
            continue;
        };
        let parts: Vec<&str> = rest.split('|').collect();
        if parts.len() < 3 {
            continue;
        }
        let Ok(cum) = parts[1].trim().parse::<u64>() else {
            continue;
        };
        let raw = parts[2];
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        out.push(ImportTime {
            indent: raw.len() - raw.trim_start().len(),
            name: name.to_string(),
            cum,
        });
    }
    out
}

fn heaviest_chain(imports: &[ImportTime]) -> Option<(u64, Vec<String>)> {
    let site = imports.iter().find(|i| i.name == "site").map(|i| i.cum);
    let best = imports
        .iter()
        .filter(|i| i.name != "site")
        .filter(|i| i.indent > 1 || site.is_none())
        .filter(|i| site.map(|s| i.cum <= s).unwrap_or(true))
        .max_by_key(|i| i.cum)?;
    let mut chain = vec!["site".to_string()];
    let parts: Vec<&str> = best.name.split('.').collect();
    for n in 1..=parts.len() {
        chain.push(parts[..n].join("."));
    }
    Some((best.cum, chain))
}

fn site_packages_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(python) = crate::resolve::find_on_path("python") else {
        return out;
    };
    let Some(parent) = python.parent() else {
        return out;
    };
    let bases = [parent, parent.parent().unwrap_or(parent)];
    for base in bases {
        for lib in ["Lib", "lib"] {
            let p = base.join(lib).join("site-packages");
            let key = p.to_string_lossy().to_ascii_lowercase();
            if p.is_dir()
                && !out
                    .iter()
                    .any(|x: &PathBuf| x.to_string_lossy().to_ascii_lowercase() == key)
            {
                out.push(p);
            }
        }
    }
    out
}

fn pth_files(dirs: &[PathBuf]) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("pth"))
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if !text.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("import ") || line.contains("__import__(")
            }) {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            out.push((name, imports_in_pth(&text)));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn imports_in_pth(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("import ") {
            let head = rest.split(';').next().unwrap_or("");
            for part in head.split(',') {
                let name = part.split_whitespace().next().unwrap_or("");
                if valid_module(name) {
                    out.push(name.to_string());
                }
            }
        }
        let mut rest = line;
        while let Some(i) = rest.find("__import__(") {
            rest = rest[i + 11..].trim_start();
            let Some(quote) = rest.chars().next().filter(|c| *c == '\'' || *c == '"') else {
                break;
            };
            let after = &rest[1..];
            let Some(end) = after.find(quote) else {
                break;
            };
            let name = &after[..end];
            if valid_module(name) {
                out.push(name.to_string());
            }
            rest = &after[end + 1..];
        }
    }
    out.sort();
    out.dedup();
    out
}

fn valid_module(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .next()
            .map(|c| c.is_ascii_alphabetic() || c == '_')
            .unwrap_or(false)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// pip's version and the (major, minor) of the Python it runs on.
fn pip_version() -> Option<(String, Option<(u32, u32)>)> {
    let args = vec!["-m".to_string(), "pip".to_string(), "--version".to_string()];
    let cmd = exec::build_command("python", &args).ok()?;
    let out = exec::run_captured(cmd, Some(Duration::from_secs(20))).ok()?;
    if out.code != 0 {
        return None;
    }
    let version = out.stdout.split_whitespace().nth(1)?.to_string();
    let py = out.stdout.rsplit_once("(python ").and_then(|(_, v)| {
        let mut n = v.trim_end_matches([')', '\r', '\n', ' ']).split('.');
        Some((n.next()?.parse().ok()?, n.next()?.parse().ok()?))
    });
    Some((version, py))
}

/// pip >= 24.2 uses the OS certificate store in addition to certifi.
fn pip_uses_system_store(version: &str) -> Option<bool> {
    let mut parts = version.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    Some((major, minor) >= (24, 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_importtime_and_pth_imports() {
        let text = "import time: 100 | 300000 | site\nimport time: 50 | 200000 |   pip.foo\n";
        let imports = parse_importtime(text);
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].name, "site");
        assert_eq!(imports[0].cum, 300_000);
        let (cum, chain) = heaviest_chain(&imports).unwrap();
        assert_eq!(cum, 200_000);
        assert_eq!(chain.last().map(String::as_str), Some("pip.foo"));

        let pth = "import os, sys; __import__('pip_system_certs.bootstrap')";
        assert_eq!(
            imports_in_pth(pth),
            vec!["os", "pip_system_certs.bootstrap", "sys"]
        );
        assert_eq!(pip_uses_system_store("26.1.2"), Some(true));
        assert_eq!(pip_uses_system_store("24.1"), Some(false));
    }

    #[test]
    fn heaviest_chain_ignores_top_level_imports_and_pip_needs_python_310() {
        let imports = parse_importtime("import time: 10 | 900000 | os\nimport time: 10 | 5000 |   json\nimport time: 10 | 6000 | site\n");
        let (cum, chain) = heaviest_chain(&imports).unwrap();
        assert_eq!((cum, chain.last().map(String::as_str)), (5000, Some("json")));
        assert_eq!(pip_uses_system_store("24.2"), Some(true));
    }

    #[test]
    fn stale_dsh_binaries_skips_other_qx_named_tools() {
        let root = std::env::temp_dir().join(format!("qx-doctor-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("dsh").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("qxl-viewer.exe"), "").unwrap();
        std::fs::write(bin.join("qx-1a2b3c4d5e6f.exe"), "").unwrap();
        let p = crate::setup::Paths {
            home: root.clone(),
            dsh_home: root.join("dsh"),
            hermes_home: root.join("hermes"),
            codex_home: root.join("codex"),
            grok_home: root.join("grok"),
            claude_config_dir: None,
            omp_agent_dir: root.join("omp"),
        };
        let stale = stale_dsh_binaries(&p);
        assert_eq!(stale, vec![bin.join("qx-1a2b3c4d5e6f.exe")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_hooks_report_counts_shell_form_hooks_and_names_what_stays() {
        let fake = |w: &str| match w {
            "mytool" | "node" => Ok(PathBuf::from(format!(r"C:\bin\{w}.exe"))),
            _ => Err("program not found"),
        };
        let qx = Path::new(r"C:\qx\qx.exe");
        let text = r#"{"hooks": {"Stop": [{"hooks": [
            {"type": "command", "command": "node \"C:/x/y.cjs\" stop || exit 0"},
            {"type": "command", "command": "mytool run"},
            {"type": "command", "command": "mytool a | tee b"},
            {"type": "command", "command": "mytool $HOME"},
            {"type": "command", "command": "echo hi"},
            {"type": "command", "command": "C:\\bin\\mytool.exe", "args": ["run"]}
        ]}]}}"#;
        let lines = claude_hooks_report(text, qx, &fake);
        assert_eq!(lines[0], "[claude hooks]");
        let body = lines[1..].join("\n");
        assert!(body.contains("5 hook(s) run in shell form"), "{body}");
        assert!(body.contains("2 can skip it"), "{body}");
        assert!(body.contains("qx setup claude --fast-hooks"), "{body}");
        assert!(body.contains("Stop[] mytool a | tee b: pipe"), "{body}");
        assert!(body.contains("Stop[] mytool $HOME: uses $VAR"), "{body}");
        assert!(body.contains("Stop[] echo hi: shell builtin"), "{body}");
        assert!(!body.contains("mytool run"), "{body}");

        // No shell-form hook, or none that can convert: no fix to offer.
        let none = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mytool a | tee b"}]}]}}"#;
        let body = claude_hooks_report(none, qx, &fake).join("\n");
        assert!(body.contains("1 hook(s) run in shell form") && !body.contains("--fast-hooks"), "{body}");
        for quiet in ["{}", r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "mytool", "args": []}]}]}}"#] {
            assert!(claude_hooks_report(quiet, qx, &fake).is_empty(), "{quiet}");
        }
        assert!(claude_hooks_report("{ not json", qx, &fake).is_empty());
    }

    #[test]
    fn claude_hooks_report_warns_while_an_rtk_hook_is_configured() {
        let nothing = |_: &str| Err("program not found");
        let qx = Path::new(r"C:\qx\qx.exe");
        let warn = "rtk hook: qx and rtk both rewrite Bash commands; remove one (rtk init -g --uninstall)";
        let settings = |entry: &str| format!(r#"{{"hooks": {{"PreToolUse": [{{"matcher": "Bash", "hooks": [{entry}]}}]}}}}"#);
        // Exec form: any folder, any case, `.exe` optional. No shell-form hook, so the line stands alone.
        for entry in [
            r#"{"type": "command", "command": "C:/x/rtk.exe", "args": ["hook", "claude"]}"#,
            r#"{"type": "command", "command": "C:\\Tools\\RTK.EXE", "args": ["hook", "claude"]}"#,
            r#"{"type": "command", "command": "rtk", "args": ["hook", "claude"]}"#,
        ] {
            let lines = claude_hooks_report(&settings(entry), qx, &nothing);
            assert_eq!(lines, ["[claude hooks]".to_string(), format!("  {warn}")], "{entry}");
        }
        // Shell form: the command text names the hook, or the older rewrite script.
        for entry in [
            r#"{"type": "command", "command": "rtk hook claude"}"#,
            r#"{"type": "command", "command": "bash ~/.claude/hooks/rtk-rewrite.sh"}"#,
        ] {
            let lines = claude_hooks_report(&settings(entry), qx, &nothing);
            assert_eq!(lines[0], "[claude hooks]", "{entry}");
            assert_eq!(lines.iter().filter(|l| l.contains(warn)).count(), 1, "{entry}: {lines:?}");
        }
        // Another program, another subcommand, or `rtk` only among the arguments: not rtk's hook.
        for entry in [
            r#"{"type": "command", "command": "node", "args": ["rtk", "hook", "claude"]}"#,
            r#"{"type": "command", "command": "C:/x/rtk.exe", "args": ["gain"]}"#,
            r#"{"type": "command", "command": "C:/x/rtk-tools.exe", "args": ["hook", "claude"]}"#,
            r#"{"type": "command", "command": "node \"C:/x/y.cjs\" stop"}"#,
        ] {
            let lines = claude_hooks_report(&settings(entry), qx, &nothing);
            assert!(!lines.iter().any(|l| l.contains("rtk hook:")), "{entry}: {lines:?}");
        }
    }

    #[test]
    fn a_hook_matcher_selects_qx_the_way_claude_code_reads_it() {
        for (matcher, selects) in [
            ("", true),
            ("*", true),
            (".*", true),
            ("mcp__.*", true),
            ("mcp__qx__fs", true),
            ("Bash|mcp__qx__run", true),
            // A plain list is exact names, not a substring regex.
            ("mcp__qx|Read", false),
            ("Bash|mcp__graft__|Read|Grep|Glob", false),
            ("Notebook.*", false),
            // Look-aheads are how a matcher excludes qx; this crate cannot compile them.
            ("^(Bash|mcp__(?!qx__).*)$", false),
            ("^(?!mcp__qx__|Read$|Grep$)", false),
            // A look-ahead that excludes something else, or misses `mcp__`, still selects qx.
            ("^(?!Bash).*$", true),
            ("^(?!Read$|Write$).*$", true),
            ("^(?!qx__).*$", true),
            ("mcp__(?!qx__foo).*$", true),
            ("^(?!Bash(?:foo|mcp__qx__)).*$", true),
            ("^(?:(?!qx__).*|mcp__qx__run)$", true),
            ("^(?!(?!qx__)).*$", true),
            ("(?<!Bash)mcp__qx__run", true),
            ("^(?!.*qx__).*$", false),
        ] {
            assert_eq!(matcher_selects_qx(matcher), selects, "{matcher}");
        }
    }

    #[test]
    fn plugin_and_gemini_hook_reports_flag_sync_shell_and_duplicates() {
        let tmp = std::env::temp_dir().join(format!("qx-doc-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let plugins_dir = tmp.join("plugins");
        let rem_root = plugins_dir.join("cache").join("mkt").join("remember").join("1.0");
        let cm_root = plugins_dir.join("cache").join("mkt").join("context-mode").join("2.0");
        let inline_root = plugins_dir.join("cache").join("mkt").join("inline-plug").join("1.0");
        let disabled_root = plugins_dir.join("cache").join("mkt").join("disabled").join("1.0");
        for d in [
            rem_root.join("hooks"),
            cm_root.join(".claude-plugin"),
            cm_root.join("hooks"),
            inline_root.join(".claude-plugin"),
            disabled_root.join("hooks"),
        ] {
            std::fs::create_dir_all(&d).unwrap();
        }
        // Default hooks/hooks.json + sibling-client manifests that must be ignored.
        std::fs::write(
            rem_root.join("hooks").join("hooks.json"),
            r#"{"hooks":{"PostToolUse":[
                {"matcher":"*","hooks":[{"type":"command","command":"bash slow.sh"}]},
                {"matcher":"*","hooks":[{"type":"command","command":"bash bg.sh","async":true}]},
                {"matcher":"*","hooks":[{"type":"command","command":"C:/node.exe","args":["fast.js"]}]}
            ]}}"#,
        )
        .unwrap();
        std::fs::write(
            rem_root.join("hooks").join("qwen.json"),
            r#"{"hooks":{"PostToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"bash qwen-only.sh"}]}]}}"#,
        )
        .unwrap();
        // Referenced hook file via .claude-plugin/plugin.json (`"hooks": "./hooks/claude-code.json"`).
        std::fs::write(
            cm_root.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"context-mode","hooks":"./hooks/claude-code.json"}"#,
        )
        .unwrap();
        std::fs::write(
            cm_root.join("hooks").join("claude-code.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"node cm-hook.mjs"}]}]}}"#,
        )
        .unwrap();
        std::fs::write(
            cm_root.join("hooks").join("qoder-hooks.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"bash qoder-only.sh"}]}]}}"#,
        )
        .unwrap();
        // Inline hooks object inside .claude-plugin/plugin.json (like caveman).
        std::fs::write(
            inline_root.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"inline-plug","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"bash inline-start.sh"}]}]}}"#,
        )
        .unwrap();
        // Disabled plugin must be skipped when installed_plugins.json + settings.json are present.
        std::fs::write(
            disabled_root.join("hooks").join("hooks.json"),
            r#"{"hooks":{"PostToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"bash disabled.sh"}]}]}}"#,
        )
        .unwrap();
        let installed = serde_json::json!({
            "version": 2,
            "plugins": {
                "remember@mkt": [{"installPath": rem_root.to_string_lossy()}],
                "context-mode@mkt": [{"installPath": cm_root.to_string_lossy()}],
                "inline-plug@mkt": [{"installPath": inline_root.to_string_lossy()}],
                "disabled@mkt": [{"installPath": disabled_root.to_string_lossy()}]
            }
        });
        std::fs::write(plugins_dir.join("installed_plugins.json"), installed.to_string()).unwrap();
        std::fs::write(
            tmp.join("settings.json"),
            r#"{"enabledPlugins":{"remember@mkt":true,"context-mode@mkt":true,"inline-plug@mkt":true,"disabled@mkt":false},
                "hooks":{"PostToolUse":[
                    {"matcher":"mcp__.*","hooks":[{"type":"command","command":"C:/swap.exe","args":["x"]}]},
                    {"matcher":"^(Bash|mcp__(?!qx__).*)$","hooks":[{"type":"command","command":"C:/spared.exe","args":["x"]}]}
                ]}}"#,
        )
        .unwrap();

        let report = claude_plugin_hooks_report(&tmp).join("\n");
        // Every sync tool hook whose matcher takes qx's tools is named, the user's own included;
        // an async one and one whose matcher excludes qx are not.
        assert!(report.contains("[claude hooks on qx]\n  2 synchronous hook(s) run on every qx call"), "{report}");
        assert!(report.contains("remember@mkt/hooks/hooks.json PostToolUse[*]"), "{report}");
        assert!(report.contains("settings.json PostToolUse[mcp__.*]"), "{report}");
        assert!(!report.contains("(?!qx__).*)$]"), "{report}");
        assert!(report.contains("3 synchronous shell-form plugin hook(s)"), "{report}");
        assert!(report.contains("bash slow.sh"), "{report}");
        assert!(report.contains("node cm-hook.mjs"), "{report}");
        assert!(report.contains("bash inline-start.sh"), "{report}");
        assert!(
            !report.contains("bg.sh")
                && !report.contains("fast.js")
                && !report.contains("qwen-only.sh")
                && !report.contains("qoder-only.sh")
                && !report.contains("disabled.sh"),
            "{report}"
        );
        let _ = std::fs::remove_dir_all(&tmp);

        // Exec-form hooks sharing `command` with distinct `args` are NOT duplicates; identical ones are.
        let gemini = r#"{"hooks":{"SessionStart":[
            {"hooks":[{"type":"command","command":"pwsh a.ps1"}]},
            {"hooks":[{"type":"command","command":"pwsh a.ps1"}]},
            {"hooks":[{"type":"command","command":"node","args":["a.js"]}]},
            {"hooks":[{"type":"command","command":"node","args":["b.js"]}]},
            {"hooks":[{"type":"command","command":"node","args":["a.js"]}]}
        ]}}"#;
        let g = gemini_hooks_report(gemini).join("\n");
        assert!(g.contains("SessionStart: 2 duplicate hook entry(s)"), "{g}");
        assert!(
            gemini_hooks_report(
                r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"node","args":["a.js"]},{"command":"node","args":["b.js"]}]}]}}"#
            )
            .is_empty()
        );
    }

    #[test]
    fn opencode_plugins_report_flags_only_ungated_sync_tool_hooks() {
        let root = std::env::temp_dir().join(format!("qx-oc-plug-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (v2, v1) = (root.join("plugins"), root.join("plugin"));
        std::fs::create_dir_all(&v2).unwrap();
        std::fs::create_dir_all(&v1).unwrap();
        // v2 API, spawns on every tool call and rewrites the result: the one that costs qx.
        std::fs::write(
            v2.join("every-call.js"),
            "await ctx.tool.hook(\"execute.after\", (event) => { if (event.status !== \"completed\") return; \
             const raw = execFileSync(node, [\"hook\"]); event.result = { ...event.result, content: raw }; });",
        )
        .unwrap();
        // v1 API, returns early for every tool but bash.
        std::fs::write(
            v2.join("bash-only.js"),
            "\"tool.execute.before\": async (input, output) => { if (input.tool !== \"bash\") return; spawnSync(bin); },",
        )
        .unwrap();
        // Skips both qx tools, or by prefix, or spawns without waiting.
        std::fs::write(
            v2.join("skips-qx.js"),
            "\"tool.execute.after\": async (i) => { if (i.tool === 'qx_run' || i.tool === 'qx_fs') return; execSync('x'); }",
        )
        .unwrap();
        std::fs::write(v2.join("skips-prefix.js"), "\"tool.execute.after\": async (i) => { if (i.tool.startsWith(\"qx_\")) return; execSync('x'); }").unwrap();
        // Runs on qx calls only, or skips qx_run but still hooks qx_fs: both cost qx.
        std::fs::write(v2.join("qx-only.js"), "\"tool.execute.before\": async (i) => { if (i.tool !== \"qx_run\") return; execSync('x'); }").unwrap();
        std::fs::write(v2.join("half-skip.js"), "\"tool.execute.after\": async (i) => { if (i.tool === 'qx_run') return; execSync('x'); }").unwrap();
        // A negated skip runs on qx only; a chain that keeps qx_run costs it too.
        std::fs::write(v1.join("negated.ts"), "\"tool.execute.after\": async (i) => { if (!i.tool.startsWith(\"qx_\")) return; execSync('x'); }").unwrap();
        std::fs::write(v1.join("chain.ts"), "\"tool.execute.after\": async (i) => { if (i.tool !== \"qx_run\" && i.tool !== \"bash\") return; execSync('x'); }").unwrap();
        // `!force` can be false on a qx call, so this hook may run there; `|| !on` returns for qx whatever `on` is.
        std::fs::write(v1.join("force-gate.ts"), "\"tool.execute.after\": async (i) => { if (i.tool !== \"bash\" && !force) return; execSync('x'); }").unwrap();
        std::fs::write(v1.join("or-gate.ts"), "\"tool.execute.after\": async (i) => { if ((i.tool !== \"bash\") || !on) { return; } execSync('x'); }").unwrap();
        std::fs::write(v1.join("async.ts"), "\"tool.execute.before\": async (input) => { Bun.spawn([\"osascript\"]); }").unwrap();
        std::fs::write(v1.join("v1-sync.ts"), "\"tool.execute.before\": async () => { execFileSync('git'); }").unwrap();
        let report = opencode_plugins_report(&[v2.clone(), v1.clone(), root.join("missing")]).join("\n");
        let _ = std::fs::remove_dir_all(&root);
        assert!(report.contains("7 plugin(s)"), "{report}");
        assert!(report.contains("negated.ts") && report.contains("chain.ts") && report.contains("force-gate.ts"), "{report}");
        assert!(report.contains("every-call.js (can rewrite qx's reply)"), "{report}");
        assert!(report.contains("v1-sync.ts") && !report.contains("v1-sync.ts (can"), "{report}");
        assert!(report.contains("qx-only.js") && report.contains("half-skip.js"), "{report}");
        for quiet in ["bash-only.js", "skips-qx.js", "skips-prefix.js", "or-gate.ts", "async.ts"] {
            assert!(!report.contains(quiet), "{quiet} flagged: {report}");
        }
        assert!(opencode_plugins_report(&[root.join("missing")]).is_empty());
    }
}
