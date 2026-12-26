use ottiri_protocol::ring::companion::{CompanionPolicy, CompanionProfile};
use ottiri_protocol::ring::pairing::adoption::{AdoptionIntent, JoinTarget, PublicIdentity};
use ottiri_protocol::ring::{b64, DeviceKeys};

fn identity(keys: &DeviceKeys) -> PublicIdentity {
    PublicIdentity {
        name: "computer".into(),
        sign_key: keys.sign_key(),
        noise_key: keys.noise_key(),
    }
}

fn fixture_profile(desktop: &DeviceKeys, daemon: &DeviceKeys) -> CompanionProfile {
    let base = std::env::temp_dir();
    CompanionProfile::for_stores(
        base.join("fixture-desktop").to_str().unwrap().into(),
        base.join("fixture-daemon").to_str().unwrap().into(),
        identity(desktop),
        identity(daemon),
        base.join("fixture-daemon/companion.sock")
            .to_str()
            .unwrap()
            .into(),
    )
}

#[test]
fn companion_possession_is_operation_scoped_and_never_consent() {
    let desktop = DeviceKeys::generate().unwrap();
    let daemon = DeviceKeys::generate().unwrap();
    let profile = fixture_profile(&desktop, &daemon);
    let intent = AdoptionIntent {
        operation: b64::encode(&[2; 32]),
        expires_at: 1600,
        target: JoinTarget::Computer {
            desktop: profile.desktop.clone(),
            daemon: profile.daemon.clone(),
        },
    };
    let mut policy = CompanionPolicy::new(profile).unwrap();
    policy.start(intent.clone(), 1000).unwrap();
    assert!(policy
        .possession(&daemon, &b64::encode(&[3; 32]), [4; 32], 1000)
        .is_err());
    policy
        .possession(&daemon, &intent.operation, [4; 32], 1000)
        .unwrap();
    assert!(policy
        .possession(&daemon, &intent.operation, [5; 32], 1000)
        .is_err());
    policy.cancel(&intent.operation).unwrap();
    assert!(policy
        .possession(&daemon, &intent.operation, [4; 32], 1000)
        .is_err());
    assert!(
        policy.start(intent, 1000).is_err(),
        "cancelled operation cannot be replayed"
    );
}

// Synthetic local policy unit fixture, not an enrolled Ring/controller success fixture.
fn prepared() -> (
    CompanionPolicy,
    DeviceKeys,
    DeviceKeys,
    AdoptionIntent,
    ottiri_protocol::ring::Roster,
) {
    use ottiri_protocol::ring::companion::{CompanionProposal, ConsentTranscript};
    use ottiri_protocol::ring::membership::{Enrollment, EnrollmentKind, Membership, RosterChange};
    use ottiri_protocol::ring::{Member, RingId, Role, Roster};
    let desktop = DeviceKeys::generate().unwrap();
    let daemon = DeviceKeys::generate().unwrap();
    let profile = fixture_profile(&desktop, &daemon);
    let intent = AdoptionIntent {
        operation: b64::encode(&[12; 32]),
        expires_at: 1600,
        target: profile.target(),
    };
    let mut policy = CompanionPolicy::new(profile).unwrap();
    policy.start(intent.clone(), 1000).unwrap();
    let member =
        |k: &DeviceKeys, role| Member::new("computer", role, k.sign_key(), k.noise_key(), 1000);
    let roster = Roster {
        v: 1,
        ring_id: RingId::derive(&desktop.sign_key()),
        version: 1,
        prev: None,
        relay_url: "ws://127.0.0.1:7777".into(),
        signed_by: desktop.sign_key(),
        issued_at: 1000,
        members: vec![
            member(&desktop, Role::Desktop),
            member(&daemon, Role::Daemon),
        ],
        membership: Membership {
            enrollments: vec![Enrollment {
                id: b64::encode(&[12; 32]),
                kind: EnrollmentKind::Computer,
                members: vec![desktop.sign_key(), daemon.sign_key()],
                enrolled_at: 1000,
            }],
            retired: vec![],
            change: RosterChange::Genesis { proofs: vec![] },
        },
    };
    policy
        .prepare(
            CompanionProposal {
                operation: intent.operation.clone(),
                predecessor: vec![],
                proposal: roster.clone(),
                transcript: ConsentTranscript::Local,
            },
            None,
            1000,
        )
        .unwrap();
    (policy, desktop, daemon, intent, roster)
}

