"""Soul in ThinkTerm: a chat with the Soul agent on this machine.

The plugin is one of soul's channels: a channel adapter that connects to
soul's gateway by itself (soul's crates/soul-channels/PROTOCOL.md), over its
WebSocket, with the channel's token. It runs while ThinkTerm does, so what
soul sends -- a scheduled job's report, an answer that took a while -- waits
here, in the panel and the page, with soul's approval buttons.

Setting it up, once, in a terminal:

    soul channels add external --platform thinkterm --connect \\
        --name ThinkTerm --allow-user $USER
    soul gateway restart

The plugin finds that channel in soul's home (~/.soul, or $SOUL_HOME) and the
gateway on 127.0.0.1:9300 (or $SOUL_GATEWAY_PORT). For a gateway on another
machine, reached through a tunnel, put the channel in settings.json in the
plugin's data directory instead:

    {"host": "127.0.0.1", "port": 9300, "channel": "ch_...", "token": "...",
     "user": "me"}

`thinkterm plugin call soul '{"op": "send", "text": "hi"}'` sends a message;
`thinkterm plugin call soul '{}'` says how it is and what was said last.
"""

import base64
import getpass
import hashlib
import json
import os
import re
import socket
import struct
import threading
import time
import uuid

import thinkterm

PLATFORM = "thinkterm"
# One conversation: soul keeps a session per chat.
CHAT = "thinkterm"
DATA = os.environ.get("THINKTERM_PLUGIN_DATA") or os.path.dirname(os.path.abspath(__file__))
KEEP = 200
SHOWN = 12
GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
# Seconds a connection to the gateway stays quiet before it is pinged.
QUIET = 30
# Seconds "Soul is writing…" shows for each word that it is.
TYPING = 6


def log(text):
    import sys

    print("soul: " + text, file=sys.stderr, flush=True)


# ── Where soul is ───────────────────────────────────────────────────────────


def read_toml(text):
    """A channel file: tomllib where there is one (3.11), else the few keys
    a channel needs."""
    try:
        import tomllib

        return tomllib.loads(text)
    except ImportError:
        pass
    except Exception:
        return {}
    result = {}
    section = result
    for line in text.splitlines():
        line = line.strip()
        header = re.match(r"^\[([A-Za-z0-9_.-]+)\]$", line)
        if header:
            section = result.setdefault(header.group(1), {})
            continue
        quoted = re.match(r'^([A-Za-z0-9_]+)\s*=\s*"((?:[^"\\]|\\.)*)"\s*$', line)
        if quoted:
            section[quoted.group(1)] = json.loads('"%s"' % quoted.group(2))
            continue
        flag = re.match(r"^([A-Za-z0-9_]+)\s*=\s*(true|false)\s*$", line)
        if flag:
            section[flag.group(1)] = flag.group(2) == "true"
    return result


def settings():
    """Where soul's gateway is and which channel is ThinkTerm's: settings.json
    in the data directory, or soul's own home on this machine. None when
    there is no such channel yet."""
    path = os.path.join(DATA, "settings.json")
    try:
        with open(path, encoding="utf-8") as file:
            given = json.load(file)
        if given.get("channel") and given.get("token"):
            return {
                "host": given.get("host", "127.0.0.1"),
                "port": int(given.get("port", 9300)),
                "channel": given["channel"],
                "token": given["token"],
                "user": given.get("user") or getpass.getuser(),
            }
    except (OSError, ValueError):
        pass
    home = os.environ.get("SOUL_HOME") or os.path.join(os.path.expanduser("~"), ".soul")
    folder = os.path.join(home, "system_config", "channels")
    try:
        names = sorted(os.listdir(folder))
    except OSError:
        return None
    for name in names:
        if not name.endswith(".toml"):
            continue
        try:
            with open(os.path.join(folder, name), encoding="utf-8") as file:
                config = read_toml(file.read())
        except OSError:
            continue
        external = config.get("external") or {}
        if (
            config.get("platform") == "external"
            and external.get("platform") == PLATFORM
            and external.get("token")
            and config.get("enabled", True)
        ):
            return {
                "host": "127.0.0.1",
                "port": int((os.environ.get("SOUL_GATEWAY_PORT") or "9300").strip()),
                "channel": config.get("id", ""),
                "token": external["token"],
                "user": getpass.getuser(),
            }
    return None


# ── A WebSocket, as little of one as the gateway needs ─────────────────────


