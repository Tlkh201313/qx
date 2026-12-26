"""Cold start against a process started beforehand that waits for its script on stdin. A busy dev PC: read the ratio, not the numbers."""
import subprocess as sp, time, statistics as st, shutil
PY, NODE = shutil.which("python"), shutil.which("node")
PYBOOT = "import sys,os\nd=sys.stdin.buffer.read().decode()\ncwd,code=d.split('\\n',1)\nos.chdir(cwd)\nsys.argv=['-c']\nexec(compile(code,'<string>','exec'),{'__name__':'__main__'})"
NODEBOOT = "let d='';process.stdin.on('data',x=>d+=x).on('end',()=>{const i=d.indexOf('\\n');process.chdir(d.slice(0,i));require('vm').runInThisContext(d.slice(i+1),{filename:'[eval]'})})"
def cold(cmd):
    a = time.perf_counter(); r = sp.run(cmd, capture_output=True); return (time.perf_counter() - a) * 1000, r.stdout.strip()
def warm(boot, code):
    p = sp.Popen(boot, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE); time.sleep(.35)
    a = time.perf_counter(); out, _ = p.communicate(b".\n" + code.encode()); return (time.perf_counter() - a) * 1000, out.strip()
for name, c, b, code in (("python print", [PY, "-c"], [PY, "-c", PYBOOT], "print(1)"), ("python json+re+pathlib", [PY, "-c"], [PY, "-c", "import json,re,pathlib,subprocess\n" + PYBOOT], "import json,re,pathlib,subprocess;print(1)"), ("node print", [NODE, "-e"], [NODE, "-e", NODEBOOT], "console.log(1)")):
    cs, ws = [], []
    for _ in range(15):
        x = cold(c + [code]); y = warm(b, code); assert x[1] == y[1] == b"1", (x, y); cs.append(x[0]); ws.append(y[0])
    print(f"{name:26} cold {st.median(cs):6.1f} ms   parked {st.median(ws):6.1f} ms")
