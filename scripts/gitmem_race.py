"""gitmem_race.py <seconds per repository> <old qx.exe> <new qx.exe>: read-only git commands, every way an agent can ask, taken in turns on one machine.
hit: nothing changed since the last ask. ready: a file changed, then the session was quiet for a moment. cold: a file changed just before."""
import json, os, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT, OLD, NEW = float(sys.argv[1]), os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3])
BASH = next(p for p in (Path(shutil.which("git")).resolve().parents[1] / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file())
T = Path(tempfile.mkdtemp(prefix="gitrace_")).resolve(); GIT = shutil.which("git")
ENV = dict(os.environ, QX_STATS="off", QX_CLIENT="bench", QX_RUN_MEMORY="off", GIT_CONFIG_NOSYSTEM="0"); ENV.pop("GIT_CONFIG_NOSYSTEM")
def git(d, *a): subprocess.run(["git", *a], cwd=d, check=True, capture_output=True)
def repo(name, dirs, files):
    d = T / name; d.mkdir(); git(d, "init", "-q"); git(d, "config", "user.name", "t"); git(d, "config", "user.email", "t@t"); (d / ".gitignore").write_text("target/\n")
    for i in range(dirs):
        (d / f"d{i // 40}/s{i}").mkdir(parents=True)
        for j in range(files): (d / f"d{i // 40}/s{i}/f{j}.txt").write_text(f"line {i} {j}\n" * 20)
    git(d, "add", "-A"); git(d, "commit", "-qm", "one")
    for n in range(12): (d / "top.txt").write_text(f"{n}\n"); git(d, "add", "top.txt"); git(d, "commit", "-qm", f"change {n}")
    (d / "d0/s0/f0.txt").write_text("changed\n"); (d / "new.txt").write_text("new\n"); return d
class Mcp:
    def __init__(s, exe, d):
        s.d = d; s.p = subprocess.Popen([exe, "mcp"], cwd=d, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}}); s.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    def send(s, m): s.p.stdin.write(json.dumps(m).encode() + b"\n"); s.p.stdin.flush()
    def ask(s, method, params):
        s.n += 1; s.send({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params})
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r
    def call(s, line, **k):
        t = time.perf_counter(); r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(s.d), **k}}); ms = (time.perf_counter() - t) * 1e3
        assert not r["result"].get("isError"), r; return ms
def run(argv, d):
    t = time.perf_counter(); r = subprocess.run(argv, cwd=d, env=ENV, capture_output=True, stdin=subprocess.DEVNULL); ms = (time.perf_counter() - t) * 1e3
    assert r.returncode == 0, (argv, r.stderr); return ms
def cpu(pid):
    import ctypes
    k = ctypes.windll.kernel32; k.OpenProcess.restype = ctypes.c_void_p; h = ctypes.c_void_p(k.OpenProcess(0x1000, False, pid)); t = (ctypes.c_ulonglong * 4)()
    k.GetProcessTimes(h, *[ctypes.byref(t, 8 * i) for i in range(4)]); n = ctypes.c_ulong(); k.GetProcessHandleCount(h, ctypes.byref(n))
    class M(ctypes.Structure): _fields_ = [("cb", ctypes.c_ulong), ("f", ctypes.c_ulong)] + [(x, ctypes.c_size_t) for x in "a b c d e g pagefile peak".split()]
    m = M(); m.cb = ctypes.sizeof(M); ctypes.windll.psapi.GetProcessMemoryInfo(h, ctypes.byref(m), m.cb); k.CloseHandle(h); return (t[2] + t[3]) / 1e4, n.value, m.b / 1048576, m.pagefile / 1048576
