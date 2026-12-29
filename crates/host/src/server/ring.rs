//! This Host as a Ring member (`daemon` role): its device keys, the Roster chain it trusts,
//! and the Relay connection ([`Connector`]) that reports it online and carries the Noise
//! sessions Desktops, Mobiles and other Daemons (as Peers) open to it, and its own to other
//! Daemons ([`super::relay_conn`], [`super::peer_dial`]).
//!
//! State lives in [`Paths::ring_dir`](crate::paths::Paths::ring_dir), 0700:
//! - `keys.json` `{"v":1,"signSeed":b64u,"noiseSeed":b64u}`, created on first use (the first
//!   `ring.identity`, or `ottirid pair`); the private keys never leave this Host;
//! - `roster.json` `{"v":1,"rosters":["oro1…",…]}`, the whole verified chain from version 1;
//! - `ring.lock`, held (flock) for every change to the other two, by `serve` and by
//!   `ottirid pair` alike, so neither replaces the other's keys or rolls its chain back.
//!
//! The files are 0600, written through an exclusive temp file and a rename. An existing file
//! that is a symlink or another user's is refused; one with a broader mode is tightened.

use crate::paths::ensure_private_dir;
use ottiri_protocol::ring::relay::sessions::SessionPair;
use ottiri_protocol::ring::relay::wire::{ErrorCode, MemberPresence};
use ottiri_protocol::ring::relay::{
    ByeReason, Connector, ConnectorConfig, ConnectorEvents, LinkState, RingClientConfig,
    RingTimeouts,
};
use ottiri_protocol::ring::{
    member_name, DeviceKeys, Role, RosterChain, RosterError, SecretSeed, SignKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) mod ownership;

/// A Host that may use only a Relay on this machine takes no Roster for another one.
fn refuse_relay(chain: &RosterChain) -> Result<(), String> {
    refuse_url(&chain.head().roster().relay_url)
}
pub(super) fn refuse_url(url: &str) -> Result<(), String> {
    match ottiri_protocol::ring::url::RelayUrl::parse(url) {
        Ok(url) if !ottiri_protocol::ring::relay::transport::is_refused(&url) => Ok(()),
        _ => Err("relay_refused: this Host uses only a Relay on this machine".into()),
    }
}

/// What a Host is called when its hostname is unusable.
const FALLBACK_NAME: &str = "this computer";

/// The private keys as stored. The seeds decode straight into wiping storage, so every
/// path, a failed parse included, wipes them.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeysFile {
    v: u32,
    sign_seed: SecretSeed,
    noise_seed: SecretSeed,
}

#[derive(Serialize, Deserialize)]
struct RosterFile {
    v: u32,
    rosters: Vec<String>,
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Stored objects have different semantic sizes; none is implicitly one Host frame.
#[derive(Clone, Copy)]
pub(crate) enum PrivateRingFile {
    Keys,
    RosterHistory,
    PushRegistrations,
    CompanionPolicy,
    StandaloneJournal,
}
const MAX_STORED_TOKEN_ARRAY_JSON_BYTES: usize = ottiri_protocol::ring::chain::MAX_CHAIN_LEN
    .checked_mul(
        ottiri_protocol::ring::roster::MAX_ROSTER_TOKEN
            .checked_add(3)
            .expect("token delimiters"),
    )
    .expect("stored token history")
    .checked_add(2)
    .expect("array framing");
impl PrivateRingFile {
    fn maximum(self) -> usize {
        match self {
            // Two canonical base64url32-byte seeds, u32 version and fixed JSON labels.
            Self::Keys => 512,
            // Tokens' ASCII base64url/prefix alphabet needs no JSON escaping. Account
            // for every supported token, quotes/comma, and the normal writer's wrapper.
            Self::RosterHistory => MAX_STORED_TOKEN_ARRAY_JSON_BYTES
                .checked_add(br#"{"v":4294967295,"rosters":}"#.len())
                .expect("roster file framing"),
            // on_head prunes to at most64 roster members; each registration has a
            // MAX_BLOB ASCII value, fixed keys/triggers/counters and bounded dormant code.
            Self::PushRegistrations => ottiri_protocol::ring::roster::MAX_MEMBERS
                .checked_mul(
                    ottiri_protocol::ring::push::MAX_BLOB
                        .checked_add(512)
                        .expect("push registration framing"),
                )
                .expect("push member storage")
                .checked_add(512)
                .expect("push file framing"),
            Self::CompanionPolicy => ottiri_core::companion_policy::MAX_COMPANION_POLICY_JSON_BYTES,
            // Standalone stores full proposal-predecessor and accepted histories.
            Self::StandaloneJournal => MAX_STORED_TOKEN_ARRAY_JSON_BYTES
                .checked_mul(2)
                .expect("journal histories")
                .checked_add(ottiri_core::companion_policy::MAX_COMPANION_POLICY_JSON_BYTES)
                .expect("journal metadata/proposal framing"),
        }
    }
}

pub(crate) fn read_private(
    path: &Path,
    kind: PrivateRingFile,
) -> io::Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
    let f = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(io::Error::other(format!(
                "{} is a symlink; refusing it",
                path.display()
            )))
        }
        Err(e) => return Err(e),
    };
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is owned by uid {}, not by us",
                path.display(),
                meta.uid()
            ),
        ));
    }
    if meta.mode() & 0o077 != 0 {
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let maximum = kind.maximum();
    if meta.len() > maximum as u64 {
        return Err(io::Error::other(
            "private Ring file exceeds stored-object bound",
        ));
    }
    // Sized up front, so no reallocation leaves a copy of a secret behind.
    let mut buf = zeroize::Zeroizing::new(Vec::with_capacity(meta.len() as usize + 1));
    (&f).take(maximum as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > maximum {
        return Err(io::Error::other(
            "private Ring file exceeds stored-object bound",
        ));
    }
    Ok(Some(buf))
}

/// Writes `bytes` to `path` atomically: an exclusive 0600 temp file with a unique name (never
/// following a symlink), synced, then renamed over `path`.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_private_inner(path, bytes, None)
}

