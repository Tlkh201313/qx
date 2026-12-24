"""Time qx MCP calls end to end over stdio. Read-only calls only.
usage: python bench_mcp.py <abs path to qx.exe> <repo cwd> [client]
qx runs with QX_STATS=off: the calls stay out of the ledger, and QX_CLIENT=bench is not used because
it would beat [client] and change the reply shape being timed.
QX_BENCH_MAX_INPROC_MS=<ms>: exit 1 when an in-process median is over it and the miss
is at least the spread (p90 - median), or the median is twice the cap. CI sets 10.
"""
import json, math, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path


def inproc_too_slow(median, p90, limit):
    # ponytail: twice the cap catches a slow wide row; use the raw samples if that bound is wrong
    if not math.isfinite(limit) or median <= limit:
        return False
    return (p90 - median) <= (median - limit) or median >= limit * 2


def pin_inproc_gate():
    assert inproc_too_slow(20.0, 21.0, 10.0)
    assert inproc_too_slow(100.0, 200.0, 10.0)
    assert not inproc_too_slow(11.8, 30.4, 10.0)
    assert not inproc_too_slow(1.2, 6.1, 10.0)
    assert not inproc_too_slow(11.8, 30.4, math.inf)


pin_inproc_gate()
if len(sys.argv) == 2 and sys.argv[1] == "--pin":
    raise SystemExit(0)

exe, cwd = sys.argv[1], sys.argv[2]
client = sys.argv[3] if len(sys.argv) > 3 else "claude-code"
t_spawn = time.perf_counter()
p = subprocess.Popen([exe, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.DEVNULL,  # default buffering, never bufsize=0
                     env={**os.environ, "QX_STATS": "off"})
nid = 0


def call(method, params=None, notify=False):
    global nid
    msg = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        msg["params"] = params
    if not notify:
        nid += 1
        msg["id"] = nid
    t = time.perf_counter()
    p.stdin.write((json.dumps(msg) + "\n").encode())
    p.stdin.flush()
    if notify:
        return None, 0.0
    line = p.stdout.readline()
    return json.loads(line), (time.perf_counter() - t) * 1000


_, init_ms = call("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                 "clientInfo": {"name": client, "version": "2"}})
first_ms = (time.perf_counter() - t_spawn) * 1000
call("notifications/initialized", notify=True)

scratch = tempfile.TemporaryDirectory(prefix="qxbench", ignore_cleanup_errors=True)
long_file = Path(scratch.name) / "long.rs"
long_file.write_text("".join(f"    let value_{i:04} = compute(input, {i}) + offset; // step {i}\n" for i in range(2000)))

CASES = [
    ("run echo (builtin)", "run", {"program": "echo", "args": ["hi"], "cwd": cwd}),
    ("run ls (builtin)", "run", {"program": "ls", "args": ["src"], "cwd": cwd}),
    ("run git --version (spawn)", "run", {"program": "git", "args": ["--version"], "cwd": cwd}),
    ("run git status (spawn)", "run", {"program": "git", "args": ["status", "--short"], "cwd": cwd}),
    ("run cat line (picks a shell)", "run", {"command": "cat Cargo.toml", "cwd": cwd}),
    ("run cmd line (a && b)", "run", {"command": "echo a && echo b", "cwd": cwd}),
    ("run powershell line", "run", {"command": "Get-Date | Out-String", "cwd": cwd}),
    ("run bash pipeline", "run", {"command": "git log --oneline -5 | wc -l", "cwd": cwd}),
    ("run cargo --version", "run", {"program": "cargo", "args": ["--version"], "cwd": cwd}),
    ("run node -e 1", "run", {"program": "node", "args": ["-e", "1"], "cwd": cwd}),
    ("run python -c pass", "run", {"program": "python", "args": ["-c", "pass"], "cwd": cwd}),
    ("fs read Cargo.toml", "fs", {"op": "read", "path": "Cargo.toml", "cwd": cwd}),
    ("fs read (2000 lines)", "fs", {"op": "read", "path": str(long_file), "cwd": cwd}),
    ("fs stat", "fs", {"op": "stat", "path": "Cargo.toml", "cwd": cwd}),
    ("fs list src", "fs", {"op": "list", "path": "src", "cwd": cwd}),
    ("fs glob src/**/*.rs", "fs", {"op": "glob", "pattern": "src/**/*.rs", "cwd": cwd}),
    ("fs glob **/*.md", "fs", {"op": "glob", "pattern": "**/*.md", "cwd": cwd}),
    ("fs grep literal 'fn main'", "fs", {"op": "grep", "pattern": "fn main", "cwd": cwd}),
    ("fs grep regex Regex::new", "fs", {"op": "grep", "pattern": "Regex::new\\(", "cwd": cwd}),
    ("fs grep common 'let '", "fs", {"op": "grep", "pattern": "let ", "path": "src", "cwd": cwd}),
    ("fs batch 5 reads", "fs", {"cwd": cwd, "paths": ["Cargo.toml", "README.md", "LICENSE", "src/runmem.rs", "src/warmup.rs"]}),
]
N = 12
INPROC = {"run echo (builtin)", "run ls (builtin)", "fs read Cargo.toml", "fs stat"}
limit = float(os.environ.get("QX_BENCH_MAX_INPROC_MS", "inf"))
slow = []
print(f"client={client} first reply (spawn+initialize) {first_ms:.1f} ms, initialize alone {init_ms:.2f} ms")
print(f"{'case':38} {'1st':>8} {'median':>8} {'p90':>8} {'bytes':>7} {'~tok':>6}")
for name, tool, args in CASES:
    ts, size = [], 0
    for i in range(N):
        r, ms = call("tools/call", {"name": tool, "arguments": args})
        ts.append(ms)
        if i == 0:
            res = r.get("result", {})
            size = sum(len(c.get("text", "")) for c in res.get("content", []))
            sc = res.get("structuredContent")
            if sc is not None:
                size += len(json.dumps(sc))
    rest = sorted(ts[1:])
    med = statistics.median(rest)
    # nearest-rank p90: of 11 samples, the 10th
    p90 = rest[math.ceil(len(rest) * 0.9) - 1]
    print(f"{name:38} {ts[0]:8.1f} {med:8.1f} {p90:8.1f} {size:7d} {size//4:6d}")
    if name in INPROC and inproc_too_slow(med, p90, limit):
        slow.append(f"{name} median {med:.1f} ms > {limit} ms (p90 {p90:.1f})")
p.stdin.close()
p.wait(timeout=10)
scratch.cleanup()
if slow:
    sys.exit("too slow: " + "; ".join(slow))
