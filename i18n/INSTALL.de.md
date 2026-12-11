# qx installieren

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | **Deutsch** | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

Diese Seite ist eine Übersetzung von [INSTALL.md](../INSTALL.md). Wo beide Seiten voneinander abweichen, gilt die englische.

qx läuft unter 64-Bit-Windows 10 und 11, auf x64- und ARM64-PCs. Jeder der folgenden Wege endet mit `qx.exe` in
`%USERPROFILE%\.cargo\bin` (oder in `%CARGO_HOME%\bin`, wenn `CARGO_HOME` gesetzt ist). Das ist der Pfad,
den `qx setup` in die Konfigurationsdateien Ihrer Agents schreibt. Kein Weg erfordert Administratorrechte.

| Weg | Voraussetzung | Ergebnis |
|---|---|---|
| [Ein-Zeilen-Installer](#ein-zeilen-installer) | Nichts weiter | Das neueste Release, geprüft anhand seines SHA-256-Hashs |
| [Release-ZIP](#release-zip) | Ein Browser | Dieselben Dateien, von Hand installiert; funktioniert auch offline |
| [cargo install](#cargo-install) | Rust 1.82 oder neuer | Ein Build aus dem Quellcode: das neueste `master`, ein Release-Tag oder ein Commit |
| [Aus einem Klon](#aus-einem-klon) | Rust 1.82 oder neuer, Git | Ein Build, den Sie ändern können |

Gehen Sie nach einem der Wege weiter zu [Agents einrichten](#agents-einrichten).

## Ein-Zeilen-Installer

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Eingabeaufforderung (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Das Skript führt diese Schritte aus:

1. Lädt `qx-x86_64-pc-windows-msvc.zip` (unter ARM64 `qx-aarch64-pc-windows-msvc.zip`) und `SHA256SUMS` aus dem neuesten Release herunter.
2. Bricht ab, ohne etwas zu installieren, wenn der SHA-256-Hash der ZIP-Datei nicht zu `SHA256SUMS` passt.
3. Führt `qx deploy` aus, das `qx.exe` in den oben genannten Ordner kopiert.
4. Fügt diesen Ordner Ihrer Benutzervariablen `PATH` hinzu, falls er dort noch nicht steht. Öffnen Sie danach ein neues Terminal.

`-ExecutionPolicy Bypass` gilt nur für diesen einen PowerShell-Prozess.

### Installer-Optionen

Setzen Sie diese Umgebungsvariablen vor dem Befehl. `irm | iex` kann dem Skript keine Argumente übergeben.

| Variable | Wirkung |
|---|---|
| `QX_VERSION` | Installiert dieses Release-Tag, zum Beispiel `v1.0.0`, statt des neuesten |
| `QX_REPO` | Installiert aus den Releases eines anderen Repositorys, zum Beispiel eines Forks: `you/qx` |
| `QX_ZIP` | Installiert eine bereits heruntergeladene Release-ZIP-Datei; `SHA256SUMS` muss im selben Ordner liegen |
| `QX_NO_MODIFY_PATH` | Auf `1` setzen, damit Ihr `PATH` unverändert bleibt |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Eingabeaufforderung:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### Das Skript vor dem Ausführen lesen

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

Jedes Release enthält außerdem eine Kopie von `install.ps1`, die in seiner `SHA256SUMS` aufgeführt ist.

## Release-ZIP

1. Öffnen Sie <https://github.com/Tlkh201313/qx/releases/latest> und laden Sie `SHA256SUMS` und eine ZIP-Datei herunter:
   - `qx-x86_64-pc-windows-msvc.zip` für die meisten PCs (Intel oder AMD).
   - `qx-aarch64-pc-windows-msvc.zip` für ARM64-PCs (zum Beispiel Snapdragon).

   Welche Sie brauchen, sehen Sie, wenn Sie in PowerShell `$env:PROCESSOR_ARCHITECTURE` ausführen: `AMD64` oder `ARM64`.
   Die folgenden Befehle verwenden den x64-Namen; unter ARM64 nehmen Sie stattdessen `qx-aarch64-pc-windows-msvc.zip`.

2. Öffnen Sie ein Terminal in dem Ordner mit den Downloads (zum Beispiel mit `cd $HOME\Downloads` in
   PowerShell) und prüfen Sie den Hash. Der ausgegebene Hash muss der Zeile der ZIP-Datei in `SHA256SUMS` entsprechen.

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   Eingabeaufforderung:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash prüft das für Sie und gibt `OK` aus:

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. Entpacken und installieren.

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   Eingabeaufforderung:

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

4. Wird `qx` in einem neuen Terminal nicht gefunden, fügen Sie `%USERPROFILE%\.cargo\bin` Ihrer Benutzervariablen `PATH` hinzu
   oder lassen Sie das Installer-Skript die heruntergeladene ZIP-Datei installieren; es übernimmt diesen Schritt:

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**PC ohne Internetverbindung:** Kopieren Sie die ZIP-Datei, `SHA256SUMS` und `install.ps1` aus einem Release in einen Ordner auf dem PC,
öffnen Sie PowerShell in diesem Ordner und führen Sie dann aus:

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

Sie benötigen [Rust](https://rustup.rs) 1.82 oder neuer mit der standardmäßigen Windows-Toolchain (MSVC; rustup
bietet an, die dafür nötigen Visual Studio C++ Build Tools zu installieren). Die Befehle sind in
PowerShell, Eingabeaufforderung und Git Bash dieselben. Der erste Befehl baut das neueste `master`, der zweite ein Release,
der dritte einen Commit:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo legt `qx.exe` direkt in `%USERPROFILE%\.cargo\bin` ab, daher gibt es keinen `deploy`-Schritt. Liegt dort bereits eine
`qx.exe` von einem anderen Installationsweg, bricht cargo mit
`binary qx.exe already exists in destination` ab; mit `--force` ersetzen Sie sie.

Führen Sie nicht `cargo install qx` aus: Der Name `qx` auf crates.io gehört zu einem fremden Projekt.

## Aus einem Klon

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

In Git Bash lautet die letzte Zeile `./target/release/qx.exe deploy`. Auch `cargo install --path . --locked`
aus dem Klon funktioniert.

## Agents einrichten

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

Starten Sie danach Ihre Agents neu. `qx setup` ändert nur den qx-Eintrag jeder Konfiguration und legt eine Sicherung
neben der Datei ab (`<name>.qx-bak`). Um nur einen Agent einzurichten, nennen Sie ihn: `qx setup claude-code`. Die
[README](../README.md#works-with) listet alle unterstützten Agents auf.

## Aktualisieren

Führen Sie denselben Installationsbefehl erneut aus. `qx deploy` ersetzt `qx.exe` auch dann, wenn Agents es gerade ausführen:
Die laufenden Kopien behalten die alte Datei, bis sie beendet werden, und das nächste Deploy löscht die alte Datei.
`cargo install` kann eine `qx.exe`, die ein Agent ausführt, nicht ersetzen (`Access is denied`). Schließen Sie
zuerst Ihre Agents oder bauen Sie in einen anderen Ordner und installieren Sie von dort aus:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## Deinstallieren

1. Entfernen Sie qx aus der Konfiguration jedes Agents und schließen Sie dann Ihre Agents (Windows kann eine `qx.exe`
   nicht löschen, die noch läuft):

   ```powershell
   qx setup --remove all
   ```

2. Löschen Sie `qx.exe` und jede alte Kopie, die ein Deploy daneben zurückgelassen hat (`qx.exe.old-<number>`):

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   Ist `CARGO_HOME` gesetzt, liegen die Dateien in `$env:CARGO_HOME\bin`. Nach `cargo install` entfernt stattdessen
   `cargo uninstall qx` die `qx.exe`.

3. qx speichert sein Einsparungsprotokoll, den Befehlsverlauf, das Audit-Protokoll und Caches in `%LOCALAPPDATA%\qx`
   sowie vollständige Befehlsausgaben in `%TEMP%\qx-spool`. Löschen Sie beide Ordner, um sie zu entfernen.

4. Der Installer hat `%USERPROFILE%\.cargo\bin` Ihrer Benutzervariablen `PATH` hinzugefügt. Behalten Sie den Eintrag, wenn Rust den Ordner verwendet.
   Drücken Sie andernfalls Win+R und führen Sie `rundll32 sysdm.cpl,EditEnvironmentVariables` aus; wählen Sie
   im geöffneten Fenster unter den Benutzervariablen `Path`, klicken Sie auf **Bearbeiten** und löschen Sie diesen Eintrag.

## Fehlerbehebung

| Problem | Lösung |
|---|---|
| `qx` wird nicht erkannt | Öffnen Sie ein neues Terminal. Besteht das Problem weiter, prüfen Sie, ob `PATH` den Ordner vom Anfang dieser Seite enthält. |
| Das Installationsprogramm meldet, der Hash stimme nicht überein | Der Download wurde abgebrochen oder verändert. Führen Sie es erneut aus; installieren Sie diese ZIP-Datei nicht. |
| `qx setup` meldet, `qx.exe` existiere nicht | `qx.exe` liegt nicht im oben genannten Ordner. Führen Sie `qx deploy` von der vorhandenen Kopie aus. |
| Ein Agent verwendet noch ein altes qx | Starten Sie den Agent neu. `qx doctor` zeigt, auf welche `qx.exe` jeder Agent verweist. |
