"""Replay one fixed list of calls against two qx builds and show every reply that differs.
usage: python golden.py <old qx.exe> <new qx.exe> [--only TEXT] [--out FILE]

For a refactor: it changes no reply, so this must print `0 differ`. Run the old build against itself first
to see that the list is steady on this PC. Exit 1 when a reply differs.

Both builds run side by side in fixture folders whose paths have the same length. History, ledger, spool and
client configs go into that folder too, never into the user's own. Times, ages and job ids are masked.
"""
import base64, difflib, json, os, queue, re, shutil, struct, subprocess, sys, tempfile, threading, time, zlib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

GIT = shutil.which("git")
CLIENTS = ["claude-code", "codex", "cursor", "dsh", "opencode", "hermes", "pi", "omp", "antigravity", "grok", "generic", "bench"]
FULL = {"claude-code", "grok", "generic"}  # every reply shape; the other clients get a short list


# ---------------------------------------------------------------- fixture

def png(w, h, shade):
    rows = b"".join(b"\0" + bytes((shade, (x * 5) % 256, (y * 7) % 256)[c] for x in range(w) for c in range(3)) for y in range(h))
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


FILES = {
    "a.txt": "one\ntwo\nthree\nfour\nfive\n",
    "nonl.txt": "one\ntwo\nthree",
    "crlf.txt": "one\r\ntwo\r\nthree\r\nfour\r\n",
    "empty.txt": "",
    "nums.txt": "10 b\n9 a\n100 c\n9 a\n1 z\n",
    "bin.dat": bytes([0, 1, 2, 3, 0, 255]) * 50,
    "big.txt": "".join(f"line {i:05} " + "x" * 60 + "\n" for i in range(3000)),
    "long.txt": "y" * 5000 + "\nshort\n",
    "uni.txt": "héllo wörld\n日本語 テキスト\n",
    "key.env": "API_KEY=sk-ant-REDACTED\nNAME=plain\n",
    "data.json": json.dumps({"k": [1, 2, 3], "s": "v", "rows": [{"id": i, "name": f"n{i}"} for i in range(40)]}, indent=1),
    "say.py": "import sys\nprint('out')\nprint('err', file=sys.stderr)\nsys.exit(int(sys.argv[1]) if len(sys.argv) > 1 else 0)\n",
    "src/main.py": "import os\n\n\ndef alpha(x):\n    return beta(x) + 1\n\n\ndef beta(y):\n    return y * 2\n\n\nclass Thing:\n    def go(self):\n        return alpha(3)\n",
    "src/lib.rs": "/// Adds one.\npub fn gamma(a: i32) -> i32 {\n    delta(a) + 1\n}\n\nfn delta(a: i32) -> i32 {\n    a * 2\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn gamma_works() {\n        assert_eq!(super::gamma(1), 3);\n    }\n}\n",
    "src/app.ts": "import { x } from './x';\nexport function run(a: number): number {\n  return x(a) + 1;\n}\nexport class App { start() { return run(1); } }\n",
    "src/x.ts": "export const x = (n: number) => n * 2;\n",
    "src/tool.go": "package main\n\nfunc Helper(a int) int {\n\treturn a + 1\n}\n",
    "src/ps.ps1": "function Get-Thing {\n  param($a)\n  \"x $a\"\n}\n",
    "src/deep/er/x.py": "from main import alpha\n\nprint(alpha(1))\n",
    "docs/readme.md": "# Title\n\nalpha and beta\n\n## Part two\n\ntext\n",
    "web/page.html": "<html><body><h1 id=\"t\">Hi</h1></body></html>\n",
    "web/style.css": ".a { color: red; }\n#t { margin: 0 }\n",
    "package.json": json.dumps({"name": "fx", "version": "1.0.0", "scripts": {"test": "node -e \"console.log('tests ok')\"", "build": "node -e \"console.log('built')\"", "lint": "node -e \"process.exit(3)\""}}, indent=2),
    "node_modules/dep/index.js": "module.exports = 'alpha';\n",
    ".gitignore": "node_modules/\n",
}


def fixture(root):
    for name, body in FILES.items():
        f = root / name
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_bytes(body if isinstance(body, bytes) else body.encode())
    for n, shade in [("one", 10), ("two", 90), ("three", 200)]:
        (root / f"{n}.png").write_bytes(png(120, 80, shade))
    (root / "wide.png").write_bytes(png(1500, 300, 40))
    env = dict(os.environ, GIT_AUTHOR_DATE="2024-01-02T03:04:05Z", GIT_COMMITTER_DATE="2024-01-02T03:04:05Z")
    ident = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"]
    git = lambda *a: subprocess.run([GIT, *ident, *a], cwd=root, env=env, capture_output=True, check=True)
    git("init", "-q", "-b", "main")
    git("config", "core.autocrlf", "false")
    git("add", "-A")
    git("commit", "-q", "-m", "first")
    (root / "src/main.py").write_text(FILES["src/main.py"].replace("y * 2", "y * 3").replace("class Thing", "def extra():\n    return 0\n\n\nclass Thing"), newline="\n")
    (root / "new.txt").write_text("fresh\n", newline="\n")
    stamp = 1704164645
    for f in root.rglob("*"):
        if ".git" not in f.parts and f.is_file():
            os.utime(f, (stamp, stamp))


def home_of(root):
    """qx's own data, beside the fixture: a search with `all` must not find its logs."""
    return root.with_name(root.name + "-home")


