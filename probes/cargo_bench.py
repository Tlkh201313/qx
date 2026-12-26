"""How long cargo takes on this repository and how many cores are busy meanwhile (all of the machine's, from GetSystemTimes). Each variant has a target
folder of its own: from nothing, after a real edit in one function (three times, the middle one), and with nothing changed. usage: cargo_bench.py <repo>"""
import ctypes as C, os, re, statistics as st, subprocess as sp, sys, time
repo = os.path.abspath(sys.argv[1]); k = C.WinDLL("kernel32"); cores = os.cpu_count(); src = os.path.join(repo, "src", "near.rs"); text = open(src, encoding="utf-8", newline="").read()
def busy():
    i, a, b = (C.c_ulonglong() for _ in range(3)); k.GetSystemTimes(C.byref(i), C.byref(a), C.byref(b)); return (a.value + b.value - i.value) / 1e7
def run(args, env):
    b, t = busy(), time.perf_counter(); r = sp.run(["cargo", *args], cwd=repo, env=os.environ | env, capture_output=True, text=True, encoding="utf-8", errors="replace"); w = time.perf_counter() - t
    if r.returncode: raise SystemExit(r.stderr[-1500:])
    return w, (busy() - b) / w
edit = [0]
def touch():
    edit[0] += 1; m = re.search(r"pub (?:\(crate\) )?fn plain\([^{]*\{", text); at = m.end()
    open(src, "w", encoding="utf-8", newline="").write(text[:at] + f"\n    if p_edit() == {edit[0]} {{ eprintln!(\"{edit[0]}\"); }}\n" + text[at:] + "\nfn p_edit() -> u32 { std::process::id() }\n")
lld = {"CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER": "rust-lld.exe", "CARGO_PROFILE_DEV_DEBUG": "line-tables-only"}
V = [("test --no-run, as the repo has it", ["test", "--no-run"], {}), ("+ rust-lld, line tables", ["test", "--no-run"], lld), ("+ opt-level 1", ["test", "--no-run"], lld | {"CARGO_PROFILE_DEV_OPT_LEVEL": "1"}), ("+ opt-level 0", ["test", "--no-run"], lld | {"CARGO_PROFILE_DEV_OPT_LEVEL": "0"}),
     ("opt 2 + parallel front end (unstable)", ["test", "--no-run"], lld | {"RUSTC_BOOTSTRAP": "1", "CARGO_ENCODED_RUSTFLAGS": "-Ctarget-feature=+crt-static\x1f-Zthreads=8"}), ("opt 0 + parallel front end (unstable)", ["test", "--no-run"], lld | {"CARGO_PROFILE_DEV_OPT_LEVEL": "0", "RUSTC_BOOTSTRAP": "1", "CARGO_ENCODED_RUSTFLAGS": "-Ctarget-feature=+crt-static\x1f-Zthreads=8"}),
     ("check", ["check"], {}), ("clippy --all-targets", ["clippy", "--all-targets"], {}), ("build --release (thin LTO, 1 unit)", ["build", "--release"], lld), ("release, 16 units, no LTO, incremental", ["build", "--release"], lld | {"CARGO_PROFILE_RELEASE_LTO": "false", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16", "CARGO_PROFILE_RELEASE_INCREMENTAL": "true"})]
print(f"BOARD {cores} cores; wall seconds and busy cores"); print(f"BOARD {'':42}{'from nothing':>18}{'after one edit':>18}{'nothing changed':>18}")
try:
    for n, (name, args, env) in enumerate(V):
        env = env | {"CARGO_TARGET_DIR": rf"C:\ct\{n}"}; open(src, "w", encoding="utf-8", newline="").write(text)
        a = run(args, env); e = []
        for _ in range(3): touch(); e.append(run(args, env))
        e.sort(); z = sorted(run(args, env) for _ in range(5))[2]
        print(f"BOARD {name:42}" + "".join(f"{w:10.2f} s {c:4.1f} c" for w, c in (a, e[1], z)), flush=True)
finally: open(src, "w", encoding="utf-8", newline="").write(text)
