//! Process execution: direct spawn, shell fallback, capture with timeout.

use crate::resolve::{self, Target};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Hand children a clean, bounded environment.
///
/// Windows caps the environment block it will pass to a child. This machine's
/// PATH is thousands of characters of duplicated entries; when the block is
/// truncated, `PATHEXT` is lost and `cmd /c <tool>` starts answering
/// "not recognized". Deduplicating PATH keeps the block well under the limit,
/// and rebuilding it prevents a malformed tail from leaking into children.
pub fn prepare(cmd: &mut Command) {
    const ESSENTIAL: &[&str] = &[
        "SystemRoot",
        "windir",
        "SystemDrive",
        "ComSpec",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
    ];

    let inherited: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    cmd.env_clear();

    let path = std::env::join_paths(resolve::path_dirs()).unwrap_or_else(|_| {
        OsString::from(r"C:\Windows\System32;C:\Windows")
    });
    cmd.env("PATH", path);
    cmd.env("PATHEXT", resolve::pathext_string());
    for key in ESSENTIAL {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    for (key, value) in inherited {
        let name = key.to_string_lossy();
        if name.is_empty()
            || name.starts_with('=')
            || name.eq_ignore_ascii_case("PATH")
            || name.eq_ignore_ascii_case("PATHEXT")
            || ESSENTIAL.iter().any(|e| name.eq_ignore_ascii_case(e))
        {
            continue;
        }
        cmd.env(key, value);
    }
}

/// Node 22+ can reuse compiled bytecode across runs. Keep it in qx's own dir
/// and never override a cache the caller already chose.
pub fn apply_node_cache(cmd: &mut Command) {
    if std::env::var_os("NODE_COMPILE_CACHE").is_some() {
        return;
    }
    if std::env::var("QX_NODE_CACHE").ok().as_deref() == Some("off") {
        return;
    }
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    if let Some(base) = var("LOCALAPPDATA").or_else(|| var("TEMP")) {
        cmd.env("NODE_COMPILE_CACHE", base.join("qx").join("node-cache"));
    }
}

/// Skip startup hooks that import all of pip and importlib.resources on every
/// Python start. Default `tls` keeps system-cert injection through a lazy
/// shim; `1` skips it (max speed); `off`/`0` runs the hooks untouched.
pub fn apply_python_fast(cmd: &mut Command) {
    let mode = std::env::var("QX_PYTHON_FAST").ok();
    let (dir_name, certs) = match mode.as_deref() {
        Some("off" | "0") => return,
        Some("1") => (PYTHON_FAST_DIR, CERTS_STUB),
        _ => (PYTHON_FAST_TLS_DIR, CERTS_TLS_STUB),
    };
    let Some(base) =
        std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("TEMP"))
    else {
        return;
    };
    let qx_dir = PathBuf::from(base).join("qx");
    let stub = qx_dir.join(dir_name);
    if ensure_python_stub(&stub, certs).is_err() {
        return;
    }
    sweep_stale_python_stubs(&qx_dir);
    let mut dirs = vec![stub];
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        dirs.extend(std::env::split_paths(&existing));
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        cmd.env("PYTHONPATH", path);
    }
}

/// Bump the directory name when any stub changes. A fresh directory is never
/// rewritten while another qx process may be importing from it.
const PYTHON_FAST_DIR: &str = "python-fast-v2";
const PYTHON_FAST_TLS_DIR: &str = "python-fast-tls-v6";

const CERTS_STUB: &str = "def bootstrap():\n    return None\n";

/// Keeps the system trust store for requests/urllib3, but injects it directly
/// instead of importing all of pip. pip's `--trusted-host` adapter patch runs
/// lazily when pip's session module is imported.
const CERTS_TLS_STUB: &str = r#"_bootstrapped = False

def bootstrap():
    global _bootstrapped
    if _bootstrapped:
        return
    _bootstrapped = True
    try:
        _done = False

        def _inject():
            nonlocal _done
            if _done:
                return
            _done = True
            try:
                import ssl
                import sys

                # pip's own copy first: a second truststore patched over ssl
                # makes pip's copy subclass the patched class and recurse.
                try:
                    from pip._vendor import truststore
                except ImportError:
                    try:
                        import truststore
                    except ImportError:
                        return

                ssl.SSLContext = truststore.SSLContext
                for name in ("urllib3.util.ssl_", "requests.adapters"):
                    module = sys.modules.get(name)
                    if module is not None:
                        module.SSLContext = truststore.SSLContext
                adapters = sys.modules.get("requests.adapters")
                if adapters is not None and getattr(adapters, "_preloaded_ssl_context", None) is not None:
                    adapters._preloaded_ssl_context = truststore.SSLContext(ssl.PROTOCOL_TLS_CLIENT)

                def _patch_pip_adapters(module):
                    try:
                        insecure_cc = getattr(module, "InsecureCacheControlAdapter", None)
                        insecure_http = getattr(module, "InsecureHTTPAdapter", None)
                        if insecure_cc is None or insecure_http is None:
                            return
                        if getattr(insecure_cc, "_pip_system_certs_patched", False):
                            return
                        base_method = getattr(insecure_http, "get_connection_with_tls_context", None)
                        if base_method is None:
                            return
                        import inspect

                        expected = {"self", "request", "verify", "proxies", "cert"}
                        if set(inspect.signature(base_method).parameters) != expected:
                            return

                        def insecure_get_connection_with_tls_context(
                            self, request, verify, proxies=None, cert=None
                        ):
                            return super(self.__class__, self).get_connection_with_tls_context(
                                request, verify=False, proxies=proxies, cert=cert
                            )

                        insecure_cc.get_connection_with_tls_context = (
                            insecure_get_connection_with_tls_context
                        )
                        insecure_cc._pip_system_certs_patched = True
                        insecure_http.get_connection_with_tls_context = (
                            insecure_get_connection_with_tls_context
                        )
                        insecure_http._pip_system_certs_patched = True
                    except Exception:
                        pass

                class PipSessionFinder:
                    def find_spec(self, name, path=None, target=None):
                        if name != "pip._internal.network.session":
                            return None
                        try:
                            from importlib.machinery import PathFinder

                            spec = PathFinder.find_spec(name, path)
                            if spec is None or spec.loader is None:
                                return None
                            loader = spec.loader
                            original = loader.exec_module

                            def exec_module(module, _original=original):
                                _original(module)
                                _patch_pip_adapters(module)

                            loader.exec_module = exec_module
                            return spec
                        except Exception:
                            return None

                sys.meta_path.insert(0, PipSessionFinder())
            except Exception:
                pass

        class SslFinder:
            # Only processes that import ssl pay for truststore; a script that
            # never touches TLS starts without it.
            armed = True

            def find_spec(self, name, path=None, target=None):
                if name != "ssl" or not self.armed:
                    return None
                self.armed = False
                try:
                    from importlib.machinery import PathFinder

                    spec = PathFinder.find_spec(name, path)
                    if spec is None or spec.loader is None:
                        return None
                    original = spec.loader.exec_module

                    def exec_module(module, _original=original):
                        _original(module)
                        _inject()

                    spec.loader.exec_module = exec_module
                    return spec
                except Exception:
                    return None

        import sys

        sys.meta_path.insert(0, SslFinder())
    except Exception:
        pass
"#;

const PYNVML_STUB: &str = r#"# qx fast Python: behavior-equivalent replacement for NVIDIA's
# _pynvml_redirector. The original imports importlib.abc (and through it
# importlib.resources, pathlib, inspect, shutil) only to install a finder that
# emits deprecation warnings. This version emits the same warnings without
# those imports. If pynvml ever adds real finder logic here, disable
# QX_PYTHON_FAST=off.
import sys
import warnings

PYNVML_MSG = (
    "The pynvml package is deprecated. Please install nvidia-ml-py instead. "
    "If you did not install pynvml directly, please report this to the maintainers of "
    "the package that installed pynvml for you."
)

PYNVML_UTILS_MSG = (
    "The pynvml_utils module is deprecated. The source will remain accessible on "
    "Github at https://github.com/gpuopenanalytics/pynvml/."
)

class PynvmlFinder:
    def __init__(self):
        self.has_warned_pynvml = False
        self.has_warned_pynvml_utils = False

    def find_spec(self, name, path=None, target=None):
        if name.startswith("pynvml") and not self.has_warned_pynvml:
            warnings.warn(PYNVML_MSG, FutureWarning, stacklevel=2)
            self.has_warned_pynvml = True

        if name.startswith("pynvml_utils") and not self.has_warned_pynvml_utils:
            warnings.warn(PYNVML_UTILS_MSG, FutureWarning, stacklevel=2)
            self.has_warned_pynvml_utils = True
        return None

finder = PynvmlFinder()
sys.meta_path.insert(0, finder)
"#;

fn ensure_python_stub(dir: &Path, certs: &str) -> std::io::Result<()> {
    let pkg = dir.join("pip_system_certs");
    let ok = dir.join(".ok");
    if ok.is_file()
        && pkg.join("bootstrap.py").is_file()
        && dir.join("_pynvml_redirector.py").is_file()
    {
        return Ok(());
    }
    std::fs::create_dir_all(&pkg)?;
    write_atomic(&pkg.join("__init__.py"), "")?;
    write_atomic(&pkg.join("bootstrap.py"), certs)?;
    write_atomic(&dir.join("_pynvml_redirector.py"), PYNVML_STUB)?;
    write_atomic(&ok, "")
}

/// Remove retired `python-fast*` stub folders from earlier qx versions, at most once per process.
fn sweep_stale_python_stubs(qx_dir: &Path) {
    static DONE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    DONE.get_or_init(|| {
        let Ok(entries) = std::fs::read_dir(qx_dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else { continue };
            if (s == "python-fast" || s.starts_with("python-fast-"))
                && s != PYTHON_FAST_DIR
                && s != PYTHON_FAST_TLS_DIR
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    });
}

/// Two qx processes running together must never read a half-written file.
pub(crate) fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

fn is_python(program: &str, exe: &Path) -> bool {
    let stem = |p: &Path| {
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        lower
            .strip_suffix(".exe")
            .unwrap_or(&lower)
            .to_string()
    };
    let name = stem(Path::new(program));
    name == "py" || name.starts_with("python") || stem(exe).starts_with("python")
}

#[derive(Clone, Default)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
    pub timed_out: bool,
    /// The 16 MiB capture limit dropped output.
    pub cut: bool,
}

impl Outcome {
    /// Cut short by a cancel or the call's time limit.
    pub fn stopped(self) -> Outcome {
        Outcome { code: 124, timed_out: true, ..self }
    }

    /// Never started: no process slot came free in time.
    pub fn busy(msg: String) -> Outcome {
        Outcome { stderr: msg, ..Outcome::default() }.stopped()
    }
}

/// Child-only defaults for agent work. Never set on qx itself: `npm` chooses
/// its fast path by reading qx's environment, and a user's explicit value wins.
pub(crate) fn apply_child_defaults(cmd: &mut Command, npm: bool) {
    const COMMON: &[(&str, &str)] = &[
        ("CARGO_TERM_COLOR", "never"),
        ("CARGO_TERM_PROGRESS_WHEN", "never"),
        // An agent has no terminal, so a pager or editor prompt is a hang waiting to happen.
        ("GIT_EDITOR", "true"),
        ("GIT_SEQUENCE_EDITOR", "true"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("PIP_DISABLE_PIP_VERSION_CHECK", "1"),
        ("PYTHONIOENCODING", "utf-8"),
    ];
    const NPM: &[(&str, &str)] = &[
        ("NPM_CONFIG_FUND", "false"),
        ("NPM_CONFIG_UPDATE_NOTIFIER", "false"),
    ];
    for (key, value) in COMMON {
        if std::env::var_os(key).is_none() {
            cmd.env(key, value);
        }
    }
    if npm {
        for (key, value) in NPM {
            if std::env::var_os(key).is_none() {
                cmd.env(key, value);
            }
        }
    }
}

/// Put `front` at the head of the child's PATH, in that order, ahead of the inherited folders (a
/// folder already on PATH moves up instead of repeating). One call for all folders: PATH is rebuilt
/// from the inherited one each time, so a second call would drop the first call's folders.
fn prepend_paths(cmd: &mut Command, front: &[std::path::PathBuf]) {
    let key = |d: &std::path::Path| d.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let keys: Vec<String> = front.iter().map(|d| key(d)).collect();
    let mut dirs = front.to_vec();
    dirs.extend(resolve::path_dirs().iter().filter(|d| !keys.contains(&key(d))).cloned());
    if let Ok(path) = std::env::join_paths(dirs) {
        cmd.env("PATH", path);
    }
}

/// PowerShell has no `head`, `tail`, `grep` or `sed`: `cargo build 2>&1 | tail -3; $x = …` finds Git's.
/// Last on PATH, so its aliases and every program found before keep their meaning.
fn add_git_tools_last(cmd: &mut Command) {
    let Some(tools) = resolve::git_root_dir().map(|git| git.join("usr").join("bin")) else { return };
    let dirs = resolve::path_dirs();
    if !dirs.contains(&tools) {
        if let Ok(path) = std::env::join_paths(dirs.iter().chain([&tools])) {
            cmd.env("PATH", path);
        }
    }
}

pub fn build_command(program: &str, args: &[String]) -> Result<Command, String> {
    build_command_at(program, args, None)
}

pub fn build_command_at(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
) -> Result<Command, String> {
    build_command_env(program, args, cwd, &[])
}

/// `build_command_at` for a call that will also get `envs` (`NAME=value` prefixes): a toolchain
/// variable among them must reach rustup's proxy, so the direct-toolchain shortcut stands aside.
pub fn build_command_env(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    envs: &[(String, String)],
) -> Result<Command, String> {
    build_command_in(program, args, cwd, envs, false)
}

/// `build_command_env`, looking in Git's own folders first when `git_first`: Bash's PATH starts with
/// them, so its `tar` and `curl` are Git's and not those of System32.
pub fn build_command_in(
    program: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    envs: &[(String, String)],
    git_first: bool,
) -> Result<Command, String> {
    // `bash` on this PATH is usually the WSL launcher, which fails without a distro; Git Bash is the one meant.
    if matches!(program.to_ascii_lowercase().as_str(), "bash" | "bash.exe" | "sh" | "sh.exe") {
        if let Some(c) = git_bash(args, envs) {
            return Ok(c);
        }
    }
    // dsh's own shell tool is called `pwsh` but runs Windows PowerShell 5.1, and models pass that name
    // on to `program`. Where no real pwsh is installed, the same call means the PowerShell that is.
    if matches!(program.to_ascii_lowercase().as_str(), "pwsh" | "pwsh.exe")
        && resolve::find_on_path("pwsh").is_none()
    {
        return build_command_env("powershell", args, cwd, envs);
    }
    if let Some(script) = powershell_script(program, args) {
        return build_shell_in(&script, "powershell", cwd, envs);
    }
    // A cmdlet is not a CreateProcess target; a `.ps1` is handled by `Target::Ps1`.
    if verb_noun(program) {
        return powershell_call(program, args);
    }
    let npmish = npmish(program);
    if let Some(r) = resolve::rustup_direct(program, args, cwd, envs) {
        let mut c = Command::new(r.exe);
        c.args(args);
        prepare(&mut c);
        prepend_paths(&mut c, std::slice::from_ref(&r.bin));
        c.env("RUSTUP_TOOLCHAIN", &r.toolchain);
        apply_child_defaults(&mut c, npmish);
        return Ok(c);
    }
    // `dir /b`, `del /q`: a cmd.exe internal, or a coreutils twin that reads `/b` as a path.
    // `rmdir /s /q t3`: Git's rmdir reads both switches as paths. Only a one-letter `/x` counts, so `rmdir /c/tmp/x` stays POSIX.
    let rmdir_switch = program.eq_ignore_ascii_case("rmdir")
        && args.iter().any(|a| matches!(a.as_bytes(), [b'/', c] if c.is_ascii_alphabetic()));
    if rmdir_switch
        || (cmd_internal(program)
            && (args.iter().any(|a| a.starts_with('/')) || matches!(resolve::resolve(program, cwd), Target::Missing)))
    {
        let mut line = program.to_string();
        for a in args {
            line.push(' ');
            line.push_str(&cmd_quote(a));
        }
        let mut c = cmd_exe(&line)?;
        prepare(&mut c);
        apply_child_defaults(&mut c, false);
        return Ok(c);
    }
    // `PATH=<dir> tool`: the child gets that PATH instead of qx's, so it is the only place the program is looked up.
    let mut target = match envs.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("PATH")) {
        Some((_, p)) => resolve::resolve_only(program, &std::env::split_paths(p).collect::<Vec<_>>(), cwd),
        None => match git_first.then(|| resolve::git_tool(program)).flatten() {
            Some(exe) => Target::Direct { exe, prefix: Vec::new() },
            None => resolve::resolve(program, cwd),
        },
    };
    // `find src -name x` and `sort -n`: System32 ships unrelated tools under those names
    // with different switches, so a POSIX `-flag` picks Git's binary instead.
    if posix_flags(program, args, cwd) {
        if let Some(exe) = resolve::git_coreutil(program) {
            target = Target::Direct { exe, prefix: Vec::new() };
        }
    } else if !git_first && windows_switches(program, args) {
        if let Some(exe) = system32().map(|d| d.join(program).with_extension("exe")).filter(|e| e.is_file()) {
            target = Target::Direct { exe, prefix: Vec::new() };
        }
    }
    command_for(program, target, args, envs)
}

fn system32() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32"))
}

/// `find /c /v "" a.txt`, `sort /r`, `timeout /t 5`: only the Windows tool has these. An agent started from
/// Git Bash has Git's tools ahead of System32 on PATH, and Git's `find` reads `/c` as the whole C: drive.
fn windows_switches(program: &str, args: &[String]) -> bool {
    let name = program.to_ascii_lowercase();
    let known: &[&str] = match name.strip_suffix(".exe").unwrap_or(&name) {
        "find" => &["/v", "/c", "/n", "/i", "/off", "/offline"],
        "sort" => &["/r", "/reverse", "/o", "/t", "/m", "/l", "/rec"],
        "timeout" => &["/t", "/nobreak"],
        _ => return false,
    };
    args.iter().any(|a| known.iter().any(|k| a.eq_ignore_ascii_case(k)))
}

/// A name Windows also ships, where the arguments show the caller wanted the POSIX tool.
fn posix_flags(program: &str, args: &[String], cwd: Option<&Path>) -> bool {
    match program.to_ascii_lowercase().as_str() {
        "find" | "sort" if args.iter().any(|a| a.len() > 1 && a.starts_with('-')) => true,
        // find.exe takes a quoted string, never a directory: `find logs` is the POSIX walk.
        // `find "err" log.txt` is find.exe even when a folder `err` exists: a later operand that is a file.
        "find" => {
            let at = |a: &String| cwd.map_or_else(|| PathBuf::from(a), |c| c.join(a));
            args.first().is_some_and(|a| !a.starts_with('/') && at(a).is_dir()) && !args[1..].iter().any(|a| at(a).is_file())
        }
        // `timeout 30 git status` runs a command; Windows' `timeout 5`, `timeout /t 5` and `timeout 5 /nobreak` only wait.
        "timeout" => {
            args.len() >= 2 && !args[0].starts_with('/') && !args[1].eq_ignore_ascii_case("/nobreak")
        }
        _ => false,
    }
}

