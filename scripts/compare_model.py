"""A loopback-only OpenAI Chat adapter with a shared request and output budget."""
from contextlib import contextmanager, suppress
from http.client import HTTPConnection, HTTPException
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from threading import Thread
from time import monotonic

from compare_fixture import catalog


def script(task):
    def read(path):
        return "read_file", {"path": path}

    def edit(path):
        edits = [{"old_text": x, "new_text": y} for x, y in zip(
            task["before"][path].splitlines(), task["expected"][path].splitlines(), strict=True)
            if x != y]
        return "edit_file", {"path": path, "edits": edits}

    check = "run_check", task["check"]
    match task["id"]:
        case "single":
            return [check, read("values.txt"), edit("values.txt"), check]
        case "cross-file":
            return [check, read("reference.txt"), edit("sum.txt"), edit("product.txt"), check]
        case "large-file":
            return [check, ("read_lines", {"path": "large.txt", "start": 1}),
                    ("read_lines", {"path": "large.txt", "start": 12002}), edit("large.txt"), check]
        case "project-rules":
            return [read("AGENTS.md"), check, edit("label.txt"), check]
        case "targeted-test":
            return [check, edit("sum.txt"), check]
        case "rejection":
            return [("edit_file", {"path": "locked.txt", "edits": [
                {"old_text": "pending", "new_text": "submitted"}]})]
        case _:
            raise ValueError("unsupported scenario")


def scripted_reply(model, turn, actions, names):
    final = turn >= len(actions)
    if final:
        change = {"content": "Finished"}
    else:
        name, args = actions[turn]
        change = {"tool_calls": [{"index": 0, "id": f"call{turn}", "type": "function",
                                  "function": {"name": names[name], "arguments": json.dumps(args)}}]}
    payload = []
    for delta, reason in (({"role": "assistant"}, None), (change, None),
                          ({}, "stop" if final else "tool_calls")):
        event = {"id": f"chatcmpl-{turn}", "object": "chat.completion.chunk",
                 "created": 1700000000, "model": model,
                 "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
        payload.append("data: " + json.dumps(event) + "\n\n")
    return ("".join(payload) + "data: [DONE]\n\n").encode()


def record_usage(wire, stats):
    # A provider may emit cumulative usage in multiple events. Count only
    # the last complete sample for this request, even when a CLI then fails.
    for line in reversed(wire.splitlines()):
        if not line.startswith(b"data:"):
            continue
        try:
            usage = json.loads(line[5:])["usage"]
            prompt, output = usage["prompt_tokens"], usage["completion_tokens"]
        except (KeyError, ValueError, TypeError):
            continue
        if all(type(n) is int and n >= 0 for n in (prompt, output)):
            total = stats.setdefault("provider_usage", {"requests": 0, "input": 0, "output": 0})
            total["requests"] += 1
            total["input"] += prompt
            total["output"] += output
            break


@contextmanager
def broker(opts, side, task, stats, deadline):
    actions = script(task) if not opts.live else []
    prefix = "remote__" if side == "omega" else "mcp__bench__"
    names = {tool["name"]: prefix + tool["name"] for tool in catalog(task)}

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(max(0.01, deadline - monotonic()))
            super().setup()

        def log_message(self, fmt, *args):
            pass

        def reject(self, reason):
            stats.setdefault("failure", reason)
            with suppress(OSError):
                self.send_error(400, reason)

        def do_POST(self):
            if self.path != "/v1/chat/completions":
                return self.reject("unexpected_route")
            try:
                size = int(self.headers["Content-Length"])
                if not 0 < size <= 2_000_000:
                    raise ValueError
                body = json.loads(self.rfile.read(size))
                if body["model"] != opts.model or body.get("stream") is not True:
                    return self.reject("wrong_model")
                offered = {v["function"]["name"] for v in body.get("tools", [])}
                if set(names.values()) != offered:
                    return self.reject("tool_permissions_differ")
                if stats["turns"] >= opts.turns:
                    return self.reject("turn_limit")
                turn = stats["turns"]
                stats["turns"] += 1
                body.pop("max_completion_tokens", None)
                body["max_tokens"] = opts.max_tokens
                body["temperature"] = 0
                if opts.live:
                    body["stream_options"] = {"include_usage": True}
                    conn = HTTPConnection("127.0.0.1", opts.port,
                                          timeout=max(0.01, deadline - monotonic()))
                    try:
                        conn.request("POST", self.path, body=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"})
                        response = conn.getresponse()
                        if response.status != 200:
                            return self.reject(f"provider_http_{response.status}")
                        wire = bytearray()
                        while chunk := response.read1(65536):
                            wire.extend(chunk)
                            if len(wire) > 16_000_000:
                                return self.reject("response_limit")
                            if monotonic() >= deadline:
                                return self.reject("timeout")
                        record_usage(wire, stats)
                    finally:
                        conn.close()
                else:
                    wire = scripted_reply(opts.model, turn, actions, names)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(wire)))
                self.end_headers()
                self.wfile.write(wire)
            except (KeyError, ValueError, TypeError, OSError, HTTPException):
                self.reject("protocol_failure")

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()
