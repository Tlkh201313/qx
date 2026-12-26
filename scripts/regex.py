"""regex.py <git.exe>..: in chosen user locales, which commands that match a pattern against file or commit text print
something else when git.exe is handed LC_CTYPE=C.UTF-8, and what a start costs with and without it (40 samples)."""
import collections, hashlib, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

T = Path(tempfile.mkdtemp(prefix="rgx_"))
BASE = {k: v for k, v in os.environ.items() if k.upper() not in ("LC_ALL", "LC_CTYPE", "LANG") and not k.upper().startswith("GIT_")}
V = "C.UTF-8"
NAMES = "en-US de-DE es-ES fr-FR pt-BR it-IT nl-NL pl-PL ru-RU tr-TR ja-JP ko-KR zh-CN zh-TW hi-IN ar-SA he-IL th-TH vi-VN en-GB en-IN cs-CZ el-GR lt-LT sr-Cyrl-RS en-001 en-150 en-DE pt-MO es-419".split()
ps = subprocess.Popen(["powershell", "-NoProfile", "-NoLogo", "-Command", "-"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8")


def shell(line):
    ps.stdin.write(line + "; '<end>'\n"); ps.stdin.flush(); out = []
    while (l := ps.stdout.readline().strip()) != "<end>":
        out.append(l)
    return out


def run(git, cwd, *args, value=None):
    env = dict(BASE, PATH=os.pathsep.join([str(Path(git).parent), str(Path(git).parents[2] / "usr" / "bin"), BASE.get("PATH", BASE.get("Path", ""))]))
    if value is not None:
        env["LC_CTYPE"] = value
    t = time.perf_counter()
    r = subprocess.run([git, *args], cwd=cwd, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=120)
    return (time.perf_counter() - t) * 1e3, (r.returncode, r.stdout, r.stderr)


gits = {}
for g in sys.argv[1:]:
    gits[subprocess.run([g, "--version"], capture_output=True, text=True, env=BASE).stdout.split()[2] + " " + Path(g).parts[-3]] = g
g0 = sys.argv[1]

# Every built-in userdiff driver gets a file of its own with non-ASCII letters wherever a name can stand.
DRIVERS = "ada bash bibtex cpp csharp css dts elixir fortran fountain golang html ini java kotlin markdown matlab objc pascal perl php python ruby rust scheme tex".split()
HEADS = ["procedure \u00c9t\u00e9 is", "\u00e9t\u00e9 () {", "@article{\u00e9t\u00e9,", "\u00e9t\u00e9::\u00c9t\u00e9 (int x)", "class \u00c9t\u00e9 {", ".\u00e9t\u00e9 {", "\u00e9t\u00e9 {", "defmodule \u00c9t\u00e9 do", "subroutine \u00c9t\u00e9", "INT. \u00c9T\u00c9 - DAY", "func \u00c9t\u00e9() {", "<h1>\u00c9t\u00e9</h1>", "[\u00e9t\u00e9]",
         "public void \u00e9t\u00e9(\u00c9t\u00e9 \u00e0) {", "fun \u00e9t\u00e9() {", "# \u00c9t\u00e9", "function \u00e9t\u00e9 = f(x)", "- (void) \u00e9t\u00e9 {", "function \u00c9t\u00e9;", "sub \u00e9t\u00e9 {", "function \u00e9t\u00e9() {", "def \u00e9t\u00e9(\u00e0):", "def \u00e9t\u00e9", "fn \u00e9t\u00e9() {", "(define (\u00e9t\u00e9 x)", "\\section{\u00c9t\u00e9}"]
MORE = ["\u00c9T\u00c9:", "\u00e9\u00e9 = 1", "\u00c9cole()", "\u0412\u043e\u0434\u0430 ()", "\u00b5\u00a0x:", "\u00aa\u00ba \u00bf\u00d7 {", "\u0130\u0131 {", "\u00df\u00ff::f ()"]
ENCS = {"u": "utf-8", "a": "cp1252", "r": "cp1251", "j": "cp932", "t": "cp1254"}


def make(d, late):
    for i, (drv, head) in enumerate(zip(DRIVERS, HEADS)):
        for p, enc in ENCS.items():
            body = []
            for h in [head, *MORE, head.replace("\u00e9t\u00e9", "\u0432\u043e\u0434\u0430").replace("\u00c9t\u00e9", "\u0412\u043e\u0434\u0430")]:
                body += [h, "    x1", "    x2", "    x3", "    x4", "    x5 \u00e9t\u00e9 \u00c9t\u00e9 na\u00efve \u0432\u043e\u0434\u0430 \u6771\u4eac a\u00a0b " + ("y \u00c9t\u00e9s" if late else "z \u00e9T\u00e9"), "    x6"]
            (d / f"{p}-{drv}.{drv}").write_bytes(("\n".join(body) + "\n").encode(enc, "replace"))


d = T / "repo"; d.mkdir(); q = lambda *a: run(g0, d, *a)
q("init", "-q", "-b", "main"); q("config", "user.name", "J\u00fcrg \u00c9t\u00e9"); q("config", "user.email", "t@t"); q("config", "core.autocrlf", "false")
(d / ".gitattributes").write_bytes("".join(f"*.{x} diff={x}\n" for x in DRIVERS).encode())
make(d, False); q("add", "."); q("commit", "-qm", "\u00c9t\u00e9 \u00e0 la plage \u0412\u041e\u0414\u0410 \u0130STANBUL \u6771\u4eac")
make(d, True); q("commit", "-qam", "deux \u00e9 \u00c9cole")
make(d, False)

C = "[[:alpha:]]"
PAT = [f"^{C}+$", f"{C}+:", r"\w\w\w", r"\<\w+\>", "[[:upper:]][[:lower:]]+", "[[:alnum:]]+ ", "[[:punct:]]", "[[:space:]]x", "[[:print:]]{5}", "\u00e9t\u00e9", "\u00c9T\u00c9", "."]
CMDS = []
for x in PAT:
    CMDS += [["grep", "-c", "-E", x], ["grep", "-c", "-i", "-E", x], ["grep", "-c", x], ["grep", "-ohE", x], ["grep", "-c", "-P", x], ["grep", "-c", "-F", x], ["grep", "-c", "-w", "-E", x],
             ["log", "--oneline", "-E", f"--grep={x}"], ["log", "--oneline", "-i", "-E", f"--grep={x}"], ["log", "--oneline", f"--author={x}"], ["log", "--oneline", "-E", f"-G{x}"], ["log", "--oneline", "--pickaxe-regex", f"-S{x}"]]
CMDS += [["log", "--oneline", "-G[[:upper:]]\u00c9"], ["log", "--oneline", "-i", "--grep=\u00e9T\u00c9"], ["log", "--oneline", "-i", "-S\u00c9T\u00c9"],
         ["diff"], ["diff", "HEAD~1"], ["show", "HEAD"], ["log", "-p", "-2"], ["diff", "--word-diff"], ["diff", "--color-words"], ["diff", "--word-diff", "--word-diff-regex=[[:alpha:]]+"], ["diff", "--color-words=\\w+"], ["diff", "--word-diff", "--word-diff-regex=."],
         ["diff", "-W"], ["grep", "-p", "-c", "x5"], ["grep", "-h", "-p", "x5"], ["grep", "-h", "-W", "x5", "--", "u-*"], ["blame", "-L", f"/^{C}+:/,+2", "HEAD", "--", "a-ada.ada"], ["log", "--oneline", "-L", "/\\w\\w\\w/,+2:a-ada.ada"],
         ["rev-parse", ":/\\w\\w\\w\\w"], ["show", "-s", "HEAD^{/^[[:alpha:]]+ }"], ["branch", "--list", "*\u00c9*"], ["diff", "-i", "--stat"], ["diff", "--ignore-space-change", "--stat"], ["diff", "-I^[[:upper:]]", "--stat"], ["diff", "-I\\w+:", "--stat"]]
for drv in DRIVERS:
    CMDS += [["diff", "--word-diff", "--", f"*.{drv}"], ["log", "--oneline", "-L:\u00e9:u-" + drv + "." + drv]]
# Config-driven patterns, the ones a user writes.
CMDS += [["-c", "diff.ada.xfuncname=^[[:alpha:]]+:$", "diff", "--", "*.ada"], ["-c", "diff.ada.wordRegex=[[:alpha:]]+", "diff", "--word-diff", "--", "*.ada"]]
print(len(CMDS), "commands")

differ = collections.defaultdict(set); example = {}
times = collections.defaultdict(dict)
for name in NAMES:
    shell(f"Set-Culture '{name}'")
    for n, g in gits.items():
        pair = [[], []]
        for i in range(40):
            for j, v in enumerate((None, V)):
                pair[j].append(run(g, d, "rev-parse", "--git-dir", value=v)[0])
        times[n][name] = [(statistics.median(p), sorted(p)[4]) for p in pair]
        for a in CMDS:
            x, y = run(g, d, *a)[1], run(g, d, *a, value=V)[1]
            if x != y:
                key = (n, " ".join(a))
                differ[key].add(name)
                if key not in example:
                    i = next((i for i in range(min(len(x[1]), len(y[1]))) if x[1][i] != y[1][i]), min(len(x[1]), len(y[1])))
                    example[key] = (name, x[0], y[0], x[1][max(0, i - 30):i + 50], y[1][max(0, i - 30):i + 50], x[2][:80], y[2][:80])
    print("done", name, flush=True)
shell("Set-Culture en-US")

print("\n## commands that differ, per git")
for n in gits:
    keys = sorted((k for k in differ if k[0] == n), key=lambda k: k[1])
    print(f"-- {n}: {len(keys)} of {len(CMDS)} commands")
    verbs = collections.Counter(k[1].split()[2] if k[1].startswith("-c ") else k[1].split()[0] for k in keys)
    print("   by verb:", dict(verbs))
    for k in keys:
        e = example[k]
        print(f"   {ascii(k[1])}: {len(differ[k])} locales; e.g. {e[0]} exit {e[1]}/{e[2]} without={e[3]!r} with={e[4]!r}")

print("\n## start of git rev-parse --git-dir, ms: median (p10) of 40 alternating, nothing -> C.UTF-8")
for n, per in times.items():
    print(f"-- {n}")
    for name, ((a, a10), (b, b10)) in per.items():
        print(f"   {name}: {a:.1f} ({a10:.1f}) -> {b:.1f} ({b10:.1f})")
