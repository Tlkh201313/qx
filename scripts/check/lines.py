"""lines.py <base exe> <hook exe> <use exe>: do the faster ways answer as before? Harmless lines in a folder this script makes.
1 a value put in its place against Git Bash; 2 what the hook writes for a line, and the exit code and output it then has in Git Bash; 3 a mask; 4 a hook asked while others work;
5 a line the server answers itself against Git Bash."""
import json, os, shutil, statistics, subprocess, sys, tempfile, threading, time
from pathlib import Path
BASE, HOOK, USE = (str(Path(a).resolve()) for a in sys.argv[1:4]); D = Path(tempfile.mkdtemp(prefix="qxlin_")).resolve()
BASH = next(p for p in (Path(shutil.which("git")).resolve().parents[1] / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file())
ENV = dict(os.environ, QX_STATS="off", QX_HISTORY="off", QX_FRESH="1", QX_RUN_MEMORY="off", QX_CLIENT="bench")
for i in range(20): (D / f"d{i % 4}").mkdir(exist_ok=True); (D / f"d{i % 4}/f{i}.txt").write_text(f"file {i}\n" * 5)
(D / "list.txt").write_text("b\na\nc\n"); (D / "crlf.txt").write_bytes(b"one\r\ntwo\r\n"); (D / "tab.txt").write_text("x \n\ty\n\n\n\nz\n"); (D / "long.txt").write_text("".join(f"row {i}\n" for i in range(900))); (D / "same.txt").write_text("k\n" * 60)
(D / "src").mkdir(); (D / "src/a.rs").write_text("fn main() {}\nfn b() {}\n")
git = lambda *a: subprocess.run(["git", "-c", "user.name=x", "-c", "user.email=x@example.invalid", "-c", "core.autocrlf=false", *a], cwd=D, check=True, capture_output=True)
git("init", "-q"); git("add", "."); git("commit", "-qm", "one"); (D / "list.txt").write_text("b\na\nc\nd\n"); git("commit", "-qam", "two")
class Mcp:
    def __init__(s, exe, client="bench"):
        s.p = subprocess.Popen([exe, "mcp"], cwd=D, env=dict(ENV, QX_CLIENT=client), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); s.n = 0; s.got = {}; s.cv = threading.Condition()
        threading.Thread(target=s.read, daemon=True).start(); s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": client, "version": "0"}})
    def read(s):
        for l in s.p.stdout:
            r = json.loads(l)
            with s.cv: s.got[r.get("id")] = r; s.cv.notify_all()
    def send(s, method, params):
        with s.cv: s.n += 1; i = s.n; s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params}).encode() + b"\n"); s.p.stdin.flush(); return i
    def wait(s, i):
        with s.cv: s.cv.wait_for(lambda: i in s.got, 60); return s.got.pop(i)["result"]
    def ask(s, *a): return s.wait(s.send(*a))
    def run(s, line): return s.ask("tools/call", {"name": "run", "arguments": {"command": line, "cwd": str(D), "mode": "full", "shell": "bash" if FORCE else "auto"}})
