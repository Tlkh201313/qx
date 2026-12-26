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
    edit[0] += 1; m = re.search(r"fn plain\([^{]*\{", text); at = m.end()
    open(src, "w", encoding="utf-8", newline="").write(text[:at] + f"\n    if p_edit() == {edit[0]} {{ eprintln!(\"{edit[0]}\"); }}\n" + text[at:] + "\nfn p_edit() -> u32 { std::process::id() }\n")
lld = {"CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER": "rust-lld.exe", "CARGO_PROFILE_DEV_DEBUG": "line-tables-only"}
deps2 = ["--config", "profile.dev.package.'*'.opt-level=2"]; O = "CARGO_PROFILE_DEV_OPT_LEVEL"
V = [("opt 2, as the repo has it", [], {}), ("opt 2, lld", [], lld), ("opt 1, lld", [], lld | {O: "1"}), ("opt 0, lld, libraries at 2", deps2, lld | {O: "0"}), ("opt 0, lld", [], lld | {O: "0"}), ("opt 1, lld, libraries at 2, no overflow checks", deps2 + ["--config", "profile.dev.overflow-checks=false"], lld | {O: "1"})]
print(f"BOARD {cores} cores; one edit, then the whole suite (middle of 3 builds, better of 2 suite runs)")
try:
    for n, (name, conf, env) in enumerate(V):
        env = env | {"CARGO_TARGET_DIR": rf"C:\ct\{n}"}; open(src, "w", encoding="utf-8", newline="").write(text); full = run([*conf, "test", "--no-run"], env); e = []
        for _ in range(3): touch(); e.append(run([*conf, "test", "--no-run"], env))
        open(src, "w", encoding="utf-8", newline="").write(text); run([*conf, "test", "--no-run"], env); suite = []; bad = ""
        for _ in range(2):
            b, t = busy(), time.perf_counter(); r = sp.run(["cargo", *conf, "test"], cwd=repo, env=os.environ | env, capture_output=True, text=True, encoding="utf-8", errors="replace"); w = time.perf_counter() - t; suite.append((w, (busy() - b) / w))
            bad = " ".join(re.findall(r"^test (\S+) \.\.\. FAILED", r.stdout, re.M)[:5]) or bad; ok = sum(map(int, re.findall(r"(\d+) passed", r.stdout)))
        b = sorted(e)[1]; q = min(suite); print(f"BOARD {name:48} from nothing {full[0]:6.1f} s | edit {b[0]:6.1f} s {b[1]:.1f} c + suite {q[0]:6.1f} s {q[1]:.1f} c = {b[0] + q[0]:6.1f} s | {ok} passed {('FAILED ' + bad) if bad else ''}", flush=True)
finally: open(src, "w", encoding="utf-8", newline="").write(text)
