//! Properties of the access to a Relay that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

const HOUR: u64 = 60 * 60;

proptest! {
    /// Bug: the last hours of somebody's access were lost: the pass that ran to its very end was
    /// less than a day longer than the one before, and was not kept.
    #[test]
    fn a_pass_covers_the_whole_grant(start in 0u64..DAY, length in HOUR..20 * DAY, every in HOUR..DAY / 2) {
        let begin = 1000 * DAY + start;
        let end = begin + length;
        let given = |now: u64| end.min(now + 7 * DAY);
        let (mut pass, mut stored) = (given(begin), 1);
        let mut now = begin;
        while now < end {
            let new = given(now);
            if worth(pass, new, now) {
                (pass, stored) = (new, stored + 1);
            }
            prop_assert!(pass >= end.min(now + DAY), "{} hours missing", (end - pass) / HOUR);
            now += every;
        }
        // Each one is written on the Relay, so not one at every look.
        prop_assert!(stored <= length / DAY + 4, "{stored}");
    }

    /// Bug: a refusal of the access server was shown in the server's own words, which said
    /// nothing about what to do. An unknown one is still shown, without what could hide in it.
    #[test]
    fn a_refusal_says_what_to_do(
        code in prop::sample::select(vec!["owner_changed", "roster_conflict", "rate_limited", "no_access"]),
        odd in "[a-z]{3,8}_x",
        text in "[a-z ]{1,9}[\u{202e}\n]?[a-z]{1,9}",
    ) {
        let refusal = |code: &str| Refusal { code: code.into(), text: text.clone() };
        prop_assert!(!refused(refusal(code)).contains("refused:"));
        let other = refused(refusal(&odd));
        let hides = other.contains(['\u{202e}', '\n']);
        prop_assert!(other.contains("refused:") && !hides, "{other}");
    }
}
