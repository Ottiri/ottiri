//! Test vectors for other implementations (the Relay Worker): fixed seeds and timestamps, so
//! every file under `testdata/ring/` is reproducible (Ed25519 signatures are deterministic).
//! Regenerate with
//! `cargo test -p ottiri-protocol --all-features --test ring_vectors -- --ignored bless_ring_vectors`.

use curve25519_dalek::edwards::CompressedEdwardsY;
use curve25519_dalek::scalar::{clamp_integer, Scalar};
use ed25519_dalek::Verifier as _;
use ottiri_protocol::notice::{Notice, NoticeKind};
use ottiri_protocol::ring::entitlement::{
    decode_entitlement, entitlement_kid, sign_entitlement, verify_entitlement, EntitlementError,
    GatewayKeys, Tier,
};
use ottiri_protocol::ring::membership::RosterChange;
use ottiri_protocol::ring::push::{
    self, check_fresh, collapse_id, PushAgent, PushError, PushPayload, PushStatus,
};
use ottiri_protocol::ring::relay::wire::{
    auth_message, decode_client, decode_relay, ByeReason, ClientFrame, ErrorCode, Presence,
    RelayFrame, WireError,
};
use ottiri_protocol::ring::url::RelayUrl;
use ottiri_protocol::ring::{
    b64, testing, verify, DeviceKeys, Member, NoiseKey, RingId, Role, Roster, RosterChain, SignKey,
    Signature, SignedRoster, Signer, ROSTER_CONTEXT,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::collections::BTreeMap;
use std::path::PathBuf;

const T0: u64 = 1_767_225_600; // 2026-01-01T00:00:00Z
const RELAY: &str = "wss://relay.example.com";

struct Dev {
    name: &'static str,
    role: Role,
    sign_seed: [u8; 32],
    noise_seed: [u8; 32],
}

const DEVS: &[Dev] = &[
    Dev {
        name: "desktop",
        role: Role::Desktop,
        sign_seed: [0x11; 32],
        noise_seed: [0x12; 32],
    },
    Dev {
        name: "desktop-2",
        role: Role::Desktop,
        sign_seed: [0x21; 32],
        noise_seed: [0x22; 32],
    },
    Dev {
        name: "daemon",
        role: Role::Daemon,
        sign_seed: [0x31; 32],
        noise_seed: [0x32; 32],
    },
    Dev {
        name: "mobile",
        role: Role::Mobile,
        sign_seed: [0x41; 32],
        noise_seed: [0x42; 32],
    },
    Dev {
        name: "stranger",
        role: Role::Desktop,
        sign_seed: [0x51; 32],
        noise_seed: [0x52; 32],
    },
    Dev {
        name: "daemon-2",
        role: Role::Daemon,
        sign_seed: [0x61; 32],
        noise_seed: [0x62; 32],
    },
];

fn dev(i: usize) -> DeviceKeys {
    DeviceKeys::from_seeds(&DEVS[i].sign_seed, &DEVS[i].noise_seed)
}

fn member(i: usize, at: u64) -> Member {
    let k = dev(i);
    Member::new(DEVS[i].name, DEVS[i].role, k.sign_key(), k.noise_key(), at)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// v1 by the desktop, with its daemon and the computer desktop-2 and daemon-2; v2 adds the
/// mobile; v3, signed by desktop-2, removes it.
fn chain() -> Vec<SignedRoster> {
    let [a, a2, d, m, _, d2] = [0, 1, 2, 3, 4, 5].map(dev);
    let v1 = testing::genesis(
        RELAY,
        T0,
        &[
            &[("desktop", Role::Desktop, &a), ("daemon", Role::Daemon, &d)],
            &[
                ("desktop-2", Role::Desktop, &a2),
                ("daemon-2", Role::Daemon, &d2),
            ],
        ],
    );
    let v2 = testing::enroll(&v1, &a, T0 + 60, &[("mobile", Role::Mobile, &m)]);
    let v3 = testing::remove(&v2, &a2, T0 + 120, &m.sign_key());
    vec![v1, v2, v3]
}

/// The token of a version after `prev`, signed by `by` with no checks at all.
fn raw_next(prev: &SignedRoster, by: &dyn Signer, edit: impl FnOnce(&mut Roster)) -> String {
    let mut r = prev.roster().clone();
    r.version += 1;
    r.prev = Some(prev.hash());
    r.signed_by = by.sign_key();
    r.issued_at += 60;
    if let Some(proofs) = r.membership.proofs_mut() {
        proofs.clear();
    }
    edit(&mut r);
    sign_raw(&serde_json::to_string(&r).unwrap(), by)
}

fn payload_of(token: &str) -> String {
    let part = token
        .strip_prefix("oro1.")
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    String::from_utf8(b64::decode(part).unwrap()).unwrap()
}

/// A token over `payload` (any bytes) signed by `by`.
fn sign_raw(payload: &str, by: &dyn Signer) -> String {
    let part = b64::encode(payload.as_bytes());
    let mut msg = ROSTER_CONTEXT.as_bytes().to_vec();
    msg.extend_from_slice(part.as_bytes());
    format!("oro1.{part}.{}", b64::encode(&by.sign(&msg).unwrap()))
}

/// The eight Ed25519 points of small order, in their canonical encodings.
const SMALL_ORDER_SIGN_KEYS: [&str; 8] = [
    "0100000000000000000000000000000000000000000000000000000000000000",
    "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000080",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85",
];

/// p = 2^255 − 19, little-endian.
const P_LE: [u8; 32] = [
    0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
];

/// The group order L, little-endian.
const L_LE: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];

fn unhex32(h: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

/// The encoding of y = p + `k` (a non-canonical y), with the sign bit `sign`.
fn y_plus_p(k: u8, sign: bool) -> [u8; 32] {
    let mut b = P_LE;
    b[0] += k;
    if sign {
        b[31] |= 0x80;
    }
    b
}

/// The same signature with S + L: the classic malleated copy.
fn malleate(sig: &[u8; 64]) -> [u8; 64] {
    let mut out = *sig;
    let mut carry = 0u16;
    for i in 0..32 {
        let v = out[32 + i] as u16 + L_LE[i] as u16 + carry;
        out[32 + i] = v as u8;
        carry = v >> 8;
    }
    out
}

/// A signature over `msg` by the key of `seed` whose R is the identity point (small order):
/// s = k·a, so the cofactorless equation sB = R + kA holds and a non-strict verifier accepts.
fn small_order_r(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    let a_key = DeviceKeys::from_seeds(seed, &[0; 32]).sign_key();
    let r = unhex32(SMALL_ORDER_SIGN_KEYS[0]);
    let mut h = Sha512::new();
    h.update(r);
    h.update(a_key.as_bytes());
    h.update(msg);
    let k = Scalar::from_bytes_mod_order_wide(&h.finalize().into());
    let expanded: [u8; 64] = Sha512::digest(seed).into();
    let mut lower = [0u8; 32];
    lower.copy_from_slice(&expanded[..32]);
    let a = Scalar::from_bytes_mod_order(clamp_integer(lower));
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r);
    sig[32..].copy_from_slice((k * a).as_bytes());
    // Meaningful only if a non-strict verifier accepts it.
    let vk = ed25519_dalek::VerifyingKey::from_bytes(a_key.as_bytes()).unwrap();
    assert!(vk
        .verify(msg, &ed25519_dalek::Signature::from_bytes(&sig))
        .is_ok());
    sig
}

fn ed25519_json() -> Value {
    let mut keys = Vec::new();
    let mut key = |bytes: [u8; 32], ok: bool, why: &str| {
        assert_eq!(
            SignKey::from_bytes(bytes).is_ok(),
            ok,
            "{why}: {bytes:02x?}"
        );
        keys.push(json!({"key": b64::encode(&bytes), "ok": ok, "why": why}));
    };
    key(*dev(0).sign_key().as_bytes(), true, "an ordinary key");
    for h in SMALL_ORDER_SIGN_KEYS {
        let b = unhex32(h);
        let pt = CompressedEdwardsY(b).decompress().unwrap();
        assert!(pt.is_small_order() && pt.compress().0 == b);
        key(b, false, "small order");
    }
    // Every y >= p (y = p + k, k < 19), with either sign bit.
    for k in 0..19u8 {
        for sign in [false, true] {
            let b = y_plus_p(k, sign);
            match CompressedEdwardsY(b).decompress() {
                None => key(b, false, "non-canonical y, not a point"),
                Some(pt) if pt.is_small_order() => key(b, false, "non-canonical y, small order"),
                Some(_) => key(b, true, "non-canonical y, read mod p: accepted"),
            }
        }
    }
    let not_point = (2u8..)
        .map(|y| {
            let mut b = [0u8; 32];
            b[0] = y;
            b
        })
        .find(|b| CompressedEdwardsY(*b).decompress().is_none())
        .unwrap();
    key(not_point, false, "not a point");

    let seed = [0x71u8; 32];
    let k = DeviceKeys::from_seeds(&seed, &[0x72; 32]);
    let msg = b"ottiri ed25519 vector";
    let good = k.sign(msg).unwrap();
    let identity = unhex32(SMALL_ORDER_SIGN_KEYS[0]);
    let mut base_r = [0u8; 64];
    base_r[..32]
        .copy_from_slice(curve25519_dalek::constants::ED25519_BASEPOINT_COMPRESSED.as_bytes());
    base_r[32] = 1;
    let sigs: Vec<(&str, [u8; 32], [u8; 64], bool)> = vec![
        ("valid", *k.sign_key().as_bytes(), good, true),
        ("s_plus_l", *k.sign_key().as_bytes(), malleate(&good), false),
        (
            "small_order_r",
            *k.sign_key().as_bytes(),
            small_order_r(&seed, msg),
            false,
        ),
        ("small_order_key", identity, base_r, false),
    ];
    // The identity key with R = B, s = 1 passes the cofactorless equation for any message.
    assert!(ed25519_dalek::VerifyingKey::from_bytes(&identity)
        .unwrap()
        .verify(msg, &ed25519_dalek::Signature::from_bytes(&base_r))
        .is_ok());
    let signatures: Vec<Value> = sigs
        .into_iter()
        .map(|(name, key, sig, ok)| {
            let strict = ed25519_dalek::VerifyingKey::from_bytes(&key)
                .map(|vk| {
                    vk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig))
                        .is_ok()
                })
                .unwrap_or(false);
            assert_eq!(strict, ok, "{name}");
            json!({
                "name": name,
                "key": b64::encode(&key),
                "message": String::from_utf8(msg.to_vec()).unwrap(),
                "sig": b64::encode(&sig),
                "ok": ok,
            })
        })
        .collect();
    json!({
        "description": "Ed25519 as ed25519-dalek 2.2 verify_strict reads it. signKeys: a key decodes as a point with y taken mod p (a y >= p is accepted, as curve25519-dalek decompresses it) and is refused if it is not a point or is of small order. signatures: S must be canonical (< L), R must decode and not be of small order, the key must not be of small order, the encoded R must equal the canonical encoding of sB - kA, and k = SHA-512(R bytes || key bytes as given || message) mod L.",
        "signKeys": keys,
        "signatures": signatures,
    })
}