#[test]
fn companion_consent_requires_exact_desktop_proof_and_cannot_be_replayed() {
    use ottiri_protocol::ring::companion::CompanionPhase;
    use ottiri_protocol::ring::membership::{consent_message, local_consent_context, ConsentProof};
    use ottiri_protocol::ring::{Signature, Signer};
    let (mut policy, desktop, daemon, intent, roster) = prepared();
    let context = local_consent_context(&roster).unwrap();
    let message = consent_message(&roster, intent.expires_at, &context).unwrap();
    let mut proof = ConsentProof {
        key: daemon.sign_key(),
        expires_at: intent.expires_at,
        context: context.clone(),
        signature: Signature::from_bytes(daemon.sign(&message).unwrap()),
    };
    assert!(policy
        .consent(&daemon, &intent.operation, &proof, 1000)
        .is_err());
    proof.key = desktop.sign_key();
    proof.signature = Signature::from_bytes(desktop.sign(b"arbitrary bytes").unwrap());
    assert!(policy
        .consent(&daemon, &intent.operation, &proof, 1000)
        .is_err());
    proof.signature = Signature::from_bytes(desktop.sign(&message).unwrap());
    let mut changed = proof.clone();
    changed.context.hash = b64::encode(&[99; 32]);
    assert!(policy
        .consent(&daemon, &intent.operation, &changed, 1000)
        .is_err());
    assert!(policy
        .consent(&daemon, &b64::encode(&[99; 32]), &proof, 1000)
        .is_err());
    assert!(policy
        .consent(&daemon, &intent.operation, &proof, 1600)
        .is_err());
    let consent = policy
        .consent(&daemon, &intent.operation, &proof, 1000)
        .unwrap();
    assert!(ottiri_protocol::ring::verify(
        &daemon.sign_key(),
        &message,
        &consent.signature
    ));
    assert!(policy
        .consent(&daemon, &intent.operation, &proof, 1000)
        .is_err());
    policy.cancel(&intent.operation).unwrap();
    assert_eq!(
        policy.phase(&intent.operation).unwrap(),
        CompanionPhase::ConsentMayHaveLeft
    );
}

#[test]
fn mobile_scope_and_host_confirmation_bits_are_not_companion_authority() {
    use ottiri_protocol::ring::companion::CompanionRequest;
    for json in [
        r#"{"type":"sign","bytes":"eA"}"#,
        r#"{"type":"confirm","operation":"x","confirm":true}"#,
        r#"{"type":"start","scope":"mobile","confirm":true,"intent":{}}"#,
    ] {
        assert!(serde_json::from_str::<CompanionRequest>(json).is_err());
    }
}

#[test]
fn unsigned_local_preparation_never_authorizes_a_roster_chain() {
    let (_, desktop, _, _, roster) = prepared();
    ottiri_protocol::ring::membership::verify_genesis_proposal(&roster).unwrap();
    // A real creator signature without the two consent proofs is still not membership.
    let signed = roster.sign(&desktop).unwrap();
    assert!(ottiri_protocol::ring::RosterChain::from_chain(vec![signed]).is_err());
}

