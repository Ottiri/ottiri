//! The phone's files, in the app-private directory the app hands to [`crate::RingHandle`]:
//!
//! - `device.json`: `{v, signKey, noiseKey, name, protection, vault: {alg, blob}}`. Public
//!   keys and ciphertext only; the seeds are in `blob`, wrapped by the hardware key.
//! - `ring.json`: `{v, tokens}`, the verified Roster chain this phone trusts.
//! - `reads.json`: `{v, reads, completionReads?}`, Host/Terminal keys to status times
//!   or exact completion UUIDs. Local only, never conversation text or shared acknowledgement.
//! - `projects.json`: `{v, list}`, the names of the Projects and what belongs to them, as
//!   ottiri-protocol's `Projects`: what this phone still has to bring to a Host stays so.
//! - `roles.json`: `{v, list}`, the roles of agents that a person changed, as ottiri-protocol's
//!   `Roles`. Kept for the same reason.
//! - `prefs.json`: `{v, lastChatHost, appLockAfterS, favourites, pushNeedsYou, pushFinished}`,
//!   the app's preferences (the Host a new chat starts on by default; the App lock's timeout;
//!   the starred Projects, `[{host, path, name, addedAtMs}]`, never sent anywhere and cleared
//!   by forgetting the Ring; which Agent Status changes push, both on when absent;
//!   `startupParameters`, the Startup Parameters offered per agent, `{agent: [entry]}`,
//!   never sent anywhere and cleared by forgetting the Ring).
//! - `entitlement.json`: `{v, install, refresh}`, Push Gateway entitlement tokens of this
//!   Ring that verified with a gateway key the app knows: `install`, the best one that was
//!   still usable (what this phone puts on a Relay whose slot lacks it); `refresh`, the newest
//!   one (a renewal proof, also once expired); `phone`, this phone's own entitlement as the
//!   gateway last answered for it (`ringId`, `signKey`, `ref`, `tier`, `entitledUntil`,
//!   `store`, `subscription`): no token and no secret. The tokens let someone renew the
//!   Ring's routing pass, never read or route anything. Unknown fields are ignored and
//!   dropped at the next write.
//! - `push-reg.json`: `{v, blob, expiresAtS, tokenDigest, registeredAtMs}`, this phone's push
//!   registration with the Push Gateway: the opaque push blob the Daemons get, when it
//!   expires, a digest of the device token it was made for (never the token) and when. The seal
//!   secrets are not here: they are in the push directory, wrapped by the seal vault
//!   (`crate::push`).
//! - `pending-op.json`: `{v, kind, op, targetName, selfRemoval, startedAtMs}`, the one Ring
//!   change (approve a Device Code, remove a machine) whose outcome is not settled yet:
//!   written before anything is published, removed only after the resulting chain is
//!   stored. `op` is ottiri-protocol's `ApprovalOp` / `RemovalOp`: no words, no keys.
//! - `join.json`: ottiri-protocol's `JoinRecord`, written before this phone releases its
//!   pairing proofs, removed once the chain is stored or the join is known not to have
//!   happened. No secret.
//! - `aside.json`: `{v, reason, ringId, atMs}`, the set-aside marker. Written first, before
//!   a membership is set aside (`ring.json` renamed to `ring.json.<reason>-<ms>`, the rest
//!   wiped); a start that finds it next to a `ring.json` or `device.json` finishes the
//!   set-aside. Kept afterwards as the notice (`removed`) until a pairing
//!   reserves; a self-removal's marker (`self`) is removed at the end.
//! - `.lock`: held (flock) by the one owner of this store.
//!
//! Every write is atomic: a temporary file, fsync, rename, fsync of the directory.

use crate::error::FfiError;
use crate::types::KeyProtection;
use ottiri_protocol::projects::Projects;
use ottiri_protocol::ring::{b64, NoiseKey, RosterChain, SignKey};
use ottiri_protocol::roles::Roles;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const DEVICE_FILE: &str = "device.json";
pub const RING_FILE: &str = "ring.json";
pub const READS_FILE: &str = "reads.json";
pub const PROJECTS_FILE: &str = "projects.json";
pub const ROLES_FILE: &str = "roles.json";
pub const PREFS_FILE: &str = "prefs.json";
pub const ENTITLEMENT_FILE: &str = "entitlement.json";
pub const PUSH_REG_FILE: &str = "push-reg.json";
pub const PENDING_FILE: &str = "pending-op.json";
pub const JOIN_FILE: &str = "join.json";
pub const ASIDE_FILE: &str = "aside.json";
const LOCK_FILE: &str = ".lock";

/// The pending Ring change (`pending-op.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingFile {
    pub v: u32,
    /// `approve` or `remove`.
    pub kind: String,
    /// The protocol's operation record (`ApprovalOp` or `RemovalOp`).
    pub op: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_name: Option<String>,
    #[serde(default)]
    pub self_removal: bool,
    pub started_at_ms: u64,
}

