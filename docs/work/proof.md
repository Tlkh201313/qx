# Proof 2026-12-03 PR-1 spawn-ab

Command: `python -u scripts/spawn_ab.py --exe C:\Users\USER\AppData\Local\Temp\qxprobe\qx-baseline.exe`

Also: missing `--exe` exited 2. `--exe C:\no\such-qx.exe` exited 2. Probe exited 0.

SHA `38afec14b1a994ddb7af3bf5afaad297bb3d6931`. 28 cores. Load 23% before the probe. 5 rounds, start side swapped. qx env `QX_FRESH=1` and `QX_RUN_MEMORY=off`. Errors 0.

| case | bare median ms | bare range | qx median ms | qx range | delta | verdict |
|---|---:|---|---:|---|---:|---|
| git --version | 19.0 | 17.8-25.3 | 19.0 | 17.3-26.7 | 0.0 | WITHIN |
| git status --short | 24.1 | 24.0-27.8 | 28.7 | 24.2-38.4 | 4.6 | WITHIN |
| python -c pass | 33.3 | 31.7-44.3 | 39.6 | 38.7-43.8 | 6.3 | WITHIN |
| node -e 1 | 28.3 | 27.8-30.4 | 35.8 | 34.4-39.0 | 7.5 | WITHIN |
| echo hi | 7.9 | 7.2-8.5 | 5.3 | 5.1-5.5 | -2.7 | WITHIN |

echo bare argv was `%COMSPEC% /c echo hi` because `echo` is a shell alias, not an exe. qx side is the in-process echo.

Bytes: git rows match on both sides (145 and 3290). python and node captured 0 bytes on both sides with exit 0 (`pass` and `node -e 1` print nothing). echo was 20 bytes bare and 15 qx across 5 runs (4 vs 3 bytes each).

Rule used: TAX only when qx median is at least 10 ms above the bare median and also above the bare max. No row is TAX. node ranges do not overlap (bare max 30.4, qx min 34.4) and the delta is 7.5 ms, still under 10. git status delta 4.6 sits inside qx's own 14 ms spread. No product edit.

## PR-5 dead-census attempt

Command: `python -u scripts/dead_census.py`

`cargo_exit 101`, `output_bytes 148`, `dead_lines 0`. Cargo tail: `error: process didn't exit successfully: rustc.exe -vV (exit code: 0xc000012d)`. Free physical memory 2,964 MB. Free virtual memory 285 MB. The unused-item count was not produced. A later direct `rustc.exe -vV` exited 0 (rustc 1.95.0). Cargo's own `rustc -vV` still exits `0xc000012d`. Commit at that time was 22.36 GB of a 25.46 GB limit. No further cargo retry.

## PR-2 glob probe

`python scratch/glob_probe.py` on `qx-baseline.exe`. 8 calls, median of the last 7, errors 0.

| pattern | median ms | p90 ms | bytes |
|---|---:|---:|---:|
| src/**/*.rs | 1.1 | 1.3 | 462 |
| **/*.md | 1.4 | 1.7 | 1230 |
| **/* | 1.8 | 1.9 | 5808 |

No pattern reached 20 ms. `scripts/bench_mcp.py` was not changed.

## PR-6 rule mention list

`python scripts/rule_gaps.py`. prod_literals 89, full_text_in_tests 0, slice12_missing 77, match_arms 112, arm_missing 42. `src/guard.rs` line 3492 already checks `summary().contains("force push")`, and the full sentence is still in the slice-miss set. The 42 absent tokens include diskpart, mkfs, fdisk, vssadmin, cipher, wmic, docker, kubectl, aws. No test was added.

## Live `qx check` on the 42 tokens

`python scratch/arm_check.py` against `qx-baseline.exe`. `qx check` does not run the command. Exit 0 allow, 1 warn, 2 deny.

Bare name denies (9): diskpart, mkfs, mkfs.ext4, fdisk, parted, format-volume, initialize-disk, remove-partition, winrm.

Bare name warns (6): stop-service, set-acl, icacls, wmic, mshta, twine.

Bare name allows (27), including xcopy, chmod, docker, kubectl, aws, vssadmin, cipher, taskkill, the critical process names, and id_rsa.

A longer line changes some of those. `wmic process call create calc.exe`, `vssadmin delete shadows /all`, `cipher /w:C:\`, and `taskkill /f /im lsass.exe` deny. `docker system prune -af`, `kubectl delete pod x`, and `aws s3 rb s3://bucket --force` warn. `nohup rm -rf /` denies with the filesystem-root reason.

`qx check "GIT_CONFIG_PARAMETERS=a git status"` allows. `qx --capture -c` on `GIT_CONFIG_PARAMETERS=a git --version` and `GIT_SSH_COMMAND=ssh git --version` each exit 0, write a 29-byte stdout, and warn `environment NAME makes a trusted program run other code`. `check_cmd` did not merge `check_env`. `cli_decision` did. `check_cmd` now peels a one-string line and merges `check_env`. `cargo test --offline check_warns_on_a_prefix` passed 1 test (`tests::check_warns_on_a_prefix_the_run_path_warns_on`) on an unoptimized dev build, because an opt-level 2 build hit an LLVM out-of-memory.

## Ledger rows stored as `cd`

`stats.jsonl` older than 30 minutes: 31,790 rows. 6,704 have `cmd` exactly `cd`. Zero are longer than `cd`. Sum of `out` is 11,587,577 bytes. Sum of `ms` is 522,406. `src/main.rs` records `stats::first_word` only, so a chain that starts with `cd` is stored as `cd`. The file cannot say how much of that byte mass is a bare `cd`.