fn npmish(program: &str) -> bool {
    crate::npm::is_npm(program) || crate::npm::is_npx(program)
}

/// One resolved target to the command that runs it. `build_command_at` and the npm fast
/// path share this, so a script step and a direct call cannot drift apart. `envs` are the
/// call's `NAME=value` prefixes, applied by the caller afterwards.
pub fn command_for(program: &str, target: Target, args: &[String], envs: &[(String, String)]) -> Result<Command, String> {
    let npmish = npmish(program);
    match target {
        Target::Direct { exe, prefix } => {
            let node = exe
                .file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case("node.exe"))
                .unwrap_or(false);
            let python = is_python(program, &exe);
            let skip_profile = exe
                .file_stem()
                .is_some_and(|s| s.eq_ignore_ascii_case("powershell"))
                && std::env::var("QX_PS_PROFILE").ok().as_deref() != Some("1")
                && !args.iter().any(|a| a.to_ascii_lowercase().starts_with("-nop"));
            // A venv's `python.exe` is a redirector: it re-execs the base interpreter. Running
            // the base directly with `__PYVENV_LAUNCHER__` set is the same session, one process
            // fewer.
            let venv = crate::python::venv_redirect_env(&exe, envs);
            let program = match &venv {
                Some(v) => v.base.as_path(),
                None => exe.as_path(),
            };
            let mut c = Command::new(program);
            add_args(&mut c, &prefix);
            if skip_profile {
                // A profile adds 300+ ms and can print into the output.
                c.arg("-NoProfile");
            }
            let raw = cmd_c_line(&exe, args);
            if let Some(r) = &raw {
                cmd_fits(r)?;
            }
            match raw {
                // The text after `/c` is a command line: raw, as `cmd_exe` passes it.
                Some(raw) => {
                    use std::os::windows::process::CommandExt;
                    c.raw_arg(raw);
                }
                _ => add_args(&mut c, args),
            }
            prepare(&mut c);
            if let Some(v) = &venv {
                // After `prepare`, which clears the inherited environment: this is what makes
                // the base interpreter report the venv's `sys.prefix` and `sys.executable`.
                c.env("__PYVENV_LAUNCHER__", &v.launcher);
            }
            if node {
                apply_node_cache(&mut c);
            }
            if python {
                apply_python_fast(&mut c);
            }
            if let Some(dirs) = git_dirs_of(&c) {
                // The program was reached past the launcher in Git\cmd, which would have set this PATH.
                prepend_paths(&mut c, &dirs);
            }
            apply_child_defaults(&mut c, npmish);
            Ok(c)
        }
        Target::Shim(p) => {
            // cmd.exe ends the command line at a newline and drops every later argument, exit 0.
            if args.iter().any(|a| a.contains(['\n', '\r'])) {
                return Err(format!(
                    "{program}: a .cmd/.bat file cannot take an argument with a newline (cmd.exe cuts the line there); \
                     put the text in a file and pass the path"
                ));
            }
            let mut line = cmd_quote(&p.to_string_lossy());
            for a in args {
                line.push(' ');
                line.push_str(&cmd_quote(a));
            }
            let mut c = cmd_exe(&line)?;
            prepare(&mut c);
            apply_python_fast(&mut c);
            apply_node_cache(&mut c);
            apply_child_defaults(&mut c, npmish);
            Ok(c)
        }
        Target::Ps1(p) => {
            let mut c = Command::new("powershell.exe");
            let path = p.to_string_lossy().into_owned();
            c.args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                path.as_str(),
            ]);
            c.args(args);
            prepare(&mut c);
            apply_python_fast(&mut c);
            apply_node_cache(&mut c);
            apply_child_defaults(&mut c, npmish);
            Ok(c)
        }
        Target::Missing => Err(not_found(program)),
    }
}

/// `cmd [/d] [/s] [/q] /c|/k <text>`: the raw argument string cmd.exe needs. Rust's own quoting turns
/// every inner quote into `\"`, which cmd prints literally. A single text argument is the command line
/// as written; several are joined, with all but the first quoted when they need it.
fn cmd_c_line(exe: &Path, args: &[String]) -> Option<String> {
    if !exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("cmd")) {
        return None;
    }
    let mut i = 0;
    while args.get(i).is_some_and(|a| ["/d", "/s", "/q"].iter().any(|f| a.eq_ignore_ascii_case(f))) {
        i += 1;
    }
    let mode = args.get(i).filter(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"))?;
    let rest = &args[i + 1..];
    if rest.is_empty() || rest.iter().any(|a| a.contains(['\n', '\r', '\0'])) {
        return None;
    }
    Some(format!("/d /s {mode} \"{}\"", cmd_line_text(rest)))
}

/// The line `cmd /c` runs for these arguments: a single one is that line as written, several are joined again, with
/// quotes around those that need them (`rd /s /q "C:\Program Files"`). The guard judges this same text.
pub(crate) fn cmd_line_text(args: &[String]) -> String {
    match args {
        [one] => one.clone(),
        many => many
            .iter()
            .enumerate()
            .map(|(n, a)| if n == 0 { a.clone() } else { quote_for_cmd_line(a) })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// `cmd_quote` for a word of a `cmd /c` line the caller wrote: quote what needs it, but leave `%VAR%`
/// alone, since cmd expands it there (the single-argument form already does).
fn quote_for_cmd_line(s: &str) -> String {
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || "&|<>^()\"".contains(c)) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// The message for a program that could not be resolved. A built-in that declined its
/// arguments is not a typo, so the message says so and names where qx looked.
pub fn not_found(program: &str) -> String {
    if crate::builtin::is_builtin(program) {
        format!(
            "command not found: {program} (the qx built-in does not support these arguments, and no {program}.exe is on PATH or in Git for Windows usr\\bin)"
        )
    } else {
        format!("command not found: {program}")
    }
}

fn cmd_internal(program: &str) -> bool {
    ["dir", "type", "del", "erase", "copy", "move"].iter().any(|n| program.eq_ignore_ascii_case(n))
}

/// Git Bash with `args`, for a call that will also get `envs`. `bin\bash.exe` is a launcher that sets a few variables
/// and starts `usr\bin\bash.exe`; doing that here saves a process. The launcher's own options (`--cd=`, `--no-cd`, ..), made
/// for shortcuts on the desktop, are not read here: Bash refuses them.
fn git_bash<S: AsRef<std::ffi::OsStr> + AsRef<str>>(args: &[S], envs: &[(String, String)]) -> Option<Command> {
    let launcher = resolve::git_bash()?;
    let root = launcher.parent()?.parent()?;
    let bash = root.join("usr").join("bin").join("bash.exe");
    // `envs` are laid over the variables set here. The launcher would work on them: a PATH of the call's own still gets
    // Git's folders in front.
    let theirs = |key: &str| resolve::LAUNCHER_VARS.iter().any(|v| v.eq_ignore_ascii_case(key));
    let direct = bash.is_file() && !envs.iter().any(|(key, _)| theirs(key));
    let mut c = Command::new(if direct { &bash } else { &launcher });
    add_args(&mut c, args);
    prepare(&mut c);
    if direct {
        let path = c.get_envs().find(|(key, _)| *key == "PATH").and_then(|(_, path)| path.map(OsString::from));
        c.envs(resolve::git_launcher_env(root, &|key| if key == "PATH" { path.clone() } else { std::env::var_os(key) }));
    }
    apply_python_fast(&mut c);
    apply_node_cache(&mut c);
    apply_child_defaults(&mut c, false);
    Some(c)
}

/// The folders of Git for Windows that belong on the PATH of `cmd`, a program from one of them.
fn git_dirs_of(cmd: &Command) -> Option<[PathBuf; 2]> {
    let named = |p: &Path, n: &str| p.file_name().is_some_and(|f| f.eq_ignore_ascii_case(n));
    let bin = Path::new(cmd.get_program()).parent().filter(|p| named(p, "bin"))?;
    let (folder, root) = (bin.parent()?, bin.parent()?.parent()?);
    if named(folder, "usr") {
        return Some(resolve::git_dirs(root));
    }
    // An MSYS2 toolchain has such a folder too. Its `make` must not find `sh` on this PATH: it would run a Makefile
    // written for cmd with it.
    let git = resolve::GIT_FLAVORS.iter().any(|f| named(folder, f) && resolve::is_git_flavor(root, f));
    git.then(|| [bin.to_path_buf(), root.join("usr").join("bin")])
}

/// Appends `args` so the program parses them back unchanged. `Command` quotes for the MSVC
/// runtime; an MSYS/Cygwin program reads its command line by other rules (`msys_quote`).
fn add_args<S: AsRef<str>>(c: &mut Command, args: &[S]) {
    if args.iter().any(|a| msys_quote(a.as_ref()).is_some()) && msys_runtime(Path::new(c.get_program())) {
        use std::os::windows::process::CommandExt;
        for a in args {
            match msys_quote(a.as_ref()) {
                Some(q) => c.raw_arg(q),
                None => c.arg(a.as_ref()),
            };
        }
        return;
    }
    c.args(args.iter().map(AsRef::as_ref));
}

/// Git's `usr\bin` tools link `msys-2.0.dll`; its `bin\bash.exe` and `bin\sh.exe` are launchers
/// that pass their command line on to `usr\bin`.
pub(crate) fn msys_runtime(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    let shell = exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("bash") || s.eq_ignore_ascii_case("sh"));
    dir.join("msys-2.0.dll").is_file()
        || dir.join("cygwin1.dll").is_file()
        || (shell && dir.join(r"..\usr\bin\msys-2.0.dll").is_file())
}

/// `a` quoted for an MSYS/Cygwin program, or `None` when `Command`'s quoting already survives.
/// Started from a Windows process, that runtime re-parses its command line: `'` quotes too,
/// `\"` outside quotes keeps the backslash, a word holding `* ? [ { ( "` or a leading `~` is
/// globbed (`a{2}` becomes `a2`, `\\` becomes `\`), and a leading `@` names a response file.
/// Inside double quotes only `\\` and `\"` are escapes.
fn msys_quote(a: &str) -> Option<String> {
    const RISKY: [char; 13] = [' ', '\t', '\n', '\r', '"', '\'', '*', '?', '[', '{', '}', '(', ')'];
    // shortcut: a drive path (`C:\a b`) keeps `Command`'s quoting, whose backslashes MSYS reads
    // literally, so one holding `"` or ending in `\` still arrives mangled; quote it here if seen.
    // `C:`, `C:\x`, `C:/x`; not a sed script such as `s:a{2}:b:`.
    let b = a.as_bytes();
    let drive = b.len() > 1 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b.get(2), None | Some(b'\\' | b'/'));
    if drive || !(a.starts_with(['~', '@']) || a.contains(RISKY)) {
        return None;
    }
    let mut q = String::with_capacity(a.len() + 2);
    q.push('"');
    for ch in a.chars() {
        if matches!(ch, '"' | '\\') {
            q.push('\\');
        }
        q.push(ch);
    }
    q.push('"');
    Some(q)
}

/// `cmd.exe` folds a line over ~8 KiB into "The command line is too long."
const CMD_LINE_CAP: usize = 8_000;

/// Every line cmd.exe gets passes here: past its limit the rest of the line, arguments included, is lost.
fn cmd_fits(line: &str) -> Result<(), String> {
    let n = line.encode_utf16().count();
    if n > CMD_LINE_CAP {
        return Err(format!(
            "command line is {n} characters; cmd.exe stops near {CMD_LINE_CAP}. \
             Put the long text in a file and pass its path, or call a real executable with `program` + `args`"
        ));
    }
    Ok(())
}

/// Git Bash eats the `\` of an unquoted Windows path: `rm -rf .\cache` deletes `.cache`,
/// `cat C:\a\b` opens `C:ab`, `rm out\*` removes nothing. Turn the `\` of a path-shaped
/// word (`X:\..`, `.\..`, `..\..`, `name\name`, `dir\*`) into `/` before the line reaches bash.
/// Quoted text, `\\`, `\$`, `\"`, `\ ` and the like stay as typed, and so does a word that
/// already has a `/` (a sed script, `a\.b/c`) unless it starts with a drive, `.\` or `..\`.
/// A `\` before `* ? [ { . _ - ~` in any other word is an escape (`find -name foo\*`,
/// `echo a\.b`) unless the text before it is a folder under `cwd` (`out\*`, `dir\.git`).
/// Heredocs and `$'..'` are left alone: their text is data.
pub fn slash_windows_paths<'a>(line: &'a str, cwd: Option<&Path>) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    // A char that can follow a path's `\` (every other escape, `\$ \" \<space>`, is kept).
    fn path_next(c: char) -> bool {
        c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '*' | '?' | '[' | '{' | '~')
    }
    // (char, true when it is bare text of the word: the only place a `\` may be rewritten)
    fn flush(word: &mut Vec<(char, bool)>, out: &mut String, cwd: Option<&Path>) {
        let bare = |i: usize| word.get(i).is_some_and(|&(_, b)| b);
        let is = |i: usize, ch: char| bare(i) && word[i].0 == ch;
        let drive = bare(0)
            && bare(1)
            && bare(2)
            && word[0].0.is_ascii_alphabetic()
            && word[1].0 == ':'
            && matches!(word[2].0, '\\' | '/');
        let anchored = drive || (is(0, '.') && (is(1, '\\') || (is(1, '.') && is(2, '\\'))));
        let convert = anchored || !word.iter().any(|&(c, b)| b && c == '/');
        let is_dir = |p: &str| {
            !p.is_empty() && cwd.map_or_else(|| Path::new(p).is_dir(), |d| d.join(p).is_dir())
        };
        let mut so_far = String::new(); // the word as written to `out`
        for i in 0..word.len() {
            let (c, b) = word[i];
            let hit = convert
                && b
                && c == '\\'
                && i > 0
                && bare(i - 1)
                && (word[i - 1].0.is_alphanumeric() || matches!(word[i - 1].0, '.' | '_' | '-' | ':' | '~'))
                && (anchored || word.get(i + 1).is_some_and(|w| w.0.is_alphanumeric()) || is_dir(&so_far));
            let ch = if hit { '/' } else { c };
            out.push(ch);
            so_far.push(ch);
        }
        word.clear();
    }
    if !line.contains('\\') || line.contains("<<") || line.contains("$'") {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut word: Vec<(char, bool)> = Vec::new();
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                word.push((c, false));
                for q in it.by_ref() {
                    word.push((q, false));
                    if q == '\'' {
                        break;
                    }
                }
            }
            '"' => {
                word.push((c, false));
                while let Some(q) = it.next() {
                    word.push((q, false));
                    if q == '\\' {
                        if let Some(e) = it.next() {
                            word.push((e, false));
                        }
                    } else if q == '"' {
                        break;
                    }
                }
            }
            '\\' => match it.next() {
                Some(e) if path_next(e) => {
                    word.push((c, true));
                    word.push((e, true));
                }
                Some(e) => {
                    word.push((c, false));
                    word.push((e, false));
                }
                None => word.push((c, false)),
            },
            c if c.is_whitespace() || matches!(c, '|' | '&' | ';' | '(' | ')' | '<' | '>') => {
                flush(&mut word, &mut out, cwd);
                out.push(c);
            }
            _ => word.push((c, true)),
        }
    }
    flush(&mut word, &mut out, cwd);
    Cow::Owned(out)
}

/// What a `^` in front of it makes plain text for cmd.
const CARET_ESCAPES: &str = "&|<>()%\"\n";

/// Whether each unquoted `^` of `line` is text (`HEAD^`, `HEAD^{tree}`, `^main`) and none is cmd's escape (`^&`).
pub(crate) fn caret_is_text(line: &str) -> bool {
    line.contains('^') && {
        let code = Scan::of(line).code;
        let mut after = code.split('^').skip(1).peekable();
        after.peek().is_some() && after.all(|rest| !rest.starts_with(|c| CARET_ESCAPES.contains(c)))
    }
}

/// `line` for cmd.exe, which drops a `^` in front of text: `git show HEAD^` would answer for HEAD. Quotes around the word
/// keep it, also in a pipe, where cmd reads the line twice. cmd's own `echo` and `set` would print the quotes, and `call`
/// doubles a `^` in them: there `^^` stands for it. A word with cmd's escape in it (`^&`) stays as it is.
fn quote_carets(line: &str) -> std::borrow::Cow<'_, str> {
    if !line.contains('^') {
        return line.into();
    }
    let (mut out, mut rest) = (String::with_capacity(line.len() + 8), line);
    // Whether the next word names a command, and whether the command is one of the three.
    let (mut starts, mut own) = (true, false);
    while !rest.is_empty() {
        let (len, caret) = cmd_word(rest);
        let (word, after) = rest.split_at(len);
        if starts && !word.is_empty() {
            own = ["echo", "set", "call"].iter().any(|c| word.trim_start_matches('@').eq_ignore_ascii_case(c));
            starts = false;
        }
        // The two sides of `if a==b` are compared with their quotes; `\"` is a quote the program is to see.
        if !caret || word.contains("==") || word.contains("\\\"") || own && word.contains('"') {
            out += word;
        } else if own {
            out += &word.replace('^', "^^");
        } else {
            let text = word.replace('"', "");
            // `\"` would not end the word.
            let slashes = text.len() - text.trim_end_matches('\\').len();
            out += &format!("\"{text}{}\"", "\\".repeat(slashes));
        }
        let end = after.chars().next();
        out.extend(end);
        starts |= end.is_some_and(|c| "&|()\n".contains(c));
        rest = &after[end.map_or(0, char::len_utf8)..];
    }
    out.into()
}

/// How long the word at the start of `line` is as cmd reads it, and whether it holds a `^` that is text and none that is
/// cmd's escape.
fn cmd_word(line: &str) -> (usize, bool) {
    let (mut quoted, mut text, mut escape) = (false, false, false);
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '^' if chars.peek().is_some_and(|(_, next)| CARET_ESCAPES.contains(*next)) => {
                escape = true;
                chars.next();
            }
            '^' => text = true,
            _ if c.is_whitespace() || "&|<>()".contains(c) => return (i, text && !escape),
            _ => {}
        }
    }
    (line.len(), text && !escape)
}

pub fn build_shell(command: &str, shell: &str) -> Result<Command, String> {
    build_shell_in(command, shell, None, &[])
}

