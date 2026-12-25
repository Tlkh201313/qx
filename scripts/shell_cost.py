"""shell_cost.py <seconds> <name=exe>..: the parts of one Bash call, each timed alone: the hook process, Git Bash as Claude Code starts it
(its own line around the command, the settings snapshot it sources), a bare Git Bash, a bare program start. Starts nothing but `true`-like lines."""
import http.server, json, os, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT = float(sys.argv[1]); QX = {n: str(Path(e).resolve()) for n, e in (a.split("=", 1) for a in sys.argv[2:])}
D = Path(tempfile.mkdtemp(prefix="qxshell_")); LOG = D / "lines.txt"; HERE = Path(__file__).resolve().parent
GIT = Path(shutil.which("git")).resolve().parents[1]
BASH = str(next(p for p in (GIT / "bin/bash.exe", GIT.parent / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file()))
# What Claude Code really runs: `CLAUDE_CODE_SHELL_PREFIX` hands its whole line to this script.
wrap = D / "say.sh"; wrap.write_text(f'#!/bin/bash\nprintf "%s\\n@@@\\n" "$1" >> "{LOG.as_posix()}"\nexec bash -c "$1"\n', newline="\n")
env = dict(os.environ, CALL_PROBE="1", CALL_DEBUG="0", CALL_LINES="true\necho hi", CLAUDE_KEEP="1", CALL_PREFIX=wrap.as_posix())
said = subprocess.run([sys.executable, str(HERE / "claude_call.py"), "1", "1", "plain"], env=env, capture_output=True, text=True, encoding="utf-8", errors="replace").stdout
lines = LOG.read_text(encoding="utf-8").split("\n@@@\n") if LOG.exists() else []
full = next((l for l in lines if "true" in l and "snapshot" in l), "")
print("Claude Code's own line:", full[:900] or said[-600:])
snap = next((w.strip("'\"") for w in full.replace("(", " ").split() if "snapshot-" in w), "")
ENV = dict(os.environ, QX_STATS="off")
def ev(c): return json.dumps({"tool_name": "Bash", "tool_input": {"command": c, "description": "x"}, "cwd": str(D), "permission_mode": "bypassPermissions", "hook_event_name": "PreToolUse"}).encode()
runs = {"bash -c true": ([BASH, "-c", "true"], b""), "cmd /c exit": ([os.environ["COMSPEC"], "/c", "exit"], b"")}
if snap: runs["bash -c 'source snapshot'"] = ([BASH, "-c", f"source {snap} 2>/dev/null || true"], b"")
if full: runs["Claude Code's line around true"] = ([BASH, "-c", full], b"")
for n, e in QX.items():
    ENV["PATH"] = str(Path(e).parent) + os.pathsep + ENV["PATH"]
    runs[f"{n}: qx hook claude, left (echo)"] = ([e, "hook", "claude"], ev("echo hi")); runs[f"{n}: qx hook claude, wrapped (git status)"] = ([e, "hook", "claude"], ev("git status"))
    runs[f"{n}: the hook in shell form"] = ([BASH, "-c", f'"{Path(e).as_posix()}" hook claude'], ev("git status")); runs[f"{n}: qx --version"] = ([e, "--version"], b"")
got = {n: [] for n in runs}
def one(n):
    a, i = runs[n]; t = time.perf_counter(); r = subprocess.run(a, input=i, cwd=D, env=ENV, capture_output=True); ms = (time.perf_counter() - t) * 1e3
    return ms, r
for n in runs: ms, r = one(n); print(f"first {n}: {ms:.0f} ms, exit {r.returncode}, {len(r.stdout)} bytes out")
end = time.time() + LIMIT; k = 0
while time.time() < end or k < 5:
    for n in (list(runs) if k % 2 else list(runs)[::-1]): got[n].append(one(n)[0])
    k += 1
print(f"{k} runs each\n| part | p10 | median |\n|---|---|---|")
for n, v in got.items(): print(f"| {n} | {statistics.quantiles(v, n=10)[0]:.1f} | {statistics.median(v):.1f} |")
shutil.rmtree(D, ignore_errors=True)
