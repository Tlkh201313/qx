"""git_fuzz.py <qx.exe> <seconds> <seed> [cache] [control]: tries to get a wrong or stale answer out of a parked git.
Random repositories in a folder it makes itself, random changes by qx, by git and by this program, and after each one the same question to a
server with parked gits, to a server without (`QX_GIT_PARK=off`) and to git itself. Every difference ends the run with exit 1, and so does a run in which no parked git answered.
`cache` lets the changes turn on git's own core.untrackedCache; `control` parks nothing, so that git is compared with git: what differs there is not qx's."""
import ctypes, json, os, random, shutil, subprocess, sys, tempfile, threading, time
from collections import Counter
from pathlib import Path

EXE, LIMIT, SEED = sys.argv[1], float(sys.argv[2]), int(sys.argv[3]); CACHE, CONTROL = "cache" in sys.argv, "control" in sys.argv; R = random.Random(SEED)
D = Path(tempfile.mkdtemp(prefix=f"qxfuzz{SEED}_")).resolve(); HOME = D / "home"; HOME.mkdir()
ENV = {n: v for n, v in os.environ.items() if not n.upper().startswith("GIT_")}
ENV.update(HOME=str(HOME), QX_STATS="off", QX_HISTORY="off", QX_RUN_MEMORY="off", QX_FRESH="1", QX_CLIENT="bench", QX_WARM="off", QX_PS_WARM="off", QX_PARK_STATS="1", QX_GIT_PARK="off" if CONTROL else "all")
(HOME / ".gitconfig").write_text("[user]\n name = t\n email = t@t\n[core]\n autocrlf = false\n[protocol \"file\"]\n allow = always\n[advice]\n detachedHead = false\n")
GIT = shutil.which("git"); done = Counter(); differ = []; own = []; last = []

def git(d, *a, ok=False):
    r = subprocess.run([GIT, *a], cwd=d, env=ENV, stdin=subprocess.DEVNULL, capture_output=True)
    if ok and r.returncode: raise SystemExit(f"git {a}: {r.stderr}")
    return r
class Server:
    def __init__(s, **env):
        s.log = open(D / f"err{len(os.listdir(D))}.txt", "w+b"); s.n = 0; s.lock = threading.Lock()
        s.p = subprocess.Popen([EXE, "mcp"], cwd=HOME, env=dict(ENV, **env), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=s.log)
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
    def ask(s, method, params):
        with s.lock:
            s.n += 1; s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params}).encode() + b"\n"); s.p.stdin.flush()
            while True:
                r = json.loads(s.p.stdout.readline())
                if r.get("id") == s.n: return r["result"]
    def run(s, d, args): return s.ask("tools/call", {"name": "run", "arguments": {"program": "git", "args": args, "cwd": str(d), "mode": "full"}})["content"][0]["text"]
    def write(s, path, text): return s.ask("tools/call", {"name": "fs", "arguments": {"op": "write", "path": str(path), "content": text}})
    def handles(s): n = ctypes.c_ulong(); ctypes.windll.kernel32.GetProcessHandleCount(ctypes.c_void_p(int(s.p._handle)), ctypes.byref(n)); return n.value
    def close(s): s.p.stdin.close(); s.p.wait(20); s.log.seek(0); return s.log.read().decode().strip()

QUESTIONS = [["status", "--short"]] * 8 + [["status"]] * 2 + [["status", "--short", "--branch"], ["status", "--porcelain=v2", "--branch"], ["status", "--short", "--ignored"], ["log", "--oneline", "-5"],
    ["diff", "--stat"], ["diff"], ["diff", "--cached", "--name-status"], ["show", "--stat"], ["rev-parse", "HEAD"], ["ls-files", "-s"], ["log", "-3", "--format=%H %ar %s", "--all"]]
