//! Properties of Artifacts that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: a title kept marks that nobody sees, some of which turn the text around, so it could
    /// read as something else than it was. A title has only what can be seen, on one line.
    #[test]
    fn a_title_has_nothing_hidden(
        parts in proptest::collection::vec(prop_oneof![
            "[a-zäא ]{1,6}",
            prop::sample::select(vec!["\u{202e}", "\u{2066}", "\u{200b}", "\u{200f}", "\u{61c}", "\u{feff}", "\n", "\u{1b}", "\u{2028}"])
                .prop_map(String::from)], 0..10),
    ) {
        let text = parts.concat();
        let seen = |c: &char| c.is_ascii_lowercase() || matches!(c, 'ä' | 'א');
        let want: String = text.chars().filter(seen).collect();
        match title(&text) {
            Ok(title) => {
                prop_assert!(title.chars().all(|c| c == ' ' || seen(&c)), "{title:?}");
                prop_assert_eq!(title.replace(' ', ""), want);
            }
            Err(_) => prop_assert!(want.is_empty(), "{text:?}"),
        }
    }
}
