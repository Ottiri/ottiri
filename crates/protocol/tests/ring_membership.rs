//! Membership: which changes to a Ring each member may make, and what must prove them.
use ottiri_protocol::ring::membership::{
    consent_message, pairing_consent_context, remove_unit, ConsentFlow, ConsentProof, Enrollment,
    EnrollmentKind as Kind, Membership, RosterChange as Change,
};
use ottiri_protocol::ring::roster::{FORMAT, MAX_ROSTER_TOKEN};
use ottiri_protocol::ring::{
    b64, testing, DeviceKeys, Member, RingId, Role, Roster, RosterChain, RosterError, Signature,
    SignedRoster, Signer, ROSTER_CONTEXT, ROSTER_PREFIX,
};
use serde_json::{json, Value};

const URL: &str = "ws://127.0.0.1:8787";
const T0: u64 = 100;

fn keys(n: u8) -> DeviceKeys {
    DeviceKeys::from_seeds(&[n; 32], &[n + 100; 32])
}
fn eid(n: u8) -> String {
    b64::encode(&[n; 32])
}
fn unit(n: u8, kind: Kind, ks: &[&DeviceKeys], at: u64) -> Enrollment {
    Enrollment {
        id: eid(n),
        kind,
        members: ks.iter().map(|k| k.sign_key()).collect(),
        enrolled_at: at,
    }
}
fn member(k: &DeviceKeys, name: &str, role: Role, at: u64) -> Member {
    Member::new(name, role, k.sign_key(), k.noise_key(), at)
}
/// The token of `r`, whatever it says: the tests need invalid ones too.
fn raw(r: &Roster, k: &dyn Signer) -> String {
    let part = b64::encode(&serde_json::to_vec(r).unwrap());
    let sig = k
        .sign(format!("{ROSTER_CONTEXT}{part}").as_bytes())
        .unwrap();
    format!("{ROSTER_PREFIX}{part}.{}", b64::encode(&sig))
}
fn signed(r: &Roster, k: &DeviceKeys) -> SignedRoster {
    SignedRoster::parse(&raw(r, k)).unwrap()
}
fn draft(p: &SignedRoster, k: &DeviceKeys, change: Change) -> Roster {
    let mut r = p.roster().clone();
    r.version += 1;
    r.prev = Some(p.hash());
    r.issued_at += 1;
    r.signed_by = k.sign_key();
    r.membership.change = change;
    r
}

/// The devices of [`ring`], by index into its keys.
const DESKTOP: usize = 0;
const OTHER_DESKTOP: usize = 1;
const HOST: usize = 2;
const PHONE: usize = 3;
/// A key that is not enrolled.
const NEW: usize = 4;
const OTHER_DAEMON: usize = 5;
const DAEMON: usize = 6;
/// A key of nobody.
const STRANGER: usize = 7;

/// Two computers (enrollments 1 and 2), a standalone Host (3) and a phone (4).
fn ring() -> (Vec<DeviceKeys>, SignedRoster) {
    let ks: Vec<_> = (1..=8).map(keys).collect();
    let r = Roster {
        v: FORMAT,
        ring_id: RingId::derive(&ks[DESKTOP].sign_key()),
        version: 1,
        prev: None,
        relay_url: URL.into(),
        signed_by: ks[DESKTOP].sign_key(),
        issued_at: T0,
        members: vec![
            member(&ks[DESKTOP], "desktop", Role::Desktop, T0),
            member(&ks[DAEMON], "daemon", Role::Daemon, T0),
            member(&ks[OTHER_DESKTOP], "other desktop", Role::Desktop, T0),
            member(&ks[OTHER_DAEMON], "other daemon", Role::Daemon, T0),
            member(&ks[HOST], "headless", Role::Daemon, T0),
            member(&ks[PHONE], "mobile", Role::Mobile, T0),
        ],
        membership: Membership {
            enrollments: vec![
                unit(1, Kind::Computer, &[&ks[DESKTOP], &ks[DAEMON]], T0),
                unit(
                    2,
                    Kind::Computer,
                    &[&ks[OTHER_DESKTOP], &ks[OTHER_DAEMON]],
                    T0,
                ),
                unit(3, Kind::Daemon, &[&ks[HOST]], T0),
                unit(4, Kind::Mobile, &[&ks[PHONE]], T0),
            ],
            retired: vec![],
            change: Change::Genesis { proofs: vec![] },
        },
    };
    let all = [DESKTOP, DAEMON, OTHER_DESKTOP, OTHER_DAEMON, HOST, PHONE].map(|n| &ks[n]);
    let g = signed(&testing::consented(r, &all), &ks[DESKTOP]);
    (ks, g)
}

