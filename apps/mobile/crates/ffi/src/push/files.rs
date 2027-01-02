//! The push directory: what the push opener (the Android push service, the iOS
//! Notification Service Extension) reads and writes. On Android `noBackupFilesDir/ottiri-push`;
//! on iOS the App Group container's `ottiri-push`. Both are excluded from backups.
//!
//! - `push.json`: the push snapshot, written only by the app (the Ring core):
//!   `{v, ringId, generation, seals, daemons, texts, lost?}`. `generation` names the
//!   enrollment the seals belong to (random, never reused); `seals` are the wrapped seal
//!   secrets, newest first (at most two); `daemons` are the `daemon` members of the trusted
//!   head (`{signKey, noiseKey, name}`); `texts` the notification templates from the app's
//!   strings. `lost`: the opener found the replay state gone and dropped every seal.
//! - `seen.json`: `{v, generation, highest: {"<hostSignKey>": seq}}`, the highest `seq`
//!   accepted per Daemon, written only by the opener (and reset by the app when it commits a
//!   new seal after a loss). Its `generation` must be the snapshot's: anything else means the
//!   replay state is lost.
//! - `taps.json`: `{v, generation, taps: {"<handle>": {host, terminal, atMs}}}`, what a
//!   notification's tap may open: a notification carries only the random handle.
//! - `members.json`: `{v, daemons}`, the `daemon` members of the trusted head, written by the
//!   app on every Roster change before the head is used, without waiting for the lock (an
//!   atomic rename; when the write fails the file is removed). The opener trusts a sender
//!   only when both this file and `push.json` list it: a snapshot update that is still
//!   pending (the lock busy, a failed write) never leaves a removed Host trusted.
//! - `.lock`: flock'd by every reader that commits and every writer. Never deleted (Forget
//!   wipes the other files under it), so a lock is always the same file.
//!
//! Every write is atomic (`store::write_atomic`). Nothing here is conversation text beyond
//! what a notification shows.

use crate::store::{write_atomic, VaultBlob};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const PUSH_FILE: &str = "push.json";
pub const SEEN_FILE: &str = "seen.json";
pub const TAPS_FILE: &str = "taps.json";
pub const MEMBERS_FILE: &str = "members.json";
pub const LOCK_FILE: &str = ".lock";

/// The most tap handles kept (the newest win).
pub const MAX_TAPS: usize = 64;

/// The notification templates, from the app's `strings.ts`. `{agent}`, `{project}`,
/// `{title}`, `{count}` and `{host}` are filled in by the opener.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Texts {
    pub needs_you: String,
    pub finished: String,
    pub body: String,
    pub body_with_title: String,
    pub more_need_you: String,
    #[serde(default = "default_more")]
    pub more: String,
    pub public_title: String,
    pub public_body: String,
    pub dropped: String,
    pub channel_needs_you: String,
    pub channel_finished: String,
    /// Written by current apps: an older snapshot opens `asks-access` with the
    /// English default ([`DEFAULT_ASKS_ACCESS`], [`DEFAULT_CHANNEL_ASKS_ACCESS`]).
    #[serde(default = "default_asks_access")]
    pub asks_access: String,
    #[serde(default = "default_channel_asks_access")]
    pub channel_asks_access: String,
    pub agent_claude: String,
    pub agent_codex: String,
}

/// The title of an `asks-access` notification when the snapshot has none.
pub const DEFAULT_ASKS_ACCESS: &str = "{agent} asks for access";
/// Its Android channel's name when the snapshot has none.
pub const DEFAULT_CHANNEL_ASKS_ACCESS: &str = "Access requests";

fn default_more() -> String {
    "{count} more on {host}".into()
}

fn default_asks_access() -> String {
    DEFAULT_ASKS_ACCESS.into()
}

fn default_channel_asks_access() -> String {
    DEFAULT_CHANNEL_ASKS_ACCESS.into()
}

/// One seal secret, wrapped by the seal vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seal {
    /// The seal key (b64u X25519 public key) the Daemons seal to.
    pub key: String,
    pub vault: VaultBlob,
    pub created_at_ms: u64,
    /// The Hosts (b64u sign keys) whose Daemon accepted a registration with this key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acked_by: Vec<String>,
}

