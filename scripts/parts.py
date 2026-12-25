"""parts.py <seconds> <fresh rounds> <name=exe>..: where the time of a start goes, for small programs, signed and unsigned ones and qx builds.
Phases: create (CreateProcess returns), load (until main), own (main until the last instruction), end (until the process is gone).
Then the first start of a new copy of each exe: what a virus scanner asks for a file it has not seen."""
import _winapi, ctypes, json, os, random, re, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
import pe

LIMIT, FRESH = float(sys.argv[1]), int(sys.argv[2]); QX = dict(a.split("=", 1) for a in sys.argv[3:])
SHORT = Path(tempfile.mkdtemp(prefix="qxparts_")); D = SHORT.resolve()   # %TEMP% may be an 8.3 name, which costs a start 2 ms
(D / "fresh").mkdir(); (D / "cwd/.git").mkdir(parents=True)
K = ctypes.WinDLL("kernel32"); _t = ctypes.c_int64(); K.QueryPerformanceFrequency(ctypes.byref(_t)); FREQ = _t.value / 1e3
def now(): K.QueryPerformanceCounter(ctypes.byref(_t)); return _t.value

# ---- the programs
MARK = '''#[link(name="kernel32")] extern "system" { fn QueryPerformanceCounter(t:*mut i64)->i32; }
fn q()->i64{ let mut t=0; unsafe{QueryPerformanceCounter(&mut t)}; t }
'''
BARE = '''#![no_std] #![no_main]
#[panic_handler] fn p(_:&core::panic::PanicInfo)->!{ loop{} }
#[link(name="kernel32")] extern "system" { fn ExitProcess(c:u32)->!; }
%s
#[no_mangle] static _fltused:i32=0;
#[no_mangle] pub extern "C" fn start()->!{ unsafe{ExitProcess(%s)} }
'''
(D / "pad.bin").write_bytes(random.Random(1).randbytes(7_000_000))
def tiny(top="", body=""): return top + MARK + "fn main(){ let a=q(); " + body + ' eprintln!("@main {a}\\n@exit {}", q()); }\n'
USE = "if std::env::args().count()==99 { %s } "
SRC = {
    "bare": (BARE % ("", "0"), ["-C", "panic=abort", "-C", "link-args=/ENTRY:start /NODEFAULTLIB /SUBSYSTEM:CONSOLE"]),
    "bare+7MB": (BARE % ('static P:&[u8;7000000]=include_bytes!("pad.bin");', "*core::hint::black_box(P.as_ptr()) as u32 & 0"), ["-C", "panic=abort", "-C", "link-args=/ENTRY:start /NODEFAULTLIB /SUBSYSTEM:CONSOLE"]),
    "bare, no console": (BARE % ("", "0"), ["-C", "panic=abort", "-C", "link-args=/ENTRY:start /NODEFAULTLIB /SUBSYSTEM:WINDOWS"]),
    "tiny": (tiny(), []),
    # The C runtime left out at the end, then at both ends (a panic could not unwind in the last one).
    "tiny+ExitProcess": (tiny('#[link(name="kernel32")] extern "system" { fn ExitProcess(c:u32)->!; }\n').replace("q()); }\n", "q()); unsafe{ExitProcess(0)} }\n"), []),
    "tiny, own entry": ("#![no_main]\n" + tiny('#[link(name="kernel32")] extern "system" { fn ExitProcess(c:u32)->!; }\n').replace("fn main(){", '#[no_mangle] pub extern "system" fn start()->u32{').replace("q()); }\n", "q()); unsafe{ExitProcess(0)} }\n"), ["-C", "link-args=/ENTRY:start /SUBSYSTEM:CONSOLE /DEFAULTLIB:libucrt.lib"]),
    "tiny+manifest": (tiny(), ["-C", "link-args=/MANIFEST:EMBED /MANIFESTUAC:level='asInvoker'"]),
    "tiny+terminate": (tiny('#[link(name="kernel32")] extern "system" { fn TerminateProcess(h:isize,c:u32)->i32; }\n').replace("q()); }\n", "q()); unsafe{TerminateProcess(-1,0);} }\n"), []),
    "tiny dyn CRT": (tiny(), None),
    "tiny+7MB": (tiny('static P: &[u8] = include_bytes!("pad.bin");\n', USE % 'println!("{}", P.iter().map(|b| *b as u64).sum::<u64>());'), []),
    "tiny+winmm": (tiny('#[link(name="winmm")] extern "system" { fn timeBeginPeriod(p:u32)->u32; }\n', USE % "unsafe{timeBeginPeriod(1);}"), []),
    "tiny+advapi32": (tiny('#[link(name="advapi32")] extern "system" { fn RegCloseKey(h:usize)->i32; }\n', USE % "unsafe{RegCloseKey(0);}"), []),
    "tiny+bcrypt": (tiny('#[link(name="bcrypt")] extern "system" { fn BCryptCloseAlgorithmProvider(h:usize,f:u32)->i32; }\n', USE % "unsafe{BCryptCloseAlgorithmProvider(0,0);}"), []),
    "tiny+hashmap": (tiny("", 'let mut m=std::collections::HashMap::new(); m.insert(a,1); std::hint::black_box(&m);'), []),
    "tiny+thread": (tiny("", "std::thread::spawn(||{}).join().unwrap();"), []),
}
if os.environ.get("PARTS_SMALL"): SRC = {n: v for n, v in SRC.items() if re.match(os.environ["PARTS_SMALL"], n)}
exes = {}                                              # name -> argv
def add(name, argv): exes[name] = [str(argv[0]), *argv[1:]]
for n, (src, flags) in SRC.items():
    f = D / (re.sub(r"\W", "_", n) + ".rs"); f.write_text(src); out = f.with_suffix(".exe")
    crt = [] if flags is None else ["-C", "target-feature=+crt-static"]
    r = subprocess.run(["rustc", "-O", "-C", "strip=symbols", *crt, *(flags or []), str(f), "-o", str(out)], cwd=D, capture_output=True, text=True)
    if r.returncode: print(f"no {n}: {r.stderr[-600:]}"); continue
    add(n, [out])
