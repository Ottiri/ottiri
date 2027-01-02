//! The phone's side of its Ring: [`Core`] owns the store, the Relay connection (a
//! `Connector` and the Noise `Sessions` over it), one worker per Host ([`crate::hosts`]) and
//! the snapshot the app renders.
//!
//! **Lifecycle.** Pairing, connecting, disconnecting and forgetting run one at a time on
//! the handle's operation queue. Disconnect, forget and dispose bump the generation when
//! they are called; an operation that started under an older generation never installs a
//! Connector, persists anything or reports anything (it undoes what it did and returns).
//! Connector and Host callbacks carry the generation they were started under too.

use crate::chat::Chats;
use crate::entitlement::{self as ent, Checked};
use crate::error::FfiError;
use crate::events::Dispatcher;
use crate::hosts::{self, Host, Worker};
use crate::live::Lives;
use crate::store::{DeviceFile, EntitlementCache, Reads, Store, StoreLock, VaultBlob};
use crate::types::*;
use crate::vault::{self, SeedVault, VaultError, SEEDS_LEN};
use crate::RingListener;
use ottiri_protocol::msg::ProtocolRange;
use ottiri_protocol::ring::entitlement::GatewayKeys;
use ottiri_protocol::ring::gateway;
use ottiri_protocol::ring::pairing::{PairError, PairingOffer};
use ottiri_protocol::ring::relay::approve::JoinRecord;
use ottiri_protocol::ring::relay::pair::{
    adopt_mobile_as_guest_with_ready, check_offer_anchor, Cancel, MobileAdoptionRequest,
    PairOptions,
};
use ottiri_protocol::ring::relay::sessions::{SessionEvents, Sessions, SessionsConfig};
use ottiri_protocol::ring::relay::{
    ByeReason, Check, Connector, ConnectorConfig, ConnectorEvents, ErrorCode, LinkState,
    MemberPresence, RingClientConfig, RingTimeouts,
};
use ottiri_protocol::ring::url::{normalize_origin, HOSTED_RELAY_URL};
use ottiri_protocol::ring::RingError;
use ottiri_protocol::ring::{b64, member_name, DeviceKeys, Role, RosterChain, SignKey};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

mod changes;

/// Tests: see [`Config::list_gate`].
pub type ListGate = Arc<dyn Fn(&[crate::types::TerminalView]) -> bool + Send + Sync>;

/// Where a test can step in (see [`Config::hook`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// `connect` started a Connector and is about to install it.
    ConnectStarted,
    /// `pair` verified the Desktop's proposal against the QR and is about to approve
    /// it (on the operation's thread, no lock held).
    Consenting,
    /// `pair` got the verified chain back and is about to keep it.
    Paired,
    /// `pair` holds the commit gate between staging the chain and putting it in place.
    Persisting,
    /// `pair` checked its handle's lease and is about to reserve (on the caller's thread, no
    /// lock held).
    BeforePairReservation,
    /// `pair` holds the commit gate and is about to be admitted: the last moment at which a
    /// cancel still wins.
    BeforeCommitAdmission,
    /// `pair` was admitted and is about to put the chain in place, which may still fail. The
    /// lock a cancel takes is free.
    CommitAdmitted,
    /// A Host session got a `terminals` list and is about to show it (on the Host's worker
    /// thread; holding it holds the list back).
    Listing,
    /// A Chat View push was checked against the current session and is about to be queued
    /// for the app (on the Host's worker thread, under the chat lock: never call back into
    /// the chats).
    ChatQueue,
    /// That push is queued (same thread, no lock held).
    ChatQueued,
    /// A resume's `term.open` was answered (on the caller's thread, no lock held).
    ResumeSent,
    /// A resume's Terminal was not listed within the short wait: its session stays reserved
    /// (on the caller's thread, no lock held).
    ResumeReserved,
    /// A cached entitlement token is about to be put on a connection whose slot lacks it (on
    /// its own thread, before the generation and connection are checked again).
    EntitlementPublish,
    /// A disconnect, forget or dispose is about to stop the connection (on the operation
    /// queue, after its generation bump).
    TearingDown,
    /// A publication passed its last check and is about to be queued (under the gate).
    EntitlementChecked,
    /// That publication is queued (still under the gate).
    EntitlementQueued,
    /// A disconnect, forget or dispose bumped the generation (on the caller's thread).
    Invalidated,
    /// A push seal setup holds the push directory's lock and is about to take the
    /// publication lock and read the head (on the operation queue).
    PushPublish,
    /// `pair` stored its join record and is about to release its proofs (no lock).
    JoinRecorded,
    /// A Ring change is prepared (signed, nothing published, nothing stored; no lock).
    ChangePrepared,
    /// Its operation record is stored and it is about to publish (no lock).
    ChangeStored,
    /// It was published (or settled by a resume) and its chain is about to be stored.
    ChangePublished,
    /// The resulting chain is stored; the operation record is about to be removed.
    ChangeChainStored,
    /// A set-aside wrote its marker and is about to set the membership aside (op queue).
    AsideMarked,
    /// A Push Gateway registration has its keys and chain and is about to be signed (on the
    /// operation queue, no lock held).
    GatewaySigning,
    /// A Push Gateway registration took the generation it runs for and is about to check
    /// its handle (on the caller's thread, no lock held).
    GatewayAdmitting,
    /// Its handle was not disposed at that check; it is about to be queued (same thread).
    GatewayAdmitted,
}

/// Everything [`crate::RingHandle::open`] fixes; tests and the dev harness shorten the
/// timeouts.
#[derive(Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub vault: Arc<dyn SeedVault>,
    /// The push directory the push opener reads: on iOS the App Group container's,
    /// on Android `no_backup/push`. Default: `data_dir/push`.
    pub push_dir: PathBuf,
    /// The seal vault ([`vault::Purpose::Seal`]), never the seed vault.
    pub seal_vault: Arc<dyn SeedVault>,
    /// How long a push snapshot update waits for the push lock before it is retried later.
    pub push_lock_timeout: Duration,
    /// The protocol range this app offers in `hello`.
    pub protocol: ProtocolRange,
    /// What this app says it is in `hello`.
    pub app_version: String,
    pub timeouts: RingTimeouts,
    pub backoff_unit: Duration,
    pub stable_after: Duration,
    pub pair: PairOptions,
    pub hs_timeout: Duration,
    pub open_timeout: Duration,
    /// At most one snapshot to the app per this long.
    pub coalesce: Duration,
    /// How long a Chat View request (subscribe, an older page) waits for the Daemon.
    pub chat_timeout: Duration,
    /// How long starting a new chat (`term.open`) waits for the Daemon.
    pub start_chat_timeout: Duration,
    /// How long resuming a past session waits for the Host's current Terminal list (a
    /// session that is Ready but has not listed yet) before it gives up, sending nothing.
    pub resume_list_wait: Duration,
    /// How long a resume waits for the Host's list to show its new Terminal before it
    /// returns (the session stays reserved after that, until the list shows it).
    pub resume_shown_wait: Duration,
    /// Tests: every Host session's writer takes this lock before each frame (a stalled
    /// Relay).
    #[doc(hidden)]
    pub channel_hold: Option<Arc<Mutex<()>>>,
    /// Called on the operation's own thread at each [`Phase`] (tests only).
    pub hook: Option<Arc<dyn Fn(Phase) + Send + Sync>>,
    /// Tests: each `terminals` list a Host session gets is shown only when this returns
    /// true; false loses it, as if the Daemon had coalesced it into a later one.
    #[doc(hidden)]
    pub list_gate: Option<ListGate>,
    /// How long a Host session waits for the Daemon's `hello` after it opened (30 s): a
    /// session the Daemon dropped is opened again rather than left opening.
    pub hello_timeout: Duration,
    /// How long the Relay, and then each Host, may take to answer when the person refreshes
    /// ([`Core::refresh`]) before its connection counts as dead.
    pub check_within: Duration,
    /// When a refresh ends at the latest.
    pub refresh_limit: Duration,
    /// How long a Chat View reply admitted by its Host may wait for its outcome before it is
    /// `Indeterminate { timeout }` ([`crate::reply_book`]): the Daemon's wait bound (30 min)
    /// plus 5 minutes.
    pub reply_book_wait: Duration,
    /// Tests: a Ring change, a pairing's join record or a set-aside that reaches this
    /// [`Phase`] stops there as if the app died (nothing after it runs, nothing is undone).
    #[cfg(any(test, feature = "test-support"))]
    pub crash_at: Option<Phase>,
    /// Tests: while set, every write of `ring.json` fails.
    #[cfg(any(test, feature = "test-support"))]
    pub fail_chain_writes: Option<Arc<AtomicBool>>,
    /// Tests: called at the start of every change of the offered Startup Parameters, on the
    /// operation queue (a delayed write).
    #[cfg(any(test, feature = "test-support"))]
    pub offered_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Config {
    pub fn new(data_dir: PathBuf) -> Config {
        let push_dir = data_dir.join("push");
        Config::with_push_dir(data_dir, push_dir)
    }

    /// [`Config::new`] with the push directory the app's push module names.
    pub fn with_push_dir(data_dir: PathBuf, push_dir: PathBuf) -> Config {
        Config {
            vault: vault::platform(&data_dir),
            seal_vault: vault::seal_platform(&push_dir),
            push_lock_timeout: crate::push::LOCK_TIMEOUT,
            push_dir,
            data_dir,
            protocol: ottiri_protocol::PROTOCOL,
            app_version: format!("ottiri-mobile/{}", env!("CARGO_PKG_VERSION")),
            timeouts: RingTimeouts::default(),
            backoff_unit: Duration::from_secs(1),
            stable_after: Duration::from_secs(10),
            pair: PairOptions::default(),
            hs_timeout: Duration::from_secs(5),
            open_timeout: Duration::from_secs(15),
            coalesce: Duration::from_millis(100),
            chat_timeout: crate::channel::REQUEST_TIMEOUT,
            start_chat_timeout: crate::request::OPEN_TIMEOUT,
            resume_list_wait: crate::history::LIST_WAIT,
            resume_shown_wait: crate::history::SHOWN_WAIT,
            channel_hold: None,
            hook: None,
            list_gate: None,
            hello_timeout: crate::hosts::HELLO_TIMEOUT,
            check_within: Duration::from_secs(3),
            refresh_limit: Duration::from_secs(10),
            reply_book_wait: crate::reply_book::BOOK_WAIT,
            #[cfg(any(test, feature = "test-support"))]
            crash_at: None,
            #[cfg(any(test, feature = "test-support"))]
            fail_chain_writes: None,
            #[cfg(any(test, feature = "test-support"))]
            offered_hook: None,
        }
    }
}

pub(crate) struct Live {
    gen: u64,
    pub(crate) connector: Arc<Connector>,
    pub(crate) sessions: Sessions,
    /// The unwrapped keys: in memory only while connected, wiped when dropped.
    pub(crate) keys: Arc<DeviceKeys>,
}

