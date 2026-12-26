# Push Gateway

The Push Gateway wakes a Mobile through APNs or FCM for a paid Subscription or a Grant, and issues the Hosted Relay's routing pass ([ADR-0010](../../docs/adr/0010-paid-push-gateway.md), [ADR-0010](../../docs/adr/0010-paid-push-gateway.md)). It also hands out access without a purchase, by access codes: [ACCESS.md](ACCESS.md). It keeps no accounts. Per purchase it keeps the keys of the phones registered on it, and per Ring the newest Roster head it has verified. It carries only sealed payloads that it cannot read.

The core (`core/`) uses only web-standard APIs: fetch, WebCrypto, Request/Response, TextEncoder and URL. It imports the Relay's Roster modules from `../relay/src/` (chain rules, token parser, strict JSON, Ed25519). Two adapters ship with it:

| Adapter | Entry | Storage |
|---|---|---|
| Cloudflare Workers | `adapters/workers/index.ts`, `wrangler.local.jsonc` | Four Durable Object classes: `GatewayState`, one instance per record; `RingPin`, one per Ring id, which verifies a Roster chain and holds the Ring's pin; `AckQueue`, one object for the owed Play acknowledgements and their retry alarm; `AccessBook`, one object (SQLite) for the grant book (binding `ACCESS`) |
| Deno Deploy | `adapters/deno/main.ts` | Deno KV, compare-and-set; owed Play acknowledgements are retried by a KV queue message per record and a `Deno.cron` backstop every minute |

Both adapters pass the same black-box HTTP suite (`test/http/`), with APNs, FCM, the App Store and Google Play faked. The Roster chains, keys and signatures in the tests are real (`test/ring.ts`).

## Commands

```sh
npm ci
npm run typecheck      # tsc (core + tests), tsc (Workers adapter), deno check (Deno adapter)
npm test               # unit, then the HTTP suite on memory, workers (local workerd) and deno, then deno test
npm run test:unit | test:memory | test:workers | test:deno
npm run dev:workers    # local workerd; put test credentials in adapters/workers/.dev.vars
npm run dev:deno
npm run keys           # fresh ENTITLEMENT_SIGNING_JWK, PUSH_BLOB_KEYS, PUSH_BLOB_ACTIVE_KID and the public key
npm run owner-code     # a fresh owner code for the owner, and its OWNER_CODE_HASH
npm run test:relay     # an access code against the real Relay bundle in local workerd (needs npm ci in ../relay)
npm run dev:access -- --port 47831 --owner-code-hash <hash>   # the push Worker for tests of /v2/access (see below)
npm run dev:fake -- --port 47830   # a gateway with every store faked, for the emulator (see below)
```

`npm run keys` (`scripts/generate-keys.ts`) prints the values only; it writes nothing. The public key it prints (`GATEWAY_PUBLIC_KEY`, the `x` that `/v1/keys` lists) goes into the Hosted Relay's `GATEWAY_PUBLIC_KEYS`.

`npm run dev:fake` (`scripts/dev-fake-gateway.ts`) runs the memory test target on a fixed port and the real clock, with APNs, FCM, the App Store and Play faked, and prints `GATEWAY_URL` and `GATEWAY_KEY`. A Play purchase token `fake-<push|hosted>-<minutes>-<rand>`, which the app's fake billing returns, becomes an active, auto-renewing, unacknowledged subscription of that tier that expires `<minutes>` after the gateway first sees it. Any other token is unknown to it. It is for development only: its keys are new on every run.

`npm run dev:access` (`scripts/dev-access.ts`) runs the regular Worker entry in local workerd, on loopback and the real clock, for tests of the native app. Its keys are new on every run, it has no store and no push provider, and its storage is gone when it stops. It does not read `.dev.vars`. With `npm run --silent` its output is only:

```
GATEWAY_URL=http://127.0.0.1:47831
GATEWAY_PUBLIC_KEYS=<the value for a local Relay's GATEWAY_PUBLIC_KEYS>
ready
```

Without `--owner-code-hash` it makes an owner code and prints it as `OWNER_CODE=` before `ready`. A port in use ends it with an error. SIGTERM stops it. Send the signal to the `node` process: `npm` may not pass it on. A test that starts it can run `node --experimental-strip-types scripts/dev-access.ts --port …` in `services/push` directly.

`deno` comes from the npm `deno` package (glibc Linux, macOS, Windows). `wrangler` runs workerd locally, so tests need no Cloudflare or Deno account.

## HTTP API

All bodies are JSON. A refusal is `{"error": {"code", "message", "resetAt"?, "pinned"?}}`. `resetAt` is Unix seconds. `429 rate_limited` has a `Retry-After` header.

The rules are those of ADR-0010: push belongs to the purchase, Hosted time belongs to the Ring, and a phone proves itself with its own key and the Ring's Roster.

### `POST /v2/register`

```
body    = { "request": "<b64u of the UTF-8 JSON below>", "signKey": "<the phone's member key>", "sig": "<b64u Ed25519>", "rosters": ["oro…", …] }
request = { "v": 2, "ringId", "platform": "ios" | "android", "deviceToken"?, "apnsEnv"?, "at": <Unix s>,
            "proof": {"type":"appstore","signedTransaction"} | {"type":"play","purchaseToken"} | {"type":"grant"} | {"type":"hosted","token":"oet1…"} }
sig     = Ed25519(signKey, ASCII("ottiri-gateway-register-v2\n") || ASCII(body.request))
```

- The signature covers `body.request`, the base64url string exactly as sent. No side needs canonical JSON. The constant and the message builder are in `core/request.ts`. Fixed vectors (key seed, request, message, signature) are in `test/vectors/gateway-register-v2.json`; the Rust builder in `ottiri-protocol` must pass the same file.
- `rosters` is the Ring's whole chain, version 1 first, as exact tokens.
- Parsing is strict on both levels: canonical unpadded base64url, no duplicate field, no unknown field, safe integers. The body holds strings and one list of strings, and no backslash escapes (no field needs one). Its shape is checked on the bytes before anything is parsed, so a large body of small values costs nothing. Limits: body 4 MiB (the chain only grows; the Relay accepts up to 16 MiB), `request` 32 KiB, a proof 16 KiB, `deviceToken` 4096 characters, 4096 Roster tokens.
- `deviceToken` is optional. Without it there is no push blob, and no phone entry changes. `apnsEnv` (`production` or `development`, iOS only, default `production`) needs a `deviceToken`.