add("cmd /c exit", [os.environ["COMSPEC"], "/c", "exit"])
top = Path(shutil.which("git")).resolve().parents[1]
real = next((p for r in (top, top.parent) for m in ("mingw64", "ucrt64", "clang64") if (p := r / m / "bin/git.exe").is_file()), None)
print("git:", shutil.which("git"), "->", real)
def signed_pair(name, exe, dlls=()):
    """The exe and a copy without its signature, both in our folder: only the signature differs."""
    for d in dlls: shutil.copy2(d, D); shutil.copy2(d, D / "fresh")
    a, b = D / f"{name}_signed.exe", D / f"{name}_plain.exe"; shutil.copyfile(exe, a); pe.unsign(a, b)
    add(f"{name} signed", [a, "--version"]); add(f"{name} unsigned", [b, "--version"])
if real and FRESH: signed_pair("git", real, list(real.parent.glob("*.dll")))
if FRESH and shutil.which("gh"): signed_pair("gh", shutil.which("gh"))
# Every exe in one folder: where an exe lies changes what its start costs. The same qx in other places, to see how much.
for n, e in QX.items(): shutil.copyfile(e, D / f"{n}.exe"); QX[n] = str(D / f"{n}.exe"); add(f"{n} --version", [QX[n], "--version"]); add(f"{n} echo", [QX[n], "echo", "hi"])
home, one = Path.home(), next(iter(QX)); places = {"~/.cargo/bin": home / ".cargo/bin", "an 8.3 path": SHORT, "D:": Path("D:/qxplace")}
if os.environ.get("CI"):
    for p, d in places.items():
        if Path(d.anchor).exists(): d.mkdir(parents=True, exist_ok=True); shutil.copyfile(QX[one], d / "qxplace.exe"); add(f"{one} in {p}", [d / "qxplace.exe", "--version"])
for n in QX:
    if n in ("base", "lean"):
        add(f"{n} echo, logs off", [QX[n], "echo", "hi"]); add(f"{n} echo, big logs", [QX[n], "echo", "hi"]); add(f"{n} check", [QX[n], "check", "git status"])

