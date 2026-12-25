"""locale_all.py <git.exe>..: for every locale Windows knows, set as the user's: does git see the same characters with LC_CTYPE=.ACP as with nothing set?"""
import collections, json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path
T = Path(tempfile.mkdtemp(prefix="loc_"))
BASE = {k: v for k, v in os.environ.items() if k.upper() not in ("LC_ALL", "LC_CTYPE", "LANG") and not k.upper().startswith("GIT_")}
(T / "info.rs").write_text(r'''
#[link(name="kernel32")] extern "system" { fn GetUserDefaultLocaleName(b:*mut u16,n:i32)->i32; fn GetUserDefaultLCID()->u32; fn GetThreadLocale()->u32; fn GetACP()->u32;
 fn GetLocaleInfoEx(l:*const u16,t:u32,b:*mut u16,n:i32)->i32; fn GetLocaleInfoW(l:u32,t:u32,b:*mut u16,n:i32)->i32; }
fn main(){unsafe{let mut b=[0u16;128];let n=GetUserDefaultLocaleName(b.as_mut_ptr(),128) as usize;let name=String::from_utf16_lossy(&b[..n.max(1)-1]);
 let mut cp=0u32;GetLocaleInfoEx(b.as_ptr(),0x20001004,&mut cp as *mut u32 as *mut u16,2);
 let s=|t:u32|{let mut v=[0u16;200];let n=GetLocaleInfoEx(b.as_ptr(),t,v.as_mut_ptr(),200) as usize;String::from_utf16_lossy(&v[..n.max(1)-1])};
 println!("{}|{:x}|{:x}|{}|{}|{}|{}",name,GetUserDefaultLCID(),GetThreadLocale(),cp,GetACP(),s(0x1001),s(0x1002));}}''')
