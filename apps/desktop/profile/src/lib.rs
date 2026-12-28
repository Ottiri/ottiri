//! Preparation of an isolated, private Ottiri profile.
//!
//! [`prepare`] is deliberately stricter than ordinary application-directory setup: the
//! requested root must be absolute, owned by the current user, private, and either empty or
//! marked as an Ottiri profile. It refuses retained Ring state and keeps an exclusive launch
//! lock for the lifetime of [`PreparedProfile`], so callers do not inspect or start over a live
//! profile.
//!
//! The Desktop keeps its own runtime environment; [`DaemonEnvironment`] is for `ottirid`. It
//! neither contains nor changes display-server variables.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};

const MARKER_NAME: &str = ".ottiri-profile-v2";
const MARKER: &[u8] = b"ottiri-profile-v2\n";
const LAUNCH_LOCK: &str = ".ottirid-launch.lock";
/// The Host's state inside its home.
pub const STATE_FOLDER: &str = ".ottiri";
const SHELL_MODE_RECEIPT: &str = "shell.mode";
const ENROLLMENT_RECEIPT: &str = "host.enrollment";
const RING_LOCK: &str = ".host.ring.lock";
const ENROLLMENT_HEADER: &str = "ottiri-enrollment-v1\n";
const SHELL_MODE_HEADER: &[u8] = b"ottiri-shell-mode-v1\n";
const O_NOFOLLOW_LINUX: i32 = 0o400000;
const SHELL_PATH_VARIABLES: [&str; 6] = [
    "HOME",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
];
const SHELL_RESTORED_VARIABLES: [&str; 7] = [
    "HOME",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "NO_PROXY",
];
type ShellVariable = (OsString, Option<OsString>);
type ShellMode = (bool, [Option<OsString>; 6]);
static SHELL_OVERRIDES: OnceLock<Box<[ShellVariable]>> = OnceLock::new();

/// A Relay address on this machine that nothing answers, for a profile without a Ring.
pub const LOOPBACK_RELAY_URL: &str = "ws://127.0.0.1:1";

/// The folder in `home` that holds the Host's state.
pub fn state_dir(home: &Path) -> PathBuf {
    home.join(STATE_FOLDER)
}

/// An error that leaves an existing profile and its state untouched.
#[derive(Debug)]
pub struct ProfileError {
    message: String,
    live: bool,
}

impl ProfileError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            live: false,
        }
    }

    /// Whether another process holds the profile's launch lease.
    pub fn is_live(&self) -> bool {
        self.live
    }
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProfileError {}

/// Paths reserved for one Ottiri daemon profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfilePaths {
    pub root: PathBuf,
    pub home: PathBuf,
    pub xdg_runtime: PathBuf,
    pub xdg_config: PathBuf,
    pub xdg_data: PathBuf,
    pub xdg_cache: PathBuf,
    pub xdg_state: PathBuf,
    pub daemon_socket: PathBuf,
    /// PID record written by the daemon beside its explicitly selected socket.
    pub daemon_pid: PathBuf,
}

impl ProfilePaths {
    fn new(root: PathBuf) -> Self {
        let home = root.join("home");
        let xdg = root.join("xdg");
        let xdg_runtime = xdg.join("runtime");
        Self {
            root,
            home,
            xdg_runtime: xdg_runtime.clone(),
            xdg_config: xdg.join("config"),
            xdg_data: xdg.join("data"),
            xdg_cache: xdg.join("cache"),
            xdg_state: xdg.join("state"),
            daemon_socket: xdg_runtime.join("ottirid.sock"),
            daemon_pid: xdg_runtime.join("daemon.pid"),
        }
    }

    /// The state of this profile's Host ([`state_dir`]).
    pub fn host_state(&self) -> PathBuf {
        state_dir(&self.home)
    }

    /// The Ring state of this profile's Host.
    pub fn host_ring(&self) -> PathBuf {
        self.host_state().join("daemon/ring")
    }

    /// The Ring state of this profile's Desktop.
    pub fn desktop_ring(&self) -> PathBuf {
        self.xdg_data.join("ring")
    }
}

/// A validated profile and its exclusive launch lease.
///
/// Keep this value alive while the daemon uses the profile. Dropping it releases the lease.
#[derive(Debug)]
pub struct PreparedProfile {
    paths: ProfilePaths,
    _launch_lock: File,
}

impl PreparedProfile {
    pub fn paths(&self) -> &ProfilePaths {
        &self.paths
    }

    /// Environment for the daemon child only. It fixes all storage and service endpoints and
    /// removes inherited `OTTIRI*` controls before applying those fixed values.
    pub fn daemon_environment(&self) -> DaemonEnvironment {
        DaemonEnvironment {
            paths: self.paths.clone(),
        }
    }
}

