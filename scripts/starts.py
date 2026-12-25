"""starts.py <seconds> <name=exe>..: what it costs only to start a program and let it end, by size and signature of the exe.
Builds a tiny program, the same one with 7 MB of data inside, and one that also loads the DLLs qx loads."""
import os, random, shutil, statistics, subprocess, sys, tempfile, time
from pathlib import Path
LIMIT = float(sys.argv[1]); D = Path(tempfile.mkdtemp(prefix="qxstart_"))
(D / "pad.bin").write_bytes(random.Random(1).randbytes(7_000_000))
MAIN = 'fn main(){{ {} println!("x"); }}\n'
SRC = {"tiny": ("", ""), "tiny+7MB": ('static P: &[u8] = include_bytes!("pad.bin");\n', 'if std::env::args().count()==99 { println!("{}", P.iter().map(|b| *b as u64).sum::<u64>()); }'),
       "tiny+dlls": ('#[link(name="winmm")] extern "system" { fn timeBeginPeriod(p:u32)->u32; }\n#[link(name="bcrypt")] extern "system" { fn BCryptCloseAlgorithmProvider(h:usize,f:u32)->i32; }\n#[link(name="advapi32")] extern "system" { fn RegCloseKey(h:usize)->i32; }\n',
                     'if std::env::args().count()==99 { unsafe { timeBeginPeriod(1); BCryptCloseAlgorithmProvider(0,0); RegCloseKey(0); } }')}
exes = {}; OFF = {}
for n, (top, body) in SRC.items():
    f = D / (n.replace("+", "_") + ".rs"); f.write_text(top + "fn main(){ " + body + ' println!("x"); }\n')
    subprocess.run(["rustc", "-O", "-C", "strip=symbols", "-C", "target-feature=+crt-static", str(f), "-o", str(f.with_suffix(".exe"))], cwd=D, check=True); exes[n] = [str(f.with_suffix(".exe"))]
FLAVOR, GIT = next((f, p) for p in Path(shutil.which("git")).resolve().parents for f in ("ucrt64", "mingw64") if (p / f / "bin/git.exe").is_file())
for n in (f"{FLAVOR}/bin", "cmd", "bin"): exes[f"{n}/git --version"] = [str(GIT / n / "git.exe"), "--version"]
for n in ("bin", "usr/bin"): exes[f"{n}/bash -c exit"] = [str(GIT / n / "bash.exe"), "-c", "exit"]
exes["cmd /c exit"] = [os.environ["COMSPEC"], "/c", "exit"]
for a in sys.argv[2:]:
    n, e = a.split("=", 1); exes[f"{n} --version"] = [e, "--version"]; exes[f"{n} echo hi"] = [e, "echo", "hi"]
    for off in (["QX_HISTORY"], ["QX_STATS"], ["QX_HISTORY", "QX_STATS"]): exes[f"{n} echo hi, {' and '.join(off)} off"] = [e, "echo", "hi"]; OFF[f"{n} echo hi, {' and '.join(off)} off"] = {k: "off" for k in off}
ENV = dict(os.environ, QX_CLIENT="bench"); got = {n: [] for n in exes}
def one(n):
    env = {**ENV, **OFF.get(n, {})}; t = time.perf_counter(); subprocess.run(exes[n], cwd=D, env=env, capture_output=True, stdin=subprocess.DEVNULL, check=True); return (time.perf_counter() - t) * 1e3
first = {n: one(n) for n in exes}
end = time.time() + LIMIT; k = 0
while time.time() < end or k < 5:
    for n in (list(exes) if k % 2 else list(exes)[::-1]): got[n].append(one(n))
    k += 1
print(f"{k} starts each\n| program | MB | first | p10 | median |\n|---|---|---|---|---|")
for n, v in got.items(): print(f"| {n} | {os.path.getsize(exes[n][0]) / 1e6:.1f} | {first[n]:.1f} | {statistics.quantiles(v, n=10)[0]:.1f} | {statistics.median(v):.1f} |")
shutil.rmtree(D, ignore_errors=True)
