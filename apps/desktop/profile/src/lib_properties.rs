//! Properties of a private profile that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

proptest! {
    // Each case writes real files.
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: a later try to pair over another Relay hid the Relay that the profile was paired
    /// through, and then the way back to an earlier build was closed.
    #[test]
    fn every_relay_of_a_pairing_stays_named(relays in prop::collection::vec("wss?://[a-d]\\.example(:[1-9])?", 1..7)) {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Root(std::env::temp_dir().join(format!("op-{}-{nonce}", std::process::id())));
        let profile = prepare(&root.0).unwrap();
        prop_assert!(!enrollment_permitted(profile.paths()).unwrap());
        let mut named: Vec<String> = Vec::new();
        for relay in relays {
            permit_enrollment(profile.paths(), &relay).unwrap();
            if !named.contains(&relay) {
                named.push(relay);
            }
            prop_assert_eq!(&enrollment_relays(profile.paths()).unwrap(), &named);
        }
    }
}
