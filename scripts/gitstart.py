"""gitstart.py <seconds> [trace]: where the time of a git start goes, and what makes the real git.exe faster without changing an answer.
Works in folders it makes itself. `trace` adds one ETW recording (needs an administrator, as on a GitHub runner)."""
import ctypes as C, os, re, shutil, statistics, subprocess, sys, tempfile, time
import xml.etree.ElementTree as ET
from collections import Counter
from ctypes import wintypes as W
from pathlib import Path

LIMIT = float(sys.argv[1]); TRACE = "trace" in sys.argv[2:]
k = C.WinDLL("kernel32", use_last_error=True)
k.CreateNamedPipeW.restype = W.HANDLE
k.CreateNamedPipeW.argtypes = [W.LPCWSTR, W.DWORD, W.DWORD, W.DWORD, W.DWORD, W.DWORD, W.DWORD, C.c_void_p]
k.PeekNamedPipe.argtypes = [W.HANDLE, C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.POINTER(W.DWORD), C.POINTER(W.DWORD)]
k.ReadFile.argtypes = [W.HANDLE, C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.c_void_p]
k.CloseHandle.argtypes = [W.HANDLE]
NO_WINDOW, DETACHED = 0x08000000, 0x8

def layout():
    for root in Path(shutil.which("git")).resolve().parents:
        for f in ("ucrt64", "mingw64", "clangarm64"):
            if (root / f / "bin/git.exe").is_file(): return root, f
    sys.exit("no Git for Windows")
ROOT, FLAVOR = layout(); GIT = str(ROOT / FLAVOR / "bin/git.exe")
TMP = Path(tempfile.mkdtemp(prefix="qxstart_"))
BASE = {n: v for n, v in os.environ.items() if not n.upper().startswith("GIT_")}
BASE["PATH"] = os.pathsep.join([str(ROOT / FLAVOR / "bin"), str(ROOT / "usr/bin"), BASE.get("PATH", BASE.get("Path", ""))])
BASE.update(GIT_EDITOR="true", GIT_TERMINAL_PROMPT="0")

def git(d, *a): return subprocess.run([GIT, *a], cwd=d, env=BASE, check=True, capture_output=True, creationflags=NO_WINDOW).stdout
def repo(name, files, commits=30):
    d = TMP / name; d.mkdir(); git(d, "init", "-q", "-b", "main"); git(d, "config", "user.name", "t"); git(d, "config", "user.email", "t@t")
    for i in range(files):
        f = d / f"d{i % 40}" / f"s{i % 7}" / f"f{i}.txt"; f.parent.mkdir(parents=True, exist_ok=True); f.write_text(f"file {i}\n" * 5)
    git(d, "add", "."); git(d, "commit", "-qm", "all")
    for i in range(commits): (d / "d0/s0/f0.txt").write_text(f"{i}\n"); git(d, "commit", "-qam", f"change {i}")
    (d / "d0/s0/f0.txt").write_text("edited\n"); (d / "new.txt").write_text("new\n"); time.sleep(1.1); git(d, "status")
    return d
def ms(argv, d, env=BASE, flags=NO_WINDOW):
    t = time.perf_counter(); r = subprocess.run(argv, cwd=d, env=env, stdin=subprocess.DEVNULL, capture_output=True, creationflags=flags)
    return (time.perf_counter() - t) * 1e3, r.stdout

n = 0
def park(d, args, env=BASE):
    """A git that has started and stops in its third trace write, before it opens a repository."""
    global n; n += 1; name = f"qx-start-{os.getpid()}-{n}"
    hs = [k.CreateNamedPipeW(rf"\\.\pipe\{name}", 1, 8, 2, 0, 0, 0, None) for _ in range(2)]
    t = time.perf_counter()
    p = subprocess.Popen([GIT, "-C", str(d), *args], cwd=os.environ["SystemRoot"], env=dict(env, GIT_TRACE2_PERF=f"//./pipe/{name}"),
                         stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=NO_WINDOW)
    seen = 0; buf = C.create_string_buffer(8192); got = W.DWORD()
    while time.perf_counter() - t < 5 and p.poll() is None:
        for h in hs:
            if k.PeekNamedPipe(h, buf, 8192, C.byref(got), None, None) and got.value:
                if b"ancestry" in buf.raw[:got.value]: return p, hs, (time.perf_counter() - t) * 1e3
                k.ReadFile(h, buf, 8192, C.byref(got), None); seen += 1
        time.sleep(.0003)
    sys.exit(f"git did not park: {seen} lines, exit {p.poll()}, {p.communicate()}")
