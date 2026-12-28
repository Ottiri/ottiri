//! Properties of the feed of new builds that fixed bugs left behind.

use super::*;
use ottiri_release::test_sign::keygen;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Bug: a build knew one key and an update had one signature, so another key meant a new
    /// installation everywhere. One of its keys is enough, wherever its signature is. Without
    /// one, or for another text, nothing is.
    #[test]
    fn an_update_needs_one_known_key(
        knows in prop::collection::vec(0usize..4, 1..3),
        signs in prop::collection::vec(0usize..4, 1..4),
        changed in prop::bool::weighted(0.2),
        old in any::<bool>(),
    ) {
        let keys: Vec<_> = (0..4).map(|_| keygen()).collect();
        let text = "a description";
        let mut signatures: Vec<_> = signs.iter().map(|n| keys[*n].sign(text.as_bytes(), "x")).collect();
        let signature = signatures[0].clone();
        if old {
            // As it was written before there could be several.
            signatures.clear();
        }
        let read = if old { &signs[..1] } else { &signs[..] };
        let signed = Signed {
            release: if changed { "another one".into() } else { text.into() },
            signature,
            signatures,
        };
        let known: Vec<_> = knows.iter().map(|n| keys[*n].public_b64()).collect();
        let good = !changed && knows.iter().any(|n| read.contains(n));
        prop_assert_eq!(signed.check(&known.join(" ")).is_ok(), good);
        prop_assert!(signed.check(" ").is_err());
    }
}
