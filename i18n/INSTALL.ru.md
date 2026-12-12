# Установка qx

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | **Русский** | [हिन्दी](INSTALL.hi.md)

Эта страница — перевод [INSTALL.md](../INSTALL.md). Если страницы расходятся, верна английская.

qx работает в 64-разрядных Windows 10 и 11 на ПК с x64 и ARM64. Любой из способов ниже заканчивается тем, что `qx.exe` оказывается в
`%USERPROFILE%\.cargo\bin` (или в `%CARGO_HOME%\bin`, если задана `CARGO_HOME`). Именно этот путь
`qx setup` записывает в конфигурации ваших агентов. Ни один способ не требует прав администратора.

| Способ | Что нужно | Что вы получаете |
|---|---|---|
| [Установщик в одну строку](#установщик-в-одну-строку) | Ничего дополнительного | Последний релиз, проверенный по хешу SHA-256 |
| [ZIP-архив релиза](#zip-архив-релиза) | Браузер | Те же файлы, установленные вручную; работает и без сети |
| [cargo install](#cargo-install) | Rust 1.82 или новее | Сборка из исходного кода: последний `master`, тег релиза или коммит |
| [Из клона](#из-клона) | Rust 1.82 или новее, Git | Сборка, которую можно изменять |

После любого из способов перейдите к разделу [Настройка агентов](#настройка-агентов).

## Установщик в одну строку

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Командная строка (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Скрипт выполняет следующее:

1. Скачивает из последнего релиза `qx-x86_64-pc-windows-msvc.zip` (на ARM64 — `qx-aarch64-pc-windows-msvc.zip`) и `SHA256SUMS`.
2. Прекращает работу, ничего не установив, если хеш SHA-256 ZIP-архива не совпадает с записью в `SHA256SUMS`.
3. Запускает `qx deploy`, который копирует `qx.exe` в указанную выше папку.
4. Добавляет эту папку в пользовательскую переменную `PATH`, если её там ещё нет. После этого откройте новый терминал.

`-ExecutionPolicy Bypass` действует только на этот один процесс PowerShell.

### Параметры установщика

Задайте эти переменные среды перед командой. `irm | iex` не может передать скрипту аргументы.

| Переменная | Действие |
|---|---|
| `QX_VERSION` | Устанавливает указанный тег релиза, например `v1.0.0`, вместо последнего |
| `QX_REPO` | Устанавливает из релизов другого репозитория, например форка: `you/qx` |
| `QX_ZIP` | Устанавливает уже скачанный ZIP-архив релиза; `SHA256SUMS` должен лежать в той же папке |
| `QX_NO_MODIFY_PATH` | Значение `1` оставляет `PATH` без изменений |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Командная строка:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### Прочитайте скрипт перед запуском

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

Каждый релиз также содержит копию `install.ps1`, указанную в его `SHA256SUMS`.

## ZIP-архив релиза

1. Откройте <https://github.com/Tlkh201313/qx/releases/latest> и скачайте `SHA256SUMS` и один ZIP-архив:
   - `qx-x86_64-pc-windows-msvc.zip` для большинства ПК (Intel или AMD).
   - `qx-aarch64-pc-windows-msvc.zip` для ПК с ARM64 (например, Snapdragon).

   Чтобы узнать, какой нужен вам, выполните в PowerShell `$env:PROCESSOR_ARCHITECTURE`: результат `AMD64` или `ARM64`.
   Команды ниже используют имя для x64; на ARM64 вместо него берите `qx-aarch64-pc-windows-msvc.zip`.

2. Откройте терминал в папке со скачанными файлами (например, выполнив в PowerShell `cd $HOME\Downloads`)
   и проверьте хеш. Выведенный хеш должен совпадать со строкой этого ZIP-архива в `SHA256SUMS`.

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   Командная строка:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash проверяет хеш сам и выводит `OK`:

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. Распакуйте архив и установите.

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   Командная строка:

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

4. Если `qx` не находится в новом терминале, добавьте `%USERPROFILE%\.cargo\bin` в пользовательскую переменную `PATH`
   или установите скачанный ZIP-архив через скрипт установщика: он выполняет этот шаг:

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**ПК без сети:** скопируйте ZIP-архив, `SHA256SUMS` и `install.ps1` из релиза в одну папку на этом ПК,
откройте в ней PowerShell и выполните:

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

Нужен [Rust](https://rustup.rs) 1.82 или новее с набором инструментов Windows по умолчанию (MSVC; rustup
предложит установить необходимые ему Visual Studio C++ Build Tools). Команды одинаковы в
PowerShell, командной строке и Git Bash. Первая команда собирает последний `master`, вторая — релиз,
третья — один коммит:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo кладёт `qx.exe` прямо в `%USERPROFILE%\.cargo\bin`, поэтому шага `deploy` нет. Если там уже лежит
`qx.exe`, установленный другим способом, cargo останавливается с сообщением
`binary qx.exe already exists in destination`; чтобы заменить файл, добавьте `--force`.

Не выполняйте `cargo install qx`: имя `qx` на crates.io принадлежит другому проекту, не связанному с qx.

## Из клона

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

В Git Bash последняя строка выглядит так: `./target/release/qx.exe deploy`. Также работает `cargo install --path . --locked`,
выполненная из клона.

## Настройка агентов

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

Затем перезапустите агентов. `qx setup` изменяет только запись qx в каждой конфигурации и оставляет резервную копию
рядом с файлом (`<name>.qx-bak`). Чтобы настроить одного агента, назовите его: `qx setup claude-code`. Все поддерживаемые
агенты перечислены в [README](../README.md#works-with).

## Обновление

Выполните ту же команду установки ещё раз. `qx deploy` заменяет `qx.exe`, даже когда агенты его используют:
работающие копии держат старый файл до завершения, а следующий deploy удаляет этот старый файл.
`cargo install` не может заменить `qx.exe`, который запущен агентом (`Access is denied`). Сначала закройте
агентов или выполните сборку в другую папку и установите оттуда:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## Удаление

1. Удалите qx из конфигурации каждого агента, затем закройте агентов (Windows не может удалить `qx.exe`,
   который ещё запущен):

   ```powershell
   qx setup --remove all
   ```

2. Удалите `qx.exe` и все старые копии, оставленные рядом после deploy (`qx.exe.old-<number>`):

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   Если задана `CARGO_HOME`, файлы находятся в `$env:CARGO_HOME\bin`. После `cargo install` вместо этого
   `qx.exe` удаляет `cargo uninstall qx`.

3. qx хранит журнал экономии, историю команд, журнал аудита и кеши в `%LOCALAPPDATA%\qx`,
   а полные выводы команд — в `%TEMP%\qx-spool`. Чтобы удалить их, удалите обе папки.

4. Установщик добавил `%USERPROFILE%\.cargo\bin` в вашу пользовательскую переменную `PATH`. Оставьте запись, если этой папкой пользуется Rust.
   В противном случае нажмите Win+R и выполните `rundll32 sysdm.cpl,EditEnvironmentVariables`; в открывшемся
   окне выберите `Path` в пользовательских переменных, нажмите **Изменить** и удалите эту запись.

## Устранение неполадок

| Проблема | Решение |
|---|---|
| `qx` не распознаётся | Откройте новый терминал. Если не помогло, проверьте, что `PATH` содержит папку, указанную в начале этой страницы. |
| Установщик сообщает, что хеш не совпадает | Загрузка прервалась или файл изменён. Запустите установщик снова; не устанавливайте этот ZIP-архив. |
| `qx setup` сообщает, что `qx.exe` не существует | `qx.exe` нет в указанной выше папке. Выполните `qx deploy` из имеющейся у вас копии. |
| Агент по-прежнему использует старый qx | Перезапустите агента. `qx doctor` показывает, на какой `qx.exe` указывает каждый агент. |