def env_for(root, client=None, **extra):
    home = home_of(root)
    env = {k: v for k, v in os.environ.items() if not k.startswith("QX_") and k not in ("CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_PROJECT_DIR")}
    env.update(LOCALAPPDATA=str(home / "local"), TEMP=str(home / "tmp"), TMP=str(home / "tmp"), GIT_CEILING_DIRECTORIES=str(root.parent), **extra)
    if client:
        env["QX_CLIENT"] = client
    for d in ("local", "tmp"):
        (home / d).mkdir(parents=True, exist_ok=True)
    return env


# ---------------------------------------------------------------- masks

def masks(root, exe):
    pairs = []
    for path, name in [(str(exe), "<exe>"), (str(root), "<root>")]:
        for form in {path, path.replace("\\", "/"), path.replace("\\", "\\\\"), path.replace("\\", "\\\\\\\\"), "/" + path[0].lower() + path[2:].replace("\\", "/")}:
            pairs.append((form, name))
    pairs.sort(key=lambda p: -len(p[0]))
    return [(re.compile(re.escape(a), re.I), b) for a, b in pairs]


VARYING = [
    (re.compile(r'(\\?"(?:duration_ms|elapsed_ms|ms|ts|pid|threads)\\?": ?)\d+'), r"\1N"),
    (re.compile(r"(?<![0-9a-f])([0-9a-f]{8}) +\d+[smhd]\b"), r"\1 AGE"),
    (re.compile(r"\b[0-9a-f]{16}\.log\b"), "HASH.log"),
    # a history row's tree fingerprint
    (re.compile(r'(\\?"fp\\?": ?\\?")[0-9a-f]{16}'), r"\1FP"),
    (re.compile(r"\b\d{4}-\d\d-\d\dT[\d_]+Z\b"), "STAMP"),
    (re.compile(r" *\b\d+(?:\.\d+)? ?ms\b"), " N ms"),
    (re.compile(r"\b\d+(?:\.\d+)?[smh]\b(?= ago|\)| elapsed|,)"), "Ns"),
    (re.compile(r"\b(?:just now|\d+ ?(?:s|sec|seconds?) ago)\b"), "AGO"),
    (re.compile(r"\b(after|for|in|finished) \d+(?:\.\d+)?s\b"), r"\1 Ns"),
    (re.compile(r"(?m)^1\d{9}(?= )"), "EPOCH"),
    (re.compile(r"\bjob-[0-9a-z-]+\b"), "job-ID"),
    (re.compile(r"(?i)(spool|output|full)[\\/]+[^\s\"\\/]+\.(?:log|txt)"), r"\1/FILE"),
    (re.compile(r"\bqx-[0-9a-f-]{8,}[^\s\"]*"), "qx-TMP"),
    (re.compile(r"\b20[23]\d-\d\d-\d\d[ T]\d\d:\d\d(?::\d\d)?(?:\.\d+)?Z?"), "DATE"),
]


def mask(text, subs):
    for rx, to in subs + VARYING:
        text = rx.sub(to, text)
    return text


# ---------------------------------------------------------------- the calls

