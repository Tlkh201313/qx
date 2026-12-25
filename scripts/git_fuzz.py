"""git_fuzz.py <seconds> <seed> <qx.exe>: random repositories, random changes, and after each change the same questions to qx and to git.
Every answer must be git's, byte for byte. qx is asked as an agent asks it: a warm `qx mcp`, now and then the command line.
Prints how many answers came from qx itself (`builtin`) and how many it left to git, and every difference with the steps before it."""
import json, os, random, subprocess, sys, tempfile, threading, time
from collections import Counter
from pathlib import Path

LIMIT, SEED, QX = float(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
R = random.Random(SEED)
BASE = Path(os.path.realpath(tempfile.mkdtemp(prefix="qxfuzz_")))
HOME = BASE / "home"; HOME.mkdir()
ENV = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
ENV |= dict(HOME=str(HOME), QX_STATS="off", QX_CLIENT="bench", QX_HISTORY="off", QX_RUN_MEMORY="off", QX_REDACT="off", LANG="C")
ASK = ["status --short"] * 6 + ["status"] * 4 + ["status --porcelain", "status -sb", "status --short --branch", "status -s -uno", "status --porcelain -b",
    "log --oneline -5", "log --oneline -30", "log -n 3 --oneline", "rev-parse HEAD", "rev-parse --short HEAD", "rev-parse --abbrev-ref HEAD",
    "rev-parse --show-toplevel", "branch --show-current", "--no-pager status --short"]


class Mcp:
    def __init__(s):
        s.p = subprocess.Popen([QX, "mcp"], cwd=BASE, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); s.n = 0
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
        s.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    def send(s, m): s.p.stdin.write(json.dumps(m).encode() + b"\n"); s.p.stdin.flush()
    def ask(s, method, params):
        s.n += 1; s.send({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params})
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r["result"] if "result" in r else r
    def run(s, line, cwd):
        r = s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(cwd), "mode": "full"}})
        m = r.get("structuredContent") or {}
        return m.get("source"), m.get("exit_code"), m.get("stdout", r["content"][0]["text"])
    def fs(s, **a): return s.ask("tools/call", {"name": "fs", "arguments": a})


mcp = Mcp()
bad, unseen, count, by_ask = [], [], Counter(), {}
steps = []


def git(cwd, *args, env=None, **k):
    return subprocess.run(["git", *args], cwd=cwd, env=ENV | (env or {}), capture_output=True, stdin=subprocess.DEVNULL, **k)


def out(b): return b.decode("utf-8", "replace").replace("\0", "")


