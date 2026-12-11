# qx のインストール

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | **日本語** | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

このページは [INSTALL.md](../INSTALL.md) の翻訳です。内容が異なる場合は、英語のページが正しい内容です。

qx は、x64 と ARM64 の PC 上の 64 ビット版 Windows 10 および 11 で動作します。以下のどの方法でも、最終的に `qx.exe` が
`%USERPROFILE%\.cargo\bin` (`CARGO_HOME` を設定している場合は `%CARGO_HOME%\bin`) に置かれます。このパスは、`qx setup` が
エージェントの構成ファイルに書き込むパスです。どの方法でも管理者権限は必要ありません。

| 方法 | 必要なもの | 得られるもの |
|---|---|---|
| [インストーラー (1 行)](#インストーラー-1-行) | 追加で必要なものはありません | 最新リリース (SHA-256 ハッシュで検証済み) |
| [リリース zip](#リリース-zip) | ブラウザー | 同じファイルを手動でインストールします。オフラインでも使えます |
| [cargo install](#cargo-install) | Rust 1.82 以降 | ソースからのビルド: 最新の `master`、リリース タグ、またはコミット |
| [クローンからビルド](#クローンからビルド) | Rust 1.82 以降、Git | 変更を加えられるビルド |

どの方法でも、完了したら [エージェントのセットアップ](#エージェントのセットアップ) に進んでください。

## インストーラー (1 行)

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

コマンド プロンプト (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

スクリプトは次の処理を行います。

1. 最新リリースから `qx-x86_64-pc-windows-msvc.zip` (ARM64 では `qx-aarch64-pc-windows-msvc.zip`) と `SHA256SUMS` をダウンロードします。
2. zip の SHA-256 ハッシュが `SHA256SUMS` と一致しない場合は、何もインストールせずに停止します。
3. `qx deploy` を実行し、`qx.exe` を上記のフォルダーにコピーします。
4. そのフォルダーがユーザー環境変数 `PATH` にまだ含まれていなければ追加します。その後、新しいターミナルを開いてください。

`-ExecutionPolicy Bypass` は、その 1 つの PowerShell プロセスにのみ適用されます。

### インストーラーのオプション

コマンドを実行する前に、次の環境変数を設定します。`irm | iex` ではスクリプトに引数を渡せません。

| 変数 | 効果 |
|---|---|
| `QX_VERSION` | 最新版ではなく、このリリース タグ (例: `v1.0.0`) をインストールします |
| `QX_REPO` | 別のリポジトリのリリースからインストールします (例: フォーク: `you/qx`) |
| `QX_ZIP` | ダウンロード済みのリリース zip をインストールします。`SHA256SUMS` が同じフォルダーにある必要があります |
| `QX_NO_MODIFY_PATH` | `1` に設定すると、`PATH` を変更しません |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

コマンド プロンプト:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### 実行前にスクリプトを確認する

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

各リリースには `install.ps1` のコピーも含まれており、そのリリースの `SHA256SUMS` に記載されています。

## リリース zip

1. <https://github.com/Tlkh201313/qx/releases/latest> を開き、`SHA256SUMS` と zip を 1 つダウンロードします。
   - `qx-x86_64-pc-windows-msvc.zip`: ほとんどの PC (Intel または AMD) 向けです。
   - `qx-aarch64-pc-windows-msvc.zip`: ARM64 PC (例: Snapdragon) 向けです。

   どちらを使う PC か確認するには、PowerShell で `$env:PROCESSOR_ARCHITECTURE` を実行します。結果は `AMD64` または `ARM64` です。
   以下のコマンドは x64 用のファイル名を使っています。ARM64 では、代わりに `qx-aarch64-pc-windows-msvc.zip` を使ってください。

2. ダウンロードしたファイルがあるフォルダーでターミナルを開き (例: PowerShell で `cd $HOME\Downloads`)、ハッシュを確認します。
   表示されたハッシュが、`SHA256SUMS` 内のその zip の行と一致している必要があります。

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   コマンド プロンプト:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash では確認が自動で行われ、`OK` と表示されます。

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. zip を展開してインストールします。

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   コマンド プロンプト:

   ```bat
   if not exist qx mkdir qx
   tar -xf qx-x86_64-pc-windows-msvc.zip -C qx
   qx\qx.exe deploy
   ```

   Git Bash:

   ```bash
   unzip -o qx-x86_64-pc-windows-msvc.zip -d qx
   ./qx/qx.exe deploy
   ```

4. 新しいターミナルで `qx` が見つからない場合は、`%USERPROFILE%\.cargo\bin` をユーザー環境変数 `PATH` に追加してください。
   または、ダウンロードした zip をインストーラー スクリプトでインストールします。この手順はスクリプトが行います。

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**オフラインの PC:** リリースから zip、`SHA256SUMS`、`install.ps1` をその PC の 1 つのフォルダーにコピーし、
そのフォルダーで PowerShell を開いて、次を実行します。

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

[Rust](https://rustup.rs) 1.82 以降と、既定の Windows ツールチェーン (MSVC) が必要です。rustup は、必要な Visual Studio C++ Build Tools の
インストールを提案します。コマンドは PowerShell、コマンド プロンプト、Git Bash のいずれでも同じです。
1 つ目は最新の `master`、2 つ目はリリース、3 つ目は 1 つのコミットをビルドします。

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo は `qx.exe` を `%USERPROFILE%\.cargo\bin` に直接置くため、`deploy` の手順はありません。別のインストール方法でインストールした
`qx.exe` が既にある場合、cargo は `binary qx.exe already exists in destination` というメッセージを出して停止します。置き換えるには
`--force` を追加します。

`cargo install qx` は実行しないでください。crates.io の `qx` という名前は、無関係なプロジェクトのものです。

## クローンからビルド

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

Git Bash では、最後の行は `./target/release/qx.exe deploy` です。クローンしたフォルダーで `cargo install --path . --locked` を実行する方法でも
構いません。

## エージェントのセットアップ

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

その後、エージェントを再起動します。`qx setup` は各構成ファイルの qx のエントリだけを編集し、ファイルの隣にバックアップ (`<name>.qx-bak`) を残します。
1 つのエージェントだけをセットアップするには、名前を指定します: `qx setup claude-code`。対応しているエージェントの一覧は
[README](../README.md#works-with) を参照してください。

## 更新

同じインストール コマンドをもう一度実行します。`qx deploy` は、エージェントが `qx.exe` を実行中でも置き換えます。実行中のコピーは終了するまで
古いファイルを使い続け、次回のデプロイでその古いファイルが削除されます。`cargo install` は、エージェントが実行中の `qx.exe` を置き換えられません
(`Access is denied`)。先にエージェントを閉じるか、別のフォルダーにビルドして、そこからデプロイします。

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## アンインストール

1. すべてのエージェントの構成ファイルから qx を削除し、エージェントを閉じます (Windows は、実行中の `qx.exe` を削除できません)。

   ```powershell
   qx setup --remove all
   ```

2. `qx.exe` と、デプロイ時にその隣に残された古いコピー (`qx.exe.old-<number>`) を削除します。

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   `CARGO_HOME` を設定している場合、これらのファイルは `$env:CARGO_HOME\bin` にあります。`cargo install` でインストールした場合は、
   代わりに `cargo uninstall qx` で `qx.exe` を削除できます。

3. qx は、節約量の台帳、コマンド履歴、監査ログ、キャッシュを `%LOCALAPPDATA%\qx` に、
   コマンドの完全な出力を `%TEMP%\qx-spool` に保存しています。これらを削除するには、この 2 つのフォルダーを削除します。

4. インストーラーは `%USERPROFILE%\.cargo\bin` をユーザー環境変数 `PATH` に追加しています。Rust が使っている場合は、そのままにしておいてください。
   使っていない場合は、Win+R キーを押して `rundll32 sysdm.cpl,EditEnvironmentVariables` を実行し、
   開いたウィンドウのユーザー環境変数から `Path` を選択して **編集** をクリックし、そのエントリを削除します。

## トラブルシューティング

| 問題 | 対処 |
|---|---|
| `qx` が認識されない | 新しいターミナルを開きます。それでも解決しない場合は、このページの冒頭に書かれているフォルダーが `PATH` に含まれているか確認します。 |
| インストーラーがハッシュの不一致を報告する | ダウンロードが途中で切れたか、内容が変更されています。もう一度実行してください。その zip はインストールしないでください。 |
| `qx setup` が `qx.exe` は存在しないと表示する | `qx.exe` が上記のフォルダーにありません。お手元にあるコピーから `qx deploy` を実行してください。 |
| エージェントが古い qx を使い続けている | エージェントを再起動します。`qx doctor` で、各エージェントがどの `qx.exe` を指しているかを確認できます。 |