/// Fixed environment values for `ottirid`.
#[derive(Clone, Debug)]
pub struct DaemonEnvironment {
    paths: ProfilePaths,
}

impl DaemonEnvironment {
    /// The environment of an inspected profile, for a command beside its live Host.
    pub fn for_paths(paths: &ProfilePaths) -> Self {
        Self {
            paths: paths.clone(),
        }
    }

    /// Apply the environment to the current process. For `ottirid`, not for the Desktop.
    pub fn apply_to_current_process(&self) {
        let names: Vec<OsString> = std::env::vars_os()
            .map(|(name, _)| name)
            .filter(|name| should_remove(name))
            .collect();
        for name in names {
            std::env::remove_var(name);
        }
        for (name, value) in self.values() {
            std::env::set_var(name, value);
        }
    }

    /// Return one fixed value, primarily for launch diagnostics and focused tests.
    pub fn get(&self, name: &str) -> Option<OsString> {
        self.values()
            .into_iter()
            .find_map(|(key, value)| (key == name).then_some(value))
    }

    fn values(&self) -> Vec<(&'static str, OsString)> {
        vec![
            ("HOME", self.paths.home.clone().into_os_string()),
            (
                "XDG_RUNTIME_DIR",
                self.paths.xdg_runtime.clone().into_os_string(),
            ),
            (
                "XDG_CONFIG_HOME",
                self.paths.xdg_config.clone().into_os_string(),
            ),
            (
                "XDG_DATA_HOME",
                self.paths.xdg_data.clone().into_os_string(),
            ),
            (
                "XDG_CACHE_HOME",
                self.paths.xdg_cache.clone().into_os_string(),
            ),
            (
                "XDG_STATE_HOME",
                self.paths.xdg_state.clone().into_os_string(),
            ),
            ("OTTIRI_MACHINE_NAME", machine_name().into()),
            ("NO_PROXY", "127.0.0.1,localhost,::1".into()),
        ]
    }
}

/// The name of this computer in a Ring.
pub fn machine_name() -> String {
    let name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    match name.trim() {
        "" => "Ottiri".into(),
        // A Ring allows 64 bytes. Linux hostnames are ASCII.
        name if !name.is_ascii() => "Ottiri".into(),
        name => format!("{} (Ottiri)", &name[..name.len().min(55)]),
    }
}

/// Names of this product: a Host or window may be started from inside a session.
fn should_remove(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    // What the tests of `ottirid` set to shorten its waits or stop it at a point.
    let of_a_test = cfg!(debug_assertions)
        && (name.starts_with(b"OTTIRID_TEST_") || name.starts_with(b"OTTIRID_PAIR_"));
    name.starts_with(b"OTTIRI") && !of_a_test
}

/// Install the original Desktop environment for user shells and record the live mode.
///
/// `original` contains values captured before the daemon environment was applied. Only
/// variables in `SHELL_RESTORED_VARIABLES` are accepted. The rest of the user environment
/// survives `ottirid`'s re-exec unchanged. Call this once in the final daemon process.
pub fn activate_shell_mode(
    paths: &ProfilePaths,
    user: bool,
    original: &[(OsString, Option<OsString>)],
) -> Result<(), ProfileError> {
    activate_shell_mode_linux(paths, user, original)
}

/// Let this profile hold Ring membership from now on. Only the explicit pairing command
/// calls this, before it pairs: without the receipt, [`prepare`] refuses Ring state.
pub fn permit_enrollment(paths: &ProfilePaths, relay: &str) -> Result<(), ProfileError> {
    // An unfinished pairing over another Relay may still complete, so its Relay stays named.
    let mut relays = enrollment_relays(paths)?;
    if relays.iter().any(|known| known == relay) {
        return Ok(());
    }
    relays.push(relay.into());
    let body = format!("{ENROLLMENT_HEADER}{}\n", relays.join("\n"));
    write_receipt(paths, ENROLLMENT_RECEIPT, body.as_bytes())
}

/// Exclusive between pairing and build changes. Pairing runs beside a live Host and so
/// cannot hold the launch lease; this keeps the build from changing under it when the Host
/// stops. Held while the returned file lives.
pub fn lock_ring(paths: &ProfilePaths) -> Result<File, ProfileError> {
    try_lock_ring(paths)?
        .ok_or_else(|| ProfileError::new("a pairing or build change of this profile is running"))
}

/// [`lock_ring`], or `None` when another command holds it.
pub fn try_lock_ring(paths: &ProfilePaths) -> Result<Option<File>, ProfileError> {
    try_lock_file(&paths.xdg_state.join(RING_LOCK))
}

