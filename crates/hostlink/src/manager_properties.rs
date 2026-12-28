//! Properties of removal leases, presence and saved routes that fixed bugs left behind.

use super::*;
use ottiri_protocol::ring::{DeviceKeys, SignKey};
use proptest::prelude::*;

fn key(seed: u8) -> SignKey {
    DeviceKeys::from_seeds(&[seed; 32], &[seed.wrapping_add(100); 32]).sign_key()
}

proptest! {
    /// Bug: a device was removed after the agent that asked for it had been told that the time
    /// was over: the time was counted from the Daemon's answer instead of from the question.
    #[test]
    fn a_lease_counts_from_the_question_and_never_outlives_the_request(
        ms in prop_oneof![0u64..100_000, any::<u64>()], left in 0u64..100_000, junk in any::<bool>()
    ) {
        // The question was asked a while ago.
        let asked = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        let deadline = asked + Duration::from_millis(left);
        let end = lease_end(asked, &serde_json::json!({"leaseMs": ms}), deadline).unwrap();
        prop_assert_eq!(end, asked + Duration::from_millis(ms.min(left)));
        // An answer without a lease gives none.
        let other = if junk { serde_json::json!({"leaseMs": "5"}) } else { serde_json::json!({}) };
        prop_assert!(lease_end(asked, &other, deadline).is_err());
    }

    /// Bug: a computer that was asleep was tried again and again at once, without a pause,
    /// whenever any other computer came or went. Only its own coming online counts, once.
    #[test]
    fn only_a_computers_own_return_ends_its_pause(
        reports in prop::collection::vec(prop::collection::hash_set(0u8..5, 0..5), 1..12)
    ) {
        let mut was = HashSet::new();
        let mut before = HashSet::new();
        for report in reports {
            let came = came_online(&mut was, report.iter().map(|n| key(*n)).collect());
            for n in 0u8..5 {
                let back = report.contains(&n) && !before.contains(&n);
                prop_assert_eq!(came.contains(&key(n)), back, "{} in {:?} after {:?}", n, report, before);
            }
            before = report;
        }
    }
}
