"""client_race.py <seconds> <folder>: the thin client in front of a waiting qx against qx.exe itself (prototype, branch qx/speed-client).
The folder holds qx.exe (this tree), qx-full.exe (its copy), v1.exe, park.exe / loop.exe / cold.exe (thin client, one tag each) and tiny.exe.
First the answers must be the same, then the ways alternate, with a pause before each start: an agent does not start commands back to back,
and a waiting qx that was used up needs a moment to be replaced. A second table does without the pause."""
import json, os, random, shutil, signal, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT = float(sys.argv[1]); X = Path(sys.argv[2]).resolve()
D = Path(tempfile.mkdtemp(prefix="qxthin_")); (D / "sub dir").mkdir()
(D / "f.txt").write_text("".join(f"line {i} {'needle' if i % 50 == 0 else 'hay'}\n" for i in range(2000)))
BASE = dict(os.environ, QX_CLIENT="bench", QX_FRESH="1", LOCALAPPDATA=str(D / "local"))
OFF = dict(BASE, QX_STATS="off", QX_HISTORY="off"); LEAN = dict(BASE, QX_PROTO_LEAN="1")
for a in (["init", "-q"], ["add", "f.txt"]): subprocess.run(["git", *a], cwd=D, check=True, capture_output=True)
GIT = Path(shutil.which("git")).resolve().parents[1]
BASH = next(p for p in (GIT / "bin/bash.exe", GIT.parent / "bin/bash.exe", Path(r"C:\Program Files\Git\bin\bash.exe")) if p.is_file())
qx, full, v1, park, loop, cold, tiny, lean = (str(X / f"{n}.exe") for n in ("qx", "qx-full", "v1", "park", "loop", "cold", "tiny", "lean"))

def wait_for(tag, n, how):
    for _ in range(n): subprocess.Popen([full, "_park", tag, how, "45"], creationflags=8, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, close_fds=True)
def out(argv, **k):
    r = subprocess.run(argv, capture_output=True, **{"cwd": D, "env": BASE, "stdin": subprocess.DEVNULL, **k}); return r.returncode, r.stdout, r.stderr

def same_answers():
    PY = "import sys,os;d=sys.stdin.read();print(len(d),os.getcwd(),os.environ.get('MARK'),sys.argv[1:]);sys.stderr.write('E');sys.exit(7)"
    cases = [(["echo", "hi"], {}), (["-c", "cat f.txt | grep needle | wc -l"], {}), (["ls"], {"cwd": D / "sub dir"}), (["pwd"], {"cwd": D / "sub dir"}),
             (["python", "-c", PY, "a b", 'q"q', "back\\", ""], {"env": dict(BASE, MARK="here")}), (["grep", "x"], {"stdin": None, "input": b"axb\ncd\n"}),
             (["python", "-c", PY], {"stdin": None, "input": b"z" * 300_000}), (["--raw", "python", "-c", "print('y'*5_000_000)"], {}),
             (["cat", "nothing.txt"], {}), (["no-such-program-here"], {}), (["check", "git push --force"], {}), (["git", "status", "--short"], {}),
             (["--timeout", "1", "python", "-c", "import time;time.sleep(20)"], {}), (["--stream", "python", "-c", PY], {}), (["--version"], {})]
    for tag, exe in ("park", park), ("cold", cold), ("loop", loop):
        bad = 0
        for argv, k in cases:
            k = {a: b for a, b in k.items() if b is not None}
            if "input" in k: k["stdin"] = None; k = {a: b for a, b in k.items() if a != "stdin"}
            def go(e):
                kw = {"cwd": D, "env": BASE, **k}
                if "input" not in kw: kw["stdin"] = subprocess.DEVNULL
                r = subprocess.run([e, *argv], capture_output=True, timeout=60, **kw); return r.returncode, r.stdout, r.stderr
            a, b = go(qx), go(exe); time.sleep(.15)
            if a != b: bad += 1; print(f"DIFFERENT {tag} {argv}: {str(a)[:300]} / {str(b)[:300]}")
        print(f"{tag}: {len(cases) - bad} of {len(cases)} answers the same")
    # a killed client takes its command with it
    for name, exe in ("qx.exe", qx), ("park", park):
        mark = D / f"alive-{name}"
        p = subprocess.Popen([exe, "python", "-c", f"import time,pathlib\nfor i in range(100): pathlib.Path(r'{mark}').write_text(str(i)); time.sleep(.05)"], cwd=D, env=BASE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL)
        t = time.time()
        while not mark.exists() and time.time() - t < 10: time.sleep(.02)
        time.sleep(.3); p.kill(); time.sleep(.5); a = mark.read_text(); time.sleep(.5)
        print(f"{name} killed: its command {'ended' if mark.read_text() == a else 'IS STILL RUNNING'}")
    # Ctrl+Break reaches the client alone; the command must end with it
    for name, exe in ("qx.exe", qx), ("park", park):
        mark = D / f"broken-{name}"
        p = subprocess.Popen([exe, "python", "-c", f"import time,pathlib\nfor i in range(100): pathlib.Path(r'{mark}').write_text(str(i)); time.sleep(.05)"], cwd=D, env=BASE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL, creationflags=0x200)
        t = time.time()
        while not mark.exists() and time.time() - t < 10: time.sleep(.02)
        time.sleep(.3); p.send_signal(signal.CTRL_BREAK_EVENT); code = p.wait(10); time.sleep(.5); a = mark.read_text(); time.sleep(.5)
        print(f"{name} Ctrl+Break: exit {code & 0xffffffff:#x}, its command {'ended' if mark.read_text() == a else 'IS STILL RUNNING'}")
    # a waiting qx that hangs
    wait_for("hung", 1, "stall"); time.sleep(1); t = time.perf_counter(); got = out([str(X / "hung.exe"), "echo", "hi"]); print(f"server hangs: {got} after {(time.perf_counter() - t) * 1e3:.0f} ms")
    # a client with fewer rights is not served by a waiting qx with more
    low = D / "low.exe"; shutil.copy(park, low); shutil.copy(full, D / "qx-full.exe"); subprocess.run(["icacls", str(low), "/setintegritylevel", "low"], check=True, capture_output=True)
    code = "import subprocess;print([l.split('Label')[1].split('Level')[0].strip()+' level' for l in subprocess.run(['whoami','/groups'],capture_output=True,text=True).stdout.splitlines() if 'Mandatory Label' in l],__import__('os').getppid())"
    print("low integrity client:", out([str(low), "python", "-c", code]), "/ normal client:", out([park, "python", "-c", code]))
    print(subprocess.run(["tasklist", "/FI", "IMAGENAME eq qx-full.exe"], capture_output=True, text=True).stdout)

