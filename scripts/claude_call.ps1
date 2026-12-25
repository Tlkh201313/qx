# What the workflow measures; edited per question.
$qx = "new=$PWD/target/release/qx.exe", "v1=$PWD/v1/x/qx.exe"
$env:PYTHONIOENCODING = 'utf-8'
$env:CALL_PROBE = '1'
python -u scripts/claude_call.py 1 1 plain,plain-shell,hook:new,hook:v1,probe,mcphook,mod,mcp @qx