fn url_cases() -> (Vec<(&'static str, &'static str)>, Vec<String>) {
    let accept = vec![
        ("wss://relay.example.com", "wss://relay.example.com"),
        ("WSS://Relay.Example.COM/", "wss://relay.example.com"),
        (
            "wss://relay.example.com:443/x/y/",
            "wss://relay.example.com",
        ),
        (
            "wss://relay.example.com:8443",
            "wss://relay.example.com:8443",
        ),
        (
            "wss://relay.self-hosted.example:8443/ottiri",
            "wss://relay.self-hosted.example:8443",
        ),
        (
            "wss://r.example.com/a-b/c_d~e!$&'()*+,;=:",
            "wss://r.example.com",
        ),
        ("ws://127.0.0.1:80", "ws://127.0.0.1"),
        ("ws://127.0.0.1:8787", "ws://127.0.0.1:8787"),
        ("ws://127.255.0.9", "ws://127.255.0.9"),
        ("ws://localhost:1", "ws://localhost:1"),
        ("ws://LOCALHOST", "ws://localhost"),
        ("ws://[::1]:9000", "ws://[::1]:9000"),
        ("ws://[0:0:0:0:0:0:0:1]", "ws://[::1]"),
        ("ws://[0:0:0:0:0:0:0:1]:80", "ws://[::1]"),
        ("wss://[2001:DB8::1]", "wss://[2001:db8::1]"),
        (
            "wss://[2001:db8:0:0:1:0:0:1]:443",
            "wss://[2001:db8::1:0:0:1]",
        ),
        ("wss://10.0.0.1", "wss://10.0.0.1"),
        ("wss://xn--bcher-kva.example", "wss://xn--bcher-kva.example"),
    ];
    let mut reject: Vec<String> = [
        "https://relay.example.com",
        "relay.example.com",
        "ws://relay.example.com",
        "ws://10.0.0.1",
        "wss://relay.example.com?x=1",
        "wss://relay.example.com/#f",
        "wss://user@relay.example.com",
        "wss://relay.example.com/%2e%2e",
        "wss://relay.example.com/a/../b",
        "wss://relay.example.com/./b",
        "wss://relay.example.com/a//b",
        "wss://relay.example.com/a b",
        "wss://relay.example.com/a\"b",
        "wss://relay.example.com:0",
        "wss://relay.example.com:0443",
        "wss://relay.example.com:65536",
        "wss://relay.example.com:",
        "wss://relay.example.com:+443",
        "wss://127.1",
        "wss://0x7f.0.0.1",
        "wss://1.2.3.04",
        "wss://1.2.3.256",
        "wss://-bad.example.com",
        "wss://bad-.example.com",
        "wss://bad..example.com",
        "wss://relay.example.com.",
        "wss://bad_host.example.com",
        "wss://réla y.example",
        "wss://[::1",
        "wss://[::ffff:1.2.3.4]",
        "wss://[::1]x",
        "wss://[fe80::1%25eth0]",
        "wss://",
        "wss://a\\b",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    reject.push(format!("wss://{}.example", "a".repeat(64)));
    reject.push(format!("wss://a.example/{}", "x".repeat(600)));
    (accept, reject)
}

fn urls_json() -> Value {
    let ring = RingId::derive(&dev(0).sign_key());
    let (accept, reject) = url_cases();
    json!({
        "description": "Relay URLs (RELAY.md section 5). Each `accept` URL parses, normalizes to `origin`, and its Ring endpoint for `ringId` is `endpoint`; each `reject` URL is refused (`why` is this implementation's reason, for humans).",
        "ringId": ring,
        "accept": accept.iter().map(|(u, o)| {
            let url = RelayUrl::parse(u).unwrap();
            assert_eq!(url.origin(), *o, "{u}");
            json!({"url": u, "origin": o, "endpoint": url.ring_endpoint(&ring)})
        }).collect::<Vec<_>>(),
        "reject": reject.iter().map(|u| {
            let why = RelayUrl::parse(u).expect_err(u).to_string();
            json!({"url": u, "why": why})
        }).collect::<Vec<_>>(),
    })
}

fn keys_json() -> Value {
    let devices: Vec<Value> = DEVS
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let k = dev(i);
            json!({
                "name": d.name,
                "role": d.role,
                "signSeedHex": hex(&d.sign_seed),
                "noiseSeedHex": hex(&d.noise_seed),
                "signKey": k.sign_key(),
                "noiseKey": k.noise_key(),
            })
        })
        .collect();
    json!({
        "ringIdRule": "b64u(SHA-256(\"ottiri-ring-v1\\n\" || signKey))",
        "ringId": RingId::derive(&dev(0).sign_key()),
        "devices": devices,
        "noiseKeyRule": "canonical (u < 2^255-19, high bit clear) and not of small order",
        "noiseKeyRejects": NoiseKey::refused_examples().iter().map(|b| b64::encode(b)).collect::<Vec<_>>(),
    })
}

