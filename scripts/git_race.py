"""git_race.py <seconds> <name=exe>..: the questions qx answers itself, asked of git, of a Git Bash per command and of each qx (command line and warm server).
Ways alternate in one machine and one repository; the repositories are made here: 300, 3,000 and 20,000 files, each with a few changes."""
import json, os, random, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT = float(sys.argv[1]); QX = dict(a.split("=", 1) for a in sys.argv[2:])
GIT = shutil.which("git"); BASH = next(p for p in (Path(GIT).parents[1] / "bin/bash.exe", Path(GIT).parents[2] / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file())
REAL = next(p for f in ("mingw64", "ucrt64", "clangarm64") for p in [BASH.parents[1] / f / "bin/git.exe"] if p.is_file())
BASE = Path(os.path.realpath(tempfile.mkdtemp(prefix="qxgitrace_")))
ENV = dict(os.environ, QX_STATS="off", QX_CLIENT="bench", QX_HISTORY="off", QX_RUN_MEMORY="off")
R = random.Random(1)


def git(d, *a, **k): subprocess.run([str(REAL), *a], cwd=d, check=True, capture_output=True, **k)


def repo(files, commits):
    d = BASE / f"r{files}"; d.mkdir()
    git(d, "init", "-q", "-b", "main"); git(d, "config", "user.name", "t"); git(d, "config", "user.email", "t@example.com"); git(d, "config", "gc.auto", "0")
    for i in range(files):
        p = d / f"dir{i // 20 % 25}" / f"sub{i // 20 // 25}" / f"file{i}.txt"; p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(b"line %d\n" % i * (i % 90 + 1))
    (d / ".gitignore").write_text("*.log\n/target/\nnode_modules/\n*.py[cod]\n"); (d / "target").mkdir(); (d / "target/x.bin").write_text("x")
    git(d, "add", "."); git(d, "commit", "-q", "-m", "first")
    feed = "".join(f"commit refs/heads/main\ncommitter T <t@example.com> {1_600_000_000 + i * 60} +0000\ndata 12\nchange {i:5}\n{f'from refs/heads/main^0' if i == 0 else ''}\nM 100644 inline dir0/sub0/file1.txt\ndata 6\n{i:5}\n\n" for i in range(commits))
    subprocess.run([str(REAL), "fast-import", "--quiet", "--force"], cwd=d, input=feed.encode(), check=True, capture_output=True)
    git(d, "reset", "-q", "--hard"); git(d, "repack", "-adq"); time.sleep(1.1); git(d, "status")
    return d


def soil(d):
    for i in (3, 45, 170): p = next(d.glob(f"dir*/sub*/file{i}.txt")); p.write_bytes(p.read_bytes() + b"more\n")
    (d / "new.txt").write_text("x"); (d / "newdir").mkdir(); (d / "newdir/y.txt").write_text("y"); git(d, "add", "dir2/sub0")


class Mcp:
    def __init__(s, exe):
        s.p = subprocess.Popen([exe, "mcp"], cwd=BASE, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
        s.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    def send(s, m): s.p.stdin.write(json.dumps(m).encode() + b"\n"); s.p.stdin.flush()
    def ask(s, method, params):
        s.n += 1; s.send({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params})
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r
    def call(s, line, d):
        t = time.perf_counter(); r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(d)}}); ms = (time.perf_counter() - t) * 1e3
        s.via = r["result"]["structuredContent"]["source"]; return ms


def run(argv, d):
    t = time.perf_counter(); subprocess.run(argv, cwd=d, env=ENV, check=True, capture_output=True, stdin=subprocess.DEVNULL); return (time.perf_counter() - t) * 1e3


repos = {n: repo(n, c) for n, c in ((300, 400), (3000, 400), (20000, 400))}
servers = {n: Mcp(e) for n, e in QX.items()}
ONE = ["git rev-parse HEAD", "git branch --show-current", "git log --oneline -10", "git diff --stat", "git status --short", "git status"]
rows = [(repos[300], q, "clean") for q in ONE] + [(repos[n], q, "clean") for n in (3000, 20000) for q in ONE[2:5]]
def times(rows, limit):
    got, via = {}, {}
    ways = {"git": lambda q, d: run([str(REAL), *q.split()[1:]], d), "bash -c": lambda q, d: run([str(BASH), "-c", q], d)}
    for n, e in QX.items():
        ways[f"{n} cli"] = lambda q, d, e=e: run([e, *q.split()], d)
        ways[f"{n} mcp"] = lambda q, d, n=n: servers[n].call(q, d)
    end, rounds = time.time() + limit, -1
    while time.time() < end or rounds < 5:
        for row in rows:
            for w, f in (list(ways.items()) if rounds % 2 else list(ways.items())[::-1]):
                ms = f(row[1], row[0]); rounds >= 0 and got.setdefault((row, w), []).append(ms)
                if w.endswith("mcp"): via[row, w] = servers[w.split()[0]].via
        rounds += 1
    print(f"\n{rounds} rounds, median / p10 ms\n| files | state | command | " + " | ".join(ways) + " | answered by |\n|" + "---|" * (len(ways) + 4))
    for row in rows:
        cells = [f"{statistics.median(got[row, w]):.2f} / {sorted(got[row, w])[len(got[row, w]) // 10]:.2f}" for w in ways]
        print(f"| {row[0].name[1:]} | {row[2]} | `{row[1]}` | " + " | ".join(cells) + " | " + via[row, f"{list(QX)[-1]} mcp"] + " |", flush=True)
times(rows, LIMIT)
for d in repos.values(): soil(d)
rows = [(repos[300], q, "dirty") for q in ("git status --short", "git status", "git diff --stat")] + [(repos[n], "git status --short", "dirty") for n in (3000, 20000)]
times(rows, LIMIT / 2)
# What a question costs that is left to git: known at once, at the first setting, and only after all files were looked at.
d = repos[3000]
for p in list(d.glob("dir5/sub*/*.txt"))[:40]: os.utime(p)
times([(d, "git status --short --ignored", "unknown flag"), (d, "git status --short -uall", "unknown flag")], LIMIT / 8)
git(d, "config", "some.key", "1"); times([(d, "git rev-parse HEAD", "unknown setting")], LIMIT / 8); git(d, "config", "--unset", "some.key")
def late(q):  # git repairs the index when it runs, so the times are spoilt again before each one
    got = {}
    for _ in range(12):
        for n in QX:
            for p in list(d.glob("dir5/sub*/*.txt"))[:40]: os.utime(p)
            got.setdefault(n, []).append(servers[n].call(q, d))
    print(f"late hand-over, 3,000 files, 40 of them touched, `{q}`: " + ", ".join(f"{n} {statistics.median(v):.1f} ms" for n, v in got.items()) + f" ({servers[list(QX)[-1]].via})")
late("git status --short")
print(subprocess.run(["powershell", "-NoProfile", "-Command", "Get-Process -Id " + ",".join(str(s.p.pid) for s in servers.values()) + " | Format-Table Path, Handles, @{n='WorkingSetMB';e={$_.WorkingSet64/1MB}}, @{n='PeakMB';e={$_.PeakWorkingSet64/1MB}}, CPU -AutoSize | Out-String -Width 200"], capture_output=True, text=True).stdout)
for n, e in QX.items(): print(n, os.path.getsize(e), "bytes")
for s in servers.values(): s.p.stdin.close()
