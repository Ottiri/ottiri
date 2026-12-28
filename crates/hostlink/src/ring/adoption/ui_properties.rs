//! Properties of where this computer stands in a Ring, which fixed bugs left behind.

use super::*;
use crate::ring::store::adoption_profile_tests::genesis_journal;
use crate::ring::store::{AdoptionPhase, OutgoingAdoption, PendingJoin, RemovedNotice};
use proptest::prelude::*;

fn bare() -> ProfileState {
    ProfileState {
        keys: Arc::new(DeviceKeys::generate().unwrap()),
        membership: None,
        journal: None,
        companion: None,
        pending_join: None,
        outgoing: None,
        removed: None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Bug: while the app was busy with anything about the Ring, an earlier join that had been
    /// cut off was not shown as unfinished, and a new one could be started over it. Only the
    /// step that is being done right now is not unfinished.
    #[test]
    fn work_that_was_cut_off_shows_whatever_is_being_done_now(
        pending in any::<bool>(),
        journal in prop::option::of(prop::sample::select(vec![
            (AdoptionPhase::Prepared, true), (AdoptionPhase::ConsentMayHaveLeft, true),
            (AdoptionPhase::PublicationUncertain, true), (AdoptionPhase::Accepted, true),
            (AdoptionPhase::Installed, false), (AdoptionPhase::Cancelled, false),
        ])),
        outgoing in prop::option::of(prop::sample::select(vec![
            (OutgoingPhase::Prepared, true), (OutgoingPhase::PublicationUncertain, true),
            (OutgoingPhase::Published, false), (OutgoingPhase::Cancelled, false),
        ])),
        now in prop::option::of(0usize..3), removed in any::<bool>(),
        profile in prop::bool::weighted(0.9),
    ) {
        let ops = ["join", "journal", "outgoing"];
        let mut stored = bare();
        let base = genesis_journal(&stored.keys);
        let intent = |op: &str| {
            let mut intent = base.intent.clone();
            intent.operation = op.into();
            intent
        };
        let mut open = Vec::new();
        if pending {
            stored.pending_join = Some(PendingJoin { intent: intent(ops[0]), relay_url: "ws://r".into() });
            open.push(0);
        }
        if let Some((phase, unfinished)) = journal {
            let mut j = base.clone();
            (j.intent, j.phase) = (intent(ops[1]), phase);
            stored.journal = Some(j);
            open.extend(unfinished.then_some(1));
        }
        if let Some((phase, unfinished)) = outgoing {
            stored.outgoing = Some(OutgoingAdoption {
                intent: intent(ops[2]),
                predecessor: vec![],
                proposal: base.proposal.clone(),
                final_noise_hash: String::new(),
                phase,
                signed_candidate: None,
                accepted: vec![],
            });
            open.extend(unfinished.then_some(2));
        }
        stored.removed = removed.then(|| RemovedNotice {
            ring_id: RingId::derive(&stored.keys.sign_key()), version: 3, at: 1,
        });
        let state = membership_of(profile.then_some(&stored), |op| now.is_some_and(|n| ops[n] == op));
        let expected = if !profile {
            MembershipState::None
        } else if open.iter().any(|o| Some(*o) != now) {
            MembershipState::Finishing
        } else if removed {
            MembershipState::Removed
        } else {
            MembershipState::None
        };
        prop_assert_eq!(state, expected);
    }
}
