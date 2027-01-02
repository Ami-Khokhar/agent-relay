import json
import sys

MOVED = ("Agent Relay no longer runs on Python, so no Relay tool works on this connection. Nothing was started and no data "
         "changed. Tell the person to run `~/.local/bin/agent-relay setup`, which shows how to connect this agent to the "
         "current program. If that command is missing or fails, `python3 src/server.py` in the checkout of Agent Relay "
         "prints the steps that move this relay.")


def answer(method, params):
    if method == "initialize":
        return {"protocolVersion": params.get("protocolVersion", "2025-06-18"), "capabilities": {"tools": {}},
                "serverInfo": {"name": "agent-relay", "version": "0"}, "instructions": MOVED}
    if method == "ping":
        return {}
    if method == "tools/list":
        return {"tools": [{"name": "agent_relay_moved", "description": MOVED, "inputSchema": {"type": "object"}}]}
    if method == "tools/call":
        return {"content": [{"type": "text", "text": MOVED}], "isError": True}
    return None


for line in sys.stdin:
    request = json.loads(line)
    if "method" in request and "id" in request:
        result = answer(request["method"], request.get("params") or {})
        outcome = {"error": {"code": -32601, "message": MOVED}} if result is None else {"result": result}
        sys.stdout.write(json.dumps(dict(outcome, jsonrpc="2.0", id=request["id"])) + "\n")
        sys.stdout.flush()
