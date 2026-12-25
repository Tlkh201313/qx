# What the workflow measures; edited per question.
$qx = "new=$PWD/target/release/qx.exe", "v1=$PWD/v1/x/qx.exe"
$env:PYTHONIOENCODING = 'utf-8'; $env:PYTHONDONTWRITEBYTECODE = '1'
$env:CALL_PROBE = '1'; $env:CALL_DEBUG = '0'
python -u scripts/claude_call.py 1 1 plain,plain-online,hook:new,mcphook:new,mod-line:new,mod:new,mcp:new @qx
$env:CALL_PROBE = ''
python -u scripts/claude_call.py 4 3 plain,hook:v1,hook:new,mcphook:new,mod:new,mcp:new @qx