TIMED = "%ar"
NAMES = ["a.txt", "b.txt", "c d.txt", "\u00e9t\u00e9.txt", "x.log", "sub/a.txt", "sub/deep/b.txt", "sub/x.log", "build/out.bin", "dir/one.c", "dir/two.c", "\u4e2d.md"]
CONFIG = [("status.showUntrackedFiles", ["no", "normal", "all"]), ("status.relativePaths", ["true", "false"]), ("status.branch", ["true", "false"]), ("status.short", ["true", "false"]), ("color.status", ["always", "auto"]), ("color.ui", ["always", "auto"]),
          ("core.quotepath", ["true", "false"]), ("core.autocrlf", ["true", "false", "input"]), ("diff.renames", ["true", "false", "copies"]), ("log.abbrevCommit", ["true", "false"]), ("core.fileMode", ["true", "false"]), ("core.ignoreCase", ["true", "false"]),
          *([("core.untrackedCache", ["true", "false"])] if CACHE else []), ("index.version", ["2", "4"]), ("diff.noprefix", ["true", "false"]), ("core.preloadIndex", ["true", "false"]), ("log.showSignature", ["false"]), ("diff.mnemonicPrefix", ["true", "false"])]

class Repo:
    def __init__(s, k):
        s.d = D / f"r{k}"; s.make(); s.k = k; s.moves = 0
    def make(s):
        s.d.mkdir(); git(s.d, "init", "-q", "-b", "main", ok=True); s.trees = [s.d]
        for n in R.sample(NAMES, 6): s.put(s.d / n, s.text())
        git(s.d, "add", "-A", ok=True); git(s.d, "commit", "-qm", "first", ok=True)
    def text(s): return "".join(f"{R.randrange(9)}\n" for _ in range(R.randrange(1, 9)))
    def put(s, p, t): p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(t.encode())
    def change(s, servers):
        t = R.choice(s.trees); f = t / R.choice(NAMES); act = R.choice(["edit"] * 5 + ["qx edit"] * 3 + ["delete", "rename", "same size and time", "touch", "add", "add", "unstage", "intent", "commit", "commit", "checkout", "branch", "stash", "stash pop", "config", "config",
            "global config", "ignore", "exclude", "attributes", "worktree", "merge", "reset", "amend", "tag", "folder", "remove index", "move repo", "new repo", "submodule", "lock", "detach", "gone"])
        try:
            if act == "edit": s.put(f, s.text())
            elif act == "qx edit": f.parent.mkdir(parents=True, exist_ok=True); R.choice(servers).ask("tools/call", {"name": "fs", "arguments": {"op": "read", "path": str(f)}}); servers[0].write(f, s.text())
            elif act == "delete": f.unlink(missing_ok=True)
            elif act == "rename": f.exists() and f.replace(t / R.choice([n for n in NAMES if (t / n).parent.exists()]))
            elif act == "same size and time" and f.exists(): st = f.stat(); b = bytearray(f.read_bytes()); b[0:1] = b"Z"; f.write_bytes(bytes(b)); os.utime(f, ns=(st.st_atime_ns, st.st_mtime_ns))
            elif act == "touch" and f.exists(): os.utime(f)
            elif act == "add": git(t, "add", "-A")
            elif act == "unstage": git(t, "reset", "-q")
            elif act == "intent": git(t, "add", "-N", ".")
            elif act == "commit": git(t, "commit", "-qam", f"c{R.randrange(999)}")
            elif act == "checkout": git(t, "checkout", "-q", R.choice(["main", "-", "side", "HEAD~1", "--ours ."]))
            elif act == "branch": git(t, "checkout", "-qb", R.choice(["side", f"n{R.randrange(99)}"]))
            elif act == "stash": git(t, "stash", "push", "-q", *R.choice([[], ["-u"]]))
            elif act == "stash pop": git(t, "stash", "pop", "-q")
            elif act == "config": n, v = R.choice(CONFIG); git(t, "config", n, R.choice(v))
            elif act == "global config": n, v = R.choice(CONFIG); git(t, "config", "--global", n, R.choice(v))
            elif act == "ignore": s.put(t / ".gitignore", R.choice(["*.log\n", "build/\n", "", "sub/\n", "!x.log\n"]))
            elif act == "exclude": s.put(s.d / ".git/info/exclude", R.choice(["*.txt\n", "", "dir/\n"]))
            elif act == "attributes": s.put(t / ".gitattributes", R.choice(["*.txt text\n", "*.c binary\n", "", "* -text\n"]))
            elif act == "worktree" and len(s.trees) < 3:
                w = D / f"r{s.k}w{R.randrange(10 ** 6)}"; r = git(s.d, "worktree", "add", "-q", "--detach", str(w)); r.returncode or s.trees.append(w)
            elif act == "merge": git(t, "merge", "-q", R.choice(["side", "main"]), "-m", "m")
            elif act == "reset": git(t, "reset", "-q", "--hard", R.choice(["HEAD", "HEAD~1"]))
            elif act == "amend": git(t, "commit", "-q", "--amend", "-m", "amended")
            elif act == "tag": git(t, "tag", "-f", "v1")
            elif act == "folder": (t / f"new{R.randrange(5)}/in").mkdir(parents=True, exist_ok=True)
            elif act == "remove index": (s.d / ".git/index").unlink(missing_ok=True)
            elif act == "move repo" and len(s.trees) == 1:
                # A parked git must not hold the folder: this fails while any process has it as its own.
                to = D / f"r{s.k}m{s.moves}"; s.moves += 1; s.d.rename(to); done["folder moved under a parked git"] += 1; s.trees = [to]; old, s.d = s.d, to
                if R.random() < .5: to.rename(old); s.trees = [old]; s.d = old
            elif act == "new repo" and len(s.trees) == 1 and R.random() < .3: s.d.rename(D / f"old{R.randrange(10 ** 9)}"); s.make()
            elif act == "submodule" and len(s.trees) == 1 and not (s.d / "subm").exists(): git(s.d, "submodule", "add", "-q", str(D / "r_sub"), "subm")
            elif act == "lock": l = s.d / ".git/index.lock"; l.exists() and l.unlink() or l.write_text("") and None
            elif act == "detach": git(t, "checkout", "-q", "--detach")
            elif act == "gone" and len(s.trees) > 1: w = s.trees.pop(); w.rename(D / f"gone{R.randrange(10 ** 9)}")
        except PermissionError as e:
            if act in ("move repo", "gone", "new repo"): differ.append(f"{act}: the folder is held: {e}")
        except FileNotFoundError: pass
        done["change: " + act] += 1

