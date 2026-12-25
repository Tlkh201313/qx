"""asks.py <seconds> <name=exe>..: small read-only questions agents ask often: what does each cost through a running qx server,
next to starting the program directly and to a question the server answers itself (`pwd`)? Median and p10 in ms, alternating order.
The saving of answering one inside qx is at most its server column minus the `pwd` row."""
import json, os, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT = float(sys.argv[1]); QX = dict(a.split("=", 1) for a in sys.argv[2:])
D = Path(tempfile.mkdtemp(prefix="qxasks_")); ENV = dict(os.environ, QX_STATS="off", QX_CLIENT="bench", QX_FRESH="1", QX_RUN_MEMORY="off")
git = lambda *a: subprocess.run(["git", "-c", "user.name=x", "-c", "user.email=x@x", *a], cwd=D, check=True, capture_output=True)
for i in range(300): (D / f"d{i % 20}").mkdir(exist_ok=True); (D / f"d{i % 20}/f{i}.txt").write_text(f"file {i}\n" * 30)
git("init", "-q"); git("add", ".")
for i in range(20): (D / "d0/f0.txt").write_text(f"change {i}\n"); git("commit", "-qam", f"change {i}")
LINES = ["pwd", "git --version", "git rev-parse HEAD", "git rev-parse --show-toplevel", "git branch --show-current", "git status --short", "git status", "git log --oneline -5", "git diff --stat",
         "node -v", "python --version", "cargo --version", "where git", "which git",
         # shapes that go to a real shell today, by how often the logs have them
         "for f in d0/f0.txt d1/f1.txt; do wc -l $f; done", "echo $(git rev-parse HEAD)", "X=1; echo $X", "S=d0; ls $S | head -3", "S=d0; T=$S/f0.txt; wc -l $T; grep -c change $T", "D=d0 && cd $D && cat f0.txt | tail -2", "R=HEAD; git log --oneline -3 $R", "cd d0 && ls | head -3", "ls d0/*.txt | wc -l", "grep -rn change d0 d1 | head -5", "find . -name 'f1*.txt' | head -5", "printf '%s\\n' hi",
         "Get-Date", "Get-ChildItem d0 | Select-Object -First 3", "date"]
class Mcp:
    def __init__(s, exe):
        s.p = subprocess.Popen([exe, "mcp"], cwd=D, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
    def ask(s, method, params):
        s.n += 1; s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params}).encode() + b"\n"); s.p.stdin.flush()
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r["result"]
    def call(s, line):
        t = time.perf_counter(); r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(D), "fresh": True}}); return (time.perf_counter() - t) * 1e3, r
servers = {n: Mcp(e) for n, e in QX.items()}; source = {}; said = {}; other = {}
def direct(line):
    t = time.perf_counter(); subprocess.run(line.split(), cwd=D, env=ENV, capture_output=True, stdin=subprocess.DEVNULL); return (time.perf_counter() - t) * 1e3
BASH = next(p for p in (Path(shutil.which("git")).resolve().parents[1] / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file())
def shell(line):
    t = time.perf_counter(); r = subprocess.run([str(BASH), "-c", line], cwd=D, env=ENV, capture_output=True, stdin=subprocess.DEVNULL); ms = (time.perf_counter() - t) * 1e3; said[line] = r.stdout.decode().replace("\r", "").strip(); return ms
def server(n, line):
    ms, r = servers[n].call(line); text = r["content"][0]["text"].replace("\r", "").strip()
    if line in said and "$" in line and text != said[line]: other[n, line] = (text[:80], said[line][:80])
    source[n, line] = r.get("structuredContent", {}).get("source", "?") + ("!" if r.get("isError") else ""); return ms
ways = {l: {**({"direct": lambda l=l: direct(l)} if shutil.which(l.split()[0]) and not set(l) & set("|$;&'") and l.split()[0] not in ("pwd", "date", "which") else {}), **({"bash -c": lambda l=l: shell(l)} if set(l) & set("|$;&'") and "Object" not in l else {}), **{n: lambda n=n, l=l: server(n, l) for n in QX}} for l in LINES}
for w in ways.values():
    for f in w.values(): f()
got = {}; end = time.time() + LIMIT; k = 0
while time.time() < end or k < 5:
    for l, w in (list(ways.items()) if k % 2 else list(ways.items())[::-1]):
        for n, f in (list(w.items()) if k % 2 else list(w.items())[::-1]): got.setdefault((l, n), []).append(f())
    k += 1
cell = lambda l, n: f"{statistics.median(got[l, n]):.1f} ({statistics.quantiles(got[l, n], n=10)[0]:.1f})" if (l, n) in got else ""
print(f"{k} rounds, median (p10) ms, {os.cpu_count()} threads\n| line | direct | bash -c | " + " | ".join(f"{n} server | answered by" for n in QX) + " |\n|" + "---|" * (3 + 2 * len(QX)))
for l in LINES: print(f"| `{l.replace('|', chr(92) + '|')}` | {cell(l, 'direct')} | {cell(l, 'bash -c')} | " + " | ".join(f"{cell(l, n)} | {source[n, l]}" for n in QX) + " |")
print("answers that differ from bash:", other)
for s in servers.values(): s.p.stdin.close(); s.p.wait(10)
shutil.rmtree(D, ignore_errors=True)
