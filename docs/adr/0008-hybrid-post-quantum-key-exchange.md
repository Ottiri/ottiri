# Ring sessions use a hybrid post-quantum key exchange

X25519 and Ed25519 are not broken. The risk addressed here is that traffic recorded today is decrypted once a quantum computer exists.

Terminal contents, including what people type, cross the Relay inside Ring sessions, so anyone who stores that traffic (the Relay operator, the hosting provider, a tap) could read it later if the keys depended on X25519 alone. This ADR covers **sessions**, which carry that traffic. Pairing (`Noise_XXpsk3_…`) and sealed pushes (`Noise_X_…`, ADR-0009) agree their keys with X25519 only and are not covered (see below). Signatures (Ed25519: Roster, member keys, Relay and gateway tokens) are only at risk from an attacker who has a quantum computer at the time of the attack, so they are out of scope.

## Decision

A session handshake keeps its X25519 Noise pattern and additionally runs **ML-KEM-768** (FIPS 203). The ML-KEM shared secret enters Noise as a pre-shared key, so the session keys depend on both: a recorded session can only be read by breaking X25519 **and** ML-KEM-768.

### Session profile

- Pattern `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`, prologue `"ottiri-noise-v1\n"`, the Ring, both sign keys and the session id, then `SHA-256(ek)`.
- **HS1:** `header ‖ ek ‖ noise message 1`, `ek` exactly 1184 bytes. The initiator makes a fresh ML-KEM key pair from OS entropy for every attempt; the decapsulation key lives only in memory for that attempt and is never stored.
- **HS2:** `header ‖ ct ‖ noise message 2`, `ct` exactly 1088 bytes. The responder first reads and authorizes HS1 (Roster, role, Freshness); an unknown or refused sender gets silence. Then it checks `ek` (FIPS 203 encapsulation-key check), encapsulates, sets PSK slot 2 and writes message 2. An authorized role refusal is written the same way, so a refusal also carries `ct`. The initiator decapsulates `ct`, sets slot 2 and reads message 2.
- **PSK:** `SHA-256("ottiri-pq-psk-v1\n" ‖ "session" ‖ ss ‖ SHA-256(ek) ‖ ct)`, `ss` 32 bytes. Binding `ek` and `ct` makes the key commit to the exact KEM transcript. A swapped or altered `ct` makes message 2 fail its AEAD check; nothing in `ct` or the decapsulation result is trusted before that check succeeds.
- Parsing is strict: exact prefix widths, bounded total lengths, all checked before a handshake state is consumed.
- Noise ephemerals that are low-order points (X25519 all-zero output) are refused.
- Every attempt gets a fresh SID, Noise state and KEM key pair, and a timestamp that rises per peer. One Freshness fence per peer covers incoming HS1.
- KEM, combiner and PSK intermediates the code owns are wiped on every exit. snow copies the PSK into its own state; that copy lives as long as the handshake, as the DH secrets do.

There is one session profile and no negotiation, so a Relay has nothing to steer.

### Library

`aws-lc-rs` (`kem::ML_KEM_768`), the library that `rustls` links. One native crypto library serves TLS and the KEM on every target (musl, MSVC, macOS, iOS app and extension, Android ABIs). It is a FIPS 203 implementation, not a FIPS-validated module in these builds. Tests: the NIST ACVP ML-KEM-768 vectors (key generation, encapsulation, decapsulation including implicit rejection), negative vectors (bad widths, bad `ek`, swapped `ct`), and a golden handshake in `testdata/ring/`.

## What it protects

- The contents of a session (all DATA, and the HS2 payload) against an attacker who records it now and breaks X25519 later.
- Not the HS1 payload or the identities in it: Noise IK encrypts the initiator's static key and timestamp before the PSK enters, so a future X25519 break reveals who connected to whom and when. The Relay knows routing and timing anyway.
- Not post-quantum authentication: an attacker who can break X25519 *while* a session is set up can impersonate a peer. Authentication stays X25519 static keys bound to the signed Roster, which is enough against record-now-decrypt-later.
- Not a compromised endpoint.

## Not covered

- **Pairing.** `XXpsk3` mixes the PSK too late to protect message 2 (Ring id, name, static keys); the follow-up should use `XXpsk2` with the combined PSK and a profile chosen by the invitation, never by the Relay.
- **Push.** A per-Daemon push PSK needs a key selector the iOS Notification Service Extension can use before opening, a wrapped key record per Daemon and generation, and a rule that a PSK only travels over a session. The alternative to weigh is a static per-Mobile ML-KEM seal key with a smaller largest bucket: `1+96+1024+1088` bytes fits under today's 3072-character seal cap, a 2048-byte bucket does not.

## Considered Options

- **snow's `hfs` patterns (Kyber1024 inside Noise).** Rejected: pre-standard Kyber, not ML-KEM, and an optional, little-used snow path.
- **Encapsulating to a static ML-KEM key in the Roster.** Rejected for sessions: no forward secrecy for the post-quantum part, and every member entry would grow by 1184 bytes in a signed chain.
- **Mixing the ML-KEM secret in after the handshake (rekey).** Rejected: snow exposes no chaining key.
- **`libcrux-ml-kem`.** Formally verified portable Rust, but a second crypto implementation next to aws-lc, which every networking build already links for TLS.
- **Post-quantum signatures (ML-DSA) now.** Deferred: no record-now risk. The Roster and token formats get an algorithm field when they next change.

## Consequences

- HS1 grows by 1184 bytes and HS2 by 1088, well under the 64 KiB envelope limit; DATA does not grow. Each session costs one ML-KEM key generation, encapsulation and decapsulation (tens of microseconds).
- The Relay is unchanged: it carries envelopes and never reads them.
- There is one session profile, so no session can be downgraded.
- A responder retires a session on confirmation, not at the next HS1. It keeps the peer's live session while it answers a new HS1; the new session is a candidate until the peer's first authenticated DATA on it, which hands it to the Daemon and ends the old one. A candidate unconfirmed after its lifetime (`candidate_timeout`, 30 s) expires with an authenticated CLOSE on it, so an initiator that did install it reopens; a newer HS1 replaces it, and an HS1 reusing one of the peer's session ids gets no answer. A lost or unqueued HS2 therefore costs only the candidate. A Relay `error` that names the peer still ends both, since it does not say which envelope it refused.
