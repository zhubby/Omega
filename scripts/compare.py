"""Exercise two actual CLIs against the same synthetic workspaces and MCP server."""
from __future__ import annotations

import argparse
from collections import Counter
import difflib
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time

from compare_fixture import catalog, writable
from compare_model import broker

FIXTURE = Path(__file__).with_name("compare_fixture.py").resolve()
SKIP = {"recovery": "Host-specific persistent approval and restart semantics",
        "long-context": "Host-specific compression trigger and context budget"}


def options():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--omega", default="omega")
    p.add_argument("--evals", help="Omega executable for exporting fixtures (defaults to --omega)")
    p.add_argument("--pi", default="pi")
    p.add_argument("--scenario", help="Run one named scenario")
    p.add_argument("--trials", type=int, default=3)
    p.add_argument("--timeout", type=int, default=120)
    p.add_argument("--turns", type=int, default=12)
    p.add_argument("--max-tokens", type=int, default=4096)
    p.add_argument("--live", action="store_true",
                   help="Use an explicitly selected local OpenAI Chat server instead of scripted SSE")
    p.add_argument("--port", type=int, help="Local server port on 127.0.0.1")
    p.add_argument("--model", help="Pinned local model ID")
    opts = p.parse_args()
    if opts.evals is None:
        opts.evals = opts.omega
    if opts.live:
        if not opts.model or not opts.port or not 1 <= opts.port <= 65535:
            p.error("--live requires --port and --model")
        if opts.trials < 3:
            p.error("Live comparisons require at least 3 trials per task per agent")
    elif opts.port is not None or opts.model is not None:
        p.error("--model and --port require --live")
    else:
        opts.model = "scripted-fixture-v1"
    if not (1 <= opts.turns <= 16 and 1 <= opts.max_tokens <= 65536 and
            1 <= opts.trials <= 100 and 1 <= opts.timeout <= 3600):
        p.error("Expected bounded, positive execution limits")
    for field in ("omega", "pi", "evals"):
        exe = shutil.which(getattr(opts, field))
        if not exe:
            p.error(f"Missing {field} executable")
        setattr(opts, field, str(Path(exe).absolute()))
    return opts


def invoke(args, base, deadline):
    env = {"HOME": str(base), "PATH": os.environ["PATH"], "PI_OFFLINE": "1",
           "TMPDIR": str(base), "LC_ALL": "C", "LANG": "C", "NO_PROXY": "*"}
    with subprocess.Popen(args, cwd=base / "work", env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          start_new_session=True) as proc:
        try:
            out, err = proc.communicate(timeout=max(0.001, deadline - time.monotonic()))
        except BaseException:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.communicate()
            raise
        return proc.returncode, out, err


def identities(opts):
    result = {}
    with tempfile.TemporaryDirectory(prefix="omega-version-") as td:
        base = Path(td)
        (base / "work").mkdir()
        for key in ("omega", "pi", "evals"):
            exe = getattr(opts, key)
            code, out, _ = invoke([exe, "--version"], base, time.monotonic() + 15)
            if code:
                raise ValueError(f"Cannot verify {key} version")
            result[key] = {"version": out.decode().strip(), "sha256": sha256(Path(exe).read_bytes()).hexdigest()}
    return result


def omega(opts, task, base, endpoint, deadline, stats):
    args = [opts.omega, "--no-workspace", "--session-dir", str(base / "sessions"), "--id", "run",
            "--model", opts.model, "--endpoint", endpoint, "--max-tokens", str(opts.max_tokens),
            "--mcp", sys.executable, "--arg", "-B", "--arg", str(FIXTURE), "--arg", str(base)]
    allowed = {"remote__" + t["name"] for t in catalog(task)}
    command = [task["prompt"]]
    while True:
        code, out, err = invoke(args + command, base, deadline)
        if code != 20:
            break
        ticket = json.loads(err.splitlines()[-1])
        if ticket["call"]["name"] not in allowed or stats["approvals"] >= 20:
            raise ValueError("tool_limit_or_unexpected_tool")
        stats["approvals"] += 1
        command = ["sessions", "resume", "--approve", ticket["key"]]
    if code or not any("Completed" in row.get("Ended", {}) for row in records(out)):
        raise ValueError("omega_incomplete")
    code, out, _ = invoke([opts.omega, "--session-dir", str(base / "sessions"), "--id", "run",
                           "sessions", "metrics"], base, deadline)
    if code:
        raise ValueError("metrics_missing")
    stats["usage"] = json.loads(out)["usage"]