class World:
    """One repository, its second worktree and its remote."""
    def __init__(s, n):
        s.dir = BASE / f"r{n}"; s.top = s.dir / R.choice(["repo", "Repo With Space", "r"]); s.top.mkdir(parents=True); s.n = 0; s.when = 1_600_000_000 + R.randrange(10**8)
        s.all = [s.top]
        cfg = ["[user]\n\tname = T\n\temail = t@example.com\n[commit]\n\tgpgsign = false\n[protocol \"file\"]\n\tallow = always\n[advice]\n\tdetachedHead = false\n"]
        if R.random() < .3: cfg.append("[core]\n\tautocrlf = %s\n" % R.choice(["true", "false", "input"]))
        if R.random() < .2: cfg.append("[core]\n\texcludesFile = ~/ignore.txt\n"); (HOME / "ignore.txt").write_text(s.rules())
        (HOME / ".gitconfig").write_text("".join(cfg))
        git(s.top, "init", "-q", "-b", R.choice(["main", "feat/x", "master"]))
        for _ in range(R.randrange(1, 14)): s.write()
        git(s.top, "add", "."); s.commit()
        if R.random() < .5: s.remote()
    def names(s):
        got = []
        for d, ds, fs in os.walk(s.top):
            if ".git" in ds: ds.remove(".git")
            ds[:] = [x for x in ds if not os.path.isjunction(os.path.join(d, x))]
            got += [Path(d, f) for f in fs if f != ".git"]
        return got
    def dirs(s): return [s.top] + sorted({p.parent for p in s.names()} - {s.top})
    def any_file(s):
        fs = s.names(); return R.choice(fs) if fs else None
    def name(s):
        parts = [R.choice(["a", "b", "src", "Src2", "lib", "x y", "é", "build", "node_modules", ".hid", "a.b"]) for _ in range(R.choice([0, 0, 1, 1, 2, 3]))]
        return s.top.joinpath(*parts, R.choice(["a", "b", "c", "File", "n%d" % R.randrange(40), "ü", "sp ace", "a-b"]) + R.choice(["", ".txt", ".txt", ".log", ".o", ".rs", ".TXT"]))
    def text(s):
        eol = R.choice(["\n", "\n", "\n", "\r\n"]); t = eol.join(R.choice(["one", "two", "tre", "x = 1", "é"]) for _ in range(R.randrange(0, 9)))
        return (t + R.choice(["", eol])).encode() + (b"\0\1" if R.random() < .04 else b"")
    def rules(s):
        pats = ["*.log", "*.o", "/build", "build/", "node_modules/", "!keep.log", "a", "a/", "/a", "src/*.txt", "**/b", "a/**", "a/**/c.txt", "*.[ot]xt", "[a-c]", "[!a]*.rs", "n?", "n1*", "# c", "", "x\\ y", "sp ace.txt ",
                "!*.txt", "*", "!*/", "!src", "\\!x", "é", "File*", "*.TXT", "*/b", "lib/**/n*", "/src/", ".hid", "**", "**/", "/*", "!/src", "a.b/*", "*a*", "n[0-9]", "n[1-3]*.t?t", "[[:digit:]]"]
        return R.choice(["\n", "\n", "\r\n"]).join(R.choice(pats) for _ in range(R.randrange(1, 5))) + R.choice(["", "\n"])
    def put(s, p, data):
        try: p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(data)
        except OSError: return
    def write(s): s.put(s.name(), s.text())
    def write_qx(s):
        p = s.any_file() if R.random() < .6 else s.name()
        if p: mcp.fs(op="read", path=str(p)); mcp.fs(op="write", path=str(p), content=out(s.text()))
    def edit_same_size(s):
        p = s.any_file()
        if not p: return
        b = bytearray(p.read_bytes())
        if not b: return
        b[R.randrange(len(b))] = R.choice(b"abcXYZ019"); s.put(p, bytes(b))
    def edit_hidden(s):
        """The same size and the same time: git cannot see it either, unless its index is as young."""
        p = s.any_file()
        if p: st = p.stat(); s.edit_same_size(); os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))
    def append(s):
        p = s.any_file()
        if p: s.put(p, p.read_bytes() + b"more\n")
    def touch(s):
        p = s.any_file()
        if p: os.utime(p, None if R.random() < .7 else (1e9, 1e9 + R.randrange(9)))
    def replace(s):
        p = s.any_file()
        if p: t = p.with_name("tmp~x"); t.write_bytes(p.read_bytes() if R.random() < .5 else s.text()); os.replace(t, p)
    def delete(s):
        p = s.any_file()
        if p: p.unlink()
    def rename(s):
        p = s.any_file(); q = s.name()
        if p and not q.exists():
            try: q.parent.mkdir(parents=True, exist_ok=True); p.rename(q)
            except OSError: pass
    def rename_dir(s):
        ds = s.dirs()[1:]
        if ds: d = R.choice(ds); q = d.with_name(R.choice(["moved", "a", "lib", d.name.swapcase()])); (d.rename(q) if not q.exists() or q.name.lower() == d.name.lower() else None)
    def rename_case(s):
        p = s.any_file()
        if p: p.rename(p.with_name(p.name.swapcase()))
    def swap_kind(s):
        p = s.any_file()
        if p: p.unlink(); s.put(p / "inner.txt", b"x\n")
    def mkdir(s): (s.top / R.choice(["empty", "a/empty", "é2"])).mkdir(parents=True, exist_ok=True)
    def ignore(s): s.put(R.choice(s.dirs()) / ".gitignore", s.rules().encode())
    def exclude(s): p = s.gitdir("info/exclude"); s.put(p, s.rules().encode())
    def attributes(s): s.put(R.choice(s.dirs()) / ".gitattributes", R.choice([b"* text=auto\n", b"*.txt eol=crlf\n", b"* text=auto eol=lf\n", b"*.txt filter=none ident\n", b"*.txt -text\n"]))
    def gitdir(s, what): return (s.top / out(git(s.top, "rev-parse", "--git-path", what).stdout).strip())
    def add(s): p = s.any_file(); git(s.top, "add", "--", str(p.relative_to(s.top)) if p and R.random() < .6 else ".")
    def add_all(s): git(s.top, "add", "-A")
    def commit(s):
        s.when += R.choice([0, 0, 1, 60, 86400, -100]); d = f"{s.when} {R.choice(['+0000', '-0330'])}"
        msg = R.choice(["m%d" % R.randrange(99), "two\nlines", "sub\n\nbody\n", "\n\n lead", "ünï", "tr  \n x", "tab\tbed", "a" * 90, "fix: thing (#12)"])
        a = ["commit", "-q", "--allow-empty", "-m", msg] + (["-a"] if R.random() < .5 else [])
        git(s.top, *a, env=dict(GIT_COMMITTER_DATE=d, GIT_AUTHOR_DATE=d))
    def commits(s): [s.commit() for _ in range(R.randrange(1, 7))]
    def branch(s): git(s.top, "checkout", "-q", "-b", R.choice(["b%d", "f/b%d", "é%d"]) % R.randrange(6))
    def checkout(s):
        bs = out(git(s.top, "branch", "--format=%(refname:short)").stdout).split()
        if bs: git(s.top, "checkout", "-q", *R.choice([[], ["-f"]]), R.choice(bs), "--")
    def checkout_file(s): p = s.any_file(); p and git(s.top, "checkout", "-q", "--", str(p.relative_to(s.top)))
    def detach(s): git(s.top, "checkout", "-q", "--detach", R.choice(["HEAD", "HEAD~1"]))
    def merge(s):
        bs = out(git(s.top, "branch", "--format=%(refname:short)").stdout).split()
        if bs: git(s.top, "merge", "-q", "--no-edit", *R.choice([[], ["--no-ff"], ["--no-commit", "--no-ff"]]), R.choice(bs))
    def undo_merge(s): git(s.top, "merge", "--abort")
    def rebase(s): git(s.top, "rebase", "-q", "HEAD~2"); (git(s.top, "rebase", "--abort") if R.random() < .7 else None)
    def stash(s): git(s.top, "stash", "push", "-q", *R.choice([[], ["-u"]]))
    def unstash(s): git(s.top, "stash", R.choice(["pop", "apply"]), "-q")
    def reset(s): git(s.top, "reset", "-q", R.choice(["--soft", "--mixed", "--hard", "--hard"]), R.choice(["HEAD", "HEAD~1"]))
    def rm_cached(s): p = s.any_file(); p and git(s.top, "rm", "-q", "--cached", "--", str(p.relative_to(s.top)))
    def mv(s): p = s.any_file(); p and git(s.top, "mv", "--", str(p.relative_to(s.top)), "moved%d.txt" % R.randrange(5))
    def odd_entry(s): p = s.any_file(); p and git(s.top, *R.choice([["add", "-N"], ["update-index", "--assume-unchanged"], ["update-index", "--skip-worktree"], ["update-index", "--chmod=+x"], ["update-index", "--no-assume-unchanged"], ["update-index", "--no-skip-worktree"]]), "--", str(p.relative_to(s.top)))
    def pack(s): git(s.top, *R.choice([["gc", "-q"], ["repack", "-q", "-d"], ["repack", "-adq", "--depth=50"], ["pack-refs", "--all"], ["gc", "-q", "--prune=now"], ["multi-pack-index", "write"], ["commit-graph", "write", "--reachable"]]))
    def tag(s): git(s.top, "tag", "-f", R.choice(["v1", "main", "b1", "f/b2", "origin/main"]))
    def config(s):
        k, v = R.choice([("core.autocrlf", "true"), ("core.autocrlf", "false"), ("core.autocrlf", "input"), ("core.quotepath", "false"), ("core.quotepath", "true"), ("status.showUntrackedFiles", "all"), ("status.renames", "false"), ("status.relativePaths", "false"),
            ("status.branch", "true"), ("core.abbrev", "10"), ("log.decorate", "short"), ("log.date", "iso"), ("diff.renames", "copies"), ("diff.noprefix", "true"), ("core.untrackedCache", "true"), ("index.version", "4"), ("core.splitIndex", "true"), ("core.fsmonitor", "false"),
            ("feature.manyFiles", "true"), ("color.ui", "always"), ("color.status", "auto"), ("advice.statusHints", "false"), ("core.filemode", "true"), ("core.ignorecase", "false"), ("core.trustctime", "false"), ("core.checkStat", "minimal"), ("core.symlinks", "true"), ("i18n.commitEncoding", "ISO-8859-1"), ("i18n.logOutputEncoding", "ISO-8859-1"),
            ("alias.st", "status"), ("core.fscache", "false"), ("core.preloadindex", "false"), ("log.showSignature", "false"), ("diff.ignoreSubmodules", "all"), ("format.pretty", "%H"), ("core.eol", "crlf"), ("core.excludesFile", "C:/none"), ("some.key", "1"), ("column.ui", "always")])
        git(s.top, "config", *(["--global"] if R.random() < .15 else []), k, v)
        if R.random() < .7: s.undo = k
    def unconfig(s):
        k = getattr(s, "undo", None)
        if k: git(s.top, "config", "--unset-all", k); git(s.top, "config", "--global", "--unset-all", k)
    def config_text(s):
        p = s.gitdir("config"); t = p.read_text(encoding="utf-8")
        p.write_text(t + R.choice(["[alias]\n\tx = \"a # b\" ; c\n", "[branch \"we\\\"ird\"]\n\tremote = origin\n", "[user] name = A\\\n B\n", "[core]\n\tquotePath\n", "[Alias \"q\"] z=1\r\n", "[alias]\n\ty = !echo \\\"hi\\\"\n", "[diff \"x\"]\n\ttextconv = cat\n"]), encoding="utf-8", newline="")
    def remote(s):
        o = s.dir / "origin.git"
        if not o.exists(): git(s.dir, "init", "-q", "--bare", str(o)); git(s.top, "remote", "add", "origin", str(o))
        git(s.top, "push", "-q", "-u", "origin", "HEAD")
    def fetch(s): git(s.top, "fetch", "-q")
    def upstream(s): git(s.top, "branch", *R.choice([["-u", "origin/main"], ["-u", "origin/master"], ["-u", "main"], ["--unset-upstream"]]))
    def worktree(s):
        w = s.dir / f"wt{len(s.all)}"; git(s.top, "worktree", "add", "-q", *R.choice([["--detach"], ["-b", "w%d" % R.randrange(9)]]), str(w))
        if w.exists(): s.all.append(w); s.top = w
    def other(s): s.top = R.choice(s.all)
    def clone(s):
        c = s.dir / f"c{len(s.all)}"; git(s.dir, "clone", "-q", *R.choice([[], ["--depth=2"], ["--shared"], ["--filter=blob:none"], ["--ref-format=reftable"], ["-c", "core.autocrlf=true"], ["--no-checkout"]]), s.all[0].as_uri(), str(c))
        if c.exists(): s.all.append(c); s.top = c
    def nested(s):
        d = s.top / R.choice(["sub", "a/sub"])
        if not d.exists(): d.mkdir(parents=True); git(d, "init", "-q"); (d / "f").write_text("x"); git(d, "add", "."); git(d, "commit", "-qm", "x"); (git(s.top, "add", ".") if R.random() < .3 else None)
    def submodule(s): git(s.top, "submodule", "--quiet", "add", str(s.all[0]), "submod")
    def replace_ref(s): git(s.top, "replace", "HEAD", "HEAD~1"); (git(s.top, "replace", "-d", "HEAD") if R.random() < .5 else None)
    def junction(s):
        import _winapi
        at = s.top / R.choice(["jun", "node_modules", "a"])
        if not at.exists(): (BASE / "far").mkdir(exist_ok=True); (BASE / "far" / "f.txt").write_text("x"); _winapi.CreateJunction(str(BASE / "far"), str(at))
    def hardlink(s):
        p = s.any_file()
        if p and not (s.dir / "hard").exists(): os.link(p, s.dir / "hard")
    def write_link(s):
        h = s.dir / "hard"
        if h.exists(): h.write_bytes(s.text())
    def hold(s):
        """A program writes and keeps the file open: the folder's listing then still has the old size and time."""
        p = s.any_file()
        if p and not getattr(s, "held", None): s.held = open(p, "ab"); s.held.write(b"held\n"); s.held.flush()
    def let_go(s):
        if getattr(s, "held", None): s.held.close(); s.held = None
    def sparse(s): git(s.top, "sparse-checkout", *R.choice([["set", "src"], ["disable"]]))
    def wait(s): time.sleep(R.choice([.01, .1, 1.05]))
    def refresh(s): git(s.top, "status")
    def lock(s): s.gitdir("index.lock").write_bytes(b"")
    def unlock(s): s.gitdir("index.lock").unlink(missing_ok=True)


