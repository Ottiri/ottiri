//! Properties of Ring membership that fixed bugs left behind.

use super::*;
use crate::ring::{testing, DeviceKeys, MAX_CLOCK_SKEW_SECS};
use proptest::prelude::*;
use std::sync::OnceLock;

/// Two Desktops' keys and two Daemons' keys.
fn keys() -> &'static [DeviceKeys; 4] {
    static KEYS: OnceLock<[DeviceKeys; 4]> = OnceLock::new();
    KEYS.get_or_init(|| [0; 4].map(|_| DeviceKeys::generate().expect("randomness")))
}

proptest! {
    /// Bug: the approver's clock ran half a minute behind the joining machine's, so the consent
    /// expired "more than ten minutes" after the proposal and every device refused the new
    /// member. The same happened the other way round near the end of a code. The two clocks may be
    /// five minutes apart for as long as the code lives.
    #[test]
    fn a_consent_counts_while_the_clocks_are_within_the_allowance(
        started in 1_000u64..1 << 40,
        passed in prop_oneof![0u64..=600, Just(0), Just(600)],
        ahead in prop_oneof![-1_000i64..=1_000, prop::sample::select(vec![-301i64, -300, 300, 301])],
    ) {
        let issued = (started + passed).saturating_add_signed(ahead);
        let expires = started + 600;
        let counts = consent_window(issued, expires);
        if ahead.unsigned_abs() <= MAX_CLOCK_SKEW_SECS {
            prop_assert!(counts);
        }
        if issued > expires + MAX_CLOCK_SKEW_SECS || issued + MAX_CLOCK_SKEW_SECS < started {
            prop_assert!(!counts, "issued {ahead} s off");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Bug: a device whose clock was behind the one that made the newest version could not remove
    /// anything: its version read as a clock that went back. Whatever the clocks say, each
    /// removal is a valid next version and never earlier than the one before it.
    #[test]
    fn a_device_is_removed_whatever_its_removers_clock_says(
        clocks in prop::collection::vec(0u64..20_000, 1..4),
    ) {
        let [desktop, daemon, two, daemon_two] = keys();
        let mut head = testing::genesis("ws://127.0.0.1:9", 10_000, &[
            &[("one", Role::Desktop, desktop), ("one", Role::Daemon, daemon)],
            &[("two", Role::Desktop, two), ("two", Role::Daemon, daemon_two)],
        ]);
        for now in clocks {
            let at = head.roster().issued_at;
            // There is always something left to remove.
            head = testing::enroll_other(&head, desktop, at);
            let id = head.roster().membership.enrollments.last().expect("unit").id.clone();
            let next = remove_unit(&head, two, now, &id);
            prop_assert!(next.is_ok(), "at {now} after {at}: {:?}", next.err());
            let next = next.unwrap();
            prop_assert!(next.roster().issued_at >= head.roster().issued_at);
            prop_assert!(next.roster().issued_at >= now);
            head = next;
        }
    }
}
