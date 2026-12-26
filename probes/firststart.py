"""The first 30 seconds of a qx server in a home folder nobody has used: how long `echo hi` takes, how many cores are busy, and which programs
use them. One mode after the other, each with a new home; `none` has no server at all. With `ps` it times PowerShell calls instead.
usage: firststart.py <old qx> <new qx> [ps]; needs psutil."""
import json, os, shutil, subprocess as sp, sys, tempfile, time, threading, statistics as st, psutil
OLD, NEW = map(os.path.abspath, sys.argv[1:3])
def fresh():
    h = os.path.join(os.path.realpath(tempfile.mkdtemp(prefix="first_")), "Nëw Üser"); repo = h + r"\repo"
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("QX_", "PSMODULE", "GITHUB", "RUNNER"))} | dict(USERPROFILE=h, HOME=h, APPDATA=h + r"\AppData\Roaming", LOCALAPPDATA=h + r"\AppData\Local", TEMP=h + r"\tmp", TMP=h + r"\tmp")
    for d in (repo, env["APPDATA"], env["LOCALAPPDATA"], env["TEMP"]): os.makedirs(d)
    for i in range(300): open(rf"{repo}\f{i}.py", "w").write("def f(x):\n    return x\n" * 40)
    return env, repo
def used():
    got = {}
    for p in psutil.process_iter(["pid", "name", "cpu_times", "ppid", "nice"]):
        t = p.info["cpu_times"]
        if t and p.info["pid"]: got[p.info["pid"], p.info["name"]] = t.user + t.system, str(p.info["nice"]).split(".")[-1]
    return got
print(f"FIRST {os.cpu_count()} cores")
if sys.argv[3:] == ["ps"]:
    for name, exe, extra in (("new, no parked PowerShell", NEW, {"QX_PS_WARM": "off"}), ("old", OLD, {}), ("new", NEW, {})):
        env, repo = fresh(); time.sleep(8); got = []; start = time.perf_counter()
        p = sp.Popen([exe, "mcp"], cwd=repo, env=env | extra, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL); dog = threading.Timer(400, p.kill); dog.start()
        def ask(i, method, params): p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=params)).encode() + b"\n"); p.stdin.flush(); return p.stdout.readline()
        ask(1, "initialize", dict(protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="claude-code", version="2")))
        for i, (at, command, want) in enumerate([(s, "$x = 'h'; $x + 'i'", b"hi") for s in (1, 5, 15, 30)] + [(60, "(Get-CimInstance Win32_OperatingSystem).Version", b"10.0.")]):
            time.sleep(max(0, start + at - time.perf_counter())); t = time.perf_counter()
            reply = ask(i + 2, "tools/call", dict(name="run", arguments=dict(command=command, shell="powershell", cwd=repo, timeout_ms=100000)))
            got.append(f"at {t - start:3.0f} s {(time.perf_counter() - t) * 1000:6.0f} ms" + ("" if want in reply else f" WRONG {reply[:200]}") + (" (CimInstance)" if i == 4 else ""))
        print(f"FIRSTPS {name:27}" + " | ".join(got), flush=True); dog.cancel(); p.stdin.close(); p.wait(20)
    sys.exit()
for name, exe, extra in (("none", None, {}), ("old", OLD, {}), ("new", NEW, {}), ("new, no parked PowerShell", NEW, {"QX_PS_WARM": "off"}), ("new, no warm-up at all", NEW, {"QX_WARM": "off", "QX_PS_WARM": "off"}), ("new again", NEW, {})):
    env, repo = fresh(); time.sleep(8); a = used(); start = time.perf_counter(); psutil.cpu_percent(None); calls = []; load = []; p = None
    if exe:
        p = sp.Popen([exe, "mcp"], cwd=repo, env=env | extra, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL); dog = threading.Timer(90, p.kill); dog.start()
        def ask(i, method, params): p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=params)).encode() + b"\n"); p.stdin.flush(); return p.stdout.readline()
        ask(1, "initialize", dict(protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="claude-code", version="2")))
    while time.perf_counter() - start < 30:
        time.sleep(.1); t = time.perf_counter()
        if p: ask(2, "tools/call", dict(name="run", arguments=dict(command="echo hi", cwd=repo)))
        calls.append((t - start, (time.perf_counter() - t) * 1000)); load.append((t - start, psutil.cpu_percent(None) * os.cpu_count() / 100))
    b = used(); top = sorted(((v[0] - a.get(k, (0,))[0], k[1], v[1]) for k, v in b.items()), reverse=True)[:7]
    span = lambda v, x, y: [q for t, q in v if x <= t < y] or [0]
    every = sorted(q for t, q in calls); print(f"FIRSTALL {name:27}{len(every)} calls, echo median {st.median(every):6.1f} p99 {every[int(.99 * (len(every) - 1))]:6.1f} max {every[-1]:6.0f} ms")
    print(f"FIRST {name:27}" + "  ".join(f"{x}-{y} s: echo {st.median(span(calls, x, y)):6.1f} max {max(span(calls, x, y)):6.0f} ms, {st.mean(span(load, x, y)):3.1f} cores" for x, y in ((0, 3), (3, 10), (10, 20), (20, 30))))
    print("FIRST      cpu seconds:", ", ".join(f"{n} {s:.1f} ({w})" for s, n, w in top if s > .2), flush=True)
    if p: dog.cancel(); p.stdin.close(); p.wait(20)