/// The set-aside marker (`aside.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AsideFile {
    pub v: u32,
    /// `removed` or `self`.
    pub reason: String,
    pub ring_id: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultBlob {
    pub alg: String,
    /// b64u.
    pub blob: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFile {
    pub v: u32,
    pub sign_key: SignKey,
    pub noise_key: NoiseKey,
    /// The member name this phone asks for when it pairs.
    pub name: String,
    pub protection: String,
    pub vault: VaultBlob,
}

impl DeviceFile {
    pub fn protection(&self) -> KeyProtection {
        KeyProtection::parse(&self.protection).unwrap_or(KeyProtection::Software)
    }

    pub fn blob(&self) -> Result<Vec<u8>, FfiError> {
        b64::decode(&self.vault.blob).map_err(|_| FfiError::KeysUnavailable)
    }
}

#[derive(Serialize, Deserialize)]
struct RingFile {
    v: u32,
    tokens: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct ReadsFile {
    v: u32,
    reads: BTreeMap<String, u64>,
    #[serde(
        default,
        rename = "completionReads",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    completion_reads: BTreeMap<String, uuid::Uuid>,
    /// Notices that were seen here and that their Host may not know yet.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    notices: BTreeMap<String, Vec<crate::notices::Mark>>,
}

/// `projects.json` and `roles.json`.
#[derive(Serialize, Deserialize)]
struct ListFile<T> {
    v: u32,
    list: T,
}

/// The app's preferences (`prefs.json`). Fields this version does not know are kept.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    /// The Host (b64u sign key) the last new chat started on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_chat_host: Option<String>,
    /// The App lock's timeout in seconds (absent: [`APP_LOCK_DEFAULT_S`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_lock_after_s: Option<u32>,
    /// The starred Projects, oldest first. Read leniently: an entry this version cannot read
    /// is dropped, never the whole file (that would lose every other preference on the next
    /// write).
    #[serde(
        default,
        deserialize_with = "lenient_favourites",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub favourites: Vec<Favourite>,
    /// Push when an agent needs you (absent: on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_needs_you: Option<bool>,
    /// Push when an agent finishes its turn (absent: on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_finished: Option<bool>,
    /// Push when an agent asks for access (a Link or Control; absent: on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_asks_access: Option<bool>,
    /// A notification shows what an agent wrote (absent: on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_agent_words: Option<bool>,
    /// The offered Startup Parameters per agent (`claude`, `codex`, `pi`, …), each list in
    /// the order first seen or added. Read leniently: a non-object is empty; an entry that
    /// is not a string, breaks the shared rules or repeats is dropped, never the file.
    #[serde(
        default,
        deserialize_with = "lenient_offered",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub startup_parameters: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// This phone's push registration with the Push Gateway (`push-reg.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushReg {
    /// The gateway's opaque push blob (`opb1.…`), sent to every `push` Daemon.
    pub blob: String,
    /// Unix seconds: when the gateway's answer expires.
    pub expires_at_s: u64,
    /// A digest of the device token the blob was made for (never the token).
    pub token_digest: String,
    pub registered_at_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct PushRegFile {
    v: u32,
    #[serde(flatten)]
    reg: PushReg,
}
/// A starred Project: the Host (b64u sign key) and the exact path are the key; the name is
/// shown while the Host is offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Favourite {
    pub host: String,
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub added_at_ms: u64,
}

/// The most favourites kept.
pub const FAVOURITES_MAX: usize = 200;

/// Every entry that reads as a [`Favourite`] with a Host and a path; anything else (another
/// type, a malformed entry) is dropped.
fn lenient_favourites<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Favourite>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let serde_json::Value::Array(items) = v else {
        return Ok(vec![]);
    };
    Ok(items
        .into_iter()
        .filter_map(|it| serde_json::from_value::<Favourite>(it).ok())
        .filter(|f| !f.host.is_empty() && !f.path.is_empty())
        .take(FAVOURITES_MAX)
        .collect())
}

/// Every agent whose value is a list, with the entries that are strings, pass the shared
/// entry check as stored (already trimmed) and do not repeat; anything else is dropped.
fn lenient_offered<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Vec<String>>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let serde_json::Value::Object(m) = v else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (agent, list) in m {
        let serde_json::Value::Array(items) = list else {
            continue;
        };
        if agent.is_empty() {
            continue;
        }
        let mut entries: Vec<String> = Vec::new();
        for it in items {
            let serde_json::Value::String(e) = it else {
                continue;
            };
            if e.trim() != e
                || ottiri_protocol::startup_params::check_entry(&e).is_err()
                || entries.contains(&e)
            {
                continue;
            }
            entries.push(e);
        }
        if !entries.is_empty() {
            out.insert(agent, entries);
        }
    }
    Ok(out)
}

/// The App lock's timeout when none is set: 5 minutes.
pub const APP_LOCK_DEFAULT_S: u32 = 300;
/// The App lock's timeouts the app offers (there is no "off").
pub const APP_LOCK_CHOICES_S: [u32; 5] = [0, 60, 300, 900, 3600];