#[test]
fn uncertain_consent_survives_expiry_and_refuses_new_start() {
    use ottiri_protocol::ring::companion::CompanionPhase;
    use ottiri_protocol::ring::membership::{consent_message, local_consent_context, ConsentProof};
    use ottiri_protocol::ring::{Signature, Signer};
    let (mut policy, desktop, daemon, intent, roster) = prepared();
    let context = local_consent_context(&roster).unwrap();
    let message = consent_message(&roster, intent.expires_at, &context).unwrap();
    let proof = ConsentProof {
        key: desktop.sign_key(),
        expires_at: intent.expires_at,
        context,
        signature: Signature::from_bytes(desktop.sign(&message).unwrap()),
    };
    policy
        .consent(&daemon, &intent.operation, &proof, 1000)
        .unwrap();
    let retained = serde_json::to_value(&policy).unwrap();
    let next = AdoptionIntent {
        operation: b64::encode(&[77; 32]),
        expires_at: 2201,
        target: intent.target.clone(),
    };
    assert!(
        policy.start(next, 1601).is_err(),
        "expiry is not proof of nonpublication"
    );
    assert_eq!(
        policy.phase(&intent.operation).unwrap(),
        CompanionPhase::ConsentMayHaveLeft
    );
    assert_eq!(serde_json::to_value(&policy).unwrap(), retained);
}

#[test]
fn cancelled_local_proposal_proof_cannot_be_reused_under_a_new_operation() {
    use ottiri_protocol::ring::companion::{CompanionProposal, ConsentTranscript};
    use ottiri_protocol::ring::membership::{consent_message, local_consent_context, ConsentProof};
    use ottiri_protocol::ring::{Signature, Signer};
    let (mut policy, desktop, daemon, old, roster) = prepared();
    let context = local_consent_context(&roster).unwrap();
    let proof = ConsentProof {
        key: desktop.sign_key(),
        expires_at: old.expires_at,
        context: context.clone(),
        signature: Signature::from_bytes(
            desktop
                .sign(&consent_message(&roster, old.expires_at, &context).unwrap())
                .unwrap(),
        ),
    };
    policy.cancel(&old.operation).unwrap();
    let new = AdoptionIntent {
        operation: b64::encode(&[88; 32]),
        expires_at: old.expires_at,
        target: old.target,
    };
    policy.start(new.clone(), 1000).unwrap();
    if policy
        .prepare(
            CompanionProposal {
                operation: new.operation.clone(),
                predecessor: vec![],
                proposal: roster,
                transcript: ConsentTranscript::Local,
            },
            None,
            1000,
        )
        .is_ok()
    {
        assert!(
            policy
                .consent(&daemon, &new.operation, &proof, 1000)
                .is_err(),
            "a new operation must not reuse the old local proof statement"
        );
    }
}

#[test]
fn fresh_create_preparation_still_refuses_unrelated_enrollments() {
    use ottiri_protocol::ring::companion::{CompanionProposal, ConsentTranscript};
    use ottiri_protocol::ring::membership::{Enrollment, EnrollmentKind};
    use ottiri_protocol::ring::{Member, Role};
    let (_, desktop, daemon, intent, mut proposal) = prepared();
    let mobile = DeviceKeys::generate().unwrap();
    proposal.members.push(Member::new(
        "unrelated",
        Role::Mobile,
        mobile.sign_key(),
        mobile.noise_key(),
        1000,
    ));
    let mut membership = proposal.membership.clone();
    membership.enrollments.push(Enrollment {
        id: b64::encode(&[64; 32]),
        kind: EnrollmentKind::Mobile,
        members: vec![mobile.sign_key()],
        enrolled_at: 1000,
    });
    proposal.membership = membership.clone();
    ottiri_protocol::ring::membership::verify_genesis_proposal(&proposal).unwrap();
    let mut policy = CompanionPolicy::new(fixture_profile(&desktop, &daemon)).unwrap();
    policy.start(intent.clone(), 1000).unwrap();
    let error = policy
        .prepare(
            CompanionProposal {
                operation: intent.operation,
                predecessor: vec![],
                proposal,
                transcript: ConsentTranscript::Local,
            },
            None,
            1000,
        )
        .expect_err("fresh Create must remain exactly its local Computer");
    assert!(error.contains("exactly one computer"), "{error}");
}