The gateway checks in this order, cheapest first. On Workers the requests of one client address are counted before all of this ("Requests per address").

1. `at` is within 5 minutes of the gateway's clock, either way (`401 request_expired`). It is checked again before anything is issued.
2. The signature is `signKey`'s (`401 signature_invalid`).
3. The entitlement that needs no chain. A request without entitlement ends here, before any chain work. It writes nothing, with one exception: for a purchase the gateway already holds, the status the store just reported is stored, so that status ordering holds whatever the stored state is (a refund read now must beat a slower request that read "active" earlier).
   - `grant`: first, what the chain says about itself: its first token names `ringId` and is signed by the key the id is made of, and its last token lists `signKey` as a phone. If not, it is refused as in step 4, and nothing about the Ring is read or told. Then `GRANTS` lists this `signKey` or this `ringId`, or the grant book has a grant of this Ring, and that grant has not ended. Otherwise `402 subscription_inactive`.
   - `appstore`: `platform` must be `ios`; `play`: `platform` must be `android` (`403 platform_mismatch`). Then the store verifies the proof and reports the status (see "Store proofs").
   - `hosted`: the routing pass is the gateway's, for this Ring, and its entitlement still credits this Ring (see "Routing pass renewal").
4. Membership (see "Pin"). The chain must be valid, derive `ringId`, and list `signKey` as a member with role `mobile` in its newest version.
5. The entitlement record is updated in one atomic step.
6. The issuance boundary. The gateway reads the pin and the issuing records again, reads the clock after those reads, and builds the whole answer from what is stored then: entitlement, tier, every expiry, the Hosted credit for this Ring, the phone's entry. A refund, a downgrade, a shorter entitlement, a newer destination or a removal committed while the request was in flight wins. This holds for a `hosted` proof too. Nothing is signed before these reads.

The response:

```json
{
  "ref": "ios:…" | "play:…" | "grant:ring:…" | "grant:phone:…",
  "tier": "push" | "hosted",
  "entitledUntil": <s>,
  "pushBlob": "opb1.…",
  "pushBlobExpiresAt": <s>,
  "hosted": { "ringId": "…", "token": "oet1.…", "expiresAt": <s> } | null,
  "subscription": { "expiresAt": <s>, "autoRenew": true | false }
}
```

- `ref`, `tier`, `entitledUntil`: this phone's own entitlement. `entitledUntil` is the store's end of the entitled period (billing grace included) or the grant's end. It is not capped. For a Ring grant for life the answer also has `"lifetime": true`, and `entitledUntil` is 10 years from now.
- `pushBlob`, `pushBlobExpiresAt`: only when the request has a `deviceToken`. The blob ends at `min(entitledUntil, now + 30 d)`.
- `hosted`: the Ring's routing pass, when this `ref` credits this Ring (see "Hosted credit"); otherwise `null`. The pass ends at `min(entitledUntil, now + 7 d)`. A Hosted purchase whose period is credited to another Ring has `tier: "hosted"` and `hosted: null`.
- `subscription`: store proofs only. `expiresAt` is the same end as `entitledUntil`; `autoRenew` is whether the store will renew (`autoRenewStatus` of the App Store renewal info; `autoRenewingPlan.autoRenewEnabled` of the entitling Play line item). Both come from the one stored status that won the version rule, never from a mix of two reads.
- The three dates are different things. Show a renewal date only from `subscription`.

A `hosted` proof answers `{"hosted": {...}}` and nothing else.

#### Store proofs

- The proof gives the `ref`: `ios:<originalTransactionId>`, or `play:<root hash>` of the purchase-token lineage. The entitlement comes from the store's own server status, never from the proof alone: the App Store Server API ("Get All Subscription Statuses") or Play `subscriptionsv2.get`.
- A purchase covers the buyer's phones on that store, in whichever Ring each one is. There is no binding to a Ring and no cooldown.
- **Fuse.** A store record holds at most 10 phone keys. One more evicts the least recently registered (by `at`). A key that is itself the oldest gets no place (`409 registration_superseded`). This bounds a copied receipt. It is not a device limit and no client shows it.
- **Play test purchases.** A subscription that carries `testPurchase` is not entitled, at registration and at every reconcile. `APPSTORE_ENVIRONMENTS` stays `Production`. Trials and offer codes count. Testers get a grant.
- **Freshness.** Every status has a version: the time the gateway read it, or the `signedDate` of the App Store notification it came from. A record never takes an older status than the one it holds. If the winning status is not entitled, nothing is written and the request gets `402`. A refund notification that lands while a registration is in flight wins.
- **Newest Play token.** The record keeps the newest known token of the lineage and the predecessor links learned from `linkedPurchaseToken`. A proof whose token is a known predecessor writes neither its status nor its token; the gateway reconciles the stored newest token instead. With no link between two tokens, a strictly later `startTime` (nanoseconds) is newer. Ties and missing times are not.
- **Play acknowledgement.** When Play reports a verified, entitling purchase as `ACKNOWLEDGEMENT_STATE_PENDING`, the gateway acknowledges it, so that Play does not refund it after 3 days. A registration with a `play` proof tries the presented token at once; a routing-pass renewal tries the stored newest token; a push's reconcile only records it. A registration answers `200` only when the acknowledgement succeeded or its record is stored; otherwise `503 storage_busy`. Each owed token has its own record (`core/ack.ts`), attempts are serialized by a 60 s lease, and failures are retried with backoff (1 min doubling to 6 h, for 70 h) by the adapters' schedulers: the `AckQueue` alarm on Workers, a KV queue message and `Deno.cron` on Deno.

#### Phone entries

Each record keeps `signKey → { tokenHash, at }`: one current destination per key. `tokenHash` is SHA-256 over the platform, the APNs environment and the device token; the token itself is only in the blob.