def release(parked):
    p, hs, _ = parked; t = time.perf_counter()
    for h in hs: k.CloseHandle(h)
    out = p.communicate()[0]; return (time.perf_counter() - t) * 1e3, out

def etw(label, argv, d, env=BASE):
    """One recording: DLLs, files opened, folders looked up, registry keys, against the clock of the process."""
    etl, xml, provs = TMP / "t.etl", TMP / "t.xml", TMP / "provs.txt"
    provs.write_text("Microsoft-Windows-Kernel-Process 0x70 5\nMicrosoft-Windows-Kernel-File 0x1ff0 5\nMicrosoft-Windows-Kernel-Registry 0xffff 5\n")
    for f in (etl, xml): f.unlink(missing_ok=True)
    r = subprocess.run(["logman", "start", "qxgit", "-pf", str(provs), "-o", str(etl), "-ets", "-bs", "1024", "-nb", "64", "256"], capture_output=True, text=True)
    if r.returncode: print("no ETW:", r.stdout, r.stderr); return
    p = subprocess.Popen(argv, cwd=d, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE); p.communicate(); pid = p.pid
    time.sleep(.5); subprocess.run(["logman", "stop", "qxgit", "-ets"], capture_output=True)
    subprocess.run(["tracerpt", str(etl), "-o", str(xml), "-of", "XML", "-y"], capture_output=True)
    ns = "{http://schemas.microsoft.com/win/2004/08/events/event}"; rows = []; started = {}
    for _, e in ET.iterparse(xml):
        if e.tag != ns + "Event": continue
        s = e.find(ns + "System"); prov = s.find(ns + "Provider").get("Name", ""); eid = int(s.find(ns + "EventID").text)
        stamp = s.find(ns + "TimeCreated").get("SystemTime"); own = int(s.find(ns + "Execution").get("ProcessID"))
        data = {x.get("Name"): (x.text or "").strip() for x in e.iter(ns + "Data")}
        sec = re.search(r"T(\d+):(\d+):([\d.]+)", stamp); at = int(sec[1]) * 3600 + int(sec[2]) * 60 + float(sec[3])
        kind = prov.rsplit("-", 1)[-1]
        if kind == "Process" and eid == 1: started[int(data["ProcessID"], 0)] = (at, data.get("ImageName", ""), int(data.get("ParentProcessID", "0"), 0))
        target = int(data["ProcessID"], 0) if kind == "Process" and "ProcessID" in data else own
        rows.append((at, kind, eid, target, data)); e.clear()
    if pid not in started: print("ETW saw no start of git", len(rows)); return
    t0 = started[pid][0]; mine = [(1e3 * (a - t0), kd, i, x) for a, kd, i, q, x in rows if q == pid]
    print(f"\n### {label}: {len(mine)} events of its own")
    print("started beside it:", [i.rsplit(chr(92), 1)[-1] for q, (a, i, parent) in started.items() if parent == pid or a >= t0 and q != pid and "conhost" in i.lower()])
    dll = [(a, x["ImageName"].rsplit("\\", 1)[-1]) for a, kd, i, x in mine if kd == "Process" and i == 5]
    end = [a for a, kd, i, x in mine if kd == "Process" and i == 2]
    print(f"{len(dll)} images; ms after the start: " + ", ".join(f"{f} {a:.2f}" for a, f in dll)); print("end of the process:", [f"{a:.2f}" for a in end])
    files = [(a, x.get("FileName", "")) for a, kd, i, x in mine if kd == "File" and i in (12, 30)]
    short = lambda f: re.sub(r"^\\Device\\HarddiskVolume\d+", "", f).replace(str(d)[2:], "<repo>")
    print(f"{len(files)} files and folders opened or asked for; registry events {sum(kd == 'Registry' for _, kd, _, _ in mine)}, {Counter(i for _, kd, i, _ in mine if kd == 'Registry').most_common(5)}")
    # Where it spends its time: the longest stretches without a registry call count as one step each.
    keys = Counter(re.sub(r"[0-9a-fA-F-]{8,}", "#", x.get("RelativeName") or x.get("KeyName") or "") for _, kd, _, x in mine if kd == "Registry")
    print("registry keys by name:", [kv for kv in keys.most_common(9)])
    reg = [a for a, kd, _, _ in mine if kd == "Registry"]
    if reg: print(f"registry from {reg[0]:.2f} to {reg[-1]:.2f}; events per ms:", dict(sorted(Counter(int(a) for a in reg).items())))
    marks = [(a, short(x.get("ImageName") or x.get("FileName") or f"event {kd} {i}")[-60:]) for a, kd, i, x in mine if kd != "Registry"]
    gaps = sorted(((b[0] - a[0], a, b) for a, b in zip(marks, marks[1:])), reverse=True)[:12]
    for g, a, b in sorted(gaps, key=lambda x: x[1][0]): print(f"  {g:6.2f} ms between {a[0]:.2f} {a[1]} and {b[0]:.2f} {b[1]}")