def same(q, d, a, b, how):
    done["answers compared"] += 1
    if a != b:
        # Git warns about line endings when it reads a file, and the first command to do so notes in the index that it did.
        plain = lambda t: "\n".join(l for l in t.replace("[stdout]\n", "").replace("[stderr]", "").splitlines() if l.strip() and not l.startswith("warning: in the working copy of"))
        if plain(a) == plain(b): done[f"only line-ending warnings differ, more of them in {'parked' if len(a) > len(b) else 'plain'}, {how.split(';')[0]}"] += 1; return
    if a != b: differ.append(f"{how} git {q} in {d.name}:\n--- parked\n{a[:1500]}\n--- git\n{b[:1500]}")

sub = D / "r_sub"; sub.mkdir(); git(sub, "init", "-q", "-b", "main", ok=True); (sub / "s.txt").write_text("s\n"); git(sub, "add", ".", ok=True); git(sub, "commit", "-qm", "s", ok=True)
parked, plain = Server(), Server(QX_GIT_PARK="off", QX_GIT_LOCALE="off"); repos = [Repo(k) for k in range(2)]; end = time.time() + LIMIT; at0 = None
while time.time() < end and not differ:
    repo = R.choice(repos)
    for _ in range(R.choice([0, 1, 1, 1, 2, 5])): repo.change([parked, plain])
    d = R.choice(repo.trees); d = d / "sub" if R.random() < .1 and (d / "sub").is_dir() else d
    q = R.choice(QUESTIONS)
    if last and R.random() < .8: (d, q) = R.choice(last)   # the question a parked git waits for
    if not d.is_dir(): last = [x for x in last if x[0].is_dir()]; continue
    last = [x for x in last if x != (d, q)][-1:] + [(d, q)]
    pair = [parked, plain]; R.random() < .5 and pair.reverse()
    for _ in range(3):   # `3 seconds ago` may tick between two questions
        got = {id(s): s.run(d, q) for s in pair}
        if got[id(parked)] == got[id(plain)] or TIMED not in str(q): break
    if got[id(parked)] != got[id(plain)]:
        # Nothing changes any more: what does git say now, and what without its cache of untracked files?
        again = [git(d, *q).stdout.decode("utf-8", "replace") for _ in range(3)]; bare = git(d, "-c", "core.untrackedCache=false", *q).stdout.decode("utf-8", "replace")
        cache = git(d, "config", "core.untrackedCache").stdout; first = "parked" if pair[0] is parked else "plain"; says = lambda s: bare.strip() in got[id(s)].replace("\r\n", "\n")
        own.append(f"asked first: {first}; core.untrackedCache={cache}; git agrees with itself {len(set(again)) == 1}, with itself without the cache {again[-1] == bare}; without the cache it says what parked said {says(parked)}, what plain said {says(plain)}")
    same(q, d, got[id(parked)], got[id(plain)], own[-1] if own else "")
    if done["answers compared"] % 5 == 0 and TIMED not in str(q):
        r = git(d, *q); out = r.stdout.decode("utf-8", "replace").replace("\r\n", "\n").strip()
        if r.returncode == 0 and not r.stderr and "\x1b" not in out:
            done["answers held against git itself"] += 1
            if out not in got[id(parked)].replace("\r\n", "\n"): differ.append(f"not what git says: {q} in {d}: {out[:800]!r} not in {got[id(parked)][:800]!r}")
    if done["answers compared"] == 200: at0 = parked.handles()
