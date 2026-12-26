//! Pairwise Noise sessions between Ring members (sans-IO): the envelope header, the
//! handshake bound to the Ring and both sign keys, and the transport that carries an ordered
//! byte stream. A Relay carries the envelopes and sees only ciphertext. The driver that runs
//! this over a Relay connection is `ring::relay::sessions`; the wire format is in
//! `SESSIONS.md`, included in [`super::pairing`]'s docs.
//!
//! **Hybrid key exchange** (ADR-0008): `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s` with ML-KEM-768
//! ([`super::kem`]). HS1 carries the initiator's one-time encapsulation key, HS2 the
//! ciphertext, and the shared secret enters Noise as the PSK, so the session keys depend on
//! X25519 and ML-KEM.
//!
//! **Strict order.** DATA messages carry their AEAD nonce `n` in clear, and the receiver
//! takes only `n == next`: a replayed, reordered, dropped or altered message ends the
//! session ([`Opener`] is dead after its first failure). The stream above never sees a gap.

use super::json::strict_object;
use super::kem::{self, KemError, KemKey, CT_LEN, EK_LEN};
use super::relay::wire::MAX_ENVELOPE_PAYLOAD;
use super::{DeviceKeys, Member, NoiseKey, RingId, Role, SignKey, SignedRoster, MAX_SAFE_INT};
use serde_json::Value;
use snow::params::NoiseParams;
use snow::{Builder, HandshakeState, StatelessTransportState};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

/// The session handshake: the ML-KEM PSK enters at the end of message 2.
pub const PATTERN: &str = "Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
/// Prefix of a session's Noise prologue.
pub const SESSION_PROLOGUE: &str = "ottiri-noise-v1\n";
/// The header's version byte.
pub const HEADER_VERSION: u8 = 1;
/// `ver (u8) | kind (u8) | sid (16 bytes) | n (u64, big-endian)`.
pub const HEADER_LEN: usize = 26;
pub const SID_LEN: usize = 16;
/// The AEAD tag.
pub const TAG_LEN: usize = 16;
/// An X25519 public key.
pub const DH_LEN: usize = 32;
/// The longest handshake payload a message may carry.
pub const MAX_HS_PAYLOAD: usize = 256;
/// The shortest (`{}`).
pub const MIN_HS_PAYLOAD: usize = 2;
/// An HS1's Noise message around its payload: `e`, the encrypted `s`, the payload's tag.
pub const HS1_NOISE_OVERHEAD: usize = DH_LEN + DH_LEN + TAG_LEN + TAG_LEN;
/// An HS2's Noise message around its payload: `e` and the payload's tag.
pub const HS2_NOISE_OVERHEAD: usize = DH_LEN + TAG_LEN;
/// The largest stream chunk one DATA message carries: a full envelope payload minus the
/// header, the tag and the inner type byte.
pub const MAX_STREAM_CHUNK: usize = MAX_ENVELOPE_PAYLOAD - HEADER_LEN - TAG_LEN - 1;
/// A session ends after this many DATA messages in one direction (there is no rekey); the
/// initiator then opens a new one.
pub const MAX_MESSAGES: u64 = 1 << 48;
/// How a DATA message's plaintext starts.
pub mod inner {
    /// Stream bytes.
    pub const STREAM: u8 = 0;
    /// The sender closes the session; the body is a UTF-8 reason.
    pub const CLOSE: u8 = 1;
    /// Reserved (ping); ignored.
    pub const PING: u8 = 2;
    /// Reserved (rekey); ignored.
    pub const REKEY: u8 = 3;
}
/// The longest close reason sent.
pub const MAX_CLOSE_REASON: usize = 256;

/// A session id, random per handshake, chosen by the initiator.
pub type Sid = [u8; SID_LEN];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The initiator's handshake message.
    Hs1 = 1,
    /// The responder's answer.
    Hs2 = 2,
    /// A transport message.
    Data = 3,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub kind: Kind,
    pub sid: Sid,
    /// The AEAD nonce of a DATA message; 0 in handshake messages.
    pub n: u64,
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[0] = HEADER_VERSION;
        h[1] = self.kind as u8;
        h[2..18].copy_from_slice(&self.sid);
        h[18..].copy_from_slice(&self.n.to_be_bytes());
        h
    }

    /// Splits an envelope into its header and the bytes after it.
    pub fn parse(env: &[u8]) -> Result<(Header, &[u8]), NoiseError> {
        if env.len() < HEADER_LEN {
            return Err(NoiseError::Header("shorter than the header"));
        }
        if env.len() > MAX_ENVELOPE_PAYLOAD {
            return Err(NoiseError::Header("longer than an envelope"));
        }
        if env[0] != HEADER_VERSION {
            return Err(NoiseError::Header("unknown version"));
        }
        let kind = match env[1] {
            1 => Kind::Hs1,
            2 => Kind::Hs2,
            3 => Kind::Data,
            _ => return Err(NoiseError::Header("unknown kind")),
        };
        let mut sid = [0u8; SID_LEN];
        sid.copy_from_slice(&env[2..18]);
        let mut n = [0u8; 8];
        n.copy_from_slice(&env[18..26]);
        let n = u64::from_be_bytes(n);
        if kind != Kind::Data && n != 0 {
            return Err(NoiseError::Header("a handshake message with n != 0"));
        }
        Ok((Header { kind, sid, n }, &env[HEADER_LEN..]))
    }
}

/// Why a session message was refused. The driver kills the session on every error of an
/// established session except [`NoiseError::WrongSession`] and [`NoiseError::Header`],
/// which it drops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoiseError {
    /// Not a session envelope, or a handshake whose widths or ephemeral key are refused.
    /// Nothing was consumed.
    Header(&'static str),
    /// A handshake from a key that is not a member of the head under the Relay's `from`.
    UnknownPeer,
    /// For another session id.
    WrongSession,
    /// The handshake or a message failed to decrypt (or a KEM operation failed).
    Crypto,
    /// Not the next message (a replay, a reorder or a gap).
    OutOfOrder { expected: u64, got: u64 },
    /// A decrypted payload this version does not accept.
    Payload(String),
    /// The responder refused the session (`forbidden`, …).
    Refused(String),
    /// [`MAX_MESSAGES`] sent.
    Exhausted,
    /// The session failed before.
    Dead,
}

impl fmt::Display for NoiseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoiseError::Header(m) => write!(f, "bad session header: {m}"),
            NoiseError::UnknownPeer => f.write_str("not a member of the ring"),
            NoiseError::WrongSession => f.write_str("for another session"),
            NoiseError::Crypto => f.write_str("decryption failed"),
            NoiseError::OutOfOrder { expected, got } => {
                write!(f, "message {got} where {expected} was next")
            }
            NoiseError::Payload(m) => write!(f, "bad session payload: {m}"),
            NoiseError::Refused(e) => write!(f, "session refused: {e}"),
            NoiseError::Exhausted => f.write_str("session used up"),
            NoiseError::Dead => f.write_str("session ended"),
        }
    }
}

impl std::error::Error for NoiseError {}

impl From<KemError> for NoiseError {
    fn from(_: KemError) -> Self {
        NoiseError::Crypto
    }
}

fn params() -> NoiseParams {
    // A constant that parses; checked by the tests.
    PATTERN.parse().expect("IK pattern")
}