FORCE = False
clean = lambda t: t.replace("\r", "").strip()
def bash(line, env=ENV): r = subprocess.run([str(BASH), "-c", line], cwd=D, env=env, capture_output=True, stdin=subprocess.DEVNULL, timeout=60); return r.returncode, clean(r.stdout.decode("utf-8", "replace")), clean(r.stderr.decode("utf-8", "replace"))
VALUES = ["X=1; echo $X", "N=2; echo hi $N>/dev/null", "N=2; echo hi $N>out.txt; cat out.txt", "N=1; echo hi $N>&2", "N=2; ls nosuch $N>/dev/null", "N=1; cat list.txt $N>/dev/null", "N=3; echo {1..$N}", "A=1; echo {$A..3}", "X=a; echo $X{b,c}",
    "P=/tmp; echo ~$P", "V=LANG; $V=C echo hi", "W=time; $W echo hi", "W=if; $W true", "W=cd; $W d0; cat f0.txt | head -1", "W=echo; $W hi", "X=a; echo \"$X\"'$X'$X", "X=-n; echo $X hi", "X=-e; echo $X 'a\\tb'", "X=.; ls $X/d0 | head -2", "X=d0; ls $X/*.txt | wc -l",
    "X=d0/f0.txt; wc -l < $X", "X=5; echo $((X+1))", "X=5; echo $(($X+1))", "X=a; echo ${X}_b $X_b", "X=a; (X=b; echo $X); echo $X", "X=1; true && echo $X || echo no", "cd nosuch; X=1; echo $X", "X=a:b; echo $X", "X=HEAD; git log --oneline -1 $X", "X=f0; ls d0/$X.txt",
    "X=2; head -$X d0/f0.txt", "X=2; head -n$X d0/f0.txt", "X=a; Y=$X; Z=$Y; echo $Z", "X=-r; sort $X list.txt", "X=3; exit $X", "X=a\necho $X", "X=a; echo \"it's $X\"", "X=a; echo 'say \"$X\"' \"$X\"", "X=d0;ls $X|head -1", "X=if; echo $X", "export X=a; echo $X",
    "X=/c/Windows; ls -d $X", "X=/usr/bin; ls -d $X", "X=/tmp; cd $X && pwd", "X=/c/Windows; echo $X", "X=a; echo $X$X\"$X\"", "X=d0; for f in $X/f0.txt; do wc -l $f; done", "X=a; echo $X; echo ${X:-b}", "X=src; grep -rn fn $X | wc -l", "X=fn; grep -c $X src/a.rs", "X=a.rs; cat src/$X | wc -l",
    "X=1; Y=2; echo $X$Y ${Y}$X", "X=C:/Windows; ls -d $X", "X=a; echo \"\\$X $X\"", "X=0; [ $X -eq 0 ] && echo zero", "X=a; test $X = a && echo same", "X=a; python -c \"print('$X')\"", "X=a; python -c 'import os; print(os.environ.get(\"X\"))'", "X=a; bash -c 'echo $X end'", "X=a; bash -c \"echo $X end\""]
print("## 1. a value put in its place: bash, then where base or new differ from it")
b, u = Mcp(BASE), Mcp(USE); wrong = {"base": 0, "new": 0}
for l in VALUES:
    (D / "out.txt").unlink(missing_ok=True); code, out, err = bash(l); want = (code, clean(out + "\n" + err)); say = []
    for n, s in (("base", b), ("new", u)):
        (D / "out.txt").unlink(missing_ok=True); r = s.run(l); st = r.get("structuredContent") or {}; text = clean("".join(c.get("text", "") for c in r["content"]))
        got = (st.get("exit_code"), clean((st.get("stdout") or "") + "\n" + (st.get("stderr") or "")) if "stdout" in st else text)
        same = got[0] == want[0] and sorted(got[1].split()) == sorted(want[1].split()); wrong[n] += not same
        say.append(f"{n} {'same' if same else 'DIFFERS ' + repr(got)[:170]} [{st.get('source')}]")
    print(f"{'  ' if all('same' in s for s in say) else '! '}{l!r}: bash {str(want)[:110]} | " + " | ".join(say))
print("lines that differ from Git Bash:", wrong, "of", len(VALUES))
print("\n## 2. what the hook writes, and what the line then does in Git Bash (exit code, words out)")
P = dict(ENV, PATH=str(Path(HOOK).parent) + os.pathsep + ENV["PATH"], USERPROFILE=str(D / "home"), CLAUDE_CONFIG_DIR=str(D / "home/.claude")); (D / "home/.claude").mkdir(parents=True); (D / "home/.claude/settings.json").write_text("{}")
def hook(line, rule):
    e = {"tool_name": "Bash", "tool_input": {"command": line}, "cwd": str(D), "permission_mode": "bypassPermissions"}
    r = subprocess.run([HOOK, "hook", "claude"], input=json.dumps(e).encode(), env=dict(P, **({"QX_HOOK_RULE": "pay"} if rule else {})), cwd=D, capture_output=True).stdout
    return json.loads(r)["hookSpecificOutput"]["updatedInput"]["command"] if r.strip() else line
