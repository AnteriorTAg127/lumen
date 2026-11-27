import json
import sys


def emit(**fields):
    print(json.dumps(dict(jsonrpc="2.0", **fields)), flush=True)


initialized = False
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    params = request.get("params", {})
    if method == "notifications/initialized":
        initialized = True
        continue
    if "id" not in request:
        continue
    request_id = request["id"]
    if method == "initialize":
        result = {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {"listChanged": True}}}
    elif method == "tools/list" and initialized:
        if params.get("cursor") == "two":
            result = {"tools": [{"name": "fail", "inputSchema": {"type": "object"}}]}
        else:
            result = {"tools": [{"name": "ping", "inputSchema": {"type": "object"},
                                 "annotations": {"readOnlyHint": True, "destructiveHint": False}}], "nextCursor": "two"}
    elif method == "tools/call" and initialized:
        if params["name"] == "ping":
            for n in range(25):
                print(f"fixture {n}", file=sys.stderr, flush=True)
            emit(method="notifications/tools/list_changed")
            result = {"content": [{"type": "text", "text": "pong"}]}
        else:
            result = {"isError": True, "content": [{"type": "text", "text": "fixture error"}],
                      "structuredContent": {"retry": False}}
    else:
        emit(id=request_id, error={"code": -32601, "message": "unknown method"})
        continue
    emit(id=request_id, result=result)