/// Takes the enrollments `gone` and their members out of `r`.
fn retire(r: &mut Roster, gone: &[u8]) {
    let gone: Vec<_> = gone.iter().map(|n| eid(*n)).collect();
    let m = &mut r.membership;
    let keys: Vec<_> = m
        .enrollments
        .iter()
        .filter(|u| gone.contains(&u.id))
        .flat_map(|u| u.members.clone())
        .collect();
    m.enrollments.retain(|u| !gone.contains(&u.id));
    m.retired.extend(gone);
    r.members.retain(|m| !keys.contains(&m.sign_key));
}
fn removal(p: &SignedRoster, k: &DeviceKeys, n: u8) -> Roster {
    let mut r = draft(
        p,
        k,
        Change::Remove {
            enrollment_id: eid(n),
        },
    );
    retire(&mut r, &[n]);
    r
}
/// `k` adds the computer `desktop` and `daemon` as enrollment `n`, with their consent.
fn enroll_computer(
    p: &SignedRoster,
    k: &DeviceKeys,
    n: u8,
    desktop: &DeviceKeys,
    daemon: &DeviceKeys,
) -> Roster {
    let mut r = enroll_draft(p, k, unit(n, Kind::Computer, &[desktop, daemon], T0 + 1));
    r.members
        .push(member(desktop, "laptop", Role::Desktop, T0 + 1));
    r.members
        .push(member(daemon, "laptop host", Role::Daemon, T0 + 1));
    testing::consented(r, &[desktop, daemon])
}
fn enroll_draft(p: &SignedRoster, k: &DeviceKeys, unit: Enrollment) -> Roster {
    let change = Change::Enroll {
        enrollment_id: unit.id.clone(),
        proofs: vec![],
    };
    let mut r = draft(p, k, change);
    r.membership.enrollments.push(unit);
    r
}
fn proofs(r: &mut Roster) -> &mut Vec<ConsentProof> {
    r.membership.proofs_mut().unwrap()
}
/// The cases the Relay's own implementation must decide the same way.
fn membership_vectors() -> Value {
    let (ks, g) = ring();
    let mut cases: Vec<Value> = vec![];
    let mut add = |name: &str, chain: Vec<String>, accepted: bool| {
        let result = RosterChain::from_tokens(&chain).is_ok();
        assert_eq!(result, accepted, "{name}");
        cases.push(json!({"name":name,"tokens":chain,"accepted":accepted}));
    };
    let after = |r: &Roster, k: &DeviceKeys| vec![g.token().to_string(), raw(r, k)];
    add("new_ring", vec![g.token().to_string()], true);
    let mut bad = g.roster().clone();
    bad.signed_by = ks[HOST].sign_key();
    bad.ring_id = RingId::derive(&ks[HOST].sign_key());
    add(
        "standalone_host_cannot_create_a_ring",
        vec![raw(&bad, &ks[HOST])],
        false,
    );
    let mut bad = g.roster().clone();
    proofs(&mut bad).pop();
    add(
        "new_ring_needs_the_consent_of_every_key",
        vec![raw(&bad, &ks[DESKTOP])],
        false,
    );
    let mut bad = g.roster().clone();
    bad.membership.enrollments[2].kind = Kind::Mobile;
    add(
        "enrollment_kind_must_match_its_roles",
        vec![raw(&bad, &ks[DESKTOP])],
        false,
    );
    let mut bad = g.roster().clone();
    bad.v = 2;
    add(
        "unknown_format_is_refused",
        vec![raw(&bad, &ks[DESKTOP])],
        false,
    );

    // Adding a computer.
    let (desktop, daemon) = (&ks[NEW], &ks[STRANGER]);
    let good = enroll_computer(&g, &ks[DESKTOP], 5, desktop, daemon);
    add("desktop_adds_a_computer", after(&good, &ks[DESKTOP]), true);
    let mut bad = good.clone();
    proofs(&mut bad).pop();
    add(
        "computer_needs_the_consent_of_its_daemon",
        after(&bad, &ks[DESKTOP]),
        false,
    );
    let mut bad = good.clone();
    bad.membership.enrollments.last_mut().unwrap().members =
        vec![desktop.sign_key(), ks[HOST].sign_key()];
    add(
        "computer_cannot_take_an_enrolled_daemon",
        after(&bad, &ks[DESKTOP]),
        false,
    );
    let mut bad = good.clone();
    bad.signed_by = ks[OTHER_DESKTOP].sign_key();
    add(
        "consent_binds_the_approving_desktop",
        after(&bad, &ks[OTHER_DESKTOP]),
        false,
    );
    let by_daemon = enroll_computer(&g, &ks[HOST], 5, desktop, daemon);
    add(
        "daemon_cannot_add_a_computer_even_with_its_consent",
        after(&by_daemon, &ks[HOST]),
        false,
    );
    let mut bad = good.clone();
    proofs(&mut bad)[0].context.hash = eid(99);
    add("tampered_consent_context", after(&bad, &ks[DESKTOP]), false);
    let mut bad = good.clone();
    for proof in proofs(&mut bad) {
        proof.context.kind = ConsentFlow::LocalGenesis;
        let k = if proof.key == desktop.sign_key() {
            desktop
        } else {
            daemon
        };
        let message = consent_message(&good, proof.expires_at, &proof.context).unwrap();
        proof.signature = Signature::from_bytes(k.sign(&message).unwrap());
    }
    add(
        "cross_flow_consent_is_refused_even_with_valid_signatures",
        after(&bad, &ks[DESKTOP]),
        false,
    );
    let mut bad = g.roster().clone();
    let message = |p: &ConsentProof| consent_message(g.roster(), p.expires_at, &p.context).unwrap();
    for proof in proofs(&mut bad) {
        proof.context.hash = eid(88);
        let k = ks.iter().find(|k| k.sign_key() == proof.key).unwrap();
        proof.signature = Signature::from_bytes(k.sign(&message(proof)).unwrap());
    }
    add(
        "local_context_must_match_exact_proposal",
        vec![raw(&bad, &ks[DESKTOP])],
        false,
    );

    // Adding a standalone Host.
    let mut host = enroll_draft(&g, &ks[PHONE], unit(6, Kind::Daemon, &[&ks[NEW]], T0 + 1));
    host.members
        .push(member(&ks[NEW], "new host", Role::Daemon, T0 + 1));
    let host = testing::consented(host, &[&ks[NEW]]);
    add("phone_adds_a_host", after(&host, &ks[PHONE]), true);
    let mut bad = host.clone();
    bad.signed_by = ks[HOST].sign_key();
    let bad = testing::consented(bad, &[&ks[NEW]]);
    add(
        "daemon_cannot_add_a_host_even_with_its_consent",
        after(&bad, &ks[HOST]),
        false,
    );

    // Removing.
    let own = removal(&g, &ks[HOST], 3);
    add("host_leaves", after(&own, &ks[HOST]), true);
    add(
        "desktop_removes_a_host",
        after(&removal(&g, &ks[OTHER_DESKTOP], 3), &ks[OTHER_DESKTOP]),
        true,
    );
    add(
        "phone_removes_a_host",
        after(&removal(&g, &ks[PHONE], 3), &ks[PHONE]),
        true,
    );
    add(
        "daemon_cannot_remove_another_device",
        after(&removal(&g, &ks[HOST], 2), &ks[HOST]),
        false,
    );
    add(
        "desktop_removes_a_whole_computer",
        after(&removal(&g, &ks[OTHER_DESKTOP], 1), &ks[OTHER_DESKTOP]),
        true,
    );
    let mut split = draft(
        &g,
        &ks[DAEMON],
        Change::Remove {
            enrollment_id: eid(1),
        },
    );
    split.membership.enrollments[0].members.pop();
    split
        .members
        .retain(|m| m.sign_key != ks[DAEMON].sign_key());
    add(
        "computer_cannot_be_split",
        after(&split, &ks[DAEMON]),
        false,
    );
    let left = signed(&own, &ks[HOST]);
    let mut reused = enroll_draft(
        &left,
        &ks[DESKTOP],
        unit(3, Kind::Daemon, &[&ks[NEW]], T0 + 2),
    );
    reused
        .members
        .push(member(&ks[NEW], "new", Role::Daemon, T0 + 2));
    let reused = testing::consented(reused, &[&ks[NEW]]);
    let mut t = after(&own, &ks[HOST]);
    t.push(raw(&reused, &ks[DESKTOP]));
    add("retired_enrollment_id_is_never_reused", t, false);
    let mut bad = own.clone();
    bad.prev = Some(left.hash());
    add(
        "changed_predecessor_cannot_rebase_signed_departure",
        after(&bad, &ks[HOST]),
        false,
    );
    let sig = raw(&own, &ks[HOST]).rsplit_once('.').unwrap().1.to_string();
    let part = b64::encode(&serde_json::to_vec(&bad).unwrap());
    let changed = format!("{ROSTER_PREFIX}{part}.{sig}");
    assert_eq!(
        SignedRoster::parse(&changed).unwrap_err(),
        RosterError::BadSignature
    );
    add(
        "changed_predecessor_invalidates_original_signature",
        vec![g.token().to_string(), changed],
        false,
    );
    json!({"contract":"ottiri-membership-v1","cases":cases})
}
fn vectors_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/ring/membership.json")
}
#[test]
#[ignore = "writes testdata/ring/membership.json"]
fn bless_membership_vectors() {
    let text = serde_json::to_string_pretty(&membership_vectors()).unwrap() + "\n";
    std::fs::write(vectors_path(), text).unwrap();
}
#[test]
fn membership_vectors_are_current() {
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(vectors_path()).unwrap()).unwrap();
    assert_eq!(file, membership_vectors(), "run bless_membership_vectors");
}