fn chain_json() -> Value {
    let c = chain();
    json!({
        "description": "v1 by desktop, with daemon, desktop-2 and daemon-2; v2 adds mobile; v3 by desktop-2 removes mobile",
        "versions": c.iter().map(|r| json!({
            "version": r.version(),
            "token": r.token(),
            "payload": payload_of(r.token()),
            "hash": r.hash(),
        })).collect::<Vec<_>>(),
    })
}

fn reject_cases() -> Vec<(String, Vec<String>, String, String)> {
    let c = chain();
    let (v1, v2) = (&c[0], &c[1]);
    let [a, a2, d, m, s, d2] = [0, 1, 2, 3, 4, 5].map(dev);
    let t = |v: &[&SignedRoster]| v.iter().map(|r| r.token().to_string()).collect::<Vec<_>>();
    let mut cases = Vec::new();
    let mut add = |name: &str, trusted: Vec<String>, candidate: String, error: &str| {
        cases.push((name.to_string(), trusted, candidate, error.to_string()));
    };

    let older = testing::computer(RELAY, T0 + 1, &a, &d);
    add("stale", t(&[v1, v2]), older.token().into(), "stale");
    let (head, _) = v2.token().rsplit_once('.').unwrap();
    let mut msg = ROSTER_CONTEXT.as_bytes().to_vec();
    msg.extend_from_slice(head.strip_prefix("oro1.").unwrap().as_bytes());
    let foreign_sig = b64::encode(&s.sign(&msg).unwrap());
    add(
        "forged_signature",
        t(&[v1]),
        format!("{head}.{foreign_sig}"),
        "bad_signature",
    );
    let tampered = payload_of(v2.token()).replace("\"name\":\"mobile\"", "\"name\":\"other\"");
    let sig = v2.token().rsplit_once('.').unwrap().1;
    add(
        "tampered_payload",
        t(&[v1]),
        format!("oro1.{}.{sig}", b64::encode(tampered.as_bytes())),
        "bad_signature",
    );
    add(
        "daemon_signed",
        t(&[v1, v2]),
        raw_next(v2, &d, |_| {}),
        "invalid",
    );
    add(
        "non_member_signer",
        t(&[v1, v2]),
        raw_next(v2, &s, |_| {}),
        "signer_not_member",
    );
    add("gap", t(&[v1]), raw_next(v2, &a, |_| {}), "gap");
    add(
        "prev_mismatch",
        t(&[v1, v2]),
        raw_next(v2, &a, |r| r.prev = Some(v1.hash())),
        "prev_mismatch",
    );
    add(
        "same_version_fork",
        t(&[v1, v2]),
        raw_next(v1, &a, |r| r.issued_at += 1),
        "prev_mismatch",
    );
    add(
        "wrong_ring_id",
        t(&[v1, v2]),
        raw_next(v2, &a, |r| r.ring_id = RingId::derive(&s.sign_key())),
        "ring_mismatch",
    );
    let everyone = [&a, &d, &a2, &d2];
    let mut g = v1.roster().clone();
    g.ring_id = RingId::derive(&a2.sign_key());
    let g = testing::consented(g, &everyone);
    add(
        "genesis_not_self_derived",
        vec![],
        g.sign(&a).unwrap().token().into(),
        "ring_mismatch",
    );
    add(
        "chain_not_from_genesis",
        vec![],
        v2.token().into(),
        "not_genesis",
    );
    let mut g = v2.roster().clone();
    g.version = 1;
    g.prev = None;
    g.signed_by = m.sign_key();
    g.ring_id = RingId::derive(&m.sign_key());
    g.membership.change = RosterChange::Genesis { proofs: vec![] };
    let g = testing::consented(g, &[&a, &d, &a2, &d2, &m]);
    add(
        "genesis_by_mobile",
        vec![],
        g.sign(&m).unwrap().token().into(),
        "signer_not_desktop",
    );
    add(
        "computer_without_its_desktop",
        t(&[v1, v2]),
        raw_next(v2, &a, |r| r.members.retain(|x| x.role != Role::Desktop)),
        "invalid",
    );
    add(
        "duplicate_member_key",
        t(&[v1, v2]),
        raw_next(v2, &a, |r| {
            let mut dup = member(3, T0);
            dup.name = "again".into();
            r.members.push(dup);
        }),
        "invalid",
    );
    add(
        "relay_move",
        t(&[v1, v2]),
        raw_next(v2, &a, |r| r.relay_url = "wss://other.example".into()),
        "invalid",
    );
    let p = payload_of(v1.token());
    add(
        "duplicate_json_key",
        vec![],
        sign_raw(&p.replacen('{', "{\"version\":1,", 1), &a),
        "malformed",
    );
    add(
        "unsafe_integer",
        vec![],
        sign_raw(
            &p.replace(
                &format!("\"issuedAt\":{T0}"),
                "\"issuedAt\":9007199254740992",
            ),
            &a,
        ),
        "invalid",
    );
    add(
        "plain_ws_relay",
        vec![],
        sign_raw(&p.replace(RELAY, "ws://relay.example.com"), &a),
        "invalid",
    );
    add(
        "padded_base64",
        vec![],
        format!("{}=", v1.token()),
        "malformed",
    );
    add(
        "wrong_prefix",
        vec![],
        v1.token().replacen("oro1.", "oro2.", 1),
        "malformed",
    );

    // Strict signatures (section 2): a malleated copy of a genuine token, and a signature
    // with a small-order R that a cofactorless, non-strict verifier accepts.
    let (v1_head, v1_sig) = v1.token().rsplit_once('.').unwrap();
    let v1_sig: [u8; 64] = b64::decode_array(v1_sig).unwrap();
    add(
        "malleated_signature",
        vec![],
        format!("{v1_head}.{}", b64::encode(&malleate(&v1_sig))),
        "bad_signature",
    );
    let mut msg = ROSTER_CONTEXT.as_bytes().to_vec();
    msg.extend_from_slice(v1_head.strip_prefix("oro1.").unwrap().as_bytes());
    add(
        "small_order_r_signature",
        vec![],
        format!(
            "{v1_head}.{}",
            b64::encode(&small_order_r(&DEVS[0].sign_seed, &msg))
        ),
        "bad_signature",
    );

    // Keys a Roster carries are typed fields: an unusable key is `malformed` (section 4.4).
    let with_member = |sign: &str, noise: &str| {
        let extra = format!(
            r#"{{"name":"extra","role":"daemon","signKey":"{sign}","noiseKey":"{noise}","addedAt":{T0}}}"#
        );
        sign_raw(
            &p.replacen("\"members\":[", &format!("\"members\":[{extra},"), 1),
            &a,
        )
    };
    let (dk, dn) = (d.sign_key().to_b64(), d.noise_key().to_b64());
    let identity = b64::encode(&unhex32(SMALL_ORDER_SIGN_KEYS[0]));
    let order8 = b64::encode(&unhex32(SMALL_ORDER_SIGN_KEYS[4]));
    let mut not_point = [0u8; 32];
    not_point[0] = 2;
    assert!(CompressedEdwardsY(not_point).decompress().is_none());
    add(
        "small_order_member_sign_key",
        vec![],
        with_member(&order8, &dn),
        "malformed",
    );
    add(
        "member_sign_key_not_a_point",
        vec![],
        with_member(&b64::encode(&not_point), &dn),
        "malformed",
    );
    add(
        "small_order_noise_key",
        vec![],
        with_member(&dk, &b64::encode(&[0u8; 32])),
        "malformed",
    );
    add(
        "non_canonical_noise_key",
        vec![],
        with_member(&dk, &b64::encode(&P_LE)),
        "malformed",
    );
    add(
        "small_order_signed_by",
        vec![],
        sign_raw(
            &p.replace(
                &format!("\"signedBy\":\"{}\"", a.sign_key()),
                &format!("\"signedBy\":\"{identity}\""),
            ),
            &a,
        ),
        "malformed",
    );

    // JSON lexemes (section 2): only plain non-negative integer literals are integers.
    let issued = format!("\"issuedAt\":{T0}");
    let lexeme = |from: &str, to: &str| sign_raw(&p.replace(from, to), &a);
    for (name, to, error) in [
        ("negative_zero", "\"issuedAt\":-0", "malformed"),
        ("fraction", "\"issuedAt\":1767225600.0", "malformed"),
        ("exponent", "\"issuedAt\":1.7672256e9", "malformed"),
        ("negative", "\"issuedAt\":-1", "malformed"),
        ("u64_max", "\"issuedAt\":18446744073709551615", "invalid"),
        (
            "above_u64",
            "\"issuedAt\":18446744073709551616",
            "malformed",
        ),
    ] {
        add(name, vec![], lexeme(&issued, to), error);
    }
    add(
        "unsupported_format",
        vec![],
        lexeme("\"v\":1,", "\"v\":2,"),
        "invalid",
    );
    add(
        "format_above_u32",
        vec![],
        lexeme("\"v\":1,", "\"v\":4294967296,"),
        "malformed",
    );
    for (name, object) in [
        ("unknown_field", "{"),
        ("unknown_member_field", "\"members\":[{"),
        ("unknown_membership_field", "\"membership\":{"),
    ] {
        let with = format!("{object}\"x\":1,");
        assert!(p.contains(object));
        add(
            name,
            vec![],
            sign_raw(&p.replacen(object, &with, 1), &a),
            "malformed",
        );
    }
    add(
        "lone_surrogate_in_name",
        vec![],
        lexeme("\"name\":\"desktop\"", "\"name\":\"\\udc00\""),
        "malformed",
    );
    let mut bad_utf8 = p.clone().into_bytes();
    let at = p.find("\"desktop\"").unwrap() + 1;
    bad_utf8[at] = 0xff;
    let part = b64::encode(&bad_utf8);
    let mut msg = ROSTER_CONTEXT.as_bytes().to_vec();
    msg.extend_from_slice(part.as_bytes());
    add(
        "invalid_utf8",
        vec![],
        format!("oro1.{part}.{}", b64::encode(&a.sign(&msg).unwrap())),
        "malformed",
    );
    cases
}