# ---- environments: an empty log folder per build, or one with logs as full as a real user's
def env_for(name):
    e = dict(os.environ, QX_QPC="1", QX_CLIENT="bench"); home = D / "home" / re.sub(r"\W", "_", name); (home / "qx/history").mkdir(parents=True, exist_ok=True)
    e["LOCALAPPDATA"] = str(home)
    if "logs off" in name: e["QX_STATS"] = e["QX_HISTORY"] = "off"
    if "big logs" in name:
        row = json.dumps({"ts": 1760000000, "tool": "cli", "cmd": "git", "ms": 12, "code": 0, "in": 900, "out": 700, "c": "claude-code"}) + "\n"
        (home / "qx/stats.jsonl").write_text(row * (6_000_000 // len(row)), newline="\n")
        subprocess.run(exes[name], env=e, cwd=D / "cwd", capture_output=True)   # names the history file
        h = next((home / "qx/history").glob("*.log")); line = "0123456789abcdef " + json.dumps({"cmd": "git log", "code": 0, "ms": 5, "reply": "x" * 900, "ts": 1760000000}) + "\n"
        h.write_text(line * (3_000_000 // len(line)), newline="\n")
    return e
envs = {n: env_for(n) for n in exes}

# ---- one start
import msvcrt
NUL = msvcrt.get_osfhandle(os.open("NUL", os.O_RDWR)); os.set_handle_inheritable(NUL, True)
def start(name, argv=None):
    r, w = _winapi.CreatePipe(None, 65536); os.set_handle_inheritable(w, True)
    si = subprocess.STARTUPINFO(dwFlags=subprocess.STARTF_USESTDHANDLES, hStdInput=NUL, hStdOutput=w, hStdError=w)
    line = subprocess.list2cmdline(argv or exes[name])
    t0 = now(); hp, ht, *_ = _winapi.CreateProcess(None, line, None, None, True, 0, envs[name], str(D / "cwd"), si); t1 = now()
    _winapi.CloseHandle(ht); _winapi.CloseHandle(w); _winapi.WaitForSingleObject(hp, 60000); t4 = now()
    code = _winapi.GetExitCodeProcess(hp); _winapi.CloseHandle(hp); text = b""
    try:
        while True: text += _winapi.ReadFile(r, 65536)[0]
    except OSError: pass
    _winapi.CloseHandle(r)
    if code: raise SystemExit(f"{line}: exit {code} {text[:300]}")
    m = {k: int(v) for k, v in re.findall(rb"@(\w+) (\d+)", text)}; out = {"total": t4 - t0, "create": t1 - t0}
    if b"main" in m:
        at = {k.decode(): v for k, v in m.items()}; out |= {"load": at["main"] - t1, "own": at["exit"] - at["main"], "end": t4 - at["exit"]}
        prev = at["main"]
        for k in ("judged", "reply", "done", "history", "stats"):
            if k in at: out[k] = at[k] - prev; prev = at[k]
    return {k: v / FREQ for k, v in out.items()}

print("\n".join(f"{n}: {', '.join(pe.Pe(a[0]).imports())}" for n, a in exes.items() if n.startswith(("bare", "tiny", "git signed")) or n.endswith("--version")))
first = {n: start(n)["total"] for n in exes}
got = {n: [] for n in exes}; end = time.time() + LIMIT; k = 0; print("timing", flush=True); order = list(exes)
while time.time() < end or k < 5:
    random.Random(k // 2).shuffle(order)
    for n in (order if k % 2 else order[::-1]): got[n].append(start(n))
    k += 1
med = lambda n, f, q=.5: (lambda v: f"{sorted(v)[int(len(v) * q)]:.2f}" if v else "")([x[f] for x in got[n] if f in x])
F = ("create", "load", "own", "end", "judged", "reply", "done", "history", "stats")
print(f"\n### {k} alternating starts each, ms\n| program | MB | first | p10 | median | " + " | ".join(F) + " |\n" + "|---" * (5 + len(F)) + "|")
for n in exes: print(f"| {n} | {os.path.getsize(exes[n][0]) / 1e6:.1f} | {first[n]:.0f} | {med(n, 'total', .1)} | **{med(n, 'total')}** | " + " | ".join(med(n, f) for f in F) + " |")

# ---- the first start of a file nobody has seen; `twice` is the next start of the same file
if FRESH:
    names = [n for n in exes if n.startswith(("bare", "tiny+7MB", "git ", "gh ")) or n == "tiny" or n.endswith("--version")]; new = {n: [] for n in names}
    for i in range(FRESH):
        random.Random(i).shuffle(names)
        for j, n in enumerate(names):
            c = D / "fresh" / f"{i}_{j}.exe"; shutil.copyfile(exes[n][0], c); argv = [str(c), *exes[n][1:]]; new[n].append((start(n, argv)["total"], start(n, argv)["total"]))
            try: c.unlink()
            except OSError: pass          # a scanner still has it open; the folder goes at the end
    print(f"\n### first start of a new copy, {FRESH} copies each, ms\n| program | MB | first p10 | first median | second median |\n|---|---|---|---|---|")
    for n in sorted(new): a, b = zip(*new[n]); print(f"| {n} | {os.path.getsize(exes[n][0]) / 1e6:.1f} | {sorted(a)[len(a) // 10]:.1f} | **{statistics.median(a):.1f}** | {statistics.median(b):.1f} |")
shutil.rmtree(D, ignore_errors=True)