for l in ["grep -rn nosuch_ src", "! grep -rn nosuch_ src", "! grep -rn main src", "cd src && ! grep -rn nosuch_ .", "time grep -rn nosuch_ src", "if grep -rn nosuch_ src; then echo y; fi", "grep -rn nosuch_ src || echo none", "grep -rn nosuch_ src; echo $?", "set -e; grep -rn nosuch_ src", "git diff --quiet HEAD~1", "! git diff --quiet HEAD~1",
          "git diff --exit-code HEAD~1", "git grep nosuch_", "grep -rn main src", "grep -rn main nosuchdir", "grep -c nosuch_ src/a.rs", "cat list.txt", "ls -la src", "python -c 'print(1)'"]:
    o = bash(l, P); print(f"{l!r}: as written {o[0]}")
    for rule in (False, True):
        w = hook(l, rule); r = bash(w, P); print(f"   {'pay  ' if rule else 'today'} {w!r}: {r[0]}{'' if r[0] == o[0] else '   <- other exit code'}")
print("\n## 3. a made-up key in a file: does the model see it?")
key = "sk-proj-" + "Zq7Lm2Xv9Rt4" * 4; (D / "notes.env").write_text(f"OPENAI_API_KEY={key}\nNAME=x\n")
for l in ["cat notes.env", "head -1 notes.env", "grep -n KEY notes.env", "sed -n 1p notes.env", "grep -rn OPENAI ."]:
    print(f"{l!r}: " + ", ".join(f"{n} {'SHOWN' if key in bash(w, P)[1] else 'masked'}" for n, w in (("plain", l), ("today", hook(l, False)), ("pay", hook(l, True)))))
print("\n## 4. the hook asked over MCP, idle and while calls run")
s = Mcp(HOOK, "claude-code"); ev = {"name": "hook", "arguments": {"tool_name": "Bash", "tool_input": json.dumps({"command": "ls -la src"}), "cwd": str(D), "permission_mode": "bypassPermissions"}}
def ask(n=40):
    v = []
    for _ in range(n): t = time.perf_counter(); r = s.ask("tools/call", ev); v.append((time.perf_counter() - t) * 1e3)
    return f"median {statistics.median(v):.2f} max {max(v):.1f} ms, says {r['content'][0]['text'][:60]}"
print("idle:", ask())
for busy in (1, 8, 20):
    ids = [s.send("tools/call", {"name": "run", "arguments": {"program": "python", "args": ["-c", f"import time; time.sleep(4); print({i})"], "cwd": str(D)}}) for i in range(busy)]
    time.sleep(.5); print(f"{busy} calls running or queued:", ask()); [s.wait(i) for i in ids]
print("\n## 5. a line the server answers itself (the mod), against Git Bash")
diff = n = 0
for l in ["pwd", "echo hi", "echo a  b", "cat list.txt", "cat crlf.txt", "cat tab.txt", "cat long.txt", "cat same.txt", "cat nosuch.txt", "cat list.txt nosuch.txt", "head -3 long.txt", "tail -n 2 long.txt", "wc -l long.txt", "wc long.txt", "ls", "ls src", "ls -la src", "ls nosuch", "grep -n fn src/a.rs", "grep -c nosuch_ src/a.rs", "grep -rn fn src",
          "sort list.txt", "sort -r list.txt | head -1", "uniq -c same.txt", "cut -c1-2 list.txt", "cat list.txt | tr a-z A-Z", "basename src/a.rs", "dirname src/a.rs", "cat list.txt; echo end", "ls nosuch; echo end", "cat notes.env", "grep fn nosuch src/a.rs", "echo hi | grep nosuch_ | wc -l"]:
    a = dict(ev["arguments"], tool_input={"command": l}, answer=True); t = json.loads(s.ask("tools/call", {"name": "hook", "arguments": a})["content"][0]["text"])
    if "ran" not in t: print(f"   {l!r}: not answered"); continue
    n += 1; c, o, e = bash(l); want = clean(o + "\n" + e); got = clean(t["ran"])
    if got != want: diff += 1; print(f" ! {l!r}: bash {c} {want[:90]!r} | server {got[:120]!r}")
print(f"{diff} of {n} answers are not the text Git Bash gives")
for x in (b, u, s): x.p.stdin.close(); x.p.wait(10)
shutil.rmtree(D, ignore_errors=True)