class WebSocket:
    def __init__(self, host, port, path, headers):
        self.sock = socket.create_connection((host, port), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        lines = [
            "GET %s HTTP/1.1" % path,
            "Host: %s:%d" % (host, port),
            "Upgrade: websocket",
            "Connection: Upgrade",
            "Sec-WebSocket-Key: " + key,
            "Sec-WebSocket-Version: 13",
        ] + ["%s: %s" % header for header in headers]
        self.sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode())
        answer = b""
        while b"\r\n\r\n" not in answer:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("the gateway closed the connection")
            answer += chunk
        head, _, self.buffer = answer.partition(b"\r\n\r\n")
        status = head.split(b"\r\n")[0].decode("latin-1")
        if status.split(" ")[1:2] != ["101"]:
            raise ConnectionError("the gateway answered " + status)
        accept = base64.b64encode(hashlib.sha1((key + GUID).encode()).digest())
        if accept not in head:
            raise ConnectionError("the gateway's answer is not a WebSocket's")
        # A tunnel to the gateway can go quiet for good without closing:
        # after a quiet while it is asked for a pong, and one that does not
        # come in another such while ends the connection, to be made again.
        self.sock.settimeout(QUIET)
        self.pinged = False
        self.lock = threading.Lock()

    def _frame(self, opcode, data):
        header = bytearray([0x80 | opcode])
        size = len(data)
        if size < 126:
            header.append(0x80 | size)
        elif size < 65536:
            header.append(0x80 | 126)
            header += struct.pack("!H", size)
        else:
            header.append(0x80 | 127)
            header += struct.pack("!Q", size)
        mask = os.urandom(4)
        header += mask
        masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(data))
        with self.lock:
            self.sock.sendall(bytes(header) + masked)

    def send(self, text):
        self._frame(0x1, text.encode("utf-8"))

    def _read(self, size):
        while len(self.buffer) < size:
            try:
                chunk = self.sock.recv(65536)
            except socket.timeout:
                if self.pinged:
                    raise ConnectionError("soul stopped answering")
                self.pinged = True
                self._frame(0x9, b"")
                continue
            if not chunk:
                raise ConnectionError("the gateway closed the connection")
            self.pinged = False
            self.buffer += chunk
        data, self.buffer = self.buffer[:size], self.buffer[size:]
        return data

    def receive(self):
        """The next text message; None once the gateway closes."""
        parts = []
        while True:
            first, second = self._read(2)
            size = second & 0x7F
            if size == 126:
                size = struct.unpack("!H", self._read(2))[0]
            elif size == 127:
                size = struct.unpack("!Q", self._read(8))[0]
            mask = self._read(4) if second & 0x80 else None
            payload = self._read(size)
            if mask:
                payload = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
            opcode = first & 0x0F
            if opcode == 0x8:
                return None
            if opcode == 0x9:
                self._frame(0xA, payload)
                continue
            if opcode == 0xA:
                continue
            parts.append(payload)
            if first & 0x80:
                return b"".join(parts).decode("utf-8", "replace")

    def close(self):
        try:
            self._frame(0x8, b"")
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


# ── The conversation ────────────────────────────────────────────────────────


class Chat:
    """What was said, kept in the data directory between runs."""

    def __init__(self):
        self.path = os.path.join(DATA, "chat.json")
        self.lock = threading.Lock()
        self.typing_until = 0.0
        try:
            with open(self.path, encoding="utf-8") as file:
                self.messages = json.load(file)
        except (OSError, ValueError):
            self.messages = []

    def _save(self):
        self.messages = self.messages[-KEEP:]
        temp = self.path + ".tmp"
        try:
            with open(temp, "w", encoding="utf-8") as file:
                json.dump(self.messages, file, ensure_ascii=False)
            os.replace(temp, self.path)
        except OSError as error:
            log("cannot keep the chat: %s" % error)

    def add(self, who, text, buttons=None):
        with self.lock:
            message_id = uuid.uuid4().hex[:12]
            self.messages.append(
                {"id": message_id, "who": who, "text": text, "buttons": buttons or [], "at": time.time()}
            )
            if who == "soul":
                self.typing_until = 0
            self._save()
            return message_id

    def change(self, message_id, **fields):
        with self.lock:
            for message in self.messages:
                if message["id"] == message_id:
                    message.update(fields)
                    self._save()
                    return True
            return False

    def remove(self, message_id):
        with self.lock:
            self.messages = [message for message in self.messages if message["id"] != message_id]
            self._save()

    def last(self, count):
        with self.lock:
            return [dict(message) for message in self.messages[-count:]]


# ── soul's side: the channel adapter ────────────────────────────────────────