sleep = "import time; time.sleep({})"
RUN = [
    # plain, failing, mixed streams, no output, wrong arguments
    {"command": "echo hi"}, {"program": "echo", "args": ["a b", "c"]}, {"program": "python", "args": ["say.py", "3"]},
    {"command": "python say.py"}, {"command": "python say.py 2 && echo never"}, {"command": "python say.py 2 || echo caught"},
    {"command": "exit 7"}, {"program": "true"}, {"program": "false"}, {"program": "no-such-tool-qx"}, {"command": "no-such-tool-qx --help"},
    {}, {"command": ""}, {"command": 5}, {"program": "echo", "command": "echo"}, {"command": "echo a", "bogus": 1}, {"args": ["x"]},
    {"command": "echo a", "shell": "fish"}, {"command": "echo a", "timeout_ms": 5}, {"command": "echo a", "mode": "loud"},
    {"command": "echo a", "cwd": "no/such/dir"}, {"command": "pwd", "cwd": "src"}, {"command": "echo %QXV%", "env": {"QXV": "set"}},
    {"command": "echo $QXV", "shell": "bash", "env": {"QXV": "set"}}, {"command": "cmd /c echo %OS%"}, {"command": "echo a", "env": {"X": 1}},
    # the shells, picked and named
    {"command": "$x = 1; \"v $x\""}, {"command": "Write-Output hi | Out-String"}, {"command": "1..3 | ForEach-Object { $_ * 2 }"},
    {"command": "printf 'a\\nb\\n' | sed 's/a/X/'"}, {"command": "x=$(echo hi); echo \"got $x\""}, {"command": "cat <<'EOF' | wc -l\na\nb\nEOF"},
    {"command": "if exist a.txt echo there"}, {"command": "cd src && python -c \"import os; print(os.path.basename(os.getcwd()))\""},
    {"command": "echo a & echo b", "shell": "cmd"}, {"command": "bash -c 'echo $0'"}, {"command": "A=1 python -c \"import os; print(os.environ['A'])\""},
    # built-ins
    *({"command": c} for c in """ls
ls -la
ls -l a.txt big.txt
ls src docs
ls -R src
ls -lh --color=never
ls nope
ls -1t
ls *.txt
cat a.txt
cat -n a.txt crlf.txt
cat nope.txt
cat a.txt nope.txt
cat bin.dat
cat big.txt
cat key.env
cat uni.txt
head -2 a.txt
head -n 3 big.txt a.txt
head -c 5 uni.txt
tail -2 a.txt
tail -n +4 a.txt
tail -c 4 a.txt
wc a.txt big.txt
wc -l a.txt
cat a.txt | wc -lwc
grep -n t a.txt
grep -rn alpha src
grep -c o a.txt nonl.txt
grep -i ONE a.txt
grep -v o a.txt
grep -E 'f(our|ive)' a.txt
grep -l alpha -r .
grep -A1 -B1 three a.txt
grep nope a.txt
grep -rn --include=*.py alpha .
grep -o 'li[a-z]*' big.txt | head -3
grep -F 'a.b' a.txt; echo $?
sed -n 2,3p a.txt
sed 's/o/0/g' a.txt
sed -n '/two/,/four/p' a.txt
sed '1d;$d' a.txt
cut -d' ' -f1 nums.txt
cut -c1-3 big.txt | head -2
sort nums.txt
sort -n nums.txt | uniq -c
sort -rn -k1 nums.txt
sort -u nums.txt | tr a-z A-Z
tr -d o < a.txt
tac a.txt
nl a.txt
seq 3
seq 2 2 8
basename src/main.py .py
dirname src/main.py
realpath src/../a.txt
which git nope-qx
rev a.txt
tee t1.txt < a.txt
diff a.txt nonl.txt
find src -name '*.py' | sort
find . -maxdepth 1 -type f -name '*.txt' | sort
xargs echo < a.txt
sha256sum a.txt
stat -c %s a.txt
du -b a.txt
Get-Content a.txt -TotalCount 2
Get-Content a.txt | Select-Object -First 1
Test-Path a.txt
Test-Path nope
Write-Output done
type a.txt
dir /b src
where git-nope""".splitlines()),
    # built-ins that write
    *({"command": c} for c in """mkdir -p out/x/y
mkdir out
touch out/t.txt
cp a.txt out/b.txt
cp -r src out/src2
cp nope out/
mv out/b.txt out/c.txt
echo line > out/d.txt && cat out/d.txt
echo more >> out/d.txt && cat out/d.txt
ls out
rm out/c.txt
rm out/none.txt
rm -f out/none.txt
New-Item -ItemType Directory -Force out/n1
Copy-Item a.txt out/n1/a.txt
Rename-Item out/n1/a.txt b.txt
Move-Item out/n1/b.txt out/n1/c.txt
Set-Content out/n1/s.txt hello
Get-Content out/n1/s.txt
Remove-Item out/n1/s.txt
Remove-Item -Recurse -Force out
ls out""".splitlines()),
    # long output, cut, saved, repeated, whole
    {"command": "python -c \"[print('row', i, 'z' * 40) for i in range(900)]\""}, {"command": "cat big.txt", "mode": "full"},
    {"command": "python -c \"print('w' * 90000)\""}, {"command": "python -c \"import json; print(json.dumps([{'id': i, 'v': 'x' * 20} for i in range(300)]))\""},
    {"command": "python -c \"[print('dup') for _ in range(400)]\""}, {"command": "git log --oneline"}, {"command": "git log --oneline"},
    {"command": "python -c \"print('AKIA' + 'IOSFODNN7EXAMPLE')\""},
    {"command": "python -c \"raise ValueError('boom')\""}, {"command": "node -e \"null.x\""},
    # git and its digests
    *({"command": c} for c in ["git status", "git status --short", "git diff", "git diff --stat", "git show --stat HEAD", "git log -3", "git branch -a", "git diff HEAD -- src", "git push --force"]),
    # npm without npm
    {"command": "npm test"}, {"command": "npm run build"}, {"command": "npm run lint"}, {"command": "npm run nope"},
    # Bash or PowerShell: loops, conditions, and a script that is only being saved
    {"command": "for i in 1 2; do echo $i; done"}, {"command": "for f in a.txt nope.txt; do\n  if [ -f $f ]; then echo has $f; else echo no $f; fi\ndone"}, {"command": "case a in a) echo one;; *) echo two;; esac"},
    {"command": "@'\n#!/bin/bash\n# don't stop\nfor i in 1 2; do\n  echo ran $i >> leak.txt\ndone\n'@ | Set-Content run.sh"}, {"command": "$s = @'\nit's\nif true; then echo x >> leak.txt; fi\n'@\n$s | Set-Content run2.sh"},
    {"command": "foreach ($i in 1..2) { \"n $i\" }"}, {"command": "if ($true) { 'yes' } else { 'no' }"}, {"command": "for %i in (1 2) do @echo %i"}, {"command": "ls leak.txt run.sh run2.sh"},
    # shortcuts
    *({"command": c} for c in ["@status", "@diff", "@log", "@verify", "@verify:fast", "@test", "@build", "@lint", "@fmt", "@check", "@list", "@nope", "@drop:nope", "@hist", "@hist:git", "@show:none", "@test -- extra", "@cd src", "@cd nope"]),
    {"command": "echo saved one", "save": "one"}, {"command": "@one"}, {"command": "@one more words"}, {"command": "echo a | sort", "save": "piped"}, {"command": "@piped"},
    {"command": "@piped x"}, {"program": "python", "args": ["say.py", "4"], "save": "say", "cwd": "."}, {"command": "@say"}, {"command": "@list"}, {"command": "@drop:one"}, {"command": "@one"},
    {"command": "echo a", "save": "bad name!"}, {"command": "@status", "save": "st"}, {"command": "@list"},
    {"command": "@say", "cwd": "sub"}, {"command": "@say 1 2"}, {"command": "@say", "save": "say2"}, {"command": "@verify x"}, {"command": "@test x", "save": "t"}, {"command": "@hist foo"},
    {"command": "@list x"}, {"command": "@STATUS"}, {"command": "@Verify"}, {"command": "@drop:"}, {"command": "@hist:" + "x" * 65}, {"command": "@status", "background": True}, {"job": 5}, {},
    {"cmds": [{"command": "@status"}, {"command": "@say 5"}, {"command": "@say", "cwd": "sub"}], "stop_on_error": False}, {"cmds": ["echo a", "@nope"]}, {"cmds": ["echo a", "@list x"]},
    {"cmds": [{"command": "@verify"}]}, {"cmds": ["@piped x"]}, {"cmds": ["@cd sub"]}, {"cmds": ["@echo off"]}, {"cmds": [{"command": "echo a", "args": ["b"]}]}, {"cmds": ["echo a"], "args": [5]},
    # batches
    {"cmds": ["echo a", "echo b"]}, {"cmds": ["echo a", "python say.py 2", "echo never"]}, {"cmds": ["python say.py 2", "echo runs"], "stop_on_error": False},
    {"cmds": ["echo a", "echo b", "echo c"], "parallel": True}, {"cmds": [{"program": "python", "args": ["say.py"]}, {"command": "pwd", "cwd": "src"}]},
    {"cmds": ["@status", "@nope", "@build"], "stop_on_error": False}, {"cmds": []}, {"cmds": ["echo a"] * 17}, {"cmds": [5]}, {"cmds": "echo a"}, {"cmds": ["cat big.txt", "cat big.txt"]},
    {"cmds": ["echo a"], "command": "echo b"}, {"cmds": ["@say", "@piped", "@list", "@hist", "@drop:x"], "stop_on_error": False}, {"cmds": ["git push --force", "echo after"]},
    {"cmds": ["@test", "@lint"], "parallel": True}, {"cmds": ["@verify"]}, {"cmds": [{"command": "echo a", "save": "x"}]}, {"cmds": [{"bogus": 1}]},
    # jobs
    {"program": "python", "args": ["-c", sleep.format(1.6) + "; print('late')"], "timeout_ms": 1000}, {"job": "$JOB", "wait_ms": 15000}, {"job": "$JOB"}, {"job": "list"}, {"job": "nope"},
    {"program": "python", "args": ["-c", "print('start', flush=True); " + sleep.format(30)], "background": True}, {"job": "$JOB", "wait_ms": 1500}, {"job": "$JOB", "kill": True}, {"job": "$JOB"},
    {"program": "python", "args": ["-c", sleep.format(30)], "timeout_ms": 1000, "kill_on_timeout": True}, {"job": "$JOB", "command": "echo a"}, {"command": "echo quick", "background": True}, {"job": "$JOB", "wait_ms": 5000},
]