/// Genesis tokens that are valid although they look unusual: each must be accepted as a
/// chain of one.
fn accept_cases() -> Vec<(&'static str, String)> {
    let c = chain();
    let ks = [0, 2, 1, 5].map(dev);
    let mut named = c[0].roster().clone();
    named.members[0].name = "desk😀".into();
    let named = testing::consented(named, &ks.each_ref());
    let p = serde_json::to_string(&named).unwrap();
    vec![(
        "escaped_surrogate_pair_in_name",
        sign_raw(&p.replace("desk😀", "desk\\ud83d\\ude00"), &ks[0]),
    )]
}

fn reject_json() -> Value {
    json!({
        "description": "Each candidate must be refused with `error` (the Relay's roster_invalid detail). An empty `trusted` means the candidate is checked as a chain of one, from genesis. Each `accepted` candidate must be accepted as a chain of one.",
        "cases": reject_cases().into_iter().map(|(name, trusted, candidate, error)| json!({
            "name": name, "trusted": trusted, "candidate": candidate, "error": error,
        })).collect::<Vec<_>>(),
        "accepted": accept_cases().into_iter().map(|(name, candidate)| json!({
            "name": name, "candidate": candidate,
        })).collect::<Vec<_>>(),
    })
}

fn auth_json() -> Value {
    let k = dev(2);
    let ring = RingId::derive(&dev(0).sign_key());
    let nonce = b64::encode(&[0x42; 32]);
    let origin = "wss://relay.example.com";
    let msg = auth_message(origin, &ring, &nonce, &k.sign_key());
    let sig = b64::encode(&k.sign(&msg).unwrap());
    json!({
        "origin": origin,
        "ringId": ring,
        "nonce": nonce,
        "signKey": k.sign_key(),
        "message": String::from_utf8(msg).unwrap(),
        "sig": sig,
        "mustNotVerifyFor": [
            {"origin": "wss://other-relay.example", "why": "another origin"},
            {"origin": "wss://relay.example.com:443", "why": "origins are normalized before signing; the default port is dropped"},
        ],
        "origins": [
            ["WSS://Relay.Example.COM:443/some/path/", "wss://relay.example.com"],
            ["wss://relay.example.com:8443", "wss://relay.example.com:8443"],
            ["ws://127.0.0.1:8787", "ws://127.0.0.1:8787"],
            ["ws://[0:0:0:0:0:0:0:1]:80", "ws://[::1]"],
        ],
    })
}

fn frames() -> Vec<(&'static str, String)> {
    let c = chain();
    let (a, d) = (dev(0), dev(2));
    let ring = RingId::derive(&a.sign_key());
    let nonce = b64::encode(&[0x42; 32]);
    let sig = Signature::from_bytes(
        d.sign(&auth_message(RELAY, &ring, &nonce, &d.sign_key()))
            .unwrap(),
    );
    let payload = b64::encode(b"noise message");
    let client = [
        ClientFrame::AuthChain {
            rosters: vec![c[0].token().into(), c[1].token().into()],
        },
        ClientFrame::Auth {
            sign_key: d.sign_key(),
            sig,
            caps: vec![],
        },
        ClientFrame::Env {
            to: a.sign_key(),
            payload: payload.clone(),
        },
        ClientFrame::Bye {
            reason: ByeReason::upgrade(),
        },
        ClientFrame::RosterPut {
            id: 1,
            roster: c[2].token().into(),
        },
        ClientFrame::RosterGet { id: 2, since: 1 },
        ClientFrame::EntitlementPut {
            id: 3,
            token: "oet1.e30.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
        },
        ClientFrame::Ping,
        ClientFrame::State { foreground: true },
        ClientFrame::State { foreground: false },
        ClientFrame::Push {
            id: 4,
            blob: "opb1.k1.AAAA".into(),
            sealed_payload: payload.clone(),
            collapse_id: collapse_id(&d.sign_key()),
        },
    ];
    let presence = Presence {
        sign_key: d.sign_key(),
        online: false,
        last_seen: Some(T0 + 300),
        last_reason: Some("quit".into()),
        foreground: false,
        foreground_until: None,
    };
    let mobile_fg = Presence {
        sign_key: dev(3).sign_key(),
        online: true,
        last_seen: Some(T0 + 250),
        last_reason: None,
        foreground: true,
        foreground_until: Some(T0 * 1000 + 325_000),
    };
    let relay = vec![
        RelayFrame::Challenge {
            v: 1,
            nonce,
            roster_version: 2,
            caps: vec![],
        },
        RelayFrame::Welcome {
            you: d.sign_key(),
            roster_version: 2,
            presence: vec![
                Presence {
                    sign_key: a.sign_key(),
                    online: true,
                    last_seen: Some(T0 + 200),
                    last_reason: None,
                    foreground: false,
                    foreground_until: None,
                },
                presence.clone(),
                mobile_fg.clone(),
            ],
            entitlement: None,
            limited: false,
            caps: vec![],
        },
        RelayFrame::Welcome {
            you: d.sign_key(),
            roster_version: 2,
            presence: vec![],
            entitlement: None,
            limited: true,
            caps: vec![],
        },
        RelayFrame::Welcome {
            you: d.sign_key(),
            roster_version: 2,
            presence: vec![],
            entitlement: None,
            limited: false,
            caps: vec!["foreground".into(), "push".into()],
        },
        RelayFrame::Presence(presence),
        RelayFrame::Presence(mobile_fg),
        RelayFrame::Env {
            from: d.sign_key(),
            payload,
        },
        RelayFrame::Ok { id: 1 },
        RelayFrame::Error {
            code: ErrorCode::RosterInvalid,
            id: Some(1),
            to: None,
            detail: Some("signer_not_desktop".into()),
        },
        RelayFrame::Error {
            code: ErrorCode::Offline,
            id: None,
            to: Some(a.sign_key()),
            detail: None,
        },
        RelayFrame::Roster {
            roster: c[2].token().into(),
        },
        RelayFrame::RosterChain {
            id: 2,
            rosters: vec![c[1].token().into(), c[2].token().into()],
            more: false,
        },
        RelayFrame::Entitlement {
            token: None,
            limited: false,
        },
        RelayFrame::Entitlement {
            token: Some(entitlement_token(T0 + 3600)),
            limited: false,
        },
        RelayFrame::Error {
            code: ErrorCode::EntitlementRequired,
            id: None,
            to: Some(a.sign_key()),
            detail: None,
        },
        RelayFrame::Error {
            code: ErrorCode::PushFailed,
            id: Some(4),
            to: None,
            detail: Some("foreground".into()),
        },
        RelayFrame::Error {
            code: ErrorCode::PushFailed,
            id: Some(5),
            to: None,
            detail: Some("device_gone".into()),
        },
        RelayFrame::Pong,
    ];
    client
        .iter()
        .map(|f| ("client", f.encode()))
        .chain(relay.iter().map(|f| ("relay", f.encode())))
        .collect()
}

