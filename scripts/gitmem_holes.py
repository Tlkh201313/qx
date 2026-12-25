"""gitmem_holes.py <qx.exe>: one by one, the ways a remembered git answer could be old without a change being told. Each case: ask until the answer comes from
memory, do the thing, ask at once and again after a moment, compare with real git. Works only below a temp folder of its own."""
import ctypes, json, mmap, os, shutil, subprocess, sys, tempfile, threading, time
from pathlib import Path
QX = os.path.abspath(sys.argv[1]); T = Path(tempfile.mkdtemp(prefix="githoles_")).resolve(); HOME = T / "home"; HOME.mkdir()
ENV = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}; ENV.update(HOME=str(HOME), QX_STATS="off", QX_HISTORY="off", QX_CLIENT="bench", QX_RUN_MEMORY="off", QX_GIT_TRACE="1", QX_GIT_REFUSED_MS="1")
(HOME / ".gitconfig").write_text("[user]\n name=t\n email=t@t\n[init]\n defaultBranch=main\n")
def git(d, *a): return subprocess.run(["git", *a], cwd=d, env=ENV, capture_output=True)
class Server:
    def __init__(s):
        s.p = subprocess.Popen([QX, "mcp"], cwd=T, env=ENV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE); s.n = 0; s.seen = []; threading.Thread(target=lambda: [s.seen.append(l.decode(errors="replace").strip()) for l in s.p.stderr], daemon=True).start()
        s.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})
    def ask(s, m, p):
        s.n += 1; s.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": s.n, "method": m, "params": p}).encode() + b"\n"); s.p.stdin.flush()
        while True:
            r = json.loads(s.p.stdout.readline())
            if r.get("id") == s.n: return r
    def git(s, d, *a):
        before = len(s.seen); r = s.ask("tools/call", {"name": "run", "arguments": {"program": "git", "args": list(a), "cwd": str(d), "mode": "full"}})["result"]["structuredContent"]; time.sleep(.01)
        return r.get("exit_code"), r.get("stdout", ""), any("] hit" in l for l in s.seen[before:])
S = Server(); n = 0; wrong = []
def repo():
    global n
    n += 1; d = T / f"r{n}"; d.mkdir(); git(d, "init", "-q"); (d / "src").mkdir(); (d / ".gitignore").write_text("build/\n")
    for i in range(5): (d / f"src/f{i}.txt").write_text(f"line {i}\n" * 50)
    git(d, "add", "-A"); git(d, "commit", "-qm", "one"); (d / "build").mkdir(); (d / "build/o").write_text("o"); time.sleep(.05); return d
ASKS = (["status", "--short"], ["diff", "--stat"], ["log", "--oneline", "-3"])
def warm(d):
    for _ in range(12):
        if all([S.git(d, *a)[2] for a in ASKS]): return True
        time.sleep(.3)
    return False
def compare(name, d, when):
    for a in ASKS:
        code, out, hit = S.git(d, *a); r = subprocess.run(["git", *a], cwd=d, env=dict(ENV, GIT_OPTIONAL_LOCKS="0"), capture_output=True); want = r.stdout.decode()
        if (code, out) != (r.returncode, want): wrong.append(name); print(f"WRONG  {name} ({when}, from memory: {hit}) git {' '.join(a)}\n   qx  {out[:200]!r}\n   git {want[:200]!r}")
def case(name, prepare, act, after=None, must_leave=False):
    d = repo()
    try:
        x = prepare(d) if prepare else None; w = warm(d); y = act(d, x); compare(name, d, "at once"); time.sleep(.5); compare(name, d, "later"); after and after(y if y is not None else x)
        print(f"{'ok    ' if name not in wrong else '      '} {name} (remembered before: {w}{', and should not be' if w and must_leave else ''})", flush=True)
    except Exception as e: print(f"broken {name}: {type(e).__name__} {e}", flush=True)
def held(d, _):
    f = open(d / "src/f0.txt", "ab", buffering=0); f.write(b"more\n"); return f
