//! Where the Host keeps its socket, lock, state and temp files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub socket: PathBuf,
    /// `daemon.lock`, next to the socket: held by the one endpoint owner. Store lifetime exclusion uses `ring/runtime-owner.lock`.
    pub lock: PathBuf,
    /// `daemon.pid` next to the lock, written by `serve`.
    pub pid: PathBuf,
    /// `home/.ottiri/daemon/terminals.json`.
    pub state: PathBuf,
    /// `home/.ottiri/daemon/claude-hooks.json`: the Claude Code settings naming the agent
    /// hooks, passed to each Claude Terminal with `--settings`.
    pub claude_hooks: PathBuf,
    /// `home/.ottiri/daemon/ring`: this Host's Ring keys and Roster chain (0700).
    pub ring_dir: PathBuf,
    /// Per-user private temp dir for `HostCtx.temp_dir` (dropped files):
    /// `$XDG_RUNTIME_DIR/ottiri/tmp`, else `home/.ottiri/tmp`.
    pub tmp: PathBuf,
    /// `home/.ottiri/run/daemon.endpoint`: the pid and socket of the `serve` that holds the
    /// lock, written once it holds it. Always under the home, whatever
    /// `XDG_RUNTIME_DIR` says, so every client finds the one Daemon of this home.
    pub endpoint: PathBuf,
}

/// The socket in `$XDG_RUNTIME_DIR/ottiri`, else `home/.ottiri/run`; the lock and the
/// pidfile next to it. Pure: environment values are passed in.
pub fn resolve(
    home: &Path,
    xdg_runtime_dir: Option<&Path>,
    socket_override: Option<&Path>,
) -> Paths {
    let xdg = xdg_runtime_dir.filter(|p| p.is_absolute());
    let base = match xdg {
        Some(x) => x.join("ottiri"),
        None => ottiri_core::state_dir(home).join("run"),
    };
    let socket = socket_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| base.join("daemon.sock"));
    let sdir = socket.parent().unwrap_or(Path::new("/")).to_path_buf();
    let tmp = match xdg {
        Some(x) => x.join("ottiri").join("tmp"),
        None => ottiri_core::state_dir(home).join("tmp"),
    };
    let state = ottiri_core::state_dir(home);
    Paths {
        lock: sdir.join("daemon.lock"),
        pid: sdir.join("daemon.pid"),
        socket,
        state: state.join("daemon").join("terminals.json"),
        claude_hooks: state.join("daemon").join("claude-hooks.json"),
        ring_dir: state.join("daemon").join("ring"),
        tmp,
        endpoint: endpoint_path(home),
    }
}

/// `home/.ottiri/run/daemon.endpoint`: the pid and socket of the `serve` that holds the lock
/// (written by `ottirid`). Under the home whatever `XDG_RUNTIME_DIR` says.
fn endpoint_path(home: &Path) -> PathBuf {
    ottiri_core::state_dir(home)
        .join("run")
        .join("daemon.endpoint")
}

