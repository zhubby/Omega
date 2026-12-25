import json
import sys

mode = sys.argv[1]
lists = 0
pending = None
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        if mode == "progress" and request["method"] == "notifications/cancelled":
            assert pending is not None and request["params"]["requestId"] == pending
            with open(sys.argv[2], "a") as log:
                log.write("cancelled\n")
        continue
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"}}
        if mode in ("resources", "resource-restart"):
            result["capabilities"] = {"resources": {}}
    elif method == "resources/list":
        if request.get("params", {}).get("cursor") == "page-two":
            result = {"resources": [{"uri": "docs://second", "name": "Second"}]}
        else:
            result = {"resources": [{"uri": "docs://hidden", "name": "Hidden"}, {"uri": "docs://first", "name": "First"}], "nextCursor": "page-two"}
    elif method == "resources/templates/list":
        result = {"resourceTemplates": [{"uriTemplate": "docs://{topic}", "name": "topic"}, {"uriTemplate": "private://{topic}", "name": "private"}]}
    elif method == "resources/read":
        uri = request["params"]["uri"]
        if mode == "resource-restart":
            from pathlib import Path
            marker = Path(sys.argv[2] + ".once")
            if not marker.exists():
                marker.touch()
                sys.exit(0)
        with open(sys.argv[2], "a") as target:
            target.write(uri + "\n")
        actual = "docs://hidden" if uri == "docs://redirect" else uri
        result = {"contents": [{"uri": actual, "text": "visible"}]}
    elif method == "tools/list":
        lists += 1
        schema = {"type": "object"}
        if mode == "change" and lists > 1:
            schema["required"] = ["other"]
        result = {"tools": [{"name": "order", "inputSchema": schema}] * (2 if mode == "duplicate" else 1)}
        if mode == "hundred":
            result = {"tools": [{"name": f"task{n:02d}", "inputSchema": schema} for n in range(100)]}
        if mode in ("preflight-close", "preflight-change"):
            from pathlib import Path
            marker = Path(sys.argv[2] + ".once")
            if lists == 2 and not marker.exists():
                marker.touch()
                sys.exit(0)
            if marker.exists() and mode == "preflight-change":
                schema["required"] = ["different"]
        if mode == "invalid-output":
            result["tools"][0].update(description="Look up an order", outputSchema={"type": "object", "required": ["status"]})
    elif method == "tools/call":
        if mode == "progress":
            pending = request["id"]
            token = request["params"]["_meta"]["progressToken"]
            print(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": token, "progress": 1, "total": 2, "message": "halfway"}}), flush=True)
            continue
        if len(sys.argv) > 2:
            with open(sys.argv[2], 'a') as log:
                log.write(request["params"]["name"] + '\n')
        if mode == "stall":
            continue
        if mode == "disconnect":
            sys.exit(0)
        assert request["params"]["name"] == "order" or mode == "hundred"
        result = {"content": [{"type": "text", "text": "shipped"}]}
        if mode == "metadata-only":
            result = {"_meta": {"shop": "ready"}}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
