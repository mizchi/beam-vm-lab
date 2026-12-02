import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { on, once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as wait } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const signal = AbortSignal.timeout(35_000);
const config = fileURLToPath(new URL("./test.capnp", import.meta.url));
const directory = await mkdtemp(join(tmpdir(), "beam-workers-"));
const sockets = [];
let child;
let base;

async function start() {
  child = spawn(process.argv[2] ?? "workerd", [
    "serve", "--experimental", "--control-fd", "1", "-d", `state=${directory}`, config,
  ], { stdio: ["ignore", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal });
  const { event, port } = JSON.parse(line);
  assert.equal(event, "listen");
  base = `http://127.0.0.1:${port}`;
}

async function stop() {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill("SIGKILL");
  assert.deepEqual(await exited, [null, "SIGKILL"]);
}

async function connect(room) {
  const socket = new WebSocket(`${base.replace("http:", "ws:")}/room/${room}`);
  sockets.push(socket);
  await once(socket, "open", { signal });
  const events = on(socket, "message", { signal, close: ["close"] });
  const receive = async () => {
    const frame = await events.next();
    assert.equal(frame.done, false, "WebSocket closed before the reply");
    return JSON.parse(frame.value[0].data);
  };
  return {
    socket, receive,
    async send(message) {
      socket.send(message);
      return receive();
    },
  };
}

async function post(room, path) {
  const response = await fetch(`${base}/room/${room}/${path}`, { method: "POST", signal });
  assert.equal(response.status, 200);
  return response.json();
}

const done = (id, version, total) => ({ id, phase: "done", version, total });

try {
  await start();
  const a = await connect("a");
  const b = await connect("b");
  assert.deepEqual(await a.send("x 7"), done("x", 1, "7"));
  assert.deepEqual(await b.send("x 1"), done("x", 1, "1"));
  const pending = await a.send("defer y 2");
  assert.equal(pending.phase, "pending");
  assert.equal(pending.id, "y");
  assert.ok(pending.instance);
  // Workerd evicts a hibernatable object after 10 seconds of inactivity.
  await wait(12_000, undefined, { signal });
  const upgraded = await post("a", "upgrade");
  assert.equal(upgraded.version, 2);
  assert.notEqual(upgraded.instance, pending.instance, "room did not hibernate");
  const y = done("y", 2, "9");
  assert.deepEqual(await post("a", "complete/y"), { completed: true, notified: true, result: y });
  assert.deepEqual(await a.receive(), y);
  assert.deepEqual(await post("a", "complete/y"), { completed: false });
  assert.deepEqual(await a.send("x 7"), done("x", 1, "7"));
  console.log("hibernation: new instance, same socket, deferred y replied by v2 with total 9");

  assert.equal((await a.send("defer z 3")).phase, "pending");
  const closed = once(a.socket, "close", { signal });
  await stop();
  await closed;
  await start();
  const z = done("z", 2, "12");
  assert.deepEqual(await post("a", "complete/z"), { completed: true, notified: false, result: z });
  assert.deepEqual(await post("a", "complete/z"), { completed: false });
  const resumed = await connect("a");
  assert.deepEqual(await resumed.send("z 3"), z);
  assert.deepEqual(await resumed.send("z 4"), { id: "z", error: "conflicting request" });
  assert.deepEqual(await resumed.send("w 1"), done("w", 2, "13"));
  console.log("restart: deferred z completed to 12 on disk, replay returned 12, next total 13");
} finally {
  for (const socket of sockets) socket.close();
  await stop();
  await rm(directory, { recursive: true, force: true });
}