case("a file written and still open (longer)", None, held, lambda f: f.close())
def held_flush(d, _): f = held(d, _); os.fsync(f.fileno()); return f
case("a file written, flushed, still open", None, held_flush, lambda f: f.close())
def held_same(d, _): f = open(d / "src/f0.txt", "r+b", buffering=0); f.write(b"LINE"); return f
case("a file overwritten in place and still open", None, held_same, lambda f: f.close())
def second(d, f): f.write(b"more\n")
case("a second write through a handle open since before the ask", lambda d: held(d, 0), second, lambda f: f and f.close())
def mapped(d, _):
    f = open(d / "src/f0.txt", "r+b"); m = mmap.mmap(f.fileno(), 0); m[0:4] = b"LINE"; return f, m
case("a file changed through a mapping, not flushed", None, mapped, lambda x: (x[1].close(), x[0].close()))
def mapped_flush(d, _): f, m = mapped(d, _); m.flush(); return f, m
case("a file changed through a mapping, flushed", None, mapped_flush, lambda x: (x[1].close(), x[0].close()))
def linkit(d): os.link(d / "src/f0.txt", T / f"other{n}"); return T / f"other{n}"
def by_link(d, p): p.write_text("by the other name\n")
case("a file changed through a hard link outside the tree, made before", linkit, by_link)
case("a file changed through a hard link outside the tree, made after", None, lambda d, _: by_link(d, linkit(d)))
def later_link(d):
    p = linkit(d); return p
def junction(d): o = T / f"out{n}"; o.mkdir(); (o / "a").write_text("a"); subprocess.run(["cmd", "/c", "mklink", "/J", str(d / "jump"), str(o)], capture_output=True); return o
case("a file made behind a junction", junction, lambda d, o: (o / "b").write_text("b") and None, must_leave=True)
case("a junction made later, then a file behind it", None, lambda d, _: (junction(d) / "b").write_text("b") and None)
def swap(d, _): e = repo(); (e / "other.txt").write_text("x"); d.rename(T / f"gone{n}"); e.rename(d)
case("the folder replaced by another repository", None, swap)
def force(d, _): git(d, "add", "-f", "build/o"); warm(d); (d / "build/o").write_text("changed")
case("an ignored file that became tracked, then changed", None, force)
def many(d, _): [(d / f"build/{i:05}_{'x' * 90}").write_text("") for i in range(6000)]; (d / "src/f1.txt").write_text("hidden among many\n"); [(d / f"build/y{i:05}_{'x' * 90}").write_text("") for i in range(6000)]
case("one change among 12000 in an ignored folder", None, many)
def utime(d, _): p = d / "src/f0.txt"; st = p.stat(); b = bytearray(p.read_bytes()); b[0] = 88; p.write_bytes(b); os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))
case("a change that keeps size and time", None, utime)
def glob(d, _): (HOME / ".config/git").mkdir(parents=True, exist_ok=True); (HOME / ".config/git/ignore").write_text("*.new\n"); (d / "x.new").write_text("x")
case("a global ignore file that was not there", lambda d: (d / "y.new").write_text("y") and None, glob); shutil.rmtree(HOME / ".config")
case("a setting changed outside", None, lambda d, _: (HOME / ".gitconfig").write_text((HOME / ".gitconfig").read_text() + "[core]\n abbrev=12\n") and None)
def inc(d): git(d, "config", "include.path", str(T / "inc").replace("\\", "/"))
case("an included file that appears", inc, lambda d, _: (T / "inc").write_text("[core]\n abbrev=20\n") and None); (T / "inc").unlink()
case("a hook that writes the index is added", None, lambda d, _: (d / ".git/hooks").mkdir(exist_ok=True) or (d / ".git/hooks/post-index-change").write_text("#!/bin/sh\n") and None)
def sub(d): s = d / "sub"; s.mkdir(); git(s, "init", "-q"); (s / "f").write_text("f"); git(s, "add", "."); git(s, "commit", "-qm", "s"); git(d, "add", "sub"); git(d, "commit", "-qm", "sub"); return s
case("a commit in a repository inside", sub, lambda d, s: (git(s, "commit", "-q", "--allow-empty", "-m", "s2"), None)[1], must_leave=True)
def child(d, _): subprocess.run([sys.executable, "-c", "import os,sys; f=open(sys.argv[1],'ab',buffering=0); f.write(b'x\\n'); os._exit(0)", str(d / "src/f2.txt")])
case("written by a program that never closes the file and ends", None, child)
def killed(d, _):
    p = subprocess.Popen([sys.executable, "-c", "import sys,time; f=open(sys.argv[1],'ab',buffering=0); f.write(b'x\\n'); print(1,flush=True); time.sleep(60)", str(d / "src/f2.txt")], stdout=subprocess.PIPE); p.stdout.readline(); p.kill(); p.wait()
