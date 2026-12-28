//! Properties of a computer's counterpart obligations that fixed bugs left behind.

use super::*;
use crate::ring::pairing::adoption::enroll_proposal;
use crate::ring::{testing, Role};
use proptest::prelude::*;
use std::sync::OnceLock;

const NOW: u64 = 10_000;

/// A new computer, and what the Ring it wants to join may look like when it gives up.
struct World {
    daemon: DeviceKeys,
    profile: CompanionProfile,
    /// Consented: the proof may have left.
    consented: CompanionPolicy,
    /// The computer as version 3 of the Ring.
    accepted: RosterChain,
    /// Chains, and whether each proves that the operation can never install.
    evidence: Vec<(RosterChain, bool)>,
}

fn intent(profile: &CompanionProfile, n: u32, expires_at: u64) -> AdoptionIntent {
    let mut operation = [0; 32];
    operation[..4].copy_from_slice(&n.to_be_bytes());
    AdoptionIntent {
        operation: b64::encode(&operation),
        expires_at,
        target: profile.target(),
    }
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let new = || DeviceKeys::generate().expect("randomness");
        let (desktop, daemon, approver, host) = (new(), new(), new(), new());
        let identity = |k: &DeviceKeys| PublicIdentity {
            sign_key: k.sign_key(),
            noise_key: k.noise_key(),
            name: "computer".into(),
        };
        let absolute = |name: &str| std::env::temp_dir().join(name).display().to_string();
        let profile = CompanionProfile::for_stores(
            absolute("desktop"),
            absolute("daemon"),
            identity(&desktop),
            identity(&daemon),
            absolute("endpoint"),
        );
        let url = "ws://127.0.0.1:7777";
        let first = testing::computer(url, NOW, &approver, &host);
        let second = testing::enroll_other(&first, &approver, NOW);
        let before = RosterChain::from_chain(vec![first, second]).expect("chain");
        let intent = intent(&profile, 0, NOW + 600);
        let mut policy = CompanionPolicy::new(profile.clone()).expect("policy");
        policy.start(intent.clone(), NOW).expect("start");
        policy
            .possession(&daemon, &intent.operation, [42; 32], NOW)
            .expect("possession");
        let draft =
            enroll_proposal(before.head(), approver.sign_key(), &intent, NOW).expect("draft");
        let proposal = CompanionProposal {
            operation: intent.operation.clone(),
            predecessor: before.versions().iter().map(|r| r.token().into()).collect(),
            proposal: draft.clone(),
            transcript: ConsentTranscript::Pairing {
                final_noise_hash: b64::encode(&[42; 32]),
            },
        };
        let context = proposal.context().expect("context");
        policy.prepare(proposal, None, NOW).expect("prepare");
        let message = consent_message(&draft, intent.expires_at, &context).expect("consent");
        let desktop_proof = ConsentProof {
            key: desktop.sign_key(),
            expires_at: intent.expires_at,
            context,
            signature: Signature::from_bytes(desktop.sign(&message).expect("sign")),
        };
        let daemon_proof = policy
            .consent(&daemon, &intent.operation, &desktop_proof, NOW)
            .expect("consent");
        let mut draft = draft;
        *draft.membership.proofs_mut().expect("proofs") = vec![desktop_proof, daemon_proof];
        let enrolled = draft.sign(&approver).expect("signed");
        let and = |chain: &RosterChain, next| chain.extended(&[next]).expect("chain").0;
        let accepted = and(&before, enrolled);
        let removed = testing::remove(accepted.head(), &approver, NOW, &daemon.sign_key());
        let other = testing::enroll_other(before.head(), &approver, NOW);
        let foreign = {
            let first = testing::computer(url, NOW, &host, &approver);
            let second = testing::enroll_other(&first, &host, NOW);
            let third = testing::enroll_other(&second, &host, NOW);
            RosterChain::from_chain(vec![first, second, third]).expect("chain")
        };
        // The Daemon came back alone after its computer was removed: it is a member.
        let gone = and(&accepted, removed);
        let back = testing::enroll(
            gone.head(),
            &approver,
            NOW,
            &[("computer", Role::Daemon, &daemon)],
        );
        let evidence = vec![
            (and(&before, other), true),
            (and(&gone, back), false),
            (gone, true),
            (before, false),
            (accepted.clone(), false),
            (foreign, false),
        ];
        World {
            daemon,
            profile,
            consented: policy,
            accepted,
            evidence,
        }
    })
}

