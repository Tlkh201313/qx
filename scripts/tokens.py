"""tokens.py <name=exe>..: what qx itself puts into an agent's context, counted with two public tokenizers (needs `pip install tiktoken`).
1. the tool list and the instructions, as each client gets them. 2. what line numbers add to a read of this repo's own files, by format.
3. the reply of one plain call, against what the command printed. Reads only; the counts of other tokenizers differ, the ranking hardly."""
import json, os, subprocess, sys
from pathlib import Path
import tiktoken
ENC = {n: tiktoken.get_encoding(n) for n in ("o200k_base", "cl100k_base")}
ROOT = Path(__file__).resolve().parents[1]
def tok(s): return [len(e.encode(s, disallowed_special=())) for e in ENC.values()]
def session(exe, client, calls=()):
    env = dict(os.environ, QX_STATS="off", QX_HISTORY="off", QX_CLIENT=client)
    if client == "claude-code": env["CLAUDE_PROJECT_DIR"] = str(ROOT)
    p = subprocess.Popen([exe, "mcp"], cwd=ROOT, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    def ask(i, method, params):
        p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params}).encode() + b"\n"); p.stdin.flush()
        return json.loads(p.stdout.readline())["result"]
    init = ask(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "0"}})
    tools = ask(2, "tools/list", {})["tools"]
    got = [ask(3 + i, "tools/call", {"name": n, "arguments": a}) for i, (n, a) in enumerate(calls)]
    p.stdin.close(); p.wait(10); return init, tools, got
for name, exe in (a.split("=", 1) for a in sys.argv[1:]):
    print(f"## {name}: per session, tokens in {' / '.join(ENC)}\n| client | instructions | run | fs | output schemas | all |\n|---|---|---|---|---|---|")
    for client in ("claude-code", "codex", "opencode", "dsh", "hermes", "cursor", "grok"):
        init, tools, _ = session(exe, client); m = {t["name"]: t for t in tools}
        shown = lambda t: json.dumps({k: t[k] for k in ("name", "description", "inputSchema")}, ensure_ascii=False)
        parts = [init["instructions"], shown(m["run"]), shown(m["fs"]), "".join(json.dumps(t["outputSchema"]) for t in tools if "outputSchema" in t)]
        print(f"| {client} | " + " | ".join("/".join(map(str, tok(x))) for x in parts + ["\n".join(parts)]) + " |")
    calls = [("run", {"command": "echo hi"}), ("run", {"command": "echo hi", "cwd": str(ROOT)}), ("run", {"command": "git rev-parse --short HEAD"}), ("fs", {"op": "stat", "path": "Cargo.toml"}),
             ("fs", {"op": "read", "path": "src/warmup.rs"}), ("fs", {"op": "read", "paths": ["src/reply.rs", "src/python.rs"]}), ("fs", {"op": "grep", "pattern": "fn main"})]
    print("\n| call | chars | tokens |\n|---|---|---|")
    for (t, a), r in zip(calls, session(exe, "claude-code", calls)[2]):
        text = "".join(c.get("text", "") for c in r["content"]); print(f"| {t} {json.dumps({k: v for k, v in a.items() if k != 'cwd'})}{' + cwd' if 'cwd' in a else ''} | {len(text)} | {'/'.join(map(str, tok(text)))} |")
FORMATS = {"plain": lambda n, l: l, "N: line (now)": lambda n, l: f"{n}: {l}", "N<tab>line": lambda n, l: f"{n}\t{l}", "N|line": lambda n, l: f"{n}|{l}", "N:line": lambda n, l: f"{n}:{l}",
           "every 5th N: line": lambda n, l: f"{n}: {l}" if n % 5 == 1 else l, "every 10th N: line": lambda n, l: f"{n}: {l}" if n % 10 == 1 else l}
FILES = [str(f.relative_to(ROOT)).replace(chr(92), "/") for pat in ("src/*.rs", "src/*/*.rs", "scripts/*.py", "integrations/*/*.js") for f in sorted(ROOT.glob(pat))]
print(f"\n## real `fs read` replies as Claude Code gets them, {len(FILES)} files\n| exe | chars | tokens | lines |\n|---|---|---|---|")
for name, exe in (a.split("=", 1) for a in sys.argv[1:]):
    texts = [r["content"][0]["text"] for r in session(exe, "claude-code", [("fs", {"op": "read", "path": f}) for f in FILES])[2]]
    print(f"| {name} | {sum(map(len, texts))} | {' / '.join(str(sum(t)) for t in zip(*map(tok, texts)))} | {sum(t.count(chr(10)) for t in texts)} |")
files = [f for pat in ("src/*.rs", "src/*/*.rs", "scripts/*.py", "integrations/*/*.js", "*.md", "i18n/*.de.md") for f in sorted(ROOT.glob(pat))]
sets = {"code": [f for f in files if f.suffix != ".md"], "prose": [f for f in files if f.suffix == ".md"]}
print(f"\n## line numbers on a read, {' / '.join(ENC)}\n| files | format | tokens | over plain |\n|---|---|---|---|")
for kind, fs in sets.items():
    base = None
    for fmt, f in FORMATS.items():
        total = [0, 0]
        for p in fs:
            lines = p.read_text(encoding="utf-8").split("\n")[:2000]
            total = [a + b for a, b in zip(total, tok("\n".join(f(i + 1, l) for i, l in enumerate(lines))))]
        base = base or total
        print(f"| {kind} ({len(fs)}) | `{fmt}` | {'/'.join(map(str, total))} | {' / '.join(f'{100 * (t - b) / b:.1f}%' for t, b in zip(total, base))} |")
