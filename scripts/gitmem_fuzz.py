"""gitmem_fuzz.py <seconds> <seed> <qx.exe>: random changes to repositories this script makes, and after them every git answer of two
running qx servers compared with real git. Prints each answer that differs, then how many were compared and how many came from memory.
Works only below a temp folder of its own."""
import json, os, random, re, shutil, stat, subprocess, sys, tempfile, threading, time, collections
from pathlib import Path
LIMIT, SEED, QX = float(sys.argv[1]), int(sys.argv[2]), os.path.abspath(sys.argv[3])
R = random.Random(SEED); T = Path(tempfile.mkdtemp(prefix="gitmem_")).resolve(); HOME = T / "home"; HOME.mkdir()
ENV = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
ENV.update(HOME=str(HOME), QX_STATS="off", QX_HISTORY="off", QX_CLIENT="bench", QX_RUN_MEMORY="off", QX_GIT_TRACE="1", QX_REDACT="off", GIT_EDITOR="true", GIT_SEQUENCE_EDITOR="true", GIT_TERMINAL_PROMPT="0")
REAL = dict(ENV, GIT_OPTIONAL_LOCKS="0")
def git(cwd, *a, ok=True):
    r = subprocess.run(["git", *a], cwd=cwd, env=ENV, capture_output=True, stdin=subprocess.DEVNULL)
    if ok and r.returncode: raise SystemExit(f"git {a}: {r.stderr.decode()}")
    return r
class Server:
    def __init__(s):
        s.p = subprocess.Popen([QX, "mcp"], cwd=T, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE); s.n = 0; s.hits = 0; s.miss = 0; s.last = []; s.left = collections.Counter()
        s.lock = threading.Lock(); s.wait = {}; threading.Thread(target=s.trace, daemon=True).start(); threading.Thread(target=s.read, daemon=True).start()
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}}); s.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    def trace(s):
        for l in s.p.stderr:
            l = l.decode(errors="replace").strip()
            if "] hit" in l: s.hits += 1
            elif "] miss" in l: s.miss += 1
            elif "left to git" in l: s.left[l.split("(")[-1]] += 1
            s.last = (s.last + [l])[-12:]
    def read(s):
        for l in s.p.stdout:
            r = json.loads(l); b = s.wait.get(r.get("id"))
            if b: b.append(r); b[0].set()
    def send(s, m):
        with s.lock: s.p.stdin.write(json.dumps(m).encode() + b"\n"); s.p.stdin.flush()
    def ask(s, method, params):
        with s.lock: s.n += 1; n = s.n
        b = s.wait[n] = [threading.Event()]; s.send({"jsonrpc": "2.0", "id": n, "method": method, "params": params})
        if not b[0].wait(60): raise SystemExit(f"no answer in 60 s: {params}")
        del s.wait[n]; return b[1]
    def run(s, args, cwd, line=None, **k):
        a = {"command": line} if line else {"program": "git", "args": args}
        r = s.ask("tools/call", {"name": "run", "arguments": {**a, "cwd": str(cwd), "mode": "full", **k}})["result"]; c = r.get("structuredContent") or {}
        return c.get("exit_code"), c.get("stdout", ""), c.get("stderr", ""), r
    def fs(s, **a): return s.ask("tools/call", {"name": "fs", "arguments": a})
servers = [Server(), Server()]
# ---- repositories: one with a linked worktree outside it, a remote, ignored folders
def write(p, text, mode="w"):
    p.parent.mkdir(parents=True, exist_ok=True)
    with open(p, mode, newline="") as f: f.write(text)
(HOME / ".gitconfig").write_text("[user]\n\tname = t\n\temail = t@t\n[init]\n\tdefaultBranch = main\n[advice]\n\tdetachedHead = false\n[include]\n\tpath = extra.inc\n")
def make(name):
    r = T / name; r.mkdir(); git(r, "init", "-q")
    write(r / ".gitignore", "build/\n*.log\n/out\n"); [write(r / f"src/m{i}/f{j}.txt", f"line {i} {j}\n" * R.randint(1, 30)) for i in range(4) for j in range(5)]; write(r / "a b/ü.txt", "x\n"); write(r / "top.txt", "top\n")
    git(r, "add", "-A"); git(r, "commit", "-qm", "one"); write(r / "top.txt", "top 2\n"); git(r, "commit", "-qam", "two")
    write(r / "build/x/1.o", "o"); write(r / "out/keep", "o"); return r