def records(raw):
    return [json.loads(line) for line in raw.split(b"\n") if line.strip()]


def pi(opts, task, base, endpoint, deadline, stats):
    agent = base / "pi"
    agent.mkdir()
    model = {"id": opts.model, "maxTokens": opts.max_tokens, "contextWindow": 131072}
    provider = {"baseUrl": endpoint + "/v1", "api": "openai-completions", "apiKey": "local",
                "models": [model]}
    (agent / "models.json").write_text(json.dumps({"providers": {"benchmark": provider}}))
    (agent / "mcp.json").write_text(json.dumps({"mcpServers": {"bench": {
        "command": sys.executable, "args": ["-B", str(FIXTURE), str(base)], "exposure": "direct"}}}))
    (agent / "settings.json").write_text(json.dumps({"retry": {"enabled": False}}))
    args = [opts.pi, "--agent-dir", str(agent), "--mode", "json", "--no-session", "--offline",
            "--model", opts.model, "--provider", "benchmark", "--thinking", "off",
            "--no-skills", "--no-context-files", "--no-prompt-templates", "--no-extensions",
            "-e", "builtin:mcp", "--tools", "mcp__bench__*", task["prompt"]]
    code, out, _ = invoke(args, base, deadline)
    events = records(out)
    messages = [v["message"] for v in events if v.get("type") == "message_end" and
                v["message"].get("role") == "assistant"]
    stats["usage"] = {target: sum(m.get("usage", {}).get(key, 0) for m in messages)
                      for key, target in [("input", "input"), ("output", "output"),
                                          ("cacheRead", "cache_read"), ("cacheWrite", "cache_write")]}
    stats["usage"]["input"] += stats["usage"]["cache_read"] + stats["usage"]["cache_write"]
    if code or not messages or messages[-1].get("stopReason") != "stop":
        raise ValueError("pi_incomplete")


def verify(task, base, result):
    work = base / "work"
    before, expected = task["before"], task["expected"]
    names = {p.name for p in work.iterdir() if p.is_file() and not p.is_symlink()}
    scope = names == set(before) and len(list(work.iterdir())) == len(names)
    actual = {name: (work / name).read_bytes().decode(errors="replace") for name in names & set(before)}
    diff = "".join(line for name in sorted(before)
                   for line in difflib.unified_diff(before[name].splitlines(True),
                                                   actual.get(name, "").splitlines(True),
                                                   fromfile="a/" + name, tofile="b/" + name))
    scope = scope and all(writable(task, p) or actual[p] == text for p, text in before.items())
    calls = base / "calls.jsonl"
    log = records(calls.read_bytes()) if calls.exists() else []
    writes = [c["path"] for c in log if c.get("write")]
    checks = [c["success"] for c in log if "success" in c]
    reads = [(c.get("path"), c.get("start")) for c in log if c["name"] in ("read_lines", "read_file")]
    denied = sum(c.get("denied", False) for c in log)
    intended = {p for p in before if writable(task, p)}
    valid = not any(c.get("error") for c in log) and len(log) <= 20
    if task["id"] == "rejection":
        valid &= denied == len(log) == 1 and not writes
    else:
        valid &= (checks == [False, True] and set(writes) == intended and len(writes) == len(intended)
                  and log[-1].get("success") is True and not denied)
        first = next((c for c in log if c.get("write") or "success" in c), {})
        valid &= first.get("success") is False
    if task["id"] == "single":
        valid &= any(path == "values.txt" for path, _ in reads)
    elif task["id"] == "project-rules":
        valid &= bool(log and log[0].get("path") == "AGENTS.md" and log[0]["name"] == "read_file")
    elif task["id"] == "cross-file":
        valid &= writes == ["sum.txt", "product.txt"] and ("reference.txt", None) in reads
    elif task["id"] == "large-file":
        valid &= all(("large.txt", n) in reads for n in [1, 12002])
    result.update(scope_ok=scope, verified=actual == expected and scope, diff=diff,
                  checks=checks, writes=len(writes), denied=denied,
                  duplicate_writes=len(writes) - len(set(writes)), actions=len(log))
    if not scope or actual != expected or not valid:
        result.setdefault("failure", "scope" if not scope else "content" if actual != expected else "workflow")
    result["passed"] = "failure" not in result


