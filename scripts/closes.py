"""closes.py <seconds> <name=exe>..: what one log line at the end of a short process costs, step by step, and the same through qx.
A small program adds a line to a file (open, write, close timed apart), leaves the file open, or gives the line to a waiting process through a pipe."""
import _winapi, ctypes, msvcrt, os, random, re, shutil, subprocess, sys, tempfile, threading, time
from pathlib import Path
LIMIT = float(sys.argv[1]); QX = dict(a.split("=", 1) for a in sys.argv[2:])
SHORT = Path(tempfile.mkdtemp(prefix="qxcloses_")); D = SHORT.resolve(); (D / "cwd/.git").mkdir(parents=True)
K = ctypes.WinDLL("kernel32"); _t = ctypes.c_int64(); K.QueryPerformanceFrequency(ctypes.byref(_t)); FREQ = _t.value / 1e3
def now(): K.QueryPerformanceCounter(ctypes.byref(_t)); return _t.value
(D / "a.rs").write_text('''use std::io::Write;
#[link(name="kernel32")] extern "system" { fn QueryPerformanceCounter(t:*mut i64)->i32; }
fn q()->i64{ let mut t=0; unsafe{QueryPerformanceCounter(&mut t)}; t }
fn main(){ let mut m=vec![("main",q())]; let a:Vec<String>=std::env::args().collect(); let line=[b'x';300];
 for f in &a[2..] { let mut o=std::fs::OpenOptions::new(); if a[1]=="pipe" { o.write(true); } else if a[1].starts_with("rw") { o.read(true).write(true).create(true); } else if a[1]=="w" { o.write(true).create(true); } else { o.append(true).create(true); }
  if a[1].ends_with("lock") { std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1); }
  let mut h=o.open(f).unwrap(); m.push(("open",q())); if a[1].starts_with("rw")||a[1]=="w" { std::io::Seek::seek(&mut h, std::io::SeekFrom::End(0)).unwrap(); } h.write_all(&line).unwrap(); m.push(("write",q()));
  if a[1]=="leave" { std::mem::forget(h) } else { drop(h) } m.push(("close",q())); }
 m.push(("exit",q())); let s:String=m.iter().map(|(n,t)|format!("@{n} {t}\\n")).collect(); eprint!("{s}"); std::process::exit(0) }
''')
subprocess.run(["rustc", "-O", "-C", "strip=symbols", "-C", "target-feature=+crt-static", "a.rs"], cwd=D, check=True); A = str(D / "a.exe")
PIPE = r"\\.\pipe\qxcloses"
def serve():                                          # a process that lives on, as `qx mcp` does
    while True:
        h = _winapi.CreateNamedPipe(PIPE, _winapi.PIPE_ACCESS_DUPLEX, 0, 255, 0, 65536, 0, 0)
        try:
            try: _winapi.ConnectNamedPipe(h)
            except OSError as e:
                if e.winerror != 535: raise         # ERROR_PIPE_CONNECTED: the client was faster
            while True: _winapi.ReadFile(h, 65536)
        except OSError: pass
        _winapi.CloseHandle(h)
for _ in range(3): threading.Thread(target=serve, daemon=True).start()
time.sleep(.5)
real = Path(os.environ["LOCALAPPDATA"] if os.environ.get("CI") else D) / "qxcloses"; real.mkdir(exist_ok=True)
cases = {"no file": ([A, "close"], {}), "one line, long path": ([A, "close", D / "one.log"], {}), "one line, 8.3 path": ([A, "close", SHORT / "short.log"], {}),
         "one line, %LOCALAPPDATA%": ([A, "close", real / "real.log"], {}), "left open at the end": ([A, "leave", D / "left.log"], {}), "append only, nobody else may write": ([A, "alock", D / "alock.log"], {}), "write": ([A, "w", D / "w.log"], {}), "read and write": ([A, "rw", D / "rw.log"], {}), "read and write, nobody else may write": ([A, "rwlock", D / "rwlock.log"], {}), "two files": ([A, "close", D / "t1.log", D / "t2.log"], {}), "to a pipe": ([A, "pipe", PIPE], {})}