/// `"ottiri-noise-v1\n" ‖ ringId ‖ "\n" ‖ initiatorSignKey ‖ "\n" ‖ responderSignKey ‖ "\n" ‖
/// sid ‖ SHA-256(ek)` (keys in b64u, the sid as its 16 raw bytes): binds the Relay's `from`
/// and `to`, the Ring, the session id and the exact encapsulation key into the handshake hash.
pub fn prologue(
    ring: &RingId,
    initiator: &SignKey,
    responder: &SignKey,
    sid: &Sid,
    ek_hash: &[u8; 32],
) -> Vec<u8> {
    let mut p = format!("{SESSION_PROLOGUE}{ring}\n{initiator}\n{responder}\n").into_bytes();
    p.extend_from_slice(sid);
    p.extend_from_slice(ek_hash);
    p
}

/// A handshake body after the header: a `prefix`-byte KEM field, then a Noise message of
/// `overhead` plus a payload of [`MIN_HS_PAYLOAD`]..=[`MAX_HS_PAYLOAD`] bytes, whose leading
/// ephemeral key must be a usable X25519 key (canonical, not of small order). Checked before
/// any handshake state is built or used; a refusal is [`NoiseError::Header`].
fn split(body: &[u8], prefix: usize, overhead: usize) -> Result<(&[u8], &[u8]), NoiseError> {
    if body.len() < prefix + overhead + MIN_HS_PAYLOAD {
        return Err(NoiseError::Header("handshake too short"));
    }
    if body.len() > prefix + overhead + MAX_HS_PAYLOAD {
        return Err(NoiseError::Header("handshake too long"));
    }
    let (field, msg) = body.split_at(prefix);
    let mut e = [0u8; DH_LEN];
    e.copy_from_slice(&msg[..DH_LEN]);
    NoiseKey::from_bytes(e).map_err(|_| NoiseError::Header("unusable ephemeral key"))?;
    Ok((field, msg))
}

fn new_sid() -> Result<Sid, NoiseError> {
    let mut sid = [0u8; SID_LEN];
    getrandom::getrandom(&mut sid).map_err(|_| NoiseError::Crypto)?;
    Ok(sid)
}

fn envelope(h: Header, parts: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN + parts.iter().map(|p| p.len()).sum::<usize>());
    v.extend_from_slice(&h.encode());
    for p in parts {
        v.extend_from_slice(p);
    }
    v
}

fn write(hs: &mut HandshakeState, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
    let mut buf = vec![0u8; MAX_ENVELOPE_PAYLOAD];
    let n = hs
        .write_message(payload, &mut buf)
        .map_err(|_| NoiseError::Crypto)?;
    buf.truncate(n);
    Ok(buf)
}

fn read(hs: &mut HandshakeState, msg: &[u8]) -> Result<Vec<u8>, NoiseError> {
    let mut buf = vec![0u8; MAX_ENVELOPE_PAYLOAD];
    let n = hs
        .read_message(msg, &mut buf)
        .map_err(|_| NoiseError::Crypto)?;
    buf.truncate(n);
    Ok(buf)
}

fn payload_object(p: &[u8]) -> Result<serde_json::Map<String, Value>, NoiseError> {
    strict_object(p).map_err(NoiseError::Payload)
}

/// An initiator's in-flight handshake: the Noise state, the one-time KEM key and
/// `SHA-256(ek)`. Taken as one, so every end of the attempt drops the KEM key with it.
struct Attempt {
    hs: HandshakeState,
    kem: KemKey,
    ek_hash: [u8; 32],
}

/// The initiator's side of one handshake. A Desktop or a Mobile opens sessions; a Daemon only
/// answers them.
pub struct Initiator {
    /// `None` once the attempt ended.
    st: Option<Attempt>,
    sid: Sid,
}

impl Initiator {
    /// The first message to `peer`, timestamped `ts` (ms; it must grow per peer, see
    /// [`Freshness`]): a fresh session id and a fresh ML-KEM key pair from OS entropy, for
    /// this attempt only.
    pub fn start(
        keys: &DeviceKeys,
        ring: &RingId,
        peer: &Member,
        ts: u64,
    ) -> Result<(Initiator, Vec<u8>), NoiseError> {
        Self::start_with(keys, ring, peer, ts, new_sid()?, KemKey::generate()?, None)
    }

    /// A first message that announces `ek` instead of its own key's (driver tests: an
    /// encapsulation key that fails the FIPS 203 check). Never used outside tests.
    #[doc(hidden)]
    pub fn start_announcing_for_testing_only(
        keys: &DeviceKeys,
        ring: &RingId,
        peer: &Member,
        ts: u64,
        ek: kem::EncapsulationKey,
    ) -> Result<(Initiator, Vec<u8>), NoiseError> {
        let (key, _) = KemKey::generate()?;
        Self::start_with(keys, ring, peer, ts, new_sid()?, (key, ek), None)
    }

    /// [`Initiator::start`] with its random inputs given (the golden tests fix them).
    pub(crate) fn start_with(
        keys: &DeviceKeys,
        ring: &RingId,
        peer: &Member,
        ts: u64,
        sid: Sid,
        (kem, ek): (KemKey, kem::EncapsulationKey),
        fixed_e: Option<&[u8]>,
    ) -> Result<(Initiator, Vec<u8>), NoiseError> {
        if ts > MAX_SAFE_INT {
            return Err(NoiseError::Payload("ts above 2^53-1".into()));
        }
        let secret = keys.noise_secret();
        let ek_hash = kem::ek_hash(&ek);
        let pro = prologue(ring, &keys.sign_key(), &peer.sign_key, &sid, &ek_hash);
        let mut b = Builder::new(params())
            .local_private_key(&secret[..])
            .and_then(|b| b.remote_public_key(peer.noise_key.as_bytes()))
            .and_then(|b| b.prologue(&pro));
        if let Some(e) = fixed_e {
            b = b.map(|b| b.fixed_ephemeral_key_for_testing_only(e));
        }
        let mut hs = b
            .and_then(|b| b.build_initiator())
            .map_err(|_| NoiseError::Crypto)?;
        let msg = write(&mut hs, format!("{{\"ts\":{ts}}}").as_bytes())?;
        let head = Header {
            kind: Kind::Hs1,
            sid,
            n: 0,
        };
        let env = envelope(head, &[&ek[..], &msg]);
        Ok((
            Initiator {
                st: Some(Attempt { hs, kem, ek_hash }),
                sid,
            },
            env,
        ))
    }

    pub fn sid(&self) -> Sid {
        self.sid
    }

    /// Ends the attempt now: its Noise state and KEM key are dropped, later calls fail with
    /// [`NoiseError::Dead`].
    pub fn abandon(&mut self) {
        self.st = None;
    }

    /// Reads the responder's answer. [`NoiseError::WrongSession`] and [`NoiseError::Header`]
    /// (not this handshake's answer: another session id, refused widths) leave the initiator
    /// waiting; any other error ends the attempt, and later calls fail with [`NoiseError::Dead`].
    pub fn finish(&mut self, env: &[u8]) -> Result<Session, NoiseError> {
        if self.st.is_none() {
            return Err(NoiseError::Dead);
        }
        let (h, body) = Header::parse(env)?;
        if h.kind != Kind::Hs2 || h.sid != self.sid {
            return Err(NoiseError::WrongSession);
        }
        let (ct, msg) = split(body, CT_LEN, HS2_NOISE_OVERHEAD)?;
        let ct: &[u8; CT_LEN] = ct.try_into().map_err(|_| NoiseError::Crypto)?;
        // From here on the attempt is used up, whatever happens.
        let Attempt {
            mut hs,
            kem,
            ek_hash,
        } = self.st.take().ok_or(NoiseError::Dead)?;
        let ss = kem.decapsulate(ct)?;
        drop(kem);
        let psk = kem::session_psk(&ss, &ek_hash, ct);
        hs.set_psk(2, &psk[..]).map_err(|_| NoiseError::Crypto)?;
        let p = read(&mut hs, msg)?;
        let obj = payload_object(&p)?;
        match obj.get("ok") {
            Some(Value::Bool(true)) => {}
            Some(Value::Bool(false)) => {
                let e = obj
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("refused")
                    .chars()
                    .take(64)
                    .collect();
                return Err(NoiseError::Refused(e));
            }
            _ => return Err(NoiseError::Payload("HS2 without ok".into())),
        }
        let t = hs
            .into_stateless_transport_mode()
            .map_err(|_| NoiseError::Crypto)?;
        Ok(Session {
            sid: self.sid,
            transport: Arc::new(t),
        })
    }
}

