//! The stub modules that make Python start faster, and writing them to disk.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Skip startup hooks that import all of pip and importlib.resources on every
/// Python start. Default `tls` keeps system-cert injection through a lazy
/// shim; `1` skips it (max speed); `off`/`0` runs the hooks untouched.
pub(super) fn apply_python_fast(cmd: &mut Command) {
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
pub(super) const CERTS_STUB: &str = "def bootstrap():\n    return None\n";

/// Keeps the system trust store for requests/urllib3, but injects it directly
/// instead of importing all of pip. pip's `--trusted-host` adapter patch runs
/// lazily when pip's session module is imported.
pub(super) const CERTS_TLS_STUB: &str = r#"_bootstrapped = False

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

pub(super) fn ensure_python_stub(dir: &Path, certs: &str) -> std::io::Result<()> {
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

pub(super) fn is_python(program: &str, exe: &Path) -> bool {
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
