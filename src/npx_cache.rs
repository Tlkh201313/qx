//! `npx <name>@<x.y.z>` when npx already installed that exact version in its cache: qx runs the
//! cached bin itself. npx spends seconds starting npm, loading the cached tree and asking the
//! registry about a version that cannot change, and then runs that same bin.
//!
//! The rules are npm 11's (`libnpmexec`, `@npmcli/config`, `@npmcli/run-script`). Anything they
//! would decide differently from "run the cached bin" stays with npx.

use crate::npm;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// npm's folders and version, as npm itself would find them for a run.
pub(crate) struct Homes {
    /// npm's cache folder; npx installs into its `_npx`.
    pub cache: PathBuf,
    /// Every folder a global install could be in: npx runs a global install of the version
    /// instead of the cached one.
    pub globals: Vec<PathBuf>,
    /// npm's rc files outside the project: the user's, the global ones and npm's builtin one.
    pub rc_files: Vec<PathBuf>,
    /// The global prefix npm reports to what it runs.
    pub global_prefix: PathBuf,
    /// npm's home, `HOME` first.
    pub home: PathBuf,
    /// npm's own package folder, which bundles node-gyp.
    pub npm_dir: PathBuf,
    pub npm_version: String,
}

/// What to run, and how, for one cached `npx` call.
pub(crate) struct Plan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub path: OsString,
    pub env: Vec<(String, String)>,
}

/// Settings npx reads that change which package it runs, where it looks, or whether it may run
/// it at all (`before` and `min-release-age` refuse versions newer than a cutoff).
const NPX_KEYS: [&str; 11] = [
    "cache",
    "package",
    "call",
    "global",
    "location",
    "offline",
    "before",
    "min-release-age",
    "userconfig",
    "globalconfig",
    "node-gyp",
];

/// The cached-npx command for `npx [-y|--yes] <name>@<x.y.z> [args]`, or None to leave it to npx.
pub(crate) fn command(program: &str, args: &[String], cwd: Option<&Path>) -> Option<Command> {
    // Cheap first: most npx calls are not this shape. An npx named by path may belong to another
    // npm than the one on PATH.
    parse(args)?;
    if program.contains(['\\', '/']) {
        return None;
    }
    // Set by npm for the scripts it runs, or by a developer: either way npm's config decides.
    if npm::env_overrides(false) || npm_config_in(std::env::vars_os().map(|(k, _)| k)) {
        return None;
    }
    let cli = npm::npm_cli()?;
    let cwd = npm::start_dir(cwd)?;
    if !cwd.is_dir() {
        return None;
    }
    let plan = plan(args, &cwd, &homes(&cli, |k| std::env::var_os(k))?)?;
    let mut c = crate::exec::build_command(&plan.program.to_string_lossy(), &plan.args).ok()?;
    c.current_dir(&plan.cwd);
    c.env("PATH", &plan.path);
    for (k, v) in &plan.env {
        c.env(k, v);
    }
    for (k, v) in npm::identity_of(&cli) {
        c.env(k, v);
    }
    crate::exec::apply_child_defaults(&mut c, true);
    crate::exec::apply_node_cache(&mut c);
    Some(c)
}

/// An `npm_config_*` variable: npm hands its config to what it runs this way, and npx would read it.
fn npm_config_in(mut names: impl Iterator<Item = OsString>) -> bool {
    names.any(|k| {
        let k = k.to_string_lossy();
        k.len() > 11 && k.get(..11).is_some_and(|p| p.eq_ignore_ascii_case("npm_config_"))
    })
}

