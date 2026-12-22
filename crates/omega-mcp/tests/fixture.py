import json
import sys

mode = sys.argv[1]
lists = 0
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"}}
    elif method == "tools/list":
        lists += 1
        schema = {"type": "object"}
        if mode == "change" and lists > 1:
            schema["required"] = ["other"]
        result = {"tools": [{"name": "order", "inputSchema": schema}] * (2 if mode == "duplicate" else 1)}
    elif method == "tools/call":
        if len(sys.argv) > 2:
            with open(sys.argv[2], 'a') as log:
                log.write(request["params"]["name"] + '\n')
        if mode == "stall":
            continue
        if mode == "disconnect":
            sys.exit(0)
        assert request["params"]["name"] == "order"
        result = {"content": [{"type": "text", "text": "shipped"}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