#[test]
fn member_limit_and_token_budget_are_enforced() {
    let ks: Vec<_> = (1..=65).map(keys).collect();
    let name = "x".repeat(64);
    let units: Vec<_> = ks[..64]
        .chunks(2)
        .map(|k| {
            [
                (&name[..], Role::Desktop, &k[0]),
                (&name[..], Role::Daemon, &k[1]),
            ]
        })
        .collect();
    let mut units: Vec<testing::Device<'_>> = units.iter().map(|u| &u[..]).collect();
    let g = testing::genesis(URL, T0, &units);
    assert!(g.token().len() <= MAX_ROSTER_TOKEN);
    let mut r = removal(&g, &ks[0], 77);
    for n in 1000u32..5000 {
        let mut bytes = [0u8; 32];
        bytes[..4].copy_from_slice(&n.to_le_bytes());
        r.membership.retired.push(b64::encode(&bytes));
    }
    assert_eq!(
        SignedRoster::parse(&raw(&r, &ks[0])),
        Err(RosterError::TooLarge)
    );
    let extra: testing::Device<'_> = &[("one more", Role::Mobile, &ks[64])];
    units.push(extra);
    let draft = testing::enroll_draft(&g, ks[0].sign_key(), T0, extra);
    assert!(draft.validate().is_err());
}

