using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [(name = "probe", worker = (
    compatibilityDate = "2026-10-01",
    modules = [
      (name = "probe.mjs", esModule = embed "probe.mjs"),
      (name = "vm.wasm", wasm = embed "build/vm.wasm"),
    ],
    durableObjectNamespaces = [(className = "Room", uniqueKey = "local-room")],
    durableObjectStorage = (inMemory = void),
    bindings = [(name = "ROOMS", durableObjectNamespace = "Room")],
  ))],
);
