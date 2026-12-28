//! Properties of an approver's errors that fixed bugs left behind.

use super::*;
use crate::ring::pairing::adoption::PublicIdentity;
use crate::ring::relay::wire::ErrorCode;
use crate::ring::{testing, RingError, Role, RosterError};
use proptest::prelude::*;
use std::sync::OnceLock;

/// A stored approval of a computer whose Daemon was in the Ring alone, and the Ring's chain
/// before it, with the Daemon removed, and with the computer.
fn approval() -> &'static (ApprovalOp, [RosterChain; 3]) {
    static APPROVAL: OnceLock<(ApprovalOp, [RosterChain; 3])> = OnceLock::new();
    APPROVAL.get_or_init(|| {
        let new = || DeviceKeys::generate().expect("randomness");
        let (desk, daemon, new_desk, host) = (new(), new(), new(), new());
        let first = testing::computer("ws://127.0.0.1:9", 1_000, &desk, &daemon);
        let second = testing::enroll(&first, &desk, 1_001, &[("host", Role::Daemon, &host)]);
        let alone = second.roster().membership.unit_for(&host.sign_key());
        let alone = alone.expect("enrolled").id.clone();
        let before = RosterChain::from_chain(vec![first, second]).expect("chain");
        let removal = removal_candidate(&before, &desk, &alone, 1_002);
        let removal = removal.expect("signed").expect("enrolled");
        let removed = before.extended(&[removal.candidate().expect("version")]);
        let removed = removed.expect("chain").0;
        let computer: testing::Device<'_> = &[
            ("computer", Role::Desktop, &new_desk),
            ("computer", Role::Daemon, &host),
        ];
        let joined = testing::enroll(removed.head(), &desk, 1_003, computer);
        let unit = joined.roster().membership.unit_for(&host.sign_key());
        let identity = |k: &DeviceKeys| PublicIdentity {
            sign_key: k.sign_key(),
            noise_key: k.noise_key(),
            name: "computer".into(),
        };
        let op = ApprovalOp {
            operation: unit.expect("enrolled").id.clone(),
            ring_id: before.ring_id().clone(),
            target: JoinTarget::Computer {
                desktop: identity(&new_desk),
                daemon: identity(&host),
            },
            expires_at: 1_600,
            predecessor_version: 2,
            predecessor_hash: before.head().hash(),
            replaced: Some(removal),
        };
        let done = removed.extended(&[joined]).expect("chain").0;
        (op, [before, removed, done])
    })
}

fn refusal() -> impl Strategy<Value = RingError> {
    let code = prop_oneof![
        3 => Just(ErrorCode::RosterInvalid),
        1 => Just(ErrorCode::RosterConflict),
        1 => Just(ErrorCode::NotMember),
        1 => Just(ErrorCode::Quota),
    ];
    let detail = prop::option::weighted(
        0.8,
        prop_oneof![
            Just("bounds".to_string()),
            Just("authority".into()),
            "[a-z ]{0,8}"
        ],
    );
    prop_oneof![
        6 => (code, detail).prop_map(|(code, detail)| RingError::Relay { code, detail }),
        1 => Just(RingError::Timeout),
        1 => Just(RingError::Roster(RosterError::Stale)),
    ]
}

proptest! {
    /// Bug: a code that had just expired by this device's clock and the Relay's was refused by the
    /// Relay, and both people saw an unknown failure instead of "the code expired". The first
    /// repair then called every refusal after the expiry an expiry, a missing right included.
    #[test]
    fn only_the_relays_own_expiry_answer_is_an_expired_code(
        error in refusal(),
        expires in 1_000u64..1 << 40,
        past in prop_oneof![-300i64..=300, -1i64..=1],
    ) {
        let bounds = matches!(
            &error,
            RingError::Relay { code: ErrorCode::RosterInvalid, detail: Some(d) } if d == "bounds"
        );
        let text = error.to_string();
        let shown = proposal_refusal(error, expires, expires.saturating_add_signed(past));
        if bounds && past >= 0 {
            prop_assert_eq!(&shown, &PairError::Expired);
            prop_assert!(matches!(pair_error(shown, false), ApproveError::Expired));
        } else {
            prop_assert_eq!(shown, PairError::Relay(text));
        }
    }

    /// Bug: when an approval was cut off, the app said that nothing had happened although the code
    /// still ran and the new device could still come in. It is undecided until the code has ended,
    /// done as soon as the history has the device, and after that it says whether the machine is
    /// out of the Ring for now.
    #[test]
    fn a_cut_off_approval_is_undecided_until_its_code_ends(
        now in 1_000u64..2_200,
        at in 0usize..3,
    ) {
        let (op, chains) = approval();
        let said = approval_in(chains[at].clone(), op, now);
        match (at, now < op.expires_at) {
            (2, _) => prop_assert!(matches!(said, Resume::Done(_))),
            (_, true) => prop_assert_eq!(said, Resume::Retry),
            (_, false) => {
                prop_assert_eq!(said, Resume::NotDone { standalone_removed: at == 1 });
            }
        }
    }
}
