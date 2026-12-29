//! The Host of a profile: which one runs, and starting it. Linux, explicit private profiles
//! only. Never discover other Hosts. `user` is the profile's shell mode, as
//! `--user-shell-env` gives it.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

/// The Host of the build that this program belongs to.
pub fn sibling() -> Result<PathBuf> {
    let viewer = env::current_exe()?;
    ensure!(
        viewer.is_file(),
        "The running program has been replaced; start it again"
    );
    let host = viewer.with_file_name("ottirid");
    ensure!(
        host.is_file(),
        "Missing ottirid beside {}",
        viewer.display()
    );
    Ok(host)
}

/// Whether the Host of this profile runs with the user's own shell environment. The profile
/// knows it, so a command that nobody uses often need not be told.
pub fn shell_mode(root: &Path) -> Result<bool> {
    let paths = ottiri_profile::inspect(root)?;
    let user = ottiri_profile::verify_shell_mode(&paths, false).is_err();
    // A wrong environment is refused with either.
    ottiri_profile::verify_shell_mode(&paths, user)?;
    Ok(user)
}

fn parse_endpoint(bytes: &[u8], socket: &Path) -> Result<u32> {
    let (pid, rest) = bytes.split_at(
        bytes
            .iter()
            .position(|&b| b == b'\n')
            .context("Malformed Host endpoint")?,
    );
    let pid = std::str::from_utf8(pid)?.parse::<u32>()?;
    ensure!(
        pid > 1 && rest[1..].strip_suffix(b"\n") == Some(socket.as_os_str().as_bytes()),
        "Foreign Host endpoint; refusing connection"
    );
    Ok(pid)
}

pub fn endpoint(root: &Path, user: bool) -> Result<(u32, PathBuf)> {
    let paths = ottiri_profile::inspect(root)?;
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(paths.host_state().join("run/daemon.endpoint"))
        .context("Host offline: no endpoint")?
        .take(4097)
        .read_to_end(&mut bytes)?;
    let pid = parse_endpoint(&bytes, &paths.daemon_socket)?;
    let peer =
        fs::metadata(format!("/proc/{pid}/exe")).context("Stale or inaccessible Host endpoint")?;
    let expected = fs::metadata(sibling()?)?;
    if (peer.dev(), peer.ino()) != (expected.dev(), expected.ino()) {
        // A running Host may predate a side-by-side upgrade of the Desktop.
        // Trust only its original private launch receipt, not a process name.
        let mut receipt = String::new();
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(paths.xdg_state.join("host.identity"))
            .context("Foreign Host: no launch identity")?
            .take(128)
            .read_to_string(&mut receipt)?;
        ensure!(
            receipt == format!("{pid} {} {}\n", peer.dev(), peer.ino()),
            "Foreign Host identity; refusing connection"
        );
    }
    ottiri_profile::verify_shell_mode(&paths, user)?;
    Ok((pid, paths.daemon_socket))
}

fn wait_lock(root: &Path, deadline: Instant) -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let meta = dir.metadata()?;
    // SAFETY: geteuid takes no pointers and has no preconditions.
    ensure!(
        meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Use an owner-only private profile directory"
    );
    loop {
        match dir.try_lock() {
            Ok(()) => return Ok(dir),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            ),
            Err(e) => bail!("Cannot serialize Host startup: {e}"),
        }
    }
}

/// Ask the running Host for its greeting.
pub fn connect_until(root: &Path, user: bool, deadline: Instant) -> Result<ottiri_client::Client> {
    let (pid, socket) = endpoint(root, user)?;
    ottiri_client::Client::connect_until(&socket, pid, deadline)
        .context("Cannot reach this profile's ottirid")
}

fn missing_or_refused(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            )
        })
    })
}

fn reap_child(child: &mut std::process::Child) -> Result<()> {
    let _ = child.kill();
    child.wait().context("Failed to reap Host")?;
    Ok(())
}

/// After a move to another build this program started the Host before it became the new
/// window. Without this the Host would stay as a dead entry when it ends.
pub fn adopt(root: &Path, user: bool) {
    if let Ok((pid, _)) = endpoint(root, user) {
        // SAFETY: no status is asked for. It returns at once when the Host is not our child.
        thread::spawn(move || unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), 0) });
    }
}

