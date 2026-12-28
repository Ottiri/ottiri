//! Properties of a pairing's clocks and refusals that fixed bugs left behind.

use super::*;
use crate::ring::MAX_CLOCK_SKEW_SECS;
use proptest::prelude::*;

proptest! {
    /// Bug: a code from a machine whose clock was a little ahead was refused at once, because it
    /// "ran for more than ten minutes"; one from a machine a little behind was refused near its
    /// end, while it still ran there. The two clocks may be five minutes apart either way, the wait
    /// lasts for as long as the code can still run, and never longer than this device allows.
    #[test]
    fn a_code_runs_until_no_clock_within_the_allowance_lets_it(
        started in 1_000u64..1 << 40,
        passed in 0u64..1_200,
        behind in -900i64..=900,
        cap in 0u64..1_200,
    ) {
        let expires = started + 600;
        let here = (started + passed).saturating_add_signed(-behind);
        let mono = Instant::now();
        let until = mono + Duration::from_secs(cap);
        let deadline = offer_deadline_at(expires, Duration::from_secs(here), until, mono);
        if passed < 600 && behind.unsigned_abs() <= MAX_CLOCK_SKEW_SECS {
            let Ok(deadline) = deadline else {
                return Err(TestCaseError::fail("a running code is expired"));
            };
            // It is never given up while the joining machine still waits.
            prop_assert!(deadline >= until.min(mono + Duration::from_secs(600 - passed)));
        }
        if let Ok(deadline) = deadline {
            prop_assert!(deadline <= until);
            prop_assert!(deadline <= mono + Duration::from_secs(600 + 2 * MAX_CLOCK_SKEW_SECS));
        }
        if here >= expires + MAX_CLOCK_SKEW_SECS || here + 600 + MAX_CLOCK_SKEW_SECS < expires {
            prop_assert!(matches!(deadline, Err(PairError::Expired)));
        }
    }
}