def same_answers(locales):
    """Commands whose answer could depend on the character type of the locale, in every way to set it."""
    d = TMP / "loc"; d.mkdir(); git(d, "init", "-q", "-b", "main"); git(d, "config", "user.name", "J\u00fcrg"); git(d, "config", "user.email", "t@t")
    (d / ".gitattributes").write_text("*.c diff=cpp\n*.py diff=python\n"); words = "\u00c9t\u00e9 stra\u00dfe \u00fcber na\u00efve CAF\u00c9 caf\u00e9 \u0130 \u4e2d\n"
    for f, enc in (("u.txt", "utf-8"), ("l.txt", "cp1252"), ("u.c", "utf-8"), ("l.c", "cp1252"), ("\u00c9t\u00e9.txt", "utf-8")):
        body = (words if enc == "utf-8" else words[:-6]) + "int \u00e9t\u00e9(void)\n{\n" + "".join(f"  a{i} = \u00e9{i};\n" for i in range(20)) + "}\n"
        (d / f).write_bytes(body.encode(enc))
    git(d, "add", "."); git(d, "commit", "-qm", "\u00c9t\u00e9 \u00e0 la plage")
    for f in ("u.txt", "l.txt", "u.c", "l.c"): (d / f).write_bytes((d / f).read_bytes().replace(b"a15 =", b"b15\xe9 =").replace(b"a16", b"a\xc3\xa916"))
    asks = [["grep", "-i", "\u00c9T\u00c9"], ["grep", "-ic", "-E", "caf\u00c9"], ["grep", "-oE", "[[:alpha:]]+"], ["grep", "-ohE", r"\w+"], ["grep", "-ohP", r"\w+"], ["grep", "-ciP", "\u00c9"], ["grep", "-w", "t"], ["log", "-i", "--grep=\u00e9T\u00c9", "--oneline"],
            ["log", "-G[[:upper:]]\u00c9", "--oneline"], ["log", "-i", "--author=J\u00dcRG", "--oneline"], ["diff"], ["diff", "--word-diff", "--word-diff-regex=[[:alnum:]]+"], ["diff", "--word-diff=porcelain", "--", "u.c", "l.c"], ["diff", "--stat"], ["status", "--short"], ["status"],
            ["ls-files"], ["-c", "core.quotepath=off", "ls-files"], ["log", "-1", "--date=format:%A %B %x %X", "--format=%ad %an %s"], ["log", "-1", "--stat"], ["show", "--name-only"], ["nonsense"], ["log", "no-such-rev"], ["blame", "HEAD", "--", "u.c"], ["shortlog", "-s", "HEAD"]]
    ask = lambda a, e: (lambda r: (r.returncode, r.stdout, r.stderr))(subprocess.run([GIT, *a], cwd=d, env=dict(BASE, **e), stdin=subprocess.DEVNULL, capture_output=True))
    # The whole character table as git's regex sees it: every byte against every class, and which bytes are one letter in two cases.
    t = TMP / "table"; t.mkdir(); git(t, "init", "-q"); (t / "t").write_bytes(b"".join(b"%02x " % b + bytes([b]) + b"\n" for b in range(1, 256) if b != 10)); git(t, "add", ".")
    def table(e):
        g = lambda *a: subprocess.run([GIT.encode(), b"grep", b"-a", b"-h", *a], cwd=t, env=dict(BASE, **e), stdin=subprocess.DEVNULL, capture_output=True).stdout
        classes = {c: g(b"-E", b"^.. [[:" + c.encode() + b":]]$") for c in ("alpha", "digit", "alnum", "upper", "lower", "space", "blank", "punct", "print", "graph", "cntrl", "xdigit")}
        classes.update({"\\w": g(b"-E", b"^.. \\w$"), "any": g(b"-E", b"^.. .$"), "upper -i": g(b"-iE", b"^.. [[:upper:]]$"), "a range -i": g(b"-iE", b"^.. [a-z]$")}); return classes
    first = table({}); print("bytes per class, no variable:", {c: v.count(b"\n") for c, v in first.items()})
    for name, e in {"nothing, again": {}, **locales}.items(): other = table(e); print(f"{name}: classes with other bytes:", [c for c in first if first[c] != other[c]] or "none")
    want = [ask(a, {}) for a in asks]
    for name, e in locales.items(): print(f"{name}: other answers in", [a for a, w in zip(asks, want) if ask(a, e) != w] or "none", f"of {len(asks)}")

