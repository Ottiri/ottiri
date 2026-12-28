//! Properties of the Ring's files that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: a message about the Ring's files, which a person may pass on, contained the whole
    /// path and with it the name of the account.
    #[test]
    fn a_file_error_never_shows_the_path(
        account in "[a-z]{8,12}-account", step in "(open|lock|write) ring\\.(json|lock)", errno in 1i32..100
    ) {
        let path = PathBuf::from(format!("/home/{account}/.local/share/ring/ring.json"));
        let said = step_error(&path, &step, &io::Error::from_raw_os_error(errno));
        prop_assert!(!said.contains(&account) && !said.contains("/home"), "{}", said);
        prop_assert!(said.contains(&step), "{}", said);
    }
}
