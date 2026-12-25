//! Ultra-fast `npm run/test/start`: read package.json, run the script directly.
//!
//! npm's CLI costs ~100 ms before the script even starts. This path skips it and
//! reproduces the parts scripts actually depend on: package root, local bins on
//! PATH, lifecycle env, pre/post hooks and `--` args. Anything unusual returns
//! `None` and the real npm handles it. Known drift: the resolved `npm_config_*`
//! values (cache, prefix, registry...) and COLOR are not exported.

use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One lifecycle script: npm runs `pre<name>`, `<name>`, `post<name>` in turn,
/// each with its own `npm_lifecycle_*` env.
pub struct Step {
    pub event: String,
    pub script: String,
    pub command: String,
}

pub struct Fast {
    pub steps: Vec<Step>,
    pub cwd: PathBuf,
    pub path: OsString,
    pub env: Vec<(&'static str, String)>,
}

pub struct Npx {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub path: OsString,
}

pub fn is_npm(program: &str) -> bool {
    let name = basename(program);
    name.eq_ignore_ascii_case("npm")
        || name.eq_ignore_ascii_case("npm.cmd")
        || name.eq_ignore_ascii_case("npm.exe")
}

pub fn is_npx(program: &str) -> bool {
    let name = basename(program);
    name.eq_ignore_ascii_case("npx")
        || name.eq_ignore_ascii_case("npx.cmd")
        || name.eq_ignore_ascii_case("npx.exe")
}

pub fn is_pnpm(program: &str) -> bool {
    let name = basename(program);
    name.eq_ignore_ascii_case("pnpm")
        || name.eq_ignore_ascii_case("pnpm.cmd")
        || name.eq_ignore_ascii_case("pnpm.exe")
}

fn basename(program: &str) -> &str {
    program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(program)
}

pub fn commands(f: &Fast) -> Result<Vec<Command>, String> {
    f.steps
        .iter()
        .map(|s| match direct_step(f, s) {
            Some(c) => Ok(c),
            None => {
                // Anything a plain exec cannot reproduce keeps npm's own shell.
                let mut c = crate::exec::build_shell(&s.command, "cmd")?;
                decorate(&mut c, f, s);
                Ok(c)
            }
        })
        .collect()
}

/// Names `cmd.exe` answers itself. A script naming one of these can never be exec'd.
pub(crate) const CMD_INTERNALS: &[&str] = &[
    "assoc", "break", "call", "cd", "chcp", "chdir", "cls", "color", "copy", "date", "del", "dir",
    "echo", "endlocal", "erase", "exit", "for", "ftype", "goto", "if", "md", "mkdir", "mklink",
    "move", "path", "pause", "popd", "prompt", "pushd", "rd", "rem", "ren", "rename", "rmdir",
    "set", "setlocal", "shift", "start", "time", "title", "type", "ver", "verify", "vol",
];

/// The `node_modules\.bin` dirs from `root` upward, nearest first. Like npm, whether or not they
/// exist yet: a `pretest` that runs `npm ci` creates the one `test` needs.
pub(crate) fn local_bins(root: &Path) -> Vec<PathBuf> {
    root.ancestors().map(|p| p.join("node_modules").join(".bin")).collect()
}

/// A plain script (no shell syntax, no cmd internal) whose program is a real executable:
/// `cmd.exe` would only add a process.
fn direct_step(f: &Fast, s: &Step) -> Option<Command> {
    let (program, args) = crate::exec::split_simple(&s.command)?;
    if CMD_INTERNALS.iter().any(|n| n.eq_ignore_ascii_case(&program)) {
        return None;
    }
    let target = crate::resolve::resolve_in(&program, &local_bins(&f.cwd), Some(&f.cwd));
    if !matches!(target, crate::resolve::Target::Direct { .. }) {
        return None;
    }
    let mut c = crate::exec::command_for(&program, target, &args, &[], false).ok()?;
    decorate(&mut c, f, s);
    Some(c)
}

/// Everything a script expects from npm, applied the same way to both kinds of command.
fn decorate(c: &mut Command, f: &Fast, s: &Step) {
    c.current_dir(&f.cwd);
    // `command_for` may already have put Git's usr\bin on PATH for a coreutils target; keep it
    // behind the local bins instead of overwriting it.
    let own = c
        .get_envs()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .and_then(|(_, v)| v)
        .map(|v| std::env::split_paths(v).collect::<Vec<_>>());
    let path = match own {
        Some(own) => {
            let mut dirs = local_bins(&f.cwd);
            for d in own {
                let k = d.to_string_lossy().to_ascii_lowercase();
                if !dirs.iter().any(|x| x.to_string_lossy().to_ascii_lowercase() == k) {
                    dirs.push(d);
                }
            }
            std::env::join_paths(dirs).unwrap_or_else(|_| f.path.clone())
        }
        None => f.path.clone(),
    };
    c.env("PATH", path);
    for (k, v) in &f.env {
        c.env(k, v);
    }
    c.env("npm_lifecycle_event", &s.event);
    c.env("npm_lifecycle_script", &s.script);
    crate::exec::apply_child_defaults(c, true);
    crate::exec::apply_node_cache(c);
}

/// Commands to run in order (stop at the first failure) for `npm run/test/start`
/// or a local-bin `npx`; None means "let the real tool handle it".
pub fn direct(program: &str, args: &[String], cwd: Option<&Path>) -> Option<Vec<Command>> {
    if is_npm(program) {
        return commands(&fast(args, cwd)?).ok();
    }
    if is_pnpm(program) {
        return pnpm_direct(args, cwd);
    }
    if !is_npx(program) {
        return None;
    }
    let Some(n) = fast_npx(args, cwd) else {
        return crate::npx_cache::command(program, args, cwd).map(|c| vec![c]);
    };
    let mut c = crate::exec::build_command(&n.program.to_string_lossy(), &n.args).ok()?;
    c.current_dir(&n.cwd);
    c.env("PATH", &n.path);
    crate::exec::apply_node_cache(&mut c);
    Some(vec![c])
}

/// `npx <local-bin>`: run the local package bin directly instead of paying for
/// npx's CLI and a second process. Anything that might download falls back.
pub fn fast_npx(args: &[String], cwd: Option<&Path>) -> Option<Npx> {
    if std::env::var("QX_NPM_FAST").ok().as_deref() == Some("off") {
        return None;
    }
    let mut i = 0usize;
    let no_install = args.get(i).map(String::as_str) == Some("--no-install");
    if no_install {
        i += 1;
    }
    let name = args.get(i)?;
    if name.starts_with('-') || name.contains('@') || !is_bare_name(name) {
        return None;
    }
    let start = start_dir(cwd)?;
    if !start.is_dir() {
        return None;
    }
    if !no_install && !declared_dependency(&start, name) {
        // npx may download a package with this name; let it own that decision.
        return None;
    }
    let program = find_bin(&start, name)?;
    Some(Npx {
        program,
        args: args[i + 1..].to_vec(),
        cwd: start.clone(),
        path: bin_path(&start),
    })
}

/// One plain file name: `Path::join` would let anything else (`C:\x`, `..\x`) leave `.bin`.
pub(crate) fn is_bare_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) && !name.contains(['\\', '/', ':'])
}

