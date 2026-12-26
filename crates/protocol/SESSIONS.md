# Pairing and sessions

How a device joins a **Ring** (**Pairing**) and how members then talk to each other end
to end through the **Relay**. The Relay's side (the pairing pipe and envelopes) is in
`RELAY.md`; this document is what both endpoints must agree on. Design: ADR-0004,
ADR-0007, ADR-0008. `ring::pairing` and `ring::noise` implement it sans-IO; `ring::relay::pair` and
`ring::relay::sessions` drive it over a Relay connection. Push, which rides on these
sessions, is in `PUSH.md`.

All byte strings below are ASCII unless said otherwise, `\n` is LF, `‖` is concatenation,
and `b64u` is the strict base64url of `RELAY.md` section 2. JSON is strict in the same way
(one object, no duplicate keys, integers at most 2^53−1). Unknown fields are ignored, except in
the join, the proposal handle and the consent (section 4), where they are refused.

## 1. The secret, the slot and the key

Pairing starts from a one-time secret, kept in memory only, for 10 minutes:

- for a **phone**, 32 random bytes that a Desktop shows in a QR payload (section 2);
- for a **computer**, 12 random bytes that the computer itself shows as a Device Code. The
  user types it on a device of the Ring (section 3).

Both sides derive from it:

```text
slot = b64u(SHA-256("ottiri-pair-slot-v1\n" ‖ secret))        43 characters
psk  = SHA-256("ottiri-pair-psk-v1\n" ‖ secret)               32 bytes
```

They meet on the Relay's pairing pipe at `{relayUrl}/v1/pair/{slot}` (`RELAY.md`
section 16). The Relay sees the slot, never the secret or the key.

## 2. QR payload

```text
"osp1." ‖ b64u(JSON)
{"v":1,"ringId":"…","relayUrl":"wss://…","signKey":"<Desktop>","noiseKey":"<Desktop>",
 "secret":"<b64u 32 bytes>","expiresAt":<unix seconds>,"headVersion":N,"headHash":"…"}
```

At most 2048 bytes, QR error correction level M. Every field is required; `relayUrl` is a
valid Relay URL, the keys are usable keys (`RELAY.md` section 2). `headVersion` (at least 1) and
`headHash` name the Roster version the Desktop held when it made the offer. The phone refuses a
proposal on any other head. `expiresAt` bounds the phone's attempt; the Desktop enforces the
expiry with its own monotonic clock. The Desktop also shows the same text for copying (an
emulator has no camera).

## 3. Device Code

The 12 bytes (96 bits) as eight words, 12 bits each, from the fixed list of 4096 words in
`src/ring/device_code/words-v1.txt`. `ring::device_code` implements it. Input ignores case and
accepts spaces or hyphens between the words; a word that is not in the list is refused.

The length is the defence. Under XXpsk3 an attacker who runs the Relay can pose as the
approving device, record message 3 and try every code offline. The slot hash is itself a
verifier, so the expiry does not limit such an attacker: the work is 2^96 guesses, whatever
the expiry. The expiry only stops a late pairing between honest endpoints. A shorter code
would need a PAKE.

## 4. Pairing handshake

`Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`, the psk above at position 3, prologue
`"ottiri-pair-v1\n" ‖ slot`. The joining device (guest, G) is the initiator, the approving
device (A) the responder. A QR offer is approved by the Desktop that shows it, a Device Code by
any Desktop or Mobile of the Ring. Each message is one `pair.msg` on the pipe (at most 8192
bytes).

1. G→A `e`, empty payload.
2. A→G `e, ee, s, es`, payload `{"v":1,"ringId":"…","name":"…"}`. The guest trusts nothing in
   it until it has verified the proposal. A **phone** aborts here unless the static key is the
   QR's `noiseKey`, before it says anything about itself.