A, B = make("repo a"), make("b"); W = T / "wt"; git(A, "worktree", "add", "-q", str(W), "-b", "side"); git(T, "init", "-q", "--bare", "origin.git"); git(A, "remote", "add", "origin", str(T / "origin.git")); git(A, "push", "-q", "-u", "origin", "main")
places = [A, A / "src", W, B, W / "src/m1"]
ASKS = [["status", "--short"], ["status"], ["status", "-sb"], ["status", "--porcelain=v2", "--branch"], ["status", "-s", "-uall"], ["status", "--short", "--", "src"], ["diff"], ["diff", "--stat"], ["diff", "--cached"], ["diff", "--name-only", "HEAD"], ["diff", "HEAD~1", "--", "top.txt"],
        ["log", "--oneline", "-5"], ["log", "-3", "--stat"], ["log", "--all", "--oneline", "--graph", "--decorate"], ["log", "--format=%h %an %ad %s", "--date=short", "-n", "4"], ["show", "--stat"], ["show", "HEAD:top.txt"], ["branch", "-vv"], ["branch", "--show-current"], ["branch", "-a"],
        ["rev-parse", "HEAD"], ["rev-parse", "--abbrev-ref", "HEAD"], ["stash", "list"], ["ls-files", "-m"], ["ls-files"], ["remote", "-v"], ["tag"], ["log", "build"], ["log", "--oneline", "-2", "build/x"], ["status", "build"], ["-C", "src", "status", "-s"], ["log", "-1", "side"], ["diff", "side", "--stat"]]
LINES = ["git status --short | wc -l", "git log --oneline | head -3", "git status --short 2>/dev/null", "git diff --stat 2>&1", "cd src && git status -s"]
recent = []; compared = differ = checks_in_flight = 0; bad = []; by = collections.Counter(); done = collections.Counter()
ANSI = re.compile(r"\x1b\[[0-9;]*[mK]")
def norm(s): return "".join(l for l in ANSI.sub("", s).replace("\r\n", "\n").replace("\0", "").splitlines(True) if "will be replaced by" not in l)   # said once, until the index is written
own = 0
def check(why, s=None, args=None, cwd=None):
    global compared, differ, own
    if not s and recent and R.random() < .65: s, args, cwd = R.choice(recent[-8:])      # asked before: it may be answered from memory
    s = s or R.choice(servers); cwd = cwd or R.choice(places)
    if not cwd.is_dir(): return
    args = args or R.choice(ASKS[:8] if R.random() < .6 else ASKS)
    recent.append((s, args, cwd))
    h = s.hits; code, out, err, raw = s.run(args, cwd)
    if (raw.get("structuredContent") or {}).get("truncated"): return      # over the limit of a reply
    r = subprocess.run(["git", *args], cwd=cwd, env=REAL, capture_output=True, stdin=subprocess.DEVNULL); compared += 1
    want = (r.returncode, norm(r.stdout.decode("utf-8", "replace")), norm(r.stderr.decode("utf-8", "replace")))
    if (code, norm(out), norm(err)) != want:
        time.sleep(.05)
        if s.hits == h: own += 1; own > 6 or print(f"git itself answered differently a moment later, after {why}: git {' '.join(args)}", flush=True); return
        differ += 1; bad.append((why, args))
        if len(bad) <= 12: print(f"DIFFERS after {why}: git {' '.join(args)} in {cwd.name} (from memory: {s.hits > h})\n  qx   {code} {out[-600:]!r} {err[-300:]!r}\n  git  {want[0]} {want[1][-600:]!r} {want[2][-300:]!r}\n  trace {s.last}", flush=True)