- A registration changes the entry only when its `at` is newer than the stored one. A replayed or reordered request changes nothing and gets `409 registration_superseded`. The same second with another token is also refused. The exact newest request again is answered again.
- **Ordering is authoritative.** Every accepted registration stores its `at`, also when the destination is the same as before, and every accepted store status stores its version. So a request or a status older than one the gateway has accepted never wins later, and a phone that keeps registering stays recent for the fuse. The only requests that write nothing are those that leave nothing to order: the exact request again, and a grant registration without a `deviceToken`.
- A blob pushes only while its `tokenHash` is the phone's current one. A new destination stops the old blob at once (`403 phone_not_registered`).

#### Hosted credit

A paid period is named by its end as the store reports it, without billing grace.

- The first proven registration that sees a period not yet credited credits it to its Ring. The stores renew a little before the old period ends, so this is "the Ring whose phone asks first once the period exists".
- Nothing is re-assigned. A phone that moves to another Ring keeps push at once and brings Hosted time with the next period.
- Billing grace extends the credited Ring's access and credits nothing new.
- A refund stops issuance. The credit history stays, so the same period cannot be credited again. A later period can.
- A record keeps 8 periods. Only an ended period leaves the history.
- Only a Hosted status credits. A Push purchase has `hosted: null`.
- Play: the lineage is one record, so a replacement token carries the credits, the phones and the quota.

#### Routing pass renewal (`proof.type: "hosted"`)

The Hosted Relay accepts a pass for at most 7 days. Any phone of the Ring renews it, with no purchase of its own:

- The phone presents the Ring's current pass, or one that expired less than 30 days ago (`EXPIRED_REFRESH_WINDOW_MS`, not configurable). Membership is proven as in every request.
- The gateway reconciles the entitlement the pass names. It issues a new pass only for the Ring that entitlement credits (`403 ring_not_credited` otherwise, `402` when the entitlement has ended or is no longer Hosted).
- A period that starts while only renewals arrive is credited to that same Ring.
- It never returns a push blob, never writes a phone entry, and never credits another Ring. A `deviceToken` in such a request is ignored.

### Grants

`GRANTS = { "rings": { "<ringId>": { "tier", "expiresAt" } }, "phones": { "<signKey>": { "tier", "expiresAt" } } }` (`expiresAt` in Unix seconds). There is no secret in it: the signature and the chain are the proof.