def anatomy(d):
    tiny = TMP / "tiny.rs"; tiny.write_text("fn main(){}"); exe = TMP / "tiny.exe"
    subprocess.run(["rustc", "-O", "-C", "target-feature=+crt-static", str(tiny), "-o", str(exe)], check=True, capture_output=True)
    return str(exe)

try:
    small, large = repo("small", 60), repo("large", 6000)
    tiny = anatomy(small)
    print(subprocess.run([GIT, "--version"], capture_output=True, text=True).stdout.strip(), FLAVOR, os.cpu_count(), "threads", flush=True)
    if TRACE: etw("git --version", [GIT, "--version"], small); etw("git status --short, 61 files", [GIT, "status", "--short"], small); etw("git --version, LC_CTYPE=C", [GIT, "--version"], small, dict(BASE, LC_CTYPE="C")); sys.stdout.flush()
    name = C.create_unicode_buffer(85); k.GetUserDefaultLocaleName(name, 85); mine = name.value; print("the user's locale:", mine, "| in the environment:", {v: BASE[v] for v in BASE if v.startswith(("LC_", "LANG"))})
    LOCALES = {f"{v}={x}": {v: x} for v, x in (("LC_CTYPE", "C"), ("LC_CTYPE", ".ACP"), ("LC_CTYPE", f".{k.GetACP()}"), ("LANG", ".ACP"), ("LC_CTYPE", ".65001"))}
    same_answers(LOCALES)
    core = str(ROOT / FLAVOR / "libexec/git-core/git.exe"); win = os.environ["SystemRoot"]
    lean = {v: BASE[v] for v in BASE if v.upper() in ("SYSTEMROOT", "USERPROFILE", "TEMP", "TMP", "HOMEDRIVE", "HOMEPATH")}
    def with_(**e): return dict(BASE, **e)
    def conf(**c): return with_(GIT_CONFIG_COUNT=str(len(c)), **{f"GIT_CONFIG_{w}_{i}": x for i, (a, b) in enumerate(c.items()) for w, x in (("KEY", a.replace("_", ".")), ("VALUE", b))})
    copies = {}
    def tuned(name, *setup):
        c = TMP / name; shutil.copytree(large, c); [git(c, *s) for s in setup]; time.sleep(1.1); git(c, "status"); git(c, "status"); return c
    copies["untrackedCache"] = tuned("uc", ("config", "core.untrackedCache", "true"), ("update-index", "--untracked-cache"))
    copies["index v4"] = tuned("v4", ("update-index", "--index-version", "4"))
    copies["fsmonitor + untrackedCache"] = tuned("fsm", ("config", "core.fsmonitor", "true"), ("config", "core.untrackedCache", "true"))
    ways = {("floor: an empty program", "-"): lambda: ms([tiny], small)}
    ways["floor: an empty program, no console", "-"] = lambda: ms([tiny], small, flags=DETACHED)
    ST, LOG, DIFF, VER = ["status", "--short"], ["log", "--oneline", "-5"], ["diff", "--stat"], ["--version"]
    for cn, d, a in (("--version", small, VER), ("status 61", small, ST), ("log 61", small, LOG), ("diff --stat 61", small, DIFF), ("status 6000", large, ST)):
        w = lambda name, exe=GIT, env=BASE, flags=NO_WINDOW, d=d, a=a: ways.__setitem__((name, cn), lambda: ms([exe, *a], d, env, flags))
        w("no console at all (DETACHED)", flags=DETACHED); w("the caller's console, as qx starts it", flags=0)
        for name, e in LOCALES.items(): w(f"the caller's console, {name}", env=with_(**e), flags=0)
        def parked(d=d, a=a):
            g = park(d, a); ready.setdefault("ready", []).append(g[2]); return release(g)
        ways["PARKED: released to its end", cn] = parked
        ways["PARKED, LC_CTYPE=.ACP", cn] = lambda d=d, a=a: release(park(d, a, with_(LC_CTYPE=".ACP")))
    ready = {}; got = {}; want = {}; end = time.time() + LIMIT; rounds = 0
    while time.time() < end or rounds < 5:
        for key, f in (list(ways.items()) if rounds % 2 else list(ways.items())[::-1]):
            t, out = f(); rounds and got.setdefault(key, []).append(t)
            if key[1] != "-":
                if out != want.setdefault(key[1], out): sys.exit(f"DIFFERENT ANSWER {key}: {out[:300]} not {want[key[1]][:300]}")
        rounds += 1
    cols = ["-", "--version", "status 61", "log 61", "diff --stat 61", "status 6000"]
    print(f"\n{rounds - 1} rounds, median / p10 ms, one process each, started by Python\n| way | " + " | ".join(cols) + " |\n|" + "---|" * (len(cols) + 1))
    for way in dict.fromkeys(a for a, _ in ways):
        cell = lambda c: f"{statistics.median(got[way, c]):.1f} / {sorted(got[way, c])[len(got[way, c]) // 10]:.1f}" if (way, c) in got else ""
        print(f"| {way} | " + " | ".join(map(cell, cols)) + " |")
    print(f"a parked git was ready after {statistics.median(ready['ready']):.1f} ms (median of {len(ready['ready'])})")
    # A git that stays alive: one question over its pipes.
    p = subprocess.Popen([GIT, "cat-file", "--batch-command", "--buffer"], cwd=small, env=BASE, stdin=subprocess.PIPE, stdout=subprocess.PIPE, creationflags=NO_WINDOW); ts = []
    for _ in range(300):
        t = time.perf_counter(); p.stdin.write(b"info HEAD\nflush\n"); p.stdin.flush(); p.stdout.readline(); ts.append((time.perf_counter() - t) * 1e3)
    print(f"cat-file --batch-command, `info HEAD`: {statistics.median(ts):.2f} ms"); p.stdin.close(); p.wait()
    parks = [park(small, ST) for _ in range(3)]
    class PMC(C.Structure): _fields_ = [("cb", W.DWORD), ("faults", W.DWORD)] + [(f"s{i}", C.c_size_t) for i in range(9)]
    for g in parks:
        m = PMC(); m.cb = C.sizeof(m); k.K32GetProcessMemoryInfo(W.HANDLE(int(g[0]._handle)), C.byref(m), m.cb); hc = W.DWORD(); k.GetProcessHandleCount(W.HANDLE(int(g[0]._handle)), C.byref(hc))
        print(f"one parked git: working set {m.s1 >> 10} KB, private {m.s8 >> 10} KB, {hc.value} handles"); release(g)
finally:
    subprocess.run([GIT, "fsmonitor--daemon", "stop"], cwd=TMP / "fsm" if (TMP / "fsm").is_dir() else None, capture_output=True)
    shutil.rmtree(TMP, ignore_errors=True)