/// A `daemon` member of the trusted head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonEntry {
    pub sign_key: String,
    pub noise_key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushFile {
    pub v: u32,
    pub ring_id: String,
    pub generation: String,
    /// Newest first.
    pub seals: Vec<Seal>,
    pub daemons: Vec<DaemonEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texts: Option<Texts>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
    /// The user does not want to see what agents write in a notification.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_words: bool,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenFile {
    pub v: u32,
    pub generation: String,
    pub highest: BTreeMap<String, u64>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MembersFile {
    pub v: u32,
    pub daemons: Vec<DaemonEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TapEntry {
    pub host: String,
    pub terminal: String,
    pub at_ms: u64,
    /// The push's status (`needs-you`, `finished`, `asks-access`): where the tap goes. Empty
    /// in a table written before it was kept (the Chat View).
    #[serde(default)]
    pub status: String,
    /// What it told: a tap says that the user saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TapsFile {
    pub v: u32,
    pub generation: String,
    pub taps: BTreeMap<String, TapEntry>,
}

/// What reading `seen.json` gave.
#[derive(Debug, Clone, PartialEq)]
pub enum SeenRead {
    Missing,
    Unreadable,
    Ok(SeenFile),
}

/// The push directory. Cheap to clone.
#[derive(Debug, Clone)]
pub struct PushDir {
    dir: PathBuf,
}

/// The push directory's lock; released when dropped.
pub struct PushLock {
    _file: File,
}

/// Why the lock was not taken.
#[derive(Debug)]
pub enum LockError {
    /// Another holder kept it past the timeout.
    Busy,
    Io(io::Error),
}

impl PushDir {
    pub fn new(dir: impl Into<PathBuf>) -> PushDir {
        PushDir { dir: dir.into() }
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Creates the directory (0700).
    pub fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    /// Takes the lock, waiting at most `timeout` (bounded: the extension has a budget).
    pub fn lock(&self, timeout: Duration) -> Result<PushLock, LockError> {
        self.ensure().map_err(LockError::Io)?;
        let f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.file(LOCK_FILE))
            .map_err(LockError::Io)?;
        let deadline = Instant::now() + timeout;
        loop {
            match try_flock(&f) {
                Ok(true) => return Ok(PushLock { _file: f }),
                Ok(false) => {}
                Err(e) => return Err(LockError::Io(e)),
            }
            if Instant::now() >= deadline {
                return Err(LockError::Busy);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The snapshot; `Ok(None)` when there is none, `Err` when it cannot be read.
    pub fn load_push(&self) -> Result<Option<PushFile>, String> {
        match fs::read(self.file(PUSH_FILE)) {
            Ok(b) => {
                let f: PushFile = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
                if f.v != 1 {
                    return Err("push.json: unsupported version".into());
                }
                Ok(Some(f))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save_push(&self, _lock: &PushLock, f: &PushFile) -> io::Result<()> {
        let bytes = serde_json::to_vec(f).map_err(io::Error::other)?;
        write_atomic(&self.file(PUSH_FILE), &bytes)
    }

    pub fn load_seen(&self) -> SeenRead {
        match fs::read(self.file(SEEN_FILE)) {
            Ok(b) => match serde_json::from_slice::<SeenFile>(&b) {
                Ok(s) if s.v == 1 => SeenRead::Ok(s),
                _ => SeenRead::Unreadable,
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => SeenRead::Missing,
            Err(_) => SeenRead::Unreadable,
        }
    }

    pub fn save_seen(&self, _lock: &PushLock, s: &SeenFile) -> io::Result<()> {
        let bytes = serde_json::to_vec(s).map_err(io::Error::other)?;
        write_atomic(&self.file(SEEN_FILE), &bytes)
    }

    /// The tap table; a missing or unreadable one is empty.
    pub fn load_taps(&self) -> TapsFile {
        fs::read(self.file(TAPS_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<TapsFile>(&b).ok())
            .filter(|t| t.v == 1)
            .unwrap_or_default()
    }

    pub fn save_taps(&self, _lock: &PushLock, t: &TapsFile) -> io::Result<()> {
        let bytes = serde_json::to_vec(t).map_err(io::Error::other)?;
        write_atomic(&self.file(TAPS_FILE), &bytes)
    }

    /// The head's `daemon` members; `None` when missing or unreadable (trust nobody).
    pub fn load_members(&self) -> Option<Vec<DaemonEntry>> {
        let b = fs::read(self.file(MEMBERS_FILE)).ok()?;
        serde_json::from_slice::<MembersFile>(&b)
            .ok()
            .filter(|m| m.v == 1)
            .map(|m| m.daemons)
    }

    /// Writes the head's members (no lock: one atomic rename). On failure the file is
    /// removed, so nobody is trusted until the next write succeeds; `false` then.
    pub fn publish_members(&self, daemons: &[DaemonEntry]) -> bool {
        let ok = self.ensure().is_ok()
            && serde_json::to_vec(&MembersFile {
                v: 1,
                daemons: daemons.to_vec(),
            })
            .ok()
            .is_some_and(|b| self.write_private(MEMBERS_FILE, &b).is_ok());
        if !ok {
            let _ = fs::remove_file(self.file(MEMBERS_FILE));
        }
        ok
    }

    /// `name` written atomically through a temporary file of this writer's own (never one
    /// another writer shares): fsync, rename, fsync of the directory.
    fn write_private(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let tmp = self.file(&format!(".{name}.{}.tmp", random_id(8)));
        let r = (|| {
            let mut o = OpenOptions::new();
            o.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let mut f = o.open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            fs::rename(&tmp, self.file(name))?;
            if let Ok(d) = File::open(&self.dir) {
                let _ = d.sync_all();
            }
            Ok(())
        })();
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r
    }

    /// Removes the snapshot, the replay state, the members and the tap table (Forget, or
    /// push turned off), under the lock; the lock file stays.
    pub fn wipe(&self, _lock: &PushLock) -> io::Result<()> {
        for f in [PUSH_FILE, SEEN_FILE, TAPS_FILE, MEMBERS_FILE] {
            match fs::remove_file(self.file(f)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        if let Ok(d) = File::open(&self.dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }
}

/// `Ok(true)`: taken; `Ok(false)`: held by someone else.
#[cfg(unix)]
fn try_flock(f: &File) -> io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: a valid descriptor owned by `f`.
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if r == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(false)
    } else {
        Err(e)
    }
}

#[cfg(not(unix))]
fn try_flock(f: &File) -> io::Result<bool> {
    Ok(f.try_lock().is_ok())
}

/// A random id (hex), for a generation or a tap handle.
pub fn random_id(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    // A failing system RNG leaves zeros: a handle that guesses nothing more than it did.
    let _ = getrandom::getrandom(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// tempfile is a dev-dependency of the host builds only.
#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn push_file() -> PushFile {
        PushFile {
            v: 1,
            ring_id: "ring".into(),
            generation: "g1".into(),
            seals: vec![],
            daemons: vec![],
            texts: None,
            lost: false,
            hide_words: false,
            other: Default::default(),
        }
    }

    #[test]
    fn push_json_roundtrip_keeps_unknown_fields() {
        let d = tempfile::tempdir().unwrap();
        let pd = PushDir::new(d.path());
        pd.ensure().unwrap();
        fs::write(
            d.path().join(PUSH_FILE),
            r#"{"v":1,"ringId":"r","generation":"g","seals":[{"key":"k","vault":{"alg":"a","blob":"b"},"createdAtMs":1,"later":true}],"daemons":[],"future":{"x":1}}"#,
        )
        .unwrap();
        let mut f = pd.load_push().unwrap().unwrap();
        assert_eq!(f.seals[0].key, "k");
        f.ring_id = "r2".into();
        let l = pd.lock(Duration::from_secs(1)).unwrap();
        pd.save_push(&l, &f).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(d.path().join(PUSH_FILE)).unwrap()).unwrap();
        assert_eq!(v["future"], serde_json::json!({"x": 1}));
        assert_eq!(v["ringId"], "r2");
        assert!(v.get("lost").is_none());
        // Another version: not read.
        fs::write(d.path().join(PUSH_FILE), r#"{"v":2}"#).unwrap();
        assert!(pd.load_push().is_err());
    }

    #[test]
    fn seen_update_is_atomic_under_lock() {
        let d = tempfile::tempdir().unwrap();
        let pd = Arc::new(PushDir::new(d.path()));
        pd.ensure().unwrap();
        {
            let l = pd.lock(Duration::from_secs(1)).unwrap();
            pd.save_seen(
                &l,
                &SeenFile {
                    v: 1,
                    generation: "g".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        // Each thread raises the value under the lock with read, check, write: nothing is
        // lost, the result is the largest.
        let threads: Vec<_> = (1..=8u64)
            .map(|i| {
                let pd = pd.clone();
                std::thread::spawn(move || {
                    for k in 0..20u64 {
                        let l = pd.lock(Duration::from_secs(10)).unwrap();
                        let SeenRead::Ok(mut s) = pd.load_seen() else {
                            panic!("seen.json unreadable")
                        };
                        let n = s.highest.entry("h".into()).or_insert(0);
                        let mine = i * 1000 + k;
                        if mine > *n {
                            *n = mine;
                        }
                        let c = s.highest.entry(format!("c{i}")).or_insert(0);
                        *c += 1;
                        pd.save_seen(&l, &s).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let SeenRead::Ok(s) = pd.load_seen() else {
            panic!()
        };
        assert_eq!(s.highest["h"], 8019);
        for i in 1..=8 {
            assert_eq!(s.highest[&format!("c{i}")], 20, "no update lost");
        }
    }

    #[test]
    fn lock_is_bounded_and_survives_wipe() {
        let d = tempfile::tempdir().unwrap();
        let pd = PushDir::new(d.path());
        let held = pd.lock(Duration::from_secs(1)).unwrap();
        let t = Instant::now();
        assert!(matches!(
            pd.lock(Duration::from_millis(100)),
            Err(LockError::Busy)
        ));
        assert!(t.elapsed() < Duration::from_secs(2));
        pd.save_push(&held, &push_file()).unwrap();
        pd.wipe(&held).unwrap();
        assert!(pd.load_push().unwrap().is_none());
        assert!(d.path().join(LOCK_FILE).exists(), "the lock file stays");
        drop(held);
        assert!(pd.lock(Duration::from_millis(100)).is_ok());
    }

    #[test]
    fn unreadable_seen_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let pd = PushDir::new(d.path());
        pd.ensure().unwrap();
        assert_eq!(pd.load_seen(), SeenRead::Missing);
        fs::write(d.path().join(SEEN_FILE), "garbage").unwrap();
        assert_eq!(pd.load_seen(), SeenRead::Unreadable);
        fs::write(
            d.path().join(SEEN_FILE),
            r#"{"v":3,"generation":"g","highest":{}}"#,
        )
        .unwrap();
        assert_eq!(pd.load_seen(), SeenRead::Unreadable);
    }
}
