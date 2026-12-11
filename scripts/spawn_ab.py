"""Bare process versus one recorded qx.exe, alternating.

usage: python scripts/spawn_ab.py --exe <abs path to qx.exe>

Five rounds, start side swapped each round. Cases are git --version,
git status --short, python -c pass, node -e 1, and echo hi. echo has no
exe on Windows, so the bare side is %COMSPEC% /c echo hi and the qx side
is the in-process echo. Prints the SHA, the exe, per-case medians, min,
max, qx-bare delta, error count, and captured byte count. qx runs with
QX_FRESH=1 and QX_RUN_MEMORY=off so a replay cannot skip the child, and
QX_CLIENT=bench so its ledger rows stay out of `qx gain`.

Exit 2 when --exe is missing or not a file, or git rev-parse HEAD fails.
Exit 0 when every cell was attempted. A non-zero child is an error counted
in the table, not a script failure. TAX means qx median is at least 10 ms
above the bare median and above the bare max. Anything else comparable
is WITHIN.
"""
import os, statistics, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ROUNDS = 5
TAX_MS = 10.0


def cases():
    comspec = os.environ.get("COMSPEC", "cmd")
    same = [
        ("git --version", ["git", "--version"]),
        ("git status --short", ["git", "status", "--short"]),
        ("python -c pass", ["python", "-c", "pass"]),
        ("node -e 1", ["node", "-e", "1"]),
    ]
    rows = [(name, argv, list(argv)) for name, argv in same]
    rows.append(("echo hi", [comspec, "/c", "echo", "hi"], ["echo", "hi"]))
    return rows


def cell(argv, env=None):
    started = time.perf_counter()
    try:
        done = subprocess.run(
            argv,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=60,
        )
    except (subprocess.TimeoutExpired, OSError):
        return None, 1, 0
    ms = (time.perf_counter() - started) * 1000
    err = 0 if done.returncode == 0 else 1
    return ms, err, len(done.stdout) + len(done.stderr)


def median(xs):
    return statistics.median(xs) if xs else None


def verdict(bare, qx, errors):
    if errors or len(bare) != ROUNDS or len(qx) != ROUNDS:
        return "ERRORS"
    delta = median(qx) - median(bare)
    if delta >= TAX_MS and median(qx) > max(bare):
        return "TAX"
    return "WITHIN"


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
    try:
        sha = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True, stderr=subprocess.STDOUT
        ).strip()
    except subprocess.CalledProcessError as e:
        print((e.output or "git rev-parse HEAD failed").strip())
        return 2
    print(f"sha {sha}", flush=True)
    print(f"exe {exe}", flush=True)
    print("qx env QX_FRESH=1 QX_RUN_MEMORY=off QX_CLIENT=bench", flush=True)
    print(f"rule TAX when qx median - bare median >= {TAX_MS:.0f} and qx median > bare max", flush=True)
    qx_env = dict(os.environ)
    qx_env["QX_FRESH"] = "1"
    qx_env["QX_RUN_MEMORY"] = "off"
    qx_env["QX_CLIENT"] = "bench"
    totals = {"errors": 0, "bare_bytes": 0, "qx_bytes": 0}
    print(
        f"{'case':22} {'bare':>8} {'bare_rng':>13} {'qx':>8} {'qx_rng':>13} {'delta':>8} {'err':>4} {'verdict':8}",
        flush=True,
    )
    for name, bare_argv, qx_argv in cases():
        got = {"bare": [], "qx": []}
        bytes_ = {"bare": 0, "qx": 0}
        errors = 0
        if bare_argv != qx_argv:
            print(f"bare argv {name}: {' '.join(bare_argv)}", flush=True)
        for i in range(ROUNDS):
            order = (("bare", bare_argv, None), ("qx", [exe, *qx_argv], qx_env))
            if i % 2:
                order = (order[1], order[0])
            for side, argv, env in order:
                ms, err, n = cell(argv, env)
                errors += err
                bytes_[side] += n
                if ms is not None and err == 0:
                    got[side].append(ms)
        bmed, qmed = median(got["bare"]), median(got["qx"])
        brand = fmt_range(got["bare"])
        qrand = fmt_range(got["qx"])
        delta = "" if bmed is None or qmed is None else f"{qmed - bmed:.1f}"
        label = verdict(got["bare"], got["qx"], errors)
        totals["errors"] += errors
        totals["bare_bytes"] += bytes_["bare"]
        totals["qx_bytes"] += bytes_["qx"]
        print(
            f"{name:22} {fmt_ms(bmed):>8} {brand:>13} {fmt_ms(qmed):>8} {qrand:>13} {delta:>8} {errors:4} {label:8}",
            flush=True,
        )
        print(f"bytes {name}: bare {bytes_['bare']} qx {bytes_['qx']}", flush=True)
    print(
        f"errors {totals['errors']} bare_bytes {totals['bare_bytes']} qx_bytes {totals['qx_bytes']}",
        flush=True,
    )
    return 0


def fmt_ms(v):
    return "" if v is None else f"{v:.1f}"


def fmt_range(xs):
    if not xs:
        return ""
    return f"{min(xs):.1f}-{max(xs):.1f}"


if __name__ == "__main__":
    sys.exit(main())