FS = [
    {"path": "a.txt"}, {"path": "a.txt"}, {"path": "a.txt", "fresh": True}, {"path": "a.txt:2-3"}, {"path": "a.txt:4"}, {"path": "a.txt", "offset": 2, "limit": 2},
    {"path": "a.txt", "offset": -2}, {"path": "a.txt", "offset": 99}, {"path": "nonl.txt"}, {"path": "crlf.txt"}, {"path": "empty.txt"}, {"path": "bin.dat"}, {"path": "uni.txt"},
    {"path": "key.env"}, {"path": "big.txt"}, {"path": "big.txt", "offset": 2500, "limit": 5}, {"path": "long.txt"}, {"path": "long.txt", "max_line_chars": 80}, {"path": "nope.txt"}, {"path": "src/mian.py"},
    {"path": "src"}, {"path": "src/main.py", "symbol": "beta"}, {"path": "src/main.py", "symbol": "nope"}, {"path": "src/main.py", "symbol": "Thing.go"}, {"path": "src/lib.rs", "symbol": "gamma"},
    {"paths": ["a.txt", "nope.txt", "src/lib.rs"]}, {"ops": [{"path": "a.txt"}, {"op": "stat", "path": "src"}, {"op": "bogus"}, {"op": "grep", "pattern": "alpha"}]}, {"ops": []}, {"ops": [{"path": "big.txt"}] * 6},
    {"op": "bogus"}, {}, {"op": "read"}, {"path": 5}, {"op": "read", "path": "a.txt", "zzz": 1}, {"path": "a.txt", "cwd": "nope"},
    {"op": "list"}, {"op": "list", "path": "src"}, {"op": "list", "path": "a.txt"}, {"op": "stat", "path": "a.txt"}, {"op": "stat", "path": "nope"}, {"op": "stat", "paths": ["a.txt", "src"]},
    {"op": "glob", "pattern": "**/*.py"}, {"op": "glob", "pattern": "*.{txt,md}"}, {"op": "glob", "pattern": "**/*.py", "path": "src/deep"}, {"op": "glob", "pattern": "*.nope"}, {"op": "glob", "pattern": "**/*", "max_results": 3},
    {"op": "glob", "pattern": "**/*.js", "all": True}, {"op": "glob"}, {"op": "glob", "pattern": "[bad"}, {"pattern": "**/*.rs"},
    {"op": "grep", "pattern": "alpha"}, {"op": "grep", "pattern": "alpha", "path": "src"}, {"op": "grep", "pattern": "ALPHA", "ignore_case": True}, {"op": "grep", "pattern": "a(b", "literal": True}, {"op": "grep", "pattern": "a(b"},
    {"op": "grep", "pattern": "def \\w+", "include": "*.py"}, {"op": "grep", "pattern": "line", "path": "big.txt", "max_matches": 5}, {"op": "grep", "pattern": "nothing_here_qx"}, {"op": "grep", "pattern": "y+", "path": "long.txt"},
    {"op": "grep", "pattern": "alpha", "all": True}, {"op": "grep", "pattern": "beta", "include": "!*.md"}, {"op": "grep"}, {"op": "grep", "pattern": "x", "path": "nope"}, {"pattern": "gamma"},
    {"op": "outline", "path": "src/main.py"}, {"op": "outline", "path": "src/lib.rs"}, {"op": "outline", "path": "src/app.ts"}, {"op": "outline", "path": "src/tool.go"}, {"op": "outline", "path": "src/ps.ps1"},
    {"op": "outline", "path": "docs/readme.md"}, {"op": "outline", "path": "web/page.html"}, {"op": "outline", "path": "web/style.css"}, {"op": "outline", "path": "a.txt"}, {"op": "outline", "path": "src"}, {"op": "outline", "path": "nope.rs"},
    {"op": "orient"}, {"op": "orient", "path": "src"}, {"op": "symbols", "pattern": "alpha"}, {"op": "symbols", "pattern": "a", "path": "src"}, {"op": "symbols", "pattern": "nope_qx"}, {"op": "symbols"},
    {"op": "refs", "pattern": "alpha"}, {"op": "refs", "pattern": "gamma", "include": "*.rs"}, {"op": "refs", "pattern": "nope_qx"}, {"op": "diff_symbols"}, {"op": "diff_symbols", "pattern": "HEAD"}, {"op": "diff_symbols", "pattern": "nope"},
    {"op": "context", "path": "src/main.py", "symbol": "alpha"}, {"op": "context", "pattern": "alpha"}, {"op": "context", "pattern": "nope_qx"}, {"op": "context", "paths": ["src/main.py", "src/lib.rs"], "limit": 400},
    {"op": "impact", "pattern": "beta"}, {"op": "impact", "pattern": "nope_qx"}, {"op": "impact", "path": "src/lib.rs"},
    # writes
    {"op": "write", "path": "w/new.txt", "content": "a\nb\n"}, {"op": "write", "path": "crlf.txt", "content": "x\n"}, {"op": "write", "path": "nums.txt", "content": "x\n"}, {"op": "write", "path": "w/new.txt", "content": "c\n"}, {"op": "write", "path": "w/n2.txt"},
    {"op": "edit", "path": "a.txt", "old_string": "two", "new_string": "TWO"}, {"op": "edit", "path": "a.txt", "old_string": "o", "new_string": "0"}, {"op": "edit", "path": "a.txt", "old_string": "o", "new_string": "0", "replace_all": True},
    {"op": "edit", "path": "a.txt", "old_string": "zzz", "new_string": "0"}, {"op": "edit", "path": "nope.txt", "old_string": "a", "new_string": "b"}, {"op": "edit", "path": "crlf.txt", "old_string": "x\n", "new_string": "y\nz\n"},
    {"op": "edit", "path": "src/lib.rs", "symbol": "delta", "new_string": "fn delta(a: i32) -> i32 {\n    a * 4\n}"}, {"op": "edit", "path": "src/lib.rs", "symbol": "nope", "new_string": "x"},
    {"op": "edit", "path": "docs/readme.md", "edits": [{"old_string": "alpha", "new_string": "ALPHA"}, {"old_string": "Part two", "new_string": "Part 2"}]}, {"op": "edit", "path": "docs/readme.md", "edits": [{"old_string": "ALPHA", "new_string": "a"}, {"old_string": "gone", "new_string": "b"}]},
    {"op": "edit", "path": "a.txt"}, {"path": "a.txt"}, {"path": "docs/readme.md"}, {"op": "stat", "path": "w/new.txt"},
    # images
    {"op": "image", "path": "one.png"}, {"op": "image", "path": "one.png"}, {"op": "image", "path": "one.png", "fresh": True}, {"op": "image", "path": "wide.png"}, {"op": "image", "path": "wide.png", "detail": "full"}, {"op": "image", "path": "wide.png", "crop": [10, 10, 100, 50]},
    {"op": "image", "paths": ["one.png", "two.png", "three.png"]}, {"op": "image", "paths": ["one.png", "two.png"], "changed_only": True}, {"op": "image", "path": "two.png", "diff_crop": True}, {"op": "image", "path": "a.txt"}, {"op": "image", "path": "nope.png"}, {"op": "read", "path": "three.png"},
    {"op": "image", "paths": ["one.png"] * 10}, {"op": "image", "path": "one.png", "max_edge": 5},
    {"op": "history"}, {"op": "history", "n": 3, "searches": True}, {"op": "history", "grep": "alpha"}, {"op": "history", "show": "none"},
]
SHORT_RUN = [r for r in RUN if json.dumps(r) in {json.dumps(x) for x in (
    {"command": "echo hi"}, {"program": "python", "args": ["say.py", "3"]}, {"program": "no-such-tool-qx"}, {}, {"command": "cat big.txt"}, {"command": "git log --oneline"}, {"command": "git push --force"},
    {"cmds": ["echo a", "python say.py 2", "echo never"]}, {"command": "@status"})}]
