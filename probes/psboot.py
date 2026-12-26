"""What a parked PowerShell costs in a home nobody has used, by what it runs before it waits on stdin. Needs psutil."""
import os, subprocess as sp, tempfile, time, psutil

def fresh():
    h = os.path.join(os.path.realpath(tempfile.mkdtemp(prefix="boot_")), "h")
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("QX_", "PSMODULE", "GITHUB", "RUNNER"))} | dict(USERPROFILE=h, HOME=h, APPDATA=h + r"\AppData\Roaming", LOCALAPPDATA=h + r"\AppData\Local", TEMP=h + r"\tmp", TMP=h + r"\tmp")
    for d in (env["APPDATA"], env["LOCALAPPDATA"], env["TEMP"]): os.makedirs(d)
    return env, h

WAIT = ";[Console]::Out.WriteLine('UP '+(((Get-Module)|%{$_.Name}) -join ','));[Console]::Out.Flush();$null=[Console]::In.ReadToEnd()"
NOW = "$null=Get-Item -LiteralPath $PSHOME -ErrorAction Ignore|Out-String;$qxr=New-Object IO.StreamReader([Console]::OpenStandardInput(),(New-Object Text.UTF8Encoding $false))"
BOTH = "Import-Module Microsoft.PowerShell.Management,Microsoft.PowerShell.Utility;"
V = [("nothing", "1"), ("boot today", NOW), ("import, then boot", BOTH + NOW), ("import only", BOTH + "1"), ("echo hi", "echo hi"), ("unknown name", "no-such-command-qx")]
show = r"$env:PSModulePath -split ';'|%{ '{0} {1}' -f @(Get-ChildItem $_ -Directory -ErrorAction Ignore).Count,$_ }"
print("BOOT", os.cpu_count(), "cores; machine cache path:", os.environ.get("PSModuleAnalysisCachePath"))
print(sp.run(["powershell.exe", "-NoProfile", "-Command", show], env=fresh()[0], capture_output=True, text=True).stdout, flush=True)
for name, script in V:
    env, home = fresh(); t = time.perf_counter()
    p = psutil.Popen(["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script + WAIT], env=env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL)
    up = next((l for l in (b.decode("utf-8", "replace").strip() for b in iter(p.stdout.readline, b"")) if l.startswith("UP")), "UP"); ready = time.perf_counter() - t; at = []
    for s in (0, 5, 15, 30):
        time.sleep(max(0, t + ready + s - time.perf_counter()))
        try: c = p.cpu_times(); at.append(f"+{s}s {c.user + c.system:.1f}")
        except psutil.Error: at.append(f"+{s}s gone")
    cache = os.path.join(home, r"AppData\Local\Microsoft\Windows\PowerShell\ModuleAnalysisCache")
    print(f"BOOT {name:20} up {ready:6.2f} s, cpu s {', '.join(at)}, cache {os.path.getsize(cache) if os.path.exists(cache) else 'none'}, modules {up[3:]}", flush=True)
    p.stdin.close(); p.wait(60)
