"""after.py <seconds> <name=exe>..: what qx does around a command that has something to say, part by part.
A repo of 120 commits is made in a temp folder; each command runs plain, through Git Bash, through each qx, through the last qx with one part
switched off at a time, and through each qx's MCP server. AFTER_ONLY=0,3: these commands; AFTER_CORES=1: on one core. `files` as the first argument lists instead the file operations of one run (ETW, needs admin)."""
import csv, ctypes, json, os, random, re, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path

FILES = sys.argv[1] == "files"; LIMIT = 0 if FILES else float(sys.argv[1]); QX = dict(a.split("=", 1) for a in sys.argv[2:])
D = Path(tempfile.mkdtemp(prefix="qxafter_")).resolve(); W = D / "work"; W.mkdir()
K = ctypes.WinDLL("kernel32"); _t = ctypes.c_int64(); K.QueryPerformanceFrequency(ctypes.byref(_t)); FREQ = _t.value / 1e3
def now(): K.QueryPerformanceCounter(ctypes.byref(_t)); return _t.value

# ---- a repo: 120 commits, 3 to 15 of 80 files in each
rnd = random.Random(7); words = "parse token reader shape cache index guard shell planner reply digest route worker batch history ledger".split()
names = [f"{a}/{rnd.choice(words)}_{i}.{rnd.choice(['rs', 'py', 'ts', 'md'])}" for i, a in enumerate(rnd.choices(["src", "src/core/engine", "tests", "docs/guide", "tools"], k=80))]
text = {n: [f"let {rnd.choice(words)}_{i} = {rnd.choice(words)}({i});" for i in range(rnd.randint(40, 300))] for n in names}
s = []
for c in range(120):
    msg = f"{rnd.choice(words)}: {' '.join(rnd.choices(words, k=8))}\n\n{' '.join(rnd.choices(words, k=30))}\n"
    s.append(f"commit refs/heads/main\ncommitter A Dev <dev@example.com> {1760000000 + c * 5000} +0000\ndata {len(msg)}\n{msg}")
    for n in (names if c == 0 else rnd.sample(names, rnd.randint(3, 15))):
        for _ in range(rnd.randint(1, 25)): text[n][rnd.randrange(len(text[n]))] = f"let {rnd.choice(words)} = {rnd.randint(0, 9999)}; // {rnd.choice(words)}"
        body = "\n".join(text[n]) + "\n"; s.append(f"M 100644 inline {n}\ndata {len(body)}\n{body}")
G = lambda *a, **k: subprocess.run(["git", *a], cwd=W, check=True, capture_output=True, **k)
G("init", "-q", "-b", "main"); G("config", "core.autocrlf", "false"); G("fast-import", "--quiet", input="\n".join(s).encode() + b"\n"); G("reset", "-q", "--hard")
(W / names[3]).write_text("changed\n"); (W / "new.txt").write_text("new\n")
(D / "crate/src").mkdir(parents=True); (D / "crate/src/lib.rs").write_text("pub fn one() -> u8 {\n    1\n}\n"); (D / "crate/Cargo.toml").write_text('[package]\nname = "small"\nversion = "0.1.0"\nedition = "2021"\n')

top = Path(shutil.which("git")).resolve().parents[1]
GIT = next(p for r in (top, top.parent) for m in ("mingw64", "ucrt64", "clang64") if (p := r / m / "bin/git.exe").is_file())
BASH = next(p for p in (top / "bin/bash.exe", top.parent / "bin/bash.exe") if p.is_file())
CMDS = ["git log --stat -n 100", "git log -p -n 60", "git grep -n parse", "git status", "ls -laR .", "echo hi", f"cargo check --manifest-path {(D / 'crate/Cargo.toml').as_posix()}", "python -c pass"]
LAST = list(QX)[-1]
if os.environ.get("AFTER_ONLY"): CMDS = [CMDS[int(i)] for i in os.environ["AFTER_ONLY"].split(",")]
if os.environ.get("AFTER_CORES"):      # this process and everything it starts share so many cores
    K.GetCurrentProcess.restype = ctypes.c_void_p
    if not K.SetProcessAffinityMask(ctypes.c_void_p(K.GetCurrentProcess()), ctypes.c_size_t((1 << int(os.environ["AFTER_CORES"])) - 1)): raise SystemExit("no affinity")
