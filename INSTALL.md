# Install qx

**English** | [简体中文](i18n/INSTALL.zh-CN.md) | [日本語](i18n/INSTALL.ja.md) | [한국어](i18n/INSTALL.ko.md) | [Español](i18n/INSTALL.es.md) | [Português (Brasil)](i18n/INSTALL.pt-BR.md) | [Deutsch](i18n/INSTALL.de.md) | [Français](i18n/INSTALL.fr.md) | [Русский](i18n/INSTALL.ru.md) | [हिन्दी](i18n/INSTALL.hi.md)

qx runs on 64-bit Windows 10 and 11, on x64 and ARM64 PCs. Every way below ends with `qx.exe` in
`%USERPROFILE%\.cargo\bin` (or `%CARGO_HOME%\bin` when `CARGO_HOME` is set). That is the path
`qx setup` writes into your agents' configs. None of them needs admin rights.

| Way | You need | You get |
|---|---|---|
| [One-line installer](#one-line-installer) | Nothing extra | The latest release, checked against its SHA-256 hash |
| [Release zip](#release-zip) | A browser | The same files, installed by hand; also works offline |
| [cargo install](#cargo-install) | Rust 1.82 or newer | A build from source: latest `master`, a release tag or a commit |
| [From a clone](#from-a-clone) | Rust 1.82 or newer, Git | A build you can change |

After any of them, go to [Set up your agents](#set-up-your-agents).

## One-line installer

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Command Prompt (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

The script:

1. Downloads `qx-x86_64-pc-windows-msvc.zip` (or `qx-aarch64-pc-windows-msvc.zip` on ARM64) and `SHA256SUMS` from the latest release.
2. Stops without installing anything if the zip's SHA-256 hash does not match `SHA256SUMS`.
3. Runs `qx deploy`, which copies `qx.exe` to the folder above.
4. Adds that folder to your user `PATH` if it is not there yet. Open a new terminal afterwards.

`-ExecutionPolicy Bypass` applies to that one PowerShell process only.

### Installer options

Set these environment variables before the command. `irm | iex` cannot pass arguments to the script.

| Variable | Effect |
|---|---|
| `QX_VERSION` | Install this release tag, for example `v1.0.0`, instead of the latest |
| `QX_REPO` | Install from another repository's releases, for example a fork: `you/qx` |
| `QX_ZIP` | Install a release zip you already downloaded; `SHA256SUMS` must be in the same folder |
| `QX_NO_MODIFY_PATH` | Set to `1` to leave your `PATH` unchanged |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Command Prompt:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### Read the script before you run it

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

Each release also carries a copy of `install.ps1`, listed in its `SHA256SUMS`.

## Release zip

1. Open <https://github.com/Tlkh201313/qx/releases/latest> and download `SHA256SUMS` and one zip:
   - `qx-x86_64-pc-windows-msvc.zip` for most PCs (Intel or AMD).
   - `qx-aarch64-pc-windows-msvc.zip` for ARM64 PCs (for example Snapdragon).

   To see which one you have, run `$env:PROCESSOR_ARCHITECTURE` in PowerShell: `AMD64` or `ARM64`.

2. Check the hash. The printed hash must equal the zip's line in `SHA256SUMS`.

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   Command Prompt:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash checks it for you and prints `OK`:

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. Unzip and install.

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx
   .\qx\qx.exe deploy
   ```

   Command Prompt:

   ```bat
   mkdir qx
   tar -xf qx-x86_64-pc-windows-msvc.zip -C qx
   qx\qx.exe deploy
   ```

   Git Bash:

   ```bash
   unzip qx-x86_64-pc-windows-msvc.zip -d qx
   ./qx/qx.exe deploy
   ```

4. If `qx` is not found in a new terminal, add `%USERPROFILE%\.cargo\bin` to your user `PATH`,
   or install with the script and `QX_ZIP`, which does that step:

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
   powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
   ```

**Offline PC:** copy the zip, `SHA256SUMS` and `install.ps1` from a release onto it, then run the
`QX_ZIP` command above in that folder.

## cargo install

You need [Rust](https://rustup.rs) 1.82 or newer with its default Windows toolchain (MSVC; rustup
offers to install the Visual Studio C++ Build Tools it needs). The commands are the same in
PowerShell, Command Prompt and Git Bash.

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked                 # latest master
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked    # a release
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked  # one commit
```

cargo puts `qx.exe` straight into `%USERPROFILE%\.cargo\bin`, so there is no `deploy` step. If a
`qx.exe` from another install method is already there, cargo stops with
`binary qx.exe already exists in destination`; add `--force` to replace it.

Do not run `cargo install qx`: the name `qx` on crates.io belongs to an unrelated project.

## From a clone

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

In Git Bash the last line is `./target/release/qx.exe deploy`. `cargo install --path . --locked`
from the clone works too.

## Set up your agents

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

Then restart your agents. `qx setup` only edits the qx entry of each config and keeps a backup
next to the file (`<name>.qx-bak`). To set up one agent, name it: `qx setup claude-code`. The
[README](README.md#works-with) lists every supported agent.

## Update

Run the same install command again. `qx deploy` replaces `qx.exe` even while agents are running
it: the running copies keep the old file until they exit, and the next deploy deletes it.
`cargo install` cannot replace a `qx.exe` that an agent is running (`Access is denied`). Close
your agents first, or build into another folder and deploy from there:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## Uninstall

```powershell
qx setup --remove all                          # take qx out of every agent's config
Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe"
```

With `CARGO_HOME` set, the file is `$env:CARGO_HOME\bin\qx.exe`; after `cargo install`,
`cargo uninstall qx` removes it. qx keeps its savings ledger, command history, audit log and
caches in `%LOCALAPPDATA%\qx`, and full command outputs in `%TEMP%\qx-spool`; delete both folders
to remove them. Leave `%USERPROFILE%\.cargo\bin` in `PATH` if Rust uses it.

## Troubleshooting

| Problem | Fix |
|---|---|
| `qx` is not recognized | Open a new terminal. If it persists, check that `PATH` holds the folder from the top of this page. |
| The installer says the hash does not match | The download was cut off or changed. Run it again; do not install that zip. |
| `qx setup` says `qx.exe` does not exist | `qx.exe` is not in the folder above. Run `qx deploy` from the copy you have. |
| An agent still uses an old qx | Restart the agent. `qx doctor` shows which `qx.exe` each agent points at. |