pub(crate) struct St {
    pub(crate) device: Option<DeviceFile>,
    pub(crate) chain: Option<RosterChain>,
    /// Checked on the first unwrap and remembered.
    pub(crate) keys_unavailable: bool,
    pub(crate) link: Link,
    /// Counts what [`set_link`] was told.
    link_changes: u64,
    pub(crate) presence: HashMap<SignKey, MemberPresence>,
    pub(crate) live: Option<Live>,
    pub(crate) hosts: HashMap<SignKey, Host>,
    /// The Inbox's read marks (`reads.json`).
    pub(crate) reads: Reads,
    pub(crate) completion_reads: crate::store::CompletionReads,
    /// What was seen here of the Hosts' notices ([`crate::notices`]).
    pub(crate) notices: crate::notices::Kept,
    /// The Hosts that get some of it again soon.
    pub(crate) notices_again: std::collections::HashSet<SignKey>,
    /// The lists of Projects and roles and what each Host still has to get ([`crate::projects`]).
    pub(crate) carrier: ottiri_protocol::projects::Carrier,
    /// The offered Startup Parameters per agent (`prefs.json`, [`crate::offered`]).
    pub(crate) offered: std::collections::BTreeMap<String, Vec<String>>,
    pairing: bool,
    /// A `connect` of this generation is starting its Connector: its callbacks count
    /// before the connection is installed.
    attaching: Option<u64>,
    /// The token in the Relay's entitlement slot as the current connection last saw it.
    live_entitlement: Option<String>,
    /// `entitlement.json`: the verified tokens this phone keeps.
    ent_cache: EntitlementCache,
    /// The Push Gateway's keys this app trusts (`set_gateway_keys`).
    gateway_keys: GatewayKeys,
    /// The Hosted Relay's origin (`set_hosted_relay_url`); `None`: none matches.
    hosted_origin: Option<String>,
    /// The Ring's quota is used up until this time (Unix seconds).
    quota_until: Option<u64>,
    /// The cached token last put on the Relay unasked, with the connection it went on: each
    /// connection gets it once.
    published: Option<(Option<u64>, String)>,
    /// Push: the registration, the current seal key and the triggers.
    pub(crate) push: crate::push::PushSt,
    /// `pending-op.json`: the Ring change whose outcome is not settled.
    pub(crate) pending: Option<crate::store::PendingFile>,
    /// How the last settled change ended (until dismissed).
    pub(crate) outcome: Option<OpOutcome>,
    /// `aside.json` as a notice (`removed`).
    pub(crate) aside: Option<crate::store::AsideFile>,
    /// `join.json`: this phone's own join being finished.
    pub(crate) joining: Option<JoinRecord>,
    /// That join was checked and did not happen: the notice (memory only), until a pairing.
    pub(crate) join_not_done: Option<AsideNotice>,
}

/// The pairing this phone runs now: what stops it, and until when a stop still wins.
struct Pairing {
    id: u64,
    /// The attachment that started it.
    lease: u64,
    /// When the offer's time is up.
    deadline: Instant,
    cancel: Cancel,
    /// Its chain is being put in place: a later stop changes nothing.
    admitted: bool,
}

impl Pairing {
    fn stop(&self) {
        if !self.admitted {
            self.cancel.store(true, Ordering::Release);
        }
    }
}

type Job = Box<dyn FnOnce(&Arc<Core>) + Send>;

pub(crate) struct Core {
    pub(crate) cfg: Config,
    pub(crate) store: Store,
    /// The push directory ([`crate::push::files`]).
    pub(crate) push_dir: crate::push::files::PushDir,
    /// Changes with every push enrollment change.
    push_revision: AtomicU64,
    /// Whether the app is active: what the Relay is told, on every connection.
    foreground: AtomicBool,
    /// A snapshot update is being retried ([`crate::push::refresh_until_written`]).
    pub(crate) push_refresh_pending: AtomicBool,
    /// Serializes every publication of the head's members (`members.json`, the snapshot's
    /// Daemons) with accepting a new head: whoever holds it reads the head then current.
    /// Taken after the gate and after the push directory's lock, never before them.
    pub(crate) push_publish: Mutex<()>,
    _lock: StoreLock,
    st: Mutex<St>,
    ops: Mutex<mpsc::Sender<Job>>,
    disp: Arc<Dispatcher>,
    /// The pairing running now. Every change of the lease, a dispose and the decision that a
    /// pairing commits take this lock, so each comes wholly before or after the others. Held
    /// only for a moment, never across disk, vault, network or a callback; taken after the
    /// gate and `st`.
    pair_cancel: Mutex<Option<Pairing>>,
    next_pairing: AtomicU64,
    gen: AtomicU64,
    next_worker: AtomicU64,
    /// Serializes every commit (a rename, installing a connection) with every
    /// invalidation (a generation bump, a cancel): one happens wholly before the other.
    /// Taken before `st`, never while holding it.
    gate: Mutex<()>,
    /// The attachment (open) that owns the listener; a superseded one cannot dispose.
    lease: AtomicU64,
    protocol: Mutex<ProtocolRange>,
    /// The opened conversations (the Chat View).
    pub(crate) chats: Chats,
    /// The open Terminal View.
    pub(crate) lives: Lives,
    /// The Chat View replies waiting for their outcome ([`crate::reply_book`]).
    pub(crate) replies: Arc<crate::reply_book::ReplyBook>,
    /// The Artifacts opened on this phone.
    pub(crate) artifacts: crate::artifact::Artifacts,
    /// The past sessions being resumed now, (Host, agent, session id): one at a time each.
    pub(crate) resuming: Mutex<std::collections::HashSet<(SignKey, String, String)>>,
    /// Sessions a resume opened (or may have opened) whose Terminal the Host's list has not
    /// shown yet: resuming them again is that Terminal ([`crate::history`]).
    pub(crate) pending_resumes:
        Mutex<std::collections::HashMap<(SignKey, String, String), crate::history::PendingResume>>,
    /// The one Ring change running now (its reservation).
    mutation: Mutex<Option<changes::Mutation>>,
    /// A resume of the pending change runs; `settle_kick` cuts its wait short.
    settling: AtomicBool,
    settle_kick: AtomicBool,
    /// A removal check runs.
    checking_removal: AtomicBool,
    /// This phone's own join is being reconciled; `join_kick` cuts its wait short.
    reconciling_join: AtomicBool,
    join_kick: AtomicBool,
    /// Refusals at an unchanged signed head: the backoff before dialing again.
    pub(crate) refusals: Mutex<changes::Refusals>,
    /// Startup Parameters Relaunches the app may still withdraw ([`crate::control`]).
    pub(crate) applies: Mutex<crate::control::Applies>,
    /// Rights changes the app may still withdraw ([`crate::rights`]).
    pub(crate) rights_ops: Mutex<crate::rights::Ops>,
    /// Tests: [`Config::crash_at`] fired.
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))]
    crashed: AtomicBool,
}

/// One owner per store in this process: a second open gets the first one.
static OWNERS: Mutex<Vec<(PathBuf, Weak<Core>)>> = Mutex::new(Vec::new());

