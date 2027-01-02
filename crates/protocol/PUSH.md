# Push, version 1

How a Daemon wakes a **Mobile** through the **Push Gateway** with a payload that only that
Mobile can open, and what the Mobile checks. The Relay's side (foreground and the `push`
frame) is in `RELAY.md` sections 17 and 18, the gateway's API in
`services/push/README.md`. Design: ADR-0010 and ADR-0009. `ring::push` implements the seal sans-IO;
the vectors are `testdata/ring/push.json`. Notation as in `SESSIONS.md`.

## 1. Registration

Over its session (`SESSIONS.md` section 5), a Mobile sends this to every Daemon whose
`hello` lists the capability `push`, on every session it opens:

```json
{"t":"push.register","id":7,"blob":"opb1.…","sealKey":"<b64u X25519>","triggers":{"needsYou":true,"finished":true}}
→ {"t":"res","id":7,"ok":null}
{"t":"push.unregister","id":8}  → {"t":"res","id":8,"ok":null}
```

- `blob` is the push blob the Push Gateway returned at its registration: `opb1.`, 8 to 4096
  bytes of `[A-Za-z0-9_.-]`, opaque to everyone but the gateway.
- `sealKey` is a separate X25519 key of the Mobile, used only to open pushes: a canonical
  key not of small order (`RELAY.md` section 2), never its session `noiseKey`. On iOS the
  Notification Service Extension holds only its secret, not the key that speaks for the
  device in sessions. Registering a new seal key rotates it.
- `needsYou` and `finished` are required. `asksAccess` is optional and off when absent: a
  Mobile sends it to a Daemon with the capability `push.asks-access`, for an agent that asks
  its user for a Link or Control (ADR-0012). They are the Mobile's own choice.
- Only a Mobile may register; the Daemon binds the registration to the session's Roster
  member, and anyone else gets `err "push.register is for a Mobile"`. A registration
  replaces the previous one and clears any dormant or paused state. The Daemon keeps it
  while its trusted head lists that Mobile with the same `signKey` and `noiseKey`.
