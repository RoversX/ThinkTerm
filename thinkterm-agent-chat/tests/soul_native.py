"""Smoke-test a Soul and a ThinkTerm build together, without model credentials.

python3 thinkterm-agent-chat/tests/soul_native.py --soul /path/to/soul \
    --thinkterm target/debug/thinkterm --mux-server target/debug/thinkterm-mux-server
"""

import argparse
from collections import deque
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import signal
import socket
import subprocess
import tempfile
import threading
import time
from contextlib import ExitStack


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def wait_for(description, predicate):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for {description}")


class Model(BaseHTTPRequestHandler):
    """A loopback-only chat completions endpoint with a controllable streaming turn."""
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = body["messages"]
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def emit(delta, finish=None):
            event = {"id": "fixture", "object": "chat.completion.chunk", "model": body["model"],
                     "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())
            self.wfile.flush()

        emit({"role": "assistant"})
        last_user = next((str(m["content"]) for m in reversed(messages)
                          if m["role"] == "user" and "fixture-" in str(m["content"])), "")
        if messages[-1]["role"] == "tool":
            self.server.answers.put(str(messages[-1]["content"]))
            emit({"content": "tool finished"}, "stop")
        elif "fixture-btw" in last_user:
            emit({"content": "Asked aside."}, "stop")
        elif "fixture-stream" in last_user:
            emit({"content": "First half. "})
            if self.server.resume_stream.wait(25):
                emit({"content": "Second half."}, "stop")
        elif "fixture-approval" in last_user:
            arguments = {"cmd": "pwd", "sandbox_permissions": "require_escalated",
                         "justification": "Exercise the local fixture approval dialog."}
            emit({"tool_calls": [{"index": 0, "id": "fixture-approval", "type": "function",
                                  "function": {"name": "exec_command", "arguments": json.dumps(arguments)}}]})
            emit({}, "tool_calls")
        elif "fixture-question" in last_user:
            arguments = {"questions": [{"header": "Test", "question": "Which steps?", "multi_select": True,
                                        "options": [{"label": "Build, then test"}, {"label": "Ship"}]}]}
            emit({"tool_calls": [{"index": 0, "id": "fixture-choice", "type": "function",
                                  "function": {"name": "ask_user_questions", "arguments": json.dumps(arguments)}}]})
            emit({}, "tool_calls")
        else:
            emit({"content": "fixture finished"}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


class Chat:
    def __init__(self, process):
        self.process = process
        self.events = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        binding = self.expect("binding")
        self.binding = binding["id"]
        self.session = binding["session_key"]

    def read(self):
        try:
            for line in self.process.stdout:
                self.events.put(json.loads(line))
        finally:
            self.events.put(None)

    def expect(self, event, matches=lambda msg: True):
        deadline = time.monotonic() + 15
        seen = deque(maxlen=10)
        while True:
            try:
                message = self.events.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty as error:
                raise AssertionError(f"Missing bridge event {event}; recent events {list(seen)}") from error
            if message is None or message["ev"] == "error":
                raise AssertionError(f"Bridge failed waiting for {event}: {message}")
            seen.append(str(message)[:400])
            if message["ev"] == event and matches(message):
                return message

    def op(self, kind, **params):
        line = json.dumps({"op": kind, "binding": self.binding, **params})
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()

    def send(self, text, request=None):
        self.op("send", text=text, request=request)

    def receipt(self, request, accepted):
        result = self.expect("submission", lambda m: m["request"] == request)
        assert result["accepted"] is accepted, result

    def preview(self):
        self.op("open", path="sample.txt")
        return self.expect("file")["file"]["text"]

    def switch(self, session):
        self.send("/resume " + session)
        binding = self.expect("binding")
        self.session = binding["session_key"]
        assert self.session == session
        self.binding = binding["id"]
        self.expect("models")


def exercise(args, root, stack):
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    mux_socket = runtime / "mux.sock"
    config = root / "mux.lua"
    config.write_text("return {unix_domains={{name='test',socket_path=" + json.dumps(str(mux_socket)) + "}}}")
    home = root / "soul"
    sessions = home / "sessions"
    sessions.mkdir(parents=True)
    keys = ["tui:smoke-A", "tui:smoke-B"]
    other = root / "other-project"
    other.mkdir()
    (root / "sample.txt").write_text("first project")
    (other / "sample.txt").write_text("other project")
    other_key = "tui:other-project"
    with (sessions / "index.jsonl").open("w") as index:
        for key in [*keys, other_key]:
            filename = hashlib.sha256(key.encode()).hexdigest() + ".jsonl"
            record = {"type": "user", "text": key, "timestamp": 1}
            (sessions / filename).write_text(json.dumps(record) + "\n")
            print(json.dumps({"key": key, "file": filename, "created_at": 1, "last_active": 1, "cwd": str(other if key == other_key else root)}), file=index)

    with socket.socket() as available:
        available.bind(("127.0.0.1", 0))
        port = str(available.getsockname()[1])
    model = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    model.resume_stream = threading.Event()
    model.answers = queue.Queue()
    threading.Thread(target=model.serve_forever, daemon=True).start()
    stack.callback(model.server_close)
    stack.callback(model.shutdown)
    stack.callback(model.resume_stream.set)
    (root / "user").mkdir()
    rules = root / ".soul"
    rules.mkdir()
    (rules / "settings.json").write_text(json.dumps({"permissions": {"ask": ["exec_command"]}}))
    defaults = home / "system_config"
    defaults.mkdir()
    (defaults / "chat_defaults.json").write_text(json.dumps({"provider_id": "xiaomi-mimo", "model_id": "mimo-v2.6-pro", "permission_mode": "sandboxed"}))
    # For /btw.
    (defaults / "preferences.json").write_text(json.dumps({"experimental_enabled": True}))
    env = {k: os.environ[k] for k in ("PATH", "HOME", "USER", "LANG", "SHELL") if k in os.environ}
    env.update(
        HOME=str(root / "user"), XIAOMI_MIMO_API_KEY="local-fixture", XIAOMI_MIMO_BASE_URL=f"http://127.0.0.1:{model.server_port}/v1",
        SOUL_HOME=str(home), SOUL_GATEWAY_PORT=port, SOUL_TUI_PROGRAM_STATUS="0", SOUL_GATEWAY_OWNED_ONLY="1",
        WEZTERM_UNIX_SOCKET=str(mux_socket), TERM="xterm-256color", XDG_RUNTIME_DIR=str(runtime),
        XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
        XDG_STATE_HOME=str(root / "state"), XDG_CACHE_HOME=str(root / "cache"),
        HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1", NO_PROXY="127.0.0.1,localhost",
    )
    cli = [args.thinkterm, "--config-file", str(config), "cli", "--no-auto-start"]

    def launch(argv, chat=False):
        process = subprocess.Popen(
            argv, env=env, cwd=root, text=True,
            stdin=subprocess.PIPE if chat else subprocess.DEVNULL,
            stdout=subprocess.PIPE if chat else subprocess.DEVNULL,
        )
        stack.callback(stop, process)
        return process

    def command(*words):
        return subprocess.check_output([*cli, *words], env=env, cwd=root, text=True, timeout=10)

    def open_chat(pane):
        return Chat(launch([*cli, "agent", "chat", "--pane", str(pane)], chat=True))

    launch([args.soul, "gateway", "run", "--port", port])
    wait_for("Soul gateway", lambda: (home / "run/gateway.token").is_file())
    launch([args.mux_server, "--config-file", str(config), "--no-initial-pane"])
    wait_for("mux socket", mux_socket.is_socket)
    # exec preserves the PID, so the timeout case can pause just its own temporary TUI.
    panes = [int(command("spawn", "--new-window", "--cwd", str(root), "--", "/bin/sh", "-c",
                         'echo $$ > "$1"; shift; exec "$@"', "fixture", str(root / (key + ".pid")),
                         args.soul, "resume", key)) for key in keys]

    answered = {}

    def bound(sessions):
        """Whether each pane runs Soul on its session. Soul asks before it
        works in a folder new to it: the answer is yes, once a while, so a
        key pressed as the question goes is not taken for anything else."""
        rows = json.loads(command("agent", "list", "--json"))
        by_pane = {row["pane_id"]: row["session_id"] for row in rows if row["agent"] == "soul"}
        for pane in sessions:
            if (pane not in by_pane and time.monotonic() - answered.get(pane, -10) > 3
                    and "trust this folder" in command("get-text", "--pane-id", str(pane))):
                command("send-text", "--pane-id", str(pane), "--no-paste", "\r")
                answered[pane] = time.monotonic()
        return all(by_pane.get(pane) == key for pane, key in sessions.items())

    wait_for("native Soul status in both panes with OSC disabled", lambda: bound(dict(zip(panes, keys))))
    a, b = map(open_chat, panes)
    assert a.binding != b.binding
    for chat, key in zip((a, b), keys):
        assert [i["text"] for i in chat.expect("history")["items"]] == [key]
        chat.expect("models")

    assert b.preview() == "first project"
    first_binding = b.binding
    b.switch(other_key)
    assert b.preview() == "other project"
    b.switch(keys[1])
    assert b.binding != first_binding and b.session == keys[1]
    assert b.preview() == "first project"
    pid = int((root / (keys[1] + ".pid")).read_text())
    os.kill(pid, signal.SIGSTOP)
    try:
        b.send("/new", "expired")
        b.receipt("expired", False)
        b.expect("refused")
    finally:
        os.kill(pid, signal.SIGCONT)
    b.send("/status")
    assert keys[1] in b.expect("item")["item"]["text"]
    b.send("/new", "new")
    b.receipt("new", True)
    new_binding = b.expect("binding")["id"]
    assert new_binding != b.binding
    assert b.expect("history")["items"] == []
    b.send("stale command", "stale")
    b.receipt("stale", False)
    b.expect("refused")
    b.binding = new_binding
    b.switch(keys[1])

    # What a phone asks that Soul answers in words, or with a list to pick from.
    b.send("/cron")
    assert b.expect("item")["item"]["text"] == "No active cron jobs."
    b.send("/subagent")
    assert b.expect("item")["item"]["text"] == "No sub-agents in this session."
    b.send("/resume")
    pick = b.expect("ask")["ask"]
    question = pick["questions"][0]
    folders = [option["description"].split(" · ")[0] for option in question["options"]]
    # This folder's sessions first, without the one in use.
    assert not question["multi"] and folders[-1] == other.name, question
    assert folders[:-1] and set(folders[:-1]) == {root.name}, question
    b.op("answer", ask=pick["id"], choice="accept", selections=[[question["options"][-1]["label"]]])
    b.expect("resolved", lambda m: m["id"] == pick["id"])
    binding = b.expect("binding")
    assert binding["session_key"] == other_key, binding
    b.binding, b.session = binding["id"], other_key
    b.expect("models")
    b.switch(keys[1])
    b.send("/btw fixture-btw: which folder?")
    assert b.expect("item")["item"]["text"] == "(btw) asking sub-agent: fixture-btw: which folder?\u2026"
    assert b.expect("item")["item"]["text"] == "(btw) Asked aside."
    for chat in (a, b):
        chat.op("set_model", model="xiaomi-mimo/mimo-v2.6-pro")
        assert chat.expect("models")["current"] == "xiaomi-mimo/mimo-v2.6-pro"
    a.send("fixture-stream", "stream")
    a.receipt("stream", True)
    prefix = lambda m: m["item"].get("text") == "First half. " and m.get("partial") is True
    a.expect("item", prefix)
    late = open_chat(panes[0])
    late.expect("item", prefix)
    model.resume_stream.set()
    whole = "First half. Second half."
    late.expect("item", lambda m: m["item"].get("text") == whole and not m.get("partial"))
    assert keys[0] in [i.get("text") for i in open_chat(panes[0]).expect("history")["items"]]

    b.send("fixture-question")
    ask = b.expect("ask")["ask"]
    assert ask["questions"][0]["multi"]
    b.op("answer", ask=ask["id"], choice="accept", selections=[["Build, then test", "Ship"]])
    b.expect("resolved")
    answer = model.answers.get(timeout=15)
    assert [a["selected"] for a in json.loads(answer)] == [["Build, then test", "Ship"]], answer
    b.expect("state", lambda m: m["state"] == "idle")
    b.send("fixture-question again")
    b.expect("ask")
    # Another Soul TUI and both phone observers are still connected to the same gateway.
    command("kill-pane", "--pane-id", str(panes[1]))
    answer = model.answers.get(timeout=15)
    assert any(word in answer.lower() for word in ("dismiss", "cancel", "unanswered")), answer

    other_pane = int(command("spawn", "--new-window", "--cwd", str(other), "--", args.soul, "resume", other_key))
    wait_for("another bound terminal", lambda: bound({other_pane: other_key}))
    a.send("fixture-approval")
    a.expect("ask", lambda m: m["ask"]["kind"] == "command")
    command("kill-pane", "--pane-id", str(panes[0]))
    answer = model.answers.get(timeout=15)
    assert any(word in answer.lower() for word in ("denied", "rejected", "declined")), answer




if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("--soul", "--thinkterm", "--mux-server"):
        parser.add_argument(flag, required=True, type=lambda p: str(Path(p).resolve(strict=True)))
    with tempfile.TemporaryDirectory(prefix="soul-native-") as directory, ExitStack() as processes:
        exercise(parser.parse_args(), Path(directory), processes)
    print("Verified isolated panes, file previews, expired and stale input, phone commands and picks, /btw answers, stream recovery, structured answers, and orphaned questions and approvals.")
