"""claude_call.py <rounds> <sessions> <arms,..> <name=exe>..: what one Bash call costs inside Claude Code itself, with and without qx.
The real Claude Code (`npm i -g @anthropic-ai/claude-code`) talks to a stand-in for the API in this script, which answers with one
fixed tool call after another. A call's time runs from the answer's last byte to Claude Code's next request, which holds the result:
hooks, shell, program and Claude Code's own work. No account, no model, no key. Runs only fixed read-only lines in a copy of this repo."""
import http.server, json, os, re, shutil, statistics, subprocess, sys, tempfile, threading, time
from pathlib import Path

ROUNDS, SESSIONS, ARMS = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3].split(",")
QX = dict(a.split("=", 1) for a in sys.argv[4:])
QX = {n: str(Path(e).resolve()) for n, e in QX.items()}
REPO = Path(__file__).resolve().parents[2]
TMP = Path(tempfile.mkdtemp(prefix="qxcall_"))
WORK = TMP / "work"
subprocess.run(["git", "clone", "-q", str(REPO), str(WORK)], check=True)
CLAUDE = shutil.which("claude.exe") or str(next(Path(shutil.which("claude")).parent.glob("node_modules/@anthropic-ai/claude-code*/**/claude.exe")))
try:
    import tiktoken
    ENC = tiktoken.get_encoding("o200k_base"); tokens = lambda s: len(ENC.encode(s, disallowed_special=()))
except Exception as e:
    print("no tokenizer:", e); tokens = lambda s: round(len(s) / 3.6)
LINES = [l for l in os.environ.get("CALL_LINES", "").split("\n") if l.strip()] or [
    "true", "echo hi", "pwd", "cat Cargo.toml", "head -50 src/hook.rs", "sed -n '100,140p' src/hook.rs", "ls -la src", "wc -l src/hook.rs",
    "grep -n 'fn ' src/hook.rs", "grep -rn 'fn main' src", "grep -c nosuchword src/hook.rs", "cat src/hook.rs | grep 'fn ' | wc -l", "find . -name '*.toml'",
    "cd src && ls", "git status", "git status --short", "git log --oneline -20", "git log --stat -n 20", "git diff HEAD~3 --stat", "git diff HEAD~3", "git show --stat HEAD",
    "python -c 'print(1)'", "python --version && git --version", "node -e 'console.log(1)'", "npm --version", "cargo --version"]


