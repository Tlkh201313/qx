use super::*;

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