class Link:
    def __init__(self, chat, changed):
        self.chat = chat
        self.changed = changed
        self.ws = None
        self.state = "starting"
        self.problem = ""
        self.where = None
        self.pending = {}
        self.pending_lock = threading.Lock()
        threading.Thread(target=self._run, name="soul-link", daemon=True).start()

    # The connection, kept up.

    def _run(self):
        delay = 1
        while True:
            try:
                self.where = settings()
            except Exception as error:
                # A setting it cannot read: said, and looked at again.
                log("cannot read where soul is: %s" % error)
                self.where = None
            if self.where is None:
                self._set("setup")
                time.sleep(5)
                continue
            where = self.where
            try:
                self._set("connecting")
                self.ws = WebSocket(
                    where["host"],
                    where["port"],
                    "/channel-adapter/" + where["channel"],
                    [("Authorization", "Bearer " + where["token"])],
                )
                delay = 1
                while True:
                    text = self.ws.receive()
                    if text is None:
                        break
                    try:
                        message = json.loads(text)
                    except ValueError:
                        continue
                    self._take(message)
                self._set("closed", "the gateway closed the connection")
            except Exception as error:
                # Whatever went wrong, the connection is made again.
                self._set("error", str(error))
            finally:
                if self.ws is not None:
                    self.ws.close()
                    self.ws = None
                with self.pending_lock:
                    waiting, self.pending = self.pending, {}
                for done, holder in waiting.values():
                    holder["error"] = {"message": "the connection to soul ended"}
                    done.set()
            time.sleep(delay)
            delay = min(delay * 2, 30)

    def _set(self, state, problem=""):
        self.state = state
        self.problem = problem
        self.changed()

    def status(self):
        where = self.where or {}
        address = "%s:%s" % (where.get("host", "127.0.0.1"), where.get("port", 9300))
        if self.state == "connected":
            return "Connected to soul at " + address
        if self.state == "setup":
            return "No ThinkTerm channel in soul yet."
        if self.state == "connecting":
            return "Connecting to soul at %s…" % address
        if self.problem:
            return "Not connected to soul at %s: %s" % (address, self.problem)
        return "Not connected to soul."

    def _send(self, message):
        message["jsonrpc"] = "2.0"
        ws = self.ws
        if ws is None:
            raise ConnectionError("not connected to soul")
        ws.send(json.dumps(message, ensure_ascii=False))

    def _take(self, message):
        if not isinstance(message, dict):
            return
        if "method" in message:
            if "id" in message:
                # Each request on a thread of its own: soul answers our
                # `inbound` while we answer it.
                threading.Thread(target=self._answer, args=(message,), daemon=True).start()
            return
        with self.pending_lock:
            waiting = self.pending.pop(message.get("id"), None)
        if waiting:
            done, holder = waiting
            holder.update(message)
            done.set()

    def _request(self, method, params, timeout=60):
        request_id = uuid.uuid4().hex
        done = threading.Event()
        holder = {}
        with self.pending_lock:
            self.pending[request_id] = (done, holder)
        self._send({"id": request_id, "method": method, "params": params})
        if not done.wait(timeout):
            with self.pending_lock:
                self.pending.pop(request_id, None)
            raise TimeoutError("soul did not answer")
        if "error" in holder:
            raise RuntimeError(holder["error"].get("message", "soul refused"))
        return holder.get("result")

    # What soul asks of us.

    def _answer(self, message):
        method, request_id = message["method"], message["id"]
        try:
            result = self._handle(method, message.get("params") or {})
            reply = {"id": request_id, "result": result}
        except LookupError as error:
            reply = {"id": request_id, "error": {"code": -32601, "message": str(error)}}
        except Exception as error:
            reply = {"id": request_id, "error": {"code": -32000, "message": str(error)}}
        try:
            self._send(reply)
        except (OSError, ConnectionError):
            pass
        if method == "shutdown" and self.ws is not None:
            self.ws.close()

    def _handle(self, method, params):
        if method == "initialize":
            self._set("connected")
            return {
                "protocol_version": 1,
                "platform": PLATFORM,
                "capabilities": {
                    "streaming": False,
                    "tool_approval_ui": True,
                    "rich_rendering": False,
                    "file_upload": False,
                    "inline_keyboard": True,
                    "message_editing": True,
                    "callback_query": True,
                    "max_message_length": 100000,
                },
                "auto_approve_safe_tools": True,
            }
        payload = params.get("payload") or {}
        if method == "send_message":
            message_id = self.chat.add("soul", payload.get("text", ""), payload.get("inline_keyboard"))
            self.changed()
            return {"message_ids": [message_id]}
        if method == "edit_message":
            # As a chat app edits: the buttons go unless the edit brings some.
            self.chat.change(
                params.get("message_id", ""),
                text=payload.get("text", ""),
                buttons=payload.get("inline_keyboard") or [],
            )
            self.changed()
            return None
        if method == "edit_message_keyboard":
            self.chat.change(params.get("message_id", ""), buttons=params.get("keyboard") or [])
            self.changed()
            return None
        if method == "delete_message":
            self.chat.remove(params.get("message_id", ""))
            self.changed()
            return None
        if method == "send_typing":
            self.chat.typing_until = time.time() + TYPING
            self.changed()
            # And again once it has run out, so that it goes.
            timer = threading.Timer(TYPING + 0.1, self.changed)
            timer.daemon = True
            timer.start()
            return None
        if method == "send_media":
            media = params.get("media") or {}
            name = os.path.basename(media.get("filename") or "") or "soul-%s.bin" % uuid.uuid4().hex[:8]
            folder = os.path.join(DATA, "files")
            os.makedirs(folder, exist_ok=True)
            path = os.path.join(folder, name)
            with open(path, "wb") as file:
                file.write(base64.b64decode(media.get("data_base64", "")))
            caption = media.get("caption") or ""
            message_id = self.chat.add("soul", ("%s\n" % caption if caption else "") + "[file] " + path)
            self.changed()
            return {"message_ids": [message_id]}
        if method == "send_draft":
            return {"sent": False}
        if method == "update_approval_message":
            return {"handled": False}
        if method in ("answer_callback", "set_allowed_users", "shutdown"):
            return None
        raise LookupError("no method " + method)

    # What the user does.

    def _event(self, **fields):
        where = self.where or {}
        event = {
            "channel_id": where.get("channel", ""),
            "external_chat_id": CHAT,
            "external_user_id": where.get("user", ""),
        }
        event.update(fields)
        return {"event": event, "sender_name": where.get("user", "")}

    def _inbound(self, params):
        def go():
            try:
                self._request("inbound", params)
            except Exception as error:
                self.chat.add("note", "Soul did not take that: %s" % error)
                self.changed()

        threading.Thread(target=go, daemon=True).start()

    def say(self, text):
        text = text.strip()
        if not text:
            return
        # The draw (or call) this came from shows it.
        message_id = self.chat.add("you", text)
        if text.startswith("/"):
            name, _, args = text[1:].partition(" ")
            self._inbound(self._event(type="command", name=name, args=args.strip(), platform_message_id=message_id))
        else:
            self._inbound(self._event(type="chat", text=text, attachments=[], platform_message_id=message_id))

    def press(self, message_id, data):
        self._inbound(
            self._event(
                type="callback_query",
                callback_data=data,
                callback_query_id=uuid.uuid4().hex,
                platform_message_id=message_id,
            )
        )

    def stop(self):
        self._inbound(self._event(type="abort"))