pub(crate) fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Core {
    /// Opens the store (no network, no unwrap), or returns this process's owner of it with
    /// `listener` in place of the old one.
    pub(crate) fn open(
        cfg: Config,
        listener: Arc<dyn RingListener>,
    ) -> Result<(Arc<Core>, u64), FfiError> {
        let store = Store::new(cfg.data_dir.clone());
        store.ensure_dir()?;
        let key = cfg
            .data_dir
            .canonicalize()
            .unwrap_or_else(|_| cfg.data_dir.clone());
        let mut owners = lk(&OWNERS);
        owners.retain(|(_, w)| w.strong_count() > 0);
        if let Some(core) = owners
            .iter()
            .find(|(p, _)| *p == key)
            .and_then(|(_, w)| w.upgrade())
        {
            drop(owners); // Attachment/listener teardown may re-enter open; never under registry.
            let lease = {
                let running = lk(&core.pair_cancel);
                if let Some(p) = running.as_ref() {
                    p.stop();
                }
                core.lease.fetch_add(1, Ordering::AcqRel) + 1
            };
            core.disp.set_listener_for_lease(lease, Some(listener));
            // The watches belong to the attachment before (an old JS runtime).
            core.chats.revoke_for_lease(lease);
            core.lives.revoke_for_lease(lease);
            // So do its replies' waiters: their promises are gone with it.
            core.replies.attach(lease);
            return Ok((core, lease));
        }
        let lock = store.lock()?;
        let device = store.load_device()?;
        let chain = store.load_chain()?;
        let pending = store.load_pending()?;
        let aside = store.load_aside();
        let joining = store.load_join()?;
        let reads = store.load_reads();
        let completion_reads = store.load_completion_reads();
        let notices = store.load_notices();
        let offered = store.load_prefs().startup_parameters;
        let carrier =
            ottiri_protocol::projects::Carrier::new(store.load_projects(), store.load_roles());
        let ent_cache = store.load_entitlement();
        let push_dir = crate::push::files::PushDir::new(cfg.push_dir.clone());
        let push = crate::push::load(&store, &push_dir);
        let (tx, rx) = mpsc::channel::<Job>();
        let protocol = cfg.protocol;
        let replies = crate::reply_book::ReplyBook::new(cfg.reply_book_wait);
        let core = Arc::new_cyclic(|w: &Weak<Core>| {
            let snap = w.clone();
            let disp = Dispatcher::start(
                listener,
                cfg.coalesce,
                Box::new(move || snap.upgrade().map(|c| c.snapshot())),
            );
            Core {
                cfg,
                store,
                push_dir,
                push_revision: AtomicU64::new(1),
                foreground: AtomicBool::new(true),
                push_refresh_pending: AtomicBool::new(false),
                push_publish: Mutex::new(()),
                _lock: lock,
                st: Mutex::new(St {
                    device,
                    chain,
                    keys_unavailable: false,
                    link: Link::Idle,
                    link_changes: 0,
                    presence: HashMap::new(),
                    live: None,
                    hosts: HashMap::new(),
                    reads,
                    completion_reads,
                    notices,
                    notices_again: Default::default(),
                    carrier,
                    offered,
                    pairing: false,
                    attaching: None,
                    live_entitlement: None,
                    ent_cache,
                    gateway_keys: GatewayKeys::default(),
                    hosted_origin: normalize_origin(HOSTED_RELAY_URL).ok(),
                    quota_until: None,
                    published: None,
                    push,
                    pending,
                    outcome: None,
                    aside,
                    joining,
                    join_not_done: None,
                }),
                ops: Mutex::new(tx),
                disp,
                pair_cancel: Mutex::new(None),
                next_pairing: AtomicU64::new(1),
                gen: AtomicU64::new(0),
                next_worker: AtomicU64::new(1),
                gate: Mutex::new(()),
                lease: AtomicU64::new(1),
                protocol: Mutex::new(protocol),
                chats: Chats::new(w.clone()),
                lives: Lives::new(w.clone()),
                replies,
                artifacts: Default::default(),
                resuming: Mutex::new(Default::default()),
                pending_resumes: Mutex::new(Default::default()),
                mutation: Mutex::new(None),
                settling: AtomicBool::new(false),
                settle_kick: AtomicBool::new(false),
                checking_removal: AtomicBool::new(false),
                reconciling_join: AtomicBool::new(false),
                join_kick: AtomicBool::new(false),
                crashed: AtomicBool::new(false),
                refusals: Mutex::new(Default::default()),
                applies: Mutex::new(Default::default()),
                rights_ops: Mutex::new(Default::default()),
            }
        });
        let w = Arc::downgrade(&core);
        std::thread::Builder::new()
            .name("ottiri-ffi-ops".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let Some(core) = w.upgrade() else { return };
                    job(&core);
                }
            })
            .map_err(FfiError::internal)?;
        owners.push((key, Arc::downgrade(&core)));
        drop(owners);
        // An interrupted set-aside finishes, an interrupted join is reconciled: before the
        // app sees anything.
        core.recover_at_open()?;
        core.changed();
        Ok((core, 1))
    }

    pub(crate) fn st(&self) -> MutexGuard<'_, St> {
        lk(&self.st)
    }

    pub(crate) fn changed(&self) {
        self.disp.changed();
    }

    pub(crate) fn generation(&self) -> u64 {
        self.gen.load(Ordering::Acquire)
    }

    /// Ends the current generation: nothing started under it installs, stores or reports
    /// anything any more. A pairing and a Ring change stop unless they are committing or
    /// published already.
    fn bump(&self) {
        {
            let _g = lk(&self.gate);
            self.gen.fetch_add(1, Ordering::AcqRel);
            if let Some(p) = lk(&self.pair_cancel).as_ref() {
                p.stop();
            }
        }
        self.cancel_change();
        self.hook(Phase::Invalidated);
    }

    pub(crate) fn next_worker_id(&self) -> u64 {
        self.next_worker.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn hook(&self, p: Phase) {
        if let Some(h) = &self.cfg.hook {
            h(p);
        }
    }

    /// Runs the hook at `p`; true (once per process owner): the test simulates the app
    /// dying here.
    pub(crate) fn crash(&self, p: Phase) -> bool {
        self.hook(p);
        #[cfg(any(test, feature = "test-support"))]
        return self.cfg.crash_at == Some(p) && !self.crashed.swap(true, Ordering::AcqRel);
        #[cfg(not(any(test, feature = "test-support")))]
        false
    }

    /// Writes `ring.json` (tests can make it fail).
    pub(crate) fn write_chain(&self, chain: &RosterChain) -> Result<(), FfiError> {
        #[cfg(any(test, feature = "test-support"))]
        if self
            .cfg
            .fail_chain_writes
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Acquire))
        {
            return Err(FfiError::storage("injected ring.json write failure"));
        }
        self.store.save_chain(chain)
    }

    /// Runs `f` on the operation queue; its result as a future.
    pub(crate) fn enqueue<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Arc<Core>) -> T + Send + 'static,
    ) -> futures_channel::oneshot::Receiver<T> {
        let (tx, rx) = futures_channel::oneshot::channel();
        let job: Job = Box::new(move |core| {
            let _ = tx.send(f(core));
        });
        let _ = lk(&self.ops).send(job);
        rx
    }

    // ---- What the app sees --------------------------------------------------------------

    fn me(&self, st: &St) -> Option<MemberView> {
        let d = st.device.as_ref()?;
        let chain = st.chain.as_ref()?;
        let presence = st
            .presence
            .get(&d.sign_key)
            .map(PresenceView::from)
            .unwrap_or(PresenceView::Unknown);
        Some(match chain.head().member(&d.sign_key) {
            Some(m) => MemberView::new(m, presence, true),
            // Removed: what this phone knows about itself.
            None => MemberView {
                sign_key: d.sign_key.to_b64(),
                name: d.name.clone(),
                role: RosterRole::Mobile,
                presence,
                is_me: true,
            },
        })
    }

    fn summary(&self, st: &St) -> Option<RingSummary> {
        let chain = st.chain.as_ref()?;
        let head = chain.head();
        Some(RingSummary {
            ring_id: head.ring_id().as_str().to_string(),
            relay_url: head.roster().relay_url.clone(),
            roster_version: head.version(),
            me: self.me(st)?,
        })
    }

    pub(crate) fn status(&self) -> DeviceStatus {
        let st = self.st();
        if st.keys_unavailable {
            return DeviceStatus::KeysUnavailable {
                ring: self.summary(&st),
            };
        }
        match (&st.device, self.summary(&st)) {
            (Some(d), Some(ring)) => DeviceStatus::Paired {
                ring,
                protection: d.protection(),
            },
            (None, Some(ring)) => DeviceStatus::KeysUnavailable { ring: Some(ring) },
            _ => DeviceStatus::Unpaired {
                notice: changes::notice(st.aside.as_ref()).or_else(|| st.join_not_done.clone()),
                joining: st.joining.is_some(),
            },
        }
    }

    pub(crate) fn snapshot(&self) -> RingSnapshot {
        let st = self.st();
        let me_key = st.device.as_ref().map(|d| d.sign_key);
        let Some(chain) = st.chain.as_ref() else {
            return RingSnapshot {
                relay_hosted: matches!(st.link, Link::Connected { limited: true }),
                link: st.link.clone(),
                me: None,
                members: vec![],
                hosts: vec![],
                roster_version: 0,
                entitlement: None,
                own_entitlement: None,
                support_id: None,
                notice: None,
                ring_id: None,
                machines: vec![],
                pending: None,
                outcome: st.outcome.clone(),
                offered_parameters: vec![],
                projects: vec![],
                roles: vec![],
            };
        };
        let head = chain.head();
        let presence = |k: &SignKey| {
            st.presence
                .get(k)
                .map(PresenceView::from)
                .unwrap_or(PresenceView::Unknown)
        };
        let members: Vec<MemberView> = head
            .roster()
            .members
            .iter()
            .map(|m| MemberView::new(m, presence(&m.sign_key), Some(m.sign_key) == me_key))
            .collect();
        let mut hosts: Vec<HostView> = head
            .roster()
            .members
            .iter()
            .filter(|m| m.role == Role::Daemon)
            .map(|m| {
                let member = MemberView::new(m, presence(&m.sign_key), false);
                let mut v = match st.hosts.get(&m.sign_key) {
                    Some(h) => h.view(member),
                    None => HostView {
                        member,
                        session: HostSession::Offline,
                        daemon: None,
                        features: None,
                        terminals: vec![],
                        stale: false,
                        synced_at_ms: None,
                        session_epoch: 0,
                        list_revision: 0,
                        rights_revision: 0,
                        push: PushHostState::Off,
                        push_thread: String::new(),
                    },
                };
                v.push_thread = ottiri_protocol::ring::push::collapse_id(&m.sign_key);
                for t in &mut v.terminals {
                    st.notices.over(m.sign_key, t);
                    let key = (m.sign_key, t.id.clone());
                    t.unread = match v.features {
                        Some(f) if f.notices => t
                            .notices
                            .iter()
                            .any(|n| !n.seen && matches!(&*n.kind, "finished" | "stopped")),
                        Some(f) if f.completion_attention => {
                            completion_unread(t, st.completion_reads.get(&key))
                        }
                        Some(_) => unread(t, st.reads.get(&key).copied()),
                        None => false,
                    };
                }
                v
            })
            .collect();
        let projects = crate::projects::fill(&st, &mut hosts);
        let now = ent::now_s();
        let ring = head.ring_id();
        let live = st.live_entitlement.as_deref();
        let hosted_until = ent::hosted_until(live, &st.ent_cache, ring, &st.gateway_keys);
        let entitlement = ent::best(live, &st.ent_cache, ring, &st.gateway_keys, now)
            .map(|c| c.view(now, hosted_until));
        let my_key = me_key.as_ref().map(|k| k.to_b64());
        let own_entitlement = my_key
            .as_deref()
            .and_then(|k| ent::own_view(&st.ent_cache, ring, k));
        let support_id = my_key.as_deref().map(|k| format!("{}.{k}", ring.as_str()));
        let relay_hosted = matches!(st.link, Link::Connected { limited: true })
            || st
                .hosted_origin
                .as_ref()
                .is_some_and(|o| normalize_origin(&head.roster().relay_url).is_ok_and(|r| &r == o));
        RingSnapshot {
            link: st.link.clone(),
            me: self.me(&st),
            members,
            hosts,
            roster_version: head.version(),
            entitlement,
            own_entitlement,
            support_id,
            relay_hosted,
            notice: st
                .quota_until
                .filter(|r| now < *r)
                .map(|reset_at| RelayNotice::Quota { reset_at }),
            ring_id: Some(ring.as_str().to_string()),
            machines: changes::machines(head, me_key.as_ref(), &presence),
            pending: st.pending.as_ref().map(changes::pending_view),
            outcome: st.outcome.clone(),
            offered_parameters: crate::offered::views(&st.offered),
            projects,
            roles: crate::roles::all(&st),
        }
    }

    // ---- Read marks ---------------------------------------------------------------------

    /// Local observation only. Capable Hosts require the exact applicable current/last-known
    /// UUID; delayed observations cannot read or overwrite a newer completion. Numeric marks
    /// advance only for a Host whose features are known and lack completion identities.
    pub(crate) fn mark_read(
        &self,
        host: &str,
        terminal: &str,
        status_at_ms: u64,
        completion_id: Option<String>,
    ) {
        let Ok(key) = SignKey::parse(host) else {
            return;
        };
        if terminal.is_empty() {
            return;
        }
        {
            let mut st = self.st();
            // Only a Terminal this phone still knows: a mark for a Host that left the Roster
            // or a Terminal its newest list no longer has would never be pruned again.
            let host = st
                .chain
                .as_ref()
                .and_then(|c| c.head().member(&key).cloned());
            if !host.is_some_and(|m| m.role == Role::Daemon) {
                return;
            }
            let Some(h) = st.hosts.get(&key).filter(|h| h.daemon_known()) else {
                return;
            };
            let Some(t) = h.known_terminal(terminal) else {
                return;
            };
            let k = (key, terminal.to_string());
            let Some(features) = h.read_features() else {
                return;
            };
            if features.completion_attention {
                let Some(id) = completion_id.and_then(|id| id.parse::<uuid::Uuid>().ok()) else {
                    return;
                };
                if t.completion_attention
                    .as_ref()
                    .map(|a| a.completion_id.as_str())
                    != Some(id.to_string().as_str())
                    || st.completion_reads.get(&k) == Some(&id)
                {
                    return;
                }
                st.completion_reads.insert(k, id);
            } else {
                if st.reads.get(&k).is_some_and(|m| *m >= status_at_ms) {
                    return;
                }
                st.reads.insert(k, status_at_ms);
            }
        }
        self.save_reads();
        self.changed();
    }

    /// Writes the read marks on the operation queue (after a forget's wipe: nothing).
    pub(crate) fn save_reads(&self) {
        drop(self.enqueue(|core| {
            let reads = {
                let st = core.st();
                if st.chain.is_none() {
                    return;
                }
                let seen = (st.reads.clone(), st.completion_reads.clone());
                (seen.0, seen.1, st.notices.clone())
            };
            // A failed write keeps them in memory; the next change writes them again.
            let _ = core.store.save_reads(&reads.0, &reads.1, &reads.2);
        }));
    }

    /// Writes the lists of Projects and roles on the operation queue, like the read marks.
    pub(crate) fn save_projects(&self) {
        drop(self.enqueue(|core| {
            let (list, roles) = {
                let st = core.st();
                if st.chain.is_none() {
                    return;
                }
                (st.carrier.list().clone(), st.carrier.roles().clone())
            };
            let _ = core.store.save_projects(&list);
            let _ = core.store.save_roles(&roles);
        }));
    }

    // ---- Preferences --------------------------------------------------------------------

    /// The Host the last new chat started on (`prefs.json`).
    pub(crate) fn last_chat_host(&self) -> Option<String> {
        self.store.load_prefs().last_chat_host
    }

    /// Remembers `host` as the Host of the last new chat, on the operation queue (after a
    /// forget's wipe: nothing).
    pub(crate) fn set_last_chat_host(&self, host: String) {
        drop(self.enqueue(move |core| {
            if core.st().chain.is_none() {
                return;
            }
            let mut p = core.store.load_prefs();
            if p.last_chat_host.as_deref() == Some(host.as_str()) {
                return;
            }
            p.last_chat_host = Some(host);
            // A failed write only loses the default.
            let _ = core.store.save_prefs(&p);
        }));
    }

    /// The App lock's timeout in seconds (`prefs.json`; the default when absent or
    /// unreadable).
    pub(crate) fn app_lock_after_s(&self) -> u32 {
        self.store.load_prefs().app_lock_after_s()
    }

    /// Stores the App lock's timeout on the operation queue; resolves once it is written (a
    /// security setting is never lost silently). Only one of the offered choices, and only
    /// while paired (a forget's wipe brings back the default).
    pub(crate) fn set_app_lock_after_s(
        &self,
        s: u32,
    ) -> futures_channel::oneshot::Receiver<Result<(), FfiError>> {
        self.enqueue(move |core| {
            if !crate::store::APP_LOCK_CHOICES_S.contains(&s) {
                return Err(FfiError::internal("not an App lock timeout"));
            }
            if core.st().chain.is_none() {
                return Err(FfiError::NotPaired);
            }
            let mut p = core.store.load_prefs();
            p.app_lock_after_s = Some(s);
            core.store.save_prefs(&p)
        })
    }

    /// The starred Projects (`prefs.json`), oldest first.
    pub(crate) fn favourites(&self) -> Vec<FavouriteView> {
        favourite_views(&self.store.load_prefs().favourites)
    }

    /// Stars (`on`) or unstars Project `path` of Host `host` on the operation queue (so it
    /// is serialized with every other preference); resolves once it is written, with the
    /// favourites now. Idempotent; only while paired (a forget's wipe clears them); at most
    /// [`crate::store::FAVOURITES_MAX`]. Never sent anywhere.
    pub(crate) fn set_favourite(
        &self,
        host: String,
        path: String,
        name: String,
        on: bool,
    ) -> futures_channel::oneshot::Receiver<Result<Vec<FavouriteView>, FfiError>> {
        self.enqueue(move |core| {
            if SignKey::parse(&host).is_err() {
                return Err(FfiError::UnknownHost);
            }
            if path.is_empty() {
                return Err(FfiError::internal("no project"));
            }
            if core.st().chain.is_none() {
                return Err(FfiError::NotPaired);
            }
            let mut p = core.store.load_prefs();
            let at = p
                .favourites
                .iter()
                .position(|f| f.host == host && f.path == path);
            match (at, on) {
                (Some(_), true) | (None, false) => return Ok(favourite_views(&p.favourites)),
                (Some(i), false) => {
                    p.favourites.remove(i);
                }
                (None, true) => {
                    if p.favourites.len() >= crate::store::FAVOURITES_MAX {
                        return Err(FfiError::internal("too many favourites"));
                    }
                    let name: String = name.trim().chars().take(FAVOURITE_NAME_MAX).collect();
                    p.favourites.push(crate::store::Favourite {
                        host,
                        path,
                        name,
                        added_at_ms: hosts::now_ms(),
                    });
                }
            }
            core.store.save_prefs(&p)?;
            Ok(favourite_views(&p.favourites))
        })
    }

    // ---- Keys ---------------------------------------------------------------------------

    /// Unwraps this phone's keys; remembers (and reports) a vault that cannot any more.
    fn unwrap_keys(&self, d: &DeviceFile) -> Result<Arc<DeviceKeys>, FfiError> {
        let r = d.blob().and_then(|blob| {
            match self
                .cfg
                .vault
                .unwrap(&d.vault.alg, &blob, &vault::aad(&d.sign_key))
            {
                Ok(plain) if plain.len() == SEEDS_LEN => {
                    let mut sign = Zeroizing::new([0u8; 32]);
                    let mut noise = Zeroizing::new([0u8; 32]);
                    sign.copy_from_slice(&plain[..32]);
                    noise.copy_from_slice(&plain[32..]);
                    let keys = DeviceKeys::from_seeds(&sign, &noise);
                    if keys.sign_key() == d.sign_key && keys.noise_key() == d.noise_key {
                        Ok(Arc::new(keys))
                    } else {
                        Err(FfiError::KeysUnavailable)
                    }
                }
                Ok(_) => Err(FfiError::KeysUnavailable),
                Err(VaultError::Unavailable(_)) => Err(FfiError::KeysUnavailable),
                Err(VaultError::Failed(m)) => Err(FfiError::Keystore { message: m }),
            }
        });
        if matches!(r, Err(FfiError::KeysUnavailable)) {
            self.st().keys_unavailable = true;
            self.changed();
        }
        r
    }

    /// New keys, wrapped and on disk before they are used anywhere. A set-aside notice goes
    /// first: keys next to a marker would read as an unfinished set-aside at the next start.
    fn create_keys(&self, name: &str) -> Result<(Arc<DeviceKeys>, DeviceFile), FfiError> {
        self.store.clear_aside()?;
        {
            let mut st = self.st();
            st.aside = None;
            st.join_not_done = None;
        }
        self.changed();
        let keys = DeviceKeys::generate().map_err(FfiError::internal)?;
        let (sign, noise) = keys.seeds();
        let mut plain = Zeroizing::new(Vec::with_capacity(SEEDS_LEN));
        plain.extend_from_slice(&sign[..]);
        plain.extend_from_slice(&noise[..]);
        let w = self
            .cfg
            .vault
            .wrap(&plain, &vault::aad(&keys.sign_key()))
            .map_err(|e| FfiError::Keystore {
                message: e.to_string(),
            })?;
        let d = DeviceFile {
            v: 1,
            sign_key: keys.sign_key(),
            noise_key: keys.noise_key(),
            name: name.to_string(),
            protection: w.protection.as_str().to_string(),
            vault: VaultBlob {
                alg: w.alg,
                blob: b64::encode(&w.blob),
            },
        };
        self.store.save_device(&d)?;
        Ok((Arc::new(keys), d))
    }

    // ---- Pairing ------------------------------------------------------------------------

    pub(crate) fn pair(
        &self,
        lease: u64,
        offer: String,
        device_name: String,
    ) -> Result<futures_channel::oneshot::Receiver<Result<RingSummary, FfiError>>, FfiError> {
        let offer = Zeroizing::new(offer);
        let parsed = PairingOffer::parse(&offer).map_err(|_| FfiError::InvalidOffer {
            message: "invalid_code".into(),
        })?;
        let ttl = parsed.expires_at.saturating_sub(ent::now_s()).min(600);
        if ttl == 0 {
            return Err(FfiError::from(PairError::Expired));
        }
        let deadline = Instant::now() + Duration::from_secs(ttl);
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        if !self.lease_is(lease) {
            return Err(FfiError::from(PairError::Cancelled));
        }
        self.hook(Phase::BeforePairReservation);
        let (id, gen);
        {
            let _g = lk(&self.gate);
            let mut st = self.st();
            if st.chain.is_some() {
                return Err(FfiError::AlreadyPaired);
            }
            // An unresolved own join blocks a new pairing: a second attempt (maybe in another
            // Ring) must not overwrite the record while the first may still land.
            if st.pairing || st.joining.is_some() || st.pending.is_some() {
                return Err(FfiError::Busy);
            }
            // Checked again under the lock that changes the lease: a replaced attachment
            // never reserves.
            let mut running = lk(&self.pair_cancel);
            if !self.lease_is(lease) {
                return Err(FfiError::from(PairError::Cancelled));
            }
            id = self.next_pairing.fetch_add(1, Ordering::Relaxed);
            gen = self.generation();
            st.pairing = true;
            *running = Some(Pairing {
                id,
                lease,
                deadline,
                cancel: cancel.clone(),
                admitted: false,
            });
        }
        Ok(self.enqueue(move |core| {
            let r = core.pair_job(gen, id, &cancel, &offer, &device_name);
            // The slot first: `pairing` keeps the next one out until it is free.
            *lk(&core.pair_cancel) = None;
            core.st().pairing = false;
            r
        }))
    }

    fn pair_job(
        self: &Arc<Self>,
        gen: u64,
        id: u64,
        cancel: &Cancel,
        offer: &str,
        device_name: &str,
    ) -> Result<RingSummary, FfiError> {
        let cancelled = || FfiError::from(PairError::Cancelled);
        let stale = || cancel.load(Ordering::Acquire) || self.generation() != gen;
        if stale() {
            return Err(cancelled());
        }
        if self.st().chain.is_some() {
            return Err(FfiError::AlreadyPaired);
        }
        let offer = PairingOffer::parse(offer).map_err(|e| FfiError::InvalidOffer {
            message: e.to_string(),
        })?;
        let name = member_name(device_name, "phone");
        // The same keys for every attempt: a Desktop that committed an attempt this phone
        // never finished takes them again (same keys, same role).
        let existing = self.st().device.clone();
        let (keys, device) = match existing {
            Some(mut d) => {
                let keys = self.unwrap_keys(&d)?;
                if d.name != name {
                    d.name = name.clone();
                    self.store.save_device(&d)?;
                }
                (keys, d)
            }
            None => self.create_keys(&name)?,
        };
        self.st().device = Some(device);
        if stale() {
            return Err(cancelled());
        }
        // A cancelled attempt reports `cancelled`, whatever the step it was in said.
        let refused = |e: PairError| {
            if stale() {
                cancelled()
            } else {
                FfiError::from(e)
            }
        };
        // Set once the join record is stored: the proofs may leave from then on, and a
        // failure no longer means "not joined".
        let recorded: Mutex<Option<JoinRecord>> = Mutex::new(None);
        let crashed = AtomicBool::new(false);
        // The phone signs its own Mobile enrollment over the Relay-held proposal. Scanning the
        // QR is the user's consent, so `confirm` approves once the proposal verified against
        // every QR anchor (Ring, Relay, approver keys, the head the offer was issued at). An
        // "already enrolled" answer (an earlier attempt's acknowledgment or local save was
        // lost) carries the verified chain without a new version; it is kept the same way.
        let until = Instant::now() + Duration::from_secs(600);
        // A cancel (or a forget, a reload) stops the exchange only until this phone
        // consents; from then on it never declines and the result is fenced at
        // the commit below. The protocol sees a cancel flag that stops following
        // ours at the consent.
        let exchange = ConsentFence::start(self, gen, cancel);
        let enrolled = adopt_mobile_as_guest_with_ready(
            &MobileAdoptionRequest {
                offer: &offer,
                keys: keys.clone(),
                name: &name,
                until,
            },
            &self.cfg.pair,
            Some(&exchange.cancel),
            || Ok(()),
            |consent| {
                check_offer_anchor(&offer, consent.verified)?;
                self.hook(Phase::Consenting);
                if !exchange.consent() {
                    // Cancelled before the consent: an authenticated decline.
                    return Ok(false);
                }
                // Scanning the code is the consent: no decline from here on. The
                // join record goes to disk before the proofs leave this phone, so an
                // interrupted join finishes by itself. Not stored: nothing is
                // released (an authenticated decline).
                let h = &consent.verified.handle;
                let record = JoinRecord {
                    ring_id: h.ring_id.clone(),
                    relay_url: h.relay_url.clone(),
                    operation: h.operation.clone(),
                    predecessor_version: h.version,
                    predecessor_hash: h.head.clone(),
                    expires_at: h.expires_at,
                };
                if self.store.save_join(&record).is_err() {
                    return Ok(false);
                }
                *lk(&recorded) = Some(record);
                if self.crash(Phase::JoinRecorded) {
                    crashed.store(true, Ordering::Release);
                    return Ok(false);
                }
                Ok(true)
            },
        )
        .map_err(|e| {
            if crashed.load(Ordering::Acquire) {
                return FfiError::internal("simulated crash");
            }
            let record = lk(&recorded).clone();
            self.after_failed_join(gen, record, changes::refusal_definitive(&e));
            refused(e)
        })?;
        let chain = enrolled.chain;
        self.hook(Phase::Paired);
        // Cancelled after the Desktop may have committed: not activated here. With a join
        // record the join finishes by itself; without one (an "already enrolled"
        // answer) the keys stay and pairing again recovers. The chain is
        // staged first; the rename happens under the gate, so a cancel or a forget is
        // wholly before it (nothing kept) or wholly after it (paired, then forgotten).
        // From here on the join may have happened: any failure leaves it to the own-join
        // reconciliation, which retries until it is durably settled.
        let unsettled = || self.after_failed_join(gen, lk(&recorded).clone(), false);
        let staged = match self.store.stage_chain(&chain) {
            Ok(s) => s,
            Err(e) => {
                unsettled();
                return Err(e);
            }
        };
        let summary = {
            let _g = lk(&self.gate);
            if stale() {
                drop(_g);
                unsettled();
                return Err(cancelled());
            }
            if self.st().chain.is_some() {
                return Err(FfiError::AlreadyPaired);
            }
            // One short decision shared with cancel, a replaced attachment and dispose: once
            // admitted, they come too late.
            self.hook(Phase::BeforeCommitAdmission);
            if !self.admit(id) {
                drop(_g);
                unsettled();
                return Err(cancelled());
            }
            self.hook(Phase::Persisting);
            self.hook(Phase::CommitAdmitted);
            if let Err(e) = staged.commit().map_err(FfiError::storage) {
                drop(_g);
                unsettled();
                return Err(e);
            }
            let mut st = self.st();
            st.chain = Some(chain);
            st.keys_unavailable = false;
            st.joining = None;
            // The journal goes last, after the chain is in place; a leftover one is
            // dropped at the next start (a chain is stored).
            let _ = self.store.clear_join();
            self.summary(&st)
        };
        self.changed();
        summary.ok_or_else(|| FfiError::internal("the new chain does not list this phone"))
    }

    /// Whether pairing `id` may put its chain in place: still the running one, not stopped
    /// and in time. From then on nothing stops it.
    fn admit(&self, id: u64) -> bool {
        let mut running = lk(&self.pair_cancel);
        let Some(p) = running.as_mut().filter(|p| p.id == id) else {
            return false;
        };
        if Instant::now() >= p.deadline {
            p.stop();
        }
        p.admitted = !p.cancel.load(Ordering::Acquire);
        p.admitted
    }

    /// Stops the pairing attachment `lease` started, never another one's. Without the gate:
    /// it returns at once, also while a chain is being written.
    pub(crate) fn cancel_pairing(&self, lease: u64) {
        if let Some(p) = lk(&self.pair_cancel).as_ref().filter(|p| p.lease == lease) {
            p.stop();
        }
    }

    /// Tests: this phone in a Ring without a pairing. Makes (or reuses) its keys and keeps the
    /// chain `enroll` makes for them, as a finished pairing does.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn enroll_for_tests(
        &self,
        name: String,
        enroll: impl FnOnce(&DeviceKeys) -> RosterChain + Send + 'static,
    ) -> futures_channel::oneshot::Receiver<Result<(), FfiError>> {
        self.enqueue(move |core| {
            if core.st().chain.is_some() {
                return Err(FfiError::AlreadyPaired);
            }
            let existing = core.st().device.clone();
            let (keys, device) = match existing {
                Some(d) => (core.unwrap_keys(&d)?, d),
                None => core.create_keys(&name)?,
            };
            let chain = enroll(&keys);
            core.write_chain(&chain)?;
            {
                let mut st = core.st();
                st.device = Some(device);
                st.chain = Some(chain);
            }
            core.changed();
            Ok(())
        })
    }

    // ---- Connecting ---------------------------------------------------------------------

    pub(crate) fn connect(&self) -> futures_channel::oneshot::Receiver<Result<(), FfiError>> {
        let gen = self.generation();
        self.enqueue(move |core| core.connect_job(gen))
    }

    /// The person asks for the newest state: retries what waits, finds out which connections are
    /// dead and connects those again. Ends when every Host that can be reached has listed its
    /// Terminals, when trying failed, or at the limit; what came of it is in the snapshot. Does
    /// nothing without a connection the app wants ([`Core::connect`]).
    pub(crate) fn refresh(self: &Arc<Self>) -> futures_channel::oneshot::Receiver<()> {
        let (tx, rx) = futures_channel::oneshot::channel();
        let core = self.clone();
        // On a thread of its own: the operations that the app asks for meanwhile go on.
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-refresh".into())
            .spawn(move || {
                core.refresh_now();
                let _ = tx.send(());
            });
        rx
    }

    fn refresh_now(&self) {
        let end = Instant::now() + self.cfg.refresh_limit;
        let gen = self.generation();
        let (live, before) = {
            let st = self.st();
            let live = st.live.as_ref().filter(|l| l.gen == gen);
            (live.map(|l| l.connector.clone()), st.link_changes)
        };
        let Some(connector) = live else { return };
        let found = connector.check(self.cfg.check_within);
        if found != Check::Gone {
            hosts::hurry(self, &connector, self.cfg.check_within);
        }
        // A dial that fails at once is over before anyone sees it.
        let tried = Instant::now() + Duration::from_secs(1);
        // The Hosts follow the link a moment later: only what lasts counts.
        let mut since = None;
        while Instant::now() < end && self.generation() == gen {
            let (link, changes) = {
                let st = self.st();
                (st.link.clone(), st.link_changes)
            };
            let over = match link {
                // The end of the dead connection is not known here yet.
                Link::Connected { .. } if found == Check::Gone && changes == before => false,
                Link::Connected { limited } => limited || hosts::settled(self),
                Link::Connecting { .. } => false,
                Link::Waiting { .. } => Instant::now() > tried,
                Link::Idle | Link::Removed { .. } | Link::Stopped => true,
            };
            if !over {
                since = None;
            } else if since.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(150)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn connect_job(self: &Arc<Self>, gen: u64) -> Result<(), FfiError> {
        if self.generation() != gen {
            return Ok(());
        }
        let (device, chain) = {
            let st = self.st();
            if st.live.as_ref().is_some_and(|l| l.gen == gen) {
                return Ok(());
            }
            match (&st.device, &st.chain) {
                (Some(d), Some(c)) => (d.clone(), c.clone()),
                _ => return Err(FfiError::NotPaired),
            }
        };
        let keys = self.unwrap_keys(&device)?;
        // A loss the push opener found, or a seal due for rotation: settled before any Host
        // session can become Ready and register (the Connector's callbacks start sessions).
        if crate::push::ensure_seal(self, None, false).is_err() {
            // At least the members file again, until it is written (a failed write left it
            // removed: nobody is trusted meanwhile).
            crate::push::refresh_until_written(self);
        }
        {
            let _g = lk(&self.gate);
            if self.generation() != gen {
                return Ok(());
            }
            self.st().attaching = Some(gen);
        }
        let mut sc = SessionsConfig::new(keys.clone());
        sc.hs_timeout = self.cfg.hs_timeout;
        sc.open_timeout = self.cfg.open_timeout;
        let sessions = Sessions::new(sc, None);
        let mut client = RingClientConfig::new(chain, keys.clone());
        client.timeouts = self.cfg.timeouts;
        let mut cc = ConnectorConfig::new(client);
        cc.backoff_unit = self.cfg.backoff_unit;
        cc.stable_after = self.cfg.stable_after;
        let events = Arc::new(SessionEvents {
            sessions: sessions.clone(),
            next: Some(Arc::new(Events {
                core: Arc::downgrade(self),
                gen,
            })),
        });
        let connector = match Connector::start(cc, events) {
            Ok(c) => Arc::new(c),
            Err(e) => {
                self.st().attaching = None;
                return Err(FfiError::internal(e));
            }
        };
        sessions.attach(&connector);
        // The app connects only in the foreground (and disconnects in the background, which
        // ends the flag at the Relay); an inactive app says it is not in front while it keeps
        // the connection. The Connector says it again on every reconnect.
        connector.set_foreground(self.foreground.load(Ordering::Acquire));
        self.hook(Phase::ConnectStarted);
        {
            let _g = lk(&self.gate);
            let mut st = self.st();
            if st.attaching == Some(gen) {
                st.attaching = None;
            }
            if self.generation() == gen && st.live.is_none() {
                // Callbacks that came while starting were applied already; the
                // Connector's state now is at least as new as any of them.
                set_link(&mut st, Link::from(&connector.state()));
                if let Some(members) = connector.members() {
                    for m in members {
                        apply_presence(&mut st, m.member.sign_key, &m.presence);
                    }
                }
                st.live = Some(Live {
                    gen,
                    connector,
                    sessions,
                    keys,
                });
                drop(st);
                drop(_g);
                // The Relay can have closed it already. That is decided only with the keys above.
                self.check_if_removed(gen);
                hosts::reconcile(self);
                self.on_entitlement(gen);
                self.changed();
                return Ok(());
            }
        }
        // Superseded while starting: undo, say nothing.
        sessions.stop();
        connector.stop(background());
        Ok(())
    }

    /// Stops the connection and the Host workers; the snapshot goes back to `Idle`.
    fn teardown(&self, reason: ByeReason) {
        self.hook(Phase::TearingDown);
        let (live, workers) = {
            let mut st = self.st();
            let live = st.live.take();
            let workers: Vec<Worker> = st
                .hosts
                .values_mut()
                .filter_map(|h| h.stop_worker())
                .collect();
            set_link(&mut st, Link::Idle);
            st.presence.clear();
            st.live_entitlement = None;
            st.published = None;
            (live, workers)
        };
        for w in workers {
            w.stop();
        }
        if let Some(l) = live {
            l.sessions.stop();
            l.connector.stop(reason);
        }
        self.changed();
    }

    pub(crate) fn disconnect(&self) -> futures_channel::oneshot::Receiver<()> {
        self.bump();
        self.enqueue(|core| core.teardown(background()))
    }

    pub(crate) fn forget(&self) -> futures_channel::oneshot::Receiver<Result<(), FfiError>> {
        self.bump();
        self.chats.revoke_all();
        self.lives.revoke_all();
        self.replies.fail_all();
        self.artifacts.forget();
        self.enqueue(|core| {
            // The Hosts it can still reach stop pushing to this phone (best effort, bounded).
            crate::push::unregister_all(core, crate::push::UNREGISTER_WAIT);
            core.teardown(ByeReason::parse("reset").expect("a valid reason"));
            core.bump_push_revision();
            // Every push setting goes with the Ring: the triggers are all on again.
            core.st().push = crate::push::PushSt {
                triggers: (true, true, true),
                agent_words: true,
                ..Default::default()
            };
            core.store.wipe()?;
            // Under the push lock: an opener commits wholly before it or sees it.
            crate::push::wipe(core)?;
            core.cfg.vault.destroy().map_err(|e| FfiError::Keystore {
                message: e.to_string(),
            })?;
            {
                let mut st = core.st();
                st.device = None;
                st.chain = None;
                st.keys_unavailable = false;
                st.hosts.clear();
                st.reads.clear();
                st.completion_reads.clear();
                st.notices = Default::default();
                st.carrier = Default::default();
                st.offered.clear();
                st.ent_cache = EntitlementCache::default();
                st.quota_until = None;
                st.pending = None;
                st.outcome = None;
                st.aside = None;
                st.joining = None;
                st.join_not_done = None;
            }
            // Reservations belong to the Ring's Host sessions.
            lk(&core.pending_resumes).clear();
            core.changed();
            Ok(())
        })
    }

    /// The app is done with this handle (unmount, reload): no more calls into it, and the
    /// connection stops. Never waits on JavaScript.
    pub(crate) fn dispose(&self, lease: u64) {
        // The lease is compared and the generation ended under the lock that replaces an
        // attachment: a superseded handle never touches its successor. Without the gate, so
        // it does not wait for a chain being written.
        let generation = {
            let running = lk(&self.pair_cancel);
            if !self.lease_is(lease) {
                return;
            }
            if let Some(p) = running.as_ref() {
                p.stop();
            }
            self.gen.fetch_add(1, Ordering::AcqRel) + 1
        };
        self.disp.set_listener_for_lease(lease, None);
        self.chats.revoke_for_lease(lease);
        self.lives.revoke_for_lease(lease);
        // The app's promises of this attachment are gone with it (only this one's).
        self.replies.dispose(lease);
        self.hook(Phase::Invalidated);
        drop(self.enqueue(move |core| {
            if core.lease_is(lease) && core.generation() == generation {
                core.teardown(background());
            }
        }));
    }

    pub(crate) fn lease_is(&self, lease: u64) -> bool {
        self.lease.load(Ordering::Acquire) == lease
    }

    pub(crate) fn has_listener(&self) -> bool {
        self.disp.has_listener()
    }

    // ---- Connector events ---------------------------------------------------------------

    fn current(&self, gen: u64) -> bool {
        self.generation() == gen
    }

    pub(crate) fn protocol(&self) -> ProtocolRange {
        *lk(&self.protocol)
    }

    pub(crate) fn set_protocol(&self, r: ProtocolRange) {
        *lk(&self.protocol) = r;
    }

    fn on_state(self: &Arc<Self>, gen: u64, s: &LinkState) {
        if !self.current(gen) {
            return;
        }
        let connector = {
            let mut st = self.st();
            if !accepts(&st, gen) {
                return;
            }
            set_link(&mut st, Link::from(s));
            if matches!(s, LinkState::Connected { .. })
                && st.quota_until.is_some_and(|r| ent::now_s() >= r)
            {
                st.quota_until = None;
            }
            st.live.as_ref().map(|l| l.connector.clone())
        };
        if matches!(s, LinkState::Connected { .. }) {
            self.on_entitlement(gen);
            if let Some(members) = connector.and_then(|c| c.members()) {
                let mut st = self.st();
                for m in members {
                    apply_presence(&mut st, m.member.sign_key, &m.presence);
                }
            }
            // A Ring change whose outcome is open is settled on every connection.
            self.settle_pending();
        }
        if matches!(s, LinkState::Stopped { error: Some(_) }) {
            // Refused or closed as removed: only the Relay's signed history decides.
            self.check_removal(gen);
        }
        hosts::reconcile(self);
        self.changed();
    }

    fn on_roster(self: &Arc<Self>, gen: u64, chain: &RosterChain) {
        // A failed write keeps it in memory; the next roster event writes it again.
        let _ = self.accept_chain(gen, chain, false);
    }

    /// Takes `chain` as the head this phone trusts (of generation `gen`): written, then in
    /// memory. `durable`: a failed write is an error and nothing changes (a Ring change's
    /// journal is removed only after its chain is stored). `Ok(false)`: superseded.
    pub(crate) fn accept_chain(
        self: &Arc<Self>,
        gen: u64,
        chain: &RosterChain,
        durable: bool,
    ) -> Result<bool, FfiError> {
        if !self.current(gen) {
            return Ok(false);
        }
        {
            let _g = lk(&self.gate);
            if !self.current(gen) || !accepts(&self.st(), gen) {
                return Ok(false);
            }
            let newer = self
                .st()
                .chain
                .clone()
                .filter(|c| c.head().version() > chain.head().version());
            if let Some(current) = newer {
                // An older chain (a resume's read crossing a newer roster event). A durable
                // acceptance still means "on disk": the newer chain in memory may be one
                // whose write failed, so it is written now.
                if durable {
                    self.write_chain(&current)?;
                }
                return Ok(true);
            }
            // The head is accepted under the push publication lock, and the opener stops
            // trusting a removed Host first (no push lock: this never waits on the opener).
            let _publish = lk(&self.push_publish);
            crate::push::publish_head(self, chain);
            let saved = self.write_chain(chain);
            if durable {
                saved?;
            }
            let mut st = self.st();
            st.chain = Some(chain.clone());
            // The read marks of Hosts no longer in the Roster go.
            let daemons: Vec<SignKey> = chain
                .head()
                .roster()
                .members
                .iter()
                .filter(|m| m.role == Role::Daemon)
                .map(|m| m.sign_key)
                .collect();
            let before = st.reads.len() + st.completion_reads.len();
            st.reads.retain(|(h, _), _| daemons.contains(h));
            st.completion_reads.retain(|(h, _), _| daemons.contains(h));
            if st.notices.only(|h| daemons.contains(h))
                || st.reads.len() + st.completion_reads.len() != before
            {
                drop(st);
                self.save_reads();
            }
        }
        // The snapshot the push opener checks senders against follows the head (its members
        // file was published before the head was taken), until it is written.
        drop(self.enqueue(crate::push::refresh_until_written));
        hosts::reconcile(self);
        self.changed();
        Ok(true)
    }

    fn on_presence(self: &Arc<Self>, gen: u64, key: SignKey, p: &MemberPresence) {
        if !self.current(gen) {
            return;
        }
        {
            let mut st = self.st();
            if !accepts(&st, gen) {
                return;
            }
            apply_presence(&mut st, key, p);
        }
        hosts::reconcile(self);
        self.changed();
    }

    // ---- Subscriptions --------------------------------------------------------------------

    /// The Relay refused something for the Ring's quota: the notice holds until the next
    /// UTC midnight (the Relay's day).
    fn on_quota(&self, gen: u64) {
        if !self.current(gen) {
            return;
        }
        self.st().quota_until = Some(ent::next_utc_midnight(ent::now_s()));
        self.changed();
    }

    /// Reads the Relay's slot from the live connection, keeps a verified token in the cache,
    /// and, while connected, puts the cached install candidate on the Relay when the slot
    /// lacks it (once per connection; never from the caller's thread: this runs on the
    /// client's IO thread too).
    fn on_entitlement(self: &Arc<Self>, gen: u64) {
        if !self.current(gen) {
            return;
        }
        let Some(connector) = self
            .st()
            .live
            .as_ref()
            .filter(|l| l.gen == gen)
            .map(|l| l.connector.clone())
        else {
            // Still attaching: `connect_job` reads the slot once the connection is in place.
            return;
        };
        let slot = connector.entitlement();
        let publish = {
            let _g = lk(&self.gate);
            if !self.current(gen) {
                return;
            }
            let mut st = self.st();
            if !st.live.as_ref().is_some_and(|l| l.gen == gen) {
                return;
            }
            let Some(ring) = st.chain.as_ref().map(|c| c.head().ring_id().clone()) else {
                return;
            };
            let now = ent::now_s();
            st.live_entitlement = slot.clone();
            let St {
                ent_cache,
                gateway_keys,
                ..
            } = &mut *st;
            if let Some(t) = slot.as_deref() {
                if ent::consider(ent_cache, t, &ring, gateway_keys, now) {
                    // Kept in memory if the write fails; the next change writes it again.
                    let _ = self.store.save_entitlement(ent_cache);
                }
            }
            let mut publish = None;
            if matches!(st.link, Link::Connected { .. }) {
                if let Some(t) =
                    ent::to_publish(slot.as_deref(), &st.ent_cache, &ring, &st.gateway_keys, now)
                {
                    let mark = (connector.connection(), t.clone());
                    if st.published.as_ref() != Some(&mark) {
                        st.published = Some(mark);
                        publish = Some(t);
                    }
                }
            }
            publish
        };
        if let Some(token) = publish {
            let core = Arc::downgrade(self);
            let _ = std::thread::Builder::new()
                .name("ottiri-ffi-entitlement".into())
                .spawn(move || {
                    let Some(c) = core.upgrade() else { return };
                    c.hook(Phase::EntitlementPublish);
                    // Checked again and queued under the gate that every disconnect, forget
                    // and dispose takes to invalidate: a publication decided for an earlier
                    // generation or connection never goes out. Only the answer is awaited
                    // outside it.
                    let ticket = {
                        let _g = lk(&c.gate);
                        let ok = {
                            let st = c.st();
                            let mark = (connector.connection(), token.clone());
                            c.current(gen)
                                && st.live.as_ref().is_some_and(|l| {
                                    l.gen == gen && Arc::ptr_eq(&l.connector, &connector)
                                })
                                && st.published.as_ref() == Some(&mark)
                        };
                        if !ok {
                            return;
                        }
                        c.hook(Phase::EntitlementChecked);
                        let t = connector.put_entitlement_start(&token);
                        c.hook(Phase::EntitlementQueued);
                        t
                    };
                    let timeout = c.cfg.timeouts.request;
                    drop(c);
                    let r = ticket.and_then(|t| t.wait(timeout));
                    if let Some(c) = core.upgrade() {
                        if matches!(
                            &r,
                            Err(RingError::Relay {
                                code: ErrorCode::Quota,
                                ..
                            })
                        ) {
                            c.on_quota(gen);
                        }
                        c.changed();
                    }
                });
        }
        self.changed();
    }

    /// The Push Gateway's public keys (b64u raw Ed25519) that tokens are verified with.
    pub(crate) fn set_gateway_keys(self: &Arc<Self>, keys: Vec<String>) -> Result<(), FfiError> {
        let parsed = keys
            .iter()
            .map(|k| SignKey::parse(k).map_err(|_| FfiError::internal("not a gateway key")))
            .collect::<Result<Vec<_>, _>>()?;
        // The state's guard ends with this statement: `on_entitlement` takes it again.
        let live_gen = {
            let mut st = self.st();
            st.gateway_keys = GatewayKeys::new(&parsed);
            st.live.as_ref().map(|l| l.gen)
        };
        if let Some(gen) = live_gen {
            self.on_entitlement(gen);
        }
        self.changed();
        Ok(())
    }

    /// A signed registration for the Push Gateway (`POST /v2/register`, ADR-0010), on the
    /// operation queue. The device file, the chain and with it the Ring's id are taken under
    /// one lock; the result is refused (`Stale`) unless the Ring is `ring_id` before and after
    /// the keys were used, with the same identity: a Forget or a new pairing in between
    /// never yields a registration, and never one for another Ring. It carries the handle's
    /// `lease` and the generation `gen` the caller took before it checked its handle, as
    /// every fenced operation does: a dispose, a
    /// disconnect (the app left the foreground, where it locks), a Forget or a verified
    /// removal invalidates it at once, also while it waits on the queue or signs. Only this
    /// request is signed: there is no call that signs bytes the app chooses.
    pub(crate) fn gateway_request(
        &self,
        lease: u64,
        gen: u64,
        ring_id: String,
        req: gateway::RegisterRequest,
    ) -> futures_channel::oneshot::Receiver<Result<GatewayRegistration, FfiError>> {
        let valid = move |core: &Core| core.lease_is(lease) && core.current(gen);
        if !self.lease_is(lease) {
            let (tx, rx) = futures_channel::oneshot::channel();
            let _ = tx.send(Err(FfiError::Stale {
                reason: "ring-changed".into(),
            }));
            return rx;
        }
        self.enqueue(move |core| {
            let stale = |reason: &str| FfiError::Stale {
                reason: reason.into(),
            };
            let (device, chain, live_keys) = {
                let _g = lk(&core.gate);
                let st = core.st();
                if !valid(core) {
                    return Err(stale("ring-changed"));
                }
                if st.keys_unavailable {
                    return Err(FfiError::KeysUnavailable);
                }
                let (Some(d), Some(c)) = (st.device.clone(), st.chain.clone()) else {
                    return Err(FfiError::NotPaired);
                };
                if c.ring_id().as_str() != ring_id {
                    return Err(stale("ring-changed"));
                }
                let keys = st
                    .live
                    .as_ref()
                    .map(|l| l.keys.clone())
                    .filter(|k| k.sign_key() == d.sign_key);
                (d, c, keys)
            };
            // The vault is asked outside every lock; a connection's keys are the same ones.
            let keys = match live_keys {
                Some(k) => k,
                None => core.unwrap_keys(&device)?,
            };
            core.hook(Phase::GatewaySigning);
            let signed = gateway::sign_register(&chain, &*keys, &req).map_err(|e| match e {
                gateway::RegisterError::NotAMobile => stale("not_a_member"),
                gateway::RegisterError::Sign(e) => FfiError::internal(e),
            })?;
            let _g = lk(&core.gate);
            let st = core.st();
            let same = st
                .device
                .as_ref()
                .is_some_and(|d| d.sign_key == device.sign_key)
                && st
                    .chain
                    .as_ref()
                    .is_some_and(|c| c.ring_id() == chain.ring_id());
            if !same || st.keys_unavailable || !valid(core) {
                return Err(stale("ring-changed"));
            }
            Ok(GatewayRegistration {
                ring_id: chain.ring_id().as_str().to_string(),
                request: signed.request,
                sign_key: signed.sign_key,
                sig: signed.sig,
                rosters: signed.rosters,
            })
        })
    }

    /// Keeps (or with `None` drops) this phone's own entitlement as the gateway answered
    /// the registration signed by `sign_key` for `ring_id`; on the operation queue, written
    /// before it resolves. `Stale` (nothing written) unless that is still this phone's
    /// identity and Ring: an answer that arrives after a Forget or a new pairing is dropped.
    pub(crate) fn note_own_entitlement(
        &self,
        ring_id: String,
        sign_key: String,
        entitlement: Option<OwnEntitlement>,
    ) -> futures_channel::oneshot::Receiver<Result<(), FfiError>> {
        self.enqueue(move |core| {
            let _g = lk(&core.gate);
            let mut st = core.st();
            let (Some(d), Some(c)) = (st.device.as_ref(), st.chain.as_ref()) else {
                return Err(FfiError::NotPaired);
            };
            if c.ring_id().as_str() != ring_id || d.sign_key.to_b64() != sign_key {
                return Err(FfiError::Stale {
                    reason: "ring-changed".into(),
                });
            }
            let ring = c.ring_id().clone();
            let next = entitlement.map(|e| ent::own_record(&ring, &sign_key, &e));
            if st.ent_cache.phone == next {
                return Ok(());
            }
            let mut cache = st.ent_cache.clone();
            cache.phone = next;
            core.store.save_entitlement(&cache)?;
            st.ent_cache = cache;
            drop(st);
            core.changed();
            Ok(())
        })
    }

    /// Asks the Ring's Relay for the Roster chain as it is now and takes a newer one (the
    /// Push Gateway said this phone's chain is behind). Resolves with the head's version.
    /// Off the operation queue: it waits on the network.
    pub(crate) fn refresh_roster(
        self: &Arc<Self>,
    ) -> futures_channel::oneshot::Receiver<Result<u64, FfiError>> {
        let (tx, rx) = futures_channel::oneshot::channel();
        let core = self.clone();
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-roster".into())
            .spawn(move || {
                let _ = tx.send(core.refresh_roster_job());
            });
        rx
    }

    fn refresh_roster_job(self: &Arc<Self>) -> Result<u64, FfiError> {
        let (device, chain, live) = {
            let st = self.st();
            if st.keys_unavailable {
                return Err(FfiError::KeysUnavailable);
            }
            let (Some(d), Some(c)) = (st.device.clone(), st.chain.clone()) else {
                return Err(FfiError::NotPaired);
            };
            let live = st
                .live
                .as_ref()
                .map(|l| (l.gen, l.keys.clone(), l.connector.clone()));
            (d, c, live)
        };
        let keys = match &live {
            Some((_, k, _)) if k.sign_key() == device.sign_key => k.clone(),
            _ => self.unwrap_keys(&device)?,
        };
        let signer: Arc<dyn ottiri_protocol::ring::Signer> = keys;
        let newer = match ottiri_protocol::ring::relay::check_removal(
            &chain,
            signer,
            None,
            self.cfg.timeouts.connect,
        )
        .map_err(FfiError::from)?
        {
            ottiri_protocol::ring::relay::RemovalCheck::Member(c) => c,
            ottiri_protocol::ring::relay::RemovalCheck::Removed(evidence) => {
                // A verified removal, connected or not: the membership is set aside with the
                // same identity fence as the connection's own check (nothing is left to sign
                // with, and this phone's entitlement goes with it).
                let self_removal = self
                    .st()
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.kind == "remove" && p.self_removal);
                let reason = if self_removal { "self" } else { "removed" };
                self.set_aside_removed(reason, device.sign_key, evidence);
                return Err(FfiError::Stale {
                    reason: "not_a_member".into(),
                });
            }
        };
        if newer.head().version() <= chain.head().version() {
            return Ok(chain.head().version());
        }
        match live {
            Some((gen, _, connector)) => {
                if self.accept_chain(gen, &newer, false)? {
                    connector.set_chain(newer.clone());
                }
            }
            None => self.adopt_chain_offline(&device.sign_key, &chain, &newer)?,
        }
        let st = self.st();
        Ok(st.chain.as_ref().map_or(0, |c| c.head().version()))
    }

    /// Takes a newer verified chain while there is no connection (`accept_chain` is fenced
    /// to one): only if the Ring, the identity and the chain are still the ones it was read
    /// for, and no connection started meanwhile (its own roster events decide then).
    fn adopt_chain_offline(
        self: &Arc<Self>,
        me: &SignKey,
        from: &RosterChain,
        newer: &RosterChain,
    ) -> Result<(), FfiError> {
        {
            let _g = lk(&self.gate);
            let unchanged = {
                let st = self.st();
                st.live.is_none()
                    && st.attaching.is_none()
                    && st.device.as_ref().is_some_and(|d| &d.sign_key == me)
                    && st.chain.as_ref().is_some_and(|c| c.head() == from.head())
            };
            if !unchanged {
                return Ok(());
            }
            let _publish = lk(&self.push_publish);
            crate::push::publish_head(self, newer);
            self.write_chain(newer)?;
            self.st().chain = Some(newer.clone());
        }
        drop(self.enqueue(crate::push::refresh_until_written));
        self.changed();
        Ok(())
    }

    /// The Hosted Relay's URL (its origin is compared); an invalid one matches nothing.
    pub(crate) fn set_hosted_relay_url(&self, url: &str) {
        self.st().hosted_origin = normalize_origin(url).ok();
        self.changed();
    }

    /// Puts a token the app got from the Push Gateway on the Relay, unless the slot holds one
    /// at least as good. A verified token is cached first, whatever the Relay says.
    pub(crate) fn put_entitlement(
        self: &Arc<Self>,
        token: String,
    ) -> futures_channel::oneshot::Receiver<Result<PutOutcome, FfiError>> {
        let (tx, rx) = futures_channel::oneshot::channel();
        let gen = self.generation();
        let core = self.clone();
        // A thread that cannot start drops `tx`: the call fails as cancelled.
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-put-entitlement".into())
            .spawn(move || {
                let _ = tx.send(core.put_job(gen, &token));
            });
        rx
    }

    fn put_job(self: &Arc<Self>, gen: u64, token: &str) -> Result<PutOutcome, FfiError> {
        let invalid = |r: &str| {
            Ok(PutOutcome::Invalid {
                reason: r.to_string(),
            })
        };
        let (ring, keys, connector) = {
            let st = self.st();
            let Some(chain) = st.chain.as_ref() else {
                return invalid("not_paired");
            };
            (
                chain.head().ring_id().clone(),
                st.gateway_keys.clone(),
                st.live
                    .as_ref()
                    .filter(|l| l.gen == gen)
                    .map(|l| l.connector.clone()),
            )
        };
        let new = match Checked::new(token, &ring, &keys) {
            Ok(c) => c,
            Err(e) => return invalid(e.as_str()),
        };
        let now = ent::now_s();
        if new.verified {
            let _g = lk(&self.gate);
            let mut st = self.st();
            if self.current(gen) && st.chain.is_some() {
                let St {
                    ent_cache,
                    gateway_keys,
                    ..
                } = &mut *st;
                if ent::consider(ent_cache, token, &ring, gateway_keys, now) {
                    self.store.save_entitlement(ent_cache)?;
                }
            }
        }
        self.changed();
        let Some(c) = connector.filter(|_| self.current(gen)) else {
            return Ok(PutOutcome::NotConnected);
        };
        let slot = c
            .entitlement()
            .and_then(|t| Checked::new(&t, &ring, &keys).ok());
        if ent::slot_holds(slot.as_ref(), &new, now) {
            return Ok(PutOutcome::KeptBetter);
        }
        // Checked and queued under the gate, as an automatic publication is: nothing goes
        // out once a disconnect, forget or dispose invalidated this generation.
        let ticket = {
            let _g = lk(&self.gate);
            let live = self
                .st()
                .live
                .as_ref()
                .is_some_and(|l| l.gen == gen && Arc::ptr_eq(&l.connector, &c));
            if !self.current(gen) || !live {
                return Ok(PutOutcome::NotConnected);
            }
            c.put_entitlement_start(token)
        };
        let r = ticket.and_then(|t| t.wait(self.cfg.timeouts.request));
        self.changed();
        match r {
            Ok(()) => Ok(PutOutcome::Stored),
            Err(RingError::Closed(_)) => Ok(PutOutcome::NotConnected),
            Err(RingError::Relay { code, detail }) => {
                if code == ErrorCode::Quota {
                    self.on_quota(gen);
                }
                Ok(PutOutcome::Refused {
                    detail: detail.unwrap_or_else(|| code.as_str().to_string()),
                })
            }
            Err(e) => Err(FfiError::from(e)),
        }
    }

    // ---- Push ---------------------------------------------------------------------------

    pub(crate) fn push_revision(&self) -> u64 {
        self.push_revision.load(Ordering::Acquire)
    }

    pub(crate) fn bump_push_revision(&self) {
        self.push_revision.fetch_add(1, Ordering::AcqRel);
    }

    /// The app became active (`true`) or resigned it (`false`): what the Relay is told about
    /// this phone being in front, which holds the Ring's pushes back. Sticky: every
    /// later connection says it too.
    pub(crate) fn set_foreground(&self, on: bool) {
        self.foreground.store(on, Ordering::Release);
        // A confirmed rights change goes out while the app is in front, or not at all.
        if !on {
            crate::rights::withdraw_all(self);
        }
        let connector = self.st().live.as_ref().map(|l| l.connector.clone());
        if let Some(c) = connector {
            c.set_foreground(on);
        }
    }

    pub(crate) fn live_sessions(&self) -> Option<(u64, Sessions)> {
        self.st().live.as_ref().map(|l| (l.gen, l.sessions.clone()))
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.disp.stop();
        let st = self.st.get_mut().unwrap_or_else(|e| e.into_inner());
        for h in st.hosts.values_mut() {
            if let Some(w) = h.stop_worker() {
                w.stop_nowait();
            }
        }
        if let Some(l) = st.live.take() {
            l.sessions.stop();
            l.connector.abandon();
        }
    }
}

