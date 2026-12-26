"""cutf8.py <git.exe>..: for every locale Windows knows, set as the user's: what changes when git.exe is handed
LC_CTYPE=C.UTF-8, the value Git for Windows gives its own children when nothing is set?"""
import collections, hashlib, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

T = Path(tempfile.mkdtemp(prefix="cu8_"))
BASE = {k: v for k, v in os.environ.items() if k.upper() not in ("LC_ALL", "LC_CTYPE", "LANG") and not k.upper().startswith("GIT_")}
V = "C.UTF-8"
ps = subprocess.Popen(["powershell", "-NoProfile", "-NoLogo", "-Command", "-"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8")


def shell(line):
    ps.stdin.write(line + "; '<end>'\n"); ps.stdin.flush(); out = []
    while (l := ps.stdout.readline().strip()) != "<end>":
        out.append(l)
    return out


def run(git, cwd, *args, value=None, inp=None):
    env = dict(BASE, PATH=os.pathsep.join([str(Path(git).parent), str(Path(git).parents[2] / "usr" / "bin"), BASE.get("PATH", BASE.get("Path", ""))]))
    if value is not None:
        env["LC_CTYPE"] = value
    t = time.perf_counter()
    r = subprocess.run([git, *args], cwd=cwd, env=env, input=inp, stdin=subprocess.DEVNULL if inp is None else None, capture_output=True, timeout=120)
    return (time.perf_counter() - t) * 1e3, (r.returncode, r.stdout, r.stderr)


def locale_of_a_new_process():
    code = "import ctypes;b=ctypes.create_unicode_buffer(128);k=ctypes.windll.kernel32;k.GetUserDefaultLocaleName(b,128);print(b.value,hex(k.GetThreadLocale()))"
    return subprocess.run([sys.executable, "-c", code], capture_output=True, text=True).stdout.split()


gits = {}
for g in sys.argv[1:]:
    gits[subprocess.run([g, "--version"], capture_output=True, text=True, env=BASE).stdout.split()[2] + " " + Path(g).parts[-3]] = g
print("gits:", list(gits))
names = shell("[Globalization.CultureInfo]::GetCultures('SpecificCultures') | ForEach-Object Name")
print(len(names), "locales;", sys.getwindowsversion())

# The character table: every byte through git's POSIX classes, and every pair of high bytes through its case-blind path match.
tab = T / "tab"; tab.mkdir(); g0 = sys.argv[1]; run(g0, tab, "init", "-q")
CLASSES = "alpha digit alnum upper lower space blank punct print graph cntrl xdigit".split()
(tab / "t").write_bytes(b"".join(b"%c%02x " % (97 + i, b) + bytes([b]) + b"\n" for i in range(14) for b in range(1, 256) if b != 10))
PATS = [x for i, c in enumerate(CLASSES) for x in ("-e", f"^{chr(97 + i)}.. [[:{c}:]]$")] + ["-e", r"^m.. \w$", "-e", "^n.. .$"]
(tab / ".gitignore").write_bytes(b"".join(b"%02x" % a + bytes([a]) + b"\n" for a in range(128, 256)))
PAIRS = b"".join(b"%02x" % a + bytes([b]) + b"\0" for a in range(128, 256) for b in range(128, 256))
run(g0, tab, "add", "t", ".gitignore")


def classes(g, value):
    _, a = run(g, tab, "grep", "-a", "-h", "-E", *PATS, "--", "t", value=value)
    _, b = run(g, tab, "grep", "-a", "-h", "-i", "-E", "-e", "^d.. [[:upper:]]$", "-e", "^e.. [a-z]$", "--", "t", value=value)
    return a, b


def folds(g, value):
    _, c = run(g, tab, "check-ignore", "--no-index", "-z", "--stdin", value=value, inp=PAIRS)
    return frozenset((e[:2].decode(), e[2]) for e in c[1].split(b"\0") if e and e[2] != int(e[:2], 16))


# The commands. LEFT is what the rule would hand the variable to; OUT is what it must not.
d = T / "repo"; d.mkdir(); q = lambda *a, **k: run(g0, d, *a, **k)
q("init", "-q", "-b", "main"); q("config", "user.name", "J\u00fcrg \u00c9t\u00e9"); q("config", "user.email", "t@t"); q("config", "core.autocrlf", "false")
(d / ".gitattributes").write_bytes(b"*.py diff=python\n*.c diff=cpp\n")
(d / ".gitignore").write_bytes("\u00c9T\u00c9.log\n\u0432\u043e\u0434\u0430.log\n\u6771\u4eac.log\nSTRA\u00dfE/\n".encode())
words = "\u00c9t\u00e9 stra\u00dfe \u00fcber CAF\u00c9 caf\u00e9 \u0130I\u0131i \u4e2d \u0412\u041e\u0414\u0410 \u0432\u043e\u0434\u0430 \u6771\u4eac \u30a2 \u03a9\u03bc\u03ad\u03b3\u03b1\n"
NAMES = [("u.txt", "utf-8"), ("l.txt", "cp1252"), ("k.txt", "cp1251"), ("j.txt", "cp932"), ("h.txt", "cp1254"), ("\u00c9t\u00e9.py", "utf-8"), ("\u6771\u4eac.c", "utf-8"), ("\u0418\u043c\u044f.md", "utf-8"), ("\u0130stanbul.txt", "utf-8"), ("\u00dcnder/stra\u00dfe.c", "utf-8"), ("\u00dcnder/\u03a9\u03bc\u03ad\u03b3\u03b1.py", "cp1253")]
(d / "\u00dcnder").mkdir()
body = words + "def \u00e9t\u00e9(\u00e0):\n" + "".join(f"    a{i} = '\u00e9{i}'\n" for i in range(30))
for f, enc in NAMES:
    (d / f).write_bytes(body.encode(enc, "replace"))
q("add", "."); q("commit", "-qm", "\u00c9t\u00e9 \u00e0 la plage \u0412\u041e\u0414\u0410 \u0130STANBUL \u6771\u4eac")
q("branch", "br\u00e9"); (d / "u.txt").write_bytes(body.replace("a1 =", "b1 =").encode()); q("commit", "-qam", "deux \u00e9")
q("mv", "h.txt", "\u00e9\u00e9.txt")
for f, enc in NAMES[:2] + NAMES[5:]:
    (d / f).write_bytes(body.replace("a15 =", "b15\u00e9 =").encode(enc, "replace"))
for f in ("\u00e9t\u00e9.log", "\u0432\u043e\u0434\u0430.log", "\u6771\u4eac.log", "\u0433\u043e\u0434\u0430.log", "n\u00e9w.txt", "\u65b0.txt"):
    (d / f).write_text("x")
LEFT = [["status"], ["status", "--short"], ["status", "--porcelain=v2", "--branch", "-z"], ["status", "--short", "--untracked-files=all", "--ignored"], ["-C", ".", "status", "--short"], ["-C", "\u00dcnder", "status", "--short"], ["-c", "core.quotepath=off", "status", "--short"],
        ["log", "--oneline", "-5"], ["log", "-3", "--stat"], ["log", "--oneline", "--graph", "--all", "--decorate"], ["log", "--format=%H %an %ad %<(20)%s|", "--date=iso"], ["log", "--name-status", "-2"], ["--no-pager", "log", "--oneline", "-3"], ["log", "--oneline", "--", "\u00c9t\u00e9.py", "\u00dcnder"], ["log", "--follow", "--oneline", "--", "u.txt"],
        ["diff", "--stat"], ["diff", "--cached", "--stat"], ["diff", "--name-only", "HEAD~1"], ["diff", "--numstat", "HEAD"], ["diff", "--name-status", "-M", "HEAD"], ["diff", "--shortstat", "--", "\u00dcnder"],
        ["show", "--stat", "HEAD"], ["show", "--name-only", "HEAD~1"], ["show", "HEAD:\u00dcnder/stra\u00dfe.c"], ["show", "-s", "--format=%B", "HEAD"],
        ["rev-parse", "HEAD", "br\u00e9"], ["rev-parse", "--abbrev-ref", "HEAD"], ["-C", "\u00dcnder", "rev-parse", "--show-toplevel", "--show-prefix"], ["rev-list", "--count", "HEAD"], ["merge-base", "HEAD", "br\u00e9"],
        ["ls-files"], ["ls-files", "-m", "-o", "--exclude-standard"], ["ls-files", "-z", "-o", "-i", "--exclude-standard", "--directory"], ["ls-files", "\u00dcNDER"], ["check-ignore", "-q", "--", "\u00e9t\u00e9.log"], ["ls-tree", "-r", "HEAD"], ["blame", "HEAD", "--", "u.txt"], ["log", "no-such-rev"], ["diff", "--stat", "no-such"]]
OUT = [["grep", "-i", "\u00c9T\u00c9"], ["grep", "-ohE", r"\w+"], ["grep", "-ohP", r"\w+"], ["grep", "-ciP", "\u00c9"], ["log", "-i", "--grep=\u00e9T\u00c9", "--oneline"], ["log", "-G[[:upper:]]\u00c9", "--oneline"], ["diff"], ["diff", "--word-diff"], ["show", "HEAD"], ["log", "-p", "-1"]]

plain_utf8 = collections.defaultdict(set)
seen_signatures = set(); folded = collections.defaultdict(list); classes_differ = collections.Counter(); left_bad, out_bad = [], collections.defaultdict(set)
times = collections.defaultdict(list)
child = {n: [run(g, d, "-c", "alias.e=!printf %s \"${LC_CTYPE-unset}\"", "e", value=v)[1][1] for v in (None, V)] for n, g in gits.items()}
print("LC_CTYPE a child of git sees, [nothing set, qx sets it]:", child)
start = time.time()
for name in names:
    shell(f"Set-Culture '{name}'")
    got = locale_of_a_new_process()
    if got[0].lower() != name.lower():
        print("not taken over", name, got); continue
    for n, g in gits.items():
        plain, ours = classes(g, None), classes(g, V)
        plain_utf8[n].add(hashlib.md5(repr((ours, sorted(folds(g, V)))).encode()).hexdigest()[:8])
        f0, f1 = folds(g, None), folds(g, V)
        if plain != ours:
            classes_differ[n] += 1
        if f0 != f1:
            folded[n, len(f0 - f1), len(f1 - f0), hashlib.md5(repr(sorted(f0)).encode()).hexdigest()[:8]].append(name)
        sig = (n, hashlib.md5(repr((plain, sorted(f0))).encode()).hexdigest()[:8])
        if sig not in seen_signatures:
            seen_signatures.add(sig)
            for a in LEFT:
                if run(g, d, *a)[1] != run(g, d, *a, value=V)[1]:
                    left_bad.append((n, name, " ".join(a)))
            for a in OUT:
                if run(g, d, *a)[1] != run(g, d, *a, value=V)[1]:
                    out_bad[n, " ".join(a)].add(name)
        pair = [[], []]
        for _ in range(3):
            for i, v in enumerate((None, V)):
                pair[i].append(run(g, tab, "rev-parse", "--git-dir", value=v)[0])
        times[n].append((statistics.median(pair[0]), statistics.median(pair[1]), name))
shell("Set-Culture en-US")
print(f"{time.time() - start:.0f} s, {len(seen_signatures)} distinct (git, behaviour without the variable) pairs")
print("results of C.UTF-8 itself differ between user locales:", {n: len(s) for n, s in plain_utf8.items()}, "distinct")
print("locales where grep's classes differ with the variable:", dict(classes_differ))
print("\n## commands the rule covers, any difference:", len(left_bad))
for x in left_bad[:60]:
    print("  ", x)
print("\n## commands the rule leaves out, that do differ (git, command: behaviours)")
for k, v in sorted(out_bad.items()):
    print("  ", k, len(v))
print("\n## case-blind path match: locales where high-byte pairs fold only without / only with the variable")
for (n, only0, only1, h), v in sorted(folded.items()):
    print(f"   {n}: {only0} pairs only without, {only1} only with: {len(v)} locales, e.g. {v[:4]}")
print("\n## start of git rev-parse --git-dir, ms (per locale median of 3)")
for n, v in times.items():
    a, b = [x[0] for x in v], [x[1] for x in v]
    gain = sorted((x[0] - x[1], x[2]) for x in v)
    print(f"   {n}: nothing {statistics.median(a):.1f}, C.UTF-8 {statistics.median(b):.1f}; slower with it by >2 ms in {sum(g < -2 for g, _ in gain)} locales, gain >3 ms in {sum(g > 3 for g, _ in gain)} of {len(v)}; worst {gain[0]}")
