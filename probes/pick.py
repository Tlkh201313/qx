"""Which copy of the built-in modules each way of loading them takes, and when the analysis cache reaches the disk."""
import os, subprocess as sp, tempfile, time, shutil

here = os.path.dirname(os.path.abspath(__file__))
PS = ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
show = ";(Get-Module)|%{$_.Name+' '+$_.Version+' '+$_.ModuleBase}"
ways = {
    "nothing": "1",
    "echo, Get-FileHash": "$null=echo a;$null=Get-FileHash $env:ComSpec",
    "autoload": "$null=Get-Item -LiteralPath $PSHOME|Out-String",
    "by name": "Import-Module Microsoft.PowerShell.Management,Microsoft.PowerShell.Utility;$null=Get-Item -LiteralPath $PSHOME|Out-String",
    "from PSHOME": "Import-Module $PSHOME\\Modules\\Microsoft.PowerShell.Management,$PSHOME\\Modules\\Microsoft.PowerShell.Utility;$null=Get-Item -LiteralPath $PSHOME|Out-String",
}
def run(script, extra_path=None):
    d = tempfile.mkdtemp(prefix="pick_", dir=here)
    cache = os.path.join(d, "cache")
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("PSMODULE")}
    env["PSModuleAnalysisCachePath"] = cache
    if extra_path:
        env["PSModulePath"] = extra_path
    t = time.perf_counter()
    p = sp.run(PS + [script], env=env, capture_output=True, text=True, stdin=sp.DEVNULL)
    return p, cache, time.perf_counter() - t

seven = r"C:\Program Files\PowerShell\7\Modules"
system = r"C:\Windows\system32\WindowsPowerShell\v1.0\Modules"
print("pwsh 7 modules present:", os.path.isdir(seven), shutil.which("pwsh"))
# A stand-in for PowerShell 7's copies, first on the path: a module of the same name that says it is another one.
fake = tempfile.mkdtemp(prefix="fake_", dir=here)
for n in ("Management", "Utility"):
    d = os.path.join(fake, f"Microsoft.PowerShell.{n}"); os.makedirs(d)
    open(os.path.join(d, f"Microsoft.PowerShell.{n}.psd1"), "w").write("@{ ModuleVersion='7.0.0.0'; CompatiblePSEditions=@('Core'); PowerShellVersion='3.0'; FunctionsToExport=@(); CmdletsToExport=@(%s); NestedModules=@() }" % ("'Get-Item'" if n == "Management" else "'Out-String','New-Object'"))
for label, path in (("plain", None), ("a 7.0 copy first", fake + ";" + system), ("PowerShell 7 first", seven + ";" + system)):
    if label.startswith("PowerShell") and not os.path.isdir(seven):
        continue
    for name, script in ways.items():
        p, cache, took = run(script + show, path)
        print(f"{label:17} {name:12} {took:5.2f}s cache {os.path.getsize(cache) if os.path.exists(cache) else 'none'}")
        print("   ", " | ".join(p.stdout.split("\n"))[:400], (p.stderr or "").strip()[:200])
for name, script in (("lookup, exit", "$null=Get-Command qx-no-such -ErrorAction Ignore"), ("lookup, stay 15 s", "$null=Get-Command qx-no-such -ErrorAction Ignore;Start-Sleep 15"),
                     ("Get-Item, stay", "$null=Get-Item -LiteralPath $PSHOME;Start-Sleep 15")):
    p, cache, took = run(script)
    print(f"{name:20} {took:5.2f}s cache {os.path.getsize(cache) if os.path.exists(cache) else 'none'}")