/// npm's folders, found the way npm 11 finds them on Windows; None where its rules are not
/// reproduced here.
fn homes(cli: &npm::NpmCli, var: impl Fn(&str) -> Option<OsString>) -> Option<Homes> {
    // Checked against npm 11 only: its cache layout, its lock file and its config.
    let npm_version = cli.version.clone()?;
    if npm_version.split('.').next() != Some("11") {
        return None;
    }
    let var = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if var("PREFIX").is_some() {
        return None;
    }
    let home = var("HOME").or_else(crate::resolve::home_dir)?;
    // Without LOCALAPPDATA npm resolves its cache under the home folder.
    let cache = var("LOCALAPPDATA")?.join("npm-cache");
    let user_rc = home.join(".npmrc");
    let builtin_rc = cli.dir.join("npmrc");
    let node_dir = cli.node.parent()?.to_path_buf();
    // The user's rc wins over npm's builtin one, and node's folder is the default.
    let user_prefix = rc_values(&user_rc, "prefix").pop().map(PathBuf::from);
    let builtin_prefix = rc_values(&builtin_rc, "prefix").pop().map(PathBuf::from);
    // npm hands the child `path.resolve` of the prefix, against folders of its own for a relative
    // or `~` one; a prefix it would rewrite is left to npm.
    if user_prefix.iter().chain(&builtin_prefix).any(|p| !resolved(p)) {
        return None;
    }
    let global_prefix = user_prefix.clone().or_else(|| builtin_prefix.clone()).unwrap_or_else(|| node_dir.clone());
    let mut globals = vec![global_prefix.clone(), node_dir];
    globals.extend(var("APPDATA").map(|d| d.join("npm")));
    globals.extend(user_prefix.into_iter().chain(builtin_prefix));
    if globals.iter().any(|g| !g.is_absolute()) {
        return None;
    }
    let global_rcs: Vec<PathBuf> = globals.iter().map(|g| g.join("etc").join("npmrc")).collect();
    // A global rc that moves the prefix again.
    if npm::rc_sets(&global_rcs, ["prefix"].into_iter()) {
        return None;
    }
    let mut rc_files = vec![user_rc, builtin_rc];
    rc_files.extend(global_rcs);
    Some(Homes { cache, globals, rc_files, global_prefix, home, npm_dir: cli.dir.clone(), npm_version })
}

/// Whether node's `path.win32.resolve` hands `p` back as it is: a drive-letter path with
/// backslashes only, and no empty, `.` or `..` part.
fn resolved(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || &b[1..3] != b":\\" || s.contains('/') {
        return false;
    }
    let rest = &s[3..];
    rest.is_empty() || rest.split('\\').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// The values an ini-style rc file gives `key`, with npm's `${VAR}` expanded. npm matches rc keys
/// case-sensitively.
fn rc_values(file: &Path, key: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| l.trim().split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, v)| expand(v.trim().trim_matches('"')))
        .filter(|v| !v.is_empty())
        .collect()
}

fn expand(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find("${") {
        let Some(end) = rest[i..].find('}') else {
            break;
        };
        out.push_str(&rest[..i]);
        let name = &rest[i + 2..i + end];
        match std::env::var(name) {
            Ok(v) => out.push_str(&v),
            Err(_) => out.push_str(&rest[i..=i + end]),
        }
        rest = &rest[i + end + 1..];
    }
    out.push_str(rest);
    out
}

