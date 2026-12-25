"""count.py <base exe> <use exe>: `N: line` against `N<tab>line` with other tokenizers and on files that are not this repo's."""
import json, os, subprocess, sys, sysconfig
from pathlib import Path
import tiktoken
from huggingface_hub import hf_hub_download
from tokenizers import Tokenizer
T = {"o200k": (lambda e: lambda s: len(e.encode(s, disallowed_special=())))(tiktoken.get_encoding("o200k_base"))}
for name, repo in {"claude (old, public)": "Xenova/claude-tokenizer", "qwen2.5": "Qwen/Qwen2.5-0.5B", "deepseek-v3": "deepseek-ai/DeepSeek-V3", "mistral-nemo": "mistralai/Mistral-Nemo-Base-2407"}.items():
    try: T[name] = (lambda t: lambda s: len(t.encode(s, add_special_tokens=False).ids))(Tokenizer.from_file(hf_hub_download(repo, "tokenizer.json")))
    except Exception as e: print("no", name, str(e)[:80])
ROOT = Path(__file__).resolve().parents[2]; lib = Path(sysconfig.get_paths()["stdlib"]); node = Path(r"C:\npm\prefix\node_modules"); node = node if node.exists() else Path(r"C:\Program Files\nodejs\node_modules")
SETS = {"this repo, Rust": sorted(ROOT.glob("src/*.rs")) + sorted(ROOT.glob("src/*/*.rs")), "Python library": sorted(lib.glob("*.py"))[:80], "npm, JavaScript": sorted(node.glob("npm/lib/**/*.js"))[:80], "npm, JSON": sorted(node.glob("npm/node_modules/*/package.json"))[:60], "npm, Markdown": sorted(node.glob("npm/docs/content/**/*.md"))[:60]}
print("| files | " + " | ".join(T) + " |\n|" + "---|" * (len(T) + 1))
for name, files in SETS.items():
    a = {t: 0 for t in T}; b = dict(a)
    for f in files:
        L = f.read_text(encoding="utf-8", errors="replace").splitlines()[:2000]
        for t, c in T.items(): a[t] += c("\n".join(f"{i}: {l}" for i, l in enumerate(L, 1))); b[t] += c("\n".join(f"{i}\t{l}" for i, l in enumerate(L, 1)))
    print(f"| {name} ({len(files)}) | " + " | ".join(f"{100 * (b[t] - a[t]) / a[t]:+.1f}% ({a[t]})" if a[t] else "" for t in T) + " |")
def ask(exe):
    p = subprocess.Popen([exe, "mcp"], cwd=ROOT, env=dict(os.environ, QX_STATS="off", QX_HISTORY="off", QX_CLIENT="claude-code"), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL); i = 0; out = []
    calls = [("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "0"}}), ("tools/list", {})] + [("tools/call", {"name": "fs", "arguments": {"op": "read", "path": str(f), "cwd": str(ROOT)}}) for f in SETS["this repo, Rust"]] + [("tools/call", {"name": "fs", "arguments": {"op": "history"}}), ("tools/call", {"name": "run", "arguments": {"command": "@list"}})]
    for m, q in calls: i += 1; p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": m, "params": q}).encode() + b"\n"); p.stdin.flush(); out.append(json.loads(p.stdout.readline())["result"])
    p.stdin.close(); p.wait(10); return out
print("\nreal replies of `fs read`, tool list and unlisted options\n| exe | " + " | ".join(T) + " |")
for n, e in (("base", sys.argv[1]), ("use", sys.argv[2])):
    o = ask(str(Path(e).resolve())); reads = [r["content"][0]["text"] for r in o[2:-2]]; tools = json.dumps([{k: t[k] for k in ("name", "description", "inputSchema")} for t in o[1]["tools"]], ensure_ascii=False)
    print(f"| {n}: reads | " + " | ".join(str(sum(map(c, reads))) for c in T.values()) + f" |\n| {n}: tools | " + " | ".join(str(c(tools)) for c in T.values()) + " |"); print("   history:", o[-2]["content"][0]["text"][:80].replace("\n", " / "), "| @list:", o[-1]["content"][0]["text"][:80].replace("\n", " / "))