/// Whether the owner paired this profile explicitly. A damaged receipt is an error.
pub fn enrollment_permitted(paths: &ProfilePaths) -> Result<bool, ProfileError> {
    Ok(!enrollment_relays(paths)?.is_empty())
}

/// The Relays that the owner paired this profile through since it last had no Ring state;
/// none without permission.
pub fn enrollment_relays(paths: &ProfilePaths) -> Result<Vec<String>, ProfileError> {
    let receipt = paths.xdg_state.join(ENROLLMENT_RECEIPT);
    match fs::symlink_metadata(&receipt) {
        Ok(metadata) => check_private_file_metadata(&receipt, &metadata)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(error(&receipt, "inspect enrollment receipt", e)),
    }
    let body =
        fs::read_to_string(&receipt).map_err(|e| error(&receipt, "read enrollment receipt", e))?;
    let relay = body.strip_prefix(ENROLLMENT_HEADER);
    match relay.and_then(|relay| relay.strip_suffix('\n')) {
        Some(relays) => Ok(relays.split('\n').map(Into::into).collect()),
        None => Err(ProfileError::new("invalid enrollment receipt")),
    }
}

/// Environment replacements for a local raw user shell.
///
/// `None` means ordinary isolated profile behavior. Apply returned replacements before
/// freshly issued terminal event variables, so daemon-owned events remain available.
pub fn shell_overrides() -> Option<&'static [(OsString, Option<OsString>)]> {
    SHELL_OVERRIDES.get().map(Box::as_ref)
}

/// Verify that a live Host uses the mode and HOME/XDG paths requested by this Desktop.
///
/// A missing receipt is accepted only for isolated mode, preserving compatibility with
/// Hosts started before the opt-in mode existed.
pub fn verify_shell_mode(paths: &ProfilePaths, user: bool) -> Result<(), ProfileError> {
    verify_shell_mode_linux(paths, user)
}

fn activate_shell_mode_linux(
    paths: &ProfilePaths,
    user: bool,
    original: &[(OsString, Option<OsString>)],
) -> Result<(), ProfileError> {
    let values = original_shell_values(original)?;
    ensure_shell_mode_compatible(paths, user, &values)?;
    if user {
        validate_user_home(paths, values[0].as_deref())?;
        let mut overrides: Vec<_> = SHELL_RESTORED_VARIABLES
            .iter()
            .zip(values.iter())
            .map(|(name, value)| (OsString::from(name), value.clone()))
            .collect();
        for (name, _) in std::env::vars_os().filter(|(name, _)| should_remove(name)) {
            overrides.push((name, None));
        }
        overrides.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
        overrides.dedup_by(|left, right| left.0 == right.0);
        SHELL_OVERRIDES
            .set(overrides.into_boxed_slice())
            .map_err(|_| ProfileError::new("shell environment already initialized"))?;
    }
    write_shell_mode_receipt(paths, user, &values)
}

fn original_shell_values(
    original: &[(OsString, Option<OsString>)],
) -> Result<[Option<OsString>; 7], ProfileError> {
    let mut values: [Option<OsString>; 7] = std::array::from_fn(|_| None);
    let mut seen = [false; 7];
    for (name, value) in original {
        let Some(index) = SHELL_RESTORED_VARIABLES
            .iter()
            .position(|candidate| name == OsStr::new(candidate))
        else {
            return Err(ProfileError::new(format!(
                "unsupported shell environment variable: {}",
                name.to_string_lossy()
            )));
        };
        if seen[index] {
            return Err(ProfileError::new(format!(
                "duplicate shell environment variable: {}",
                name.to_string_lossy()
            )));
        }
        seen[index] = true;
        values[index] = value.clone();
    }
    if seen.iter().any(|seen| !seen) {
        return Err(ProfileError::new("incomplete original shell environment"));
    }
    Ok(values)
}

fn ensure_shell_mode_compatible(
    paths: &ProfilePaths,
    user: bool,
    values: &[Option<OsString>; 7],
) -> Result<(), ProfileError> {
    let Some(recorded) = read_shell_mode_receipt(paths)? else {
        return Ok(());
    };
    if recorded.0 != user {
        return Err(ProfileError::new(
            "profile shell environment mode differs from its previous Host; use a different profile",
        ));
    }
    if user {
        for ((name, recorded), requested) in SHELL_PATH_VARIABLES
            .iter()
            .zip(recorded.1.iter())
            .zip(values.iter())
        {
            if recorded != requested {
                return Err(ProfileError::new(format!(
                    "profile shell environment {name} differs from its previous Host; use a different profile"
                )));
            }
        }
    }
    Ok(())
}