/// A verified first message, not answered yet: who sent it and when.
pub struct Hello {
    hs: HandshakeState,
    sid: Sid,
    member: Member,
    ts: u64,
    /// The initiator's encapsulation key, used only when answering.
    ek: kem::EncapsulationKey,
}

/// Reads an initiator's first message. The sender must be a member of
/// `head` whose Noise key is the handshake's static key and whose sign key is the Relay's
/// `from`; otherwise [`NoiseError::UnknownPeer`], which the driver drops without an answer.
/// Nothing KEM-related happens here: the key is only checked and used when answering.
pub fn read_hello(
    keys: &DeviceKeys,
    ring: &RingId,
    from: &SignKey,
    head: &SignedRoster,
    env: &[u8],
) -> Result<Hello, NoiseError> {
    read_hello_with(keys, ring, from, head, env, None)
}

fn read_hello_with(
    keys: &DeviceKeys,
    ring: &RingId,
    from: &SignKey,
    head: &SignedRoster,
    env: &[u8],
    fixed_e: Option<&[u8]>,
) -> Result<Hello, NoiseError> {
    let (h, body) = Header::parse(env)?;
    if h.kind != Kind::Hs1 {
        return Err(NoiseError::WrongSession);
    }
    let me = keys.sign_key();
    let (ek, msg) = split(body, EK_LEN, HS1_NOISE_OVERHEAD)?;
    let ek: Box<[u8; EK_LEN]> = Box::new(ek.try_into().map_err(|_| NoiseError::Crypto)?);
    let pro = prologue(ring, from, &me, &h.sid, &kem::ek_hash(&ek));
    let secret = keys.noise_secret();
    let mut b = Builder::new(params())
        .local_private_key(&secret[..])
        .and_then(|b| b.prologue(&pro));
    if let Some(e) = fixed_e {
        b = b.map(|b| b.fixed_ephemeral_key_for_testing_only(e));
    }
    let mut hs = b
        .and_then(|b| b.build_responder())
        .map_err(|_| NoiseError::Crypto)?;
    let p = read(&mut hs, msg)?;
    let rs = hs.get_remote_static().ok_or(NoiseError::Crypto)?;
    let member = head
        .roster()
        .members
        .iter()
        .find(|m| m.noise_key.as_bytes()[..] == rs[..])
        .filter(|m| &m.sign_key == from)
        .cloned()
        .ok_or(NoiseError::UnknownPeer)?;
    let obj = payload_object(&p)?;
    let ts = obj
        .get("ts")
        .and_then(Value::as_u64)
        .filter(|t| *t <= MAX_SAFE_INT)
        .ok_or_else(|| NoiseError::Payload("HS1 without ts".into()))?;
    Ok(Hello {
        hs,
        sid: h.sid,
        member,
        ts,
        ek,
    })
}

type Encapsulate<'a> =
    &'a dyn Fn(&[u8; EK_LEN]) -> Result<(kem::Ciphertext, kem::SharedSecret), KemError>;

impl Hello {
    pub fn member(&self) -> &Member {
        &self.member
    }

    pub fn ts(&self) -> u64 {
        self.ts
    }

    pub fn sid(&self) -> Sid {
        self.sid
    }

    /// Accepts: the session and the answer to send. Encapsulates to the initiator's key
    /// here, so call it only once the sender is authorized; a key that fails the FIPS 203
    /// check is [`NoiseError::Crypto`], and nothing must be sent.
    pub fn accept(self) -> Result<(Session, Vec<u8>), NoiseError> {
        self.accept_with(&kem::encapsulate)
    }

    fn accept_with(mut self, encap: Encapsulate<'_>) -> Result<(Session, Vec<u8>), NoiseError> {
        let reply = self.answer(br#"{"ok":true}"#, encap)?;
        let t = self
            .hs
            .into_stateless_transport_mode()
            .map_err(|_| NoiseError::Crypto)?;
        Ok((
            Session {
                sid: self.sid,
                transport: Arc::new(t),
            },
            reply,
        ))
    }

    /// Refuses with `error` (`forbidden`): the answer to send. It carries a ciphertext
    /// like an acceptance, so the refusal is authenticated the same way.
    pub fn refuse(self, error: &str) -> Result<Vec<u8>, NoiseError> {
        self.refuse_with(error, &kem::encapsulate)
    }

    fn refuse_with(mut self, error: &str, encap: Encapsulate<'_>) -> Result<Vec<u8>, NoiseError> {
        let body = serde_json::json!({ "ok": false, "error": error }).to_string();
        self.answer(body.as_bytes(), encap)
    }

    fn answer(&mut self, payload: &[u8], encap: Encapsulate<'_>) -> Result<Vec<u8>, NoiseError> {
        if !(MIN_HS_PAYLOAD..=MAX_HS_PAYLOAD).contains(&payload.len()) {
            return Err(NoiseError::Payload("answer too long".into()));
        }
        let (ct, ss) = encap(&self.ek)?;
        let psk = kem::session_psk(&ss, &kem::ek_hash(&self.ek), &ct);
        drop(ss);
        self.hs
            .set_psk(2, &psk[..])
            .map_err(|_| NoiseError::Crypto)?;
        drop(psk);
        let msg = write(&mut self.hs, payload)?;
        let head = Header {
            kind: Kind::Hs2,
            sid: self.sid,
            n: 0,
        };
        Ok(envelope(head, &[&ct[..], &msg]))
    }
}

/// How a responder whose own Roster role is `me` maps the Roster role `peer` of the member
/// that opens a session (`None`: refused). Desktops and Mobiles may open one to anyone that
/// answers; a Daemon only to another Daemon (ADR-0012 "Daemons meet as Peers"), which then
/// serves it as a Peer. A Desktop or Mobile responder never takes a Daemon, so no ordinary
/// session can carry a Daemon, and a Daemon's session is mapped to nothing but `Daemon`.
pub fn session_role(peer: Role, me: Role) -> Option<Role> {
    match (peer, me) {
        (Role::Desktop | Role::Mobile, _) => Some(peer),
        (Role::Daemon, Role::Daemon) => Some(Role::Daemon),
        (Role::Daemon, Role::Desktop | Role::Mobile) => None,
    }
}

/// Whether a device whose own Roster role is `me` may open a session to a member whose role
/// is `peer`: a Daemon only to another Daemon, never to a Desktop or a Mobile (whose
/// responders would refuse it anyway, [`session_role`]); a Desktop or Mobile to anyone.
pub fn may_open(me: Role, peer: Role) -> bool {
    me != Role::Daemon || peer == Role::Daemon
}

/// The newest handshake timestamp accepted per peer, in memory: a first message with a `ts`
/// not above it is a replay and never replaces a live session (as in WireGuard). A peer whose
/// clock moved back is refused until the responder restarts.
#[derive(Default, Debug)]
pub struct Freshness(HashMap<SignKey, u64>);

impl Freshness {
    /// Whether `ts` is newer than every accepted one from `peer`.
    pub fn fresh(&self, peer: &SignKey, ts: u64) -> bool {
        self.0.get(peer).is_none_or(|last| ts > *last)
    }

