//! The Startup Parameters that are offered again.

use super::*;
use proptest::prelude::*;

proptest! {
    // Bug: a parameter was offered once more with every list that showed it, or forgotten.
    #[test]
    fn each_entry_is_offered_once_in_the_order_seen(lists in prop::collection::vec(prop::collection::vec(("claude|codex", "--[a-d]"), 0..6), 0..6)) {
        let mut o = Offered::new();
        let mut want: Vec<(String, String)> = vec![];
        for l in lists {
            let new: Vec<_> = l.iter().filter(|x| !want.contains(x)).cloned().collect();
            prop_assert_eq!(has_new(&o, &l), !new.is_empty());
            prop_assert_eq!(merge(&mut o, l), !new.is_empty());
            for n in new { if !want.contains(&n) { want.push(n); } }
            for v in views(&o) {
                let mine: Vec<_> = want.iter().filter(|w| w.0 == v.agent).map(|w| w.1.clone()).collect();
                prop_assert_eq!(v.entries, mine);
            }
            prop_assert_eq!(views(&o).iter().map(|v| v.entries.len()).sum::<usize>(), want.len());
        }
    }
}