impl Prefs {
    /// What pushes: `(needs_you, finished, asks_access)`, all on by default.
    pub fn push_triggers(&self) -> (bool, bool, bool) {
        (
            self.push_needs_you.unwrap_or(true),
            self.push_finished.unwrap_or(true),
            self.push_asks_access.unwrap_or(true),
        )
    }

    /// The App lock's timeout: the default when absent or not one of the choices.
    pub fn app_lock_after_s(&self) -> u32 {
        self.app_lock_after_s
            .filter(|s| APP_LOCK_CHOICES_S.contains(s))
            .unwrap_or(APP_LOCK_DEFAULT_S)
    }
}

/// The cached entitlement tokens (`entitlement.json`); see the module doc.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntitlementCache {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<String>,
    /// This phone's own entitlement, as the gateway last answered for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<OwnRecord>,
}

/// This phone's own entitlement (ADR-0010), with the identity and Ring it was answered for:
/// it counts for no other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnRecord {
    pub ring_id: String,
    pub sign_key: String,
    /// `ios:…`, `play:…`, `grant:ring:…`, `grant:phone:…`.
    #[serde(rename = "ref")]
    pub entitlement_ref: String,
    /// `push` or `hosted`.
    pub tier: String,
    /// Unix seconds.
    pub entitled_until: u64,
    /// For life: `entitled_until` is only a rolling number then.
    #[serde(default)]
    pub lifetime: bool,
    /// From a store proof of this phone.
    #[serde(default)]
    pub store: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<OwnSubscription>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnSubscription {
    pub expires_at: u64,
    pub auto_renew: bool,
}

#[derive(Serialize, Deserialize)]
struct EntitlementFile {
    v: u32,
    #[serde(flatten)]
    cache: EntitlementCache,
}

#[derive(Serialize, Deserialize)]
struct PrefsFile {
    v: u32,
    #[serde(flatten)]
    prefs: Prefs,
}