/// `build_shell` for a command that will run in `cwd` (None: qx's own folder).
pub fn build_shell_in(command: &str, shell: &str, cwd: Option<&Path>, envs: &[(String, String)]) -> Result<Command, String> {
    match shell_for(command, shell) {
        "bash" => {
            // `ls | head` has no cmd.exe equivalent: bash is the only shell that runs it.
            git_bash(&["-c", slash_windows_paths(command, cwd).as_ref()], envs).ok_or_else(|| {
                "this line needs a POSIX utility (ls/cat/grep/head…), but Git Bash was not found; \
                 pass `program` + `args`, or install Git for Windows"
                    .to_string()
            })
        }
        "cmd" => {
            if command.trim_end().contains('\n') {
                return Err("cmd.exe runs only the first line of a multi-line command; use shell=powershell or one line".to_string());
            }
            // Who asks for cmd by name gets cmd's `^`.
            let by_name = ["cmd", "cmd.exe"].iter().any(|name| shell.trim().eq_ignore_ascii_case(name));
            let mut c = cmd_exe(&if by_name { command.into() } else { quote_carets(command) })?;
            prepare(&mut c);
            let windows_twin = segments(&Scan::of(command).code).iter().flat_map(|seg| seg.split('&')).any(|seg| {
                let words: Vec<String> = seg.split_whitespace().map(str::to_string).collect();
                // Any word: `if exist a.txt sort /r a.txt`.
                (0..words.len()).any(|i| windows_switches(&words[i], &words[i + 1..]) && !posix_flags(&words[i], &words[i + 1..], cwd))
            });
            if let Some(dir) = system32().filter(|_| windows_twin) {
                prepend_paths(&mut c, &[dir]);
            }
            apply_python_fast(&mut c);
            apply_node_cache(&mut c);
            apply_child_defaults(&mut c, false);
            Ok(c)
        }
        "powershell" => {
            // The prelude keeps piped output UTF-8 and drops progress-bar noise.
            // Own line, so parse errors point at the command, not the prelude.
            // -Command folds a failing native exit code to 1; hand the real one back. Only when
            // the last statement failed: `git diff --quiet; echo done` succeeds, as cold. And only
            // when no PowerShell error came after it: `cmd /c exit 7; Get-Item missing` is the cmdlet's 1.
            Ok(powershell(format!(
                "$ProgressPreference='SilentlyContinue';try{{[Console]::OutputEncoding=[Text.Encoding]::UTF8;$OutputEncoding=[Text.UTF8Encoding]::new($false)}}catch{{}};$qxe=$Error.Count\n{command}\n$qxok=$?;if(!$qxok){{if($LASTEXITCODE -and $Error.Count -eq $qxe){{exit $LASTEXITCODE}};exit 1}}"
            )))
        }
        // `shell_for` names nothing else.
        _ => Err("shell=none needs program+args".to_string()),
    }
}

/// The user's profile costs 300+ ms and changes output. `-NonInteractive` turns a prompt into an
/// error instead of a hang. Not `-EncodedCommand`: with captured output it writes errors as CLIXML.
const PS_FLAGS: [&str; 4] = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"];

/// The one way qx starts powershell.exe, so a parked one (see `warm`) matches a cold one.
fn powershell(script: String) -> Command {
    let mut c = Command::new("powershell.exe");
    c.args(PS_FLAGS).arg(script);
    prepare(&mut c);
    add_git_tools_last(&mut c);
    apply_python_fast(&mut c);
    apply_node_cache(&mut c);
    apply_child_defaults(&mut c, false);
    c
}

/// The script of `powershell [-NoProfile …] -Command <script>`, when nothing else is asked of that
/// PowerShell: qx then runs it as it runs any PowerShell line, on the parked host. Another switch
/// (`-ExecutionPolicy`, `-File`, `-Version`) or a script on stdin (`-`) needs a process of its own.
fn powershell_script(program: &str, args: &[String]) -> Option<String> {
    if !["powershell", "powershell.exe"].iter().any(|n| program.eq_ignore_ascii_case(n))
        || std::env::var("QX_PS_PROFILE").ok().as_deref() == Some("1")
    {
        return None;
    }
    let is = |a: &str, names: &[&str]| names.iter().any(|n| a.eq_ignore_ascii_case(n));
    let at = args.iter().position(|a| !is(a, &["-NoProfile", "-nop", "-NoLogo", "-NonInteractive", "-noni"]))?;
    let script = args[at + 1..].join(" ");
    (is(&args[at], &["-Command", "-c"]) && !script.trim().is_empty() && script != "-").then_some(script)
}

/// The one way qx starts cmd.exe. The line goes in as raw command-line text: `Command`'s own
/// quoting turns inner quotes into `\"`, which cmd hands to node/python as literal backslashes.
/// `/s` plus the outer quotes make cmd strip exactly that outer pair, so a quoted
/// `"C:\Program Files\x.exe" "a b"` survives.
fn cmd_exe(line: &str) -> Result<Command, String> {
    cmd_fits(line)?;
    let mut c = Command::new("cmd.exe");
    use std::os::windows::process::CommandExt;
    c.raw_arg(format!("/d /s /c \"{line}\""));
    Ok(c)
}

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
struct Scan {
    /// Every quoted word blanked.
    code: String,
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
    fn of(s: &str) -> Scan {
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
fn segments(s: &str) -> Vec<&str> {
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
fn verb_noun(w: &str) -> bool {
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

/// Run a cmdlet given as `program`. Arguments become single-quoted literals, so `$var`,
/// quotes and redirection inside them are never re-evaluated.
fn powershell_call(program: &str, args: &[String]) -> Result<Command, String> {
    let mut script = program.to_string();
    for a in args {
        script.push(' ');
        script.push_str(&ps_quote(a));
    }
    build_shell(&script, "powershell")
}

/// Bare words stay bare (`-Path`, `src`); anything else is single-quoted, the one form
/// PowerShell never expands.
fn ps_quote(s: &str) -> String {
    // `@name` is splatting, so a leading `@` is quoted; one inside a word (`a@b`) is plain.
    let bare = !s.is_empty()
        && !s.starts_with('@')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./\\:@".contains(c));
    if bare {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

fn cmd_quote(s: &str) -> String {
    if s.is_empty() {
        return "\"\"".to_string();
    }
    // A bare `"` must be quoted too: left alone it flips cmd's quote state and a later `&` runs.
    if s.chars()
        .any(|c| c.is_whitespace() || "&|<>^()\"".contains(c))
    {
        // shortcut: a `%VAR%` inside a quoted arg is still expanded by cmd.exe; no escape exists there.
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        // `%^PATH%` names no variable, so cmd leaves it alone, then drops the caret.
        s.replace('%', "%^")
    }
}

pub(crate) const CAPTURE_CAP: usize = 16 * 1024 * 1024;
/// The most `run_piped` holds of the text one stage hands to the next.
pub(crate) const PIPE_CAP: usize = if cfg!(test) { 20 } else { 256 } * 1024 * 1024;

pub(crate) struct Capture {
    data: std::sync::Mutex<Buf>,
    truncated: std::sync::atomic::AtomicBool,
    /// Set by `snapshot`: a daemon still writing to the pipe is drained and discarded, so it
    /// cannot grow a hidden buffer after the call has returned.
    closed: std::sync::atomic::AtomicBool,
    /// Set by `release_reader`: the reader ends before its next read instead of starting one.
    stop: std::sync::atomic::AtomicBool,
}

impl Capture {
    fn new() -> Capture {
        Capture {
            data: std::sync::Mutex::new(Buf::default()),
            truncated: std::sync::atomic::AtomicBool::new(false),
            closed: std::sync::atomic::AtomicBool::new(false),
            stop: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// The first bytes up to the head budget, then a ring of the newest ones: a huge log's final error
/// or summary is at its end, so a cut keeps both ends and drops the middle.
#[derive(Default)]
struct Buf {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: usize,
}

/// `capture_from_cap` for a stream that may have gone elsewhere: that one is empty and already done.
fn capture(pipe: Option<PipeEnd>, cap: usize, lines: Option<usize>) -> (std::sync::Arc<Capture>, mpsc::Receiver<PipeEnd>) {
    match pipe {
        Some(p) => capture_lines(p, cap, lines.unwrap_or(usize::MAX)),
        None => (std::sync::Arc::new(Capture::new()), mpsc::channel().1),
    }
}

/// Read `r` on a thread of its own. The receiver gets `r` back when the reading ends, so the pipe
/// stays open until the caller drops it (or hands it on, see `release_reader`).
#[cfg(test)]
fn capture_from_cap<R: Read + Send + 'static>(r: R, cap: usize) -> (std::sync::Arc<Capture>, mpsc::Receiver<R>) {
    capture_lines(r, cap, usize::MAX)
}

/// `capture_from_cap` that keeps the first `lines` only and then closes `r`, which nobody gets back.
fn capture_lines<R: Read + Send + 'static>(
    mut r: R,
    cap: usize,
    mut lines: usize,
) -> (std::sync::Arc<Capture>, mpsc::Receiver<R>) {
    let sink = std::sync::Arc::new(Capture::new());
    let shared = sink.clone();
    let (tx, rx) = mpsc::channel();
    let tail_cap = cap / 16;
    let head_cap = cap - tail_cap;
    std::thread::spawn(move || {
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if shared.stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            match r.read(&mut chunk) {
                Ok(0) => break,
                Ok(mut n) => {
                    if lines < usize::MAX {
                        for (i, _) in chunk[..n].iter().enumerate().filter(|(_, c)| **c == b'\n') {
                            lines -= 1;
                            if lines == 0 {
                                n = i + 1;
                                break;
                            }
                        }
                    }
                    let Ok(mut b) = shared.data.lock() else {
                        break;
                    };
                    if shared.closed.load(std::sync::atomic::Ordering::Relaxed) {
                        continue; // keep draining so the writer never blocks, but keep nothing
                    }
                    let take = n.min(head_cap.saturating_sub(b.head.len()));
                    b.head.extend_from_slice(&chunk[..take]);
                    if take < n {
                        b.tail.extend(&chunk[take..n]);
                        let excess = b.tail.len().saturating_sub(tail_cap);
                        if excess > 0 {
                            shared.truncated.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        b.tail.drain(..excess);
                        b.dropped += excess;
                    }
                    if lines == 0 {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(r);
    });
    (sink, rx)
}

/// How many bytes at the end of `b` begin a UTF-8 character that does not finish there.
fn unfinished_char(b: &[u8]) -> usize {
    let cont = b.iter().rev().take(3).take_while(|&&x| x & 0xC0 == 0x80).count();
    let Some(&lead) = b.len().checked_sub(cont + 1).map(|i| &b[i]) else { return 0 };
    let need = match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    };
    if cont + 1 < need { cont + 1 } else { 0 }
}

/// What a running command has written so far, readable while it runs (unlike `snapshot`, which
/// ends the capture). A background job shows this to the model before the command is done.
pub(crate) struct Progress {
    out: std::sync::Arc<Capture>,
    err: std::sync::Arc<Capture>,
}

impl Progress {
    /// The last `max_bytes` of each stream, cut at a character boundary, as text.
    pub(crate) fn peek(&self, max_bytes: usize) -> (String, String) {
        (peek_tail(&self.out, max_bytes), peek_tail(&self.err, max_bytes))
    }
}

fn peek_tail(c: &Capture, max_bytes: usize) -> String {
    let Ok(b) = c.data.lock() else { return String::new() };
    let mut all: Vec<u8> = Vec::with_capacity((b.head.len() + b.tail.len()).min(max_bytes * 2));
    let total = b.head.len() + b.tail.len();
    let skip = total.saturating_sub(max_bytes);
    all.extend(b.head.iter().chain(b.tail.iter()).skip(skip));
    drop(b);
    // Start on a character boundary.
    let lead = all.iter().take(3).take_while(|&&x| x & 0xC0 == 0x80).count();
    all.drain(..lead);
    let open = unfinished_char(&all);
    all.truncate(all.len() - open);
    decode_output(all)
}

type ProgressSlot = std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<Progress>>>>;

thread_local! {
    /// Where `collect` publishes a running command's `Progress`: set by the MCP runner thread of a
    /// call that may become a background job.
    static PROGRESS_SLOT: std::cell::RefCell<Option<ProgressSlot>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn set_progress_slot(slot: Option<std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<Progress>>>>>) {
    PROGRESS_SLOT.with(|p| *p.borrow_mut() = slot);
}

/// Closing line of a stream the capture limit cut. The end is kept (`Buf`), so say the middle is
/// what is missing: "truncated" read as "the final lines are gone".
fn cut_note(stream: &str) -> String {
    format!("\n[qx] {stream} over the 16 MiB capture limit: start and end kept, middle omitted\n")
}

fn snapshot(c: &Capture) -> (Vec<u8>, bool) {
    let data = match c.data.lock() {
        Ok(mut b) => {
            c.closed.store(true, std::sync::atomic::Ordering::Relaxed);
            let mut head = std::mem::take(&mut b.head);
            let mut tail: Vec<u8> = b.tail.drain(..).collect();
            let mut dropped = std::mem::take(&mut b.dropped);
            if dropped > 0 && !tail.is_empty() {
                // Resume at a line start, so the first kept line is whole.
                if let Some(nl) = tail.iter().take(4096).position(|&x| x == b'\n') {
                    tail.drain(..=nl);
                    dropped += nl + 1;
                }
                // Else cut on character boundaries: one split character makes `decode_output`
                // read the whole line in the console page, valid UTF-8 included.
                let lead = tail.iter().take(3).take_while(|&&x| x & 0xC0 == 0x80).count();
                tail.drain(..lead);
                let open = unfinished_char(&head);
                head.truncate(head.len() - open);
                dropped += lead + open;
                if !head.ends_with(b"\n") {
                    head.push(b'\n');
                }
                head.extend_from_slice(format!("[qx] {dropped} bytes omitted (capture limit)\n").as_bytes());
            }
            head.extend_from_slice(&tail);
            head
        }
        Err(_) => Vec::new(),
    };
    (
        data,
        c.truncated.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// A child's output. UTF-8 (and UTF-16 with a BOM) as `decode`; a line that is not valid UTF-8
/// came from a tool writing in the console's code page (`dir`, `tree`, localized errors), so it is
/// decoded in that page instead of turning into U+FFFD. Valid UTF-8 lines are never re-read, and a
/// line with other whole UTF-8 characters in it was only cut inside one (`cut -b`, `head -c`).
pub(crate) fn decode_output(bytes: Vec<u8>) -> String {
    if crate::fsops::is_utf16(&bytes) {
        return decode(&bytes);
    }
    let bytes = match String::from_utf8(bytes) {
        Ok(mut s) => {
            if s.contains('\0') {
                s.retain(|c| c != '\0');
            }
            return s;
        }
        Err(e) => e.into_bytes(),
    };
    let mut out = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        match std::str::from_utf8(line) {
            Ok(s) => out.push_str(s),
            Err(_) if line.utf8_chunks().any(|c| !c.valid().is_ascii()) => out.push_str(&String::from_utf8_lossy(line)),
            Err(_) => out.push_str(&std_handles::from_console_page(line)),
        }
    }
    if out.contains('\0') {
        out.retain(|c| c != '\0');
    }
    out
}

/// Make qx's own stdin/stdout/stderr non-inheritable, once at start-up: every child would otherwise
/// inherit them, and a daemon it starts (`start /b server`) would hold an MCP client's pipe open
/// after qx exits. `Stdio::inherit` still works: std hands the child its own duplicate.
pub fn seal_std_handles() {
    std_handles::seal();
}

mod std_handles {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        #[cfg(test)]
        fn GetHandleInformation(h: *mut c_void, flags: *mut u32) -> i32;
        fn SetHandleInformation(h: *mut c_void, mask: u32, flags: u32) -> i32;
        fn GetOEMCP() -> u32;
        fn GetConsoleOutputCP() -> u32;
        fn MultiByteToWideChar(page: u32, flags: u32, src: *const u8, src_len: i32, dst: *mut u16, dst_len: i32) -> i32;
    }

    const HANDLE_FLAG_INHERIT: u32 = 1;

    pub fn seal() {
        for (_, which) in STD {
            if let Some(h) = handle(which) {
                // SAFETY: `h` is a live std handle; clearing a flag cannot invalidate it.
                unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
            }
        }
    }

    /// Bytes in the console's output code page (qx's own console, else the system OEM page).
    pub fn from_console_page(bytes: &[u8]) -> String {
        // SAFETY: no preconditions.
        let page = match unsafe { GetConsoleOutputCP() } {
            0 | 65001 => oem_code_page(),
            p => p,
        };
        let Ok(len) = i32::try_from(bytes.len()) else {
            return String::from_utf8_lossy(bytes).into_owned();
        };
        // SAFETY: a size query (null destination); `bytes` is valid for `len` bytes.
        let need = unsafe { MultiByteToWideChar(page, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
        if need <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; need as usize];
        // SAFETY: `wide` holds exactly `need` u16s, the size the query returned.
        let got = unsafe { MultiByteToWideChar(page, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), need) };
        if got <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&wide[..got as usize])
    }

    pub const STD: [(&str, u32); 3] = [("stdin", -10i32 as u32), ("stdout", -11i32 as u32), ("stderr", -12i32 as u32)];

    pub fn handle(which: u32) -> Option<*mut c_void> {
        // SAFETY: GetStdHandle has no preconditions.
        let h = unsafe { GetStdHandle(which) };
        (!h.is_null() && h as isize != -1).then_some(h)
    }

    /// Each valid std handle and whether a child would inherit it.
    #[cfg(test)]
    pub fn inheritable() -> Vec<(&'static str, bool)> {
        STD.iter()
            .filter_map(|(name, which)| {
                let h = handle(*which)?;
                let mut flags = 0u32;
                // SAFETY: `h` is a live std handle and `flags` a valid out-pointer.
                (unsafe { GetHandleInformation(h, &mut flags) } != 0).then_some((*name, flags & 1 != 0))
            })
            .collect()
    }

    pub fn oem_code_page() -> u32 {
        // SAFETY: no preconditions.
        unsafe { GetOEMCP() }
    }
}

mod job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, code: u32) -> i32;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;

    /// JOBOBJECT_EXTENDED_LIMIT_INFORMATION; only `limit_flags` is ever set.
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        per_process_time: i64,
        per_job_time: i64,
        limit_flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    /// Best-effort process-tree container. If qx itself dies mid-command (client closed, killed),
    /// closing the job kills the tree; `release` lifts that once the command ended on its own, so a
    /// background process the command left running on purpose is not disturbed.
    pub struct Job(Handle);

    // A job handle is a kernel handle, valid on any thread; a parked PowerShell's job moves to the caller's.
    unsafe impl Send for Job {}

    impl Job {
        pub fn assign(child: &std::process::Child) -> Option<Job> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                if AssignProcessToJobObject(job, child.as_raw_handle() as Handle) == 0 {
                    CloseHandle(job);
                    return None;
                }
                let job = Job(job);
                job.set_flags(KILL_ON_JOB_CLOSE);
                Some(job)
            }
        }

        fn set_flags(&self, flags: u32) {
            let info = ExtendedLimits { limit_flags: flags, ..Default::default() };
            unsafe {
                SetInformationJobObject(
                    self.0,
                    EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<ExtendedLimits>() as u32,
                );
            }
        }

        pub fn release(&self) {
            self.set_flags(0);
        }

        pub fn terminate(&self, code: u32) {
            unsafe {
                TerminateJobObject(self.0, code);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Block until the child exits or the remaining timeout elapses.
///
/// Polling `try_wait` every 15 ms made short commands (`npm run` scripts,
/// `cmd /c exit`) land on 15 ms boundaries. Waiting on the process handle
/// removes that quantization and wakes as soon as the child is gone.
fn wait_until_exit(child: &std::process::Child, timeout: Option<Duration>) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
    }
    const INFINITE: u32 = u32::MAX;
    let millis = match timeout {
        Some(d) => d.as_millis().min(INFINITE as u128 - 1) as u32,
        None => INFINITE,
    };
    let rc = unsafe { WaitForSingleObject(child.as_raw_handle(), millis) };
    if rc == u32::MAX {
        // WAIT_FAILED: fall back to a short sleep instead of spinning.
        let nap = timeout
            .map(|t| t.min(Duration::from_millis(15)))
            .unwrap_or(Duration::from_millis(15));
        std::thread::sleep(nap);
    }
}

/// Set once by the CLI when its stdin is a pipe or file rather than a terminal.
pub static INHERIT_STDIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Set by the MCP worker running this thread's command; `notifications/cancelled` raises it.
    static CANCEL: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

pub fn set_cancel(flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
    CANCEL.with(|c| *c.borrow_mut() = flag);
}

thread_local! {
    /// When the running call's `timeout_ms` ends, for work done in-process (built-ins).
    static DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

pub fn set_deadline(at: Option<Instant>) {
    DEADLINE.with(|d| d.set(at));
}

/// What is left of the deadline, for the real tool when a built-in used some of the time and then declined.
pub fn time_left() -> Option<Duration> {
    DEADLINE.with(|d| d.get().map(|t| t.saturating_duration_since(Instant::now())))
}

/// The call running on this thread was cancelled or has run out of time: in-process work
/// (a built-in `rm -r`, `cp -r`, `sleep`, a grep walk) stops at its next step.
pub fn should_stop() -> bool {
    CANCEL.with(|c| c.borrow().as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)))
        || DEADLINE.with(|d| d.get().is_some_and(|t| Instant::now() >= t))
}

/// `QX_TRACE=1` prints phase timings to stderr: the first thing to ask when a command
/// feels slow is where its milliseconds went.
pub fn trace(start: Instant, msg: &str) {
    if std::env::var_os("QX_TRACE").is_some() {
        eprintln!("[trace] {:>6}ms {msg}", start.elapsed().as_millis());
    }
}

/// Wait up to `within` for the child to be reaped; false means it is still running.
fn reap(child: &mut std::process::Child, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

/// Wait for the child; past `timeout` (or once cancelled) kill its whole tree. Returns (exit code, timed out).
fn wait_or_kill(
    child: &mut std::process::Child,
    job: Option<job::Job>,
    timeout: Option<Duration>,
) -> std::io::Result<(i32, bool)> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if let Some(j) = &job {
                j.release();
            }
            return Ok((status.code().unwrap_or(1), false));
        }
        let remaining = timeout.map(|t| t.saturating_sub(start.elapsed()));
        let cancel = CANCEL.with(|c| c.borrow().clone());
        let cancelled = cancel.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed));
        if cancelled || remaining.is_some_and(|r| r.is_zero()) {
            trace(start, "kill window reached");
            // TerminateJobObject kills the whole tree in one call (~2 ms). taskkill has to be
            // spawned, which costs 0.3-0.5 s with real-time scanners watching - so it is the
            // fallback for when no job object could be assigned, not the first move.
            if let Some(j) = &job {
                j.terminate(124);
                let _ = child.kill();
                if reap(child, Duration::from_millis(250)) {
                    trace(start, "tree dead");
                    return Ok((124, true));
                }
            }
            let pid = child.id();
            // Enumerate the tree while the root is still alive:
            // after the root exits, taskkill can no longer find
            // children such as `ping`.
            let taskkill = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .map(|p| p.join("System32").join("taskkill.exe"))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("taskkill"));
            let mut tk = Command::new(taskkill);
            tk.args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            prepare(&mut tk);
            let _ = tk.status();
            trace(start, "taskkill done");
            if let Some(j) = &job {
                // Catches anything that was created after
                // taskkill took its snapshot.
                j.terminate(124);
            }
            let _ = child.kill();
            // Bounded wait: if a grandchild still holds handles,
            // do not hang the whole qx process.
            reap(child, Duration::from_secs(2));
            trace(start, "tree dead");
            return Ok((124, true));
        }
        // A cancel cannot wake the wait, so a cancellable command is polled.
        let nap = Duration::from_millis(100);
        wait_until_exit(child, if cancel.is_some() { Some(remaining.map_or(nap, |r| r.min(nap))) } else { remaining });
    }
}

/// Where a child's stdout goes.
#[derive(Default)]
pub enum OutTo {
    #[default]
    Capture,
    Null,
    File(std::fs::File),
}

/// Where a child's stderr goes. `Merged` is `2>&1`: the same pipe or file as stdout, so the two
/// arrive in the order they were written.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrTo {
    #[default]
    Capture,
    Null,
    Merged,
}

/// The streams of one child. No `stdin` means none: an MCP server has none to give, and the CLI
/// forwards its own (`echo x | qx grep x`).
#[derive(Default)]
pub struct Io {
    pub stdin: Option<Vec<u8>>,
    pub out: OutTo,
    pub err: ErrTo,
}

type PipeEnd = Box<dyn orphans::Pipe>;

/// A started child and the read ends of the streams it writes to qx.
struct Started {
    child: std::process::Child,
    job: Option<job::Job>,
    out: Option<PipeEnd>,
    err: Option<PipeEnd>,
}

impl Started {
    fn of(mut child: std::process::Child, job: Option<job::Job>) -> Started {
        let out = child.stdout.take().map(|p| Box::new(p) as PipeEnd);
        let err = child.stderr.take().map(|p| Box::new(p) as PipeEnd);
        Started { child, job, out, err }
    }
}

/// One anonymous pipe: its read end, and a write end to hand to a child.
fn pipe() -> std::io::Result<(std::fs::File, std::os::windows::io::OwnedHandle)> {
    use std::ffi::c_void;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn CreatePipe(read: *mut *mut c_void, write: *mut *mut c_void, attrs: *const c_void, size: u32) -> i32;
    }
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both out-pointers are valid; null attributes make handles no child inherits.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 64 * 1024) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreatePipe succeeded, so both are open handles nothing else owns.
    Ok(unsafe { (std::fs::File::from(OwnedHandle::from_raw_handle(read)), OwnedHandle::from_raw_handle(write)) })
}

