"""race_locale.py race <rounds> <base.exe> <new.exe>   the same git command through git itself, Git Bash, the base qx and
this one, over MCP and as `qx git ..`, alternating; median and p10.
race_locale.py same <base.exe> <new.exe> <locale>..   in each user locale, every command of a list through both exes,
CLI and MCP, on a repository full of non-ASCII names: how many answers differ."""
import json, os, re, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path

for root in Path(shutil.which("git")).resolve().parents:
    GIT = next((root / f / "bin/git.exe" for f in ("ucrt64", "mingw64") if (root / f / "bin/git.exe").is_file()), None)
    if GIT:
        BASH = root / "bin/bash.exe"
        break
T = Path(tempfile.mkdtemp(prefix="qxloc_"))
ENV = dict({n: v for n, v in os.environ.items() if not n.upper().startswith("GIT_") and n.upper() not in ("LANG", "LC_ALL", "LC_CTYPE")},
           QX_STATS="off", QX_CLIENT="bench", QX_FRESH="1", QX_RUN_MEMORY="off", QX_HISTORY="off")


def git(d, *a):
    subprocess.run([GIT, *a], cwd=d, env=ENV, check=True, capture_output=True)


class Mcp:
    def __init__(s, exe):
        s.n = 0
        s.p = subprocess.Popen([exe, "mcp"], cwd=T, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})

    def ask(s, method, params):
        s.n += 1
        s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": s.n, "method": method, "params": params}).encode() + b"\n")
        s.p.stdin.flush()
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n:
                return r["result"]

    def call(s, line, cwd):
        return s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(cwd)}})

    def text(s, line, cwd):
        r = s.call(line, cwd)
        return r.get("isError", False), "".join(c.get("text", "") for c in r["content"])


def repo(name, files):
    d = T / name
    d.mkdir()
    git(d, "init", "-q", "-b", "main"); git(d, "config", "user.name", "t"); git(d, "config", "user.email", "t@t")
    for i in range(files):
        f = d / f"d{i % 40}" / f"f{i}.txt"
        f.parent.mkdir(exist_ok=True)
        f.write_text(f"{i}\n" * 5)
    git(d, "add", "."); git(d, "commit", "-qm", "all")
    for i in range(20):
        (d / "d0/f0.txt").write_text(f"{i}\n")
        git(d, "commit", "-qam", f"c{i}")
    (d / "d0/f0.txt").write_text("edited\n"); (d / "new.txt").write_text("n\n")
    time.sleep(1.1); git(d, "status")
    return d


def race(rounds, base, new):
    small, large = repo("small", 60), repo("large", 6000)
    serve = {"base": Mcp(base), "new": Mcp(new)}
    ways, got = {}, {}

    def run(argv, d):
        t = time.perf_counter()
        r = subprocess.run([str(a) for a in argv], cwd=d, env=ENV, stdin=subprocess.DEVNULL, capture_output=True)
        ms = (time.perf_counter() - t) * 1e3
        if r.returncode:
            sys.exit(f"{argv}: {r}")
        return ms

    def mcp(which, line, d):
        t = time.perf_counter()
        r = serve[which].call(line, d)
        ms = (time.perf_counter() - t) * 1e3
        if r.get("isError"):
            sys.exit(f"{line}: {r}")
        return ms

    for d in (small, large):
        for line, cwd in (("git status --short", d), ("git log --oneline -5", d), ("git diff --stat", d), (f"git -C {d.name} status --short", T)):
            key = f"{line.replace(d.name, 'x')}, {d.name} repo"
            a = line.split()[1:]
            ways[key, "git itself"] = lambda a=a, c=cwd: run([GIT, *a], c)
            ways[key, "Git Bash"] = lambda l=line, c=cwd: run([BASH, "-c", l], c)
            for which, exe in (("base", base), ("new", new)):
                ways[key, f"{which} mcp"] = lambda w=which, l=line, c=cwd: mcp(w, l, c)
                ways[key, f"{which} qx git"] = lambda e=exe, a=a, c=cwd: run([e, "git", *a], c)
    for f in ways.values():
        f()
    for i in range(rounds):
        for k, f in (list(ways.items()) if i % 2 else list(ways.items())[::-1]):
            got.setdefault(k, []).append(f())
    print(f"{rounds} rounds, median / p10 ms, {os.cpu_count()} threads")
    for cmd in dict.fromkeys(c for c, _ in ways):
        print(f"{cmd}\n    " + "\n    ".join(f"{w:12} {statistics.median(v):6.1f} / {sorted(v)[len(v) // 10]:.1f}" for (c, w), v in got.items() if c == cmd))
    for s in serve.values():
        s.p.stdin.close()


