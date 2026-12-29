//! [`DesktopRing`]: this Desktop's place in the Ring. It keeps the Roster chain, a Relay
//! connection through the [`Connector`], signs what this Desktop decides (a phone enrolled, a
//! device removed), and builds the [`RingView`] that Settings shows. Creating and joining a
//! Ring is [`super::adoption`].
//!
//! Every mutation is a [`Store::transact`] transaction: serialized in this process and
//! across app instances, applied to the state as on disk now, written atomically. The
//! Connector's callbacks persist newer chains through the same transactions and never hold a
//! lock of their own while they do.
//!
//! **Lock order.** The configured-Hosts predicate ([`DesktopRing::set_configured_hosts`])
//! may take the Hosts manager's lock or read the settings file. It is only ever called with
//! no `DesktopRing` lock held (neither `commit` nor `live`): [`DesktopRing::view`] calls it on
//! a copy of the state. A view emission asked for under `commit` is deferred until the commit
//! lock is released. (The Connector never reports from `set_chain` itself, so an adoption
//! reports nothing synchronously.)
//!
//! **The daily quota.** When the Ring has used up its Relay's daily message quota,
//! the Relay refuses its frames until the quota resets at the next UTC midnight. The traffic
//! that uses the quota up is the Daemons' (envelopes to phones); this Desktop's own connection
//! sends almost nothing counted. So the window that runs the connection probes it now and then
//! with a `roster.get` ([`Connector::probe_start`]) while a phone is in the Roster: every
//! [`DesktopRingConfig::quota_probe`], or every [`DesktopRingConfig::quota_probe_limited`]
//! while the notice is shown. A quota refusal of any frame of this connection (a probe's
//! included, through [`ConnectorEvents::error`]) shows the notice until the next UTC midnight;
//! an accepted probe clears it, and so does the reconcile tick once the reset time has passed.
//! A probe result applies only if the connection and the quota state are still the ones it was
//! sent under; no probe is sent while this connection has had [`PROBE_STREAK_LIMIT`] refusals
//! in a row, so the probes never make the Relay close the socket (4029); an accepted counted
//! frame ([`ConnectorEvents::accepted`]), a new connection or the lapse of the notice ends the
//! run. Reports of a retired Connector (an older [`Live::epoch`]) change nothing. The
//! Connector also reports a connect the Relay refused for quota and a close for quota,
//! so the notice shows while the link is waiting too.

use super::adoption::MembershipState;
use super::hosts::{OwnerRouting, RingHosts};

mod maintenance;
use super::store::{HostMember, RingState, Store};
use ottiri_protocol::ring::membership::{remove_unit, EnrollmentKind};
use ottiri_protocol::ring::pairing::{
    adoption::PublicIdentity, Joined, OfferHead, PairError, PairRefusal, PairSecret, PairingOffer,
};
use ottiri_protocol::ring::relay::pair::{Cancel, PairOptions, PairPipe};
use ottiri_protocol::ring::relay::sessions::{SessionEvents, Sessions, SessionsConfig};
use ottiri_protocol::ring::relay::wire::QUOTA_REFUSALS_BEFORE_CLOSE;
use ottiri_protocol::ring::relay::{
    ByeReason, Connector, ConnectorConfig, ConnectorEvents, ErrorCode, LinkState, MemberPresence,
    RingClientConfig, RingTimeouts,
};
use ottiri_protocol::ring::roster::MAX_MEMBERS;
use ottiri_protocol::ring::url::normalize_origin;
use ottiri_protocol::ring::{
    DeviceKeys, NoiseKey, RingError, RingId, Role, RosterChain, RosterError, SignKey, SignedRoster,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use std::time::Instant;

/// The local Daemon's Ring identity, from its `ring.identity` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalIdentity {
    pub sign_key: SignKey,
    pub noise_key: NoiseKey,
    pub name: String,
}

impl LocalIdentity {
    pub fn from_json(v: &Value) -> Result<LocalIdentity, String> {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("ring.identity without {k}"))
        };
        Ok(LocalIdentity {
            sign_key: SignKey::parse(s("signKey")?).map_err(|e| e.to_string())?,
            noise_key: NoiseKey::parse(s("noiseKey")?).map_err(|e| e.to_string())?,
            name: ottiri_protocol::ring::member_name(s("name").unwrap_or(""), "this computer"),
        })
    }
}

/// The removal of `key`'s whole enrollment unit on `effective`, signed by `keys`, and the
/// unit's keys. This app's own unit may be removed too (ADR-0003: the Desktop
/// then sets its membership aside); a configured SSH Host does not block it. `None`: the
/// head does not list the key.
fn removal_candidate(
    effective: &RosterChain,
    keys: &DeviceKeys,
    key: &SignKey,
    at: u64,
) -> Result<Option<(SignedRoster, Vec<SignKey>)>, String> {
    let membership = &effective.head().roster().membership;
    let Some(unit) = membership.unit_for(key).cloned() else {
        return Ok(None);
    };
    let next = remove_unit(effective.head(), keys, at, &unit.id).map_err(|e| e.to_string())?;
    effective
        .extended(std::slice::from_ref(&next))
        .map_err(|e| e.to_string())?;
    Ok(Some((next, unit.members)))
}

/// `s` with the Relay-acknowledged `candidate` (and the `effective` versions before it that
/// it does not hold yet; the Connector's own report may have stored them already) and
/// without the Ring mapping of the removed unit's keys.
fn commit_acknowledged(
    mut s: RingState,
    effective: &RosterChain,
    candidate: &SignedRoster,
    unit_keys: &[SignKey],
) -> Result<RingState, String> {
    let mut newer = effective.since(s.chain.head().version()).to_vec();
    newer.push(candidate.clone());
    s.chain = s.chain.extended(&newer).map_err(|e| e.to_string())?.0;
    if s.chain.get(candidate.version()) != Some(candidate) {
        return Err(REMOVE_CONFLICT.to_string());
    }
    s.host_members
        .retain(|_, h| !unit_keys.contains(&h.sign_key));
    if s.local_member.is_some_and(|k| unit_keys.contains(&k)) {
        s.local_member = None;
    }
    Ok(s)
}

/// A refusal because the Relay holds another head than the candidate's predecessor.
fn removal_conflict(e: &RingError) -> bool {
    matches!(
        e,
        RingError::Relay {
            code: ErrorCode::RosterStale | ErrorCode::RosterConflict,
            ..
        } | RingError::Roster(RosterError::Stale | RosterError::PrevMismatch | RosterError::Gap)
    )
}

/// Told every time the view may have changed. Called without any Ring lock held.
pub trait RingObserver: Send + Sync {
    fn changed(&self, view: &RingView);
}

/// Deterministic transaction test seams; none supplies authority or alters a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdoptionTestPoint {
    RegistrationAdmitted,
    OriginJoinBeforeAdmission,
    OriginJoinAdmissionBusy,
    OriginJoinAdmitted,
    JoinBeforeCounterpartStart,
    JoinWorkerStarted,
    JoinSlotReady,
    /// The approver's proposal verified; the joining keys are about to sign (no
    /// confirmation), before the journal records that proofs may leave.
    JoinBeforeConsent,
    OriginControllerAttached,
    OriginDispatchEnded,
    /// The approver's outgoing record is durably `Prepared`, before the proposal is
    /// created on the Relay (nothing has left this machine yet).
    ApprovalPreparedBeforeProposal,
    ApprovalProofsReceived,
    ApprovalBeforePublish,
    /// Phone pairing: the phone's intent is read, before the proposal is prepared (the
    /// phone waits for its proposal handle).
    PhonePreparing,
    /// Phone pairing: consent received, before the membership-mutation reservation.
    PhoneBeforeReservation,
    /// Phone pairing: predecessor checked and publication marked, before the send.
    PhoneBeforePublish,
    /// Phone pairing: candidate sent, before the accepted read-back.
    PhonePublishedBeforeReadBack,
    AcceptedBeforeCompanionInstall,
    /// Accepted readback/guest Joined has returned; controller journal/return has not.
    AcceptedBeforeJournal,
    /// Matching durable Daemon receipt received, before the Desktop store transaction.
    CompanionInstalledBeforeDesktop,
    /// A removal candidate is built (no Ring lock held), before each publication.
    RemoveBeforePublish,
    /// Leave of a removed Computer: the Daemon has left, before the Desktop store.
    LeaveDaemonLeft,
}
#[derive(Clone)]
pub struct AdoptionTestHook(pub Arc<dyn Fn(AdoptionTestPoint) + Send + Sync>);

#[derive(Clone)]
pub struct DesktopRingConfig {
    pub adoption_test_hook: Option<AdoptionTestHook>,
    /// The private directory holding `ring.json`.
    pub dir: PathBuf,
    /// This Desktop's member name (the hostname).
    pub name: String,
    /// What the UI offers as the Hosted Relay.
    pub hosted_relay_url: String,
    /// The Relay a new Ring starts on (the Hosted one unless overridden).
    pub default_relay_url: String,
    pub timeouts: RingTimeouts,
    pub backoff_unit: Duration,
    /// How often an instance that does not own the connection re-reads the state and tries
    /// to take the connection over.
    pub owner_retry: Duration,
    /// How long a pairing secret (a phone's QR) stays good.
    pub pair_ttl: Duration,
    /// How long a pairing waits for the Relay to hold the new Roster version (for the
    /// connection to come up, say) before it refuses the device. Below the guest's step
    /// ([`PairOptions::step`], 15 s by default), so the device hears the refusal rather than
    /// timing out; never past the pairing secret's time.
    pub pair_publish_wait: Duration,
    /// How often the window running the connection probes the Relay's daily quota while a
    /// phone is in the Roster and no quota notice is shown.
    pub quota_probe: Duration,
    /// The same while the quota notice is shown: rarely enough that a day of refusals stays
    /// well under the Relay's close after 32 in a row.
    pub quota_probe_limited: Duration,
}

impl DesktopRingConfig {
    pub fn new(dir: PathBuf, name: String) -> Self {
        let hosted = super::HOSTED_RELAY_URL.to_string();
        DesktopRingConfig {
            adoption_test_hook: None,
            dir,
            name,
            default_relay_url: hosted.clone(),
            hosted_relay_url: hosted,
            timeouts: RingTimeouts::default(),
            backoff_unit: Duration::from_secs(1),
            owner_retry: Duration::from_secs(2),
            pair_ttl: Duration::from_secs(ottiri_protocol::ring::pairing::PAIR_TTL_SECS),
            pair_publish_wait: Duration::from_secs(10),
            quota_probe: Duration::from_secs(10 * 60),
            quota_probe_limited: Duration::from_secs(60 * 60),
        }
    }
}

/// How a pairing goes, as the UI shows it (`ring:pairing`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum PairingEvent {
    /// The QR is up.
    Waiting,
    Paired {
        name: String,
        role: Role,
    },
    /// Nobody came in time.
    Expired,
    /// `code`: a [`PairError::as_code`] (`used`, `role`, `full`, `not_found`, `cancelled`, …).
    Failed {
        code: String,
    },
}

/// Told how a pairing goes. Called on the pairing's own thread, without any Ring lock held.
pub trait PairingObserver: Send + Sync {
    fn pairing(&self, event: &PairingEvent);
}

/// A phone offer as the UI shows it.
#[derive(Debug, Clone)]
pub struct PhoneOffer {
    /// The QR payload (`osp1.…`), also offered as text to copy.
    pub payload: String,
    /// Unix seconds; shown only, the expiry is enforced with a monotonic clock.
    pub expires_at: u64,
}

/// Refusals of the pairing commands start with these codes.
pub const PAIR_NOT_ENABLED: &str = "not_enabled: mobile access is not enabled";
pub const PAIR_OTHER_WINDOW: &str = "other_window: another Ottiri window manages your devices";

/// Refusals of [`DesktopRing::remove_member`] start with these codes (or with
/// [`PAIR_NOT_ENABLED`] / [`PAIR_OTHER_WINDOW`]): refused or not confirmed, nothing is
/// committed.
pub const REMOVE_OFFLINE: &str =
    "remove_offline: removing a device needs a connection to the Relay";
pub const REMOVE_CONFLICT: &str =
    "remove_conflict: another device changed your devices at the same time; try again";
pub const REMOVE_UNCERTAIN: &str =
    "remove_uncertain: the Relay did not confirm the removal; it applies only if the Relay accepted it";

/// A membership change (removal, phone enrollment) waited for another one in progress
/// (an adoption, another phone, a removal) and gave up: nothing was sent.
pub const MEMBERSHIP_BUSY: &str = "busy: another change to your devices is in progress; try again";
/// An agent's removal: the device is no longer in the enrollment the person approved.
pub const REMOVE_MEMBER_CHANGED: &str = "member_changed";
/// An agent's removal of this computer's own enrollment.
pub const REMOVE_OWN_HOST: &str =
    "own_host: this computer can't be removed by an agent; remove it in Settings → Ring";

/// The checks an agent's removal runs around each publication attempt.
pub(crate) struct RemovalGuard<'a> {
    /// On the effective head, under the commit lock (this app's key given).
    pub identity: &'a dyn Fn(&RosterChain, &SignKey) -> Result<(), String>,
    /// Before every enqueue of the publication: the Daemon's lease, until when the
    /// enqueue may happen; its refusal publishes nothing.
    pub confirm: &'a dyn Fn() -> Result<Instant, String>,
    /// The last moment to publish: the Daemon's signed expiry.
    pub until: Instant,
}

/// Whether a Host id is still configured in Settings → Hosts. See
/// [`DesktopRing::set_configured_hosts`].
pub type ConfiguredHosts = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// One member's presence as Settings → Mobile shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceView {
    /// `online`, `closed` (Ottiri closed), `unreachable`, `never` (never connected) or
    /// `unknown` (this Desktop is not connected to the Relay).
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

impl PresenceView {
    fn of(p: &MemberPresence) -> Self {
        let (kind, reason, at) = match p {
            MemberPresence::Online { since, .. } => ("online", None, *since),
            MemberPresence::NeverConnected => ("never", None, None),
            MemberPresence::Closed { reason, at } => ("closed", Some(reason.clone()), *at),
            MemberPresence::Unreachable { at } => ("unreachable", None, *at),
        };
        PresenceView { kind, reason, at }
    }