    /// Records an accepted `ts`.
    pub fn accept(&mut self, peer: SignKey, ts: u64) {
        let e = self.0.entry(peer).or_insert(0);
        *e = (*e).max(ts);
    }

    /// The `ts` an initiator sends next: the clock, or one above the last it sent.
    pub fn next(&mut self, peer: SignKey, now_ms: u64) -> u64 {
        let e = self.0.entry(peer).or_insert(0);
        *e = now_ms.max(*e + 1);
        *e
    }
}

/// An established session, before it is split into its two directions.
pub struct Session {
    sid: Sid,
    transport: Arc<StatelessTransportState>,
}

impl Session {
    pub fn sid(&self) -> Sid {
        self.sid
    }

    /// The sending and the receiving half; each keeps its own counter.
    pub fn split(self) -> (Sealer, Opener) {
        (
            Sealer {
                sid: self.sid,
                t: self.transport.clone(),
                n: 0,
                dead: false,
            },
            Opener {
                sid: self.sid,
                t: self.transport,
                n: 0,
                dead: false,
            },
        )
    }
}

/// Seals DATA messages in order.
pub struct Sealer {
    sid: Sid,
    t: Arc<StatelessTransportState>,
    n: u64,
    dead: bool,
}

impl Sealer {
    /// One DATA message of type `kind` with `body` (at most [`MAX_STREAM_CHUNK`] bytes).
    pub fn seal(&mut self, kind: u8, body: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.dead {
            return Err(NoiseError::Dead);
        }
        if body.len() > MAX_STREAM_CHUNK {
            return Err(NoiseError::Payload("chunk too large".into()));
        }
        if self.n >= MAX_MESSAGES {
            self.dead = true;
            return Err(NoiseError::Exhausted);
        }
        let mut plain = Vec::with_capacity(body.len() + 1);
        plain.push(kind);
        plain.extend_from_slice(body);
        let mut out = vec![0u8; HEADER_LEN + plain.len() + TAG_LEN];
        out[..HEADER_LEN].copy_from_slice(
            &Header {
                kind: Kind::Data,
                sid: self.sid,
                n: self.n,
            }
            .encode(),
        );
        let len = match self.t.write_message(self.n, &plain, &mut out[HEADER_LEN..]) {
            Ok(l) => l,
            Err(_) => {
                self.dead = true;
                return Err(NoiseError::Crypto);
            }
        };
        out.truncate(HEADER_LEN + len);
        self.n += 1;
        Ok(out)
    }

    /// The close message, with `reason` cut to [`MAX_CLOSE_REASON`] bytes.
    pub fn seal_close(&mut self, reason: &str) -> Result<Vec<u8>, NoiseError> {
        let mut end = reason.len().min(MAX_CLOSE_REASON);
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        self.seal(inner::CLOSE, &reason.as_bytes()[..end])
    }

    pub fn sent(&self) -> u64 {
        self.n
    }
}

/// Opens DATA messages in order; dead after its first failure.
pub struct Opener {
    sid: Sid,
    t: Arc<StatelessTransportState>,
    n: u64,
    dead: bool,
}

impl Opener {
    /// The next message's type and body. [`NoiseError::WrongSession`] and
    /// [`NoiseError::Header`] (not this session's message) leave the
    /// opener as it was; every other error ends it.
    pub fn open(&mut self, env: &[u8]) -> Result<(u8, Vec<u8>), NoiseError> {
        if self.dead {
            return Err(NoiseError::Dead);
        }
        let (h, msg) = Header::parse(env)?;
        if h.kind != Kind::Data || h.sid != self.sid {
            return Err(NoiseError::WrongSession);
        }
        self.dead = true;
        if h.n != self.n {
            return Err(NoiseError::OutOfOrder {
                expected: self.n,
                got: h.n,
            });
        }
        let mut plain = vec![0u8; msg.len()];
        let len = self
            .t
            .read_message(h.n, msg, &mut plain)
            .map_err(|_| NoiseError::Crypto)?;
        plain.truncate(len);
        let Some(&kind) = plain.first() else {
            return Err(NoiseError::Payload("empty message".into()));
        };
        if kind > inner::REKEY {
            return Err(NoiseError::Payload(format!("unknown message type {kind}")));
        }
        if kind == inner::CLOSE && std::str::from_utf8(&plain[1..]).is_err() {
            return Err(NoiseError::Payload("close reason is not UTF-8".into()));
        }
        self.dead = false;
        self.n += 1;
        plain.remove(0);
        Ok((kind, plain))
    }

    pub fn received(&self) -> u64 {
        self.n
    }