/// A read mark: the Host, the Terminal, and the `status_at_ms` of the version the user
/// opened.
pub type Reads = HashMap<(SignKey, String), u64>;
pub type CompletionReads = HashMap<(SignKey, String), uuid::Uuid>;

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn ensure_dir(&self) -> Result<(), FfiError> {
        fs::create_dir_all(&self.dir).map_err(FfiError::storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    pub fn load_device(&self) -> Result<Option<DeviceFile>, FfiError> {
        let Some(bytes) = read_opt(&self.dir.join(DEVICE_FILE))? else {
            return Ok(None);
        };
        let d: DeviceFile = serde_json::from_slice(&bytes).map_err(FfiError::storage)?;
        if d.v != 1 {
            return Err(FfiError::storage("device.json: unsupported version"));
        }
        Ok(Some(d))
    }

    pub fn save_device(&self, d: &DeviceFile) -> Result<(), FfiError> {
        let bytes = serde_json::to_vec_pretty(d).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(DEVICE_FILE), &bytes).map_err(FfiError::storage)
    }

    pub fn load_chain(&self) -> Result<Option<RosterChain>, FfiError> {
        let Some(bytes) = read_opt(&self.dir.join(RING_FILE))? else {
            return Ok(None);
        };
        let f: RingFile = serde_json::from_slice(&bytes).map_err(FfiError::storage)?;
        if f.v != 1 {
            return Err(FfiError::storage("ring.json: unsupported version"));
        }
        RosterChain::from_tokens(&f.tokens)
            .map(Some)
            .map_err(FfiError::storage)
    }

    /// Writes the chain aside (fsynced); [`Staged::commit`] puts it in place.
    pub fn stage_chain(&self, chain: &RosterChain) -> Result<Staged, FfiError> {
        let bytes = chain_bytes(chain)?;
        stage(&self.dir.join(RING_FILE), &bytes).map_err(FfiError::storage)
    }

    pub fn save_chain(&self, chain: &RosterChain) -> Result<(), FfiError> {
        let bytes = chain_bytes(chain)?;
        write_atomic(&self.dir.join(RING_FILE), &bytes).map_err(FfiError::storage)
    }

    /// The read marks; a file this version cannot read counts as none (it is only a
    /// convenience).
    pub fn load_reads(&self) -> Reads {
        let Ok(Some(bytes)) = read_opt(&self.dir.join(READS_FILE)) else {
            return Reads::new();
        };
        let Ok(f) = serde_json::from_slice::<ReadsFile>(&bytes) else {
            return Reads::new();
        };
        if f.v != 1 {
            return Reads::new();
        }
        f.reads
            .into_iter()
            .filter_map(|(k, at)| {
                let (host, terminal) = k.split_once(' ')?;
                let host = SignKey::parse(host).ok()?;
                (!terminal.is_empty()).then(|| ((host, terminal.to_string()), at))
            })
            .collect()
    }

    pub fn load_completion_reads(&self) -> CompletionReads {
        read_opt(&self.dir.join(READS_FILE))
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<ReadsFile>(&b).ok())
            .filter(|f| f.v == 1)
            .map(|f| {
                f.completion_reads
                    .into_iter()
                    .filter_map(|(k, id)| {
                        let (host, terminal) = k.split_once(' ')?;
                        let host = SignKey::parse(host).ok()?;
                        (!terminal.is_empty()).then(|| ((host, terminal.to_string()), id))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn load_notices(&self) -> crate::notices::Kept {
        let file = read_opt(&self.dir.join(READS_FILE)).ok().flatten();
        let file = file.and_then(|b| serde_json::from_slice::<ReadsFile>(&b).ok());
        let marks = file.filter(|f| f.v == 1).map(|f| f.notices);
        let marks = marks.into_iter().flatten().filter_map(|(k, marks)| {
            let (host, terminal) = k.split_once(' ')?;
            Some(((SignKey::parse(host).ok()?, terminal.to_string()), marks))
        });
        crate::notices::Kept(marks.collect())
    }

    pub fn save_reads(
        &self,
        reads: &Reads,
        completion_reads: &CompletionReads,
        notices: &crate::notices::Kept,
    ) -> Result<(), FfiError> {
        let f = ReadsFile {
            v: 1,
            notices: notices
                .0
                .iter()
                .map(|((h, t), marks)| (format!("{} {t}", h.to_b64()), marks.clone()))
                .collect(),
            completion_reads: completion_reads
                .iter()
                .map(|((h, t), id)| (format!("{} {t}", h.to_b64()), *id))
                .collect(),
            reads: reads
                .iter()
                .map(|((h, t), at)| (format!("{} {t}", h.to_b64()), *at))
                .collect(),
        };
        let bytes = serde_json::to_vec(&f).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(READS_FILE), &bytes).map_err(FfiError::storage)
    }

    /// The list of Projects; a file this version cannot read counts as none (every Host keeps
    /// the list).
    pub fn load_projects(&self) -> Projects {
        Projects::restored(self.load_list(PROJECTS_FILE).unwrap_or_default())
    }

    pub fn save_projects(&self, list: &Projects) -> Result<(), FfiError> {
        self.save_list(PROJECTS_FILE, list)
    }

    /// The roles of agents, read like the list of Projects.
    pub fn load_roles(&self) -> Roles {
        Roles::restored(self.load_list(ROLES_FILE).unwrap_or_default())
    }

    pub fn save_roles(&self, roles: &Roles) -> Result<(), FfiError> {
        self.save_list(ROLES_FILE, roles)
    }

    fn load_list<T: DeserializeOwned>(&self, file: &str) -> Option<T> {
        let bytes = read_opt(&self.dir.join(file)).ok()??;
        match serde_json::from_slice(&bytes) {
            Ok(ListFile { v: 1, list }) => Some(list),
            _ => None,
        }
    }

    fn save_list<T: Serialize>(&self, file: &str, list: &T) -> Result<(), FfiError> {
        let bytes = serde_json::to_vec(&ListFile { v: 1, list }).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(file), &bytes).map_err(FfiError::storage)
    }

    /// The preferences; a file this version cannot read counts as none (they are only a
    /// convenience).
    pub fn load_prefs(&self) -> Prefs {
        let Ok(Some(bytes)) = read_opt(&self.dir.join(PREFS_FILE)) else {
            return Prefs::default();
        };
        match serde_json::from_slice::<PrefsFile>(&bytes) {
            Ok(f) if f.v == 1 => f.prefs,
            _ => Prefs::default(),
        }
    }

    pub fn save_prefs(&self, prefs: &Prefs) -> Result<(), FfiError> {
        let f = PrefsFile {
            v: 1,
            prefs: prefs.clone(),
        };
        let bytes = serde_json::to_vec(&f).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(PREFS_FILE), &bytes).map_err(FfiError::storage)
    }

    /// The cached entitlement tokens; a file this version cannot read counts as none (the
    /// Relay and the gateway hold the truth).
    pub fn load_entitlement(&self) -> EntitlementCache {
        let Ok(Some(bytes)) = read_opt(&self.dir.join(ENTITLEMENT_FILE)) else {
            return EntitlementCache::default();
        };
        // The record of this phone's own entitlement is read leniently: one this version
        // cannot read costs only itself, never the Ring's tokens.
        let Ok(mut raw) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return EntitlementCache::default();
        };
        let phone = raw
            .as_object_mut()
            .and_then(|o| o.remove("phone"))
            .and_then(|p| serde_json::from_value::<OwnRecord>(p).ok());
        match serde_json::from_value::<EntitlementFile>(raw) {
            Ok(f) if f.v == 1 => EntitlementCache { phone, ..f.cache },
            _ => EntitlementCache::default(),
        }
    }

    pub fn save_entitlement(&self, cache: &EntitlementCache) -> Result<(), FfiError> {
        let f = EntitlementFile {
            v: 1,
            cache: cache.clone(),
        };
        let bytes = serde_json::to_vec(&f).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(ENTITLEMENT_FILE), &bytes).map_err(FfiError::storage)
    }

    /// The push registration; a file this version cannot read counts as none (the app
    /// registers again).
    pub fn load_push_reg(&self) -> Option<PushReg> {
        let bytes = read_opt(&self.dir.join(PUSH_REG_FILE)).ok()??;
        match serde_json::from_slice::<PushRegFile>(&bytes) {
            Ok(f) if f.v == 1 => Some(f.reg),
            _ => None,
        }
    }

    pub fn save_push_reg(&self, reg: &PushReg) -> Result<(), FfiError> {
        let f = PushRegFile {
            v: 1,
            reg: reg.clone(),
        };
        let bytes = serde_json::to_vec(&f).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(PUSH_REG_FILE), &bytes).map_err(FfiError::storage)
    }

    pub fn remove_push_reg(&self) -> Result<(), FfiError> {
        match fs::remove_file(self.dir.join(PUSH_REG_FILE)) {
            Ok(()) => sync_dir(&self.dir).map_err(FfiError::storage),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(FfiError::storage(e)),
        }
    }

    /// Removes the push registration, the cached entitlement, the preferences, the read
    /// marks, the journals, the Ring and the keys, and the set-aside notice. Ring before
    /// keys: a crash in between leaves keys without a Ring, which pairs again.
    pub fn wipe(&self) -> Result<(), FfiError> {
        self.wipe_files()?;
        remove_opt(&self.dir.join(ASIDE_FILE))?;
        sync_dir(&self.dir).map_err(FfiError::storage)
    }

    fn wipe_files(&self) -> Result<(), FfiError> {
        for f in [
            PUSH_REG_FILE,
            ENTITLEMENT_FILE,
            PREFS_FILE,
            READS_FILE,
            PROJECTS_FILE,
            ROLES_FILE,
            PENDING_FILE,
            JOIN_FILE,
            RING_FILE,
            DEVICE_FILE,
        ] {
            remove_opt(&self.dir.join(f))?;
        }
        Ok(())
    }

    // ---- Ring changes and set-aside -----------------------------------------------------

    pub fn load_pending(&self) -> Result<Option<PendingFile>, FfiError> {
        let Some(bytes) = read_opt(&self.dir.join(PENDING_FILE))? else {
            return Ok(None);
        };
        let f: PendingFile = serde_json::from_slice(&bytes).map_err(FfiError::storage)?;
        if f.v != 1 {
            return Err(FfiError::storage("pending-op.json: unsupported version"));
        }
        Ok(Some(f))
    }

    pub fn save_pending(&self, f: &PendingFile) -> Result<(), FfiError> {
        let bytes = serde_json::to_vec(f).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(PENDING_FILE), &bytes).map_err(FfiError::storage)
    }

    pub fn clear_pending(&self) -> Result<(), FfiError> {
        remove_opt(&self.dir.join(PENDING_FILE))?;
        sync_dir(&self.dir).map_err(FfiError::storage)
    }

    pub fn load_join(
        &self,
    ) -> Result<Option<ottiri_protocol::ring::relay::approve::JoinRecord>, FfiError> {
        let Some(bytes) = read_opt(&self.dir.join(JOIN_FILE))? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(FfiError::storage)
    }

    pub fn save_join(
        &self,
        r: &ottiri_protocol::ring::relay::approve::JoinRecord,
    ) -> Result<(), FfiError> {
        let bytes = serde_json::to_vec(r).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(JOIN_FILE), &bytes).map_err(FfiError::storage)
    }

    pub fn clear_join(&self) -> Result<(), FfiError> {
        remove_opt(&self.dir.join(JOIN_FILE))?;
        sync_dir(&self.dir).map_err(FfiError::storage)
    }

    /// The set-aside marker; one this version cannot read counts as a notice-less one.
    pub fn load_aside(&self) -> Option<AsideFile> {
        let bytes = read_opt(&self.dir.join(ASIDE_FILE)).ok()??;
        match serde_json::from_slice::<AsideFile>(&bytes) {
            Ok(f) if f.v == 1 => Some(f),
            _ => Some(AsideFile {
                v: 1,
                reason: "self".into(),
                ring_id: String::new(),
                at_ms: 0,
            }),
        }
    }

    /// Whether a membership is left that a set-aside marker says to set aside.
    pub fn aside_unfinished(&self) -> bool {
        self.dir.join(ASIDE_FILE).exists()
            && (self.dir.join(RING_FILE).exists() || self.dir.join(DEVICE_FILE).exists())
    }

    /// Step 1 of a set-aside: the durable marker, before anything else changes.
    pub fn begin_set_aside(&self, f: &AsideFile) -> Result<(), FfiError> {
        let bytes = serde_json::to_vec(f).map_err(FfiError::storage)?;
        write_atomic(&self.dir.join(ASIDE_FILE), &bytes).map_err(FfiError::storage)
    }

    /// Step 2: `ring.json` is kept as `ring.json.<reason>-<ms>` (never read again), and
    /// everything else of the membership goes: the keys, the journals, the preferences.
    /// A self-removal's marker goes last; a notice's stays.
    pub fn finish_set_aside(&self, f: &AsideFile) -> Result<(), FfiError> {
        let ring = self.dir.join(RING_FILE);
        if ring.exists() {
            let suffix = match f.reason.as_str() {
                "removed" => "removed",
                _ => "self",
            };
            let kept = self.dir.join(format!("{RING_FILE}.{suffix}-{}", f.at_ms));
            fs::rename(&ring, kept).map_err(FfiError::storage)?;
        }
        self.wipe_files()?;
        if f.reason == "self" {
            remove_opt(&self.dir.join(ASIDE_FILE))?;
        }
        sync_dir(&self.dir).map_err(FfiError::storage)
    }

    /// A pairing reserved: the notice has been read.
    pub fn clear_aside(&self) -> Result<(), FfiError> {
        remove_opt(&self.dir.join(ASIDE_FILE))?;
        sync_dir(&self.dir).map_err(FfiError::storage)
    }

    /// Takes the store's lock; `Err(Busy)` while another owner (another process) holds it.
    pub fn lock(&self) -> Result<StoreLock, FfiError> {
        self.ensure_dir()?;
        let f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(LOCK_FILE))
            .map_err(FfiError::storage)?;
        flock(&f)?;
        Ok(StoreLock { _file: f })
    }
}

