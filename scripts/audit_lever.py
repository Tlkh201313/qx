"""Rerun qx's existing speed and token gates on one recorded exe.

usage: python scripts/audit_lever.py --exe <abs path to qx.exe>

Prints the git SHA, that exe path, the bench_mcp table, gold_eval's weighted
line, and this process's wall time. Exit 2 when --exe is missing or not a
file, or when git rev-parse HEAD fails. Any other non-zero status comes from
bench_mcp or gold_eval. Sets QX_BENCH_MAX_INPROC_MS=10 (the CI gate) and
QX_EXE for gold_eval. Does not write a report.
"""
import os, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main():
    args = sys.argv[1:]
    if len(args) != 2 or args[0] != "--exe":
        print("missing argument: --exe")
        return 2
    exe = args[1]
    if not Path(exe).is_file():
        print(exe)
        return 2
    exe = str(Path(exe).resolve())
    started = time.perf_counter()
    try:
        sha = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, stderr=subprocess.STDOUT).strip()
    except subprocess.CalledProcessError as e:
        print((e.output or "git rev-parse HEAD failed").strip())
        return 2
    print(f"sha {sha}", flush=True)
    print(f"exe {exe}", flush=True)
    env = dict(os.environ)
    env["QX_BENCH_MAX_INPROC_MS"] = "10"
    env["QX_EXE"] = exe
    py = [sys.executable, "-u"]
    bench = subprocess.run(
        [*py, str(ROOT / "scripts" / "bench_mcp.py"), exe, str(ROOT)],
        cwd=ROOT, env=env)
    gold = subprocess.run([*py, str(ROOT / "scripts" / "gold_eval.py")], cwd=ROOT, env=env)
    print(f"wall {time.perf_counter() - started:.1f} s", flush=True)
    ok = bench.returncode == 0 and gold.returncode == 0
    print("PASS" if ok else "FAIL", flush=True)
    if bench.returncode:
        print(f"bench exit {bench.returncode}", flush=True)
    if gold.returncode:
        print(f"gold exit {gold.returncode}", flush=True)
    return 0 if ok else (bench.returncode or gold.returncode)


if __name__ == "__main__":
    sys.exit(main())
