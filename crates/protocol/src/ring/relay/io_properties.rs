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

/// The loop looks this often while someone watches.
const LOOK: Duration = Duration::from_millis(250);

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// While someone watches, a Relay that stops answering is noticed within seconds, whatever
    /// came or went before, and one that answers never is, on a slow line and after a sleep too.
    #[test]
    fn a_silent_relay_is_noticed_and_a_slow_one_is_not(
        moves in prop::collection::vec((0..40u32, 0..3_000_000usize, any::<bool>()), 0..6),
        faster in 1..2000usize,
        sleep in prop::option::of((0..200u32, 3..10_000u64)),
    ) {
        let mut now = Instant::now();
        let (mut watch, mut heard, mut free) = (Watch::default(), now, [now; 2]);
        let mut pongs = std::collections::VecDeque::new();
        let speed = (Traffic::SLOW * faster) as u64;
        let mut moves = moves.into_iter();
        let (mut next, mut n) = (moves.next(), 0u32);
        let mut quiet = 0;
        // Until all of it is through, and then for a while.
        while quiet < 40 {
            now += LOOK;
            n += 1;
            if let Some((_, still)) = sleep.filter(|(at, _)| *at == n) {
                now += Duration::from_secs(still);
            }
            if let Some((wait, bytes, ours)) = next {
                next = Some((wait.saturating_sub(1), bytes, ours));
                if wait == 0 {
                    // What we get is counted as it comes; both ways are slow.
                    let way = &mut free[usize::from(ours)];
                    *way = (*way).max(now) + Duration::from_millis(bytes as u64 * 1000 / speed);
                    watch.moved(bytes, ours, now);
                    next = moves.next();
                }
            }
            if free[0] > now {
                heard = now;
            }
            while pongs.front().is_some_and(|at| *at <= now) {
                pongs.pop_front();
                heard = now;
                watch.ponged(now);
            }
            watch.until = Some(now + WATCH);
            if watch.look(now, heard) {
                watch.pinged();
                pongs.push_back(free[1].max(now).max(free[0]) + Duration::from_millis(300));
            }
            let owed = watch.unanswered(now).unwrap_or_default();
            prop_assert!(owed < Duration::from_millis(1100), "{:?}", owed);
            let idle = next.is_none() && free.iter().all(|at| *at < now);
            quiet = if idle { quiet + 1 } else { 0 };
        }
        // Now it is dead. A burst that came just before hides nothing.
        watch.moved(3_000_000, false, now);
        let from = now;
        while watch.unanswered(now).unwrap_or_default() < Duration::from_secs(2) {
            now += LOOK;
            watch.until = Some(now + WATCH);
            watch.look(now, heard);
            prop_assert!(now - from < Duration::from_secs(4));
        }
    }
}
