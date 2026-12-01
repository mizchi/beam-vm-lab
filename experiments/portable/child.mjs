function start(module) {
  const guest = new WebAssembly.Instance(module).exports;
  if (guest.abi_version() !== 1) throw new Error("unsupported actor ABI");
  return { module, guest, state: 0n };
}

// One supervised child. The caller drives one synchronous turn at a time.
export class Child {
  #pid = Symbol("child");
  #mailbox = [];
  #active;

  constructor(module) {
    this.#active = start(module);
  }

  get pid() {
    return this.#pid;
  }

  send(pid, delta) {
    if (pid !== this.#pid) return "stale";
    if (!Number.isInteger(delta) || delta < -2147483648 || delta > 2147483647) {
      throw new RangeError("expected an i32 message");
    }
    if (this.#mailbox.length === 2) return "full";
    this.#mailbox.push(delta);
    return "queued";
  }

  turn() {
    if (this.#mailbox.length === 0) return { kind: "idle" };
    const delta = this.#mailbox.shift();
    const active = this.#active;
    try {
      active.state = active.guest.step(active.state, delta);
      return { kind: "reply", state: active.state };
    } catch (error) {
      if (!(error instanceof WebAssembly.RuntimeError)) throw error;
      const exited = this.#pid;
      this.#active = start(active.module);
      this.#mailbox.length = 0;
      this.#pid = Symbol("child");
      return { kind: "down", pid: exited };
    }
  }

  upgrade(module) {
    const candidate = start(module);
    const previous = this.#active;
    // A rejected migration throws before the running child or its queue is touched.
    candidate.state = candidate.guest.migrate(previous.guest.schema(), previous.state);
    this.#active = candidate;
  }
}