/// Start `cmd` with `io`. Takes `cmd` by value: it holds qx's copies of the write ends, and a reader
/// sees the end of a pipe only once they are closed.
fn start(mut cmd: Command, io: Io) -> std::io::Result<Started> {
    let mut merged: Option<PipeEnd> = None;
    match (io.out, io.err) {
        (OutTo::File(f), err) => {
            cmd.stderr(match err {
                ErrTo::Capture => Stdio::piped(),
                ErrTo::Null => Stdio::null(),
                ErrTo::Merged => f.try_clone()?.into(),
            });
            cmd.stdout(f);
        }
        (OutTo::Null, err) => {
            cmd.stdout(Stdio::null()).stderr(if err == ErrTo::Capture { Stdio::piped() } else { Stdio::null() });
        }
        (OutTo::Capture, ErrTo::Merged) => {
            let (read, write) = pipe()?;
            cmd.stdout(write.try_clone()?).stderr(write);
            merged = Some(Box::new(read));
        }
        (OutTo::Capture, err) => {
            cmd.stdout(Stdio::piped()).stderr(if err == ErrTo::Null { Stdio::null() } else { Stdio::piped() });
        }
    }
    let feed = io.stdin.is_some();
    cmd.stdin(if feed {
        Stdio::piped()
    } else if INHERIT_STDIN.load(std::sync::atomic::Ordering::Relaxed) {
        Stdio::inherit()
    } else {
        Stdio::null()
    });
    let mut child = cmd.spawn()?;
    drop(cmd);
    let job = job::Job::assign(&child);
    if let (Some(mut stdin), Some(bytes)) = (child.stdin.take(), io.stdin) {
        // On its own thread: a child that prints before it has read everything must not deadlock.
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&bytes);
        });
    }
    let mut started = Started::of(child, job);
    started.out = merged.or(started.out);
    Ok(started)
}

/// Run with captured stdout/stderr. Necessary for compaction and MCP replies.
pub fn run_captured(cmd: Command, timeout: Option<Duration>) -> std::io::Result<Outcome> {
    run_io(cmd, Io::default(), timeout)
}

/// Run `cmd` with its streams where `io` says; what is captured comes back in the `Outcome`.
pub fn run_io(cmd: Command, io: Io, timeout: Option<Duration>) -> std::io::Result<Outcome> {
    let begun = Instant::now();
    if io.stdin.is_none() && matches!(io.out, OutTo::Capture) && io.err == ErrTo::Capture {
        if let Some((child, job)) = warm::take(&cmd) {
            let mut o = collect(Started::of(child, job), timeout, begun)?;
            if !warm::refused(&o) {
                warm::tidy(&mut o.stderr);
                return Ok(o);
            }
            trace(begun, "parked PowerShell refused the script; running it cold");
        }
    }
    let started = start(cmd, io)?;
    collect(started, timeout.map(|t| t.saturating_sub(begun.elapsed())), begun)
}

/// `run_io` for a stage another one reads: its stdout comes back apart from the `Outcome`, as the
/// bytes the program wrote. `None` when they passed `PIPE_CAP`: half a stream must not pass for all of it.
/// With `lines` it is `cmd | head -n <lines>`: the pipe closes after that many. As in a shell, the program
/// then ends at its next write, and one that has other work left finishes it.
pub fn run_piped(cmd: Command, io: Io, lines: Option<usize>, timeout: Option<Duration>) -> std::io::Result<(Outcome, Option<Vec<u8>>)> {
    let begun = Instant::now();
    let started = start(cmd, io)?;
    let (o, bytes, cut) = collect_bytes(started, PIPE_CAP, lines, timeout.map(|t| t.saturating_sub(begun.elapsed())), begun)?;
    Ok((o, (!cut).then_some(bytes)))
}

/// Capture a started child's output until it exits, the timeout passes or the call is cancelled.
/// A stream that went elsewhere reads as empty.
fn collect(started: Started, timeout: Option<Duration>, start: Instant) -> std::io::Result<Outcome> {
    let (mut o, bytes, cut) = collect_bytes(started, CAPTURE_CAP, None, timeout, start)?;
    o.stdout = decode_output(bytes);
    if cut {
        o.stdout.push_str(&cut_note("stdout"));
        o.cut = true;
    }
    Ok(o)
}

/// `collect` with up to `cap` bytes of stdout, or its first `lines`, left as they came, and whether the cap
/// dropped any.
fn collect_bytes(
    started: Started,
    cap: usize,
    lines: Option<usize>,
    timeout: Option<Duration>,
    start: Instant,
) -> std::io::Result<(Outcome, Vec<u8>, bool)> {
    let Started { mut child, job, out, err } = started;
    let pipes = {
        let raw = |p: &Option<PipeEnd>| p.as_ref().map(|p| (**p).as_raw_handle());
        (raw(&out), raw(&err))
    };
    let (out_sink, out_done) = capture(out, cap, lines);
    let (err_sink, err_done) = capture(err, CAPTURE_CAP, None);
    PROGRESS_SLOT.with(|p| {
        if let Some(slot) = p.borrow().as_ref() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(std::sync::Arc::new(Progress { out: out_sink.clone(), err: err_sink.clone() }));
        }
    });

    let (code, timed_out) = wait_or_kill(&mut child, job, timeout)?;
    trace(start, "child reaped");

    // Grandchildren can hold the pipe open; don't block forever, but keep any
    // partial output the readers already captured.
    let drain = Instant::now() + Duration::from_millis(250);
    let out_end = out_done.recv_timeout(drain.saturating_duration_since(Instant::now()));
    let err_end = err_done.recv_timeout(drain.saturating_duration_since(Instant::now()));
    // A reader still waiting would hold its thread for as long as the daemon lives.
    if let (Err(mpsc::RecvTimeoutError::Timeout), Some(pipe)) = (&out_end, pipes.0) {
        release_reader(&out_sink, &out_done, pipe);
    }
    if let (Err(mpsc::RecvTimeoutError::Timeout), Some(pipe)) = (&err_end, pipes.1) {
        release_reader(&err_sink, &err_done, pipe);
    }
    drop((out_end, err_end)); // the pipes whose readers finished close here
    let (so, so_cut) = snapshot(&out_sink);
    let (se, se_cut) = snapshot(&err_sink);

    let mut stderr = decode_output(se);
    if se_cut {
        stderr.push_str(&cut_note("stderr"));
    }

    let o = Outcome { code, stdout: String::new(), stderr, elapsed: start.elapsed(), timed_out, cut: se_cut };
    Ok((o, so, so_cut))
}

