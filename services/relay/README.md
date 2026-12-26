# Relay

The Relay joins the devices of one Ring (Desktops, Daemons and Mobiles) and carries their end-to-end encrypted envelopes ([ADR-0004](../../docs/adr/0004-untrusted-relay-end-to-end-encrypted.md), [ADR-0005](../../docs/adr/0005-one-relay-codebase-on-workers-runtime.md)). It authenticates devices against the Ring's signed Roster, keeps the Roster's versions, reports presence and holds the Ring's entitlement token. It never sees plaintext. It also runs the pairing pipe ([ADR-0007](../../docs/adr/0007-pairing-pipe-and-xxpsk3.md)), where a device that is not a member yet meets the device that adds it.

The protocol is defined in [RELAY.md](../../crates/protocol/RELAY.md). The contract runner uses the local `ottiri-protocol` crate and its scenarios (see Tests).

One TypeScript Worker, one Durable Object per Ring (`idFromName(ringId)`, WebSocket Hibernation, SQLite storage), one per pairing slot (`idFromName("pair:" + slot)`), and the pairing pipe's limit objects. The same bundle runs on Cloudflare and, in the Docker image, on standalone workerd.

| Path | What |
|---|---|
| `src/index.ts` | The Worker: `GET /healthz`, `…/v1/ring/{ringId}` WebSocket upgrades to the Ring's object, and `…/v1/pair/{slot}` upgrades to the slot's object after the rate limit and the slot caps |
| `src/ring.ts` | The Durable Object `Ring`: hibernation, alarm, the auto-answered ping and its timestamp |
| `src/core.ts` | The protocol for one Ring (handshake, staging, presence, envelopes, Roster and entitlement frames, quota, foreground, push forwarding), runtime-independent |
| `src/pair.ts` | The pairing pipe (RELAY.md section 16), runtime-independent: one slot's rules, the frame rules, client addresses (rate buckets and prefixes), the rate window and the slot ledger |
| `src/pairslot.ts` | The Durable Objects `PairSlot` (one slot: hibernation, the two sockets, the alarm) and `PairLimits` (the rate limit and the slot caps) |
| `src/json.ts`, `b64.ts`, `ed25519.ts`, `keys.ts`, `url.ts`, `roster.ts`, `chain.ts`, `wire.ts`, `staging.ts`, `entitlement.ts`, `config.ts` | The pure rules, each a port of the matching part of `ottiri-protocol` |
| `src/membership.ts`, `src/proposal.ts` | Membership rules (RELAY.md section 4), proposals (section 16.1) |
| `src/gateway/` | Verbatim copies of `services/push/core/entitlement.ts` and `services/push/core/b64.ts` (`npm run check:gateway-copy` checks them with `cmp`) |
| `workerd/config.capnp` | The workerd config the Docker image and the contract suite run |
| `workerd/config.test.capnp`, `workerd/test-entry.js` | Test only: forced hibernation, restarts, message counts |
| `contract/` | The contract runner: a Rust test binary that starts workerd and runs `ottiri-protocol`'s scenarios |
| `docker/` | The image and its test script |
| `scripts/check-deploy.mjs` | Validates the self-hosted Worker template (`npm run check:deploy`) |

The Worker bundle and Docker image build from `services/relay/` alone. Contract tests also need the local protocol crate.

## Self-hosting

### Docker

```sh
docker build -t ottiri-relay -f docker/Dockerfile .          # from services/relay/
docker run -d --restart unless-stopped -p 8080:8080 \
  -v relay-data:/data -e RELAY_ORIGIN=wss://relay.example.com ottiri-relay
```

- The container serves plain HTTP on port 8080. Put TLS in front of it (a reverse proxy or a tunnel), and set `RELAY_ORIGIN` to the public `wss://` origin. Without it, every login fails with `bad_signature`, and the log names the origin the Relay expected.
- Storage is one SQLite file per Ring in `/data`. Keep it on a volume. A named volume works as is. A bind mount must be writable by UID 65532 (`chown 65532:65532 <dir>`).
- `GET /healthz` answers `200 ok` (and `500` when the configuration is invalid).
- A Ring's devices name the Relay in their Roster's `relayUrl`, for example `wss://relay.example.com`. A URL with a path also works (`wss://example.com/relay`): the Relay serves any path that ends in `/v1/ring/{ringId}` or `/v1/pair/{slot}`.
- **Pairing limits.** workerd does not tell the Worker the client's address. If your reverse proxy sets a header with it, name that header in `CLIENT_IP_HEADER` (for example `X-Real-IP`; of a list such as `X-Forwarded-For` the last entry counts). The proxy must overwrite the header, never pass on a client's own. Without `CLIENT_IP_HEADER`, all clients share one limit of `PAIR_OPENS_PER_MINUTE` pairing opens a minute and one limit of `PAIR_MAX_SLOTS_PER_PREFIX` waiting pairing slots.