- The Daemon pushes when a direct agent (no shell, shell command, shell id or launch
  prefix: the Terminals a Mobile is shown) itself reports an Agent Status change to needs you or
  finished (a hook, or Codex's needs-you notification) and that trigger is on; never for a
  change made by input (an interrupt), never for working or ended. It sends nothing while
  any Mobile of the Ring is in the foreground (`RELAY.md` section 17; the Relay checks
  again), at most one push per Mobile per 10 s window (the first change at once, then the
  newest change still current at the window's end), and nothing late: a change that is no
  longer the Terminal's status when its turn comes is dropped.
- It sends nothing for a Terminal a person is **attending** on a Desktop (capability
  `term.attended`). A Desktop reports the Terminals it shows in the visible Tab while its
  window has focus and there was keyboard or pointer activity in it during the last 5
  minutes: `{"t":"term.attended","terminals":[uuid…],"ttlMs":90000,"attendant":uuid}`,
  without an `id`. The list is the whole current set of that `attendant` (the Desktop
  process: several can share one link) on that connection and replaces its previous one. It
  is a lease: the Desktop renews it every 30 s and sends an empty list at once when it no
  longer holds; the Daemon cuts `ttlMs` to 120 s, lets the lease run out by itself and ends
  it when the connection closes, so a crashed or sleeping Desktop does not silence the
  phone. Only the named Terminals are held back. A change dropped for attendance is never
  sent later; the next change after the lease pushes as usual. A Mobile that sends the
  message is refused. Without the capability on either side nothing is sent and nothing
  changes.

## 2. Sealed payload

```text
pattern   Noise_X_25519_ChaChaPoly_BLAKE2s, one message:  -> e, es, s, ss
          initiator = the Daemon (its noiseKey), responder static = the Mobile's sealKey
prologue  "ottiri-push-v1\n" ‖ ringId
plain     len (u16, big-endian) ‖ json ‖ zeros, padded to P ∈ {512, 1024, 1536, 2048},
          the smallest with 2 + len ≤ P
sealed    0x01 ‖ noise message        1 + 32 + 48 + P + 16 bytes (609 to 2145)
sealedPayload = b64u(sealed)          at most 2860 characters (the gateway takes 3072)
```

```json
{"v":1,"host":"<Daemon signKey>","terminal":"<uuid>","status":"needs-you"|"finished"|"asks-access",
 "agent":"claude"|"codex","project":"<cwd>","title":"<at most 120 bytes>","at":<unix ms>,
 "seq":<n>,"needsYou":<n>}
```

To an app whose hello lists `push.notice` (`NOTICES.md`), three more fields and the statuses `stopped`
and `note`; and to one that also lists `push.seen`, the status `seen`:

```json
{…,"status":"needs-you","notice":{"id":"<uuid>","kind":"needed","at":<unix ms>,"text":"<words of the agent>"},
 "others":<n>,"seen":["<uuid>",…]}
```

- `notice` is what the push tells. `status` follows from its `kind`: `question` and `needed` are
  `needs-you`, `access` is `asks-access`, `no-news` and `still-going` are `note`. An app that cannot read
  the notice goes by `status`.
- While a question or a `needed` is open and not seen, each push leads with it, whatever happened last,
  and `others` counts the rest. So a newer push never hides it.
- `silent` (only when `true`): the notification makes no sound. The Host sets it when the leading notice
  was seen on another device and the next one, told before, takes its place. It sends such a push to an app
  with `push.seen` only: an iPhone gets none for that, and has the next one at the next push or when the app
  opens. It is also set when a `note` is counted behind an open question. `note` makes no sound either.
- `seen` names notices that were seen on another device, at most 8, the newest first. The app removes
  their notifications, whatever else the push shows. Each push names them until the gateway
  accepted one.
- A push with the status `seen` has no `notice` and shows nothing. It is sent only when that Mobile got a
  push for a notice that was not seen then, and its trigger does not matter.
- While a person is at a Desktop (section 1, any Terminal of this Host), a `question`, `needed` or `access`
  waits for 60 s, and goes to the Mobile when nobody has seen it by then. Until then no other push leads
  with it or counts it. Everything else goes at once. After a restart of the Daemon the 60 s
  begin once more.
- The Daemon keeps with the registration which notices a push led with. Such a notice leads later pushes
  while it is open, and is not sent once more by itself.
- The trigger `needsYou` decides about `needed` and `question`, `asksAccess` about `access`, and
  `finished` about `finished`, `stopped` and `note`. The Daemon keeps with the registration whether the
  app listed `push.notice` and `push.seen`.
- `needsYou` counts a `needed` too. An app without `push.notice` gets it as `needs-you`, with no new field,
  `stopped` as `finished`, and no `note`. It could not show that there is more, so its push is about what is
  new, also while an older question is open.

- `host` is the Daemon's sign key; `project` the Terminal's working directory; `title`
  (optional) its title, cut to 120 bytes. If the JSON is longer than 2046 bytes, `project`
  is shortened from the left and starts with `…`, then `title` from the right, then `seen` from
  its end, then the other sessions that `notice` names go. The words of an agent (at most 600
  bytes) are shortened last.
- `needsYou` counts the Host's direct agent Terminals that need you now, so a replacement notification
  (the same `collapseId`) loses nothing.
- `seq` is strictly increasing per Daemon and Mobile, written to the Daemon's disk before
  the push is sent (it is at least the Daemon's clock in ms, so it keeps growing even if
  the Daemon's state is lost).
- `at` is when the status changed.
- `collapseId` (outside the seal, for APNs and FCM) is
  `b64u(SHA-256("ottiri-push-collapse-v1\n" ‖ hostSignKey))`, its first 22 characters:
  stable per Host and no Ring key.

**Opening** (`push::open`, with the seal secret and the Ring id). The Mobile refuses:

- more than 3072 characters, or b64u that is not canonical;
- a first byte other than 1;
- a body that is not exactly one of the four bucket sizes, a small-order ephemeral key, or a
  failing handshake or AEAD tag;
- `len` past the body, non-zero padding, JSON that is not strict (`SESSIONS.md`,
  introduction), `v` other than 1, or a field of the wrong type.

`open` returns the Noise static key that sealed it. The Mobile then requires that its
trusted head lists `host` as a `daemon` member whose `noiseKey` is that key; otherwise it
drops the push.

## 3. Freshness

A sealed push opens again when it is replayed, so the Mobile also applies
`push::check_fresh`. It keeps the highest `seq` it accepted per Daemon where the
notification extension can read and write it (the App Group's shared storage on iOS), and
refuses a push whose `seq` is not above it, whose `at` is more than 24 h old, or whose `at`
is more than 5 min in the future. A push that passes raises the stored `seq`.

## 4. Limits

What the seal does not do (ADR-0009):

- The sender is authenticated relative to the recipient, not by a signature. Whoever holds a
  seal secret can open every push sealed to it and can also seal pushes to it that appear
  to come from any Daemon of the Ring. A Relay or the gateway cannot, and a removed Daemon's
  pushes stop opening as from a member once the head drops it.
- Nothing is forward-secret: the secret opens every recorded push sealed to it, and a new
  seal key does not protect pushes recorded before.
- The bucket size tells a coarse length class; the gateway and the providers see when a
  Mobile is woken.

## 5. Delivery outcomes

The Relay answers each push with `ok` or `push_failed` and a `detail` (`RELAY.md`
section 18). The Daemon:

- marks the registration **dormant**, on disk, until the Mobile registers again:
  `device_gone`, `blob_expired`, `blob_invalid`, `binding_moved`, `subscription_inactive`;
- **pauses** every Mobile until the next UTC midnight, in memory: `quota_exceeded`,
  `attempts_exceeded`;
- retries **once**, after 2 s, only `reconcile_pending` (the gateway refunded that delivery),
  if the push is still current then;
- drops `foreground` silently, logs `bad_request` and `payload_too_large` as errors,
  `unavailable` once per connection, and anything else as a warning;
- never retries a timeout (the outcome is unknown, and the gateway charged the attempt) and
  queues nothing while it is offline.
- sends nothing whose `seq` it could not write first, and checks every condition of
  section 1 once more right before it hands the frame to the Relay connection, so a change
  made meanwhile (the status, a new registration or head, a Mobile in front, the Daemon
  stopping) drops the push.

An answer applies only to the registration it was sent under: one that arrives after the
Mobile registered again changes nothing. A Mobile re-arms everything by registering again,
which it does on every session it opens.

