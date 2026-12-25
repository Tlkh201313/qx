"""race.py <seconds> <name=exe>..: the same command run every way an agent can run it. Read-only commands in a folder this script makes.
Ways: direct (CreateProcess, no shell), bash (Git Bash, one shell per command, as agents do), open (typed in a Git Bash that is already open),
and per qx: cli, open (typed in an open Git Bash), hook (bash -c "qx .."), mcp (a server that is already running)."""
import json, os, shutil, statistics, subprocess, sys, tempfile, threading, time
from pathlib import Path
LIMIT = float(sys.argv[1]); QX = dict(a.split("=", 1) for a in sys.argv[2:])
GIT = Path(shutil.which("git")).resolve().parents[1]
BASH = next(p for p in (GIT / "bin/bash.exe", GIT.parent / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file())
D = Path(tempfile.mkdtemp(prefix="qxrace_")).resolve(); (D / "f.txt").write_text("".join(f"line {i} {'needle' if i % 50 == 0 else 'hay'}\n" for i in range(2000)))
# The logs stay on, as a user has them, in one folder per build: an older qx rewrites the totals of a newer one, which then has to repair them.
ENV = dict(os.environ, QX_CLIENT="bench", QX_FRESH="1"); HOME = {n: (D / f"home_{n}").as_posix() for n in QX}
for h in HOME.values(): os.mkdir(h)
for a in (["init", "-q"], ["add", "f.txt"], ["-c", "user.name=b", "-c", "user.email=b@example.invalid", "commit", "-qm", "one"]): subprocess.run(["git", *a], cwd=D, check=True, capture_output=True)
CMDS = {"echo hi": None, "ls": None, "grep needle f.txt": None, "cat f.txt | grep needle | wc -l": None,
        "git --version": 1, "git status --short": 1, "git log --stat -n 100": 1}
def run(argv, home=None, **k):
    t = time.perf_counter(); r = subprocess.run(argv, cwd=D, env=dict(ENV, LOCALAPPDATA=home) if home else ENV, capture_output=True, stdin=subprocess.DEVNULL, **k); ms = (time.perf_counter() - t) * 1e3
    if r.returncode: raise SystemExit(f"{argv}: exit {r.returncode} {r.stderr[:300]}")
    return ms
class Mcp:
    def __init__(s, exe, home):
        s.p = subprocess.Popen([exe, "mcp"], cwd=D, env=dict(ENV, LOCALAPPDATA=home), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
        s.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    def send(s, m): s.p.stdin.write(json.dumps(m).encode() + b"\n"); s.p.stdin.flush()
    def ask(s, method, params):
        s.n += 1; s.send({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params})
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r
    def call(s, line):
        t = time.perf_counter(); r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(D), "fresh": True}}); ms = (time.perf_counter() - t) * 1e3
        if "error" in r or r["result"].get("isError"): raise SystemExit(f"mcp {line}: {str(r)[:300]}")
        return ms
class Open:
    """A Git Bash that stays open; each line is timed from here until its end mark comes back."""
    def __init__(s): s.p = subprocess.Popen([str(BASH), "--noprofile", "--norc"], cwd=D, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT); s.call("true")
    def call(s, line):
        t = time.perf_counter(); s.p.stdin.write((line + " </dev/null; echo @@END\n").encode()); s.p.stdin.flush()
        while b"@@END" not in s.p.stdout.readline(): pass
        return (time.perf_counter() - t) * 1e3
sh = Open(); servers = {n: Mcp(e, HOME[n]) for n, e in QX.items()}
posix = {n: "/" + e[0].lower() + e[2:].replace("\\", "/") for n, e in QX.items()}
def ways(line, prog):
    w = {}
    if prog: w["direct"] = lambda: run(line.split())
    w["bash -c"] = lambda: run([str(BASH), "-c", line]); w["open bash"] = lambda: sh.call(line)
    for n, e in QX.items():
        plain = "|" not in line; q = f'-c "{line}"' if not plain else line
        w[f"{n} cli"] = (lambda e=e, h=HOME[n]: run([e, *line.split()], h)) if plain else (lambda e=e, h=HOME[n]: run([e, "-c", line], h))
        w[f"{n} open bash"] = lambda n=n, q=q: sh.call(f"LOCALAPPDATA='{HOME[n]}' {posix[n]} {q}")
        w[f"{n} bash -c"] = lambda n=n, q=q: run([str(BASH), "-c", f"{posix[n]} {q}"], HOME[n])
        w[f"{n} mcp"] = lambda n=n: servers[n].call(line)
    return w
end = time.time() + LIMIT; got = {}
table = {c: ways(c, p) for c, p in CMDS.items() if not p or shutil.which(c.split()[0])}
for w in table.values():
    for n, f in w.items():            # one start that does not count: caches and scanners
        ms = f()
        if ms > 1000 or os.environ.get("RACE_LOG"): print(f"first start {n}: {ms:.0f} ms", file=sys.stderr, flush=True)
rounds = 0
while time.time() < end or rounds < 3:
    for c, w in table.items():
        for n, f in (list(w.items()) if rounds % 2 else list(w.items())[::-1]): got.setdefault((c, n), []).append(f())
    rounds += 1
cols = ["direct", "bash -c", "open bash"] + [f"{n} {k}" for n in QX for k in ("cli", "open bash", "bash -c", "mcp")]
print(f"{rounds} rounds, median (p10) ms; {os.cpu_count()} threads; bash {BASH}")
print("| command | " + " | ".join(cols) + " |\n|" + "---|" * (len(cols) + 1))
for c in table: print(f"| `{c.replace('|', chr(92) + '|')}` | " + " | ".join(f"{statistics.median(got[c, n]):.1f} ({sorted(got[c, n])[len(got[c, n]) // 10]:.1f})" if (c, n) in got else "" for n in cols) + " |")
for s in servers.values(): s.p.stdin.close()
sh.p.stdin.close(); time.sleep(.5); shutil.rmtree(D, ignore_errors=True)
