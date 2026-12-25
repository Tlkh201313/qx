"""probe_mcp.py <file>: an MCP server that writes down what a Claude Code `mcp_tool` hook sends to a tool it does not list."""
import json, sys
log = open(sys.argv[1], "a", encoding="utf-8", buffering=1)
for line in sys.stdin:
    r = json.loads(line)
    if "id" not in r: continue
    m = r["method"]
    if m == "initialize": out = {"protocolVersion": r["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "probe", "version": "0"}}
    elif m == "tools/list": out = {"tools": [{"name": "listed", "description": "x", "inputSchema": {"type": "object"}}]}
    elif m == "tools/call": log.write(json.dumps(r["params"]) + "\n"); out = {"content": [{"type": "text", "text": "{}"}]}
    else: out = {}
    print(json.dumps({"jsonrpc": "2.0", "id": r["id"], "result": out}), flush=True)