CMDS = ["git status --short", "git log --oneline -5", "git diff --stat", "git status --short | wc -l"]
for name, dirs, files in (("300 files", 30, 10), ("20000 files", 1000, 20)):
    d = repo(name.replace(" ", "_"), dirs, files); old, new = Mcp(OLD, d), Mcp(NEW, d); got = {}; n = 0
    for c in CMDS: old.call(c); new.call(c)
    time.sleep(3); base = {w: cpu(m.p.pid) for w, m in (("old", old), ("new", new))}; end = time.time() + LIMIT
    while time.time() < end or n < 5:
        for c in CMDS:
            plain = "|" not in c
            def edit(): (d / "d0/s1/f1.txt").write_text(f"{n} {time.time()}\n")
            ways = {"git itself": (lambda: run(c.split(), d)) if plain else None, "Git Bash": lambda: run([str(BASH), "-c", c], d), "old mcp": lambda: old.call(c), "new mcp hit": lambda: new.call(c)}
            if plain: ways |= {"old cli": lambda: run([OLD, *c.split()], d), "new cli": lambda: run([NEW, *c.split()], d)}
            new.call(c); time.sleep(.02)
            order = [w for w in ways if ways[w]]; order = order if n % 2 else order[::-1]
            for w in order: got.setdefault((c, w), []).append(ways[w]())
            edit(); got.setdefault((c, "new mcp cold"), []).append(new.call(c)); edit(); got.setdefault((c, "old mcp cold"), []).append(old.call(c))
            new.call("echo x"); time.sleep(.5 if dirs < 100 else 1.5); got.setdefault((c, "new mcp ready"), []).append(new.call(c))
        n += 1
    cols = ["git itself", "Git Bash", "old cli", "new cli", "old mcp", "old mcp cold", "new mcp cold", "new mcp ready", "new mcp hit"]; p10 = lambda x: sorted(x)[len(x) // 10]
    print(f"\n{name}, {n} rounds, median (p10) ms\n| command | " + " | ".join(cols) + " |\n|" + "---|" * (len(cols) + 1))
    for c in CMDS: print(f"| `{c.replace('|', chr(92) + '|')}` | " + " | ".join(f"{statistics.median(got[c, w]):.2f} ({p10(got[c, w]):.2f})" if (c, w) in got else "" for w in cols) + " |")
    for w, m in (("old", old), ("new", new)): a, b = base[w], cpu(m.p.pid); print(f"{w} server: {b[0] - a[0]:.0f} ms of CPU of its own in the race, {b[1]} handles, {b[2]:.1f} MB working set, {b[3]:.1f} MB committed")
    # A check: its wait for the fingerprint of the tree. `cargo check --help` stands for a check that takes no time itself.
    check = "cargo check --help"; x = {}
    for i in range(24):
        edit()
        for w, f in (("without qx", lambda: run(check.split(), d)), ("old", lambda: old.call(check, fresh=True)), ("new", lambda: new.call(check, fresh=True)), ("cli floor", lambda: run([NEW, "echo", "x"], d))): x.setdefault(w, []).append(f())
        time.sleep(.3)
    print(f"`{check}` in a changed tree: " + ", ".join(f"{w} {statistics.median(v):.1f} ({p10(v):.1f})" for w, v in x.items()) + " ms")
    # Build output: thousands of files into an ignored folder, nobody asking meanwhile.
    for w, m in (("old", old), ("new", new)):
        a = cpu(m.p.pid); t = time.perf_counter(); [((d / f"target/{i % 50}").mkdir(parents=True, exist_ok=True), (d / f"target/{i % 50}/{i}.o").write_text("x")) for i in range(5000)]; ms = (time.perf_counter() - t) * 1e3
        f = m.call("git status --short"); time.sleep(2); g = m.call("git status --short"); b = cpu(m.p.pid); print(f"{w}: 5000 files into target/ in {ms:.0f} ms, first status after it {f:.1f} ms, later {g:.1f} ms, server CPU {b[0] - a[0]:.0f} ms"); shutil.rmtree(d / "target")
    # A file written again and again in target/ while the session asks.
    (d / "target").mkdir(); new.call("git status --short"); time.sleep(1.5); x = []
    for i in range(40): (d / "target/log").write_text(str(i)); time.sleep(.2); x.append(new.call("git status --short"))
    print(f"new: status between writes into target/: {statistics.median(x):.2f} ms")
    for m in (old, new): m.p.stdin.close(); m.p.wait(10)