fn plan(args: &[String], cwd: &Path, homes: &Homes) -> Option<Plan> {
    let (yes, name, version, rest) = parse(args)?;
    // npm's project folder: the first folder up from cwd, the drive root included, with a
    // package.json or node_modules.
    let prefix = cwd
        .ancestors()
        .find(|d| d.join("package.json").is_file() || d.join("node_modules").is_dir())
        .unwrap_or(cwd);
    let project_rc = [prefix.join(".npmrc")];
    let mut rc_files = homes.rc_files.clone();
    rc_files.extend(project_rc.iter().cloned());
    if npm::rc_sets(&rc_files, npm::run_keys(false).chain(NPX_KEYS)) || npm::rc_sets(&project_rc, ["prefix"].into_iter()) {
        return None;
    }
    let pkg = match prefix.join("package.json") {
        f if f.is_file() => Some(read_json(&f)?),
        _ => None,
    };
    if let Some(p) = &pkg {
        // npx finds the project itself in its tree; npm normalizes `bin` and `directories.bin`
        // into package envs, and exports any `config` but an empty one.
        if p.get("name").and_then(Value::as_str) == Some(name)
            || p.get("workspaces").is_some()
            || p.get("bin").is_some()
            || p.get("directories").and_then(|d| d.get("bin")).is_some()
            || p.get("config").is_some_and(|c| c.as_object().is_none_or(|m| !m.is_empty()))
        {
            return None;
        }
    }
    // An installed project tree may hold this version, and npx would run that one; so may a
    // workspace around the project, or a global install.
    if prefix.join("node_modules").is_dir()
        || npm::workspace_member(prefix)
        || homes.globals.iter().any(|g| package_dir(g, name).exists())
    {
        return None;
    }
    let spec = format!("{name}@{version}");
    let dir = homes.cache.join("_npx").join(npx_dir_name(&spec)?);
    // Another npx is loading or installing this folder right now.
    if dir.join("concurrency.lock").exists() {
        return None;
    }
    let installed = read_json(&package_dir(&dir, name).join("package.json"))?;
    if installed.get("version").and_then(Value::as_str) != Some(version) {
        return None;
    }
    let bin_name = bin_name(&installed, name)?;
    let bin = dir.join("node_modules").join(".bin");
    let program = npm::bin_in(&bin, &bin_name)?;
    let local = npm::local_bins(cwd);
    if !cmd_would_run(&bin_name, cwd, &bin, &local) {
        return None;
    }

    let npm_dir = &homes.npm_dir;
    let node_gyp_bin = npm_dir.join("node_modules").join("@npmcli").join("run-script").join("lib").join("node-gyp-bin");
    let path = std::iter::once(bin)
        .chain(local)
        .chain(std::iter::once(node_gyp_bin))
        .chain(crate::resolve::path_dirs().iter().cloned());
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut env = vec![
        ("npm_command".to_string(), "exec".to_string()),
        ("INIT_CWD".to_string(), text(cwd)),
        ("HOME".to_string(), text(&homes.home)),
        ("npm_config_local_prefix".to_string(), text(prefix)),
        ("npm_config_global_prefix".to_string(), text(&homes.global_prefix)),
        ("npm_config_npm_version".to_string(), homes.npm_version.clone()),
        ("npm_config_node_gyp".to_string(), text(&npm_dir.join("node_modules").join("node-gyp").join("bin").join("node-gyp.js"))),
        // npm points this at the folder it runs in, which need not hold a package.json.
        ("npm_package_json".to_string(), text(&cwd.join("package.json"))),
        ("npm_lifecycle_event".to_string(), "npx".to_string()),
        ("npm_lifecycle_script".to_string(), bin_name),
    ];
    if yes {
        env.push(("npm_config_yes".to_string(), "true".to_string()));
    }
    if let Some(p) = &pkg {
        for field in ["name", "version", "engines"] {
            if let Some(v) = p.get(field) {
                package_envs(&format!("npm_package_{field}"), v, &mut env);
            }
        }
    }
    Some(Plan {
        program,
        args: rest.to_vec(),
        cwd: cwd.to_path_buf(),
        path: std::env::join_paths(path).ok()?,
        env,
    })
}

/// npx runs the bin's name through `cmd.exe` in `cwd`; whether cmd would land on the cached shim,
/// and that shim on the `node` qx starts. cmd answers its own commands, looks in `cwd` before PATH,
/// and the shim runs the first `node` on the child's PATH.
fn cmd_would_run(bin_name: &str, cwd: &Path, bin: &Path, local: &[PathBuf]) -> bool {
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC".into());
    let in_cwd = |name: &str, skip: &str| exts.split(';').filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case(skip)).any(|e| cwd.join(format!("{name}{e}")).is_file());
    !npm::CMD_INTERNALS.iter().any(|n| n.eq_ignore_ascii_case(bin_name))
        && !in_cwd(bin_name, "")
        // The shim drops `.JS` from PATHEXT before cmd looks for `node`.
        && !in_cwd("node", ".JS")
        && !std::iter::once(bin).chain(local.iter().map(PathBuf::as_path)).any(|d| npm::bin_in(d, "node").is_some())
}

/// `[-y|--yes] <name>@<x.y.z> [args]`: whether `-y` was given, the name, the version and the
/// arguments for the bin. npx hands everything after the spec to the bin as it is.
fn parse(args: &[String]) -> Option<(bool, &str, &str, &[String])> {
    let mut yes = false;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-y" | "--yes" => yes = true,
            flag if flag.starts_with('-') => return None,
            _ => break,
        }
        i += 1;
    }
    let spec = args.get(i)?;
    // The first `@` after a scope's own.
    let at = spec.get(1..)?.find('@')? + 1;
    let (name, version) = (&spec[..at], &spec[at + 1..]);
    (valid_name(name) && exact_version(version)).then_some((yes, name, version, &args[i + 1..]))
}