/// The directory scripts run from, made absolute once: a relative `--cwd` would otherwise
/// leak into PATH, `INIT_CWD` and the child's working directory.
pub(crate) fn start_dir(cwd: Option<&Path>) -> Option<PathBuf> {
    let dir = match cwd {
        Some(c) => c.to_path_buf(),
        None => std::env::current_dir().ok()?,
    };
    std::path::absolute(dir).ok()
}

fn declared_dependency(start: &Path, bin: &str) -> bool {
    let alias = match bin {
        "tsc" | "tsserver" => "typescript",
        other => other,
    };
    let Some((_, pkg)) = find_package(start) else {
        return false;
    };
    ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"]
        .iter()
        .any(|k| {
            pkg.get(k)
                .and_then(Value::as_object)
                .map(|d| d.contains_key(alias))
                .unwrap_or(false)
        })
}

fn find_bin(start: &Path, name: &str) -> Option<PathBuf> {
    start.ancestors().find_map(|dir| bin_in(&dir.join("node_modules").join(".bin"), name))
}

pub(crate) fn bin_in(bin: &Path, name: &str) -> Option<PathBuf> {
    [".cmd", ".exe", ".bat", ".ps1", ""].iter().map(|ext| bin.join(format!("{name}{ext}"))).find(|p| p.is_file())
}

/// `pnpm [-C <dir> | --dir <dir> | --dir=<dir>] run|test|start|exec ...`. `-C` names the project
/// itself, so its folder must hold the package.json; pnpm would not look above it.
fn pnpm_direct(args: &[String], cwd: Option<&Path>) -> Option<Vec<Command>> {
    let (dir, rest) = match args {
        [flag, dir, rest @ ..] if flag == "-C" || flag == "--dir" => (Some(dir.as_str()), rest),
        [flag, rest @ ..] if flag.starts_with("--dir=") => (Some(&flag["--dir=".len()..]), rest),
        _ => (None, args),
    };
    let here = start_dir(cwd)?;
    let start = match dir {
        Some(dir) => {
            let dir = start_dir(Some(&here.join(dir)))?;
            if !dir.join("package.json").is_file() {
                return None;
            }
            dir
        }
        None => here.clone(),
    };
    match rest.split_first() {
        Some((exec, rest)) if exec == "exec" => pnpm_exec(rest, &start).map(|c| vec![c]),
        // A script still learns where pnpm was started (`INIT_CWD`), not the `-C` folder.
        _ => commands(&fast_pnpm_from(rest, &start, &here)?).ok(),
    }
}

/// `pnpm exec <bin> [args]`: the package's own bin, run in the package root with what pnpm exports
/// to it, without pnpm's start-up. A bin pnpm would look up on PATH instead stays with pnpm.
fn pnpm_exec(args: &[String], start: &Path) -> Option<Command> {
    if env_overrides(true) {
        return None;
    }
    let (name, rest) = args.split_first()?;
    if name.starts_with('-') || !is_bare_name(name) {
        return None;
    }
    let (root, pkg) = pnpm_project(start)?;
    // Below the root, pnpm 10.32 and later run exec right there and earlier 10.x in the root.
    if root != start {
        return None;
    }
    let version = pnpm_version(&pkg)?;
    if pkg.get("workspaces").is_some() || pnpm_owns(&root, &pkg) {
        return None;
    }
    let bin = root.join("node_modules").join(".bin");
    let program = bin_in(&bin, name)?;
    let mut c = crate::exec::build_command(&program.to_string_lossy(), rest).ok()?;
    c.current_dir(&root);
    let path = std::iter::once(bin.clone()).chain(crate::resolve::path_dirs().iter().filter(|d| **d != bin).cloned());
    if let Ok(path) = std::env::join_paths(path) {
        c.env("PATH", path);
    }
    if let Some(name) = pkg.get("name").and_then(Value::as_str) {
        c.env("PNPM_PACKAGE_NAME", name);
    }
    c.env("npm_command", "exec");
    // pnpm 10 brought verify-deps-before-run, and hands it on switched off.
    if major(&version).is_some_and(|m| m >= 10) {
        c.env("npm_config_verify_deps_before_run", "false");
        c.env("pnpm_config_verify_deps_before_run", "false");
    }
    c.env("NoDefaultCurrentDirectoryInExePath", "1");
    // pnpm reports the Node it bundles, which qx cannot know: marked unknown the way pnpm marks npm.
    c.env("npm_config_user_agent", format!("pnpm/{version} npm/? node/? win32 x64"));
    crate::exec::apply_child_defaults(&mut c, true);
    crate::exec::apply_node_cache(&mut c);
    Some(c)
}

/// The project pnpm runs in, found the way pnpm's `findPrefix` finds it: the folder just out of a
/// `node_modules` it was started in, or else the first folder up from `start`, short of a drive
/// root, holding node_modules, a manifest or a workspace file. qx goes on only when that folder
/// has package.json.
fn pnpm_project(start: &Path) -> Option<(PathBuf, Value)> {
    const MARKERS: [&str; 5] = ["node_modules", "package.json", "package.json5", "package.yaml", "pnpm-workspace.yaml"];
    let mut dir = start;
    while dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("node_modules")) {
        dir = dir.parent()?;
    }
    let prefix = if dir == start {
        dir.ancestors().take_while(|d| d.parent().is_some()).find(|d| MARKERS.iter().any(|m| d.join(m).exists()))?
    } else {
        dir
    };
    find_package(prefix).filter(|(root, _)| root == prefix)
}

/// A project setting only pnpm acts on: a workspace around it, a Node version pnpm would fetch
/// (`pnpm.executionEnv`), Yarn Plug'n'Play (pnpm loads `.pnp.cjs` into Node), or an `.npmrc` or
/// pnpm global config key qx does not reproduce.
fn pnpm_owns(root: &Path, pkg: &Value) -> bool {
    pnpm_workspace(root)
        || workspace_member(root)
        || pkg.get("pnpm").and_then(|p| p.get("executionEnv")).is_some()
        // pnpm 12 picks its own version from here too, under rules of its own.
        || pkg.get("devEngines").and_then(|d| d.get("packageManager")).is_some()
        || root.join(".pnp.cjs").is_file()
        || npmrc_overrides(root, true)
        || pnpm_global_overrides()
}