def check_line(why):
    global compared, differ, own
    s, cwd, line = R.choice(servers), R.choice([A, B, W]), R.choice(LINES); h = s.hits; a = s.run(None, cwd, line)[:3]
    old = s.run(None, cwd, line, env={"GIT_AUTHOR_NAME": "x", "GIT_OPTIONAL_LOCKS": "0"})[:3]; compared += 1      # another environment: never from memory
    if tuple(map(str, a)) != tuple(map(str, old)):
        time.sleep(.05)
        if s.hits == h: own += 1; return
        differ += 1; bad.append((why, line)); print(f"DIFFERS after {why}: {line} in {cwd.name}\n  {a}\n  {old}\n  trace {s.last}", flush=True)
# ---- changes
def files(r): return [p for p in r.rglob("*") if p.is_file() and ".git" not in p.parts and "build" not in p.parts]
def rt(): return "".join(R.choice("abc \n") for _ in range(R.randint(1, 60))) + "\n"
def c_write(r): write(R.choice(files(r)), rt())
def c_append(r): write(R.choice(files(r)), rt(), "a")
def c_same_size(r):
    p = R.choice(files(r)); st = p.stat(); d = bytearray(p.read_bytes()); d and d.__setitem__(R.randrange(len(d)), R.choice(b"xyz")); p.write_bytes(d)
    if R.random() < .5: os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))
def c_touch(r): os.utime(R.choice(files(r)))
def c_new(r): write(r / R.choice(["src/new", "src/m2/n", "fresh", "deep/er/n"]) / f"{R.randint(0, 9)}.txt", rt())
def c_delete(r): R.choice(files(r)).unlink()
def c_rename(r):
    p = R.choice(files(r)); q = p.with_name(R.choice(["r1.txt", "R1.txt", p.name.upper(), "r2.log"])); os.replace(p, q)
def c_rename_dir(r):
    d = [p for p in (r / "src").glob("m*") if p.is_dir()]
    if d: p = R.choice(d); q = p.with_name(f"m{R.randint(0, 9)}"); q.exists() or p.rename(q)
def c_ignored(r): write(r / R.choice(["build/x/1.o", f"build/y{R.randint(0, 5)}/2.o", "build/z", "x.log", "out/keep", f"out/{R.randint(0, 5)}/k"]), rt())
def c_ignored_many(r): [write(r / f"build/many/{i}.o", "x") for i in range(R.choice([50, 400, 3000]) if R.random() < .3 else 20)]
def c_drop_ignored(r): shutil.rmtree(r / R.choice(["build", "out"]), ignore_errors=True)
def c_ignore_as_file(r): shutil.rmtree(r / "out", ignore_errors=True); (r / "out").exists() or (r / "out").write_text("now a file")
def c_gitignore(r): write(r / R.choice([".gitignore", "src/.gitignore", ".git/info/exclude" if (r / ".git").is_dir() else ".gitignore"]), "".join(R.sample(["build/\n", "*.log\n", "/out\n", "new/\n", "f1.txt\n", "!keep.log\n"], R.randint(0, 5))))
def c_attributes(r): write(r / ".gitattributes", R.choice(["", "*.txt text eol=lf\n", "*.txt -diff\n", "*.txt binary\n", "*.txt text=auto\n"]))
def c_global(r):
    p = HOME / R.choice([".gitconfig", "extra.inc", ".config/git/ignore", ".config/git/attributes", ".config/git/config"]); base = (HOME / ".gitconfig").read_text()
    if p.name == ".gitconfig": p.write_text(base.split("[status]")[0] + R.choice(["", "[status]\n\tshort = true\n", "[status]\n\tshowUntrackedFiles = all\n", "[status]\n\tbranch = true\n"]))
    elif p.suffix == ".inc": write(p, R.choice(["", "[log]\n\tdate = iso\n", "[diff]\n\tnoprefix = true\n", "[log]\n\tdate = relative\n"]))
    elif p.exists() and R.random() < .4: p.unlink()
    else: write(p, {"ignore": "new/\n", "attributes": "*.txt -diff\n", "config": "[core]\n\tabbrev = 9\n"}[p.name])
