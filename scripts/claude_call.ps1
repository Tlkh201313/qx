# What the workflow measures; edited per question. This time: long replies, and searches with and without a match.
$qx = "new=$PWD/target/release/qx.exe", "v1=$PWD/v1/x/qx.exe"
$env:PYTHONIOENCODING = 'utf-8'; $env:PYTHONDONTWRITEBYTECODE = '1'
$env:CALL_LINES = ("cat src/hook.rs", "cat src/npm.rs | head -300", "sed -n '1,150p' src/hook.rs", "sed -n '1,400p' src/hook.rs", "head -250 src/exec.rs", "tail -100 src/exec.rs", "wc -l src/*.rs",
  "python -c \`"for i in range(120): print('row', i, 'ok')\`"", "python -c \`"for i in range(600): print('row', i, i * 7919 % 1000)\`"", "python -c \`"import json; json.loads('x')\`"",
  "grep -n nosuchword_ src/hook.rs", "grep -rn nosuchword_ src", "grep -rn 'unwrap()' src", "grep -n 'let ' src/hook.rs", "ls src", "ls -la", "git log -n 5", "git log --oneline -40", "git branch -a", "git rev-parse HEAD",
  "git diff HEAD~1", "git show HEAD", "cargo metadata --no-deps --format-version 1 | wc -c") -join "`n"
python -u scripts/claude_call.py 3 3 plain,mcphook:new,mcphook-pay:new,mod-line:new,mcp:new @qx
