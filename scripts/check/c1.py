"""c1.py <part> <folder of exes>: claims of the client and after studies, asked another way. Ways run in the same round, in a new order each round;
what is compared is the difference inside a round (median, and the middle 95% of 2000 resampled medians)."""
import ctypes, json, os, random, re, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
PART, X = sys.argv[1], Path(sys.argv[2]).resolve(); D = Path(tempfile.mkdtemp(prefix="qxc1_")).resolve()
E = {p.stem: str(p) for p in X.glob("*.exe")}; RND = random.Random(11); T = time.perf_counter
REPO = Path.cwd(); W = D / "work"; NUL = subprocess.DEVNULL
BASH = next(str(p) for p in (Path(shutil.which("git")).resolve().parents[1] / "bin/bash.exe", Path(shutil.which("git")).resolve().parents[2] / "bin/bash.exe") if p.is_file())
def env(home, **k):
    h = D / "home" / home; (h / "tmp").mkdir(parents=True, exist_ok=True)
    e = dict(os.environ, LOCALAPPDATA=str(h), TEMP=str(h / "tmp"), TMP=str(h / "tmp"), QX_CLIENT="bench", **k); e.pop("CLAUDECODE", None); return e
def clone(): subprocess.run(["git", "clone", "-q", str(REPO), str(W)], check=True); subprocess.run(["git", "config", "core.autocrlf", "false"], cwd=W)
def go(argv, e, cwd=None):
    """Start to end with the output read by this thread, no helper threads."""
    t = T(); p = subprocess.Popen(argv, cwd=cwd or W, env=e, stdin=NUL, stdout=subprocess.PIPE, stderr=NUL); out = p.stdout.read(); p.wait(); return (T() - t) * 1e3, p.returncode, out
class Mcp:
    def __init__(s, exe, e):
        s.p = subprocess.Popen([exe, "mcp"], cwd=W, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=NUL); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}}); s.p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n'); s.p.stdin.flush()
    def ask(s, method, params):
        s.n += 1; s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params}).encode() + b"\n"); s.p.stdin.flush()
        while (r := json.loads(s.p.stdout.readline())).get("id") != s.n: pass
        return r
    def call(s, line, **k):
        t = T(); r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(W)} | k}); ms = (T() - t) * 1e3
        return ms, r["result"].get("isError"), "\n".join(c.get("text", "") for c in r["result"]["content"])
    def end(s): s.p.stdin.close(); s.p.wait(10)
def med(v): return statistics.median(v)
def diff(a, b):
    d = [y - x for x, y in zip(a, b)]; m = sorted(med(RND.choices(d, k=len(d))) for _ in range(2000)); return f"{med(d):+.1f} [{m[50]:+.1f} {m[1950]:+.1f}]"
def race(title, ways, rounds, pause, against=()):
    got = {n: [] for n in ways}
    for f in ways.values(): f()
    for _ in range(rounds):
        o = list(ways); RND.shuffle(o)
        for n in o: time.sleep(pause); got[n].append(ways[n]())
    print(f"\n### {title}, {rounds} rounds: " + "; ".join(f"{n} {sorted(v)[len(v) // 10]:.1f}/{med(v):.1f}" for n, v in got.items()) + " (p10/median ms)")
    for a, b in against: print(f"    {b} minus {a}: {diff(got[a], got[b])}")
    sys.stdout.flush(); return got
def park(n, idle=600):
    for _ in range(n): subprocess.Popen([E["qx-full"], "_park", "park", "once", str(idle)], creationflags=8, stdin=NUL, stdout=NUL, stderr=NUL, close_fds=True)
def busy():
    i, k, u = (ctypes.c_uint64() for _ in range(3)); ctypes.windll.kernel32.GetSystemTimes(*map(ctypes.byref, (i, k, u))); return (k.value + u.value - i.value) / 1e4

