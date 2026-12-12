# qx installer:  irm https://raw.githubusercontent.com/Tlkh201313/qx/master/install.ps1 | iex
#
# irm | iex cannot take arguments, so options are environment variables:
#   QX_VERSION=v1.0.0        release tag to install (default: the latest release)
#   QX_REPO=owner/name       install a fork's release (default: Tlkh201313/qx)
#   QX_ZIP=C:\dl\qx-x86_64-pc-windows-msvc.zip
#                            offline install; SHA256SUMS must sit next to the zip
#   QX_NO_MODIFY_PATH=1      leave the user PATH alone
#
# Writes only to a temp folder, the cargo bin folder and HKCU:\Environment. No elevation.

# iex runs this in the caller's session: a script block keeps our variables and
# preferences out of it. Errors are thrown, never `exit`ed, so a failed install
# does not close the user's terminal.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue' # Windows PowerShell 5.1 draws a progress bar that makes downloads crawl
    # 5.1 defaults to TLS 1.0/1.1 and GitHub refuses both.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    function Fail($message) { throw "qx install: $message" }

    function Get-Asset($url, $outFile) {
        try {
            Invoke-WebRequest -Uri $url -OutFile $outFile -UseBasicParsing
        } catch {
            Fail "download failed: $url`n  $($_.Exception.Message)`n  Check QX_VERSION and QX_REPO: the release must carry this asset."
        }
    }

    # Compare PATH entries the way Windows reads them: variables expanded, no trailing slash, any case.
    function Format-Dir($dir) { [Environment]::ExpandEnvironmentVariables($dir.Trim()).TrimEnd('\') }
    function Test-OnPath($list, $dir) {
        $want = Format-Dir $dir
        foreach ($entry in ($list -split ';')) {
            if ($entry.Trim() -and (Format-Dir $entry) -ieq $want) { return $true }
        }
        return $false
    }

    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    $target = switch ($arch) {
        'AMD64' { 'x86_64-pc-windows-msvc' }
        'ARM64' { 'aarch64-pc-windows-msvc' }
        default { Fail "unsupported processor '$arch': qx needs 64-bit Windows (x64 or ARM64)." }
    }

    $repo = if ($env:QX_REPO) { $env:QX_REPO } else { 'Tlkh201313/qx' }
    if ($repo -notmatch '^[\w.-]+/[\w.-]+$') { Fail "QX_REPO must look like owner/name, got '$repo'." }
    if ($env:QX_VERSION -and $env:QX_VERSION -notmatch '^[\w.+-]+$') { Fail "QX_VERSION must be a tag such as v1.0.0, got '$($env:QX_VERSION)'." }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('qx-install-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        if ($env:QX_ZIP) {
            $zip = (Resolve-Path -LiteralPath $env:QX_ZIP).Path
            $sums = Join-Path (Split-Path -Parent $zip) 'SHA256SUMS'
            if (-not (Test-Path -LiteralPath $sums)) { Fail "SHA256SUMS not found next to $zip; refusing to install an unverified zip." }
        } else {
            $base = if ($env:QX_VERSION) { "https://github.com/$repo/releases/download/$($env:QX_VERSION)" } else { "https://github.com/$repo/releases/latest/download" }
            $zip = Join-Path $tmp "qx-$target.zip"
            $sums = Join-Path $tmp 'SHA256SUMS'
            Write-Host "qx install: downloading $base/qx-$target.zip"
            Get-Asset "$base/qx-$target.zip" $zip
            Get-Asset "$base/SHA256SUMS" $sums
        }

        # The zip must match its own line in SHA256SUMS (sha256sum format: "<hex>  <name>" or "<hex> *<name>").
        $name = Split-Path -Leaf $zip
        $expected = $null
        foreach ($line in Get-Content -LiteralPath $sums) {
            if ($line -match '^([0-9A-Fa-f]{64})\s+\*?(.+?)\s*$' -and $Matches[2] -ceq $name) { $expected = $Matches[1]; break }
        }
        if (-not $expected) { Fail "SHA256SUMS has no line for $name; nothing installed." }
        $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
        if ($actual -ine $expected) { Fail "checksum mismatch for ${name}: expected $expected, got $actual. Nothing installed." }

        $unpacked = Join-Path $tmp 'unpacked'
        Expand-Archive -LiteralPath $zip -DestinationPath $unpacked
        $fresh = Join-Path $unpacked 'qx.exe'
        if (-not (Test-Path -LiteralPath $fresh)) { Fail "$name does not contain qx.exe." }

        # deploy copies this exe to the cargo bin folder (and is safe while MCP servers run the old copy).
        & $fresh deploy | Out-Host
        if ($LASTEXITCODE -ne 0) { Fail "qx deploy failed (exit $LASTEXITCODE)." }

        # Same folder qx deploy picks.
        $binDir = if ($env:CARGO_HOME) { Join-Path $env:CARGO_HOME 'bin' } else { Join-Path $env:USERPROFILE '.cargo\bin' }
        $pathChanged = $false
        if ($env:QX_NO_MODIFY_PATH -eq '1') {
            Write-Host "qx install: QX_NO_MODIFY_PATH=1, leaving PATH alone ($binDir)."
        } else {
            $envKey = 'HKCU:\Environment'
            # Read unexpanded and write back as ExpandString so %VAR% entries survive.
            $userPath = (Get-Item -Path $envKey).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
            if (-not (Test-OnPath $userPath $binDir)) {
                $newPath = if ($userPath) { $userPath.TrimEnd(';') + ';' + $binDir } else { $binDir }
                New-ItemProperty -Path $envKey -Name Path -Value $newPath -PropertyType ExpandString -Force | Out-Null
                # Setting and clearing a dummy user variable broadcasts WM_SETTINGCHANGE to running programs.
                [Environment]::SetEnvironmentVariable('QX_PATH_REFRESH', '1', 'User')
                [Environment]::SetEnvironmentVariable('QX_PATH_REFRESH', $null, 'User')
                $pathChanged = $true
            }
            if (-not (Test-OnPath $env:Path $binDir)) { $env:Path = "$binDir;$env:Path" }
        }

        & (Join-Path $binDir 'qx.exe') --version | Out-Host
        Write-Host ''
        Write-Host 'Next:'
        Write-Host '  qx setup all    wire qx into your coding agents'
        Write-Host '  qx doctor       check the result'
        Write-Host 'Then restart your agent.'
        if ($pathChanged) { Write-Host "Added $binDir to your user PATH: open a new terminal to pick it up." }
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}