    fn unknown() -> Self {
        PresenceView {
            kind: "unknown",
            reason: None,
            at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberView {
    pub name: String,
    /// `desktop`, `daemon` or `mobile`.
    pub role: Role,
    pub sign_key: SignKey,
    pub this_app: bool,
    pub this_computer: bool,
    /// The configured Remote Host (the smallest id still in Settings → Hosts) whose Daemon
    /// this member is.
    pub host_id: Option<String>,
    pub presence: PresenceView,
    /// The member's enrollment unit. A Computer is one row (its Desktop's name and key, its
    /// Daemon in `daemon_key`); removing it removes both.
    pub enrollment_id: String,
    pub kind: EnrollmentKind,
    pub daemon_key: Option<SignKey>,
    /// A grouped Computer: its Daemon's own presence as the Relay reports it (`presence` is
    /// online when either key is).
    pub daemon_presence: Option<PresenceView>,
}

/// What Settings → Mobile shows (the `ring:status` event and the commands' answer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RingView {
    pub enabled: bool,
    pub ring_id: Option<RingId>,
    pub version: Option<u64>,
    pub relay_url: Option<String>,
    pub hosted_relay_url: String,
    /// `off`, `connecting`, `connected`, `waiting`, `stopped` or `other-window` (another
    /// instance runs the connection).
    pub connection: &'static str,
    /// While `waiting`: seconds until the next attempt.
    pub retry_in: Option<u64>,
    pub connection_error: Option<String>,
    pub limited: bool,
    /// The stored state could not be used: `recovered` (an unreadable file was moved aside;
    /// Mobile access starts over) or `unreadable` (refused, left in place).
    pub problem: Option<String>,
    pub problem_detail: Option<String>,
    pub members: Vec<MemberView>,
    /// While the Ring is over its Relay's daily message quota: when the quota resets (Unix
    /// seconds, the next UTC midnight after the last refusal). Only in the window that runs the
    /// connection.
    pub quota_reset_at: Option<u64>,
    /// The Ring's Relay is the Hosted one (same origin as `hosted_relay_url`, or a limited
    /// session, which only the Hosted Relay gives), not the user's own.
    pub relay_hosted: bool,
}

/// Quota refusals in a row on one connection past which no probe is sent, below the Relay's
/// close after [`QUOTA_REFUSALS_BEFORE_CLOSE`] (other frames of the connection may be refused
/// meanwhile).
pub const PROBE_STREAK_LIMIT: u32 = 24;
const _: () = assert!((PROBE_STREAK_LIMIT as usize) < QUOTA_REFUSALS_BEFORE_CLOSE);

/// The end of the Relay's quota day that `now` (Unix seconds) is in: the next UTC midnight.
fn next_utc_midnight(now: u64) -> u64 {
    (now / 86_400 + 1) * 86_400
}

/// The reset time to show: `until` while it is still ahead.
fn quota_notice(until: Option<u64>, now: u64) -> Option<u64> {
    until.filter(|&u| now < u)
}

/// Whether the next probe is due at `at`, given the last one and whether the notice is shown.
fn probe_due(last: Option<Instant>, limited: bool, at: Instant, cfg: &DesktopRingConfig) -> bool {
    let every = if limited {
        cfg.quota_probe_limited
    } else {
        cfg.quota_probe
    };
    last.is_none_or(|l| at.saturating_duration_since(l) >= every)
}

/// The Ring's daily quota as the window running the connection knows it.
#[derive(Default)]
struct Quota {
    /// The reset time after the last refusal (Unix seconds); the notice shows until then.
    until: Option<u64>,
    /// Bumped by every refusal and every change of `until` by other means (an accepted probe,
    /// the lapse, the Connector's retirement): a probe result applies only if it is unchanged
    /// since the probe was sent.
    rev: u64,
    /// The probe in flight, by sequence number.
    in_flight: Option<u64>,
    seq: u64,
    last_probe: Option<Instant>,
    /// Quota refusals in a row on one connection (its [`Live::conn_epoch`]). An accepted
    /// counted frame of that connection, a new connection or the lapse of the notice (the
    /// Relay's day ended, so its next frame is accepted) ends the run.
    streak: (u64, u32),
}

impl Quota {
    /// The Connector is retired: nothing reported so far, or a
    /// probe sent so far answers, counts any more. The next probe decides afresh.
    fn retire(&mut self) {
        *self = Quota {
            rev: self.rev + 1,
            seq: self.seq,
            ..Quota::default()
        };
    }
}

/// Test hook: sees a probe's answer before it is applied.
#[cfg(test)]
type ProbeHook = Box<dyn Fn(&Result<(), RingError>) + Send>;

/// What a probe was sent under; its result applies only if all of it still holds.
struct ProbeTag {
    seq: u64,
    rev: u64,
    /// [`Live::epoch`] and [`Live::conn_epoch`] when it was sent.
    epoch: u64,
    conn_epoch: u64,
    /// Unix seconds.
    sent_at: u64,
}

#[derive(Default)]
struct Live {
    state: Option<RingState>,
    /// Changes on every accepted adoption/departure, including same-head metadata changes.
    state_revision: u64,
    connector: Option<Arc<Connector>>,
    routing: Option<Arc<OwnerRouting>>,
    /// `ring-connector.lock`, held while this instance runs the Connector.
    owner: Option<std::fs::File>,
    /// Another instance holds the owner lock: this one shows the state from disk.
    other_window: bool,
    /// This instance has just won the owner lock and is reading the store: no Connector
    /// starts from the membership held until that read is applied.
    takeover_read: bool,
    link: Option<LinkState>,
    problem: Option<(String, String)>,
    quitting: bool,
    /// The pairing in progress (its cancel flag). Its secret lives only in memory, on the
    /// pairing's thread: `ring.json` never holds one.
    pairing: Option<Cancel>,
    /// The abort flags of phone offers still on their slot (the current one, and
    /// cancelled ones waiting to refuse a late phone): quitting raises them all, and at most
    /// [`PHONE_LINGER_MAX`] are kept.
    phone_aborts: Vec<Weak<AtomicBool>>,
    quota: Quota,
    /// Bumped for every Connector started: its [`Events`] carry it, and a report of a retired
    /// one (an older epoch, or none running) changes nothing.
    epoch: u64,
    /// Bumped whenever the connection goes down or a new one comes up (every link report
    /// but `Connected` after `Connected`).
    conn_epoch: u64,
}

struct HostBrokerBinding {
    generation: Option<u64>,
    /// The single accepted successor retained only to deliver this Join's receipt.
    join_receipt_generation: Option<u64>,
    server: Option<super::broker::Server>,
    client: Arc<super::broker::BrokerClient>,
    path: PathBuf,
    profile: String,
}

pub struct DesktopRing {
    pub(super) cfg: DesktopRingConfig,
    pub(super) store: Store,
    /// Nonblocking admission for one local adoption; never a filesystem lock.
    pub(super) adoption: Arc<AtomicBool>,
    pub(super) adoption_cancel: Mutex<Option<Weak<AtomicBool>>>,
    /// While an admission is held: the operation ids of the durable adoption records that
    /// existed when it was taken. Records not in it belong to the live operation.
    pub(super) adoption_baseline: super::adoption::AdoptionBaseline,
    /// The reconciler and the removal check ([`maintenance`]).
    maintenance: Arc<maintenance::Maintenance>,
    observer: Arc<dyn RingObserver>,
    live: Mutex<Live>,
    routing_manager: Mutex<Option<Weak<crate::Manager>>>,
    routing_tx: std::sync::mpsc::SyncSender<()>,
    host_broker: Mutex<Option<HostBrokerBinding>>,
    /// Serializes every commit with the adoption of its result (into `live` and the
    /// Connector), so results are adopted in commit order.
    commit: Mutex<()>,
    me: Weak<DesktopRing>,
    /// Which Host ids are still configured; every one until set. Called without any other
    /// `DesktopRing` lock held (see the module docs).
    configured: Mutex<ConfiguredHosts>,
    /// A view emission asked for while this thread held `commit`: made once the commit scope
    /// ends.
    deferred_emit: AtomicBool,
    /// Test hook: pauses a fresh election reload after the store read, outside Live.
    #[cfg(test)]
    after_owner_load: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Completed routing-worker timeouts (maintenance passes) and reconcile periods.
    #[cfg(test)]
    routing_ticks: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    reconcile_periods: std::sync::atomic::AtomicU64,
    /// Test hook: runs between a commit and the adoption of its result.
    #[cfg(test)]
    after_commit: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// The thread holding `commit`, for the lock-order test.
    #[cfg(test)]
    commit_owner: Mutex<Option<std::thread::ThreadId>>,
    /// Test hook: runs on the probe's thread between its answer and applying it.
    #[cfg(test)]
    before_probe_apply: Mutex<Option<ProbeHook>>,
    /// Every probe result so far: `true` applied, `false` fenced off.
    #[cfg(test)]
    probe_results: Mutex<Vec<bool>>,
}

thread_local! {
    /// How many `DesktopRing` commit locks this thread holds.
    static COMMITS_HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// `commit`, held. Dropping it releases the lock first, then makes the emission deferred
/// while it was held, so no view (and no configured-Hosts predicate) is built under it.
struct CommitGuard<'a> {
    ring: &'a DesktopRing,
    guard: Option<std::sync::MutexGuard<'a, ()>>,
}

impl Drop for CommitGuard<'_> {
    fn drop(&mut self) {
        #[cfg(test)]
        {
            *self
                .ring
                .commit_owner
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.guard.take();
        let held = COMMITS_HELD.with(|c| {
            c.set(c.get().saturating_sub(1));
            c.get()
        });
        if held == 0 && self.ring.deferred_emit.swap(false, Ordering::AcqRel) {
            self.ring.emit();
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The Connector's reports, for the Connector started under `epoch`.
struct Events {
    ring: Weak<DesktopRing>,
    epoch: u64,
}

impl ConnectorEvents for Events {
    fn state(&self, s: &LinkState) {
        if let Some(r) = self.ring.upgrade() {
            {
                let mut l = r.lock();
                if l.epoch != self.epoch {
                    // A retired Connector's late report.
                    return;
                }
                let up = |s: Option<&LinkState>| matches!(s, Some(LinkState::Connected { .. }));
                if !(up(l.link.as_ref()) && up(Some(s))) {
                    l.conn_epoch += 1;
                }
                l.link = Some(s.clone());
            }
            r.queue_routing();
            r.emit();
        }
    }

    fn roster(&self, chain: &RosterChain) {
        if let Some(r) = self.ring.upgrade() {
            {
                let l = r.lock();
                if l.epoch != self.epoch {
                    return;
                }
                if let Some(owner) = &l.routing {
                    owner.adopt(chain);
                }
            }
            // Fence effective authorization before disk I/O; a failed save cannot keep a
            // removed/terminal member's live Link authorized.
            r.queue_routing();
            r.persist_newer(chain);
            r.emit();
            // A verified chain that drops this Desktop: the removal check sets it aside.
            let me = r.lock().state.as_ref().map(|s| s.keys.sign_key());
            if me.is_some_and(|me| chain.member(&me).is_none()) {
                r.spawn_removal_check();
            }
        }
    }

    fn removed(&self) {
        if let Some(r) = self.ring.upgrade() {
            if r.lock().epoch == self.epoch {
                r.spawn_removal_check();
            }
        }
    }

    fn presence(&self, _key: SignKey, _p: &MemberPresence) {
        if let Some(r) = self.ring.upgrade() {
            if r.lock().epoch != self.epoch {
                return;
            }
            r.queue_routing();
            r.emit();
        }
    }

    fn quota(&self, _relay: &str, _to: Option<SignKey>) {
        if let Some(r) = self.ring.upgrade() {
            if r.quota_refused(self.epoch) {
                r.emit();
            }
        }
    }

    fn accepted(&self) {
        if let Some(r) = self.ring.upgrade() {
            r.quota_accepted(self.epoch);
        }
    }
}

impl DesktopRing {
    /// Opens the stored Ring, if any, and resumes its Relay connection (when no other
    /// instance runs it). Every `owner_retry` it checks the state on disk ([`Store::signature`])
    /// and reconciles with commits of other instances; one that does not own the connection
    /// also retries taking it over.
    pub fn open(cfg: DesktopRingConfig, observer: Arc<dyn RingObserver>) -> Arc<DesktopRing> {
        let store = Store::new(cfg.dir.clone());
        let (routing_tx, routing_rx) = std::sync::mpsc::sync_channel(1);
        let ring = Arc::new_cyclic(|me| DesktopRing {
            cfg,
            store,
            adoption: Arc::new(AtomicBool::new(false)),
            adoption_cancel: Mutex::new(None),
            adoption_baseline: Default::default(),
            maintenance: Default::default(),
            observer,
            live: Mutex::new(Live::default()),
            routing_manager: Mutex::new(None),
            routing_tx,
            host_broker: Mutex::new(None),
            commit: Mutex::new(()),
            me: me.clone(),
            configured: Mutex::new(Arc::new(|_: &str| true)),
            deferred_emit: AtomicBool::new(false),
            #[cfg(test)]
            after_owner_load: Mutex::new(None),
            #[cfg(test)]
            routing_ticks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            reconcile_periods: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            after_commit: Mutex::new(None),
            #[cfg(test)]
            commit_owner: Mutex::new(None),
            #[cfg(test)]
            before_probe_apply: Mutex::new(None),
            #[cfg(test)]
            probe_results: Mutex::new(Vec::new()),
        });
        let weak = Arc::downgrade(&ring);
        std::thread::Builder::new()
            .name("ring-hosts".into())
            .spawn(move || loop {
                let received = routing_rx.recv_timeout(Duration::from_millis(100));
                if matches!(
                    received,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
                ) {
                    return;
                }
                let Some(r) = weak.upgrade() else {
                    return;
                };
                if r.lock().quitting {
                    return;
                }
                if received.is_ok() {
                    r.project_hosts();
                } else {
                    let manager = r
                        .routing_manager
                        .lock()
                        .unwrap()
                        .as_ref()
                        .and_then(Weak::upgrade);
                    if let Some(manager) = manager {
                        let generation = r.lock().routing.as_ref().map(|owner| owner.generation);
                        r.maintain_host_broker(&manager, generation);
                        #[cfg(test)]
                        r.routing_ticks.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
            .expect("spawn Ring Host projection");
        // Format-1 or removed state is set aside before anything is adopted.
        ring.set_aside_stale();
        let mut seen = ring.store.signature();
        let mut failed = !ring.reload();
        let weak = Arc::downgrade(&ring);
        let every = ring.cfg.owner_retry;
        let _ = std::thread::Builder::new()
            .name("ring-reconcile".into())
            .spawn(move || loop {
                std::thread::sleep(every);
                let Some(r) = weak.upgrade() else { return };
                let (quitting, other) = {
                    let l = r.lock();
                    (l.quitting, l.other_window)
                };
                if quitting {
                    return;
                }
                let now = r.store.signature();
                // A failed reconciliation (the store could not be read) is retried every
                // period, whether or not the fingerprint changed.
                if now != seen || failed {
                    seen = now;
                    failed = !r.reload();
                    r.emit();
                } else if other {
                    // A window that does not own the connection retries the owner lock
                    // every period, so it takes over when the owner goes away; on winning,
                    // `ensure_connector` re-reads the store itself. An unchanged store is
                    // not loaded again: that reads and verifies the whole Roster chain.
                    // A changed one is reloaded above, with its quarantine and
                    // permission checks.
                    r.ensure_connector();
                    if !r.lock().other_window {
                        r.emit();
                    }
                }
                r.quota_tick();
                #[cfg(test)]
                r.reconcile_periods.fetch_add(1, Ordering::SeqCst);
            });
        ring
    }

    /// Bind the backend Manager to this profile. Only the elected Connector owner can
    /// create Relay handles; followers receive availability, not a second Connector.
    pub fn attach_manager(&self, manager: &Arc<crate::Manager>) -> Result<(), String> {
        {
            super::store::ensure_private_dir(&self.cfg.dir).map_err(|e| e.to_string())?;
            let dir = ottiri_core::local_ipc::canonical_store(&self.cfg.dir)
                .map_err(|e| e.to_string())?;
            ottiri_core::local_ipc::private_dir(&dir).map_err(|e| e.to_string())?;
            ottiri_core::local_ipc::host_broker_endpoint(&dir)
                .and_then(|p| ottiri_core::local_ipc::check_path(&p))
                .map_err(|e| e.to_string())?;
        }
        let mut bound = self.routing_manager.lock().unwrap();
        if bound
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|old| !Arc::ptr_eq(&old, manager))
        {
            return Err("this Ring already has an owner Host Manager".into());
        }
        *bound = Some(Arc::downgrade(manager));
        drop(bound);
        self.queue_routing();
        Ok(())
    }

    pub(super) fn host_identity_observed(&self) {
        self.queue_routing();
    }

    fn queue_routing(&self) {
        let _ = self.routing_tx.try_send(());
    }

    fn project_hosts(&self) {
        let Some(manager) = self
            .routing_manager
            .lock()
            .unwrap()
            .as_ref()
            .and_then(Weak::upgrade)
        else {
            return;
        };
        let projection = {
            let l = self.lock();
            if l.quitting {
                None
            } else {
                l.state.clone().map(|mut state| {
                    if let Some(owner) = &l.routing {
                        state.chain = owner.chain();
                    }
                    RingHosts {
                        state,
                        owner: l.routing.clone(),
                    }
                })
            }
        };
        let owner_generation = projection
            .as_ref()
            .and_then(|p| p.owner.as_ref().map(|o| o.generation));
        let elected = self.pairing_ipc_owner();
        {
            // This routing worker is the only broker binder/rebinder. Retire old Host
            // target resolution before publishing a changed authority generation, then
            // release all guards before Manager callbacks or server retirement/rebind.
            let binding = self.host_broker.lock().unwrap();
            if let Some(binding) = binding.as_ref() {
                if binding.generation != owner_generation || !elected {
                    if let Some(server) = &binding.server {
                        server.broker.retire_host_generation();
                    }
                }
            }
        }
        manager.set_ring_hosts(projection);
        self.maintain_host_broker(&manager, owner_generation);
    }

    fn maintain_host_broker(&self, manager: &Arc<crate::Manager>, generation: Option<u64>) {
        let elected = self.pairing_ipc_owner();
        let mut binding = self.host_broker.lock().unwrap();
        if self.lock().quitting {
            return;
        }
        if binding.is_none() {
            let Ok(dir) = ottiri_core::local_ipc::canonical_store(&self.cfg.dir) else {
                return;
            };
            if ottiri_core::local_ipc::private_dir(&dir).is_err() {
                return;
            }
            let Ok(profile) = ottiri_core::local_ipc::host_broker_profile(&dir) else {
                return;
            };
            let Ok(path) = ottiri_core::local_ipc::host_broker_endpoint(&dir) else {
                return;
            };
            let client = super::broker::BrokerClient::new(profile.clone(), manager);
            *binding = Some(HostBrokerBinding {
                generation: None,
                join_receipt_generation: None,
                server: None,
                client,
                path,
                profile,
            });
        }
        let binding = binding.as_mut().expect("initialized");
        if binding.generation != generation || !elected {
            // Preserve only this active guest's own unpaired -> accepted transition,
            // never an owner loss, revocation or a later membership generation.
            let defer = elected
                && binding.generation.is_none()
                && generation.is_some()
                && (binding.join_receipt_generation.is_none()
                    || binding.join_receipt_generation == generation)
                && binding
                    .server
                    .as_ref()
                    .is_some_and(|server| !server.broker.administration.lock().unwrap().is_empty())
                && {
                    let effective = self
                        .adoption_owner_connector()
                        .and_then(|owner| owner.try_chain());
                    let installed_operation = self
                        .store
                        .load_profile()
                        .ok()
                        .and_then(|(p, _)| p)
                        .and_then(|p| {
                            let j = p.journal.as_ref()?;
                            let m = p.membership.as_ref()?;
                            let companion = p.companion.as_ref()?;
                            (j.desktop_installed
                                && j.daemon_installed
                                && j.phase == super::store::AdoptionPhase::Installed
                                && j.accepted.last().map(String::as_str)
                                    == Some(m.chain.head().token())
                                && m.chain.member(&p.keys.sign_key()).is_some()
                                && m.chain.member(&companion.daemon.sign_key).is_some()
                                && effective.as_ref().is_some_and(|current| {
                                    current.head() == m.chain.head()
                                        && current.member(&p.keys.sign_key()).is_some()
                                        && current.member(&companion.daemon.sign_key).is_some()
                                }))
                            .then(|| j.intent.operation.clone())
                        });

                    installed_operation.is_some_and(|operation| {
                        binding.server.as_ref().is_some_and(|server| {
                            server
                                .broker
                                .administration
                                .lock()
                                .unwrap()
                                .installing_transition(&operation)
                        })
                    })
                };
            if defer {
                binding.join_receipt_generation = generation;
                if let Some(server) = &binding.server {
                    server.broker.retire_host_generation();
                }
            } else {
                binding.server.take();
                binding.generation = generation;
                binding.join_receipt_generation = None;
            }
        }
        manager.set_broker(binding.client.clone(), !elected);
        if elected && binding.server.is_none() {
            let broker = super::broker::Broker::new(binding.profile.clone(), manager);
            if let Ok(server) = super::broker::Server::bind(binding.path.clone(), broker) {
                binding.server = Some(server);
            }
        }
        if !binding.client.has_transport() {
            if let Some(server) = &binding.server {
                let _ = server.local(&binding.client);
            } else if !elected {
                let _ = binding.client.connect(&binding.path);
            }
        }
        binding.client.tick();
        if elected {
            if let (Some(server), Some(ring)) = (&binding.server, self.me.upgrade()) {
                super::administration::dispatch_pending(&ring, &server.broker.administration);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_commit(&self) -> CommitGuard<'_> {
        let guard = self.commit.lock().unwrap_or_else(|e| e.into_inner());
        COMMITS_HELD.with(|c| c.set(c.get() + 1));
        #[cfg(test)]
        {
            *self.commit_owner.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(std::thread::current().id());
        }
        CommitGuard {
            ring: self,
            guard: Some(guard),
        }
    }

    /// Tells the observer about the current view. Under a commit lock (a Connector callback
    /// made synchronously from `adopt`), only noted: the guard emits when it is released.
    fn emit(&self) {
        if COMMITS_HELD.with(|c| c.get()) > 0 {
            self.deferred_emit.store(true, Ordering::Release);
            return;
        }
        self.observer.changed(&self.view());
    }

    /// Tells which Host ids are still configured in Settings → Hosts (by default every one
    /// is). A Daemon member mapped only by Hosts that are not is shown without a Host and can
    /// be removed. `f` may take the Hosts manager's lock or read the settings file: it is
    /// never called under a `DesktopRing` lock.
    pub fn set_configured_hosts(&self, f: ConfiguredHosts) {
        *self.configured.lock().unwrap_or_else(|e| e.into_inner()) = f;
        self.emit();
    }

    fn configured(&self) -> ConfiguredHosts {
        self.configured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Re-reads the state from disk and adopts it (under the commit lock, fenced), then
    /// tries to run the Connector.
    /// Returns whether the store could be read.
    pub(super) fn reload(&self) -> bool {
        let read = {
            let _c = self.lock_commit();
            match self.tx(|cur, _| Ok((None, cur))) {
                Ok(Some(s)) => {
                    self.adopt(s);
                    true
                }
                // Another instance left the Ring (a local Leave): drop the one held here.
                Ok(None) => {
                    if self.lock().state.is_some() {
                        self.drop_live_membership();
                    }
                    true
                }
                Err(_) => false,
            }
        };
        self.ensure_connector();
        read
    }

    /// After a local Leave: the Ring held in memory is dropped and its Connector retired,
    /// as for moved-aside settings but with no recovery problem.
    pub(in crate::ring) fn forget_membership(&self) {
        let _c = self.lock_commit();
        self.drop_live_membership();
    }

    /// Under the commit lock: no live membership, routing or Connector (retired on its own
    /// thread). The emit is deferred to the commit guard.
    fn drop_live_membership(&self) {
        let retire = {
            let mut l = self.lock();
            l.state = None;
            l.state_revision += 1;
            l.link = None;
            l.quota.retire();
            if let Some(owner) = l.routing.take() {
                owner.stop();
            }
            self.queue_routing();
            l.connector.take()
        };
        if let Some(old) = retire {
            let _ = std::thread::Builder::new()
                .name("ring-retire".into())
                .spawn(move || old.stop(ByeReason::quit()));
        }
        self.emit();
    }

    /// A transaction whose recovery metadata reaches the view, whether it succeeded or not.
    /// Moved-aside settings put the view in the recovery-required state: the Ring held in
    /// memory is dropped (its Connector retired) until an explicit start-over.
    fn tx<R>(
        &self,
        f: impl FnOnce(
            Option<RingState>,
            &super::store::Loaded,
        ) -> Result<(Option<RingState>, R), String>,
    ) -> Result<R, String> {
        let (r, loaded) = self.store.transact_full(f);
        let retire = {
            let mut l = self.lock();
            match (&loaded, &r) {
                (Some(loaded), _) => match &loaded.moved_aside {
                    Some(p) => {
                        l.problem = Some(("recovered".to_string(), p.display().to_string()));
                        l.state = None;
                        l.state_revision += 1;
                        l.link = None;
                        l.quota.retire();
                        if let Some(owner) = l.routing.take() {
                            owner.stop();
                        }
                        self.queue_routing();
                        l.connector.take()
                    }
                    None => {
                        l.problem = None;
                        None
                    }
                },
                // Not even loaded: the file or its directory is refused.
                (None, Err(e)) => {
                    l.problem = Some(("unreadable".to_string(), e.clone()));
                    None
                }
                (None, Ok(_)) => None,
            }
        };
        if let Some(old) = retire {
            let _ = std::thread::Builder::new()
                .name("ring-retire".into())
                .spawn(move || old.stop(ByeReason::quit()));
        }
        r
    }

    #[cfg(test)]
    fn hook(&self) {
        if let Some(h) = self.after_commit.lock().unwrap().as_ref() {
            h();
        }
    }

    #[cfg(not(test))]
    fn hook(&self) {}

    /// Adopts a committed state (this instance's or another's) into `live` and the
    /// Connector. Under the commit lock; a state older than the one held (same Ring, lower
    /// version) is refused as stale, and an unchanged one is not handed to the Connector.
    fn adopt(&self, s: RingState) -> bool {
        let (retire, connector) = {
            let mut l = self.lock();
            let mut unchanged = false;
            if let Some(cur) = &l.state {
                if cur.chain.ring_id() == s.chain.ring_id()
                    && s.chain.head().version() < cur.chain.head().version()
                {
                    return false;
                }
                unchanged = cur.chain == s.chain
                    && cur.local_member == s.local_member
                    && cur.host_members == s.host_members;
            }
            let other_ring = l
                .state
                .as_ref()
                .is_some_and(|c| c.chain.ring_id() != s.chain.ring_id());
            if other_ring {
                if let Some(owner) = l.routing.take() {
                    owner.stop();
                }
            } else if let Some(owner) = &l.routing {
                owner.adopt(&s.chain);
            }
            self.queue_routing();
            l.state = Some(s.clone());
            l.state_revision += 1;
            if other_ring {
                l.link = None;
                l.quota.retire();
                (l.connector.take(), None)
            } else if unchanged && l.connector.is_some() {
                return true;
            } else {
                (None, l.connector.clone())
            }
        };
        if let Some(old) = retire {
            // A Ring started over: the old Connector says goodbye on its own thread (its
            // callbacks may wait for the commit lock held here).
            let _ = std::thread::Builder::new()
                .name("ring-retire".into())
                .spawn(move || old.stop(ByeReason::quit()));
        }
        match connector {
            Some(c) => c.set_chain(s.chain.clone()),
            None => self.ensure_connector(),
        }
        true
    }

    /// Starts the Connector for the state held, once, if this instance can own it. Having
    /// just won the owner lock, it re-reads the state from disk first: the previous owner
    /// may have committed since this instance last looked.
    fn ensure_connector(&self) {
        let (fresh, revision) = {
            let mut l = self.lock();
            if l.connector.is_some() || l.quitting || l.takeover_read {
                return;
            }
            let revision = l.state_revision;
            if l.owner.is_some() {
                (false, revision)
            } else {
                let lock = super::store::open_lock(&self.cfg.dir.join("ring-connector.lock"));
                match lock.map(|f| f.try_lock().map(|_| f)) {
                    Ok(Ok(f)) => {
                        l.owner = Some(f);
                        l.other_window = false;
                        l.takeover_read = true;
                        (true, revision)
                    }
                    Ok(Err(std::fs::TryLockError::WouldBlock)) => {
                        l.other_window = true;
                        return;
                    }
                    Ok(Err(std::fs::TryLockError::Error(e))) | Err(e) => {
                        l.link = Some(LinkState::Stopped {
                            error: Some(format!("cannot take the connection lock: {e}")),
                        });
                        return;
                    }
                }
            }
        };
        if fresh {
            // Read through `tx`, so a moved-aside or unreadable store reaches the view and
            // a readable one clears an earlier problem.
            let loaded = self.tx(|cur, _| Ok((None, cur)));
            #[cfg(test)]
            if let Some(hook) = self.after_owner_load.lock().unwrap().as_ref() {
                hook();
            }
            let mut l = self.lock();
            l.takeover_read = false;
            if l.quitting || l.connector.is_some() {
                return;
            }
            // A public owner admission can read outside `commit`. Install only while
            // the exact adoption/departure state we elected for is still current. Even
            // a missing/error result must not erase an intervening accepted membership:
            // then the Connector starts below from that membership (its own
            // `ensure_connector` was held back while this read ran).
            if l.state_revision == revision {
                l.state_revision += 1;
                match loaded {
                    Ok(state) => l.state = state,
                    Err(error) => {
                        l.problem = Some(("unreadable".into(), error));
                        l.state = None;
                        self.queue_routing();
                        return;
                    }
                }
                self.queue_routing();
            }
            drop(l);
        }
        let mut l = self.lock();
        if l.connector.is_some() || l.quitting {
            return;
        }
        let Some(s) = l.state.clone() else {
            return;
        };
        let mut client = RingClientConfig::new(s.chain.clone(), s.keys.clone());
        client.timeouts = self.cfg.timeouts;
        let mut cfg = ConnectorConfig::new(client);
        cfg.backoff_unit = self.cfg.backoff_unit;
        l.epoch += 1;
        let events = Events {
            ring: self.me.clone(),
            epoch: l.epoch,
        };
        let sessions = Sessions::new(SessionsConfig::new(s.keys.clone()), None);
        let routing = OwnerRouting::new(sessions.clone(), l.epoch, s.chain.clone());
        let session_events = SessionEvents {
            sessions,
            next: Some(Arc::new(events)),
        };
        match Connector::start(cfg, Arc::new(session_events)) {
            Ok(c) => {
                let connector = Arc::new(c);
                routing.attach(&connector);
                l.connector = Some(connector);
                l.routing = Some(routing);
                self.queue_routing();
            }
            Err(e) => {
                l.link = Some(LinkState::Stopped {
                    error: Some(format!("cannot start the relay connection: {e}")),
                })
            }
        }
    }

    /// A newer chain from the Relay: stored if it extends what is on disk.
    fn persist_newer(&self, chain: &RosterChain) {
        let _c = self.lock_commit();
        let r = self.tx(|cur, _| {
            let Some(mut s) = cur else {
                return Ok((None, None));
            };
            if s.chain.ring_id() != chain.ring_id()
                || chain.head().version() <= s.chain.head().version()
            {
                return Ok((None, None));
            }
            match s.chain.extended(chain.since(s.chain.head().version())) {
                Ok((c, _)) => {
                    s.chain = c;
                    Ok((Some(s.clone()), Some(s)))
                }
                Err(_) => Ok((None, None)),
            }
        });
        match r {
            Ok(Some(s)) => {
                self.hook();
                self.adopt(s);
            }
            Ok(None) => {}
            Err(e) => ottiri_protocol::diag!("ottiri: cannot save the Roster: {e}"),
        }
    }

    /// Records that the Daemon of the configured Host `id`, reached at `target`, is the
    /// Ring's member `key`, so that Host and that device show as one. `current` is asked
    /// inside the transaction: is this still the connection the key was read from? Never
    /// signs anything: `false` when `key` is no Daemon of Ring `ring`.
    pub fn record_host(
        &self,
        ring: &RingId,
        id: &str,
        target: &str,
        key: SignKey,
        current: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        let changed = {
            let _c = self.lock_commit();
            let found = self.tx(|cur, _| {
                let Some(mut s) = cur else {
                    return Ok((None, None));
                };
                let revoked = self
                    .lock()
                    .routing
                    .as_ref()
                    .is_some_and(|owner| owner.revoked_key(&key));
                let daemon = s.chain.member(&key).is_some_and(|m| m.role == Role::Daemon);
                if s.chain.ring_id() != ring || revoked || !daemon || !current() {
                    return Ok((None, None));
                }
                let host = HostMember {
                    sign_key: key,
                    target: target.to_string(),
                };
                if s.host_members.get(id) == Some(&host) {
                    return Ok((None, Some(None)));
                }
                s.host_members.insert(id.to_string(), host);
                Ok((Some(s.clone()), Some(Some(s))))
            })?;
            match found {
                None => return Ok(false),
                Some(None) => false,
                Some(Some(s)) => {
                    self.hook();
                    self.adopt(s);
                    true
                }
            }
        };
        if changed {
            self.emit();
        }
        Ok(true)
    }

    /// The same connection election owns the private enrollment endpoint, even before
    /// a Ring exists. Missing membership never creates a Ring or a second signer.
    pub(super) fn proposal_snapshot(
        &self,
    ) -> Result<
        (
            RosterChain,
            ottiri_protocol::ring::relay::connector::ProposalConnection,
        ),
        String,
    > {
        let connector = self
            .lock()
            .connector
            .clone()
            .ok_or("creator Connector is not available")?;
        let lane = connector.proposal_connection().map_err(|e| e.to_string())?;
        let chain = connector.chain();
        if chain.head() != lane.predecessor() {
            return Err("creator snapshot changed before proposal reservation".into());
        }
        Ok((chain, lane))
    }

    pub(super) fn adoption_owner_connector(&self) -> Option<Arc<Connector>> {
        self.lock().connector.clone()
    }

    /// The current owner's effective evidence, not Live.state's version-only cache.
    /// Hold the owner slot stable during bounded Connector snapshot admission; never
    /// take a file lock or perform network work while holding this lifecycle lock.
    pub(super) fn adoption_effective_chain(&self) -> Result<Option<RosterChain>, String> {
        let budget = ottiri_core::local_ipc::RequestBudget::for_operation(
            Instant::now() + Duration::from_secs(5),
            Arc::new(AtomicBool::new(false)),
        );
        let live = budget.lock(&self.live).map_err(|e| e.to_string())?;
        let mut effective = live.state.as_ref().map(|s| s.chain.clone());
        if let Some(connector) = &live.connector {
            let owner = loop {
                budget.check().map_err(|e| e.to_string())?;
                if let Some(chain) = connector.try_chain() {
                    break chain;
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            effective = Some(match effective {
                Some(chain) => {
                    chain
                        .extended(owner.versions())
                        .map_err(|e| e.to_string())?
                        .0
                }
                None => owner,
            });
        }
        Ok(effective)
    }

    /// Startup workers stop with the backend, before releasing election ownership.
    pub fn is_quitting(&self) -> bool {
        self.lock().quitting
    }

    /// Completed routing-worker maintenance passes (one per 100 ms timeout).
    #[cfg(test)]
    pub(super) fn test_routing_ticks(&self) -> u64 {
        self.routing_ticks.load(Ordering::SeqCst)
    }

    /// The bound broker Server's administration state, once this owner has one.
    #[cfg(test)]
    pub(super) fn test_administration(
        &self,
    ) -> Option<Arc<Mutex<super::administration::Administration>>> {
        self.host_broker
            .lock()
            .unwrap()
            .as_ref()?
            .server
            .as_ref()
            .map(|s| s.broker.administration.clone())
    }

    /// Private-controller projection for owner-local dispatch/presentation, never IPC DTOs.
    pub fn administration_joins(&self) -> Vec<(uuid::Uuid, Arc<super::adoption::JoinOffer>)> {
        if !self.pairing_ipc_owner() {
            return vec![];
        }
        self.host_broker
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|b| b.server.as_ref())
            .map(|s| s.broker.administration.lock().unwrap().controllers())
            .unwrap_or_default()
    }

    pub fn pairing_ipc_owner(&self) -> bool {
        self.ensure_connector();
        let state = self.lock();
        state.owner.is_some() && !state.quitting
    }

    /// Starts a phone offer, replacing the one shown. The slot on the Relay is held before
    /// this returns; a thread waits for the phone and runs the Desktop's side.
    pub fn pair_phone(&self, observer: Arc<dyn PairingObserver>) -> Result<PhoneOffer, String> {
        let s = self.pairing_state()?;
        self.hurry_connection();
        let secret = PairSecret::generate().map_err(|e| e.to_string())?;
        let head = s.chain.head();
        let ttl = self.cfg.pair_ttl;
        let offer = PairingOffer {
            ring_id: head.ring_id().clone(),
            relay_url: head.roster().relay_url.clone(),
            sign_key: s.keys.sign_key(),
            noise_key: s.keys.noise_key(),
            secret: secret.clone(),
            expires_at: now() + ttl.as_secs(),
            head: OfferHead {
                version: head.version(),
                hash: head.hash(),
            },
        };
        let until = Instant::now() + ttl;
        let cancel = self.start_pairing()?;
        let opts = self.pair_options();
        let pipe = PairPipe::open(&offer.relay_url, &secret.slot(), &opts).map_err(|e| {
            self.end_pairing(&cancel);
            format!("{}: {e}", e.as_code())
        })?;
        // Acquisition consumes the original lifetime; never restart the clock after dial.
        if Instant::now() >= until || cancel.load(Ordering::Acquire) {
            pipe.close();
            self.end_pairing(&cancel);
            return Err(if Instant::now() >= until {
                "expired"
            } else {
                "cancelled"
            }
            .into());
        }
        let me = self.me.clone();
        let c = cancel.clone();
        let ring_id = offer.ring_id.clone();
        let offer_expires_at = offer.expires_at;
        let abort = self.phone_abort();
        let spawned = std::thread::Builder::new()
            .name("ring-pair-phone".into())
            .spawn(move || {
                let mut pipe = pipe;
                observer.pairing(&PairingEvent::Waiting);
                let waited = pipe.wait_peer(until, Some(&c));
                if matches!(waited, Err(PairError::Cancelled)) {
                    // Cancelled before any phone came: the Desktop's side ends now, but the
                    // slot stays held until the offer expires, so a phone that still scans
                    // the code is told `cancelled_by_desktop` (authenticated) at once
                    // instead of waiting out the offer for nobody.
                    if let Some(ring) = me.upgrade() {
                        ring.end_pairing(&c);
                    }
                    observer.pairing(&event_of(Err(PairError::Cancelled)));
                    if pipe.wait_peer(until, Some(&abort)).is_ok() {
                        if let Some(ring) = me.upgrade() {
                            let _ = ring.host_phone(
                                pipe,
                                &s.keys,
                                &secret,
                                &ring_id,
                                until,
                                offer_expires_at,
                                &c,
                                &abort,
                                &s.chain.head().hash(),
                            );
                        }
                    }
                    return;
                }
                let r = waited.and_then(|()| {
                    let ring = me.upgrade().ok_or(PairError::Cancelled)?;
                    ring.host_phone(
                        pipe,
                        &s.keys,
                        &secret,
                        &ring_id,
                        until,
                        offer_expires_at,
                        &c,
                        &abort,
                        &s.chain.head().hash(),
                    )
                });
                if let Some(ring) = me.upgrade() {
                    ring.end_pairing(&c);
                }
                observer.pairing(&event_of(r));
            });
        if let Err(e) = spawned {
            self.end_pairing(&cancel);
            return Err(e.to_string());
        }
        Ok(PhoneOffer {
            payload: offer.encode(),
            expires_at: offer.expires_at,
        })
    }

    /// Stops the pairing in progress, if any (its observer hears `cancelled`).
    pub fn cancel_pairing(&self) {
        let _commit = self.lock_commit();
        if let Some(cancel) = self.lock().pairing.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    /// The state a pairing needs: a Ring, and this instance running its connection (it
    /// publishes the new version).
    fn pairing_state(&self) -> Result<RingState, String> {
        let l = self.lock();
        let s = match (&l.state, &l.problem) {
            (Some(s), None) => s.clone(),
            _ => return Err(PAIR_NOT_ENABLED.into()),
        };
        if l.connector.is_none() {
            return Err(PAIR_OTHER_WINDOW.into());
        }
        Ok(s)
    }

    /// A pairing starts: a Connector waiting out its backoff dials now, as the pairing
    /// needs the connection to publish the new version.
    fn hurry_connection(&self) {
        let (connector, link) = {
            let l = self.lock();
            (l.connector.clone(), l.link.clone())
        };
        if !matches!(link, Some(LinkState::Connected { .. })) {
            if let Some(c) = connector {
                c.kick();
            }
        }
    }

    /// Takes the place of the pairing in progress, if any.
    fn start_pairing(&self) -> Result<Cancel, String> {
        self.cancel_pairing();
        let mut live = self.lock();
        if live.quitting {
            return Err("busy".into());
        }
        let cancel: Cancel = Arc::new(AtomicBool::new(false));
        live.pairing = Some(cancel.clone());
        Ok(cancel)
    }

    /// A new phone offer's abort flag (raised on quit). The oldest cancelled offers
    /// still waiting to refuse a late phone are let go beyond [`PHONE_LINGER_MAX`].
    fn phone_abort(&self) -> Cancel {
        let abort: Cancel = Arc::new(AtomicBool::new(false));
        let mut live = self.lock();
        if live.quitting {
            abort.store(true, Ordering::Release);
        }
        live.phone_aborts.retain(|w| w.strong_count() > 0);
        while live.phone_aborts.len() >= PHONE_LINGER_MAX {
            if let Some(old) = live.phone_aborts.remove(0).upgrade() {
                old.store(true, Ordering::Release);
            }
        }
        live.phone_aborts.push(Arc::downgrade(&abort));
        abort
    }

    fn end_pairing(&self, c: &Cancel) {
        self.lock().pairing.take_if(|x| Arc::ptr_eq(x, c));
    }

    fn pair_options(&self) -> PairOptions {
        PairOptions {
            step: self.cfg.timeouts.connect,
            ring: self.cfg.timeouts,
            ..PairOptions::default()
        }
    }

    /// The Desktop's side of a phone pairing: the phone's possession-proven
    /// `Mobile` intent becomes an unsigned `Enroll` proposal frozen at the offer's head on the
    /// Connector's creator lane, the phone signs its own Pairing consent, and this Desktop
    /// signs, publishes once and installs the Relay-accepted chain. [`phone_admission`]
    /// decides who may join. An exact member
    /// retrying with retained keys gets an authenticated "already enrolled" completion (no
    /// new version); every refusal reaches the phone as a typed answer.
    #[allow(clippy::too_many_arguments)]
    fn host_phone(
        &self,
        pipe: PairPipe,
        keys: &Arc<DeviceKeys>,
        secret: &PairSecret,
        ring_id: &RingId,
        until: Instant,
        offer_expires_at: u64,
        cancel: &Cancel,
        abort: &Cancel,
        initial_head: &str,
    ) -> Result<PublicIdentity, PairError> {
        use ottiri_protocol::ring::pairing::adoption::{enroll_proposal, JoinTarget};
        use ottiri_protocol::ring::relay::connector::{ProposalConnection, PublishFailure};
        use ottiri_protocol::ring::relay::pair::{
            approve_mobile_adoption, MobileHostRequest, Prepared,
        };
        use ottiri_protocol::ring::relay::VerifiedProposal;
        let refused = |r: PairRefusal| PairError::Refused(r);
        let lane = Mutex::new(None::<Arc<ProposalConnection>>);
        let joining = Mutex::new(None::<PublicIdentity>);
        let result = approve_mobile_adoption(
            pipe,
            &MobileHostRequest {
                keys,
                secret,
                ring_id,
                name: &self.cfg.name,
                until,
                offer_expires_at,
                abort: Some(abort),
            },
            Some(cancel),
            |intent, hash| {
                let JoinTarget::Mobile { phone } = &intent.target else {
                    return Err(refused(PairRefusal::Role));
                };
                *joining.lock().unwrap_or_else(|e| e.into_inner()) = Some(phone.clone());
                self.adoption_test_point(AdoptionTestPoint::PhonePreparing);
                let live = || -> Result<(), PairError> {
                    if cancel.load(Ordering::Acquire) || self.lock().quitting {
                        return Err(refused(PairRefusal::Cancelled));
                    }
                    if Instant::now() >= until || now() >= offer_expires_at {
                        return Err(refused(PairRefusal::Expired));
                    }
                    Ok(())
                };
                live()?;
                let state = self
                    .tx(|cur, _| Ok((None, cur)))
                    .ok()
                    .flatten()
                    .ok_or(refused(PairRefusal::NotCommitted))?;
                match phone_admission(state.chain.head(), phone, initial_head).map_err(refused)? {
                    PhoneAdmission::Enrolled(joined) => return Ok(Prepared::Enrolled(joined)),
                    PhoneAdmission::Enroll => {}
                }
                // The creator lane must sit exactly at the offer's head: a head that moved
                // is stale; no lane in time means nothing was (or will be) committed.
                self.hurry_connection();
                let ready_until = until.min(Instant::now() + self.cfg.pair_publish_wait);
                let (chain, captured) = loop {
                    live()?;
                    if let Ok((chain, captured)) = self.proposal_snapshot() {
                        if chain.head().hash() == initial_head {
                            break (chain, captured);
                        }
                        // A Connector still catching up to the accepted head is waited
                        // for; any other head is not the offer's.
                        if chain.head().version() >= state.chain.head().version() {
                            return Err(refused(PairRefusal::Stale));
                        }
                    }
                    if Instant::now() >= ready_until {
                        return Err(refused(PairRefusal::NotCommitted));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                let proposal = enroll_proposal(chain.head(), keys.sign_key(), intent, now())?;
                let captured = Arc::new(captured);
                *lane.lock().unwrap_or_else(|e| e.into_inner()) = Some(captured.clone());
                let handle = captured
                    .create(intent, hash, &proposal)
                    .map_err(|_| refused(PairRefusal::NotCommitted))?;
                Ok(Prepared::Proposal(Box::new(VerifiedProposal {
                    chain,
                    proposal,
                    handle,
                })))
            },
            |signed| {
                let captured = lane
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .ok_or(refused(PairRefusal::NotCommitted))?;
                // The shared membership-mutation reservation spans the final predecessor
                // check, the send and the accepted installation. A removal or adoption in
                // flight first: wait (within the offer) or give up with nothing sent.
                self.adoption_test_point(AdoptionTestPoint::PhoneBeforeReservation);
                let _reservation = self
                    .reserve_membership_mutation(
                        until.min(Instant::now() + self.cfg.pair_publish_wait),
                    )
                    .ok_or(refused(PairRefusal::NotCommitted))?;
                if cancel.load(Ordering::Acquire) || self.lock().quitting {
                    return Err(refused(PairRefusal::Cancelled));
                }
                if Instant::now() >= until || now() >= offer_expires_at {
                    return Err(refused(PairRefusal::Expired));
                }
                let pre_send = |_| {
                    let moved = self
                        .adoption_owner_connector()
                        .is_some_and(|c| c.chain().head().hash() != initial_head);
                    refused(if moved {
                        PairRefusal::Stale
                    } else {
                        PairRefusal::NotCommitted
                    })
                };
                captured.check_current().map_err(pre_send)?;
                self.begin_phone_publication(cancel).map_err(refused)?;
                self.adoption_test_point(AdoptionTestPoint::PhoneBeforePublish);
                match captured.publish_once_classified(signed) {
                    Ok(()) => {}
                    // Proven pre-send termination: nothing can be at the Relay.
                    Err(PublishFailure::NotSent(e)) => return Err(pre_send(e)),
                    // From here the candidate may be at the Relay: failures are uncertain.
                    Err(PublishFailure::MaybeSent(_)) => {
                        return Err(refused(PairRefusal::PublicationUncertain))
                    }
                }
                self.adoption_test_point(AdoptionTestPoint::PhonePublishedBeforeReadBack);
                let accepted = captured
                    .read_accepted(signed)
                    .map_err(|_| refused(PairRefusal::PublicationUncertain))?;
                self.install_accepted(&accepted)
                    .map_err(|_| refused(PairRefusal::PublicationUncertain))?;
                Ok(Joined {
                    ring_id: signed.ring_id().clone(),
                    relay_url: signed.roster().relay_url.clone(),
                    version: signed.version(),
                    hash: signed.hash(),
                    signed_by: signed.roster().signed_by,
                })
            },
            |handle| {
                if let Some(lane) = lane.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    let _ = lane.cancel(handle);
                }
            },
        );
        result?;
        joining
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .ok_or(PairError::Cancelled)
    }

    /// The send boundary of a phone's candidate: a cancellation that came first wins, and
    /// nothing is sent.
    fn begin_phone_publication(&self, cancel: &Cancel) -> Result<(), PairRefusal> {
        let _commit = self.lock_commit();
        if cancel.load(Ordering::Acquire) || self.lock().quitting {
            return Err(PairRefusal::Cancelled);
        }
        Ok(())
    }

    /// Installs a Relay-accepted extension of the held chain (committed, adopted, shown).
    fn install_accepted(&self, accepted: &RosterChain) -> Result<(), String> {
        {
            let _c = self.lock_commit();
            let s = self.tx(|cur, _| {
                let mut s = cur.ok_or("no Ring")?;
                s.chain = s
                    .chain
                    .extended(accepted.versions())
                    .map_err(|e| e.to_string())?
                    .0;
                Ok((Some(s.clone()), s))
            })?;
            self.hook();
            self.adopt(s);
        }
        self.emit();
        Ok(())
    }

    /// Removes the device `key` belongs to from the Ring. The key's whole enrollment unit
    /// goes in one signed removal, and nothing is accepted here before the Relay has it:
    /// - the candidate is built under the commit lock on the effective head (the
    ///   Connector's newer head included);
    /// - it needs a connected Relay ([`REMOVE_OFFLINE`]); it is published with no Ring lock
    ///   held (the Connector's Roster report takes the commit lock);
    /// - on the Relay's acknowledgment, from the same Connector, it is committed and the unit's Host mappings are dropped
    ///   (Settings → Hosts entries stay);
    /// - a conflicting head is read again and a fresh candidate (a new signature on the new
    ///   head, never an old one moved) is tried once, then [`REMOVE_CONFLICT`]; no answer
    ///   is [`REMOVE_UNCERTAIN`]; another refusal is reported. None of them is persisted.
    ///
    /// A key the effective head does not list is a no-op.
    pub fn remove_member(&self, key: &SignKey) -> Result<RosterChain, String> {
        // One membership mutation at a time, from the candidate's predecessor through
        // the accepted commit (a phone enrollment or an adoption controller in flight first
        // finishes, or this is busy).
        let _reservation = self
            .reserve_membership_mutation(Instant::now() + self.cfg.pair_publish_wait)
            .ok_or(MEMBERSHIP_BUSY)?;
        self.remove_member_reserved(key)
    }

    /// An agent's removal: the enrollment unit `enrollment` of Ring `ring`
    /// that holds `key`, only while it still does. Checked under the commit lock on the
    /// effective head before the candidate is built, again on every retry after a conflict
    /// (the same key under another enrollment is [`REMOVE_MEMBER_CHANGED`]); this computer's
    /// own unit is [`REMOVE_OWN_HOST`]. `confirm` asks the Daemon right before each
    /// publication whether the removal still stands (the person's grant, the requester's run
    /// and Control, the deadline); its refusal publishes nothing. Otherwise the errors of [`DesktopRing::remove_member`].
    pub fn remove_member_in(
        &self,
        key: &SignKey,
        enrollment: &str,
        ring: &RingId,
        until: Instant,
        confirm: &dyn Fn() -> Result<Instant, String>,
    ) -> Result<RosterChain, String> {
        let _reservation = self
            .reserve_membership_mutation(Instant::now() + self.cfg.pair_publish_wait)
            .ok_or(MEMBERSHIP_BUSY)?;
        let identity = |effective: &RosterChain, own: &SignKey| -> Result<(), String> {
            if effective.ring_id() != ring {
                return Err(format!("{REMOVE_MEMBER_CHANGED}: the Ring changed"));
            }
            let membership = &effective.head().roster().membership;
            let unit = membership
                .unit_for(key)
                .filter(|u| u.id == enrollment)
                .ok_or_else(|| {
                    format!("{REMOVE_MEMBER_CHANGED}: the device is no longer that enrollment")
                })?;
            if unit.members.contains(own) {
                return Err(REMOVE_OWN_HOST.to_string());
            }
            Ok(())
        };
        self.remove_member_guarded(
            key,
            Some(&RemovalGuard {
                identity: &identity,
                confirm,
                until,
            }),
        )
    }

    /// [`DesktopRing::remove_member`] for a caller that already holds the membership
    /// mutation reservation (an approval replacing a standalone Daemon unit).
    pub(in crate::ring) fn remove_member_reserved(
        &self,
        key: &SignKey,
    ) -> Result<RosterChain, String> {
        self.remove_member_guarded(key, None)
    }

    fn remove_member_guarded(
        &self,
        key: &SignKey,
        guard: Option<&RemovalGuard<'_>>,
    ) -> Result<RosterChain, String> {
        // Removing this computer's own unit: the Relay's removed close that follows is
        // expected; the self-removal sets the membership aside (without a notice).
        let own = self.lock().state.as_ref().is_some_and(|s| {
            s.chain
                .head()
                .roster()
                .membership
                .unit_for(key)
                .map(|u| u.members.contains(&s.keys.sign_key()))
                .unwrap_or(false)
        });
        let _self_removal = own.then(|| self.self_removal());
        let mut retried = false;
        loop {
            let (candidate, unit_keys, effective, connector, epoch) = {
                let _c = self.lock_commit();
                let s = self.pairing_state()?;
                let effective = self.adoption_effective_chain()?.ok_or(PAIR_NOT_ENABLED)?;
                if let Some(g) = guard {
                    (g.identity)(&effective, &s.keys.sign_key())?;
                }
                let Some((candidate, unit_keys)) =
                    removal_candidate(&effective, &s.keys, key, now())?
                else {
                    return Ok(effective);
                };
                let (connector, link, epoch) = {
                    let l = self.lock();
                    (l.connector.clone(), l.link.clone(), l.epoch)
                };
                let connector = connector.ok_or(PAIR_OTHER_WINDOW)?;
                if !matches!(link, Some(LinkState::Connected { .. })) {
                    return Err(REMOVE_OFFLINE.to_string());
                }
                (candidate, unit_keys, effective, connector, epoch)
            };
            self.adoption_test_point(AdoptionTestPoint::RemoveBeforePublish);
            let mut deadline = Instant::now() + self.cfg.pair_publish_wait;
            // An agent's removal: never past the Daemon's deadline, and every enqueue
            // admitted by the Daemon right before it.
            let refusal: std::cell::RefCell<Option<String>> = Default::default();
            let admit = |g: &RemovalGuard<'_>| -> Result<Instant, RingError> {
                (g.confirm)().map_err(|e| {
                    *refusal.borrow_mut() = Some(e);
                    RingError::Invalid("the removal was not admitted".into())
                })
            };
            let admit_guarded = guard.map(|g| move || admit(g));
            if let Some(g) = guard {
                deadline = deadline.min(g.until);
                if Instant::now() >= deadline {
                    return Err("expired: the removal's deadline passed".into());
                }
            }
            let published = connector.publish_admitted_until(
                &candidate,
                deadline,
                None,
                admit_guarded
                    .as_ref()
                    .map(|a| a as &dyn Fn() -> Result<Instant, RingError>),
            );
            if let Some(e) = refusal.borrow_mut().take() {
                return Err(e);
            }
            // The Relay closes this computer's connection when it removed itself, sometimes
            // before the answer was read. Then the signed history decides.
            if own && published.is_err() {
                if let Some(chain) = connector.own_removal() {
                    self.set_aside_self_removed(&chain);
                    return Ok(chain);
                }
            }
            match published {
                Ok(()) => {
                    return self
                        .commit_removal(&effective, &candidate, &unit_keys, &connector, epoch)
                }
                Err(e) if removal_conflict(&e) => {
                    if retried {
                        return Err(REMOVE_CONFLICT.to_string());
                    }
                    retried = true;
                    // Read again once the Connector holds the head that won.
                    let head = effective.head().hash();
                    while connector
                        .try_chain()
                        .is_none_or(|c| c.head().hash() == head)
                        && Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                Err(e @ (RingError::Relay { .. } | RingError::Roster(_))) => {
                    return Err(e.to_string())
                }
                Err(_) => return Err(REMOVE_UNCERTAIN.to_string()),
            }
        }
    }

    /// The Relay acknowledged `candidate`: committed (with the effective versions before it),
    /// unless the owner changed meanwhile ([`REMOVE_UNCERTAIN`]: the new owner learns the
    /// Relay's head on its own).
    fn commit_removal(
        &self,
        effective: &RosterChain,
        candidate: &SignedRoster,
        unit_keys: &[SignKey],
        connector: &Arc<Connector>,
        epoch: u64,
    ) -> Result<RosterChain, String> {
        let chain = {
            let _c = self.lock_commit();
            {
                let l = self.lock();
                if l.epoch != epoch
                    || !l
                        .connector
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, connector))
                {
                    return Err(REMOVE_UNCERTAIN.to_string());
                }
            }
            let s = self.tx(|cur, _| {
                let s = cur.ok_or(PAIR_NOT_ENABLED)?;
                let s = commit_acknowledged(s, effective, candidate, unit_keys)?;
                Ok((Some(s.clone()), s))
            })?;
            self.hook();
            if unit_keys.contains(&s.keys.sign_key()) {
                // This computer removed itself: no Ring to adopt; set aside below.
                s.chain
            } else {
                self.adopt(s.clone());
                s.chain
            }
        };
        if unit_keys.contains(
            &self
                .store
                .load_profile()?
                .0
                .map(|p| p.keys.sign_key())
                .ok_or(PAIR_NOT_ENABLED)?,
        ) {
            self.set_aside_self_removed(&chain);
            return Ok(chain);
        }
        self.emit();
        Ok(chain)
    }

    /// The Ring and the Daemon key of this computer's own Computer Device, as the effective
    /// verified membership says (the Connector's newer head included), not the
    /// cached UI view: both this app's key and that
    /// Daemon key must be members. `Err("not_in_ring")` without a usable Ring,
    /// `Err("unauthenticated")` without such a Daemon.
    pub fn verified_own_daemon(&self) -> Result<(RingId, SignKey), &'static str> {
        let me = {
            let l = self.lock();
            if l.problem.is_some() {
                return Err("not_in_ring");
            }
            match l.state.as_ref() {
                Some(s) => s.keys.sign_key(),
                None => return Err("not_in_ring"),
            }
        };
        let chain = self
            .adoption_effective_chain()
            .map_err(|_| "unauthenticated")?
            .ok_or("not_in_ring")?;
        let head = chain.head();
        let membership = &head.roster().membership;
        let unit = membership
            .unit_for(&me)
            .filter(|u| u.kind == EnrollmentKind::Computer)
            .ok_or("unauthenticated")?;
        let daemon = unit
            .members
            .iter()
            .copied()
            .find(|k| *k != me)
            .ok_or("unauthenticated")?;
        Ok((head.ring_id().clone(), daemon))
    }

    /// The chain held, if a Ring exists.
    pub fn chain(&self) -> Option<RosterChain> {
        self.lock().state.as_ref().map(|s| s.chain.clone())
    }

    /// Sign a request to the access server as this Desktop.
    pub fn sign_access(
        &self,
        op: &ottiri_protocol::ring::access::AccessOp,
    ) -> Result<ottiri_protocol::ring::access::SignedAccess, String> {
        let state = self.lock().state.clone().ok_or("no Ring")?;
        ottiri_protocol::ring::access::sign_access(&state.chain, &*state.keys, now(), op)
            .map_err(|e| e.to_string())
    }

    /// The Ring's pass on the Relay, as the running connection last saw it.
    pub fn relay_pass(&self) -> Option<String> {
        self.lock().connector.clone()?.entitlement()
    }

    /// Give the Relay a pass of this Ring. It keeps the better one.
    pub fn put_relay_pass(&self, token: &str) -> Result<(), String> {
        let connector = self.lock().connector.clone().ok_or("offline")?;
        connector.put_entitlement(token).map_err(|e| e.to_string())
    }

    pub fn view(&self) -> RingView {
        let (state, connector, link, problem, other, quota_until) = {
            let l = self.lock();
            (
                l.state.clone(),
                l.connector.clone(),
                l.link.clone(),
                l.problem.clone(),
                l.other_window && l.connector.is_none(),
                l.quota.until,
            )
        };
        let (problem, problem_detail) = match problem {
            Some((p, d)) => (Some(p), Some(d)),
            None => (None, None),
        };
        let mut v = RingView {
            enabled: state.is_some(),
            ring_id: None,
            version: None,
            relay_url: None,
            hosted_relay_url: self.cfg.hosted_relay_url.clone(),
            connection: "off",
            retry_in: None,
            connection_error: None,
            limited: false,
            problem,
            problem_detail,
            members: Vec::new(),
            quota_reset_at: None,
            relay_hosted: false,
        };
        // Recovery required (or the settings refused): nothing else counts until then.
        if v.problem.is_some() {
            v.enabled = false;
            return v;
        }
        let Some(s) = state else {
            return v;
        };
        let head = s.chain.head();
        v.ring_id = Some(head.ring_id().clone());
        v.version = Some(head.version());
        v.relay_url = Some(head.roster().relay_url.clone());
        match link.unwrap_or(LinkState::Connecting { attempt: 0 }) {
            _ if other => v.connection = "other-window",
            LinkState::Connecting { .. } => v.connection = "connecting",
            LinkState::Connected { limited } => {
                v.connection = "connected";
                v.limited = limited;
            }
            LinkState::Waiting { retry_in, error } => {
                v.connection = "waiting";
                v.retry_in = Some(retry_in.as_secs_f64().ceil() as u64);
                v.connection_error = Some(error);
            }
            LinkState::Stopped { error } => {
                v.connection = "stopped";
                v.connection_error = error;
            }
        }
        let origin = |u: &str| normalize_origin(u).ok();
        v.relay_hosted = v.limited
            || origin(&head.roster().relay_url)
                .is_some_and(|o| Some(o) == origin(&self.cfg.hosted_relay_url));
        if !other {
            v.quota_reset_at = quota_notice(quota_until, now());
        }
        let me = s.keys.sign_key();
        // Asked here, on a copy of the state, with no Ring lock held.
        let configured = self.configured();
        let configured: BTreeSet<&str> = s
            .host_members
            .keys()
            .map(String::as_str)
            .filter(|id| configured(id))
            .collect();
        let live = if v.connection == "connected" {
            connector.and_then(|c| c.members())
        } else {
            None
        };
        let presence_of = |key: &SignKey| match &live {
            _ if *key == me && v.connection == "connected" => {
                PresenceView::of(&MemberPresence::Online {
                    since: None,
                    foreground_until: None,
                })
            }
            Some(list) => list
                .iter()
                .find(|x| x.member.sign_key == *key)
                .map(|x| PresenceView::of(&x.presence))
                .unwrap_or_else(PresenceView::unknown),
            None => PresenceView::unknown(),
        };
        // `host_members` iterates in id order: the first is the smallest.
        let host_of = |key: &SignKey| {
            s.host_members
                .iter()
                .find(|(id, h)| h.sign_key == *key && configured.contains(id.as_str()))
                .map(|(id, _)| id.clone())
        };
        let membership = &head.roster().membership;
        v.members = head
            .roster()
            .members
            .iter()
            .filter_map(|m| {
                let this_app = m.sign_key == me;
                let this_computer = s.local_member == Some(m.sign_key);
                let unit = membership.unit_for(&m.sign_key)?;
                let mine = |k: &SignKey| *k == me || s.local_member == Some(*k);
                let own = unit.members.iter().any(mine);
                if unit.kind != EnrollmentKind::Computer {
                    return Some(MemberView {
                        name: m.name.clone(),
                        role: m.role,
                        sign_key: m.sign_key,
                        this_app,
                        this_computer,
                        host_id: host_of(&m.sign_key),
                        presence: presence_of(&m.sign_key),
                        enrollment_id: unit.id.clone(),
                        kind: unit.kind.clone(),
                        daemon_key: None,
                        daemon_presence: None,
                    });
                }
                // One row per Computer, at its Desktop.
                if m.role != Role::Desktop {
                    return None;
                }
                let daemon = unit.members.iter().copied().find(|k| *k != m.sign_key);
                let desktop = presence_of(&m.sign_key);
                let daemon_presence = daemon.map(|k| presence_of(&k));
                let presence = match &daemon_presence {
                    Some(d) if desktop.kind != "online" && d.kind == "online" => d.clone(),
                    _ => desktop,
                };
                Some(MemberView {
                    name: m.name.clone(),
                    role: m.role,
                    sign_key: m.sign_key,
                    this_app,
                    this_computer: own,
                    host_id: daemon.as_ref().and_then(host_of),
                    presence,
                    enrollment_id: unit.id.clone(),
                    kind: EnrollmentKind::Computer,
                    daemon_key: daemon,
                    daemon_presence,
                })
            })
            .collect();
        v
    }

    /// A quota refusal on the current connection: the notice shows until the Relay's day
    /// ends, and the refusal counts toward the streak of that connection. `true`: noted. A
    /// retired Connector's late report (from an older `epoch`) is not.
    fn quota_refused(&self, epoch: u64) -> bool {
        let at = now();
        let mut l = self.lock();
        if l.epoch != epoch || l.connector.is_none() {
            return false;
        }
        let conn = l.conn_epoch;
        let q = &mut l.quota;
        q.rev += 1;
        q.until = Some(next_utc_midnight(at));
        if q.streak.0 != conn {
            q.streak = (conn, 0);
        }
        q.streak.1 += 1;
        true
    }

    /// The Relay accepted a counted frame of the current connection: the run of refusals
    /// there is over (the notice stays until a probe or the reset time clears it).
    fn quota_accepted(&self, epoch: u64) {
        let mut l = self.lock();
        if l.epoch == epoch && l.connector.is_some() {
            l.quota.streak = (l.conn_epoch, 0);
        }
    }

    /// The reconcile tick: clears a notice whose reset time has passed, then probes the
    /// quota if one is due.
    fn quota_tick(&self) {
        let lapsed = {
            let mut l = self.lock();
            let q = &mut l.quota;
            if q.until.is_some() && quota_notice(q.until, now()).is_none() {
                q.until = None;
                q.rev += 1;
                // The Relay's day ended: its next frame is accepted, which ends its run too.
                q.streak.1 = 0;
                true
            } else {
                false
            }
        };
        if lapsed {
            self.emit();
        }
        self.maybe_probe();
    }

    /// Sends a quota probe if this window runs the connection, it is up, a phone is in the
    /// Roster, none is in flight, one is due, and the connection is not near the Relay's close
    /// for refusals in a row. Its answer is waited for on a thread of its own.
    fn maybe_probe(&self) {
        let (c, tag) = {
            let mut l = self.lock();
            let phone = l.state.as_ref().is_some_and(|s| {
                s.chain
                    .head()
                    .roster()
                    .members
                    .iter()
                    .any(|m| m.role == Role::Mobile)
            });
            if l.quitting || !phone || !matches!(l.link, Some(LinkState::Connected { .. })) {
                return;
            }
            let Some(c) = l.connector.clone() else {
                return;
            };
            let at = Instant::now();
            let shown = quota_notice(l.quota.until, now()).is_some();
            let (epoch, conn) = (l.epoch, l.conn_epoch);
            let q = &mut l.quota;
            if q.in_flight.is_some()
                || !probe_due(q.last_probe, shown, at, &self.cfg)
                || (q.streak.0 == conn && q.streak.1 >= PROBE_STREAK_LIMIT)
            {
                return;
            }
            q.seq += 1;
            q.in_flight = Some(q.seq);
            q.last_probe = Some(at);
            let tag = ProbeTag {
                seq: q.seq,
                rev: q.rev,
                epoch,
                conn_epoch: conn,
                sent_at: now(),
            };
            (c, tag)
        };
        let seq = tag.seq;
        let clear = |ring: &DesktopRing| {
            let mut l = ring.lock();
            if l.quota.in_flight == Some(seq) {
                l.quota.in_flight = None;
            }
        };
        let ticket = match c.probe_start() {
            Ok(t) => t,
            Err(_) => return clear(self),
        };
        let me = self.me.clone();
        let wait = self.cfg.timeouts.request;
        let spawned = std::thread::Builder::new()
            .name("ring-quota-probe".into())
            .spawn(move || {
                let r = ticket.wait(wait);
                if let Some(ring) = me.upgrade() {
                    ring.probe_done(tag, r);
                }
            });
        if spawned.is_err() {
            clear(self);
        }
    }

    /// A probe's answer, applied only if the Connector, its connection and the quota state are
    /// the ones it was sent under, checked in the same critical section that applies it.
    /// Called with no Ring lock held; emits with none held.
    fn probe_done(&self, tag: ProbeTag, r: Result<(), RingError>) {
        #[cfg(test)]
        if let Some(h) = self.before_probe_apply.lock().unwrap().as_ref() {
            h(&r);
        }
        let (applied, changed) = {
            let mut l = self.lock();
            let current = l.epoch == tag.epoch && l.connector.is_some();
            let conn = l.conn_epoch;
            let q = &mut l.quota;
            if q.in_flight == Some(tag.seq) {
                q.in_flight = None;
            }
            if !current || conn != tag.conn_epoch || q.rev != tag.rev {
                (false, false)
            } else {
                match r {
                    // The Relay accepts this Ring's traffic again.
                    Ok(()) => {
                        q.streak = (conn, 0);
                        q.rev += 1;
                        (true, q.until.take().is_some())
                    }
                    // Counted toward the streak where every refusal is, in `quota_refused`.
                    Err(RingError::Relay {
                        code: ErrorCode::Quota,
                        ..
                    }) => {
                        let until = Some(next_utc_midnight(tag.sent_at));
                        q.rev += 1;
                        let changed = q.until != until;
                        q.until = until;
                        (true, changed)
                    }
                    Err(_) => (true, false),
                }
            }
        };
        #[cfg(test)]
        self.probe_results.lock().unwrap().push(applied);
        let _ = applied;
        if changed {
            self.emit();
        }
    }

    /// The app quits: say goodbye (`quit`), stop connecting, and hand the connection over
    /// (the owner lock is released after the goodbye).
    pub fn quit(&self) {
        if let Some(cancel) = self
            .adoption_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
        {
            cancel.store(true, Ordering::Release);
        }
        // Owner loss is visible before waiting for the commit lock: a commit holder can be
        // blocked on another process's `ring.lock` (the periodic reload, a user change),
        // and fenced work (approval publication) must see the loss meanwhile, not after.
        {
            let mut live = self.lock();
            live.quitting = true;
            if let Some(cancel) = &live.pairing {
                cancel.store(true, Ordering::Release);
            }
            for abort in live.phone_aborts.drain(..).filter_map(|w| w.upgrade()) {
                abort.store(true, Ordering::Release);
            }
        }
        // Then wait out any in-flight commit, so none starts unfenced after this point.
        {
            let _commit = self.lock_commit();
            let mut live = self.lock();
            live.quitting = true;
            if let Some(cancel) = &live.pairing {
                cancel.store(true, Ordering::Release);
            }
        }
        self.cancel_pairing();
        let c = {
            let mut l = self.lock();
            l.quitting = true;
            l.quota.retire();
            if let Some(owner) = l.routing.take() {
                owner.stop();
            }
            l.connector.take()
        };
        let binding = self.host_broker.lock().unwrap().take();
        if let Some(binding) = binding {
            binding.client.stop();
            drop(binding.server);
        }
        // Drain owner handles outside callback/commit locks, before election is released.
        if let Some(manager) = self
            .routing_manager
            .lock()
            .unwrap()
            .as_ref()
            .and_then(Weak::upgrade)
        {
            manager.retire_ring_hosts();
        }
        self.queue_routing();
        if let Some(c) = c {
            c.stop(ByeReason::quit());
        }
        let owner = self.lock().owner.take();
        if let Some(f) = owner {
            let _ = f.unlock();
        }
    }
}

/// What a phone that scanned the code gets.
enum PhoneAdmission {
    /// New to the Ring: enroll it.
    Enroll,
    /// Enrolled already with exactly these keys: nothing to sign.
    Enrolled(Joined),
}

/// Who may join by scanning the code: a phone the Ring does not know yet, or the same phone
/// again.
fn phone_admission(
    head: &SignedRoster,
    phone: &PublicIdentity,
    initial_head: &str,
) -> Result<PhoneAdmission, PairRefusal> {
    if head.hash() != initial_head {
        return Err(PairRefusal::Stale);
    }
    if let Some(m) = head.member(&phone.sign_key) {
        let own_unit = head
            .roster()
            .membership
            .unit_for(&phone.sign_key)
            .is_some_and(|u| u.kind == EnrollmentKind::Mobile && u.members == [phone.sign_key]);
        if m.noise_key != phone.noise_key || m.role != Role::Mobile || !own_unit {
            return Err(PairRefusal::Duplicate);
        }
        return Ok(PhoneAdmission::Enrolled(Joined {
            ring_id: head.ring_id().clone(),
            relay_url: head.roster().relay_url.clone(),
            version: head.version(),
            hash: head.hash(),
            signed_by: head.roster().signed_by,
        }));
    }
    if head
        .roster()
        .members
        .iter()
        .any(|m| m.noise_key == phone.noise_key)
    {
        return Err(PairRefusal::Duplicate);
    }
    if head.roster().members.len() >= MAX_MEMBERS {
        return Err(PairRefusal::Full);
    }
    Ok(PhoneAdmission::Enroll)
}

/// Cancelled phone offers kept on their slot to refuse a late phone (newest kept).
const PHONE_LINGER_MAX: usize = 8;

fn event_of(r: Result<PublicIdentity, PairError>) -> PairingEvent {
    match r {
        Ok(phone) => PairingEvent::Paired {
            name: phone.name,
            role: Role::Mobile,
        },
        Err(PairError::Expired) => PairingEvent::Expired,
        Err(e) => PairingEvent::Failed {
            code: e.as_code().to_string(),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ottiri_protocol::ring::relay::contract;
    use ottiri_protocol::ring::relay::test_relay::{TestRelay, TestRelayOptions};
    use ottiri_protocol::ring::testing;
    use std::collections::BTreeMap;
    use std::sync::Condvar;
    use std::time::Instant;

    /// How long a test waits for what must happen.
    const WAIT: Duration = Duration::from_secs(5);

    #[derive(Default)]
    struct Views {
        last: Mutex<Option<RingView>>,
        cv: Condvar,
    }

    impl RingObserver for Views {
        fn changed(&self, v: &RingView) {
            *self.last.lock().unwrap() = Some(v.clone());
            self.cv.notify_all();
        }
    }

    fn relay() -> TestRelay {
        TestRelay::start_with(TestRelayOptions {
            auth_timeout: Duration::from_millis(500),
            ..TestRelayOptions::default()
        })
    }

    fn cfg(dir: &std::path::Path, url: &str) -> DesktopRingConfig {
        let mut c = DesktopRingConfig::new(dir.join("ring"), "desk".into());
        c.default_relay_url = url.into();
        c.hosted_relay_url = url.into();
        c.backoff_unit = Duration::from_millis(10);
        c.timeouts = RingTimeouts {
            connect: Duration::from_secs(3),
            ping_interval: Duration::from_millis(300),
            dead_after: Duration::from_secs(3),
            request: Duration::from_secs(1),
            bye: Duration::from_millis(500),
        };
        c.owner_retry = Duration::from_millis(50);
        c
    }

    fn open(c: DesktopRingConfig) -> (Arc<DesktopRing>, Arc<Views>) {
        let v = Arc::new(Views::default());
        (DesktopRing::open(c, v.clone()), v)
    }

    fn wait_view(r: &DesktopRing, what: &str, pred: impl Fn(&RingView) -> bool) -> RingView {
        let deadline = Instant::now() + WAIT;
        loop {
            let v = r.view();
            if pred(&v) {
                return v;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {v:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Creates this Desktop's Ring on its default Relay; returns the keys of its Daemon.
    pub(crate) fn create(ring: &DesktopRing) -> Arc<DeviceKeys> {
        let keys = ring.store.retained_keys().unwrap();
        let daemon = Arc::new(DeviceKeys::generate().unwrap());
        let genesis = testing::computer(&ring.cfg.default_relay_url, now(), &keys, &daemon);
        let state = RingState {
            keys,
            chain: RosterChain::from_chain(vec![genesis]).unwrap(),
            local_member: Some(daemon.sign_key()),
            host_members: BTreeMap::new(),
        };
        ring.store.transact(|_, _| Ok((Some(state), ()))).unwrap();
        assert!(ring.reload());
        ring.emit();
        daemon
    }

    /// This Desktop enrolls a phone; returns its keys and the new chain.
    fn add_phone(ring: &DesktopRing) -> (Arc<DeviceKeys>, RosterChain) {
        let s = ring.lock().state.clone().unwrap();
        let phone = Arc::new(DeviceKeys::generate().unwrap());
        let device = [("phone", Role::Mobile, &*phone)];
        let next = testing::enroll(s.chain.head(), &s.keys, now(), &device);
        let chain = s.chain.extended(&[next]).unwrap().0;
        ring.install_accepted(&chain).unwrap();
        (phone, chain)
    }

    /// A Ring whose Relay is unreachable.
    fn quiet(t: &tempfile::TempDir) -> (Arc<DesktopRing>, Arc<DeviceKeys>) {
        let (ring, _) = open(cfg(t.path(), "ws://127.0.0.1:9"));
        let daemon = create(&ring);
        (ring, daemon)
    }

    fn connected(v: &RingView) -> bool {
        v.connection == "connected"
    }

    fn fresh_owner_reload_race(intervene: impl FnOnce(&Arc<DesktopRing>), initial: bool) {
        fresh_owner_reload_race_with_setup(intervene, initial, |_| {});
    }

    fn fresh_owner_reload_race_with_setup(
        intervene: impl FnOnce(&Arc<DesktopRing>),
        initial: bool,
        before_load: impl FnOnce(&Arc<DesktopRing>),
    ) {
        let relay = relay();
        let t = tempfile::tempdir().unwrap();
        let mut config = cfg(t.path(), &relay.url());
        config.owner_retry = Duration::from_secs(60);
        let store = Store::new(config.dir.clone());
        store.retained_keys().unwrap();
        let election =
            super::super::store::open_lock(&config.dir.join("ring-connector.lock")).unwrap();
        election.lock().unwrap();
        let (ring, _) = open(config);
        if initial {
            create(&ring);
        }
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        *ring.after_owner_load.lock().unwrap() = Some(Box::new(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }));
        before_load(&ring);
        election.unlock().unwrap();
        std::thread::scope(|scope| {
            struct ReleaseLoad(Option<std::sync::mpsc::SyncSender<()>>);
            impl Drop for ReleaseLoad {
                fn drop(&mut self) {
                    if let Some(sender) = self.0.take() {
                        let _ = sender.send(());
                    }
                }
            }
            let acquiring = scope.spawn(|| ring.pairing_ipc_owner());
            let mut release = ReleaseLoad(Some(release_tx));
            entered_rx.recv_timeout(WAIT).unwrap();
            intervene(&ring);
            let expected = ring.chain();
            release.0.take().unwrap().send(()).unwrap();
            assert!(acquiring.join().unwrap());
            let live = ring.lock();
            assert_eq!(
                live.state.as_ref().map(|s| &s.chain),
                expected.as_ref(),
                "fresh reload overwrote intervening adoption/departure"
            );
            assert_eq!(
                live.connector.as_ref().map(|c| c.chain()),
                expected,
                "Connector disagrees with accepted Live membership"
            );
            assert_eq!(
                live.routing.as_ref().map(|r| r.chain()),
                expected,
                "routing disagrees with accepted Live membership"
            );
        });
        ring.quit();
    }

    #[test]
    fn fresh_owner_reload_does_not_overwrite_newer_adoption() {
        fresh_owner_reload_race(
            |ring| {
                add_phone(ring);
            },
            true,
        );
    }

    #[test]
    fn fresh_owner_reload_does_not_restore_recovered_departure() {
        fresh_owner_reload_race(
            |ring| {
                std::fs::write(ring.cfg.dir.join("ring.json"), b"broken membership").unwrap();
                ring.reload();
                assert!(ring.chain().is_none());
            },
            true,
        );
    }

    #[test]
    fn fresh_owner_reload_does_not_overwrite_replacement_membership() {
        fresh_owner_reload_race(
            |ring| {
                let previous = ring.chain().unwrap().ring_id().clone();
                std::fs::write(ring.cfg.dir.join("ring.json"), b"broken membership").unwrap();
                ring.reload();
                ring.store.clear_moved_aside().unwrap();
                create(ring);
                assert_ne!(ring.chain().unwrap().ring_id(), &previous);
            },
            true,
        );
    }

    #[test]
    fn fresh_owner_missing_snapshot_does_not_erase_new_membership() {
        fresh_owner_reload_race(
            |ring| {
                create(ring);
            },
            false,
        );
    }

    #[test]
    fn fresh_owner_error_snapshot_does_not_erase_intervening_membership() {
        fresh_owner_reload_race_with_setup(
            |ring| {
                std::fs::remove_dir(ring.cfg.dir.join("ring.json")).unwrap();
                create(ring);
            },
            false,
            |ring| {
                std::fs::remove_file(ring.cfg.dir.join("ring.json")).unwrap();
                std::fs::create_dir(ring.cfg.dir.join("ring.json")).unwrap();
            },
        );
    }

    /// Results are adopted in commit order: a commit held between commit and adoption keeps
    /// a later one waiting, and a stale state is refused.
    #[test]
    fn adoption_follows_commit_order() {
        let t = tempfile::tempdir().unwrap();
        let (ring, daemon) = quiet(&t);
        let ring_id = ring.chain().unwrap().ring_id().clone();
        let (tx, rx) = std::sync::mpsc::channel();
        *ring.after_commit.lock().unwrap() = Some(Box::new(move || {
            let _ = tx.send(());
            std::thread::sleep(Duration::from_millis(200));
        }));
        let first = {
            let ring = ring.clone();
            std::thread::spawn(move || add_phone(&ring).1.head().version())
        };
        rx.recv().unwrap();
        let second = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                ring.record_host(&ring_id, "h_a", "a", daemon.sign_key(), &|| true)
            })
        };
        assert_eq!(first.join().unwrap(), 2);
        assert_eq!(second.join().unwrap(), Ok(true));
        *ring.after_commit.lock().unwrap() = None;
        let disk = stored(&t);
        assert_eq!(disk.chain.head().version(), 2);
        assert!(disk.host_members.contains_key("h_a"));
        let live = ring.lock().state.clone().unwrap();
        assert_eq!(live.chain, disk.chain, "live state is the last commit");
        assert_eq!(live.host_members, disk.host_members);
        // A stale state is refused.
        let mut old = disk.clone();
        old.chain = RosterChain::from_chain(disk.chain.versions()[..1].to_vec()).unwrap();
        assert!(!ring.adopt(old));
        assert_eq!(ring.chain().unwrap().head().version(), 2);
        ring.quit();
    }

    #[test]
    fn a_second_instance_waits_for_the_connection_and_takes_it_over() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (a, _) = open(cfg(t.path(), &r.url()));
        create(&a);
        let rid = a.chain().unwrap().ring_id().clone();
        wait_view(&a, "a connected", connected);
        let (b, _) = open(cfg(t.path(), &r.url()));
        let v = wait_view(&b, "b defers", |v| v.connection == "other-window");
        assert_eq!(v.ring_id.as_ref(), Some(&rid));
        assert!(v.members.iter().all(|m| m.presence.kind == "unknown"));
        a.quit();
        wait_view(&b, "b took over", connected);
        b.quit();
    }

    /// Waits until the observer was handed a view that satisfies `pred`.
    fn wait_observed(views: &Views, what: &str, pred: impl Fn(&RingView) -> bool) {
        let deadline = Instant::now() + WAIT;
        let mut last = views.last.lock().unwrap();
        while !last.as_ref().is_some_and(&pred) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}: {:?}", *last);
            last = views.cv.wait_timeout(last, left).unwrap().0;
        }
    }

    fn periods(r: &DesktopRing) -> u64 {
        r.reconcile_periods.load(Ordering::SeqCst)
    }

    fn manager() -> Arc<crate::Manager> {
        Arc::new(crate::Manager::new(crate::manager::tests::test_config(
            Arc::new(crate::manager::tests::NullObserver),
        )))
    }

    /// A window that does not own the connection keeps retrying the owner lock, but an
    /// unchanged store is not read again: no profile load, so no chain verification,
    /// across many completed `owner_retry` periods. A Roster change the owner writes still
    /// reaches it, and it takes over (told through its observer) when the owner quits.
    #[test]
    fn a_waiting_instance_reads_the_store_only_when_it_changed() {
        let one = relay();
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path(), &one.url());
        let period = c.owner_retry;
        let (a, _) = open(c);
        create(&a);
        let rid = a.chain().unwrap().ring_id().clone();
        wait_view(&a, "a connected", connected);
        let (b, views) = open(cfg(t.path(), &one.url()));
        wait_view(&b, "b defers", |v| {
            v.connection == "other-window" && v.ring_id.as_ref() == Some(&rid)
        });
        std::thread::sleep(3 * period);
        let (before, ran) = (b.store.test_profile_loads(), periods(&b));
        std::thread::sleep(10 * period);
        assert!(
            periods(&b) >= ran + 5,
            "only {} periods ran",
            periods(&b) - ran
        );
        assert_eq!(
            b.store.test_profile_loads() - before,
            0,
            "the waiting window re-read an unchanged store"
        );
        assert_eq!(b.view().connection, "other-window");
        // The owner enrolls a phone: version 2 on disk, picked up by the next period.
        add_phone(&a);
        let committed = Instant::now();
        wait_observed(&views, "b adopted the owner's version 2", |v| {
            v.version == Some(2)
        });
        assert!(
            committed.elapsed() < Duration::from_secs(1),
            "b took {:?} (period {period:?})",
            committed.elapsed()
        );
        a.quit();
        wait_observed(&views, "b took over", connected);
        b.quit();
    }

    /// A `chmod` changes no content: owner and waiting window still see it and repair the
    /// modes of `ring.json` and its directory within a few periods.
    #[test]
    fn a_loosened_mode_is_repaired_while_both_windows_are_idle() {
        use std::os::unix::fs::PermissionsExt;
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path(), &r.url());
        let (dir, period) = (c.dir.clone(), c.owner_retry);
        let (a, _) = open(c);
        create(&a);
        wait_view(&a, "a connected", connected);
        let (b, _) = open(cfg(t.path(), &r.url()));
        wait_view(&b, "b defers", |v| v.connection == "other-window");
        std::thread::sleep(3 * period);
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let file = dir.join("ring.json");
        for (p, loose) in [(&file, 0o644), (&dir, 0o755)] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(loose)).unwrap();
            let changed = Instant::now();
            wait_until("the mode repaired", || mode(p) & 0o077 == 0);
            assert!(
                changed.elapsed() < 10 * period + Duration::from_millis(500),
                "{} took {:?}",
                p.display(),
                changed.elapsed()
            );
        }
        a.quit();
        b.quit();
    }

    /// The store cannot be read for a while (its lock is not a file): the waiting window
    /// shows the problem, and once the lock is back it recovers on its own, although
    /// `ring.json` never changed; it then takes over with the problem cleared.
    #[test]
    fn a_waiting_instance_recovers_from_a_failed_read_without_a_store_change() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path(), &r.url());
        let dir = c.dir.clone();
        let (a, _) = open(c);
        create(&a);
        wait_view(&a, "a connected", connected);
        let (b, views) = open(cfg(t.path(), &r.url()));
        wait_view(&b, "b defers", |v| v.connection == "other-window");
        let lock = dir.join("ring.lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        // Something was committed: both windows look and cannot read.
        std::fs::write(dir.join("ring.notify"), b"poke").unwrap();
        wait_view(&b, "b shows the problem", |v| v.problem.is_some());
        let json = std::fs::read(dir.join("ring.json")).unwrap();
        std::fs::remove_dir(&lock).unwrap();
        wait_observed(&views, "b recovered", |v| {
            v.problem.is_none() && v.connection == "other-window" && v.enabled
        });
        assert_eq!(std::fs::read(dir.join("ring.json")).unwrap(), json);
        a.quit();
        wait_observed(&views, "b took over", |v| {
            connected(v) && v.problem.is_none()
        });
        b.quit();
    }

    /// A waiting window wins the owner lock while its routing worker keeps ticking: no
    /// Connector starts from the membership it held until the takeover's own store read is
    /// applied. If the old owner left the Ring just before it quit, none starts at all.
    fn takeover_waits_for_its_read(leave: bool) {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (a, _) = open(cfg(t.path(), &r.url()));
        create(&a);
        wait_view(&a, "a connected", connected);
        let mut c = cfg(t.path(), &r.url());
        // The reconciler stays out of it: only this test's thread and the routing worker
        // try the lock.
        c.owner_retry = Duration::from_secs(60);
        let (b, _) = open(c);
        let m = manager();
        b.attach_manager(&m).unwrap();
        wait_view(&b, "b defers", |v| {
            v.connection == "other-window" && v.enabled
        });
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let release_rx = Mutex::new(release_rx);
        *b.after_owner_load.lock().unwrap() = Some(Box::new(move || {
            if std::thread::current().name() == Some("takeover-test") {
                entered_tx.send(()).unwrap();
                let _ = release_rx.lock().unwrap().recv_timeout(WAIT);
            }
        }));
        if leave {
            a.store
                .set_aside(super::super::store::AsideReason::SelfRemoved, |_| Ok(()))
                .unwrap();
            a.forget_membership();
        }
        let taker = {
            let b = b.clone();
            std::thread::Builder::new()
                .name("takeover-test".into())
                .spawn(move || {
                    let deadline = Instant::now() + WAIT;
                    while b.lock().owner.is_none() && Instant::now() < deadline {
                        b.ensure_connector();
                    }
                })
                .unwrap()
        };
        a.quit();
        entered_rx
            .recv_timeout(WAIT)
            .expect("the test thread won the owner lock");
        let ticks = b.test_routing_ticks();
        wait_until("five routing ticks during the read", || {
            b.test_routing_ticks() >= ticks + 5
        });
        assert!(
            b.lock().connector.is_none(),
            "a Connector started from the held membership during the takeover read"
        );
        release_tx.send(()).unwrap();
        taker.join().unwrap();
        if leave {
            let ticks = b.test_routing_ticks();
            wait_until("five more routing ticks", || {
                b.test_routing_ticks() >= ticks + 5
            });
            assert!(b.lock().connector.is_none(), "a Connector for a Ring left");
            assert!(b.chain().is_none());
        } else {
            wait_view(&b, "b connected after its read", connected);
        }
        b.quit();
        m.shutdown();
    }

    #[test]
    fn takeover_starts_no_connector_before_its_read() {
        takeover_waits_for_its_read(false);
    }

    #[test]
    fn takeover_after_a_leave_starts_no_connector() {
        takeover_waits_for_its_read(true);
    }

    /// On the shipped receive path the Desktop's own Sessions (as
    /// `DesktopRing` builds them) never answer a Daemon's first message.
    /// The barrier: the Daemon sends its first messages, then answers the Desktop's own open
    /// on the same route; the Desktop's DATA on that session arrives after any answer it
    /// would have sent. Every HS2 the Daemon receives is captured.
    #[test]
    fn the_desktop_answers_no_daemon_first_message() {
        use ottiri_protocol::ring::noise::{read_hello, Header, Initiator, Kind};
        use std::io::Write as _;
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = open(cfg(t.path(), &r.url()));
        let dkeys = create(&ring);
        wait_view(&ring, "connected", connected);
        let routing = {
            let deadline = Instant::now() + WAIT;
            loop {
                if let Some(o) = ring.lock().routing.clone() {
                    if o.sessions.peers().is_empty() {
                        break o;
                    }
                }
                assert!(Instant::now() < deadline, "the Desktop's sessions");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let chain = routing.chain();
        let head = chain.head().clone();
        let rid = chain.ring_id().clone();
        let desk = head
            .roster()
            .members
            .iter()
            .find(|m| m.role == Role::Desktop)
            .unwrap()
            .clone();
        let (daemon, rec) = contract::connect(&r.target(), &chain, dkeys.clone());
        let from_desk = |kind: Kind| {
            rec.envelopes()
                .into_iter()
                .filter(|(f, p)| {
                    *f == desk.sign_key && Header::parse(p).is_ok_and(|(h, _)| h.kind == kind)
                })
                .map(|(_, p)| p)
                .collect::<Vec<_>>()
        };
        // The Desktop opens a session to the Daemon (allowed: it is not a Daemon).
        let sessions = routing.sessions.clone();
        let dkey = dkeys.sign_key();
        let opener = std::thread::spawn(move || sessions.open(&dkey));
        let deadline = Instant::now() + WAIT;
        let desk_hs1 = loop {
            if let Some(p) = from_desk(Kind::Hs1).pop() {
                break p;
            }
            assert!(Instant::now() < deadline, "the Desktop's first message");
            std::thread::sleep(Duration::from_millis(10));
        };
        // The Daemon's own first messages to the Desktop, then its answer.
        let ts = contract::now_ms();
        for i in 0..2 {
            let (_, hs1) = Initiator::start(&dkeys, &rid, &desk, ts + i).unwrap();
            daemon.send(&desk.sign_key, &hs1).unwrap();
        }
        let hello = read_hello(&dkeys, &rid, &desk.sign_key, &head, &desk_hs1).unwrap();
        let (session, answer) = hello.accept().unwrap();
        daemon.send(&desk.sign_key, &answer).unwrap();
        let mut s = opener.join().unwrap().unwrap();
        s.write_all(b"barrier").unwrap();
        let (_, mut opener_half) = session.split();
        let deadline = Instant::now() + WAIT;
        loop {
            let got = from_desk(Kind::Data)
                .iter()
                .any(|p| opener_half.open(p).is_ok());
            if got {
                break;
            }
            assert!(Instant::now() < deadline, "the barrier");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            from_desk(Kind::Hs2).is_empty(),
            "the Desktop answered a Daemon"
        );
        assert_eq!(routing.sessions.candidate_sid(&dkey), None);
        assert_eq!(s.role(), Role::Daemon);
    }

    #[test]
    fn view_maps_presence() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = open(cfg(t.path(), &r.url()));
        let dk = create(&ring);
        let kind = |ring: &DesktopRing| {
            ring.view()
                .members
                .iter()
                .find(|m| m.daemon_key == Some(dk.sign_key()))
                .and_then(|m| m.daemon_presence.clone())
                .unwrap()
        };
        wait_view(&ring, "never connected", |v| {
            connected(v)
                && v.members
                    .iter()
                    .any(|m| m.this_app && m.presence.kind == "online")
        });
        assert_eq!(kind(&ring).kind, "never");
        let chain = ring.chain().unwrap();
        let (c, _) = contract::connect(&r.target(), &chain, dk.clone());
        wait_view(&ring, "online", |_| kind(&ring).kind == "online");
        c.bye(ByeReason::quit()).unwrap();
        wait_view(&ring, "closed", |_| kind(&ring).kind == "closed");
        assert_eq!(kind(&ring).reason.as_deref(), Some("quit"));
        let (c, _) = contract::connect(&r.target(), &chain, dk.clone());
        wait_view(&ring, "online again", |_| kind(&ring).kind == "online");
        drop(c);
        wait_view(&ring, "unreachable", |_| kind(&ring).kind == "unreachable");
        // Without a Relay connection of its own, the Desktop does not know.
        drop(r);
        wait_view(&ring, "unknown", |v| {
            !connected(v) && v.members.iter().all(|m| m.presence.kind == "unknown")
        });
        ring.quit();
    }

    /// A local Leave committed by one instance: another instance on the same store drops
    /// its live membership on reload instead of keeping the old Ring.
    #[test]
    fn follower_drops_membership_another_instance_left() {
        let t = tempfile::tempdir().unwrap();
        let (a, _) = open(cfg(t.path(), "ws://127.0.0.1:9"));
        create(&a);
        let (b, _) = open(cfg(t.path(), "ws://127.0.0.1:9"));
        wait_view(&b, "follower enrolled", |v| v.enabled);
        a.store
            .set_aside(super::super::store::AsideReason::SelfRemoved, |_| Ok(()))
            .unwrap();
        a.forget_membership();
        assert!(!a.view().enabled);
        wait_view(&b, "follower left", |v| !v.enabled && v.problem.is_none());
        assert!(b.chain().is_none());
        a.quit();
        b.quit();
    }

    #[test]
    fn unreadable_state_is_moved_aside_and_reported() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ring");
        super::super::store::ensure_private_dir(&dir).unwrap();
        super::super::store::write_private(&dir.join("ring.json"), b"{\"v\":1,\"signSe").unwrap();
        let (ring, _) = open(cfg(t.path(), "ws://127.0.0.1:9"));
        let v = ring.view();
        assert!(!v.enabled);
        assert_eq!(v.problem.as_deref(), Some("recovered"));
        assert!(v.problem_detail.unwrap().contains("ring.json.bad-"));
        // No new identity without an explicit start-over.
        assert!(ring.store.retained_keys().is_err());
        ring.store.clear_moved_aside().unwrap();
        create(&ring);
        let v = ring.view();
        assert!(v.enabled && v.problem.is_none());
        // What could not be read is still there: it may be all that is left of the old identity.
        let kept = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| std::fs::read(e.unwrap().path()).ok())
                .filter(|b| b.starts_with(b"{\"v\":1,\"signSe") && !b.ends_with(b"}"))
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(
            kept().into_iter().collect::<Vec<_>>(),
            [b"{\"v\":1,\"signSe"]
        );
        // Two of them, one millisecond apart: neither takes the other's place.
        for ms in [1, 2] {
            let bad = dir.join(format!("ring.json.bad-179000000000{ms}"));
            std::fs::write(bad, format!("{{\"v\":1,\"signSeed{ms}")).unwrap();
        }
        ring.store.clear_moved_aside().unwrap();
        assert_eq!(kept().len(), 3);
        ring.quit();
    }

    #[test]
    fn corruption_after_open_is_reported_and_never_replaced_implicitly() {
        let t = tempfile::tempdir().unwrap();
        let (ring, daemon) = quiet(&t);
        let first = ring.chain().unwrap();
        std::fs::write(t.path().join("ring/ring.json"), b"torn").unwrap();
        let key = daemon.sign_key();
        assert_eq!(
            ring.record_host(first.ring_id(), "h_a", "a", key, &|| true),
            Ok(false)
        );
        let v = ring.view();
        assert_eq!(v.problem.as_deref(), Some("recovered"));
        assert!(!v.enabled && v.members.is_empty());
        // A failing change reports it as well.
        assert!(ring.install_accepted(&first).is_err());
        assert_eq!(ring.view().problem.as_deref(), Some("recovered"));
        assert!(ring.store.retained_keys().is_err());
        ring.store.clear_moved_aside().unwrap();
        create(&ring);
        assert!(ring.view().problem.is_none());
        assert_ne!(ring.chain().unwrap().ring_id(), first.ring_id());
        ring.quit();
    }

    fn stored(t: &tempfile::TempDir) -> RingState {
        Store::new(t.path().join("ring")).load().unwrap().0.unwrap()
    }

    /// A configured Host whose Daemon is a member shows as that member. Nothing is signed.
    #[test]
    fn a_configured_host_is_matched_with_its_member() {
        let t = tempfile::tempdir().unwrap();
        let (ring, own) = quiet(&t);
        let (phone, _) = add_phone(&ring);
        let head = ring.chain().unwrap().head().clone();
        let id = head.ring_id();
        let record = |ring_id: &RingId, key: SignKey, current: bool| {
            ring.record_host(ring_id, "h_aaaaaaaa", "a", key, &|| current)
        };
        let stranger = DeviceKeys::generate().unwrap();
        for (ring_id, key, current) in [
            (id, stranger.sign_key(), true),
            (id, phone.sign_key(), true),
            (id, own.sign_key(), false),
            (&RingId::derive(&stranger.sign_key()), own.sign_key(), true),
        ] {
            assert_eq!(record(ring_id, key, current), Ok(false));
        }
        assert!(stored(&t).host_members.is_empty());
        assert_eq!(record(id, own.sign_key(), true), Ok(true));
        let sig = ring.store.signature();
        assert_eq!(record(id, own.sign_key(), true), Ok(true));
        assert_eq!(ring.store.signature(), sig, "nothing written twice");
        assert_eq!(stored(&t).chain.head(), &head);
        let host = || {
            let v = ring.view();
            v.members
                .iter()
                .find(|m| m.this_app)
                .unwrap()
                .host_id
                .clone()
        };
        assert_eq!(host().as_deref(), Some("h_aaaaaaaa"));
        ring.set_configured_hosts(Arc::new(|_: &str| false));
        assert_eq!(host(), None, "no longer configured");
        ring.quit();
    }

    #[test]
    fn refused_settings_are_reported_as_unreadable() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ring");
        let (ring, _) = open(cfg(t.path(), "ws://127.0.0.1:9"));
        create(&ring);
        let real = t.path().join("elsewhere.json");
        std::fs::rename(dir.join("ring.json"), &real).unwrap();
        std::os::unix::fs::symlink(&real, dir.join("ring.json")).unwrap();
        assert!(!ring.reload());
        let v = ring.view();
        assert_eq!(v.problem.as_deref(), Some("unreadable"));
        assert!(!v.enabled);
        ring.quit();
    }

    // ---- Pairing ------------------------------------------------------------------------

    #[derive(Default)]
    struct Pairings {
        events: Mutex<Vec<PairingEvent>>,
        cv: Condvar,
    }

    impl PairingObserver for Pairings {
        fn pairing(&self, e: &PairingEvent) {
            self.events.lock().unwrap().push(e.clone());
            self.cv.notify_all();
        }
    }

    impl Pairings {
        /// The first event after `Waiting`.
        fn outcome(&self) -> PairingEvent {
            let deadline = Instant::now() + WAIT;
            let mut ev = self.events.lock().unwrap();
            loop {
                if let Some(e) = ev.iter().find(|e| **e != PairingEvent::Waiting) {
                    return e.clone();
                }
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "no outcome: {ev:?}");
                ev = self.cv.wait_timeout(ev, left).unwrap().0;
            }
        }
    }

    #[test]
    fn a_new_offer_ends_the_old_one() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = open(cfg(t.path(), &r.url()));
        create(&ring);
        wait_view(&ring, "connected", connected);
        let obs = Arc::new(Pairings::default());
        let old = ring.pair_phone(obs.clone()).unwrap();
        assert!(old.expires_at > now());
        let offer = PairingOffer::parse(&old.payload).unwrap();
        assert_eq!(offer.head.hash, ring.chain().unwrap().head().hash());
        // The secret is not in the state file.
        let file = std::fs::read_to_string(t.path().join("ring/ring.json")).unwrap();
        assert!(!file.contains(&ottiri_protocol::ring::b64::encode(offer.secret.as_bytes())));
        let new = ring.pair_phone(Arc::new(Pairings::default())).unwrap();
        assert_ne!(new.payload, old.payload);
        assert_eq!(
            obs.outcome(),
            PairingEvent::Failed {
                code: "cancelled".into()
            }
        );
        ring.quit();
    }

    fn joining(k: &DeviceKeys) -> PublicIdentity {
        PublicIdentity {
            sign_key: k.sign_key(),
            noise_key: k.noise_key(),
            name: "phone".into(),
        }
    }

    #[test]
    fn phone_admission_enrolls_new_phones_and_recognizes_its_own() {
        let new = || DeviceKeys::generate().unwrap();
        let (desktop, daemon, known, fresh) = (new(), new(), new(), new());
        let g = testing::computer("ws://127.0.0.1:9", 100, &desktop, &daemon);
        let head = testing::enroll(&g, &desktop, 101, &[("phone", Role::Mobile, &known)]);
        let at = head.hash();
        assert!(matches!(
            phone_admission(&head, &joining(&fresh), &at),
            Ok(PhoneAdmission::Enroll)
        ));
        let refusal = |phone: &PublicIdentity, at: &str| phone_admission(&head, phone, at).err();
        // The offer was made at another head: stale, nothing committed.
        assert_eq!(
            refusal(&joining(&fresh), &g.hash()),
            Some(PairRefusal::Stale)
        );
        // Exactly this phone already: the accepted head.
        let Ok(PhoneAdmission::Enrolled(j)) = phone_admission(&head, &joining(&known), &at) else {
            panic!("an enrolled phone must recover");
        };
        assert_eq!((j.version, j.hash), (2, at.clone()));
        assert_eq!(j.signed_by, desktop.sign_key());
        // One of its keys with another one, or another device's keys.
        let mut changed = joining(&known);
        changed.noise_key = fresh.noise_key();
        assert_eq!(refusal(&changed, &at), Some(PairRefusal::Duplicate));
        let mut noise = joining(&fresh);
        noise.noise_key = known.noise_key();
        assert_eq!(refusal(&noise, &at), Some(PairRefusal::Duplicate));
        assert_eq!(
            refusal(&joining(&daemon), &at),
            Some(PairRefusal::Duplicate)
        );
    }

    #[test]
    fn phone_admission_refuses_a_full_ring() {
        let new = || DeviceKeys::generate().unwrap();
        let (desktop, daemon) = (new(), new());
        let hosts: Vec<_> = (2..MAX_MEMBERS).map(|_| new()).collect();
        let computer = [
            ("desk", Role::Desktop, &desktop),
            ("desk", Role::Daemon, &daemon),
        ];
        let hosts: Vec<_> = hosts.iter().map(|k| [("h", Role::Daemon, k)]).collect();
        let mut devices: Vec<testing::Device<'_>> = vec![&computer];
        devices.extend(hosts.iter().map(|h| &h[..]));
        let head = testing::genesis("ws://127.0.0.1:9", 100, &devices);
        assert_eq!(head.roster().members.len(), MAX_MEMBERS);
        assert_eq!(
            phone_admission(&head, &joining(&new()), &head.hash()).err(),
            Some(PairRefusal::Full)
        );
    }

    #[test]
    fn pairing_needs_connection_owner() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (none, _) = open(cfg(t.path(), &r.url()));
        assert_eq!(
            none.pair_phone(Arc::new(Pairings::default())).unwrap_err(),
            PAIR_NOT_ENABLED
        );
        none.quit();
        let (a, _) = open(cfg(t.path(), &r.url()));
        create(&a);
        wait_view(&a, "a connected", connected);
        let (b, _) = open(cfg(t.path(), &r.url()));
        wait_view(&b, "b defers", |v| v.connection == "other-window");
        assert_eq!(
            b.pair_phone(Arc::new(Pairings::default())).unwrap_err(),
            PAIR_OTHER_WINDOW
        );
        a.quit();
        b.quit();
    }

