# qx — the fast, safe way for AI agents to run commands on Windows

[![CI](https://github.com/Tlkh201313/qx/actions/workflows/ci.yml/badge.svg)](https://github.com/Tlkh201313/qx/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%2F11-0078D6)

**qx** is a small Rust program that sits between your AI coding agent (Claude Code,
Codex, OpenCode and more) and your machine. It runs the agent's commands and file
edits faster, sends back less noise, and stops the dangerous ones.

https://github.com/user-attachments/assets/801cf4e3-ecb5-4cb4-910e-4b8313615101

## Why use it

On Windows, starting a program is slow: every new process is scanned by your
antivirus, and one machine with several scanners took 593 ms just to start `cmd.exe`.
An agent starts hundreds of processes a day. qx removes most of them.

| Without qx | With qx |
|---|---|
| Every `ls`, `cat` and `grep` starts a process. | 30+ common commands run **inside qx**: **0 to 2 ms** through MCP, no process at all. |
| `git`, `npm`, `pnpm` and `pytest` go through `cmd.exe`, a shell or a JS launcher. | qx starts the real program directly. Starting a pnpm script fell from 569 ms to 67 ms. |
| A failing build prints 5,000 lines and the agent reads all of them. | Output is cut to the part that matters. **Errors buried in the middle are kept**, and the full text is saved to a file. |
| One bad `rm -rf` or `git push --force` can ruin your day. | A built-in gate denies the catastrophic commands and logs the risky ones. |
| Secrets in command output end up in the model's context. | API keys, tokens and passwords are replaced with `***`. |
| Reading five files costs five model round trips. | `fs` reads, edits and searches files, and batches up to 32 operations in one call. |

## Quick start

You need 64-bit Windows 10 or 11 (x64 or ARM64). Git for Windows is recommended. In PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
qx setup all     # register qx with every agent you have installed
qx doctor        # check that each agent points at qx
```

Then restart your agent. Its shell and file tools are now backed by qx.

The installer downloads the latest release, checks its SHA-256 hash and needs no Rust. Every other
way to install (Command Prompt, Git Bash, a release zip, an offline PC, `cargo install`, a clone, a
fork) plus update and uninstall is in **[INSTALL.md](INSTALL.md)**, also in
[简体中文](i18n/INSTALL.zh-CN.md) · [日本語](i18n/INSTALL.ja.md) · [한국어](i18n/INSTALL.ko.md) ·
[Español](i18n/INSTALL.es.md) · [Português (Brasil)](i18n/INSTALL.pt-BR.md) · [Deutsch](i18n/INSTALL.de.md) ·
[Français](i18n/INSTALL.fr.md) · [Русский](i18n/INSTALL.ru.md) · [हिन्दी](i18n/INSTALL.hi.md).

`qx setup` only touches the qx entry in each agent's config. It keeps a backup next to
the file (`<name>.qx-bak`), and `qx setup --remove` takes qx out again. Add `--dry-run`
to see what would change first.

## Works with

| Agent | Set up with | Notes |
|---|---|---|
| Claude Code | `qx setup claude-code` | Also adds a hook, so its own Bash and PowerShell commands run through qx. |
| Codex | `qx setup codex` | Gets text-only replies, which is what Codex shows its model. |
| OpenCode | `qx setup opencode` | |
| DeepSeek Harness (dsh) | `qx setup dsh` | |
| Hermes | `qx setup hermes` | |
| pi | `qx setup pi` | Uses a small bridge extension. |
| Cursor | `qx setup cursor` | Adds qx to `~\.cursor\mcp.json`. Cursor has no command hook, so its own terminal tool is not redirected: the agent uses qx because of the server instructions. |
| oh-my-pi (omp) | `qx setup omp` | Adds qx to `~\.omp\agent\mcp.json` (or `PI_CODING_AGENT_DIR`) with a 10-minute timeout; this entry wins over the one omp imports from `~\.claude.json`. Tools show as `mcp__qx_run` and `mcp__qx_fs`. |
| Grok Build | `qx setup grok` | Adds qx to `~\.grok\config.toml` (or `GROK_HOME`). |
| Anything that speaks MCP | add `qx mcp` as a stdio server | [Details](#mcp-setup) |

## Use it from the command line too

```powershell
qx git status                           # runs git.exe directly
qx cargo test --quiet                   # failures and the final result, not 800 lines
qx npm run build                        # skips npm's slow start
qx -c "npm run build 2>&1 | tail -30"   # a shell line, when you need pipes
qx --raw <cmd>                          # untouched output
qx check "git push --force"             # ask the gate first: DENY
qx doctor                               # why is this machine slow?
```

## How fast is it

Measured on the author's machine (Windows 11, four antivirus products running), so
read these as an illustration. The benchmark is in the repo, so you can run it on yours:
`python scripts/bench_mcp.py <path to qx.exe> <repo>`.

| What | Time |
|---|---|
| A built-in command or any `fs` call through MCP (`ls`, `read`, `grep`, `glob`) | **0.2 to 1.7 ms** |
| `git --version` through qx, against the same call made directly from Python | **22.9 ms** against 27.2 ms |
| Starting a pnpm script, before and after qx's pnpm fast path | 569 ms down to **67 ms** |
| A venv console script (`hermes --version`), before and after the launcher bypass | 26 s down to **0.6 s** |
| `bash -lc "git --version"` (a login shell, which agents often use) | 63 s |

More numbers are in [Measured on one machine](#measured-on-one-machine-av-active).

## Is it safe

qx is meant to be on your agent's allow-list, so it carries its own gate. Before
every command it checks the line, including the text inside `cmd /c`,
`powershell -Command` and `bash -c`.

- **Denied:** deleting drive roots, Windows, Program Files or your home folder, `git push --force`,
  `curl ... | sh`, encoded PowerShell, SQL `DROP` and `TRUNCATE`, disk and boot changes.
- **Warned and logged:** `git reset --hard`, `git clean -f`, wildcard deletes, deleting outside the project.
- **File edits stay inside the project folder.** Symlink escapes are refused, `.git` is read-only, and
  overwriting a file you have not read is refused.
- **Nothing cut is lost.** When output is shortened, the full text is saved and the reply gives its path.

The gate reads the command line. It does not run a sandbox, so a script that does
something bad inside is not caught. [Trust & safety](#trust--safety-why-it-is-safe-to-auto-approve)
says exactly what it does and does not cover.

## Reference

- [How it works](#how-it-works): the built-ins, direct exec, shim bypass, output compaction
- [Trust & safety](#trust--safety-why-it-is-safe-to-auto-approve)
- [Build & install](#build--install) and [Usage](#usage)
- [MCP setup](#mcp-setup) for each agent, the [`run` and `fs` tools](#the-run-tool), [limits](#limits-and-shutdown)
- [Measured on one machine](#measured-on-one-machine-av-active), [the real bottleneck](#the-real-bottleneck), [design notes](#design-notes)
- [Tests, forks and contributing](#tests-forks-and-contributing) and [License](#license)

**Platform:** Windows 10/11 only. The crate builds elsewhere, but command lines are
routed through `cmd.exe`, PowerShell or Git Bash, and the agent configs live under
`%USERPROFILE%`.

## How it works


1. **In-process built-ins** — 32 common commands run inside qx with **zero process
   creation**: `pwd echo true false sleep clear cls ls dir cat type head tail wc grep
   sed mkdir rm del erase cp copy mv move touch which basename dirname realpath
   whoami hostname seq` (`sed` answers `sed -n 'A,Bp'` line ranges only).
   Anything a built-in does not reproduce exactly goes to the real tool instead:
   unknown flags, wildcards, `/x` arguments (cmd switches like `dir /b`, MSYS paths
   like `/tmp/x`), `tail -n +N`, `basename f .txt`, `echo -e`, `ls -lh`, `seq 1e3`,
   a `-c` window that is binary or not valid UTF-8, `sleep` over 10 s (a built-in
   cannot be killed by the call's timeout), `touch` on a read-only file, `del`,
   `erase` or `Remove-Item` without `-Force` on a read-only file, `Move-Item` to a
   name ending in a slash or `\.` that is no folder, and
   `cp -r` over a tree holding a symlink or junction. `head -c N`/`tail -c N` read
   one byte window from the file instead of starting a tool.
   `grep` answers `-i -n -l -r -v -q -c -A/-B/-C -F -e PATTERN --include=*.ext` with
   literal patterns and hands every other shape (regex metacharacters, stdin, binary
   or over-32 MiB files, more than 20k files) to the real `grep`, so the line list is
   never guessed.
   A recursive scan visits the whole tree the way GNU grep does, `.git` and
   `node_modules` included; `fs grep` is the call that skips them.
   `dir type del erase copy move` run through `cmd.exe` when no executable of that
   name exists, or when a `/switch` is given. There, and for `rmdir /s`, any other
   argument given in `args` is one path: its `/` becomes `\`, and `,`, `;` or `=`
   inside it do not split it. One on its start or end parts it from the next, as in
   cmd, unless something of that very name is there. A typed line that gives one of
   these commands, `rmdir` or `rd` a `,`, `;` or `=`, quoted or not, goes to its
   shell exactly as typed.
   `where` is always the real `where.exe`; `which` prints the first PATH hit.
   `rm` refuses drive roots, your home directory, and the current directory.
   When a built-in declines and no `name.exe` is on PATH, qx resolves the name
   from Git for Windows' `usr\bin` (`wc`, `grep`, `sed`, `awk`, `find`, `sort`,
   `cp`, `mkdir`, …), so
   `wc -L a.txt` or a POSIX line that reached `cmd` still answers instead of
   failing with "command not found"; only the coreutils Git actually ships are
   eligible, and the error message says when a declined built-in had nowhere to go.
   Two names need care: System32 ships a `find.exe` and a `sort.exe` that take
   different switches, so `find src -name x` and `sort -n` pick Git's binaries
   while a switch-less `sort`/`find` keeps whatever PATH resolves first.
2. **Direct exec** — `qx git status` calls `git.exe` directly. No `bash`, no login
   profile, no `cmd.exe` in between. Node targets also get a persistent
   `NODE_COMPILE_CACHE` (Node 22+), which cuts repeat CLI startup by ~20%.
   `QX_NODE_CACHE=off` disables it.
   A quoted argument does not force a shell: `qx -c 'grep -n "fn main" src'` is
   tokenized here and still runs in-process. See 4 for what does need a shell.
   Python startup is mostly `.pth` hooks. By default qx-launched Python skips
   `pip_system_certs` (which imports all of pip to inject system certs) and
   pynvml's warning-only finder, and keeps system-cert injection through a lazy
   truststore shim (`tls`, ~3x faster start). `QX_PYTHON_FAST=1` is fastest but
   disables that injection; `QX_PYTHON_FAST=off` runs the hooks untouched.
   With no locale named, Git looks through every Windows locale each time it starts. For reads that search no
   text (`status`, `rev-parse`, `ls-files`, `log --oneline`, `diff --stat`) qx sets `LC_CTYPE=C.UTF-8`, what Git
   hands its own helpers then. Such a call is 6 to 10 ms faster on GitHub's Windows runners (`git status --short`
   over MCP: 25.1 to 15.9 ms). Only on PCs with code page 1252 (English, western Europe): elsewhere Git would compare names
   without case differently. A `LANG`, `LC_ALL` or `LC_CTYPE` of yours, or `QX_GIT_LOCALE=off`, leaves Git as it was.
3. **Shim bypass** — resolves the real binary behind Windows launchers:
   - `Git\cmd\*.exe` and `Git\bin\git.exe` → `Git\ucrt64\bin\*.exe`, `mingw64` before
     Git 2.56.0 (the child's PATH gets that folder and `Git\usr\bin` first, so hooks that need `sh` still run)
   - `npm.cmd` / `npx.cmd` / `pnpm.cmd` / `yarn.cmd` → `node.exe` + JS entrypoint
   - **any** pip/distlib or uv console-script launcher (`pytest.exe`, `black.exe`,
     `hermes.exe`, …) → `python.exe <launcher.exe>`. Those launchers are a stub
     with a stored zip appended; running the interpreter on the launcher is
     exactly what the launcher itself does after one more process creation, so
     `sys.argv[0]` and `sys.path[0]` still are the launcher. The interpreter
     comes from the launcher's shebang line, so it works for stubs in any
     `Scripts` directory, venvs included. No allow-list, no module guess.
   - a venv's `Scripts\python.exe` → the base interpreter with
     `__PYVENV_LAUNCHER__` set, which is the same session (`sys.prefix`,
     `sys.executable` and `sys.path` are unchanged) with one process fewer.
     Skipped when `PYTHONHOME` or `__PYVENV_LAUNCHER__` is already set, when the
     venv is older than 3.11, or with `QX_PYTHON_VENV=off`.
   - **npm run/test/start fast path** - reads the nearest `package.json` and runs
     the script directly, skipping npm's ~100 ms JS CLI startup. Local
     `node_modules\.bin` dirs are on PATH, lifecycle env is set, and stdout is
     the script's own (no npm banner). `pre<name>` / `post<name>` hooks run in
     npm's order, each with its own `npm_lifecycle_*` env, stopping at the first
     failure; `npm_command`, `npm_config_user_agent`, `npm_execpath` and `NODE`
     match real npm (not exported: the resolved `npm_config_*` values, `COLOR`).
     Anything unusual - workspaces, `script-shell`, relevant `npm_config_*`
     overrides, scripts that read `npm_*` vars, or flags/args outside a strict
     allowlist - falls back to real npm. Each step also skips `cmd.exe`: when the
     script is a plain command (no shell syntax, no `cmd` internal, and its
     program resolves to a real executable) qx execs it directly, unwrapping a
     stock `.bin` shim to `node`. `a && b`, `echo hi`, an unknown program, or a
     shim that contains script logic keep npm's shell.
   - **npx local-bin fast path** - `npx <declared local tool>` runs the local bin
     directly instead of spawning npx; anything that might download falls back.
   - **pnpm run/test/start fast path** - same idea for pnpm, which pays even more
     startup than npm (~500 ms vs ~60 ms here). It only fires for a project that
     pins itself (`packageManager: pnpm@<version>`), has no `pnpm-workspace.yaml`
     in the root or any ancestor, no `workspaces` key, no `pre`/`post` script,
     and no `.npmrc` key pnpm would honor differently (`shell-emulator`,
     `enable-pre-post-scripts`, and the keys that change how npm runs scripts,
     such as `script-shell` and `ignore-scripts`). Scripts see
     `PNPM_SCRIPT_SRC_DIR`, `npm_package_json`, `INIT_CWD`, `npm_execpath`,
     `npm_node_execpath`, `NODE`, and - when node's version is known -
     `npm_config_user_agent = pnpm/<version> …`. Everything else goes to pnpm.
   - **generic `.cmd` parser** — reads a stock npm/Scoop-style shim, extracts the
     `%~dp0` target, and runs `node + script` or the target `.exe` directly.
     This covers every npm-installed CLI: eslint, prettier, jest, vitest, next,
     vite, playwright, turbo, nx, prisma, tsc, tsx, and anything else. Only the
     exact stock shapes are unwrapped: a `.cmd` that also sets a variable, `cd`s,
     branches, or passes node flags is script logic, so it runs through `cmd.exe`
     as written.
   - **explicit paths** (`./node_modules/.bin/tsc`, `bin\x.cmd`) resolve against
     the call's `cwd`, try PATHEXT before the bare name, and never run an
     extensionless file (a `sh` script, os error 193).
   - `.ps1` → `powershell -NoProfile -ExecutionPolicy Bypass -File`
   - `program: powershell` gets `-NoProfile` added (a profile costs 300+ ms and
     can print into the output); `QX_PS_PROFILE=1` keeps it.
   - a **cmdlet as `program`** (`Get-ChildItem src`) runs through PowerShell with
     each argument passed as a single-quoted literal, so `$var`, quotes and
     redirection inside arguments are never re-evaluated.
4. **Shell-free command strings** — qx reads the line itself and starts the
   programs in it. That covers quotes and escapes, `;` `&&` `||`, several lines,
   `cd <dir>`, `*` and `?`, `2>&1`, `> file`, `>> file`, `/dev/null`, `<<'EOF'`
   bodies, and pipes into `head tail grep wc sed cut sort uniq tr cat` (run inside
   qx) or `rg`, `findstr` and `jq`. Words are read by the rules of the shell that
   would have run the line. Loops, `$(…)`, most variables and anything qx is not
   sure about go to the real shell, unchanged and before any step has run.
   `powershell -Command "… $_ …"` runs that script once, as written, on a warm
   PowerShell: no outer shell gets to expand its `$_` first, and a program
   it runs reports its own exit code (`powershell.exe` makes any failure 1). In a
   line for Bash, a Git Bash path (`/c/Users/x`, `--out=/c/x`) reaches a Windows
   program as `C:/Users/x`, and Git's own `tar`, `curl` and `find` come before
   those of Windows, both as in Bash. A stage may hand up to 256 MiB to the next;
   past that the step fails instead of passing on a part. Leading `NAME=value` words (`CI=1 npm test`,
   `RUST_BACKTRACE=1 cargo test`, `A="x y" make`) become the child's environment
   instead of failing in `cmd.exe`; the guard still judges the whole line. The prefix goes to
   that child (and to built-ins) only: qx's own environment, including its `QX_*`
   switches, is never modified.
5. **Output compaction for LLM readers** — strips ANSI, collapses repeated
   lines, keeps head + tail of large output, and **rescues error/warning lines
   from the omitted middle** so a buried failure is never lost. Default 200
   lines (80 head / 60 tail). Language-aware profiles shrink common noisy
   commands further:
   - `cargo test` / `pytest` / `jest` / `vitest` → failures + final result
   - `cargo build` / `tsc` / `vite` / `webpack` → errors/warnings + summary
   - `git status` / `git diff` → branch, changed files, hunks
   - `go test -v` → failing tests with their log lines, no `=== RUN` chatter
   - `rg` / `grep` → matches grouped per file, shown breadth first (25 per file, 380
     lines overall with the file names): every file shows its first match before any
     shows a second, a line that defines the searched name (`pub fn foo`, `class Foo`,
     `let mut foo`, or `foo = 1` in a config file) comes first in its file, repeated
     lines fold to one `(xN)` line, and a capped file still shows its true count. `rg`
     without line numbers works too
   - `find` / `git ls-files` / `rg -l` / `rg --files` → lossless
     `dir/{a,b,c}` grouping
   - Python tracebacks and Node stacks → traceback + exception, not logs
   - JSON → minified when it saves bytes
   The profile follows the real command, not the wrapper: `cd app && CI=1 npx tsc
   2>&1 | tail`, `time uv run pytest`, `pnpm exec eslint .` are digested as `tsc`,
   `pytest`, `eslint`. Build/test/traceback digests also drop the working
   directory from located paths (3+ hits, with a one-line note).
   A digest steps aside, leaving only plain compaction, when it cannot be
   faithful: the command asked for another format (`--json`, `--message-format=json`,
   `--junit`, `-v`/`--verbose`, and `--nocapture`/`-s` on a passing run);
   `git status -s`/`--porcelain` or any line it does not know; `git log` with
   `-p`, `--date`, `--summary` and similar; combined or conflict `git diff`; unittest
   output; a pipeline whose later stages are not `head`/`tail`/`tee`/`cat`. Digests
   keep `npm warn` lines, webpack `WARNING in` blocks, pytest/vitest summary lines
   and a Python exception whatever its class is called. A compacted reply also
   reports `truncated` when a single over-long line was cut.
   Over budget, runs of 8+ lines that differ only in digits (progress counters)
   keep their first and last line plus a count; error lines are never collapsed.
   **Nothing cut is gone for good:** when output is truncated, the full redacted
   text is saved to `%TEMP%\qx-spool\` (newest 40 kept) and the reply starts with
   `[qx] full output: <path>` (also `full_output` in the structured fields; the
   CLI prints it on stderr), so the agent can grep it instead of re-running the
   command. Noise-only digests (`git status`, grouped path lists) are not spooled.
   `--raw` / MCP `mode: "full"` always returns the untouched text.
6. **MCP server** - `qx mcp` speaks MCP over stdio and exposes `run` (commands)
   plus `fs` (read, write, edit, glob, regex grep, list, stat). Claude Code
   starts it once and never spawns anything per built-in command. Results carry
   structured fields (`exit_code`, `duration_ms`, `truncated`, `full_output`,
   `redactions`, `guard_warning`, `profile`, `omitted_lines`); a field at its
   default (`truncated: false`, `redactions: 0`, `full_output: null`, empty
   `stderr`, ...) is left out, while `exit_code` and `stdout` are always there.
A non-zero exit is a result, not a tool error, for every client (Claude Code would show a red error and cancel parallel siblings for a grep with no match); QX_EXIT_ERROR=1 restores the error flag.
   Up to 8 processes run in parallel (`QX_MCP_WORKERS`); `fs` calls and in-process built-ins never wait for a process slot, so independent
   commands do not queue behind each other. `fs` greps scan files across
   `QX_FS_THREADS` workers (default CPUs/2, capped at 8). Notifications
   (no `id`) are never answered or run;
   `notifications/cancelled` stops the matching running call (it reports as
   timed out), also while the call still waits for a worker slot; ping and
   cancel are answered even when every slot is busy. `args` must be an array of strings (anything else is an error,
   not a different command) and `timeout_ms` (also as `"5000"`) is clamped to 1 s-1 h. dsh's own names `workdir` and `timeoutMs` are accepted too. A command still running when `timeout_ms` (at most 270 s, below dsh's 300 s tool limit) ends is **not killed**: it becomes a background job and the reply names its id (`run {job:"j1", wait_ms:60000}` waits, `{job:"j1", kill:true}` stops it, `{job:"list"}` lists; `background:true` starts one at once; `kill_on_timeout:true` or `QX_PROMOTE=off` restore kill-on-timeout). A non-zero exit is a result, not a tool error, for every client (`QX_EXIT_ERROR=1` makes it one). A call without `cwd` runs in the project folder or the `@cd` folder, else the last `cwd` a call named, else the server's own folder. There is a project folder only under Claude Code, and only when `CLAUDE_PROJECT_DIR` and the folder the server was started in are the same folder once links are resolved. Under it `@cd <dir>` is refused (agents share the server, so it would move their calls too), and the reply to a call without `cwd` names the folder used, also when it is an error or starts a job, unless no call has named another folder and the repository has no linked worktrees. Without a project the reply of a command that ran, or started as a job, and of an `fs` call that succeeded names it. A refusal to write outside the folder names the folder itself. A pinned or project folder that is gone is an error. A relative `cwd` on a `cmds` or `ops` item starts at the folder of the call.
7. **Diagnostics** - `qx doctor` measures process-creation latency and names the
   antivirus products fighting over every spawn. `QX_TRACE=1` prints the phase
   timings of a run (spawn, wait, kill window, taskkill, reap) to stderr, so
   "why did that take a second" has an answer instead of a guess.
8. **Bounded, clean execution** - captured output is capped at 16 MiB per stream,
   timeouts terminate the whole process tree (also for `--timeout` on a live
   stream), a Windows job object kills that tree if qx itself dies, a piped CLI
   stdin is passed on to the child (MCP children get none), and children receive a
   deduplicated PATH with a valid PATHEXT. That prevents the Windows
   environment-block truncation that makes `cmd /c tool` answer
   "not recognized". Built-in `head`, `tail`, and `wc` stream files instead of
   loading them whole; `cat` marks truncation at 32 MiB.

Set `QX_NO_BUILTINS=1` to disable all built-ins and always exec the real binary.

## Trust & safety (why it is safe to auto-approve)

qx is meant to be allow-listed in Claude Code (`Bash(qx:*)`, `mcp__qx__*`). That
removes Claude's own confirmation prompt, so qx enforces its own gate before
every command — including built-ins and shell wrappers.

**What the gate is not:** it reads the command line, not what the command goes
on to do. A script file (`python cleanup.py`, `npm run reset`, a `.bat`), a build
step, or inline code that computes its target (`python -c "import shutil;
shutil.rmtree(...)"` is a *warning*, not a block) runs whatever it contains. It
is a heuristic safety net against the common destructive one-liners, not a
sandbox. If an agent may run arbitrary scripts, keep your client's own approval
prompts, or use `QX_GUARD=strict`, which turns every warning into a block.

**Deny** (CLI exit 126, MCP `isError`):
- `rm`/`del`/`rd` of drive roots, `C:\Windows`, Program Files, your home (or a
  parent such as `C:\Users`), the current directory, or a parent of it; the same
  paths as `mv`/`move` sources, `C:\*`, and `find <root> -delete` / `-exec rm`
- `wsl --unregister`
- `git push --force` (override with `QX_ALLOW_FORCE_PUSH=1`)
- `curl ... | sh`, `wget ... | bash`, `Invoke-Expression`, encoded PowerShell
- SQL `DROP`, `TRUNCATE`, or `DELETE`/`UPDATE` without `WHERE`
- disk/boot changes: `format`, `diskpart`, `bcdedit`, `vssadmin delete`, `cipher /w`
- registry/service/scheduled-task deletion, local-admin creation, force-killing
  critical Windows processes

**Warn + audit** (still runs): `git reset --hard`, `git clean -f`, branch
deletion, wildcard deletion, `find -delete` / `-exec rm`, deleting outside the
workspace, package publish, inline code that deletes, or that starts a process.
A Python call with its whole command written out in plain text
(`subprocess.run(['git', 'status'])`, `os.system('dir')`) is judged as that
command instead. It still warns when the command has a backslash, `$`, `%` or
`{}` in it, since a shell or Python may run something else; when it starts a
shell or interpreter that reads its commands from stdin (`bash`,
`timeout 60 python -`); and when the code may give `os` or `subprocess` another
name. `exec` on a SQLite handle that the code opens itself is not a process,
unless the SQL written there is a `DROP TABLE`, `DROP DATABASE` or
`DROP SCHEMA`, a `TRUNCATE`, or a `DELETE` or `UPDATE` without `WHERE`.

**Shell wrappers are inspected recursively** - the payload of `cmd /c`,
`powershell -Command`, and `bash -c` is analyzed as if typed directly, with the
`\"` and `\$` the outer shell removes already undone.
`env`, `xargs`, `timeout`, `nohup`, `sudo`, `doas`, `wsl`, `command`, and `exec`
are peeled back too, so `sudo rm -rf /` is judged as `rm -rf /`. Paths are
expanded before checking: `~`, `%VAR%`, `$env:VAR`, and `$HOME` all resolve to
the real location, and relative paths (`..\..\Windows`) resolve against the
working directory even when no `cwd` is given. Any attempt to set `QX_GUARD`,
`QX_REDACT` or `QX_ALLOW_*` inside a command is denied.

**Built-in file tools refuse to nest a directory in itself** (`cp -r d d/sub`,
`mv d d/sub`), and `mv` only falls back to copy+delete across volumes, so a
locked or non-empty target errors instead of merging trees. `mv` refuses two
names of one file, and a link moved onto what it points to, as GNU's does.
A `cwd` that is not
a directory is an error rather than silently ignored. The MCP server answers
malformed input (bad JSON, invalid UTF-8, batches) and survives a panicking
handler.

**qx `fs` mutations are workspace-confined** (reads, globs, greps and listings may go anywhere, like the dsh read tool): every path is resolved against
the call's folder (`cwd`, required for a relative write or edit), symlink/junction escapes are refused, `.git`/`.hg`/`.svn`
metadata is read-only, and `write` over an existing file requires a prior qx read of the same
version. Existing files are replaced through a temporary file in the same
directory followed by an atomic rename (and an fsync, matching dsh's local
backend); new files use a no-replace publication. qx cannot enforce dsh's
sandbox modes, so the native dsh `read`/`write`/`edit` tools remain
authoritative for sandbox escalation, images, and any path outside `cwd`. qx
grep takes a regex (the `regex` crate; a pattern that is not valid regex is searched as text and the reply says so); `literal:true` forces text. `edit` needs no prior read: its exact, unique match is the safety check. **Batching saves model round trips** (each is a full LLM turn, far costlier than the 2 ms the tool takes): `fs {ops:[{op,...},...]}` runs up to 32 operations in order with a shared `cwd` (a failed write/edit stops the rest; reads keep going), `{op:"read", paths:[...]}` reads or stats many files, and `{op:"edit", path, edits:[{old_string,new_string,replace_all?},...]}` applies several edits to one file atomically. Plain PowerShell `Get-Content`, `Test-Path`, `Start-Sleep` (≤10 s) and `Write-Output/Write-Host` lines run in-process in about 1 ms instead of 50-90 ms; any parameter qx does not know falls through to the real cmdlet.

**Credential egress** is scoped to actual network clients and inline network
code. A commit message that merely mentions `.env` or `curl` is not blocked;
`cat .env | curl -d @-` is.

**Secret redaction** - API keys, tokens, passwords, and private-key blocks become
`***` in captured and MCP output (a quoted value is masked whole, spaces and
`;` included; PGP key blocks too). Values that are plainly code or prose
(`std::env::var(`, `Option<String>`, `pub token: String`, `error: invalid
secret: expected 32 bytes`) are left readable. A human at a TTY sees raw output
unless `QX_REDACT=1`. `fs` replies are not redacted: they return file contents as written, so a secret in a file you read is shown.

**Audit** - every warning or block is appended to
`%LOCALAPPDATA%\qx\audit.jsonl`; review with `qx audit`. Set `QX_AUDIT=1` to log
every command. The file rotates to `audit.jsonl.1` at 5 MiB.

```powershell
qx check "rm -rf C:\"      # DENY
qx check "git status"      # ALLOW
qx check "git push --force" # DENY
qx audit 20
```

`QX_GUARD=strict` turns warnings into blocks. `QX_GUARD=off` disables the gate —
only with the user's explicit decision. `QX_ALLOW_ROOTS=C:\a;C:\b` marks extra
directories where deletion is routine.

## Build & install

[INSTALL.md](INSTALL.md) lists every way to install qx. To build from a clone:

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

`deploy` copies the running build to the canonical `%CARGO_HOME%\bin\qx.exe`
(else `%USERPROFILE%\.cargo\bin\qx.exe`), and is safe to run while MCP servers
are using it: Windows lets a running image be renamed, so the old copy is moved
aside to `qx.exe.old-<ms>` and the new one takes its place. Running clients keep
the old file until they exit; `qx deploy` reports the aside path, and the next
deploy sweeps it. `--to <path>` installs somewhere else, `--dry-run` says what
it would do without writing. One canonical binary and one path in every client
config is what keeps clients from drifting onto stale builds.

## Usage

```powershell
qx git status
qx cargo test --quiet
qx python -m pytest -q
qx npm run build                        # skips npm's CLI startup
qx npx tsc --noEmit                     # local bin, no npx process
qx -c "npm run build 2>&1 | tail -30"   # shell string when you need pipes
qx --raw <cmd>                          # no compaction
qx --stream <cmd>                       # live output (default on a TTY)
qx which npm                            # show the real binary / shim bypass
qx near src/raed.rs                     # existing paths close to a missing one (exit 1: none)
qx doctor                               # why is this machine slow?
qx gain                                 # savings report (QX_STATS=off stops recording)
qx gain --by client                     # the same, one row per agent CLI
```

`qx gain` counts two kinds of non-zero apart. *qx errors* are calls qx refused or could not do (bad
arguments, a missing file, the guard); *exit codes* are commands that ran and exited non-zero, which is
their own result. `--json` has them as `tool_errors` and `nonzero_exits` (`failed` is the sum).

`qx gain` leaves qx's own benchmark traffic out of its totals and its `--line` summary. Every
ledger row names the client that made the call when qx knows it (`claude-code`, `codex`, `omp`, `pi`,
and so on, taken from `QX_CLIENT`, then the client's own name, then `CLAUDECODE=1`), and a run started
with `QX_CLIENT=bench` is filed as `bench`: set it when you benchmark or test qx (`scripts/spawn_ab.py`
does; the other scripts keep their calls out of the ledger with `QX_STATS=off`). `--by client` prints one row per client with its
calls, bytes in, bytes out and percent saved, `bench` last; `--all` counts the bench rows in the
totals too. Rows written before the client was recorded name none: `--by client` lists them as
`unknown`, and they stay in the default totals.

Flags: `--max-lines`, `--head`, `--tail`, `--timeout SECS`, `--cwd DIR`,
`--shell cmd|bash|powershell`, `--capture`. `auto` picks the shell that can parse
the line, judged on the text outside quotes: PowerShell for `$x = 1`, `[T]::Method()`, `try { }`, `& $exe`, `@'…'@`
and `Verb-Noun` cmdlets (no profile, UTF-8 output, exit code preserved); Git Bash
when a pipeline or redirect runs a POSIX utility (`ls cat head tail wc grep sed awk
uniq xargs …`), or when `find` or `sort` has options only the POSIX tool knows (`find . -name x`, `sort -k2`)
and Bash can start every program on the line; otherwise cmd. `find /c`, `sort /r` and `timeout /t` get the Windows
tool even when Git's come first on PATH. A PowerShell line also finds Git's tools (`| tail -3`), last on PATH. A cmd
line over 8,000 characters fails with a message naming the limit. PowerShell 5.1 has no
`&&`/`||`, so those stay on cmd.

Children never prompt: stdin is empty, PowerShell runs `-NonInteractive` (so
`Read-Host` fails fast instead of hanging), and git gets `GIT_EDITOR=true`,
`GIT_SEQUENCE_EDITOR=true` and `GIT_TERMINAL_PROMPT=0`. Elevation requests
(`Start-Process -Verb RunAs`, `runas`, `gsudo`) are blocked — an agent cannot
answer a UAC prompt.

Exit code and stdout/stderr are passed through unchanged (compaction aside).

A failed command whose output says a path does not exist (`No such file or directory`,
`cannot access`, `Cannot find path`, `ENOENT`, `pathspec ... did not match`) gets one more line after
the output for each of the first two such paths that have something close to them:
`[qx] src/raed.rs not found; did you mean: src/read.rs`. Close means a typo, another extension or
another folder. The search covers the git work tree around the nearest folder that exists (the folder
itself outside git), skips what `fs glob` skips and stops at 50,000 files. The line also reaches
the output of omp's own `bash` (through `qx squeeze`), the `run` tool's reply, and omp's `read` errors
(as `Did you mean: ...`). `qx near <path>` prints the same paths, one per line.

## MCP setup

### One command: `qx setup`

With qx installed ([INSTALL.md](INSTALL.md)):

```powershell
qx setup all              # or: qx setup claude-code opencode
qx doctor                 # [install] and [clients] show what each CLI points at
```

`qx setup` edits each client's own config in place and nothing else: every byte
outside the qx entry is preserved, so comments, key order and trailing commas in
a hand-edited file survive. It backs the old file up next to itself as
`<name>.<ext>.qx-bak`, writes a temp file and renames it over the original, so a
crash cannot leave half a config. When a file's shape is not one qx recognises
(a legacy key, a flow-style table, an unexpected nesting) it refuses that client
and prints the snippet to paste instead. `--dry-run` prints what would change;
`--remove` deletes the qx entry and leaves everything else.

Each client editor keeps the `env` keys the existing entry already had and sets
`QX_CLIENT` so the server knows which tool names and output shape to use.

### Claude Code

```powershell
claude mcp add --scope user qx "$env:USERPROFILE\.cargo\bin\qx.exe" mcp
```

`qx setup claude-code` also adds a `PreToolUse` hook to `~\.claude\settings.json`
(`qx hook claude`, matcher `Bash|PowerShell`), so the commands Claude gives its own
Bash and PowerShell tools run through qx without the model typing `qx`:
`cd src && cargo build` becomes `cd src && qx cargo build`. A part whose output goes
straight back to the model gets `qx` when qx resolves its program. A part that feeds a
pipe, a file, a loop, a subshell or a group gets `qx --stream` (output passed through
untouched), and only where qx starts the program faster than the shell: Python,
npm/npx/pnpm scripts, rustup tools, PowerShell. `timeout N` becomes `--timeout N`,
or the tool's own limit when that is shorter.
Shell builtins, servers and watchers, background calls, the commands inside
`$(...)`, and arguments Git Bash would rewrite for its own tools (`sed -n '/x/p'`) stay
as written, and so do lines that define functions or aliases (`eval`, `source`,
`Set-Alias`) and qx's own command names (`which`, `check`). A command a `deny` or `ask`
rule names is left alone, so the rule still sees it, and any `Read`, `Edit` or `Write`
deny or ask rule turns rewriting off (Claude Code holds `cat .env` to them, not `qx cat .env`).
Claude Code checks `allow` rules against the rewritten line, so outside `bypassPermissions`
a line is only rewritten when allow rules approve it both before and after: with
`Bash(qx:*)` and `Bash(git status:*)` allowed, `git status` becomes `qx git status`, while
`git push` keeps its prompt and a read-only `ls` keeps its free pass. Add `Bash(qx:*)` and
your usual allow rules to get rewrites outside bypass mode. Rules come from `~\.claude`,
`CLAUDE_CONFIG_DIR`, `CLAUDE_PROJECT_DIR` and every parent of the cwd. A settings file that is
not valid JSON(C) turns the hook off.
Inside Claude Code (`CLAUDECODE=1`), output that fits the Bash tool's own limit
(`BASH_MAX_OUTPUT_LENGTH`, 30000 characters) is never trimmed; test, build and
status digests still apply.

Claude Code starts a hook written as one command string (shell form) through Git Bash,
about 90-130 ms on every run, and hooks run on every tool call. `qx setup claude --fast-hooks
[--dry-run]` rewrites the shell-form hooks in `~\.claude\settings.json` that Git Bash would
have run as a plain native program: plain words and quoted strings (no `$VAR`, `~`, pipe,
`;`, `&&`, redirect or glob), a program that Git Bash finds outside its own install and that
is not a script or a builtin (`bash`, `find`, `sort`, `curl`, `echo` stay in the shell), and
no POSIX path argument (`/c/x`) that Git Bash would rewrite. Each becomes
`qx hook exec [--never-block] -- <program> ...`: qx starts the program without a shell, in the
environment Git Bash would have given it (`PATH` with Git's `ucrt64\bin` or `mingw64\bin` and `usr\bin` first,
`HOME`, `MSYSTEM`, ...), and exits with its code. A trailing `|| exit 0` or `|| true`
becomes `--never-block`, which exits 0 whatever the program does. Every other byte of the
file stays as it was. The file as it was before the conversion is kept as
`settings.json.fast-hooks.qx-bak`; `qx setup claude --remove` gives the converted hooks their
shell form back (every word double-quoted). `qx doctor` lists the hooks still in shell form,
with the reason, under `[claude hooks]`.

### Codex

`qx setup codex` writes `[mcp_servers.qx]` into `%CODEX_HOME%\config.toml`
(default `~\.codex\config.toml`), with `startup_timeout_sec = 20` and
`tool_timeout_sec = 600`, plus a `[mcp_servers.qx.env]` subtable holding
`QX_CLIENT = "codex"` and any keys you already had. When a server sends
`structuredContent`, Codex shows the model only that (JSON-escaped), so qx sends
Codex the text view alone. The block is edited line by line, so comments and
every other table in the file survive; a flow-style `mcp_servers = { … }` table,
or an inline `env = { … }` in the qx table, is refused with a paste-ready block
instead (`--remove` still works on it).

### Grok Build

`qx setup grok` writes `[mcp_servers.qx]` into `~\.grok\config.toml` (or `%GROK_HOME%\config.toml`)
with the same line editor as Codex, and `QX_CLIENT = "grok"` in its env table. That variable matters:
Grok's agent daemon gives the MCP client name `Cursor`, so without it its calls are filed as `unknown`.
No timeouts are written, Grok's own are long enough. Grok itself cuts an MCP reply at 20,000 bytes;
`[mcp] max_output_bytes` in the same file raises that.

### OpenCode

`qx setup opencode` edits `~\.config\opencode\opencode.json` (or `.jsonc`) in
the shape the file already uses: OpenCode V2 keeps servers under `mcp.servers`
(qx sets `codemode: false` so its tools are listed directly, and a 600 s
execution timeout); OpenCode V1 lists them directly under `mcp` (qx writes
`type`, `command`, `environment` and `enabled`). A new file gets the V2 shape.
By hand, OpenCode V2:

```powershell
opencode mcp add qx --global -- "$env:USERPROFILE\.cargo\bin\qx.exe" mcp
```

Keep
`"qx_*": "allow"` in the permission block so the agent never stops for a qx
approval. Restart OpenCode after replacing `qx.exe`: a running MCP process
holds the old executable image until it is restarted.

An OpenCode plugin that hooks tool calls and starts a process synchronously
there (`execFileSync`, `execSync`, `spawnSync`) makes every qx call wait for
that process. `qx doctor` lists such plugins from `~\.config\opencode\plugins`
and `plugin` under `[opencode plugins]`, skipping one that returns early for
every tool but its own (`if (input.tool !== "bash") return`).

### DeepSeek Harness (dsh)

`qx setup dsh` rewrites the `mcp-qx` item in `$DSH_HOME/cordis.patch.yml`:
`config.command` becomes the canonical `qx.exe` (with `/` separators, as dsh
expects) and `config.env` gains `QX_CLIENT: dsh`, keeping the keys you already
had. Every other line stays byte-identical; a flow-style `env: { … }` is refused
with the block to paste. After a successful dsh install it also deletes
`$DSH_HOME\bin\qx*.exe` copies that no `cordis.patch.yml` under `$DSH_HOME`
references — one canonical binary is enough now that `qx deploy` can replace a
file that a running server still holds.

Doing it by hand looks like this:

```yaml
- insert:
    - id: mcp-qx
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: qx
        transport: stdio
        command: C:/Users/<you>/.cargo/bin/qx.exe
        args: [mcp]
        env:
          QX_CLIENT: dsh
          QX_PYTHON_FAST: tls
        toolCallTimeoutMs: 300000
        failOnStartupError: true
```

The model sees `mcp__qx__run` and `mcp__qx__fs`. qx also sends MCP server
instructions, so dsh injects the routing rule into the system prompt
automatically: qx first for commands, read/glob/grep and guarded
mutations; native dsh tools only for images or for sandbox
escalation. Restart dsh after changing the `command` path.

### Hermes

`qx setup hermes` writes a `qx:` child under `mcp_servers:` in
`%HERMES_HOME%\config.yaml` (default `%LOCALAPPDATA%\hermes\config.yaml`):

```yaml
mcp_servers:
  qx:
    command: 'C:\Users\<you>\.cargo\bin\qx.exe'
    args: [mcp]
    env:
      QX_CLIENT: hermes
    timeout: 600
    connect_timeout: 60
```

Other servers and every other top-level key are left byte-identical. Hermes
reports the SDK's default `mcp` as its client name, so `QX_CLIENT: hermes` is
what selects its profile: qx then keeps the text output and puts only metadata
in `structuredContent` (Hermes prints both copies). Two things to know: Hermes
ignores MCP server instructions, so the routing rule has to live in its own
prompt, and if `tool_search` is set to `auto` the qx tools may not be exposed at
all — set it so they are.

### pi

`qx setup pi` reads pi's own `package.json` version and picks the right half:

- **pi 0.99 and later** - its built-in MCP client: `~\.pi\agent\mcp.json` gets
  `mcpServers.qx` with `command`, `args: ["mcp"]`, `env.QX_CLIENT: "pi"`,
  `exposure: "direct"` and `timeout: 600`.
- **pi before 0.99** (0.85 is what ships today) - pi has no MCP support at all,
  so the setup writes a small extension: `~\.pi\agent\extensions\qx.js`, plus
  `qx\bridge.js` and a `package.json` marking that directory as ESM. The bridge
  speaks stdio JSON-RPC to `qx mcp` (spawned lazily, respawned if it dies, an
  aborted call sends `notifications/cancelled`) and the extension registers
  `mcp__qx__run` and `mcp__qx__fs` with the parameter shapes qx expects.

`node integrations/pi/smoke.mjs <path-to-qx.exe>` exercises the bridge against a
real server and prints `pi bridge ok`.

### oh-my-pi (omp)

Besides the MCP entry, `qx setup omp` writes `~\.omp\agent\extensions\qx.js`, which runs after omp's
own tools and never replaces them. Big `bash` results go through `qx squeeze`, big data-file reads
(`.json`, `.log`, `.csv`) through `qx cat` (not when the conversation already holds a read of that
file, which omp would blank in favour of the digest), and a `read` of lines the model was already sent
from an unchanged file (same `[path#hash]` header, within its last 100 tool results) comes back as a
one-line note instead of the text. What the model holds is read from the messages omp is about to
send, so a result omp blanked or shook out, another extension cut down, or a `/clear`, `/new`, branch or
compaction dropped is sent again, and a note whose lines leave the conversation later (a compaction
summarizes them but keeps the note) is sent as the text it replaced. omp keeps the note, not that
text, in the session file, so after a restart (`omp -c`, `/resume`) a note whose lines are gone is
sent as "lines ... were sent earlier and are no longer in this conversation; read `<path>` again to
get the text" instead, and so is one qx lost track of. A read with the same path and
selector as the one holding the lines (and a whole-file read of a path read in ranges) always returns
the text, because omp would otherwise replace the older read with the note. Reading a noted file again
right away returns the text too. Each agent, subagents included, keeps its own memory.
`QX_READ_MEMORY=off` turns the note off, the same switch as for the repeat-read notes of `qx fs read`.

### The `run` tool

`run`:

| field | meaning |
|---|---|
| `command` | the plain line, as typed in a terminal; pipes, redirects and `&&` work |
| `program` + `args` | direct exec, for inline code (`python`, `-c`, code). A shell as `program` beside a `command` means `shell` |
| `shell` | `auto` (default), `cmd`, `bash`, `powershell` |
| `cwd` | working directory; leave out for the default folder (above) |
| `timeout_ms` | default 120000, 1000 to 3600000; the call answers after 270000 at most (100000 under Claude Code, which would otherwise move the call into a task of its own at 120 s): then a running command becomes a background job |
| `kill_on_timeout` | stop the command at `timeout_ms` instead of moving it to a job |
| `env` | object of extra environment variables (strings) |
| `background` / `job` / `wait_ms` / `kill` | start in the background; follow up, wait for, or stop a job by id |
| `mode` | `compact` (default) or `full` |

Any other key is an error that lists the valid ones (a typo such as `cwdd` would otherwise run in the wrong place).

`command` also takes a shortcut: `@list` prints them all, among them `@verify` (the project's own tests and lint),
`@status`, and what a call with `save: "name"` kept as `@name`.

`fs` (`cwd` is required only for a relative `write` or `edit`; a lone `pattern` with no `op` is `grep`, or `glob` when shaped like `**/*.rs`):

| `op` | key fields | behavior |
|---|---|---|
| `read` | `path` (or `file_path`), `offset?`, `limit?` | `path` may end in `:10-40`, `#L10-L40` or `:10` (20 lines each side) instead of `offset`/`limit`; line-numbered UTF-8 window; 48,000 bytes / 2000 lines; observes the file for a later qx `write` |
| `write` | `path`, `content` | create, or replace after a qx read; parents created; atomic |
| `edit` | `path`, `old_string`, `new_string`, `replace_all?` | literal replace, no prior read needed, and it does not stand in for the read a `write` needs; unique unless `replace_all`; UTF-8 only (UTF-16 / legacy code pages get `FS_ENCODING` and are left untouched) |
| `glob` | `pattern`, `path?` | `*`, `**`, `?`, `[class]`, `{a,b}`; newest first; generated dirs skipped |
| `grep` | `pattern`, `path?`, `include?`, `ignore_case?` | regex (`literal?` for text), grouped by file as `N: text`; `all?` also searches node_modules/target/build/dist/vendor and, in a git repo, the folders git ignores (the reply names what it skipped); an option no `fs` operation reads is named in an `ignored (not fs options)` line, and refuses the whole call when that would write or edit; scans files in parallel |
| `list` / `stat` | `path?` | directory entries / one path's type, size, mtime |
| `history` | `n?`, `grep?`, `searches?`, `show?` | the last commands run in this repo (20), those that contain a text, searches only, or one entry in full by its key; works, but the tool list does not name it |

Agents should send the plain line in `command`, with no `pwsh -Command` or `bash -c` around it: qx runs most lines
without a shell and picks the right one for the rest. Structured results also carry `stdout` and `stderr`, so Code
Mode clients that only surface `structuredContent` still receive command output.
For `fs`, structured results carry counts, truncation flags, skips, and
`duration_ms`; errors carry a stable `FS_*` code and a `fallback`: the client's
own tool that can still do it, or `none`. A path that does not exist ends its error with
`; did you mean: a, b, c` when something close to it does.

### Limits and shutdown

The server runs at most 8 processes at once (`QX_MCP_WORKERS`, clamped 1–32; in-process work does not count) and
queues at most 64 more beyond that (`QX_MCP_QUEUE`, clamped 0–1024). A call past
the limit is refused immediately with `qx busy: N calls already running or
queued (limit 8+64); retry shortly`, so a runaway client cannot queue unbounded
work. Requests are routed by their JSON-RPC method, not by text: only a call
carrying an `id` takes a worker slot, so a `tools/call` notification never
starts a command.

When the client closes stdin the server stops rather than wait: running
commands are cancelled (their reply carries `timed_out: true`), calls still
waiting for a slot are refused with `qx is shutting down; the call was not run`,
and the server returns within about 3 s. Child processes die with qx's job object.

### Clients

qx writes its messages for the client it is talking to. Detection order is
`QX_CLIENT`, then `clientInfo.name`, then `CLAUDECODE=1`, then generic:

| client | detected by | tools qx names as the fallback | output shape |
|---|---|---|---|
| dsh | `dsh-mcp-client` | `pwsh`, `read`, `write` | text + `structuredContent` |
| Claude Code | `claude-code`, `CLAUDECODE=1` | `Bash`, `Read`, `Write` | text only (no `outputSchema`, no `structuredContent`) |
| Codex | `codex-mcp-client` | `exec_command`, `apply_patch` | text only |
| OpenCode | `opencode` | `shell`, `read`, `write` | text + `structuredContent` |
| Hermes | `QX_CLIENT=hermes` (it reports the SDK default `mcp`) | `terminal`, `read_file`, `write_file`, `patch` | text + metadata, without a second copy of `stdout` |
| pi | `pi` | `bash`, `read`, `write` | text + `structuredContent` |
| Cursor | `cursor-vscode`, `QX_CLIENT=cursor` | `run_terminal_cmd`, `read_file`, `edit_file` | text only |
| Grok Build | `QX_CLIENT=grok`, a name starting with `grok` | `Shell`, `Read`, `Write`, `StrReplace` | text only |
| generic | anything else | `shell`, `read`, `write` | text + `structuredContent` |

The server instructions name the tools with that client's ids (`mcp__qx__run`, or
`qx_run` on OpenCode) and stay under 1 KiB, because Codex reads only the first
512 bytes of them. For Claude Code, both tools carry
`_meta: {"anthropic/alwaysLoad": true}`, so its tool search never hides them
behind a lookup; `"alwaysLoad": false` on the server entry turns that off. Set `QX_CLIENT` in the server environment when a client's
self-report is ambiguous; that is the only reliable way to reach the Hermes
profile.

## Measured on one machine (AV active)

These numbers come from the author's Windows 11 machine (28 threads, four
real-time antivirus products), so treat them as an illustration, not a promise.
0.7 numbers, median of 5 through `Measure-Command`, against the 0.6 build that
was on `PATH`:

| what | 0.6 | 0.7 | why |
|---|---|---|---|
| `qx --raw python -c pass` | 539 ms | **105 ms** | one process: the stale 0.6 copy predated the site-hook fix |
| `qx --raw pytest --version` | 718 ms | **311 ms** | any pip/uv launcher runs as `python.exe <launcher>` |
| `qx --raw hermes --version` (venv console script) | 26 134 ms | **571 ms** | launcher + venv redirect, both one process |
| `qx pnpm run <script>` | 569 ms | **67 ms** | pnpm fast path for a pinned, non-workspace project |
| `qx npm run <plain script>` | 92 ms | **60 ms** | the script step no longer spawns `cmd.exe` |
| `qx mcp` exit with a 7 s call running | 6 817 ms | **377 ms** | EOF cancels the call instead of waiting for it |

| command | time |
|---|---|
| `qx git --version` | **0.1-0.3 s** |
| `qx npm run <script>` | **~0.06-0.13 s** |
| `npm run <script>` (PowerShell) | 0.4-0.6 s |
| `bash -c "git --version"` | 3.0 s |
| `bash -lc "git --version"` (WSL + profile) | **63 s** |
| `qx` MCP built-in (`ls`, `wc`, `cat`) | **0-1 ms** |
| `qx` MCP command (`git status`) | 0.2-1.9 s |
| 3 MCP calls in flight (0.6 s each) | **0.7 s total** |
| `qx fs read` (21 KiB source) | **0.6-1.0 ms** |
| `qx fs glob` `**/*.rs` (default dirs) | **0.8-1.2 ms** |
| `qx fs grep` literal in qx repo | **2.3-4.0 ms** |
| packaged `rg` glob/grep, same repo | 30-49 ms |
| `qx fs write` 100 KiB after read | **2.2-4.0 ms** |
| `qx fs edit` 100 KiB `replace_all` | **2.0-3.6 ms** |

These are warm, end-to-end MCP medians on the 28-thread machine above. qx glob
and grep skip `node_modules`, `target`, and similar generated trees during
recursive walks; pass one of those directories as `path` to search it directly
(qx then walks from that root), or let the native dsh glob/grep tools search the
whole ignored tree in about 30-47 ms. qx deliberately does not carry a slower
`all` switch just to match that. qx `read` is at parity with
dsh's in-process read, and qx write/edit win because they skip the JS diff
presentation while keeping fsync and atomic publication.

The remaining time is the operating system scanning each new process. A CLI
call to `qx` still pays for spawning `qx.exe` itself; the MCP server does not.
That is why built-ins are effectively instant through MCP. An oversized PATH can
also add seconds of failed lookups - qx deduplicates it before every spawn.

## The real bottleneck

`qx doctor` on the machine this was built for:

```
[SLOW] cold spawn (cmd /d /c exit): 593 ms median
[!] antivirus installs detected: Avast, Malwarebytes, Bitdefender agent
```

Four security stacks (including Windows Defender) were scanning every process
creation. Fixing that is worth more than any CLI:

1. Keep **one** real-time antivirus; uninstall or fully disable the others.
2. Add folder exclusions for your code directories, `~/.cargo`, and `node_modules`.
3. Never use `bash -lc` — a login profile turns 2 s into 60 s.
4. Route agent commands through `qx` / `qx mcp`.

## Faster Rust builds: `qx setup cargo`

qx can only take its own start-up off a `cargo` call; the rest of the wait is the
compiler and the linker. `qx setup cargo` adds one block to cargo's own user config,
`%CARGO_HOME%\config.toml` (default `~\.cargo\config.toml`):

```toml
# >>> qx setup cargo: rust-lld and line tables only, for faster local builds (qx setup cargo --remove)
[target.x86_64-pc-windows-msvc]
linker = "rust-lld.exe"
[profile.dev]
debug = "line-tables-only"
# <<< qx setup cargo
```

`rust-lld` ships with every rustup toolchain and links faster than `link.exe`. Line
tables keep file and line numbers in panics and backtraces but drop the variable
information a debugger needs, which also nearly halves `target\`. Test builds inherit
the dev profile. On this repo, rebuilding the tests after a one-line edit
(`cargo test --no-run`) went from 6.37 s to 5.17 s, median of 5 interleaved runs, and
`target\` went from 1.6 GB to 0.94 GB.

The settings live in cargo's config, not in a variable qx sets per call, because cargo
fingerprints both: a terminal or rust-analyzer build without them would rebuild every
crate, and the next qx build would rebuild them all again. Each project rebuilds once
after the change.

Cargo's config beats a project's `Cargo.toml`, so this debug level also replaces a
project's own `[profile.dev] debug` (`0` for speed, or `true` for a debugger). A project
keeps its own with `[profile.dev] debug = ...` in its `.cargo/config.toml`, which beats
this file. The same goes for the linker: the block's `[target.<triple>] linker` beats a
`[target.'cfg(...)'] linker`, so a project overrides it with the triple's own table.
Named debug levels need cargo 1.71 or newer.

A config that already defines `[profile.dev]` or the target's table, or a `cfg` linker,
is refused with the lines to merge by hand, since TOML allows each table once. So is a
block someone edited. `qx setup cargo --remove` takes the block out and leaves the rest
of the file as it was (a missing final newline stays added), `--dry-run` shows what
would change, and `qx doctor` says whether cargo reads the block.

## Design notes

- Zero async runtime, zero wrapper daemon - `std::process` only.
- Three dependencies: `serde_json` for the MCP protocol, `regex` for `fs grep` and the built-in `grep`, and
  `image` for `fs` image reads.
- Capture mode reads stdout and stderr on separate threads, so large output can
  never deadlock the child. Each stream is capped at 16 MiB; the excess is
  drained, not buffered.
- Timeout terminates a Windows Job Object plus `taskkill /T`, then waits a
  bounded 2 s - a surviving grandchild can never hang qx.
- MCP runs up to 8 commands concurrently with bounded backpressure; JSON-RPC
  replies are matched by id, so out-of-order completion is safe.
- Child processes get a rebuilt environment: PATH is deduplicated and PATHEXT is
  restored when the inherited block is malformed or oversized.
- `cmd.exe /c` receives the command as raw command-line text. Letting Rust
  quote it turned inner quotes into `\"`, so `node -e "..."` silently did
  nothing; the raw form also keeps quoted executable paths working.
- npm/npx acceleration is deliberately fail-closed: if the package shape or
  arguments are not fully understood, qx runs real npm/npx instead of guessing.
- Stats are on by default and stay on this PC, in `%LOCALAPPDATA%\qx\stats.jsonl`: the program each command
  runs (a leading `cd <dir> &&` is stepped over when the folder and the next word are plain, else the row says
  `cd`), its time, exit code, output sizes and the client's name, never its arguments. `QX_STATS=off` turns them off.
- `qx history` keeps each command with its exit code, time and the first 4 KB of its reply, secrets masked, in
  `%LOCALAPPDATA%\qx\history` (one file per repo, 64 MB in all). `QX_HISTORY=off` turns it off, and with it the
  replay of a passing test run, which needs the same tree and the same environment variables.
- No reply waits for the logs: the server has a thread for each, and a `qx <cmd>` writes them after its output, before
  it ends. Only a listing and a test or lint run that may be replayed wait for the history.

## Tests, forks and contributing

[CONTRIBUTING.md](CONTRIBUTING.md) covers forking, the checks CI runs, keeping a fork up to date,
publishing your own release and sending a pull request.

## License

MIT. See [LICENSE](LICENSE).
