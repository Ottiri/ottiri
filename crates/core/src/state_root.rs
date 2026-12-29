//! The directory above everything Ottiri keeps private on a computer.

use ottiri_platform::files;
use std::io::{self, Error, ErrorKind};
use std::path::Path;

/// `~/.ottiri` is the shared root above every private Store, IPC and install directory.
/// Makes it for this user only (its parent must exist), or accepts an existing one that is
/// ours, a real directory and not writable by others; that others can read it is ended.
///
/// One that others can change is refused unchanged: they may already have used that rename
/// authority, so making it private now would launder an ancestry that must not be trusted.
pub fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
    let refused = |why: String| Err(Error::new(ErrorKind::PermissionDenied, why));
    match files::create_private_dir(dir) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let named = |e: Error| Error::new(e.kind(), format!("{}: {e}", dir.display()));
    if !dir.symlink_metadata().map_err(named)?.is_dir() {
        return Err(Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let access = files::access(dir).map_err(named)?;
    if !access.ours {
        return refused(format!("{} belongs to another user", dir.display()));
    }
    if !access.guarded {
        let fix = if cfg!(windows) { "" } else { " (chmod go-w)" };
        return refused(format!(
            "{} is writable by other users; Ottiri will not use it. Take that right from them{fix} \
             if only you could have changed it, or move it aside",
            dir.display()
        ));
    }
    // Also one that its own user cannot enter.
    files::make_private(dir)
}

#[cfg(all(test, unix))]
#[path = "state_root_properties.rs"]
mod properties;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn created_private_tightened_and_a_writable_one_refused_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(crate::STATE_FOLDER);
        let set =
            |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        prepare_shared_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        set(0o755);
        prepare_shared_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700, "read-only exposure tightened");
        for loose in [0o775, 0o777, 0o722] {
            set(loose);
            let e = prepare_shared_dir(&dir).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::PermissionDenied);
            assert!(e.to_string().contains("writable by other users"), "{e}");
            assert_eq!(mode(&dir), loose, "refused unchanged");
        }
    }

    #[test]
    fn a_link_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = t.path().join(crate::STATE_FOLDER);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(prepare_shared_dir(&link).is_err());
    }
}