def client():
    clone(); W2 = D / "small"; W2.mkdir(); subprocess.run(["git", "init", "-q"], cwd=W2)
    park(3); time.sleep(2); names = ("base", "start", "after")
    for title, args in (("echo hi", ["echo", "hi"]), ("git status --short", ["git", "status", "--short"]), ("cat | grep | wc", ["-c", "cat Cargo.toml | grep serde | wc -l"])):
        ways = {n: (lambda n=n: go([E[n], *args], env(n))[0]) for n in names}; ways["client"] = lambda: go([E["park"], *args], env("qx-full"))[0]
        if title == "echo hi": ways |= {"bare": lambda: go([E["bare"]], env("x"))[0], "tiny": lambda: go([E["tiny"]], env("x"))[0]}
        race(title + ", a pause of 80 ms", ways, 60, .08, [("base", "start"), ("start", "client"), ("base", "client")])
    line = " ".join(["echo", "hi"]); race("echo hi through bash -c, as the hook does", {n: (lambda e=e: go([BASH, "-c", f"'{e}' {line}"], env(n))[0]) for n, e in (("start", E["start"]), ("client", E["park"]))}, 30, .08, [("start", "client")])
    def many(exe, home, k):
        def f():
            t = T(); ps = [subprocess.Popen([exe, "echo", "hi"], cwd=W, env=env(home), stdin=NUL, stdout=subprocess.PIPE, stderr=NUL) for _ in range(k)]
            for p in ps: p.stdout.read(); p.wait()
            return (T() - t) * 1e3
        return f
    for k in (3, 6): race(f"{k} at once, half a second apart, 3 waiting", {"start": many(E["start"], "start", k), "client": many(E["park"], "qx-full", k)}, 20, .5, [("start", "client")])
    print("\nCPU time of the whole PC per command, 40 commands 200 ms apart, minus an idle stretch of the same length")
    for r in range(3):
        row = []
        for n, exe in (("idle", None), ("start", E["start"]), ("client", E["park"])):
            time.sleep(1); b, t = busy(), T()
            for _ in range(40):
                if exe: go([exe, "echo", "hi"], env("start" if n == "start" else "qx-full"))
                time.sleep(.2)
            row.append((n, busy() - b, T() - t))
        idle = row[0][1] / row[0][2]; print("   ", "; ".join(f"{n} {(c - idle * t) / 40:.1f} ms" for n, c, t in row[1:]), flush=True)
    print("\na new file each time, 12 each, p10/median ms")
    got = {}
    for i in range(12):
        for n in RND.sample(["tiny", "park", "start", "v1"], 4):
            f = X / f"f{i}-{n}.exe"; f.write_bytes(Path(E[n]).read_bytes() + os.urandom(16)); time.sleep(.5)
            got.setdefault(n, []).append(go([str(f), "echo", "hi"], env("qx-full" if n == "park" else n))[0]); f.unlink(missing_ok=True)
    print("   ", "; ".join(f"{n} {sorted(v)[1]:.0f}/{med(v):.0f}" for n, v in got.items()), flush=True)