/// A registry package name: lowercase URL-safe, optionally `@scope/`; it becomes a path below.
fn valid_name(name: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && !s.starts_with(['.', '_'])
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._~".contains(&b))
    };
    name.len() <= 214
        && match name.strip_prefix('@') {
            Some(scoped) => scoped.split_once('/').is_some_and(|(s, n)| part(s) && part(n)),
            None => part(name),
        }
}

/// `x.y.z` with an optional `-prerelease`, written the way npm records a version. npx compares
/// the spec with the installed `name@version` as text, so `v1.2.3` or `1.2.3+build` never match.
fn exact_version(v: &str) -> bool {
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    let mut parts = core.split('.');
    (0..3).all(|_| parts.next().is_some_and(number))
        && parts.next().is_none()
        && pre.is_none_or(|p| {
            p.split('.').all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        })
}

fn package_dir(root: &Path, name: &str) -> PathBuf {
    name.split('/').fold(root.join("node_modules"), |d, part| d.join(part))
}

fn read_json(file: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(file).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// The command npx runs for a package, by npm's `getBinFromManifest`: its only bin, or the one
/// named like the package. Several names for one script are ambiguous without JSON key order,
/// and a name that is not one plain file name is one npm's publish would have cleaned.
fn bin_name(manifest: &Value, name: &str) -> Option<String> {
    let unscoped = name.rsplit('/').next()?;
    let chosen = match manifest.get("bin")? {
        Value::String(_) => unscoped.to_string(),
        Value::Object(bins) if bins.len() == 1 => bins.keys().next()?.clone(),
        Value::Object(bins) => {
            let mut targets = bins.values();
            let first = targets.next()?;
            if targets.all(|t| t == first) || !bins.contains_key(unscoped) {
                return None;
            }
            unscoped.to_string()
        }
        _ => return None,
    };
    npm::is_bare_name(&chosen).then_some(chosen)
}

/// npm's `packageEnvs`: a package.json field as `npm_package_*` variables.
fn package_envs(key: &str, value: &Value, env: &mut Vec<(String, String)>) {
    match value {
        Value::Null | Value::Bool(false) => env.push((key.to_string(), String::new())),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                package_envs(&format!("{key}_{i}"), item, env);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                package_envs(&format!("{key}_{k}"), v, env);
            }
        }
        Value::String(s) => env.push((key.to_string(), s.clone())),
        other => env.push((key.to_string(), other.to_string())),
    }
}

/// The folder npx installs a list of package specs into: the first 16 hex digits of the sha512
/// of the specs, sorted and joined by newlines. One spec here.
fn npx_dir_name(spec: &str) -> Option<String> {
    let hash = sha512(spec.as_bytes())?;
    Some(hash[..8].iter().map(|b| format!("{b:02x}")).collect())
}