fn validate_user_home(paths: &ProfilePaths, home: Option<&OsStr>) -> Result<(), ProfileError> {
    let home = home.ok_or_else(|| ProfileError::new("--user-shell-env requires HOME"))?;
    let home = Path::new(home);
    if !home.is_absolute() {
        return Err(ProfileError::new(
            "--user-shell-env requires an absolute HOME",
        ));
    }
    let metadata = fs::symlink_metadata(home).map_err(|e| error(home, "inspect user HOME", e))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(ProfileError::new(format!(
            "user HOME is not a real directory: {}",
            home.display()
        )));
    }
    let uid = unsafe { geteuid() };
    if metadata.uid() != uid {
        return Err(ProfileError::new(format!(
            "user HOME must be owned by uid {uid}: {}",
            home.display()
        )));
    }
    let canonical = home
        .canonicalize()
        .map_err(|e| error(home, "canonicalize user HOME", e))?;
    if canonical.starts_with(&paths.root)
        || canonical
            .ancestors()
            .any(|dir| dir.join(MARKER_NAME).is_file())
    {
        return Err(ProfileError::new(
            "--user-shell-env HOME must be outside the isolated profile",
        ));
    }
    Ok(())
}

fn write_shell_mode_receipt(
    paths: &ProfilePaths,
    user: bool,
    values: &[Option<OsString>; 7],
) -> Result<(), ProfileError> {
    let mut body = Vec::from(SHELL_MODE_HEADER);
    body.extend_from_slice(if user { b"user\n" } else { b"isolated\n" });
    if user {
        for (name, value) in SHELL_PATH_VARIABLES.iter().zip(values.iter()) {
            body.extend_from_slice(name.as_bytes());
            body.push(b'=');
            encode_optional(value.as_deref(), &mut body);
            body.push(b'\n');
        }
    }
    write_receipt(paths, SHELL_MODE_RECEIPT, &body)
}

