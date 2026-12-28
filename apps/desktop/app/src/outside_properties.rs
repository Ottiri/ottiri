//! Properties of links and of waking up that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: a program in a loop filled the browser with pages.
    #[test]
    fn programs_open_a_few_pages_only(waits in prop::collection::vec((0u64..12).prop_map(|half| half * 500), 1..60)) {
        let mut limiter = Limiter::default();
        let mut now = Instant::now();
        let mut opened: Vec<Instant> = Vec::new();
        for wait in waits {
            now += Duration::from_millis(wait);
            let recent = opened.iter().filter(|at| now - **at < Duration::from_secs(10)).count();
            let admitted = limiter.admit(now);
            prop_assert_eq!(admitted, recent < 5);
            if admitted {
                opened.push(now);
            }
        }
    }

    /// Bug: after a sleep the window waited for its next try, up to minutes, before it connected
    /// to a lost Host again.
    #[test]
    fn a_sleep_is_noticed_and_a_busy_minute_is_not(awake in 0u64..600, asleep in 0u64..100_000, back in any::<bool>()) {
        let at = |clock, wall| Surroundings { clock, wall, way: String::new() };
        let (clock, wall) = (Instant::now(), SystemTime::now());
        let passed = Duration::from_secs(awake + asleep);
        let later = if back { wall - passed } else { wall + passed };
        let now = at(clock + Duration::from_secs(awake), later);
        prop_assert_eq!(now.after_sleep(&at(clock, wall)), !back && asleep > 10);
    }
}
