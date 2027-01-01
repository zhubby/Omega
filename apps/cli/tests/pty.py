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
        final = last["role"] == "tool" or len(self.server.calls) > 1 or last["content"] == "hello"
        if final:
            delta = {"content": "finished run"}
        else:
            if last["content"] == "read the file":
                cmd = {"name": "read_file", "arguments": json.dumps({"path": "note.txt"})}
            else:
                cmd = {"name": "edit_file", "arguments": json.dumps(
                    {"path": "note.txt", "edits": [{"old_text": "old", "new_text": "new"}]})}
            delta = {"tool_calls": [{"index": 0, "type": "function", "id": "call", "function": cmd}]}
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
                if proc.poll() is not None and not select.select([master], [], [], 0)[0]:
                    break
            for text in texts:
                if text.encode() not in buf:
                    raise AssertionError((text, buf[-1000:]))
            return bytes(buf)
        try:
            expect("\x1b[>1u", "▀", "Ready", "Ask to write", "F1")
            if exercise:
                exercise(lambda text: os.write(master, text.encode()), expect, slave, proc)
            os.write(master, b'\x04')
            expect("\x1b[<1u", "\x1b[?1049l")
            assert proc.wait(timeout=5) == 0
            assert termios.tcgetattr(slave) == initial
        finally:
            if proc.poll() is None:
                proc.kill()
            os.close(slave)
            os.close(master)


def shortcuts(send, expect, slave, proc):
    # F1 opens help. Input in the overlay must leave the draft untouched.
    send("草稿\x1bOP")
    expect("Keyboard shortcuts")
    send("\x1b[200~ignored\x1b[201~\r\x1b")
    expect("草稿", "Ready", "▀")
    send("\x07")  # Ctrl+G also opens and closes the overlay.
    expect("Keyboard shortcuts")
    send("\x07!\r")
    expect("Echo 草稿!", "completed")

    # Ctrl+Left twice, Ctrl+Right, Ctrl+K and Ctrl+W edit whole words.
    left, right = "\x1b[1;5D", "\x1b[1;5C"
    send("alpha 中文 tail" + left * 2 + right + "\x0b bad\x17ok")
    expect("alpha 中文 ok")
    # Ctrl+J inserts a newline. Home edits the second line, Ctrl+A the first.
    send("\x0asecond\x1b[Hnew-\x01first-\r")
    expect("Echo first-alpha 中文 ok", "new-second", "completed")

    # Distinct suffixes distinguish recalled drafts from the transcript.
    send("saved\x10!")  # Ctrl+P
    expect("new-second!")
    send("\x0e?")  # Ctrl+N
    expect("saved?")
    send("\x15草\x12#\r")  # Ctrl+U clears, Ctrl+R finds the earlier match.
    expect("Echo 草稿!#", "completed")

    # CSI u terminals distinguish Shift+Enter and Ctrl+Backspace.
    send("first\x1b[13;2usecond remove\x1b[127;5uend")
    expect("second end")
    send("\x01prefix-\r")
    expect("Echo prefix-first", "second end", "completed")

    # Ctrl+Delete removes the following word, preserving the one after it.
    send("a不要 留下\x01\x06\x1b[3;5~\x05\x02!\r")
    expect("Echo a 留!下", "completed")

    # Help scrolls independently of the transcript and adapts to a resize.
    send("\x1bOP")
    expect("Keyboard shortcuts", "Decline request")
    termios.tcsetwinsize(slave, (16, 48))
    os.kill(proc.pid, signal.SIGWINCH)
    expect("Compose", "PgUp / PgDn")
    send("\x1b[6~")
    expect("History & view")
    send("\x1b[F")
    expect("Decline request")
    send("\x1b[H")
    expect("Compose")
    send("\x1b")
    expect("Echo prefix-first", "second end")
    send("\x1b[5~")
    expect("Ctrl+L", "latest")
    send("\x0c")
    expect("Echo prefix-first", "second end", "Ctrl+J")


def editor(send, expect, slave, proc):
    send("\x1b[200~你好\n第二行" + "x"*210 + "\x1b[201~\r")
    expect("Echo 你好", "completed")
    termios.tcsetwinsize(slave, (19, 48))
    os.kill(proc.pid, signal.SIGWINCH)
    # Wait for the cursor in the resized editor before sending the next prompt.
    expect("Ctrl+J", "\x1b[18;5H")
    send("@not\t")
    expect("@note.txt")
    send("\r")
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
    # Enter on a prepared /allow in help must not approve. Esc closes
    # the overlay without cancelling the pending edit.
    send("/allow\x1bOP")
    expect("Keyboard shortcuts")
    send("\r\x1b[200~/allow\x1b[201~\r\x1b")
    expect("Approval required", "/allow or /reject")
    send("\x15/reject\r")
    expect("finished run", "… tool output")
    send("\x0f")
    expect("Err")