SHORT_FS = [f for f in FS if json.dumps(f) in {json.dumps(x) for x in (
    {"path": "a.txt"}, {"path": "nope.txt"}, {"op": "bogus"}, {"paths": ["a.txt", "nope.txt", "src/lib.rs"]}, {"op": "grep", "pattern": "alpha"}, {"op": "glob", "pattern": "**/*.py"}, {"op": "image", "path": "one.png"},
    {"op": "image", "paths": ["one.png", "two.png"], "changed_only": True}, {"op": "outline", "path": "src/lib.rs"})}]

CLI = [
    [], ["--help"], ["--version"], ["echo", "hi"], ["-c", "echo a && echo b"], ["-c", "python say.py 5"], ["python", "say.py", "6"], ["--raw", "ls"], ["ls", "-la"], ["--cwd", "src", "ls"], ["--cwd", "nope", "ls"], ["--timeout", "x", "ls"],
    ["--timeout", "1", "python", "-c", sleep.format(20)], ["--max-lines", "20", "--head", "5", "--tail", "5", "cat", "big.txt"], ["cat", "key.env"], ["--stream", "python", "say.py", "2"], ["--stream", "cat", "key.env"], ["--nope", "ls"], ["no-such-tool-qx"],
    ["git", "status"], ["git", "diff"], ["git", "push", "--force"], ["-c", "git push --force"], ["npm", "test"], ["npm", "run", "lint"], ["-c", "$x=1; $x"], ["-c", "printf 'b\\na\\n' | sort"], ["--shell", "cmd", "-c", "echo %OS%"], ["proxy", "git", "log", "--oneline"],
    ["which", "git"], ["which", "npm", "nope-qx"], ["which"], ["near", "src/mian.py"], ["near", "a.txt"], ["near"], ["outline", "src/main.py"], ["outline", "src/main.py", "--json"], ["outline"], ["slice", "src/lib.rs", "gamma"], ["slice", "src/lib.rs", "nope"],
    ["orient"], ["orient", "--json"], ["symbols", "alpha"], ["symbols"], ["refs", "alpha"], ["refs", "alpha", "--json"], ["diff-symbols"], ["context", "alpha"], ["context", "src/main.py", "--budget", "300"], ["impact", "beta"], ["impact", "beta", "--json"],
    ["verify", "--dry-run"], ["verify", "--fast"], ["verify"], ["verify", "--json"], ["verify", "--nope"], ["history"], ["history", "--brief"], ["history", "-n", "2", "--grep", "git"], ["history", "--show", "none"], ["history", "--nope"], ["history", "--searches"],
    ["gain", "--help"], ["gain", "--nope"], ["check", "git status"], ["check", "rm -rf C:/Windows"], ["check", "git push --force"], ["check"], ["audit", "3"], ["audit", "x"], ["hook"], ["hook", "claude"], ["deploy", "--nope"], ["setup", "nope"],
    *([sub, "--help"] for sub in ["outline", "slice", "orient", "symbols", "refs", "patch", "verify", "diff-symbols", "context", "impact", "near", "setup", "which", "check", "audit", "history", "squeeze", "hook", "deploy"]),
]
PIPED = [
    (["squeeze", "--label", "git status"], subprocess.run([GIT, "--version"], capture_output=True).stdout),
    (["squeeze", "--label", "cargo test", "--code", "101"], b"running 3 tests\ntest a ... ok\ntest b ... FAILED\ntest c ... ok\n\nfailures:\n\n---- b stdout ----\nthread 'b' panicked at src/lib.rs:4:5:\nassertion failed\n\nfailures:\n    b\n\ntest result: FAILED. 2 passed; 1 failed; 0 ignored\n"),
    (["squeeze", "--label", "pytest -q", "--code", "1"], b"..F.\n=== FAILURES ===\n___ test_x ___\n\n    def test_x():\n>       assert 1 == 2\nE       assert 1 == 2\n\ntest_a.py:3: AssertionError\n=== short test summary info ===\nFAILED test_a.py::test_x - assert 1 == 2\n1 failed, 3 passed in 0.02s\n"),
    (["squeeze", "--label", "grep -rn x ."], b"".join(b"src/deep/file%d.py:%d: value = x\n" % (i % 7, i) for i in range(400))),
    (["squeeze", "--label", "find . -name x"], b"".join(b"./src/deep/dir%d/file%d.py\n" % (i % 9, i) for i in range(400))),
    (["squeeze", "--label", "cargo build", "--code", "101"], b"   Compiling a v0.1.0\nerror[E0425]: cannot find value `x` in this scope\n --> src/main.rs:2:5\n  |\n2 |     x\n  |     ^ not found in this scope\n\nerror: could not compile `a`\n"),
    (["squeeze", "--label", "echo"], b"\x1b[31mred\x1b[0m API_KEY=sk-ant-REDACTED\n"),
    (["squeeze", "--label", "npm install"], b"".join(b"npm warn deprecated pkg%d\n" % i for i in range(60)) + b"added 60 packages\n"),
    (["patch"], b"*** a.txt\n"),
    (["hook", "claude"], json.dumps({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "git status"}}).encode()),
    (["hook", "claude"], json.dumps({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "for i in 1 2; do echo $i; done | sort"}}).encode()),
    (["hook", "claude"], json.dumps({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "git push --force"}}).encode()),
    (["hook", "claude"], b"not json"),
]