def env_for(name, **k):
    home = D / "home" / name; (home / "tmp").mkdir(parents=True, exist_ok=True)
    e = dict(os.environ, QX_QPC="1", QX_CLIENT="bench", QX_RUN_MEMORY="off", QX_FRESH="1", CARGO_TARGET_DIR=str(D / "target"), LOCALAPPDATA=str(home), TEMP=str(home / "tmp"), TMP=str(home / "tmp"), **k)
    e.pop("CLAUDECODE", None); return e
ENV = {n: env_for(n) for n in ["plain", *QX]}
OFF = {"no logs": ({"QX_HISTORY": "off", "QX_STATS": "off"}, [])}
MARKS = ("main", "judged", "before", "built", "spawned", "exited", "drained", "masked", "digested", "p_created", "p_written", "p_closed", "spooled", "shaped", "reply", "done", "history", "stats", "exit")
def once(argv, env):
    t0 = now(); r = subprocess.run(argv, cwd=W, env=env, stdin=subprocess.DEVNULL, capture_output=True); t = now()
    if r.returncode: raise SystemExit(f"{argv}: exit {r.returncode} {r.stderr[:300]}")
    m = {k: int(v) for k, v in re.findall(r"@(\w+) (\d+)", r.stderr.decode("utf-8", "replace"))}; out = {"total": t - t0, "bytes": len(r.stdout) * FREQ}; prev = t0
    for k in MARKS:
        if k in m: out[k] = m[k] - prev; prev = m[k]
    if m: out["end"] = t - prev
    return {k: v / FREQ for k, v in out.items()}
class Mcp:
    def __init__(s, exe, env, err=subprocess.DEVNULL):
        s.p = subprocess.Popen([exe, "mcp"], cwd=W, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}}); s.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    def send(s, m): s.p.stdin.write(json.dumps(m).encode() + b"\n"); s.p.stdin.flush()
    def ask(s, method, params):
        s.n += 1; s.send({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params})
        while True:
            line = s.p.stdout.readline(); r = json.loads(line)
            if r.get("id") == s.n: return r, len(line)
    def call(s, line):
        t = now(); r, n = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(W), "fresh": True}}); ms = now() - t
        if "error" in r or r["result"].get("isError"): raise SystemExit(f"mcp {line}: {str(r)[:300]}")
        return {"total": ms / FREQ, "bytes": n}
def ways(line):
    a = line.split(); w = {}
    it = str(GIT) if a[0] == "git" else shutil.which(a[0]) if a[0] in ("cargo", "python") else None
    if it: w[f"{a[0]} itself"] = lambda: once([it, *a[1:]], ENV["plain"])
    w["bash -c"] = lambda: once([str(BASH), "-c", line], ENV["plain"])
    for n, e in QX.items(): w[n] = lambda n=n, e=e: once([e, *a], ENV[n])
    if a[0] == "ls":
        for n, e in QX.items(): w[f"{n} -c"] = lambda n=n, e=e: once([e, "-c", line], ENV[n])
    if line == CMDS[0] or a[0] == "cargo":
        for o, (k, f) in OFF.items(): w[f"{LAST} {o}"] = lambda k=k, f=f: once([QX[LAST], *f, *a], dict(ENV[LAST], **k))
    for n in QX: w[f"{n} mcp"] = lambda n=n: servers[n].call(line)
    return w

