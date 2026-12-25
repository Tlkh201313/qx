# What the workflow measures; edited per question. This time: the mod, and which edits Claude may make after it saw a file through Bash.
$qx = "new=$PWD/target/release/qx.exe", "v1=$PWD/v1/x/qx.exe"
$env:PYTHONIOENCODING = 'utf-8'; $env:PYTHONDONTWRITEBYTECODE = '1'
$env:CALL_PROBE = '1'; $env:CALL_DEBUG = '25'; $env:CALL_GREP = 'qx-claude|mcp.call|hook .*fail|register.js'
# Each EDIT names a text that occurs often: "Found N matches" says the file counts as read, "has not been read" that it does not.
$env:CALL_LINES = ("echo hi", "cat Cargo.toml", 'EDIT Cargo.toml|e|E', "head -20 README.md", 'EDIT README.md|qx|QX', "grep -n fn src/near.rs", 'EDIT src/near.rs|fn |FN ', "ls -la src", "git status", "grep -c nosuchword_ Cargo.toml") -join "`n"
python -u scripts/claude_call.py 1 1 plain,hook:new,mcphook:new,mcphook-pay:new,mod:new,mod-line:new @qx
$env:CALL_PROBE = ''; $env:CALL_DEBUG = ''
$env:CALL_LINES = ("true", "echo hi", "pwd", "cat Cargo.toml", "head -50 README.md", "wc -l README.md", "ls src", "ls -la src", "grep -n fn src/near.rs", "grep -rn suggest src", "cat Cargo.toml | grep version | wc -l",
  "sed -n '1,20p' README.md", "git status --short", "git status", "python -c `"print(1)`"", "npm --version") -join "`n"
python -u scripts/claude_call.py 4 4 plain,hook:v1,mcphook:new,mcphook-pay:new,mod-line:new,mod:new @qx