/// Released when dropped (the descriptor closes).
pub struct StoreLock {
    _file: File,
}

#[cfg(unix)]
fn flock(f: &File) -> Result<(), FfiError> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: a valid descriptor owned by `f`.
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if r == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Err(FfiError::Busy)
    } else {
        Err(FfiError::storage(e))
    }
}

#[cfg(not(unix))]
fn flock(f: &File) -> Result<(), FfiError> {
    f.try_lock().map_err(|_| FfiError::Busy)
}

fn remove_opt(p: &Path) -> Result<(), FfiError> {
    match fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(FfiError::storage(e)),
    }
}

fn read_opt(p: &Path) -> Result<Option<Vec<u8>>, FfiError> {
    match fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(FfiError::storage(e)),
    }
}

fn chain_bytes(chain: &RosterChain) -> Result<Vec<u8>, FfiError> {
    let f = RingFile {
        v: 1,
        tokens: chain
            .versions()
            .iter()
            .map(|r| r.token().to_string())
            .collect(),
    };
    serde_json::to_vec(&f).map_err(FfiError::storage)
}

/// A file written aside, not yet in place; removed when dropped uncommitted.
pub struct Staged {
    tmp: PathBuf,
    path: PathBuf,
    done: bool,
}

impl Staged {
    /// The rename (and the directory fsync): the moment the write takes effect.
    pub fn commit(mut self) -> io::Result<()> {
        fs::rename(&self.tmp, &self.path)?;
        self.done = true;
        sync_dir(self.path.parent().unwrap_or(Path::new(".")))
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.done {
            let _ = fs::remove_file(&self.tmp);
        }
    }
}

