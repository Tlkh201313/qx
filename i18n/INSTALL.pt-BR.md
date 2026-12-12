# Instalar o qx

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | **Português (Brasil)** | [Deutsch](INSTALL.de.md) | [Français](INSTALL.fr.md) | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

Esta página é uma tradução de [INSTALL.md](../INSTALL.md). Quando as duas diferem, a página em inglês é a correta.

O qx funciona no Windows 10 e 11 de 64 bits, em PCs x64 e ARM64. Todas as formas abaixo terminam com o `qx.exe` em
`%USERPROFILE%\.cargo\bin` (ou em `%CARGO_HOME%\bin`, quando `CARGO_HOME` está definida). Esse é o caminho que
`qx setup` grava na configuração dos seus agentes. Nenhuma delas exige permissões de administrador.

| Forma | O que você precisa | O que você obtém |
|---|---|---|
| [Instalador de uma linha](#instalador-de-uma-linha) | Nada além disso | A versão mais recente, verificada com o hash SHA-256 dela |
| [Arquivo zip da versão](#arquivo-zip-da-versão) | Um navegador | Os mesmos arquivos, instalados manualmente; também funciona offline |
| [cargo install](#cargo-install) | Rust 1.82 ou mais recente | Uma compilação a partir do código-fonte: o `master` mais recente, uma tag de versão ou um commit |
| [A partir de um clone](#a-partir-de-um-clone) | Rust 1.82 ou mais recente, Git | Uma compilação que você pode modificar |

Depois de qualquer uma delas, vá para [Configurar seus agentes](#configurar-seus-agentes).

## Instalador de uma linha

PowerShell:

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Prompt de Comando (cmd):

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

O script:

1. Baixa `qx-x86_64-pc-windows-msvc.zip` (ou `qx-aarch64-pc-windows-msvc.zip` no ARM64) e `SHA256SUMS` da versão mais recente.
2. Para sem instalar nada se o hash SHA-256 do zip não corresponder ao `SHA256SUMS`.
3. Executa `qx deploy`, que copia `qx.exe` para a pasta indicada acima.
4. Adiciona essa pasta à variável de usuário `PATH` se ela ainda não estiver lá. Depois, abra um novo terminal.

`-ExecutionPolicy Bypass` vale somente para esse processo do PowerShell.

### Opções do instalador

Defina estas variáveis de ambiente antes do comando. `irm | iex` não consegue passar argumentos para o script.

| Variável | Efeito |
|---|---|
| `QX_VERSION` | Instala esta tag de versão, por exemplo `v1.0.0`, em vez da mais recente |
| `QX_REPO` | Instala a partir das versões de outro repositório, por exemplo um fork: `you/qx` |
| `QX_ZIP` | Instala um zip de versão que você já baixou; `SHA256SUMS` precisa estar na mesma pasta |
| `QX_NO_MODIFY_PATH` | Defina como `1` para deixar o `PATH` sem alterações |

PowerShell:

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Prompt de Comando:

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash:

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### Ler o script antes de executá-lo

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

Cada versão também inclui uma cópia de `install.ps1`, listada no `SHA256SUMS` dela.

## Arquivo zip da versão

1. Abra <https://github.com/Tlkh201313/qx/releases/latest> e baixe `SHA256SUMS` e um zip:
   - `qx-x86_64-pc-windows-msvc.zip` para a maioria dos PCs (Intel ou AMD).
   - `qx-aarch64-pc-windows-msvc.zip` para PCs ARM64 (por exemplo, Snapdragon).

   Para ver qual é o seu, execute `$env:PROCESSOR_ARCHITECTURE` no PowerShell: `AMD64` ou `ARM64`.
   Os comandos abaixo usam o nome x64; no ARM64, use `qx-aarch64-pc-windows-msvc.zip` no lugar.

2. Abra um terminal na pasta que contém os downloads (por exemplo, `cd $HOME\Downloads` no
   PowerShell) e confira o hash. O hash exibido deve ser igual à linha do zip em `SHA256SUMS`.

   PowerShell:

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   Prompt de Comando:

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   O Git Bash faz a conferência para você e exibe `OK`:

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. Descompacte e instale.

   PowerShell:

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   Prompt de Comando:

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

4. Se o `qx` não for encontrado em um novo terminal, adicione `%USERPROFILE%\.cargo\bin` à variável de usuário `PATH`
   ou deixe o script do instalador instalar o zip que você baixou, o que faz essa etapa:

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**PC offline:** copie o zip, `SHA256SUMS` e `install.ps1` de uma versão para uma única pasta dele,
abra o PowerShell nessa pasta e execute:

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

Você precisa do [Rust](https://rustup.rs) 1.82 ou mais recente, com a toolchain padrão do Windows (MSVC; o rustup
se oferece para instalar o Visual Studio C++ Build Tools de que ela precisa). Os comandos são os mesmos no
PowerShell, no Prompt de Comando e no Git Bash. O primeiro compila o `master` mais recente, o segundo uma versão
e o terceiro um único commit:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

O cargo coloca `qx.exe` diretamente em `%USERPROFILE%\.cargo\bin`, por isso não há etapa `deploy`. Se um
`qx.exe` de outro método de instalação já estiver lá, o cargo para com
`binary qx.exe already exists in destination`; adicione `--force` para substituí-lo.

Não execute `cargo install qx`: o nome `qx` no crates.io pertence a um projeto sem relação.

## A partir de um clone

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

No Git Bash, a última linha é `./target/release/qx.exe deploy`. `cargo install --path . --locked`
a partir do clone também funciona.

## Configurar seus agentes

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

Depois, reinicie seus agentes. `qx setup` edita somente a entrada do qx em cada configuração e mantém um backup
ao lado do arquivo (`<name>.qx-bak`). Para configurar um único agente, informe o nome dele: `qx setup claude-code`. O
[README](../README.md#works-with) lista todos os agentes compatíveis.

## Atualizar

Execute o mesmo comando de instalação novamente. `qx deploy` substitui `qx.exe` mesmo enquanto os agentes o executam:
as cópias em execução mantêm o arquivo antigo até terminarem, e o próximo deploy exclui esse arquivo antigo.
`cargo install` não consegue substituir um `qx.exe` que um agente esteja executando (`Access is denied`). Feche
seus agentes primeiro ou compile em outra pasta e faça o deploy a partir dela:

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## Desinstalar

1. Remova o qx da configuração de cada agente e depois feche seus agentes (o Windows não consegue excluir um `qx.exe`
   que ainda está em execução):

   ```powershell
   qx setup --remove all
   ```

2. Exclua `qx.exe` e qualquer cópia antiga que um deploy tenha deixado ao lado dele (`qx.exe.old-<number>`):

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   Com `CARGO_HOME` definida, os arquivos ficam em `$env:CARGO_HOME\bin`. Depois de `cargo install`,
   `cargo uninstall qx` remove `qx.exe` em vez disso.

3. O qx guarda o registro de economia, o histórico de comandos, o log de auditoria e os caches em `%LOCALAPPDATA%\qx`, e
   as saídas completas dos comandos em `%TEMP%\qx-spool`. Exclua as duas pastas para removê-los.

4. O instalador adicionou `%USERPROFILE%\.cargo\bin` à variável de usuário `PATH`. Mantenha-a se o Rust a usar.
   Caso contrário, pressione Win+R e execute `rundll32 sysdm.cpl,EditEnvironmentVariables`; na janela
   que abrir, selecione `Path` em variáveis de usuário, clique em **Editar** e exclua essa entrada.

## Solução de problemas

| Problema | Solução |
|---|---|
| `qx` não é reconhecido | Abra um novo terminal. Se persistir, verifique se o `PATH` contém a pasta indicada no início desta página. |
| O instalador diz que o hash não corresponde | O download foi interrompido ou alterado. Execute-o novamente; não instale esse zip. |
| `qx setup` diz que `qx.exe` não existe | `qx.exe` não está na pasta indicada acima. Execute `qx deploy` a partir da cópia que você tem. |
| Um agente ainda usa um qx antigo | Reinicie o agente. `qx doctor` mostra para qual `qx.exe` cada agente aponta. |