/// Frames with an integer one past 2^53−1, each next to the same frame at the limit.
fn int_bounds() -> Vec<(&'static str, String, String)> {
    let max = 9_007_199_254_740_991u64;
    let key = dev(2).sign_key().to_b64();
    type Frame = Box<dyn Fn(u64) -> Value>;
    let cases: Vec<(&str, Frame)> = vec![
        (
            "client",
            Box::new(|n| json!({"t":"roster.get","id":n,"since":1})),
        ),
        (
            "client",
            Box::new(|n| json!({"t":"roster.get","id":1,"since":n})),
        ),
        (
            "client",
            Box::new(|n| json!({"t":"roster.put","id":n,"roster":"oro1.a.b"})),
        ),
        (
            "client",
            Box::new(|n| json!({"t":"entitlement.put","id":n,"token":"oet1.a.b"})),
        ),
        ("relay", Box::new(|n| json!({"t":"ok","id":n}))),
        (
            "relay",
            Box::new(|n| json!({"t":"error","code":"internal","id":n})),
        ),
        (
            "relay",
            Box::new(|n| json!({"t":"roster.chain","id":n,"rosters":[],"more":false})),
        ),
        (
            "relay",
            Box::new(|n| json!({"t":"challenge","v":1,"nonce":"","rosterVersion":n})),
        ),
        (
            "relay",
            Box::new({
                let key = key.clone();
                move |n| json!({"t":"presence","signKey":key,"online":false,"lastSeen":n})
            }),
        ),
        (
            "relay",
            Box::new(
                move |n| json!({"t":"presence","signKey":key,"online":true,"foreground":true,"foregroundUntil":n}),
            ),
        ),
        (
            "client",
            Box::new(
                |n| json!({"t":"push","id":n,"blob":"opb1.a.b","sealedPayload":"AAAA","collapseId":"c"}),
            ),
        ),
    ];
    cases
        .into_iter()
        .map(|(dir, f)| (dir, f(max).to_string(), f(max + 1).to_string()))
        .collect()
}