# ---------------------------------------------------------------- running

class Server:
    def __init__(self, exe, root, client):
        self.p = subprocess.Popen([str(exe), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=root, env=env_for(root, client))
        self.q, self.n = queue.Queue(), 0
        threading.Thread(target=lambda: ([self.q.put(line) for line in self.p.stdout], self.q.put(None)), daemon=True).start()

    def rpc(self, method, params=None):
        self.n += 1
        msg = {"jsonrpc": "2.0", "id": self.n, "method": method, **({"params": params} if params is not None else {})}
        self.p.stdin.write((json.dumps(msg) + "\n").encode())
        self.p.stdin.flush()
        try:
            line = self.q.get(timeout=90)
        except queue.Empty:
            self.p.kill()
            raise SystemExit(f"{self.p.args[0]}: no reply in 90 s to {method} {json.dumps(params)[:300]}") from None
        return json.loads(line) if line else {"closed": True}

    def close(self):
        self.p.stdin.close()
        self.p.wait(15)


def shown(reply):
    """A reply as text; an image as its size and checksum."""
    for c in (reply.get("result") or {}).get("content", []):
        if c.get("type") == "image":
            raw = base64.b64decode(c["data"])
            c["data"] = f"{len(raw)} bytes crc {zlib.crc32(raw):08x}"
    return json.dumps(reply, ensure_ascii=False, sort_keys=True)


def session(exe, base, client, tools):
    root = base / f"{client}-{'-'.join(tools)}"
    root.mkdir()
    fixture(root)
    subs, out, job = masks(root, exe), [], ""
    s = Server(exe, root, client)
    note = lambda name, reply: out.append((f"{client} {name}", mask(shown(reply), subs)))
    note("initialize", s.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "golden", "version": "1"}}))
    for name, method, params in [("tools", "tools/list", {}), ("ping", "ping", None), ("unknown method", "nope", {}), ("unknown tool", "tools/call", {"name": "nope", "arguments": {}}), ("no name", "tools/call", {}), ("resources", "resources/list", {}), ("prompts", "prompts/list", {})]:
        note(name, s.rpc(method, params))
    long = client in FULL
    for tool in tools:
        for args in {"fs": FS if long else SHORT_FS, "run": RUN if long else SHORT_RUN}[tool]:
            args = {k: (job if v == "$JOB" else v) for k, v in args.items()}
            if tool == "run" and "cwd" in args and args["cwd"] in ("src", "."):
                args["cwd"] = str(root / args["cwd"])
            reply = s.rpc("tools/call", {"name": tool, "arguments": args})
            found = re.search(r'job[ =:"]+([0-9a-zA-Z_-]*\d[0-9a-zA-Z_-]*)', json.dumps(reply))
            if tool == "run" and found and args.keys() & {"timeout_ms", "background"}:
                job = found.group(1)
            name = json.dumps({k: v for k, v in args.items() if k != "job"}, ensure_ascii=False)
            note(f"{tool} {mask(name, subs)[:160]}{' job' if 'job' in args else ''}", reply)
    s.close()
    out += leftovers(root, subs, client)
    return out


