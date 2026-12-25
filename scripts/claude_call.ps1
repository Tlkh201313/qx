# What the workflow measures; edited per question.
$qx = "new=$PWD/target/release/qx.exe", "v1=$PWD/v1/x/qx.exe"
$env:PYTHONIOENCODING = 'utf-8'; $env:PYTHONDONTWRITEBYTECODE = '1'
$env:CALL_PROBE = '1'; $env:CALL_DEBUG = '40'; $env:CALL_GREP = 'qx-claude|skipped|mcp.call|hook .*fail'; $env:CALL_LINES = "true`necho hi`ncat Cargo.toml`ngit status`ngrep -rn nosuchword_ src"
python -u scripts/claude_call.py 1 1 mod:new,mcphook-pay:new @qx
$env:CALL_PROBE = ''; $env:CALL_LINES = ''
foreach ($scan in 'as the runner comes', 'Defender on') {
  if ($scan -eq 'Defender on') {
    $p = Get-MpPreference
    if ($p.ExclusionPath) { Remove-MpPreference -ExclusionPath $p.ExclusionPath }
    Set-MpPreference -DisableRealtimeMonitoring $false
    Start-Sleep 20
  }
  "## $scan"
  Get-MpComputerStatus | Format-List RealTimeProtectionEnabled
  python -u scripts/shell_cost.py 40 @qx
  python -u scripts/claude_call.py 3 3 plain,hook:new,hook-pay:new,mcphook:new,mcphook-pay:new,mod:new @qx
}