/// Record the socket this Daemon (pid `pid`) listens on: `<pid>\n<socket>\n`, written to a
/// private temp file and renamed over `path`, in a private directory.
pub fn write_endpoint(path: &Path, pid: u32, socket: &Path) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let r = (|| {
        let mut f = private_file(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&tmp)?;
        let mut body = format!("{pid}\n").into_bytes();
        body.extend_from_slice(socket.as_os_str().as_bytes());
        body.push(b'\n');
        f.write_all(&body)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// The pid and socket an endpoint record names (`<pid>\n<socket>\n`); `None` when missing
/// or malformed.
pub fn read_endpoint(path: &Path) -> Option<(u32, PathBuf)> {
    use std::os::unix::ffi::OsStrExt;
    let raw = std::fs::read(path).ok()?;
    if raw.len() > 4096 {
        return None;
    }
    let mut lines = raw.split(|b| *b == b'\n');
    let pid: u32 = std::str::from_utf8(lines.next()?)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let sock = lines.next().filter(|l| !l.is_empty())?;
    let sock = PathBuf::from(std::ffi::OsStr::from_bytes(sock));
    (pid > 1 && sock.is_absolute()).then_some((pid, sock))
}

/// Remove the endpoint record if it still names `pid` (a clean exit).
pub fn remove_endpoint_of(path: &Path, pid: u32) {
    if read_endpoint(path).is_some_and(|(p, _)| p == pid) {
        let _ = fs::remove_file(path);
    }
}

/// `home/.ottiri/run/daemon.owner`: held exclusively (`flock`) by the `serve` that owns this
/// home's endpoint, for its whole life, taken before it writes the endpoint record. Probed
/// with a shared lock released at once; the owner takes it with a blocking lock, so a probe
/// never makes a starting `serve` fail.
pub fn owner_path(home: &Path) -> PathBuf {
    ottiri_core::state_dir(home)
        .join("run")
        .join("daemon.owner")
}

/// `home/.ottiri/run/daemon.start`: held exclusively by every `serve` from before its
/// login-environment preparation to its exit, so a second starter knows one is coming.
pub fn start_path(home: &Path) -> PathBuf {
    ottiri_core::state_dir(home)
        .join("run")
        .join("daemon.start")
}

/// Take `path`'s lock exclusively for this process's life (the file stays open, close-on-exec):
/// `Ok(Some)` held, `Ok(None)` another process holds it. Retried briefly, so a client's
/// momentary shared probe never makes us give up.
pub fn hold_exclusive(path: &Path) -> io::Result<Option<fs::File>> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let f = private_file(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
    )
    .open(path)?;
    for _ in 0..10 {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// Owner-only files and directories.
pub use ottiri_core::paths::{ensure_private_dir, private_file};

const SUN_PATH_MAX: usize = 108;

/// `sun_path` holds the path plus a NUL; a longer one fails with an unhelpful error later.
pub fn check_endpoint(p: &Path) -> io::Result<()> {
    let len = p.as_os_str().len();
    if len >= SUN_PATH_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "socket path is {len} bytes, the limit is {}: {}",
                SUN_PATH_MAX - 1,
                p.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn xdg_preferred() {
        let p = resolve(Path::new("/h"), Some(Path::new("/r")), None);
        assert_eq!(p.socket, PathBuf::from("/r/ottiri/daemon.sock"));
        assert_eq!(p.lock, PathBuf::from("/r/ottiri/daemon.lock"));
        assert_eq!(p.pid, PathBuf::from("/r/ottiri/daemon.pid"));
        assert_eq!(p.tmp, PathBuf::from("/r/ottiri/tmp"));
    }

    #[test]
    fn endpoint_record_round_trip_and_locks() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let p = resolve(home, Some(Path::new("/r")), None);
        assert_eq!(
            p.endpoint,
            home.join(ottiri_core::STATE_FOLDER)
                .join("run/daemon.endpoint")
        );
        // Whatever XDG says, the record is under the home.
        assert_eq!(resolve(home, None, None).endpoint, p.endpoint);
        write_endpoint(&p.endpoint, std::process::id(), Path::new("/x/daemon.sock")).unwrap();
        assert_eq!(
            read_endpoint(&p.endpoint),
            Some((std::process::id(), PathBuf::from("/x/daemon.sock")))
        );
        let mode = fs::metadata(&p.endpoint).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // One starter at a time.
        let start = hold_exclusive(&start_path(home)).unwrap().unwrap();
        assert!(hold_exclusive(&start_path(home)).unwrap().is_none());
        drop(start);
        assert!(hold_exclusive(&start_path(home)).unwrap().is_some());
        // Removed only by its own pid.
        write_endpoint(&p.endpoint, 999_999_999, Path::new("/x/daemon.sock")).unwrap();
        remove_endpoint_of(&p.endpoint, 42);
        assert!(p.endpoint.exists());
        remove_endpoint_of(&p.endpoint, 999_999_999);
        assert!(!p.endpoint.exists());
        // Malformed records are ignored.
        fs::write(&p.endpoint, "abc\n/x\n").unwrap();
        assert_eq!(read_endpoint(&p.endpoint), None);
        fs::write(&p.endpoint, "1234\nrelative\n").unwrap();
        assert_eq!(read_endpoint(&p.endpoint), None);
    }

    #[test]
    fn home_fallback() {
        let p = resolve(Path::new("/h"), None, None);
        assert_eq!(
            p.socket,
            Path::new("/h")
                .join(ottiri_core::STATE_FOLDER)
                .join("run/daemon.sock")
        );
        assert_eq!(
            p.lock,
            Path::new("/h")
                .join(ottiri_core::STATE_FOLDER)
                .join("run/daemon.lock")
        );
        assert_eq!(
            p.state,
            Path::new("/h")
                .join(ottiri_core::STATE_FOLDER)
                .join("daemon/terminals.json")
        );
        assert_eq!(
            p.claude_hooks,
            Path::new("/h")
                .join(ottiri_core::STATE_FOLDER)
                .join("daemon/claude-hooks.json")
        );
        assert_eq!(
            p.ring_dir,
            Path::new("/h")
                .join(ottiri_core::STATE_FOLDER)
                .join("daemon/ring")
        );
        assert_eq!(
            p.tmp,
            Path::new("/h").join(ottiri_core::STATE_FOLDER).join("tmp")
        );
        // A relative XDG_RUNTIME_DIR is invalid per the spec and ignored.
        assert_eq!(resolve(Path::new("/h"), Some(Path::new("r")), None), p);
    }

    #[test]
    fn socket_override_moves_lock() {
        let p = resolve(
            Path::new("/h"),
            Some(Path::new("/r")),
            Some(Path::new("/s/d.sock")),
        );
        assert_eq!(p.socket, PathBuf::from("/s/d.sock"));
        assert_eq!(p.lock, PathBuf::from("/s/daemon.lock"));
    }

    #[test]
    fn private_dir_mode() {
        let t = tempfile::tempdir().unwrap();
        let wide = t.path().join("wide");
        fs::create_dir(&wide).unwrap();
        fs::set_permissions(&wide, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&wide).unwrap();
        assert_eq!(fs::metadata(&wide).unwrap().mode() & 0o777, 0o700);
        let new = t.path().join("a/b");
        ensure_private_dir(&new).unwrap();
        assert_eq!(fs::metadata(&new).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn private_dir_created() {
        let t = tempfile::tempdir().unwrap();
        let new = t.path().join("a").join("b");
        ensure_private_dir(&new).unwrap();
        assert!(new.is_dir());
        let file = t.path().join("f");
        fs::write(&file, "x").unwrap();
        assert!(ensure_private_dir(&file).is_err());
    }

    #[test]
    fn socket_path_too_long() {
        let p = PathBuf::from(format!("/{}", "x".repeat(199)));
        let e = check_endpoint(&p).unwrap_err();
        assert!(e.to_string().contains("200 bytes"), "{e}");
        check_endpoint(Path::new("/tmp/x.sock")).unwrap();
    }
}

#[cfg(test)]
#[path = "paths_properties.rs"]
mod properties;
