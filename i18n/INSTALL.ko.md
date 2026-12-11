# qx 설치

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | **한국어** | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

이 페이지는 [INSTALL.md](../INSTALL.md)의 번역본입니다. 두 문서의 내용이 다르면 영어 페이지가 정확합니다.

qx는 x64 및 ARM64 PC의 64비트 Windows 10 및 11에서 실행됩니다. 아래의 모든 방법은 `qx.exe`를
`%USERPROFILE%\.cargo\bin`(`CARGO_HOME`이 설정된 경우 `%CARGO_HOME%\bin`)에 설치하는 것으로 끝납니다.
이 경로는 `qx setup`이 에이전트의 구성 파일에 기록하는 경로입니다. 어떤 방법도 관리자 권한이 필요하지 않습니다.

| 방법 | 필요한 것 | 결과 |
|---|---|---|
| [한 줄 설치 프로그램](#한-줄-설치-프로그램) | 추가로 필요한 것 없음 | SHA-256 해시로 검증된 최신 릴리스 |
| [릴리스 zip](#릴리스-zip) | 브라우저 | 같은 파일을 직접 설치합니다. 오프라인에서도 사용할 수 있습니다 |
| [cargo install](#cargo-install) | Rust 1.82 이상 | 소스에서 빌드: 최신 `master`, 릴리스 태그 또는 커밋 |
| [클론에서 빌드](#클론에서-빌드) | Rust 1.82 이상, Git | 직접 수정할 수 있는 빌드 |

어떤 방법을 사용하든 끝나면 [에이전트 설정](#에이전트-설정)으로 이동하세요.

## 한 줄 설치 프로그램

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

명령 프롬프트(cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

스크립트는 다음을 수행합니다.

1. 최신 릴리스에서 `qx-x86_64-pc-windows-msvc.zip`(ARM64에서는 `qx-aarch64-pc-windows-msvc.zip`)과 `SHA256SUMS`를 다운로드합니다.
2. zip의 SHA-256 해시가 `SHA256SUMS`와 일치하지 않으면 아무것도 설치하지 않고 중지합니다.
3. `qx deploy`를 실행하여 `qx.exe`를 위의 폴더에 복사합니다.
4. 해당 폴더가 사용자 환경 변수 `PATH`에 아직 없으면 추가합니다. 이후 새 터미널을 여세요.

`-ExecutionPolicy Bypass`는 해당 PowerShell 프로세스 하나에만 적용됩니다.

### 설치 프로그램 옵션

명령을 실행하기 전에 다음 환경 변수를 설정하세요. `irm | iex`로는 스크립트에 인수를 전달할 수 없습니다.

| 변수 | 효과 |
|---|---|
| `QX_VERSION` | 최신 버전 대신 이 릴리스 태그를 설치합니다(예: `v1.0.0`) |
| `QX_REPO` | 다른 리포지토리의 릴리스에서 설치합니다(예: 포크: `you/qx`) |
| `QX_ZIP` | 이미 다운로드한 릴리스 zip을 설치합니다. `SHA256SUMS`가 같은 폴더에 있어야 합니다 |
| `QX_NO_MODIFY_PATH` | `1`로 설정하면 `PATH`를 변경하지 않습니다 |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

명령 프롬프트:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### 실행하기 전에 스크립트 읽기

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

각 릴리스에는 `install.ps1`의 사본도 포함되어 있으며, 이 사본은 해당 릴리스의 `SHA256SUMS`에 나열되어 있습니다.

## 릴리스 zip

1. <https://github.com/Tlkh201313/qx/releases/latest> 페이지를 열고 `SHA256SUMS`와 zip 하나를 다운로드합니다.
   - `qx-x86_64-pc-windows-msvc.zip`: 대부분의 PC(Intel 또는 AMD)용입니다.
   - `qx-aarch64-pc-windows-msvc.zip`: ARM64 PC(예: Snapdragon)용입니다.

   어느 쪽이 필요한지 확인하려면 PowerShell에서 `$env:PROCESSOR_ARCHITECTURE`를 실행하세요. 결과는 `AMD64` 또는 `ARM64`입니다.
   아래 명령은 x64용 이름을 사용합니다. ARM64에서는 대신 `qx-aarch64-pc-windows-msvc.zip`을 사용하세요.

2. 다운로드한 파일이 있는 폴더에서 터미널을 열고(예: PowerShell에서 `cd $HOME\Downloads`) 해시를 확인합니다.
   출력된 해시는 `SHA256SUMS`에 있는 해당 zip의 줄과 같아야 합니다.

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   명령 프롬프트:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash에서는 확인을 대신 수행하며 `OK`를 출력합니다.

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. 압축을 풀고 설치합니다.

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   명령 프롬프트:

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

4. 새 터미널에서 `qx`를 찾을 수 없으면 `%USERPROFILE%\.cargo\bin`을 사용자 환경 변수 `PATH`에 추가하세요.
   또는 설치 프로그램 스크립트로 다운로드한 zip을 설치하세요. 스크립트가 이 단계를 대신 처리합니다.

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**오프라인 PC:** 릴리스에서 zip, `SHA256SUMS`, `install.ps1`을 해당 PC의 폴더 하나에 복사하고,
그 폴더에서 PowerShell을 연 다음 다음을 실행합니다.

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

[Rust](https://rustup.rs) 1.82 이상과 기본 Windows 도구 체인(MSVC)이 필요합니다. rustup은 필요한
Visual Studio C++ Build Tools를 설치하도록 제안합니다. 명령은 PowerShell, 명령 프롬프트, Git Bash에서 모두 같습니다.
첫 번째 명령은 최신 `master`를, 두 번째는 릴리스를, 세 번째는 커밋 하나를 빌드합니다.

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo는 `qx.exe`를 `%USERPROFILE%\.cargo\bin`에 바로 넣으므로 `deploy` 단계가 없습니다. 다른 설치 방법으로 설치한
`qx.exe`가 이미 있으면 cargo가 `binary qx.exe already exists in destination` 메시지와 함께 중지됩니다.
교체하려면 `--force`를 추가하세요.

`cargo install qx`는 실행하지 마세요. crates.io에서 `qx`라는 이름은 관련 없는 다른 프로젝트의 것입니다.

## 클론에서 빌드

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

Git Bash에서는 마지막 줄이 `./target/release/qx.exe deploy`입니다. 클론한 폴더에서 `cargo install --path . --locked`를
실행해도 됩니다.

## 에이전트 설정

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

그런 다음 에이전트를 다시 시작하세요. `qx setup`은 각 구성 파일에서 qx 항목만 편집하고, 파일 옆에 백업(`<name>.qx-bak`)을 남깁니다.
에이전트 하나만 설정하려면 이름을 지정하세요: `qx setup claude-code`. 지원되는 모든 에이전트는
[README](../README.md#works-with)에 나와 있습니다.

## 업데이트

같은 설치 명령을 다시 실행하세요. `qx deploy`는 에이전트가 `qx.exe`를 실행 중일 때도 이를 교체합니다. 실행 중인 사본은 종료될 때까지
이전 파일을 계속 사용하며, 그 이전 파일은 다음 배포 때 삭제됩니다. `cargo install`은 에이전트가 실행 중인 `qx.exe`를 교체할 수 없습니다
(`Access is denied`). 먼저 에이전트를 닫거나, 다른 폴더에 빌드한 다음 그곳에서 배포하세요.

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## 제거

1. 모든 에이전트의 구성에서 qx를 제거한 다음 에이전트를 닫으세요(Windows는 실행 중인 `qx.exe`를 삭제할 수 없습니다).

   ```powershell
   qx setup --remove all
   ```

2. `qx.exe`와 배포할 때 그 옆에 남은 이전 사본(`qx.exe.old-<number>`)을 삭제하세요.

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   `CARGO_HOME`이 설정되어 있으면 파일은 `$env:CARGO_HOME\bin`에 있습니다. `cargo install`로 설치했다면
   대신 `cargo uninstall qx`로 `qx.exe`를 제거할 수 있습니다.

3. qx는 절감 내역 장부, 명령 기록, 감사 로그, 캐시를 `%LOCALAPPDATA%\qx`에 보관하고,
   전체 명령 출력은 `%TEMP%\qx-spool`에 보관합니다. 이를 제거하려면 두 폴더를 모두 삭제하세요.

4. 설치 프로그램이 `%USERPROFILE%\.cargo\bin`을 사용자 환경 변수 `PATH`에 추가했습니다. Rust가 사용한다면 그대로 두세요.
   그렇지 않으면 Win+R을 누르고 `rundll32 sysdm.cpl,EditEnvironmentVariables`를 실행한 다음,
   열린 창의 사용자 변수에서 `Path`를 선택하고 **편집**을 클릭하여 해당 항목을 삭제하세요.

## 문제 해결

| 문제 | 해결 방법 |
|---|---|
| `qx`가 인식되지 않음 | 새 터미널을 여세요. 그래도 해결되지 않으면 이 페이지 맨 위에 나온 폴더가 `PATH`에 들어 있는지 확인하세요. |
| 설치 프로그램이 해시가 일치하지 않는다고 표시함 | 다운로드가 중간에 끊겼거나 변경되었습니다. 다시 실행하고, 해당 zip은 설치하지 마세요. |
| `qx setup`이 `qx.exe`가 존재하지 않는다고 표시함 | 위의 폴더에 `qx.exe`가 없습니다. 가지고 있는 사본에서 `qx deploy`를 실행하세요. |
| 에이전트가 여전히 이전 qx를 사용함 | 에이전트를 다시 시작하세요. `qx doctor`를 실행하면 각 에이전트가 가리키는 `qx.exe`를 확인할 수 있습니다. |