/// A favourite's name is kept to this many characters.
const FAVOURITE_NAME_MAX: usize = 200;

fn favourite_views(f: &[crate::store::Favourite]) -> Vec<FavouriteView> {
    f.iter()
        .map(|f| FavouriteView {
            host: f.host.clone(),
            path: f.path.clone(),
            name: f.name.clone(),
            added_at_ms: f.added_at_ms,
        })
        .collect()
}

/// A Host that names its completions: a missing name is no completion, whatever the time.
fn completion_unread(t: &TerminalView, mark: Option<&uuid::Uuid>) -> bool {
    t.agent_status == Some(AgentState::Finished)
        && t.exit_code.is_none()
        && t.completion_attention.as_ref().is_some_and(|a| {
            !a.input_handled
                && mark.map(ToString::to_string).as_deref() != Some(a.completion_id.as_str())
        })
}

/// Finished and not opened since: no mark, or a mark older than the finish. Without a
/// status time (an older Daemon) any mark counts.
fn unread(t: &TerminalView, mark: Option<u64>) -> bool {
    t.agent_status == Some(AgentState::Finished)
        && t.exit_code.is_none()
        && match t.status_at_ms {
            Some(at) => mark.is_none_or(|m| m < at),
            None => mark.is_none(),
        }
}