- **Ring grant** (`grant:ring:<ringId>`): every phone that proves membership of that Ring. Tier `hosted` gives that Ring Hosted time until the grant ends. It is for Rings that the operator knows.
- **Phone grant** (`grant:phone:<signKey>`): one phone, by its key, in whichever Ring it is. Tier `hosted` credits the Ring the phone is first used in, until the grant ends. Another Ring needs another grant.
- A phone with both gets the better active one as its own entitlement: hosted over push, then the later end. An ended grant never hides an active one. A Hosted phone grant is not spent on a Ring that has its own Hosted Ring grant.
- The gateway reads `GRANTS` on every registration and on every push. Removing a grant stops registration, push and renewal with the deployment that removes it. A pass already on a Relay lasts until its own expiry, at most 7 days.
- A Ring grant's record keeps only phones of the pinned Roster, and a push under a Ring grant needs the phone's key in the pin's `mobiles` (`403 not_a_member`). The record is pruned in the order of the pins, by the pin's generation (`seq`, one more with every write of the Ring's pin): a snapshot prunes, and becomes the record's pin, only if it is a later pin than the one the record was last pruned with, or the very same pin. A delayed registration that was verified against an earlier pin never removes a phone enrolled since. This also holds across an operator recovery that replaces a wrong branch at the same version: version and hash say only that two pins differ, the generation says which is later, so a request verified on the wrong branch before the repair can never prune or become the record's pin. Its own phone entry may still be written; it cannot push, because the current pin does not list it.
- A config error never repeats a value: Ring ids and keys stay out of logs.
- The app's "Copy support ID" gives `<ringId>.<signKey>`.

**The grant book.** The owner's access codes ([ACCESS.md](ACCESS.md)) give a Ring a Hosted Ring grant without a deployment. It has the same ref (`grant:ring:<ringId>`) and the same rules as one in `GRANTS`. With both, the better active one counts: hosted over push, then the later end. The gateway reads the book on every registration, renewal and push, and again at the issuance and the send boundary, so a revoked grant stops them at once. When the book cannot be read, a grant in `GRANTS` counts alone, and a request that has none gets `503 storage_busy`, not a refusal.

### `POST /v2/access`

For Desktops: a pass for a Ring without a phone, entering an access code, and the owner's list of grants. The contract is in [ACCESS.md](ACCESS.md). The body, the window, the signature check and the Roster chain are those of `/v2/register`, with another context (`ottiri-access-v1\n`) and the role `desktop`. The shared vectors are in `test/vectors/ottiri-access-v1.json`.

### Pin

Per Ring the gateway keeps `{ version, hash, mobiles, desktops }` of the newest Roster head it has verified. It keeps no Roster and no device name.

- The chain rules and the token parser are the Relay's (`relay/src/{chain,roster,membership,keys,ed25519,…}.ts`), imported by relative path. Nothing is copied.
- **No pin yet.** Every signature of the chain is verified, and every rule from the genesis on. The genesis derives the Ring id from the founder's key, so an outsider cannot pin anything for a Ring.
- **With a pin.** The chain must contain the pinned hash at the pinned version. A shorter chain is `409 roster_stale`. Another hash at that version is `409 roster_conflict`. Both carry `pinned: { version, hash }`, and only a chain whose first token derives the Ring id and whose last token lists `signKey` gets this far. The tokens are not verified at that point: somebody who has the Ring's first token, a former member for example, can still learn the pinned version and hash. The longest chain never wins.
- **Checked checkpoint.** The versions up to the pin are accepted without verifying their signatures again, but only after every `prev` hash link from the genesis to the pinned hash is checked on the exact tokens (`parseCheckedPrefix` in `relay/src/roster.ts`). A substituted version below the pin is refused. Versions after the pin are verified in full.
- The pin's version never goes down. The pin moves forward, by a phone's or a Desktop's request, by compare-and-set in the Ring's own atomic section: a `RingPin` Durable Object per Ring id on Workers, a Deno KV versionstamp on Deno. A lost race is verified again against the winner. An unchanged pin is not written.
- **Removal.** A removed phone lasts until a current phone next registers or a current Desktop next uses `/v2/access`. The same holds for a removed Desktop. From then on it is refused for registration (`roster_stale` with its old chain, `not_a_member` with the current one), and its blob under a Ring grant stops. A blob under the phone's own purchase or phone grant keeps working: push belongs to the purchase.

**Known limit.** The gateway follows the first valid branch it sees. A member who was removed can, before the gateway has seen the removal, sign a fork from the version before its removal and register a phone with it. The gateway pins that fork. The real Ring then gets `roster_conflict` until the operator repairs the pin. A removed signer cannot extend the chain past a removal the gateway has pinned.

**Operator recovery.** The gateway stores only the pin's version and hash. Below the pin it cannot tell the real branch from a fork, so only an anchor **at or above the pin's version** does anything:

1. The real Ring first reaches at least the wrong pin's version. `roster_conflict` and `roster_stale` carry it in `pinned.version`; any Roster change adds one version.
2. The Ring's owner gives the Ring id and the version and hash of a Roster version on the real branch at or above that version (the current head is the simple choice). The hash is `b64u(SHA-256(ASCII(token)))`. Check out of band that the request comes from the Ring's owner: the gateway cannot tell which branch is the real one.
3. Set `ROSTER_ANCHORS` and deploy:

   ```json
   { "<ringId>": { "version": <n>, "hash": "<b64u SHA-256 of that version's exact token>" } }
   ```

4. From then on every chain must contain the anchored version (`roster_conflict` without it, `roster_stale` when the chain is shorter). A chain that contains it and has another hash than the pin at the pin's version replaces the pin: it is verified in full from the genesis, and the pin moves to its head. A chain that contains both the anchor and the pin just moves the pin forward.
5. The removed member cannot use the anchor: its fork does not contain the anchored version, and it cannot sign a successor of the real branch after its removal.
6. Until a phone of the real Ring registers, pushes under that Ring's grant are refused.
7. The pin's version never goes down, also in a recovery.

**An older anchor does nothing.** An anchor below the pin's version never replaces or weakens a pin, whatever chain is submitted: the pin's own rules apply unchanged. Once the pin has moved past the anchor, the anchor is inert and can stay or go.

Never delete a pin by hand: without a pin the Ring is open to its whole history again.

### `POST /v1/push`

`{"blob": "opb1.…", "sealedPayload": "<base64url, ≤ 3072 chars>", "collapseId"?: "<1–64 bytes>"}` → `200 {"delivered": true}`

The gateway takes these steps in order:

1. It opens the blob and checks `expiresAt`.
2. It reads the record of the blob's `ref`. The phone's entry must still have the blob's `tokenHash` (`403 phone_not_registered`).
3. Entitlement. A grant ref: the grant must be in `GRANTS` or, for a Ring, in the grant book, and not ended (`402`); for a Ring grant the phone's key must be in the Ring's pin (`403 not_a_member`). A store ref: the purchase's platform must be the blob's, and a fresh status (under 24 h old) must be entitled (`402`).
4. It counts one attempt and holds one delivery in the counters of that `ref` for that UTC day (1000 deliveries, 3000 attempts by default). The attempt is charged before any external call. The quota is per ref, not per Ring: the phones of one purchase share it.
5. If a store status is 24 h old or more, the request tries to take a 30-second reconcile lease for the purchase. The lease has an owner token and is released only by its owner. After acquiring it, the holder reads the record again and skips the store call if another request has refreshed it. Store calls have a 10 s deadline. A request that cannot get the lease and still sees a stale status does not send: `503 reconcile_pending`, the delivery is refunded and the attempt stays charged.
6. The send boundary. It reads the record and, for a Ring grant, the pin again, reads the clock after those reads, and repeats steps 1 to 3 in full with that reading. If the blob expired, the phone was replaced, evicted or removed, or the entitlement ended meanwhile, also while these last reads ran, it refunds the delivery and refuses. The attempt stays charged.
7. It sends to APNs (`apns-collapse-id`) or FCM (`android.collapse_key`). A provider 2xx settles the delivery. Any other result, a network failure or an exception refunds it, exactly once per attempt id.

APNs gets `{"aps": {"alert": {"title": "Ottiri", "body": "Agent update"}, "mutable-content": 1}, "p": sealedPayload}`. The Mobile's Notification Service Extension opens `p` and replaces the alert text. FCM gets the data message `{"p": sealedPayload}` with priority `HIGH`. iOS devices always use APNs directly.

### `POST /v1/notify/appstore`

App Store Server Notifications v2 (`{"signedPayload": "<JWS>"}`). The gateway checks the signature with the same chain checks as a proof. Processing a `notificationUUID` takes a short claim (60 s, with an owner token, recoverable once it expires). Completion is a separate marker, written into the record in the same atomic write as the status update and kept for 30 days. Only a completed UUID is acknowledged as a duplicate (`200 {"ok": true, "duplicate": true}`). A UUID under an unexpired processing claim gets `409 notification_in_progress`, so Apple retries it. If applying fails, nothing is marked. The notification's `signedDate` is the version of the status it writes, so an older event never replaces a newer status. The gateway applies a notification directly only when its transaction's `expiresDate` is the current period's or later; otherwise it reconciles. A notification never changes phones or credits.

| Notification | Effect on the record's status |
|---|---|
| `REFUND`, `REVOKE` (current period) | Marked revoked immediately |
| `EXPIRED`, `GRACE_PERIOD_EXPIRED`, `DID_FAIL_TO_RENEW` without the `GRACE_PERIOD` subtype (current period) | Marked expired at `signedDate` |
| Every other type (`DID_RENEW` and grace included), and any notification for an earlier period | Reconciled with the App Store Server API |

A notification for an unknown purchase returns `200` and is ignored. A signature that fails returns `401`. Apple retries any non-2xx response.

### `GET /v1/keys`, `GET /healthz`

`/v1/keys` returns `{"keys": [{"kid", "alg": "Ed25519", "x": "<b64u raw public key>"}]}`: the key that signs routing passes, then any previous keys. `/healthz` returns `200 ok`.

### Error codes

| HTTP | code | When |
|---|---|---|
| 400 | `bad_request` | The body or the signed request is malformed: not strict JSON, a duplicate, unknown or missing field, non-canonical base64url, a bad key, Ring id, platform, device token or proof; on push, a bad `collapseId` or `sealedPayload` |
| 408 | `request_timeout` | The request body did not arrive within `BODY_TIMEOUT_MS` |
| 413 | `payload_too_large` | The body is larger than 4 MiB on `/v2/register` and `/v2/access` or 64 KiB elsewhere, or `sealedPayload` is longer than 3072 characters. The body is read as a stream with a byte count and cancelled past the limit, with or without Content-Length |
| 401 | `request_expired` | `at` is more than 5 minutes from the gateway's clock, at entry or when the answer would be issued |
| 401 | `signature_invalid` | `sig` is not `signKey`'s signature over the request string |
| 401 | `proof_invalid` | Bad JWS, chain, root, bundleId or environment; Play does not know the token (404/410); a routing pass with a bad signature or kid, malformed, not Hosted, or expired 30 days ago or more; a notification signature fails |
| 402 | `subscription_inactive` | The store reports the Subscription expired, revoked, refunded, on hold, a test purchase, for an unknown product, or not found; no grant lists the Ring or the phone, or the grant has ended or was revoked |
| 403 | `platform_mismatch` | An App Store proof with `platform: "android"`, or a Play proof with `platform: "ios"` |
| 400 | `roster_invalid` | The chain is refused; the message ends with the Roster detail (`bad_signature`, `gap`, `prev_mismatch`, `invalid`, …) |
| 409 | `roster_stale` | The chain ends before the version the gateway holds (`pinned`). Send the current chain |
| 409 | `roster_conflict` | The chain has another hash at the version the gateway holds, or does not contain the operator's anchor (`pinned`) |
| 403 | `ring_mismatch` | The chain belongs to another Ring than `ringId`, or the routing pass does |
| 403 | `not_a_member` | `signKey` is not a member with role `mobile` (`/v2/access`: `desktop`) of the chain's newest version; on push under a Ring grant, the key is not in the pin |
| 403 | `ring_not_credited` | A routing pass whose entitlement credits another Ring for the current period, or none |
| 409 | `registration_superseded` | A newer registration of this key is stored, or the key has no place among the purchase's 10. Register again with a current `at` |
| 409 | `lineage_unresolved` | The Play token has more than 20 unknown predecessors |
| 400 | `blob_invalid` | The blob does not open, or its kid is unknown |
| 403 | `blob_expired` | The blob is past its `expiresAt`; register again |
| 403 | `phone_not_registered` | The blob is not the phone's current registration: a newer destination, an eviction, or a removal |
| 429 | `quota_exceeded` | The ref's daily delivery cap is reached (`resetAt` = next UTC midnight) |
| 429 | `attempts_exceeded` | The ref's daily attempt budget is used up (`resetAt` = next UTC midnight) |
| 410 | `device_gone` | APNs answers 410 or `BadDeviceToken`/`Unregistered`/`DeviceTokenNotForTopic`, or FCM answers `UNREGISTERED` |
| 502 | `provider_error` | APNs, FCM, Play, the App Store Server API or OAuth failed |
| 503 | `not_configured` | The request needs a store or provider section that is not configured |
| 503 | `reconcile_pending` | Another request is refreshing this purchase's stale store status. Retry shortly; the delivery was refunded |
| 409 | `notification_in_progress` | This App Store notification is still being processed. Apple retries it |
| 429 | `rate_limited` | Too many requests from this client address in a minute (`/v2/register` and `/v2/access` together; `/v1/notify/appstore` on its own). `Retry-After` in seconds. Workers only |
| 503 | `storage_busy` | The compare-and-set retries ran out (Deno KV, or the pin); the grant book cannot be read and no entry in `GRANTS` decides; or a registration found a Play acknowledgement owed and could neither acknowledge it nor record it (register again) |
| 402, 403, 404, 409 | `no_access`, `not_owner`, `owner_changed`, `code_unknown`, `code_used`, `already_lifetime`, `grant_unknown`, `grant_conflict`, `too_many_grants` | `/v2/access` only: see [ACCESS.md](ACCESS.md) |
| 404 | `not_found` | Unknown endpoint |
| 500 | `internal` | Unexpected error (logged) |

## Wire formats

### Routing pass (the entitlement token)

```
"oet1." + b64u(payloadJSON) + "." + b64u(signature)
signature = Ed25519(sk, ASCII("ottiri-entitlement-v1\n") || ASCII(b64u(payloadJSON)))
payload   = { "v": 1, "kid", "ringId", "tier": "hosted", "purchaseRef", "issuedAt", "expiresAt" }   // Unix seconds
kid       = b64u(SHA-256(raw 32-byte public key)[0..8])
```

The token is only the Hosted Relay's routing pass: the gateway issues it with `tier: "hosted"` only, for the Ring its `purchaseRef` credits, and it registers no phone. The token is invalid from `expiresAt` on, with no grace period.

The verifier is exported for the Relay as the package export `@ottiri/push/entitlement` (`core/entitlement.ts`, no dependencies): `verifyEntitlement(token, ringId, nowMs, keys, { tier?, ignoreExpiry? })` returns `{ok: true, claims}` or `{ok: false, code}`. `ignoreExpiry` skips only the expiry check; the gateway uses it for renewals. The Relay keeps a verbatim copy in `relay/src/gateway/` (`npm run check:gateway-copy` there). Fixed test vectors are in `test/vectors/entitlement-v1.json`.

### Push blob

```
"opb1." + kid + "." + b64u(iv[12] || AES-256-GCM ciphertext || tag)
AAD       = ASCII("ottiri-push-blob-v2|" + kid)
plaintext = { "v": 2, "ref", "signKey", "tokenHash", "deviceToken", "platform", "apnsEnv"?, "expiresAt" }
```

Only the gateway can open a blob. A Play purchase token stored in a record is sealed in the same way, under the AAD context `ottiri-play-token-v1`.

### Stored state

This is the gateway's only state. It holds member keys and hashes, no Roster, no device name and no device token. The grant book holds the labels the owner writes, and the codes nobody has used yet.

| Record | Key | Value |
|---|---|---|
| Entitlement record | `ref` | `phones` (`signKey → { tokenHash, at }`), `credits` (`{ end, ringId }`, at most 8, newest last), `floor` (the newest `at` of an evicted phone), `pin` on a Ring grant (`seq, version, hash` of the pin its phones were last pruned with). Store refs also: `platform, tier, subExpiresAt, periodEnd, revoked, autoRenew, verifiedAt` (status version), `storeEnv` on iOS or `play` on Android (the hash and sealed copy of the newest token, its startTime in ns, and the predecessor links of known tokens, at most 128), `notified` (applied notification UUIDs, pruned after 30 d). A grant's status is never stored |
| Pin | `ringId` | `version, hash, mobiles` (the head's phone keys), `desktops` (its Desktop keys), `seq` (its generation: one more with every write) |
| Grant book | one for the gateway | The owner Ring's id. Per grant: `id, seq, label, length, createdAt, codeHash`, `code` only while unused, and once used `ringId, redeemedAt, startsAt, endsAt` (Unix s; `null` is for life), `revokedAt`. It is found by id, by code hash and by Ring id. Ids of deleted grants for an hour. An ended or revoked grant stays until the owner deletes it |
| Owed Play acknowledgement | b64u(SHA-256(Play token)) | `ref, sealed` (the token, sealed), `productId, firstAt, attempts, nextAt, v` (version). Deleted once acknowledged, refused for good, or 70 h old. Deno KV also indexes it by `nextAt` |
| Lineage alias | `b64u(SHA-256(Play token))` | The root hash. It is set only if absent and never changes. Written only when the registration is otherwise accepted |
| Daily counters | `ref`, UTC day | `delivered, attempts, pending attempt ids`. Deleted after 48 h (Deno KV TTL; a Durable Object alarm) |
| Claims | `assn:<notificationUUID>` (60 s), `reconcile:<ref>` (30 s), `ack:<token hash>` (60 s) | Owner token and expiry. Durable Objects delete them by alarm, Deno KV by TTL |

Play lineage: the gateway follows `linkedPurchaseToken` through Play for up to 20 hops and stops at the first known alias. If a predecessor no longer exists in Play (404/410), that predecessor becomes the root. A Play line item is entitled only while its own `expiryTime` is in the future. The highest such tier wins, with its own expiry. The entitled states are `ACTIVE`, `IN_GRACE_PERIOD` and `CANCELED` (until the expiry). In `IN_GRACE_PERIOD` the expiry is the grace end and names no period.

App Store status: 1 (active), 3 (billing retry) and 4 (billing grace) are entitled until `expiresDate`, or until `gracePeriodExpiresDate` when it is later. Only status 1 names a period (`expiresDate`). 2 (expired), 5 (revoked), a `revocationDate` or an unknown product are not entitled.

## Cost on the free plan

The Cloudflare free plan counts Durable Object rows written per day for the whole account, which the Relay shares. The checks are ordered so that a request without entitlement fails before any chain work and creates nothing. An unchanged pin is not written. An accepted registration writes its record once: a write is saved only where nothing is left to order (see "Phone entries"), because a saved write there would let an older request or status win later.

Storage writes on the Workers adapter, counted by `test/http/cost.test.ts` through the test entry (every `put`, `delete` and `setAlarm` of every object):

| Operation | Writes |
|---|---|
| First registration of a phone, Ring or phone grant | 2 (pin, record) |
| First registration, App Store proof | 2 (pin, record) |
| First registration, Play proof | 3 (pin, record, 1 lineage alias per new token) |
| A later registration with a `deviceToken` (same or new destination), pin unchanged | 1 (the record: its `at` is stored) |
| A later registration with a store proof, with or without a `deviceToken` | 1 (the record: the status version is stored) |
| A newer Roster head | 1 more (the pin) |
| The exact request again; a grant registration without a `deviceToken` | 0 |
| Routing pass renewal, store ref | 1 (the status version) |
| Routing pass renewal, grant ref | 0 |
| Refused registration (no grant, bad signature, bad or stale chain, not a member) | 0 |
| Refused registration with a store proof (or a renewal) of a purchase the gateway already holds, when the store's answer is newer than the stored status | 1 (the status it read) |
| Refused registration of a purchase the gateway has never seen | 0 |
| `/v2/access`: `pass`, `list`, a code entered again, a refusal | 0 |
| `/v2/access`: the first request of a Ring, or a newer Roster head | 1 more (the pin) |
| `/v2/access`: a code entered, `create`, `set`, `revoke`, `delete` | 2 rows each as local workerd reports them (the grant and its index); 2 more for each waiting grant that moves |
| `/v2/access`: a new owner Ring, or the owner code again in the owner Ring with a newer `at` | 1 |
| Push delivered | 2 (consume, settle); 3 for a ref's first push of a UTC day (the counter's cleanup alarm) |
| Push the provider refused | 2 (consume, refund) |
| Push refused before the quota (blob, phone entry, grant, membership, fresh inactive status) | 0 |
| A Play acknowledgement owed | Some more, once per token (its record, its lease, the queue's alarm); not counted here |

The grant book is one object. A `grant` registration reads it twice, a renewal under a Ring grant twice, a push under a Ring grant twice, and `/v2/access` two to four times: these are Durable Object requests and a few rows read, not writes. Only an owner operation reads the whole list (at most 1000 rows).

So the default quota of 1000 deliveries a day costs one ref about 2000 writes a day, and 3000 refused attempts at most 6000.

A first chain of 300 real Roster versions (a genesis, then phones enrolled with their consent and removed, every key its own: 2675 KiB of tokens, 456 signatures), measured on one desktop computer:

| Step | Time |
|---|---|
| Verify the whole chain, no pin (Node, the function the `RingPin` object runs) | about 510 ms |
| The same chain once pinned: hash links and structure only, no signature | about 290 ms |
| First registration over HTTP on local workerd, chain verified in the `RingPin` object | about 330 ms wall time |
| The same registration once pinned, on local workerd | about 240 ms wall time |
| A Ring of 2 versions, on local workerd | about 7 ms wall time |
| Strict parse of that 2.6 MiB body in the Worker (Node figure) | about 6 ms |

These are local wall times, not CPU time on Cloudflare's edge. Two things follow. The pinned path is not free for a long chain, because every token is still parsed and hashed. And the body is parsed in the Worker's own request before the `RingPin` object is called; for a chain of this size that parse alone is near the free plan's 10 ms of CPU per request. The shape check before the parse reads the same bytes once more, mostly with a native search. A chain of 300 versions is also close to the 4 MiB body limit (about 9 KiB per version here, because `retired` grows).

## Requests per address

A request to `/v2/access` or a `grant` registration can cost a read of the one `AccessBook` object, also from a stranger who signs with a Ring of its own. So the Workers adapter counts requests per client address when the optional rate limit binding `CLIENTS` is there:

```jsonc
"ratelimits": [{ "name": "CLIENTS", "namespace_id": "1001", "simple": { "limit": 60, "period": 60 } }]
```

- `namespace_id` is any number that no other rate limit of the same Cloudflare account uses. Workers with the same number share their counts.
- The address is `CF-Connecting-IP`, an IPv6 one by its /64. The check comes before the body is read.
- `/v2/register` and `/v2/access` count together, `/v1/notify/appstore` on its own.
- `/v1/push` is not counted. The Relay forwards the pushes of every Ring from a Durable Object. These can all carry one shared address, and then one busy Ring could stop everybody's pushes. A push whose blob does not open is refused before anything stored is read, and the quota per entitlement bounds the others.
- The period must match `RATE_PERIOD_S` in `core/gateway.ts`, which `Retry-After` tells the client.
- Without the binding, and on Deno, there is no limit. If the binding fails, the request goes on.

Cloudflare counts per data center and calls the result approximate. This keeps one address from filling the object; it is no protection against many addresses.

## Local Workers configuration

`npm run dev:workers` starts the regular entry with `adapters/workers/wrangler.local.jsonc`. The HTTP suite uses `wrangler.test.jsonc`, a test-only entry and throwaway keys supplied by the harness. Neither file contains credentials or is meant for a deployment. To deploy the Worker, copy `wrangler.local.jsonc`, set your name and variables, and add the secrets of the table below with `wrangler secret put`.

The Deno adapter imports the Relay's Roster modules by relative path (`../../../relay/src/`), so a Deno Deploy project needs both `services/push/` and `services/relay/`.

## Configuration

Local Workers: `adapters/workers/.dev.vars`. Deno Deploy: environment variables. A PEM value may use literal `\n` for its line breaks.

| Name | Secret | Required | Default | What |
|---|---|---|---|---|
| `ENTITLEMENT_SIGNING_JWK` | yes | yes | | Ed25519 private JWK `{"kty":"OKP","crv":"Ed25519","d","x"}`. It signs routing passes. Its public key goes into the Hosted Relay |
| `ENTITLEMENT_PREVIOUS_PUBLIC_KEYS` | no | no | `[]` | JSON array of old public keys (`x`), still accepted for renewal and listed in `/v1/keys` during a rotation |
| `PUSH_BLOB_KEYS` | yes | yes | | JSON `{kid: base64(32 bytes)}`. Keep old kids so that issued blobs keep opening |
| `PUSH_BLOB_ACTIVE_KID` | no | yes | | The kid that seals new blobs |
| `PRODUCT_TIERS` | no | yes | | JSON `{productId: "push" \| "hosted"}` for both stores |
| `GRANTS` | yes | no | none | JSON `{"rings": {"<ringId>": {"tier", "expiresAt"}}, "phones": {"<signKey>": {"tier", "expiresAt"}}}`, `expiresAt` in Unix seconds. See "Grants". A secret only so that Ring ids and keys stay out of the repository |
| `OWNER_CODE_HASH` | no | no | none | b64u SHA-256 of the canonical owner code (`npm run owner-code`). Without it no Ring can become the owner Ring; one that is stays it. See [ACCESS.md](ACCESS.md) |
| `ROSTER_ANCHORS` | yes | no | none | JSON `{"<ringId>": {"version": n, "hash": "<b64u>"}}`. The operator's repair of a pin; only an anchor at or above the pin's version does anything. See "Pin" |
| `QUOTA_PER_REF_DAY` | no | no | `1000` | Delivered pushes per ref per UTC day |
| `ATTEMPTS_PER_REF_DAY` | no | no | `3000` | Push attempts per ref per UTC day. Never refunded |
| `RECONCILE_INTERVAL_S` | no | no | `86400` | How old a store status can be before a push reconciles it. |
| `ACK_RETRY_BASE_MS` | no | no | `60000` | First retry delay of an owed Play acknowledgement; doubles per failure, at most 6 h |
| `BODY_TIMEOUT_MS` | no | no | `10000` | How long a request body may take to arrive, else `408 request_timeout` |
| `APPSTORE_BUNDLE_ID` | no | for iOS | | Switches the App Store section on |
| `APPLE_ROOT_CERTS_B64` | no | for iOS | | Comma-separated base64 DER of the pinned root: Apple Root CA - G3, SHA-256 `63343abf…3e9179` (copy in `test/vectors/apple/`) |
| `APPSTORE_ENVIRONMENTS` | no | no | `Production` | `Production` and/or `Sandbox`, comma-separated. Keep `Production`: sandbox (TestFlight) purchases are not paid |
| `APPSTORE_ISSUER_ID`, `APPSTORE_KEY_ID` | no | for iOS | | In-App Purchase key for the App Store Server API |
| `APPSTORE_PRIVATE_KEY` | yes | for iOS | | That key's `.p8` (PKCS8 PEM) |
| `APPSTORE_API_BASE_PROD`, `APPSTORE_API_BASE_SANDBOX` | no | no | Apple's | Overridden in tests |
| `APNS_KEY_ID` | no | for iOS push | | Switches APNs on |
| `APNS_TEAM_ID` | no | for iOS push | | |
| `APNS_PRIVATE_KEY` | yes | for iOS push | | APNs auth key `.p8` |
| `APNS_TOPIC` | no | no | `APPSTORE_BUNDLE_ID` | |
| `APNS_BASE_PROD`, `APNS_BASE_DEV` | no | no | Apple's | |
| `PLAY_PACKAGE_NAME` | no | for Android | | Switches Play on |
| `GOOGLE_SERVICE_ACCOUNT_JSON` | yes | for Android | | Service account with the Android Publisher API |
| `PLAY_API_BASE` | no | no | `https://androidpublisher.googleapis.com` | |
| `FCM_PROJECT_ID` | no | for Android push | | Switches FCM on |
| `FCM_SERVICE_ACCOUNT_JSON` | yes | no | `GOOGLE_SERVICE_ACCOUNT_JSON` | |
| `FCM_API_BASE` | no | no | `https://fcm.googleapis.com` | |

Point App Store Server Notifications v2 (production) at `https://<gateway>/v1/notify/appstore`.

## Limits and behavior to know

- **The first valid branch wins.** See "Pin", known limit. The repair is an operator action (`ROSTER_ANCHORS`), and the gateway cannot tell which branch is the real one.
- **A removed member lasts until a current one next asks.** The gateway learns a Roster only from registrations and from `/v2/access`. A removed Desktop of the owner Ring can manage grants until then, and it can lock the Ring out with a fork: see [ACCESS.md](ACCESS.md), "A removed computer". Until then the removed phone can register with the chain it has, and its Ring-grant blob pushes.
- **Removal does not stop a phone's own purchase.** A blob under a store ref or a phone grant keeps delivering to that phone after it left a Ring: push belongs to the purchase. Such a phone cannot read or route the Ring's traffic, and the Daemons of the Ring stop sending to a removed member.
- **A copied receipt.** Whoever holds a valid store proof can register phones in their own real Rings on it, up to the fuse of 10 at a time, sharing the ref's daily quota. The stores name no account to the gateway, so this cannot be told from the buyer's own phones.
- **A push blob is a bearer capability.** Whoever holds it can ask for pushes to the one destination sealed in it, against the ref's quota. `/v1/push` does not authenticate its caller.
- **Hosted time follows who asks first.** The gateway cannot see which phone bought a period. Time credited to a Ring stays there, also when the Ring is deleted. The operator can repair single cases with a grant.
- **First seen in billing grace.** A purchase the gateway first sees while the store reports grace gives push, and no Hosted time until the next period.
- **A pass already issued lasts up to 7 days** after a refund or a removed grant. The Relay keeps the better pass it holds and cannot be told.
- **A pin is never deleted.** Nothing in the gateway removes a pin, and the generation that orders a Ring grant's pruning starts again at 1 for a Ring without one. If an operator deletes a Ring's pin by hand, they must delete that Ring's grant record (`grant:ring:<ringId>`) with it; otherwise a registration that was in flight could prune a phone registered afterwards, until that phone registers again.
- **Removing a grant and putting it back** makes blobs issued under it work again while they are unexpired and the phone's entry is unchanged. There is no grant generation.
- **`at` has one-second resolution.** Two registrations of one key in the same second with different destinations: the second is refused and retries.
- **The store status can be up to 24 h stale on push.** A push reconciles only when the status is 24 h old or more. Every registration and every renewal reconciles. App Store notifications (`REFUND`, `REVOKE`, `EXPIRED`) take effect at once. A Play refund or revocation takes effect at the next reconcile. If the store call fails, the push fails with `502`; it never falls back to the cached status.
- **One in-flight send can complete after a change.** The record and the pin are checked again immediately before the send. A send that has already passed that check completes, so at most one push per request reaches a phone that was just replaced, evicted or removed.
- **The pin's first write per Ring cannot be undone by the Ring.** Only the operator can repair it.
- **Play Real-Time Developer Notifications are not used.** The 24 h reconcile covers them.
- **APNs and FCM work from Workers.** A Worker's `fetch` reaches `api.push.apple.com` and `api.sandbox.push.apple.com`. The tests fake APNs over HTTP/1.1, so they say nothing about transport.
- **Clock skew.** App Store notification times (Apple's `signedDate`) are compared with the gateway's own read times. A gateway clock that runs behind Apple's lets a notification win over a reconcile made shortly after it, for the length of the skew.
- **Transport errors are never echoed or logged.** Responses carry fixed messages, and unexpected errors are logged by class name only.
- **App Store billing retry (status 3) without a grace period** is not entitled past `expiresDate`.
- **No OCSP or CRL check** on the StoreKit chain. Apple's own library makes it optional. Revocation is covered by `revocationDate`, the Server API status and the short pass lifetime.
- **The clock.** A request's time is read once its body has arrived (bodies have `BODY_TIMEOUT_MS`), and again for the `at` window, the expired-pass window and the issuance time, so a slow request never stretches a window.
- **Play acknowledgement gives up after 70 h.** If Play keeps failing for 70 hours (about 16 attempts), the gateway stops, and Play refunds the purchase at 3 days unless the app acknowledged it. The Workers `AckQueue` is one object for all purchases, which is enough for acknowledgements (one per purchase).
- **The app's gateway client is tested here.** `test/http/app-client.test.ts` runs the [Mobile client](../../apps/mobile/app/src/gateway/gateway.ts) against the gateway on all three targets, with bodies signed by `test/ring.ts` (in the app the Rust core signs them). The client does not carry the `pinned` detail of `roster_stale` and `roster_conflict`.
- **Local workerd is slow in tests.** It adds about 12 ms per Durable Object call, so the default-quota test (1000 pushes) takes about 2 minutes on the workers target. Under load, wrangler's local proxy sometimes drops some of that test's 50 concurrent requests ("Network connection lost", a plain-text 500 that the gateway never sends); that test resends only such requests and checks the quota against what the fake APNs received.
