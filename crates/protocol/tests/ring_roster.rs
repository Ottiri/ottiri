//! The Roster and its signature chain: what a device accepts and what it refuses.
#![allow(clippy::cloned_ref_to_slice_refs)] // `&[x.clone()]` reads better in tests

use ottiri_protocol::ring::b64;
use ottiri_protocol::ring::membership::remove_unit;
use ottiri_protocol::ring::roster::MAX_ROSTER_TOKEN;
use ottiri_protocol::ring::{
    testing, verify_genesis, verify_successor, DeviceKeys, Member, RingError, RingId, Role, Roster,
    RosterChain, RosterError, SignedRoster, Signer, ROSTER_CONTEXT,
};
use serde_json::{json, Value};

const RELAY: &str = "wss://relay.example.com";
const T0: u64 = 1_760_000_000;

fn keys(n: u8) -> DeviceKeys {
    DeviceKeys::from_seeds(&[n; 32], &[n.wrapping_add(100); 32])
}

fn member(k: &DeviceKeys, name: &str, role: Role) -> Member {
    Member::new(name, role, k.sign_key(), k.noise_key(), T0)
}

/// v1 by the computer `a`, with the standalone Host `d` and the phone `m`; v2 adds the
/// computer `b`.
struct Fixture {
    a: DeviceKeys,
    b: DeviceKeys,
    d: DeviceKeys,
    m: DeviceKeys,
    v1: SignedRoster,
    v2: SignedRoster,
}

fn fixture() -> Fixture {
    let (a, b, d, m) = (keys(1), keys(2), keys(3), keys(4));
    let v1 = testing::genesis(
        RELAY,
        T0,
        &[
            &[
                ("laptop", Role::Desktop, &a),
                ("laptop's Daemon", Role::Daemon, &keys(5)),
            ],
            &[("server", Role::Daemon, &d)],
            &[("phone", Role::Mobile, &m)],
        ],
    );
    let v2 = testing::enroll(
        &v1,
        &a,
        T0 + 1,
        &[
            ("desktop-2", Role::Desktop, &b),
            ("desktop-2's Daemon", Role::Daemon, &keys(6)),
        ],
    );
    Fixture { a, b, d, m, v1, v2 }
}

/// `signer` adds a phone to `prev` with no client-side checks, as an attacker (or a confused
/// device) would build it.
fn raw_next(
    prev: &SignedRoster,
    signer: &DeviceKeys,
    edit: impl FnOnce(&mut Roster),
) -> SignedRoster {
    let phone = keys(90);
    let device: testing::Device<'_> = &[("new phone", Role::Mobile, &phone)];
    let at = prev.roster().issued_at + 1;
    let mut r = testing::enroll_draft(prev, signer.sign_key(), at, device);
    edit(&mut r);
    testing::consented(r, &[&phone]).sign(signer).unwrap()
}

fn outside_scope<T: std::fmt::Debug>(r: Result<T, RosterError>) {
    assert_eq!(
        r.unwrap_err(),
        RosterError::Invalid("change outside signer scope".into())
    );
}

/// Re-signs an arbitrary payload JSON as `signer`.
fn sign_json(payload: &Value, signer: &dyn Signer) -> String {
    let part = b64::encode(payload.to_string().as_bytes());
    let mut msg = ROSTER_CONTEXT.as_bytes().to_vec();
    msg.extend_from_slice(part.as_bytes());
    let sig = signer.sign(&msg).unwrap();
    format!("oro1.{part}.{}", b64::encode(&sig))
}

fn payload_of(token: &str) -> Value {
    let part = token
        .strip_prefix("oro1.")
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    serde_json::from_slice(&b64::decode(part).unwrap()).unwrap()
}