#[test]
fn departure_does_not_trust_bare_ack_forged_or_withheld_absence() {
    use ottiri_protocol::ring::relay::{DepartureClient, DepartureStatus};
    use std::{net::TcpListener, sync::Arc, time::Duration};
    use tungstenite::Message;
    for mode in ["bare_ack", "forged_chain", "opaque_absence", "withheld"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (a, daemon) = (keys(1), keys(2));
        let g = testing::computer(&url, T0, &a, &daemon);
        let chain = RosterChain::from_chain(vec![g]).unwrap();
        let target = chain.head().roster().membership.enrollments[0].clone();
        let foreign = testing::computer(&url, T0, &keys(3), &keys(4));
        let foreign = foreign.token().to_string();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut ws = tungstenite::accept(socket).unwrap();
            ws.send(Message::text(
                json!({"t":"challenge","v":1,"nonce":b64::encode(&[7;32]),"rosterVersion":1})
                    .to_string(),
            ))
            .unwrap();
            let request: Value =
                serde_json::from_str(ws.read().unwrap().into_text().unwrap().as_str()).unwrap();
            let request_id = request["id"].clone();
            if mode == "withheld" {
                std::thread::sleep(Duration::from_millis(400));
                return;
            }
            if mode == "opaque_absence" {
                ws.send(Message::text(
                    json!({"t":"absent","id":request_id,"removed":true}).to_string(),
                ))
                .unwrap();
                let _ = ws.close(None);
                return;
            }
            if mode == "forged_chain" {
                ws.send(Message::text(
                    json!({"t":"roster.chain","id":request_id,"rosters":[foreign],"more":false})
                        .to_string(),
                ))
                .unwrap();
                return;
            }
            ws.send(Message::text(
                json!({"t":"roster.chain","id":request_id,"rosters":[],"more":false}).to_string(),
            ))
            .unwrap();
            let put: Value =
                serde_json::from_str(ws.read().unwrap().into_text().unwrap().as_str()).unwrap();
            assert_eq!(put["t"], "leave.put");
            ws.send(Message::text(json!({"t":"ok","id":put["id"]}).to_string()))
                .unwrap();
            let sync: Value =
                serde_json::from_str(ws.read().unwrap().into_text().unwrap().as_str()).unwrap();
            ws.send(Message::text(
                json!({"t":"roster.chain","id":sync["id"],"rosters":[],"more":false}).to_string(),
            ))
            .unwrap();
        });
        let mut client =
            DepartureClient::connect(chain, Arc::new(a), target, None, Duration::from_millis(250))
                .unwrap();
        let result = client.complete();
        assert!(
            !matches!(result, Ok(DepartureStatus::Absent(_))),
            "{mode} cannot prove absence"
        );
        assert_eq!(client.chain().head().version(), 1);
        server.join().unwrap();
    }
}

