using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [(name = "probe", worker = (
    compatibilityDate = "2026-10-01",
    modules = [
      (name = "room.mjs", esModule = embed "room.mjs"),
      (name = "vm.wasm", wasm = embed "build/vm.wasm"),
    ],
    durableObjectNamespaces = [(className = "Room", uniqueKey = "local-room", enableSql = true)],
    durableObjectStorage = (localDisk = "state"),
    bindings = [(name = "ROOMS", durableObjectNamespace = "Room")],
  )), (name = "state", disk = (path = ".", writable = true))],
  sockets = [(name = "http", address = "127.0.0.1:0", http = (), service = "probe")],
);