    /// [`Opener::open`] that leaves this opener as it was when the message fails (it is
    /// not dead afterwards): for messages that are only checked, never delivered.
    #[cfg(feature = "relay-client")]
    pub(crate) fn open_or_keep(&mut self, env: &[u8]) -> Result<(u8, Vec<u8>), NoiseError> {
        let mut probe = Opener {
            sid: self.sid,
            t: self.t.clone(),
            n: self.n,
            dead: self.dead,
        };
        let r = probe.open(env);
        if r.is_ok() {
            *self = probe;
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::{testing, RosterChain};

    struct Ring {
        desk: DeviceKeys,
        daemon: DeviceKeys,
        mobile: DeviceKeys,
        chain: RosterChain,
    }

    fn ring() -> Ring {
        let (desk, daemon, mobile) = (
            DeviceKeys::from_seeds(&[1; 32], &[2; 32]),
            DeviceKeys::from_seeds(&[3; 32], &[4; 32]),
            DeviceKeys::from_seeds(&[5; 32], &[6; 32]),
        );
        let g = testing::computer("wss://r.example", 1, &desk, &daemon);
        let v2 = testing::enroll(&g, &desk, 2, &[("m", Role::Mobile, &mobile)]);
        Ring {
            desk,
            daemon,
            mobile,
            chain: RosterChain::from_chain(vec![g, v2]).unwrap(),
        }
    }

    impl Ring {
        fn member(&self, k: &DeviceKeys) -> Member {
            self.chain.head().member(&k.sign_key()).unwrap().clone()
        }

        /// A session from `from` to the Daemon: both halves on each side.
        fn pair(&self, from: &DeviceKeys) -> ((Sealer, Opener), (Sealer, Opener), Member) {
            let id = self.chain.ring_id();
            let (mut i, hs1) = Initiator::start(from, id, &self.member(&self.daemon), 7).unwrap();
            let hello =
                read_hello(&self.daemon, id, &from.sign_key(), self.chain.head(), &hs1).unwrap();
            let m = hello.member().clone();
            let (rs, hs2) = hello.accept().unwrap();
            let is = i.finish(&hs2).unwrap();
            assert_eq!(is.sid(), rs.sid());
            (is.split(), rs.split(), m)
        }
    }

    #[test]
    fn ik_round_trip() {
        let r = ring();
        let ((mut is, mut io), (mut rs, mut ro), m) = r.pair(&r.mobile);
        assert_eq!(m.role, Role::Mobile);
        assert_eq!(session_role(m.role, Role::Daemon), Some(Role::Mobile));
        for i in 0..3u8 {
            let env = is.seal(inner::STREAM, &[i; 10]).unwrap();
            assert_eq!(ro.open(&env).unwrap(), (inner::STREAM, vec![i; 10]));
            let back = rs.seal(inner::STREAM, &[i + 1; 3]).unwrap();
            assert_eq!(io.open(&back).unwrap(), (inner::STREAM, vec![i + 1; 3]));
        }
        let c = is.seal_close("bye").unwrap();
        assert_eq!(ro.open(&c).unwrap(), (inner::CLOSE, b"bye".to_vec()));
        assert_eq!(ro.received(), 4);
        assert_eq!(is.sent(), 4);
    }

    #[test]
    fn snow_public_equals_noise_key() {
        // The responder sees the static key snow derived from the seed: it must be the
        // Roster's noiseKey (x25519-dalek), or no member would ever be found.
        let r = ring();
        let id = r.chain.ring_id();
        let (_, hs1) = Initiator::start(&r.desk, id, &r.member(&r.daemon), 1).unwrap();
        let hello = read_hello(&r.daemon, id, &r.desk.sign_key(), r.chain.head(), &hs1).unwrap();
        assert_eq!(hello.member().noise_key, r.desk.noise_key());
        assert_eq!(hello.member().role, Role::Desktop);
        assert_eq!(hello.ts(), 1);
        assert!(PATTERN.parse::<NoiseParams>().is_ok());
    }

    #[test]
    fn header_refusals() {
        let h = Header {
            kind: Kind::Data,
            sid: [9; 16],
            n: 1 << 40,
        };
        let enc = h.encode();
        assert_eq!(Header::parse(&enc).unwrap(), (h, &[][..]));
        assert!(Header::parse(&enc[..25]).is_err());
        for ver in [0u8, 2, 0xff] {
            let mut bad = enc;
            bad[0] = ver;
            assert_eq!(
                Header::parse(&bad).err(),
                Some(NoiseError::Header("unknown version"))
            );
        }
        let mut bad = enc;
        bad[1] = 4;
        assert!(Header::parse(&bad).is_err());
        let mut bad = enc;
        bad[1] = 0;
        assert!(Header::parse(&bad).is_err());
        let mut hs = enc;
        hs[1] = Kind::Hs1 as u8;
        assert!(Header::parse(&hs).is_err(), "handshake with n != 0");
        assert!(Header::parse(&vec![1u8; MAX_ENVELOPE_PAYLOAD + 1]).is_err());
    }

    #[test]
    fn chunks_fill_max_payload() {
        let r = ring();
        let ((mut is, _), (_, mut ro), _) = r.pair(&r.desk);
        let data = vec![7u8; MAX_STREAM_CHUNK * 2 + 5];
        let envs: Vec<_> = data
            .chunks(MAX_STREAM_CHUNK)
            .map(|c| is.seal(inner::STREAM, c).unwrap())
            .collect();
        assert_eq!(envs.len(), 3);
        assert_eq!(envs[0].len(), MAX_ENVELOPE_PAYLOAD);
        assert_eq!(envs[2].len(), HEADER_LEN + 1 + 5 + TAG_LEN);
        let mut got = Vec::new();
        for e in &envs {
            got.extend(ro.open(e).unwrap().1);
        }
        assert_eq!(got, data);
        assert!(is
            .seal(inner::STREAM, &vec![0; MAX_STREAM_CHUNK + 1])
            .is_err());
    }

    #[test]
    fn bit_flip_kills() {
        let r = ring();
        let ((mut is, _), (_, mut ro), _) = r.pair(&r.mobile);
        let mut env = is.seal(inner::STREAM, b"secret").unwrap();
        let last = env.len() - 1;
        env[last] ^= 1;
        assert_eq!(ro.open(&env), Err(NoiseError::Crypto));
        // Dead: even the genuine next message is refused.
        let next = is.seal(inner::STREAM, b"x").unwrap();
        assert_eq!(ro.open(&next), Err(NoiseError::Dead));
    }

    #[test]
    fn replay_kills() {
        let r = ring();
        let ((mut is, _), (_, mut ro), _) = r.pair(&r.mobile);
        let a = is.seal(inner::STREAM, b"a").unwrap();
        ro.open(&a).unwrap();
        assert_eq!(
            ro.open(&a),
            Err(NoiseError::OutOfOrder {
                expected: 1,
                got: 0
            })
        );
        assert_eq!(
            ro.open(&is.seal(inner::STREAM, b"b").unwrap()),
            Err(NoiseError::Dead)
        );
    }

    #[test]
    fn reorder_kills() {
        let r = ring();
        let ((mut is, _), (_, mut ro), _) = r.pair(&r.mobile);
        let a = is.seal(inner::STREAM, b"a").unwrap();
        let b = is.seal(inner::STREAM, b"b").unwrap();
        assert!(matches!(ro.open(&b), Err(NoiseError::OutOfOrder { .. })));
        assert_eq!(ro.open(&a), Err(NoiseError::Dead));
        // A forged n (the nonce is authenticated) fails too.
        let ((mut is, _), (_, mut ro), _) = r.pair(&r.mobile);
        let mut a = is.seal(inner::STREAM, b"a").unwrap();
        a[25] = 1;
        let _ = is.seal(inner::STREAM, b"b").unwrap();
        assert!(ro.open(&a).is_err());
    }

    #[test]
    fn wrong_sid_dropped() {
        let r = ring();
        let ((mut is, _), (_, mut ro), _) = r.pair(&r.mobile);
        let mut env = is.seal(inner::STREAM, b"a").unwrap();
        env[2] ^= 1;
        assert_eq!(ro.open(&env), Err(NoiseError::WrongSession));
        assert_eq!(
            ro.open(b"junk"),
            Err(NoiseError::Header("shorter than the header"))
        );
        // Not dead: the session goes on.
        env[2] ^= 1;
        assert_eq!(ro.open(&env).unwrap().1, b"a");
    }

    #[test]
    fn prologue_binds_sign_keys() {
        let r = ring();
        let id = r.chain.ring_id();
        let (_, hs1) = Initiator::start(&r.mobile, id, &r.member(&r.daemon), 1).unwrap();
        // The Relay claims another sender: the prologue differs and decryption fails.
        assert_eq!(
            read_hello(&r.daemon, id, &r.desk.sign_key(), r.chain.head(), &hs1).err(),
            Some(NoiseError::Crypto)
        );
        // Another Ring id fails the same way.
        let other = RingId::derive(&r.mobile.sign_key());
        assert!(read_hello(
            &r.daemon,
            &other,
            &r.mobile.sign_key(),
            r.chain.head(),
            &hs1
        )
        .is_err());
        // A member's noise key under a non-member's sign key is unknown. A stranger whose
        // Relay name matches its prologue still is not in the head.
        let stranger = DeviceKeys::from_seeds(&[11; 32], &[12; 32]);
        let (_, hs1) = Initiator::start(&stranger, id, &r.member(&r.daemon), 1).unwrap();
        assert_eq!(
            read_hello(&r.daemon, id, &stranger.sign_key(), r.chain.head(), &hs1).err(),
            Some(NoiseError::UnknownPeer)
        );
        // A message to another responder does not decrypt.
        let (_, hs1) = Initiator::start(&r.mobile, id, &r.member(&r.desk), 1).unwrap();
        assert!(read_hello(&r.daemon, id, &r.mobile.sign_key(), r.chain.head(), &hs1).is_err());
    }

    #[test]
    fn hs1_ts_must_grow() {
        let mut f = Freshness::default();
        let k = DeviceKeys::from_seeds(&[1; 32], &[1; 32]).sign_key();
        assert!(f.fresh(&k, 5));
        f.accept(k, 5);
        assert!(!f.fresh(&k, 5));
        assert!(!f.fresh(&k, 4));
        assert!(f.fresh(&k, 6));
        // An initiator never repeats a ts, even if its clock does.
        let mut mine = Freshness::default();
        assert_eq!(mine.next(k, 100), 100);
        assert_eq!(mine.next(k, 100), 101);
        assert_eq!(mine.next(k, 50), 102);
        assert_eq!(mine.next(k, 500), 500);
    }

    /// The ML-KEM half of the handshake.
    mod kem_half {
        use super::*;
        use serde_json::Value;

        fn hello(r: &Ring, from: &DeviceKeys, ts: u64) -> (Initiator, Vec<u8>) {
            Initiator::start(from, r.chain.ring_id(), &r.member(&r.daemon), ts).unwrap()
        }

        fn read(r: &Ring, from: &DeviceKeys, hs1: &[u8]) -> Result<Hello, NoiseError> {
            read_hello(
                &r.daemon,
                r.chain.ring_id(),
                &from.sign_key(),
                r.chain.head(),
                hs1,
            )
        }

        #[test]
        fn handshake_and_data_sizes() {
            let r = ring();
            let (_, hs1) = hello(&r, &r.mobile, 7);
            assert_eq!(
                hs1.len(),
                HEADER_LEN + EK_LEN + HS1_NOISE_OVERHEAD + br#"{"ts":7}"#.len()
            );
            let (_, hs2) = read(&r, &r.mobile, &hs1).unwrap().accept().unwrap();
            assert_eq!(
                hs2.len(),
                HEADER_LEN + CT_LEN + HS2_NOISE_OVERHEAD + br#"{"ok":true}"#.len()
            );
            for from in [&r.mobile, &r.desk] {
                let ((mut is, _), _, _) = r.pair(from);
                let full = is.seal(inner::STREAM, &vec![0; MAX_STREAM_CHUNK]).unwrap();
                assert_eq!(full.len(), MAX_ENVELOPE_PAYLOAD);
            }
        }

        #[test]
        fn every_attempt_is_fresh() {
            let r = ring();
            let (a, ha) = hello(&r, &r.mobile, 1);
            let (b, hb) = hello(&r, &r.mobile, 1);
            assert_ne!(a.sid(), b.sid());
            let ek = |h: &[u8]| h[HEADER_LEN..HEADER_LEN + EK_LEN].to_vec();
            assert_ne!(ek(&ha), ek(&hb));
            assert_ne!(
                ha[HEADER_LEN + EK_LEN..][..32],
                hb[HEADER_LEN + EK_LEN..][..32]
            );
        }

        #[test]
        fn a_refusal_carries_the_ciphertext_and_is_authenticated() {
            let r = ring();
            let id = r.chain.ring_id();
            let (mut i, hs1) = Initiator::start(&r.daemon, id, &r.member(&r.desk), 1).unwrap();
            let hello =
                read_hello(&r.desk, id, &r.daemon.sign_key(), r.chain.head(), &hs1).unwrap();
            assert_eq!(session_role(hello.member().role, Role::Desktop), None);
            let hs2 = hello.refuse("forbidden").unwrap();
            let body = br#"{"ok":false,"error":"forbidden"}"#;
            assert_eq!(
                hs2.len(),
                HEADER_LEN + CT_LEN + HS2_NOISE_OVERHEAD + body.len()
            );
            // A refusal with an altered ciphertext is not a refusal: it fails its tag.
            let mut bad = hs2.clone();
            bad[HEADER_LEN + 5] ^= 1;
            let (mut j, hs1b) = Initiator::start(&r.daemon, id, &r.member(&r.desk), 2).unwrap();
            let hb = read_hello(&r.desk, id, &r.daemon.sign_key(), r.chain.head(), &hs1b).unwrap();
            let mut bad_b = hb.refuse("forbidden").unwrap();
            bad_b[HEADER_LEN + 5] ^= 1;
            assert_eq!(j.finish(&bad_b).err(), Some(NoiseError::Crypto));
            assert_eq!(
                i.finish(&hs2).err(),
                Some(NoiseError::Refused("forbidden".into()))
            );
            assert_eq!(i.finish(&hs2).err(), Some(NoiseError::Dead));
            // Never a refusal longer than an initiator takes.
            let (_, hs1c) = Initiator::start(&r.daemon, id, &r.member(&r.desk), 3).unwrap();
            let hc = read_hello(&r.desk, id, &r.daemon.sign_key(), r.chain.head(), &hs1c).unwrap();
            assert!(matches!(
                hc.refuse(&"x".repeat(MAX_HS_PAYLOAD)),
                Err(NoiseError::Payload(_))
            ));
        }

        #[test]
        fn widths_are_strict() {
            let r = ring();
            let (_, hs1) = hello(&r, &r.mobile, 7);
            let min = HEADER_LEN + EK_LEN + HS1_NOISE_OVERHEAD + MIN_HS_PAYLOAD;
            let max = HEADER_LEN + EK_LEN + HS1_NOISE_OVERHEAD + MAX_HS_PAYLOAD;
            let mut short = hs1.clone();
            short.truncate(min - 1);
            assert_eq!(
                read(&r, &r.mobile, &short).err(),
                Some(NoiseError::Header("handshake too short"))
            );
            let mut long = hs1.clone();
            long.resize(max + 1, 0);
            assert_eq!(
                read(&r, &r.mobile, &long).err(),
                Some(NoiseError::Header("handshake too long"))
            );
            // In range but shifted (a byte missing from or added to ek): the split is the only
            // reading, and the handshake fails.
            let mut missing = hs1.clone();
            missing.remove(HEADER_LEN + 100);
            assert!(read(&r, &r.mobile, &missing).is_err());
            let mut extra = hs1.clone();
            extra.insert(HEADER_LEN + 100, 0);
            assert!(read(&r, &r.mobile, &extra).is_err());
            // An answer of the wrong width is not this handshake's answer: still waiting.
            let (mut i, hs1) = hello(&r, &r.mobile, 8);
            let (_, hs2) = read(&r, &r.mobile, &hs1).unwrap().accept().unwrap();
            let hmin = HEADER_LEN + CT_LEN + HS2_NOISE_OVERHEAD + MIN_HS_PAYLOAD;
            let hmax = HEADER_LEN + CT_LEN + HS2_NOISE_OVERHEAD + MAX_HS_PAYLOAD;
            let mut short = hs2.clone();
            short.truncate(hmin - 1);
            assert_eq!(
                i.finish(&short).err(),
                Some(NoiseError::Header("handshake too short"))
            );
            let mut long = hs2.clone();
            long.resize(hmax + 1, 0);
            assert_eq!(
                i.finish(&long).err(),
                Some(NoiseError::Header("handshake too long"))
            );
            assert!(i.finish(&hs2).is_ok());
            // In range but shifted: refused (Header if the shifted ephemeral is unusable, else the
            // tag fails), never a session.
            let (mut i, hs1) = hello(&r, &r.mobile, 9);
            let (_, hs2) = read(&r, &r.mobile, &hs1).unwrap().accept().unwrap();
            let mut missing = hs2.clone();
            missing.remove(HEADER_LEN + 7);
            assert!(i.finish(&missing).is_err());
        }

        #[test]
        fn unusable_ephemeral_keys_are_refused_before_any_state() {
            let r = ring();
            for bad_e in NoiseKey::refused_examples() {
                let (_, hs1) = hello(&r, &r.mobile, 7);
                let mut h = hs1.clone();
                h[HEADER_LEN + EK_LEN..][..32].copy_from_slice(&bad_e);
                assert_eq!(
                    read(&r, &r.mobile, &h).err(),
                    Some(NoiseError::Header("unusable ephemeral key"))
                );
                let (mut i, hs1) = hello(&r, &r.mobile, 8);
                let (_, hs2) = read(&r, &r.mobile, &hs1).unwrap().accept().unwrap();
                let mut h = hs2.clone();
                h[HEADER_LEN + CT_LEN..][..32].copy_from_slice(&bad_e);
                assert_eq!(
                    i.finish(&h).err(),
                    Some(NoiseError::Header("unusable ephemeral key"))
                );
                // Refused before decapsulating: the genuine answer still completes.
                assert!(i.finish(&hs2).is_ok());
            }
        }

        #[test]
        fn an_encapsulation_key_failing_the_fips_check_gets_no_answer() {
            let r = ring();
            let id = r.chain.ring_id();
            let path = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/testdata/ring/mlkem768-acvp.json"
            );
            let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            let bad = v["groups"]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g["function"] == "encapsulationKeyCheck")
                .unwrap()["tests"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["testPassed"] == false)
                .unwrap()["ek"]
                .as_str()
                .unwrap()
                .to_string();
            let ek: [u8; EK_LEN] = unhex(&bad).try_into().unwrap();
            for answer in ["accept", "refuse"] {
                let (_, hs1) = Initiator::start_announcing_for_testing_only(
                    &r.mobile,
                    id,
                    &r.member(&r.daemon),
                    7,
                    Box::new(ek),
                )
                .unwrap();
                // HS1 itself authenticates (the key's hash is in the prologue) ...
                let hello = read(&r, &r.mobile, &hs1).unwrap();
                // ... but no answer can be made to it.
                let res = match answer {
                    "accept" => hello.accept().map(|_| ()),
                    _ => hello.refuse("forbidden").map(|_| ()),
                };
                assert_eq!(res.err(), Some(NoiseError::Crypto));
            }
        }

        #[test]
        fn swapped_or_altered_ciphertext_fails_the_handshake() {
            let r = ring();
            let (mut a, ha) = hello(&r, &r.mobile, 1);
            let (mut b, hb) = hello(&r, &r.mobile, 2);
            let (_, a2) = read(&r, &r.mobile, &ha).unwrap().accept().unwrap();
            let (_, b2) = read(&r, &r.mobile, &hb).unwrap().accept().unwrap();
            // b's ciphertext in a's answer.
            let mut swapped = a2.clone();
            swapped[HEADER_LEN..HEADER_LEN + CT_LEN].copy_from_slice(&b2[HEADER_LEN..][..CT_LEN]);
            assert_eq!(a.finish(&swapped).err(), Some(NoiseError::Crypto));
            assert_eq!(a.finish(&a2).err(), Some(NoiseError::Dead));
            let mut flipped = b2.clone();
            flipped[HEADER_LEN + CT_LEN - 1] ^= 0x80;
            assert_eq!(b.finish(&flipped).err(), Some(NoiseError::Crypto));
        }

        #[test]
        fn an_abandoned_initiator_is_dead() {
            let r = ring();
            let (mut i, hs1) = hello(&r, &r.mobile, 1);
            let (_, hs2) = read(&r, &r.mobile, &hs1).unwrap().accept().unwrap();
            i.abandon();
            assert_eq!(i.finish(&hs2).err(), Some(NoiseError::Dead));
        }

        fn unhex(s: &str) -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }

        fn hex(b: &[u8]) -> String {
            b.iter().map(|x| format!("{x:02x}")).collect()
        }

        /// The golden transcript (`testdata/ring/sessions.json`): every random input fixed, the
        /// KEM material from the NIST ACVP ML-KEM-768 encapDecap vector tcId 26.
        mod golden {
            use super::*;
            use zeroize::Zeroizing;

            const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/ring/sessions.json");
            const SID: Sid = [0x5a; SID_LEN];
            const TS: u64 = 1_767_225_600_000;
            const INITIATOR_E: [u8; 32] = [0x61; 32];
            const RESPONDER_E: [u8; 32] = [0x62; 32];
            const ACVP_TC: u64 = 26;

            struct Acvp {
                ek: Vec<u8>,
                dk: Vec<u8>,
                c: Vec<u8>,
                k: Vec<u8>,
            }

            fn acvp() -> Acvp {
                let path = concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/testdata/ring/mlkem768-acvp.json"
                );
                let v: Value =
                    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
                let t = v["groups"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|g| g["function"] == "encapsulation")
                    .unwrap()["tests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|t| t["tcId"] == ACVP_TC)
                    .unwrap()
                    .clone();
                let f = |k: &str| unhex(t[k].as_str().unwrap());
                Acvp {
                    ek: f("ek"),
                    dk: f("dk"),
                    c: f("c"),
                    k: f("k"),
                }
            }