if FILES:
    KINDS = {12: "open", 30: "create", 15: "read", 16: "write", 17: "set", 19: "rename", 20: "list", 21: "flush", 22: "query", 26: "delete", 27: "rename"}
    for n, e in QX.items():
        for line in (CMDS[0], *CMDS[5:]):
            once([e, *line.split()], ENV[n])      # the first run makes folders and reads what later runs find in the cache
            etl, out = D / "f.etl", D / "f.csv"
            for f in (etl, out): f.unlink(missing_ok=True)
            subprocess.run(["logman", "start", "qxfiles", "-p", "Microsoft-Windows-Kernel-File", "0xffffffff", "0xff", "-o", str(etl), "-ets", "-nb", "256", "512", "-bs", "1024"], check=True, capture_output=True)
            p = subprocess.Popen([e, *line.split()], cwd=W, env=ENV[n], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); p.communicate()
            subprocess.run(["logman", "stop", "qxfiles", "-ets"], check=True, capture_output=True)
            subprocess.run(["tracerpt", str(etl), "-of", "CSV", "-o", str(out), "-y"], capture_output=True)
            count, opened = {}, {}
            with open(out, encoding="utf-8", errors="replace", newline="") as f:
                rows = csv.reader(f); head = [h.strip() for h in next(rows)]; pid, eid = head.index("PID"), head.index("Event ID")
                for r in rows:
                    try:
                        if int(r[pid].strip(), 0) != p.pid and int(r[pid].strip(), 16) != p.pid: continue
                        kind = KINDS.get(int(r[eid]))
                    except (ValueError, IndexError): continue
                    if not kind: continue
                    count[kind] = count.get(kind, 0) + 1
                    if kind in ("open", "create", "delete", "rename"):
                        name = next((c for c in reversed(r) if "\\" in c), "?").strip().strip('"').replace(str(D)[2:], "~"); opened[f"{kind} {name}"] = opened.get(f"{kind} {name}", 0) + 1
            print(f"\n## {n}: {line}: {count}"); print("\n".join(f"  {c} x {k}" for k, c in opened.items()))
    shutil.rmtree(D, ignore_errors=True); sys.exit()

servers = {n: Mcp(e, ENV[n]) for n, e in QX.items()}
CALL = ("c_start", "c_judged", "c_ready", "c_thread", "c_ran", "c_woke", "c_masked", "c_digested", "c_shortened", "p_created", "p_written", "p_closed", "c_spooled", "exit")
def call_parts(line):
    """One call through a server of the last qx that says after each call where its time went."""
    t0 = now(); parts.call(line); t = now(); m = {}
    while "exit" not in m:
        k = re.match(rb"@(\w+) (\d+)", parts.p.stderr.readline())
        if k: m[k[1].decode()] = int(k[2])
    out, prev = {"total": t - t0}, t0
    for k in CALL:
        if k in m: out[k] = m[k] - prev; prev = m[k]
    return {k: v / FREQ for k, v in (out | {"sent": t - prev}).items()}
table = {(c, n): f for c in CMDS for n, f in ways(c).items()}; got = {k: [] for k in table}
for f in table.values(): f()
end = time.time() + LIMIT; k = 0; order = list(table)
while time.time() < end or k < 5:
    random.Random(k // 2).shuffle(order)
    for n in (order if k % 2 else order[::-1]): got[n].append(table[n]())
    k += 1
def q(rows, f, at=.5): v = sorted(r[f] for r in rows if f in r); return f"{v[int(len(v) * at)]:.2f}" if v else ""
print(f"{k} alternating runs each, ms; commits 120, git {GIT}")
for c in CMDS:
    F = MARKS + ("end",)
    print(f"\n### `{c}`\n| way | bytes | p10 | median | " + " | ".join(F) + " |\n" + "|---" * (4 + len(F)) + "|")
    for (cc, n), rows in got.items():
        if cc == c: print(f"| {n} | {q(rows, 'bytes').split('.')[0]} | {q(rows, 'total', .1)} | **{q(rows, 'total')}** | " + " | ".join(q(rows, f) for f in F) + " |")
parts = Mcp(QX[LAST], ENV[LAST], subprocess.PIPE); F = CALL + ("sent",)
print(f"\n### one call through the server of {LAST}, median ms of 60\n| command | total | " + " | ".join(F) + " |\n" + "|---" * (2 + len(F)) + "|")
for c in CMDS:
    rows = [call_parts(c) for _ in range(61)][1:]; print(f"| `{c}` | **{q(rows, 'total')}** | " + " | ".join(q(rows, f) for f in F) + " |")
servers["parts"] = parts
for s in servers.values(): s.p.stdin.close()
time.sleep(.5); shutil.rmtree(D, ignore_errors=True)
