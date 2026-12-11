# Installer qx

[English](../INSTALL.md) | [简体中文](INSTALL.zh-CN.md) | [日本語](INSTALL.ja.md) | [한국어](INSTALL.ko.md) | [Español](INSTALL.es.md) | [Português (Brasil)](INSTALL.pt-BR.md) | [Deutsch](INSTALL.de.md) | **Français** | [Русский](INSTALL.ru.md) | [हिन्दी](INSTALL.hi.md)

Cette page est une traduction de [INSTALL.md](../INSTALL.md). En cas de différence entre les deux, la page en anglais fait foi.

qx fonctionne sous Windows 10 et 11 64 bits, sur les PC x64 et ARM64. Chaque méthode ci-dessous aboutit à `qx.exe` dans
`%USERPROFILE%\.cargo\bin` (ou `%CARGO_HOME%\bin` lorsque `CARGO_HOME` est définie). C’est le chemin que
`qx setup` écrit dans la configuration de vos agents. Aucune ne nécessite de droits d’administrateur.

| Méthode | Prérequis | Résultat |
|---|---|---|
| [Installation en une ligne](#installation-en-une-ligne) | Rien d’autre | La dernière version, vérifiée avec son hachage SHA-256 |
| [Archive zip de la version](#archive-zip-de-la-version) | Un navigateur | Les mêmes fichiers, installés à la main ; fonctionne aussi hors connexion |
| [cargo install](#cargo-install) | Rust 1.82 ou plus récent | Une compilation depuis les sources : la dernière `master`, un tag de version ou un commit |
| [Depuis un clone](#depuis-un-clone) | Rust 1.82 ou plus récent, Git | Une compilation que vous pouvez modifier |

Après l’une d’elles, passez à [Configurer vos agents](#configurer-vos-agents).

## Installation en une ligne

PowerShell :

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Invite de commandes (cmd) :

```bat
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash :

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Le script :

1. Télécharge `qx-x86_64-pc-windows-msvc.zip` (ou `qx-aarch64-pc-windows-msvc.zip` sur ARM64) et `SHA256SUMS` depuis la dernière version.
2. S’arrête sans rien installer si le hachage SHA-256 du zip ne correspond pas à `SHA256SUMS`.
3. Exécute `qx deploy`, qui copie `qx.exe` dans le dossier indiqué plus haut.
4. Ajoute ce dossier à la variable utilisateur `PATH` s’il n’y figure pas encore. Ouvrez ensuite un nouveau terminal.

`-ExecutionPolicy Bypass` ne s’applique qu’à ce processus PowerShell.

### Options du programme d’installation

Définissez ces variables d’environnement avant la commande. `irm | iex` ne peut pas transmettre d’arguments au script.

| Variable | Effet |
|---|---|
| `QX_VERSION` | Installe ce tag de version, par exemple `v1.0.0`, au lieu de la dernière |
| `QX_REPO` | Installe depuis les versions d’un autre dépôt, par exemple un fork : `you/qx` |
| `QX_ZIP` | Installe un zip de version déjà téléchargé ; `SHA256SUMS` doit se trouver dans le même dossier |
| `QX_NO_MODIFY_PATH` | Définissez-la à `1` pour laisser `PATH` inchangée |

PowerShell :

```powershell
$env:QX_VERSION = 'v1.0.0'; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
```

Invite de commandes :

```bat
set QX_VERSION=v1.0.0
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

Git Bash :

```bash
QX_VERSION=v1.0.0 powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex"
```

### Lire le script avant de l’exécuter

```powershell
irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 -OutFile install.ps1
notepad install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

Chaque version contient aussi une copie de `install.ps1`, répertoriée dans son `SHA256SUMS`.

## Archive zip de la version

1. Ouvrez <https://github.com/Tlkh201313/qx/releases/latest> et téléchargez `SHA256SUMS` et un zip :
   - `qx-x86_64-pc-windows-msvc.zip` pour la plupart des PC (Intel ou AMD).
   - `qx-aarch64-pc-windows-msvc.zip` pour les PC ARM64 (par exemple Snapdragon).

   Pour savoir lequel vous avez, exécutez `$env:PROCESSOR_ARCHITECTURE` dans PowerShell : `AMD64` ou `ARM64`.
   Les commandes ci-dessous utilisent le nom x64 ; sur ARM64, utilisez plutôt `qx-aarch64-pc-windows-msvc.zip`.

2. Ouvrez un terminal dans le dossier qui contient les téléchargements (par exemple `cd $HOME\Downloads` dans
   PowerShell) et vérifiez le hachage. Le hachage affiché doit être identique à la ligne du zip dans `SHA256SUMS`.

   PowerShell :

   ```powershell
   (Get-FileHash .\qx-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
   Get-Content .\SHA256SUMS
   ```

   Invite de commandes :

   ```bat
   certutil -hashfile qx-x86_64-pc-windows-msvc.zip SHA256
   type SHA256SUMS
   ```

   Git Bash fait la vérification à votre place et affiche `OK` :

   ```bash
   sha256sum -c SHA256SUMS --ignore-missing
   ```

3. Décompressez et installez.

   PowerShell :

   ```powershell
   Expand-Archive .\qx-x86_64-pc-windows-msvc.zip -DestinationPath .\qx -Force
   .\qx\qx.exe deploy
   ```

   Invite de commandes :

   ```bat
   if not exist qx mkdir qx
   tar -xf qx-x86_64-pc-windows-msvc.zip -C qx
   qx\qx.exe deploy
   ```

   Git Bash :

   ```bash
   unzip -o qx-x86_64-pc-windows-msvc.zip -d qx
   ./qx/qx.exe deploy
   ```

4. Si `qx` est introuvable dans un nouveau terminal, ajoutez `%USERPROFILE%\.cargo\bin` à la variable utilisateur `PATH`,
   ou laissez le script d’installation installer le zip que vous avez téléchargé, ce qui effectue cette étape :

   ```powershell
   $env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"; irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex; Remove-Item Env:QX_ZIP
   ```

**PC hors connexion :** copiez le zip, `SHA256SUMS` et `install.ps1` d’une version dans un même dossier sur ce PC,
ouvrez PowerShell dans ce dossier, puis exécutez :

```powershell
$env:QX_ZIP = "$PWD\qx-x86_64-pc-windows-msvc.zip"
powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
Remove-Item Env:QX_ZIP
```

## cargo install

Il vous faut [Rust](https://rustup.rs) 1.82 ou plus récent avec sa chaîne d’outils Windows par défaut (MSVC ; rustup
propose d’installer les Visual Studio C++ Build Tools dont elle a besoin). Les commandes sont les mêmes dans
PowerShell, l’Invite de commandes et Git Bash. La première commande compile la dernière `master`, la deuxième une version,
la troisième un seul commit :

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked
cargo install --git https://github.com/Tlkh201313/qx --tag v1.0.0 --locked
cargo install --git https://github.com/Tlkh201313/qx --rev <commit> --locked
```

cargo place `qx.exe` directement dans `%USERPROFILE%\.cargo\bin` : il n’y a donc pas d’étape `deploy`. Si un
`qx.exe` issu d’une autre méthode d’installation s’y trouve déjà, cargo s’arrête avec
`binary qx.exe already exists in destination` ; ajoutez `--force` pour le remplacer.

N’exécutez pas `cargo install qx` : le nom `qx` sur crates.io appartient à un projet sans rapport.

## Depuis un clone

```powershell
git clone https://github.com/Tlkh201313/qx
cd qx
cargo build --release --locked
target\release\qx.exe deploy
```

Dans Git Bash, la dernière ligne est `./target/release/qx.exe deploy`. `cargo install --path . --locked`
depuis le clone fonctionne aussi.

## Configurer vos agents

```powershell
qx --version
qx setup all --dry-run   # show what would change in each agent's config
qx setup all             # register qx with every agent you have installed
qx doctor                # check that each agent points at qx
```

Redémarrez ensuite vos agents. `qx setup` ne modifie que l’entrée qx de chaque configuration et conserve une sauvegarde
à côté du fichier (`<name>.qx-bak`). Pour configurer un seul agent, nommez-le : `qx setup claude-code`. Le
[README](../README.md#works-with) liste tous les agents pris en charge.

## Mettre à jour

Exécutez de nouveau la même commande d’installation. `qx deploy` remplace `qx.exe` même lorsque des agents l’exécutent :
les copies en cours d’exécution gardent l’ancien fichier jusqu’à leur arrêt, et le déploiement suivant supprime cet ancien fichier.
`cargo install` ne peut pas remplacer un `qx.exe` qu’un agent exécute (`Access is denied`). Fermez d’abord
vos agents, ou compilez dans un autre dossier et déployez depuis celui-ci :

```powershell
cargo install --git https://github.com/Tlkh201313/qx --locked --root "$env:TEMP\qx-build"
& "$env:TEMP\qx-build\bin\qx.exe" deploy
```

## Désinstaller

1. Retirez qx de la configuration de chaque agent, puis fermez vos agents (Windows ne peut pas supprimer un `qx.exe`
   encore en cours d’exécution) :

   ```powershell
   qx setup --remove all
   ```

2. Supprimez `qx.exe` et toute ancienne copie qu’un déploiement a laissée à côté (`qx.exe.old-<number>`) :

   ```powershell
   Remove-Item "$env:USERPROFILE\.cargo\bin\qx.exe*"
   ```

   Si `CARGO_HOME` est définie, les fichiers se trouvent dans `$env:CARGO_HOME\bin`. Après `cargo install`,
   `cargo uninstall qx` supprime `qx.exe` à la place.

3. qx conserve son journal des économies, l’historique des commandes, le journal d’audit et les caches dans `%LOCALAPPDATA%\qx`, et
   les sorties complètes des commandes dans `%TEMP%\qx-spool`. Supprimez les deux dossiers pour les effacer.

4. Le programme d’installation a ajouté `%USERPROFILE%\.cargo\bin` à la variable utilisateur `PATH`. Conservez-le si Rust l’utilise.
   Sinon, appuyez sur Win+R et exécutez `rundll32 sysdm.cpl,EditEnvironmentVariables` ; dans la fenêtre
   qui s’ouvre, sélectionnez `Path` sous les variables utilisateur, cliquez sur **Modifier** et supprimez cette entrée.

## Dépannage

| Problème | Solution |
|---|---|
| `qx` n’est pas reconnu | Ouvrez un nouveau terminal. Si le problème persiste, vérifiez que `PATH` contient le dossier indiqué au début de cette page. |
| Le programme d’installation indique que le hachage ne correspond pas | Le téléchargement a été interrompu ou modifié. Relancez-le ; n’installez pas ce zip. |
| `qx setup` indique que `qx.exe` n’existe pas | `qx.exe` n’est pas dans le dossier indiqué plus haut. Exécutez `qx deploy` depuis la copie que vous avez. |
| Un agent utilise encore un ancien qx | Redémarrez l’agent. `qx doctor` indique vers quel `qx.exe` pointe chaque agent. |
