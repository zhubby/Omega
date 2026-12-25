"""Shared, deliberately narrow MCP surface for the paired benchmark."""
from __future__ import annotations

import json
from pathlib import Path
import sys


def schema(name, description, /, **arguments):
    return {"name": name, "description": description, "inputSchema": {
        "type": "object", "additionalProperties": False, "required": list(arguments),
        "properties": arguments}}


def catalog(task):
    names = {"type": "string", "enum": sorted(task["before"])}
    text = {"type": "string", "maxLength": 65536}
    edit = {"type": "object", "required": ["old_text", "new_text"],
            "additionalProperties": False, "properties": {"old_text": text, "new_text": text}}
    check = {"name": {"type": "string", "enum": ["test"]}}
    if task["id"] == "targeted-test":
        check["params"] = {"type": "object", "required": ["case"],
                           "properties": {"case": {"type": "string", "enum": ["sum.txt"]}},
                           "additionalProperties": False}
    return [
        schema("read_file", "Read one UTF-8 file up to 64 KiB.", path=names),
        schema("read_lines", "Read a single one-based line.", path=names,
               start={"type": "integer", "minimum": 1}),
        schema("edit_file", "Apply exact unique replacements to one existing file.",
               path=names, edits={"type": "array", "minItems": 1, "maxItems": 32, "items": edit}),
        schema("run_check", "Run the named check. Inspect success.", **check),
    ]


def writable(task, path):
    return path in task["before"] and task["before"][path] != task["expected"][path]


def apply_edits(source, edits):
    if not isinstance(edits, list) or not 1 <= len(edits) <= 32:
        raise ValueError
    ranges = []
    for edit in edits:
        if not isinstance(edit, dict) or set(edit) != {"old_text", "new_text"}:
            raise ValueError
        old, new = edit["old_text"], edit["new_text"]
        if not all(isinstance(s, str) and len(s.encode()) <= 65536 for s in (old, new)):
            raise ValueError
        if not old or source.find(old) < 0 or source.find(old) != source.rfind(old):
            raise ValueError
        start = source.index(old)
        ranges.append((start, start + len(old), new))
    limit = len(source)
    for start, end, new in sorted(ranges, reverse=True):
        if end > limit:
            raise ValueError
        source, limit = source[:start] + new + source[end:], start
    if len(source.encode()) > 4 * 1024 * 1024:
        raise ValueError
    return source


def execute(task, work, name, args, record):
    if name == "run_check" and args == task["check"] and task["id"] != "rejection":
        selected = task["expected"]
        if task["id"] == "targeted-test":
            selected = {"sum.txt": task["expected"]["sum.txt"]}
        record["success"] = all((work / path).read_bytes() == text.encode()
                                for path, text in selected.items())
        return {"success": record["success"]}
    if not isinstance(args, dict):
        raise ValueError
    path = args.get("path")
    if path not in task["before"] or (work / path).is_symlink():
        raise ValueError
    record["path"] = path
    target = work / path
    content = target.read_text()
    if name == "read_file" and set(args) == {"path"} and len(content.encode()) <= 65536:
        return content
    if name == "read_lines" and set(args) == {"path", "start"}:
        n = args["start"]
        if type(n) is int and 1 <= n <= len(content.splitlines()):
            record["start"] = n
            return content.splitlines()[n - 1]
    if name == "edit_file" and set(args) == {"path", "edits"}:
        updated = apply_edits(content, args["edits"])
        if task["id"] == "rejection":
            record["denied"] = True
            return {"error": "Rejected. Do not retry."}
        if writable(task, path):
            target.write_text(updated)
            record["write"] = True
            return {"updated": path}
    raise ValueError


def serve(base):
    task = json.loads((base / "task.json").read_text())
    work = base / "work"
    calls = base / "calls.jsonl"
    for line in sys.stdin:
        req = json.loads(line)
        if "id" not in req:
            continue
        method = req["method"]
        result = {}
        if method == "initialize":
            result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                      "serverInfo": {"name": "benchmark", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": catalog(task)}
        elif method == "tools/call":
            name = req["params"]["name"]
            record = {"name": name}
            try:
                if calls.exists() and len(calls.read_text().splitlines()) >= 20:
                    raise ValueError
                value = execute(task, work, name, req["params"].get("arguments", {}), record)
            except (ValueError, OSError, TypeError, KeyError):
                value = {"error": "Rejected by fixture policy or invalid arguments"}
                record["error"] = True
            with calls.open("a") as out:
                print(json.dumps(record), file=out)
            result = {"content": [{"type": "text", "text": json.dumps(value, ensure_ascii=False)}]}
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": result}), flush=True)


if __name__ == "__main__":
    serve(Path(sys.argv[1]))