def ways(line, tail):
    return {"tiny": ([tiny], BASE), "v1": ([v1, *tail], BASE), "qx": ([qx, *tail], BASE), "qx, no logs": ([qx, *tail], OFF), "qx, row only": ([qx, *tail], LEAN), "lean qx, row only": ([lean, *tail], LEAN), "lean qx, no logs": ([lean, *tail], OFF),
            "client + parked": ([park, *tail], BASE), "client + parked, no logs": ([park, *tail], OFF), "client + server": ([loop, *tail], BASE), "client, none waiting": ([cold, *tail], BASE),
            "bash -c qx": ([str(BASH), "-c", f"'{qx}' {line}"], BASE), "bash -c lean qx": ([str(BASH), "-c", f"'{lean}' {line}"], LEAN), "bash -c client + parked": ([str(BASH), "-c", f"'{park}' {line}"], BASE)}
CMDS = {"echo hi": ["echo", "hi"], '-c "cat f.txt | grep needle | wc -l"': ["-c", "cat f.txt | grep needle | wc -l"], "git status --short": ["git", "status", "--short"]}
def once(argv, env):
    t = time.perf_counter(); r = subprocess.run(argv, cwd=D, env=env, capture_output=True, stdin=subprocess.DEVNULL); ms = (time.perf_counter() - t) * 1e3
    if r.returncode: raise SystemExit(f"{argv}: exit {r.returncode} {r.stderr[:300]}")
    return ms
def race(seconds, pause, title):
    got = {}; rounds = 0; end = time.time() + seconds
    while time.time() < end or rounds < 5:
        for c, tail in CMDS.items():
            w = list(ways(c, tail).items()); random.Random(rounds).shuffle(w)
            for n, (argv, env) in w: time.sleep(pause); got.setdefault((c, n), []).append(once(argv, env))
        rounds += 1
    names = list(ways("", []))
    print(f"\n{title}: {rounds} rounds, p10 / median ms\n| command | " + " | ".join(names) + " |\n|" + "---|" * (len(names) + 1))
    for c in CMDS: print(f"| `{c.replace('|', chr(92) + '|')}` | " + " | ".join(f"{statistics.quantiles(got[c, n], n=10)[0]:.1f} / {statistics.median(got[c, n]):.1f}" for n in names) + " |")

def fresh(n):
    """Every start the first one of that file, as on a PC whose scanner keeps no verdict: a new copy with other bytes at its end."""
    exes = {"tiny": [tiny], "client + parked": [park, "echo", "hi"], "v1 echo hi": [v1, "echo", "hi"], "qx echo hi": [qx, "echo", "hi"], "git.exe --version": [str(GIT / "mingw64/bin/git.exe"), "--version"]}
    exes = {k: v for k, v in exes.items() if Path(v[0]).is_file()}; got = {k: [] for k in exes}
    for i in range(n):
        for k, (exe, *tail) in (list(exes.items()) if i % 2 else list(exes.items())[::-1]):
            f = Path(exe).with_name(f"fresh{i}-{Path(exe).name}") if k == "git.exe --version" else X / f"fresh{i}-{Path(exe).name}"
            f.write_bytes(Path(exe).read_bytes() + os.urandom(16)); time.sleep(.4); got[k].append(once([str(f), *tail], OFF)); f.unlink(missing_ok=True)
    print(f"\nnever started before: {n} files each, p10 / median ms\n" + "\n".join(f"| {k} | {os.path.getsize(exes[k][0]) / 1e6:.2f} MB | {statistics.quantiles(v, n=10)[0]:.1f} / {statistics.median(v):.1f} |" for k, v in got.items()))

wait_for("park", 3, "once"); wait_for("loop", 1, "loop"); time.sleep(1.5)
if "--answers" in sys.argv: same_answers()
if LIMIT:
    race(LIMIT * .7, .05, "a pause of 50 ms before each"); race(LIMIT * .15, 0, "back to back"); fresh(20)