    // ---- Removal ------------------------------------------------------------------

    use ottiri_protocol::ring::relay::wire::RelayFrame;
    use std::sync::atomic::AtomicU64;

    fn wait_until(what: &str, pred: impl Fn() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !pred() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The Relay's answer to `keys` logging in now.
    fn login_error(r: &TestRelay, rid: &RingId, keys: &DeviceKeys) -> Option<ErrorCodeOf> {
        let t = r.target();
        let mut c = contract::RawConn::open(&t, rid).unwrap();
        let (nonce, _) = c.challenge();
        c.auth(keys, &t.origin(), rid, &nonce);
        c.error(WAIT).map(|e| e.0)
    }

    type ErrorCodeOf = ottiri_protocol::ring::relay::wire::ErrorCode;

    #[test]
    fn remove_member_publishes_a_version_without_it() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = open(cfg(t.path(), &r.url()));
        create(&ring);
        wait_view(&ring, "connected", connected);
        let (phone, chain) = add_phone(&ring);
        let rid = chain.ring_id().clone();
        wait_until("v2 on the relay", || r.head_version(&rid) == Some(2));
        // The predicate may take the Hosts manager's lock: it never runs under the commit
        // lock, also when the change is emitted from within a commit.
        ring.record_host(&rid, "h_a", "a", own_daemon(&ring), &|| true)
            .unwrap();
        let (calls, under) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (c2, u2, weak) = (calls.clone(), under.clone(), Arc::downgrade(&ring));
        ring.set_configured_hosts(Arc::new(move |_: &str| {
            c2.fetch_add(1, Ordering::SeqCst);
            let held = weak.upgrade().is_some_and(|r| {
                *r.commit_owner.lock().unwrap() == Some(std::thread::current().id())
            });
            u2.fetch_add(held as u64, Ordering::SeqCst);
            false
        }));
        let before = calls.load(Ordering::SeqCst);
        let c = ring.remove_member(&phone.sign_key()).unwrap();
        assert!(calls.load(Ordering::SeqCst) > before, "the view was built");
        assert_eq!(under.load(Ordering::SeqCst), 0, "asked under the lock");
        assert_eq!(c.head().version(), 3);
        assert!(c.head().member(&phone.sign_key()).is_none());
        assert_eq!(stored(&t).chain, c, "committed");
        assert_eq!(ring.view().members.len(), 1);
        // The Relay holds it and refuses the phone.
        assert_eq!(r.head_version(&rid), Some(3));
        assert_eq!(login_error(&r, &rid, &phone), Some(ErrorCodeOf::NotMember));
        // Again: nothing to do.
        assert_eq!(ring.remove_member(&phone.sign_key()).unwrap(), c);
        ring.quit();
    }

