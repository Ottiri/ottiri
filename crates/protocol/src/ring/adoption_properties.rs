//! Properties of what an approver proposes that fixed bugs left behind.

use super::*;
use crate::ring::membership::verify_enroll_proposal;
use crate::ring::{testing, DeviceKeys, SignedRoster};
use proptest::prelude::*;
use std::sync::OnceLock;

const HEAD_AT: u64 = 10_000;

fn ring() -> &'static (DeviceKeys, DeviceKeys, SignedRoster) {
    static RING: OnceLock<(DeviceKeys, DeviceKeys, SignedRoster)> = OnceLock::new();
    RING.get_or_init(|| {
        let new = || DeviceKeys::generate().expect("randomness");
        let (desktop, daemon, phone) = (new(), new(), new());
        let head = testing::computer("ws://127.0.0.1:9", HEAD_AT, &desktop, &daemon);
        (desktop, phone, head)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: an approver whose clock was behind the device that made the newest version proposed a
    /// version that was older than it. Every device refused that as a clock that went back, and
    /// nobody could be added until the clock caught up.
    #[test]
    fn a_proposal_never_comes_before_the_newest_version(
        at in prop_oneof![0..HEAD_AT * 2, HEAD_AT - 40..HEAD_AT + 40],
    ) {
        let (desktop, phone, head) = ring();
        let intent = AdoptionIntent {
            operation: b64::encode(&[7; 32]),
            expires_at: HEAD_AT + 600,
            target: JoinTarget::Mobile {
                phone: PublicIdentity {
                    sign_key: phone.sign_key(),
                    noise_key: phone.noise_key(),
                    name: "phone".into(),
                },
            },
        };
        let proposal = enroll_proposal(head, desktop.sign_key(), &intent, at);
        prop_assert!(proposal.is_ok(), "at {at}: {:?}", proposal.err());
        let proposal = proposal.unwrap();
        prop_assert_eq!(proposal.issued_at, at.max(HEAD_AT));
        prop_assert!(verify_enroll_proposal(head, &proposal).is_ok());
        prop_assert!(intent.target.matches_proposal(&proposal).is_ok());
    }
}