// A phone enrolls as its own Mobile unit and signs its own consent.
mod mobile {
    use super::*;
    use ottiri_protocol::ring::membership::{consent_proposal_hash, verify_enroll_proposal};
    use ottiri_protocol::ring::pairing::adoption::{
        apply_consent, enroll_proposal, AdoptionConsent, AdoptionIntent, JoinTarget, PublicIdentity,
    };
    use ottiri_protocol::ring::pairing::PairError;

    fn identity(k: &DeviceKeys, name: &str) -> PublicIdentity {
        PublicIdentity {
            sign_key: k.sign_key(),
            noise_key: k.noise_key(),
            name: name.into(),
        }
    }
    fn intent(phone: &DeviceKeys) -> AdoptionIntent {
        AdoptionIntent {
            operation: eid(77),
            expires_at: 103 + 300,
            target: JoinTarget::Mobile {
                phone: identity(phone, "my phone"),
            },
        }
    }
    fn chain() -> (Vec<DeviceKeys>, RosterChain) {
        let (ks, g) = ring();
        (ks, RosterChain::from_chain(vec![g]).unwrap())
    }
    fn consent_for(
        r: &Roster,
        i: &AdoptionIntent,
        k: &DeviceKeys,
        hash: &[u8; 32],
    ) -> AdoptionConsent {
        let context = pairing_consent_context(r, hash).unwrap();
        AdoptionConsent {
            operation: i.operation.clone(),
            proposal_hash: consent_proposal_hash(r).unwrap(),
            proofs: vec![ConsentProof {
                key: k.sign_key(),
                expires_at: i.expires_at,
                context: context.clone(),
                signature: Signature::from_bytes(
                    k.sign(&consent_message(r, i.expires_at, &context).unwrap())
                        .unwrap(),
                ),
            }],
        }
    }