    fn own_daemon(ring: &DesktopRing) -> SignKey {
        ring.view().members[0].daemon_key.unwrap()
    }

    /// A Roster the Relay sends that a Daemon signed is ignored: the Desktop keeps its head.
    #[test]
    fn a_daemon_signed_roster_is_ignored() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = open(cfg(t.path(), &r.url()));
        let daemon = create(&ring);
        wait_view(&ring, "connected", connected);
        let chain = ring.chain().unwrap();
        let intruder = DeviceKeys::generate().unwrap();
        let device = [("intruder", Role::Mobile, &intruder)];
        let forged = testing::enroll_unchecked(chain.head(), &daemon, now(), &device);
        let frame = RelayFrame::Roster {
            roster: forged.token().to_string(),
        }
        .encode();
        assert!(r.inject(chain.ring_id(), &this_app(&ring), &frame));
        // The Daemon coming online is announced on the same socket after the forged Roster:
        // once the view shows it, the forged one was handled.
        let (_daemon, _) = contract::connect(&r.target(), &chain, daemon.clone());
        wait_view(&ring, "the Daemon online", |v| {
            v.members[0]
                .daemon_presence
                .as_ref()
                .is_some_and(|p| p.kind == "online")
        });
        assert_eq!(ring.view().version, Some(1));
        assert_eq!(stored(&t).chain, chain);
        ring.quit();
    }

    #[test]
    fn remove_member_needs_the_connection_owner() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let k = DeviceKeys::generate().unwrap();
        let (none, _) = open(cfg(t.path(), &r.url()));
        assert_eq!(
            none.remove_member(&k.sign_key()).unwrap_err(),
            PAIR_NOT_ENABLED
        );
        none.quit();
        let (a, _) = open(cfg(t.path(), &r.url()));
        create(&a);
        wait_view(&a, "a connected", connected);
        let (b, _) = open(cfg(t.path(), &r.url()));
        wait_view(&b, "b defers", |v| v.connection == "other-window");
        assert_eq!(
            b.remove_member(&k.sign_key()).unwrap_err(),
            PAIR_OTHER_WINDOW
        );
        a.quit();
        b.quit();
    }

    // ---- The daily quota ------------------------------------------------------------

    use ottiri_protocol::ring::relay::contract::RawConn;
    use ottiri_protocol::ring::relay::wire::ClientFrame;

    fn quota_relay(limit: u64) -> Arc<TestRelay> {
        Arc::new(TestRelay::start_with(TestRelayOptions {
            auth_timeout: Duration::from_millis(500),
            quota_frames_per_day: Some(limit),
            ..TestRelayOptions::default()
        }))
    }

    /// Probes every `every`, and every `limited` while the notice is shown.
    fn probing(
        dir: &std::path::Path,
        r: &TestRelay,
        every: u64,
        limited: u64,
    ) -> DesktopRingConfig {
        let mut c = cfg(dir, &r.url());
        c.quota_probe = Duration::from_millis(every);
        c.quota_probe_limited = Duration::from_millis(limited);
        c
    }

    /// A Ring opened with `c` on `r`, with a paired phone: the ring, its views, the phone's
    /// keys and chain.
    fn with_phone_cfg(
        c: DesktopRingConfig,
    ) -> (Arc<DesktopRing>, Arc<Views>, Arc<DeviceKeys>, RosterChain) {
        let (ring, views) = open(c);
        create(&ring);
        wait_view(&ring, "connected", connected);
        let (phone, chain) = add_phone(&ring);
        (ring, views, phone, chain)
    }

    /// Uses up the Ring's quota for the day from the phone's own socket.
    fn use_up_quota(r: &TestRelay, chain: &RosterChain, phone: &DeviceKeys) {
        let mut m = RawConn::login(&r.target(), chain, phone);
        let head = chain.head().version();
        for id in 1..=1000 {
            m.send(&ClientFrame::RosterGet { id, since: head }.encode())
                .unwrap();
            match m.frame(WAIT) {
                Some(RelayFrame::RosterChain { .. }) => {}
                Some(RelayFrame::Error {
                    code: ErrorCode::Quota,
                    ..
                }) => return,
                other => panic!("expected roster.chain or quota, got {other:?}"),
            }
        }
        panic!("the quota was never reached");
    }

    /// Shows the notice until `until`, as a refusal would.
    fn set_quota_until(ring: &DesktopRing, until: u64) {
        {
            let mut l = ring.lock();
            l.quota.until = Some(until);
            l.quota.rev += 1;
        }
        ring.emit();
    }

    /// Makes the next probe due at once.
    fn probe_soon(ring: &DesktopRing) {
        ring.lock().quota.last_probe = None;
    }

    fn probe_results(ring: &DesktopRing) -> Vec<bool> {
        ring.probe_results.lock().unwrap().clone()
    }

    fn on_probe_result(ring: &DesktopRing, f: impl Fn(&Result<(), RingError>) + Send + 'static) {
        *ring.before_probe_apply.lock().unwrap() = Some(Box::new(f));
    }

    fn this_app(ring: &DesktopRing) -> SignKey {
        ring.view()
            .members
            .iter()
            .find(|m| m.this_app)
            .unwrap()
            .sign_key
    }

    fn is_quota(r: &Result<(), RingError>) -> bool {
        matches!(
            r,
            Err(RingError::Relay {
                code: ErrorCode::Quota,
                ..
            })
        )
    }

    #[test]
    fn next_utc_midnight_is_the_relays_day_end() {
        assert_eq!(next_utc_midnight(0), 86_400);
        assert_eq!(next_utc_midnight(86_399), 86_400);
        assert_eq!(next_utc_midnight(86_400), 172_800);
    }

    #[test]
    fn quota_notice_lapses_at_reset() {
        assert_eq!(quota_notice(None, 100), None);
        assert_eq!(quota_notice(Some(101), 100), Some(101));
        assert_eq!(quota_notice(Some(100), 100), None);
        assert_eq!(quota_notice(Some(99), 100), None);
    }

    #[test]
    fn probe_due_spacing() {
        let c = DesktopRingConfig::new("/x".into(), "desk".into());
        let at = Instant::now();
        let min = Duration::from_secs(60);
        assert!(probe_due(None, false, at, &c));
        assert!(probe_due(None, true, at, &c));
        assert!(!probe_due(Some(at), false, at + 9 * min, &c));
        assert!(probe_due(Some(at), false, at + 10 * min, &c));
        assert!(!probe_due(Some(at), true, at + 59 * min, &c));
        assert!(probe_due(Some(at), true, at + 60 * min, &c));
    }

    #[test]
    fn quota_refusal_reaches_the_ring_view() {
        let r = quota_relay(60);
        let t = tempfile::tempdir().unwrap();
        let (ring, views, phone, chain) =
            with_phone_cfg(probing(t.path(), &r, 100, 60 * 60 * 1000));
        assert_eq!(ring.view().quota_reset_at, None);
        use_up_quota(&r, &chain, &phone);
        let v = wait_view(&ring, "the quota notice", |v| v.quota_reset_at.is_some());
        assert_eq!(v.quota_reset_at, Some(next_utc_midnight(now())));
        assert!(v.relay_hosted, "the test's hosted URL is the relay's");
        wait_until("the observer told", || {
            views
                .last
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.quota_reset_at.is_some())
        });
        ring.quit();
    }

    #[test]
    fn own_relay_is_not_hosted() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let mut c = cfg(t.path(), &r.url());
        c.hosted_relay_url = "wss://relay.example.org".into();
        let (ring, _) = open(c);
        create(&ring);
        let v = wait_view(&ring, "connected", connected);
        assert!(!v.limited);
        assert!(!v.relay_hosted);
        ring.quit();
    }

    #[test]
    fn accepted_probe_clears_the_notice() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, views, _, _) = with_phone_cfg(probing(t.path(), &r, 60 * 60 * 1000, 100));
        wait_until("the first probe", || !probe_results(&ring).is_empty());
        set_quota_until(&ring, now() + 3600);
        assert!(ring.view().quota_reset_at.is_some());
        wait_view(&ring, "the notice cleared", |v| v.quota_reset_at.is_none());
        wait_until("the observer told", || {
            views
                .last
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.quota_reset_at.is_none())
        });
        ring.quit();
    }

    /// Every view the observer was told, in order.
    #[derive(Default)]
    struct History(Mutex<Vec<RingView>>);

    impl RingObserver for History {
        fn changed(&self, v: &RingView) {
            self.0.lock().unwrap().push(v.clone());
        }
    }

    /// The notice is first seen ahead of its reset time; once that passes, the observer is
    /// told a view without it, with nothing else emitting (no phone, so no probes either).
    #[test]
    fn lapsed_notice_is_emitted_cleared() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let seen = Arc::new(History::default());
        let ring = DesktopRing::open(cfg(t.path(), &r.url()), seen.clone());
        create(&ring);
        wait_view(&ring, "connected", connected);
        let until = now() + 2;
        set_quota_until(&ring, until);
        let shown = seen
            .0
            .lock()
            .unwrap()
            .iter()
            .rposition(|v| v.quota_reset_at == Some(until))
            .expect("the notice shown ahead of its reset time");
        let deadline = Instant::now() + WAIT;
        loop {
            let later = seen.0.lock().unwrap()[shown + 1..]
                .iter()
                .any(|v| v.connection == "connected" && v.quota_reset_at.is_none());
            if later {
                break;
            }
            assert!(Instant::now() < deadline, "no view without the notice");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(now() >= until);
        assert_eq!(ring.lock().quota.until, None);
        ring.quit();
    }

    #[test]
    fn other_window_shows_no_quota() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (a, _) = open(cfg(t.path(), &r.url()));
        create(&a);
        wait_view(&a, "a connected", connected);
        set_quota_until(&a, now() + 3600);
        assert!(a.view().quota_reset_at.is_some());
        let (b, _) = open(cfg(t.path(), &r.url()));
        wait_view(&b, "b defers", |v| v.connection == "other-window");
        set_quota_until(&b, now() + 3600);
        assert_eq!(b.view().quota_reset_at, None);
        a.quit();
        b.quit();
    }

    #[test]
    fn ring_view_serializes_quota_fields() {
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = quiet(&t);
        let json = serde_json::to_value(ring.view()).unwrap();
        assert_eq!(json["quotaResetAt"], Value::Null);
        assert_eq!(json["relayHosted"], true);
        set_quota_until(&ring, 4_000_000_000);
        let json = serde_json::to_value(ring.view()).unwrap();
        assert_eq!(json["quotaResetAt"], 4_000_000_000u64);
        ring.quit();
    }

    /// An accepted probe whose answer comes after a newer refusal leaves the notice standing.
    #[test]
    fn a_refusal_after_the_probe_was_sent_keeps_the_notice() {
        let r = Arc::new(relay());
        let t = tempfile::tempdir().unwrap();
        let hour = 60 * 60 * 1000;
        let (ring, _, _, chain) = with_phone_cfg(probing(t.path(), &r, hour, hour));
        wait_until("the first probe", || probe_results(&ring).len() == 1);
        set_quota_until(&ring, now() + 3600);
        let (rid, me) = (chain.ring_id().clone(), this_app(&ring));
        let (weak, relay) = (Arc::downgrade(&ring), r.clone());
        on_probe_result(&ring, move |res| {
            assert_eq!(res, &Ok(()));
            let ring = weak.upgrade().unwrap();
            let rev = ring.lock().quota.rev;
            let refusal = RelayFrame::Error {
                code: ErrorCode::Quota,
                id: None,
                to: None,
                detail: None,
            };
            assert!(relay.inject(&rid, &me, &refusal.encode()));
            wait_until("the refusal noted", || ring.lock().quota.rev != rev);
        });
        probe_soon(&ring);
        wait_until("the second probe", || probe_results(&ring).len() == 2);
        assert!(ring.view().quota_reset_at.is_some(), "the notice stays");
        assert_eq!(probe_results(&ring), vec![true, false], "fenced off");
        ring.quit();
    }

    /// A probe's refusal that is applied after the app quit shows no notice.
    #[test]
    fn a_stale_refusal_after_quit_shows_no_notice() {
        let r = quota_relay(60);
        let t = tempfile::tempdir().unwrap();
        let hour = 60 * 60 * 1000;
        let (ring, _, phone, chain) = with_phone_cfg(probing(t.path(), &r, hour, hour));
        wait_until("the first probe", || probe_results(&ring).len() == 1);
        use_up_quota(&r, &chain, &phone);
        let weak = Arc::downgrade(&ring);
        on_probe_result(&ring, move |res| {
            assert!(is_quota(res), "{res:?}");
            weak.upgrade().unwrap().quit();
        });
        probe_soon(&ring);
        wait_until("the second probe", || probe_results(&ring).len() == 2);
        assert_eq!(ring.view().quota_reset_at, None, "no notice");
        assert_eq!(probe_results(&ring), vec![true, false], "fenced off");
    }

    /// A probe's refusal that is applied after the notice it caused has lapsed (the quota
    /// recovered meanwhile) does not bring the notice back.
    #[test]
    fn a_stale_refusal_after_recovery_shows_no_notice() {
        let r = quota_relay(60);
        let t = tempfile::tempdir().unwrap();
        let hour = 60 * 60 * 1000;
        let (ring, _, phone, chain) = with_phone_cfg(probing(t.path(), &r, hour, hour));
        wait_until("the first probe", || probe_results(&ring).len() == 1);
        use_up_quota(&r, &chain, &phone);
        let weak = Arc::downgrade(&ring);
        on_probe_result(&ring, move |res| {
            assert!(is_quota(res), "{res:?}");
            let ring = weak.upgrade().unwrap();
            wait_until("the refusal noted", || ring.view().quota_reset_at.is_some());
            // The reset time passes; the reconcile tick clears the notice.
            ring.lock().quota.until = Some(now() - 1);
            wait_until("the lapse", || ring.lock().quota.until.is_none());
        });
        probe_soon(&ring);
        wait_until("the second probe", || probe_results(&ring).len() == 2);
        assert_eq!(ring.view().quota_reset_at, None, "no notice");
        assert_eq!(probe_results(&ring), vec![true, false], "fenced off");
        ring.quit();
    }

    /// Refusals of other frames count toward the connection's streak: probing as fast as it
    /// may, the Desktop stops before the Relay's close for 32 refusals in a row.
    #[test]
    fn mixed_traffic_does_not_probe_into_a_quota_close() {
        let r = quota_relay(60);
        let t = tempfile::tempdir().unwrap();
        let (ring, _, phone, chain) = with_phone_cfg(probing(t.path(), &r, 10, 10));
        wait_until("the first probe", || !probe_results(&ring).is_empty());
        let c = ring.lock().connector.clone().unwrap();
        let conn = c.connection();
        assert!(conn.is_some());
        use_up_quota(&r, &chain, &phone);
        let token = contract::fake_entitlement(chain.ring_id());
        for _ in 0..10 {
            let e = c.put_entitlement(&token).unwrap_err();
            assert!(is_quota(&Err(e)));
        }
        wait_until("the probes stop", || {
            ring.lock().quota.streak.1 >= PROBE_STREAK_LIMIT
        });
        // Long enough for the 32nd refusal at the probe rate (a tick every 50 ms).
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(c.connection(), conn, "the Relay never closed the socket");
        let (streak, conn_epoch) = {
            let l = ring.lock();
            (l.quota.streak, l.conn_epoch)
        };
        assert_eq!(streak.0, conn_epoch);
        assert!(
            (streak.1 as usize) < QUOTA_REFUSALS_BEFORE_CLOSE,
            "{streak:?}"
        );
        let v = ring.view();
        assert_eq!(v.connection, "connected");
        assert!(v.quota_reset_at.is_some());
        ring.quit();
    }

    /// The probes stop at the streak limit on this connection.
    fn at_streak_limit(ring: &DesktopRing) {
        wait_until("no probe in flight", || {
            ring.lock().quota.in_flight.is_none()
        });
        {
            let mut l = ring.lock();
            l.quota.streak = (l.conn_epoch, PROBE_STREAK_LIMIT);
            l.quota.until = Some(now() + 3600);
            l.quota.rev += 1;
        }
        wait_until("no probe in flight", || {
            ring.lock().quota.in_flight.is_none()
        });
        let n = probe_results(ring).len();
        std::thread::sleep(QUIET);
        assert_eq!(probe_results(ring).len(), n, "no probe at the limit");
    }

    const QUIET: Duration = Duration::from_millis(300);

    /// At the streak limit the probes stop; once the notice lapses (the Relay's day ended,
    /// so its next frame is accepted), they resume on the same connection.
    #[test]
    fn probing_resumes_after_the_quota_resets() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _, _, _) = with_phone_cfg(probing(t.path(), &r, 10, 10));
        wait_until("the first probe", || !probe_results(&ring).is_empty());
        at_streak_limit(&ring);
        let n = probe_results(&ring).len();
        ring.lock().quota.until = Some(now());
        wait_until("probing resumed", || probe_results(&ring).len() > n);
        wait_view(&ring, "no notice", |v| v.quota_reset_at.is_none());
        ring.quit();
    }

    /// An accepted counted request of the connection (an `entitlement.put`, say) ends the run
    /// of refusals, as it does on the Relay: the probes resume.
    #[test]
    fn an_accepted_request_ends_the_refusal_run() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _, _, chain) = with_phone_cfg(probing(t.path(), &r, 10, 10));
        wait_until("the first probe", || !probe_results(&ring).is_empty());
        at_streak_limit(&ring);
        let n = probe_results(&ring).len();
        let c = ring.lock().connector.clone().unwrap();
        c.put_entitlement(&contract::fake_entitlement(chain.ring_id()))
            .unwrap();
        wait_until("probing resumed", || probe_results(&ring).len() > n);
        wait_view(&ring, "no notice", |v| v.quota_reset_at.is_none());
        ring.quit();
    }

    /// A quota report of a Connector retired with its Ring (unreadable settings, started
    /// over) that arrives after the replacement's Connector is up changes nothing there.
    #[test]
    fn a_retired_connectors_quota_report_changes_nothing() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let (ring, _) = open(cfg(t.path(), &r.url()));
        create(&ring);
        wait_view(&ring, "connected", connected);
        let old = Events {
            ring: Arc::downgrade(&ring),
            epoch: ring.lock().epoch,
        };
        std::fs::write(t.path().join("ring").join("ring.json"), b"torn").unwrap();
        ring.reload();
        assert_eq!(ring.view().problem.as_deref(), Some("recovered"));
        ring.store.clear_moved_aside().unwrap();
        create(&ring);
        wait_view(&ring, "the new Ring connected", connected);
        let conn_epoch = ring.lock().conn_epoch;
        old.quota(&r.url(), None);
        old.state(&LinkState::Stopped { error: None });
        let v = ring.view();
        assert_eq!(v.quota_reset_at, None, "no notice on the new Ring");
        assert_eq!(v.connection, "connected");
        let l = ring.lock();
        assert_eq!(l.quota.streak.1, 0);
        assert_eq!(l.conn_epoch, conn_epoch);
        drop(l);
        ring.quit();
    }

    /// An accepted probe whose answer is applied after the connection changed (the Relay
    /// dropped it and the Connector reconnected) clears nothing.
    #[test]
    fn a_probe_answer_applied_after_a_reconnect_is_fenced() {
        let r = Arc::new(relay());
        let t = tempfile::tempdir().unwrap();
        let hour = 60 * 60 * 1000;
        let (ring, _, _, chain) = with_phone_cfg(probing(t.path(), &r, hour, hour));
        wait_until("the first probe", || probe_results(&ring).len() == 1);
        set_quota_until(&ring, now() + 3600);
        let (rid, me) = (chain.ring_id().clone(), this_app(&ring));
        let (weak, relay) = (Arc::downgrade(&ring), r.clone());
        on_probe_result(&ring, move |res| {
            assert_eq!(res, &Ok(()));
            let ring = weak.upgrade().unwrap();
            let before = ring.lock().conn_epoch;
            assert!(relay.kick(&rid, &me, 1011));
            wait_until("reconnected", || {
                let l = ring.lock();
                l.conn_epoch != before && matches!(l.link, Some(LinkState::Connected { .. }))
            });
        });
        probe_soon(&ring);
        wait_until("the second probe", || probe_results(&ring).len() == 2);
        assert!(ring.view().quota_reset_at.is_some(), "the notice stays");
        assert_eq!(probe_results(&ring), vec![true, false], "fenced off");
        ring.quit();
    }

    // ---- Quota refusals at connect and quota closes ---------------------------------

    use ottiri_protocol::ring::relay::wire::close;

    /// The Relay closes the Desktop's socket for quota: the notice shows.
    #[test]
    fn quota_close_shows_the_notice() {
        let r = relay();
        let t = tempfile::tempdir().unwrap();
        let hour = 60 * 60 * 1000;
        let (ring, _, _, chain) = with_phone_cfg(probing(t.path(), &r, hour, hour));
        wait_until("the first probe", || probe_results(&ring).len() == 1);
        assert_eq!(ring.view().quota_reset_at, None);
        assert!(r.kick(chain.ring_id(), &this_app(&ring), close::QUOTA));
        let v = wait_view(&ring, "the quota notice", |v| v.quota_reset_at.is_some());
        assert_eq!(v.quota_reset_at, Some(next_utc_midnight(now())));
        ring.quit();
    }

    /// The Relay is ahead of the Desktop's chain and the Ring is over quota: the connect is
    /// refused, the link waits, and the notice shows.
    #[test]
    fn connect_time_quota_refusal_shows_the_notice() {
        let r = quota_relay(60);
        let t = tempfile::tempdir().unwrap();
        let hour = 60 * 60 * 1000;
        let c = probing(t.path(), &r, hour, hour);
        let (ring, _, phone, _) = with_phone_cfg(c.clone());
        let (keys, mut chain) = {
            let l = ring.lock();
            let s = l.state.as_ref().unwrap();
            (s.keys.clone(), s.chain.clone())
        };
        ring.quit();
        // Another Desktop of this Ring would have published this: the Relay gets ahead.
        let next = testing::enroll_other(chain.head(), &keys, now());
        let (other, _) = contract::connect(&r.target(), &chain, keys.clone());
        other.publish_roster(&next).unwrap();
        drop(other);
        chain.accept(std::slice::from_ref(&next)).unwrap();
        use_up_quota(&r, &chain, &phone);

        let (ring, _) = open(c);
        let v = wait_view(&ring, "waiting with the notice", |v| {
            v.connection == "waiting" && v.quota_reset_at.is_some()
        });
        assert_eq!(v.quota_reset_at, Some(next_utc_midnight(now())));
        ring.quit();
    }
}