STEPS = dict(write=9, write_qx=9, edit_same_size=9, edit_hidden=2, append=7, touch=4, replace=5, delete=5, rename=4, rename_dir=2, rename_case=1, swap_kind=1, mkdir=1, ignore=4, exclude=1, attributes=1, add=8, add_all=6,
    commit=7, commits=2, branch=3, checkout=4, checkout_file=3, detach=1, merge=3, undo_merge=3, rebase=1, stash=2, unstash=2, reset=4, rm_cached=1, mv=1, odd_entry=1, pack=3, tag=1, config=3, unconfig=4, config_text=1, remote=2, fetch=1, upstream=1,
    worktree=1, other=2, clone=1, nested=.3, submodule=.1, replace_ref=.2, junction=.3, hardlink=.4, write_link=.6, hold=.7, let_go=3, sparse=.1, wait=1.5, refresh=3, lock=.2, unlock=1)


def compare(w, how_many):
    for q in R.sample(ASK, how_many):
        cwd = w.top if R.random() < .7 else R.choice(w.dirs())
        if not cwd.is_dir(): continue
        def real():
            r = git(cwd, *q.split(), env=dict(GIT_OPTIONAL_LOCKS=R.choice("01"))); return r.returncode, out(r.stdout)
        first = real() if R.random() < .3 else None
        if R.random() < .06:
            r = subprocess.run([QX, "--raw", "git", *q.split()], cwd=cwd, env=ENV, capture_output=True, stdin=subprocess.DEVNULL); via, got = "cli", (r.returncode, out(r.stdout))
            if "\ufffd" in (first or real())[1]: continue  # another encoding, which the command line turns into UTF-8
        else:
            via, code, text = mcp.run("git " + q, cwd); got = (code, text)
        want = first or real(); count[via] += 1; c = by_ask.setdefault(q, Counter()); c[via] += 1
        # What git ran for went through qx as every command does, colours taken out: not the question here.
        if got != want and via != "direct":
            again = real()
            if blind(w, cwd, "--porcelain" not in q, got[1], want[1]): unseen.append(q); continue
            bad.append(q); print(f"\nDIFFERENT #{len(bad)} seed {SEED} git {q} in {cwd.relative_to(w.top).as_posix()} via {via}\n--- qx {got[0]}\n{got[1][:1500]}--- git {want[0]}\n{want[1][:1500]}--- git again {'same' if again == want else again}\n{rules(w)}steps: {' '.join(steps[-25:])}\nconfig: {out(git(cwd, 'config', '--list', '--show-scope').stdout)[-900:]}", flush=True)