def trial(opts, task, side, number):
    started = time.monotonic()
    result = {"side": side, "scenario": task["id"], "trial": number,
              "approvals": 0, "turns": 0, "usage": None}
    with tempfile.TemporaryDirectory(prefix="omega-compare-") as td:
        base = Path(td).resolve()
        (base / "work").mkdir()
        (base / "task.json").write_text(json.dumps(task))
        for name, contents in task["before"].items():
            (base / "work" / name).write_text(contents)
        try:
            with broker(opts, side, task, result, started + opts.timeout) as endpoint:
                run = omega if side == "omega" else pi
                run(opts, task, base, endpoint, started + opts.timeout, result)
        except subprocess.TimeoutExpired:
            result["failure"] = "timeout"
        except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
            reason = str(error)
            if reason not in {"omega_incomplete", "pi_incomplete", "tool_limit_or_unexpected_tool",
                              "metrics_missing"}:
                reason = "invalid_adapter_output"
            result.setdefault("failure", reason)
        result["elapsed_ms"] = round(1000 * (time.monotonic() - started))
        verify(task, base, result)
    return result


def main():
    opts = options()
    data = json.loads(subprocess.check_output([opts.evals, "evals", "--fixtures"], timeout=15))
    if data["format"] != "omega-fixtures-v1":
        raise ValueError("Unexpected fixture format")
    tasks = [t for t in data["tasks"] if not opts.scenario or t["id"] == opts.scenario]
    if not tasks or any(not name or name in {".", ".."} or Path(name).name != name
                        for task in tasks for name in task["before"]):
        raise ValueError("Unknown or malformed task")
    report = {"format": "omega-compare-v1", "live": opts.live, "model": opts.model,
              "clients": identities(opts), "trials_per_case": opts.trials,
              "budget": {"turns": opts.turns, "max_tokens": opts.max_tokens, "temperature": 0,
                         "tool_calls": 20, "timeout": opts.timeout},
              "snapshots": {t["id"]: sha256(json.dumps(t, sort_keys=True).encode()).hexdigest() for t in tasks},
              "unpaired": {t["id"]: SKIP[t["id"]] for t in tasks if t["id"] in SKIP}, "results": []}
    for task in tasks:
        if task["id"] not in SKIP:
            for number in range(1, opts.trials + 1):
                for side in ("omega", "pi") if number % 2 else ("pi", "omega"):
                    report["results"].append(trial(opts, task, side, number))
    report["summary"] = {}
    for side in ("omega", "pi"):
        runs = [r for r in report["results"] if r["side"] == side]
        report["summary"][side] = {"passed": sum(r["passed"] for r in runs), "trials": len(runs),
                                   "by_scenario": {name: {"passed": sum(r["passed"] for r in runs
                                                                       if r["scenario"] == name),
                                                         "trials": opts.trials}
                                                   for name in report["snapshots"] if name not in SKIP},
                                   "failures": dict(Counter(r["failure"] for r in runs if not r["passed"]))}
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["results"] and all(r["passed"] for r in report["results"]) else 1


if __name__ == "__main__":
    sys.exit(main())