/// A standalone Daemon that pairs as a Computer, and abandoning a
/// consented operation that never enrolled.
mod pre {
    use super::*;
    use ottiri_protocol::ring::companion::{CompanionPhase, CompanionProposal, ConsentTranscript};
    use ottiri_protocol::ring::membership::{consent_message, local_consent_context, ConsentProof};
    use ottiri_protocol::ring::pairing::adoption::enroll_proposal;
    use ottiri_protocol::ring::{testing, Role, RosterChain, Signature, Signer};

    /// v1 is Computer A; v2 adds `daemon` as a standalone Daemon.
    fn standalone_member(
        a_desk: &DeviceKeys,
        a_daemon: &DeviceKeys,
        daemon: &DeviceKeys,
    ) -> RosterChain {
        let g = testing::computer("ws://127.0.0.1:7777", 1000, a_desk, a_daemon);
        let e = testing::enroll(&g, a_desk, 1001, &[("host", Role::Daemon, daemon)]);
        RosterChain::from_chain(vec![g, e]).unwrap()
    }

    fn tokens(c: &RosterChain) -> Vec<String> {
        c.versions().iter().map(|r| r.token().to_string()).collect()
    }

    /// The new Desktop's policy, possession done, and the Computer proposal on `pred`.
    fn pairing(
        desk: &DeviceKeys,
        daemon: &DeviceKeys,
        approver: &DeviceKeys,
        pred: &RosterChain,
    ) -> (CompanionPolicy, CompanionProposal) {
        let profile = fixture_profile(desk, daemon);
        let intent = AdoptionIntent {
            operation: b64::encode(&[30; 32]),
            expires_at: 1500,
            target: profile.target(),
        };
        let mut policy = CompanionPolicy::new(profile).unwrap();
        policy.start(intent.clone(), 1100).unwrap();
        policy
            .possession(daemon, &intent.operation, [42; 32], 1100)
            .unwrap();
        let proposal = enroll_proposal(pred.head(), approver.sign_key(), &intent, 1003).unwrap();
        (
            policy,
            CompanionProposal {
                operation: intent.operation,
                predecessor: tokens(pred),
                proposal,
                transcript: ConsentTranscript::Pairing {
                    final_noise_hash: b64::encode(&[42; 32]),
                },
            },
        )
    }

    #[test]
    fn pairing_prepare_allows_retired_standalone_unit() {
        let (a_desk, a_daemon, daemon, desk) = (
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
        );
        let trusted = standalone_member(&a_desk, &a_daemon, &daemon);
        let removed = testing::remove(trusted.head(), &a_desk, 1002, &daemon.sign_key());
        let mut pred = trusted.clone();
        pred.accept(std::slice::from_ref(&removed)).unwrap();
        let (mut policy, proposal) = pairing(&desk, &daemon, &a_desk, &pred);
        policy.prepare(proposal, Some(&trusted), 1100).unwrap();
        assert_eq!(
            policy.phase(&b64::encode(&[30; 32])).unwrap(),
            CompanionPhase::Prepared
        );
    }

    #[test]
    fn pairing_prepare_refuses_daemon_still_member() {
        let (a_desk, a_daemon, daemon, desk) = (
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
        );
        let trusted = standalone_member(&a_desk, &a_daemon, &daemon);
        // Its standalone unit is not retired: the Enroll of the Computer is refused (the
        // Daemon key is still a member), and so is the counterpart's preparation.
        let target = fixture_profile(&desk, &daemon).target();
        let intent = AdoptionIntent {
            operation: b64::encode(&[30; 32]),
            expires_at: 1500,
            target,
        };
        assert!(enroll_proposal(trusted.head(), a_desk.sign_key(), &intent, 1003).is_err());
        // Another Ring's predecessor that retired the Daemon is refused: it must extend the
        // retained chain.
        let (o_desk, o_daemon) = (
            DeviceKeys::generate().unwrap(),
            DeviceKeys::generate().unwrap(),
        );
        let foreign = standalone_member(&o_desk, &o_daemon, &daemon);
        let removed = testing::remove(foreign.head(), &o_desk, 1002, &daemon.sign_key());
        let mut pred = foreign.clone();
        pred.accept(std::slice::from_ref(&removed)).unwrap();
        let (mut policy, proposal) = pairing(&desk, &daemon, &o_desk, &pred);
        assert!(policy.prepare(proposal, Some(&trusted), 1100).is_err());
    }

