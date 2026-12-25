# Is the line for INSTALL.md read as meant? `metadata` reads the settings and builds nothing.
cargo --config 'target.x86_64-pc-windows-msvc.rustflags=["-C","target-feature=+crt-static"]' metadata --no-deps --format-version 1 | Out-Null
"PowerShell $($PSVersionTable.PSVersion): exit $LASTEXITCODE"