#[test]
fn ring_id_is_derived_from_creator_key_and_matches_gateway_regex() {
    let f = fixture();
    let id = RingId::derive(&f.a.sign_key());
    assert_eq!(f.v1.ring_id(), &id);
    assert_eq!(id.as_str().len(), 43);
    assert!(id
        .as_str()
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    assert_eq!(RingId::parse(id.as_str()).unwrap(), id);
    assert_ne!(RingId::derive(&f.b.sign_key()), id);
}

#[test]
fn genesis_verifies_self_signed_by_ring_key() {
    let f = fixture();
    verify_genesis(&f.v1).unwrap();
    let chain = RosterChain::from_chain(vec![f.v1.clone()]).unwrap();
    assert_eq!(chain.head().version(), 1);
    assert_eq!(f.v1.roster().prev, None);
    assert_eq!(f.v1.member(&f.a.sign_key()).unwrap().role, Role::Desktop);
}

#[test]
fn genesis_signed_by_other_key_is_refused() {
    let f = fixture();
    // `b` signs a v1 claiming `a`'s Ring id.
    let everyone = [&f.a, &keys(5), &f.d, &f.m];
    let forge = |by: &DeviceKeys, ring: RingId| {
        let mut r = f.v1.roster().clone();
        r.signed_by = by.sign_key();
        r.ring_id = ring;
        testing::consented(r, &everyone).sign(by).unwrap()
    };
    let forged = forge(&f.b, f.v1.ring_id().clone());
    assert_eq!(verify_genesis(&forged), Err(RosterError::RingMismatch));
    // `b`'s own Ring id, but `b` is not in it.
    let absent = forge(&f.b, RingId::derive(&f.b.sign_key()));
    assert_eq!(verify_genesis(&absent), Err(RosterError::SignerNotMember));
    // A Mobile cannot create a Ring.
    let mobile = forge(&f.m, RingId::derive(&f.m.sign_key()));
    assert_eq!(verify_genesis(&mobile), Err(RosterError::SignerNotDesktop));
    // And a chain cannot start anywhere but v1.
    assert_eq!(
        RosterChain::from_chain(vec![f.v2.clone()]),
        Err(RosterError::NotGenesis)
    );
}

#[test]
fn newer_roster_signed_by_desktop_is_accepted() {
    let f = fixture();
    let mut chain = RosterChain::from_chain(vec![f.v1.clone()]).unwrap();
    let got = chain.accept(&[f.v2.clone()]).unwrap();
    assert_eq!(got.added, 1);
    assert_eq!(chain.head(), &f.v2);
    // The second Desktop, added in v2, may sign v3.
    let v3 = testing::remove(&f.v2, &f.b, T0 + 2, &f.d.sign_key());
    let got = chain.accept(&[v3.clone()]).unwrap();
    assert_eq!(got.removed, vec![f.d.sign_key()]);
    assert_eq!(chain.head(), &v3);
}

#[test]
fn older_roster_is_refused() {
    let f = fixture();
    let mut chain = RosterChain::from_chain(vec![f.v1.clone(), f.v2.clone()]).unwrap();
    // A different v1 (a rollback attempt) is refused …
    let other_v1 = testing::computer(RELAY, T0 + 5, &f.a, &keys(5));
    assert_eq!(chain.accept(&[other_v1]), Err(RosterError::Stale));
    // … the identical v1 changes nothing and is refused as stale too.
    assert_eq!(chain.accept(&[f.v1.clone()]), Err(RosterError::Stale));
    assert_eq!(chain.head(), &f.v2);
    assert_eq!(verify_successor(&f.v2, &f.v1), Err(RosterError::Stale));
}

#[test]
fn same_version_different_bytes_is_refused() {
    let f = fixture();
    let mut chain = RosterChain::from_chain(vec![f.v1.clone(), f.v2.clone()]).unwrap();
    let fork = raw_next(&f.v1, &f.a, |r| r.relay_url += "/fork");
    assert_eq!(fork.version(), 2);
    assert_eq!(chain.accept(&[fork]), Err(RosterError::PrevMismatch));
    assert_eq!(chain.head(), &f.v2);
}

#[test]
fn forged_signature_is_refused() {
    let f = fixture();
    let (head, _) = f.v2.token().rsplit_once('.').unwrap();
    let bad_sig = b64::encode(&[7u8; 64]);
    assert_eq!(
        SignedRoster::parse(&format!("{head}.{bad_sig}")),
        Err(RosterError::BadSignature)
    );
    // A real signature by a key other than `signedBy`.
    let mut p = payload_of(f.v2.token());
    p["issuedAt"] = json!(T0 + 50);
    let by_b = sign_json(&p, &f.b);
    assert_eq!(SignedRoster::parse(&by_b), Err(RosterError::BadSignature));
}

#[test]
fn tampered_payload_is_refused() {
    let f = fixture();
    let mut p = payload_of(f.v2.token());
    p["members"][3]["name"] = json!("another name");
    let part = b64::encode(p.to_string().as_bytes());
    let sig = f.v2.token().rsplit_once('.').unwrap().1;
    assert_eq!(
        SignedRoster::parse(&format!("oro1.{part}.{sig}")),
        Err(RosterError::BadSignature)
    );
}

#[test]
fn a_phone_adds_and_removes_devices() {
    let f = fixture();
    let v3 = raw_next(&f.v2, &f.m, |_| {});
    verify_successor(&f.v2, &v3).unwrap();
    let v4 = testing::remove(&v3, &f.m, T0 + 3, &f.d.sign_key());
    assert!(v4.member(&f.d.sign_key()).is_none());
}

#[test]
fn a_daemon_removes_only_its_own_device() {
    let f = fixture();
    let v3 = raw_next(&f.v2, &f.d, |_| {});
    outside_scope(verify_successor(&f.v2, &v3));
    let mut chain = RosterChain::from_chain(vec![f.v1.clone(), f.v2.clone()]).unwrap();
    outside_scope(chain.accept(&[v3]));
    // The builder refuses it before it reaches any Relay.
    let phone = f.v2.roster().membership.unit_for(&f.m.sign_key()).unwrap();
    assert!(remove_unit(&f.v2, &f.d, T0 + 2, &phone.id).is_err());
    let left = testing::remove(&f.v2, &f.d, T0 + 2, &f.d.sign_key());
    assert!(left.member(&f.d.sign_key()).is_none());
}

#[test]
fn non_member_signer_is_refused() {
    let f = fixture();
    let stranger = keys(50);
    let v3 = raw_next(&f.v2, &stranger, |_| {});
    assert_eq!(
        verify_successor(&f.v2, &v3),
        Err(RosterError::SignerNotMember)
    );
}

#[test]
fn removed_desktop_cannot_sign_next_version() {
    let f = fixture();
    let v3 = testing::remove(&f.v2, &f.a, T0 + 2, &f.b.sign_key());
    let v4 = raw_next(&v3, &f.b, |_| {});
    assert_eq!(
        verify_successor(&v3, &v4),
        Err(RosterError::SignerNotMember)
    );
    // A signer may remove itself; it then signs nothing more.
    let v4 = testing::remove(&v3, &f.a, T0 + 3, &f.a.sign_key());
    assert!(v4.member(&f.a.sign_key()).is_none());
    assert_eq!(
        verify_successor(&v4, &raw_next(&v4, &f.a, |_| {})),
        Err(RosterError::SignerNotMember)
    );
}

#[test]
fn gap_in_chain_is_refused() {
    let f = fixture();
    let v3 = raw_next(&f.v2, &f.a, |r| r.version += 1);
    assert_eq!(v3.version(), 4);
    assert_eq!(verify_successor(&f.v2, &v3), Err(RosterError::Gap));
    assert_eq!(
        RosterChain::from_chain(vec![f.v1.clone(), v3]),
        Err(RosterError::Gap)
    );
}

#[test]
fn full_chain_is_accepted_in_order() {
    let f = fixture();
    let v3 = raw_next(&f.v2, &f.b, |_| {});
    let tokens = [f.v1.token(), f.v2.token(), v3.token()];
    let chain = RosterChain::from_tokens(&tokens).unwrap();
    assert_eq!(chain.head(), &v3);
    assert_eq!(chain.since(1).len(), 2);
    assert_eq!(chain.get(2), Some(&f.v2));
    // Out of order is not a chain.
    assert!(RosterChain::from_tokens(&[f.v1.token(), v3.token(), f.v2.token()]).is_err());
    // A device at v1 catches up on several versions at once, skipping what it has.
    let mut c = RosterChain::from_chain(vec![f.v1.clone()]).unwrap();
    assert_eq!(
        c.accept(&[f.v1.clone(), f.v2.clone(), v3.clone()])
            .unwrap()
            .added,
        2
    );
    assert_eq!(c, chain);
}

#[test]
fn prev_mismatch_is_refused() {
    let f = fixture();
    let v3 = raw_next(&f.v2, &f.a, |r| r.prev = Some(f.v1.hash()));
    assert_eq!(verify_successor(&f.v2, &v3), Err(RosterError::PrevMismatch));
}

#[test]
fn a_ring_stays_on_its_relay() {
    let f = fixture();
    let moved = raw_next(&f.v2, &f.a, |r| r.relay_url = "wss://other.example".into());
    assert!(matches!(
        verify_successor(&f.v2, &moved),
        Err(RosterError::Invalid(_))
    ));
    // A plain-text Relay is refused unless it is loopback.
    let mut r = f.v2.roster().clone();
    r.relay_url = "ws://relay.example.com".into();
    assert!(matches!(
        r.sign(&f.a),
        Err(RingError::Roster(RosterError::Invalid(_)))
    ));
}

#[test]
fn duplicate_keys_and_bad_fields_are_invalid() {
    let f = fixture();
    let invalid = |edit: &dyn Fn(&mut Roster)| {
        let mut r = f.v2.roster().clone();
        edit(&mut r);
        matches!(
            r.sign(&f.a),
            Err(RingError::Roster(RosterError::Invalid(_)))
        )
    };
    let other = keys(60);
    assert!(invalid(&|r| r.members.push(member(
        &f.b,
        "again",
        Role::Mobile
    ))));
    assert!(invalid(&|r| r.members[3].noise_key = f.b.noise_key()));
    for name in [
        "",
        "tab\there",
        "bidi\u{202E}",
        "zero\u{200B}width",
        &"x".repeat(65),
    ] {
        assert!(
            invalid(&|r| r.members[3].name = name.to_string()),
            "{name:?}"
        );
    }
    assert!(invalid(&|r| {
        for i in 0..70u8 {
            let k = keys(150u8.wrapping_add(i));
            r.members.push(member(&k, "many", Role::Mobile));
        }
    }));
    // Every member belongs to an enrolled device.
    let mut r = f.v2.roster().clone();
    r.members.push(member(&other, "nobody's", Role::Mobile));
    assert!(r.sign(&f.a).is_err());
    // Integers past 2^53-1, and a duplicate JSON key, are refused.
    let mut p = payload_of(f.v1.token());
    p["issuedAt"] = json!(1u64 << 53);
    assert!(matches!(
        SignedRoster::parse(&sign_json(&p, &f.a)),
        Err(RosterError::Invalid(_))
    ));
    let dup = payload_of(f.v1.token())
        .to_string()
        .replacen("{", "{\"version\":1,", 1);
    let part = b64::encode(dup.as_bytes());
    let mut msg = ROSTER_CONTEXT.as_bytes().to_vec();
    msg.extend_from_slice(part.as_bytes());
    let token = format!("oro1.{part}.{}", b64::encode(&f.a.sign(&msg).unwrap()));
    assert!(matches!(
        SignedRoster::parse(&token),
        Err(RosterError::Malformed(_))
    ));
}

#[test]
fn unknown_fields_are_refused() {
    let f = fixture();
    for at in ["/future", "/members/0/future", "/membership/future"] {
        let mut p = payload_of(f.v1.token());
        let (object, field) = at.rsplit_once('/').unwrap();
        p.pointer_mut(object).unwrap()[field] = json!({"x": 1});
        assert!(
            matches!(
                SignedRoster::parse(&sign_json(&p, &f.a)),
                Err(RosterError::Malformed(_))
            ),
            "{at}"
        );
    }
}

#[test]
fn oversize_token_is_refused() {
    let f = fixture();
    let mut p = payload_of(f.v1.token());
    p["pad"] = json!("x".repeat(MAX_ROSTER_TOKEN));
    assert_eq!(
        SignedRoster::parse(&sign_json(&p, &f.a)),
        Err(RosterError::TooLarge)
    );
}

#[test]
fn malformed_tokens_never_panic() {
    let f = fixture();
    let t = f.v1.token();
    let (payload, sig) = t.strip_prefix("oro1.").unwrap().split_once('.').unwrap();
    let not_json = b64::encode(b"not json");
    let array = b64::encode(b"[1,2]");
    let cases: Vec<String> = vec![
        String::new(),
        "oro1.".into(),
        "oro1..".into(),
        format!("oro2.{payload}.{sig}"),
        format!("oro1.{payload}"),
        format!("oro1.{payload}.{sig}.x"),
        format!("oro1.{payload}=.{sig}"),
        format!("oro1.{payload}.{sig}="),
        format!("oro1.{payload}.{}", &sig[..sig.len() - 1]),
        format!("oro1.{not_json}.{sig}"),
        format!("oro1.{array}.{sig}"),
        format!("XRO1.{payload}.{sig}"),
        format!(" oro1.{payload}.{sig}"),
        "oro1.\u{0}.\u{0}".into(),
    ];
    for c in &cases {
        assert!(
            matches!(SignedRoster::parse(c), Err(RosterError::Malformed(_))),
            "{c:?}"
        );
    }
    // Every single-character corruption is refused, never accepted or panicking.
    let bytes = t.as_bytes();
    for i in (0..bytes.len()).step_by(7) {
        let mut b = bytes.to_vec();
        b[i] = if b[i] == b'A' { b'B' } else { b'A' };
        let s = String::from_utf8(b).unwrap();
        if s != t {
            assert!(
                SignedRoster::parse(&s).is_err(),
                "corruption at {i} accepted"
            );
        }
    }
    // Missing or mistyped fields.
    for (k, v) in [
        ("version", json!("1")),
        ("version", json!(1.0)),
        ("version", json!(-1)),
        ("version", json!(0)),
        ("v", json!(2)),
        ("members", json!({})),
        ("relayUrl", json!(5)),
        ("prev", json!("abc")),
        ("signedBy", json!("AAAA")),
        ("ringId", json!("short")),
    ] {
        let mut p = payload_of(t);
        p[k] = v.clone();
        assert!(
            SignedRoster::parse(&sign_json(&p, &f.a)).is_err(),
            "{k}={v}"
        );
    }
    for k in ["prev", "members", "ringId"] {
        let mut p = payload_of(t);
        p.as_object_mut().unwrap().remove(k);
        assert!(
            matches!(
                SignedRoster::parse(&sign_json(&p, &f.a)),
                Err(RosterError::Malformed(_))
            ),
            "missing {k}"
        );
    }
    let mut p = payload_of(t);
    p["members"][0]["role"] = json!("admin");
    assert!(SignedRoster::parse(&sign_json(&p, &f.a)).is_err());
    let mut p = payload_of(t);
    p["members"][0].as_object_mut().unwrap().remove("noiseKey");
    assert!(SignedRoster::parse(&sign_json(&p, &f.a)).is_err());
}

#[test]
fn failing_signer_propagates_as_sign_error() {
    struct Broken(ottiri_protocol::ring::SignKey);
    impl Signer for Broken {
        fn sign_key(&self) -> ottiri_protocol::ring::SignKey {
            self.0
        }
        fn sign(&self, _: &[u8]) -> Result<[u8; 64], ottiri_protocol::ring::SignError> {
            Err(ottiri_protocol::ring::SignError("keystore locked".into()))
        }
    }
    let f = fixture();
    let broken = Broken(f.a.sign_key());
    assert!(matches!(
        f.v1.roster().clone().sign(&broken),
        Err(RingError::Sign(_))
    ));
}