fn stage(path: &Path, bytes: &[u8]) -> io::Result<Staged> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp"));
    {
        let mut o = OpenOptions::new();
        o.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    Ok(Staged {
        tmp,
        path: path.to_path_buf(),
        done: false,
    })
}

/// tmp + fsync + rename + fsync of the directory; mode 0600.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(path, bytes)?.commit()
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    let _ = dir;
    Ok(())
}

// tempfile is a dev-dependency of the host builds only.
#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;

    #[test]
    fn app_lock_default_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        assert_eq!(store.load_prefs().app_lock_after_s(), APP_LOCK_DEFAULT_S);
        assert_eq!(APP_LOCK_DEFAULT_S, 300);
        // A value that is not a choice (a hand-edited file) counts as the default.
        fs::write(dir.path().join(PREFS_FILE), r#"{"v":1,"appLockAfterS":7}"#).unwrap();
        assert_eq!(store.load_prefs().app_lock_after_s(), APP_LOCK_DEFAULT_S);
        // Unreadable: the default.
        fs::write(dir.path().join(PREFS_FILE), "nonsense").unwrap();
        assert_eq!(store.load_prefs().app_lock_after_s(), APP_LOCK_DEFAULT_S);
    }

    #[test]
    fn prefs_app_lock_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        fs::write(
            dir.path().join(PREFS_FILE),
            r#"{"v":1,"lastChatHost":"h1","future":["a"]}"#,
        )
        .unwrap();
        let mut p = store.load_prefs();
        p.app_lock_after_s = Some(60);
        store.save_prefs(&p).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"v": 1, "lastChatHost": "h1", "appLockAfterS": 60, "future": ["a"]})
        );
        let back = store.load_prefs();
        assert_eq!(back.app_lock_after_s(), 60);
        assert_eq!(back.last_chat_host.as_deref(), Some("h1"));
    }

    #[test]
    fn prefs_favourites_lenient() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        fs::write(
            dir.path().join(PREFS_FILE),
            r#"{"v":1,"lastChatHost":"h1","favourites":[
                {"host":"k1","path":"/p/web","name":"web","addedAtMs":5},
                "nonsense",
                {"host":"k1"},
                {"host":"","path":"/p/x"},
                {"host":"k2","path":"/p/api"}
            ]}"#,
        )
        .unwrap();
        let p = store.load_prefs();
        assert_eq!(p.last_chat_host.as_deref(), Some("h1"));
        assert_eq!(
            p.favourites,
            vec![
                Favourite {
                    host: "k1".into(),
                    path: "/p/web".into(),
                    name: "web".into(),
                    added_at_ms: 5
                },
                Favourite {
                    host: "k2".into(),
                    path: "/p/api".into(),
                    name: String::new(),
                    added_at_ms: 0
                },
            ]
        );
        // Not a list at all: none, and the other fields still load.
        fs::write(
            dir.path().join(PREFS_FILE),
            r#"{"v":1,"lastChatHost":"h1","favourites":{"a":1}}"#,
        )
        .unwrap();
        let p = store.load_prefs();
        assert_eq!(p.last_chat_host.as_deref(), Some("h1"));
        assert!(p.favourites.is_empty());
        // None: not written at all.
        store.save_prefs(&p).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({"v": 1, "lastChatHost": "h1"}));
    }

    #[test]
    fn push_triggers_default_true() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        assert_eq!(store.load_prefs().push_triggers(), (true, true, true));
        let mut p = store.load_prefs();
        p.push_finished = Some(false);
        store.save_prefs(&p).unwrap();
        assert_eq!(store.load_prefs().push_triggers(), (true, false, true));
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({"v": 1, "pushFinished": false}));
    }

    #[test]
    fn pending_op_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        assert_eq!(store.load_pending().unwrap(), None);
        let f = PendingFile {
            v: 1,
            kind: "remove".into(),
            op: serde_json::json!({"ringId": "r", "enrollmentId": "u", "candidate": "t"}),
            target_name: Some("box".into()),
            self_removal: false,
            started_at_ms: 9,
        };
        store.save_pending(&f).unwrap();
        assert_eq!(store.load_pending().unwrap(), Some(f));
        store.clear_pending().unwrap();
        assert_eq!(store.load_pending().unwrap(), None);
        // A version this build does not know is an error, never silently none.
        fs::write(
            dir.path().join(PENDING_FILE),
            r#"{"v":2,"kind":"remove","op":{},"startedAtMs":1}"#,
        )
        .unwrap();
        assert!(store.load_pending().is_err());
    }

    fn file(dir: &Path, name: &str) {
        fs::write(dir.join(name), "{}").unwrap();
    }

    #[test]
    fn set_aside_renames_and_wipes() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let store = Store::new(d.to_path_buf());
        for f in [
            RING_FILE,
            DEVICE_FILE,
            PENDING_FILE,
            JOIN_FILE,
            READS_FILE,
            PROJECTS_FILE,
            ROLES_FILE,
            PREFS_FILE,
            ENTITLEMENT_FILE,
            PUSH_REG_FILE,
        ] {
            file(d, f);
        }
        let marker = AsideFile {
            v: 1,
            reason: "removed".into(),
            ring_id: "ring".into(),
            at_ms: 42,
        };
        store.begin_set_aside(&marker).unwrap();
        // Cut after the marker: a start sees an unfinished set-aside.
        assert!(store.aside_unfinished());
        store.finish_set_aside(&marker).unwrap();
        assert!(!store.aside_unfinished());
        assert!(d.join("ring.json.removed-42").exists());
        for f in [
            RING_FILE,
            DEVICE_FILE,
            PENDING_FILE,
            JOIN_FILE,
            READS_FILE,
            PROJECTS_FILE,
            ROLES_FILE,
            PREFS_FILE,
            ENTITLEMENT_FILE,
            PUSH_REG_FILE,
        ] {
            assert!(!d.join(f).exists(), "{f} survived");
        }
        // The notice stays.
        assert_eq!(store.load_aside(), Some(marker));
        // A self-removal leaves no notice.
        file(d, RING_FILE);
        file(d, DEVICE_FILE);
        let me = AsideFile {
            v: 1,
            reason: "self".into(),
            ring_id: "ring".into(),
            at_ms: 43,
        };
        store.begin_set_aside(&me).unwrap();
        store.finish_set_aside(&me).unwrap();
        assert!(d.join("ring.json.self-43").exists());
        assert_eq!(store.load_aside(), None);
    }

    #[test]
    fn notice_cleared_on_pair_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        let marker = AsideFile {
            v: 1,
            reason: "removed".into(),
            ring_id: "ring".into(),
            at_ms: 1,
        };
        store.begin_set_aside(&marker).unwrap();
        store.finish_set_aside(&marker).unwrap();
        assert!(store.load_aside().is_some());
        // Keys made by the next pairing are never mistaken for an unfinished set-aside.
        store.clear_aside().unwrap();
        file(dir.path(), DEVICE_FILE);
        assert!(!store.aside_unfinished());
        assert_eq!(store.load_aside(), None);
        // Forget clears a notice too.
        store.begin_set_aside(&marker).unwrap();
        store.wipe().unwrap();
        assert_eq!(store.load_aside(), None);
    }

    #[test]
    fn the_lists_of_projects_and_roles_are_kept_and_a_damaged_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        let mut list = Projects::default();
        list.create("one", "Relay", 5).unwrap();
        store.save_projects(&list).unwrap();
        assert_eq!(store.load_projects(), list);
        let mut roles = Roles::default();
        roles.set("one", "Tester", "You test.", 5).unwrap();
        store.save_roles(&roles).unwrap();
        assert_eq!(store.load_roles(), roles);
        for damaged in [
            "nonsense",
            r#"{"v":2,"list":{"one":{"at":1,"name":"x","purpose":""}}}"#,
        ] {
            fs::write(dir.path().join(PROJECTS_FILE), damaged).unwrap();
            assert!(store.load_projects().is_empty());
            fs::write(dir.path().join(ROLES_FILE), damaged).unwrap();
            assert!(store.load_roles().is_empty());
        }
    }

    #[test]
    fn forget_wipes_push_reg() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        assert_eq!(store.load_push_reg(), None);
        let reg = PushReg {
            blob: "opb1.abc".into(),
            expires_at_s: 5,
            token_digest: "d".into(),
            registered_at_ms: 7,
        };
        store.save_push_reg(&reg).unwrap();
        assert_eq!(store.load_push_reg(), Some(reg));
        store.wipe().unwrap();
        assert_eq!(store.load_push_reg(), None);
        assert!(!dir.path().join(PUSH_REG_FILE).exists());
        // Unreadable: none.
        fs::write(dir.path().join(PUSH_REG_FILE), "nonsense").unwrap();
        assert_eq!(store.load_push_reg(), None);
        store.remove_push_reg().unwrap();
        store.remove_push_reg().unwrap();
    }

    #[test]
    fn prefs_startup_parameters_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        let mut p = store.load_prefs();
        p.startup_parameters.insert(
            "claude".into(),
            vec!["--model opus".into(), "--effort high".into()],
        );
        p.startup_parameters
            .insert("pi".into(), vec!["--thinking high".into()]);
        store.save_prefs(&p).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"v": 1, "startupParameters": {
                "claude": ["--model opus", "--effort high"], "pi": ["--thinking high"]}})
        );
        assert_eq!(store.load_prefs(), p);
    }

    #[test]
    fn prefs_startup_parameters_lenient() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        let long = format!("--{}", "a".repeat(199));
        fs::write(
            dir.path().join(PREFS_FILE),
            serde_json::json!({"v": 1, "appLockAfterS": 60,
            "favourites": [{"host": "k", "path": "/p", "name": "p", "addedAtMs": 1}],
            "startupParameters": {
                "claude": ["--model opus", 7, null, "", " --pad ", long, "--a\tb",
                           "--model opus", "--effort high"],
                "codex": "not a list",
                "pi": [],
            }})
            .to_string(),
        )
        .unwrap();
        let p = store.load_prefs();
        assert_eq!(
            p.startup_parameters,
            BTreeMap::from([(
                "claude".to_string(),
                vec!["--model opus".to_string(), "--effort high".to_string()]
            )])
        );
        assert_eq!(p.app_lock_after_s(), 60, "the App lock is kept");
        assert_eq!(p.favourites.len(), 1, "favourites are kept");
        // Not an object: empty, and the rest of the file still reads.
        fs::write(
            dir.path().join(PREFS_FILE),
            r#"{"v":1,"appLockAfterS":60,"startupParameters":["--x"]}"#,
        )
        .unwrap();
        let p = store.load_prefs();
        assert!(p.startup_parameters.is_empty());
        assert_eq!(p.app_lock_after_s(), 60);
    }

    #[test]
    fn prefs_without_the_optional_fields_load_and_are_written_back_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        let sparse = serde_json::json!({"v": 1, "lastChatHost": "h1", "appLockAfterS": 60,
            "favourites": [{"host": "k", "path": "/p", "name": "p", "addedAtMs": 5}],
            "pushNeedsYou": false, "pushFinished": true});
        fs::write(dir.path().join(PREFS_FILE), sparse.to_string()).unwrap();
        let p = store.load_prefs();
        assert!(p.startup_parameters.is_empty());
        assert_eq!(p.last_chat_host.as_deref(), Some("h1"));
        assert_eq!(p.app_lock_after_s(), 60);
        assert_eq!(p.push_triggers(), (false, true, true));
        assert_eq!(p.favourites.len(), 1);
        store.save_prefs(&p).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(v, sparse, "written back unchanged");
    }

    #[test]
    fn empty_offered_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        store.save_prefs(&Prefs::default()).unwrap();
        let b = fs::read_to_string(dir.path().join(PREFS_FILE)).unwrap();
        assert!(!b.contains("startupParameters"), "{b}");
    }

    #[test]
    fn prefs_keep_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        fs::write(
            dir.path().join(PREFS_FILE),
            r#"{"v":1,"later":{"x":[1,2]},"favourites":[{"host":"k","path":"/p","extra":true}]}"#,
        )
        .unwrap();
        let mut p = store.load_prefs();
        p.favourites[0].name = "p".into();
        store.save_prefs(&p).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"v": 1, "later": {"x": [1, 2]},
                "favourites": [{"host": "k", "path": "/p", "name": "p", "addedAtMs": 0}]})
        );
    }
}

#[cfg(test)]
#[path = "store_properties.rs"]
mod properties;