subprocess.run(["rustc", "-O", str(T / "info.rs"), "-o", str(T / "info.exe")], check=True, capture_output=True)
ps = subprocess.Popen(["powershell", "-NoProfile", "-NoLogo", "-Command", "-"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8")
def shell(line):
    ps.stdin.write(line + "; '<end>'\n"); ps.stdin.flush(); out = []
    while (l := ps.stdout.readline().strip()) != "<end>": out.append(l)
    return out
names = shell("[Globalization.CultureInfo]::GetCultures('SpecificCultures') | ForEach-Object Name")
print(len(names), "locales;", sys.getwindowsversion())
gits = {}
for g in sys.argv[1:]:
    v = subprocess.run([g, "--version"], capture_output=True, text=True, env=BASE).stdout.strip(); gits[f"{v} {Path(g).parts[-3]}"] = g
print(gits)
def run(g, d, *a, inp=None, **e):
    t = time.perf_counter(); r = subprocess.run([g, *a], cwd=d, env=dict(BASE, **e), input=inp, stdin=subprocess.DEVNULL if inp is None else None, capture_output=True)
    return (time.perf_counter() - t) * 1e3, (r.returncode, r.stdout, r.stderr)
CLASSES = "alpha digit alnum upper lower space blank punct print graph cntrl xdigit".split()
g0 = sys.argv[1]; tab = T / "tab"; tab.mkdir(); run(g0, tab, "init", "-q")
(tab / "t").write_bytes(b"".join(b"%c%02x " % (97 + i, b) + bytes([b]) + b"\n" for i in range(14) for b in range(1, 256) if b != 10)); 
pats = [x for i, c in enumerate(CLASSES) for x in ("-e", f"^{chr(97 + i)}.. [[:{c}:]]$")] + ["-e", r"^m.. \w$", "-e", "^n.. .$"]
(tab / ".gitignore").write_bytes(b"".join(b"%02x" % a + bytes([a]) + b"\n" for a in range(128, 256)))
pairs = b"".join(b"%02x" % a + bytes([b]) + b"\0" for a in range(128, 256) for b in range(128, 256))
run(g0, tab, "add", "t", ".gitignore")
def table(g, **e):
    ms, a = run(g, tab, "grep", "-a", "-h", "-E", *pats, "--", "t", **e); _, b = run(g, tab, "grep", "-a", "-h", "-i", "-E", "-e", "^d.. [[:upper:]]$", "-e", "^e.. [a-z]$", "--", "t", **e)
    _, c = run(g, tab, "check-ignore", "--no-index", "-z", "--stdin", inp=pairs, **e); return ms, (a, b, c)
plain_c = {n: table(g, LC_CTYPE="C")[1] for n, g in gits.items()}
bad = collections.defaultdict(list); times = collections.defaultdict(list); seen = collections.Counter(); rows = []
start = time.time()
for name in names:
    if out := shell(f"Set-Culture '{name}'"): print("Set-Culture", name, out[:1])
    info = subprocess.run([str(T / "info.exe")], capture_output=True, text=True, encoding="utf-8").stdout.strip(); rows.append(info); f = info.split("|")
    if f[0].lower() != name.lower(): bad["not taken over"].append((name, info)); continue
    for n, g in gits.items():
        t0, a = table(g); t1, b = table(g, LC_CTYPE=".ACP"); kind = "C" if a == plain_c[n] else "a code page"
        times[n, kind, "nothing"].append(t0); times[n, kind, ".ACP"].append(t1); seen[n, kind, f[3], "same" if a == b else "DIFFERENT"] += 1
        if a != b: bad[f"{n}: other characters, without the variable git has {kind}"].append(info)
print(f"{time.time() - start:.0f} s")
for k, v in sorted(seen.items()): print("count", k, v)
for k, v in times.items(): print("ms", k, f"median {statistics.median(v):.1f}, n={len(v)}, max {max(v):.1f}")
for k, v in bad.items(): print("\n##", k, len(v)); [print("  ", x) for x in v]
lcids = collections.Counter(r.split("|")[1] for r in rows); print("\nLCIDs shared by several:", [(k, v) for k, v in lcids.items() if v > 1])
print("thread locale is not the user's:", [r for r in rows if r.split("|")[1] != r.split("|")[2]][:20])

# The commands whose answer could depend on the locale, in the user locales that matter most.
d = T / "loc"; d.mkdir(); q = lambda *a: run(g0, d, *a)
q("init", "-q", "-b", "main"); q("config", "user.name", "J\u00fcrg"); q("config", "user.email", "t@t")
(d / ".gitattributes").write_text("*.c diff=cpp\n*.py diff=python\n"); words = "\u00c9t\u00e9 stra\u00dfe \u00fcber na\u00efve CAF\u00c9 caf\u00e9 \u0130I\u0131i \u4e2d \u0412\u041e\u0414\u0410 \u0432\u043e\u0434\u0430 \u6771\u4eac \u30a2\n"
for f, enc in (("u.txt", "utf-8"), ("l.txt", "cp1252"), ("u.c", "utf-8"), ("l.c", "cp1252"), ("k.txt", "cp1251"), ("j.txt", "cp932"), ("t.txt", "cp1254"), ("\u00c9t\u00e9.txt", "utf-8"), ("\u6771\u4eac.txt", "utf-8")):
    body = words + "int \u00e9t\u00e9(void)\n{\n" + "".join(f"  a{i} = \u00e9{i};\n" for i in range(20)) + "}\n"; (d / f).write_bytes(body.encode(enc, "replace"))
q("add", "."); q("commit", "-qm", "\u00c9t\u00e9 \u00e0 la plage \u0412\u041e\u0414\u0410 \u0130STANBUL \u6771\u4eac")
(d / ".gitignore").write_bytes("\u00ca.log\n\u0432\u043e\u0434\u0430.log\n\u4f4a.log\n".encode())
for f in ("\u00ca", "\u00da", "\u0432\u043e\u0434\u0430", "\u0433\u043e\u0434\u0430", "\u4f4a", "\u4f5a"): (d / f"{f}.log").write_text("x")
for f in ("u.txt", "l.txt", "u.c", "l.c"): (d / f).write_bytes((d / f).read_bytes().replace(b"a15 =", b"b15\xe9 =").replace(b"a16", b"a\xc3\xa916"))
ASKS = [["grep", "-i", "\u00c9T\u00c9"], ["grep", "-ic", "-E", "caf\u00c9"], ["grep", "-i", "\u0412\u041e\u0414\u0410"], ["grep", "-i", "\u0131I"], ["grep", "-i", "istanbul"], ["grep", "-oE", "[[:alpha:]]+"], ["grep", "-ohE", r"\w+"], ["grep", "-ohP", r"\w+"], ["grep", "-ciP", "\u00c9"], ["grep", "-w", "t"], ["grep", "-n", "\u6771"],
    ["log", "-i", "--grep=\u00e9T\u00c9", "--oneline"], ["log", "-i", "--grep=\u0432\u043e\u0434\u0430", "--oneline"], ["log", "-i", "--grep=istanbul", "--oneline"], ["log", "-G[[:upper:]]\u00c9", "--oneline"], ["log", "-S[[:alpha:]]\u00e9", "--pickaxe-regex", "--oneline"], ["log", "-i", "--author=J\u00dcRG", "--oneline"], ["diff"], ["diff", "--word-diff", "--word-diff-regex=[[:alnum:]]+"], ["diff", "--word-diff=porcelain", "--", "u.c", "l.c"], ["diff", "--stat"], ["diff", "--name-status"],
    ["status", "--short"], ["status"], ["status", "--porcelain=v2", "--branch"], ["ls-files"], ["ls-files", "-o", "--exclude-standard"], ["-c", "core.quotepath=off", "ls-files"], ["log", "-1", "--date=format:%A %B %x %X %Z", "--format=%ad %an %s"], ["log", "-1", "--stat"], ["show", "--name-only"], ["nonsense"], ["log", "no-such-rev"], ["blame", "HEAD", "--", "u.c"], ["shortlog", "-s", "HEAD"], ["rev-parse", "HEAD"]]
for name in "en-US tr-TR ja-JP de-DE hi-IN ru-RU cs-CZ el-GR zh-CN zh-TW ko-KR ar-SA he-IL th-TH vi-VN uk-UA en-150 en-DE az-Latn-AZ sr-Latn-RS sr-Cyrl-RS".split():
    shell(f"Set-Culture '{name}'"); info = subprocess.run([str(T / "info.exe")], capture_output=True, text=True, encoding="utf-8").stdout.strip()
    for n, g in gits.items():
        other = {".ACP": [], "C": []}
        for a in ASKS:
            want = run(g, d, *a)[1]
            for v in other:
                if run(g, d, *a, LC_CTYPE=v)[1] != want: other[v].append(" ".join(a))
        print(json.dumps({"locale": info, "git": n, "asked": len(ASKS), "other answers": other}))
shell("Set-Culture en-US")