/// pnpm's global config sets a key pnpm acts on in a run: `rc` for pnpm 10, `config.yaml` for
/// pnpm 11 and later, which is the pnpm on PATH that decides whether to switch to a project's
/// pinned version.
fn pnpm_global_overrides() -> bool {
    pnpm_config_dir(|k| std::env::var_os(k)).is_some_and(|d| rc_overrides(&[d.join("rc"), d.join("config.yaml")], true))
}

/// pnpm's global config folder on Windows, found the way pnpm's `getConfigDir` finds it.
fn pnpm_config_dir(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let var = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("XDG_CONFIG_HOME")
        .map(|d| d.join("pnpm"))
        .or_else(|| var("LOCALAPPDATA").map(|d| d.join("pnpm").join("config")))
        .or_else(|| crate::resolve::home_dir().map(|h| h.join(".config").join("pnpm")))
}

/// Config keys that change what both `npm run` and `pnpm run` do, as an rc file spells them. They
/// also arrive from the environment as `npm_config_<key>` with `_` for `-`.
const RUN_KEYS: [&str; 6] = ["script-shell", "node-options", "ignore-scripts", "workspace", "workspaces", "include-workspace-root"];

/// Keys only pnpm acts on, which npm ignores; pnpm also reads them as `pnpm_config_<key>`.
const PNPM_KEYS: [&str; 7] = [
    "shell",
    "shell-emulator",
    "enable-pre-post-scripts",
    // pnpm checks node_modules against the lockfile before a run when this is on, and may install.
    "verify-deps-before-run",
    "use-node-version",
    // Whether the pnpm on PATH switches to the version a project pins.
    "manage-package-manager-versions",
    "pm-on-fail",
];

pub(crate) fn run_keys(pnpm: bool) -> impl Iterator<Item = &'static str> {
    let only: &[&'static str] = if pnpm { &PNPM_KEYS } else { &[] };
    RUN_KEYS.iter().chain(only).copied()
}

/// Where npm itself is configured from; only the environment carries these.
const ENV_ONLY: [&str; 3] = ["npm_config_prefix", "npm_config_userconfig", "npm_config_globalconfig"];

/// Every environment variable `env_overrides` reads for npm, or for pnpm.
fn override_vars(pnpm: bool) -> impl Iterator<Item = String> {
    let prefixes: &'static [&'static str] = if pnpm { &["npm_config_", "pnpm_config_"] } else { &["npm_config_"] };
    run_keys(pnpm)
        .flat_map(move |k| {
            let k = k.replace('-', "_");
            prefixes.iter().map(move |p| format!("{p}{k}"))
        })
        .chain(ENV_ONLY.iter().map(|k| k.to_string()))
        .chain(["QX_NPM_FAST".to_string()])
}

pub(crate) fn env_overrides(pnpm: bool) -> bool {
    env_overrides_in(pnpm, |k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()))
}

/// A setting that reaches npm or pnpm through the environment and changes what a run does; and
/// `QX_NPM_FAST=off`. pnpm hands what it runs `verify-deps-before-run` as `false`, so for that key
/// only a value that turns it on counts.
fn env_overrides_in(pnpm: bool, var: impl Fn(&str) -> Option<String>) -> bool {
    override_vars(pnpm).any(|k| match var(&k) {
        Some(v) if k == "QX_NPM_FAST" => v == "off",
        Some(v) if k.ends_with("_verify_deps_before_run") => !v.is_empty() && !v.eq_ignore_ascii_case("false"),
        v => v.is_some(),
    })
}

/// Which package manager's `run` semantics `fast_with` is reproducing.
enum Pm {
    Npm,
    /// The version pinned by `packageManager`, which is what pnpm itself would use.
    Pnpm { version: String },
}

pub fn fast(args: &[String], cwd: Option<&Path>) -> Option<Fast> {
    let start = start_dir(cwd)?;
    fast_with(Pm::Npm, args, &start, &start)
}

/// `start`: where pnpm looks for the project; `init`: where pnpm was started (`INIT_CWD`).
fn fast_pnpm_from(args: &[String], start: &Path, init: &Path) -> Option<Fast> {
    // Without a pinned version pnpm's own resolution decides; keep it.
    let version = pnpm_version(&pnpm_project(start)?.1)?;
    fast_with(Pm::Pnpm { version }, args, start, init)
}

fn fast_with(pm: Pm, args: &[String], start: &Path, init: &Path) -> Option<Fast> {
    let pnpm = matches!(pm, Pm::Pnpm { .. });
    if env_overrides(pnpm) {
        return None;
    }
    let (name, extra, kind) = parse(args)?;
    if !start.is_dir() {
        return None;
    }
    let (root, pkg) = match pm {
        Pm::Npm => find_package(start)?,
        Pm::Pnpm { .. } => pnpm_project(start)?,
    };
    // `config` reaches scripts as npm_package_config_*, which qx does not export; and a workspace
    // member runs under the root's .npmrc and workspace rules. Both belong to the real tool.
    if pkg.get("config").and_then(Value::as_object).is_some_and(|m| !m.is_empty()) || workspace_member(&root) {
        return None;
    }

    match &pm {
        Pm::Npm => {
            if pkg.get("workspaces").is_some() {
                return None;
            }
            if let Some(declared) = pkg.get("packageManager").and_then(Value::as_str) {
                if !declared.starts_with("npm@") {
                    return None;
                }
            }
        }
        Pm::Pnpm { .. } => {
            // A workspace root runs its scripts through pnpm's own graph.
            if pkg.get("workspaces").is_some() || pnpm_owns(&root, &pkg) {
                return None;
            }
        }
    }

    let scripts = pkg.get("scripts")?.as_object()?;
    if matches!(pm, Pm::Pnpm { .. })
        && (scripts.contains_key(&format!("pre{name}")) || scripts.contains_key(&format!("post{name}")))
    {
        // `enable-pre-post-scripts` is off by default in pnpm; reproducing its defaults
        // without them is the only case we can promise.
        return None;
    }
    if npmrc_overrides(&root, pnpm) {
        return None;
    }
    // npm runs pre<name>, <name>, post<name>; only <name> gets the `--` args.
    let mut steps = Vec::new();
    for event in [format!("pre{name}"), name.clone(), format!("post{name}")] {
        let script = match scripts.get(&event) {
            Some(v) => v.as_str()?.trim(),
            None if event == name => return None,
            None => continue,
        };
        // `npm_*` variables, and node-gyp (npm puts its bundled copy on the script PATH), are npm's.
        if script.is_empty() || script.to_ascii_lowercase().contains("npm_") || script.contains("node-gyp") {
            return None;
        }
        let mut command = script.to_string();
        if event == name {
            for a in &extra {
                command.push(' ');
                command.push_str(a);
            }
        }
        steps.push(Step {
            event,
            script: script.to_string(),
            command,
        });
    }

    let mut env = match &pm {
        Pm::Npm => vec![
            ("npm_command", kind),
            ("INIT_CWD", init.to_string_lossy().into_owned()),
            (
                "npm_config_local_prefix",
                root.to_string_lossy().into_owned(),
            ),
            (
                "npm_package_json",
                root.join("package.json").to_string_lossy().into_owned(),
            ),
        ],
        Pm::Pnpm { version } => {
            let mut env = vec![
                ("INIT_CWD", init.to_string_lossy().into_owned()),
                (
                    "npm_package_json",
                    root.join("package.json").to_string_lossy().into_owned(),
                ),
                // pnpm-only: the directory a script resolves relative files from.
                ("PNPM_SCRIPT_SRC_DIR", root.to_string_lossy().into_owned()),
            ];
            env.extend(pnpm_identity(version));
            env
        }
    };
    if let Some(n) = pkg.get("name").and_then(Value::as_str) {
        env.push(("npm_package_name", n.to_string()));
    }
    if let Some(v) = pkg.get("version").and_then(Value::as_str) {
        env.push(("npm_package_version", v.to_string()));
    }
    if matches!(pm, Pm::Npm) {
        env.extend(identity());
    }
    Some(Fast {
        steps,
        cwd: root.clone(),
        path: bin_path(&root),
        env,
    })
}

