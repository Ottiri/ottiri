# Test only: config.capnp with workerd/test-entry.js in front of the same bundle. The entry
# adds endpoints that force hibernation or a restart of every Durable Object
# (workerd:unsafe, which needs `--experimental`) and counts the messages that reach the Ring
# object. Never deploy this.

using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [
    (name = "relay", worker = .relay),
    (name = "disk", disk = (path = "/data", writable = true)),
    # Test only: the global fetch also reaches loopback, where the contract runner's fake Push
    # Gateway listens (config.capnp allows public addresses only).
    (name = "internet", network = (allow = ["public", "local"], tlsOptions = (trustBrowserCas = true))),
  ],
  sockets = [(name = "http", address = "*:8080", http = (), service = "relay")],
);

const relay :Workerd.Worker = (
  modules = [
    (name = "test-entry.js", esModule = embed "test-entry.js"),
    (name = "index.js", esModule = embed "../dist/index.js"),
  ],
  compatibilityDate = "2026-09-01",
  compatibilityFlags = ["unsafe_module"],
  bindings = [
    (name = "RINGS", durableObjectNamespace = "Ring"),
    (name = "PAIRS", durableObjectNamespace = "PairSlot"),
    (name = "PAIR_LIMITS", durableObjectNamespace = "PairLimits"),
    (name = "RELAY_ORIGIN", fromEnvironment = "RELAY_ORIGIN"),
    (name = "HOSTED", fromEnvironment = "HOSTED"),
    (name = "GATEWAY_PUBLIC_KEYS", fromEnvironment = "GATEWAY_PUBLIC_KEYS"),
    (name = "AUTH_TIMEOUT_MS", fromEnvironment = "AUTH_TIMEOUT_MS"),
    (name = "QUOTA_FRAMES_PER_DAY", fromEnvironment = "QUOTA_FRAMES_PER_DAY"),
    (name = "PAIR_OPENS_PER_MINUTE", fromEnvironment = "PAIR_OPENS_PER_MINUTE"),
    (name = "PAIR_MAX_SLOTS", fromEnvironment = "PAIR_MAX_SLOTS"),
    (name = "PAIR_MAX_SLOTS_PER_PREFIX", fromEnvironment = "PAIR_MAX_SLOTS_PER_PREFIX"),
    (name = "PAIR_TTL_MS", fromEnvironment = "PAIR_TTL_MS"),
    (name = "CLIENT_IP_HEADER", fromEnvironment = "CLIENT_IP_HEADER"),
    (name = "PUSH_GATEWAY_URL", fromEnvironment = "PUSH_GATEWAY_URL"),
    (name = "FOREGROUND_LEASE_MS", fromEnvironment = "FOREGROUND_LEASE_MS"),
  ],
  durableObjectNamespaces = [
    (className = "Ring", uniqueKey = "ottiri-relay-ring", enableSql = true),
    (className = "PairSlot", uniqueKey = "ottiri-relay-pair-slot", enableSql = true),
    (className = "PairLimits", uniqueKey = "ottiri-relay-pair-limits", enableSql = true),
  ],
  durableObjectStorage = (localDisk = "disk"),
);