/// Free a reader that a background descendant (`start /b server`) keeps waiting on a pipe it
/// holds open: the thread ends, and the pipe goes to the shared drainer, so the daemon can still
/// write to it.
fn release_reader(c: &Capture, done: &mpsc::Receiver<PipeEnd>, pipe: std::os::windows::io::RawHandle) {
    #[link(name = "kernel32")]
    extern "system" {
        fn CancelIoEx(file: *mut std::ffi::c_void, overlapped: *mut std::ffi::c_void) -> i32;
    }
    c.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    // A read the reader starts between two cancels is caught by the next one.
    for _ in 0..40 {
        // SAFETY: the reader owns the pipe until it sends it back, and a sent one waits in `done`,
        // so the handle is open. A null OVERLAPPED cancels every read on it.
        unsafe { CancelIoEx(pipe, std::ptr::null_mut()) };
        match done.recv_timeout(Duration::from_millis(5)) {
            Ok(p) => {
                orphans::adopt(p);
                return;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Pipes a background descendant still holds after its command returned. One thread drains them
/// all and throws the bytes away: the daemon neither blocks on a full pipe nor fails on a closed
/// one. The thread ends with the last pipe; the next orphan starts a new one.
mod orphans {
    use std::ffi::c_void;
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Mutex;
    use std::time::Duration;

    #[link(name = "kernel32")]
    extern "system" {
        fn PeekNamedPipe(pipe: *mut c_void, buf: *mut c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
    }

    pub trait Pipe: Read + AsRawHandle + Send {}
    impl<T: Read + AsRawHandle + Send> Pipe for T {}

    /// The pipes, and whether a thread is draining them.
    static ORPHANS: Mutex<(Vec<Box<dyn Pipe>>, bool)> = Mutex::new((Vec::new(), false));

    pub fn adopt(pipe: Box<dyn Pipe>) {
        let mut o = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
        o.0.push(pipe);
        if !o.1 {
            o.1 = std::thread::Builder::new().name("qx-orphans".into()).spawn(drain).is_ok();
        }
    }

    fn drain() {
        const QUICK: Duration = Duration::from_millis(10);
        let mut buf = vec![0u8; 64 * 1024];
        let mut nap = QUICK;
        loop {
            let mut pipes = {
                let mut o = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
                if o.0.is_empty() {
                    o.1 = false;
                    return;
                }
                std::mem::take(&mut o.0)
            };
            let mut got = false;
            pipes.retain_mut(|p| {
                let mut avail = 0u32;
                let null: *mut c_void = std::ptr::null_mut();
                // SAFETY: `p` owns an open pipe handle; only `avail` is written.
                let open = unsafe { PeekNamedPipe(p.as_raw_handle(), null, 0, null.cast(), &mut avail, null.cast()) } != 0;
                if !open || avail == 0 {
                    return open; // a failed peek: every writer is gone
                }
                got = true;
                // Only what is already there, so the read cannot wait on a quiet daemon.
                let n = buf.len().min(avail as usize);
                matches!(p.read(&mut buf[..n]), Ok(k) if k > 0)
            });
            ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).0.append(&mut pipes);
            // A quiet daemon is polled less often.
            nap = if got { QUICK } else { (nap * 2).min(Duration::from_millis(250)) };
            std::thread::sleep(nap);
        }
    }

    /// No pipe is waiting and no thread is draining.
    #[cfg(test)]
    pub fn idle() -> bool {
        let o = ORPHANS.lock().unwrap_or_else(|e| e.into_inner());
        o.0.is_empty() && !o.1
    }
}

/// One powershell.exe already past its startup (0.3 s idle, seconds on a busy machine), parked
/// on stdin until a call hands it a script. Only a long-lived process (the MCP server) parks
/// one. Each runs one script and exits, so no `$env:`, location or variable outlives its call.
mod warm {
    use super::{job, powershell, Outcome, PS_FLAGS};
    use std::ffi::OsString;
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    static ENABLED: AtomicBool = AtomicBool::new(false);
    static FILLING: AtomicBool = AtomicBool::new(false);
    /// Two, so a burst of calls (a model often fires several) does not meet a cold start on the second.
    static PARKED: Mutex<Vec<Parked>> = Mutex::new(Vec::new());
    const PARKED_TARGET: usize = 2;
    /// Tests share one process: only the thread that turned warm mode on takes the parked
    /// PowerShell, or a test running alongside takes it from the test that checks it.
    #[cfg(test)]
    static OWNER: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

    struct Parked {
        child: Child,
        job: Option<job::Job>,
        /// The environment it started with: only a call that would start the same one may use it.
        env: Vec<(OsString, Option<OsString>)>,
    }

    /// Reads `<cwd>\n<script>\n#qx-end` as UTF-8 from stdin, then runs the script the way
    /// `-Command` would. A missing end marker (qx died mid-write), a bad cwd or a parse error
    /// answers `REFUSED`, and qx runs the script cold, so its error reads exactly as before.
    /// While parked it formats one item: loading the formatting data is most of a first
    /// call's output cost (warm `echo` 187 -> 66 ms, `Get-ChildItem` 263 -> 101 ms).
    const BOOT: &str = "$null=Get-Item -LiteralPath $PSHOME -ErrorAction Ignore|Out-String;$qxr=New-Object IO.StreamReader([Console]::OpenStandardInput(),(New-Object Text.UTF8Encoding $false));$qxs=$qxr.ReadToEnd();$qxr.Dispose()\n\
        if(!$qxs.EndsWith(\"`n#qx-end\")){[Console]::Error.Write('#qx-refused');exit 125}\n\
        $qxd,$qxs=$qxs.Substring(0,$qxs.Length-8) -split \"`n\",2\n\
        try{if($qxd){Set-Location -LiteralPath $qxd -ErrorAction Stop;[Environment]::CurrentDirectory=$qxd};$qxb=[scriptblock]::Create($qxs)}catch{[Console]::Error.Write('#qx-refused');exit 125}\n\
        . $qxb";
    const REFUSED: &str = "#qx-refused";
    /// An error raised at the script's top level points at the bootstrap's last line; a cold
    /// `-Command` prints no position there.
    const BOOT_POSITION: &str = "At line:5 char:1\r\n+ . $qxb\r\n+ ~~~~~~\r\n";

    /// `QX_PS_WARM=off` keeps every PowerShell call cold.
    pub fn enable() {
        if std::env::var("QX_PS_WARM").ok().as_deref() != Some("off") {
            ENABLED.store(true, Ordering::SeqCst);
            // Start the first one now: the first PowerShell call is otherwise always cold.
            #[cfg(not(test))]
            fill();
        }
        #[cfg(test)]
        {
            *OWNER.lock().unwrap() = Some(std::thread::current().id());
        }
    }

    /// Idle refill: a parked PowerShell that died (or was never started) is replaced before a call needs it.
    #[cfg_attr(test, allow(dead_code))] // only the warm-up thread calls it, and tests do not start that
    pub fn top_up() {
        if ENABLED.load(Ordering::Relaxed) {
            if let Ok(mut slot) = PARKED.lock() {
                slot.retain_mut(|p| matches!(p.child.try_wait(), Ok(None)));
            }
            fill();
        }
    }

    fn env_of(cmd: &Command) -> Vec<(OsString, Option<OsString>)> {
        cmd.get_envs().map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string()))).collect()
    }

    /// The parked PowerShell, already running `cmd`'s script in `cmd`'s cwd, when `cmd` is a
    /// plain qx PowerShell call; `None` means start it cold. Every PowerShell call refills the slot.
    pub fn take(cmd: &Command) -> Option<(Child, Option<job::Job>)> {
        if !ENABLED.load(Ordering::Relaxed) || super::INHERIT_STDIN.load(Ordering::Relaxed) {
            return None;
        }
        #[cfg(test)]
        if *OWNER.lock().ok()? != Some(std::thread::current().id()) {
            return None;
        }
        let args: Vec<_> = cmd.get_args().collect();
        if cmd.get_program() != "powershell.exe" || args.len() != 5 || args[..4] != PS_FLAGS {
            return None;
        }
        let script = args[4].to_str()?;
        let dir = match cmd.get_current_dir() {
            None => "",
            // A cwd that is not a directory fails to spawn cold; keep that error.
            Some(d) if d.is_dir() => d.to_str().filter(|d| !d.contains('\n'))?,
            Some(_) => return None,
        };
        let env = env_of(cmd);
        let parked = {
            let mut slot = PARKED.lock().ok()?;
            // Died while parked, or parked with an environment a plain call no longer gets (the
            // Python stub could not be written then): drop it, or every call after starts cold.
            let plain_env = env_of(&powershell(String::new()));
            slot.retain_mut(|p| matches!(p.child.try_wait(), Ok(None)) && (p.env == env || p.env == plain_env));
            // A `NAME=v` prefix changes the environment: that call starts cold, the parked ones wait.
            slot.iter().position(|p| p.env == env).map(|i| slot.remove(i))
        };
        fill();
        let mut parked = parked?;
        let payload = format!("{dir}\n{script}\n#qx-end");
        let mut stdin = parked.child.stdin.take()?;
        // On its own thread: the wait that enforces the timeout must not sit behind a full pipe.
        std::thread::spawn(move || {
            let _ = stdin.write_all(payload.as_bytes());
        });
        Some((parked.child, parked.job))
    }

    /// Park a fresh PowerShell in the background unless one is on its way.
    fn fill() {
        if FILLING.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(|| {
            while PARKED.lock().is_ok_and(|s| s.len() < PARKED_TARGET) {
                let mut c = powershell(BOOT.to_string());
                let env = env_of(&c);
                let Ok(child) = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() else {
                    break;
                };
                let job = job::Job::assign(&child);
                if let Ok(mut slot) = PARKED.lock() {
                    slot.push(Parked { child, job, env });
                }
            }
            FILLING.store(false, Ordering::SeqCst);
        });
    }

    /// The bootstrap turned the script down before running any of it.
    pub fn refused(o: &Outcome) -> bool {
        o.code == 125 && o.stdout.is_empty() && o.stderr == REFUSED
    }

    pub fn tidy(stderr: &mut String) {
        if stderr.contains(BOOT_POSITION) {
            *stderr = stderr.replace(BOOT_POSITION, "");
        }
    }

    #[cfg(test)]
    pub fn parked_pid() -> Option<u32> {
        PARKED.lock().ok()?.first().map(|p| p.child.id())
    }
}

pub use warm::enable as keep_powershell_warm;
pub use warm::top_up as top_up_powershell;

/// Run one `command` through `shell`, with env prefixes, a cwd and one retry for a startup
/// flake that is not the command's fault.
pub fn run_shell(
    command: &str,
    shell: &str,
    envs: &[(String, String)],
    cwd: &Option<PathBuf>,
    timeout: Option<Duration>,
) -> Result<Outcome, String> {
    for attempt in 0..2 {
        let mut cmd = build_shell_in(command, shell, cwd.as_deref(), envs)?;
        apply_envs(&mut cmd, envs);
        apply_cwd(&mut cmd, cwd);
        let out = run_captured(cmd, timeout).map_err(|e| format!("failed to start: {e}"))?;
        if attempt == 0 && msys_startup_flake(&out) {
            continue;
        }
        return Ok(out);
    }
    unreachable!("the loop returns on the second attempt")
}

/// msys bash sometimes cannot create its shared-memory object under a restricted token and
/// dies with 0xC0000142 before running the command. Startup is ~50 ms, so retry once
/// instead of handing the model a cryptic NTSTATUS.
fn msys_startup_flake(o: &Outcome) -> bool {
    const STATUS_DLL_INIT_FAILED: i32 = -1073741502;
    o.code == STATUS_DLL_INIT_FAILED && o.stderr.to_ascii_lowercase().contains("msys")
}

/// Run commands in order and stop at the first failure, like npm's
/// pre/main/post scripts. Output is concatenated; the code is the last one run.
pub fn run_chain(cmds: Vec<Command>, err: ErrTo, timeout: Option<Duration>) -> std::io::Result<Outcome> {
    chain(cmds, timeout, |cmd, left| run_io(cmd, Io { err, ..Io::default() }, left))
}

/// `run_chain` for a pipe, as `run_piped` is `run_io` for one.
pub fn run_chain_piped(cmds: Vec<Command>, err: ErrTo, timeout: Option<Duration>) -> std::io::Result<(Outcome, Option<Vec<u8>>)> {
    let mut all = Some(Vec::new());
    let out = chain(cmds, timeout, |cmd, left| {
        let (o, bytes) = run_piped(cmd, Io { err, ..Io::default() }, None, left)?;
        all = all.take().zip(bytes).map(|(mut all, bytes)| {
            all.extend(bytes);
            all
        });
        Ok(o)
    })?;
    Ok((out, all.filter(|a| a.len() <= PIPE_CAP)))
}

fn chain(
    cmds: Vec<Command>,
    timeout: Option<Duration>,
    mut run: impl FnMut(Command, Option<Duration>) -> std::io::Result<Outcome>,
) -> std::io::Result<Outcome> {
    let start = Instant::now();
    let mut all = Outcome::default();
    for (i, cmd) in cmds.into_iter().enumerate() {
        let o = match run(cmd, timeout.map(|t| t.saturating_sub(start.elapsed()))) {
            Ok(o) => o,
            // Earlier steps already ran: report this one as failed, so no caller falls back to
            // running the whole chain again.
            Err(e) if i > 0 => {
                all.stderr.push_str(&format!("[qx] failed to start: {e}\n"));
                all.code = 1;
                break;
            }
            Err(e) => return Err(e),
        };
        all.stdout.push_str(&o.stdout);
        all.stderr.push_str(&o.stderr);
        all.code = o.code;
        all.timed_out = o.timed_out;
        all.cut |= o.cut;
        if o.code != 0 {
            break;
        }
    }
    all.elapsed = start.elapsed();
    Ok(all)
}

pub fn run_stream(cmd: &mut Command, timeout: Option<Duration>) -> std::io::Result<i32> {
    cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    run_attached(cmd, timeout)
}

/// Start `cmd` with the handles it was given and wait. Its process tree dies with qx (a kill-on-close
/// job), so a caller that is killed on a timeout does not leave the command running.
pub fn run_attached(cmd: &mut Command, timeout: Option<Duration>) -> std::io::Result<i32> {
    let mut child = cmd.spawn()?;
    let job = job::Job::assign(&child);
    Ok(wait_or_kill(&mut child, job, timeout)?.0)
}

pub(crate) fn decode(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let s = String::from_utf8_lossy(bytes);
    if s.contains('\0') { s.replace('\0', "") } else { s.into_owned() }
}

/// `decode` for bytes the caller no longer needs: valid UTF-8 (nearly every file) becomes the string
/// without a second copy.
pub(crate) fn decode_owned(bytes: Vec<u8>) -> String {
    if crate::fsops::is_utf16(&bytes) {
        return decode(&bytes);
    }
    match String::from_utf8(bytes) {
        Ok(mut s) => {
            if s.contains('\0') {
                s.retain(|c| c != '\0');
            }
            s
        }
        Err(e) => decode(e.as_bytes()),
    }
}

/// Give a child the `NAME=value` prefix of its command line. qx's own environment is never touched.
pub fn apply_envs(cmd: &mut Command, envs: &[(String, String)]) {
    let disable_node_cache = envs
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case("QX_NODE_CACHE"))
        .is_some_and(|(_, v)| v.eq_ignore_ascii_case("off"));
    let explicit_node_cache = envs
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("NODE_COMPILE_CACHE"));
    if disable_node_cache && !explicit_node_cache && std::env::var_os("NODE_COMPILE_CACHE").is_none() {
        cmd.env_remove("NODE_COMPILE_CACHE");
    }
    cmd.envs(envs.iter().map(|(k, v)| (k, v)));
    // Git, reached past its launcher, finds no `sh` for an alias or a hook on a PATH of the call's own. The launcher
    // puts Git's folders in front of that one too.
    let own_path = envs.iter().rfind(|(k, _)| k.eq_ignore_ascii_case("PATH"));
    let git = own_path.and_then(|_| git_dirs_of(cmd)).filter(|[bin, _]| Path::new(cmd.get_program()).starts_with(bin));
    if let (Some((_, path)), Some([bin, usr])) = (own_path, git) {
        cmd.env("PATH", format!("{};{};{path}", bin.display(), usr.display()));
    }
}

/// An env prefix `npm::direct` cannot honour, so the command goes to real npm: it reads npm_*
/// settings from the process env, a `PATH=` would replace the PATH it builds (local bins first),
/// and the folders npm and pnpm find their config, cache and global installs in come from qx's
/// own env.
pub fn needs_real_npm(envs: &[(String, String)]) -> bool {
    const FOLDERS: [&str; 7] = ["HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "PREFIX", "XDG_CONFIG_HOME", "PATHEXT"];
    envs.iter().any(|(k, _)| {
        k.to_ascii_lowercase().starts_with("npm_") || k.eq_ignore_ascii_case("PATH") || FOLDERS.iter().any(|f| k.eq_ignore_ascii_case(f))
    })
}

pub fn apply_cwd(cmd: &mut Command, cwd: &Option<PathBuf>) {
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
}

/// Leading `NAME=value` words, read the way POSIX shells do (`CI=1 npm test`),
/// which cmd.exe rejects. Only plain values are peeled: a `$`, `%`, backtick or
/// shell operator in the value stays with the shell. All-assignment input is
/// left whole. shortcut: the env reaches the whole line, not just its first command.
pub fn peel_env(s: &str) -> (Vec<(String, String)>, &str) {
    let mut envs = Vec::new();
    let mut rest = s.trim_start();
    while let Some(eq) = rest.find('=') {
        let name = &rest[..eq];
        if name.is_empty()
            || name.starts_with(|c: char| c.is_ascii_digit())
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            break;
        }
        let after = &rest[eq + 1..];
        let (val, tail) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => match after[1..].find(q) {
                Some(e) => (&after[1..=e], &after[e + 2..]),
                None => break,
            },
            _ => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
        };
        let bare = !after.starts_with(['"', '\'']);
        // `PATH=C:\a;C:\b tool`: `;` is the list separator when every piece is a path, not a second command.
        let path_list = name.eq_ignore_ascii_case("PATH")
            && val.split(';').all(|p| p == "." || (!p.is_empty() && p.contains(['\\', '/', ':'])));
        let bad = |c: char| {
            "$%`&|<>()\n\r".contains(c) || (c == ';' && !path_list) || (bare && "*?\"'".contains(c))
        };
        if val.contains(bad) || !(tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            break;
        }
        envs.push((name.to_string(), val.to_string()));
        rest = tail.trim_start();
    }
    if rest.is_empty() {
        return (Vec::new(), s);
    }
    // `A=1 x && y`: POSIX gives A to x only, but a process env cannot be split over a chain. Bash
    // reads the whole line (`posix_syntax` sends an assignment-led line there), unless PowerShell is the better shell.
    if !envs.is_empty()
        && chain_starts(rest).len() > 1
        && pick_shell(rest) != "powershell"
        && resolve::git_bash().is_some()
    {
        return (Vec::new(), s);
    }
    (envs, rest)
}

/// The pieces of a line between `;`, `&&`, `||`, `&` and newlines outside quotes. A lone `|`, `2>&1`
/// and `&>` do not split.
fn chain_starts(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut out, mut start, mut quote, mut i) = (Vec::new(), 0, None, 0);
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        let width = match (quote, c) {
            (Some(q), _) if c == q => {
                quote = None;
                0
            }
            (Some(_), _) => 0,
            (None, b'"' | b'\'') => {
                quote = Some(c);
                0
            }
            (None, b';' | b'\n') => 1,
            (None, b'&') if next == Some(b'&') => 2,
            (None, b'&')
                if next != Some(b'>') && !matches!(i.checked_sub(1).map(|p| b[p]), Some(b'>' | b'<')) =>
            {
                1
            }
            (None, b'|') if next == Some(b'|') => 2,
            _ => 0,
        };
        if width > 0 {
            out.push(&s[start..i]);
            i += width;
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(&s[start..]);
    out
}

/// `NAME=value` as the first word of a command: a POSIX assignment prefix.
pub(crate) fn assignment_word(w: &str) -> bool {
    w.split_once('=').is_some_and(|(n, _)| {
        !n.is_empty()
            && !n.starts_with(|c: char| c.is_ascii_digit())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Tokenize a command line only when it needs no shell at all.
/// Double quotes group one word and are stripped by both cmd and Git Bash, so
/// `grep -n "fn main" src` still reaches the in-process grep. Returns None for
/// anything one shell would still interpret: single quotes (cmd keeps them),
/// pipes, redirects, globs, variables, escapes, or built-ins only a shell can do (cd).
pub fn split_simple(s: &str) -> Option<(String, Vec<String>)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    const SHELL_ONLY: &[char] = &[
        '\'', '|', '&', '>', '<', ';', '$', '`', '(', ')', '*', '?', '%', '!', '^', '\n', '\r', '{',
    ];
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    // `""` is an empty argument (`git config user.name ""`), not nothing.
    let mut had_quote = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                quoted = !quoted;
                had_quote = true;
            }
            // `\ `, `\'` and `\"` mean shell quoting rules; a lone `\` (C:\Users\x) is literal.
            '\\' => match chars.peek() {
                Some(' ') | Some('\'') | Some('"') | Some('\\') => return None,
                _ => cur.push('\\'),
            },
            c if SHELL_ONLY.contains(&c) => return None,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() || had_quote {
                    tokens.push(std::mem::take(&mut cur));
                }
                had_quote = false;
            }
            c => cur.push(c),
        }
    }
    if quoted {
        return None;
    }
    if !cur.is_empty() || had_quote {
        tokens.push(cur);
    }
    let mut tokens = tokens.into_iter();
    let prog = tokens.next()?;
    if prog.contains('=')
        || prog.starts_with('~')
        || prog.eq_ignore_ascii_case("cd")
    {
        return None;
    }
    let args: Vec<String> = tokens.collect();
    if args.iter().any(|a| a.starts_with('~')) {
        return None;
    }
    Some((prog, args))
}