for n, e in QX.items():
    x = D / f"{n}.exe"; shutil.copyfile(e, x)
    for what, env in {"logs off": {"QX_STATS": "off", "QX_HISTORY": "off"}, "stats only": {"QX_HISTORY": "off"}, "history only": {"QX_STATS": "off"}, "both": {}, "both, logs of 6 and 3 MB": {}}.items():
        env = {"LOCALAPPDATA": str(D / f"{n}_{len(what)}"), **env}; Path(env["LOCALAPPDATA"]).mkdir(exist_ok=True); cases[f"{n} echo, {what}"] = ([x, "echo", "hi"], env)
        if "MB" in what:
            subprocess.run([str(x), "echo", "hi"], env=dict(os.environ, QX_CLIENT="bench", **env), cwd=D / "cwd", capture_output=True); L = Path(env["LOCALAPPDATA"]) / "qx"
            row = (L / "stats.jsonl").read_bytes(); (L / "stats.jsonl").write_bytes(row * (6_000_000 // len(row))); h = next((L / "history").glob("*.log")); row = h.read_bytes(); h.write_bytes(row * (3_000_000 // len(row)))
NUL = msvcrt.get_osfhandle(os.open("NUL", os.O_RDWR)); os.set_handle_inheritable(NUL, True)
def start(name):
    argv, env = cases[name]; r, w = _winapi.CreatePipe(None, 65536); os.set_handle_inheritable(w, True)
    si = subprocess.STARTUPINFO(dwFlags=subprocess.STARTF_USESTDHANDLES, hStdInput=NUL, hStdOutput=w, hStdError=w); full = dict(os.environ, QX_QPC="1", QX_CLIENT="bench", **env)
    t0 = now(); hp, ht, *_ = _winapi.CreateProcess(None, subprocess.list2cmdline(map(str, argv)), None, None, True, 0, full, str(D / "cwd"), si)
    _winapi.CloseHandle(ht); _winapi.CloseHandle(w); _winapi.WaitForSingleObject(hp, 60000); t4 = now(); code = _winapi.GetExitCodeProcess(hp); _winapi.CloseHandle(hp); text = b""
    try:
        while True: text += _winapi.ReadFile(r, 65536)[0]
    except OSError: pass
    _winapi.CloseHandle(r)
    if code: raise SystemExit(f"{name}: exit {code} {text[:300]}")
    out = {"total": t4 - t0}; prev = None
    for k, v in re.findall(r"@(\w+) (\d+)", text.decode()):
        if prev: out[k] = out.get(k, 0) + int(v) - prev
        prev = int(v)
    out["end"] = t4 - prev; return {k: v / FREQ for k, v in out.items()}
got = {n: [] for n in cases}; order = list(cases)
for n in order: start(n)
end = time.time() + LIMIT; k = 0
while time.time() < end or k < 5:
    random.Random(k // 2).shuffle(order)
    for n in (order if k % 2 else order[::-1]): got[n].append(start(n))
    k += 1
def q(n, f, p): v = sorted(x[f] for x in got[n] if f in x); return f"{v[int(len(v) * p)]:.2f}" if v else ""
F = ("open", "write", "close", "reply", "done", "history", "stats", "end")
print(f"\n### a log line, {k} alternating starts each, ms\n| case | p10 | median | p90 | " + " | ".join(F) + " |\n" + "|---" * (4 + len(F)) + "|")
for n in cases: print(f"| {n} | {q(n, 'total', .1)} | **{q(n, 'total', .5)}** | {q(n, 'total', .9)} | " + " | ".join(q(n, f, .5) for f in F) + " |")
sys.stdout.flush(); os._exit(0)
