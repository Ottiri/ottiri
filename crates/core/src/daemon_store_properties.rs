//! Properties of the Host's Ring store that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

proptest! {
    /// Bug: a refusal did not say which directory was wrong, so its owner could not put it right.
    /// What is above the store may be read but not written
    /// by others, the store itself is private, and a refusal names the directory.
    #[test]
    fn a_store_is_refused_below_what_others_can_change(
        modes in proptest::array::uniform4(prop_oneof![
            Just(0o700u32), Just(0o755), (0u32..0o100).prop_map(|m| 0o700 | m)]),
        depth in 1usize..5,
    ) {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap().join("home");
        let mut dirs = vec![home];
        for name in [crate::STATE_FOLDER, "daemon", "ring"] {
            dirs.push(dirs.last().unwrap().join(name));
        }
        for (dir, mode) in dirs.iter().zip(modes).take(depth) {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, Permissions::from_mode(mode)).unwrap();
        }
        let bad = (0..depth).find(|n| modes[*n] & if *n < 2 { 0o022 } else { 0o077 } != 0);
        let result = validate_daemon_store(&dirs[3]);
        match bad {
            None => prop_assert!(result.is_ok(), "{result:?}"),
            Some(n) => {
                let error = result.unwrap_err().to_string();
                prop_assert!(error.contains(&format!("{} (mode", dirs[n].display())), "{error}");
            }
        }
    }
}