/// Replace a private receipt durably; an interruption leaves the old one or none.
fn write_receipt(paths: &ProfilePaths, name: &str, body: &[u8]) -> Result<(), ProfileError> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let receipt = paths.xdg_state.join(name);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = paths
        .xdg_state
        .join(format!(".{name}.{}.{nonce}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(&temporary)
        .map_err(|e| error(&temporary, "create profile receipt", e))?;
    let result = (|| {
        file.write_all(body)?;
        file.sync_all()?;
        fs::rename(&temporary, &receipt)?;
        File::open(&paths.xdg_state)?.sync_all()
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error(&receipt, "write profile receipt", e));
    }
    Ok(())
}

fn encode_optional(value: Option<&OsStr>, output: &mut Vec<u8>) {
    match value {
        None => output.push(b'-'),
        Some(value) => {
            output.push(b'+');
            for byte in value.as_bytes() {
                output.extend_from_slice(format!("{byte:02x}").as_bytes());
            }
        }
    }
}

fn read_shell_mode_receipt(paths: &ProfilePaths) -> Result<Option<ShellMode>, ProfileError> {
    let receipt = paths.xdg_state.join(SHELL_MODE_RECEIPT);
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(&receipt)
    {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(error(&receipt, "open shell mode receipt", source)),
    };
    check_private_file_metadata(
        &receipt,
        &file
            .metadata()
            .map_err(|e| error(&receipt, "inspect shell mode receipt", e))?,
    )?;
    let mut body = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(64 * 1024)
        .read_to_end(&mut body)
        .map_err(|e| error(&receipt, "read shell mode receipt", e))?;
    parse_shell_mode_receipt(&body).map(Some)
}

fn verify_shell_mode_linux(paths: &ProfilePaths, user: bool) -> Result<(), ProfileError> {
    let Some(recorded) = read_shell_mode_receipt(paths)? else {
        if user {
            return Err(ProfileError::new(
                "live Host uses isolated shell environment; omit --user-shell-env or choose a separate profile",
            ));
        }
        return Ok(());
    };
    if recorded.0 != user {
        return Err(ProfileError::new(if user {
            "live Host uses isolated shell environment; omit --user-shell-env or choose a separate profile"
        } else {
            "live Host uses --user-shell-env; pass --user-shell-env or choose a separate profile"
        }));
    }
    if user {
        for (name, recorded) in SHELL_PATH_VARIABLES.iter().zip(recorded.1.iter()) {
            if std::env::var_os(name) != *recorded {
                return Err(ProfileError::new(format!(
                    "live Host {name} differs from this Desktop; use the original login environment or a separate profile"
                )));
            }
        }
    }
    Ok(())
}

fn parse_shell_mode_receipt(body: &[u8]) -> Result<(bool, [Option<OsString>; 6]), ProfileError> {
    let mut lines = body.split(|byte| *byte == b'\n');
    if lines.next() != Some(SHELL_MODE_HEADER.strip_suffix(b"\n").unwrap()) {
        return Err(ProfileError::new("invalid shell mode receipt header"));
    }
    let mode = match lines.next() {
        Some(b"isolated") => false,
        Some(b"user") => true,
        _ => return Err(ProfileError::new("invalid shell mode receipt mode")),
    };
    let mut values: [Option<OsString>; 6] = std::array::from_fn(|_| None);
    if mode {
        for (index, name) in SHELL_PATH_VARIABLES.iter().enumerate() {
            let line = lines
                .next()
                .ok_or_else(|| ProfileError::new("incomplete shell mode receipt"))?;
            let prefix = format!("{name}=");
            let encoded = line
                .strip_prefix(prefix.as_bytes())
                .ok_or_else(|| ProfileError::new("invalid shell mode receipt variable"))?;
            values[index] = decode_optional(encoded)?;
        }
    }
    if lines.any(|line| !line.is_empty()) {
        return Err(ProfileError::new("trailing shell mode receipt data"));
    }
    Ok((mode, values))
}

fn decode_optional(encoded: &[u8]) -> Result<Option<OsString>, ProfileError> {
    match encoded {
        b"-" => Ok(None),
        [b'+', hex @ ..] if hex.len() % 2 == 0 => {
            let mut bytes = Vec::with_capacity(hex.len() / 2);
            for pair in hex.as_chunks::<2>().0 {
                let text = std::str::from_utf8(pair)
                    .map_err(|_| ProfileError::new("invalid shell mode receipt encoding"))?;
                bytes.push(
                    u8::from_str_radix(text, 16)
                        .map_err(|_| ProfileError::new("invalid shell mode receipt encoding"))?,
                );
            }
            Ok(Some(OsString::from_vec(bytes)))
        }
        _ => Err(ProfileError::new("invalid shell mode receipt encoding")),
    }
}

/// Prepare an owner-only profile without importing or modifying an existing Host.
///
/// The root must be an absolute, normalized path. An existing root must be private and either
/// empty or carry this library's marker. A marked profile is refused while another prepared
/// process holds it, when daemon state contains any symlink or foreign-owned/broadly accessible
/// entry, or when retained Ring state exists. The returned environment is fixed to profile-local
/// HOME, XDG directories and socket, plus closed loopback Relay and update URLs.
pub fn prepare(root: &Path) -> Result<PreparedProfile, ProfileError> {
    prepare_linux(root)
}

/// Inspect an existing profile for a Desktop connection without taking its daemon lifetime lock.
///
/// This is read-only: it requires the marker and all managed profile directories to exist and be
/// private, but does not create, repair, reject a live daemon, or read mutable daemon state.
pub fn inspect(root: &Path) -> Result<ProfilePaths, ProfileError> {
    inspect_linux(root)
}

fn inspect_linux(root: &Path) -> Result<ProfilePaths, ProfileError> {
    validate_root_spelling(root)?;
    let metadata =
        fs::symlink_metadata(root).map_err(|e| error(root, "inspect profile root", e))?;
    check_private_directory_metadata(root, &metadata)?;
    let canonical = root
        .canonicalize()
        .map_err(|e| error(root, "canonicalize profile root", e))?;
    if canonical != root {
        return Err(ProfileError::new(format!(
            "profile root must not use symlinks or aliases: {} resolves to {}",
            root.display(),
            canonical.display()
        )));
    }
    read_marker(&root.join(MARKER_NAME))?;
    reject_unmanaged_root_entries(root)?;
    let paths = ProfilePaths::new(root.to_path_buf());
    for directory in managed_directories(&paths) {
        let metadata = fs::symlink_metadata(&directory)
            .map_err(|e| error(&directory, "inspect profile directory", e))?;
        check_private_directory_metadata(&directory, &metadata)?;
    }
    check_socket_lengths(&paths)?;
    Ok(paths)
}

fn prepare_linux(root: &Path) -> Result<PreparedProfile, ProfileError> {
    validate_root_spelling(root)?;
    let created = create_or_check_root(root)?;
    let canonical = root
        .canonicalize()
        .map_err(|e| error(root, "canonicalize profile root", e))?;
    if canonical != root {
        return Err(ProfileError::new(format!(
            "profile root must not use symlinks or aliases: {} resolves to {}",
            root.display(),
            canonical.display()
        )));
    }

    let marker = root.join(MARKER_NAME);
    if created || is_empty(root)? {
        write_private(&marker, MARKER)?;
    } else {
        read_marker(&marker)?;
    }
    reject_unmanaged_root_entries(root)?;

    let launch_lock = open_launch_lock(root)?;
    let paths = ProfilePaths::new(root.to_path_buf());
    for directory in managed_directories(&paths) {
        ensure_private_directory(&directory)?;
    }
    check_socket_lengths(&paths)?;
    validate_daemon_state(&paths.home, enrollment_permitted(&paths)?)?;

    Ok(PreparedProfile {
        paths,
        _launch_lock: launch_lock,
    })
}

fn managed_directories(paths: &ProfilePaths) -> [PathBuf; 7] {
    [
        paths.home.clone(),
        paths.root.join("xdg"),
        paths.xdg_runtime.clone(),
        paths.xdg_config.clone(),
        paths.xdg_data.clone(),
        paths.xdg_cache.clone(),
        paths.xdg_state.clone(),
    ]
}

pub fn validate_root_spelling(root: &Path) -> Result<(), ProfileError> {
    if std::env::var_os("HOME").is_some_and(|home| root == Path::new(&home))
        || root
            .components()
            .any(|part| part.as_os_str() == STATE_FOLDER)
    {
        return Err(ProfileError::new(
            "Use a separate profile, not HOME or a state directory",
        ));
    }
    if !root.is_absolute() || root == Path::new("/") {
        return Err(ProfileError::new(
            "--profile must be an absolute path other than /",
        ));
    }
    if root
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(ProfileError::new(
            "--profile must be normalized without . or .. components",
        ));
    }
    Ok(())
}