            fn transcript() -> Value {
                let r = ring();
                let id = r.chain.ring_id();
                let a = acvp();
                let daemon = r.member(&r.daemon);
                let ek: [u8; EK_LEN] = a.ek.clone().try_into().unwrap();
                let kem = (KemKey::from_raw(&a.dk).unwrap(), Box::new(ek));
                let (mut i, hs1) =
                    Initiator::start_with(&r.mobile, id, &daemon, TS, SID, kem, Some(&INITIATOR_E))
                        .unwrap();
                let fixed = |ek: &[u8; EK_LEN]| {
                    assert_eq!(&ek[..], &a.ek[..]);
                    let c: [u8; CT_LEN] = a.c.clone().try_into().unwrap();
                    let k: [u8; kem::SS_LEN] = a.k.clone().try_into().unwrap();
                    Ok((Box::new(c), Zeroizing::new(k)))
                };
                let hello = |hs1: &[u8]| {
                    read_hello_with(
                        &r.daemon,
                        id,
                        &r.mobile.sign_key(),
                        r.chain.head(),
                        hs1,
                        Some(&RESPONDER_E),
                    )
                    .unwrap()
                };
                let refused = hello(&hs1).refuse_with("forbidden", &fixed).unwrap();
                let (rs, hs2) = hello(&hs1).accept_with(&fixed).unwrap();
                let is = i.finish(&hs2).unwrap();
                let ((mut is, mut io), (mut rs, mut ro)) = (is.split(), rs.split());
                let mut data = Vec::new();
                for (from, body) in [("initiator", "ping"), ("responder", "pong")] {
                    let (s, o) = if from == "initiator" {
                        (&mut is, &mut ro)
                    } else {
                        (&mut rs, &mut io)
                    };
                    let env = s.seal(inner::STREAM, body.as_bytes()).unwrap();
                    assert_eq!(
                        o.open(&env).unwrap(),
                        (inner::STREAM, body.as_bytes().to_vec())
                    );
                    data.push(json!({"from": from, "inner": inner::STREAM, "body": body, "envHex": hex(&env)}));
                }
                let close = is.seal_close("bye").unwrap();
                assert_eq!(ro.open(&close).unwrap(), (inner::CLOSE, b"bye".to_vec()));
                data.push(json!({"from": "initiator", "inner": inner::CLOSE, "body": "bye", "envHex": hex(&close)}));
                let c: [u8; CT_LEN] = a.c.clone().try_into().unwrap();
                let k: [u8; kem::SS_LEN] = a.k.clone().try_into().unwrap();
                let eh = kem::ek_hash(&ek);
                json!({
                    "description": "Golden session handshake (SESSIONS.md section 5): every random input fixed (session id, Noise ephemeral secrets, and the ML-KEM key pair and encapsulation from the NIST ACVP vector named in kem.acvp). Devices are DeviceKeys::from_seeds(signSeed, noiseSeed); the Roster is genesis by a Desktop (seeds 01/02) at version 1, then the Daemon and the Mobile at version 2. HS1, the accepting HS2, the refusing HS2 to the same HS1, then DATA. Regenerate with `cargo test -p ottiri-protocol --features relay-client --lib -- --ignored bless_session_golden`.",
                    "pattern": PATTERN,
                    "kem": {
                        "acvp": format!("mlkem768-acvp.json, encapsulation tcId {ACVP_TC} (ek, dk, c, k)"),
                        "ekSha256Hex": hex(&eh),
                        "pskHex": hex(&kem::session_psk(&k, &eh, &c)[..]),
                    },
                    "prologueHex": hex(&prologue(id, &r.mobile.sign_key(), &r.daemon.sign_key(), &SID, &eh)),
                    "ringId": id.to_string(),
                    "initiator": {"role": "mobile", "signSeedHex": hex(&[5; 32]), "noiseSeedHex": hex(&[6; 32]), "signKey": r.mobile.sign_key().to_string(), "ephemeralSecretHex": hex(&INITIATOR_E)},
                    "responder": {"role": "daemon", "signSeedHex": hex(&[3; 32]), "noiseSeedHex": hex(&[4; 32]), "signKey": r.daemon.sign_key().to_string(), "ephemeralSecretHex": hex(&RESPONDER_E)},
                    "sidHex": hex(&SID),
                    "ts": TS,
                    "hs1Hex": hex(&hs1),
                    "hs2AcceptHex": hex(&hs2),
                    "hs2RefuseHex": hex(&refused),
                    "data": data,
                })
            }

