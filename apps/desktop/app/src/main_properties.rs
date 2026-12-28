//! Properties of texts from elsewhere that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: the lines of a title ran into each other: "Fix the ferry" and "Then test" became
    /// "Fix the ferryThen test".
    #[test]
    fn a_label_keeps_its_words_and_hides_nothing(
        words in prop::collection::vec("[a-zé]{1,6}", 1..12),
        gaps in prop::collection::vec(prop::sample::select(vec![" ", "\n", "\t"]), 12),
        odd in prop::sample::select(vec!["", "\u{202e}", "\u{1b}", "\u{2066}", "\u{7}"]),
    ) {
        let text: String = words.iter().zip(&gaps).map(|(word, gap)| format!("{odd}{word}{gap}")).collect();
        let shown = label(&text);
        prop_assert_eq!(shown.split(' ').collect::<Vec<_>>(), words);
    }
}