/// The cancel flag a pairing exchange sees: it follows the operation's own cancel and
/// the generation until [`ConsentFence::consent`], then never again.
struct ConsentFence {
    cancel: Cancel,
    state: Arc<Mutex<FenceState>>,
    stale: Box<dyn Fn() -> bool + Send + Sync>,
}

#[derive(PartialEq)]
enum FenceState {
    Open,
    Consented,
    Done,
}

impl ConsentFence {
    fn start(core: &Arc<Core>, gen: u64, ours: &Cancel) -> ConsentFence {
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(FenceState::Open));
        let (ours, core) = (ours.clone(), Arc::downgrade(core));
        let stale: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            ours.load(Ordering::Acquire) || core.upgrade().is_none_or(|c| c.generation() != gen)
        });
        let (c, st, watch) = (cancel.clone(), state.clone(), stale.clone());
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-consent".into())
            .spawn(move || loop {
                {
                    let s = lk(&st);
                    if *s != FenceState::Open {
                        return;
                    }
                    if watch() {
                        c.store(true, Ordering::Release);
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            });
        ConsentFence {
            cancel,
            state,
            stale: Box::new(move || stale()),
        }
    }

    /// The consent point: false when a cancel came first (the exchange is stopped).
    fn consent(&self) -> bool {
        let mut s = lk(&self.state);
        if self.cancel.load(Ordering::Acquire) || (self.stale)() {
            self.cancel.store(true, Ordering::Release);
            return false;
        }
        *s = FenceState::Consented;
        true
    }
}

