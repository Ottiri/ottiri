//! Properties of the shared directory that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::fs::{metadata, set_permissions, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

proptest! {
    /// Bug: a `~/.ottiri` that others could write was made private and used, although someone may
    /// already have put something there. Such a one is refused as it is and named with what to do;
    /// any other becomes private to its user.
    #[test]
    fn a_shared_directory_others_can_write_is_refused_unchanged(mode in 0u32..0o1000) {
        // Without these its own user cannot open it.
        let mode = mode | 0o500;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("shared");
        std::fs::create_dir(&dir).unwrap();
        set_permissions(&dir, Permissions::from_mode(mode)).unwrap();
        let result = prepare_shared_dir(&dir);
        let now = metadata(&dir).unwrap().mode() & 0o777;
        if mode & 0o022 != 0 {
            let error = result.unwrap_err().to_string();
            prop_assert!(error.contains(&dir.display().to_string()) && error.contains("chmod go-w"), "{error}");
            prop_assert_eq!(now, mode);
        } else {
            prop_assert!(result.is_ok());
            prop_assert_eq!(now, 0o700);
        }
    }
}
