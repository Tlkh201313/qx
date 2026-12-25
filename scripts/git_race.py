"""git_race.py <seconds> <base.exe> <new.exe>: the same git commands through git itself, Git Bash, today's qx and this one.
MCP: a server that runs already, with a pause between calls as an agent makes (`GAP`), and once without. Command line: no server, a server that
holds the answer (`QX_ASK_FAKE`), one that knows the folder but not the command, and one that never answers."""
import json, os, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT, BASE, NEW = float(sys.argv[1]), sys.argv[2], sys.argv[3]; GAP = .15
for root in Path(shutil.which("git")).resolve().parents:
    GIT = next((root / f / "bin/git.exe" for f in ("ucrt64", "mingw64") if (root / f / "bin/git.exe").is_file()), None)
    if GIT: BASH = root / "bin/bash.exe"; break
T = Path(tempfile.mkdtemp(prefix="qxrace_"))
ENV = dict({n: v for n, v in os.environ.items() if not n.upper().startswith("GIT_")}, QX_STATS="off", QX_CLIENT="bench", QX_FRESH="1", QX_RUN_MEMORY="off", QX_HISTORY="off")
def git(d, *a): subprocess.run([GIT, *a], cwd=d, env=ENV, check=True, capture_output=True)
def repo(name, files):
    d = T / name; d.mkdir(); git(d, "init", "-q", "-b", "main"); git(d, "config", "user.name", "t"); git(d, "config", "user.email", "t@t")
    for i in range(files): f = d / f"d{i % 40}" / f"f{i}.txt"; f.parent.mkdir(exist_ok=True); f.write_text(f"{i}\n" * 5)
    git(d, "add", "."); git(d, "commit", "-qm", "all")
    for i in range(20): (d / "d0/f0.txt").write_text(f"{i}\n"); git(d, "commit", "-qam", f"c{i}")
    (d / "d0/f0.txt").write_text("edited\n"); (d / "new.txt").write_text("n\n"); time.sleep(1.1); git(d, "status"); return d
class Mcp:
    def __init__(s, exe, d, **env):
        s.d = d; s.n = 0; s.p = subprocess.Popen([exe, "mcp"], cwd=d, env=dict(ENV, **env), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
    def ask(s, method, params):
        s.n += 1; s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params}).encode() + b"\n"); s.p.stdin.flush()
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r["result"]
    def call(s, line):
        t = time.perf_counter(); r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(s.d)}}); ms = (time.perf_counter() - t) * 1e3
        if r.get("isError"): sys.exit(f"{line}: {r}")
        return ms
hits = {}
def run(argv, d, tag=None):
    t = time.perf_counter(); r = subprocess.run([str(a) for a in argv], cwd=d, env=ENV, stdin=subprocess.DEVNULL, capture_output=True); ms = (time.perf_counter() - t) * 1e3
    if r.returncode: sys.exit(f"{argv}: {r}")
    if tag: hits.setdefault(tag, []).append(b"later" not in r.stdout)
    return ms
posix = lambda p: "/" + str(p)[0].lower() + str(p)[2:].replace("\\", "/")
small, large = repo("small", 60), repo("large", 6000); got = {}; rounds = 0; n = 0
serve = {(e, d.name): Mcp(x, d, **v) for e, x, v in (("base", BASE, {}), ("locale only", NEW, {"QX_GIT_PARK": "off"}), ("parked", NEW, {})) for d in (small, large)}
know, hang = T / "know", T / "hang"; shutil.copytree(small, know); shutil.copytree(small, hang); [git(d, "status") for d in (know, hang)]
fakes = [Mcp(NEW, know, QX_ASK_FAKE=str(know)), Mcp(NEW, hang, QX_ASK_FAKE=str(hang), QX_ASK_HANG="1")]; time.sleep(1)
(know / "later").write_text("only git sees this one: the answer the server holds is older\n")
ST = "git status --short"; ways = {}
for d in (small, large):
    for line in (ST, "git log --oneline -5", "git diff --stat"):
        key = f"{line}, {d.name}"
        ways[key, "git itself"] = lambda d=d, a=line.split()[1:]: run([GIT, *a], d); ways[key, "Git Bash"] = lambda d=d, l=line: run([BASH, "-c", l], d)
        for e in ("base", "locale only", "parked"): ways[key, f"{e} mcp"] = lambda e=e, d=d, l=line: (time.sleep(GAP), serve[e, d.name].call(l))[1]
        for e in ("base", "parked"): ways[key, f"{e} mcp, no pause"] = lambda e=e, d=d, l=line: serve[e, d.name].call(l)
def fresh(e):
    global n; n += 1; time.sleep(GAP); return serve[e, "small"].call(f"git log --oneline -{100 + n}")
key = "git log -<another number>, small"
for e in ("base", "locale only", "parked"): ways[key, f"{e} mcp"] = lambda e=e: fresh(e)
A = ["git", "status", "--short"]; key = f"{ST}, command line"
for name, exe, d, a in (("base", BASE, small, A), ("no server", NEW, small, A), ("server has the answer", NEW, know, A), ("server has another one", NEW, know, ["git", "status", "-s"]), ("server hangs", NEW, hang, A), ("floor: qx echo", NEW, small, ["echo", "hi"])):
    ways[key, name] = lambda exe=exe, d=d, a=a, t=name: run([exe, *a], d, d == know and t + ", direct"); ways[key + " in bash -c", name] = lambda exe=exe, d=d, a=a, t=name: run([BASH, "-c", f"{posix(exe)} {' '.join(a)}"], d, d == know and t + ", in bash")
ways[key + " in bash -c", "git itself"] = lambda: run([BASH, "-c", ST], small)
for f in ways.values(): f()
end = time.time() + LIMIT
while time.time() < end or rounds < 5:
    for k, f in (list(ways.items()) if rounds % 2 else list(ways.items())[::-1]): got.setdefault(k, []).append(f())
    rounds += 1
print(f"{rounds} rounds, median / p10 ms, {os.cpu_count()} threads, pause {GAP * 1e3:.0f} ms")
for cmd in dict.fromkeys(c for c, _ in ways):
    print(f"{cmd}\n    " + "\n    ".join(f"{w:26} {statistics.median(v):6.1f} / {sorted(v)[len(v) // 10]:.1f}" for (c, w), v in got.items() if c == cmd))
print("answers that came from the server:", {t: f"{sum(h)} of {len(h)}" for t, h in hits.items()})
for s in [*serve.values(), *fakes]: s.p.stdin.close()
time.sleep(1); shutil.rmtree(T, ignore_errors=True)