/// Whether a line the planner declined must go to Bash even if `split_simple` can read it: it holds a
/// path, and only Bash knows its `/tmp`.
pub fn bash_places_paths(line: &str, shell: &str) -> bool {
    line.contains('/') && shell_for(line, shell) == "bash" && resolve::git_bash().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_folder_given_to_prepend_paths_reaches_the_front_in_order() {
        // Two separate calls used to rebuild PATH from the inherited one, so the first folder was lost.
        let mut c = Command::new("x");
        let (a, b) = (std::path::PathBuf::from(r"C:\qx-test\mingw64\bin"), std::path::PathBuf::from(r"C:\qx-test\usr\bin"));
        prepend_paths(&mut c, &[a.clone(), b.clone()]);
        let path = c.get_envs().find(|(k, _)| *k == "PATH").and_then(|(_, v)| v).expect("PATH set");
        let dirs: Vec<_> = std::env::split_paths(path).collect();
        assert_eq!(dirs[..2], [a.clone(), b]);
        // A folder that is also on the inherited PATH appears once, at the front.
        assert_eq!(dirs.iter().filter(|d| **d == a).count(), 1);
    }

    #[test]
    fn splits_plain_commands() {
        let (p, a) = split_simple("git status --short").unwrap();
        assert_eq!(p, "git");
        assert_eq!(a, ["status", "--short"]);
        // `""` is an argument: `git config user.name ""` clears the value, it does not read it.
        assert_eq!(split_simple(r#"git config user.name """#).unwrap().1, ["config", "user.name", ""]);
        assert_eq!(split_simple(r#"grep "" f"#).unwrap().1, ["", "f"]);
        assert_eq!(split_simple(r#"echo a"" b"#).unwrap().1, ["a", "b"]);
    }

    #[test]
    fn routes_each_shell_only_syntax_to_a_shell_that_parses_it() {
        // Each PowerShell line below used to run in cmd.exe and die with
        // "'$x' is not recognized"; `ls | head` used to run in cmd.exe and exit 255.
        for (line, want) in [
            ("$x = 1 + 2; $x", "powershell"),
            ("& $env:ComSpec /c echo hi", "powershell"),
            ("& \"C:\\Program Files\\nodejs\\node.exe\" x.js", "powershell"),
            ("[System.IO.Path]::GetFileName(\"C:\\a\\b.txt\")", "powershell"),
            ("$p = \"abc\"; $p.ToUpper()", "powershell"),
            ("try { throw \"boom\" } catch { $_.Exception.Message }", "powershell"),
            ("foreach ($f in $list) { $f }", "powershell"),
            ("$env:USERPROFILE", "powershell"),
            ("if ($a -eq 1) { 'y' }", "powershell"),
            ("Get-CimInstance Win32_Process | Measure-Object", "powershell"),
            ("Get-Content x.log -Tail 5", "powershell"),
            ("$js = @'\nconsole.log(1)\n'@; node x.mjs", "powershell"),
            ("ls src | head -3", "bash"),
            ("cat Cargo.toml | head -5", "bash"),
            ("grep -n \"fn main\" src/main.rs | head -3", "bash"),
            ("git log --oneline | head -3", "bash"),
            ("find src -name \"*.rs\" | wc -l", "bash"),
            ("echo $(date)", "bash"),
            ("rg -n fn src | wc -l", "bash"),
            ("test $(git status --porcelain | wc -l) -ge 0 && echo ok", "bash"),
            ("$(echo git) --version | cat", "bash"),
            ("wsl bash -c \"echo hi\"", "cmd"),
            ("echo bash", "cmd"),
            ("git commit -m \"fix bash\"", "cmd"),
            ("git commit -m \"fix (bash) on C:\\work\\src\"", "cmd"),
            ("cmd /c \"echo hi && bash -c ok\"", "cmd"),
            ("powershell -NoProfile -Command \"1+1; sh -c x\"", "cmd"),
            ("set FOO=1 && bash -c \"echo ok\"", "cmd"),
            ("echo %USERPROFILE% && bash -c \"echo ok\"", "cmd"),
            ("cargo build --release", "cmd"),
            ("git status --short", "cmd"),
            ("echo one && echo two", "cmd"),
            ("dir /b src | findstr /i main", "cmd"),
            ("tasklist | find /i \"explorer\"", "cmd"),
            ("echo hello > out.txt && type out.txt", "cmd"),
            ("git commit -m \"Add Get-Thing support\"", "cmd"),
            ("docker-compose up", "cmd"),
            ("curl -s -w \"%{http_code}\" http://127.0.0.1:9360/", "cmd"),
            ("echo %USERPROFILE%", "cmd"),
            ("powershell -NoProfile -Command \"1+1\"", "cmd"),
            ("node -e \"console.log(1+1)\"", "cmd"),
            ("python -c \"print(1+1)\"", "cmd"),
            ("cargo build\ncargo test", "powershell"),
            ("cargo build\n", "cmd"),
            // What is inside quotes or a heredoc says nothing about the shell. Each of these went to
            // PowerShell, which has no grep and no sed.
            (r#"sed -n 45,54p a.rs; grep -n "\.0,$\|\.unwrap()$" b.rs | head"#, "bash"),
            (r"git ls-files | grep -viE '^src/|\.ttf$|^Cargo\.(toml|lock)$'", "bash"),
            (r"printf 'a\nb\n' | sed '1d;$d'", "bash"),
            (r#"grep -n "\$env\|\$_" src/guard.rs | head"#, "bash"),
            (r#"sed -i 's|(&format!("SHOW {name}"))|("SELECT f($1)")|' a.rs && cargo fmt"#, "bash"),
            ("node - <<'EOF'\ntry { f() } catch (e) { $x }\nEOF", "bash"),
            ("S=out; $S/run.sh", "bash"),
            (r#"powershell -NoProfile -Command "Get-PSDrive C | Select-Object Used"; grep -n x a | head"#, "bash"),
            // An inner `\"` does not end the string, so its `|` and `;` are text too.
            (r#"python -c "print('a|class=\"x|y\"')""#, "cmd"),
            (r#"python -c "a=\"x\";print(a)""#, "cmd"),
            // The script belongs to the PowerShell it names; an outer one would expand `$_` first.
            (r#"powershell -NoProfile -Command "1..3 | ForEach-Object { $_ + 1 }""#, "cmd"),
            // Double quotes do expand PowerShell's own variables.
            (r#"echo "$env:USERPROFILE\x""#, "powershell"),
            (r#"Get-ChildItem "C:\dir\" | Select-Object Name"#, "powershell"),
        ] {
            assert_eq!(pick_shell(line), want, "{line}");
        }
        assert_eq!(pick_shell("python -c \"\nprint(1)\n\""), if resolve::git_bash().is_some() { "bash" } else { "powershell" });
        assert!(build_shell("echo a\necho b", "cmd").is_err());
    }

    #[test]
    fn a_named_powershell_runs_its_script_once_and_as_written() {
        let run = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            run_captured(build_command("powershell", &args).unwrap(), Some(STARTS)).unwrap()
        };
        let o = run(&["-NoProfile", "-Command", "1..3 | ForEach-Object { $_ + 1 }"]);
        assert_eq!((o.code, o.stdout.replace("\r\n", "\n").as_str()), (0, "2\n3\n4\n"), "{}", o.stderr);
        // Its words are joined, and a failing program's exit code comes back.
        assert_eq!(run(&["-c", "cmd", "/c", "exit 7"]).code, 7);
        // Anything else asked of that process keeps a process of its own.
        for own in [&["-NoProfile", "-File", "x.ps1"][..], &["-ExecutionPolicy", "Bypass", "-Command", "1"], &["-Command", "-"], &["-NoProfile"]] {
            let args: Vec<String> = own.iter().map(|a| a.to_string()).collect();
            assert_eq!(powershell_script("powershell", &args), None, "{own:?}");
        }
    }

    #[test]
    fn merged_streams_arrive_in_the_order_they_were_written() {
        let script = "import sys\nfor i in range(3):\n    print('out', i, flush=True)\n    print('err', i, file=sys.stderr, flush=True)\nsys.exit(5)";
        let python = || build_command("python", &["-".to_string()]).unwrap();
        let io = |err| Io { stdin: Some(script.as_bytes().to_vec()), err, ..Io::default() };
        let o = run_io(python(), io(ErrTo::Merged), Some(STARTS)).unwrap();
        assert_eq!(o.stdout.replace("\r\n", "\n"), "out 0\nerr 0\nout 1\nerr 1\nout 2\nerr 2\n");
        assert_eq!((o.code, o.stderr.as_str()), (5, ""));
        let o = run_io(python(), io(ErrTo::Null), Some(STARTS)).unwrap();
        assert_eq!((o.stdout.lines().count(), o.stderr.as_str()), (3, ""));
        let io = Io { stdin: Some(script.as_bytes().to_vec()), err: ErrTo::Merged, ..Io::default() };
        let lines = run_piped(python(), io, Some(2), Some(STARTS)).unwrap().1.unwrap();
        assert_eq!(decode_output(lines).replace("\r\n", "\n"), "out 0\nerr 0\n");
    }

    /// Starting a process can take over half a minute while several suites start programs at once (std
    /// creates them one at a time), so a limit that must not fire on a call that starts one is this long.
    const STARTS: Duration = Duration::from_secs(300);

    /// A child that keeps the pipes it inherits open until this is dropped (or `STARTS` passes), for
    /// "the call did not wait for it". `line` starts it in the background from cmd.
    struct Holder {
        base: PathBuf,
        line: String,
    }

    impl Holder {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!("qx-hold-{tag}-{}", std::process::id()));
            for ext in ["up", "gone"] {
                let _ = std::fs::remove_file(base.with_extension(ext));
            }
            std::fs::write(base.with_extension("flag"), "").unwrap();
            let script = "import os, time\nhere = os.path.splitext(os.path.abspath(__file__))[0]\nopen(here + '.up', 'w').close()\n\
                          end = time.time() + 300\nwhile os.path.exists(here + '.flag'):\n    if time.time() > end:\n        \
                          open(here + '.gone', 'w').close()\n        break\n    time.sleep(0.05)\n";
            std::fs::write(base.with_extension("py"), script).unwrap();
            let line = format!("start /b python \"{}\"", base.with_extension("py").display());
            Holder { base, line }
        }

        /// It ran, and the call came back while it was still there.
        fn assert_not_waited_for(&self) {
            let t = Instant::now();
            while !self.base.with_extension("up").exists() {
                assert!(t.elapsed() < STARTS, "the background child never ran");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!self.base.with_extension("gone").exists(), "the call waited for the background child to end");
        }
    }

    impl Drop for Holder {
        fn drop(&mut self) {
            for ext in ["flag", "up", "gone", "py"] {
                let _ = std::fs::remove_file(self.base.with_extension(ext));
            }
        }
    }

    /// A background descendant keeps the write end open: the call still returns, and frees its reader.
    #[test]
    fn a_daemon_on_a_merged_pipe_does_not_hold_the_call() {
        let holder = Holder::new("merged");
        let t = Instant::now();
        let io = Io { err: ErrTo::Merged, ..Io::default() };
        let o = run_io(build_shell(&holder.line, "cmd").unwrap(), io, Some(STARTS)).unwrap();
        assert_eq!(o.code, 0);
        assert!(t.elapsed() < STARTS / 2, "the reply stalled: {:?}", t.elapsed());
        holder.assert_not_waited_for();
    }

    #[test]
    fn a_posix_tool_with_a_backslash_glob_goes_to_bash() {
        if resolve::git_bash().is_none() {
            return;
        }
        for (line, want) in [
            (r"ls C:\work\logs\*.tmp", "bash"),
            (r"rm -f logs\*.tmp", "bash"),
            (r"dir /b C:\work\logs\*.tmp", "cmd"),
            (r"del logs\*.tmp", "cmd"),
            (r#"bash -c "node -e \"console.log(1)\"""#, "bash"),
            (r#"echo hi && bash -c "echo ok""#, "bash"),
            (r#"echo hi | bash -c "cat""#, "bash"),
            (r#"bash -c "date +%Y-%m-%d""#, "bash"),
        ] {
            assert_eq!(pick_shell(line), want, "{line}");
        }
    }

    #[test]
    fn bash_as_a_program_gets_its_arguments_back_unchanged() {
        if resolve::git_bash().is_none() {
            return;
        }
        let args: Vec<String> = ["-c", "printf %s \"$1\"", "_", "a \"b\" c"].map(String::from).to_vec();
        let o = run_captured(build_command("bash", &args).unwrap(), Some(STARTS)).unwrap();
        assert_eq!(o.stdout, "a \"b\" c", "stderr: {}", o.stderr);
    }

    #[test]
    fn runs_a_cmdlet_given_as_program_through_powershell() {
        let c = build_command_at("Get-ChildItem", &["src".into(), "a b".into()], None).unwrap();
        assert!(c
            .get_program()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("powershell"));
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[args.len() - 2], "-Command");
        assert!(args.last().unwrap().contains("\nGet-ChildItem src 'a b'\n"));
        assert_eq!(ps_quote("-Path"), "-Path");
        assert_eq!(ps_quote("a b"), "'a b'");
        assert_eq!(ps_quote("it's"), "'it''s'");
        // A normal executable is not hijacked by the cmdlet rule.
        let git = build_command_at("git", &["status".into()], None).unwrap();
        assert!(!git
            .get_program()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("powershell"));
    }

    #[test]
    fn peels_plain_env_assignments_only() {
        let kv = |s: &str| peel_env(s).0;
        let (e, r) = peel_env("RUST_BACKTRACE=1 CI=true cargo test -- --x=1");
        assert_eq!(e, [("RUST_BACKTRACE".into(), "1".into()), ("CI".into(), "true".into())]);
        assert_eq!(r, "cargo test -- --x=1");
        assert_eq!(peel_env("A=\"x y\" B='z' make").0.len(), 2);
        assert_eq!(peel_env("A=\"x y\" B='z' make").1, "make");
        assert_eq!(kv("PYTHONPATH=C:\\src pytest")[0].1, "C:\\src");
        // left to the shell: expansion, operators, no command, not a name
        for s in ["A=$HOME ls", "A=%X% ls", "A=`x` ls", "A=1", "A=1 B=2", "1A=2 ls", "A=\"x\"y ls", "A=\"x ls", "A=*.rs ls", "git commit -m \"a=b\"", "npm test -- --x=1", "é=1 ls"] {
            let (e, r) = peel_env(s);
            assert!(e.is_empty() && r == s, "{s}");
        }
        assert_eq!(peel_env("A=é ls"), (vec![("A".into(), "é".into())], "ls"));
    }

    #[test]
    fn a_caret_that_is_text_reaches_the_program_through_cmd() {
        for (line, want) in [
            ("cd /d d && git show HEAD^", r#"cd /d d && git show "HEAD^""#),
            ("(git log ^main HEAD^2>nul) & x", r#"(git log "^main" "HEAD^2">nul) & x"#),
            (r#"git show "a b^c" HEAD^ |find "^""#, r#"git show "a b^c" "HEAD^" |find "^""#),
            // A quoted part of the word, and a `\` at its end.
            (r#"git show HEAD^:"my file" "HEAD"^"#, r#"git show "HEAD^:my file" "HEAD^""#),
            (r"rg ^fn\s\w+\( a^b\ c", r#"rg "^fn\s\w+\\"( "a^b\\" c"#),
            // cmd's own commands.
            ("cd /d d && echo 2^10 a^|b & git show HEAD^", r#"cd /d d && echo 2^^10 a^|b & git show "HEAD^""#),
            ("call git show HEAD^", "call git show HEAD^^"),
            ("if a^b==ab git show HEAD^", r#"if a^b==ab git show "HEAD^""#),
            // cmd's own escape, and nothing to do.
            ("git show HEAD^ a^&b^c", r#"git show "HEAD^" a^&b^c"#),
            (r#"find "^x" f"#, r#"find "^x" f"#),
        ] {
            assert_eq!(quote_carets(line), want);
        }
        // Git refuses a branch name with a `^` in it: exit 1. `cd /d` leaves the line to cmd.exe.
        let code = |line: &str, shell: &str| run_shell(line, shell, &[], &None, None).unwrap().code;
        assert_eq!(code("cd /d . && git check-ref-format refs/heads/x^", "auto"), 1);
        let in_a_pipe = "(git check-ref-format refs/heads/x^ && echo ok) | findstr ok";
        assert_eq!((code(in_a_pipe, "auto"), code(in_a_pipe, "cmd")), (1, 0));
        assert_eq!(code("git check-ref-format refs/heads/x^", "cmd"), 0);
    }

    #[test]
    fn rejects_shell_syntax() {
        assert!(split_simple("echo hi && echo bye").is_none());
        assert!(split_simple("cat x | tail -5").is_none());
        assert!(split_simple("ls *.rs").is_none());
        assert!(split_simple("diff config.{old,new}").is_none());
        assert!(split_simple("cd ..").is_none());
        assert!(split_simple("FOO=1 git status").is_none());
        assert!(split_simple("rm a\\ b").is_none());
        assert!(split_simple("echo 'single quoted'").is_none());
        assert!(split_simple("echo \"unclosed").is_none());
        assert!(split_simple("echo \"a $b\"").is_none());
        assert!(split_simple("echo \"a %b%\"").is_none());
    }

    /// A double-quoted word is not shell syntax: both cmd and Git Bash strip the quotes,
    /// so the line can still run without a shell (and reach an in-process built-in).
    #[test]
    fn double_quotes_group_one_word_without_a_shell() {
        let (p, a) = split_simple("grep -n \"fn main\" src\\main.rs").unwrap();
        assert_eq!(p, "grep");
        assert_eq!(a, ["-n", "fn main", "src\\main.rs"]);
        let (p, a) = split_simple("echo \"two  spaces\"").unwrap();
        assert_eq!((p.as_str(), a), ("echo", vec!["two  spaces".to_string()]));
    }

    /// `find src -name x` and `sort -n` mean the POSIX tools; System32 ships unrelated
    /// programs under both names, so a `-flag` has to pick Git's binary.
    #[test]
    fn posix_switches_pick_git_tools_over_the_windows_twins() {
        let Some(find) = resolve::git_coreutil("find") else {
            return;
        };
        let args: Vec<String> = ["src", "-name", "*.rs"].iter().map(|s| s.to_string()).collect();
        let c = build_command_at("find", &args, None).unwrap();
        assert_eq!(Path::new(c.get_program()), find);
        let c = build_command_at("sort", &["-n".to_string(), "x.txt".to_string()], None).unwrap();
        let prog = c.get_program().to_string_lossy().to_lowercase();
        assert!(prog.contains("usr\\bin\\sort.exe"), "{prog}");
        // Without a POSIX switch the PATH winner stays the winner.
        // Under Git Bash, Git's `usr\bin` is itself ahead of System32 on PATH.
        let c = build_command_at("sort", &["x.txt".to_string()], None).unwrap();
        assert_eq!(Some(Path::new(c.get_program())), resolve::find_on_path("sort").as_deref());
    }

    #[test]
    fn capture_is_capped_and_keeps_partial_data() {
        let input = std::io::repeat(b'x').take(100);
        let (sink, done) = capture_from_cap(input, 10);
        done.recv_timeout(Duration::from_secs(30)).unwrap();
        let (data, cut) = snapshot(&sink);
        assert_eq!(data.len(), 10);
        assert!(cut);
    }

    #[test]
    fn capture_keeps_small_output() {
        let input = std::io::Cursor::new(b"hello".to_vec());
        let (sink, done) = capture_from_cap(input, 10);
        done.recv_timeout(Duration::from_secs(30)).unwrap();
        let (data, cut) = snapshot(&sink);
        assert_eq!(data, b"hello");
        assert!(!cut);
    }

    #[test]
    fn child_environment_keeps_pathext_resolvable() {
        let cmd = build_command(
            "cmd",
            &["/c".to_string(), "where ping".to_string()],
        )
        .unwrap();
        let out = run_captured(cmd, Some(STARTS)).unwrap();
        assert_eq!(out.code, 0, "stderr: {}", out.stderr);
        assert!(
            out.stdout.to_ascii_lowercase().contains("ping.exe"),
            "stdout: {}",
            out.stdout
        );
    }

    #[test]
    fn python_fast_stub_is_written_once() {
        let d = std::env::temp_dir().join(format!("qx-pystub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        ensure_python_stub(&d, CERTS_STUB).unwrap();
        let pkg = d.join("pip_system_certs");
        let bootstrap = pkg.join("bootstrap.py");
        let pynvml = d.join("_pynvml_redirector.py");
        assert!(bootstrap.is_file());
        assert!(pkg.join("__init__.py").is_file());
        assert!(pynvml.is_file());
        assert!(d.join(".ok").is_file());
        assert_eq!(std::fs::read_to_string(&bootstrap).unwrap(), CERTS_STUB);
        let before = std::fs::read_to_string(&pynvml).unwrap();
        assert!(before.contains("class PynvmlFinder"));
        assert!(!before.contains("import importlib"));
        ensure_python_stub(&d, CERTS_STUB).unwrap();
        assert_eq!(std::fs::read_to_string(&pynvml).unwrap(), before);
        std::fs::remove_file(&pynvml).unwrap();
        ensure_python_stub(&d, CERTS_STUB).unwrap();
        assert!(pynvml.is_file());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn python_fast_tls_stub_keeps_truststore() {
        let d = std::env::temp_dir().join(format!("qx-pystub-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        ensure_python_stub(&d, CERTS_TLS_STUB).unwrap();
        let bootstrap = std::fs::read_to_string(
            d.join("pip_system_certs").join("bootstrap.py"),
        )
        .unwrap();
        assert!(bootstrap.contains("truststore"));
        assert!(bootstrap.contains("ssl.SSLContext"));
        assert!(bootstrap.contains("PipSessionFinder"));
        // Lazy: nothing imports ssl/truststore until the program imports ssl.
        assert!(bootstrap.contains("SslFinder") && !bootstrap.contains("execsitecustomize"));
        // pip's vendored copy must win: a second truststore patched over ssl makes
        // pip's copy recurse forever in verify_mode on the first network call.
        let pip_copy = bootstrap.find("from pip._vendor import truststore").unwrap();
        let standalone = bootstrap.find("\n                        import truststore").unwrap();
        assert!(pip_copy < standalone);
        assert!(d.join("_pynvml_redirector.py").is_file());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_python_programs() {
        assert!(is_python("python", Path::new(r"C:\x\python.exe")));
        assert!(is_python("py", Path::new(r"C:\x\py.exe")));
        assert!(is_python("python3.12", Path::new(r"C:\x\python3.12.exe")));
        assert!(is_python("pip", Path::new(r"C:\x\python.exe")));
        assert!(!is_python("node", Path::new(r"C:\x\node.exe")));
        assert!(!is_python("git", Path::new(r"C:\x\git.exe")));
    }

    #[test]
    fn reaps_fast_child_without_timeout() {
        let cmd = build_command(
            "cmd",
            &["/c".to_string(), "exit 0".to_string()],
        )
        .unwrap();
        let out = run_captured(cmd, None).unwrap();
        assert_eq!(out.code, 0);
    }

    #[test]
    fn timeout_kills_the_process_tree() {
        let cmd = build_command(
            "cmd",
            &["/c".to_string(), "ping -n 300 127.0.0.1".to_string()],
        )
        .unwrap();
        let start = Instant::now();
        let out = run_captured(cmd, Some(Duration::from_millis(500))).unwrap();
        assert!(out.timed_out);
        assert!(
            start.elapsed() < STARTS / 2,
            "timeout took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn bash_without_its_launcher_sees_what_the_launcher_sets() {
        let Some(launcher) = resolve::git_bash() else { return };
        let vars = |mut c: Command, envs: &[(String, String)]| {
            apply_envs(&mut c, envs);
            let out = c.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let mut vars: Vec<String> = text.lines().filter(|l| !l.starts_with("_=")).map(str::to_string).collect();
            vars.sort();
            vars
        };
        for (envs, direct) in [
            (vec![], true),
            (vec![("PLINK_PROTOCOL", "x"), ("A", "b")], true),
            (vec![("Path", r"C:\Windows")], false),
            (vec![("HOME", r"C:\qx-none"), ("MSYSTEM", "MSYS")], false),
        ] {
            let envs: Vec<(String, String)> = envs.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
            let ours = git_bash(&["-c", "env"], &envs).unwrap();
            assert_eq!(Path::new(ours.get_program()) != launcher, direct, "{envs:?}");
            let mut theirs = Command::new(&launcher);
            theirs.args(["-c", "env"]);
            prepare(&mut theirs);
            apply_python_fast(&mut theirs);
            apply_node_cache(&mut theirs);
            apply_child_defaults(&mut theirs, false);
            assert_eq!(vars(ours, &envs), vars(theirs, &envs), "{envs:?}");
        }
    }

    #[test]
    fn a_bypassed_git_binary_gets_the_folders_of_its_git() {
        let root = std::env::temp_dir().join(format!("qx-git-dirs-{}", std::process::id()));
        let dirs = |file: &str| git_dirs_of(&Command::new(root.join(file)));
        let usr = root.join("usr").join("bin");
        let launcher = root.join("cmd").join("git.exe");
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        for flavor in resolve::GIT_FLAVORS {
            let bin = root.join(flavor).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            // A toolchain of MSYS2 is not Git's, with and without a Git package of its own.
            assert_eq!(dirs(&format!("{flavor}/bin/make.exe")), None);
            std::fs::write(bin.join("git.exe"), "x").unwrap();
            assert_eq!(dirs(&format!("{flavor}/bin/make.exe")), None);
            std::fs::write(&launcher, "x").unwrap();
            assert_eq!(dirs(&format!("{flavor}/bin/curl.exe")), Some([bin.clone(), usr.clone()]));
            // A PATH of the call's own comes after them for Git, and stays as it is for a tool in usr\bin.
            let path = |program: PathBuf| {
                let mut c = Command::new(program);
                apply_envs(&mut c, &[("Path".to_string(), "x".to_string())]);
                c.get_envs().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).and_then(|(_, v)| v.map(OsString::from))
            };
            assert_eq!(path(bin.join("git.exe")), Some(format!("{};{};x", bin.display(), usr.display()).into()));
            assert_eq!(path(usr.join("env.exe")), Some("x".into()));
            std::fs::remove_file(&launcher).unwrap();
        }
        std::fs::write(&launcher, "x").unwrap();
        // The coreutils fallback runs from usr\bin and needs the same PATH.
        assert_eq!(dirs("usr/bin/wc.exe"), Some([root.join("ucrt64").join("bin"), usr]));
        assert_eq!(dirs("bin/git.exe"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn not_found_names_the_builtin_limit() {
        // A declined built-in is not a typo: say which built-in declined and where qx looked.
        let wc = not_found("wc");
        assert!(wc.contains("qx built-in"), "{wc}");
        assert!(wc.contains("usr\\bin"), "{wc}");
        assert_eq!(not_found("zzz-nope"), "command not found: zzz-nope");
    }

    #[test]
    fn cmd_internals_run_through_cmd_not_as_missing_programs() {
        assert!(cmd_internal("DIR") && cmd_internal("del") && !cmd_internal("ls"));
        assert!(build_command_at("qx-no-such-program", &[], None).is_err());
        let c = build_command_at("dir", &["/b".to_string()], None).unwrap();
        assert!(c.get_program().to_string_lossy().eq_ignore_ascii_case("cmd.exe"));
    }

    #[test]
    fn an_env_prefix_reaches_the_child_and_never_qx_itself() {
        let (envs, run) = peel_env("QX_TEST_PEEL=1 echo hi");
        assert_eq!((envs.len(), run), (1, "echo hi"));
        let mut c = Command::new("cmd.exe");
        apply_envs(&mut c, &envs);
        assert!(c.get_envs().any(|(k, v)| k == "QX_TEST_PEEL" && v.is_some_and(|v| v == "1")));
        assert!(std::env::var_os("QX_TEST_PEEL").is_none());
        assert!(needs_real_npm(&[("NPM_CONFIG_PREFIX".into(), "x".into())]));
        assert!(needs_real_npm(&[("Path".into(), r"C:\tools".into())]));
        // npm's own folders, which qx would otherwise read from its own env.
        for k in ["HOME", "localappdata", "APPDATA", "PREFIX"] {
            assert!(needs_real_npm(&[(k.into(), r"C:\x".into())]), "{k}");
        }
        assert!(!needs_real_npm(&envs));
    }

    #[test]
    fn percent_in_a_cmd_arg_cannot_expand_a_variable() {
        assert_eq!(cmd_quote("%PATH%"), "%^PATH%^");
        assert_eq!(cmd_quote("a b"), "\"a b\"");
        assert_eq!(cmd_quote(""), "\"\"");
    }

    #[test]
    fn a_program_called_with_an_argument_list_gets_it_as_typed() {
        let args = ["-c", "print(__import__('sys').argv[1:])", "/c/Windows/x", "/c"].map(String::from);
        let o = run_captured(build_command("python", &args).unwrap(), None).unwrap();
        assert_eq!(o.stdout.trim(), "['/c/Windows/x', '/c']");
    }

    #[test]
    fn a_powershell_line_finds_gits_tools_and_hands_them_utf8() {
        if resolve::git_root_dir().is_none() {
            return;
        }
        let line = "$x = 'é1','b2','é3'; $x | grep -n 'é' | tail -n 1; (Get-Command sort).CommandType";
        let o = run_captured(build_shell(line, "auto").unwrap(), Some(STARTS)).unwrap();
        assert_eq!((o.code, o.stdout.replace("\r\n", "\n").as_str()), (0, "3:é3\nAlias\n"), "{}", o.stderr);
    }

    #[test]
    fn what_only_bash_can_read_goes_to_bash() {
        for line in ["python a.py x \\\n  y", "cmd //c \"echo hi\""] {
            assert_eq!(pick_shell(line), "bash", "{line}");
        }
        for line in [
            "for i in 1 2; do echo $i; done",
            "for f in *.py; do echo \"$f\"; done | sort",
            "for i in 1 2\ndo\n  echo \"n $i\"\ndone",
            "if [ -f a.txt ]; then echo yes; else echo no; fi",
            "if test -d x; then $PY a.py; fi",
            "case abc in a*) echo hit;; esac",
            "until true; do echo x; done; echo end",
            "while read -r l; do echo \"$l\"; done < a.txt",
        ] {
            assert_eq!(pick_shell(line), "bash", "{line}");
        }
        for (line, shell) in [
            ("for %i in (1 2) do @echo %i", "cmd"),
            ("if exist a.txt echo there", "cmd"),
            ("do { 'x' } while ($false)", "powershell"),
            ("foreach ($i in 1..2) { $i }; echo done", "powershell"),
            ("if ($true) { 'yes' } else { 'no' }", "powershell"),
            // Windows' own `find` and `sort`, and PowerShell's.
            ("tasklist | find /i \"explorer\"", "cmd"),
            ("sort /r a.txt", "cmd"),
            ("Get-ChildItem | sort -Descending", "powershell"),
            ("gci; 1..3 | sort -desc", "powershell"),
            ("gc a.txt | sort -u; 'x'", "powershell"),
            ("'b','a','b' | sort -u", "powershell"),
            ("@('b','a','b') | sort -nr", "powershell"),
            ("(gc a.txt) -replace 'b','c' | sort -n", "powershell"),
            ("gci *.txt | % Name | sort -r; 'end'", "powershell"),
            // cmd's own words: Bash would fail them and still run the rest.
            ("cd /d sub; find . -name '*.txt'", "powershell"),
            ("cd /d sub && dir /b a.txt | sort -r", "cmd"),
            ("type a.txt | sort -r", "cmd"),
            ("echo %OS% | sort -r", "cmd"),
            ("find . -name a.txt 2>nul", "cmd"),
            ("sort -r a.txt | find /c \"b\"", "cmd"),
            // A bare string is PowerShell's echo.
            (r#""--- a"; python -c "print(\"x\")""#, "powershell"),
            ("set Q=5&& cscript //nologo n.vbs", "cmd"),
            ("cscript //nologo %TEMP%\\n.vbs", "cmd"),
            ("$x = 1; cscript //nologo n.vbs", "powershell"),
            ("& cscript //nologo n.vbs", "powershell"),
            ("Write-Output C:\\ \\\nWrite-Output b", "powershell"),
        ] {
            assert_eq!(pick_shell(line), shell, "{line}");
        }
        assert_eq!(pick_shell("dir \\\\server\\share"), "cmd");
        // One `\"` ends a folder.
        assert_ne!(pick_shell(r#"cd "a\"; ls "b\""#), "bash");
        if resolve::git_bash().is_some() {
            assert!(bash_places_paths("x /tmp/a", "bash") && !bash_places_paths("x a", "bash") && !bash_places_paths("x /tmp/a", "cmd"));
            assert_eq!(pick_shell("sed 's/^b$/B/' < t.txt"), "bash");
            for line in [
                "find . -maxdepth 4 -printf '%y %s %p\\n' | sort -k3",
                "find . -type f -printf '%s\\t%p\\n' | sort -k2; echo ---; find . -type d | sort",
                "find src -name '*.rs'",
                "cd src && find . \\( -name a -o -name b \\) -print",
                "find . -name '*.rs' -exec wc -l {} + | sort -nr | head -5",
                "git ls-files 'x' | sort -nr",
                r#"python -c "import json; print(' '.join(f\"{x['w']}\" for x in [{'w':'a'}]))"; echo"#,
            ] {
                assert_eq!(pick_shell(line), "bash", "{line}");
            }
        }
        assert_eq!(pick_shell("sort < t.txt"), "cmd");
    }

    #[test]
    fn a_script_in_a_here_string_is_saved_not_run() {
        for line in [
            "@'\n#!/bin/bash\n# don't stop\nfor i in 1 2; do\n  echo ran $i\ndone\n'@ | Set-Content run.sh",
            "$s = @'\n# don't stop\nfor i in 1 2; do echo $i; done\n'@\n$s > run.sh",
            "@'\nit's\nif true; then\n  echo x\nfi\n'@ | Out-File run.sh",
            "@\"\nsay \"hi\nfor i in 1 2; do echo x; done\n\"@ | Set-Content run.sh",
            "# it's\nSet-Content run.sh 'for i in 1 2; do echo x; done'",
            "sc run.sh -Value:@'\n# don't stop\nfor i in 1 2; do\n  echo ran $i\ndone\n'@",
            "# don't\n$s = 'for i in 1 2; do echo $i\ndone'",
        ] {
            assert_eq!(pick_shell(line), "powershell", "{line}");
        }
        if resolve::git_bash().is_some() {
            for line in [
                "for a in \"$@\"\ndo\n  ssh root@\"$a\" ls\ndone",
                "for a in x y; do\n  echo \"root@\"\ndone",
                "for a in x y; do\n  [[ $a = b && $c = d ]] && echo y\ndone",
            ] {
                assert_eq!(pick_shell(line), "bash", "{line}");
            }
        }
    }

    #[test]
    fn a_piped_stream_over_the_limit_is_refused_not_cut() {
        let print = |n: usize| build_command("python", &["-c".into(), format!("print('x' * {n})")]).unwrap();
        let (o, bytes) = run_piped(print(17 << 20), Io::default(), None, None).unwrap();
        assert_eq!((o.code, bytes.map(|b| b.iter().filter(|&&c| c == b'x').count())), (0, Some(17 << 20)));
        let (o, bytes, cut) = collect_bytes(start(print(4096), Io::default()).unwrap(), 1024, None, None, Instant::now()).unwrap();
        assert!(cut && o.stdout.is_empty() && bytes.len() < 4096);
    }

    #[test]
    fn msys_tools_get_their_arguments_back_unchanged() {
        assert_eq!(msys_quote("abc"), None);
        assert_eq!(msys_quote(r"\d+"), None);
        // A sed script that starts like a drive letter is still globbed by MSYS: quote it.
        assert_eq!(msys_quote("s:a{2}:b:").as_deref(), Some(r#""s:a{2}:b:""#));
        assert_eq!(msys_quote(r"C:\a b"), None);
        assert_eq!(msys_quote(r#""n"\|x"#).as_deref(), Some(r#""\"n\"\\|x""#));
        let printf = Path::new(r"C:\Program Files\Git\usr\bin\printf.exe");
        if !printf.is_file() {
            return; // no Git for Windows here
        }
        let args = ["[%s]\\n", "a{2}", "don't", "f*.txt", "@x", r"a\\b c", r#""n"\|x"#, "~y", "(z)"];
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let out = build_command(&printf.to_string_lossy(), &args).unwrap().output().unwrap();
        let want: String = args[1..].iter().map(|a| format!("[{a}]\n")).collect();
        assert_eq!(String::from_utf8_lossy(&out.stdout), want);
        let out = build_shell(r"printf '%s\n' a\\b", "bash").unwrap().output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a\\b\n");
    }

    #[test]
    fn windows_paths_get_forward_slashes_before_bash() {
        let d = scratch("slash-dirs");
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::create_dir_all(d.join("logs")).unwrap();
        let s = |l: &str| slash_windows_paths(l, Some(&d)).into_owned();
        // The five shapes that lost their backslashes under Git Bash.
        assert_eq!(s(r".\cache"), "./cache");
        assert_eq!(s(r"rm -rf .\cache 2>/dev/null"), "rm -rf ./cache 2>/dev/null");
        assert_eq!(s(r"rm -f C:\w\logs\*.tmp"), "rm -f C:/w/logs/*.tmp");
        assert_eq!(s(r"rm -rf out\*"), "rm -rf out/*");
        assert_eq!(s(r"rm -rf .\cache\*"), "rm -rf ./cache/*");
        assert_eq!(s(r"cat C:\Users\U\Cargo.toml | head -3"), "cat C:/Users/U/Cargo.toml | head -3");
        assert_eq!(s(r"cat sub\a.txt | head -1"), "cat sub/a.txt | head -1");
        assert_eq!(s(r"head -1 sub\a.txt; echo done"), "head -1 sub/a.txt; echo done");
        assert_eq!(s(r"grep -c o sub\a.txt || echo none"), "grep -c o sub/a.txt || echo none");
        assert_eq!(s(r"wc -l C:\w\src\*.rs"), "wc -l C:/w/src/*.rs");
        assert_eq!(s(r"ls C:\w\*.tmp"), "ls C:/w/*.tmp");
        assert_eq!(s(r"grep -c name C:\w\Cargo.toml > out.txt"), "grep -c name C:/w/Cargo.toml > out.txt");
        assert_eq!(s(r"ls ..\..\x"), "ls ../../x");
        // A word that starts `.\`, `..\` or `X:\` is a path even when it also holds a `/`.
        assert_eq!(s(r"rm -f .\cache/k.txt"), "rm -f ./cache/k.txt");
        assert_eq!(s(r"ls ..\a/b\c"), "ls ../a/b/c");
        // `\*` after a folder that exists is a path; after anything else it is an escape.
        assert_eq!(s(r"ls logs\*.tmp"), "ls logs/*.tmp");
        assert_eq!(s(r"ls out\.git"), "ls out/.git");
        // Quoted text and real escapes are the user's and stay.
        for same in [
            r"printf '%s\n' a\\b",
            r#"echo "C:\Users\x""#,
            r"echo 'C:\Users\x'",
            r"echo a\ b",
            r"echo \$HOME",
            r#"echo \"q\""#,
            r"echo \n",
            r"find . -name foo\* | head",
            r"echo a\* | cat",
            r"echo a\.b | cat",
            r"ls f\[1\].txt",
            r"grep -rn x --include=a\*",
            "sed s/a\\.b/x/ f",
            "cat <<EOF\nC:\\a\\b\nEOF",
            r"echo $'a\nb'",
            "ls",
        ] {
            assert_eq!(s(same), same, "{same}");
        }
        assert!(matches!(slash_windows_paths("ls -la", None), std::borrow::Cow::Borrowed(_)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_windows_path_in_a_bash_line_reaches_the_right_file() {
        if resolve::git_bash().is_none() {
            return; // no Git for Windows here
        }
        let d = std::env::temp_dir().join(format!("qx-slash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".cache")).unwrap();
        std::fs::create_dir_all(d.join("cache")).unwrap();
        std::fs::write(d.join(".cache").join("x.txt"), "x").unwrap();
        std::fs::write(d.join("cache").join("y.txt"), "y").unwrap();
        let mut c = build_shell(r"rm -rf .\cache 2>/dev/null; cat cache\y.txt | head -1", "bash").unwrap();
        let out = c.current_dir(&d).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "", "cache is gone, so cat finds nothing");
        assert!(d.join(".cache").join("x.txt").is_file(), ".cache must survive `rm .\\cache`");
        assert!(!d.join("cache").exists(), "`rm -rf .\\cache` removes ./cache");
        // A path that mixes both separators is still the path, not a sibling named `.cache`.
        std::fs::create_dir_all(d.join("cache")).unwrap();
        std::fs::write(d.join("cache").join("k.txt"), "k").unwrap();
        std::fs::write(d.join(".cache").join("k.txt"), "k").unwrap();
        let mut c = build_shell(r"rm -f .\cache/k.txt", "bash").unwrap();
        c.current_dir(&d).output().unwrap();
        assert!(!d.join("cache").join("k.txt").exists(), "`rm .\\cache/k.txt` removes cache/k.txt");
        assert!(d.join(".cache").join("k.txt").is_file(), "and leaves .cache/k.txt");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qx-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn find_with_a_string_and_a_file_stays_find_exe_even_if_a_folder_has_that_name() {
        let d = scratch("find-route");
        std::fs::create_dir_all(d.join("err")).unwrap();
        std::fs::write(d.join("l.txt"), "x").unwrap();
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!posix_flags("find", &a(&["err", "l.txt"]), Some(&d)), "find \"err\" l.txt searches the file");
        assert!(posix_flags("find", &a(&["err"]), Some(&d)), "find err walks the folder");
        assert!(posix_flags("find", &a(&["err", "err"]), Some(&d)), "two folders are a walk");
        assert!(posix_flags("find", &a(&["err", "-name", "x"]), Some(&d)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cmd_shim_refuses_a_newline_in_an_argument() {
        let shim = Target::Shim(PathBuf::from("x.cmd"));
        let args = ["line1\nline2".to_string(), "--dry-run".to_string()];
        let err = command_for("x.cmd", shim, &args, &[]).expect_err("must refuse, cmd.exe would cut the line");
        assert!(err.contains("newline"), "{err}");
    }

    #[test]
    fn every_cmd_route_refuses_a_line_cmd_would_cut() {
        let long = "x".repeat(9000);
        let shim = Target::Shim(PathBuf::from("x.cmd"));
        assert!(command_for("x.cmd", shim, std::slice::from_ref(&long), &[]).is_err(), ".cmd shim");
        assert!(build_command("cmd", &["/c".to_string(), format!("echo {long}")]).is_err(), "cmd /c");
        assert!(build_command("dir", &["/b".to_string(), long]).is_err(), "cmd internal");
    }

    #[test]
    fn an_at_sign_argument_is_quoted_for_powershell() {
        assert_eq!(ps_quote("@types"), "'@types'");
        assert_eq!(ps_quote("@args"), "'@args'");
        assert_eq!(ps_quote("a@b.com"), "a@b.com");
    }

    #[test]
    fn timeout_n_cmd_runs_cmd_under_a_deadline() {
        if resolve::git_coreutil("timeout").is_none() {
            return; // no Git for Windows here
        }
        let args = ["30".to_string(), "git".to_string(), "--version".to_string()];
        let out = build_command("timeout", &args).unwrap().output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("git version"), "{out:?}");
        // Windows' own `timeout 1` / `timeout /t 1` still go to timeout.exe.
        assert!(!posix_flags("timeout", &["1".to_string()], None));
        assert!(!posix_flags("timeout", &["/t".to_string(), "1".to_string()], None));
        assert!(!posix_flags("timeout", &["5".to_string(), "/nobreak".to_string()], None));
    }

    #[test]
    fn windows_switches_pick_the_windows_tool_even_when_gits_come_first_on_path() {
        let d = scratch("wintwin");
        std::fs::write(d.join("s.txt"), "a\r\nb\r\n").unwrap();
        let out = |mut c: Command| {
            let o = c.current_dir(&d).output().unwrap();
            (o.status.code(), String::from_utf8_lossy(&o.stdout).split_whitespace().collect::<Vec<_>>().join(" "))
        };
        // The PATH is checked too: the output alone is right wherever System32 already comes first.
        let front = |line: &str| {
            let c = build_shell_in(line, "cmd", Some(&d), &[]).unwrap();
            let path = c.get_envs().find(|(k, _)| *k == "PATH").and_then(|(_, v)| v).unwrap().to_owned();
            std::env::split_paths(&path).next().unwrap()
        };
        for line in ["find /c /v \"\" s.txt", "type s.txt | find.exe /C \"a\"", "if exist s.txt sort /r s.txt", "echo a & timeout /t 1"] {
            assert_eq!(Some(front(line)), system32(), "{line}");
        }
        assert_eq!(front("find . -name /c"), resolve::path_dirs()[0]);
        let args = ["/r".to_string(), "s.txt".to_string()];
        let c = build_command_env("sort", &args, Some(&d), &[]).unwrap();
        assert_eq!(Some(PathBuf::from(c.get_program())), system32().map(|s| s.join("sort.exe")));
        assert_eq!(out(build_command_env("sort", &args, Some(&d), &[]).unwrap()), (Some(0), "b a".to_string()));
        for line in ["sort /r s.txt", "type s.txt | sort /R", "echo b& sort /r s.txt >o.txt& find /v \"b\" o.txt >nul& type s.txt|find \"a\""] {
            let (code, text) = out(build_shell_in(line, "cmd", Some(&d), &[]).unwrap());
            assert_eq!((code, text.starts_with('b')), (Some(0), true), "{line}: {text}");
        }
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!windows_switches("find", &a(&["/c/tmp", "x"])) && !windows_switches("grep", &a(&["/c"])));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rmdir_with_a_slash_flag_goes_to_cmd() {
        let d = scratch("rmdir");
        std::fs::create_dir_all(d.join("t3").join("deep")).unwrap();
        std::fs::write(d.join("t3").join("deep").join("f.txt"), "x").unwrap();
        let args = ["/s".to_string(), "/q".to_string(), "t3".to_string()];
        let out = build_command_env("rmdir", &args, Some(&d), &[]).unwrap().current_dir(&d).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!d.join("t3").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn find_with_only_a_directory_is_posix_find() {
        let d = scratch("findd");
        std::fs::create_dir_all(d.join("logs")).unwrap();
        std::fs::write(d.join("logs").join("a.log"), "x").unwrap();
        if resolve::git_coreutil("find").is_none() {
            return;
        }
        let out = build_command_env("find", &["logs".to_string()], Some(&d), &[]).unwrap().current_dir(&d).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("a.log"), "{out:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_path_prefix_decides_which_program_runs() {
        let a = scratch("rs1a");
        let b = scratch("rs1b");
        std::fs::write(a.join("qxrs1tool.cmd"), "@echo from-A\r\n").unwrap();
        std::fs::write(b.join("qxrs1tool.cmd"), "@echo from-B\r\n").unwrap();
        let run = |dir: &Path| {
            let env = [("PATH".to_string(), dir.to_string_lossy().into_owned())];
            let mut c = build_command_env("qxrs1tool", &[], None, &env).unwrap();
            apply_envs(&mut c, &env);
            String::from_utf8_lossy(&c.output().unwrap().stdout).trim().to_string()
        };
        assert_eq!(run(&a), "from-A");
        assert_eq!(run(&b), "from-B", "not cached from the first call");
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn a_path_prefix_may_hold_semicolons() {
        let (e, r) = peel_env(r"PATH=C:\a;C:\b tool x");
        assert_eq!(e, vec![("PATH".to_string(), r"C:\a;C:\b".to_string())]);
        assert_eq!(r, "tool x");
        // Any other name keeps `;` for the shell: `A=1;tool` is two statements.
        assert_eq!(peel_env("A=1;tool").0.len(), 0);
    }

    #[test]
    fn an_env_prefix_reaches_only_the_first_command_of_a_chain() {
        if resolve::git_bash().is_none() {
            return;
        }
        let line = "QX_E6=one printenv QX_E6 && printenv QX_E6 || echo none";
        let (e, r) = peel_env(line);
        assert!(e.is_empty() && r == line, "a chained line stays whole for bash");
        let out = build_shell(r, "auto").unwrap().output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"), "one\nnone\n");
        // One command: still peeled, as before.
        assert_eq!(peel_env("A=1 echo x").0.len(), 1);
    }

    #[test]
    fn write_atomic_replaces_the_file_whole() {
        let d = std::env::temp_dir().join(format!("qx-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("stub.py");
        write_atomic(&f, "one").unwrap();
        write_atomic(&f, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "two");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temp file left behind");
    }

    #[test]
    fn a_cut_stream_is_flagged_and_bounded() {
        let (sink, done) = capture_from_cap(std::io::Cursor::new(vec![b'x'; 100]), 10);
        done.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(sink.truncated.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(sink.data.lock().unwrap().head.len(), 10);
    }

    #[test]
    fn a_cut_stream_keeps_its_end() {
        let mut log: Vec<u8> = (0..20_000).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
        log.extend_from_slice(b"error: the final failure\n");
        let (sink, done) = capture_from_cap(std::io::Cursor::new(log), 16 * 1024);
        done.recv_timeout(Duration::from_secs(30)).unwrap();
        let (data, cut) = snapshot(&sink);
        let text = String::from_utf8(data).unwrap();
        assert!(cut);
        assert!(text.starts_with("line 0\n"), "{text}");
        assert!(text.ends_with("error: the final failure\n"), "{text}");
        assert!(text.contains(" bytes omitted (capture limit)\n"), "{text}");
        assert!(text.len() <= 16 * 1024 + 64);
        // The kept tail starts on a whole line.
        let after = text.split("(capture limit)\n").nth(1).unwrap();
        assert!(after.starts_with("line "), "{after}");
        // The closing note names what is missing; the old "truncated" wording implied the end.
        let note = cut_note("stdout");
        assert!(note.contains("middle omitted") && !note.contains("truncated"), "{note}");
    }

    #[test]
    fn a_cut_single_line_stays_valid_utf8() {
        // One 3-byte character repeated, no newline: both cuts land mid-character unless snapped.
        for cap in [16 * 1024, 16 * 1024 + 1, 16 * 1024 + 2] {
            let log = "\u{4e2d}".repeat(20_000).into_bytes();
            let (sink, done) = capture_from_cap(std::io::Cursor::new(log), cap);
            done.recv_timeout(Duration::from_secs(30)).unwrap();
            let (data, cut) = snapshot(&sink);
            assert!(cut);
            let text = String::from_utf8(data).expect("the cut must fall on character boundaries");
            assert!(text.contains(" bytes omitted (capture limit)\n"), "{text}");
        }
        assert_eq!(unfinished_char(b"ab"), 0);
        assert_eq!(unfinished_char("a\u{4e2d}".as_bytes()), 0);
        assert_eq!(unfinished_char(&"a\u{4e2d}".as_bytes()[..3]), 2);
        assert_eq!(unfinished_char(&"\u{1f600}".as_bytes()[..3]), 3);
    }

    #[test]
    fn powershell_hands_back_the_real_exit_code() {
        for (cmd, want) in [
            ("cmd /c exit 7", 7),
            ("Get-Item C:\\qx-no-such-zz -ErrorAction Stop", 1),
            ("Write-Output ok", 0),
            // A native failure earlier in the script is not the script's status.
            ("cmd /c exit 7; Write-Output ok", 0),
            // Nor is it once a cmdlet failed after it.
            ("cmd /c exit 7; Get-Item C:\\qx-no-such-zz", 1),
        ] {
            let o = run_captured(build_shell(cmd, "powershell").unwrap(), Some(STARTS)).unwrap();
            assert_eq!(o.code, want, "{cmd}");
            assert!(!o.stderr.contains("CLIXML"), "{cmd}: errors must stay plain text: {}", o.stderr);
        }
    }

    #[test]
    fn a_parked_powershell_answers_like_a_cold_one() {
        let dir = std::env::temp_dir().join(format!("qx-warm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Each script first writes `pid=<its PowerShell>;` to stderr, the same way in both runs.
        let raw = |script: &str| {
            let mut c = build_shell(script, "powershell").unwrap();
            apply_cwd(&mut c, &Some(dir.clone()));
            let o = run_captured(c, Some(STARTS)).unwrap();
            (o.code, o.stdout, o.stderr)
        };
        let run = |script: &str| {
            let (code, out, err) = raw(&format!("[Console]::Error.Write(\"pid=$PID;\"); {script}"));
            let (pid, rest) = err.split_once(';').unwrap();
            (pid[4..].parse::<u32>().unwrap(), (code, out, rest.to_string()))
        };
        let wait_parked = |overall: Instant| {
            let deadline = (Instant::now() + STARTS / 2).min(overall);
            while warm::parked_pid().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            warm::parked_pid()
        };
        // A parked one that went stale (its environment no longer matches) is dropped and
        // refilled, so wait and try again.
        let parked = |script: &str, overall: Instant| {
            while Instant::now() < overall {
                let pid = wait_parked(overall);
                let (ran_on, out) = run(script);
                if pid == Some(ran_on) {
                    return out;
                }
            }
            panic!("never ran on the parked PowerShell in time");
        };
        let cases = [
            "echo a; Write-Error 'e1'; echo b",
            "Write-Output 'caf\u{e9} \u{4e2d}'; (Get-Location).Path; [Environment]::CurrentDirectory",
            "cmd /c exit 7",
            "throw 'boom'",
            "$x = 1\nif ($x) {\n  'multi'\n}",
        ];
        let cold: Vec<_> = cases.iter().map(|c| run(c).1).collect();
        // A parse error is refused unrun and answered by a cold start, word for word.
        let cold_parse = raw("echo (");
        assert!(cold_parse.2.contains("Missing closing ')'"), "{}", cold_parse.2);
        warm::enable();
        raw("exit 0"); // runs cold and parks the first one
        // One time limit for all the retries, counted from here: the cold runs above are not what it bounds.
        let overall = Instant::now() + STARTS * 2;
        for (c, want) in cases.iter().zip(&cold) {
            assert_eq!(&parked(c, overall), want, "{c}");
        }
        wait_parked(overall);
        assert_eq!(raw("echo ("), cold_parse);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_grandchild_holding_the_pipe_cannot_stall_the_reply() {
        let holder = Holder::new("grandchild");
        let t = Instant::now();
        let o = run_captured(build_shell(&holder.line, "cmd").unwrap(), Some(STARTS)).unwrap();
        assert_eq!(o.code, 0);
        assert!(t.elapsed() < STARTS / 2, "the reply stalled: {:?}", t.elapsed());
        holder.assert_not_waited_for();
    }

    #[test]
    fn a_background_child_holding_the_pipes_keeps_no_reader_thread() {
        let slot = ProgressSlot::default();
        set_progress_slot(Some(slot.clone()));
        let holder = Holder::new("readers");
        let t = Instant::now();
        let o = run_captured(build_shell(&format!("{} & echo x", holder.line), "cmd").unwrap(), Some(STARTS));
        set_progress_slot(None);
        let o = o.unwrap();
        assert_eq!(o.code, 0, "stderr: {}", o.stderr);
        assert!(o.stdout.lines().any(|l| l.trim() == "x"), "stdout: {}", o.stdout);
        assert!(t.elapsed() < STARTS / 2, "the reply stalled: {:?}", t.elapsed());
        holder.assert_not_waited_for();
        // A live reader thread holds one more reference to its capture.
        let p = slot.lock().unwrap().take().expect("collect publishes its progress");
        let readers = || std::sync::Arc::strong_count(&p.out) + std::sync::Arc::strong_count(&p.err) - 2;
        let t = Instant::now();
        while readers() > 0 && t.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(readers(), 0, "a reader thread is still blocked on the child's pipe");
        // The drainer keeps the pipes open for the child, and ends once the child has exited.
        drop(holder);
        let t = Instant::now();
        while !orphans::idle() && t.elapsed() < STARTS {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(orphans::idle(), "the drainer thread outlived its last pipe");
    }

    #[test]
    fn a_stream_timeout_kills_the_child() {
        let args = ["-n".to_string(), "300".to_string(), "127.0.0.1".to_string()];
        let mut c = build_command("ping", &args).unwrap();
        let t = std::time::Instant::now();
        assert_eq!(run_stream(&mut c, Some(Duration::from_secs(1))).unwrap(), 124);
        assert!(t.elapsed() < STARTS / 2, "{:?}", t.elapsed());
    }

    #[test]
    fn cmd_c_with_separate_arguments_still_expands_variables() {
        let args = ["/c".to_string(), "echo".to_string(), "%QX_C_ARG%".to_string()];
        let mut c = build_command("cmd", &args).unwrap();
        c.env("QX_C_ARG", "expanded");
        let o = run_captured(c, Some(STARTS)).unwrap();
        assert_eq!(o.stdout.trim(), "expanded", "stderr: {}", o.stderr);
    }

    #[test]
    fn process_output_in_the_oem_code_page_is_decoded() {
        // `dir`, `tree` and localized errors print in the console's code page, not UTF-8.
        let s = decode_output(b"ok \xe2\x9c\x93\ncaf\x82\n".to_vec());
        assert!(s.starts_with("ok \u{2713}\n"), "a UTF-8 line stays UTF-8: {s:?}");
        assert!(!s.contains('\u{fffd}'), "{s:?}");
        // 0x82 is `é` in the Western OEM pages; other pages map it to something else.
        if matches!(std_handles::oem_code_page(), 437 | 850 | 858) {
            assert!(s.ends_with("caf\u{e9}\n"), "{s:?}");
        }
        // `cut -b1-8` of a box-drawing line: only the character it cut is lost.
        assert_eq!(decode_output(b"\xe2\x94\x80\xe2\x94\x80\xe2\x94\n".to_vec()), "\u{2500}\u{2500}\u{fffd}\n");
    }

    #[test]
    fn qx_does_not_hand_its_own_stdio_to_children() {
        // A daemon started by a command would otherwise hold qx's stdout (an MCP pipe) open forever.
        seal_std_handles();
        for (name, inheritable) in std_handles::inheritable() {
            assert!(!inheritable, "{name} is still inheritable");
        }
    }

    #[test]
    fn cmd_quote_neutralises_a_bare_quote() {
        // An odd `"` flips cmd's quote state, and the `&` after it runs as a second command.
        assert_eq!(cmd_quote("a\"b"), "\"a\"\"b\"");
        assert_eq!(cmd_quote("plain"), "plain");
        assert_eq!(cmd_quote("a b"), "\"a b\"");
    }

    #[test]
    fn a_bare_quote_in_an_argument_cannot_start_a_second_command() {
        let args = ["/b".to_string(), "a\"b".to_string(), "c&echo PWNED".to_string()];
        let o = run_captured(build_command("dir", &args).unwrap(), Some(STARTS)).unwrap();
        assert!(
            !o.stdout.contains("PWNED") && !o.stderr.contains("PWNED"),
            "the second command ran: stdout={:?} stderr={:?}",
            o.stdout,
            o.stderr
        );
    }

    #[test]
    fn cmd_c_receives_its_text_unmangled() {
        let args = ["/c".to_string(), "echo \"a b\"".to_string()];
        let o = run_captured(build_command("cmd", &args).unwrap(), Some(STARTS)).unwrap();
        assert_eq!(o.stdout.trim(), "\"a b\"", "stderr: {}", o.stderr);
    }

    #[test]
    fn a_snapshot_closes_the_capture_to_later_bytes() {
        struct Fed(mpsc::Receiver<Vec<u8>>);
        impl Read for Fed {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.0.recv() {
                    Ok(chunk) => {
                        buf[..chunk.len()].copy_from_slice(&chunk);
                        Ok(chunk.len())
                    }
                    Err(_) => Ok(0),
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        let (sink, done) = capture_from_cap(Fed(rx), 1024);
        tx.send(b"early".to_vec()).unwrap();
        let t = Instant::now();
        while sink.data.lock().unwrap().head.len() < 5 && t.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (data, _) = snapshot(&sink);
        assert_eq!(data, b"early");
        // a daemon that keeps writing after the call returned must not grow a hidden buffer
        tx.send(b"late".to_vec()).unwrap();
        drop(tx);
        done.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(sink.data.lock().is_ok_and(|b| b.head.is_empty() && b.tail.is_empty()), "bytes after the snapshot were buffered");
    }

    #[test]
    fn a_captured_child_gets_no_stdin_by_default() {
        let c = build_command("findstr", &["^".to_string()]).unwrap();
        let o = run_captured(c, Some(STARTS)).unwrap();
        assert_eq!((o.code, o.stdout.as_str()), (1, ""));
    }
}
