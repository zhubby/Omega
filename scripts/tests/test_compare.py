from contextlib import redirect_stdout
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import io
import json
from pathlib import Path
import sys
import tempfile
from threading import Thread
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import compare
from compare_fixture import apply_edits, catalog, execute
from compare_model import broker, record_usage


def task():
    return {"id": "single", "prompt": "repair", "check": {"name": "test"},
            "before": {"values.txt": "sum = 1\nproduct = 2\n"},
            "expected": {"values.txt": "sum = 5\nproduct = 6\n"}}


def request(url, model="fixed-model", extra=False):
    names = ["remote__" + t["name"] for t in catalog(task())]
    if extra:
        names.append("bash")
    data = {"model": model, "stream": True, "max_completion_tokens": 50000,
            "tools": [{"function": {"name": n}} for n in names]}
    conn = HTTPConnection("127.0.0.1", urlsplit(url).port, timeout=3)
    try:
        conn.request("POST", "/v1/chat/completions", body=json.dumps(data))
        response = conn.getresponse()
        return response.status, response.read()
    finally:
        conn.close()


class Comparison(unittest.TestCase):
    def setUp(self):
        self.options = SimpleNamespace(live=False, max_tokens=500, model="fixed-model", turns=1, timeout=3)
        self.stats = {"turns": 0}

    def test_scripted_stream_and_shared_turn_limit(self):
        with broker(self.options, "omega", task(), self.stats, time.monotonic() + 3) as endpoint:
            code, data = request(endpoint)
            self.assertEqual(code, 200)
            self.assertIn(b"remote__run_check", data)
            self.assertEqual(request(endpoint)[0], 400)
            self.assertEqual(self.stats["failure"], "turn_limit")

    def test_extra_tools_and_wrong_model_rejected(self):
        with broker(self.options, "omega", task(), self.stats, time.monotonic() + 3) as endpoint:
            self.assertEqual(request(endpoint, extra=True)[0], 400)
            self.assertEqual(self.stats.pop("failure"), "tool_permissions_differ")
            self.assertEqual(request(endpoint, model="other")[0], 400)
            self.assertEqual(self.stats.pop("failure"), "wrong_model")
            self.assertEqual(self.stats["turns"], 0)

    def test_provider_boundary_receives_the_configured_budget(self):
        received = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):
                received.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"data: [DONE]\n\n")

        with HTTPServer(("127.0.0.1", 0), Handler) as provider:
            thread = Thread(target=provider.handle_request, daemon=True)
            provider.timeout = 3
            thread.start()
            self.options.live = True
            self.options.port = provider.server_port
            with broker(self.options, "omega", task(), self.stats, time.monotonic() + 3) as endpoint:
                self.assertEqual(request(endpoint), (200, b"data: [DONE]\n\n"))
            thread.join(3)
        self.assertEqual(received[0]["max_tokens"], 500)
        self.assertNotIn("max_completion_tokens", received[0])
        self.assertEqual(received[0]["temperature"], 0)
        self.assertEqual(received[0]["stream_options"], {"include_usage": True})

    def test_provider_usage_counts_one_final_sample_per_request(self):
        record_usage(b"data: [DONE]\n", self.stats)
        self.assertNotIn("provider_usage", self.stats)
        wire = (b'data: {"usage":null}\n'
                b'data: {"usage":{"prompt_tokens":10,"completion_tokens":1}}\n'
                b'data: {"usage":{"prompt_tokens":10,"completion_tokens":4}}\n'
                b'data: [DONE]\n')
        record_usage(wire, self.stats)
        record_usage(wire, self.stats)
        self.assertEqual(self.stats["provider_usage"], {"requests": 2, "input": 20, "output": 8})

    def test_deny_wrong_paths_overlapping_edits_and_invalid_check(self):
        with self.assertRaises(ValueError):
            apply_edits("aab", [{"old_text": "aa", "new_text": "x"},
                                {"old_text": "ab", "new_text": "y"}])
        with self.assertRaises(ValueError):
            execute(task(), Path("."), "read_file", {"path": "../values.txt"}, {})
        with self.assertRaises(ValueError):
            execute(task(), Path("."), "run_check", {"name": "other"}, {})

    def test_independent_verification_requires_recorded_effects_and_exact_contents(self):
        with tempfile.TemporaryDirectory() as td:
            base = Path(td)
            work = base / "work"
            work.mkdir()
            path = work / "values.txt"
            path.write_text(task()["expected"]["values.txt"])
            result = {}
            compare.verify(task(), base, result)
            self.assertFalse(result["passed"])
            self.assertEqual(result["failure"], "workflow")
            log = [{"name": "run_check", "success": False},
                   {"name": "read_file", "path": "values.txt"},
                   {"name": "edit_file", "path": "values.txt", "write": True},
                   {"name": "run_check", "success": True}]
            (base / "calls.jsonl").write_text("".join(json.dumps(c) + "\n" for c in log))
            result = {}
            compare.verify(task(), base, result)
            self.assertTrue(result["passed"])
            path.write_text("incorrect\n")
            result = {}
            compare.verify(task(), base, result)
            self.assertEqual(result["failure"], "content")
            (work / "other").touch()
            result = {}
            compare.verify(task(), base, result)
            self.assertEqual(result["failure"], "scope")

    def test_report_uses_actual_denominators_and_separates_unpaired_tasks(self):
        opts = SimpleNamespace(live=False, max_tokens=100, model="fixture", turns=4, timeout=3,
                               trials=2, evals="/bin/omega", scenario=None)
        data = {"format": "omega-fixtures-v1", "tasks": [task(), task() | {"id": "recovery"}]}

        def run(_opts, case, side, number):
            return {"side": side, "scenario": case["id"], "trial": number,
                    "passed": number == 1, "failure": "workflow"}

        output = io.StringIO()
        with patch.object(compare, "options", return_value=opts), \
             patch.object(compare, "identities", return_value={}), \
             patch.object(compare, "trial", side_effect=run), \
             patch.object(compare.subprocess, "check_output", return_value=json.dumps(data)) as export, \
             redirect_stdout(output):
            self.assertEqual(compare.main(), 1)
        export.assert_called_once_with(["/bin/omega", "evals", "--fixtures"], timeout=15)
        report = json.loads(output.getvalue())
        self.assertEqual(report["format"], "omega-compare-v1")
        self.assertEqual(report["summary"]["omega"]["trials"], 2)
        self.assertEqual(report["summary"]["pi"]["by_scenario"]["single"], {"passed": 1, "trials": 2})
        self.assertIn("recovery", report["unpaired"])
        self.assertEqual([r["side"] for r in report["results"]], ["omega", "pi", "pi", "omega"])