# ── The panel and the page ──────────────────────────────────────────────────


class Soul(thinkterm.Plugin):
    def __init__(self):
        self.chat = Chat()
        self.field = thinkterm.Field()
        self.link = Link(self.chat, self._changed)

    def _changed(self):
        # Before ThinkTerm is listening there is nothing to draw again.
        redraw = getattr(self, "redraw", None)
        if callable(redraw):
            try:
                redraw()
            except Exception:
                pass

    def call(self, body):
        body = body if isinstance(body, dict) else {}
        if body.get("op") == "send":
            self.link.say(str(body.get("text", "")))
        elif body.get("op") == "press":
            self.link.press(str(body.get("message", "")), str(body.get("data", "")))
        elif body.get("op") == "stop":
            self.link.stop()
        if body.get("op"):
            self._changed()
        return {
            "state": self.link.state,
            "status": self.link.status(),
            "messages": self.chat.last(SHOWN),
        }

    def draw(self, ui):
        ui.title("Soul")
        ui.text(self.link.status(), muted=True, small=True)
        if self.link.state == "setup":
            ui.space()
            ui.text("Give ThinkTerm a channel in soul, in a terminal:", small=True)
            ui.text(
                "soul channels add external --platform thinkterm --connect "
                "--name ThinkTerm --allow-user %s\nsoul gateway restart" % getpass.getuser(),
                mono=True,
                small=True,
            )
            return
        ui.space()
        for message in self.chat.last(SHOWN):
            who = {"you": "You", "soul": "Soul"}.get(message.get("who"), "")
            if who:
                ui.text(who, bold=True, small=True, muted=message.get("who") == "you")
            ui.text(message.get("text", ""), muted=message.get("who") == "note")
            for row in message.get("buttons") or []:
                with ui.row():
                    for button in row:
                        data = button.get("callback_data", "")
                        if ui.button(button.get("text", ""), key=message["id"] + ":" + data):
                            self.link.press(message["id"], data)
            ui.space(4)
        if time.time() < self.chat.typing_until:
            ui.text("Soul is writing…", muted=True, small=True)
        ui.space()
        if ui.field(self.field, placeholder="Message soul (/new, /preset, /status…)"):
            self.link.say(self.field.text)
            self.field.clear()
        with ui.row():
            if ui.button("Send", primary=True):
                self.link.say(self.field.text)
                self.field.clear()
            if ui.button("Stop"):
                self.link.stop()
            if ui.button("New chat"):
                self.link.say("/new")


if __name__ == "__main__":
    thinkterm.run(Soul())