fn create_or_check_root(root: &Path) -> Result<bool, ProfileError> {
    match fs::symlink_metadata(root) {
        Ok(metadata) => {
            check_private_directory_metadata(root, &metadata)?;
            Ok(false)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = root
                .parent()
                .ok_or_else(|| ProfileError::new("profile has no parent"))?;
            let parent = parent
                .canonicalize()
                .map_err(|e| error(parent, "canonicalize profile parent", e))?;
            if parent != root.parent().unwrap() {
                return Err(ProfileError::new(
                    "profile parent must not use symlinks or aliases",
                ));
            }
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root)
                .map_err(|e| error(root, "create private profile root", e))?;
            Ok(true)
        }
        Err(e) => Err(error(root, "inspect profile root", e)),
    }
}

fn is_empty(path: &Path) -> Result<bool, ProfileError> {
    let mut entries = fs::read_dir(path).map_err(|e| error(path, "read profile root", e))?;
    Ok(entries.next().is_none())
}

fn write_private(path: &Path, body: &[u8]) -> Result<(), ProfileError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(path)
        .map_err(|e| error(path, "create profile marker", e))?;
    file.write_all(body)
        .and_then(|_| file.sync_all())
        .map_err(|e| error(path, "write profile marker", e))
}

fn read_marker(path: &Path) -> Result<(), ProfileError> {
    check_private_file(path)?;
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|e| error(path, "read profile marker", e))?;
    if bytes != MARKER {
        return Err(ProfileError::new(format!(
            "existing directory is not an Ottiri profile: {}",
            path.parent().unwrap_or(path).display()
        )));
    }
    Ok(())
}

fn reject_unmanaged_root_entries(root: &Path) -> Result<(), ProfileError> {
    for entry in fs::read_dir(root).map_err(|e| error(root, "read profile root", e))? {
        let entry = entry.map_err(|e| error(root, "read profile entry", e))?;
        let allowed = matches!(
            entry.file_name().to_str(),
            Some(MARKER_NAME | LAUNCH_LOCK | "home" | "xdg")
        );
        if !allowed {
            return Err(ProfileError::new(format!(
                "profile root contains unmanaged state: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

fn open_launch_lock(root: &Path) -> Result<File, ProfileError> {
    try_lock_file(&root.join(LAUNCH_LOCK))?.ok_or_else(|| ProfileError {
        message: format!("profile is already live: {}", root.display()),
        live: true,
    })
}

/// Take a private lock file exclusively without waiting; `None` when it is held.
fn try_lock_file(path: &Path) -> Result<Option<File>, ProfileError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(path)
        .map_err(|e| error(path, "open profile launch lock", e))?;
    check_private_file_metadata(
        path,
        &file
            .metadata()
            .map_err(|e| error(path, "inspect profile launch lock", e))?,
    )?;
    let result = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if result != 0 {
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error(), Some(11) | Some(35)) {
            return Ok(None);
        }
        return Err(error(path, "lock profile", e));
    }
    Ok(Some(file))
}

use std::os::fd::AsRawFd;
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn geteuid() -> u32;
}

fn ensure_private_directory(path: &Path) -> Result<(), ProfileError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => check_private_directory_metadata(path, &metadata),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| error(path, "create private profile directory", e)),
        Err(e) => Err(error(path, "inspect profile directory", e)),
    }
}