def edit_queue(send, expect, slave, proc):
    send("edit the file\r")
    expect("/allow or /reject")
    send("original-instruction\x1b\r")  # Alt+Enter sends a steering instruction.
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


def check_workspace(root, server):
    def run(*args, stdin=""):
        return subprocess.run(
            [sys.argv[1], *args, "--endpoint", f"http://127.0.0.1:{server.server_port}",
             "--session-dir", "workspace-sessions"],
            input=stdin, text=True, capture_output=True, timeout=8, cwd=root,
            env={"HOME": root, "PATH": os.environ["PATH"]},
        )

    note = Path(root) / "note.txt"
    note.write_text("cwd contents")
    other = Path(root) / "other"
    other.mkdir()
    (other / "note.txt").write_text("other contents")
    reads = {"list_files", "read_file", "read_lines", "search_text"}
    tools = reads | {"create_file", "edit_file", "replace_text"}
    for args, expected, catalog in [
        ([], "cwd contents", tools),
        (["tui"], "cwd contents", tools),
        (["--id", "read", "read the file"], "cwd contents", tools),
        (["--workspace-root", "other"], "other contents", tools),
        (["--read-only"], "cwd contents", reads),
    ]:
        server.calls = []
        result = run(*args, stdin="read the file\n/quit\n")
        assert result.returncode == 0 and "finished run" in result.stdout, result
        assert {t["function"]["name"] for t in server.calls[0].get("tools", [])} == catalog
        last = server.calls[-1]["messages"][-1]
        assert last["role"] == "tool" and expected in last["content"], last

    server.calls = []
    result = run("--no-workspace", stdin="hello\n/quit\n")
    assert result.returncode == 0 and not server.calls[0].get("tools"), result

    server.calls = []
    pending = run("--confirm-reads", "--session", "confirm", "--id", "ask", "read the file")
    assert pending.returncode == 20 and len(server.calls) == 1, pending
    assert json.loads(pending.stderr)["call"]["name"] == "read_file"

    note.write_text("old")
    for decision, expected in [("--reject", "old"), ("--approve", "new")]:
        server.calls = []
        args = ["--id", decision[2:], "edit the file"]
        pending = run(*args)
        assert pending.returncode == 20 and note.read_text() == "old", pending
        ticket = json.loads(pending.stderr)
        assert ticket["call"]["name"] == "edit_file"
        result = run(*args, decision, ticket["key"])
        assert result.returncode == 0 and note.read_text() == expected, result