def quick():
    clone(); two = ("start", "lean", "after"); tgt = str(D / "target"); ev = {n: env(n, CARGO_TARGET_DIR=tgt) for n in two}
    small = D / "smallrepo"; (small / "src").mkdir(parents=True); (small / "src/lib.rs").write_text("pub fn one() -> u8 {\n    1\n}\n"); (small / "Cargo.toml").write_text('[package]\nname = "small"\nversion = "0.1.0"\nedition = "2021"\n'); (small / "README.md").write_text("a\n"); (small / ".gitignore").write_text("target\n")
    for a in (["init", "-q"], ["add", "."], ["-c", "user.name=b", "-c", "user.email=b@example.invalid", "commit", "-qm", "one"]): subprocess.run(["git", *a], cwd=small, check=True)
    subprocess.run(["cargo", "check", "--quiet"], cwd=W, env=ev["after"]); subprocess.run(["cargo", "check", "--quiet"], cwd=small, env=ev["after"])
    kinds = {}
    for where, cwd in (("a crate of three lines", small), ("the qx repo", W)):
        plain = [go(["cargo", "check"], ev["after"], cwd)[0] for _ in range(8)]; print(f"\n## {where}: cargo check with nothing to do, plain: {med(plain):.0f} ms")
        for state in ("nothing changed, asked again and again", "README.md edited before each"):
            got = {n: [] for n in two}
            for i in range(-2, 24):
                if state[0] == "R": (cwd / "README.md").write_text(f"{i}\n")
                for n in RND.sample(two, 3):
                    time.sleep(.05); ms, code, out = go([E[n], "cargo", "check"], ev[n], cwd)
                    if i >= 0: got[n].append(ms); kinds.setdefault((where, state, n), []).append(b"unchanged since" in out)
            print(f"{state}: " + "; ".join(f"{n} mean {statistics.mean(v):.1f} median {med(v):.1f} ({sum(kinds[where, state, n])} of 24 from memory)" for n, v in got.items()) + f"\n    after minus lean: {diff(got['lean'], got['after'])}", flush=True)
        srv = {n: Mcp(E[n], ev[n]) for n in ("lean", "after")}
        for state in ("nothing changed, asked again and again", "README.md edited before each", "README.md edited, fresh=true (as the study asked)"):
            got = {n: [] for n in srv}; mem = dict.fromkeys(srv, 0)
            for i in range(-2, 24):
                if state[0] == "R": (cwd / "README.md").write_text(f"m{i}\n")
                for n in RND.sample(list(srv), 2):
                    time.sleep(.05); ms, bad, out = srv[n].call("cargo check", cwd=str(cwd), **({"fresh": True} if "fresh" in state else {}))
                    if i >= 0: got[n].append(ms); mem[n] += "unchanged since" in out
            print(f"server, {state}: " + "; ".join(f"{n} mean {statistics.mean(v):.1f} median {med(v):.1f} ({mem[n]} of 24 from memory)" for n, v in got.items()) + f"\n    after minus lean: {diff(got['lean'], got['after'])}", flush=True)
        for s in srv.values(): s.end()
    # a history log as big as an old repo's: is it read once more before each test?
    for n in two:
        for f in (D / "home" / n / "qx/history").glob("*.log"):
            row = json.dumps({"ts": 1, "cwd": ".", "cmd": "git log", "kind": "run", "code": 0, "ms": 9, "fp": "", "reply": "some text of a reply " * 60, "n": 1}); one = f"0123456789abcdef {row}\n".encode(); old = f.read_bytes(); f.write_bytes(one * (3_600_000 // len(one)) + old)
    got = {n: [] for n in two}
    for i in range(16):
        (W / "README.md").write_text(f"big{i}\n")
        for n in RND.sample(two, 3): time.sleep(.05); got[n].append(go([E[n], "cargo", "check"], ev[n], W)[0])
    print(f"\nthe qx repo with a history log of 3.6 MB, README.md edited before each: " + "; ".join(f"{n} {med(v):.1f}" for n, v in got.items()) + f"\n    after minus lean: {diff(got['lean'], got['after'])}")

def path():
    clone(); git = Path(shutil.which("git")).resolve(); root = next(p for p in git.parents if (p / "usr/bin").is_dir())
    full = os.environ["PATH"]; home = os.pathsep.join([r"C:\Windows\system32", r"C:\Windows", r"C:\Windows\System32\Wbem", r"C:\Windows\System32\WindowsPowerShell\v1.0", str(root / "cmd"), str(Path(sys.executable).parent), str(Path(shutil.which("cargo")).parent)] + [str(D / f"p{i}") for i in range(20)])
    for i in range(20): (D / f"p{i}").mkdir()
    dirs = full.split(os.pathsep); at = next((i for i, d in enumerate(dirs) if (Path(d) / "ls.exe").is_file()), None); print(f"the runner's PATH has {len(dirs)} folders, ls.exe in number {at}; a home PC's as Git's installer leaves it: {len(home.split(os.pathsep))}, no ls.exe")
    for name, p in (("the runner's PATH", full), ("Git's default PATH", home)):
        srv = {n: Mcp(E[n], env(f"p{n}", PATH=p)) for n in ("v1", "start", "lean", "after")}
        for line in ("ls -laR src", "cat Cargo.toml", "grep -n serde Cargo.toml", "cat Cargo.toml | grep serde | wc -l", "git --version"):
            race(f"server, {name}: {line}", {n: (lambda s=s: s.call(line)[0]) for n, s in srv.items()}, 60, .01, [("lean", "after")])
        same = [line for line in ("ls -laR src", "grep -n serde Cargo.toml", "cat Cargo.toml | grep serde | wc -l", "ls | sort | head -n 3") if srv["lean"].call(line)[2] != srv["after"].call(line)[2]]; print("answers that differ:", same)
        for s in srv.values(): s.end()
        race(f"qx -c, {name}: ls -laR src", {n: (lambda n=n: go([E[n], "-c", "ls -laR src"], env(f"c{n}", PATH=p))[0]) for n in ("start", "lean", "after")}, 30, .03, [("lean", "after")])

SECRETS = ['password = "{}"', "export DB_PASSWORD={}", "Authorization: Bearer {}", "authorization: token {}", "curl -H 'Authorization: Basic {}' x", "Set-Cookie: sid={}; Path=/", "postgres://bob:{}@db.example.com/x", "https://x.blob.core.windows.net/c?sv=1&sig={}",
    '"auth": "{}"', '{{"client_secret":"{}"}}', '{{\\"apiKey\\":\\"{}\\"}}', "machine h login u password {}", "--token {}", "mytool -Password {}", "ghp_{0}{0}", "sk-{0}{0}9", "AKIA{0}{0}", "xoxb-{0}", "npm_{0}{0}", "eyJ{0}{0}.{0}{0}.{0}", "PASSWD : {}", "aws_secret_access_key={}", "Passphrase: '{}'", "PGPASSWORD={}",
    "connectionString='{}'", "db.pass={}", "dbPass={}", "$env:API_KEY = '{}'", "LS0tLS1CRUdJTi{0}{0}{0}{0}{0}", "SECRET\t=\t{}", "glpat-{0}{0}", "hf_{0}{0}", "AIza{0}{0}{0}", "GOCSPX-{0}{0}", "  Cookie: a={}; b={}", "BEARER {}"]
def mask():
    clone(); names = ("start", "lean", "after"); e = {n: env("m" + n) for n in names}; srv = {n: Mcp(E[n], e[n]) for n in names}
    log = subprocess.run(["git", "log", "--format=%h", "-n", "400"], cwd=W, capture_output=True, text=True).stdout.split()
    for line in ("git log -p -n 30", "git log -p -n 5", "git show --stat HEAD~3", "git log --stat -n 100", "git grep -n fn", "git diff HEAD~1"):
        a = line.split(); size = len(subprocess.run(a, cwd=W, capture_output=True).stdout)
        race(f"{line} ({size // 1024} KB)", {"git": lambda: go(["git", *a[1:]], e["after"])[0], "bash -c": lambda: go([BASH, "-c", line], e["after"])[0]} | {n: (lambda n=n: go([E[n], *a], e[n])[0]) for n in names} | {f"{n} server": (lambda n=n: srv[n].call(line)[0]) for n in names}, 20, .02, [("lean", "after"), ("bash -c", "after"), ("lean server", "after server")])
    # the same answers? real text, and secrets of my own put into it
    drop = lambda b: re.sub(rb"\[qx\] full output: \S+", b"[full]", b); lines = [l for f in W.rglob("*.rs") for l in f.read_text(encoding="utf-8", errors="replace").splitlines()][:60000]; body = "".join(chr(97 + i % 26) + str(i % 10) for i in range(9))
    for i in range(12):
        out = []
        for l in RND.sample(lines, 4000):
            out.append(l)
            if RND.random() < .3: s = RND.choice(SECRETS).format("Q" + body[RND.randrange(9):] + str(i), "Zq9" + body); pre = RND.choice(["", "", "12: ", "+", "src/a.rs:4:", "\t", "[2026-01-01 10:00] ", "x ", '"', "é "]); out.append(pre + RND.choice([str, str, str.upper, str.lower, lambda t: t.replace("=", " = ")])(s) + RND.choice(["", " # x", '",', ";", "\r"]))
        (W / f"s{i}.txt").write_text("\n".join(out), encoding="utf-8", newline="")
    bad = n = secrets = size = 0
    cases = [["cmd", "/c", "type", f"s{i}.txt"] for i in range(12)] + [["git", "show", h] for h in log[:120]] + [["git", "log", "-p", "-n", "20", f"--skip={k}"] for k in range(0, 160, 20)] + [["git", "log", "--stat", "-n", "50", f"--skip={k}"] for k in range(0, 200, 50)]
    for c in cases:
        for raw in (["--raw"], []):
            a, b = (drop(go([E[x], *raw, *c], e[x])[2]) for x in ("lean", "after")); n += 1; size += len(a); secrets += a.count(b"***")
            if a != b: bad += 1; print("DIFFERENT", raw, c[:4], len(a), len(b))
    print(f"\nthe same answers: {n} replies, {size / 1e6:.0f} MB, {secrets} masks, {bad} differ")
    for s in srv.values(): s.end()

{"client": client, "quick": quick, "path": path, "mask": mask}[PART]()
shutil.rmtree(D, ignore_errors=True)
