//! Linker settings that make a start of qx.exe cheaper. They live here because `cargo install --git` reads
//! this file and not `.cargo/config.toml`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for arg in [
        // Loaded with the first HashMap, not at every start.
        "/DELAYLOAD:bcryptprimitives.dll",
        "delayimp.lib",
        // Windows looks for a manifest file beside an exe that has none inside.
        "/MANIFEST:EMBED",
        // The DLLs qx names come from System32, never from the folder qx.exe lies in.
        "/DEPENDENTLOADFLAG:0x800",
    ] {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
}
