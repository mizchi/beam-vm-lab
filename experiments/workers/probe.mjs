import { DurableObject } from "cloudflare:workers";
import compiledVM from "./vm.wasm";

export class Room extends DurableObject {
  vm = new WebAssembly.Instance(compiledVM).exports;

  fetch(request) {
    if (request.headers.get("Upgrade") !== "websocket") {
      return new Response("WebSocket required", { status: 426 });
    }
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server);
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(socket, message) {
    const match = typeof message === "string" && /^([a-z0-9_-]{1,64}) (-?\d{1,9})$/.exec(message);
    if (!match) {
      socket.send("error invalid command");
      return;
    }
    const [, id, amount] = match;
    const delta = BigInt(amount);
    const reply = await this.ctx.storage.transaction(async (tx) => {
      const key = `request:${id}`;
      const previous = await tx.get(key);
      if (previous) return previous.delta === delta ? previous.reply : "error conflicting request";
      const saved = (await tx.get("total")) ?? 0n;
      const next = this.vm.step(saved, delta);
      await tx.put("total", next);
      const reply = String(next);
      await tx.put(key, { delta, reply });
      return reply;
    });
    socket.send(reply);
  }

  webSocketClose(socket, code) {
    if (code !== 1006 && socket.readyState === WebSocket.CLOSING) socket.close();
  }
}

async function connect(rooms, key) {
  const room = rooms.getByName(key);
  const response = await room.fetch("https://room.test", { headers: { Upgrade: "websocket" } });
  if (response.status !== 101) throw new Error(`upgrade failed: ${response.status}`);
  response.webSocket.accept();
  return response.webSocket;
}

async function expectReply(socket, command, expected) {
  const listeners = new AbortController();
  const options = { once: true, signal: listeners.signal };
  let timeout;
  const reply = new Promise((resolve, reject) => {
    timeout = setTimeout(() => reject(new Error("timed out waiting for reply")), 5000);
    socket.addEventListener("message", ({ data }) => resolve(data), options);
    socket.addEventListener("close", () => reject(new Error("closed before reply")), options);
  });
  try {
    socket.send(command);
    const value = await reply;
    if (value !== expected) throw new Error(`expected ${expected}, received ${value}`);
    return value;
  } finally {
    clearTimeout(timeout);
    listeners.abort();
  }
}

export default {
  async test(_controller, env) {
    const a = await connect(env.ROOMS, "A");
    const b = await connect(env.ROOMS, "B");
    const first = await expectReply(a, "x 7", "7");
    const other = await expectReply(b, "x 1", "1");
    a.close(1000);
    const next = await connect(env.ROOMS, "A");
    const replay = await expectReply(next, "x 7", "7");
    await expectReply(next, "x 8", "error conflicting request");
    const resumed = await expectReply(next, "y 2", "9");
    console.log(`A(x,+7)=${first} B(x,+1)=${other} reconnect A(x,+7)=${replay} A(y,+2)=${resumed}`);
    next.close(1000);
    b.close(1000);
  },
};
