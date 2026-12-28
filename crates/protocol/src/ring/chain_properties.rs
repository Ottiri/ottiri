//! Properties of a Ring's history that fixed bugs left behind.

use super::*;
use crate::ring::{testing, DeviceKeys};
use proptest::prelude::*;
use std::sync::OnceLock;

/// The Desktops and Daemons of three computers.
fn computers() -> &'static [[DeviceKeys; 2]; 3] {
    static KEYS: OnceLock<[[DeviceKeys; 2]; 3]> = OnceLock::new();
    KEYS.get_or_init(|| [0; 3].map(|_| [0; 2].map(|_| DeviceKeys::generate().expect("randomness"))))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: a device that had been away refused the Ring's history when a computer that had added
    /// or removed something in it was itself removed later. It stayed on its old version for good.
    /// Each version is judged by the one before it, so a history is taken from any point, in any
    /// pieces, also when a piece repeats what is known.
    #[test]
    fn a_device_catches_up_from_any_point_and_in_any_pieces(
        changes in prop::collection::vec((0usize..3, prop::option::of(0usize..3)), 1..7),
        known in 1usize..6,
        pieces in prop::collection::vec((0usize..3, 1usize..4), 1..8),
    ) {
        let all = computers();
        let devices = all.each_ref().map(|[desk, daemon]| {
            [("desk", Role::Desktop, desk), ("desk", Role::Daemon, daemon)]
        });
        let first = testing::genesis("ws://127.0.0.1:9", 1_000, &devices.each_ref().map(|d| &d[..]));
        let mut history = vec![first];
        for (who, whom) in changes {
            let head = history.last().unwrap();
            let there = |n: usize| head.member(&all[n][0].sign_key()).is_some();
            if !there(who) {
                continue;
            }
            let at = 1_000 + history.len() as u64;
            // Every change is by a computer that is in the Ring at that time.
            history.push(match whom {
                Some(whom) if there(whom) && whom != who => {
                    testing::remove(head, &all[who][0], at, &all[whom][0].sign_key())
                }
                _ => testing::enroll_other(head, &all[who][0], at),
            });
        }
        let mut device = RosterChain::from_chain(history[..known.min(history.len())].to_vec());
        prop_assert!(device.is_ok());
        let device = device.as_mut().unwrap();
        for (again, more) in pieces.into_iter().chain([(0, history.len())]) {
            let have = device.versions().len();
            let piece = &history[have.saturating_sub(again)..(have + more).min(history.len())];
            let next = device.extended(piece);
            prop_assert!(next.is_ok(), "{:?}", next.err());
            *device = next.unwrap().0;
        }
        prop_assert!(device.versions() == &history[..]);
    }
}