def check_global_config(root, server):
    root = Path(root)
    xdg = root / "xdg"
    config = xdg / "omega/config.toml"
    config.parent.mkdir(parents=True)
    project = root / "config-project"
    (project / "src").mkdir(parents=True)
    (project / "note.txt").write_text("from cwd")
    (project / "src/note.txt").write_text("from config")
    endpoint = f"http://127.0.0.1:{server.server_port}"
    config.write_text(f"""
[model]
provider = "openai"
endpoint = "{endpoint}"
name = "configured"

[workspace]
root = "src"

[permissions]
read = "ask"
write = "deny"
shell = "ask"
""")

    def run(*args):
        server.calls = []
        return subprocess.run(
            [sys.argv[1], *args], cwd=project, input="read the file\n/quit\n",
            text=True, capture_output=True, timeout=8,
            env={"HOME": root, "XDG_CONFIG_HOME": xdg, "PATH": os.environ["PATH"]},
        )

    pending = run("--endpoint", endpoint, "--id", "configured", "read the file")
    assert pending.returncode == 20 and len(server.calls) == 1, pending
    ticket = json.loads(pending.stderr)
    assert ticket["call"]["name"] == "read_file"
    assert server.calls[0]["model"] == "configured"
    reads = {"list_files", "read_file", "read_lines", "search_text"}
    assert {t["function"]["name"] for t in server.calls[0]["tools"]} == reads
    resumed = run("sessions", "resume", "--id", "configured", "--approve", ticket["key"])
    assert resumed.returncode == 0 and "finished run" in resumed.stdout, resumed
    assert "from config" in server.calls[-1]["messages"][-1]["content"]

    # Explicit values must win even when they match the built-in defaults.
    result = run("--model", "qwen3", "--workspace-root", ".", "--trust-reads", "--allow-write")
    assert result.returncode == 0 and "finished run" in result.stdout, result
    assert server.calls[0]["model"] == "qwen3"
    assert "edit_file" in {t["function"]["name"] for t in server.calls[0]["tools"]}
    assert "from cwd" in server.calls[-1]["messages"][-1]["content"]

    config.write_text(config.read_text().replace('read = "ask"', 'read = "allow"'))
    for args in [(), ("tui",)]:
        result = run(*args)
        assert result.returncode == 0 and "finished run" in result.stdout, result
        assert server.calls[0]["model"] == "configured"
        assert "from config" in server.calls[-1]["messages"][-1]["content"]

    (config.parent / "models.json").write_text(json.dumps({"local": {
        "protocol": "chat", "model": "catalog", "endpoint": endpoint,
        "context_window": 16384, "max_tokens": 512,
    }}))
    config.write_text('[model]\nmodels_file = "models.json"\nprofile = "local"\n')
    listed = run("models")
    assert listed.returncode == 0 and json.loads(listed.stdout)[0]["id"] == "local", listed
    assert endpoint not in listed.stdout and not server.calls
    result = run("--profile", "local", "--id", "catalog", "hello")
    assert result.returncode == 0 and server.calls[0]["model"] == "catalog", result
    assert server.calls[0]["max_tokens"] == 512
    result = run("--max-tokens", "4096", "--context-window", "32768", "--id", "limits", "hello")
    assert result.returncode == 0 and server.calls[0]["max_tokens"] == 4096, result
    invalid = run("--context-window", "256", "--id", "invalid", "hello")
    assert invalid.returncode != 0 and not server.calls, invalid

    fixture = Path(__file__).resolve().parents[3] / "crates/omega-mcp/tests/fixture.py"
    (config.parent / "mcp.json").write_text(json.dumps({"mcpServers": {
        "shop": {"command": sys.executable, "args": [str(fixture), "ok"]},
    }}))
    (config.parent / "extensions.json").write_text(json.dumps({"extensions": [{
        "namespace": "notes", "program": sys.executable,
        "args": ["-c", "import sys; sys.stdin.read()"],
        "tools": [{"name": "find", "schema": {"type": "object"}}],
    }]}))
    (root / "checks.json").write_text(json.dumps({
        "checks": [{"name": "test", "program": "/usr/bin/true"}],
    }))
    for shell in ["ask", "deny"]:
        config.write_text(f"""
[model]
endpoint = "{endpoint}"
[permissions]
shell = "{shell}"
[mcp]
config = "mcp.json"
[extensions]
config = "extensions.json"
[checks]
config = "~/checks.json"
""")
        result = run("--id", f"manifests-{shell}", "hello")
        assert result.returncode == 0, result
        tools = {t["function"]["name"] for t in server.calls[0]["tools"]}
        assert {"shop__order", "ext__notes__find"} <= tools, tools
        assert ("run_check" in tools) == (shell == "ask"), tools

    result = run("--no-config", "--endpoint", endpoint, "--id", "skipped", "hello")
    assert result.returncode == 0, result
    tools = {t["function"]["name"] for t in server.calls[0]["tools"]}
    assert not tools.intersection({"run_check", "shop__order", "ext__notes__find"}), tools

    config.write_text(f'[model]\nendpoint = "{endpoint}"\n[workspace]\nenabled = false\n')
    result = run("--id", "disabled", "hello")
    assert result.returncode == 0 and not server.calls[0].get("tools"), result
    result = run("--id", "enabled", "--workspace-root", ".", "hello")
    assert result.returncode == 0 and server.calls[0].get("tools"), result


with tempfile.TemporaryDirectory() as root:
    # On an interactive terminal, a bare invocation should open the full-screen editor.
    session(root, [])
    options = ["--tui-mode", "full"]
    note = Path(root) / "note.txt"
    note.write_text("workspace reference")
    session(root, ["tui", *options, "--demo", "--session", "shortcuts"], shortcuts)
    session(root, ["tui", *options, "--demo"], editor)
    note.write_text("old")
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            for check in [cancel, reject, edit_queue]:
                server.calls = []
                args = [*options, "--endpoint", f"http://127.0.0.1:{server.server_port}",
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
            args = ["tui", *options, "--endpoint", f"http://127.0.0.1:{server.server_port}",
                    "--model", "test", "--session-dir", "resume-sessions"]
            session(root, args, interrupt)
            assert len(server.calls) == 1 and note.read_text() == "old"
            session(root, args, resume_and_approve)
            assert len(server.calls) == 2 and note.read_text() == "new"
            changed = note.stat()
            session(root, args, replay)
            assert len(server.calls) == 2 and note.read_text() == "new"
            assert (changed.st_ino, changed.st_mtime_ns) == (note.stat().st_ino, note.stat().st_mtime_ns)
            check_workspace(root, server)
            check_global_config(root, server)
        finally:
            server.shutdown()
            worker.join()