fn check_private_directory_metadata(
    path: &Path,
    metadata: &fs::Metadata,
) -> Result<(), ProfileError> {
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        return Err(ProfileError::new(format!(
            "profile path is not a real directory: {}",
            path.display()
        )));
    }
    check_owner_and_mode(path, metadata, true)
}

fn check_private_file(path: &Path) -> Result<(), ProfileError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|e| error(path, "inspect private file", e))?;
    check_private_file_metadata(path, &metadata)
}

fn check_private_file_metadata(path: &Path, metadata: &fs::Metadata) -> Result<(), ProfileError> {
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(ProfileError::new(format!(
            "profile path is not a regular file: {}",
            path.display()
        )));
    }
    check_owner_and_mode(path, metadata, false)
}

fn check_owner_and_mode(
    path: &Path,
    metadata: &fs::Metadata,
    directory: bool,
) -> Result<(), ProfileError> {
    let uid = unsafe { geteuid() };
    let mode = metadata.mode() & 0o777;
    let wanted = if directory { 0o700 } else { 0o600 };
    if metadata.uid() != uid || mode != wanted {
        return Err(ProfileError::new(format!(
            "profile path must be owned by uid {uid} with mode {wanted:o}: {} has uid {} mode {mode:o}",
            path.display(),
            metadata.uid()
        )));
    }
    Ok(())
}

