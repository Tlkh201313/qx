"""sizes.py <link map>: bytes of an exe per crate and section, and its largest symbols. The map: cargo rustc --release -- -C strip=none -C link-arg=/MAP:<file>"""
import collections, re, sys
text = open(sys.argv[1], encoding="utf-8", errors="replace").read()
segs = {}
for m in re.finditer(r"^ ([0-9a-f]{4}):([0-9a-f]{8}) ([0-9a-f]{8})H (\S+)\s+(CODE|DATA)", text, re.M):
    segs.setdefault(int(m[1], 16), []).append((int(m[2], 16), int(m[3], 16), m[4]))
syms = collections.defaultdict(dict)
for m in re.finditer(r"^ ([0-9a-f]{4}):([0-9a-f]{8})\s+(\S+)\s+([0-9a-f]{16})\s*(.*)$", text, re.M):
    if int(m[1], 16) in segs: syms[int(m[1], 16)].setdefault(int(m[2], 16), (m[3], m[5].split()[-1] if m[5] else ""))
def crate(name, obj):
    v0 = re.match(r"_R[A-Za-z]*?.*?C(?:s[0-9a-zA-Z]*_)?(\d+)_?([A-Za-z_]\w*)", name)
    if name.startswith("_R") and v0: return v0[2][:int(v0[1])]
    old = re.match(r"_ZN(\d+)(.+)", name)
    if old:
        w = old[2][:int(old[1])]; inner = re.match(r"_?\$?LT\$(?:\$?RF\$|\$?BP\$|dyn\$u20\$|mut\$u20\$)*([a-z_0-9]+)", w)
        return inner[1] if inner else w
    if name.startswith(("anon.", "__unnamed", "alloc_", "str.", "switch.table", "vtable")): return "(constants, no name)"
    return f"[{obj}]" if ":" in obj or obj.endswith((".obj", ".o")) else "(other)"
per = collections.defaultdict(collections.Counter); big = []
for s, table in syms.items():
    ends = max(a + n for a, n, _ in segs[s]); at = sorted(table)
    for i, a in enumerate(at):
        n = (at[i + 1] if i + 1 < len(at) else ends) - a; name, obj = table[a]; sec = next((x for o, l, x in segs[s] if o <= a < o + l), segs[s][-1][2]).split("$")[0]
        per[crate(name, obj)][sec] += n; big.append((n, sec, name, obj))
secs = collections.Counter()
for c in per.values(): secs.update(c)
print("sections by symbols:", dict(secs.most_common())); cols = [x for x, _ in secs.most_common(5)]
print("| crate | KB | " + " | ".join(cols) + " |\n" + "|---" * (2 + len(cols)) + "|")
for c, v in sorted(per.items(), key=lambda x: -sum(x[1].values()))[:32]: print(f"| {c} | {sum(v.values()) / 1024:.0f} | " + " | ".join(f"{v[x] / 1024:.0f}" for x in cols) + " |")
print("largest symbols:")
for n, sec, name, obj in sorted(big, reverse=True)[:45]: print(f"{n / 1024:8.1f}K {sec} {name[:150]} {obj}")
