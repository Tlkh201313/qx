# 安装 qx

[English](../INSTALL.md) | **简体中文** | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

本页是 [INSTALL.md](../INSTALL.md) 的译文；两者有出入时，以英文页面为准。

qx 可在 64 位 Windows 10 和 11 上运行，支持 x64 和 ARM64 电脑。下面每种方式的结果都是把 `qx.exe` 放进
`%USERPROFILE%\.cargo\bin`（设置了 `CARGO_HOME` 时为 `%CARGO_HOME%\bin`）。`qx setup` 会把这个路径写入各个智能体的配置。
这些方式都不需要管理员权限。

| 方式 | 你需要 | 你会得到 |
|---|---|---|
| [一行命令安装器](#一行命令安装器) | 无需额外准备 | 最新发行版，并已按其 SHA-256 哈希校验 |
| [发行版 zip](#发行版-zip) | 浏览器 | 同样的文件，由你手动安装；也可离线使用 |
| [cargo install](#cargo-install) | Rust 1.82 或更高版本 | 从源码构建：最新的 `master`、某个发行版标签或某次提交 |
| [从克隆的仓库构建](#从克隆的仓库构建) | Rust 1.82 或更高版本、Git | 可以自行修改的构建 |

无论使用哪种方式，完成后请继续阅读[设置你的智能体](#设置你的智能体)。

## 一行命令安装器

PowerShell：

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

命令提示符 (cmd)：

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash：

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

该脚本会：

1. 从最新发行版下载 `qx-x86_64-pc-windows-msvc.zip`（ARM64 上为 `qx-aarch64-pc-windows-msvc.zip`）和 `SHA256SUMS`。
2. 如果 zip 的 SHA-256 哈希与 `SHA256SUMS` 不一致，就停止，不安装任何内容。
3. 运行 `qx deploy`，它会把 `qx.exe` 复制到上面所说的文件夹。
4. 如果该文件夹还不在你的用户环境变量 `PATH` 中，就把它加进去。之后请打开新的终端。

`-ExecutionPolicy Bypass` 只对那一个 PowerShell 进程生效。

### 安装器选项

请在运行命令之前设置这些环境变量。`irm | iex` 无法向脚本传递参数。

| 变量 | 作用 |
|---|---|
| `QX_VERSION` | 安装指定的发行版标签（例如 `v1.0.0`），而不是最新版 |
| `QX_REPO` | 从另一个仓库的发行版安装，例如某个 fork：`you/qx` |
| `QX_ZIP` | 安装你已下载的发行版 zip；`SHA256SUMS` 必须在同一文件夹中 |
| `QX_NO_MODIFY_PATH` | 设为 `1` 则不修改你的 `PATH` |

PowerShell：

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

命令提示符：

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash：

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### 运行前先阅读脚本

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

每个发行版还附带一份 `install.ps1`，它列在该发行版的 `SHA256SUMS` 中。

## 发行版 zip

1. 打开 <https://github.com/Tlkh201313/qx/releases/latest>，下载 `SHA256SUMS` 和一个 zip：
   - `qx-x86_64-pc-windows-msvc.zip`：适用于大多数电脑（Intel 或 AMD）。
   - `qx-aarch64-pc-windows-msvc.zip`：适用于 ARM64 电脑（例如 Snapdragon）。

   要确定你的电脑属于哪一种，请在 PowerShell 中运行 `$env:PROCESSOR_ARCHITECTURE`：结果为 `AMD64` 或 `ARM64`。
   下面的命令使用的是 x64 的文件名；在 ARM64 上请改用 `qx-aarch64-pc-windows-msvc.zip`。

2. 在存放下载文件的文件夹中打开终端（例如在 PowerShell 中运行 `cd $HOME\Downloads`），然后校验哈希。
   打印出的哈希必须与 `SHA256SUMS` 中该 zip 所在的那一行相同。

   PowerShell：

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   命令提示符：

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash 会替你完成校验，并打印 `OK`：

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. 解压并安装。

   PowerShell：

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   命令提示符：

   ```bat
   if not exist qx mkdir qx
   tar -xf qx-x86_64-pc-windows-msvc.zip -C qx
   qx\qx.exe deploy
   ```

   Git Bash：

   ```bash
   unzip -o qx-x86_64-pc-windows-msvc.zip -d qx
   ./qx/qx.exe deploy
   ```

4. 如果在新终端中找不到 `qx`，请把 `%USERPROFILE%\.cargo\bin` 加入你的用户环境变量 `PATH`，
   或者让安装脚本安装你下载的 zip，脚本会替你完成这一步：

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**离线电脑：** 把发行版中的 zip、`SHA256SUMS` 和 `install.ps1` 复制到该电脑上的同一个文件夹中，
在该文件夹中打开 PowerShell，然后运行：

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

你需要 [Rust](https://rustup.rs) 1.82 或更高版本，并使用其默认的 Windows 工具链（MSVC；rustup
会提示安装它所需的 Visual Studio C++ Build Tools）。这些命令在 PowerShell、命令提示符和 Git Bash 中都相同。
第一条构建最新的 `master`，第二条构建某个发行版，第三条构建某一次提交：

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo 会把 `qx.exe` 直接放进 `%USERPROFILE%\.cargo\bin`，所以没有 `deploy` 这一步。如果那里已经有通过其他安装方式得到的
`qx.exe`，cargo 会停止并报告 `binary qx.exe already exists in destination`；加上 `--force` 即可替换。

不要运行 `cargo install qx`：crates.io 上的 `qx` 这个名字属于一个无关的项目。

## 从克隆的仓库构建

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

在 Git Bash 中，最后一行是 `./target/release/qx.exe deploy`。在克隆的仓库中运行 `cargo install --path . --locked`
也可以。

## 设置你的智能体

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

然后重启你的智能体。`qx setup` 只会修改每个配置中属于 qx 的条目，并在文件旁边保留一份备份（`<name>.qx-bak`）。
若只想设置某一个智能体，请指明它：`qx setup claude-code`。[README](../README.md#works-with) 列出了所有受支持的智能体。

## 更新

再次运行同样的安装命令即可。即使智能体正在运行 `qx.exe`，`qx deploy` 也能替换它：正在运行的副本在退出前继续使用旧文件，
下一次部署会删除那个旧文件。`cargo install` 无法替换智能体正在运行的 `qx.exe`（`Access is denied`）。请先关闭你的智能体，
或者构建到另一个文件夹，再从那里部署：

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## 卸载

1. 把 qx 从每个智能体的配置中移除，然后关闭你的智能体（Windows 无法删除仍在运行的 `qx.exe`）：

   ```powershell
   qx setup --remove all
   ```

2. 删除 `qx.exe`，以及部署时留在它旁边的旧副本（`qx.exe.old-<number>`）：

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   设置了 `CARGO_HOME` 时，这些文件位于 `$env:CARGO_HOME\bin`。如果是用 `cargo install` 安装的，
   则改为运行 `cargo uninstall qx` 来删除 `qx.exe`。

3. qx 把节省账本、命令历史、审计日志和缓存保存在 `%LOCALAPPDATA%\qx`，
   把完整的命令输出保存在 `%TEMP%\qx-spool`。删除这两个文件夹即可清除它们。

4. 安装器已把 `%USERPROFILE%\.cargo\bin` 加入你的用户环境变量 `PATH`。如果 Rust 在使用它，请保留。
   否则，请按 Win+R 并运行 `rundll32 sysdm.cpl,EditEnvironmentVariables`；在打开的窗口中，
   于用户变量下选择 `Path`，点击 **编辑**，然后删除该条目。

## 疑难解答

| 问题 | 解决办法 |
|---|---|
| `qx` 无法识别 | 打开新的终端。如果问题依旧，请检查 `PATH` 中是否包含本页开头提到的文件夹。 |
| 安装器提示哈希不匹配 | 下载不完整或已被改动。请重新运行；不要安装那个 zip。 |
| `qx setup` 提示 `qx.exe` 不存在 | 上面所说的文件夹中没有 `qx.exe`。请从你手头已有的那份副本中运行 `qx deploy`。 |
| 智能体仍在使用旧版 qx | 重启该智能体。`qx doctor` 会显示每个智能体指向哪个 `qx.exe`。 |