proptest! {
    /// Bug: a computer whose clock was half a minute behind the device that approved it refused
    /// the proposal as issued in the future, and pairing failed for its user. The two clocks may
    /// be five minutes apart, for as long as the code lives.
    #[test]
    fn a_proposal_is_taken_while_the_clocks_are_within_the_allowance(
        started in 1_000u64..1 << 40,
        passed in prop_oneof![0u64..600, Just(0)],
        ahead in prop_oneof![-400i64..=400, prop::sample::select(vec![-301i64, -300, 300, 301])],
    ) {
        let now = started + passed;
        let issued = now.saturating_add_signed(ahead);
        let taken = proposal_within_operation(issued, started + 600, now);
        if ahead.unsigned_abs() <= MAX_CLOCK_SKEW_SECS {
            prop_assert!(taken);
        }
        if ahead > MAX_CLOCK_SKEW_SECS as i64 {
            prop_assert!(!taken, "issued {ahead} s ahead");
        }
        // Before the operation could have begun on any clock within the allowance.
        if issued + MAX_CLOCK_SKEW_SECS < started {
            prop_assert!(!taken, "issued before the operation");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Bug: each Join that ended before it met anybody used up one of 64 places for ten minutes.
    /// Quick retries while the network was away filled them, and then every Join was refused.
    /// Only operations that released something are kept, and those never run twice.
    #[test]
    fn retries_that_met_nobody_never_use_up_the_places(
        tries in prop::collection::vec((prop::bool::weighted(0.1), 0u64..3), 65..140),
    ) {
        let world = world();
        let mut policy = CompanionPolicy::new(world.profile.clone()).unwrap();
        let mut now = NOW;
        let mut used: Vec<AdoptionIntent> = vec![];
        for (n, (meets, later)) in tries.into_iter().enumerate() {
            now += later;
            let next = intent(&world.profile, n as u32, now + 600);
            for old in used.iter().rev().take(3).filter(|old| old.expires_at > now) {
                prop_assert!(policy.start(old.clone(), now).is_err(), "it ran twice");
            }
            let started = policy.start(next.clone(), now);
            prop_assert!(started.is_ok(), "try {n}: {started:?}");
            if meets {
                policy.possession(&world.daemon, &next.operation, [7; 32], now).unwrap();
                used.push(next.clone());
            }
            policy.cancel(&next.operation).unwrap();
        }
    }

    /// Bug: a computer that had been refused for good kept its consented Join until the code ran
    /// out, and every new attempt to add it was refused until then. Signed evidence that the Join
    /// can never land frees it at once. Evidence that proves nothing does not: a chain that ended
    /// before the Join's place, another Ring's, or one where this computer is a member.
    #[test]
    fn a_consented_join_is_given_up_only_when_it_can_never_land(
        which in prop::option::of(0usize..6),
        now in prop_oneof![NOW..NOW + 600, NOW + 595..NOW + 605],
    ) {
        let world = world();
        let mut policy = world.consented.clone();
        let operation = intent(&world.profile, 0, NOW + 600).operation;
        let evidence = which.map(|at| &world.evidence[at]);
        let expired = now >= NOW + 600;
        let proven = evidence.is_some_and(|(_, proves)| *proves);
        prop_assert_eq!(policy.idle_or_expired(now), expired);
        let result = policy.abandon(&operation, now, evidence.map(|(chain, _)| chain));
        prop_assert_eq!(result.is_ok(), expired || proven, "evidence {:?}: {:?}", which, result);
        match result {
            Ok(()) => {
                prop_assert!(policy.idle());
                prop_assert!(policy.accept_chain(&operation, &world.accepted, None).is_err());
            }
            Err(why) => {
                prop_assert!(why.starts_with("not_expired:"), "{why}");
                prop_assert!(policy.accept_chain(&operation, &world.accepted, None).is_ok());
            }
        }
    }

    /// Bug: after "Leave this Ring" the last Join could still install itself: a chain that arrived
    /// late put the computer back into the Ring that its user had left. Nothing that was open or
    /// installed before the membership was set aside has authority after it.
    #[test]
    fn a_ring_that_was_left_never_installs_itself_again(
        came in 0u8..3,
        later in 0u64..900,
    ) {
        let world = world();
        let mut policy = world.consented.clone();
        let old = intent(&world.profile, 0, NOW + 600);
        if came > 0 {
            policy.accept_chain(&old.operation, &world.accepted, None).unwrap();
        }
        if came > 1 {
            policy.installed(&old.operation, &world.accepted).unwrap();
        }
        policy.reset();
        prop_assert!(policy.idle());
        prop_assert!(policy.accept_chain(&old.operation, &world.accepted, None).is_err());
        prop_assert!(policy.installed(&old.operation, &world.accepted).is_err());
        let now = NOW + later;
        prop_assert!(policy.start(old, now).is_err());
        prop_assert!(policy.start(intent(&world.profile, 1, now + 600), now).is_ok());
    }
}