def rules(w):
    """All that decides which files are listed, to read a difference by."""
    got = [w.gitdir("info/exclude"), HOME / "ignore.txt"] + [p for p in w.names() if p.name.lower() == ".gitignore"]
    text = "".join(f"rules {p}: {p.read_bytes()!r}\n" for p in got if p.is_file())
    return text + "others: " + repr(out(git(w.top, "ls-files", "-o").stdout).split("\n")[:30]) + "\nnot ignored: " + repr(out(git(w.top, "ls-files", "-o", "--exclude-standard").stdout).split("\n")[:30]) + "\n"


def blind(w, cwd, rel, qx, git_says):
    """Whether qx only names files more that did change and that git takes for unchanged: a time that was set back, or a program that still holds the file."""
    a, b = qx.splitlines(), git_says.splitlines(); more = [l for l in a if l not in b]
    around = ("nothing to commit", "nothing added", "no changes added", "Changes not staged", "  (use")
    more, less = [l for l in more if not l.startswith(around)], [l for l in b if l not in a and not l.startswith(around)]
    names = [l[3:] if l[1:3] == "M " else l.split("modified:   ")[1] if "\tmodified:   " in l else None for l in more]
    # `A  x` in git's answer beside `AM x` in qx's.
    if not more or None in names or [l for l in less if l[:1] + "M" + l[2:] not in more]: return False
    plain = lambda n: (n[1:-1].encode("latin-1").decode("unicode_escape").encode("latin-1").decode("utf-8") if n.startswith('"') else n)
    def fact(n):
        p = Path(os.path.normpath(cwd / plain(n))).relative_to(w.top).as_posix() if rel else plain(n)
        if not (w.top / p).is_file(): return False
        return out(git(w.top, "hash-object", "--", p).stdout) != out(git(w.top, "rev-parse", ":" + p).stdout)
    return all(fact(n) for n in names)


