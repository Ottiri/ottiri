//! Whether the path to a Host's Ring store can be trusted.
use ottiri_platform::files;
use std::fs;
use std::io;
use std::path::Path;

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}
fn owned_directory(path: &Path, private: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let access = files::access(path)?;
    if !meta.is_dir() || !access.ours || files::canonical(path)? != path {
        return Err(denied("ambiguous or foreign counterpart directory"));
    }
    let safe = match private {
        true => access.private,
        false => access.guarded,
    };
    if !safe {
        // Name the directory: its owner has to fix it by hand.
        return Err(denied(&format!(
            "unsafe counterpart directory permissions: {} must {}",
            path.display(),
            if private {
                "be private to this user (0700)"
            } else {
                "not be writable by other users (chmod go-w)"
            }
        )));
    }
    Ok(())
}
/// Shared home/install ancestry may be readable, but must not grant rename authority
/// to other users. This does not validate private Store directories or IPC parents.
pub fn validate_shared_ancestor(path: &Path) -> io::Result<()> {
    owned_directory(path, false)
}
/// Refuse a Host's Ring store below a directory another user could rename, before anything
/// is read from it.
pub fn validate_daemon_store(directory: &Path) -> io::Result<()> {
    let home = directory
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| denied("invalid local Daemon store association"))?;
    let home = files::canonical(home)?;
    validate_shared_ancestor(&home)?;
    let folder = crate::STATE_FOLDER;
    let mut path = home;
    for component in [folder, "daemon", "ring"] {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(_) if component == folder => validate_shared_ancestor(&path)?,
            Ok(_) => owned_directory(&path, true)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "daemon_store_properties.rs"]
mod properties;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    fn store(home: &Path) -> PathBuf {
        let dir = home.join(crate::STATE_FOLDER).join("daemon/ring");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        dir
    }

    #[test]
    fn writable_ancestors_and_readable_private_directories_are_refused_unchanged() {
        for (component, mode) in [
            ("", 0o775),
            ("", 0o777),
            ("STATE", 0o775),
            ("STATE", 0o777),
            ("STATE/daemon", 0o755),
            ("STATE/daemon/ring", 0o755),
        ] {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().canonicalize().unwrap();
            let dir = store(&home);
            let path = home.join(component.replace("STATE", crate::STATE_FOLDER));
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(validate_daemon_store(&dir).is_err(), "{component} {mode:o}");
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, mode);
        }
    }

    #[test]
    fn symlinks_files_and_foreign_ancestors_are_refused() {
        for component in ["STATE", "STATE/daemon", "STATE/daemon/ring"] {
            for symlink in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let home = root.path().canonicalize().unwrap();
                let dir = store(&home);
                let replaced = home.join(component.replace("STATE", crate::STATE_FOLDER));
                fs::remove_dir_all(&replaced).unwrap();
                let outside = tempfile::tempdir().unwrap();
                if symlink {
                    std::os::unix::fs::symlink(outside.path(), &replaced).unwrap();
                } else {
                    fs::write(&replaced, b"not a directory").unwrap();
                }
                assert!(validate_daemon_store(&dir).is_err());
            }
        }
        let foreign = Path::new("/");
        if fs::metadata(foreign).unwrap().uid() != unsafe { libc::geteuid() } {
            assert!(validate_shared_ancestor(foreign).is_err());
        }
    }
}
