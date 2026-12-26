"""board.py <old qx> <new qx>: the same lines on a PC that has never seen qx: Git Bash as an agent starts it (`bash -c`), the public qx, the new
one (both as a warm `qx mcp`). A home folder of its own with a blank and an umlaut in its name, nothing in it, PATH with Windows, Git, Python, Node only.
Contenders take turns, 40 ms apart, as an agent does not call back to back. Every answer must be Git Bash's. Microseconds, p50 and p99.
Writes only inside its own new temp folder."""
import json, os, shutil, threading, statistics as st, subprocess as sp, sys, tempfile, time
OLD, NEW = map(os.path.abspath, sys.argv[1:3]); N = 41
base = os.path.realpath(tempfile.mkdtemp(prefix="board_")); home = os.path.join(base, "Nëw Üser"); repo = os.path.join(base, "my repo"); os.makedirs(home); os.makedirs(repo)
GIT = next(p for p in (r"C:\Program Files\Git", r"C:\Program Files (x86)\Git") if os.path.isdir(p)); BASH = GIT + r"\bin\bash.exe"
tool = lambda t: os.path.dirname(shutil.which(t) or "")
W = os.environ["SystemRoot"]; PATH = ";".join(dict.fromkeys([tool("python"), tool("node"), GIT + r"\cmd", W + r"\System32", W, W + r"\System32\WindowsPowerShell\v1.0"]))
env = {k: os.environ[k] for k in ("SystemRoot", "SystemDrive", "ComSpec", "PATHEXT", "ProgramFiles", "ProgramData", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "WINDIR") if k in os.environ}
env |= dict(PATH=PATH, USERPROFILE=home, HOME=home, HOMEDRIVE=home[:2], HOMEPATH=home[2:], USERNAME="new", APPDATA=home + r"\AppData\Roaming", LOCALAPPDATA=home + r"\AppData\Local", TEMP=home + r"\tmp", TMP=home + r"\tmp")
for d in ("APPDATA", "LOCALAPPDATA", "TEMP"): os.makedirs(env[d])
for i in range(300):
    p = os.path.join(repo, "src", f"d{i % 12}", f"f{i}.py"); os.makedirs(os.path.dirname(p), exist_ok=True)
    open(p, "w", newline="\n").write("".join(f"def f{i}_{j}(x):\n    return x + {j}  # {'needle' if i == 77 and j == 9 else 'hay'}\n" for j in range(40)))
def git(*a): sp.run([GIT + r"\cmd\git.exe", *a], cwd=repo, env=env, check=True, capture_output=True)
git("init", "-q", "-b", "main"); git("config", "user.name", "T"); git("config", "user.email", "t@example.com"); git("add", "."); git("commit", "-qm", "one")
for i in range(12): git("commit", "-q", "--allow-empty", "-m", f"c{i}")
open(repo + "/src/d0/f0.py", "a").write("# more\n"); open(repo + "/new.txt", "w").write("x\n")
class Qx:
    def __init__(s, exe, name):
        s.name = name; s.n = 0; s.p = sp.Popen([exe, "mcp"], cwd=repo, env=env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL)
        s.ask("initialize", dict(protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="claude-code", version="2")))
    def ask(s, method, params):
        s.n += 1; line = json.dumps(dict(jsonrpc="2.0", id=s.n, method=method, params=params)).encode() + b"\n"
        dog = threading.Timer(60, lambda: (print(f'BOARD {s.name} gave no answer in 60 s to {params}', flush=True), os._exit(3))); dog.start(); a = time.perf_counter_ns(); s.p.stdin.write(line); s.p.stdin.flush(); r = s.p.stdout.readline(); t = (time.perf_counter_ns() - a) / 1000; dog.cancel()
        return t, json.loads(r).get("result") or {}
    def run(s, c): t, r = s.ask("tools/call", dict(name="run", arguments=dict(command=c, cwd=repo, mode="full"))); return t, "".join(x.get("text", "") for x in r.get("content", []))
class Bash:
    name = "bash"
    def run(s, c): a = time.perf_counter_ns(); r = sp.run([BASH, "-c", c], cwd=repo, env=env, stdin=sp.DEVNULL, capture_output=True); return (time.perf_counter_ns() - a) / 1000, r.stdout.decode("utf-8", "replace")
LINES = ["echo hi", "ls src", "cat new.txt", "head -20 src/d5/f77.py", "grep -n needle src/d5/f77.py", "grep -rn needle src", "wc -l src/d5/f77.py", "echo 2 | sed s/2/1/", "sort src/d5/f77.py | uniq | head -3", "printf '2\\n1\\n' | sort | head -1 | cat",
    "for i in 1 2 3; do echo $i; done", "x=5; echo \"n $x\"", "echo $(basename /a/b)", "find src -name 'f77.py'", "git rev-parse HEAD", "git branch --show-current", "git log --oneline -10", "git status --short", "git diff --stat", "python -c \"print(1)\"", "node -e \"console.log(1)\"", "npm --version"]
bash, old, new = Bash(), Qx(OLD, "old"), Qx(NEW, "new"); time.sleep(3)
print(f"{'':44}{'Git Bash':>16}{'qx v1.0.0':>16}{'new qx':>16}   new against Bash, p50"); wins = []
squash = lambda t: "".join(t.split())
for c in LINES:
    t = {w.name: [] for w in (bash, old, new)}; out = {}; n = 11 if c.startswith("npm") else N
    for i in range(n):
        for w in (bash, old, new)[i % 3:] + (bash, old, new)[:i % 3]: time.sleep(.04); ms, out[w.name] = w.run(c); t[w.name].append(ms)
    cell = lambda v: f"{st.median(v):8.0f}/{sorted(v)[int(len(v) * .99)]:.0f}"
    x = st.median(t["bash"]) / st.median(t["new"]); wins.append(x); same = squash(out["bash"]) in squash(out["new"])
    print(f"{c[:43]:44}{cell(t['bash']):>16}{cell(t['old']):>16}{cell(t['new']):>16}   {x:6.1f}x{'' if same else '   TEXT DIFFERS: ' + repr(out['new'][:90])}", flush=True)
print(f"\nlines at 200x or more: {sum(x >= 200 for x in wins)} of {len(wins)}; at 10x or more: {sum(x >= 10 for x in wins)}; slower than Bash: {sum(x < 1 for x in wins)}; middle one: {st.median(wins):.1f}x")
for w in (old, new): w.p.stdin.close()