#[cfg(test)]
#[path = "desktop_properties.rs"]
mod properties;

#[cfg(test)]
mod membership_tests {
    //! Whole-unit removal, its authority, and how the view groups units.
    use super::*;
    use ottiri_protocol::ring::membership::RosterChange;
    use ottiri_protocol::ring::testing;
    use std::collections::BTreeMap;

    const RELAY: &str = "ws://127.0.0.1:9";

    struct Observer;
    impl RingObserver for Observer {
        fn changed(&self, _: &RingView) {}
    }

    pub(super) struct Fixture {
        pub(super) ring: Arc<DesktopRing>,
        pub(super) keys: Arc<DeviceKeys>,
        me: SignKey,
        pub(super) my_daemon: Arc<DeviceKeys>,
        pub(super) desk2: Arc<DeviceKeys>,
        daemon2: Arc<DeviceKeys>,
        phone: Arc<DeviceKeys>,
    }

    fn stored(t: &tempfile::TempDir) -> RingState {
        Store::new(t.path().join("ring")).load().unwrap().0.unwrap()
    }

    /// This computer (its Desktop and Daemon), a second one ("laptop") and a phone, in a
    /// Ring whose Relay is unreachable (the Connector exists but never connects).
    fn fixture(t: &tempfile::TempDir) -> Fixture {
        fixture_with(t, None, Duration::from_millis(10))
    }