            use serde_json::json;

            #[test]
            fn session_golden_matches_testdata() {
                let want: Value =
                    serde_json::from_str(&std::fs::read_to_string(PATH).unwrap()).unwrap();
                assert_eq!(
                    transcript(),
                    want,
                    "regenerate with bless_session_golden if intended"
                );
                // The golden answer opens with the golden key and nothing else: replayed onto
                // an initiator with another KEM key, it fails.
                let r = ring();
                let (mut other, _) = Initiator::start_with(
                    &r.mobile,
                    r.chain.ring_id(),
                    &r.member(&r.daemon),
                    TS,
                    SID,
                    KemKey::generate().unwrap(),
                    Some(&INITIATOR_E),
                )
                .unwrap();
                let hs2 = unhex(want["hs2AcceptHex"].as_str().unwrap());
                assert_eq!(other.finish(&hs2).err(), Some(NoiseError::Crypto));
            }

            #[test]
            #[ignore]
            fn bless_session_golden() {
                let mut s = serde_json::to_string_pretty(&transcript()).unwrap();
                s.push('\n');
                std::fs::write(PATH, s).unwrap();
            }
        }
    }

    #[test]
    fn refusal_reaches_the_initiator() {
        let r = ring();
        let id = r.chain.ring_id();
        // A Daemon-role peer opening a session (it never should) is refused.
        let (mut i, hs1) = Initiator::start(&r.daemon, id, &r.member(&r.desk), 1).unwrap();
        let hello = read_hello(&r.desk, id, &r.daemon.sign_key(), r.chain.head(), &hs1).unwrap();
        assert_eq!(session_role(hello.member().role, Role::Desktop), None);
        let hs2 = hello.refuse("forbidden").unwrap();
        assert_eq!(
            i.finish(&hs2).err(),
            Some(NoiseError::Refused("forbidden".into()))
        );
        assert_eq!(i.finish(&hs2).err(), Some(NoiseError::Dead));
        // An answer for another sid leaves the initiator waiting.
        let (mut i, hs1) = Initiator::start(&r.mobile, id, &r.member(&r.daemon), 1).unwrap();
        let (_, other) = Initiator::start(&r.mobile, id, &r.member(&r.daemon), 2).unwrap();
        let hello2 =
            read_hello(&r.daemon, id, &r.mobile.sign_key(), r.chain.head(), &other).unwrap();
        let (_, hs2) = hello2.accept().unwrap();
        assert_eq!(i.finish(&hs2).err(), Some(NoiseError::WrongSession));
        let hello = read_hello(&r.daemon, id, &r.mobile.sign_key(), r.chain.head(), &hs1).unwrap();
        let (_, hs2) = hello.accept().unwrap();
        assert!(i.finish(&hs2).is_ok());
    }

    /// ADR-0012 "Daemons meet as Peers": every pair of roles. A Daemon reaches only a
    /// Daemon; a Desktop or Mobile responder never maps anything to `Daemon`, and no
    /// Desktop or Mobile initiator is ever mapped to `Daemon` by anyone.
    #[test]
    fn session_role_table() {
        use Role::*;
        let all = [Desktop, Daemon, Mobile];
        for peer in all {
            for me in all {
                let want = match (peer, me) {
                    (Daemon, Daemon) => Some(Daemon),
                    (Daemon, _) => None,
                    (p, _) => Some(p),
                };
                assert_eq!(session_role(peer, me), want, "{peer:?} -> {me:?}");
                assert_eq!(may_open(me, peer), me != Daemon || peer == Daemon);
                // Never `Daemon` for an ordinary role, and never `Daemon` on a responder that
                // is not one.
                if peer != Daemon || me != Daemon {
                    assert_ne!(session_role(peer, me), Some(Daemon));
                }
                // What a Daemon may open, a responder of that role takes.
                if may_open(me, peer) && me == Daemon {
                    assert_eq!(session_role(me, peer), Some(Daemon));
                }
            }
        }
    }

    /// A Daemon's first message to another Daemon is read and answered with
    /// a session whose responder maps it to `Daemon`; the same message to a Desktop is
    /// refused.
    #[test]
    fn daemon_to_daemon_handshake() {
        let r = ring();
        let id = r.chain.ring_id();
        let other = DeviceKeys::from_seeds(&[7; 32], &[8; 32]);
        let v3 = testing::enroll(
            r.chain.head(),
            &r.desk,
            3,
            &[("other", Role::Daemon, &other)],
        );
        let mut heads = r.chain.versions().to_vec();
        heads.push(v3);
        let chain = RosterChain::from_chain(heads).unwrap();
        {
            let member = chain.head().member(&r.daemon.sign_key()).unwrap().clone();
            let (mut i, hs1) = Initiator::start(&other, id, &member, 7).unwrap();
            let hello = read_hello(&r.daemon, id, &other.sign_key(), chain.head(), &hs1).unwrap();
            assert_eq!(
                session_role(hello.member().role, Role::Daemon),
                Some(Role::Daemon)
            );
            let (rs, hs2) = hello.accept().unwrap();
            let is = i.finish(&hs2).unwrap();
            assert_eq!(is.sid(), rs.sid());
            let desk = chain.head().member(&r.desk.sign_key()).unwrap().clone();
            let (_, hs1) = Initiator::start(&other, id, &desk, 8).unwrap();
            let hello = read_hello(&r.desk, id, &other.sign_key(), chain.head(), &hs1).unwrap();
            assert_eq!(session_role(hello.member().role, Role::Desktop), None);
        }
    }
}
