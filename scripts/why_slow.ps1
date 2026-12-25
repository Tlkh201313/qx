# why_slow.ps1: where a qx command spends its time on this PC, next to git, cmd and Git Bash. About two minutes.
#   powershell -NoProfile -ExecutionPolicy Bypass -File why_slow.ps1
# It changes no setting and only writes to a temp folder of its own, which it removes. Started as administrator it
# also asks Microsoft Defender what it scanned. The user's name is taken out of what it prints.
param([int]$Runs = 21)
$ErrorActionPreference = 'Stop'
$dir = Join-Path ([IO.Path]::GetTempPath()) ('qxwhy-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $dir | Out-Null
function Say($text) { ("$text" -replace [regex]::Escape($env:USERPROFILE), '~') -replace "\b$([regex]::Escape($env:USERNAME))\b", '<user>' }
function Median($v) { $s = @($v | Sort-Object); $s[[int][math]::Floor($s.Count / 2)] }

function Start-Timed($exe, $arguments, $vars) {
    $i = New-Object Diagnostics.ProcessStartInfo $exe, $arguments
    $i.UseShellExecute = $false; $i.CreateNoWindow = $true; $i.WorkingDirectory = $repo
    $i.RedirectStandardInput = $true; $i.RedirectStandardOutput = $true; $i.RedirectStandardError = $true
    foreach ($k in $vars.Keys) { $i.EnvironmentVariables[$k] = $vars[$k] }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($i)
    $p.StandardInput.Close()
    $err = $p.StandardError.ReadToEndAsync(); [void]$p.StandardOutput.ReadToEnd(); [void]$err.Result
    $p.WaitForExit()
    $clock.Elapsed.TotalMilliseconds
}

# Each row: name, exe, arguments, environment. The rows take turns, so a busy moment hits all of them.
function Show-Race($title, $rows) {
    $times = @{}; $first = @{}
    foreach ($r in $rows) { $times[$r[0]] = @(); $first[$r[0]] = Start-Timed $r[1] $r[2] $r[3] }
    for ($n = 0; $n -lt $Runs; $n++) {
        $order = if ($n % 2) { $rows } else { $rows[($rows.Count - 1)..0] }
        foreach ($r in $order) { $times[$r[0]] += Start-Timed $r[1] $r[2] $r[3] }
    }
    "`n## $title (ms, $Runs runs)"
    '| what | first | best | median |'; '|---|---|---|---|'
    foreach ($r in $rows) { '| {0} | {1:N0} | {2:N0} | {3:N0} |' -f $r[0], $first[$r[0]], ($times[$r[0]] | Measure-Object -Minimum).Minimum, (Median $times[$r[0]]) }
}

try {
    $qx = @(Get-Command qx -All -CommandType Application, ExternalScript -ErrorAction SilentlyContinue | ForEach-Object { $_.Source })
    if (-not $qx) { throw 'qx is not on PATH' }
    $exe = @($qx | Where-Object { $_ -like '*.exe' })[0]
    if (-not $exe) { throw "qx is a script here, not an exe: $qx" }
    $git = (Get-Command git -CommandType Application)[0].Source
    $gitRoot = Split-Path (Split-Path $git)
    $bash = @("$gitRoot\bin\bash.exe", "$env:ProgramFiles\Git\bin\bash.exe", "$env:LOCALAPPDATA\Programs\Git\bin\bash.exe" | Where-Object { Test-Path $_ })[0]
    $realGit = @("$gitRoot\ucrt64\bin\git.exe", "$gitRoot\mingw64\bin\git.exe", $git | Where-Object { Test-Path $_ })[0]

    '## This PC'
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    'CPU: {0}, {1} threads. Windows {2}. Power: {3}' -f $cpu.Name.Trim(), $env:NUMBER_OF_PROCESSORS, [Environment]::OSVersion.Version, ((powercfg /getactivescheme) -replace '.*\((.*)\).*', '$1')
    $av = Get-CimInstance -Namespace root/SecurityCenter2 -ClassName AntiVirusProduct -ErrorAction SilentlyContinue | ForEach-Object { $_.displayName }
    "Virus scanners: $($av -join ', ')"
    try { $mp = Get-MpComputerStatus; "Defender: real time $($mp.RealTimeProtectionEnabled), behavior $($mp.BehaviorMonitorEnabled), Smart App Control $($mp.SmartAppControlState)" } catch { 'Defender: no answer' }
    "Git Bash: $(Say $bash)"

    "`n## qx here"
    foreach ($q in $qx) { Say "on PATH: $q" }
    $f = Get-Item $exe
    'file: {0:N1} MB, written {1:yyyy-MM-dd}, sha256 {2}, signature {3}, link {4}' -f ($f.Length / 1MB), $f.LastWriteTime, (Get-FileHash $exe).Hash.Substring(0, 16), (Get-AuthenticodeSignature $exe).Status, $f.LinkType
    "marked as downloaded: $([bool](Get-Item $exe -Stream Zone.Identifier -ErrorAction SilentlyContinue))"
    "version: $(& $exe --version)"
    $p = Start-Process $exe 'sleep 2' -PassThru -WindowStyle Hidden; Start-Sleep -Milliseconds 900
    "loaded DLLs: $(Say (($p.Modules | ForEach-Object { if ($_.FileName -like "$env:windir*") { $_.ModuleName } else { $_.FileName } }) -join ' '))"
    $p.WaitForExit()

    # A repo with 120 commits, so that `git log --stat -n 100` has something to print.
    $repo = Join-Path $dir 'repo'; New-Item -ItemType Directory $repo | Out-Null
    & $git -C $repo init -q
    $s = New-Object Text.StringBuilder
    for ($n = 1; $n -le 120; $n++) {
        [void]$s.Append("commit refs/heads/race`ncommitter t <t@example.com> $(1700000000 + $n) +0000`ndata 9`ncommit $("$n".PadLeft(2).Substring(0, 2))`n")
        for ($k = 0; $k -lt 6; $k++) { $body = "file $k`n" + ("line $n`n" * (3 + $k)); [void]$s.Append("M 100644 inline src/dir$k/file$(($n + $k) % 9).txt`ndata $($body.Length)`n$body`n") }
    }
    [IO.File]::WriteAllText("$dir\stream", $s.ToString(), (New-Object Text.ASCIIEncoding))
    cmd /d /c "`"$git`" -C `"$repo`" fast-import --quiet < `"$dir\stream`""
    & $git -C $repo symbolic-ref HEAD refs/heads/race
    & $git -C $repo reset -q --hard

    $copy = Join-Path $dir 'qx-copy.exe'; Copy-Item $exe $copy
    $none = @{}; $off = @{ QX_HISTORY = 'off'; QX_STATS = 'off' }
    $rows = @(
        , @('qx --version', $exe, '--version', $none)
        , @('a fresh copy of qx.exe --version', $copy, '--version', $none)
        , @('git --version', $realGit, '--version', $none)
        , @('cmd /c exit', $env:ComSpec, '/d /c exit', $none)
        , @('hostname (small, signed)', "$env:windir\System32\hostname.exe", '', $none)
        , @('bash -c exit', $bash, '-c exit', $none)
    )
    foreach ($other in 'rg', 'node', 'gh', 'cargo') { $c = @(Get-Command $other -CommandType Application -ErrorAction SilentlyContinue | Where-Object { $_.Source -like '*.exe' })[0]; if ($c) { $rows += , @("$other --version ($([int]((Get-Item $c.Source).Length / 1MB)) MB, $((Get-AuthenticodeSignature $c.Source).Status))", $c.Source, '--version', $none) } }
    Show-Race 'Only start and end' $rows

    foreach ($line in 'echo hi', 'git status', 'git log --stat -n 100') {
        $rows = @(
            , @('Git Bash', $bash, "-c `"$line`"", $none)
            , @('qx', $exe, $line, $none)
            , @('qx, history off', $exe, $line, @{ QX_HISTORY = 'off' })
            , @('qx, stats off', $exe, $line, @{ QX_STATS = 'off' })
            , @('qx, both off', $exe, $line, $off)
            , @('qx --stream', $exe, "--stream $line", $none)
            , @('qx --raw, both off', $exe, "--raw $line", $off)
        )
        if ($line -like 'git*') { $rows += , @('git itself', $realGit, $line.Substring(4), $none) }
        Show-Race $line $rows
    }

    # The MCP server, as an agent uses it: started once, then one line per command.
    $i = New-Object Diagnostics.ProcessStartInfo $exe, 'mcp'
    $i.UseShellExecute = $false; $i.CreateNoWindow = $true; $i.WorkingDirectory = $repo; $i.RedirectStandardInput = $true; $i.RedirectStandardOutput = $true
    $i.EnvironmentVariables['QX_FRESH'] = '1'
    $m = [Diagnostics.Process]::Start($i); $script:id = 0
    function Ask($method, $params) {
        $script:id++
        $m.StandardInput.WriteLine((@{ jsonrpc = '2.0'; id = $script:id; method = $method; params = $params } | ConvertTo-Json -Compress -Depth 9)); $m.StandardInput.Flush()
        do { $r = $m.StandardOutput.ReadLine() } until ($null -eq $r -or $r -match "`"id`":\s*$($script:id)\b")
    }
    Ask 'initialize' @{ protocolVersion = '2025-06-18'; capabilities = @{}; clientInfo = @{ name = 'bench'; version = '0' } }
    $m.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
    "`n## Through the qx MCP server (ms, $Runs runs)"
    '| what | best | median |'; '|---|---|---|'
    foreach ($line in 'echo hi', 'ls -laR .', 'git --version', 'git status', 'git log --stat -n 100') {
        $t = @(for ($n = 0; $n -le $Runs; $n++) { $clock = [Diagnostics.Stopwatch]::StartNew(); Ask 'tools/call' @{ name = 'run'; arguments = @{ command = $line; cwd = $repo } }; $clock.Elapsed.TotalMilliseconds }) | Select-Object -Skip 1
        '| {0} | {1:N1} | {2:N1} |' -f $line, ($t | Measure-Object -Minimum).Minimum, (Median $t)
    }
    $m.StandardInput.Close(); if (-not $m.WaitForExit(3000)) { $m.Kill() }

    "`n## What Defender scanned"
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole('Administrators')
    if (-not $admin) { 'Not asked: this needs an administrator window.' }
    elseif (-not (Get-Command New-MpPerformanceRecording -ErrorAction SilentlyContinue)) { 'Not asked: this Windows has no New-MpPerformanceRecording.' }
    else {
        $etl = Join-Path $dir 'scan.etl'
        $job = Start-Job { param($to) New-MpPerformanceRecording -RecordTo $to -Seconds 15 } -ArgumentList $etl
        Start-Sleep 4; $n = 0; $until = (Get-Date).AddSeconds(9)
        while ((Get-Date) -lt $until) { [void](Start-Timed $exe 'git status' $none); $n++ }
        [void](Wait-Job $job -Timeout 60); Remove-Job $job -Force
        "$n runs of ``qx git status`` while it recorded:"
        Say (Get-MpPerformanceReport -Path $etl -TopFiles 10 -TopProcesses 6 | Out-String -Width 220)
    }
} finally {
    if ($dir -like '*\qxwhy-*') { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
}
