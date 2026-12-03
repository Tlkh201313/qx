"""Compiler unused-item count. Deletes nothing.

usage: python scripts/dead_census.py

Runs `cargo build --release --locked` and prints how many output lines
mention dead_code or "never used". Exit status is cargo's. A clean
build prints dead_lines 0. That is rustc's list for non-test code, not
a fraction of source lines.
"""
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main():
    done = subprocess.run(
        ["cargo", "build", "--release", "--locked"],
        cwd=ROOT,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    text = done.stdout or ""
    hits = [
        ln
        for ln in text.splitlines()
        if "dead_code" in ln or "never used" in ln or "never constructed" in ln
    ]
    print(f"cargo_exit {done.returncode}", flush=True)
    print(f"output_bytes {len(text.encode())}", flush=True)
    print(f"dead_lines {len(hits)}", flush=True)
    for ln in hits:
        print(ln, flush=True)
    if done.returncode != 0 and not hits:
        tail = text.splitlines()[-30:]
        print("cargo_tail", flush=True)
        for ln in tail:
            print(ln, flush=True)
    return 0 if done.returncode == 0 else done.returncode


if __name__ == "__main__":
    sys.exit(main())