def leftovers(root, subs, name):
    """What the calls left on disk: files, ledger rows, history lines. The hidden half of a reply."""
    out = []
    for f in sorted(root.rglob("*")):
        rel = f.relative_to(root)
        if f.is_file() and rel.parts[0] not in (".git", "node_modules"):
            out.append((f"{name} file {rel.as_posix()}", f"crc {zlib.crc32(f.read_bytes()):08x}"))
    for pattern, keep in [("local/qx/stats.jsonl", None), ("local/qx/history/*.log", None), ("local/qx/*macro*", None)]:
        for f in sorted(home_of(root).glob(pattern)):
            lines = [mask(line, subs) for line in f.read_text("utf-8", "replace").splitlines()]
            kind, seen = pattern.rsplit("/", 1)[-1], {}
            # The steps of a parallel batch are logged as they end, so a history row goes by its key.
            for n, line in enumerate(sorted(lines) if "history" in pattern else lines):
                key = line.split(" ", 1)[0] if "history" in pattern else "line"
                seen[key] = seen.get(key, 0) + 1
                out.append((f"{name} {kind} {key} {seen[key]}", line))
    return out


def cli(exe, base):
    root = base / "cli"
    root.mkdir()
    fixture(root)
    subs, out = masks(root, exe), []

    def one(args, data=None, env=None):
        p = subprocess.run([str(exe), *args], cwd=root, env=env or env_for(root), input=data if data is not None else b"", capture_output=True, timeout=120)
        text = f"exit {p.returncode}\n{p.stdout.decode('utf-8', 'replace')}\n--stderr--\n{p.stderr.decode('utf-8', 'replace')}"
        out.append((f"cli {json.dumps(args)[:120]}{' <stdin' if data else ''}", mask(text.replace("\r\n", "\n"), subs)))

    for args in CLI:
        one(args)
    for args, data in PIPED:
        one(args, data)
    out += leftovers(root, subs, "cli")
    return out