    pub(super) fn fixture_with(
        t: &tempfile::TempDir,
        hook: Option<AdoptionTestHook>,
        backoff: Duration,
    ) -> Fixture {
        let dir = t.path().join("ring");
        let store = Store::new(dir.clone());
        let keys = store.retained_keys().unwrap();
        let new = || Arc::new(DeviceKeys::generate().unwrap());
        let (my_daemon, desk2, daemon2, phone) = (new(), new(), new(), new());
        let own = [
            ("desk", Role::Desktop, &*keys),
            ("desk", Role::Daemon, &*my_daemon),
        ];
        let laptop = [
            ("laptop", Role::Desktop, &*desk2),
            ("laptop", Role::Daemon, &*daemon2),
        ];
        let v1 = testing::genesis(RELAY, 1000, &[&own]);
        let v2 = testing::enroll(&v1, &keys, 1001, &laptop);
        let v3 = testing::enroll(&v2, &keys, 1002, &[("phone", Role::Mobile, &phone)]);
        let state = RingState {
            keys: keys.clone(),
            chain: RosterChain::from_chain(vec![v1, v2, v3]).unwrap(),
            local_member: Some(my_daemon.sign_key()),
            host_members: BTreeMap::new(),
        };
        store.transact(|_, _| Ok((Some(state), ()))).unwrap();
        let mut c = DesktopRingConfig::new(dir, "desk".into());
        c.default_relay_url = RELAY.into();
        c.hosted_relay_url = RELAY.into();
        c.backoff_unit = backoff;
        c.adoption_test_hook = hook;
        let ring = DesktopRing::open(c, Arc::new(Observer));
        assert_eq!(ring.chain().unwrap().head().version(), 3);
        Fixture {
            ring,
            me: keys.sign_key(),
            keys,
            my_daemon,
            desk2,
            daemon2,
            phone,
        }
    }

