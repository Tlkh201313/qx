# Fork and contribute

This page takes you from a fork to a merged pull request: fork, build, run the same checks as CI,
use your own build, keep the fork current, publish your own release, and send changes back.

## What you need

- 64-bit Windows 10 or 11. qx is a Windows program and CI runs on Windows.
- [Rust](https://rustup.rs) with the MSVC toolchain, 1.82 or newer.
- [Git for Windows](https://git-scm.com/download/win). Some tests compare qx's built-in `grep` and
  `sed` with the GNU tools that come with Git Bash. Without them those tests skip; CI sets
  `QX_REQUIRE_ORACLE=1`, which turns a missing tool into a failure.
- [Node.js](https://nodejs.org) 22 for the JavaScript tests, and Python 3 for the scripts in `scripts/`.
- Optional: the [GitHub CLI](https://cli.github.com) (`gh`) for the one-line fork and PR commands.

## 1. Fork and clone

With the GitHub CLI:

```powershell
gh repo fork Tlkh201313/qx --clone
cd qx
```

This creates `github.com/<you>/qx`, clones it, sets your fork as `origin` and the original as
`upstream`.

Without it, click **Fork** on <https://github.com/Tlkh201313/qx>, then:

```powershell
git clone https://github.com/<you>/qx
cd qx
git remote add upstream https://github.com/Tlkh201313/qx
```

`git remote -v` should list `origin` (your fork) and `upstream` (the original).

## 2. Turn on Actions in your fork

GitHub does not run a fork's workflows until you allow it. Open the **Actions** tab of your fork
and click **I understand my workflows, go ahead and enable them**. From then on CI runs on every
push to `master` and on every pull request in your fork, and the release workflow runs when you
push a `v*` tag.

## 3. Build and run the checks CI runs

```powershell
cargo build --release --locked
cargo clippy --release --all-targets --locked -- -D warnings
cargo test --release --locked
cargo test --locked
node integrations/pi/bridge.test.mjs
node integrations/pi/smoke.mjs target/release/qx.exe
node integrations/omp/qx.test.mjs
```

- `cargo test --locked` runs the dev profile, which keeps overflow checks and debug assertions on.
- CI runs clippy with Rust 1.95.0. A newer Rust can report new lints; to match CI exactly, run
  `rustup toolchain install 1.95.0 --component clippy` once, then `cargo +1.95.0 clippy ...`.
- CI also builds with the oldest supported Rust: `rustup toolchain install 1.82`, then
  `cargo +1.82 build --locked`.
- `python scripts/bench_mcp.py <full path to qx.exe> <full path to the repo>` prints the timing
  table that CI prints. Use it before and after a change that touches a hot path.

## 4. Use your own build

```powershell
target\release\qx.exe deploy
qx doctor
```

`qx deploy` puts your build at `%USERPROFILE%\.cargo\bin\qx.exe` (or `%CARGO_HOME%\bin\qx.exe`), the
file every agent set up with `qx setup` runs. It works while agents are using the old copy, which
they keep until they exit. On another PC, install straight from your fork:

```powershell
cargo install --git https://github.com/<you>/qx --locked --force
```

`--force` replaces a `qx.exe` that another install method put there.

## 5. Keep your fork up to date

```powershell
git fetch upstream
git switch master
git merge --ff-only upstream/master
git push origin master
```

`gh repo sync <you>/qx` does the same on GitHub; then run `git pull` locally. To move a work branch
onto the new `master`:

```powershell
git switch my-branch
git rebase upstream/master
```

## 6. Publish a release from your fork

The release workflow (`.github/workflows/release.yml`) builds `qx.exe` for x64 and ARM64, tests the
zips and the installer, and publishes a GitHub Release with the zips, `install.ps1` and
`SHA256SUMS`. It runs when you push a tag that matches the version in `Cargo.toml`:

1. Set `version` in `Cargo.toml`, for example `1.0.1`.
2. Run `cargo build` once without `--locked`, so `Cargo.lock` takes the new version. Commit both
   files and push.
3. Tag and push the tag:

   ```powershell
   git tag v1.0.1
   git push origin v1.0.1
   ```

Anyone can then install your release with the installer:

```powershell
$env:QX_REPO = '<you>/qx'; irm https://raw.githubusercontent.com/<you>/qx/master/install.ps1 | iex
```

## 7. Send a change back

```powershell
git switch -c fix/short-description
# edit, then run the checks from step 3
git commit -am "fix(area): what changed"
git push -u origin fix/short-description
gh pr create --repo Tlkh201313/qx --base master
```

Without `gh`, open your fork on GitHub and click **Compare & pull request**.

A pull request is ready when:

- A bug fix comes with a test that fails without the fix.
- Every check in step 3 passes, and CI is green.
- It adds no new crate. qx depends on `regex`, `serde_json` and `image` only; open an issue first if
  you need more.
- The safety gate (`src/guard/`, tried with `qx check '<command>'`) blocks at least what it
  blocked before.
- Speed or size claims in the description come with numbers measured before and after.
- The title follows [Conventional Commits](https://www.conventionalcommits.org): `feat:`, `fix:`,
  `perf:`, `docs:`, `test:`, `refactor:`, `chore:`.

## Where things are

| Path | What it holds |
|---|---|
| `src/main.rs` | The command line: `qx <cmd>`, `qx setup`, `qx doctor`, `qx gain` and the rest |
| `src/mcp/` | The MCP server (`qx mcp`) and its `run` and `fs` tools |
| `src/reply.rs`, `src/client.rs` | The reply of a tool call, and what each client needs |
| `src/exec/`, `src/resolve.rs` | Starting programs: shell choice, finding the real binary (in `exec/`, a file per subject) |
| `src/builtin/` | Commands that run inside qx without a new process (`ls`, `cat`, `grep`, ...), a file per subject |
| `src/guard/`, `src/redact.rs` | The safety gate (a file of rules per subject) and secret redaction |
| `src/compact.rs`, `src/digest/` | Cutting long output down without losing errors (in `digest/`, a file per kind of output) |
| `src/fsops/` | The `fs` operations: read, search, edit, outline, orient |
| `src/hook.rs` | The Claude Code hook |
| `src/setup/` | `qx setup`: editors for each agent's config file |
| `src/stats.rs`, `src/history.rs`, `src/writer.rs` | The ledger behind `qx gain`, the log behind `qx history`, and how each is written after the reply |
| `src/fuzz.rs` | Randomized tests for compaction, redaction and the gate |
| `integrations/` | The pi bridge, the oh-my-pi extension and the status line script |
| `scripts/` | Benchmarks and audits (`bench_mcp.py`, `audit_lever.py`, ...) |