fn sha512(data: &[u8]) -> Option<[u8; 64]> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    type BCryptHash = unsafe extern "system" fn(usize, *const u8, u32, *const u8, u32, *mut u8, u32) -> i32;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    // Loaded here, not named in the exe's import table: only this function needs it, and it would cost every start.
    let name: Vec<u16> = "bcrypt.dll\0".encode_utf16().collect();
    // SAFETY: both names end in a NUL; the DLL stays loaded, so the address stays good.
    let found = unsafe {
        let dll = LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() { dll } else { GetProcAddress(dll, c"BCryptHash".as_ptr().cast()) }
    };
    if found.is_null() {
        return None;
    }
    // SAFETY: BCryptHash as bcrypt.h declares it.
    let hash = unsafe { std::mem::transmute::<*mut c_void, BCryptHash>(found) };
    // BCRYPT_SHA512_ALG_HANDLE: a pseudo-handle Windows 10 and later take without opening a provider.
    const SHA512: usize = 0x61;
    let mut out = [0u8; 64];
    let len = u32::try_from(data.len()).ok()?;
    // SAFETY: input and output are live buffers of the lengths given; no secret.
    let status = unsafe { hash(SHA512, std::ptr::null(), 0, data.as_ptr(), len, out.as_mut_ptr(), 64) };
    (status == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn env_of<'a>(p: &'a Plan, key: &str) -> Option<&'a str> {
        p.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// A temp tree: npx's cache holding `tool@1.2.3` (bin `tool`), an empty global folder, and a
    /// project `proj` with no node_modules and an empty `sub` folder. None when a workspace above
    /// the temp folder would already send every call to npx.
    fn fixture(tag: &str) -> Option<(PathBuf, Homes)> {
        let root = std::env::temp_dir().join(format!("qx-npxcache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        if npm::workspace_member(&root) {
            println!("skip: a workspace above the temp folder");
            return None;
        }
        if npm::local_bins(&root).iter().any(|d| npm::bin_in(d, "node").is_some()) {
            println!("skip: a node shim above the temp folder");
            return None;
        }
        let homes = Homes {
            cache: root.join("cache"),
            globals: vec![root.join("global")],
            rc_files: vec![root.join("user.npmrc")],
            global_prefix: root.join("global"),
            home: root.join("home"),
            npm_dir: root.join("npm"),
            npm_version: "11.19.1".into(),
        };
        cache_package(&homes, "tool", "1.2.3", r#"{"tool":"cli.js"}"#);
        std::fs::create_dir_all(root.join("proj").join("sub")).unwrap();
        std::fs::write(root.join("proj").join("package.json"), r#"{"name":"app","version":"2.0.0","engines":{"node":">=18"}}"#).unwrap();
        Some((root, homes))
    }

    /// npx's cached install of `name@version` with a stock bin shim for each bin name.
    fn cache_package(homes: &Homes, name: &str, version: &str, bin: &str) -> PathBuf {
        let dir = homes.cache.join("_npx").join(npx_dir_name(&format!("{name}@{version}")).unwrap());
        let pkg = package_dir(&dir, name);
        let bins = dir.join("node_modules").join(".bin");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::create_dir_all(&bins).unwrap();
        std::fs::write(pkg.join("package.json"), format!(r#"{{"name":"{name}","version":"{version}","bin":{bin}}}"#)).unwrap();
        std::fs::write(pkg.join("cli.js"), "").unwrap();
        let unscoped = name.rsplit('/').next().unwrap();
        let names: Vec<String> = match serde_json::from_str::<Value>(bin).unwrap() {
            Value::Object(m) => m.keys().filter(|k| npm::is_bare_name(k)).cloned().collect(),
            _ => vec![unscoped.to_string()],
        };
        // npm's shim names the package's own folder.
        let shim = crate::npm::tests::STOCK_SHIM.replace(r"\..\tool\cli.js", &format!(r"\..\{}\cli.js", name.replace('/', "\\")));
        for n in names {
            std::fs::write(bins.join(format!("{n}.cmd")), &shim).unwrap();
        }
        dir
    }

    #[test]
    fn the_cache_folder_is_named_the_way_npx_names_it() {
        // Folders npm 11 created on this kind of machine for these specs.
        assert_eq!(npx_dir_name("hyperframes@0.8.221").as_deref(), Some("e36c17b8d592732d"));
        assert_eq!(npx_dir_name("prettier").as_deref(), Some("b388654678d519d9"));
    }

    #[test]
    fn a_cached_exact_version_runs_its_bin_the_way_npx_would() {
        let Some((root, homes)) = fixture("run") else { return };
        let proj = root.join("proj");
        let sub = proj.join("sub");
        let bin = homes.cache.join("_npx").join(npx_dir_name("tool@1.2.3").unwrap()).join("node_modules").join(".bin");
        let p = plan(&args(&["-y", "tool@1.2.3", "a", "b c", "-y", "--"]), &sub, &homes).expect("expected the fast path");
        assert_eq!(p.program, bin.join("tool.cmd"));
        // Everything after the spec is the bin's, flags included.
        assert_eq!(p.args, ["a", "b c", "-y", "--"]);
        // npx runs in the folder it was started in, with its cache's .bin first, each folder's
        // node_modules\.bin up to the root, then npm's node-gyp, then PATH.
        assert_eq!(p.cwd, sub);
        let path: Vec<PathBuf> = std::env::split_paths(&p.path).collect();
        let local = npm::local_bins(&sub);
        assert_eq!(path[0], bin);
        assert_eq!(path[1..=local.len()], local[..]);
        assert_eq!(path[local.len() + 1], homes.npm_dir.join(r"node_modules\@npmcli\run-script\lib\node-gyp-bin"));
        for (k, v) in [
            ("npm_command", "exec"),
            ("npm_lifecycle_event", "npx"),
            ("npm_lifecycle_script", "tool"),
            ("npm_config_yes", "true"),
            ("npm_config_npm_version", "11.19.1"),
            ("npm_package_name", "app"),
            ("npm_package_version", "2.0.0"),
            ("npm_package_engines_node", ">=18"),
        ] {
            assert_eq!(env_of(&p, k), Some(v), "{k}");
        }
        for (k, v) in [
            ("INIT_CWD", sub.clone()),
            ("HOME", homes.home.clone()),
            ("npm_config_local_prefix", proj.clone()),
            ("npm_config_global_prefix", homes.global_prefix.clone()),
            ("npm_package_json", sub.join("package.json")),
            ("npm_config_node_gyp", homes.npm_dir.join(r"node_modules\node-gyp\bin\node-gyp.js")),
        ] {
            assert_eq!(env_of(&p, k).map(PathBuf::from), Some(v), "{k}");
        }
        // Without -y npm leaves `yes` unset.
        let p = plan(&args(&["tool@1.2.3"]), &proj, &homes).unwrap();
        assert_eq!(env_of(&p, "npm_config_yes"), None);
        assert!(p.args.is_empty());
        // A scoped package with a prerelease version and a single string bin runs as its unscoped name.
        cache_package(&homes, "@scope/kit", "0.1.0-beta.2", r#""cli.js""#);
        let p = plan(&args(&["--yes", "@scope/kit@0.1.0-beta.2", "x"]), &proj, &homes).unwrap();
        assert_eq!(p.program.file_name().unwrap(), "kit.cmd");
        assert_eq!(env_of(&p, "npm_lifecycle_script"), Some("kit"));
        // Several bins, one named like the package.
        cache_package(&homes, "pair", "1.0.0", r#"{"pair":"a.js","other":"b.js"}"#);
        assert_eq!(plan(&args(&["pair@1.0.0"]), &proj, &homes).unwrap().program.file_name().unwrap(), "pair.cmd");
        // A stock shim still ends up as node running the package's script.
        if crate::resolve::find_on_path("node").is_some() {
            let c = crate::exec::build_command(&p.program.to_string_lossy(), &p.args).unwrap();
            assert_eq!(Path::new(c.get_program()).file_name().unwrap().to_string_lossy(), "node.exe");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn npx_keeps_what_it_would_decide_differently() {
        let Some((root, homes)) = fixture("no") else { return };
        let proj = root.join("proj");
        let none = |a: &[&str]| plan(&args(a), &proj, &homes).is_none();
        assert!(!none(&["tool@1.2.3"]));
        // Not one exact, cached version: npx asks the registry which version that is.
        for spec in ["tool", "tool@1", "tool@^1.2.3", "tool@latest", "tool@v1.2.3", "tool@1.2.3+b", "tool@01.2.3", "tool@1.2.4", "Tool@1.2.3", "../x@1.2.3", "@scope@1.2.3"] {
            assert!(none(&[spec]), "{spec}");
        }
        // Flags that change what npx runs.
        for flags in [&["-p", "tool@1.2.3", "tool"][..], &["--package=tool@1.2.3", "tool"], &["-c", "tool"], &["--", "tool@1.2.3"]] {
            assert!(none(flags), "{flags:?}");
        }
        // Another npx is installing into the folder.
        let dir = homes.cache.join("_npx").join(npx_dir_name("tool@1.2.3").unwrap());
        std::fs::write(dir.join("concurrency.lock"), "").unwrap();
        assert!(none(&["tool@1.2.3"]));
        std::fs::remove_file(dir.join("concurrency.lock")).unwrap();
        // npm's settings for the cache, the package, a release cutoff, a shell or the prefix.
        for (file, rc) in [
            (root.join("user.npmrc"), "cache=C:\\elsewhere\n"),
            (root.join("user.npmrc"), "package[]=other\n"),
            (root.join("user.npmrc"), "before=2020-01-01\n"),
            (root.join("user.npmrc"), "min-release-age=7\n"),
            (proj.join(".npmrc"), "script-shell=bash\n"),
            (proj.join(".npmrc"), "prefix=C:\\p\n"),
        ] {
            std::fs::write(&file, rc).unwrap();
            assert!(none(&["tool@1.2.3"]), "{rc}");
            std::fs::remove_file(&file).unwrap();
        }
        // cmd would run something else: a file of that name where npx starts, or a node shim the
        // cached shim would pick up.
        std::fs::write(proj.join("tool.cmd"), "").unwrap();
        assert!(none(&["tool@1.2.3"]));
        std::fs::remove_file(proj.join("tool.cmd")).unwrap();
        std::fs::write(dir.join("node_modules").join(".bin").join("node.cmd"), "").unwrap();
        assert!(none(&["tool@1.2.3"]));
        std::fs::remove_file(dir.join("node_modules").join(".bin").join("node.cmd")).unwrap();
        // A node where npx starts, which the shim's cmd finds before PATH. The shim drops `.JS`
        // from PATHEXT first, so a node.js there is no node.
        std::fs::write(proj.join("node.exe"), "").unwrap();
        assert!(none(&["tool@1.2.3"]));
        std::fs::remove_file(proj.join("node.exe")).unwrap();
        std::fs::write(proj.join("node.js"), "").unwrap();
        assert!(!none(&["tool@1.2.3"]));
        std::fs::remove_file(proj.join("node.js")).unwrap();
        cache_package(&homes, "start", "1.0.0", r#"{"start":"cli.js"}"#);
        assert!(none(&["start@1.0.0"]));
        // An installed tree around the project, which may hold the version npx would run instead.
        std::fs::create_dir_all(proj.join("node_modules")).unwrap();
        assert!(none(&["tool@1.2.3"]));
        std::fs::remove_dir_all(proj.join("node_modules")).unwrap();
        // A global install of the package.
        std::fs::create_dir_all(root.join("global").join("node_modules").join("tool")).unwrap();
        assert!(none(&["tool@1.2.3"]));
        std::fs::remove_dir_all(root.join("global")).unwrap();
        // The project is the package; a workspace; package fields npm normalizes or exports.
        for pkg in [
            r#"{"name":"tool","version":"1.2.3"}"#,
            r#"{"name":"app","workspaces":["p"]}"#,
            r#"{"name":"app","bin":"x.js"}"#,
            r#"{"name":"app","directories":{"bin":"b"}}"#,
            r#"{"name":"app","config":{"port":1}}"#,
            r#"{"name":"app","config":null}"#,
            "{not json",
        ] {
            std::fs::write(proj.join("package.json"), pkg).unwrap();
            assert!(none(&["tool@1.2.3"]), "{pkg}");
        }
        std::fs::create_dir_all(proj.join("member")).unwrap();
        std::fs::write(proj.join("member").join("package.json"), r#"{"name":"m"}"#).unwrap();
        std::fs::write(proj.join("package.json"), r#"{"name":"app","workspaces":["member"]}"#).unwrap();
        assert!(plan(&args(&["tool@1.2.3"]), &proj.join("member"), &homes).is_none());
        std::fs::write(proj.join("package.json"), r#"{"name":"app"}"#).unwrap();
        // A bin npm cannot pick: several, none named like the package; several names for one
        // script; a name publish would have cleaned.
        cache_package(&homes, "multi", "1.0.0", r#"{"a":"a.js","b":"b.js"}"#);
        cache_package(&homes, "alias", "1.0.0", r#"{"alias":"cli.js","al":"cli.js"}"#);
        cache_package(&homes, "odd", "1.0.0", r#"{"../odd":"cli.js"}"#);
        for spec in ["multi@1.0.0", "alias@1.0.0", "odd@1.0.0"] {
            assert!(none(&[spec]), "{spec}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn npm_folders_come_from_where_npm_finds_them() {
        let root = std::env::temp_dir().join(format!("qx-npxhomes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let npm_dir = root.join("node").join("node_modules").join("npm");
        std::fs::create_dir_all(&npm_dir).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let cli = |version: &str| npm::NpmCli {
            node: root.join("node").join("node.exe"),
            cli: npm_dir.join("bin").join("npm-cli.js"),
            dir: npm_dir.clone(),
            version: Some(version.into()),
        };
        let vars = |pairs: Vec<(&'static str, PathBuf)>| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone().into_os_string());
        let base = || vec![("HOME", root.join("home")), ("LOCALAPPDATA", root.join("local")), ("APPDATA", root.join("roaming"))];
        let h = homes(&cli("11.19.1"), vars(base())).unwrap();
        assert_eq!(h.cache, root.join("local").join("npm-cache"));
        assert_eq!(h.home, root.join("home"));
        // No prefix set anywhere: node's own folder.
        assert_eq!(h.global_prefix, root.join("node"));
        assert!(h.rc_files.contains(&root.join("home").join(".npmrc")));
        // npm's builtin rc, then the user's, set the prefix.
        std::fs::write(npm_dir.join("npmrc"), format!("prefix={}\n", root.join("builtin").display())).unwrap();
        assert_eq!(homes(&cli("11.19.1"), vars(base())).unwrap().global_prefix, root.join("builtin"));
        std::fs::write(root.join("home").join(".npmrc"), format!("prefix={}\n", root.join("user").display())).unwrap();
        let h = homes(&cli("11.19.1"), vars(base())).unwrap();
        assert_eq!(h.global_prefix, root.join("user"));
        assert!(h.globals.contains(&root.join("builtin")) && h.globals.contains(&root.join("roaming").join("npm")));
        // What npm resolves by rules of its own: another npm, a PREFIX variable, no LOCALAPPDATA,
        // a relative prefix, a global rc moving the prefix again.
        assert!(homes(&cli("10.9.0"), vars(base())).is_none());
        let mut with_prefix = base();
        with_prefix.push(("PREFIX", root.join("p")));
        assert!(homes(&cli("11.19.1"), vars(with_prefix)).is_none());
        assert!(homes(&cli("11.19.1"), vars(vec![("HOME", root.join("home"))])).is_none());
        std::fs::write(root.join("home").join(".npmrc"), "prefix=relative\\dir\n").unwrap();
        assert!(homes(&cli("11.19.1"), vars(base())).is_none());
        // npm hands the child `path.resolve` of the prefix; one it would rewrite is left to npm.
        for odd in ["C:/g", "C:\\g\\", "C:\\g\\.\\h", "C:\\g\\..\\h", "C:\\g\\\\h", "\\\\server\\share"] {
            std::fs::write(root.join("home").join(".npmrc"), format!("prefix={odd}\n")).unwrap();
            assert!(homes(&cli("11.19.1"), vars(base())).is_none(), "{odd}");
        }
        // rc keys are case-sensitive to npm: PREFIX is not the prefix.
        std::fs::write(root.join("home").join(".npmrc"), "PREFIX=C:\\upper\n").unwrap();
        assert_eq!(homes(&cli("11.19.1"), vars(base())).unwrap().global_prefix, root.join("builtin"));
        std::fs::write(root.join("home").join(".npmrc"), "").unwrap();
        std::fs::create_dir_all(root.join("builtin").join("etc")).unwrap();
        std::fs::write(root.join("builtin").join("etc").join("npmrc"), "prefix=C:\\again\n").unwrap();
        assert!(homes(&cli("11.19.1"), vars(base())).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn npm_config_variables_leave_npx_to_npm() {
        let names = |n: &[&str]| npm_config_in(n.iter().map(OsString::from).collect::<Vec<_>>().into_iter());
        assert!(!names(&["PATH", "npm_package_json", "npm_config_"]));
        assert!(names(&["npm_config_yes"]));
        assert!(names(&["NPM_CONFIG_CACHE"]));
    }

    #[test]
    fn rc_values_expand_npm_variables() {
        let d = std::env::temp_dir().join(format!("qx-npxrc-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let rc = d.join("npmrc");
        std::fs::write(&rc, "; comment\nprefix=${QX_NPX_TEST_NO_SUCH_VAR}\\npm\nPREFIX = \"C:\\g\"\nother=1\n").unwrap();
        assert_eq!(rc_values(&rc, "prefix"), ["${QX_NPX_TEST_NO_SUCH_VAR}\\npm"]);
        assert_eq!(expand("${PATH}x").len(), std::env::var("PATH").unwrap().len() + 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
