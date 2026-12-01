import { Child } from "./child.mjs";

function equal(actual, expected) {
  if (actual !== expected) {
    throw new Error(`expected ${String(expected)}, got ${String(actual)}`);
  }
}

export async function verify(readBytes) {
  async function load(name) {
    const bytes = await readBytes(new URL(`./build/${name}.wasm`, import.meta.url));
    const module = await WebAssembly.compile(bytes);
    equal(WebAssembly.Module.imports(module).length, 0);
    return module;
  }

  const rust = await load("v1");
  const counter = new Child(rust);
  const sibling = new Child(rust);
  const pid = counter.pid;
  equal(counter.send(pid, 7), "queued");
  equal(counter.turn().state, 7n);
  equal(counter.send(pid, 2), "queued");
  equal(counter.send(pid, 3), "queued");
  equal(counter.send(pid, 100), "full");

  const c = await load("v2");
  counter.upgrade(c);
  equal(counter.pid, pid);
  // v2 stores the number of handled requests in the upper 32 bits.
  equal(counter.turn().state, (1n << 32n) | 9n);
  equal(counter.turn().state, (2n << 32n) | 12n);
  equal(counter.send(pid, 1), "queued");
  try {
    counter.upgrade(rust);
    throw new Error("v1 accepted an unsupported state schema");
  } catch (error) {
    if (!(error instanceof WebAssembly.RuntimeError)) throw error;
  }
  equal(counter.pid, pid);
  equal(counter.turn().state, (3n << 32n) | 13n);

  const siblingPid = sibling.pid;
  equal(sibling.send(siblingPid, 41), "queued");
  equal(sibling.turn().state, 41n);
  equal(counter.send(pid, -1), "queued");
  equal(counter.send(pid, 99), "queued");
  const down = counter.turn();
  equal(down.kind, "down");
  equal(down.pid, pid);
  equal(counter.pid === pid, false);
  equal(counter.send(pid, 1), "stale");
  equal(counter.turn().kind, "idle");
  equal(counter.send(counter.pid, 1), "queued");
  equal(counter.turn().state, (1n << 32n) | 1n);
  equal(sibling.send(siblingPid, 1), "queued");
  equal(sibling.turn().state, 42n);

  return "PASS: Rust → C, same PID, queued +2/+3 → 9/12; rejected downgrade → 13; trap → new PID, fresh count 1; sibling → 42";
}