def words_repo():
    d = T / "words"
    d.mkdir()
    git(d, "init", "-q", "-b", "main"); git(d, "config", "user.name", "J\u00fcrg \u00c9t\u00e9"); git(d, "config", "user.email", "t@t")
    git(d, "config", "core.autocrlf", "false")
    (d / ".gitattributes").write_bytes(b"*.pl diff=perl\n*.java diff=java\n")
    (d / ".gitignore").write_bytes("\u00c9T\u00c9.log\n\u0432\u043e\u0434\u0430.log\n\u6771\u4eac.log\nSTRA\u00dfE/\n".encode())
    body = "\u00c9t\u00e9 stra\u00dfe \u00fcber CAF\u00c9 \u0130I\u0131i \u4e2d \u0412\u041e\u0414\u0410 \u6771\u4eac \u03a9\u03bc\nsub \u00e9t\u00e9 {\n" + "".join(f"    a{i} = '\u00e9{i}';\n" for i in range(30))
    names = [("u.txt", "utf-8"), ("l.txt", "cp1252"), ("k.txt", "cp1251"), ("j.txt", "cp932"), ("h.txt", "cp1254"), ("\u00c9t\u00e9.pl", "utf-8"), ("\u0130stanbul.java", "cp1254"), ("\u00dcnder/stra\u00dfe.c", "utf-8")]
    (d / "\u00dcnder").mkdir()
    for f, enc in names:
        (d / f).write_bytes(body.encode(enc, "replace"))
    git(d, "add", "."); git(d, "commit", "-qm", "\u00c9t\u00e9 \u00e0 la plage \u0412\u041e\u0414\u0410 \u0130STANBUL \u6771\u4eac")
    git(d, "branch", "br\u00e9")
    for f, enc in names:
        (d / f).write_bytes(body.replace("a15 =", "b15\u00e9 =").encode(enc, "replace"))
    git(d, "commit", "-qam", "deux \u00e9")
    git(d, "mv", "h.txt", "\u00e9\u00e9.txt")
    for f, enc in names[:2]:
        (d / f).write_bytes(body.replace("a3 =", "c3\u00c9 =").encode(enc, "replace"))
    for f in ("\u00e9t\u00e9.log", "\u0432\u043e\u0434\u0430.log", "\u6771\u4eac.log", "n\u00e9w.txt", "\u65b0.txt"):
        (d / f).write_text("x")
    return d


# Handed the variable by the rule, and (the second list) left alone by it.
CMDS = ["status", "status --short", "status --porcelain=v2 --branch -z", "status --short --untracked-files=all --ignored", "-C . status --short", "-C \u00dcnder status --short",
        "-c core.quotepath=off status --short", "log --oneline -5", "log --stat -n 3", "log --oneline --graph --all --decorate", "log --format=%H|%an|%<(20)%s| --date=iso",
        "log --name-status --max-count=2", "--no-pager log --oneline -3", "log --oneline -- \u00c9t\u00e9.pl \u00dcnder", "log --follow --oneline -- u.txt", "diff --stat", "diff --cached --stat",
        "diff --name-only HEAD~1", "diff --numstat HEAD", "diff --name-status HEAD", "diff --shortstat -- \u00dcnder", "show --stat HEAD", "show --name-only HEAD~1",
        "show HEAD:\u00dcnder/stra\u00dfe.c", "show HEAD:l.txt", "show -s --format=%B HEAD", "rev-parse HEAD br\u00e9", "rev-parse --abbrev-ref HEAD", "-C \u00dcnder rev-parse --show-prefix",
        "rev-list --count HEAD", "merge-base HEAD br\u00e9", "ls-files", "ls-files -m -o --exclude-standard", "-c core.ignorecase=true ls-files \u00dcNDER", "ls-tree -r HEAD",
        "cat-file -p HEAD", "for-each-ref", "describe --always", "log no-such-rev",
        "diff", "show HEAD", "log -p -1", "grep -ohE \\w+", "grep -i \u00c9T\u00c9", "log --oneline -E --grep=[[:upper:]]", "diff --word-diff"]