/// The pinned pnpm, when it is one whose run and exec qx reproduces. pnpm 11 and later check
/// node_modules against the lockfile before every run and install what is missing.
fn pnpm_version(pkg: &Value) -> Option<String> {
    let declared = pkg.get("packageManager")?.as_str()?;
    let version = declared.strip_prefix("pnpm@")?.split('+').next()?.trim();
    (major(version)? <= 10).then(|| version.to_string())
}

fn major(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// `pnpm-workspace.yaml` anywhere above the project means pnpm owns the run.
fn pnpm_workspace(root: &Path) -> bool {
    let mut cur = Some(root);
    while let Some(p) = cur {
        if p.join("pnpm-workspace.yaml").is_file() || p.join("pnpm-workspace.yml").is_file() {
            return true;
        }
        cur = p.parent();
    }
    false
}

/// The env pnpm exports that tools sniff. Same rule as npm's: omitted when unknown.
fn pnpm_identity(version: &str) -> Vec<(&'static str, String)> {
    use crate::resolve::Target;
    let Target::Direct { exe, prefix } = crate::resolve::resolve("pnpm", None) else {
        return Vec::new();
    };
    let node = exe.to_string_lossy().into_owned();
    let mut env = vec![("npm_node_execpath", node.clone()), ("NODE", node)];
    if let Some(cli) = prefix.first() {
        env.push(("npm_execpath", cli.clone()));
    }
    if let Some(node_version) = node_version(&exe) {
        env.push((
            "npm_config_user_agent",
            format!("pnpm/{version} npm/? node/{node_version} win32 x64"),
        ));
    }
    env
}

/// The npm a call would start: the node that runs it, its `npm-cli.js`, its package folder and
/// its version.
pub(crate) struct NpmCli {
    pub node: PathBuf,
    pub cli: PathBuf,
    pub dir: PathBuf,
    pub version: Option<String>,
}

pub(crate) fn npm_cli() -> Option<NpmCli> {
    use crate::resolve::Target;
    let Target::Direct { exe, prefix } = crate::resolve::resolve("npm", None) else {
        return None;
    };
    let cli = PathBuf::from(prefix.first()?);
    let dir = cli.parent()?.parent()?.to_path_buf();
    let version = std::fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|p| p.get("version")?.as_str().map(str::to_string));
    Some(NpmCli { node: exe, cli, dir, version })
}

/// Env real npm exports that tools sniff to detect the package manager
/// (`npm_config_user_agent`) or to re-invoke npm/node. Omitted when npm or node
/// cannot be located, never guessed.
fn identity() -> Vec<(&'static str, String)> {
    npm_cli().map(|cli| identity_of(&cli)).unwrap_or_default()
}

pub(crate) fn identity_of(npm: &NpmCli) -> Vec<(&'static str, String)> {
    let NpmCli { node: exe, cli, version, .. } = npm;
    let node = exe.to_string_lossy().into_owned();
    let mut env = vec![
        ("npm_execpath", cli.to_string_lossy().into_owned()),
        ("npm_node_execpath", node.clone()),
        ("NODE", node),
    ];
    if let (Some(npm), Some(node)) = (version, node_version(exe)) {
        env.push((
            "npm_config_user_agent",
            format!("npm/{npm} node/{node} win32 x64 workspaces/false"),
        ));
    }
    env
}

/// `node -v` costs ~50 ms, so keep the answer keyed by node.exe's identity.
fn node_version(node: &Path) -> Option<String> {
    let meta = std::fs::metadata(node).ok()?;
    let secs = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let stamp = format!("{}|{}|{secs}", node.display(), meta.len());
    let file = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("qx")
        .join("node-version");
    if let Some((s, v)) = std::fs::read_to_string(&file)
        .ok()
        .as_deref()
        .and_then(|t| t.trim().split_once('\n'))
    {
        if s == stamp {
            return Some(v.to_string());
        }
    }
    let mut c = Command::new(node);
    c.arg("-v");
    crate::exec::prepare(&mut c);
    let out = c.output().ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || !v.starts_with('v') {
        return None;
    }
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = std::fs::write(&file, format!("{stamp}\n{v}"));
    Some(v)
}

fn parse(args: &[String]) -> Option<(String, Vec<String>, String)> {
    // `kind` is exported as npm_command; npm reports the `run-script` alias as `run`.
    let (name, rest, kind) = match args {
        [cmd, name, rest @ ..] if cmd == "run" || cmd == "run-script" => {
            (name.clone(), rest, "run".to_string())
        }
        [cmd, rest @ ..] if cmd == "test" || cmd == "start" => (cmd.clone(), rest, cmd.clone()),
        _ => return None,
    };
    if name.is_empty() || name.starts_with('-') || name == "env" {
        return None;
    }
    let mut extra = Vec::new();
    if !rest.is_empty() {
        if rest[0] != "--" {
            return None;
        }
        for a in &rest[1..] {
            if !safe_arg(a) {
                return None;
            }
            extra.push(a.clone());
        }
    }
    Some((name, extra, kind))
}

fn safe_arg(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || "-_.:/=@+,~\\".contains(c)
        })
}