impl Drop for ConsentFence {
    fn drop(&mut self) {
        *lk(&self.state) = FenceState::Done;
    }
}

/// Whether callbacks of generation `gen` count: its connection is installed or starting.
fn accepts(st: &St, gen: u64) -> bool {
    st.live.as_ref().is_some_and(|l| l.gen == gen) || st.attaching == Some(gen)
}

/// Every link change goes through here, so each new Relay connection gives a Host in
/// `NeedsUpdate` one fresh negotiation.
fn set_link(st: &mut St, link: Link) {
    let connected = |l: &Link| matches!(l, Link::Connected { .. });
    if connected(&link) && !connected(&st.link) {
        for h in st.hosts.values_mut() {
            h.relay_connected();
        }
    }
    st.link = link;
    st.link_changes += 1;
}

/// Every presence report goes through here, so a Host's `NeedsUpdate` latch sees each one.
fn apply_presence(st: &mut St, key: SignKey, p: &MemberPresence) {
    st.presence.insert(key, p.clone());
    if let Some(h) = st.hosts.get_mut(&key) {
        h.presence_changed(p);
    }
}

fn background() -> ByeReason {
    ByeReason::parse("background").expect("a valid reason")
}

/// Connector callbacks, fenced by the generation they were started under.
struct Events {
    core: Weak<Core>,
    gen: u64,
}