# Changes while the command runs: all that was there before the question must be in the answer.
KEPT = 1500   # a reply holds 30,000 characters
live = D / "live"; live.mkdir(); git(live, "init", "-q", "-b", "main", ok=True); count = 0; stop = False
def writer():
    global count
    while not stop:
        (live / f"n{count:06d}").write_text("")
        if count >= KEPT: (live / f"n{count - KEPT:06d}").unlink()
        count += 1; time.sleep(.0005 * R.random())
w = threading.Thread(target=writer); git(live, "config", "--global", "status.showUntrackedFiles", "all"); git(live, "config", "--global", "status.short", "false"); w.start(); end = time.time() + min(30, LIMIT / 4)
while time.time() < end and not differ:
    before = count; text = parked.run(live, ["status", "--porcelain"]); after = count; done["answers during a stream of changes"] += 1
    seen = {int(l[4:]) for l in text.splitlines() if l.startswith("?? n")}; must = range(max(0, after + 2 - KEPT), before)
    done["files looked for in them"] += len(must)
    if gone := [i for i in must if i not in seen]: differ.append(f"files {gone[:9]} of {before} were there before the question and are not in the answer")
    time.sleep(.06)
stop = True; w.join()
handles = parked.handles(); said = parked.close(), plain.close(); left = 0
# A server that is killed takes its parked gits with it.
k = Server(); [k.run(repos[0].d, q) for q in (["status"], ["log"], ["diff"])]; time.sleep(.6)
kids = lambda: subprocess.run(["powershell", "-NoProfile", "-Command", f"@(Get-CimInstance Win32_Process -Filter \"ParentProcessId={k.p.pid} and Name='git.exe'\").Count"], capture_output=True, text=True).stdout.strip()
alive = kids(); k.p.kill(); k.p.wait(); time.sleep(.5); left = kids()
print(f"seed {SEED}: {done['answers compared']} answers compared, {len(differ)} different; with parking {said[0]}; without {said[1]}; handles {at0} after 200 answers, {handles} at the end; parked gits of a killed server: {alive} before, {left} after")
hits = int((said[0].split() + ["", "", "0"])[2]) if said[0] else 0
if not CONTROL and (hits < done["answers compared"] / 4 or alive == "0"): differ.append(f"the test tested nothing: {hits} hits, {alive} parked gits")
print(dict(done.most_common())); [print("DIFFERENT:", x) for x in differ]
shutil.rmtree(D, ignore_errors=True); sys.exit(bool(differ) or left != "0")