### Cloudflare

`wrangler.jsonc` is the self-hosted template. `npm ci && npx wrangler deploy` from `services/relay/` deploys it to your account. The optional `npm run check:deploy` checks its Durable Object bindings, migrations and variables, then bundles it with `wrangler deploy --dry-run` without deploying.

On Cloudflare the request's own origin (`https://…` read as `wss://…`) is right unless a proxy rewrites the host. The pairing limits use `CF-Connecting-IP`, which Cloudflare sets.

### Docker smoke test

`../scripts/ci-local.sh --docker` runs `docker/smoke.sh`. It builds the image, runs it on a fresh named volume and runs the Relay contract suite against the container (every scenario that needs one default-configured Relay: all of `SCENARIOS` and `PUSH_UNAVAILABLE_SCENARIOS`). The container runs with `PAIR_OPENS_PER_MINUTE=10000` and `PAIR_MAX_SLOTS_PER_PREFIX=1000`, because every request reaches it without a client address and so shares one rate-limit bucket and one address prefix. It then restarts the container and checks the Ring is still there. It skips what needs a Hosted, quota, pairing, push or foreground lease configuration, or the test config; those run against local workerd in `npm run test:contract`.

### Variables

All are optional. An invalid value makes every request fail with 500 and a log line, so a misconfigured Relay never runs half-configured.

| Variable | Default | Meaning |
|---|---|---|
| `RELAY_ORIGIN` | the request's origin | The origin devices sign (`wss://host[:port]`; a path is ignored, case and the default port are normalized) |
| `GATEWAY_PUBLIC_KEYS` | none | The Push Gateway's public keys, comma-separated (the `x` of each key of the gateway's `GET /v1/keys`). Set: the Relay is **Hosted** (it verifies entitlement tokens, limits sessions without a valid Hosted token, and applies the daily quota) |
| `HOSTED` | none | `1`: this Relay is meant to be Hosted. Without a key in `GATEWAY_PUBLIC_KEYS` every request then fails with 500, instead of being served without a pass. Any other value is refused |
| `AUTH_TIMEOUT_MS` | `10000` | Time from the challenge to `auth` |
| `QUOTA_FRAMES_PER_DAY` | `2000000` when Hosted, else none | Client frames per Ring per UTC day |
| `PAIR_OPENS_PER_MINUTE` | `10` | Pairing slot opens per client address per minute, else HTTP 429 |
| `PAIR_MAX_SLOTS` | `1000` | Pairing slots outstanding at once, else HTTP 503 for a new slot |
| `PAIR_MAX_SLOTS_PER_PREFIX` | `20` | Pairing slots outstanding at once per client address prefix (an IPv4 /24, an IPv6 /64), else HTTP 503 for a new slot |
| `PAIR_TTL_MS` | `600000` | A pairing slot's lifetime after its first open (at most `600000`; lower it only for tests) |
| `CLIENT_IP_HEADER` | none | Off Cloudflare: the header a trusted reverse proxy puts the client's address in (see Docker above). On Cloudflare `CF-Connecting-IP` comes first |
| `PUSH_GATEWAY_URL` | none | The Push Gateway the Relay forwards Daemons' pushes to (`https://…`, a path is kept; plain `http://` only to a loopback address, which only the test config's workerd reaches). Set: the Relay lists the `push` cap. Unset: no `push` cap, and a `push` is refused with `push_failed` / `unavailable` |
| `FOREGROUND_LEASE_MS` | `75000` | How long a Mobile counts as foreground after its last frame or ping (at most `75000`; lower it only for tests) |

## Hosted mode

Setting `GATEWAY_PUBLIC_KEYS` is the one switch that makes a Relay Hosted (RELAY.md section 12): it then verifies every `entitlement.put` with the Push Gateway's keys, routes envelopes for a Ring only while the Ring holds a valid `hosted` token (other sessions are limited), keeps the better of two valid tokens, and applies the daily quota of 2,000,000 client frames per Ring (section 14).