impl ConnectorEvents for Events {
    fn state(&self, s: &LinkState) {
        if let Some(c) = self.core.upgrade() {
            c.on_state(self.gen, s);
        }
    }

    fn roster(&self, chain: &RosterChain) {
        if let Some(c) = self.core.upgrade() {
            c.on_roster(self.gen, chain);
        }
    }

    fn presence(&self, key: SignKey, p: &MemberPresence) {
        if let Some(c) = self.core.upgrade() {
            c.on_presence(self.gen, key, p);
        }
    }

    fn error(&self, code: &ErrorCode, _to: Option<SignKey>) {
        if *code == ErrorCode::Quota {
            if let Some(c) = self.core.upgrade() {
                c.on_quota(self.gen);
            }
        }
    }

    fn entitlement(&self, _token: Option<&str>) {
        // The live slot is the Connector's (calls may cross).
        if let Some(c) = self.core.upgrade() {
            c.on_entitlement(self.gen);
        }
    }

    fn removed(&self) {
        if let Some(c) = self.core.upgrade() {
            c.check_removal(self.gen);
        }
    }
}

/// See [`crate::check_device_code`].
pub(crate) fn check_code(text: &str) -> Result<(), FfiError> {
    changes::check_device_code(text).map(|_| ())
}

/// `PairingOffer::parse`, without the secret.
pub(crate) fn preview(text: &str) -> Result<OfferPreview, FfiError> {
    let o = PairingOffer::parse(text).map_err(|e| FfiError::InvalidOffer {
        message: e.to_string(),
    })?;
    Ok(OfferPreview {
        ring_id: o.ring_id.as_str().to_string(),
        relay_url: o.relay_url.clone(),
        desktop_sign_key: o.sign_key.to_b64(),
        expires_at: o.expires_at,
    })
}