    /// The enrollment `key` has in version 3.
    fn unit_of(x: &Fixture, key: &SignKey) -> String {
        let chain = x.ring.chain().unwrap();
        let v3 = chain.get(3).unwrap().roster();
        v3.membership.unit_for(key).unwrap().id.clone()
    }

    /// The candidate a removal publishes, and the state committed on the Relay's
    /// acknowledgment.
    fn removed(t: &tempfile::TempDir, x: &Fixture, key: &SignKey) -> (SignedRoster, RingState) {
        let s = stored(t);
        let (candidate, unit) = removal_candidate(&s.chain, &x.keys, key, now())
            .unwrap()
            .unwrap();
        let committed = commit_acknowledged(s.clone(), &s.chain, &candidate, &unit).unwrap();
        (candidate, committed)
    }

    fn assert_computer_removed(x: &Fixture, candidate: &SignedRoster, s: &RingState) {
        assert_eq!(candidate.version(), 4);
        let laptop = unit_of(x, &x.desk2.sign_key());
        let m = &candidate.roster().membership;
        assert!(
            matches!(m.change, RosterChange::Remove { ref enrollment_id } if *enrollment_id == laptop)
        );
        assert!(m.retired.contains(&laptop));
        assert!(candidate.member(&x.desk2.sign_key()).is_none());
        assert!(candidate.member(&x.daemon2.sign_key()).is_none());
        assert_eq!(candidate.roster().members.len(), 3);
        assert_eq!(s.chain.head(), candidate);
    }

