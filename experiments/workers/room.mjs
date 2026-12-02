import { DurableObject } from "cloudflare:workers";
import compiledVM from "./vm.wasm";

export class Room extends DurableObject {
  vm = new WebAssembly.Instance(compiledVM).exports;
  instance = crypto.randomUUID();

  fetch(request) {
    const { pathname } = new URL(request.url);
    if (pathname === "/" && request.headers.get("Upgrade") === "websocket") {
      const [client, server] = Object.values(new WebSocketPair());
      const session = crypto.randomUUID();
      this.ctx.acceptWebSocket(server, [session]);
      server.serializeAttachment({ session });
      return new Response(null, {
        status: 101,
        webSocket: client,
      });
    }
    // The loopback harness supplies the release and downstream completion events.
    if (request.method === "POST" && pathname === "/upgrade") {
      const storage = this.ctx.storage;
      storage.transactionSync(() => {
        const state = storage.kv.get("room") ?? { version: 1, total: 0n };
        storage.kv.put("room", { ...state, version: 2 });
      });
      return Response.json({ version: 2, instance: this.instance });
    }
    const completion = /^\/complete\/([a-z0-9_-]{1,64})$/.exec(pathname);
    if (request.method !== "POST" || !completion) return new Response(null, { status: 404 });

    const [, id] = completion;
    const storage = this.ctx.storage;
    const requestKey = `request:${id}`;
    const finished = storage.transactionSync(() => {
      const record = storage.kv.get(requestKey);
      if (record?.phase !== "pending") return null;
      return { session: record.session, result: this.finish(id, record.delta) };
    });
    if (!finished) return Response.json({ completed: false });
    const [socket] = this.ctx.getWebSockets(finished.session);
    const notified = socket?.readyState === WebSocket.OPEN;
    if (notified) socket.send(JSON.stringify(finished.result));
    return Response.json({ completed: true, notified, result: finished.result });
  }

  webSocketMessage(socket, message) {
    const match = typeof message === "string" &&
      /^(?:(defer) )?([a-z0-9_-]{1,64}) (-?\d{1,9})$/.exec(message);
    if (!match) {
      socket.send(JSON.stringify({ error: "invalid command" }));
      return;
    }
    const [, defer, id, amount] = match;
    const delta = BigInt(amount);
    const storage = this.ctx.storage;
    const reply = storage.transactionSync(() => {
      const key = `request:${id}`;
      const previous = storage.kv.get(key);
      const pending = { id, phase: "pending", instance: this.instance };
      if (previous) {
        if (previous.delta !== delta) return { id, error: "conflicting request" };
        return previous.phase === "done" ? previous.result : pending;
      }
      if (!defer) return this.finish(id, delta);
      const { session } = socket.deserializeAttachment();
      storage.kv.put(key, { phase: "pending", delta, session });
      return pending;
    });
    socket.send(JSON.stringify(reply));
  }

  // Called inside the caller's transaction, so the total and cached result commit together.
  finish(id, delta) {
    const state = this.ctx.storage.kv;
    const { version, total } = state.get("room") ?? { version: 1, total: 0n };
    const next = this.vm.step(version, total, delta);
    const result = { id, phase: "done", version, total: String(next) };
    state.put("room", { version, total: next });
    state.put(`request:${id}`, { phase: "done", delta, result });
    return result;
  }

  webSocketClose(socket, code) {
    if (code !== 1006 && socket.readyState === WebSocket.CLOSING) socket.close();
  }
}

export default {
  fetch(request, env) {
    const url = new URL(request.url);
    const match = /^\/room\/([a-z0-9_-]+)(\/.*)?$/.exec(url.pathname);
    if (!match) return new Response(null, { status: 404 });
    const [, name, path] = match;
    url.pathname = path ?? "/";
    return env.ROOMS.getByName(name).fetch(new Request(url, request));
  },
};
