"""start.py <spaced rounds> <base exe> <new exe>: the start claims, asked another way.
1 spaced starts (a call every half second, as an agent makes them, not a tight loop); 2 many at once on one log; 3 old and new in turn on one log;
4 a DLL that is no DLL beside the exe; 5 a reader that goes away."""
import json, os, re, shutil, statistics, subprocess, sys, tempfile, threading, time
from pathlib import Path
ROUNDS = int(sys.argv[1]); D = Path(tempfile.mkdtemp(prefix="qxchk_")).resolve(); X = {}
for n, e in zip(("base", "new"), sys.argv[2:4]): (D / n).mkdir(); X[n] = str(shutil.copy2(e, D / n / "qx.exe"))
R = D / "repo"; R.mkdir(); (R / "f.txt").write_text("x\n")
for a in (["init", "-q"], ["add", "."], ["-c", "user.name=b", "-c", "user.email=b@example.invalid", "commit", "-qm", "one"]): subprocess.run(["git", *a], cwd=R, check=True)
def env(home): h = D / home; h.mkdir(exist_ok=True); return dict(os.environ, LOCALAPPDATA=str(h), QX_CLIENT="bench", QX_FRESH="1")
def one(exe, args, e):
    t = time.perf_counter(); r = subprocess.run([exe, *args], cwd=R, env=e, capture_output=True, stdin=subprocess.DEVNULL); return (time.perf_counter() - t) * 1e3, r
def rows(home, word):
    s = (D / home / "qx/stats.jsonl"); h = list((D / home / "qx/history").glob("*.log"))
    good = [json.loads(l) for l in s.read_text(encoding="utf-8").splitlines()] if s.exists() else []
    return len(good), sum(sum(word in l for l in f.read_text(encoding="utf-8", errors="replace").splitlines()) for f in h)
def gain(exe, home): return re.sub(r"\s+", " ", subprocess.run([exe, "gain", "--all"], cwd=R, env=env(home), capture_output=True, text=True, encoding="utf-8").stdout)[:150]
q = lambda v, p: sorted(v)[int(len(v) * p)]
print("| spaced, ms | base median (p10, p90) | new median (p10, p90) |\n|---|---|---|")
for args in (["echo", "hi"], ["--version"], ["git", "status", "--short"]):
    got = {n: [] for n in X}
    for n in X: one(X[n], args, env("sp_" + n))
    for k in range(ROUNDS):
        for n in (list(X) if k % 2 else list(X)[::-1]): time.sleep(.5); got[n].append(one(X[n], args, env("sp_" + n))[0])
    print(f"| {' '.join(args)} | " + " | ".join(f"{statistics.median(v):.1f} ({q(v, .1):.1f}, {q(v, .9):.1f})" for v in got.values()) + " |", flush=True)
print("\nmany at once: 8 threads, 50 commands each, one log")
for n in X:
    ms = []; bad = []; e = env("many_" + n)
    def work(t):
        for i in range(50):
            m, r = one(X[n], ["echo", f"many{t}x{i}"], e); ms.append(m)
            if r.returncode or f"many{t}x{i}" not in r.stdout.decode(): bad.append(r.stderr[:80])
    t0 = time.perf_counter(); th = [threading.Thread(target=work, args=(t,)) for t in range(8)]; [t.start() for t in th]; [t.join() for t in th]
    print(f"  {n}: {time.perf_counter() - t0:.2f} s, median {statistics.median(ms):.1f} p90 {q(ms, .9):.1f} max {max(ms):.0f} ms, bad {len(bad)}, ledger rows and history lines {rows('many_' + n, 'many')} of 400; gain: {gain(X[n], 'many_' + n)}", flush=True)
print("\nold and new in turn on one log, 60 each")
e = env("mixed"); got = {n: [] for n in X}
for i in range(60):
    for n in X: got[n].append(one(X[n], ["echo", f"mixed{n}{i}"], e)[0])
print(f"  medians {({n: round(statistics.median(v), 1) for n, v in got.items()})} ms; rows {rows('mixed', 'mixed')} of 120; gain by new: {gain(X['new'], 'mixed')} | by base: {gain(X['base'], 'mixed')}")
print("\na file that is no DLL beside the exe: exit codes")
for dll in ("bcryptprimitives.dll", "bcrypt.dll", "advapi32.dll", "version.dll", "api-ms-win-core-registry-l1-1-0.dll"):
    for n in X:
        f = Path(X[n]).parent / dll; f.write_text("not a dll"); out = []
        for a in (["--version"], ["echo", "hi"], ["check", "git status"], ["which", "git"], ["ls", "-la"], ["gain", "--all"], ["git", "status"]):
            r = one(X[n], a, env("dll"))[1]; out.append(f"{a[0]}={r.returncode & 0xffffffff:#x}")
        f.unlink(); print(f"  {dll} {n}: {' '.join(out)}")
print("\na reader that goes away before the reply, 40 each: ledger rows")
for n in X:
    e = env("gone_" + n)
    for i in range(40):
        p = subprocess.Popen([X[n], "echo", f"gone{i}"], cwd=R, env=e, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); p.stdout.close(); p.wait(20)
    print(f"  {n}: {rows('gone_' + n, 'gone')}")
shutil.rmtree(D, ignore_errors=True)
