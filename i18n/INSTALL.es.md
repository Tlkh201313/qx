# Instalar qx

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | **Español** | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

Esta página es una traducción de [INSTALL.md](../INSTALL.md). Si ambas difieren, la página en inglés es la correcta.

qx funciona en Windows 10 y 11 de 64 bits, en PC x64 y ARM64. Todos los métodos de abajo terminan con `qx.exe` en
`%USERPROFILE%\.cargo\bin` (o en `%CARGO_HOME%\bin` cuando `CARGO_HOME` está definida). Esa es la ruta que
`qx setup` escribe en la configuración de sus agentes. Ninguno requiere permisos de administrador.

| Método | Necesita | Obtiene |
|---|---|---|
| [Instalador de una sola línea](#instalador-de-una-sola-línea) | Nada más | La última versión, verificada con su hash SHA-256 |
| [Archivo zip de la versión](#archivo-zip-de-la-versión) | Un navegador | Los mismos archivos, instalados a mano; también funciona sin conexión |
| [cargo install](#cargo-install) | Rust 1.82 o superior | Una compilación desde el código fuente: la rama `master` más reciente, una etiqueta de versión o un commit |
| [Desde un clon](#desde-un-clon) | Rust 1.82 o superior, Git | Una compilación que puede modificar |

Después de cualquiera de ellos, vaya a [Configurar sus agentes](#configurar-sus-agentes).

## Instalador de una sola línea

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Símbolo del sistema (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

El script:

1. Descarga `qx-x86_64-pc-windows-msvc.zip` (o `qx-aarch64-pc-windows-msvc.zip` en ARM64) y `SHA256SUMS` de la última versión.
2. Se detiene sin instalar nada si el hash SHA-256 del zip no coincide con `SHA256SUMS`.
3. Ejecuta `qx deploy`, que copia `qx.exe` en la carpeta indicada arriba.
4. Agrega esa carpeta a la variable de usuario `PATH` si todavía no está. Después, abra una nueva ventana de terminal.

`-ExecutionPolicy Bypass` se aplica solo a ese proceso de PowerShell.

### Opciones del instalador

Defina estas variables de entorno antes del comando. `irm | iex` no puede pasar argumentos al script.

| Variable | Efecto |
|---|---|
| `QX_VERSION` | Instala esta etiqueta de versión, por ejemplo `v1.0.0`, en lugar de la última |
| `QX_REPO` | Instala desde las versiones de otro repositorio, por ejemplo un fork: `you/qx` |
| `QX_ZIP` | Instala un zip de versión que ya descargó; `SHA256SUMS` debe estar en la misma carpeta |
| `QX_NO_MODIFY_PATH` | Defínala como `1` para dejar `PATH` sin cambios |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Símbolo del sistema:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### Leer el script antes de ejecutarlo

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

Cada versión incluye también una copia de `install.ps1`, que figura en su `SHA256SUMS`.

## Archivo zip de la versión

1. Abra <https://github.com/Tlkh201313/qx/releases/latest> y descargue `SHA256SUMS` y un zip:
   - `qx-x86_64-pc-windows-msvc.zip` para la mayoría de los PC (Intel o AMD).
   - `qx-aarch64-pc-windows-msvc.zip` para los PC ARM64 (por ejemplo, Snapdragon).

   Para saber cuál tiene, ejecute `$env:PROCESSOR_ARCHITECTURE` en PowerShell: `AMD64` o `ARM64`.

2. Compruebe el hash. El hash mostrado debe ser igual a la línea del zip en `SHA256SUMS`.

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   Símbolo del sistema:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash lo comprueba por usted y muestra `OK`:

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. Descomprima e instale.

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx
   .\qx\qx.exe deploy
   ```

   Símbolo del sistema:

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

4. Si `qx` no se encuentra en una nueva ventana de terminal, agregue `%USERPROFILE%\.cargo\bin` a la variable de usuario `PATH`,
   o instale con el script y `QX_ZIP`, que realiza ese paso:

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
   powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
   ```

**PC sin conexión:** copie en él el zip, `SHA256SUMS` y `install.ps1` de una versión y ejecute después, en esa carpeta,
el comando con `QX_ZIP` de arriba.

## cargo install

Necesita [Rust](https://rustup.rs) 1.82 o superior con su cadena de herramientas predeterminada para Windows (MSVC; rustup
ofrece instalar las Visual Studio C++ Build Tools que necesita). Los comandos son los mismos en
PowerShell, Símbolo del sistema y Git Bash.

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked                 # latest master
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked    # a release
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked  # one commit
```

cargo coloca `qx.exe` directamente en `%USERPROFILE%\.cargo\bin`, así que no hay paso `deploy`. Si ya existe allí un
`qx.exe` de otro método de instalación, cargo se detiene con
`binary qx.exe already exists in destination`; agregue `--force` para reemplazarlo.

No ejecute `cargo install qx`: el nombre `qx` en crates.io pertenece a un proyecto no relacionado.

## Desde un clon

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

En Git Bash, la última línea es `./target/release/qx.exe deploy`. `cargo install --path . --locked`
desde el clon también funciona.

## Configurar sus agentes

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

Después reinicie sus agentes. `qx setup` solo edita la entrada de qx de cada configuración y guarda una copia de seguridad
junto al archivo (`<name>.qx-bak`). Para configurar un solo agente, indique su nombre: `qx setup claude-code`. El
[README](../README.md#works-with) enumera todos los agentes compatibles.

## Actualizar

Ejecute de nuevo el mismo comando de instalación. `qx deploy` reemplaza `qx.exe` incluso mientras los agentes lo ejecutan:
las copias en ejecución conservan el archivo antiguo hasta que terminan, y el siguiente despliegue lo elimina.
`cargo install` no puede reemplazar un `qx.exe` que un agente esté ejecutando (`Access is denied`). Cierre
primero sus agentes, o compile en otra carpeta y despliegue desde allí:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## Desinstalar

```powershell
qx setup --remove all                          # take qx out of every agent's config
Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe"
```

Con `CARGO_HOME` definida, el archivo es `$env:CARGO_HOME\bin\qx.exe`; después de `cargo install`,
`cargo uninstall qx` lo elimina. qx guarda su registro de ahorro, el historial de comandos, el registro de auditoría y
las cachés en `%LOCALAPPDATA%\qx`, y las salidas completas de los comandos en `%TEMP%\qx-spool`; elimine ambas carpetas
para borrarlos. Deje `%USERPROFILE%\.cargo\bin` en `PATH` si Rust lo usa.

## Solución de problemas

| Problema | Solución |
|---|---|
| `qx` no se reconoce | Abra una nueva ventana de terminal. Si el problema continúa, compruebe que `PATH` contiene la carpeta indicada al principio de esta página. |
| El instalador indica que el hash no coincide | La descarga se interrumpió o se modificó. Ejecútelo de nuevo; no instale ese zip. |
| `qx setup` indica que `qx.exe` no existe | `qx.exe` no está en la carpeta indicada arriba. Ejecute `qx deploy` desde la copia que tenga. |
| Un agente sigue usando un qx antiguo | Reinicie el agente. `qx doctor` muestra a qué `qx.exe` apunta cada agente. |