    #[test]
    fn abandon_expired_only_after_deadline() {
        let (mut policy, desktop, daemon, intent, roster) = super::prepared();
        let context = local_consent_context(&roster).unwrap();
        let message = consent_message(&roster, intent.expires_at, &context).unwrap();
        let proof = ConsentProof {
            key: desktop.sign_key(),
            expires_at: intent.expires_at,
            context,
            signature: Signature::from_bytes(desktop.sign(&message).unwrap()),
        };
        // Nothing consented yet: nothing to abandon.
        assert!(policy.abandon(&intent.operation, 1700, None).is_err());
        policy
            .consent(&daemon, &intent.operation, &proof, 1000)
            .unwrap();
        assert!(!policy.idle());
        assert!(!policy.idle_or_expired(1599));
        assert!(policy.idle_or_expired(1600));
        assert!(
            policy.abandon(&intent.operation, 1599, None).is_err(),
            "before the deadline the approver may still publish"
        );
        policy.abandon(&intent.operation, 1600, None).unwrap();
        assert!(policy.idle());
        // The abandoned operation can never start again; a new one can.
        assert!(policy.start(intent.clone(), 1601).is_err());
        let next = AdoptionIntent {
            operation: b64::encode(&[78; 32]),
            expires_at: 2201,
            target: intent.target.clone(),
        };
        policy.start(next, 1601).unwrap();
    }
}

/// A Join retried many times while its slot never met a peer (each attempt started,
/// then cancelled before any possession) never exhausts the operation capacity. An
/// operation that produced a possession is still retired and cannot be restarted.
#[test]
fn unused_cancelled_operations_do_not_exhaust_capacity() {
    let desktop = DeviceKeys::generate().unwrap();
    let daemon = DeviceKeys::generate().unwrap();
    let profile = fixture_profile(&desktop, &daemon);
    let target = JoinTarget::Computer {
        desktop: profile.desktop.clone(),
        daemon: profile.daemon.clone(),
    };
    let intent = |n: u32| AdoptionIntent {
        operation: b64::encode(&[
            (n % 251) as u8,
            (n / 251) as u8,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
            7,
        ]),
        expires_at: 1600,
        target: target.clone(),
    };
    let mut policy = CompanionPolicy::new(profile).unwrap();
    for n in 0..200 {
        let i = intent(n);
        policy
            .start(i.clone(), 1000)
            .unwrap_or_else(|e| panic!("attempt {n}: {e}"));
        policy.cancel(&i.operation).unwrap();
    }
    // A used (possession) operation is retired: never restarted.
    let used = intent(500);
    policy.start(used.clone(), 1000).unwrap();
    policy
        .possession(&daemon, &used.operation, [4; 32], 1000)
        .unwrap();
    policy.cancel(&used.operation).unwrap();
    policy.start(intent(501), 1000).unwrap();
    policy.cancel(&intent(501).operation).unwrap();
    assert!(
        policy.start(used, 1000).is_err(),
        "a used, cancelled operation cannot be restarted"
    );
    // Used operations still count toward the capacity.
    for n in 600..700 {
        let i = intent(n);
        if policy.start(i.clone(), 1000).is_err() {
            assert!(
                n > 600 + 60,
                "capacity reached after only {} used operations",
                n - 600
            );
            return;
        }
        policy
            .possession(&daemon, &i.operation, [4; 32], 1000)
            .unwrap();
        policy.cancel(&i.operation).unwrap();
    }
    panic!("used operations never reached the capacity");
}