#[cfg(test)]
mod completion_attention_tests {
    use super::*;
    #[test]
    fn an_unnamed_completion_never_uses_the_time() {
        let info = ottiri_protocol::msg::TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            terminal: uuid::Uuid::nil(),
            spec: Default::default(),
            meta: Default::default(),
            created_at_ms: 0,
            pid: None,
            exit_code: None,
            agent_status: Some(ottiri_protocol::msg::AgentStatus::Finished),
            status_at_ms: Some(99),
            background: None,
            completion_attention: None,
            last_line: None,
            artifacts: Vec::new(),
            permission_prompt: None,
            input_refused: false,
            input_held: false,
            own_screen: false,
            conversation: None,
            older_agent: None,
            place: None,
            projects: None,
            quiet: false,
        };
        let mut t = TerminalView::from(&info);
        assert!(unread(&t, None), "without names the time decides");
        assert!(
            !completion_unread(&t, None),
            "with names there is no completion"
        );
        let f = uuid::Uuid::new_v4();
        t.completion_attention = Some(crate::types::CompletionAttentionView {
            completion_id: f.to_string(),
            input_handled: false,
        });
        assert!(
            !unread(&t, Some(u64::MAX)),
            "the time mark is deliberately high"
        );
        assert!(
            completion_unread(&t, None),
            "a time mark cannot suppress a UUID"
        );
        assert!(!completion_unread(&t, Some(&f)));
        t.completion_attention.as_mut().unwrap().input_handled = true;
        assert!(!completion_unread(&t, None));
        t.agent_status = Some(AgentState::Working);
        assert!(!completion_unread(&t, None));
        assert_eq!(t.agent_status, Some(AgentState::Working));
    }
}