def while_it_changes(w):
    """One file goes back and forth between two texts, the branch between two commits, while qx is asked: each answer is one of the two."""
    top = w.top
    if git(top, "rev-parse", "-q", "--verify", "HEAD~1").returncode: return
    was = out(git(top, "rev-parse", "HEAD").stdout).strip()
    git(top, "checkout", "-q", "-f", "-B", "flip"); f = top / "flip.txt"; f.write_bytes(b"1\n"); git(top, "add", "-f", "flip.txt"); git(top, "commit", "-qm", "flip")
    states = [(b"1\n", None), (b"22\n", None)]; asked = ["status --short", "status"]; want = {q: set() for q in asked}
    for data, _ in states:
        f.write_bytes(data)
        for q in asked: want[q].add(out(git(top, *q.split()).stdout))
    refs = ["rev-parse HEAD", "log --oneline -3", "rev-parse --short HEAD"]; ends = [out(git(top, "rev-parse", r).stdout).strip() for r in ("flip", "flip~1")]
    for e in ends: git(top, "update-ref", "refs/heads/flip", e); [want.setdefault(q, set()).add(out(git(top, *q.split()).stdout)) for q in refs]
    git(top, "update-ref", "refs/heads/flip", ends[0])
    stop = threading.Event()
    def files():
        n = 0
        while not stop.is_set():
            n += 1; t = w.dir / "flip.tmp"
            try: t.write_bytes(states[n % 2][0]); os.replace(t, f)
            except OSError: pass
    def branches():
        n = 0
        while not stop.is_set():
            n += 1; git(top, "update-ref", "refs/heads/flip", ends[n % 2])
            if n % 5 == 0: git(top, "pack-refs", "--all")
    for writer, qs in ((files, asked), (branches, refs)):
        stop.clear(); t = threading.Thread(target=writer); t.start()
        for _ in range(60):
            q = R.choice(qs); via, code, text = mcp.run("git " + q, top); count[f"{via}, while it changes"] += 1
            if text not in want[q] and via == "builtin": bad.append(q); print(f"\nDIFFERENT while it changes: git {q}\n{text}--- none of\n{want[q]}", flush=True)
        stop.set(); t.join()
        git(top, "update-ref", "refs/heads/flip", ends[0])
        for q in qs:
            got, real = mcp.run("git " + q, top), out(git(top, *q.split()).stdout)
            if got[2] != real: bad.append(q); print(f"\nDIFFERENT after it changed: git {q}\n{got}--- git\n{real}", flush=True)
    git(top, "checkout", "-q", "-f", "--detach", was)


def main():
    end, n, last = time.time() + LIMIT, 0, time.time()
    while time.time() < end:
        n += 1; w = World(n); steps.clear(); steps.append(f"new{n}"); compare(w, 4)
        for _ in range(R.randrange(20, 90)):
            if time.time() > end: break
            name = R.choices(list(STEPS), STEPS.values())[0]; steps.append(name)
            try: getattr(w, name)()
            except (OSError, UnicodeError) as e: steps.append(type(e).__name__)
            compare(w, R.choice([1, 2, 2, 3]))
        w.let_go()
        if R.random() < .25: while_it_changes(w)
        if time.time() - last > 60: last = time.time(); print(f"{n} repositories, {dict(count)}, {len(bad)} different", flush=True)
    print(f"\nseed {SEED}: {n} repositories, answers: {dict(count)}, {len(bad)} different {dict(Counter(bad))}, {len(unseen)} where git missed a change that qx names")
    for q, c in sorted(by_ask.items()): print(f"  {q}: {dict(c)}")
    mcp.p.stdin.close()
    sys.exit(1 if bad else 0)


main()