3. G→A `s, se, psk`, the join: `{"v":1,"intent":…,"proofs":[{"key","signature"}, …]}`.

   ```text
   intent = {"operation":"<b64u 32 bytes>","expiresAt":<unix seconds>,"target":…}
   target = {"kind":"mobile","phone":ID}
          | {"kind":"standaloneDaemon","daemon":ID}
          | {"kind":"computer","desktop":ID,"daemon":ID}
   ID     = {"signKey","noiseKey","name"}
   ```

   There is one proof of possession per key of the target, in that order: Ed25519 over
   `"ottiri-adoption-possession-v1\n" ‖ b64u(h) ‖ "\n" ‖ b64u(SHA-256(intent JSON))`, where `h`
   is the handshake hash after message 2. The principal (the phone, the lone Daemon or the
   computer's Desktop) runs the handshake: its `noiseKey` is the Noise static key.

The rest are transport messages, with nonces counted per direction from 0:

4. A→G the proposal handle (`RELAY.md` section 16.1), or an answer (below) that ends pairing.
5. G→A the decision:
   `{"type":"consent","consent":{"operation","proposalHash","proofs"}}` or
   `{"type":"cancel","operation","proposalHash"}`. The proofs are those of `RELAY.md` section
   4.5, one per key.
6. A→G the answer:
   `{"v":1,"ok":true,"ringId","relayUrl","version":N,"hash":"<b64u SHA-256 of token N>","signedBy":"<signKey>"}`
   or `{"v":1,"ok":false,"error":"…"}`.

A phone gets the refusals below. For a computer that is refused, the approving device only
closes the pipe.

| `error` | Meaning |
|---|---|
| `expired`, `used` | the secret is past its time, or was used already |
| `role` | the offer adds a phone, and something else answered it |
| `duplicate` | a key is a member already, under other keys or another role |
| `full` | the Roster has 64 members |
| `stale` | the Ring's head moved since the offer |
| `cancelled_by_desktop` | the Desktop cancelled the offer |
| `not_committed` | the approving device stopped before it published anything |
| `publication_uncertain` | it published, but has no acknowledgement from the Relay |

**The approving device** uses a secret for one exchange only, within its time, so a second try
finds it gone. When message 3 arrives, it checks the static key, every key and proof of
possession, and the kind of the target (a QR adds a phone, a Device Code a Daemon or a
computer). It leaves the proposed version at the Relay and sends the handle. When the consent
comes, it checks each proof against the proposal, the expiry and its own handshake hash, signs
the version, publishes it, waits for the Relay's `ok`, and only then sends the answer.

**The guest, after the handle,** fetches the proposal and the whole chain, and verifies both:
the approving device is a member with the Noise key of this handshake, the proposal adds exactly
the guest's keys, and for a phone the Ring, Relay, Desktop and head are those of the QR. Only
then does it ask its user and sign.

**After the answer** the guest connects to the Ring endpoint as a member, reads `roster.get since
0` to the end, verifies the chain from genesis for that `ringId`, and requires that version N
hashes to `hash` and is the version it consented to. So a Relay that hides or forks the chain
fails the pin.

**A phone that is a member already,** because an earlier answer got lost, gets
`{"v":1,"ok":true,"enrolled":true,…}` in place of the handle, with the head of the offer. No new
version is made. The phone accepts it only when the verified chain lists it as a Mobile unit.

## 5. Session envelopes

Members talk through pairwise `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s` sessions with ML-KEM-768
(FIPS 203, ADR-0008); each message is the payload of one Relay `env` (at most 65536 bytes).
Every payload starts with a header:

```text
ver (u8) = 1 | kind (u8) | sid (16 bytes) | n (u64, big-endian)       26 bytes
kind: 1 = HS1, 2 = HS2, 3 = DATA
```

`sid` is random per handshake, chosen by the initiator. HS1 and HS2 carry `n = 0`; in DATA,
`n` is the AEAD nonce. A receiver drops a payload whose header does not parse.

```text
HS1 = header(kind 1) ‖ ek ‖ msg1      ek: 1184 bytes, the initiator's encapsulation key
HS2 = header(kind 2) ‖ ct ‖ msg2      ct: 1088 bytes, the responder's ciphertext
prologue = "ottiri-noise-v1\n" ‖ ringId ‖ "\n" ‖ initiatorSignKey ‖ "\n" ‖ responderSignKey
           ‖ "\n" ‖ sid ‖ SHA-256(ek)
psk      = SHA-256("ottiri-pq-psk-v1\n" ‖ "session" ‖ ss ‖ SHA-256(ek) ‖ ct)   ss: 32 bytes
```

The prologue has the keys in b64u and `sid` and the hash as raw bytes. It binds the Relay's
`from` and `to`, the Ring, the session and the encapsulation key: a Relay that lies about
`from` makes the handshake fail.

**HS1** (initiator → responder) payload: `{"ts":<ms>}`. The initiator sends
`max(now, last + 1)`. The responder keeps the highest accepted `ts` per peer in memory and
drops an HS1 with `ts` not above it, so a replayed HS1 never replaces a live session (as in
WireGuard). If a peer's clock moves back, its HS1s are dropped until the responder restarts;
this is accepted.

**HS2** (responder → initiator) payload: `{"ok":true}`, or `{"ok":false,"error":"forbidden"}`
for a peer whose role may not open sessions. An HS1 from a static key that the responder's
head does not list under the Relay's `from` is dropped without an answer, so a stranger
learns nothing.

**Who opens:** a Desktop or a Mobile opens a session to any member, a Daemon only to another
Daemon (as a Peer, ADR-0012). The responder finds the
member by its Noise static key in its trusted head, requires that member's `signKey` to be
the Relay's `from`, and maps the role: `desktop` → a Desktop connection, `mobile` → a Mobile
connection (the Daemon enforces what a Mobile may do), `daemon` → a Peer connection when the
responder is a Daemon itself, else `forbidden`.

**One session per peer.** A newer valid HS1 is answered, but its session is only a candidate.
It replaces the live one at the peer's first authenticated DATA. A candidate without DATA for
30 s is closed. An HS1 that reuses a known `sid` gets no answer.

**DATA** plaintext: `inner (u8) ‖ body`, sealed with the session's transport key and nonce
`n`:

| inner | body |
|---|---|
| 0 | stream bytes |
| 1 | close, a UTF-8 reason (at most 256 bytes) |
| 2, 3 | reserved (ping, rekey); ignored |
| other | an error |

All of it is inside the AEAD, so the Relay cannot forge a close. A body is at most
`65536 − 26 − 16 − 1 = 65493` bytes. The session carries one ordered byte stream, and the
Ottiri protocol's frame codec runs on it unchanged; a frame larger than one message is
simply split across messages.

**Strict order.** The receiver requires `n` to be exactly the next value (0, 1, 2, … per
direction). A replayed, reordered, dropped or altered message ends the session; the stream
above never sees a gap. A DATA payload with another `sid` is dropped.

**Rekey:** none. After 2^48 messages in one direction the session ends and the
initiator opens a new one.

### 5.1 The hybrid key exchange

The ML-KEM shared secret enters Noise as the pre-shared key, so the session keys depend on
X25519 and ML-KEM: a recorded session can only be read by breaking both. Not protected by
it: the HS1 payload and the initiator's static key (they are encrypted before the PSK
enters), and authentication, which is X25519 bound to the Roster.

