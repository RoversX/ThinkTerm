import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { syncBuiltinESMExports } from "node:module";
import { test } from "node:test";
import { join, resolve } from "node:path";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import childProcess from "node:child_process";
import net from "node:net";
import os from "node:os";
import pi from "../pi/thinkterm-chat.ts";

// Node 24, with the listener and the Windows CLI replaced by local stand-ins.
function session(t, status) {
  const home = mkdtempSync(join(os.tmpdir(), "pi-chat-"));
  const bin = resolve(home, "ThinkTerm");
  const server = new EventEmitter();
  server.address = () => ({ port: 4321 });
  server.close = t.mock.fn();
  server.listen = (_port, _ip, ready) => queueMicrotask(ready);
  const spawn = t.mock.method(childProcess, "spawnSync", () => ({ status }));
  t.mock.method(net, "createServer", accept => server.on("connection", accept));
  t.mock.method(os, "homedir", () => home);
  syncBuiltinESMExports();
  const hooks = {};
  const env = process.env;
  const platform = process.platform;
  t.after(async () => {
    await hooks.session_shutdown?.();
    t.mock.restoreAll();
    syncBuiltinESMExports();
    process.env = env;
    rmSync(home, { recursive: true, force: true });
  });
  process.env = { ...env, WEZTERM_PANE: "7", WEZTERM_EXECUTABLE_DIR: bin };
  Object.defineProperty(process, "platform", { value: "win32" });
  try {
    pi({ on(event, handler) { hooks[event] = handler; }, getSessionName: () => null });
  } finally {
    Object.defineProperty(process, "platform", { value: platform });
  }
  return { hooks, server, spawn, bin, home };
}

test("a failed private note closes the listener without a plain file fallback", async t => {
  const { hooks, server, spawn, bin, home } = session(t, 1);
  await hooks.session_start({}, { mode: "tui" });
  assert.equal(spawn.mock.callCount(), 1);
  const [exe, args, options] = spawn.mock.calls[0].arguments;
  assert.equal(exe, join(bin, "thinkterm.exe"));
  assert.deepEqual(args, ["host", "pi-note"]);
  assert.match(JSON.parse(options.input).key, /^[a-f0-9]{64}$/);
  assert.equal(server.close.mock.callCount(), 1);
  assert.deepEqual(readdirSync(home), []);
});

test("a long last line says it is cut even when the edit counts still match", async t => {
  const { hooks, server, spawn } = session(t, 0);
  const context = { mode: "tui", cwd: "/w" };
  await hooks.session_start({}, context);
  const { key } = JSON.parse(spawn.mock.calls[0].arguments[2].input);
  const events = [];
  const client = Object.assign(new EventEmitter(), {
    setEncoding() {}, destroy() {}, write(line) { events.push(JSON.parse(line)); },
  });
  server.emit("connection", client);
  assert.equal(events.length, 0);
  client.emit("data", key + "\n");
  assert.equal(events[0].ev, "hello");
  const limit = 24 << 10;
  // The prefix "@@\n+" and the marker "\n…" leave room for half this emoji.
  for (const [content, cut] of [["x".repeat(limit - 4), false], ["x".repeat(limit - 7) + "😀tail", true]]) {
    await hooks.tool_execution_start({
      toolName: "write", toolCallId: "1", args: { path: "/w/a", content },
    }, context);
    const file = events.at(-1).item.files[0];
    assert.equal(file.added, 1);
    assert.equal(file.diff.endsWith("\n…"), cut);
    assert.ok(file.diff.isWellFormed());
    assert.ok(file.diff.length <= limit);
  }
});
