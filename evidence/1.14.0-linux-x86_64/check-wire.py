"""Offline check for the eight requests recorded by this local Gemini bridge."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import sys

SCENARIOS = {"sdk": "lookup", "lookup": "remote__lookup",
             "allow": "remote__write_note", "deny": "remote__write_note"}
FILES = ("request.json", "chat-request.json", "chat-response.json", "response.sse")


def require(test, message):
    if not test:
        raise ValueError(message)


def stamp(iso):
    dt = datetime.fromisoformat(iso)
    require(dt.tzinfo is not None, "timestamp requires timezone")
    delta = dt - datetime(1970, 1, 1, tzinfo=timezone.utc)
    return ((delta.days * 86400 + delta.seconds) * 10**6 + delta.microseconds) * 1000


def read(folder, model, name, tool, step, digest):
    require(not folder.is_symlink() and folder.is_dir(), "expected ordinary recording directory")
    data = []
    for filename in FILES:
        path = folder / filename
        require(path.is_file() and not path.is_symlink(), "recording incomplete")
        payload = path.read_bytes()
        digest.update(hashlib.sha256(payload).digest())
        if filename == "response.sse":
            require(re.fullmatch(b"data: [^\r\n]+\n\n", payload), "expected a single SSE event")
            payload = payload[6:]
        data.append(json.loads(payload))
    req, chat, raw, event = data
    require(raw["model"] == chat["model"] == event["modelVersion"] == model, "model mismatch")
    require(event["responseId"] == raw["id"] and raw["id"], "response id mismatch")
    require(req["systemInstruction"] is None and chat["stream"] is False
            and chat["max_tokens"] == req["generationConfig"]["maxOutputTokens"]
            and chat["temperature"] == 0, "unexpected sampling or system prompt")
    group, = req["tools"]
    decl, = group["functionDeclarations"]
    schema = decl["parametersJsonSchema"]
    expected = {"type": "object", "additionalProperties": False, "properties": {}}
    if name == "sdk":
        expected.update(properties={"id": {"type": "integer"}}, required=["id"])
    else:
        expected.update(description=decl["description"])
    require(schema == expected and decl["name"] == tool, "incorrect tool schema")
    require(chat["tools"] == [{"type": "function", "function": {
        "name": tool, "description": decl["description"], "parameters": schema}}],
        "tool schema translation mismatch")
    prompt, = req["contents"][0]["parts"]
    require(req["contents"][0]["role"] == "user" and prompt["text"]
            and chat["messages"][0] == {"role": "user", "content": prompt["text"]}
            and len(chat["messages"]) == len(req["contents"]) == 1 + 2 * step,
            "user message mismatch")
    usage = raw["usage"]
    require(event["usageMetadata"] == {"promptTokenCount": usage["prompt_tokens"],
            "candidatesTokenCount": usage["completion_tokens"], "totalTokenCount": usage["total_tokens"]}
            and usage["total_tokens"] == usage["prompt_tokens"] + usage["completion_tokens"],
            "usage mismatch")
    choice, = raw["choices"]
    candidate, = event["candidates"]
    content = candidate["content"]
    msg = choice["message"]
    require(content["role"] == "model" and msg["role"] == "assistant"
            and choice["index"] == candidate["index"] == 0 and candidate["finishReason"] == "STOP",
            "unexpected response metadata")
    if step == 0:
        call, = msg["tool_calls"]
        f = call["function"]
        args = json.loads(f["arguments"])
        require(choice["finish_reason"] == "tool_calls" and not msg.get("content")
                and call["type"] == "function" and f["name"] == tool
                and args == ({"id": 42} if name == "sdk" else {})
                and content["parts"] == [{"functionCall": {"name": tool, "args": args}}],
                "tool call or SSE arguments mismatch")
    else:
        require(choice["finish_reason"] == "stop" and not msg.get("tool_calls") and msg["content"]
                and content["parts"] == [{"text": msg["content"]}], "SSE answer mismatch")
    return req, chat, raw, content


def check_run(work, name, model, rows, result, receipt, answer):
    directory = work / "sdk-gemini" if name == "sdk" else work / "cli-gemini" / name
    path = (directory / "runs.db").resolve()
    db = sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True)
    try:
        body, = db.execute("SELECT body FROM sessions").fetchall()
        run, = json.loads(body[0])["runs"]
    finally:
        db.close()
    reports = run["control"]["reports"]
    require(len(reports) == 2, "wrong number of stored model reports")
    for report, (_, _, raw, _) in zip(reports, rows):
        require(report["provider"] == "gemini" and report["model"] == model
                and report["response_id"] == raw["id"] and report["error"] is None
                and report["usage"]["input"] == raw["usage"]["prompt_tokens"]
                and report["usage"]["output"] == raw["usage"]["completion_tokens"],
                "stored model report differs from raw response")
    events = run["events"]
    call, = events[1]["Assistant"]["calls"]
    output = {"Err": "rejected"} if name == "deny" else {"Ok": result}
    require(len(events) == 5 and events[0]["Started"] == rows[0][1]["messages"][0]["content"]
            and {"name": call["name"], "args": call["args"]} == rows[0][3]["parts"][0]["functionCall"]
            and events[2]["ToolResult"] == {"id": call["id"], "output": output}
            and events[3]["Assistant"]["text"] == events[4]["Ended"]["Completed"] == answer,
            "persisted events differ from Gemini requests or replies")
    if name == "sdk":
        require(json.loads((directory / "accepted.json").read_bytes())[1:] == [model, "gemini", receipt],
                "SDK result mismatch")
    else:
        decision = (directory / "decision.stdout").read_bytes()
        require(decision == (directory / "replay.stdout").read_bytes()
                and [json.loads(line) for line in decision.splitlines()] == events,
                "CLI output or replay mismatch")


def check_pair(name, tool, rows, model, work):
    first, _, _, call = rows[0]
    second, mapped, _, final = rows[1]
    require(first["contents"] == second["contents"][:1] and first["tools"] == second["tools"]
            and second["contents"][1] == call and second["contents"][2]["role"] == "user",
            "Gemini continuation mismatch")
    part, = second["contents"][2]["parts"]
    response = part["functionResponse"]
    text = response["response"]["result"]
    assistant, feedback = mapped["messages"][1:]
    tool_call, = assistant["tool_calls"]
    function = tool_call["function"]
    require(response["name"] == function["name"] == tool and tool_call["type"] == "function"
            and assistant["role"] == "assistant" and tool_call["id"]
            and json.loads(function["arguments"]) == call["parts"][0]["functionCall"]["args"]
            and feedback == {"role": "tool", "tool_call_id": tool_call["id"], "content": text},
            "Chat continuation mismatch")
    result = json.loads(text)
    answer = final["parts"][0]["text"]
    receipt = None
    if name == "deny":
        require(result == {"error": "rejected"}, "missing rejected result")
    else:
        receipt = (result if name == "sdk" else json.loads(result[0]["text"]))["tracking"]
        require(re.fullmatch("OMEGA-[0-9a-f]{24}", receipt) and receipt in answer
                and receipt not in json.dumps(first), "tracking code mismatch")
    if work is not None:
        check_run(work, name, model, rows, result, receipt, answer)
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--start")
    parser.add_argument("--end")
    parser.add_argument("--work", type=Path)
    args = parser.parse_args()
    model = "qwen3-0.6b-7f403014"
    output = {"scope": "local Gemini to Chat bridge, text and tools, one SSE event per reply"}
    if args.report:
        require(not any((args.start, args.end, args.work)), "use report alone for bound validation")
        data = args.report.read_bytes()
        report = json.loads(data)
        require(report["format"] == "omega-live-report-v1" and report["technical_status"] == "passed"
                and report["status"] == "passed" and report["live_enabled"] is True
                and report["providers"]["gemini"]["model"] == model
                and all(report["stages"][s]["status"] == "passed" for s in
                        ("sdk_gemini_first", "sdk_gemini_replay", "cli_gemini")),
                "requires a completed passing live report for this model")
        args.start, args.end = report["started_at"], report["finished_at"]
        args.work = args.report.parent / "work"
        output["live_report_sha256"] = hashlib.sha256(data).hexdigest()
    start = stamp(args.start) if args.start else 0
    end = stamp(args.end) if args.end else 2**63
    folders = []
    for f in sorted(args.directory.iterdir()):
        require(re.fullmatch(r"\d{19}-[a-f0-9]{8}", f.name), "unexpected recording name")
        if start <= int(f.name[:19]) <= end:
            folders.append(f)
    require(len(folders) == 8, "expected exactly eight complete recordings in window")
    cases, seen, receipts = {}, set(), set()
    for i, (name, tool) in enumerate(SCENARIOS.items()):
        digest = hashlib.sha256()
        rows = [read(folders[2*i+n], model, name, tool, n, digest) for n in range(2)]
        seen.update(r[2]["id"] for r in rows)
        receipt = check_pair(name, tool, rows, model, args.work)
        if receipt:
            receipts.add(receipt)
        cases[name] = {"status": "passed", "tool": tool, "requests": 2,
                       "continuation": "tracking matched" if receipt else "rejected",
                       "wire_sha256": digest.hexdigest()}
    require(len(seen) == 8 and len(receipts) == 3, "duplicate response or tracking code")
    output.update(status="passed", model=model, requests=8, schemas_checked=8, sse_events_matched=8,
                  persisted_responses_checked=8 if args.work else 0, scenarios=cases,
                  digest_order="SHA-256 of concatenated binary SHA-256 digests by request time, then "
                               + ", ".join(FILES))
    print(json.dumps(output, indent=2))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        line = error.__traceback__
        while line.tb_next and line.tb_next.tb_frame.f_code.co_filename == __file__:
            line = line.tb_next
        print("Gemini wire validation failed at line", line.tb_lineno,
              type(error).__name__, file=sys.stderr)
        sys.exit(1)
