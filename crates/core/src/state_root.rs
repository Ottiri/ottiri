//! The directory above everything Ottiri keeps private on a computer.

use std::io::{self, Error, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

/// `~/.ottiri` is the shared root above every private Store, IPC and install directory.
/// An existing one that is writable by group or others is refused unchanged: other
/// users may already have used that rename authority, so making it 0700 now would
/// launder an ancestry that must not be trusted. The error names the directory and the
/// fix. `mode` is the directory's full `st_mode`.
fn refuse_writable_shared_root(dir: &Path, mode: u32) -> io::Result<()> {
    if mode & 0o022 == 0 {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::PermissionDenied,
        format!(
            "{} is writable by other users (mode {:03o}); Ottiri will not use it. \
             Remove group/other write access (chmod go-w {}) if only you could have \
             changed it, or move it aside",
            dir.display(),
            mode & 0o777,
            dir.display()
        ),
    ))
}

/// Creates `dir` 0700 (explicitly, independent of the umask; its parent must exist) or
/// accepts an existing one that is ours, a real directory and not writable by others;
/// read-only exposure (e.g. 0755) is tightened to 0700. A group/world-writable one is refused
/// unchanged ([`refuse_writable_shared_root`]).
pub fn prepare_shared_dir(dir: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| Error::new(e.kind(), format!("{}: {e}", dir.display())))?;
    let m = file.metadata()?;
    if !m.is_dir() {
        return Err(Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    if m.uid() != uid() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            format!("{} is owned by uid {}, not by us", dir.display(), m.uid()),
        ));
    }
    refuse_writable_shared_root(dir, m.mode())?;
    if m.mode() & 0o7777 != 0o700 {
        // fchmod on the opened, validated directory: never a path re-resolution.
        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "state_root_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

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