fn validate_daemon_state(home: &Path, enrolled: bool) -> Result<(), ProfileError> {
    let state = state_dir(home);
    let companion_socket = state.join("daemon/ring/companion.sock");
    match fs::symlink_metadata(&state) {
        Ok(_) => validate_private_tree(&state, &companion_socket)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(error(&state, "inspect daemon state", e)),
    }

    let ring = state.join("daemon/ring");
    // A Desktop's Ring state never belongs here; this Host's own only after pairing.
    let refused: &[&str] = if enrolled {
        &["ring.json", "pending-join.json"]
    } else {
        &[
            "ring.json",
            "roster.json",
            "companion.json",
            "standalone-adoption.json",
            "pending-join.json",
        ]
    };
    for retained in refused {
        let path = ring.join(retained);
        if fs::symlink_metadata(&path).is_ok() {
            return Err(ProfileError::new(format!(
                "profile contains retained or enrolled Host state: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn validate_private_tree(path: &Path, companion_socket: &Path) -> Result<(), ProfileError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|e| error(path, "inspect daemon state", e))?;
    if metadata.file_type().is_symlink() {
        return Err(ProfileError::new(format!(
            "daemon state contains a symlink: {}",
            path.display()
        )));
    }
    if metadata.is_dir() {
        if metadata.uid() != unsafe { geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(ProfileError::new(format!(
                "daemon state directory is not owner-only: {}",
                path.display()
            )));
        }
        for entry in fs::read_dir(path).map_err(|e| error(path, "read daemon state", e))? {
            validate_private_tree(
                &entry
                    .map_err(|e| error(path, "read daemon state entry", e))?
                    .path(),
                companion_socket,
            )?;
        }
    } else if metadata.is_file() {
        if metadata.uid() != unsafe { geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(ProfileError::new(format!(
                "daemon state file is not owner-only: {}",
                path.display()
            )));
        }
    } else if path == companion_socket && metadata.file_type().is_socket() {
        if metadata.uid() != unsafe { geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(ProfileError::new(format!(
                "daemon companion socket is not owner-only: {}",
                path.display()
            )));
        }
        match std::os::unix::net::UnixStream::connect(path) {
            Ok(_) => {
                return Err(ProfileError::new(format!(
                    "profile has a live companion owner: {}",
                    path.display()
                )))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) => {}
            Err(connect_error) => {
                return Err(error(path, "check daemon companion socket", connect_error))
            }
        }
    } else {
        return Err(ProfileError::new(format!(
            "daemon state contains a special file: {}",
            path.display()
        )));
    }
    Ok(())
}

fn check_socket_lengths(paths: &ProfilePaths) -> Result<(), ProfileError> {
    check_socket_length(&paths.daemon_socket)?;
    // Without this one the Host would start, but could never be paired from the Desktop.
    check_socket_length(&paths.host_ring().join("companion.sock"))
}

fn check_socket_length(path: &Path) -> Result<(), ProfileError> {
    let length = path.as_os_str().as_bytes().len();
    if length >= 104 {
        return Err(ProfileError::new(format!(
            "profile path is too long for the daemon socket ({} bytes): {}",
            length,
            path.display()
        )));
    }
    Ok(())
}

fn error(path: &Path, action: &str, error: io::Error) -> ProfileError {
    ProfileError::new(format!("cannot {action} {}: {error}", path.display()))
}

#[cfg(test)]
#[path = "lib_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "op-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn prepares_private_isolated_paths_and_fixed_endpoints() {
        let temp = Temp::new();
        let root = temp.0.join("profile");
        let prepared = prepare(&root).unwrap();
        let paths = prepared.paths();
        assert_eq!(paths.home, root.join("home"));
        assert_eq!(paths.daemon_socket, root.join("xdg/runtime/ottirid.sock"));
        assert_eq!(paths.daemon_pid, root.join("xdg/runtime/daemon.pid"));
        assert_eq!(inspect(&root).unwrap(), paths.clone());
        for path in [
            &paths.root,
            &paths.home,
            &paths.xdg_runtime,
            &paths.xdg_config,
            &paths.xdg_data,
            &paths.xdg_cache,
            &paths.xdg_state,
        ] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let env = prepared.daemon_environment();
        assert_eq!(env.get("HOME"), Some(paths.home.clone().into_os_string()));
        assert_eq!(env.get("DISPLAY"), None);
    }

    #[test]
    fn refuses_relative_foreign_broad_symlink_enrolled_and_live_profiles() {
        assert!(prepare(Path::new("relative")).is_err());

        let temp = Temp::new();
        let foreign = temp.0.join("foreign");
        fs::create_dir(&foreign).unwrap();
        fs::set_permissions(&foreign, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(foreign.join(".ottiri-profile-v1"), "ottiri-profile-v1\n").unwrap();
        assert!(prepare(&foreign).is_err(), "a profile of an earlier format");

        let broad = temp.0.join("broad");
        fs::create_dir(&broad).unwrap();
        fs::set_permissions(&broad, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare(&broad).is_err());

        let target = temp.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        let linked = temp.0.join("linked");
        symlink(&target, &linked).unwrap();
        assert!(prepare(&linked).is_err());

        let root = temp.0.join("profile");
        let first = prepare(&root).unwrap();
        assert_eq!(inspect(&root).unwrap(), first.paths().clone());
        assert!(prepare(&root)
            .unwrap_err()
            .to_string()
            .contains("already live"));
        let first_state = first.paths().host_state();
        drop(first);
        let ring = first_state.join("daemon/ring");
        fs::create_dir_all(&ring).unwrap();
        for ancestor in [
            first_state.clone(),
            first_state.join("daemon"),
            ring.clone(),
        ] {
            fs::set_permissions(ancestor, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let companion = ring.join("companion.sock");
        let listener = std::os::unix::net::UnixListener::bind(&companion).unwrap();
        fs::set_permissions(&companion, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(prepare(&root)
            .unwrap_err()
            .to_string()
            .contains("live companion owner"));
        drop(listener);
        drop(prepare(&root).expect("stale companion socket is safe"));
        fs::remove_file(&companion).unwrap();

        // A standalone membership is refused until the owner paired this profile.
        fs::write(ring.join("roster.json"), b"{}").unwrap();
        fs::set_permissions(ring.join("roster.json"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(prepare(&root)
            .unwrap_err()
            .to_string()
            .contains("enrolled Host state"));
        let paths = inspect(&root).unwrap();
        permit_enrollment(&paths, "ws://127.0.0.1:1").unwrap();
        permit_enrollment(&paths, "ws://127.0.0.1:1").unwrap();
        drop(prepare(&root).expect("paired profile"));
        permit_enrollment(&paths, "wss://relay.example").unwrap();
        permit_enrollment(&paths, "ws://127.0.0.1:1").unwrap();
        assert_eq!(
            enrollment_relays(&paths).unwrap(),
            ["ws://127.0.0.1:1", "wss://relay.example"]
        );
        let receipt = paths.xdg_state.join(ENROLLMENT_RECEIPT);
        fs::write(&receipt, b"broken").unwrap();
        assert!(prepare(&root).is_err());
        fs::write(&receipt, b"ottiri-enrollment-v1\nws://127.0.0.1:1\n").unwrap();
        let held = lock_ring(&paths).unwrap();
        assert!(lock_ring(&paths).is_err());
        drop(held);
        fs::remove_file(ring.join("roster.json")).unwrap();

        // Desktop Ring state is refused in either case.
        fs::write(ring.join("ring.json"), b"{}").unwrap();
        fs::set_permissions(ring.join("ring.json"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(prepare(&root)
            .unwrap_err()
            .to_string()
            .contains("enrolled Host state"));
    }

    #[test]
    fn a_new_profile_keeps_its_state_in_one_folder() {
        let temp = Temp::new();
        let root = temp.0.join("new");
        let prepared = prepare(&root).unwrap();
        assert_eq!(prepared.paths().host_state(), root.join("home/.ottiri"));
    }
}