/// Client frames and how a Relay must read them: `ok` (decodes, possibly as an unknown type),
/// `malformed` (not one strict JSON object with a string `t`: `bad_request`, close 4000) or
/// `invalid` (a known type with bad fields: `bad_request`, close 4000 only before auth).
fn lexemes() -> Vec<(String, &'static str)> {
    let get = |id: &str| format!(r#"{{"t":"roster.get","id":{id},"since":0}}"#);
    let deep = |n: usize| format!(r#"{{"t":"ping","x":{}{}}}"#, "[".repeat(n), "]".repeat(n));
    let k = dev(2).sign_key();
    vec![
        (get("0"), "ok"),
        (get("-0"), "invalid"),
        (get("1.0"), "invalid"),
        (get("1e2"), "invalid"),
        (get("-1"), "invalid"),
        (get("18446744073709551615"), "invalid"),
        (get("18446744073709551616"), "invalid"),
        (
            r#"{"t":"roster.get","id":1,"since":0,"x":1.5}"#.into(),
            "ok",
        ),
        (
            r#"{"t":"roster.get","id":1,"since":0,"x":18446744073709551616}"#.into(),
            "ok",
        ),
        (
            r#"{"t":"roster.get","id":1,"since":0,"x":1e999}"#.into(),
            "malformed",
        ),
        (
            r#"{"t":"roster.get","id":1,"since":0,"x":-1e999}"#.into(),
            "malformed",
        ),
        (r#"{"t":"future.type","x":1.5e308}"#.into(), "ok"),
        (r#"{"t":"future.type","x":1e309}"#.into(), "malformed"),
        (r#"{"t":"ping","x":"\ud800"}"#.into(), "malformed"),
        (r#"{"t":"ping","x":"\udc00\ud800"}"#.into(), "malformed"),
        (r#"{"t":"ping","x":"\ud83d\ude00"}"#.into(), "ok"),
        (r#"{"t":"ping","x":{"a":1,"a":1}}"#.into(), "malformed"),
        (r#"{"t":"ping","t":"ping"}"#.into(), "malformed"),
        (deep(126), "ok"),
        (deep(127), "malformed"),
        (format!(r#"{{"t":"env","to":"{k}","payload":"aGk"}}"#), "ok"),
        (
            format!(r#"{{"t":"env","to":"{k}","payload":1}}"#),
            "invalid",
        ),
        (
            format!(
                r#"{{"t":"env","to":"{}","payload":"aGk"}}"#,
                b64::encode(&unhex32(SMALL_ORDER_SIGN_KEYS[0]))
            ),
            "invalid",
        ),
        (r#"{"t":"state","foreground":true}"#.into(), "ok"),
        (r#"{"t":"state","foreground":1}"#.into(), "invalid"),
        (r#"{"t":"state"}"#.into(), "invalid"),
        (
            r#"{"t":"push","id":1,"blob":"opb1.a.b","sealedPayload":"AAAA","collapseId":"c"}"#
                .into(),
            "ok",
        ),
        (
            r#"{"t":"push","id":1,"blob":"opb1.a.b","sealedPayload":"AAAA"}"#.into(),
            "invalid",
        ),
    ]
}

fn frames_json() -> Value {
    json!({
        "description": "One of every v1 frame, as this implementation encodes it. Field order is not significant. `intBounds`: each `max` frame decodes, each `over` frame (one past 2^53-1) is refused. `lexemes`: client frames and their reading: `ok` decodes (an unknown `t` included), `malformed` is not one strict JSON object with a string `t` (bad_request, close 4000), `invalid` is a known type with bad fields (bad_request; close 4000 before auth).",
        "frames": frames().into_iter().map(|(dir, j)| json!({"dir": dir, "json": j})).collect::<Vec<_>>(),
        "intBounds": int_bounds().into_iter().map(|(dir, max, over)| json!({"dir": dir, "max": max, "over": over})).collect::<Vec<_>>(),
        "lexemes": lexemes().into_iter().map(|(j, result)| json!({"dir": "client", "json": j, "result": result})).collect::<Vec<_>>(),
    })
}

fn gateway() -> DeviceKeys {
    DeviceKeys::from_seeds(&[0x61; 32], &[0x62; 32])
}

fn entitlement_token(expires_at: u64) -> String {
    sign_entitlement(
        &gateway(),
        &RingId::derive(&dev(0).sign_key()),
        Tier::Hosted,
        "purchase-1",
        T0,
        expires_at,
    )
    .unwrap()
}

fn entitlement_json() -> Value {
    let gw = gateway();
    let ring = RingId::derive(&dev(0).sign_key());
    let push = sign_entitlement(&gw, &ring, Tier::Push, "purchase-1", T0, T0 + 3600).unwrap();
    let hosted = entitlement_token(T0 + 3600);
    let (head, _) = hosted.rsplit_once('.').unwrap();
    json!({
        "description": "Push Gateway entitlement tokens in the format of push/core/entitlement.ts, verified at `now` for `ringId` with the gateway key `publicKey` (kid = b64u(SHA-256(key)[0..8])).",
        "gatewaySeedHex": hex(&[0x61; 32]),
        "publicKey": gw.sign_key(),
        "kid": entitlement_kid(&gw.sign_key()),
        "ringId": ring,
        "now": T0 + 60,
        "cases": [
            {"name": "hosted", "token": hosted, "hosted": true, "result": "ok"},
            {"name": "push_tier_for_hosted", "token": push, "hosted": true, "result": "wrong_tier"},
            {"name": "push_tier", "token": push, "hosted": false, "result": "ok"},
            {"name": "expired", "token": entitlement_token(T0 + 60), "hosted": false, "result": "expired"},
            {"name": "other_ring", "token": sign_entitlement(&gw, &RingId::derive(&dev(1).sign_key()), Tier::Hosted, "p", T0, T0 + 3600).unwrap(), "hosted": false, "result": "ring_mismatch"},
            {"name": "unknown_kid", "token": sign_entitlement(&dev(4), &ring, Tier::Hosted, "p", T0, T0 + 3600).unwrap(), "hosted": false, "result": "unknown_kid"},
            {"name": "bad_signature", "token": format!("{head}.{}", b64::encode(&[0u8; 64])), "hosted": false, "result": "bad_signature"},
            {"name": "padded", "token": format!("{hosted}="), "hosted": false, "result": "malformed"},
        ],
    })
}

// ---- Sealed pushes (PUSH.md) ---------------------------------------------------

const SEAL_SECRET: [u8; 32] = [0x71; 32];

/// Seals `plain` (already padded) from the Daemon (dev 2, or `from`) to `seal_key` with a
/// fixed ephemeral key, exactly as `push::seal` does with a random one.
fn seal_raw(from: usize, seal_key: &NoiseKey, ring: &RingId, e: &[u8; 32], plain: &[u8]) -> String {
    let params: snow::params::NoiseParams = push::PUSH_PATTERN.parse().unwrap();
    let pro = push::prologue(ring);
    let mut hs = snow::Builder::new(params)
        .local_private_key(&DEVS[from].noise_seed)
        .unwrap()
        .remote_public_key(seal_key.as_bytes())
        .unwrap()
        .prologue(&pro)
        .unwrap()
        .fixed_ephemeral_key_for_testing_only(e)
        .build_initiator()
        .unwrap();
    let mut out = vec![0u8; 1 + 96 + plain.len()];
    out[0] = 1;
    let n = hs.write_message(plain, &mut out[1..]).unwrap();
    out.truncate(1 + n);
    b64::encode(&out)
}

fn ring0() -> RingId {
    RingId::derive(&dev(0).sign_key())
}

fn seal_key() -> NoiseKey {
    push::seal_key_of(&SEAL_SECRET).unwrap()
}

fn notice(kind: NoticeKind, at: u64) -> Notice {
    Notice {
        id: uuid::Uuid::from_u128(5),
        kind,
        at,
        seen: false,
        text: Some("Please accept the licence in Xcode.".into()),
        text_at: None,
        belongs_to: None,
        why: None,
        who: None,
        more: 0,
        worked: 0,
        took_ms: None,
    }
}

fn push_payloads() -> Vec<(&'static str, PushPayload)> {
    let host = dev(2).sign_key();
    let t = uuid::Uuid::parse_str("6f9619ff-8b86-d011-b42d-00c04fc964ff").unwrap();
    let at = T0 * 1000 + 42_000;
    vec![
        (
            "needs_you_512",
            PushPayload {
                host,
                terminal: t,
                status: PushStatus::NeedsYou,
                agent: PushAgent::Claude,
                project: "/home/me/app".into(),
                title: Some("Fix the flaky test".into()),
                at,
                seq: 1_767_225_642_000,
                needs_you: 1,
                notice: None,
                others: 0,
                seen: Vec::new(),
                silent: false,
            },
        ),
        (
            "finished_long_project_1024",
            PushPayload {
                host,
                terminal: t,
                status: PushStatus::Finished,
                agent: PushAgent::Codex,
                project: format!("/srv/{}", "deep/".repeat(130)),
                title: None,
                at: at + 1,
                seq: 1_767_225_642_001,
                needs_you: 0,
                notice: None,
                others: 0,
                seen: Vec::new(),
                silent: false,
            },
        ),
        (
            "non_ascii_title",
            PushPayload {
                host,
                terminal: t,
                status: PushStatus::NeedsYou,
                agent: PushAgent::Claude,
                project: "/Users/zoë/Projekte/straße".into(),
                title: Some("Überprüfe 日本語 \"quotes\" 🚀".into()),
                at: at + 2,
                seq: 1_767_225_642_002,
                needs_you: 3,
                notice: None,
                others: 0,
                seen: Vec::new(),
                silent: false,
            },
        ),
        (
            "needed_with_words",
            PushPayload {
                host,
                terminal: t,
                status: PushStatus::NeedsYou,
                agent: PushAgent::Claude,
                project: "/home/me/app".into(),
                title: Some("Import".into()),
                at: at + 3,
                seq: 1_767_225_642_003,
                needs_you: 1,
                notice: Some(notice(NoticeKind::Needed, at + 3)),
                others: 2,
                seen: vec![t],
                silent: false,
            },
        ),
        (
            "seen",
            PushPayload {
                host,
                terminal: t,
                status: PushStatus::Seen,
                agent: PushAgent::Claude,
                project: "/home/me/app".into(),
                title: None,
                at: at + 4,
                seq: 1_767_225_642_004,
                needs_you: 0,
                notice: None,
                others: 0,
                seen: vec![t],
                silent: false,
            },
        ),
    ]
}

/// A plaintext built by hand: `len ‖ json ‖ padding`, padded to 512.
fn raw_plain(len: u16, json: &[u8], pad: u8) -> Vec<u8> {
    let mut v = len.to_be_bytes().to_vec();
    v.extend_from_slice(json);
    v.resize(512, pad);
    v
}

fn push_error_name(e: &PushError) -> &'static str {
    match e {
        PushError::TooLarge => "too_large",
        PushError::Encoding => "encoding",
        PushError::Version => "version",
        PushError::Crypto => "crypto",
        PushError::Malformed(_) => "malformed",
        PushError::Replayed => "replayed",
        PushError::Stale => "stale",
    }
}

fn push_json() -> Value {
    let ring = ring0();
    let sk = seal_key();
    let ok: Vec<Value> = push_payloads()
        .iter()
        .enumerate()
        .map(|(i, (name, p))| {
            let e = [0x81 + i as u8; 32];
            let plain = push::plaintext(p).unwrap();
            json!({
                "name": name,
                "ephemeralSeedHex": hex(&e),
                "plaintextHex": hex(&plain),
                "sealedPayload": seal_raw(2, &sk, &ring, &e, &plain),
                "sender": dev(2).noise_key(),
                "payload": serde_json::from_slice::<Value>(&push::body(p).unwrap()).unwrap(),
            })
        })
        .collect();
    let (_, base) = push_payloads().remove(0);
    let good_plain = push::plaintext(&base).unwrap();
    let good = seal_raw(2, &sk, &ring, &[0x91; 32], &good_plain);
    let json = push::body(&base).unwrap();
    let mut flipped = b64::decode(&good).unwrap();
    let last = flipped.len() - 1;
    flipped[last] ^= 0x01;
    let mut v2 = b64::decode(&good).unwrap();
    v2[0] = 2;
    let other_ring = RingId::derive(&dev(1).sign_key());
    let dup = {
        let s = String::from_utf8(json.clone()).unwrap();
        s.replacen("{\"v\":1,", "{\"v\":1,\"v\":1,", 1)
    };
    let json_v2 = String::from_utf8(json.clone())
        .unwrap()
        .replacen("{\"v\":1,", "{\"v\":2,", 1);
    let e = [0x92; 32];
    let raw = |plain: &[u8]| seal_raw(2, &sk, &ring, &e, plain);
    let reject = vec![
        json!({"name": "wrong_seal_secret", "sealSecretHex": hex(&[0x72; 32]), "ringId": ring, "sealedPayload": good, "error": "crypto"}),
        json!({"name": "mobile_session_key_as_seal_secret", "sealSecretHex": hex(&DEVS[3].noise_seed), "ringId": ring, "sealedPayload": good, "error": "crypto"}),
        json!({"name": "other_ring", "sealSecretHex": hex(&SEAL_SECRET), "ringId": other_ring, "sealedPayload": good, "error": "crypto"}),
        json!({"name": "flipped_tag_byte", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": b64::encode(&flipped), "error": "crypto"}),
        json!({"name": "version_2", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": b64::encode(&v2), "error": "version"}),
        json!({"name": "len_past_body", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": raw(&raw_plain(511, &json, 0)), "error": "malformed"}),
        json!({"name": "nonzero_padding", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": raw(&raw_plain(json.len() as u16, &json, 0x20)), "error": "malformed"}),
        json!({"name": "duplicate_key", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": raw(&raw_plain(dup.len() as u16, dup.as_bytes(), 0)), "error": "malformed"}),
        json!({"name": "json_v2", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": raw(&raw_plain(json_v2.len() as u16, json_v2.as_bytes(), 0)), "error": "version"}),
        json!({"name": "not_a_bucket", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": raw(&raw_plain(json.len() as u16, &json, 0)[..500]), "error": "malformed"}),
        json!({"name": "too_long", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": "A".repeat(3073), "error": "too_large"}),
        json!({"name": "padded_b64u", "sealSecretHex": hex(&SEAL_SECRET), "ringId": ring, "sealedPayload": format!("{good}="), "error": "encoding"}),
    ];
    // Opens, but the sender is no daemon of the Roster: the caller refuses it.
    let stranger = seal_raw(4, &sk, &ring, &[0x93; 32], &good_plain);
    let fresh = vec![
        json!({"name": "fresh", "sealedPayload": good, "nowMs": base.at + 1000, "highestSeq": null, "result": "ok"}),
        json!({"name": "replayed", "sealedPayload": good, "nowMs": base.at + 1000, "highestSeq": base.seq, "result": "replayed"}),
        json!({"name": "stale_but_authentic", "sealedPayload": good, "nowMs": base.at + push::MAX_AGE_MS + 1, "highestSeq": null, "result": "stale"}),
        json!({"name": "from_the_future", "sealedPayload": good, "nowMs": base.at - push::MAX_SKEW_MS - 1, "highestSeq": null, "result": "stale"}),
    ];
    json!({
        "description": "Sealed pushes (PUSH.md): Noise_X_25519_ChaChaPoly_BLAKE2s from the daemon's noise key (keys.json) to sealKey, prologue \"ottiri-push-v1\\n\" || ringId, plaintext len (u16 BE) || json || zeros padded to 512/1024/1536/2048, sealed = 0x01 || noise message, b64u. `ok`: seal plaintextHex with the fixed ephemeral to get sealedPayload; opening it gives `sender` and `payload`. `reject`: open must fail with `error`. `unknownSender` opens, but its sender is no daemon of the Roster. `freshness`: check_fresh after open at nowMs with the highest seq seen.",
        "pattern": push::PUSH_PATTERN,
        "ringId": ring,
        "daemonNoiseSeedHex": hex(&DEVS[2].noise_seed),
        "daemonSignKey": dev(2).sign_key(),
        "sealSecretHex": hex(&SEAL_SECRET),
        "sealKey": sk,
        "collapseId": collapse_id(&dev(2).sign_key()),
        "ok": ok,
        "reject": reject,
        "unknownSender": {"sealedPayload": stranger, "sender": dev(4).noise_key()},
        "freshness": fresh,
    })
}

fn build() -> BTreeMap<&'static str, String> {
    let mut m = BTreeMap::new();
    for (name, v) in [
        ("keys.json", keys_json()),
        ("roster-chain.json", chain_json()),
        ("roster-reject.json", reject_json()),
        ("auth.json", auth_json()),
        ("frames.json", frames_json()),
        ("entitlement.json", entitlement_json()),
        ("ed25519.json", ed25519_json()),
        ("urls.json", urls_json()),
        ("push.json", push_json()),
    ] {
        m.insert(name, serde_json::to_string_pretty(&v).unwrap() + "\n");
    }
    m
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ring")
}

fn read(name: &str) -> Value {
    let s = std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    serde_json::from_str(&s).unwrap()
}

#[test]
#[ignore = "rewrites testdata/ring"]
fn bless_ring_vectors() {
    std::fs::create_dir_all(dir()).unwrap();
    for (name, body) in build() {
        std::fs::write(dir().join(name), body).unwrap();
    }
}

#[test]
fn vectors_are_current() {
    for (name, body) in build() {
        let on_disk = std::fs::read_to_string(dir().join(name)).unwrap_or_default();
        assert!(
            on_disk == body,
            "testdata/ring/{name} is stale: run bless_ring_vectors"
        );
    }
}

#[test]
fn vector_keys() {
    let v = read("keys.json");
    for d in v["devices"].as_array().unwrap() {
        let seed = |k: &str| -> [u8; 32] {
            let h = d[k].as_str().unwrap();
            let mut out = [0u8; 32];
            for (i, b) in out.iter_mut().enumerate() {
                *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
            }
            out
        };
        let k = DeviceKeys::from_seeds(&seed("signSeedHex"), &seed("noiseSeedHex"));
        assert_eq!(json!(k.sign_key()), d["signKey"]);
        assert_eq!(json!(k.noise_key()), d["noiseKey"]);
    }
    let creator =
        ottiri_protocol::ring::SignKey::parse(v["devices"][0]["signKey"].as_str().unwrap())
            .unwrap();
    assert_eq!(json!(RingId::derive(&creator)), v["ringId"]);
}

#[test]
fn vector_chain_verifies() {
    let v = read("roster-chain.json");
    let versions = v["versions"].as_array().unwrap();
    let tokens: Vec<&str> = versions
        .iter()
        .map(|x| x["token"].as_str().unwrap())
        .collect();
    let chain = RosterChain::from_tokens(&tokens).unwrap();
    assert_eq!(chain.head().version(), 3);
    for (i, x) in versions.iter().enumerate() {
        let r = &chain.versions()[i];
        assert_eq!(x["hash"].as_str().unwrap(), r.hash());
        assert_eq!(x["payload"].as_str().unwrap(), payload_of(r.token()));
        if i > 0 {
            assert_eq!(r.roster().prev.as_deref(), versions[i - 1]["hash"].as_str());
        }
    }
}

#[test]
fn vector_rejections() {
    let v = read("roster-reject.json");
    for c in v["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let trusted: Vec<&str> = c["trusted"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap())
            .collect();
        let candidate = c["candidate"].as_str().unwrap();
        let got = if trusted.is_empty() {
            RosterChain::from_tokens(&[candidate]).map(|_| ())
        } else {
            let mut chain = RosterChain::from_tokens(&trusted).unwrap();
            SignedRoster::parse(candidate).and_then(|r| chain.accept(&[r]).map(|_| ()))
        };
        let code = got.err().map(|e| e.as_code());
        assert_eq!(code, c["error"].as_str(), "case {name}");
    }
    for c in v["accepted"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let got = RosterChain::from_tokens(&[c["candidate"].as_str().unwrap()]);
        assert!(got.is_ok(), "case {name}: {got:?}");
    }
}

#[test]
fn vector_auth_message() {
    let v = read("auth.json");
    let s = |k: &str| v[k].as_str().unwrap().to_string();
    let key = ottiri_protocol::ring::SignKey::parse(&s("signKey")).unwrap();
    let ring = RingId::parse(&s("ringId")).unwrap();
    let msg = auth_message(&s("origin"), &ring, &s("nonce"), &key);
    assert_eq!(String::from_utf8(msg.clone()).unwrap(), s("message"));
    let sig = Signature::parse(&s("sig")).unwrap();
    assert!(verify(&key, &msg, &sig));
    for case in v["mustNotVerifyFor"].as_array().unwrap() {
        let other = auth_message(case["origin"].as_str().unwrap(), &ring, &s("nonce"), &key);
        assert!(!verify(&key, &other, &sig));
    }
    for pair in v["origins"].as_array().unwrap() {
        let got = ottiri_protocol::ring::url::normalize_origin(pair[0].as_str().unwrap()).unwrap();
        assert_eq!(got, pair[1].as_str().unwrap());
    }
}

#[test]
fn vector_noise_key_rejects() {
    let v = read("keys.json");
    let rejects = v["noiseKeyRejects"].as_array().unwrap();
    assert!(rejects.len() >= 10);
    for r in rejects {
        assert!(NoiseKey::parse(r.as_str().unwrap()).is_err(), "{r}");
    }
}

#[test]
fn vector_entitlements() {
    let v = read("entitlement.json");
    let key = ottiri_protocol::ring::SignKey::parse(v["publicKey"].as_str().unwrap()).unwrap();
    assert_eq!(entitlement_kid(&key), v["kid"].as_str().unwrap());
    let keys = GatewayKeys::new(&[key]);
    let ring = RingId::parse(v["ringId"].as_str().unwrap()).unwrap();
    let now = v["now"].as_u64().unwrap();
    for c in v["cases"].as_array().unwrap() {
        let got = verify_entitlement(
            c["token"].as_str().unwrap(),
            &ring,
            now,
            &keys,
            c["hosted"].as_bool().unwrap(),
        );
        let code = match got {
            Ok(_) => "ok",
            Err(e) => e.as_code(),
        };
        assert_eq!(code, c["result"].as_str().unwrap(), "{}", c["name"]);
    }
}

/// `decode_entitlement` reads every vector token that is not malformed, whatever its
/// verification result, and refuses the malformed ones.
#[test]
fn vector_entitlements_decode() {
    let v = read("entitlement.json");
    for c in v["cases"].as_array().unwrap() {
        let got = decode_entitlement(c["token"].as_str().unwrap());
        if c["result"] == "malformed" {
            assert_eq!(got, Err(EntitlementError::Malformed), "{}", c["name"]);
        } else {
            assert_eq!(got.map(|c| c.v), Ok(1), "{}", c["name"]);
        }
    }
}

#[test]
fn vector_int_bounds() {
    let v = read("frames.json");
    for c in v["intBounds"].as_array().unwrap() {
        let (max, over) = (c["max"].as_str().unwrap(), c["over"].as_str().unwrap());
        let (ok, bad) = match c["dir"].as_str().unwrap() {
            "client" => (decode_client(max).is_ok(), decode_client(over).is_err()),
            _ => (decode_relay(max).is_ok(), decode_relay(over).is_err()),
        };
        assert!(ok, "{max} refused");
        assert!(bad, "{over} decoded");
    }
}

#[test]
fn vector_frames_round_trip() {
    let v = read("frames.json");
    for f in v["frames"].as_array().unwrap() {
        let j = f["json"].as_str().unwrap();
        let again = match f["dir"].as_str().unwrap() {
            "client" => decode_client(j).unwrap().encode(),
            _ => decode_relay(j).unwrap().encode(),
        };
        assert_eq!(again, j);
    }
}

#[test]
fn vector_lexemes() {
    let v = read("frames.json");
    for c in v["lexemes"].as_array().unwrap() {
        let j = c["json"].as_str().unwrap();
        let got = match decode_client(j) {
            Ok(_) => "ok",
            Err(WireError::Malformed(_)) => "malformed",
            Err(WireError::Invalid { .. }) => "invalid",
            Err(WireError::TooLarge) => "too_large",
        };
        assert_eq!(got, c["result"].as_str().unwrap(), "{j}");
    }
}

#[test]
fn vector_ed25519() {
    let v = read("ed25519.json");
    for c in v["signKeys"].as_array().unwrap() {
        let key = c["key"].as_str().unwrap();
        assert_eq!(
            SignKey::parse(key).is_ok(),
            c["ok"].as_bool().unwrap(),
            "{key}: {}",
            c["why"]
        );
    }
    for c in v["signatures"].as_array().unwrap() {
        let ok = c["ok"].as_bool().unwrap();
        let msg = c["message"].as_str().unwrap().as_bytes();
        let sig = Signature::parse(c["sig"].as_str().unwrap()).unwrap();
        let got = SignKey::parse(c["key"].as_str().unwrap())
            .map(|k| verify(&k, msg, &sig))
            .unwrap_or(false);
        assert_eq!(got, ok, "{}", c["name"]);
    }
}

#[test]
fn vector_urls() {
    let v = read("urls.json");
    let ring = RingId::parse(v["ringId"].as_str().unwrap()).unwrap();
    for c in v["accept"].as_array().unwrap() {
        let url = RelayUrl::parse(c["url"].as_str().unwrap()).unwrap();
        assert_eq!(url.origin(), c["origin"].as_str().unwrap());
        assert_eq!(url.ring_endpoint(&ring), c["endpoint"].as_str().unwrap());
    }
    for c in v["reject"].as_array().unwrap() {
        assert!(
            RelayUrl::parse(c["url"].as_str().unwrap()).is_err(),
            "{}",
            c["url"]
        );
    }
}

#[test]
fn vector_push() {
    let v = read("push.json");
    let ring = RingId::parse(v["ringId"].as_str().unwrap()).unwrap();
    let secret = unhex32(v["sealSecretHex"].as_str().unwrap());
    assert_eq!(push::seal_key_of(&secret).unwrap().to_b64(), v["sealKey"]);
    let host = SignKey::parse(v["daemonSignKey"].as_str().unwrap()).unwrap();
    assert_eq!(collapse_id(&host), v["collapseId"].as_str().unwrap());
    let payloads = push_payloads();
    for (c, (_, p)) in v["ok"].as_array().unwrap().iter().zip(&payloads) {
        // Our encoder makes exactly the vector's plaintext; it opens to the payload.
        assert_eq!(hex(&push::plaintext(p).unwrap()), c["plaintextHex"]);
        let (who, got) = push::open(&secret, &ring, c["sealedPayload"].as_str().unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", c["name"]));
        assert_eq!(who.to_b64(), c["sender"]);
        assert_eq!(
            serde_json::to_value(&got).unwrap()["seq"],
            c["payload"]["seq"]
        );
        assert_eq!(&got.host, &host);
        // What `seal` makes (random ephemeral) opens the same way.
        let sealed = push::seal(&dev(2), &ring, &push::seal_key_of(&secret).unwrap(), p).unwrap();
        assert_eq!(push::open(&secret, &ring, &sealed).unwrap().1, got);
    }
    for c in v["reject"].as_array().unwrap() {
        let secret = unhex32(c["sealSecretHex"].as_str().unwrap());
        let ring = RingId::parse(c["ringId"].as_str().unwrap()).unwrap();
        let e = push::open(&secret, &ring, c["sealedPayload"].as_str().unwrap())
            .expect_err(c["name"].as_str().unwrap());
        assert_eq!(push_error_name(&e), c["error"], "{}", c["name"]);
    }
    let u = &v["unknownSender"];
    let (who, _) = push::open(&secret, &ring, u["sealedPayload"].as_str().unwrap()).unwrap();
    assert_eq!(who.to_b64(), u["sender"]);
    let c = chain();
    assert!(!c[1]
        .roster()
        .members
        .iter()
        .any(|m| m.role == Role::Daemon && m.noise_key == who));
    for c in v["freshness"].as_array().unwrap() {
        let (_, p) = push::open(&secret, &ring, c["sealedPayload"].as_str().unwrap()).unwrap();
        let got = check_fresh(&p, c["nowMs"].as_u64().unwrap(), c["highestSeq"].as_u64());
        let name = match &got {
            Ok(()) => "ok",
            Err(e) => push_error_name(e),
        };
        assert_eq!(name, c["result"], "{}", c["name"]);
    }
}