    #[test]
    fn mobile_target_shape_kind_and_name() {
        let phone = keys(30);
        let i = intent(&phone);
        let v = serde_json::to_value(&i.target).unwrap();
        assert_eq!(v["kind"], json!("mobile"));
        assert_eq!(v["phone"]["name"], json!("my phone"));
        let back: JoinTarget = serde_json::from_value(v).unwrap();
        assert_eq!(back, i.target);
        assert_eq!(i.target.enrollment_kind(), Kind::Mobile);
        assert_eq!(i.target.identities().len(), 1);
        assert_eq!(i.target.identities()[0].1, Role::Mobile);
        assert_eq!(i.target.principal().sign_key, phone.sign_key());
        i.validate().unwrap();
        for bad in ["", " padded ", "line\nbreak"] {
            let t = JoinTarget::Mobile {
                phone: identity(&phone, bad),
            };
            assert!(t.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mobile_enroll_is_a_valid_unsigned_proposal_completed_only_by_the_phones_proof() {
        let (ks, mut c) = chain();
        let phone = keys(30);
        let i = intent(&phone);
        let p = enroll_proposal(c.head(), ks[0].sign_key(), &i, 103).unwrap();
        verify_enroll_proposal(c.head(), &p).unwrap();
        i.target.matches_proposal(&p).unwrap();
        let m = &p.membership;
        let unit = m.unit(&i.operation).unwrap();
        assert_eq!(unit.kind, Kind::Mobile);
        assert_eq!(unit.members, vec![phone.sign_key()]);
        assert_eq!(p.member(&phone.sign_key()).unwrap().role, Role::Mobile);
        // Unsigned consent: the signed successor does not verify.
        assert!(c.clone().accept(&[signed(&p, &ks[0])]).is_err());
        let hash = [9u8; 32];
        // Another key's (even a member Desktop's) proof is not the phone's consent.
        assert_eq!(
            apply_consent(&p, &i, &hash, consent_for(&p, &i, &ks[0], &hash)).unwrap_err(),
            PairError::Crypto
        );
        // A proof bound to another transcript is not consent for this session.
        assert_eq!(
            apply_consent(&p, &i, &hash, consent_for(&p, &i, &phone, &[8; 32])).unwrap_err(),
            PairError::Crypto
        );
        let done = apply_consent(&p, &i, &hash, consent_for(&p, &i, &phone, &hash)).unwrap();
        c.accept(&[signed(&done, &ks[0])]).unwrap();
        assert_eq!(
            c.head().member(&phone.sign_key()).unwrap().role,
            Role::Mobile
        );
    }

    #[test]
    fn mobile_target_refuses_a_proposal_that_changed_kind_role_or_keys() {
        let (ks, c) = chain();
        let phone = keys(30);
        let i = intent(&phone);
        let daemon = AdoptionIntent {
            target: JoinTarget::StandaloneDaemon {
                daemon: identity(&phone, "my phone"),
            },
            ..i.clone()
        };
        let as_daemon = enroll_proposal(c.head(), ks[0].sign_key(), &daemon, 103).unwrap();
        assert!(i.target.matches_proposal(&as_daemon).is_err());
        let other = intent(&keys(31));
        let p = enroll_proposal(c.head(), ks[0].sign_key(), &other, 103).unwrap();
        assert!(i.target.matches_proposal(&p).is_err());
        // An existing member (the phone) cannot be enrolled a second time.
        assert!(enroll_proposal(c.head(), ks[0].sign_key(), &intent(&ks[3]), 103).is_err());
        // A Daemon is not an approver.
        assert!(enroll_proposal(c.head(), ks[2].sign_key(), &i, 103).is_err());
    }
}
fn accepts(head: &SignedRoster, next: SignedRoster) -> RosterChain {
    RosterChain::from_chain(vec![head.clone(), next]).unwrap()
}

#[test]
fn remove_unit_removes_a_whole_computer() {
    let (ks, c) = ring();
    let r = remove_unit(&c, &ks[1], c.roster().issued_at + 5, &eid(1)).unwrap();
    let m = &r.roster().membership;
    assert_eq!(r.version(), c.version() + 1);
    assert_eq!(r.roster().prev.as_deref(), Some(c.hash().as_str()));
    assert!(m.unit(&eid(1)).is_none());
    assert!(m.retired.contains(&eid(1)));
    assert!(matches!(m.change, Change::Remove { ref enrollment_id } if *enrollment_id == eid(1)));
    for k in [&ks[DESKTOP], &ks[DAEMON]] {
        assert!(r.member(&k.sign_key()).is_none());
    }
    let chain = accepts(&c, r);
    assert_eq!(chain.head().roster().members.len(), 4);
    // A clock behind the predecessor never rolls issuedAt back.
    let back = remove_unit(&c, &ks[1], 1, &eid(1)).unwrap();
    assert_eq!(back.roster().issued_at, c.roster().issued_at);
}

#[test]
fn remove_unit_removes_a_mobile() {
    let (ks, p) = ring();
    let r = remove_unit(&p, &ks[0], 103, &eid(4)).unwrap();
    assert!(r.member(&ks[3].sign_key()).is_none());
    accepts(&p, r);
}

#[test]
fn remove_unit_removes_a_standalone_daemon() {
    let (ks, p) = ring();
    let r = remove_unit(&p, &ks[1], 103, &eid(3)).unwrap();
    assert!(r.member(&ks[2].sign_key()).is_none());
    assert_eq!(r.roster().membership.enrollments.len(), 3);
    accepts(&p, r);
}

#[test]
fn remove_unit_refuses_a_daemon_signer_for_another_unit() {
    let (ks, p) = ring();
    assert!(remove_unit(&p, &ks[2], 103, &eid(2)).is_err());
    assert!(
        remove_unit(&p, &ks[0], 103, &eid(77)).is_err(),
        "unknown unit"
    );
}

#[test]
fn half_computer_removal_is_refused() {
    let (ks, g) = ring();
    let mut half = removal(&g, &ks[OTHER_DESKTOP], 1);
    half.members
        .push(g.member(&ks[DESKTOP].sign_key()).unwrap().clone());
    let refused = |r: &Roster| {
        let t = [g.token().to_string(), raw(r, &ks[OTHER_DESKTOP])];
        assert!(RosterChain::from_tokens(&t).is_err());
    };
    refused(&half);
    // Keeping the unit listed with only its Desktop is refused the same way.
    let mut unit = g.roster().membership.unit(&eid(1)).unwrap().clone();
    unit.members.retain(|k| *k == ks[DESKTOP].sign_key());
    half.membership.enrollments.push(unit);
    half.membership.retired.clear();
    refused(&half);
}

/// Who may approve a Device Code, and the standalone Daemon that
/// joins as a Computer in one approval.
mod pre {
    use super::*;
    use ottiri_protocol::ring::membership::{enroll_approver, verify_enroll_proposal};
    use ottiri_protocol::ring::pairing::adoption::{
        enroll_proposal, standalone_unit_to_replace, AdoptionIntent, JoinTarget, PublicIdentity,
    };

    fn identity(k: &DeviceKeys, name: &str) -> PublicIdentity {
        PublicIdentity {
            name: name.into(),
            sign_key: k.sign_key(),
            noise_key: k.noise_key(),
        }
    }
    fn computer(desktop: &DeviceKeys, daemon: &DeviceKeys, op: u8) -> AdoptionIntent {
        AdoptionIntent {
            operation: eid(op),
            expires_at: 10_000,
            target: JoinTarget::Computer {
                desktop: identity(desktop, "laptop"),
                daemon: identity(daemon, "laptop host"),
            },
        }
    }

    #[test]
    fn mobile_signed_enroll_proposal_verifies() {
        let (ks, head) = ring();
        let mobile = &ks[3];
        assert!(enroll_approver(&head, &mobile.sign_key()));
        let i = computer(&keys(40), &keys(41), 20);
        let p = enroll_proposal(&head, mobile.sign_key(), &i, head.roster().issued_at + 1).unwrap();
        verify_enroll_proposal(&head, &p).unwrap();
        // Completed by both joining keys' proofs and signed by the phone, it is a valid
        // successor (the phone is an admin of the chain rules).
        let done = testing::consented(p, &[&keys(40), &keys(41)]);
        accepts(&head, signed(&done, mobile));
    }

    #[test]
    fn daemon_signed_enroll_proposal_refused() {
        let (ks, head) = ring();
        let daemon = &ks[DAEMON];
        assert!(!enroll_approver(&head, &daemon.sign_key()));
        let i = computer(&keys(40), &keys(41), 21);
        let mut r =
            enroll_proposal(&head, ks[0].sign_key(), &i, head.roster().issued_at + 1).unwrap();
        r.signed_by = daemon.sign_key();
        assert!(verify_enroll_proposal(&head, &r).is_err());
        assert!(
            !enroll_approver(&head, &ks[2].sign_key()),
            "standalone Daemon"
        );
        assert!(
            !enroll_approver(&head, &keys(77).sign_key()),
            "never a member"
        );
    }

    #[test]
    fn standalone_replace_only_exact_daemon_unit() {
        let (ks, head) = ring();
        // ks[2] is the standalone Daemon unit eid(3).
        let new_desktop = keys(50);
        let exact = computer(&new_desktop, &ks[2], 30);
        assert_eq!(
            standalone_unit_to_replace(&head, &exact).unwrap(),
            Some(eid(3))
        );
        // Nobody enrolled: nothing to replace.
        assert_eq!(
            standalone_unit_to_replace(&head, &computer(&keys(51), &keys(52), 31)).unwrap(),
            None
        );
        // Same signing key, another Noise key: not the same Daemon.
        let mut other_noise = exact.clone();
        if let JoinTarget::Computer { daemon, .. } = &mut other_noise.target {
            daemon.noise_key = keys(53).noise_key();
        }
        assert!(standalone_unit_to_replace(&head, &other_noise).is_err());
        // The "Desktop" key belongs to another unit: never taken over.
        assert!(standalone_unit_to_replace(&head, &computer(&ks[1], &keys(54), 32)).is_err());
        // A Daemon that is part of a Computer is not standalone.
        assert!(standalone_unit_to_replace(&head, &computer(&keys(55), &ks[DAEMON], 33)).is_err());
        // A Mobile key already enrolled.
        let phone = AdoptionIntent {
            operation: eid(34),
            expires_at: 10_000,
            target: JoinTarget::Mobile {
                phone: identity(&ks[3], "my phone"),
            },
        };
        assert!(standalone_unit_to_replace(&head, &phone).is_err());
    }

    #[test]
    fn remove_then_enroll_regroups_standalone_daemon_as_computer() {
        let (ks, head) = ring();
        let desktop = keys(60);
        let i = computer(&desktop, &ks[2], 40);
        let id = standalone_unit_to_replace(&head, &i).unwrap().unwrap();
        let removed = remove_unit(&head, &ks[0], head.roster().issued_at + 1, &id).unwrap();
        let chain = accepts(&head, removed.clone());
        assert!(chain.member(&ks[2].sign_key()).is_none());
        // Now nothing of the target is a member: a plain Enroll of the Computer.
        assert_eq!(standalone_unit_to_replace(&removed, &i).unwrap(), None);
        let p = enroll_proposal(
            &removed,
            ks[0].sign_key(),
            &i,
            removed.roster().issued_at + 1,
        )
        .unwrap();
        let p = testing::consented(p, &[&desktop, &ks[2]]);
        let enrolled = signed(&p, &ks[0]);
        let chain = RosterChain::from_chain(vec![head, removed, enrolled]).unwrap();
        let m = &chain.head().roster().membership;
        assert!(
            m.retired.contains(&id),
            "the old standalone id stays retired"
        );
        let unit = m.unit(&eid(40)).unwrap();
        assert_eq!(unit.kind, Kind::Computer);
        assert!(unit.members.contains(&ks[2].sign_key()));
        assert!(chain.member(&ks[2].sign_key()).is_some());
    }
}
