//! Properties of access codes that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: an access code that somebody typed with a zero for the O in its first letters was no
    /// code, though the same mistake was fine in the rest of it and on the server. A code reads
    /// the same however its letters are mistaken, its case mixed and its groups spaced.
    #[test]
    fn a_code_reads_the_same_however_it_is_typed(
        letters in prop::collection::vec(0usize..32, LETTERS),
        typed in prop::collection::vec((any::<bool>(), 0usize..3, prop::sample::select(vec!["", "", "", "-", " ", "\n"])), 40),
    ) {
        let code = AccessCode(letters.iter().map(|at| char::from(ALPHABET[*at])).collect());
        let mut text = String::new();
        for (c, (lower, slip, gap)) in code.canonical().chars().zip(typed.iter().cycle()) {
            let c = match (c, slip) {
                ('1', 1) => 'I',
                ('1', 2) => 'L',
                ('0', 1) => 'O',
                ('O', 1) => '0',
                (c, _) => c,
            };
            text.push(if *lower { c.to_ascii_lowercase() } else { c });
            text.push_str(gap);
        }
        prop_assert_eq!(AccessCode::parse(&text), Some(code.clone()), "{}", text);
        prop_assert_eq!(AccessCode::parse(&code.shown()), Some(code));
    }
}