def c_config(r): git(r, "config", *R.choice([["core.abbrev", "8"], ["core.abbrev", "auto"], ["status.short", "true"], ["status.short", "false"], ["core.autocrlf", "true"], ["core.autocrlf", "false"], ["log.date", "relative"], ["log.date", "iso"], ["color.ui", "always"], ["color.ui", "false"], ["core.quotepath", "false"], ["diff.external", "echo"], ["core.fsmonitor", "false"]]), ok=False); R.random() < .7 and git(r, "config", "--unset", "diff.external", ok=False)
def g(*a): return lambda r: git(r, *a, ok=False)
def c_add(r): git(r, "add", *R.choice([["-A"], ["src"], ["-f", "build/x/1.o"], ["-N", "."], ["-u"]]), ok=False)
def c_checkout(r): git(r, "checkout", "-q", *R.choice([["main"], ["-B", f"b{R.randint(0, 3)}"], ["--", "."], ["HEAD~1"], ["-f", "side"], ["-f", "main"]]), ok=False)
def c_reset(r): git(r, "reset", "-q", *R.choice([[], ["--hard"], ["--soft", "HEAD~1"], ["--hard", "HEAD~1"]]), ok=False)
def c_branch(r): git(r, *R.choice([["branch", f"n{R.randint(0, 5)}"], ["branch", "-D", f"n{R.randint(0, 5)}"], ["tag", f"t{R.randint(0, 5)}"], ["tag", "-d", f"t{R.randint(0, 5)}"], ["pack-refs", "--all"], ["gc", "-q"], ["update-ref", "refs/heads/zz", "HEAD"], ["push", "-q", "origin", "HEAD:main"], ["fetch", "-q"]]), ok=False)
def c_merge(r): git(r, *R.choice([["merge", "-q", "side"], ["merge", "--abort"], ["rebase", "-q", "main"], ["rebase", "--abort"], ["cherry-pick", "side"], ["cherry-pick", "--abort"], ["revert", "--no-edit", "HEAD"], ["revert", "--abort"]]), ok=False)
def c_nested(r):
    d = r / "nested"
    if d.exists() and R.random() < .6: rm(d)
    elif not d.exists(): d.mkdir(); git(d, "init", "-q"); write(d / "f", "x"); git(d, "add", "."); git(d, "commit", "-qm", "n")
    else: write(d / "f", rt()); git(d, "commit", "-qam", "n2", ok=False)
def c_junction(r):
    d = r / "jump"; o = T / "outside"; o.mkdir(exist_ok=True); write(o / f"{R.randint(0, 9)}", rt())
    if d.exists() or d.is_symlink(): R.random() < .5 and os.rmdir(d)
    else: subprocess.run(["cmd", "/c", "mklink", "/J", str(d), str(o)], capture_output=True)
def rm(d):
    def force(f, p, _): os.chmod(p, stat.S_IWRITE); f(p)
    assert T in d.resolve().parents; shutil.rmtree(d, onerror=force)
