//! When silence says that the line is dead, and when only that it is full.
use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: a refresh during the upload of a photo ended the healthy connection, because the
    /// answer waited behind the photo. On a line as slow as [`Traffic::SLOW`], or faster, what is
    /// still on its way never looks like silence.
    #[test]
    fn what_a_slow_line_still_carries_counts(
        sent in prop::collection::vec((0..5_000u64, 0..4_000_000usize), 1..20),
        faster in 1..20usize,
        later in 0..200_000u64,
    ) {
        let start = Instant::now();
        let mut traffic = Traffic::new(start);
        // The line itself: what of it is left, exactly.
        let (mut line, mut at) = (0u128, 0u64);
        let speed = (Traffic::SLOW * faster) as u128;
        for (pause, bytes) in sent {
            at += pause;
            line = line.saturating_sub(pause as u128 * speed / 1000) + bytes as u128;
            traffic.add(bytes, start + Duration::from_millis(at));
        }
        line = line.saturating_sub(later as u128 * speed / 1000);
        let end = start + Duration::from_millis(at + later);
        if line > (Traffic::MUCH + 64) as u128 {
            prop_assert!(traffic.busy(end));
        }
        // And it ends: a dead line is found again.
        prop_assert!(!traffic.busy(end + Duration::from_secs(3600)));
    }

    /// Pings and short messages never hide a dead line.
    #[test]
    fn small_talk_is_not_busy(sizes in prop::collection::vec(0..1500usize, 0..200)) {
        let start = Instant::now();
        let mut traffic = Traffic::new(start);
        for (n, bytes) in sizes.into_iter().enumerate() {
            let now = start + Duration::from_millis(n as u64 * 100);
            traffic.add(bytes, now);
            prop_assert!(!traffic.busy(now));
        }
    }
}
