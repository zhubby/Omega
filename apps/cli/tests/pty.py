"""Run a terminal session on a real PTY with a private loopback model."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import re
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import termios
import threading
import time


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.calls.append(body)
        last = body["messages"][-1]
        final = last["role"] == "tool" or len(self.server.calls) > 1
        if final:
            delta = {"content": "finished run"}
        else:
            cmd = {"name": "edit_file", "arguments": json.dumps(
                {"path": "note.txt", "edits": [{"old_text": "old", "new_text": "new"}]})}
            delta = {"tool_calls": [{"index": 0, "type": "function", "id": "write", "function": cmd}]}
        events = []
        for part, reason in (({"role": "assistant"}, None), (delta, None),
                             ({}, "stop" if final else "tool_calls")):
            obj = {"id": "mock", "model": "test", "object": "chat.completion.chunk", "created": 1,
                   "choices": [{"index": 0, "delta": part, "finish_reason": reason}]}
            events.append("data: " + json.dumps(obj) + "\n\n")
        content = ("".join(events) + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content)


def session(tmp, args, exercise=None):
    master, slave = os.openpty()
    termios.tcsetwinsize(slave, (24, 94))
    initial = termios.tcgetattr(slave)
    env = {"TERM": "xterm-256color", "HOME": tmp, "PATH": os.environ["PATH"]}
    with subprocess.Popen([sys.argv[1], *args],
                          env=env, cwd=tmp, stdin=slave, stdout=slave, stderr=slave) as proc:
        def expect(*texts):
            deadline = time.monotonic() + 8
            buf = bytearray()
            while any(text.encode() not in buf for text in texts) and time.monotonic() < deadline:
                if select.select([master], [], [], 0.1)[0]:
                    buf.extend(os.read(master, 65536))
                if proc.poll() is not None:
                    break
            for text in texts:
                if text.encode() not in buf:
                    raise AssertionError((text, buf[-1000:]))
            return bytes(buf)
        try:
            expect("Ready")
            if exercise:
                exercise(lambda text: os.write(master, text.encode()), expect, slave, proc)
            os.write(master, b'\x04')
            assert proc.wait(timeout=5) == 0
            assert termios.tcgetattr(slave) == initial
        finally:
            if proc.poll() is None:
                proc.kill()
            os.close(slave)
            os.close(master)


def editor(send, expect, slave, proc):
    send("\x1b[200~你好\n第二行" + "x"*210 + "\x1b[201~\r")
    expect("Echo 你好", "completed")
    termios.tcsetwinsize(slave, (19, 48))
    os.kill(proc.pid, signal.SIGWINCH)
    expect("Ctrl+J")
    send("@not\t\r")
    expect("Echo @note.txt", "workspace reference")
    send("\x0f")
    expect("workspace reference")
    send("\x1b[200~/quit\x1b[201~\r")
    expect("Echo /quit")


def cancel(send, expect, slave, proc):
    send("edit the file\r")
    expect("/allow or /reject")
    send("/model other\r")
    expect("Command unavailable")
    send("/steer revised\r")
    expect("queued ")
    send("\x03")
    expect("cancelled")


def reject(send, expect, slave, proc):
    send("edit the file\r")
    expect("/allow or /reject")
    send("/reject\r")
    expect("finished run", "… tool output")
    send("\x0f")
    expect("Err")


def edit_queue(send, expect, slave, proc):
    send("edit the file\r")
    expect("/allow or /reject")
    send("/steer original-instruction\r")
    expect("1 queued")
    send("/queue\r")
    screen = expect("Steer · original-instruction")
    key = re.search(r"([a-f0-9]{32}) · Steer · original-instruction", screen.decode(errors="ignore"))
    assert key
    send("/edit " + key[1] + " edited-instruction\r")
    expect("updated ")
    send("/allow\r")
    expect("finished run", "completed")


def interrupt(send, expect, slave, proc):
    send("edit the file\r")
    expect("/allow or /reject")


def resume_and_approve(send, expect, slave, proc):
    send("/resume\r")
    expect("/allow or /reject", "old_text", "new_text")
    send("/allow\r")
    expect("finished run", "completed")


def replay(send, expect, slave, proc):
    send("/resume\r")
    expect("finished run", "completed")


with tempfile.TemporaryDirectory() as root:
    # On an interactive terminal, a bare invocation should open the full-screen editor.
    session(root, [])
    options = ["--tui-mode", "full", "--workspace-root", "."]
    note = Path(root) / "note.txt"
    note.write_text("workspace reference")
    session(root, ["tui", *options, "--demo"], editor)
    note.write_text("old")
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            for check in [cancel, reject, edit_queue]:
                server.calls = []
                args = [*options, "--endpoint", f"http://127.0.0.1:{server.server_port}", "--allow-write",
                        "--model", "test", "--session-dir", check.__name__ + "-sessions"]
                session(root, args, check)
                if check is edit_queue:
                    assert note.read_text() == "new"
                    assert len(server.calls) == 2
                    text = json.dumps(server.calls[-1]["messages"])
                    assert text.count("edited-instruction") == 1 and "original-instruction" not in text
                else:
                    assert note.read_text() == "old"
            note.write_text("old")
            server.calls = []
            args = [*options, "--endpoint", f"http://127.0.0.1:{server.server_port}", "--allow-write",
                    "--model", "test", "--session-dir", "resume-sessions"]
            session(root, args, interrupt)
            assert len(server.calls) == 1 and note.read_text() == "old"
            session(root, args, resume_and_approve)
            assert len(server.calls) == 2 and note.read_text() == "new"
            changed = note.stat()
            session(root, args, replay)
            assert len(server.calls) == 2 and note.read_text() == "new"
            assert (changed.st_ino, changed.st_mtime_ns) == (note.stat().st_ino, note.stat().st_mtime_ns)
        finally:
            server.shutdown()
            worker.join()