def c_by_qx(r): p = R.choice(files(r)); R.choice(servers).fs(op="write", path=str(p), content=rt(), cwd=str(r)); R.choice(servers).fs(op="write", path=str(r / f"src/q{R.randint(0, 5)}.txt"), content=rt(), cwd=str(r))
def c_by_shell(r): subprocess.run(["cmd", "/c", R.choice(["echo hi>>top.txt", "del top.txt", "copy /y top.txt src\\copy.txt", "mkdir src\\empty & rmdir src\\empty", "type nul > src\\z.txt"])], cwd=r, capture_output=True)
def c_by_qx_git(r): R.choice(servers).run(R.choice([["add", "-A"], ["commit", "-qam", "q"], ["stash", "push", "-q", "-u"], ["stash", "pop", "-q"], ["checkout", "-q", "--", "."]]), r)
def c_line(r): R.choice(servers).run(None, r, R.choice(["git add -A && git commit -qm line && git status --short", "echo x > src/line.txt; git status --short", "git stash -q; git stash pop -q"]))
CH = {n[2:]: f for n, f in list(globals().items()) if n.startswith("c_")}
CH.update(commit=g("commit", "-qam", "c"), commit_all=lambda r: (git(r, "add", "-A"), git(r, "commit", "-qm", "all", ok=False)), stash=g("stash", "push", "-q", "-u"), stash_pop=g("stash", "pop", "-q"))
WEIGHT = {"write": 6, "append": 4, "same_size": 5, "by_qx": 5, "new": 4, "ignored": 5, "add": 4, "commit": 3, "line": 3, "junction": .3, "nested": .5, "config": 1, "global": 1, "gitignore": 1.5, "ignored_many": 1}
def reset(r):
    """Now and then back to a repository that can be remembered, or the odd settings of earlier rounds keep it out for good."""
    global checks_in_flight
    for a in (["merge", "--abort"], ["rebase", "--abort"], ["cherry-pick", "--abort"], ["revert", "--abort"]): git(r, *a, ok=False)
    for k in ("diff.external", "log.date", "core.fsmonitor"): git(r, "config", "--unset", k, ok=False)
    d, j = r / "nested", r / "jump"
    if d.exists(): rm(d)
    if j.is_junction(): os.rmdir(j)
    elif j.exists(): rm(j)
    write(HOME / "extra.inc", ""); git(r, "rm", "-rq", "--cached", "nested", ok=False); (r / "src").is_dir() or git(r, "checkout", "-qf", "HEAD", "--", ".", ok=False)
    if len(files(r)) < 12 or not (r / ".gitignore").exists(): write(r / ".gitignore", "build/\n*.log\n/out\n"); [write(r / f"src/m{i}/f{j}.txt", rt()) for i in range(4) for j in range(4)]; write(r / "top.txt", rt())
def tidy(r):
    try: reset(r)
    except OSError as e: print(f"tidy {r.name}: {e}", flush=True)
end = time.time() + LIMIT; rounds = 0
while time.time() < end:
    rounds += 1; names = []
    for _ in range(R.choice([0, 1, 1, 1, 2, 3])):
        n = R.choices(list(CH), [WEIGHT.get(k, 1.5) for k in CH])[0]; r = R.choice([A, A, W, B])
        try: CH[n](r)
        except (OSError, IndexError) as e: n += f"!{type(e).__name__}"
        names.append(f"{n}@{r.name}"); done[n] += 1
    why = "+".join(names) or "nothing"; mode = R.random()
    if mode < .45: time.sleep(R.choice([.12, .2, .3, .45]))      # the quiet: refreshed answers
    if mode > .9:                                                  # a change while the question is answered
        s, cwd, r = R.choice(servers), R.choice([A, W, B]), R.choice([A, W, B]); t = threading.Thread(target=s.run, args=(["status", "--short"], cwd)); t.start(); time.sleep(R.random() * .06); checks_in_flight += 1
        n = R.choice(["write", "append", "same_size", "new", "delete", "ignored", "global", "gitignore"]); why += f"+during:{n}"
        try: CH[n](r)
        except (OSError, IndexError): pass
        R.random() < .5 and check(why, s, ["status", "--short"], cwd); t.join(); check(why, s, ["status", "--short"], cwd)
    [check(why) for _ in range(R.randint(1, 4))]
    if R.random() < .15: check_line(why)
    if rounds % 25 == 0: [tidy(r) for r in (A, W, B)]; time.sleep(.6)
    if rounds % 400 == 0: del recent[:-8]; print(f"{rounds} rounds, {compared} compared, {differ} differ, {sum(s.hits for s in servers)} from memory", flush=True)
hits, miss = sum(s.hits for s in servers), sum(s.miss for s in servers); left = sum((s.left for s in servers), collections.Counter())
print(f"seed {SEED}: {rounds} rounds, {compared} answers compared, {differ} wrong from memory, {own} where git itself differed a moment later; {hits} from memory, {miss} asked and run, {checks_in_flight} changes during a run\nleft to git: {dict(left.most_common(12))}\nchanges: {dict(done.most_common())}")
for s in servers: s.p.stdin.close(); s.p.wait(10)
sys.exit(1 if differ else 0)