    #[test]
    fn remove_member_removes_whole_computer() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        for key in [x.desk2.sign_key(), x.daemon2.sign_key()] {
            let (candidate, s) = removed(&t, &x, &key);
            assert_computer_removed(&x, &candidate, &s);
        }
        // A key the head does not list is a no-op.
        let stranger = DeviceKeys::generate().unwrap();
        assert!(
            removal_candidate(&stored(&t).chain, &x.keys, &stranger.sign_key(), now())
                .unwrap()
                .is_none()
        );
        x.ring.quit();
    }

    #[test]
    fn delayed_removal_evidence_for_an_old_identity_is_discarded() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        let store = Store::new(t.path().join("ring"));
        let before = store.load_profile().unwrap().0.unwrap();
        let fence = super::maintenance::RemovalFence::of(&before).unwrap();
        // Evidence that removes this identity's unit.
        let (_, mine) = removed(&t, &x, &x.me);
        let evidence = mine.chain.clone();
        assert!(fence.admits_for_test(&before, &evidence).is_ok());
        // Evidence that removes another unit is never accepted for this one.
        let (_, other) = removed(&t, &x, &x.phone.sign_key());
        assert!(fence.admits_for_test(&before, &other.chain).is_err());
        // Meanwhile this Desktop removed itself and became identity B: the delayed
        // evidence about A must not set B aside.
        store
            .set_aside(super::super::store::AsideReason::SelfRemoved, |_| Ok(()))
            .unwrap();
        let after = store.load_profile().unwrap().0.unwrap();
        assert_ne!(after.keys.sign_key(), before.keys.sign_key());
        assert!(fence.admits_for_test(&after, &evidence).is_err());
        x.ring.quit();
    }

    #[test]
    fn self_removal_candidate_built_and_commit_sets_aside_without_notice() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        // Either key of this computer's own unit builds the Remove of the whole unit.
        for key in [x.me, x.my_daemon.sign_key()] {
            let (candidate, s) = removed(&t, &x, &key);
            assert!(candidate.member(&x.me).is_none());
            assert!(candidate.member(&x.my_daemon.sign_key()).is_none());
            assert!(
                s.local_member.is_none(),
                "this computer's Daemon mapping goes"
            );
        }
        let (candidate, committed) = removed(&t, &x, &x.me);
        let before = Store::new(t.path().join("ring"))
            .load_profile()
            .unwrap()
            .0
            .unwrap();
        x.ring.set_aside_self_removed(&committed.chain);
        assert_eq!(committed.chain.head(), &candidate);
        let after = Store::new(t.path().join("ring"))
            .load_profile()
            .unwrap()
            .0
            .unwrap();
        assert!(after.membership.is_none() && after.companion.is_none());
        assert!(after.removed.is_none(), "a self-removal shows no notice");
        assert_ne!(
            after.keys.sign_key(),
            before.keys.sign_key(),
            "new identity"
        );
        assert!(x.ring.chain().is_none(), "the live Ring is dropped");
        assert_eq!(x.ring.membership_state().unwrap(), MembershipState::None);
        assert!(std::fs::read_dir(t.path().join("ring"))
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with("ring.json.removed-")));
        x.ring.quit();
    }

    #[test]
    fn remove_phone_unit() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        let (c, s) = removed(&t, &x, &x.phone.sign_key());
        assert_eq!(c.version(), 4);
        assert!(c.member(&x.phone.sign_key()).is_none());
        let m = &c.roster().membership;
        assert!(m.retired.contains(&unit_of(&x, &x.phone.sign_key())));
        assert_eq!(m.enrollments.len(), 2);
        assert_eq!(s.chain.head(), &c);
        x.ring.quit();
    }

    /// Without a connected Relay nothing is signed into the store, and asking again tries
    /// again (no silent no-op).
    #[test]
    fn remove_offline_is_refused_and_not_persisted() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        for _ in 0..2 {
            assert_eq!(
                x.ring.remove_member(&x.desk2.sign_key()).unwrap_err(),
                REMOVE_OFFLINE
            );
            assert_eq!(stored(&t).chain.head().version(), 3);
            assert_eq!(x.ring.chain().unwrap().head().version(), 3);
        }
        x.ring.quit();
    }

    /// A configured SSH Host does not block a removal; the committed state drops only its Ring mapping. (The Settings file is never touched; the workerd
    /// test checks that end to end.)
    #[test]
    fn remove_keeps_ssh_host_entry() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        let ring_id = x.ring.chain().unwrap().ring_id().clone();
        x.ring
            .record_host(&ring_id, "h_aaaaaaaa", "a", x.daemon2.sign_key(), &|| true)
            .unwrap();
        x.ring.set_configured_hosts(Arc::new(|_: &str| true));
        assert!(stored(&t).host_members.contains_key("h_aaaaaaaa"));
        let (candidate, s) = removed(&t, &x, &x.daemon2.sign_key());
        assert_computer_removed(&x, &candidate, &s);
        assert!(!s.host_members.contains_key("h_aaaaaaaa"));
        assert_eq!(s.local_member, Some(x.my_daemon.sign_key()));
        x.ring.quit();
    }

    #[test]
    fn view_groups_computer_unit() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture(&t);
        let v = x.ring.view();
        assert_eq!(
            v.members.len(),
            3,
            "two Computers and a phone: {:?}",
            v.members
        );
        let own = v.members.iter().find(|m| m.sign_key == x.me).unwrap();
        assert_eq!(own.kind, EnrollmentKind::Computer);
        assert_eq!(own.daemon_key, Some(x.my_daemon.sign_key()));
        assert!(own.this_app && own.this_computer);
        let other = v
            .members
            .iter()
            .find(|m| m.sign_key == x.desk2.sign_key())
            .unwrap();
        assert_eq!(other.name, "laptop");
        assert_eq!(other.role, Role::Desktop);
        assert_eq!(other.enrollment_id, unit_of(&x, &x.desk2.sign_key()));
        assert_eq!(other.daemon_key, Some(x.daemon2.sign_key()));
        assert!(!other.this_app && !other.this_computer);
        assert!(v.members.iter().all(|m| m.sign_key != x.daemon2.sign_key()));
        let phone = v
            .members
            .iter()
            .find(|m| m.sign_key == x.phone.sign_key())
            .unwrap();
        assert_eq!(phone.kind, EnrollmentKind::Mobile);
        assert_eq!(phone.daemon_key, None);
        let json = serde_json::to_value(other).unwrap();
        assert_eq!(json["kind"], "computer");
        assert_eq!(json["daemonKey"], x.daemon2.sign_key().to_string());
        assert_eq!(json["enrollmentId"], other.enrollment_id);
        x.ring.quit();
    }

    /// An agent's request is authenticated against the effective verified
    /// membership. Once the Connector holds the removal of this computer's own unit,
    /// its Daemon key no longer authenticates, though the cached view still lists it.
    #[test]
    fn verified_own_daemon_follows_the_effective_membership() {
        let t = tempfile::tempdir().unwrap();
        let x = fixture_with(&t, None, Duration::from_secs(60));
        let deadline = Instant::now() + Duration::from_secs(5);
        while x.ring.view().connection != "waiting" {
            assert!(Instant::now() < deadline, "{:?}", x.ring.view().connection);
            std::thread::sleep(Duration::from_millis(10));
        }
        let (ring, daemon) = x.ring.verified_own_daemon().unwrap();
        assert_eq!(daemon, x.my_daemon.sign_key());
        assert_eq!(&ring, x.ring.chain().unwrap().ring_id());
        let connector = x.ring.lock().connector.clone().unwrap();
        let chain = x.ring.chain().unwrap();
        let removed = testing::remove(chain.head(), &x.desk2, 1003, &x.me);
        connector.set_chain(chain.extended(&[removed]).unwrap().0);
        let v = x.ring.view();
        assert!(
            v.members
                .iter()
                .any(|m| m.this_app && m.daemon_key == Some(x.my_daemon.sign_key())),
            "the cached view still lists it"
        );
        assert_eq!(x.ring.verified_own_daemon(), Err("unauthenticated"));
        x.ring.quit();
    }
}