class Api(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    tool, plan, got, seen = "Bash", [], [], []

    def log_message(self, *a): pass
    def reply(self, body, kind="application/json"):
        self.send_response(200); self.send_header("content-type", kind); self.send_header("content-length", str(len(body))); self.end_headers()
        self.wfile.write(body); self.wfile.flush()
    def do_HEAD(self): self.reply(b"")
    def do_GET(self): self.reply(b"{}")
    def do_POST(self):
        now = time.perf_counter(); A = Api
        req = json.loads(self.rfile.read(int(self.headers.get("content-length") or 0)) or b"{}")
        if "count_tokens" in self.path: return self.reply(b'{"input_tokens": 10}')
        if "/v1/messages" not in self.path: return self.reply(b"{}")
        names = [t.get("name") for t in req.get("tools") or []]
        A.seen.append(f"{now:.2f} {self.path} {req.get('model')} stream={req.get('stream')} tools={len(names)} " + " ".join(m["role"][0] + ":" + ("text" if isinstance(m["content"], str) else ",".join(b.get("type", "?") for b in m["content"])) for m in req["messages"][-4:]))
        msg = {"id": f"msg_{len(A.seen)}", "type": "message", "role": "assistant", "model": req.get("model"), "content": [], "stop_reason": None, "stop_sequence": None,
               "usage": {"input_tokens": 10, "output_tokens": 1}}
        if "Bash" not in names:
            block, stop = {"type": "text", "text": "ok"}, "end_turn"
        else:
            k = sum(b.get("type") == "tool_result" for m in req["messages"] if isinstance(m["content"], list) for b in m["content"])
            if k and A.got and A.got[-1]["k"] == k - 1 and "ms" not in A.got[-1]:
                A.got[-1]["ms"] = (now - A.got[-1]["at"]) * 1e3
                last = req["messages"][-1]["content"]
                if req["messages"][-1]["role"] != "user": last = next(m for m in reversed(req["messages"]) if m["role"] == "user")["content"]
                res = [b for b in last if isinstance(b, dict) and b.get("type") == "tool_result"]
                c = res[-1].get("content") if res else "?"
                A.got[-1]["text"] = c if isinstance(c, str) else "".join(x.get("text", "") for x in c or [])
                A.got[-1]["text"] = re.sub(r"\s*<system-reminder>\s*<total_tokens>.*", "", A.got[-1]["text"], flags=re.S)
                A.got[-1]["error"] = bool(res and res[-1].get("is_error"))
                A.got[-1]["extra"] = "".join(b.get("text", "") for b in last if isinstance(b, dict) and b.get("type") == "text")
                asked = [b for m in req["messages"] if m["role"] == "assistant" for b in m["content"] if isinstance(b, dict) and b.get("type") == "tool_use"]
                A.got[-1]["asked"] = json.dumps(asked[-1]["input"]) if asked else ""
            if k < len(A.plan):
                tool = A.tool if A.tool in names else "Bash"
                block, stop = {"type": "tool_use", "id": f"toolu_{k:04d}", "name": tool, "input": {"command": A.plan[k]}}, "tool_use"
                if A.plan[k].startswith("EDIT "):  # `EDIT file|old|new`, in the copy: may Claude edit a file it has only seen through Bash?
                    f, old, new = A.plan[k][5:].split("|"); block["name"] = "Edit"; block["input"] = {"file_path": str(WORK / f), "old_string": old, "new_string": new}
                elif tool == "Bash": block["input"]["description"] = "one step"
            else:
                block, stop = {"type": "text", "text": "done"}, "end_turn"
            A.names = names
        if not req.get("stream"):
            return self.reply(json.dumps({**msg, "content": [block], "stop_reason": stop}).encode())
        ev = [("message_start", {"message": msg})]
        if block["type"] == "text":
            ev += [("content_block_start", {"index": 0, "content_block": {"type": "text", "text": ""}}), ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": block["text"]}})]
        else:
            ev += [("content_block_start", {"index": 0, "content_block": {**block, "input": {}}}), ("content_block_delta", {"index": 0, "delta": {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}})]
        ev += [("content_block_stop", {"index": 0}), ("message_delta", {"delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 5}}), ("message_stop", {})]
        body = "".join(f"event: {n}\ndata: {json.dumps({'type': n, **d})}\n\n" for n, d in ev).encode()
        if block["type"] == "tool_use": A.got.append({"k": k, "line": A.plan[k], "tool": block["name"]})
        self.reply(body, "text/event-stream")
        if block["type"] == "tool_use": A.got[-1]["at"] = time.perf_counter()


class Server(http.server.ThreadingHTTPServer):
    def handle_error(self, *a): pass  # Claude Code drops its idle connections


api = Server(("127.0.0.1", 0), Api); threading.Thread(target=api.serve_forever, daemon=True).start()


def event(): return {"tool_name": "${tool_name}", "tool_input": "${tool_input}", "cwd": "${cwd}", "permission_mode": "${permission_mode}"}


def arm(name):
    """-> settings, mcp servers, plugin folder, extra environment, tool. An arm is `kind` or `kind:qx-name`."""
    kind, _, q = name.partition(":"); exe = QX.get(q or next(iter(QX), ""), "")
    pre = lambda *h, m="Bash|PowerShell": {"hooks": {"PreToolUse": [{"matcher": m, "hooks": list(h)}]}}
    cmd = {"type": "command", "command": exe, "args": ["hook", "claude"], "timeout": 10}
    server = {"qx": {"type": "stdio", "command": exe, "args": ["mcp"], "env": {}}}
    noread = {"CLAUDE_CODE_DISABLE_IN_PROCESS_SHELL_READS": "1"}
    return {
        "plain": ({}, {}, None, {}, "Bash"),
        "plain-shell": ({}, {}, None, noread, "Bash"),
        "hook": (pre(cmd), {}, None, {}, "Bash"),
        "hook-none": (pre(cmd), {}, None, {"QX_HOOK_RULE": "none"}, "Bash"),
        "hook-pay": (pre(cmd), {}, None, {"QX_HOOK_RULE": "pay"}, "Bash"),
        "hook-bash": (pre({"type": "command", "command": f'"{exe}" hook claude'.replace("\\", "/"), "timeout": 10}), {}, None, {}, "Bash"),
        "mcphook": (pre({"type": "mcp_tool", "server": "qx", "tool": "hook", "input": event(), "timeout": 10}), server, None, {}, "Bash"),
        "mcphook-pay": (pre({"type": "mcp_tool", "server": "qx", "tool": "hook", "input": event(), "timeout": 10}), server, None, {"QX_HOOK_RULE": "pay"}, "Bash"),
        "mcphook-dead": (pre({"type": "mcp_tool", "server": "qx", "tool": "hook", "input": event(), "timeout": 10}), {"qx": {**server["qx"], "command": exe + ".gone"}}, None, {}, "Bash"),
        "probe": (pre({"type": "mcp_tool", "server": "probe", "tool": "hidden", "input": {**event(), "to": "${tool_input.timeout}", "bg": "${tool_input.run_in_background}", "cmd": "${tool_input.command}"}, "timeout": 10}),
                  {"probe": {"type": "stdio", "command": sys.executable, "args": [str(Path(__file__).with_name("probe_mcp.py")), str(TMP / "probe.txt")], "env": {}}}, None, {}, "Bash"),
        "mod": ({}, server, Path(os.environ.get("MOD_DIR", ".")), {}, "Bash"),
        "mod-line": ({}, server, Path(os.environ.get("MOD_DIR", ".")), {"QX_MOD_ANSWER": "off"}, "Bash"),
        "plain-online": ({}, {}, None, {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": None}, "Bash"),
        "mcp": ({}, server, None, {}, "mcp__qx__run"),
    }[kind]


def session(name, plan):
    settings, servers, plugin, extra, tool = arm(name)
    d = Path(tempfile.mkdtemp(prefix="s", dir=TMP)); (d / "set.json").write_text(json.dumps(settings)); (d / "mcp.json").write_text(json.dumps({"mcpServers": servers}))
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("CLAUDE", "ANTHROPIC", "GH_", "GITHUB_TOKEN"))}
    path = os.pathsep.join([str(Path(e).parent) for n, e in QX.items() if n == (name.partition(":")[2] or next(iter(QX)))] + [env["PATH"]])
    env.update(ANTHROPIC_BASE_URL=f"http://127.0.0.1:{api.server_port}", ANTHROPIC_API_KEY="sk-ant-none", CLAUDE_CONFIG_DIR=str(d / "cfg"), PATH=path,
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_AUTOUPDATER="1", QX_STATS="off", QX_RUN_MEMORY="off", QX_FRESH="1", QX_HISTORY="off")
    if os.environ.get("CALL_LOGS"):          # as a user has them: the logs on, one folder per arm
        home = TMP / ("home_" + re.sub(r"\W", "_", name)); home.mkdir(exist_ok=True); env.update(LOCALAPPDATA=str(home)); env.pop("QX_STATS"); env.pop("QX_HISTORY")
    for k, v in extra.items(): env.update({k: v}) if v else env.pop(k, None)
    if os.environ.get("CALL_PREFIX"): env["CLAUDE_CODE_SHELL_PREFIX"] = os.environ["CALL_PREFIX"]
    Api.tool, Api.plan, Api.got, Api.seen = tool, plan, [], []
    argv = [CLAUDE, "-p", "go", "--settings", str(d / "set.json"), "--mcp-config", str(d / "mcp.json"), "--strict-mcp-config", "--dangerously-skip-permissions",
            "--model", "claude-sonnet-4-5", "--debug-file", str(d / "debug.txt")] + (["--plugin-dir", str(plugin)] if plugin else [])
    out = open(d / "out.txt", "w+", encoding="utf-8", errors="replace")
    p = subprocess.Popen(argv, cwd=WORK, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out)
    try: p.wait(15 + 2 * len(plan))
    except subprocess.TimeoutExpired: p.kill(); print(f"!! {name}: stopped", flush=True)
    out.seek(0); said = out.read(); out.close()
    got = [g for g in Api.got if "ms" in g]
    if len(got) != len(plan): print(f"!! {name}: {len(got)} of {len(plan)} calls, exit {p.returncode}: {said[-900:]}\n  " + "\n  ".join(Api.seen[:6] + [".."] + Api.seen[-3:]), flush=True)
    session.last = d
    return got


if os.environ.get("CALL_PROBE"):
    v = subprocess.run([CLAUDE, "--version"], capture_output=True, text=True).stdout.strip(); print("claude", v, "|", CLAUDE)
    for a in ARMS:
        got = session(a, LINES); d = session.last
        print(f"\n### {a}: tools {len(Api.names)}, has qx {[n for n in Api.names if 'qx' in n or 'probe' in n]}")
        for g in got: print(f"{g['ms']:8.1f} ms  err={int(g['error'])} {len(g['text']):6} chars  {g['line'][:60]!r} -> {g['text'][:110]!r} {('EXTRA ' + g['extra'][:200]) if g['extra'] else ''}")
        if got: print("the model's own call as sent back:", got[-1]["asked"][:300])
        dbg = (d / "debug.txt").read_text(encoding="utf-8", errors="replace") if (d / "debug.txt").exists() else ""
        for l in [l for l in dbg.splitlines() if re.search(os.environ.get("CALL_GREP", "hook|plugin|snapshot"), l, re.I)][:int(os.environ.get("CALL_DEBUG", "25"))]: print("  dbg", l[:260])
        for s in (d / "cfg").rglob("snapshot*.sh"): print("  snapshot", s.stat().st_size, "bytes")
    if (TMP / "probe.txt").exists(): print("\n### what an mcp_tool hook sends\n" + "\n".join((TMP / "probe.txt").read_text(encoding="utf-8").splitlines()[:12]))
    sys.exit()

data, text = {}, {}
for s in range(SESSIONS):
    for a in (ARMS if s % 2 == 0 else ARMS[::-1]):
        plan = ["true"] + [l for r in range(ROUNDS) for l in (LINES if r % 2 == 0 else LINES[::-1])]
        for g in session(a, plan)[1:]:
            data.setdefault((a, g["line"]), []).append(g["ms"]); text[a, g["line"]] = (g["text"], g["error"])
print(f"\nmedian ms (p10), {ROUNDS * SESSIONS} calls each; then tokens of the reply (o200k), E: shown to the model as an error")
print("| line | " + " | ".join(ARMS) + " |\n|" + "---|" * (len(ARMS) + 1))
for l in LINES:
    row = []
    for a in ARMS:
        v = data.get((a, l)); t = text.get((a, l), ("", 0))
        row.append(f"{statistics.median(v):.1f} ({statistics.quantiles(v, n=10)[0]:.1f}) {tokens(t[0])}t{'E' if t[1] else ''}" if v and len(v) > 1 else "")
    print(f"| `{l.replace('|', chr(92) + '|')}` | " + " | ".join(row) + " |")
print("JSON " + json.dumps({f"{a}\t{l}": [round(statistics.median(v), 1), tokens(text[a, l][0])] for (a, l), v in data.items()}))
shutil.rmtree(TMP, ignore_errors=True)