Without keys a Relay verifies no pass and serves every Ring. An operator who sells or limits access therefore also sets `HOSTED` to `1`, so that a deployment that lost its keys stops instead of opening to everyone.

Self-hosters set none of this. A Relay without `GATEWAY_PUBLIC_KEYS` never limits a Ring, stores any well-formed token unverified, and needs no subscription.

## How it maps to RELAY.md

- **Concurrency.** Each socket's messages run in order on that socket's own queue. A job does its crypto first (at most 2 signature checks at once per Ring), then re-reads the socket's attachment, checks phase, deadline, membership and the stored head again, and commits in one synchronous stretch on the synchronous KV API, so commits never interleave. New sockets, closes and the alarm (auth deadlines, sweeping, leases) run at once, whatever is queued. Frames over 1 MiB, binary frames and late frames are answered before anything is queued; admitted work is bounded per socket (64 messages, 2 MiB) and per Ring (1024, 16 MiB), of which sockets before auth may use at most half together; the socket over its budget gets `too_large` and close 4000. Closing a socket cancels its queued messages and its waits for a verification slot, and keeps a goodbye it already sent. A candidate's caps are checked from sizes before any token is parsed, and nothing after its first bad token is verified.
- **Caches** are per object: key checks and imported keys (4096 each, only strings of a key's length), and the verified versions of the committed chain (8 MiB of tokens).
- **Storage keys** are those of RELAY.md section 19, plus `stagecid:<candidateId>` (the creation time of a staged candidate, so the alarm can sweep candidates without reading their chunks). See `src/kv.ts`.
- **Signatures** are verified as `verify_strict` does: keys and `R` are decoded in BigInt (y read mod p), small orders and `S ≥ L` are refused, and only then is `crypto.subtle.verify` called.
- **Storage writes.** Cloudflare counts every row a Durable Object writes (each `put`, `delete` and `setAlarm`), and the free tier allows 100,000 a day for the whole account, after which the Relay fails for every Ring. So a Ring object writes only when durable state changes: a new Roster version (and the head), the entitlement, a staged candidate (only a device that brings versions the Relay lacks stages one), a proposal, and how a member's socket ended. It writes nothing for a socket that never authenticates (the Ring id stays in memory until a chain is committed), nothing to authenticate a known member, nothing to relay a frame, and nothing while it idles. Who is online and each socket's generation are in the sockets' attachments, which survive hibernation. `test/unit/core.test.ts` ("storage rows written") and `test/unit/membership-workerd.test.ts` (the last tests, on the production bundle with `GET /__test/writes/<ringId>`) hold this.
- **Presence records.** `presence:<signKey>` is how the member's last socket ended (`lastSeen`, `lastReason`). It is written when a key first connects, and at each goodbye or drop; a drop that follows a stored drop within 10 minutes is kept in memory only, so a device in a reconnect loop writes one row per 10 minutes and after a wake shows the older `lastSeen`. A member that was online when the Relay restarted has no socket afterwards and shows its stored record: that of its previous socket's end (older, and with that end's reason), since connecting stores nothing.
- **Quota counter.** An authenticated socket's counted frames are in its attachment; `quota:<day>` holds the frames of sockets that have closed (`base`, written when 64 or more are unsaved) and the whole count as of its last write (`total`, written again every 4096 frames). A wake loses fewer than 64 frames, a restart that takes the sockets with it fewer than 4096 more.
- **Timer and alarm.** A deadline of a socket before auth (and a staged candidate's expiry) is a timer in memory: it is at most seconds away, a pending timer keeps the object in memory, and it costs no row. Foreground leases and proposals use the storage alarm, which is set only when none is due earlier. A foreground Mobile therefore costs one row per lease renewal (every 25 to 50 s while its app is in the foreground).
- **Pairing pipe.** One `PairSlot` object per slot. Its state is one generation of `firstOpen`, `used` (met or burnt) and `ended` (when the tombstone runs from), stored with the slot name, the generation id and the address prefix. Admission counts every socket the object still holds, sockets it is closing included, so it holds at most two (it answers a refused open on a socket it does not keep), and a place frees only when that socket's close event arrives. A used slot answers `pair_busy` before its lifetime is looked at. Each socket's attachment records its id, generation, counterpart and message count, so messages and the 1000 close go only to the recorded counterpart, and counts survive hibernation. The alarm closes the sockets at expiry (`pair_expired`, 4008) and forgets the state when its tombstone ends: 60 s after expiry for an unused slot, 60 s after the meeting, the refusal or the last socket's close event (whichever is later) for a used one, and at the latest 600 s + 120 s after the first open. An open that finds state past that (a late alarm) expires that generation's sockets first. Exact pings are auto-answered.
- **Pairing limits.** Before the upgrade the Worker asks two `PairLimits` objects over RPC: the one of the client's address bucket (`idFromName("pair-rate:" + bucket)`: a one-minute sliding window of admitted opens, refused opens not counted), then the Relay's one slot ledger (`idFromName("pair-slots")`). The client address is, in this order: `CF-Connecting-IP` when the request came through Cloudflare's edge (`request.cf.colo`), else the last entry of `CLIENT_IP_HEADER` when it is set (and nothing else then), else none (a Worker gets no peer address). An IPv4-mapped IPv6 address counts as its IPv4 address. The rate limit counts an IPv4 address alone and an IPv6 address by its /64; the slot caps count by prefix, an IPv4 /24 or an IPv6 /64. Requests without a usable address share one bucket and one prefix. The ledger holds one entry per slot, naming a generation and the prefix of the open that created the slot. An open of a slot without an entry is new: it takes a provisional reservation with a new generation (lapsing after 30 s) if fewer than `PAIR_MAX_SLOTS` slots are outstanding and fewer than `PAIR_MAX_SLOTS_PER_PREFIX` from its prefix, else 503. An open of a slot with an entry (outstanding or a tombstone) is not capped, and the Worker passes the slot's object the entry's generation and prefix (that of the open that created the slot), and whether the reservation is the open's own. An open with a shared reservation that finds no live state in the object (its tombstone ended, perhaps with the alarm late, while the entry lived on) is of a new slot after all: the object first forgets the old state and awaits its release, then takes a cap-checked reservation with a new generation from the ledger (`renew`), or answers 503. The slot's object commits its terms whenever they change: after every open it decided, at a meeting (before either peer hears `pair.peer` and the opener sees the upgrade; nothing is forwarded until then), at a burn (before the refused socket hears its error), at expiry and when the last socket of a used slot leaves. A commit that would move an outstanding slot to another prefix is cap-checked there; without room it stays counted where it was. The terms are durations, so the objects' clocks need not agree: how long the slot stays outstanding (until expiry; 0 once used, burnt or expired) and how long the entry is kept (until the tombstone ends, plus 5 s). The opener cancels its own provisional reservation when its open never reached the object or the upgrade failed; the object releases its generation when it forgets the state. Releases and cancels for another generation change nothing. Both objects keep their state in storage and sweep it with an alarm; the ledger also mirrors its entries in memory.
- **Foreground** (section 17). A Mobile's `state` lives in its socket's attachment (`fg`: the `foregroundUntil` last announced, `act`: its last message), so it ends with the socket (goodbye, close, replacement, removal) and survives hibernation. The lease runs from the later of the socket's last message (when it reached the Relay, not when its turn in the socket's queue came) and `getWebSocketAutoResponseTimestamp` (pings never wake the object). Only a member whose head role is `mobile` is foreground: a new head that changes its role clears the flag at once, with a presence broadcast. The alarm looks at each lease at its renewal point (25 s before it runs out; a third of a shorter test lease): it announces a later `foregroundUntil` if the socket was active since, and otherwise looks again every 5 s and clears the flag, with a presence broadcast, once the lease has run out.
- **Push** (section 18). The checks run in the order of section 18 on the socket's queue; the foreground check reads the leases live, so a half-open Mobile holds pushes back until its lease runs out even if the alarm has not cleared it yet. The forward (`fetch` of `{PUSH_GATEWAY_URL}/v1/push` with exactly `{blob, sealedPayload, collapseId}` and a 15 s `AbortSignal.timeout`) runs off the queue, so the Daemon's other frames do not wait for the gateway; at most 8 run per Ring (an in-flight `fetch` keeps the object from hibernating). The answer goes to the sending socket only if it is still that open socket. Only a 200 is `ok`; redirects are not followed (`redirect: "manual"`), and any 3xx is `gateway`. On workerd the global `fetch` reaches public addresses only (`workerd/config.capnp`); the test config also allows loopback, for the contract runner's fake gateway.
- **Entitlement slot** (section 12). The put token's signature is checked first, off the commit path. The Hosted Relay's compare-and-replace then runs in one synchronous stretch with one clock reading (`decidePut` in `src/entitlement.ts`): a put token that has expired by then is refused (`expired`), a stored token that still verifies stays unless the put one is better (Hosted over Push, then the later `expiresAt`; such a put is answered `ok` and nothing is broadcast), and otherwise the put token is stored and broadcast. Two puts that arrive together are therefore decided one after the other, and the better one stays. The stored claims (`kid`, `tier`, `expiresAt`) are cached with the token, so neither the per-envelope check nor the comparison verifies a signature again.
- **Restarts.** When an object wakes, it rebuilds its socket index from `getWebSockets()` and the attachments.

## Tests

```sh
npm ci
npm run typecheck
npm run build           # bundle locally for the workerd unit tests
npm run test:unit       # vitest: the protocol vectors, the rules, the core with fake sockets
npm run test:contract   # builds dist/, then cargo test in contract/ (spawns workerd)
npm run test:docker     # docker/smoke.sh: image, the contract suite against the container, restart, persistence
npm run check:deploy    # optional: self-hosted template only
```

The contract runner starts several workerd processes, each with its own environment and storage directory: a plain Relay (with the pairing rate limit raised, as every client of the suite has the same address), a Hosted one, one with a small quota, one with `RELAY_ORIGIN`, one with a 2 s pairing slot lifetime, one with a pairing rate limit of 20, one with `CLIENT_IP_HEADER` and a limit of 2, one with `CLIENT_IP_HEADER` and the default slot caps, three with the default slot caps and no address header, one with a slot cap of 3, and one it restarts. The instances whose clients share one address prefix raise `PAIR_MAX_SLOTS_PER_PREFIX` too. It also starts, on the test config (its `fetch` reaches loopback), one forwarding pushes to a `FakeGateway` (`ottiri-protocol`'s fake Push Gateway, which the runner starts and names in `PUSH_GATEWAY_URL`) and two with a 3 s foreground lease (also forwarding to it; one is for a forced hibernation), and two more with the test config, for forced hibernation. It runs every `SCENARIOS`, membership and proposal scenario, every `HOSTED_SCENARIOS`, `QUOTA_SCENARIOS`, `PAIR_TTL_SCENARIOS`, `PAIR_RATE_SCENARIOS`, `PUSH_UNAVAILABLE_SCENARIOS` (on the plain Relay) and `FOREGROUND_LEASE_SCENARIOS` entry, every `PUSH_SCENARIOS` entry one at a time (they script the one fake gateway), every `PAIR_CAP_SCENARIOS` entry twice (all on the `CLIENT_IP_HEADER` instance, and each on its own instance without one, as `…::without_address_header`), then the Worker-only tests (`worker::…`): HTTP routes, auto-answered pings, hibernation (of a Ring and of a pairing slot), restarts, the configured origin, the pairing rate limit's address buckets, the per-Relay slot cap, a silent Mobile's lease holding pushes back, the limit of 8 pushes in flight, a lease renewed by auto-answered pings across a hibernation, and the local protocol vectors. libtest-mimic takes one filter: `cargo test --manifest-path contract/Cargo.toml -- presence_online`. With `RELAY_TARGET_URL` set, nothing is spawned: every `SCENARIOS` and `PUSH_UNAVAILABLE_SCENARIOS` entry runs against that Relay (the Docker container), the others print a `skipped: needs …` line, and the ignored `smoke_seed` and `smoke_persisted` trials check persistence across a restart.

## Updating protocol vectors

When the local protocol changes, run `npm run vectors:sync` to copy its `testdata/ring/` into `test/vectors/ring/`. Review the changes to RELAY.md, update the Worker as needed, and run `../scripts/ci-local.sh --only relay`. Include any changes to `contract/Cargo.lock` and `test/vectors/` with the protocol update.

`worker::vectors_match_local_protocol` detects stale copies, and `worker::scenario_counts` detects changes to the protocol's scenario counts.

### Membership and proposals

The rules are in `ottiri-protocol`'s `ring/membership.rs`, and the Worker ports them. The scenarios are in `ring/relay/membership_contract.rs` and `ring/relay/proposal_contract.rs` and run against workerd only: the in-process test Relay of `ottiri-protocol` answers leaving and proposal frames with `unsupported`. The tests move the clock through `workerd/test-entry.js`, which the production bundle does not contain.
