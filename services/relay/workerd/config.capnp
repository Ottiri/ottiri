# The Relay on standalone workerd: what the Docker image runs, and what the contract suite
# runs (relay/contract). The Worker is the unchanged `npm run build` bundle (dist/index.js).
#
#   workerd serve workerd/config.capnp [--socket-addr http=127.0.0.1:8080] [--directory-path disk=/data]
#
# Configuration comes from the environment (unset variables are null): RELAY_ORIGIN,
# HOSTED, GATEWAY_PUBLIC_KEYS, AUTH_TIMEOUT_MS, QUOTA_FRAMES_PER_DAY, PAIR_OPENS_PER_MINUTE, PAIR_MAX_SLOTS,
# PAIR_MAX_SLOTS_PER_PREFIX, PAIR_TTL_MS, CLIENT_IP_HEADER, PUSH_GATEWAY_URL, FOREGROUND_LEASE_MS.
# See relay/README.md.

using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [
    (name = "relay", worker = .relay),
    # Durable Object storage (SQLite files). Mount a volume here.
    (name = "disk", disk = (path = "/data", writable = true)),
    # The global fetch (pushes to PUSH_GATEWAY_URL, the only request the Worker makes) reaches
    # public addresses only: workerd's default "internet" service, written out.
    (name = "internet", network = (allow = ["public"], tlsOptions = (trustBrowserCas = true))),
  ],
  sockets = [(name = "http", address = "*:8080", http = (), service = "relay")],
);

const relay :Workerd.Worker = (
  modules = [(name = "index.js", esModule = embed "../dist/index.js")],
  compatibilityDate = "2026-09-01",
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
