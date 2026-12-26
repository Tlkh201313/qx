"""Git Bash cold against one started beforehand that waits for its script on stdin. Busy dev PC: read the ratio."""
import subprocess as sp, time, statistics as st, os, sys
B = next(p for p in (r"C:\Program Files\Git\usr\bin\bash.exe", r"C:\Program Files\Git\bin\bash.exe") if os.path.isfile(p)); print(B)
BOOT = 'IFS= read -r d; IFS= read -r -d "" s; cd "$d" && eval "$s"'
env = os.environ | {"PATH": r"C:\Program Files\Git\usr\bin;" + os.environ["PATH"]}
for name, code in (("echo", "echo 1"), ("loop and test", 'for i in 1 2 3; do [ $i = 3 ] && echo 1; done'), ("one program (sed)", "echo 2 | sed s/2/1/"), ("three programs", "printf '2\\n1\\n' | sort | head -1 | cat")):
    c, w = [], []
    for _ in range(15):
        a = time.perf_counter(); r = sp.run([B, "-c", code], capture_output=True, env=env, stdin=sp.DEVNULL); c.append((time.perf_counter() - a) * 1000); assert r.stdout == b"1\n", r
        p = sp.Popen([B, "-c", BOOT], stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, env=env); time.sleep(.3)
        a = time.perf_counter(); out, err = p.communicate(b".\n" + code.encode() + b"\0"); w.append((time.perf_counter() - a) * 1000); assert out == b"1\n", (out, err)
    print(f"{name:20} cold {st.median(c):6.1f} ms   parked {st.median(w):6.1f} ms")