case("written by a program that is killed", None, killed)
def deny(d, _): subprocess.run(["icacls", str(d / "src/f0.txt"), "/deny", "Everyone:(R)"], capture_output=True)
case("access taken away", None, deny)
case("the archive and hidden marks", None, lambda d, _: (subprocess.run(["attrib", "+h", str(d / "src/f0.txt")]), None)[1])
def ref(d, _): h = git(d, "rev-parse", "HEAD").stdout.decode().strip(); (d / ".git/refs/heads/zz").write_text(h + "\n"); (d / ".git/HEAD").write_text("ref: refs/heads/zz\n")
case("a branch switched by hand", None, ref)
# ---- would the change journal of the disk have told? (read only; a journal record comes with the first write, a folder notice with the close)
k = ctypes.windll.kernel32; k.CreateFileW.restype = ctypes.c_void_p; vol = ctypes.c_void_p(k.CreateFileW("\\\\.\\" + str(T)[:2], 0x20, 7, None, 3, 0, None))
def ioctl(code, inp, size):
    out = ctypes.create_string_buffer(size); n = ctypes.c_ulong(); i = ctypes.create_string_buffer(inp, len(inp)) if inp else None
    ok = k.DeviceIoControl(vol, code, i, len(inp or b""), out, size, ctypes.byref(n), None); return out.raw[:n.value] if ok else None
import struct
def position(): q = ioctl(0x900F4, None, 80); return struct.unpack_from("<Qqq", q)[0], struct.unpack_from("<Qqq", q)[2]
def told(jid, usn, name):
    t = time.perf_counter(); got = []; total = 0
    while True:
        b = ioctl(0x903AB, struct.pack("<qIIQQQ", usn, 0xFFFFFFFF, 0, 0, 0, jid), 65536)
        if not b or len(b) <= 8: break
        usn = struct.unpack_from("<q", b)[0]; at = 8
        while at < len(b):
            size, = struct.unpack_from("<I", b, at); reason, = struct.unpack_from("<I", b, at + 40); ln, off = struct.unpack_from("<HH", b, at + 56); total += 1
            if b[at + off:at + off + ln].decode("utf-16-le") == name or ln == 0: got.append(hex(reason))
            at += size
    return got, total, round((time.perf_counter() - t) * 1e3, 2)
try:
    for title, prepare, act in (("first write, still open", None, held), ("overwrite, still open", None, held_same), ("second write, same handle", lambda d: held(d, 0), second), ("mapping, not flushed", None, mapped), ("mapping, flushed", None, mapped_flush), ("hard link", linkit, by_link)):
        d = repo(); x = prepare(d) if prepare else None; time.sleep(.2); at = position(); y = act(d, x); print(f"journal: {title}: (records of that file, all records, ms to read) {told(*at, 'f0.txt')} {told(*at, f'other{n}')[0]}")
    t = time.perf_counter(); [position() for _ in range(1000)]; print(f"journal: asking for the position {(time.perf_counter() - t):.4f} ms")
except Exception as e: print("journal: not readable here:", type(e).__name__, e, ctypes.GetLastError())
print(f"\n{len(set(wrong))} kinds wrong: {sorted(set(wrong))}")
S.p.stdin.close(); S.p.wait(10)