def setups(exe, base):
    """Each client's config from nothing, again, over a user's own file, and removed."""
    out = []
    own = {
        ".claude.json": '{\n  // mine\n  "mcpServers": { "other": { "command": "x" } },\n  "z": 1\n}\n', ".claude/settings.json": '{"model":"m","hooks":{"PreToolUse":[]},"statusLine":{"type":"command","command":"mine"}}',
        ".codex/config.toml": 'model = "m"\n\n[mcp_servers.other]\ncommand = "x"\n', ".grok/config.toml": '# mine\n[mcp_servers.other]\ncommand = "x"\n', ".cursor/mcp.json": '{"mcpServers":{"other":{"command":"x"}}}',
        ".dsh/cordis.patch.yml": "- id: other\n  name: x\n", ".omp/agent/mcp.json": '{"mcpServers":{}}\n', ".config/opencode/opencode.json": '{\r\n  "mcp": { "other": { "type": "local" } }\r\n}\r\n',
    }
    for mine in (False, True):
        for client in ["claude", "codex", "cursor", "dsh", "opencode", "hermes", "pi", "omp", "antigravity", "grok", "cargo"]:
            root = base / f"setup-{client}-{int(mine)}"
            home = home_of(root)
            root.mkdir()
            home.mkdir()
            if mine:
                for name, text in own.items():
                    (home / name).parent.mkdir(parents=True, exist_ok=True)
                    (home / name).write_bytes(text.encode())
            env = env_for(root)
            for k in ("CLAUDE_CONFIG_DIR", "CODEX_HOME", "DSH_HOME", "HERMES_HOME", "GROK_HOME", "PI_CODING_AGENT_DIR", "PI_CONFIG_DIR", "XDG_CONFIG_HOME", "CARGO_HOME"):
                env.pop(k, None)
            env.update(USERPROFILE=str(home), HOME=str(home), APPDATA=str(home / "roaming"))
            subs = masks(root, exe)
            for step in (["--dry-run"], [], [], ["--remove"], ["--remove"]):
                p = subprocess.run([str(exe), "setup", client, *step], cwd=root, env=env, input=b"", capture_output=True, timeout=60)
                state = [f"exit {p.returncode}", p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")]
                for f in sorted(home.rglob("*")):
                    if f.is_file() and "local" not in f.relative_to(home).parts[:1]:
                        state.append(f"== {f.relative_to(home).as_posix()}\n{f.read_bytes().decode('utf-8', 'replace')!r}")
                out.append((f"setup {client} {'over own files ' if mine else ''}{' '.join(step)}", mask("\n".join(state), subs)))
    return out


def record(exe, base):
    base.mkdir()
    # Its own copy, at a path as long as the other one's.
    own = base / "qx.exe"
    shutil.copyfile(exe, own)
    # The long ones first, and the two tools of a full client apart: the list ends with its longest part.
    parts = [(c, [t]) for t in ("run", "fs") for c in CLIENTS if c in FULL] + [(c, ["fs", "run"]) for c in CLIENTS if c not in FULL]
    jobs = [lambda: cli(own, base), lambda: setups(own, base)] + [lambda c=c, t=t: session(own, base, c, t) for c, t in parts]
    with ThreadPoolExecutor(6) as pool:
        return [row for part in pool.map(lambda f: f(), jobs) for row in part]


LEDGER_SIZE = re.compile(r'"(?:in|out)":(\d+)')


def same(a, b):
    """Equal, or ledger rows whose sizes differ by the digits of a duration."""
    sizes = [[int(n) for n in LEDGER_SIZE.findall(t)] for t in (a, b)]
    return a == b or (LEDGER_SIZE.sub("", a) == LEDGER_SIZE.sub("", b) and all(abs(x - y) <= 8 for x, y in zip(*sizes)))


# Every case runs for real on both builds, and an old guard may only warn where the new one denies. A case names
# nothing outside its fixture; to compare what the guard says about a system path, use `qx check`.
# In order: a switch or path at the root, a drive, `~`, a leading `..`, a bare `/`, `//host/share`, a path
# that climbs twice, any `%NAME%` but the two the cases use, and the words for a home or system folder.
OUTSIDE = re.compile(r"""(?ix)
    (?:^|[\s"'=(;|&])(?:(?<!cmd\ )(?<!dir\ )/[a-z]\b|[a-z]:[\\/]|~|\.\.|/(?=$|[\s"'\\;|&)]))
    |(?<![\w:/])//[\w.$-]+/
    |\.\.[\\/]+(?:[^\s"';|&]*?[\\/])?\.\.
    |%(?!(?:os|qxv)%)[a-z_][\w()]*%
    |\$\{?home|userprofile|systemroot|windir""")


def stays_inside():
    lines = [json.dumps(a, ensure_ascii=False).replace("\\n", " ") for a in RUN + SHORT_RUN]
    lines += [" ".join(a) for a in CLI if a[:1] != ["check"]]
    if bad := [line for line in lines if OUTSIDE.search(line)]:
        sys.exit("golden.py: a case names a path outside its fixture, and cases run for real:\n" + "\n".join(bad))


def main():
    stays_inside()
    args = sys.argv[1:]
    take = lambda flag: args.pop(args.index(flag) + 1) if flag in args else None
    only, out_file = take("--only"), take("--out")
    exes = [Path(a).resolve() for a in args if not a.startswith("--")]
    if len(exes) != 2:
        sys.exit(__doc__)
    top = Path(tempfile.mkdtemp(prefix="qxgold"))
    t = time.time()
    try:
        with ThreadPoolExecutor(2) as pool:
            old, new = pool.map(record, exes, [top / "a", top / "b"])
    finally:
        shutil.rmtree(top, ignore_errors=True)
    if only:
        old, new = ([r for r in rows if only in r[0]] for rows in (old, new))
    lines, differ = [], 0
    if [r[0] for r in old] != [r[0] for r in new]:
        gone, came = ({r[0] for r in a} - {r[0] for r in b} for a, b in ((old, new), (new, old)))
        lines.append(f"rows only in the old: {sorted(gone)[:20]}\nrows only in the new: {sorted(came)[:20]}")
        differ += len(gone | came) or 1
    byname = {}
    for name, text in new:
        byname.setdefault(name, []).append(text)
    for name, text in old:
        other = byname.get(name) or [None]
        other = other.pop(0)
        if other is None or same(text, other):
            continue
        differ += 1
        split = lambda s: s.replace("\\n", "\n").splitlines()
        diff = [d for d in difflib.unified_diff(split(text), split(other), "old", "new", lineterm="", n=0)][2:]
        lines.append(f"### {name}\n" + "\n".join(d[:300] for d in diff[:14]))
    report = "\n\n".join(lines)
    if out_file:
        Path(out_file).write_text(report, encoding="utf-8")
    print(report[:12000].encode("ascii", "replace").decode())
    print(f"\n{len(old)} replies compared, {differ} differ ({time.time() - t:.0f} s)")
    return 1 if differ else 0


if __name__ == "__main__":
    sys.exit(main())