def plain(x):
    """qx names the file that holds a cut output's full text, a new one each time: not part of git's answer."""
    return re.sub(b"(?m)^.*qx-spool.*$", b"", x) if isinstance(x, bytes) else re.sub("(?m)^.*qx-spool.*$", "", x)


COVERED = CMDS[:CMDS.index("diff")]
LEFT_OUT = CMDS[CMDS.index("diff"):]


def direct(d, line, value):
    """git itself, with and without the variable: what the rule changes, and a control that the content can tell."""
    env = dict(ENV, LC_CTYPE=value) if value else ENV
    r = subprocess.run([GIT, *line.split()], cwd=d, env=env, stdin=subprocess.DEVNULL, capture_output=True)
    return r.returncode, r.stdout, r.stderr


def same(base, new, locales):
    d = words_repo()
    ps = subprocess.Popen(["powershell", "-NoProfile", "-NoLogo", "-Command", "-"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8")
    total = 0
    for name in locales:
        ps.stdin.write(f"Set-Culture '{name}'; (Get-Culture).Name; '<end>'\n"); ps.stdin.flush()
        while ps.stdout.readline().strip() != "<end>":
            pass
        code = "import ctypes;b=ctypes.create_unicode_buffer(128);ctypes.windll.kernel32.GetUserDefaultLocaleName(b,128);print(b.value)"
        got = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True).stdout.strip()
        if got.lower() != name.lower():
            sys.exit(f"{name} not taken over: {got}")
        servers = {e: Mcp(x) for e, x in (("base", base), ("new", new))}
        n, bad = 0, []
        for line in CMDS:
            out = {}
            for e, x in (("base", base), ("new", new)):
                r = subprocess.run([x, "git", *line.split()], cwd=d, env=ENV, stdin=subprocess.DEVNULL, capture_output=True)
                err, text = servers[e].text("git " + line, d)
                out[e] = (r.returncode, plain(r.stdout), plain(r.stderr), err, plain(text))
            n += 2
            if out["base"][:3] != out["new"][:3]:
                bad.append(("qx git " + line, out["base"][1][:120], out["new"][1][:120]))
            if out["base"][3:] != out["new"][3:]:
                bad.append(("mcp git " + line, out["base"][4][:160], out["new"][4][:160]))
        for s in servers.values():
            s.p.stdin.close()
        total += len(bad)
        covered = [l for l in COVERED if direct(d, l, None) != direct(d, l, "C.UTF-8")]
        control = [l for l in LEFT_OUT if direct(d, l, None) != direct(d, l, "C.UTF-8")]
        print(f"{name}: base against new, {len(bad)} of {n} answers differ; git itself with and without the variable: "
              f"{len(covered)} of {len(COVERED)} covered commands differ {covered}, {len(control)} of {len(LEFT_OUT)} left out differ {control}")
        total += len(covered)
        for b in bad[:12]:
            print("   ", ascii(b))
    subprocess.run(["powershell", "-NoProfile", "-Command", "Set-Culture en-US"])
    if total:
        sys.exit(1)


if sys.argv[1] == "race":
    race(int(sys.argv[2]), sys.argv[3], sys.argv[4])
else:
    same(sys.argv[2], sys.argv[3], sys.argv[4:])