fn write_private_inner(
    path: &Path,
    bytes: &[u8],
    roster_hook: Option<&super::TestHook>,
) -> io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    name.push(format!(
        ".{}.{}.{nanos}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    let tmp = PathBuf::from(name);
    let r = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if roster_hook
            .is_some_and(|hook| (hook.0)(uuid::Uuid::nil(), super::TestPoint::RingRosterTempSynced))
        {
            return Err(io::Error::other(
                "injected roster commit failure after temp sync",
            ));
        }
        fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// The files one identity reset moves aside, in this order.
const RESET_FILES: [&str; 5] = [
    "roster.json",
    "keys.json",
    "companion.json",
    // A finished standalone obligation belongs to the membership set aside.
    "standalone-adoption.json",
    // Rights across Hosts of the old Ring.
    super::peer_rights::FILE,
];
const RESET_OBLIGATION: &str = "reset-pending.json";

#[derive(Serialize, Deserialize)]
struct ResetObligation {
    stamp: u64,
}

#[cfg(test)]
static RESET_STOP_AFTER: Mutex<Option<usize>> = Mutex::new(None);

pub(crate) fn sync_dir(dir: &Path) -> Result<(), String> {
    fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Records, durably, that this Store's identity is being reset (temp, fsync, rename,
/// fsync of the directory). Under ring.lock.
fn write_reset_obligation(store: &Store, stamp: u64) -> Result<(), String> {
    let bytes = serde_json::to_vec(&ResetObligation { stamp }).map_err(|e| e.to_string())?;
    write_private(&store.dir.join(RESET_OBLIGATION), &bytes).map_err(|e| e.to_string())?;
    sync_dir(&store.dir)
}

/// Finishes an identity reset that a crash interrupted: every file still in place is moved
/// aside, then the obligation goes. `Ok(true)`: there was one. Run at Daemon start (before
/// the counterpart endpoint serves and before the Ring resumes) and by the registration
/// child, so the old keys are never used again.
pub(crate) fn complete_pending_reset(store: &Store) -> Result<bool, String> {
    complete_pending_reset_until(store, None)
}

fn complete_pending_reset_until(store: &Store, stop: Option<usize>) -> Result<bool, String> {
    let path = store.dir.join(RESET_OBLIGATION);
    let Some(bytes) = read_private(&path, PrivateRingFile::Keys).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let o: ResetObligation =
        serde_json::from_slice(&bytes).map_err(|e| format!("unreadable reset obligation: {e}"))?;
    for (n, name) in RESET_FILES.iter().enumerate() {
        if stop.is_some_and(|s| n >= s) {
            return Ok(true);
        }
        let from = store.dir.join(name);
        if fs::symlink_metadata(&from).is_err() {
            continue;
        }
        fs::rename(&from, store.dir.join(format!("{name}.removed-{}", o.stamp)))
            .map_err(|e| e.to_string())?;
        sync_dir(&store.dir)?;
    }
    fs::remove_file(&path).map_err(|e| e.to_string())?;
    sync_dir(&store.dir)?;
    Ok(true)
}

/// This Host's name for the Roster: `OTTIRI_MACHINE_NAME` when set (several test
/// machines on one host), else its hostname, cleaned up.
pub(crate) fn host_name() -> String {
    match std::env::var("OTTIRI_MACHINE_NAME") {
        Ok(name) if !name.trim().is_empty() => member_name(name.trim(), FALLBACK_NAME),
        _ => system_host_name(),
    }
}

fn system_host_name() -> String {
    let mut buf = [0u8; 256];
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    let raw = if r == 0 {
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    };
    member_name(&raw, FALLBACK_NAME)
}

/// A stopped or unreadable registration is still a binding, never headless permission.
pub(crate) fn companion_registered(dir: &Path) -> bool {
    !matches!(fs::symlink_metadata(dir.join("companion.json")), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// The files in the ring directory.
pub(crate) struct Store {
    pub dir: PathBuf,
}

/// What [`Store::save_chain`] settled on.
#[derive(Debug)]
pub(crate) struct Saved {
    /// The chain to trust from now on.
    pub trusted: RosterChain,
    /// The chain forked the stored one: refused, and `trusted` is the stored chain.
    pub conflict: Option<String>,
    /// `trusted` could not be written (it is in force all the same).
    pub write_error: Option<String>,
}

impl Saved {
    fn new(trusted: RosterChain, write_error: Option<String>) -> Saved {
        Saved {
            trusted,
            conflict: None,
            write_error,
        }
    }
}

/// `ring.lock`, held while it lives.
pub(crate) struct StoreLock(#[allow(dead_code)] fs::File);

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    /// Takes `ring.lock`, waiting for another process (or thread) that holds it. Never
    /// nested: every caller takes it once around one read-modify-write.
    fn open_lock(&self, name: &str) -> Result<fs::File, String> {
        self.ensure_dir().map_err(|e| e.to_string())?;
        let path = self.dir.join(name);
        let f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path);
        let f = f.map_err(|e| format!("cannot open {name}: {e}"))?;
        {
            let metadata = f.metadata().map_err(|e| e.to_string())?;
            if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
                return Err("foreign or nonregular Ring lock".into());
            }
            f.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())?;
        }
        Ok(f)
    }
    pub fn lock(&self) -> Result<StoreLock, String> {
        let file = self.open_lock("ring.lock")?;
        file.lock()
            .map_err(|e| format!("cannot take the ring lock: {e}"))?;
        Ok(StoreLock(file))
    }
    pub(super) fn lock_until(
        &self,
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<StoreLock, String> {
        budget.check().map_err(|e| e.to_string())?;
        let file = self.open_lock("ring.lock")?;
        loop {
            budget.check().map_err(|e| e.to_string())?;
            match file.try_lock() {
                Ok(()) => return Ok(StoreLock(file)),
                Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
                Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
            }
        }
    }
    fn offer_lock(&self) -> Result<StoreLock, String> {
        let file = self.open_lock("pair.lock")?;
        file.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => {
                "pair_running: another pair command is still open".into()
            }
            fs::TryLockError::Error(error) => error.to_string(),
        })?;
        Ok(StoreLock(file))
    }
    /// A nonblocking, process-lifetime admission lease. The Ring transaction lock is
    /// released before the offer waits for a person/network; process death closes it.
    pub(super) fn reserve_standalone_offer(
        &self,
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<StoreLock, String> {
        let offer = self.offer_lock()?;
        let _ring = self.lock_until(budget)?;
        self.refuse_registered_join()?;
        Ok(offer)
    }
    /// The offer lock if nobody holds it, `None` while another holder (a running `ottirid
    /// pair` command, or another open file in this process) does. flock semantics: a second
    /// open of the same file conflicts even inside one process.
    pub(crate) fn try_offer_lock(&self) -> Result<Option<StoreLock>, String> {
        let file = self.open_lock("pair.lock")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(StoreLock(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.to_string()),
        }
    }
    /// The raw offer lease a pair command holds, without its admission checks.
    #[cfg(test)]
    pub(crate) fn offer_lock_for_test(&self) -> Result<StoreLock, String> {
        self.offer_lock()
    }
    /// Called only while ring.lock is held; refuses instead of waiting for a live offer.
    pub(super) fn registration_admission(&self) -> Result<StoreLock, String> {
        self.offer_lock()
    }
    pub(crate) fn refuse_registered_join(&self) -> Result<(), String> {
        super::standalone_journal::refuse_unresolved_standalone(self)?;
        self.refuse_registered_binding()
    }
    pub(super) fn refuse_registered_binding(&self) -> Result<(), String> {
        if companion_registered(&self.dir) {
            return Err(
                "protected_counterpart_required: this computer pairs through its Ottiri app".into(),
            );
        }
        Ok(())
    }
    pub(super) fn keys_locked(&self) -> Result<DeviceKeys, String> {
        match self.load_keys()? {
            Some(keys) => Ok(keys),
            None => self.create_keys(),
        }
    }

    /// The stored keys, or new ones, under the lock: a key file another process wrote
    /// meanwhile is read, never replaced.
    pub fn load_or_create_keys(&self) -> Result<DeviceKeys, String> {
        if let Some(k) = self.load_keys()? {
            return Ok(k);
        }
        let _l = self.lock()?;
        match self.load_keys()? {
            Some(k) => Ok(k),
            None => self.create_keys(),
        }
    }

    fn keys_path(&self) -> PathBuf {
        self.dir.join("keys.json")
    }

    fn roster_path(&self) -> PathBuf {
        self.dir.join("roster.json")
    }

    pub(crate) fn ensure_dir(&self) -> io::Result<()> {
        ensure_private_dir(&self.dir)
    }

    /// The stored keys; `None` when there are none yet. An unreadable file is an error, never
    /// replaced: the keys are this Host's identity.
    pub fn load_keys(&self) -> Result<Option<DeviceKeys>, String> {
        if !self.dir.exists() {
            return Ok(None);
        }
        self.ensure_dir().map_err(|e| e.to_string())?;
        let p = self.keys_path();
        let Some(bytes) = read_private(&p, PrivateRingFile::Keys).map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let bad = || {
            format!(
                "{} is unreadable; move it away to make new keys",
                p.display()
            )
        };
        let f: KeysFile = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        if f.v != 1 {
            return Err(bad());
        }
        Ok(Some(DeviceKeys::from_seeds(
            &f.sign_seed.0,
            &f.noise_seed.0,
        )))
    }

    /// Only under the lock, after `load_keys` found none.
    fn create_keys(&self) -> Result<DeviceKeys, String> {
        self.ensure_dir().map_err(|e| e.to_string())?;
        if self.keys_path().exists() || fs::symlink_metadata(self.keys_path()).is_ok() {
            return Err(format!(
                "{} appeared while creating keys; refusing to replace it",
                self.keys_path().display()
            ));
        }
        let k = DeviceKeys::generate().map_err(|e| e.to_string())?;
        let (s, n) = k.seeds();
        let f = KeysFile {
            v: 1,
            sign_seed: SecretSeed::new(&s),
            noise_seed: SecretSeed::new(&n),
        };
        // Serialized into a buffer sized up front and wiped on drop.
        let mut json = zeroize::Zeroizing::new(Vec::with_capacity(512));
        serde_json::to_writer(&mut *json, &f).map_err(|e| e.to_string())?;
        write_private(&self.keys_path(), &json).map_err(|e| e.to_string())?;
        Ok(k)
    }

    /// The stored chain as it is: `Ok(None)` when there is none, `Err` when it is
    /// unreadable or does not verify.
    pub fn read_chain(&self) -> Result<Option<RosterChain>, String> {
        let p = self.roster_path();
        let Some(bytes) =
            read_private(&p, PrivateRingFile::RosterHistory).map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        serde_json::from_slice::<RosterFile>(&bytes)
            .map_err(|e| e.to_string())
            .and_then(|f| {
                if f.v != 1 {
                    return Err("unknown format".to_string());
                }
                RosterChain::from_tokens(&f.rosters).map_err(|e| e.to_string())
            })
            .map(Some)
    }

    /// The stored chain. An unreadable or unverifiable file is moved aside (under the lock)
    /// and logged: this Host is then in no Ring until a Desktop sends `ring.join` again.
    fn load_chain(&self) -> Option<RosterChain> {
        let p = self.roster_path();
        match read_private(&p, PrivateRingFile::RosterHistory) {
            Ok(Some(_)) => {}
            Ok(None) => return None,
            Err(e) => {
                crate::log!("ERROR", "cannot read {}: {e}", p.display());
                return None;
            }
        }
        let _l = match self.lock() {
            Ok(l) => l,
            Err(e) => {
                crate::log!("ERROR", "ring: {e}");
                return None;
            }
        };
        match self.read_chain() {
            Ok(c) => c,
            Err(e) => {
                let aside = p.with_extension(format!("json.bad-{}", super::registry::now_ms()));
                let _ = fs::rename(&p, &aside);
                crate::log!(
                    "ERROR",
                    "{} is invalid ({e}); moved to {}",
                    p.display(),
                    aside.display()
                );
                None
            }
        }
    }

    /// Settles `chain` against the store under the lock, and saves the result. For the same
    /// Ring the stored chain must accept `chain` by the chain rules
    /// ([`RosterChain::extended`]): versions it holds are skipped, so a newer stored head
    /// (another process saved it meanwhile) wins. A fork of the stored chain is a trust
    /// conflict: nothing is written and the stored chain stays the trusted one. Foreign Ring
    /// replacement requires Leave. A write that fails
    /// is reported apart: the settled chain is trusted all the same.
    pub fn save_chain(&self, chain: &RosterChain) -> Saved {
        let _l = match self.lock() {
            Ok(l) => l,
            Err(e) => return Saved::new(chain.clone(), Some(e)),
        };
        self.settle_locked(chain, None)
    }
    pub(super) fn save_join_chain(
        &self,
        chain: &RosterChain,
        effective_base: Option<&RosterChain>,
        origin: &JoinOrigin,
        budget: &ottiri_core::local_ipc::RequestBudget,
        hook: Option<&super::TestHook>,
    ) -> Result<Saved, String> {
        let _lock = self.lock_until(budget)?;
        match origin {
            #[cfg(test)]
            JoinOrigin::Test => {}
            JoinOrigin::Standalone { operation } => {
                super::standalone_journal::validate_standalone_install(self, operation, chain)?
            }
            JoinOrigin::Companion { operation } => {
                super::companion::validate_install_locked(self, operation, chain)?
            }
        }
        budget.check().map_err(|e| e.to_string())?;
        self.settle_accepted_locked(chain, effective_base, budget, hook)
    }

    /// `chain` has already been verified against the guarded effective owner. Any
    /// newer disk suffix must extend that effective ancestry BEFORE a write or adoption.
    fn settle_accepted_locked(
        &self,
        chain: &RosterChain,
        effective_base: Option<&RosterChain>,
        budget: &ottiri_core::local_ipc::RequestBudget,
        hook: Option<&super::TestHook>,
    ) -> Result<Saved, String> {
        let disk = match self.read_chain() {
            Ok(disk) => disk,
            // Keep an independently validated revocation in force even when the
            // private file is unavailable. Never label that as a durable receipt or
            // overwrite unreadable evidence with a guessed disk ancestry.
            Err(error) => return Ok(Saved::new(chain.clone(), Some(error))),
        };
        let next = match disk {
            Some(disk) if disk.ring_id() == chain.ring_id() => {
                // Establish disk authority from the guarded base first. A valid newer
                // disk wins a candidate fork, but a terminal-signed disk suffix cannot.
                let durable = match effective_base {
                    Some(base) => {
                        base.extended(disk.versions())
                            .map_err(|e| {
                                format!("effective accepted ancestry refuses durable suffix: {e}")
                            })?
                            .0
                    }
                    None => disk.clone(),
                };
                let merged = match durable.extended(chain.versions()) {
                    Ok((merged, _)) => merged,
                    Err(error) => {
                        return Ok(Saved {
                            trusted: durable,
                            conflict: Some(format!(
                                "the roster conflicts with the one stored here ({})",
                                error.as_code()
                            )),
                            write_error: None,
                        })
                    }
                };
                if merged.versions() == disk.versions() {
                    return Ok(Saved::new(merged, None));
                }
                merged
            }
            Some(_) => {
                return Err("leave_required: accepted install cannot replace a foreign Ring".into())
            }
            None => chain.clone(),
        };
        budget.check().map_err(|e| e.to_string())?;
        let error = self.write_chain_inner(&next, hook).err();
        Ok(Saved::new(next, error))
    }

    fn settle_locked(&self, chain: &RosterChain, hook: Option<&super::TestHook>) -> Saved {
        let next = match self.read_chain() {
            Ok(Some(disk)) if disk.ring_id() == chain.ring_id() => {
                match disk.extended(chain.versions()) {
                    Ok((merged, _)) if merged == disk => return Saved::new(disk, None),
                    Ok((merged, _)) => merged,
                    Err(e) => {
                        return Saved {
                            trusted: disk,
                            conflict: Some(format!(
                                "the roster conflicts with the one stored here ({})",
                                e.as_code()
                            )),
                            write_error: None,
                        }
                    }
                }
            }
            Ok(Some(disk)) => {
                return Saved {
                    trusted: disk,
                    conflict: Some("leave_required: this Host already retains another Ring".into()),
                    write_error: None,
                }
            }
            _ => chain.clone(),
        };
        let err = match hook {
            Some(hook) => self.write_chain_inner(&next, Some(hook)).err(),
            None => self.write_chain(&next).err(),
        };
        Saved::new(next, err)
    }

    /// Writes `chain` as it is; only with the lock held.
    pub fn write_chain(&self, chain: &RosterChain) -> Result<(), String> {
        self.write_chain_inner(chain, None)
    }
    fn write_chain_inner(
        &self,
        chain: &RosterChain,
        hook: Option<&super::TestHook>,
    ) -> Result<(), String> {
        self.ensure_dir().map_err(|e| e.to_string())?;
        let f = RosterFile {
            v: 1,
            rosters: chain
                .versions()
                .iter()
                .map(|r| r.token().to_string())
                .collect(),
        };
        let json = serde_json::to_vec(&f).map_err(|e| e.to_string())?;
        if hook.is_some_and(|hook| {
            (hook.0)(uuid::Uuid::nil(), super::TestPoint::BeforeRingRosterWrite)
        }) {
            return Err("injected roster write failure after prerequisite reads".into());
        }
        write_private_inner(&self.roster_path(), &json, hook).map_err(|e| e.to_string())
    }
}

struct Joined {
    connector: Arc<Connector>,
    /// The Noise sessions over this Connector: those members open to this Host (inbound)
    /// and those this Host opens to other Daemons (outbound, ADR-0012 Peers).
    pair: SessionPair,
}

/// Told every newly trusted chain with its adoption epoch (the push registrations prune
/// against it). The hook runs without the chain's lock, so calls can arrive out of order:
/// the epoch, taken under the lock, orders them, and a lower one is stale.
pub(crate) type HeadHook = Arc<dyn Fn(u64, &RosterChain) + Send + Sync>;

/// Told the Connector's newest chain after every roster callback: Peers follow it. Runs
/// without the chain's lock; calls may come out of order, so a hook only ever removes what a
/// chain no longer lists.
pub(crate) type MembersHook = Arc<dyn Fn(&RosterChain) + Send + Sync>;

/// The chain the store holds, shared with the Connector's callbacks.
struct Persist {
    admission: std::sync::OnceLock<std::sync::Weak<ownership::StoreAdmission>>,
    test_hook: std::sync::OnceLock<super::TestHook>,
    store: Store,
    chain: Mutex<Option<RosterChain>>,
    on_head: std::sync::OnceLock<HeadHook>,
    on_members: std::sync::OnceLock<MembersHook>,
    /// Bumped, with the chain's lock held, every time a chain is adopted.
    epoch: AtomicU64,
    /// The installed Connector's generation: bumped by every install, set-aside and stop.
    /// A retired Connector's callbacks (its generation is older) change nothing.
    gen: AtomicU64,
    /// Told when the membership is set aside (a reset, a removal): cross-Host authority
    /// ends with it.
    on_aside: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// The Ring a local Leave set aside (its id), while no chain is trusted.
    left: Mutex<Option<String>>,
}

impl Persist {
    /// The epoch of a chain being adopted now; only with the chain's lock held.
    fn adopt(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Tells the hook about `chain`, adopted at `epoch`; never with the chain's lock held.
    fn head_changed(&self, epoch: u64, chain: &RosterChain) {
        if let Some(h) = self.on_head.get() {
            h(epoch, chain);
        }
    }
}

impl Persist {
    /// A newer chain from the Relay: settled against the store first, then trusted in
    /// memory, handed to the Connector when the store had more (or held a conflicting
    /// fork, which is refused), and swept, all under the trusted chain's lock, which local
    /// joins hold for the same sequence. A chain not newer than the trusted one (a callback
    /// that lost the race to a local join) changes nothing.
    fn keep_newer(&self, chain: &RosterChain, connector: Option<&Connector>, pair: &SessionPair) {
        let _operation = if let Some(admission) = self.admission.get() {
            let Some(admission) = admission.upgrade() else {
                return;
            };
            let Ok(operation) = admission.admit() else {
                return;
            };
            Some(operation)
        } else {
            None
        };
        if let Some(hook) = self.test_hook.get() {
            // `true` drops the callback: a Daemon that never received this roster.
            if (hook.0)(uuid::Uuid::nil(), super::TestPoint::RosterCallbackAdmitted) {
                return;
            }
        }
        let mut cur = self.chain.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = cur.as_ref() {
            if c.ring_id() != chain.ring_id() || c.head().version() >= chain.head().version() {
                return;
            }
        } else if self
            .left
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|left| left == &chain.ring_id().to_string())
        {
            // A late callback of the Connector a local Leave retired must not resurrect
            // the Ring it left.
            return;
        }
        let saved = self.store.save_chain(chain);
        if let Some(e) = &saved.conflict {
            crate::log!("ERROR", "ring: refused a roster from the relay: {e}");
        }
        if let Some(e) = &saved.write_error {
            crate::log!("ERROR", "cannot save the Roster: {e}");
        }
        let trusted = saved.trusted;
        if &trusted != chain {
            if let Some(c) = connector {
                c.set_chain(trusted.clone());
            }
        }
        pair.sweep(trusted.head());
        *cur = Some(trusted.clone());
        let epoch = self.adopt();
        drop(cur);
        self.head_changed(epoch, &trusted);
    }
}

struct Events {
    persist: Arc<Persist>,
    /// The generation this Connector was installed under.
    gen: u64,
    pair: SessionPair,
    removal_signal: Arc<AtomicBool>,
    /// The Connector these events are of (set once it exists).
    connector: Arc<std::sync::OnceLock<std::sync::Weak<Connector>>>,
}

impl ConnectorEvents for Events {
    fn state(&self, s: &LinkState) {
        self.pair.state(s);
        match s {
            LinkState::Connected { limited } => {
                crate::log!("INFO", "ring: connected to the relay (limited: {limited})")
            }
            LinkState::Waiting { retry_in, error } => crate::log!(
                "INFO",
                "ring: relay connection failed ({error}); retrying in {retry_in:?}"
            ),
            LinkState::Stopped { error: Some(e) } => {
                crate::log!("WARN", "ring: no longer connecting: {e}")
            }
            LinkState::Connecting { .. } | LinkState::Stopped { error: None } => {}
        }
    }

    fn roster(&self, chain: &RosterChain) {
        // A Connector retired by a join, a reset or a stop: its view is not this Host's.
        let current = || self.persist.gen.load(Ordering::SeqCst) == self.gen;
        if !current() {
            return;
        }
        let c = self.connector.get().and_then(std::sync::Weak::upgrade);
        self.persist.keep_newer(chain, c.as_deref(), &self.pair);
        // The newest chain the Connector holds now, never a delayed older callback's.
        let effective = c.as_deref().map_or_else(|| chain.clone(), Connector::chain);
        self.pair.sweep(effective.head());
        if !current() {
            return;
        }
        if let Some(hook) = self.persist.on_members.get() {
            hook(&effective);
        }
    }

    fn presence(&self, key: SignKey, p: &MemberPresence) {
        self.pair.presence(key, p);
    }

    fn envelope(&self, from: SignKey, payload: Vec<u8>) {
        self.pair.envelope(from, &payload);
    }

    fn error(&self, code: &ErrorCode, to: Option<SignKey>) {
        self.pair.error(code, to);
    }

    fn removed(&self) {
        crate::log!(
            "INFO",
            "ring: the relay says this Host was removed; checking the signed history"
        );
        self.removal_signal.store(true, Ordering::Release);
    }
}

/// The Connector's lifecycle, under one lock: whether the Daemon is exiting, the installed
/// Connector, and those retiring. A Connector is installed only with this lock held and
/// `stopped` false, and `stop` drains under it, so none is installed after the drain.
#[derive(Default)]
struct Life {
    stopped: bool,
    joined: Option<Joined>,
    /// Connectors of a Ring this Host left for another, still saying goodbye.
    retiring: Vec<JoinHandle<()>>,
}

/// What [`Ring::check_removal`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemovalOutcome {
    NoMembership,
    SetAside,
    /// Still a member, and the signed head moved: reconnected at once.
    MemberChanged,
    /// Still a member at the same head: the caller reconnects with backoff.
    MemberSame,
}

pub(super) enum JoinOrigin {
    /// No operation to answer to: tests of the settlement itself.
    #[cfg(test)]
    Test,
    Standalone {
        operation: String,
    },
    Companion {
        operation: String,
    },
}

/// This Host's Ring membership.
pub(crate) struct Ring {
    test_hook: std::sync::OnceLock<super::TestHook>,
    persist: Arc<Persist>,
    keys: Mutex<Option<Arc<DeviceKeys>>>,
    life: Mutex<Life>,
    /// Builds each Connector's sessions and hands accepted ones to the Daemon.
    hub: super::relay_conn::Hub,
    name: String,
    backoff_unit: Duration,
    timeouts: RingTimeouts,
    /// Set by the Connector's `removed` report; taken by the maintenance loop.
    removal_signal: Arc<AtomicBool>,
    /// Test hook: runs in `join` between the `stopped` check and the install.
    #[cfg(test)]
    install_hook: Mutex<Option<Box<dyn Fn() + Send>>>,
    #[cfg(test)]
    effective_query_hook: Mutex<Option<Box<dyn Fn() + Send>>>,
}

fn link_json(s: &LinkState) -> (&'static str, Option<String>) {
    match s {
        LinkState::Connecting { .. } => ("connecting", None),
        LinkState::Connected { .. } => ("connected", None),
        LinkState::Waiting { error, .. } => ("waiting", Some(error.clone())),
        LinkState::Stopped { error } => ("stopped", error.clone()),
    }
}

impl Ring {
    pub fn new(
        dir: PathBuf,
        backoff_unit: Duration,
        timeouts: RingTimeouts,
        write_stall: Duration,
    ) -> Ring {
        Ring {
            test_hook: std::sync::OnceLock::new(),
            persist: Arc::new(Persist {
                admission: std::sync::OnceLock::new(),
                test_hook: std::sync::OnceLock::new(),
                store: Store { dir },
                chain: Mutex::new(None),
                on_head: std::sync::OnceLock::new(),
                on_members: std::sync::OnceLock::new(),
                epoch: AtomicU64::new(0),
                gen: AtomicU64::new(0),
                on_aside: std::sync::OnceLock::new(),
                left: Mutex::new(None),
            }),
            keys: Mutex::new(None),
            life: Mutex::new(Life::default()),
            hub: super::relay_conn::Hub::new(write_stall),
            name: host_name(),
            backoff_unit,
            timeouts,
            removal_signal: Arc::default(),
            #[cfg(test)]
            install_hook: Mutex::new(None),
            #[cfg(test)]
            effective_query_hook: Mutex::new(None),
        }
    }

    pub(super) fn set_test_hook(&self, hook: super::TestHook) {
        let _ = self.persist.test_hook.set(hook.clone());
        let _ = self.test_hook.set(hook);
    }

    pub(super) fn bind_store_admission(&self, admission: &Arc<ownership::StoreAdmission>) {
        let _ = self.persist.admission.set(Arc::downgrade(admission));
    }

    pub fn hub(&self) -> &super::relay_conn::Hub {
        &self.hub
    }

    /// Calls `f` with every new trusted head (and the stored one at `resume`). Set once,
    /// before `resume`.
    pub fn set_on_head(&self, f: HeadHook) {
        let _ = self.persist.on_head.set(f);
    }

    /// Calls `f` with the Connector's effective chain after every roster callback (see
    /// [`MembersHook`]). Set once, before `resume`.
    pub fn set_on_members(&self, f: MembersHook) {
        let _ = self.persist.on_members.set(f);
    }

    /// Calls `f` after the membership was set aside (reset, removal, expiry): every Peer
    /// link and every cross-Host right of the Ring left ends. Set once, before `resume`.
    pub fn set_on_aside(&self, f: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.persist.on_aside.set(f);
    }

    /// The chain this Host trusts, if it is in a Ring.
    pub(super) fn lock_trusted_chain_until<'a>(
        &'a self,
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<std::sync::MutexGuard<'a, Option<RosterChain>>, String> {
        budget.lock(&self.persist.chain).map_err(|e| e.to_string())
    }
    /// Read effective evidence under lifecycle -> cache -> Connector -> file order.
    /// Identity and evidence stay fixed through the local read/receipt; no network,
    /// session/event callback or join is allowed in the closure. Observations release
    /// Connector state before calling persistence, so no reverse cache lock is held.
    pub(super) fn with_effective_chain_until<T>(
        &self,
        budget: &ottiri_core::local_ipc::RequestBudget,
        read: impl FnOnce(Option<RosterChain>) -> Result<T, String>,
    ) -> Result<T, String> {
        let life = budget.lock(&self.life).map_err(|e| e.to_string())?;
        if life.stopped {
            return Err("Daemon Ring is stopping".into());
        }
        let cached = self.lock_trusted_chain_until(budget)?;
        // Keep the read guard through the local file comparison/receipt so an owner
        // observation cannot become effective halfway through that transaction.
        let owner_guard = if let Some(joined) = &life.joined {
            Some(loop {
                budget.check().map_err(|e| e.to_string())?;
                if let Some(guard) = joined.connector.try_accepted_install() {
                    break guard;
                }
                std::thread::yield_now();
            })
        } else {
            None
        };
        let mut effective = cached.clone();
        if let Some(guard) = &owner_guard {
            let owner = guard.current();
            effective = Some(match effective {
                Some(chain) => {
                    chain
                        .extended(owner.versions())
                        .map_err(|e| e.to_string())?
                        .0
                }
                None => owner.clone(),
            });
        }
        budget.check().map_err(|e| e.to_string())?;
        #[cfg(test)]
        if let Some(hook) = self.effective_query_hook.lock().unwrap().as_ref() {
            hook();
        }
        let result = read(effective);
        drop(owner_guard);
        result
    }

    /// Unit-test coordination at the guarded local-read boundary; never authority.
    #[cfg(test)]
    // Used only by the Unix-only adoption reconciliation tests.
    pub(super) fn set_effective_query_hook(&self, hook: Box<dyn Fn() + Send>) {
        *self.effective_query_hook.lock().unwrap() = Some(hook);
    }

    pub(super) fn standalone_installed_before_journal(&self) {
        if let Some(hook) = self.test_hook.get() {
            (hook.0)(
                uuid::Uuid::nil(),
                super::TestPoint::StandaloneInstalledBeforeJournal,
            );
        }
    }

    pub(super) fn standalone_store(&self) -> &Store {
        &self.persist.store
    }

    /// The established order is runtime chain, then ring.lock. Never hold a file lock
    /// while waiting for the chain owner (including a paused ordinary Host commit).
    pub(super) fn standalone_transaction<T>(
        &self,
        budget: &ottiri_core::local_ipc::RequestBudget,
        change: impl FnOnce(&Store) -> Result<T, String>,
    ) -> Result<T, String> {
        let live = self.lock_trusted_chain_until(budget)?;
        let store = &self.persist.store;
        let _lock = store.lock_until(budget)?;
        store.refuse_registered_join()?;
        if live.is_some() || super::companion::trusted(store)?.is_some() {
            return Err("leave_required: standalone adoption requires an unpaired Daemon".into());
        }
        budget.check().map_err(|e| e.to_string())?;
        change(store)
    }

    /// Sets this Daemon's membership aside, under the lifecycle, runtime-chain and
    /// ring.lock order. `check` validates the registration and refuses while a counterpart
    /// or standalone operation is open (the caller defers and retries).
    ///
    /// A durable, cached or Connector chain that still lists this Daemon (it missed the
    /// removal while offline) is accepted only with `evidence`: a verified extension of that
    /// same chain whose head lists no key of this Daemon's unit and retires the unit. The settled removal is written, `retire` durably retires
    /// the last installation authority, then `roster.json` is renamed aside
    /// (`roster.json.removed-<ms>`).
    ///
    /// The identity rotates: `keys.json` and the
    /// registration `companion.json` are renamed aside too, so the next Descriptor makes new
    /// keys and the Desktop registers again. The cached chain is dropped and the Connector
    /// retired. Terminals keep running.
    pub(super) fn set_aside(
        &self,
        budget: &ottiri_core::local_ipc::RequestBudget,
        evidence: Option<&RosterChain>,
        check: impl FnOnce(&Store, &DeviceKeys) -> Result<(), String>,
        retire: impl FnOnce(&Store) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut life = budget.lock(&self.life).map_err(|e| e.to_string())?;
        if life.stopped {
            return Err("Daemon Ring is stopping".into());
        }
        let mut cached = self.lock_trusted_chain_until(budget)?;
        let owner = match &life.joined {
            Some(joined) => Some(loop {
                budget.check().map_err(|e| e.to_string())?;
                if let Some(guard) = joined.connector.try_accepted_install() {
                    break guard.current().clone();
                }
                std::thread::yield_now();
            }),
            None => None,
        };
        let store = &self.persist.store;
        let _lock = store.lock_until(budget)?;
        let keys = store.load_keys()?.ok_or("retained Daemon keys missing")?;
        check(store, &keys)?;
        let durable = super::companion::trusted(store)?;
        // Every retained view that still authorizes this Daemon must be superseded by the
        // evidence; the merged removal is what is settled.
        let mut settled: Option<RosterChain> = None;
        for chain in [durable.as_ref(), cached.as_ref(), owner.as_ref()]
            .into_iter()
            .flatten()
            .filter(|chain| is_daemon_member(chain, &keys))
        {
            let evidence =
                evidence.ok_or("not_removed: this Host is still a member of its Ring")?;
            let merged = removal_extension(chain, evidence, &keys.sign_key())?;
            if settled
                .as_ref()
                .is_none_or(|s| merged.head().version() > s.head().version())
            {
                settled = Some(merged);
            }
        }
        budget.check().map_err(|e| e.to_string())?;
        retire(store)?;
        if let (Some(settled), Some(_)) = (&settled, &durable) {
            // The aside file keeps the verified removal, not the stale membership.
            store.write_chain(settled)?;
        }
        // Durable first: the reset obligation is written before the first rename,
        // and startup finishes an interrupted reset before anything can use the old keys.
        write_reset_obligation(store, super::registry::now_ms())?;
        #[cfg(test)]
        if let Some(stop) = *RESET_STOP_AFTER.lock().unwrap() {
            complete_pending_reset_until(store, Some(stop))?;
            return Err("test: reset interrupted".into());
        }
        complete_pending_reset(store)?;
        if let Some(ring) = durable
            .as_ref()
            .or(cached.as_ref())
            .or(owner.as_ref())
            .map(|c| c.ring_id().to_string())
        {
            *self.persist.left.lock().unwrap_or_else(|e| e.into_inner()) = Some(ring);
        }
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *cached = None;
        self.persist.adopt();
        self.persist.gen.fetch_add(1, Ordering::SeqCst);
        let retired = life.joined.take();
        drop(cached);
        drop(life);
        if let Some(old) = retired {
            old.pair.stop();
            old.connector.stop(ByeReason::quit());
        }
        if let Some(f) = self.persist.on_aside.get() {
            f();
        }
        crate::log!(
            "INFO",
            "ring: membership set aside; this Host is in no Ring"
        );
        Ok(())
    }

    /// The Connector stopped on the Relay's word that this Host was removed: the removal
    /// check runs from the maintenance loop.
    pub(super) fn take_removal_signal(&self) -> bool {
        self.removal_signal.swap(false, Ordering::AcqRel)
    }

    /// Lets a stopped Connector dial again (after the removal check found this Host still a
    /// member).
    pub(super) fn kick_connector(&self) {
        if let Some(j) = self.lock_life().joined.as_ref() {
            j.connector.kick();
        }
    }

    /// Ask the Relay, as a (possibly former) member, for the signed history. Removed: the
    /// membership is set aside (deferred with an `Err("busy: …")` while a counterpart or
    /// standalone operation is open). Still a member: the newer chain is kept and the
    /// Connector kicked, even when the head is unchanged. The Relay's word alone never
    /// sets anything aside.
    pub(super) fn check_removal(
        &self,
        budget: &ottiri_core::local_ipc::RequestBudget,
        check: impl FnOnce(&Store, &DeviceKeys) -> Result<(), String>,
        retire: impl FnOnce(&Store) -> Result<(), String>,
    ) -> Result<RemovalOutcome, String> {
        let Some(chain) = self.trusted_chain() else {
            return Ok(RemovalOutcome::NoMembership);
        };
        let Some(keys) = self.keys(false)? else {
            return Ok(RemovalOutcome::NoMembership);
        };
        // What this check is about, captured now: the identity and its unit.
        let captured = keys.sign_key();
        let unit = chain.versions().iter().rev().find_map(|h| {
            h.roster()
                .membership
                .unit_for(&captured)
                .map(|u| u.id.clone())
        });
        let signer: Arc<dyn ottiri_protocol::ring::Signer> = keys.clone();
        match ottiri_protocol::ring::relay::check_removal(
            &chain,
            signer,
            None,
            self.timeouts.connect,
        )
        .map_err(|e| e.to_string())?
        {
            ottiri_protocol::ring::relay::RemovalCheck::Removed(evidence) => {
                // Delayed evidence is discarded unless it still concerns this identity and
                // unit and extends the chain stored now.
                let fenced = |store: &Store, keys: &DeviceKeys| -> Result<(), String> {
                    let refuse = |why: &str| Err(format!("removal evidence discarded: {why}"));
                    if keys.sign_key() != captured {
                        return refuse("this Host's identity changed");
                    }
                    let Some(durable) = super::companion::trusted(store)? else {
                        return refuse("no stored membership any more");
                    };
                    let Ok((merged, _)) = durable.extended(evidence.versions()) else {
                        return refuse("it does not extend the stored chain");
                    };
                    let retired = &merged.head().roster().membership.retired;
                    if merged.member(&captured).is_some()
                        || unit.as_ref().is_none_or(|u| !retired.contains(u))
                    {
                        return refuse("it does not remove this Host's unit");
                    }
                    check(store, keys)
                };
                self.set_aside(budget, Some(&evidence), fenced, retire)?;
                Ok(RemovalOutcome::SetAside)
            }
            ottiri_protocol::ring::relay::RemovalCheck::Member(newer) => {
                let joined = self
                    .lock_life()
                    .joined
                    .as_ref()
                    .map(|j| (j.connector.clone(), j.pair.clone()));
                let same = newer.head() == chain.head();
                if let Some((connector, pair)) = joined {
                    self.persist.keep_newer(&newer, Some(&connector), &pair);
                    if !same {
                        connector.kick();
                    }
                }
                Ok(if same {
                    RemovalOutcome::MemberSame
                } else {
                    RemovalOutcome::MemberChanged
                })
            }
        }
    }

    /// Signs `msg` for a Ring-administration request to the local Desktop:
    /// this Host's Ring device sign key, the signature, and the trusted Ring's id. `Err`
    /// while this Host is in no Ring or has no keys.
    pub fn sign_ring_admin(
        &self,
        msg: &dyn Fn(&str) -> Vec<u8>,
    ) -> Result<(String, String, String), String> {
        let chain = self.trusted_chain().ok_or("this Host is in no Ring")?;
        let keys = self.keys(false)?.ok_or("this Host has no Ring keys")?;
        let ring = chain.ring_id().to_string();
        let mut bytes = msg(&ring);
        let sig = ottiri_protocol::ring::Signer::sign(&*keys, &bytes).map_err(|e| e.to_string());
        ottiri_protocol::ring_admin::wipe(&mut bytes);
        let sig = ottiri_protocol::ring::Signature::from_bytes(sig?);
        Ok((keys.sign_key().to_string(), sig.to_string(), ring))
    }

    pub fn trusted_chain(&self) -> Option<RosterChain> {
        self.persist
            .chain
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// What a push goes through: the Connector, this Host's keys and the trusted chain;
    /// `None` while no Connector runs.
    pub fn push_link(&self) -> Option<(Arc<Connector>, Arc<DeviceKeys>, RosterChain)> {
        let connector = self.lock_life().joined.as_ref()?.connector.clone();
        let keys = self
            .keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        Some((connector, keys, self.trusted_chain()?))
    }

    /// What a Peer dial goes through (ADR-0012): the Connector, its session pair and its
    /// chain; `None` while no Connector runs.
    pub fn peer_link(&self) -> Option<(Arc<Connector>, SessionPair, RosterChain)> {
        let (connector, pair) = {
            let life = self.lock_life();
            let j = life.joined.as_ref()?;
            (j.connector.clone(), j.pair.clone())
        };
        let chain = connector.chain();
        Some((connector, pair, chain))
    }

    /// At start: rejoin the stored Ring, if this Host is a member of it.
    pub fn resume(&self) {
        match complete_pending_reset(&self.persist.store) {
            Ok(true) => crate::log!("INFO", "ring: finished an interrupted identity reset"),
            Ok(false) => {}
            Err(e) => crate::log!("ERROR", "ring: cannot finish an identity reset: {e}"),
        }
        let keys = match self.persist.store.load_keys() {
            Ok(Some(k)) => Arc::new(k),
            Ok(None) => return,
            Err(e) => {
                crate::log!("ERROR", "ring: {e}");
                return;
            }
        };
        *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = Some(keys.clone());
        let Some(chain) = self.persist.store.load_chain() else {
            return;
        };
        let epoch = {
            let mut cur = self.persist.chain.lock().unwrap_or_else(|e| e.into_inner());
            *cur = Some(chain.clone());
            self.persist.adopt()
        };
        self.persist.head_changed(epoch, &chain);
        // A stored chain that no longer authorizes this Host is set aside at start; a busy
        // counterpart or standalone operation defers that to the maintenance loop.
        if !is_daemon_member(&chain, &keys) {
            let budget = ottiri_core::local_ipc::RequestBudget::for_operation(
                Instant::now() + Duration::from_secs(10),
                Arc::new(AtomicBool::new(false)),
            );
            if let Err(e) = self.set_aside(
                &budget,
                None,
                super::companion::idle_for_set_aside,
                super::companion::retire_for_set_aside,
            ) {
                crate::log!("INFO", "ring: removed membership not set aside yet: {e}");
                self.removal_signal.store(true, Ordering::Release);
            }
            return;
        }
        if let Err(e) = refuse_relay(&chain) {
            crate::log!("ERROR", "ring: not connecting: {e}");
            return;
        }
        let mut life = self.lock_life();
        if let Err(e) = self.install(&mut life, chain, keys) {
            crate::log!("ERROR", "ring: cannot start the relay connection: {e}");
        }
    }

    fn keys(&self, create: bool) -> Result<Option<Arc<DeviceKeys>>, String> {
        let mut g = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            let k = if create {
                Some(self.persist.store.load_or_create_keys()?)
            } else {
                self.persist.store.load_keys()?
            };
            *g = k.map(Arc::new);
        }
        Ok(g.clone())
    }

    fn lock_life(&self) -> std::sync::MutexGuard<'_, Life> {
        self.life.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Installs a Connector for `chain`, retiring the one installed (it says goodbye on a
    /// thread of its own, joined by `stop`). Only with the lifecycle lock held.
    fn install(
        &self,
        life: &mut Life,
        chain: RosterChain,
        keys: Arc<DeviceKeys>,
    ) -> Result<(), String> {
        if life.stopped {
            return Err("ottirid is exiting".into());
        }
        if let Some(old) = life.joined.take() {
            old.pair.stop();
            match std::thread::Builder::new()
                .name("ring-leave".into())
                .spawn({
                    let c = old.connector.clone();
                    move || c.stop(ByeReason::quit())
                }) {
                Ok(h) => life.retiring.push(h),
                // No thread: retire it here (bounded by the connect timeout).
                Err(_) => old.connector.stop(ByeReason::quit()),
            }
        }
        let gen = self.persist.gen.fetch_add(1, Ordering::SeqCst) + 1;
        let pair = self.hub.pair(keys.clone());
        let mut client = RingClientConfig::new(chain, keys);
        client.timeouts = self.timeouts;
        let mut cfg = ConnectorConfig::new(client);
        cfg.backoff_unit = self.backoff_unit;
        let slot: Arc<std::sync::OnceLock<std::sync::Weak<Connector>>> = Arc::default();
        let c = Connector::start(
            cfg,
            Arc::new(Events {
                persist: self.persist.clone(),
                gen,
                pair: pair.clone(),
                removal_signal: self.removal_signal.clone(),
                connector: slot.clone(),
            }),
        )
        .map_err(|e| e.to_string())?;
        let connector = Arc::new(c);
        let _ = slot.set(Arc::downgrade(&connector));
        pair.attach(&connector);
        life.joined = Some(Joined { connector, pair });
        Ok(())
    }

    /// This Host's sign key as the Roster encodes it, when it has keys (none are made here).
    pub fn sign_key_if_any(&self) -> Option<String> {
        let k = self.keys(false).ok()??;
        serde_json::to_value(k.sign_key())
            .ok()?
            .as_str()
            .map(str::to_string)
    }

    /// `ring.identity`: the public keys (made on first use), the name, and the membership.
    pub fn identity(&self) -> Result<Value, String> {
        let keys = self.keys(true)?.ok_or("no keys")?;
        let chain = self
            .persist
            .chain
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let state = self
            .lock_life()
            .joined
            .as_ref()
            .map(|j| j.connector.state());
        let ring = match (chain, state) {
            (Some(c), Some(s)) => {
                let (state, error) = link_json(&s);
                let mut r = json!({
                    "ringId": c.ring_id(),
                    "version": c.head().version(),
                    "relayUrl": c.head().roster().relay_url,
                    "state": state,
                });
                if let Some(e) = error {
                    r["error"] = json!(e);
                }
                r
            }
            _ => Value::Null,
        };
        Ok(json!({
            "signKey": keys.sign_key(),
            "noiseKey": keys.noise_key(),
            "name": self.name,
            "ring": ring,
        }))
    }

    /// Settles `tokens` as an accepted install does, with no operation behind it.
    #[cfg(test)]
    pub(super) fn join_for_test(&self, tokens: &[String]) -> Result<Value, String> {
        let budget = ottiri_core::local_ipc::RequestBudget::for_operation(
            Instant::now() + self.timeouts.request,
            Arc::new(AtomicBool::new(false)),
        );
        self.join_for_test_until(tokens, &budget)
    }
    #[cfg(test)]
    pub(super) fn join_for_test_until(
        &self,
        tokens: &[String],
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<Value, String> {
        self.join_inner(tokens, JoinOrigin::Test, budget)
    }

    pub(super) fn join_accepted_standalone(
        &self,
        tokens: &[String],
        operation: &str,
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<Value, String> {
        self.join_inner(
            tokens,
            JoinOrigin::Standalone {
                operation: operation.into(),
            },
            budget,
        )
    }
    pub(super) fn join_accepted_companion(
        &self,
        tokens: &[String],
        operation: &str,
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<Value, String> {
        self.join_inner(
            tokens,
            JoinOrigin::Companion {
                operation: operation.into(),
            },
            budget,
        )
    }
    /// Trusts `tokens` (a whole chain from version 1) and connects.
    fn join_inner(
        &self,
        tokens: &[String],
        origin: JoinOrigin,
        budget: &ottiri_core::local_ipc::RequestBudget,
    ) -> Result<Value, String> {
        budget.check().map_err(|e| e.to_string())?;
        let refused = |e: RosterError| format!("roster refused: {}", e.as_code());
        let chain = RosterChain::from_tokens(tokens).map_err(refused)?;
        refuse_relay(&chain)?;
        let keys = {
            let mut cached = budget.lock(&self.keys).map_err(|e| e.to_string())?;
            if cached.is_none() {
                *cached = self.persist.store.load_keys()?.map(Arc::new);
            }
            cached.clone()
        }
        .ok_or("no retained Daemon identity")?;
        if !is_daemon_member(&chain, &keys) {
            return Err("not a member of this Roster".into());
        }
        // The lifecycle lock for the whole commit and install (never taken by the Connector's
        // callbacks), then the persisted chain's: the Connector's own saves wait.
        let mut life = budget.lock(&self.life).map_err(|e| e.to_string())?;
        if life.stopped {
            return Err("ottirid is exiting".into());
        }
        #[cfg(test)]
        if let Some(h) = self.install_hook.lock().unwrap().as_ref() {
            h();
        }
        let mut cur = budget
            .lock(&self.persist.chain)
            .map_err(|e| e.to_string())?;
        let owner = life.joined.as_ref().map(|j| j.connector.clone());
        // The earlier lifecycle/cache locks serialize all file -> Connector paths in
        // this Ring. Owner callbacks drop Connector state before taking the cache lock.
        let install_guard = if let Some(owner) = &owner {
            Some(loop {
                budget.check().map_err(|e| e.to_string())?;
                if let Some(guard) = owner.try_accepted_install() {
                    break guard;
                }
                std::thread::yield_now();
            })
        } else {
            None
        };
        let current = match (&install_guard, cur.as_ref()) {
            (Some(guard), Some(cached)) => Some(guard.extend(cached).map_err(|e| e.to_string())?),
            (Some(guard), None) => Some(guard.current().clone()),
            (None, cached) => cached.cloned(),
        };
        // A standalone Daemon whose unit the approver retired in this same approval is
        // regrouped into the Computer the counterpart consented to: the accepted chain
        // (verified against the counterpart obligation before this call) extends the
        // retained one and authorizes this Daemon again.
        let regroup = matches!(origin, JoinOrigin::Companion { .. })
            && is_daemon_member(&chain, &keys)
            && current
                .as_ref()
                .is_some_and(|c| c.extended(chain.versions()).is_ok());
        if current.as_ref().is_some_and(|c| {
            c.ring_id() != chain.ring_id() || (!is_daemon_member(c, &keys) && !regroup)
        }) {
            return Err(
                "leave_required: retained foreign or terminal membership cannot be replaced".into(),
            );
        }
        let same_ring = current
            .as_ref()
            .is_some_and(|c| c.ring_id() == chain.ring_id());
        let next = match current.as_ref() {
            Some(c) if same_ring => {
                let (merged, a) = c.extended(chain.versions()).map_err(refused)?;
                if a.added == 0 && chain.head().version() < c.head().version() {
                    return Err(refused(RosterError::Stale));
                }
                merged
            }
            _ => chain,
        };
        // Settled against the store first (under ring.lock): a newer stored head wins, and a
        // fork of the stored chain is refused, leaving the established trust in force.
        let saved = self.persist.store.save_join_chain(
            &next,
            current.as_ref(),
            &origin,
            budget,
            self.test_hook.get(),
        )?;
        let trusted = saved.trusted;
        // Settlement may already have changed disk, or produced an unsaved removal
        // that must rule now. Report budget failure only after coherent enforcement.
        let committed = match install_guard
            .map(|guard| guard.commit(&trusted))
            .transpose()
        {
            Ok(committed) => committed,
            Err(error) => {
                // The same guarded ancestry was verified before settlement, so this
                // is an invariant failure. Never return with the old owner live.
                *cur = Some(trusted.clone());
                let epoch = self.persist.adopt();
                life.stopped = true;
                let failed = life.joined.take();
                drop(cur);
                drop(life);
                if let Some(failed) = failed {
                    failed.pair.stop();
                    failed.connector.stop(ByeReason::quit());
                }
                self.persist.head_changed(epoch, &trusted);
                return Err(format!(
                    "accepted state application failed; Ring owner stopped: {error}"
                ));
            }
        };
        // The guard is now released; no session callback runs under Connector state.
        // Then in force at once, whether or not the write succeeded: in memory, in the
        // Connector (whose head new handshakes are checked against), and in the sweep.
        // An existing guarded owner always uses the non-fallible same-Ring branch;
        // initial Connector creation below has no old authority to leave running.
        let same_ring = current
            .as_ref()
            .is_some_and(|c| c.ring_id() == trusted.ring_id());
        let moved = cur.as_ref() != Some(&trusted);
        *cur = Some(trusted.clone());
        let epoch = moved.then(|| self.persist.adopt());
        match life.joined.as_ref() {
            Some(j) if same_ring => {
                if committed.is_none() {
                    if moved {
                        j.connector.set_chain(trusted.clone());
                    } else {
                        j.connector.kick();
                    }
                }
                j.pair.sweep(trusted.head());
            }
            // Another Ring (or none): replace the Connector.
            _ => self.install(&mut life, trusted.clone(), keys)?,
        }
        drop(cur);
        drop(life);
        if let Some(committed) = committed {
            committed.finish();
        }
        if let Some(epoch) = epoch {
            self.persist.head_changed(epoch, &trusted);
        }
        if let Some(e) = saved.conflict {
            crate::log!("ERROR", "ring: refused a roster: {e}");
            return Err(format!("roster refused: {e}"));
        }
        if let Some(e) = saved.write_error {
            crate::log!(
                "ERROR",
                "ring: the new roster is in force but not saved: {e}"
            );
            return Err(format!(
                "the roster is in force but could not be saved: {e}"
            ));
        }
        budget.check().map_err(|e| e.to_string())?;
        let version = trusted.head().version();
        Ok(json!({ "version": version }))
    }

    /// Exiting: say goodbye with `reason`. Waits for the Relay (bounded by the connect and
    /// goodbye timeouts). No connector starts afterwards.
    pub fn stop(&self, reason: ByeReason) {
        let (joined, retiring) = {
            let mut life = self.lock_life();
            life.stopped = true;
            self.persist.gen.fetch_add(1, Ordering::SeqCst);
            (life.joined.take(), std::mem::take(&mut life.retiring))
        };
        if let Some(j) = joined {
            j.pair.stop();
            j.connector.stop(reason);
        }
        for h in retiring {
            let _ = h.join();
        }
    }
}

/// `evidence` as removal proof for `retained`: the same Ring, a verified extension of the
/// retained ancestry (every successor signed and authorized by the chain rules), whose
/// head authorizes neither this Daemon nor its registered Desktop and which
/// retires the unit that held this Daemon. Returns the merged chain.
fn removal_extension(
    retained: &RosterChain,
    evidence: &RosterChain,
    daemon: &SignKey,
) -> Result<RosterChain, String> {
    if evidence.ring_id() != retained.ring_id() {
        return Err("removal evidence is for another Ring".into());
    }
    let (merged, _) = retained
        .extended(evidence.versions())
        .map_err(|e| format!("removal evidence does not extend retained membership: {e}"))?;
    // Every key of the unit that held this Daemon (a standalone Daemon, or a Computer's
    // Desktop and Daemon) must be gone.
    let unit_keys = retained
        .head()
        .roster()
        .membership
        .unit_for(daemon)
        .map(|u| u.members.clone())
        .unwrap_or_else(|| vec![*daemon]);
    if merged.head().version() <= retained.head().version()
        || merged.member(daemon).is_some()
        || unit_keys.iter().any(|k| merged.member(k).is_some())
    {
        return Err("removal evidence does not remove this Computer".into());
    }
    let unit = retained.head().roster().membership.unit_for(daemon);
    let retired = &merged.head().roster().membership.retired;
    if unit.is_some_and(|u| !retired.contains(&u.id)) {
        return Err("removal evidence does not retire this Computer".into());
    }
    Ok(merged)
}

pub(crate) fn is_daemon_member(chain: &RosterChain, keys: &DeviceKeys) -> bool {
    chain
        .member(&keys.sign_key())
        .is_some_and(|m| m.role == Role::Daemon)
}

/// The Daemon's background membership upkeep: the removal check after the Connector
/// reported a refusal or close as removed (retried with backoff from 5 s to 5 min, and
/// deferred while a counterpart or standalone operation is open), and, on Unix, the
/// automatic reconcile of an unfinished standalone `ottirid pair` (backoff 1 s to 60 s):
/// installed when enrolled, ended when not a member once its code expired.
pub(crate) fn start_membership_maintenance(d: &Arc<super::registry::Daemon>) {
    let weak = Arc::downgrade(d);
    let _ = std::thread::Builder::new()
        .name("ring-maintenance".into())
        .spawn(move || {
            let mut removal_at: Option<Instant> = None;
            let mut removal_delay = Duration::from_secs(5);
            let mut kick_at: Option<Instant> = None;
            let mut member_delay = Duration::from_secs(5);
            let mut standalone_at = Instant::now();
            let mut standalone_delay = Duration::from_secs(1);
            // The standalone journal as it was when the last step found nothing to do: a
            // new or changed obligation (a pair command that ended unresolved) is looked at
            // on the next tick instead of after the idle minute.
            let mut standalone_idle: Option<Option<std::time::SystemTime>> = None;
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let Some(d) = weak.upgrade() else { return };
                if d.exiting.load(Ordering::Acquire) || d.stopping.load(Ordering::Acquire) {
                    return;
                }
                let now = Instant::now();
                if d.ring.take_removal_signal() && removal_at.is_none() {
                    removal_at = Some(now);
                }
                if kick_at.is_some_and(|at| now >= at) {
                    kick_at = None;
                    d.ring.kick_connector();
                }
                if removal_at.is_some_and(|at| now >= at) {
                    let budget = ottiri_core::local_ipc::RequestBudget::for_operation(
                        now + Duration::from_secs(30),
                        Arc::new(AtomicBool::new(false)),
                    );
                    match d.ring.check_removal(
                        &budget,
                        super::companion::idle_for_set_aside,
                        super::companion::retire_for_set_aside,
                    ) {
                        Ok(RemovalOutcome::MemberSame) => {
                            // The Relay refused but the signed head did not move: reconnect
                            // with backoff, never in a tight loop.
                            removal_at = None;
                            kick_at = Some(now + member_delay);
                            member_delay = (member_delay * 2).min(Duration::from_secs(300));
                        }
                        Ok(outcome) => {
                            removal_at = None;
                            removal_delay = Duration::from_secs(5);
                            if outcome != RemovalOutcome::MemberSame {
                                member_delay = Duration::from_secs(5);
                            }
                        }
                        // An operation is open: look again soon (it ends by itself).
                        Err(e) if e.starts_with("busy:") => {
                            removal_at = Some(now + Duration::from_secs(1));
                        }
                        Err(e) => {
                            crate::log!(
                                "INFO",
                                "ring: removal check: {e}; retrying in {removal_delay:?}"
                            );
                            removal_at = Some(now + removal_delay);
                            removal_delay = (removal_delay * 2).min(Duration::from_secs(300));
                        }
                    }
                }
                let journal = || {
                    fs::metadata(d.cfg.paths.ring_dir.join("standalone-adoption.json"))
                        .and_then(|m| m.modified())
                        .ok()
                };
                if now >= standalone_at || standalone_idle.is_some_and(|seen| seen != journal()) {
                    let seen = journal();
                    standalone_idle = None;
                    // Never a ServerHandle here: dropping one shuts the Daemon down.
                    let handle = super::adoption::Standalone { d: &d };
                    match maintain_standalone(&handle) {
                        Ok(true) => {
                            standalone_delay = Duration::from_secs(1);
                            standalone_at = now + Duration::from_secs(60);
                            standalone_idle = Some(seen);
                        }
                        // A pair command is still running: look again soon, no backoff.
                        Err(e) if e == STANDALONE_PENDING => {
                            standalone_at = now + Duration::from_secs(1);
                        }
                        // Not enrolled (yet) while the code is valid: the approver may
                        // still publish. Look again soon, without growing the backoff.
                        Err(e) if e == STANDALONE_NOT_YET => {
                            standalone_at = now + standalone_delay.min(Duration::from_secs(5));
                        }
                        Ok(false) | Err(_) => {
                            standalone_at = now + standalone_delay;
                            standalone_delay = (standalone_delay * 2).min(Duration::from_secs(60));
                        }
                    }
                }
            }
        });
}

pub(super) const STANDALONE_PENDING: &str = "pending: the pair command still owns its obligation";
pub(super) const STANDALONE_NOT_YET: &str =
    "waiting: the standalone obligation is not enrolled yet and its code is still valid";

/// One automatic step for an unfinished standalone obligation. `Ok(true)`: nothing left.
fn maintain_standalone(handle: &super::adoption::Standalone<'_>) -> Result<bool, String> {
    maintain_standalone_with(handle, || handle.reconcile_standalone_adoption())
}

/// [`maintain_standalone`] with the reconcile step given (tests observe without a Relay).
///
/// The obligation belongs to the `ottirid pair` command while it holds the offer lock;
/// a free lock means that command has exited, and the step runs at once instead of
/// waiting for the code to expire (expiry stays the upper bound). The step itself holds
/// the lock, so no new command can start in the middle of it. A Daemon handler the exited
/// command had already started (its accepted install) may still overlap: both are fenced by
/// journal equality and the runtime chain, never by this lock alone.
pub(super) fn maintain_standalone_with(
    handle: &super::adoption::Standalone<'_>,
    reconcile: impl FnOnce() -> Result<super::adoption::StandaloneRecoveryStatus, String>,
) -> Result<bool, String> {
    use super::adoption::StandaloneRecoveryState as S;
    let Some(status) = handle.standalone_adoption_status()? else {
        return Ok(true);
    };
    // Idle ticks never probe the lock, so they never collide with a new pair command.
    if status.state == S::Installed {
        return Ok(true);
    }
    let expired = |expires_at: u64| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            >= expires_at
    };
    let store = Store::new(handle.d.cfg.paths.ring_dir.clone());
    let _offer = match store.try_offer_lock()? {
        Some(guard) => Some(guard),
        // A pair command still running owns its obligation: never compete with it (its
        // own journal writes would see a changed record).
        None if !expired(status.expires_at) => return Err(STANDALONE_PENDING.into()),
        None => None,
    };
    let Some(status) = handle.standalone_adoption_status()? else {
        return Ok(true);
    };
    if status.state == S::Installed {
        return Ok(true);
    }
    if let Some(hook) = &handle.d.cfg.test_hook {
        if (hook.0)(
            uuid::Uuid::nil(),
            super::TestPoint::StandaloneMaintenanceActs,
        ) {
            return Err(STANDALONE_PENDING.into());
        }
    }
    let expired = || expired(status.expires_at);
    match status.state {
        S::Installed => Ok(true),
        S::Terminal => {
            abandon_standalone(handle, &status.operation)?;
            Ok(true)
        }
        S::ReconciliationRequired | S::AcceptedInstalling => {
            match reconcile() {
                Ok(s) if s.state == S::Installed => Ok(true),
                Ok(s) if s.state == S::Terminal => {
                    abandon_standalone(handle, &s.operation)?;
                    Ok(true)
                }
                Ok(_) => Ok(false),
                Err(e)
                    if expired()
                        && ["not_member", "bad_signature", "removed", "no_roster"]
                            .iter()
                            .any(|c| e.contains(c)) =>
                {
                    abandon_standalone(handle, &status.operation)?;
                    Ok(true)
                }
                // Before expiry "not a member" means not approved yet (or the answer was
                // lost): never abandon, and do not back off as for a failure.
                Err(e)
                    if !expired() && ["not_member", "no_roster"].iter().any(|c| e.contains(c)) =>
                {
                    Err(STANDALONE_NOT_YET.into())
                }
                Err(e) => Err(e),
            }
        }
    }
}

/// The standalone obligation never enrolled (or was removed): its journal is renamed
/// aside so a new pair command or registration can start.
fn abandon_standalone(
    handle: &super::adoption::Standalone<'_>,
    operation: &str,
) -> Result<(), String> {
    let store = Store::new(handle.d.cfg.paths.ring_dir.clone());
    let budget = ottiri_core::local_ipc::RequestBudget::for_operation(
        Instant::now() + Duration::from_secs(5),
        Arc::new(AtomicBool::new(false)),
    );
    let _lock = store.lock_until(&budget)?;
    let path = store.dir.join("standalone-adoption.json");
    if fs::symlink_metadata(&path).is_err() {
        return Ok(());
    }
    fs::rename(
        &path,
        store.dir.join(format!(
            "standalone-adoption.json.abandoned-{}",
            super::registry::now_ms()
        )),
    )
    .map_err(|e| e.to_string())?;
    crate::log!(
        "INFO",
        "ring: standalone pairing {operation} ended without membership"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ottiri_protocol::ring::{testing, SignedRoster};

    #[test]
    fn interrupted_identity_reset_is_finished_and_old_keys_never_return() {
        for stop in 0..RESET_FILES.len() {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::new(dir.path().join("ring"));
            store.ensure_dir().unwrap();
            let old = store.load_or_create_keys().unwrap();
            for name in [
                "roster.json",
                "companion.json",
                "standalone-adoption.json",
                // Rights across Hosts go with the reset.
                super::super::peer_rights::FILE,
            ] {
                write_private(&store.dir.join(name), b"{}").unwrap();
            }
            write_reset_obligation(&store, 7).unwrap();
            // The crash: only the first `stop` files were moved.
            complete_pending_reset_until(&store, Some(stop)).unwrap();
            assert!(store.dir.join(RESET_OBLIGATION).exists(), "cut {stop}");
            // Startup finishes it before anything reads the keys.
            assert!(complete_pending_reset(&store).unwrap());
            assert!(!store.dir.join(RESET_OBLIGATION).exists());
            for name in RESET_FILES {
                assert!(!store.dir.join(name).exists(), "{name} after cut {stop}");
                assert!(store.dir.join(format!("{name}.removed-7")).exists());
            }
            assert!(
                store.load_keys().unwrap().is_none(),
                "old keys gone at cut {stop}"
            );
            let new = store.load_or_create_keys().unwrap();
            assert_ne!(
                new.sign_key(),
                old.sign_key(),
                "a new identity at cut {stop}"
            );
            assert!(!complete_pending_reset(&store).unwrap(), "idempotent");
        }
    }
    use std::os::unix::fs::symlink;

    /// A Ring of another computer (version 1) that takes `daemon` in (version 2), then a phone
    /// per version, `count` versions in all.
    fn ring_with(daemon: &DeviceKeys, count: usize) -> (DeviceKeys, Vec<SignedRoster>) {
        let new = || DeviceKeys::generate().unwrap();
        let desk = new();
        // Nothing listens there; the Relay plays no part.
        let mut v = vec![testing::computer("ws://127.0.0.1:9", 1, &desk, &new())];
        v.push(testing::enroll(
            &v[0],
            &desk,
            2,
            &[("h", Role::Daemon, daemon)],
        ));
        while v.len() < count {
            let head = v.last().unwrap();
            v.push(testing::enroll_other(head, &desk, head.version() + 1));
        }
        (desk, v)
    }
    fn chain(v: &[SignedRoster]) -> RosterChain {
        RosterChain::from_chain(v.to_vec()).unwrap()
    }
    fn tokens(v: &[SignedRoster]) -> Vec<String> {
        v.iter().map(|r| r.token().to_string()).collect()
    }
    fn test_ring(dir: PathBuf) -> (Ring, DeviceKeys) {
        let ring = Ring::new(
            dir,
            Duration::from_millis(10),
            RingTimeouts {
                connect: Duration::from_millis(300),
                ..Default::default()
            },
            Duration::from_secs(5),
        );
        ring.identity().unwrap();
        let keys = ring.persist.store.load_keys().unwrap().unwrap();
        (ring, keys)
    }

    #[test]
    fn a_long_roster_history_survives_a_restart_exactly() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path().join("ring"));
        let daemon = store.load_or_create_keys().unwrap();
        let (_, v) = ring_with(&daemon, 40);
        {
            let _lock = store.lock().unwrap();
            store.write_chain(&chain(&v)).unwrap();
        }
        let bytes = fs::read(store.roster_path()).unwrap();
        // The loader `Ring::resume` uses.
        let restarted = Store::new(temp.path().join("ring"));
        assert!(restarted.load_chain().unwrap() == chain(&v));
        assert_eq!(fs::read(restarted.roster_path()).unwrap(), bytes);
        assert!(!fs::read_dir(&restarted.dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".bad-")));
    }

    /// An install spends its one budget across the locks it waits for, writes nothing once it
    /// is spent, and releases every lock.
    #[test]
    fn an_install_that_waits_too_long_changes_nothing() {
        let home = tempfile::tempdir().unwrap();
        let (ring, keys) = test_ring(home.path().join("ring"));
        let (_, v) = ring_with(&keys, 3);
        ring.join_for_test(&tokens(&v[..2])).unwrap();
        let before = fs::read(ring.persist.store.roster_path()).unwrap();
        let budget = || {
            ottiri_core::local_ipc::RequestBudget::for_operation(
                Instant::now() + Duration::from_millis(60),
                Arc::new(AtomicBool::new(false)),
            )
        };
        let install = || ring.join_for_test_until(&tokens(&v), &budget());
        {
            let _life = ring.lock_life();
            let error = install().unwrap_err();
            assert!(error.contains("deadline"), "{error}");
        }
        let file = ring.persist.store.lock().unwrap();
        let error = install().unwrap_err();
        assert!(error.contains("deadline"), "{error}");
        assert_eq!(fs::read(ring.persist.store.roster_path()).unwrap(), before);
        assert!(ring.life.try_lock().is_ok());
        assert!(ring.persist.chain.try_lock().is_ok());
        let owner = ring.lock_life().joined.as_ref().unwrap().connector.clone();
        // The connector itself holds it for a moment at each attempt to reach the Relay.
        let end = Instant::now() + Duration::from_secs(30);
        while owner.try_accepted_install().is_none() {
            if Instant::now() >= end {
                // Ending the Ring would wait for the same lock.
                std::mem::forget((ring, owner));
                panic!("the owner's chain stays locked");
            }
            std::thread::yield_now();
        }
        drop(file);
        ring.stop(ByeReason::quit());
    }

    #[test]
    fn stored_object_bounds_cover_histories_and_reject_each_sparse_oversize() {
        let temp = tempfile::tempdir().unwrap();
        for kind in [
            PrivateRingFile::Keys,
            PrivateRingFile::RosterHistory,
            PrivateRingFile::PushRegistrations,
            PrivateRingFile::CompanionPolicy,
            PrivateRingFile::StandaloneJournal,
        ] {
            let path = temp.path().join("object.json");
            let file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            let limit = kind.maximum();
            file.set_len(limit as u64 + 1).unwrap();
            assert!(read_private(&path, kind).is_err());
            assert_eq!(fs::metadata(&path).unwrap().len(), limit as u64 + 1);
        }
        let history = PrivateRingFile::RosterHistory.maximum();
        assert!(history > ottiri_protocol::frame::MAX_FRAME_LEN as usize);
        assert!(
            PrivateRingFile::StandaloneJournal.maximum() >= 2 * MAX_STORED_TOKEN_ARRAY_JSON_BYTES
        );
        assert!(PrivateRingFile::Keys.maximum() < 1024);
        assert!(PrivateRingFile::PushRegistrations.maximum() < 1024 * 1024);
        assert_eq!(
            PrivateRingFile::CompanionPolicy.maximum(),
            ottiri_core::companion_policy::MAX_COMPANION_POLICY_JSON_BYTES
        );
    }
    #[test]
    fn private_ring_file_size_bound_rejects_sparse_oversize_before_allocation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("keys.json");
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        let length = PrivateRingFile::Keys.maximum() as u64 + 1;
        file.set_len(length).unwrap();
        assert!(read_private(&path, PrivateRingFile::Keys).is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), length);
    }
    #[test]
    fn private_files_refuse_symlinks_and_tighten_modes() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("keys.json");
        write_private(&p, b"x").unwrap();
        assert_eq!(fs::metadata(&p).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            read_private(&p, PrivateRingFile::Keys)
                .unwrap()
                .as_deref()
                .map(|v| v.as_slice()),
            Some(&b"x"[..])
        );
        assert_eq!(fs::metadata(&p).unwrap().mode() & 0o777, 0o600);
        let link = t.path().join("link.json");
        symlink(&p, &link).unwrap();
        assert!(read_private(&link, PrivateRingFile::Keys).is_err());
        assert_eq!(
            read_private(&t.path().join("none"), PrivateRingFile::Keys).unwrap(),
            None
        );
        // Only the target is left: no temp files.
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2);
    }

    #[test]
    fn effective_chain_query_bounds_lifecycle_chain_and_file_admission() {
        use std::sync::atomic::AtomicBool;
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let ring = Ring::new(
            dir.path().join("ring"),
            Duration::from_millis(10),
            RingTimeouts::default(),
            Duration::from_secs(5),
        );
        let budget = || {
            ottiri_core::local_ipc::RequestBudget::for_operation(
                Instant::now() + Duration::from_millis(30),
                Arc::new(AtomicBool::new(false)),
            )
        };
        let life = ring.lock_life();
        let error = ring
            .with_effective_chain_until(&budget(), |_| Ok(()))
            .unwrap_err();
        assert!(error.contains("deadline"));
        drop(life);
        let cached = ring.persist.chain.lock().unwrap();
        let error = ring
            .with_effective_chain_until(&budget(), |_| Ok(()))
            .unwrap_err();
        assert!(error.contains("deadline"));
        drop(cached);
        let _file = ring.persist.store.lock().unwrap();
        let budget = budget();
        let error = ring
            .with_effective_chain_until(&budget, |_| {
                let _file = ring.persist.store.lock_until(&budget)?;
                Ok(())
            })
            .unwrap_err();
        assert!(error.contains("deadline"));
        assert!(ring.life.try_lock().is_ok());
        assert!(ring.persist.chain.try_lock().is_ok());
    }

    /// A `join` that passed the `stopped` check installs under the lifecycle lock; a `stop`
    /// arriving meanwhile drains after it, so nothing stays installed.
    #[test]
    fn join_racing_stop_never_leaves_a_connector_installed() {
        use std::sync::mpsc;
        let t = tempfile::tempdir().unwrap();
        let (ring, keys) = test_ring(t.path().join("ring"));
        let ring = Arc::new(ring);
        let (_, v) = ring_with(&keys, 2);
        let joined = tokens(&v);

        let (at_boundary, wait_boundary) = mpsc::channel();
        *ring.install_hook.lock().unwrap() = Some(Box::new(move || {
            let _ = at_boundary.send(());
            std::thread::sleep(Duration::from_millis(150));
        }));
        let r = ring.clone();
        let joiner = std::thread::spawn(move || r.join_for_test(&joined));
        wait_boundary.recv().unwrap();
        // Stop while the join sits between its check and its install.
        let r = ring.clone();
        let stopper = std::thread::spawn(move || r.stop(ByeReason::quit()));
        assert!(
            joiner.join().unwrap().is_ok(),
            "the join was already past the check"
        );
        stopper.join().unwrap();
        let life = ring.lock_life();
        assert!(life.stopped);
        assert!(life.joined.is_none(), "drained after the install");
        assert!(life.retiring.is_empty());
        drop(life);
        // And a join after the drain is refused.
        *ring.install_hook.lock().unwrap() = None;
        assert_eq!(
            ring.join_for_test(&tokens(&v)).unwrap_err(),
            "ottirid is exiting"
        );
    }

    /// `serve` (`ring.identity`) and `ottirid pair` making this Host's keys at the same
    /// time: one set is created and both use it.
    #[test]
    fn simultaneous_first_use_makes_one_identity() {
        for _ in 0..5 {
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("ring");
            let ring = Arc::new(Ring::new(
                dir.clone(),
                Duration::from_millis(10),
                RingTimeouts::default(),
                Duration::from_secs(5),
            ));
            let barrier = Arc::new(std::sync::Barrier::new(5));
            let mut hs = Vec::new();
            for i in 0..5 {
                let (ring, dir, b) = (ring.clone(), dir.clone(), barrier.clone());
                hs.push(std::thread::spawn(move || {
                    b.wait();
                    if i == 0 {
                        ring.identity().unwrap()["signKey"]
                            .as_str()
                            .unwrap()
                            .to_string()
                    } else {
                        Store::new(dir)
                            .load_or_create_keys()
                            .unwrap()
                            .sign_key()
                            .to_b64()
                    }
                }));
            }
            let keys: Vec<String> = hs.into_iter().map(|h| h.join().unwrap()).collect();
            assert!(keys.iter().all(|k| *k == keys[0]), "{keys:?}");
            let on_disk = Store::new(dir)
                .load_keys()
                .unwrap()
                .unwrap()
                .sign_key()
                .to_b64();
            assert_eq!(on_disk, keys[0]);
        }
    }

    /// `ottirid pair` and `serve` storing chains of one Ring in turn: the store only ever
    /// moves forward along the chain, a fork is refused (and the verified head still rules
    /// in memory), and what is trusted in memory follows the store's newer head.
    #[test]
    fn interleaved_stores_never_roll_back_or_fork() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ring");
        let (ring, keys) = test_ring(dir.clone());
        let (desk, v) = ring_with(&keys, 5);
        let upto = |n: usize| chain(&v[..n]);
        let store = Store::new(dir.clone());
        assert_eq!(ring.join_for_test(&tokens(&v[..2])).unwrap()["version"], 2);
        // `ottirid pair` stores v4; `serve` then joins v3: the store keeps v4, and so does
        // the trusted chain in memory.
        {
            let _l = store.lock().unwrap();
            store.write_chain(&upto(4)).unwrap();
        }
        assert_eq!(ring.join_for_test(&tokens(&v[..3])).unwrap()["version"], 4);
        assert_eq!(store.read_chain().unwrap().unwrap(), upto(4));
        assert_eq!(store.save_chain(&upto(2)).trusted, upto(4));
        // A fork of a higher version: refused by the store, which keeps its chain.
        let mut fv = v[..4].to_vec();
        fv.push(testing::enroll_other(&v[3], &desk, 9));
        let forked = chain(&fv);
        {
            let _l = store.lock().unwrap();
            store.write_chain(&upto(5)).unwrap();
        }
        let s5 = store.save_chain(&forked);
        assert!(s5.conflict.is_some());
        assert_eq!(s5.trusted, upto(5));
        assert_eq!(store.read_chain().unwrap().unwrap(), upto(5));
        // `serve` handed the fork: refused, and the established v5 is what is in force.
        let e = ring.join_for_test(&tokens(&fv)).unwrap_err();
        assert!(e.contains("conflicts"), "{e}");
        assert_eq!(store.read_chain().unwrap().unwrap(), upto(5));
        assert_eq!(ring.identity().unwrap()["ring"]["version"], 5);
        // Another Ring requires an explicit Leave.
        let (_, foreign) = ring_with(&keys, 2);
        let other_ring = chain(&foreign);
        assert!(ring
            .join_for_test(&tokens(&foreign))
            .unwrap_err()
            .starts_with("leave_required:"));
        let refused = store.save_chain(&other_ring);
        assert!(refused
            .conflict
            .as_ref()
            .is_some_and(|e| e.starts_with("leave_required:")));
        assert_eq!(store.read_chain().unwrap().unwrap(), upto(5));
        assert_eq!(ring.identity().unwrap()["ring"]["version"], 5);
        ring.stop(ByeReason::quit());
    }

    /// A Relay callback that lost the race to an install (it carries an older head)
    /// changes nothing: the Connector keeps the joined head.
    #[test]
    fn a_stale_relay_callback_never_rolls_the_connector_back() {
        let t = tempfile::tempdir().unwrap();
        let (ring, keys) = test_ring(t.path().join("ring"));
        let (_, v) = ring_with(&keys, 3);
        let upto = |n: usize| chain(&v[..n]);
        assert_eq!(ring.join_for_test(&tokens(&v)).unwrap()["version"], 3);
        let (connector, pair) = {
            let life = ring.lock_life();
            let j = life.joined.as_ref().unwrap();
            (j.connector.clone(), j.pair.clone())
        };
        // The callback of the older head arrives after the join.
        ring.persist.keep_newer(&upto(2), Some(&connector), &pair);
        assert_eq!(connector.chain(), upto(3));
        assert_eq!(
            ring.persist.chain.lock().unwrap().as_ref().unwrap(),
            &upto(3)
        );
        ring.stop(ByeReason::quit());
    }

    #[test]
    fn host_name_is_a_valid_member_name() {
        let n = host_name();
        assert!(!n.is_empty() && n.len() <= 64);
    }
}

#[cfg(test)]
#[path = "ring_properties.rs"]
mod properties;