fn find_package(start: &Path) -> Option<(PathBuf, Value)> {
    let mut dir = start.to_path_buf();
    loop {
        let file = dir.join("package.json");
        if file.is_file() {
            let text = std::fs::read_to_string(&file).ok()?;
            if text.len() > 2 * 1024 * 1024 {
                return None;
            }
            let text = text.trim_start_matches('\u{feff}');
            let pkg: Value = serde_json::from_str(text).ok()?;
            return Some((dir, pkg));
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// A package.json above `root` that declares `workspaces`: `root` is a member of that workspace.
pub(crate) fn workspace_member(root: &Path) -> bool {
    root.ancestors().skip(1).any(|dir| {
        let file = dir.join("package.json");
        file.is_file()
            && std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
                .is_some_and(|p| p.get("workspaces").is_some())
    })
}

fn npmrc_overrides(root: &Path, pnpm: bool) -> bool {
    let mut files = vec![root.join(".npmrc")];
    if let Some(home) = crate::resolve::home_dir() {
        files.push(home.join(".npmrc"));
    }
    rc_overrides(&files, pnpm)
}

/// An ini-style rc file, or pnpm's `config.yaml`, sets a key npm, or pnpm, acts on in a run.
fn rc_overrides(files: &[PathBuf], pnpm: bool) -> bool {
    rc_sets(files, run_keys(pnpm))
}

/// An ini-style rc file, or pnpm's `config.yaml`, sets one of `keys`. Keys compare without case
/// or dashes, so the yaml's `pmOnFail:` is the rc file's `pm-on-fail=`.
pub(crate) fn rc_sets<'a>(files: &[PathBuf], keys: impl Iterator<Item = &'a str>) -> bool {
    // `key[]=` appends to a list setting.
    let bare = |k: &str| k.trim().trim_end_matches("[]").to_ascii_lowercase().replace('-', "");
    let keys: Vec<String> = keys.map(bare).collect();
    for f in files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
                continue;
            }
            if keys.contains(&bare(l.split(['=', ':']).next().unwrap_or(""))) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn bin_path(root: &Path) -> OsString {
    let mut dirs: Vec<PathBuf> = local_bins(root);
    for p in crate::resolve::path_dirs() {
        let lower = p.to_string_lossy().to_ascii_lowercase();
        if !dirs
            .iter()
            .any(|d| d.to_string_lossy().to_ascii_lowercase() == lower)
        {
            dirs.push(p.clone());
        }
    }
    std::env::join_paths(&dirs).unwrap_or_else(|_| {
        OsString::from(
            dirs.iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join(";"),
        )
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// CI images (and some developers) export `npm_config_prefix` and friends, which makes `fast`
    /// decline on purpose. The tests below assert the fast path itself, so they run without them.
    /// Only ever removes, so parallel tests cannot disagree about it.
    pub(crate) fn plain_npm_env() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            for k in override_vars(true) {
                std::env::remove_var(k);
            }
        });
    }

    #[test]
    fn parses_run_and_args() {
        let (n, a, k) = parse(&[
            "run".into(),
            "build".into(),
            "--".into(),
            "--watch".into(),
        ])
        .unwrap();
        assert_eq!(n, "build");
        assert_eq!(a, vec!["--watch"]);
        assert_eq!(k, "run");
        assert_eq!(parse(&["test".into()]).unwrap().2, "test");
    }

    #[test]
    fn pre_and_post_run_around_the_script() {
        plain_npm_env();
        let d = std::env::temp_dir().join(format!("qx-npmchain-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"prebuild":"echo pre","build":"echo main","postbuild":"echo post","solo":"echo solo","prebad":"echo x","bad":"echo npm_foo"}}"#,
        )
        .unwrap();
        let f = fast(&["run".into(), "build".into(), "--".into(), "--x".into()], Some(&d)).unwrap();
        let got: Vec<_> = f.steps.iter().map(|s| (s.event.as_str(), s.command.as_str())).collect();
        assert_eq!(
            got,
            [("prebuild", "echo pre"), ("build", "echo main --x"), ("postbuild", "echo post")]
        );
        assert_eq!(fast(&["run".into(), "solo".into()], Some(&d)).unwrap().steps.len(), 1);
        // A script that reads npm_* env falls back, and so does a missing main script.
        assert!(fast(&["run".into(), "bad".into()], Some(&d)).is_none());
        assert!(fast(&["run".into(), "pre".into()], Some(&d)).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rejects_flags_and_unsafe_args() {
        assert!(parse(&["run".into(), "build".into(), "--silent".into()]).is_none());
        assert!(parse(&["run".into(), "build".into(), "--".into(), "a b".into()]).is_none());
        assert!(parse(&["run".into()]).is_none());
        assert!(parse(&["run".into(), "env".into()]).is_none());
    }

    #[test]
    fn npx_runs_a_local_bin_only() {
        let d = std::env::temp_dir().join(format!("qx-npx-{}", std::process::id()));
        let bin = d.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tool.cmd"), "@echo off\n").unwrap();
        std::fs::write(d.join("package.json"), r#"{"devDependencies":{"tool":"1"}}"#).unwrap();
        let args = vec!["--no-install".to_string(), "tool".to_string(), "-v".to_string()];
        let n = fast_npx(&args, Some(&d)).unwrap();
        assert!(n.program.ends_with("tool.cmd"));
        assert_eq!(n.args, vec!["-v"]);
        assert!(fast_npx(&["tool".to_string()], Some(&d)).is_some());
        assert!(fast_npx(&["other".to_string()], Some(&d)).is_none());
        assert!(fast_npx(&["tool@latest".to_string()], Some(&d)).is_none());
        assert!(fast_npx(&["-y".to_string(), "tool".to_string()], Some(&d)).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The `.cmd` npm itself writes for a package bin: a stock shim that only forwards to
    /// node, which is what makes it safe to unwrap.
    pub(crate) const STOCK_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\..\\tool\\cli.js\" %*\r\n";

    #[test]
    fn a_plain_script_runs_its_local_bin_without_cmd() {
        plain_npm_env();
        if crate::resolve::find_on_path("node").is_none() {
            println!("skip: node is not on PATH");
            return;
        }
        let root = std::env::temp_dir().join(format!("qx-npmplain-{}", std::process::id()));
        let bin = root.join("node_modules").join(".bin");
        std::fs::create_dir_all(root.join("node_modules").join("tool")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(root.join("package.json"), r#"{"scripts":{"build":"tool --flag"}}"#).unwrap();
        std::fs::write(bin.join("tool.cmd"), STOCK_SHIM).unwrap();
        std::fs::write(root.join("node_modules").join("tool").join("cli.js"), "").unwrap();

        let f = fast(&["run".into(), "build".into()], Some(&root)).unwrap();
        let c = &commands(&f).unwrap()[0];
        assert_eq!(
            Path::new(c.get_program()).file_name().unwrap().to_string_lossy(),
            "node.exe"
        );
        let args: Vec<String> = c
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a.ends_with("cli.js")), "{args:?}");
        assert!(args.iter().any(|a| a == "--flag"), "{args:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shell_syntax_cmd_internals_and_logic_shims_keep_cmd() {
        plain_npm_env();
        let root = std::env::temp_dir().join(format!("qx-npmkeep-{}", std::process::id()));
        let bin = root.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"a":"tool && tool","b":"echo hi","c":"no-such-tool-zz x","d":"logic"}}"#,
        )
        .unwrap();
        std::fs::write(bin.join("tool.cmd"), STOCK_SHIM).unwrap();
        // A shim that does real work cannot be unwrapped into `node`.
        std::fs::write(bin.join("logic.cmd"), "@echo off\r\nset FOO=1\r\nnode \"%dp0%\\..\\tool\\cli.js\" %*\r\n").unwrap();
        for script in ["a", "b", "c", "d"] {
            let f = fast(&["run".into(), script.into()], Some(&root)).unwrap();
            let cmd = &commands(&f).unwrap()[0];
            assert_eq!(
                Path::new(cmd.get_program()).file_name().unwrap().to_string_lossy().to_ascii_lowercase(),
                "cmd.exe",
                "script {script} must keep cmd.exe"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pnpm_fast_path_requires_a_pinned_pnpm() {
        plain_npm_env();
        let d = std::env::temp_dir().join(format!("qx-pnpm-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("package.json"),
            r#"{"packageManager":"pnpm@9.1.0+sha512.abc","scripts":{"build":"tool"}}"#,
        )
        .unwrap();
        let f = fast_pnpm_from(&["run".into(), "build".into()], &d, &d).unwrap();
        assert!(f
            .env
            .iter()
            .any(|(k, v)| *k == "PNPM_SCRIPT_SRC_DIR" && Path::new(v) == d.as_path()));
        // pnpm's own exports replace npm's: no npm_command, and a pnpm user agent when known.
        assert!(f.env.iter().all(|(k, _)| *k != "npm_command"));
        if let Some((_, ua)) = f.env.iter().find(|(k, _)| *k == "npm_config_user_agent") {
            assert!(ua.starts_with("pnpm/9.1.0 "), "{ua}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    fn env_of<'a>(c: &'a Command, key: &str) -> Option<&'a std::ffi::OsStr> {
        c.get_envs().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v)
    }

    /// A pinned-pnpm package with a stock `tool` bin and an empty `sub` folder.
    fn pnpm_package(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("qx-pnpmexec-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("node_modules").join(".bin");
        std::fs::create_dir_all(root.join("node_modules").join("tool")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("package.json"), r#"{"name":"app","packageManager":"pnpm@10.27.0","scripts":{"build":"tool"}}"#).unwrap();
        std::fs::write(bin.join("tool.cmd"), STOCK_SHIM).unwrap();
        std::fs::write(root.join("node_modules").join("tool").join("cli.js"), "").unwrap();
        root
    }

    fn pnpm(args: &[&str], cwd: &Path) -> Option<Vec<Command>> {
        direct("pnpm", &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(), Some(cwd))
    }

    #[test]
    fn pnpm_exec_runs_the_package_bin_the_way_pnpm_would() {
        plain_npm_env();
        if crate::resolve::find_on_path("node").is_none() {
            println!("skip: node is not on PATH");
            return;
        }
        // A developer's own pnpm settings legitimately send every call back to pnpm.
        if pnpm_global_overrides() {
            println!("skip: the global pnpm config sets something qx leaves to pnpm");
            return;
        }
        let root = pnpm_package("run");
        let bin = root.join("node_modules").join(".bin");
        let elsewhere = std::path::absolute(std::env::temp_dir()).unwrap();
        let sibling = root.with_file_name(format!("{}-sibling", root.file_name().unwrap().to_string_lossy()));
        std::fs::create_dir_all(&sibling).unwrap();
        let up = format!("..\\{}", root.file_name().unwrap().to_string_lossy());
        // In the package root, or with `-C` naming it, `pnpm exec` runs there.
        for (args, cwd) in [
            (vec!["exec", "tool", "--flag"], root.clone()),
            (vec!["-C", root.to_str().unwrap(), "exec", "tool", "--flag"], elsewhere.clone()),
            (vec![&format!("--dir={}", root.display()), "exec", "tool", "--flag"], elsewhere.clone()),
            (vec!["--dir", &up, "exec", "tool", "--flag"], sibling.clone()),
        ] {
            let cmds = pnpm(&args, &cwd).unwrap_or_else(|| panic!("{args:?}: expected the fast path"));
            let c = &cmds[0];
            assert_eq!(Path::new(c.get_program()).file_name().unwrap().to_string_lossy(), "node.exe", "{args:?}");
            let argv: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert!(argv.iter().any(|a| a.ends_with("cli.js")) && argv.last().map(String::as_str) == Some("--flag"), "{argv:?}");
            assert_eq!(c.get_current_dir(), Some(root.as_path()), "{args:?}");
            let path = env_of(c, "PATH").unwrap();
            assert_eq!(std::env::split_paths(path).next().as_deref(), Some(bin.as_path()));
            for (k, v) in [
                ("PNPM_PACKAGE_NAME", "app"),
                ("npm_command", "exec"),
                ("npm_config_verify_deps_before_run", "false"),
                ("pnpm_config_verify_deps_before_run", "false"),
            ] {
                assert_eq!(env_of(c, k).and_then(|v| v.to_str()), Some(v), "{k}");
            }
            // pnpm reports the Node it bundles, which qx cannot know: unknown, never guessed.
            assert_eq!(env_of(c, "npm_config_user_agent").and_then(|v| v.to_str()), Some("pnpm/10.27.0 npm/? node/? win32 x64"));
        }
        // `-C` reaches `run` too, and the script still learns where pnpm was started.
        let cmds = pnpm(&["-C", root.to_str().unwrap(), "run", "build"], &elsewhere).unwrap();
        assert_eq!(env_of(&cmds[0], "INIT_CWD").map(Path::new), Some(elsewhere.as_path()));
        // pnpm 9 has no verify-deps-before-run to hand on.
        std::fs::write(root.join("package.json"), r#"{"name":"app","packageManager":"pnpm@9.15.0"}"#).unwrap();
        let cmds = pnpm(&["exec", "tool"], &root).unwrap();
        assert_eq!(env_of(&cmds[0], "npm_command").and_then(|v| v.to_str()), Some("exec"));
        assert_eq!(env_of(&cmds[0], "npm_config_verify_deps_before_run"), None);
        assert_eq!(env_of(&cmds[0], "pnpm_config_verify_deps_before_run"), None);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn settings_from_the_environment_and_pnpms_global_config() {
        use std::collections::HashMap;
        let env = |pairs: &[(&str, &str)]| {
            let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            env_overrides_in(true, move |k| map.get(k).cloned())
        };
        assert!(!env(&[]));
        // pnpm hands what it runs verify-deps-before-run switched off; only switched on counts.
        for v in ["", "false", "FALSE"] {
            assert!(!env(&[("npm_config_verify_deps_before_run", v), ("pnpm_config_verify_deps_before_run", v)]), "{v:?}");
        }
        assert!(env(&[("pnpm_config_verify_deps_before_run", "install")]));
        // Any other key counts as soon as it is there, in either spelling.
        for k in ["npm_config_shell", "npm_config_shell_emulator", "pnpm_config_pm_on_fail", "npm_config_prefix"] {
            assert!(env(&[(k, "")]), "{k}");
        }
        assert!(env(&[("QX_NPM_FAST", "off")]));
        assert!(!env(&[("QX_NPM_FAST", "on")]));
        // npm ignores what only pnpm reads, such as the flag a pnpm that switched versions hands on.
        let npm = |k: &str| env_overrides_in(false, |n| (n == k).then(String::new));
        for k in ["npm_config_manage_package_manager_versions", "npm_config_shell_emulator", "pnpm_config_script_shell"] {
            assert!(!npm(k), "{k}");
        }
        assert!(npm("npm_config_script_shell"));

        let os = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| std::ffi::OsString::from(v))
        };
        let local = Path::new(r"C:\L").join("pnpm").join("config");
        assert_eq!(pnpm_config_dir(os(&[("XDG_CONFIG_HOME", r"C:\X"), ("LOCALAPPDATA", r"C:\L")])), Some(Path::new(r"C:\X").join("pnpm")));
        assert_eq!(pnpm_config_dir(os(&[("XDG_CONFIG_HOME", ""), ("LOCALAPPDATA", r"C:\L")])), Some(local));

        // pnpm 11's config.yaml spells keys in camelCase.
        let d = std::env::temp_dir().join(format!("qx-pnpmyaml-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let yaml = d.join("config.yaml");
        std::fs::write(&yaml, "storeDir: C:\\store\n").unwrap();
        assert!(!rc_overrides(std::slice::from_ref(&yaml), true));
        std::fs::write(&yaml, "pmOnFail: ignore\n").unwrap();
        assert!(rc_overrides(std::slice::from_ref(&yaml), true));
        assert!(!rc_overrides(std::slice::from_ref(&yaml), false));
        // An rc line keyed by a registry URL is not a run setting.
        std::fs::write(&yaml, "//registry.npmjs.org/:always-auth=true\n@scope:registry=https://r\nproxy=http://h:8080\n").unwrap();
        assert!(!rc_overrides(std::slice::from_ref(&yaml), true));
        std::fs::write(&yaml, "script-shell=bash\n").unwrap();
        assert!(rc_overrides(std::slice::from_ref(&yaml), false));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pnpm_exec_leaves_to_pnpm_what_it_cannot_reproduce() {
        plain_npm_env();
        let root = pnpm_package("no");
        let sub = root.join("sub");
        // Not a package bin: pnpm would search PATH; no bin name; a flag where the bin goes.
        assert!(pnpm(&["exec", "node", "-v"], &root).is_none());
        assert!(pnpm(&["exec"], &root).is_none());
        assert!(pnpm(&["exec", "--shell-mode", "tool"], &root).is_none());
        // Below the package root: pnpm 10.32 and later run exec right there, earlier 10.x in the root.
        assert!(pnpm(&["exec", "tool"], &sub).is_none());
        // pnpm stops at any manifest or workspace file, not just package.json; without one in
        // between, `run` from below reaches the root's script.
        if !pnpm_global_overrides() {
            assert!(pnpm(&["run", "build"], &sub).is_some());
        }
        for marker in ["package.yaml", "package.json5", "pnpm-workspace.yaml"] {
            std::fs::write(sub.join(marker), "").unwrap();
            assert!(pnpm(&["run", "build"], &sub).is_none(), "{marker}");
            std::fs::remove_file(sub.join(marker)).unwrap();
        }
        // Yarn Plug'n'Play: pnpm adds its loader to NODE_OPTIONS.
        std::fs::write(root.join(".pnp.cjs"), "").unwrap();
        assert!(pnpm(&["exec", "tool"], &root).is_none());
        assert!(pnpm(&["run", "build"], &root).is_none());
        std::fs::remove_file(root.join(".pnp.cjs")).unwrap();
        // Settings under which the pnpm on PATH runs, not the pinned one.
        for rc in ["manage-package-manager-versions=false\n", "pm-on-fail=ignore\n"] {
            std::fs::write(root.join(".npmrc"), rc).unwrap();
            assert!(pnpm(&["exec", "tool"], &root).is_none(), "{rc}");
            std::fs::remove_file(root.join(".npmrc")).unwrap();
        }
        // `-C` names the project itself; pnpm would not walk up from a folder without package.json.
        assert!(pnpm(&["-C", sub.to_str().unwrap(), "exec", "tool"], &root).is_none());
        assert!(pnpm(&["-C", sub.to_str().unwrap(), "run", "build"], &root).is_none());
        // pnpm may install before it runs.
        std::fs::write(root.join(".npmrc"), "verify-deps-before-run=install\n").unwrap();
        assert!(pnpm(&["exec", "tool"], &root).is_none());
        std::fs::remove_file(root.join(".npmrc")).unwrap();
        // A workspace, and an unpinned pnpm.
        std::fs::write(root.join("pnpm-workspace.yaml"), "packages:\n  - p\n").unwrap();
        assert!(pnpm(&["exec", "tool"], &root).is_none());
        std::fs::remove_file(root.join("pnpm-workspace.yaml")).unwrap();
        // A Node version of pnpm's choosing, which pnpm would fetch.
        std::fs::write(root.join(".npmrc"), "use-node-version=18.0.0\n").unwrap();
        assert!(pnpm(&["exec", "tool"], &root).is_none());
        std::fs::remove_file(root.join(".npmrc")).unwrap();
        // pnpm stops at the first folder with node_modules or package.json; here that one has no package.json.
        let bare = root.join("sub").join("inner");
        std::fs::create_dir_all(root.join("sub").join("node_modules")).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        assert!(pnpm(&["exec", "tool"], &bare).is_none());
        assert!(pnpm(&["run", "build"], &bare).is_none());
        for pkg in [
            // pnpm 11 and later install missing dependencies before a run by default.
            r#"{"name":"app","packageManager":"pnpm@12.14.0","scripts":{"build":"tool"}}"#,
            r#"{"name":"app","packageManager":"pnpm@10.27.0","scripts":{"build":"tool"},"pnpm":{"executionEnv":{"nodeVersion":"18.0.0"}}}"#,
            r#"{"name":"app","packageManager":"pnpm@10.27.0","scripts":{"build":"tool"},"devEngines":{"packageManager":{"name":"pnpm"}}}"#,
            r#"{"name":"app"}"#,
        ] {
            std::fs::write(root.join("package.json"), pkg).unwrap();
            assert!(pnpm(&["exec", "tool"], &root).is_none(), "{pkg}");
            assert!(pnpm(&["run", "build"], &root).is_none(), "{pkg}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pnpm_falls_back_on_workspaces_hooks_and_unpinned() {
        let d = std::env::temp_dir().join(format!("qx-pnpm-no-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let pkg = |text: &str| std::fs::write(d.join("package.json"), text).unwrap();
        // No packageManager at all.
        pkg(r#"{"scripts":{"build":"tool"}}"#);
        assert!(fast_pnpm_from(&["run".into(), "build".into()], &d, &d).is_none());
        // A different package manager owns the project.
        pkg(r#"{"packageManager":"npm@10.0.0","scripts":{"build":"tool"}}"#);
        assert!(fast_pnpm_from(&["run".into(), "build".into()], &d, &d).is_none());
        // pnpm runs hooks only when asked; do not guess.
        pkg(r#"{"packageManager":"pnpm@9.1.0","scripts":{"prebuild":"echo pre","build":"tool"}}"#);
        assert!(fast_pnpm_from(&["run".into(), "build".into()], &d, &d).is_none());
        // A workspace file anywhere above the project.
        pkg(r#"{"packageManager":"pnpm@9.1.0","scripts":{"build":"tool"}}"#);
        std::fs::write(d.join("pnpm-workspace.yaml"), "packages:\n  - p\n").unwrap();
        assert!(fast_pnpm_from(&["run".into(), "build".into()], &d, &d).is_none());
        std::fs::remove_file(d.join("pnpm-workspace.yaml")).unwrap();
        // An .npmrc setting pnpm would honor and we do not.
        std::fs::write(d.join(".npmrc"), "shell-emulator=true\n").unwrap();
        assert!(fast_pnpm_from(&["run".into(), "build".into()], &d, &d).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn npmrc_ignore_scripts_falls_back() {
        plain_npm_env();
        let d = std::env::temp_dir().join(format!("qx-npmrc-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"x":"echo x"}}"#,
        )
        .unwrap();
        assert!(fast(&["run".into(), "x".into()], Some(&d)).is_some());
        std::fs::write(d.join(".npmrc"), "ignore-scripts=true\n").unwrap();
        assert!(fast(&["run".into(), "x".into()], Some(&d)).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_npm_adds_that_qx_cannot_falls_back() {
        plain_npm_env();
        let d = std::env::temp_dir().join(format!("qx-npmadds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let pkg = |text: &str| std::fs::write(d.join("package.json"), text).unwrap();
        let start = |dir: &Path| fast(&["start".into()], Some(dir));
        // `config` becomes npm_package_config_* in the script's environment.
        pkg(r#"{"config":{"port":"8080"},"scripts":{"start":"node server.js"}}"#);
        assert!(start(&d).is_none());
        pkg(r#"{"config":{},"scripts":{"start":"node server.js"}}"#);
        assert!(start(&d).is_some());
        // npm puts its bundled node-gyp on the script PATH.
        pkg(r#"{"scripts":{"start":"node-gyp rebuild"}}"#);
        assert!(start(&d).is_none());
        // A workspace member: the root's .npmrc and workspace rules apply.
        pkg(r#"{"workspaces":["packages/*"]}"#);
        let member = d.join("packages").join("a");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(member.join("package.json"), r#"{"scripts":{"start":"echo x"}}"#).unwrap();
        assert!(start(&member).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn finds_nearest_package() {
        let d = std::env::temp_dir().join(format!("qx-npm-{}", std::process::id()));
        let sub = d.join("a").join("b");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(d.join("package.json"), r#"{"name":"x"}"#).unwrap();
        let (root, pkg) = find_package(&sub).unwrap();
        assert_eq!(root, d);
        assert_eq!(pkg["name"], "x");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn npx_rejects_path_like_names() {
        let d = std::env::temp_dir().join(format!("qx-npxpath-{}", std::process::id()));
        let sub = d.join("sub");
        let bin = sub.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tool.cmd"), "@echo off\n").unwrap();
        // A file one level above the project that `..\x` would reach by walking out of `.bin`.
        std::fs::write(d.join("x.cmd"), "@echo off\n").unwrap();
        let run = |name: &str| fast_npx(&["--no-install".to_string(), name.to_string()], Some(&sub));
        assert!(run("tool").is_some());
        for bad in [r"C:\Windows\System32\cmd", r"..\..\x", r"..\..\..\x", "a/b", ".", "..", "", "C:cmd"] {
            assert!(run(bad).is_none(), "{bad:?} must not run outside node_modules\\.bin");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_relative_cwd_gives_absolute_paths() {
        plain_npm_env();
        let rel = PathBuf::from("target").join(format!("qx-relcwd-{}", std::process::id()));
        std::fs::create_dir_all(rel.join("node_modules").join(".bin")).unwrap();
        std::fs::write(rel.join("package.json"), r#"{"scripts":{"x":"echo x"}}"#).unwrap();
        let f = fast(&["run".into(), "x".into()], Some(&rel)).unwrap();
        assert!(f.cwd.is_absolute(), "{:?}", f.cwd);
        let first = std::env::split_paths(&f.path).next().unwrap();
        assert!(first.is_absolute(), "{first:?}");
        assert!(f.env.iter().filter(|(k, _)| *k == "INIT_CWD" || *k == "npm_package_json").all(|(_, v)| Path::new(v).is_absolute()));
        let _ = std::fs::remove_dir_all(&rel);
    }

    #[test]
    fn a_script_step_keeps_the_git_prefix_command_for_added() {
        plain_npm_env();
        let root = std::env::temp_dir().join(format!("qx-npmgit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("package.json"), r#"{"scripts":{"c":"wc -l package.json"}}"#).unwrap();
        let f = fast(&["run".into(), "c".into()], Some(&root)).unwrap();
        let cmds = commands(&f).unwrap();
        let c = &cmds[0];
        let under_git_usr = Path::new(c.get_program())
            .parent()
            .is_some_and(|p| p.ends_with(Path::new("usr").join("bin")));
        if !under_git_usr {
            println!("skip: wc does not resolve to Git usr\\bin here");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let path = c
            .get_envs()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .and_then(|(_, v)| v)
            .unwrap();
        let usr = Path::new(c.get_program()).parent().unwrap().to_path_buf();
        assert!(
            std::env::split_paths(path).any(|p| p == usr),
            "PATH lost {usr:?}: {path:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