`msg1` is Noise `e, es, s, ss` with the `{"ts":…}` payload (`32 + 48 + payload + 16` bytes),
`msg2` is `e, ee, se, psk` with the `{"ok":…}` payload (`32 + payload + 16` bytes). A
handshake payload is 2 to 256 bytes, so an HS1 is 1308 to 1562 bytes and an HS2 1164 to 1418
bytes in total; anything else is dropped before any handshake state is built or used. Within
that range the split above is the only reading: a field one byte short or long fails the
handshake. The Noise ephemeral key that starts `msg1` and `msg2` must be a usable X25519 key
(canonical, not of small order, as a `noiseKey` in `RELAY.md` section 2), else the message is
dropped.

- **Initiator:** a fresh session id, ML-KEM key pair (from OS entropy) and `ts` for every
  attempt; the decapsulation key lives in memory for that attempt only. On HS2 it
  decapsulates `ct`, sets PSK slot 2 and reads `msg2`. A `ct` that is swapped or altered
  makes `msg2` fail its tag (ML-KEM's implicit rejection gives a wrong secret, not an error).
- **Responder:** before any ML-KEM work, for an acceptance and a refusal alike, it requires
  all of: the static key is a member of its current head under `from` (and that member is
  not expired, section 8), it is routing (not stopped), and `ts` is newer than every `ts`
  it answered from that peer. Then it encapsulates to `ek`, which runs the FIPS 203
  encapsulation-key check; a key that fails it gets no answer and moves no fence. It sets PSK
  slot 2 and writes `msg2`. Both answers advance the fence: an acceptance (`{"ok":true}`) and
  a refusal (`{"ok":false,"error":"forbidden"}`), which carries `ct` too and is authenticated
  the same way.

A golden transcript (fixed ephemerals and the ML-KEM material of a NIST ACVP vector) is in
`testdata/ring/sessions.json`; the ML-KEM-768 ACVP vectors used in the tests are in
`testdata/ring/mlkem768-acvp.json`.

## 6. When a session ends

Either side ends a session, and its stream fails, when:

- it adopts a head (from the Relay, from a change it made itself, or a new Relay connection)
  that no longer lists the peer with the same `signKey`, `noiseKey` and role;
- the Relay reports the peer offline;
- the Relay refuses an envelope to the peer (any `error` with `to` naming it: `offline`,
  `unknown_recipient`, `too_large`, `quota`, `entitlement_required`, …), since one of its
  messages may be lost; a limited (unentitled) session ends every session;
- its Relay connection leaves `Connected`, since envelopes may have been lost;
- a message fails to decrypt or is not the next one;
- either side sends close, or the connection above it ends.

An initiator that gets no HS2 within 5 s tries again with a new `sid`, for up to 15 s: a
Daemon may not yet have the head that lists a device paired a moment ago (a Relay client
drops envelopes from senders not in its head).

## 7. Push

A Daemon wakes a Mobile through the Push Gateway with a payload sealed to that Mobile's
seal key, registered over the session (`push.register`). The registration, the sealed
payload, the freshness rule and the limits are in `PUSH.md`.

## 8. Membership and sessions

The Desktop and the Daemon of a computer keep separate keys and separate sessions, and removing
the computer ends the sessions of both.