/// What the Host wrote after byte `from` of its log about why it does not start.
fn why_not(log: &Path, from: u64) -> Option<String> {
    let mut file = File::open(log).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut said = Vec::new();
    file.take(64 * 1024).read_to_end(&mut said).ok()?;
    let said = String::from_utf8_lossy(&said);
    let why = said
        .lines()
        .rev()
        .find_map(|l| l.split_once("cannot start: "));
    why.map(|(_, why)| why.trim().to_owned())
}

/// Start only on explicit picker launch. Commands and refreshes never restart a lost Host.
pub fn ensure_host(root: &Path, user: bool) -> Result<()> {
    ensure_host_of(root, user, sibling()?)
}

/// The same with the Host at `host`, for a profile that was just moved to that build.
pub fn ensure_host_of(root: &Path, user: bool, host: PathBuf) -> Result<()> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    ottiri_profile::validate_root_spelling(root)?;
    ensure!(
        root.parent()
            .is_some_and(|p| p.canonicalize().is_ok_and(|real| real == p)),
        "Profile parent must exist without symlink aliases"
    );
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(root)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let _guard = wait_lock(root, deadline)?;
    if let Ok(paths) = ottiri_profile::inspect(root)
        && (paths
            .host_state()
            .join("run/daemon.endpoint")
            .try_exists()?
            || paths.daemon_socket.try_exists()?)
    {
        match connect_until(root, user, deadline) {
            Ok(_) => return Ok(()),
            // Missing and refused sockets may be leftovers from a crash.
            Err(error) if missing_or_refused(&error) => {}
            // A reachable but incompatible Host must never be displaced.
            Err(error) => return Err(error),
        }
    }
    // Acquire the same exclusive lease as the Daemon, and check the
    // owner fence independently. The child takes its own lease before serving.
    let profile = ottiri_profile::prepare(root)?;
    let paths = profile.paths();
    let owner = paths.host_state().join("run/daemon.owner");
    if owner.try_exists()? {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(owner)?;
        file.try_lock().context("Another Host owns this profile")?;
    }
    let log_path = paths.xdg_state.join("ottirid.log");
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&log_path)?;
    let logged = log.metadata()?.len();
    let mut cmd = Command::new(host);
    if user {
        cmd.arg("--user-shell-env");
    }
    cmd.arg("--profile")
        .arg(root)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .current_dir(&paths.xdg_state);
    // SAFETY: setsid is async-signal-safe and the child accesses no Rust locks.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    drop(profile);
    let mut child = cmd.spawn().context("Could not start ottirid")?;
    loop {
        if let Some(status) = child.try_wait()? {
            if let Some(why) = why_not(&log_path, logged) {
                bail!("Host startup failed: {why}");
            }
            bail!("Host startup failed ({status}); see xdg/state/ottirid.log");
        }
        if let Ok((pid, socket)) = endpoint(root, user)
            && pid == child.id()
        {
            match ottiri_client::Client::connect_until(&socket, pid, deadline) {
                Ok(_) => {
                    thread::spawn(move || {
                        let _ = child.wait();
                    });
                    return Ok(());
                }
                Err(error) if missing_or_refused(&error) && Instant::now() < deadline => {}
                Err(error) if Instant::now() < deadline => {
                    reap_child(&mut child)?;
                    return Err(error.context("Host startup handshake failed"));
                }
                Err(_) => {}
            }
        }
        if Instant::now() >= deadline {
            // Never signal a PID from the endpoint file. Reap only our own
            // direct child, so a late startup cannot obstruct rollback.
            reap_child(&mut child).context("Failed to reap timed-out Host")?;
            bail!("Host startup timed out; see xdg/state/ottirid.log");
        }
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_must_name_the_exact_profile_socket() {
        let path = Path::new("/tmp/a b/sock");
        assert_eq!(parse_endpoint(b"123\n/tmp/a b/sock\n", path).unwrap(), 123);
        for bad in [
            "1\n/tmp/a b/sock\n",
            "123\n/tmp/other\n",
            "123\n/tmp/a b/sock\nextra\n",
            "",
        ] {
            assert!(parse_endpoint(bad.as_bytes(), path).is_err());
        }
    }
}
