//! Push notifications, the Daemon side (ADR-0010, ADR-0009). A Mobile registers over its
//! session (`push.register`: the Push Gateway's blob, its seal key, its triggers); when there is
//! something new to tell the user (a notice, ADR-0021) the Daemon decides, seals the payload to that Mobile's seal key and asks the Relay to forward
//! it to the Push Gateway.
//!
//! - **Decide.** The trigger is on, the registration is neither dormant nor paused, the Relay
//!   connection is up and lists `push`, and no Mobile of the Ring is in the foreground (its
//!   lease running, `MemberPresence::is_foreground`). The Relay checks foreground again.
//!   And nobody is **attending** the Terminal on a Desktop: a Desktop reports the
//!   Terminals a person is at (its window has focus, the Tab is visible, there was input in
//!   the window lately) with `term.attended`, as a lease per connection ([`Attendance`]) that
//!   the Desktop renews, ends at once when it no longer holds, and that runs out by itself
//!   here (at most [`ATTENDED_MAX_TTL_MS`]; a closed connection ends it at once), so a
//!   crashed or sleeping Desktop never silences the phone. Only that Terminal is held back;
//!   the others of this Host still push. An event dropped for attendance is gone: the end
//!   of the lease sends nothing, and the next status change pushes as usual.
//! - **Notices** (ADR-0021): each new one that nobody saw is an event of its own, and each push is
//!   made for its Mobile when it goes out: it leads with an open question, whatever happened last,
//!   and counts the rest. An app that does not read notices cannot show that count: its push is about
//!   the new one itself. An access request goes only to an app that said that it reads `asks-access`
//!   when it registered. While a person is at a Desktop a question waits for [`Config::push_hold`],
//!   and goes to the phone when nobody saw it by then. When the notice that a Mobile shows was seen
//!   elsewhere, an app that can do so without showing a text gets the next one in its place,
//!   silently, or is told to remove it.
//! - **Debounce** per (Host, Mobile), leading plus trailing over [`Config::push_window`]
//!   ([`Debounce`]): the first change in a quiet window goes out at once, later ones wait
//!   for the window's end and only the newest still-current one goes out.
//!   The window counts from a frame that was queued for the Relay: an attempt dropped before
//!   that (at the submission boundary, or because its `seq` could not be saved) leaves it
//!   as it was.
//! - **An attempt** is reserved on the worker (the slot is then owned by that attempt's id,
//!   and only its own completion frees it), then runs on a sender thread: it writes its `seq`
//!   to disk (a failed write drops it), seals, and at the **submission boundary** checks
//!   everything again in one ordered step, holding the registry lock and then this module's
//!   lock while it queues the frame without blocking: the Terminal still has that run and
//!   status, the registration has that generation and its trigger on, the trusted head is the
//!   one adopted at the reservation (its adoption epoch), no Mobile is in the foreground,
//!   no Desktop is attending the Terminal, and the Daemon is not stopping. Anything else drops it, never sent late. The answer is
//!   awaited outside every lock.
//! - **Sends never block** the pipeline: at most one per Mobile and [`MAX_OUTSTANDING`] in
//!   all; events meanwhile coalesce in the Mobile's pending slot. Answers are fenced by the
//!   registration generation: one for a replaced registration changes nothing.
//! - Nothing is queued while the Daemon is offline, and a timeout (unknown outcome) is never
//!   retried. Only `reconcile_pending` is retried, once, after [`Config::push_retry`].
//! - **Stopping** refuses new work, then joins the worker and the senders (bounded) and
//!   closes the store, so nothing is written once the Daemon's lock is released.
//!
//! The registrations live in `ring_dir/push.json` (0600, like the Ring's other files):
//! `{"v":1,"ringId":"…","mobiles":{"<signKey>":{"noiseKey","blob","sealKey","triggers",
//! "registeredAt","dormant","gen","seq"}},"known":{"<terminal>":["<notice>"]}}`: with what each app
//! reads and the notice that it shows, and the notices that were events already. An entry is kept only while the trusted head
//! lists that sign key with the same Noise key as a `mobile`; another Ring wipes the file.
//! Heads arrive with the Ring's adoption epoch; a stale one (a lower epoch) is ignored, and
//! a registration is checked against the head adopted here, never a snapshot of its own.
//!
//! Lock order: the registry lock and the Ring's locks come before this module's state lock;
//! under it only the Connector's and the Relay client's (queueing a frame) are taken.
//!
//! [`Config::push_hold`]: super::Config::push_hold
//! [`Config::push_window`]: super::Config::push_window
//! [`Config::push_retry`]: super::Config::push_retry

use super::registry::{now_ms, Daemon, Registry};
use super::ring::{read_private, write_private};
use super::terminal::Terminal;
use super::{ConnId, PushHooks, PushPoint};
use ottiri_core::agent_status::{hook_agent, HookAgent};
use ottiri_core::launch::LaunchSpec;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{
    AgentStatus, PushTriggers, ATTENDED_MAX_TERMINALS, ATTENDED_MAX_TTL_MS,
};
use ottiri_protocol::notice::{Notice, NoticeKind};
use ottiri_protocol::ring::push::{
    blob_well_formed, collapse_id, seal, PushAgent, PushPayload, PushStatus, MAX_SEEN,
};
use ottiri_protocol::ring::relay::wire::CAP_PUSH;
use ottiri_protocol::ring::relay::{Connector, ErrorCode, LinkState, PushRequest};
use ottiri_protocol::ring::{
    DeviceKeys, Member, NoiseKey, RingError, RingId, Role, RosterChain, SignKey,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Sends in flight at once, per Daemon.
pub(crate) const MAX_OUTSTANDING: usize = 4;
/// Events waiting for the worker; the oldest is dropped beyond.
const QUEUE_CAP: usize = 64;
/// Events one Mobile's pending slot keeps (one per Terminal, newest last).
const PENDING_CAP: usize = 16;
/// Gateway codes that make a registration dormant until the Mobile registers again.
const DORMANT: &[&str] = &[
    "device_gone",
    "blob_expired",
    "blob_invalid",
    "binding_moved",
    "subscription_inactive",
];
/// Gateway codes that pause every Mobile until the next UTC midnight.
const PAUSE: &[&str] = &["quota_exceeded", "attempts_exceeded"];
/// The one code retried (the gateway refunded that delivery).
const RETRY: &str = "reconcile_pending";
/// The refusal for anyone but a Mobile.
pub(crate) const MOBILE_ONLY: &str = "push.register is for a Mobile";

#[derive(Debug, Clone)]
pub(crate) struct PushConfig {
    pub window: Duration,
    pub timeout: Duration,
    pub retry: Duration,
    pub hold: Duration,
    pub hooks: PushHooks,
}

/// What an event says.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum What {
    /// The user is told this, of this kind.
    Notice(Uuid, NoticeKind),
    /// What a Mobile shows was seen elsewhere, or is over. About no Terminal.
    Seen,
}

impl What {
    fn same_kind(&self, o: &What) -> bool {
        match (self, o) {
            (What::Notice(one, _), What::Notice(other, _)) => one == other,
            _ => std::mem::discriminant(self) == std::mem::discriminant(o),
        }
    }

    /// Of several that wait, one that makes a sound goes out: the push counts the others.
    fn rank(&self) -> u8 {
        match self {
            What::Seen => 2,
            What::Notice(_, kind) if !kind.sounds() => 1,
            _ => 0,
        }
    }
}

/// Something about a Terminal a Mobile may be told.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentEvent {
    pub terminal: Uuid,
    pub run: u64,
    pub what: What,
    /// Unix ms of the change.
    pub at: u64,
}

impl AgentEvent {
    /// Whether `n` replaces `self` where events are kept: the same Terminal and kind.
    fn replaced_by(&self, n: &AgentEvent) -> bool {
        self.terminal == n.terminal && self.what.same_kind(&n.what)
    }
}

// ---- Debounce ---------------------------------------------------------------------------

/// Leading plus trailing debounce for one (Host, Mobile), pure: the caller passes the clock
/// and names each attempt. An event offered in a quiet window goes out at once; later ones
/// are kept (one per key, newest last) until the window since the last send ends, and then
/// handed back, newest first, for the caller to send the newest that is still current.
/// While an attempt owns the slot everything is kept, and only that attempt frees it.
#[derive(Debug)]
pub(crate) struct Debounce<E> {
    window: Duration,
    last: Option<Instant>,
    owner: Option<u64>,
    pending: Vec<E>,
}

impl<E> Debounce<E> {
    pub fn new(window: Duration) -> Self {
        Debounce {
            window,
            last: None,
            owner: None,
            pending: Vec::new(),
        }
    }

    /// An eligible event at `now`: `Some` to attempt it now as attempt `id` (which then owns
    /// the slot until [`Debounce::done`]), `None` when it was kept. `same` says which kept
    /// event it replaces.
    pub fn offer(
        &mut self,
        now: Instant,
        e: E,
        same: impl Fn(&E, &E) -> bool,
        id: u64,
    ) -> Option<E> {
        let quiet = self.last.is_none_or(|l| now >= l + self.window);
        if self.owner.is_none() && self.pending.is_empty() && quiet {
            self.owner = Some(id);
            return Some(e);
        }
        self.keep(e, same);
        None
    }

    fn keep(&mut self, e: E, same: impl Fn(&E, &E) -> bool) {
        self.pending.retain(|p| !same(p, &e));
        if self.pending.len() >= PENDING_CAP {
            self.pending.remove(0);
        }
        self.pending.push(e);
    }

    /// When the kept events are due; `None` while owned or with nothing kept.
    pub fn due(&self, now: Instant) -> Option<Instant> {
        if self.owner.is_some() || self.pending.is_empty() {
            return None;
        }
        Some(self.last.map_or(now, |l| l + self.window))
    }

    /// The kept events, newest first, once due; attempt `id` then owns the slot.
    pub fn take(&mut self, now: Instant, id: u64) -> Vec<E> {
        match self.due(now) {
            Some(at) if at <= now => {
                self.owner = Some(id);
                let mut v = std::mem::take(&mut self.pending);
                v.reverse();
                v
            }
            _ => Vec::new(),
        }
    }

    /// An attempt went out at `now`: the window starts again.
    pub fn sent(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// Attempt `id` is over (answered, or dropped before sending). `false`: it does not own
    /// the slot, which stays as it is.
    pub fn done(&mut self, id: u64) -> bool {
        if self.owner != Some(id) {
            return false;
        }
        self.owner = None;
        true
    }

    pub fn owned_by(&self, id: u64) -> bool {
        self.owner == Some(id)
    }

    pub fn is_owned(&self) -> bool {
        self.owner.is_some()
    }

    /// Forgets what is kept (a new registration).
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    /// Forgets the kept events `gone` names.
    pub fn forget(&mut self, gone: impl Fn(&E) -> bool) {
        self.pending.retain(|p| !gone(p));
    }
}

// ---- Attendance ---------------------------------------------------------------------------

/// The attendants one connection may name (a Ring link shared by a few Desktop processes).
const ATTENDANTS_PER_CONN: usize = 8;

/// One attendant's report: when it came, when it runs out, and what it names.
#[derive(Debug)]
struct Lease {
    renewed: Instant,
    until: Instant,
    set: HashSet<Uuid>,
}

/// Which Terminals a person is attending on a Desktop (`term.attended`), pure: the caller
/// passes the monotonic clock. One lease per connection and attendant, replaced as a whole
/// by each report; it ends by itself.
#[derive(Debug, Default)]
pub(crate) struct Attendance {
    leases: HashMap<(ConnId, Uuid), Lease>,
}

impl Attendance {
    /// `attendant` on `conn` attends exactly `terminals` for `ttl_ms` from `now` (cut to
    /// [`ATTENDED_MAX_TTL_MS`]); an empty set or no time ends its lease.
    pub fn set(
        &mut self,
        now: Instant,
        conn: ConnId,
        attendant: Uuid,
        terminals: &[Uuid],
        ttl_ms: u64,
    ) {
        self.leases.retain(|_, l| l.until > now);
        self.leases.remove(&(conn, attendant));
        let ttl = Duration::from_millis(ttl_ms.min(ATTENDED_MAX_TTL_MS));
        if terminals.is_empty() || ttl.is_zero() {
            return;
        }
        // A connection that keeps inventing attendants replaces its own oldest lease.
        while self.leases.keys().filter(|k| k.0 == conn).count() >= ATTENDANTS_PER_CONN {
            let oldest = self
                .leases
                .iter()
                .filter(|(k, _)| k.0 == conn)
                .min_by_key(|(_, l)| l.until)
                .map(|(k, _)| *k);
            match oldest {
                Some(k) => self.leases.remove(&k),
                None => break,
            };
        }
        let set = terminals
            .iter()
            .take(ATTENDED_MAX_TERMINALS)
            .copied()
            .collect();
        self.leases.insert(
            (conn, attendant),
            Lease {
                renewed: now,
                until: now + ttl,
                set,
            },
        );
    }

    /// `conn` closed: its leases end at once.
    pub fn drop_conn(&mut self, conn: ConnId) {
        self.leases.retain(|k, _| k.0 != conn);
    }

    /// The connections with a lease naming `terminal` running at `now`, the one renewed
    /// last first (each once): ranked by the report, not by when it runs out, which also
    /// depends on the `ttlMs` each Desktop asked for.
    pub fn attendants(&self, now: Instant, terminal: &Uuid) -> Vec<ConnId> {
        let mut v: Vec<(Instant, ConnId)> = self
            .leases
            .iter()
            .filter(|(_, l)| l.until > now && l.set.contains(terminal))
            .map(|(k, l)| (l.renewed, k.0))
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut out: Vec<ConnId> = Vec::with_capacity(v.len());
        for (_, c) in v {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    /// Whether a person is at any Terminal of this Host on a Desktop at `now`.
    pub fn anyone(&self, now: Instant) -> bool {
        self.leases.values().any(|l| l.until > now)
    }

    /// Whether a lease naming `terminal` is running at `now`.
    pub fn is_attended(&self, now: Instant, terminal: &Uuid) -> bool {
        self.leases
            .values()
            .any(|l| l.until > now && l.set.contains(terminal))
    }
}

// ---- The store ----------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Reg {
    noise_key: NoiseKey,
    blob: String,
    seal_key: NoiseKey,
    triggers: PushTriggers,
    registered_at: u64,
    /// Why the gateway stopped taking pushes for it; cleared by registering again.
    dormant: Option<String>,
    /// Bumped by every registration; fences answers of older attempts.
    gen: u64,
    /// The last `seq` sealed to this Mobile.
    seq: u64,
    /// Its app knows the agent Pi in a notification. An older one could not read it.
    #[serde(default)]
    pi: bool,
    /// Its app reads notices.
    #[serde(default)]
    notice: bool,
    /// Its app removes a notification without showing a text.
    #[serde(default)]
    removes: bool,
    /// The notice that its last push led with, while nobody saw that.
    #[serde(default)]
    shown: Option<Uuid>,
    /// Notices that it showed and that were seen since, the newest first.
    #[serde(default)]
    gone: Vec<Uuid>,
    /// Open notices that a push with a sound led with: none of them is news again.
    #[serde(default)]
    told: Vec<Uuid>,
}

impl Reg {
    fn wants(&self, what: &What) -> bool {
        match what {
            What::Seen => self.removes,
            What::Notice(_, NoticeKind::NoNews | NoticeKind::StillGoing) if !self.notice => false,
            _ => wants(&self.triggers, what),
        }
    }
}

/// What the app of a Mobile says that it reads.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Reads {
    pub asks_access: bool,
    pub pi: bool,
    pub notice: bool,
    pub seen: bool,
}

impl Reads {
    pub fn of(capabilities: &[String]) -> Reads {
        let has = |cap: &str| capabilities.iter().any(|c| c == cap);
        Reads {
            asks_access: has(cap::PUSH_ASKS_ACCESS),
            pi: has(cap::AGENT_PI),
            notice: has(cap::PUSH_NOTICE),
            seen: has(cap::PUSH_NOTICE) && has(cap::PUSH_SEEN),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct PushFile {
    v: u32,
    ring_id: Option<RingId>,
    mobiles: BTreeMap<SignKey, Reg>,
    /// The notices of each Terminal that were events already: none is one again after a restart.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    known: BTreeMap<Uuid, Vec<Uuid>>,
}

impl Default for PushFile {
    fn default() -> Self {
        PushFile {
            v: 1,
            ring_id: None,
            mobiles: BTreeMap::new(),
            known: BTreeMap::new(),
        }
    }
}

fn wants(t: &PushTriggers, w: &What) -> bool {
    match w {
        // Set only by an app that said it reads it (`push.asks-access`).
        What::Notice(_, NoticeKind::Access) => t.asks_access,
        What::Notice(_, NoticeKind::Question | NoticeKind::Needed) => t.needs_you,
        What::Notice(..) => t.finished,
        What::Seen => true,
    }
}

/// Whether `head` lists `key` as a Mobile with Noise key `noise`.
fn listed_mobile(chain: &RosterChain, key: &SignKey, noise: &NoiseKey) -> bool {
    chain
        .head()
        .member(key)
        .is_some_and(|m| m.role == Role::Mobile && &m.noise_key == noise)
}

fn next_utc_midnight(now_ms: u64) -> u64 {
    (now_ms / 86_400_000 + 1) * 86_400_000
}

// ---- The pipeline --------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Cand {
    ev: AgentEvent,
    /// The registration generation it was taken under.
    gen: u64,
}

struct Slot {
    deb: Debounce<Cand>,
    /// `reconcile_pending`: the one retry, due at that instant, run by the attempt that
    /// still owns the slot.
    retry: Option<(Instant, Cand, u64)>,
}

struct St {
    file: PushFile,
    /// The trusted chain adopted last, and its adoption epoch.
    chain: Option<RosterChain>,
    epoch: u64,
    slots: HashMap<SignKey, Slot>,
    /// The Terminals attended on a Desktop; never written to disk.
    attended: Attendance,
    queue: VecDeque<AgentEvent>,
    /// Questions that a person at a Desktop can still see there, and until when.
    held: Vec<(Instant, AgentEvent)>,
    outstanding: usize,
    /// Every Mobile is paused until then (unix ms): the gateway's daily caps.
    paused_until: Option<u64>,
    next_gen: u64,
    next_attempt: u64,
    /// Snapshots taken for the file, so an older one is never written over a newer one.
    snapshots: u64,
    /// The Relay connection a "no push" was last logged for.
    logged: Option<u64>,
    stop: bool,
}

impl St {
    fn paused(&self, now_ms: u64) -> bool {
        self.paused_until.is_some_and(|u| now_ms < u)
    }

    /// The notices that no push may name yet: a person at a Desktop can still see them there, or
    /// their own event is not decided yet.
    fn early(&self) -> HashSet<Uuid> {
        let held = self.held.iter().map(|(_, ev)| ev);
        let all = held.chain(&self.queue);
        all.filter_map(|ev| match ev.what {
            What::Notice(id, _) => Some(id),
            What::Seen => None,
        })
        .collect()
    }

    fn hold(&mut self, until: Instant, ev: AgentEvent) {
        if self.held.len() >= QUEUE_CAP {
            self.held.remove(0);
        }
        self.held.push((until, ev));
    }

    fn attempt_id(&mut self) -> u64 {
        self.next_attempt += 1;
        self.next_attempt
    }

    /// The registration of `key` if attempt `cand` may still go out under it: the same
    /// generation, its trigger on, not dormant or paused, and still listed in the adopted
    /// head of the Ring the file is for.
    fn valid(&self, key: &SignKey, cand: &Cand) -> Option<Reg> {
        let chain = self.chain.as_ref()?;
        if self.stop || self.paused(now_ms()) || self.file.ring_id.as_ref() != Some(chain.ring_id())
        {
            return None;
        }
        self.file
            .mobiles
            .get(key)
            .filter(|r| {
                r.gen == cand.gen
                    && r.dormant.is_none()
                    && r.wants(&cand.ev.what)
                    && listed_mobile(chain, key, &r.noise_key)
            })
            .cloned()
    }

    /// A person is at `terminal` on a Desktop: what is kept for it, and a retry waiting for
    /// it, is consumed. It would otherwise go out after the lease, about something seen.
    fn consume(&mut self, terminal: &Uuid) {
        for s in self.slots.values_mut() {
            s.deb.forget(|c| &c.ev.terminal == terminal);
            if s.retry
                .as_ref()
                .is_some_and(|r| &r.1.ev.terminal == terminal)
            {
                if let Some((_, _, owner)) = s.retry.take() {
                    s.deb.done(owner);
                }
            }
        }
    }

    /// Drops the slots of `key`s no longer registered, except one an attempt still owns.
    fn prune_slots(&mut self) {
        let St { file, slots, .. } = self;
        slots.retain(|k, s| {
            if file.mobiles.contains_key(k) {
                return true;
            }
            s.deb.clear();
            s.retry = None;
            s.deb.is_owned()
        });
    }
}

/// The written store: the newest snapshot on disk, and whether it is closed for good.
#[derive(Default)]
struct Written {
    n: u64,
    closed: bool,
}

struct Inner {
    path: PathBuf,
    cfg: PushConfig,
    st: Mutex<St>,
    cv: Condvar,
    written: Mutex<Written>,
    daemon: OnceLock<Weak<Daemon>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    senders: Mutex<Vec<JoinHandle<()>>>,
}

/// See the module docs.
pub(crate) struct Push {
    inner: Arc<Inner>,
}

/// What the Relay connection looks like for one decision.
struct Link {
    connector: Arc<Connector>,
    keys: Arc<DeviceKeys>,
    /// Connected, with `push` listed.
    usable: bool,
    foreground: bool,
    connection: Option<u64>,
}

/// What the payload says about the Terminal, read when the event was found current.
struct Snap {
    terminal: Uuid,
    status: PushStatus,
    notice: Option<Notice>,
    /// The notice that it leads with, also for an app that cannot read one.
    about: Option<Uuid>,
    others: u32,
    seen: Vec<Uuid>,
    silent: bool,
    agent: PushAgent,
    project: String,
    title: Option<String>,
    needs_you: u32,
}

impl Snap {
    /// What it says, apart from the numbers.
    fn lead(&self) -> (Uuid, PushStatus, Option<Uuid>) {
        let notice = self.notice.as_ref().map(|it| it.id);
        (self.terminal, self.status, notice)
    }
}

/// One reserved attempt, handed to its sender thread.
struct Reserved {
    key: SignKey,
    id: u64,
    cand: Cand,
    retry: bool,
    reg: Reg,
    seq: u64,
    epoch: u64,
    ring: RingId,
    snap: Snap,
    keys: Arc<DeviceKeys>,
}

enum Work {
    /// And whether a person at a Desktop had the time to see it there.
    Event(AgentEvent, bool),
    Fire {
        key: SignKey,
        cands: Vec<Cand>,
        id: u64,
        retry: bool,
    },
}

/// The agent of a Terminal that a Mobile lists: an agent (ADR-0004), never a shell.
fn agent_of(spec: &LaunchSpec) -> Option<PushAgent> {
    let agent = hook_agent(spec).filter(|_| spec.is_direct_agent())?;
    Some(match agent {
        HookAgent::Claude => PushAgent::Claude,
        HookAgent::Codex => PushAgent::Codex,
        HookAgent::Pi => PushAgent::Pi,
    })
}

/// How many agents need the user now, without those that it is too `early` to tell of.
fn needs_you(d: &Daemon, reg: &Registry, early: &HashSet<Uuid>) -> u32 {
    let asks = |t: &Terminal| {
        let mut told = d.notices.of(&t.id).notices;
        told.retain(|it| matches!(it.kind, NoticeKind::Question | NoticeKind::Needed));
        match told.is_empty() {
            true => t.agent_status() == Some(AgentStatus::NeedsYou),
            false => told.iter().any(|it| !early.contains(&it.id)),
        }
    };
    let all = reg.terminals.values();
    all.filter(|t| t.spec().is_direct_agent() && asks(t))
        .count()
        .min(u32::MAX as usize) as u32
}

fn lock(inner: &Inner) -> MutexGuard<'_, St> {
    inner.st.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits until `h` finished, at most until `deadline`; joins it if it did.
fn join_by(h: JoinHandle<()>, deadline: Instant) -> bool {
    while !h.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if h.is_finished() {
        let _ = h.join();
        true
    } else {
        false
    }
}

impl Push {
    /// Loads `ring_dir/push.json`. An unreadable file is moved aside and logged.
    pub fn new(ring_dir: PathBuf, cfg: PushConfig) -> Push {
        let path = ring_dir.join("push.json");
        let file = match read_private(&path, super::ring::PrivateRingFile::PushRegistrations) {
            Ok(None) => PushFile::default(),
            Ok(Some(bytes)) => match serde_json::from_slice::<PushFile>(&bytes) {
                Ok(f) if f.v == 1 => f,
                r => {
                    let why = r.err().map_or("unknown version".into(), |e| e.to_string());
                    let aside = path.with_extension(format!("json.bad-{}", now_ms()));
                    let _ = std::fs::rename(&path, &aside);
                    crate::log!(
                        "ERROR",
                        "{} is invalid ({why}); moved to {}",
                        path.display(),
                        aside.display()
                    );
                    PushFile::default()
                }
            },
            Err(e) => {
                crate::log!("ERROR", "cannot read {}: {e}", path.display());
                PushFile::default()
            }
        };
        let next_gen = file.mobiles.values().map(|r| r.gen).max().unwrap_or(0) + 1;
        Push {
            inner: Arc::new(Inner {
                path,
                cfg,
                st: Mutex::new(St {
                    file,
                    chain: None,
                    epoch: 0,
                    slots: HashMap::new(),
                    attended: Attendance::default(),
                    queue: VecDeque::new(),
                    held: Vec::new(),
                    outstanding: 0,
                    paused_until: None,
                    next_gen,
                    next_attempt: 0,
                    snapshots: 0,
                    logged: None,
                    stop: false,
                }),
                cv: Condvar::new(),
                written: Mutex::new(Written::default()),
                daemon: OnceLock::new(),
                worker: Mutex::new(None),
                senders: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Serves `d` from now on: starts the worker.
    pub fn bind(&self, d: Weak<Daemon>) {
        if self.inner.daemon.set(d).is_err() {
            return;
        }
        let inner = self.inner.clone();
        match std::thread::Builder::new()
            .name("push".into())
            .spawn(move || inner.run())
        {
            Ok(h) => *self.inner.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(h),
            Err(e) => crate::log!("ERROR", "push: cannot start the worker: {e}"),
        }
    }

    /// Refuses new work from now on: no event, registration or attempt is taken.
    pub fn stop(&self) {
        lock(&self.inner).stop = true;
        self.inner.cv.notify_all();
    }

    /// Stops, joins the worker and the senders (waiting at most until `deadline`), and
    /// closes the store: once this returns nothing more is written, whatever is still
    /// running.
    pub fn shutdown(&self, deadline: Instant) {
        self.stop();
        let worker = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let mut late = 0;
        if let Some(h) = worker {
            late += usize::from(!join_by(h, deadline));
        }
        let senders =
            std::mem::take(&mut *self.inner.senders.lock().unwrap_or_else(|e| e.into_inner()));
        for h in senders {
            late += usize::from(!join_by(h, deadline));
        }
        // Waits for a write in progress; none starts afterwards.
        self.inner
            .written
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        if late > 0 {
            crate::log!("WARN", "push: {late} push threads still running at exit");
        }
    }

    /// `now` is everything the user is told about `terminal` (run `run`) from now on: a notice was
    /// added, was seen, or is gone. Never blocks (callers hold the registry lock).
    pub fn notices(&self, terminal: Uuid, run: u64, now: &[Notice]) {
        let mut events = Vec::new();
        {
            let mut st = lock(&self.inner);
            if st.stop {
                return;
            }
            let before = st.file.known.remove(&terminal).unwrap_or_default();
            if !now.is_empty() {
                let ids = now.iter().map(|it| it.id).collect();
                st.file.known.insert(terminal, ids);
            }
            let news = now.iter().filter(|it| !it.seen && !before.contains(&it.id));
            events.extend(news.map(|it| (terminal, What::Notice(it.id, it.kind))));
            let open = |id: &Uuid| now.iter().any(|it| it.id == *id && !it.seen);
            let mut removes = false;
            for reg in st.file.mobiles.values_mut() {
                reg.told.retain(|id| !before.contains(id) || open(id));
                if let Some(id) = reg.shown.filter(|id| before.contains(id) && !open(id)) {
                    reg.shown = None;
                    reg.gone.insert(0, id);
                    reg.gone.truncate(MAX_SEEN);
                    removes |= reg.removes;
                }
            }
            if removes {
                events.push((Uuid::nil(), What::Seen));
            }
        }
        for (terminal, what) in events {
            self.queue(AgentEvent {
                terminal,
                run,
                what,
                at: now_ms(),
            });
        }
    }

    /// What the last run of this Host listed about `terminal`. What it had told nobody yet waits once
    /// more: nothing can be sent at the start, and whether a person is at a Desktop is not known.
    pub fn restored(&self, terminal: Uuid, run: u64, now: &[Notice]) {
        {
            let mut st = lock(&self.inner);
            let known = st.file.known.get(&terminal).cloned().unwrap_or_default();
            let news = now.iter().filter(|it| !it.seen && !known.contains(&it.id));
            let at = Instant::now() + self.inner.cfg.hold;
            for it in news {
                let what = What::Notice(it.id, it.kind);
                st.hold(
                    at,
                    AgentEvent {
                        terminal,
                        run,
                        what,
                        at: now_ms(),
                    },
                );
                // As for every event. The file has it only once it is not held any more.
                st.file.known.entry(terminal).or_default().push(it.id);
            }
        }
        self.inner.cv.notify_all();
    }

    /// A newer event replaces a queued one of the same Terminal and kind, and the oldest is dropped past the queue's cap.
    fn queue(&self, ev: AgentEvent) {
        let mut st = lock(&self.inner);
        if st.stop || st.file.mobiles.is_empty() {
            return;
        }
        st.queue.retain(|e| !e.replaced_by(&ev));
        if st.queue.len() >= QUEUE_CAP {
            st.queue.pop_front();
        }
        st.queue.push_back(ev);
        drop(st);
        self.inner.cv.notify_all();
    }

    /// `term.attended` from connection `conn`: the Terminals `attendant` attends there, for
    /// `ttl_ms`. Only a Desktop is an attendant; a Mobile has its foreground lease.
    pub fn attend(
        &self,
        conn: ConnId,
        role: super::Role,
        attendant: Uuid,
        terminals: &[Uuid],
        ttl_ms: u64,
    ) {
        if role != super::Role::Desktop {
            return;
        }
        let mut st = lock(&self.inner);
        if st.stop {
            return;
        }
        let now = Instant::now();
        st.attended.set(now, conn, attendant, terminals, ttl_ms);
        // The lease was accepted: the person saw what was waiting for these Terminals, so
        // it is consumed now, also when the lease ends before the next event.
        let seen: Vec<Uuid> = terminals
            .iter()
            .filter(|t| st.attended.is_attended(now, t))
            .copied()
            .collect();
        for t in &seen {
            st.consume(t);
        }
        drop(st);
        if !seen.is_empty() {
            self.inner.cv.notify_all();
        }
    }

    /// The Desktop connections attending `terminal` now, the one that reported last first
    /// (`term.open-url`).
    pub fn attending_conns(&self, terminal: &Uuid) -> Vec<ConnId> {
        lock(&self.inner)
            .attended
            .attendants(Instant::now(), terminal)
    }

    /// Connection `conn` closed: what it attended is attended no longer.
    pub fn drop_conn(&self, conn: ConnId) {
        lock(&self.inner).attended.drop_conn(conn);
    }

    /// The trusted chain the Ring adopted at `epoch`: entries the head no longer lists as
    /// that Mobile go, and another Ring wipes them all. A lower epoch than one seen (a
    /// callback that lost a race) changes nothing.
    pub fn on_head(&self, epoch: u64, chain: &RosterChain) {
        let changed = {
            let mut st = lock(&self.inner);
            if st.stop || epoch <= st.epoch {
                return;
            }
            st.epoch = epoch;
            st.chain = Some(chain.clone());
            let ring = chain.ring_id().clone();
            let mut changed = false;
            if st.file.ring_id.as_ref() != Some(&ring) {
                changed = st.file.ring_id.is_some() || !st.file.mobiles.is_empty();
                st.file.mobiles.clear();
                st.file.ring_id = Some(ring);
            }
            let before = st.file.mobiles.len();
            st.file
                .mobiles
                .retain(|k, r| listed_mobile(chain, k, &r.noise_key));
            changed |= st.file.mobiles.len() != before;
            st.prune_slots();
            changed
        };
        if changed {
            if let Err(e) = self.inner.save() {
                crate::log!("ERROR", "push: cannot save the registrations: {e}");
            }
        }
    }

    /// `push.register` from `peer` (the session's member; `None` for a local connection),
    /// checked against the head adopted here.
    pub fn register(
        &self,
        peer: Option<&Member>,
        blob: &str,
        seal_key: &str,
        mut triggers: PushTriggers,
        reads: Reads,
    ) -> Result<Value, String> {
        let peer = peer.filter(|m| m.role == Role::Mobile).ok_or(MOBILE_ONLY)?;
        // Only an app that said it reads `asks-access` is sent it.
        triggers.asks_access &= reads.asks_access;
        if !blob_well_formed(blob) {
            return Err("push.register: not a push blob".into());
        }
        let seal_key =
            NoiseKey::parse(seal_key).map_err(|e| format!("push.register: sealKey: {e}"))?;
        if seal_key == peer.noise_key {
            return Err("push.register: sealKey must not be the session key".into());
        }
        {
            let mut st = lock(&self.inner);
            if st.stop {
                return Err("ottirid is exiting".into());
            }
            let chain = st.chain.as_ref().ok_or("this Host is in no Ring")?;
            if st.file.ring_id.as_ref() != Some(chain.ring_id())
                || !listed_mobile(chain, &peer.sign_key, &peer.noise_key)
            {
                return Err("push.register: not a Mobile of this Ring".into());
            }
            let gen = st.next_gen;
            st.next_gen += 1;
            // What it shows stays there when it registers again.
            let (seq, shown, gone, told) = match st.file.mobiles.remove(&peer.sign_key) {
                Some(r) => (r.seq, r.shown, r.gone, r.told),
                None => Default::default(),
            };
            st.file.mobiles.insert(
                peer.sign_key,
                Reg {
                    noise_key: peer.noise_key,
                    blob: blob.to_string(),
                    seal_key,
                    triggers,
                    registered_at: now_ms(),
                    dormant: None,
                    gen,
                    seq,
                    pi: reads.pi,
                    notice: reads.notice,
                    removes: reads.seen,
                    shown,
                    gone,
                    told,
                },
            );
            st.paused_until = None;
            if let Some(s) = st.slots.get_mut(&peer.sign_key) {
                s.deb.clear();
            }
        }
        crate::log!(
            "INFO",
            "push: {} registered (needs you: {}, finished: {}, asks access: {})",
            peer.name,
            triggers.needs_you,
            triggers.finished,
            triggers.asks_access
        );
        self.inner
            .save()
            .map_err(|e| format!("cannot save the push registration: {e}"))?;
        Ok(Value::Null)
    }

    /// `push.unregister` from `peer`.
    pub fn unregister(&self, peer: Option<&Member>) -> Result<Value, String> {
        let peer = peer
            .filter(|m| m.role == Role::Mobile)
            .ok_or("push.unregister is for a Mobile")?;
        let removed = {
            let mut st = lock(&self.inner);
            let removed = st.file.mobiles.remove(&peer.sign_key).is_some();
            st.prune_slots();
            removed
        };
        if removed {
            self.inner
                .save()
                .map_err(|e| format!("cannot save the push registration: {e}"))?;
        }
        Ok(Value::Null)
    }
}

impl Inner {
    fn hook(&self, p: PushPoint) {
        if let Some(h) = &self.cfg.hooks.at {
            h(p);
        }
    }

    /// The clock `seq` is drawn from (unix ms).
    fn clock(&self) -> u64 {
        self.cfg.hooks.clock.map_or_else(now_ms, |f| f())
    }

    /// Writes the registrations; a snapshot older than one already written is skipped, and
    /// nothing is written once the store is closed.
    fn save(&self) -> Result<(), String> {
        self.hook(PushPoint::Save);
        if self
            .cfg
            .hooks
            .fail_saves
            .as_ref()
            .is_some_and(|f| f.load(Ordering::SeqCst))
        {
            return Err("refused by a test hook".into());
        }
        let (n, bytes) = {
            let mut st = lock(self);
            st.snapshots += 1;
            // What is held was told to nobody: after a restart it is an event again.
            let mut file = st.file.clone();
            for (_, ev) in &st.held {
                if let (What::Notice(id, _), Some(known)) =
                    (&ev.what, file.known.get_mut(&ev.terminal))
                {
                    known.retain(|it| it != id);
                }
            }
            let bytes = serde_json::to_vec(&file).map_err(|e| e.to_string())?;
            (st.snapshots, bytes)
        };
        let mut w = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if w.closed {
            return Err("ottirid is exiting".into());
        }
        if w.n > n {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            super::ring::Store::new(dir.to_path_buf())
                .ensure_dir()
                .map_err(|e| e.to_string())?;
        }
        write_private(&self.path, &bytes).map_err(|e| e.to_string())?;
        w.n = n;
        Ok(())
    }

    fn daemon(&self) -> Option<Arc<Daemon>> {
        self.daemon.get().and_then(Weak::upgrade)
    }

    fn run(self: Arc<Self>) {
        loop {
            let work = {
                let mut st = lock(&self);
                loop {
                    if st.stop {
                        return;
                    }
                    if let Some(ev) = st.queue.pop_front() {
                        break Work::Event(ev, false);
                    }
                    let now = Instant::now();
                    if let Some(i) = st.held.iter().position(|(at, _)| *at <= now) {
                        break Work::Event(st.held.remove(i).1, true);
                    }
                    let mut next = st.held.iter().map(|(at, _)| *at).min();
                    let mut fire = None;
                    if st.outstanding < MAX_OUTSTANDING {
                        for (k, s) in st.slots.iter() {
                            let due = s
                                .retry
                                .as_ref()
                                .map(|r| (r.0, true))
                                .or_else(|| s.deb.due(now).map(|at| (at, false)));
                            match due {
                                Some((at, retry)) if at <= now => {
                                    fire = Some((*k, retry));
                                    break;
                                }
                                Some((at, _)) => next = Some(next.map_or(at, |n| n.min(at))),
                                None => {}
                            }
                        }
                    }
                    if let Some((key, retry)) = fire {
                        let id = st.attempt_id();
                        let Some(s) = st.slots.get_mut(&key) else {
                            continue;
                        };
                        let (cands, id) = if retry {
                            match s.retry.take() {
                                Some((_, c, owner)) => (vec![c], owner),
                                None => (Vec::new(), id),
                            }
                        } else {
                            (s.deb.take(now, id), id)
                        };
                        break Work::Fire {
                            key,
                            cands,
                            id,
                            retry,
                        };
                    }
                    st = match next {
                        None => self.cv.wait(st).unwrap_or_else(|e| e.into_inner()),
                        Some(at) => {
                            self.cv
                                .wait_timeout(st, at.saturating_duration_since(now))
                                .unwrap_or_else(|e| e.into_inner())
                                .0
                        }
                    };
                }
            };
            match work {
                Work::Event(ev, waited) => self.offer(ev, waited),
                Work::Fire {
                    key,
                    cands,
                    id,
                    retry,
                } => self.reserve(key, cands, id, retry),
            }
        }
    }

    /// The Relay connection as a decision needs it; `None` outside a Ring.
    fn link(&self) -> Option<Link> {
        let d = self.daemon()?;
        let (connector, keys, _) = d.ring.push_link()?;
        let connected = matches!(connector.state(), LinkState::Connected { .. });
        let caps = connector.relay_caps();
        let members = connector.members();
        let now = now_ms();
        let foreground = members.as_ref().is_some_and(|ms| {
            ms.iter()
                .any(|m| m.member.role == Role::Mobile && m.presence.is_foreground(now))
        });
        let usable =
            connected && members.is_some() && caps.is_some_and(|c| c.iter().any(|c| c == CAP_PUSH));
        Some(Link {
            connection: connector.connection(),
            connector,
            keys,
            usable,
            foreground,
        })
    }

    /// Logs a Relay without push once per connection.
    fn log_no_push(&self, link: &Link, why: &str) {
        let first = {
            let mut st = lock(self);
            let first = st.logged != link.connection;
            st.logged = link.connection;
            first
        };
        if first {
            crate::log!("INFO", "push: not sent: {why}");
        }
    }

    /// Whether the decision holds now: `None` drops the event.
    fn decide(&self) -> Option<Link> {
        let link = self.link()?;
        if !link.usable {
            if link.connection.is_some() {
                self.log_no_push(&link, "the relay does not forward pushes");
            }
            return None;
        }
        if link.foreground {
            return None;
        }
        Some(link)
    }

    /// Whether a Desktop attends `terminal` now. Then nothing about it goes out, and what
    /// was kept for it is forgotten too (a kept event or a waiting retry for the same
    /// Terminal would otherwise go out after the lease, about something its person saw).
    fn attended(&self, terminal: &Uuid) -> bool {
        {
            let mut st = lock(self);
            if !st.attended.is_attended(Instant::now(), terminal) {
                return false;
            }
            st.consume(terminal);
        }
        crate::log!(
            "INFO",
            "push: not sent: the Terminal is attended on a Desktop"
        );
        self.cv.notify_all();
        true
    }

    /// A new event: offered to every Mobile whose trigger is on; the ones whose window is
    /// quiet attempt it at once.
    fn offer(self: &Arc<Self>, ev: AgentEvent, waited: bool) {
        let now = Instant::now();
        let mut held = false;
        // Also while nothing can be sent: until then no other push names it either.
        if matches!(ev.what, What::Notice(_, kind) if kind.needs_user()) && !waited {
            let mut st = lock(self);
            held = st.attended.anyone(now);
            if held {
                st.hold(now + self.cfg.hold, ev.clone());
            }
        }
        if matches!(ev.what, What::Notice(..)) {
            self.remember();
        }
        if held || self.decide().is_none() {
            return;
        }
        if self.attended(&ev.terminal) {
            return;
        }
        let window = self.cfg.window;
        let go: Vec<(SignKey, Cand, u64)> = {
            let mut st = lock(self);
            if st.stop || st.paused(now_ms()) {
                return;
            }
            let regs: Vec<(SignKey, u64)> = st
                .file
                .mobiles
                .iter()
                .filter(|(_, r)| r.dormant.is_none() && r.wants(&ev.what))
                .map(|(k, r)| (*k, r.gen))
                .collect();
            let mut go = Vec::new();
            for (k, gen) in regs {
                let id = st.attempt_id();
                let slot = st.slots.entry(k).or_insert_with(|| Slot {
                    deb: Debounce::new(window),
                    retry: None,
                });
                let c = Cand {
                    ev: ev.clone(),
                    gen,
                };
                if let Some(c) = slot.deb.offer(now, c, |a, b| a.ev.replaced_by(&b.ev), id) {
                    go.push((k, c, id));
                }
            }
            go
        };
        for (k, c, id) in go {
            self.reserve(k, vec![c], id, false);
        }
    }

    /// Keeps which notices were events, also those that go to nobody, without the Terminals that
    /// were closed.
    fn remember(&self) {
        if let Some(d) = self.daemon() {
            let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
            if !reg.frozen {
                let mut st = lock(self);
                st.file.known.retain(|t, _| reg.terminals.contains_key(t));
            }
        }
        if let Err(e) = self.save() {
            crate::log!("ERROR", "push: cannot save which notices were sent: {e}");
        }
    }

    /// What a push to `to` says now, if `ev` is still worth one. It names nothing that is `early`.
    fn notice_in(
        d: &Daemon,
        reg: &Registry,
        ev: &AgentEvent,
        to: &Reg,
        early: &HashSet<Uuid>,
    ) -> Option<Snap> {
        // Another push led with it already.
        if matches!(ev.what, What::Notice(id, _) if to.told.contains(&id)) {
            return None;
        }
        let asks = |it: &Notice| matches!(it.kind, NoticeKind::Question | NoticeKind::Needed);
        // What the user has not seen and this Mobile is told, with its Terminal.
        let mut open: Vec<(&Terminal, PushAgent, Notice)> = Vec::new();
        for t in reg.terminals.values() {
            let Some(agent) = agent_of(&t.spec()).filter(|a| *a != PushAgent::Pi || to.pi) else {
                continue;
            };
            let told = d.notices.of(&t.id).notices.into_iter();
            let told = told.filter(|it| !it.seen && !early.contains(&it.id));
            let told = told.filter(|it| to.wants(&What::Notice(it.id, it.kind)));
            open.extend(told.map(|it| (&**t, agent, it)));
        }
        // The newest question first, then the newest of the rest.
        open.sort_by_key(|(_, _, it)| std::cmp::Reverse((asks(it), it.at)));
        let (lead, silent) = match &ev.what {
            What::Notice(id, kind) => {
                let own = open.iter().position(|(t, _, it)| {
                    it.id == *id && t.id == ev.terminal && t.run == ev.run
                })?;
                // The question that is open, or what is new itself: only that for an app that could
                // not show that there is more.
                let first = to.notice && !asks(&open[own].2) && asks(&open[0].2);
                (if first { 0 } else { own }, first && !kind.sounds())
            }
            _ if to.shown.is_some() || to.gone.is_empty() => return None,
            _ => (0, true),
        };
        let others = open.len().saturating_sub(1) as u32;
        let seen = to.gone.clone();
        if open.is_empty() {
            return Some(Snap {
                terminal: Uuid::nil(),
                status: PushStatus::Seen,
                notice: None,
                about: None,
                others,
                seen,
                silent: false,
                agent: PushAgent::Claude,
                project: String::new(),
                title: None,
                needs_you: 0,
            });
        }
        let (t, agent, mut notice) = open.swap_remove(lead);
        let info = t.info();
        let shown = super::rights_mobile::Shown::of(reg);
        shown.notice(&mut notice);
        let status = PushStatus::from(notice.kind);
        let named = |key: &str| info.meta.get(key).and_then(Value::as_str);
        let name = named("customTitle").or_else(|| named("title"));
        let mut snap = Snap {
            terminal: t.id,
            status,
            about: Some(notice.id),
            notice: Some(notice),
            others,
            seen,
            silent,
            agent,
            project: info.spec.cwd.clone(),
            title: name.map(|t| shown.project(t).unwrap_or_else(|| t.to_string())),
            needs_you: needs_you(d, reg, early),
        };
        if !to.notice {
            // An older app knows these three only.
            if snap.status == PushStatus::Stopped {
                snap.status = PushStatus::Finished;
            }
            (snap.notice, snap.others, snap.seen, snap.silent) = (None, 0, Vec::new(), false);
        }
        Some(snap)
    }

    /// What a push to `to` says about `ev`, while the Host knows its Terminals.
    fn current_in(
        &self,
        d: &Daemon,
        reg: &Registry,
        ev: &AgentEvent,
        to: &SignKey,
    ) -> Option<Snap> {
        if reg.frozen {
            return None;
        }
        let (to, early) = {
            let st = lock(self);
            (st.file.mobiles.get(to).cloned()?, st.early())
        };
        Self::notice_in(d, reg, ev, &to, &early)
    }

    fn current(&self, ev: &AgentEvent, to: &SignKey) -> Option<Snap> {
        let d = self.daemon()?;
        let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
        self.current_in(&d, &reg, ev, to)
    }

    /// Attempt `id` is over without a send (or before one was queued).
    fn release(&self, key: &SignKey, id: u64) {
        if let Some(s) = lock(self).slots.get_mut(key) {
            s.deb.done(id);
        }
        self.cv.notify_all();
    }

    /// Reserves attempt `id` for `key` (which owns the slot): the newest of `cands` still
    /// current, if everything else holds. Its `seq` is taken here; the rest runs on a
    /// sender thread.
    fn reserve(self: &Arc<Self>, key: SignKey, cands: Vec<Cand>, id: u64, retry: bool) {
        let Some(link) = self.decide() else {
            return self.release(&key, id);
        };
        let mut cands = cands;
        cands.sort_by_key(|c| c.ev.what.rank());
        let Some((cand, snap)) = cands.into_iter().find_map(|c| {
            if self.attended(&c.ev.terminal) {
                return None;
            }
            self.current(&c.ev, &key).map(|snap| (c, snap))
        }) else {
            return self.release(&key, id);
        };
        let seq_floor = self.clock();
        let r = {
            let mut st = lock(self);
            let valid = st.valid(&key, &cand);
            let at_capacity = st.outstanding >= MAX_OUTSTANDING;
            let epoch = st.epoch;
            let ring = st.chain.as_ref().map(|c| c.ring_id().clone());
            let Some(slot) = st.slots.get_mut(&key) else {
                return;
            };
            if !slot.deb.owned_by(id) {
                return;
            }
            match (valid, ring) {
                (Some(reg), Some(ring)) if !at_capacity => {
                    // The window is stamped when the frame is queued (`send`), not here:
                    // an attempt dropped before that sent nothing.
                    st.outstanding += 1;
                    let seq = (reg.seq + 1).max(seq_floor);
                    if let Some(r) = st.file.mobiles.get_mut(&key) {
                        r.seq = seq;
                    }
                    Some(Reserved {
                        key,
                        id,
                        cand,
                        retry,
                        reg,
                        seq,
                        epoch,
                        ring,
                        snap,
                        keys: link.keys.clone(),
                    })
                }
                (Some(_), Some(_)) => {
                    // At capacity: back into the pending slot, out when a send finishes.
                    slot.deb.done(id);
                    slot.deb.keep(cand, |a, b| a.ev.replaced_by(&b.ev));
                    None
                }
                _ => {
                    slot.deb.done(id);
                    None
                }
            }
        };
        let Some(r) = r else {
            self.cv.notify_all();
            return;
        };
        let inner = self.clone();
        let spawned = std::thread::Builder::new()
            .name("push-send".into())
            .spawn(move || inner.send(r));
        let mut senders = self.senders.lock().unwrap_or_else(|e| e.into_inner());
        senders.retain(|h| !h.is_finished());
        match spawned {
            Ok(h) => senders.push(h),
            Err(e) => {
                drop(senders);
                crate::log!("WARN", "push: cannot start a sender: {e}");
                self.dropped(&key, id);
            }
        }
    }

    /// A reserved attempt that never reached the Relay.
    fn dropped(&self, key: &SignKey, id: u64) {
        {
            let mut st = lock(self);
            st.outstanding = st.outstanding.saturating_sub(1);
            if let Some(s) = st.slots.get_mut(key) {
                s.deb.done(id);
            }
        }
        self.cv.notify_all();
    }

    /// One reserved attempt, on its own thread: persist its `seq`, seal, check everything
    /// again and queue it in one ordered step, then wait for the answer outside every lock.
    fn send(self: Arc<Self>, r: Reserved) {
        // The seq is on disk before anything is sent, so it never repeats; if it cannot be
        // written, nothing is sent (and nothing retried).
        if let Err(e) = self.save() {
            crate::log!(
                "ERROR",
                "push: not sent: cannot save the push sequence: {e}"
            );
            return self.dropped(&r.key, r.id);
        }
        let host = r.keys.sign_key();
        let payload = PushPayload {
            host,
            terminal: r.snap.terminal,
            status: r.snap.status,
            agent: r.snap.agent,
            project: r.snap.project.clone(),
            title: r.snap.title.clone(),
            at: r.cand.ev.at,
            seq: r.seq,
            needs_you: r.snap.needs_you,
            notice: r.snap.notice.clone(),
            others: r.snap.others,
            seen: r.snap.seen.clone(),
            silent: r.snap.silent,
        };
        let sealed = match seal(&r.keys, &r.ring, &r.reg.seal_key, &payload) {
            Ok(s) => s,
            Err(e) => {
                crate::log!("ERROR", "push: cannot seal: {e}");
                return self.dropped(&r.key, r.id);
            }
        };
        let req = PushRequest {
            blob: r.reg.blob.clone(),
            sealed_payload: sealed,
            collapse_id: collapse_id(&host),
        };
        self.hook(PushPoint::Submit);
        // The submission boundary.
        let Some(link) = self.decide() else {
            return self.dropped(&r.key, r.id);
        };
        let Some(d) = self.daemon() else {
            return self.dropped(&r.key, r.id);
        };
        let ticket = {
            let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
            let now = self.current_in(&d, &reg, &r.cand.ev, &r.key);
            if now.as_ref().map(Snap::lead) != Some(r.snap.lead()) {
                drop(reg);
                // What it leads with is over, and it is still worth a push: another one.
                if now.is_some() {
                    lock(&self).queue.push_back(r.cand.ev);
                }
                return self.dropped(&r.key, r.id);
            }
            let mut st = lock(&self);
            let owned = st.slots.get(&r.key).is_some_and(|s| s.deb.owned_by(r.id));
            if !owned
                || st.epoch != r.epoch
                || st.chain.as_ref().map(|c| c.ring_id()) != Some(&r.ring)
                || st.valid(&r.key, &r.cand).is_none()
            {
                drop(st);
                drop(reg);
                return self.dropped(&r.key, r.id);
            }
            if st.attended.is_attended(Instant::now(), &r.cand.ev.terminal) {
                drop(st);
                drop(reg);
                crate::log!(
                    "INFO",
                    "push: not sent: the Terminal is attended on a Desktop"
                );
                return self.dropped(&r.key, r.id);
            }
            let ticket = link.connector.push_start(&req);
            // Only a frame that was queued starts the window; a retry keeps the window of
            // the send it repeats.
            if ticket.is_ok() {
                if let Some(reg) = st.file.mobiles.get_mut(&r.key) {
                    reg.shown = r.snap.lead().2;
                    let about = r.snap.about;
                    reg.told
                        .extend(about.filter(|id| !r.snap.silent && !reg.told.contains(id)));
                }
            }
            if ticket.is_ok() && !r.retry {
                if let Some(s) = st.slots.get_mut(&r.key) {
                    s.deb.sent(Instant::now());
                }
            }
            ticket
        };
        let result = ticket.and_then(|t| t.wait(self.cfg.timeout));
        self.complete(r.key, r.id, r.cand, &r.snap, r.retry, result);
    }

    /// The answer to attempt `id`, applied only to the registration generation it was sent
    /// under; only this attempt frees the slot it owns. `snap`: what it said.
    fn complete(
        &self,
        key: SignKey,
        id: u64,
        cand: Cand,
        snap: &Snap,
        retry: bool,
        r: Result<(), RingError>,
    ) {
        let mut log: Option<(&'static str, String)> = None;
        // What it shows now.
        let mut save = matches!(cand.ev.what, What::Notice(..) | What::Seen);
        {
            let mut st = lock(self);
            st.outstanding = st.outstanding.saturating_sub(1);
            let current = st.file.mobiles.get(&key).is_some_and(|r| r.gen == cand.gen);
            let mut retrying = false;
            if let Some(reg) = st.file.mobiles.get_mut(&key) {
                match &r {
                    // Until then every push says again what is gone.
                    Ok(()) => reg.gone.retain(|id| !snap.seen.contains(id)),
                    // Nobody knows.
                    Err(RingError::Timeout) => {}
                    // It did not get there.
                    Err(_) => reg.told.retain(|it| Some(*it) != snap.about),
                }
            }
            match &r {
                Ok(()) => {}
                Err(RingError::Relay {
                    code: ErrorCode::PushFailed,
                    detail,
                }) => {
                    let d = detail.as_deref().unwrap_or("");
                    if DORMANT.contains(&d) {
                        if current {
                            if let Some(reg) = st.file.mobiles.get_mut(&key) {
                                reg.dormant = Some(d.to_string());
                                save = true;
                            }
                            log = Some(("INFO", format!("push: registration dormant ({d})")));
                        }
                    } else if PAUSE.contains(&d) {
                        if current {
                            st.paused_until = Some(next_utc_midnight(now_ms()));
                            log = Some(("WARN", format!("push: paused until midnight UTC ({d})")));
                        }
                    } else if d == RETRY {
                        let stop = st.stop;
                        if current && !retry && !stop {
                            if let Some(s) = st.slots.get_mut(&key).filter(|s| s.deb.owned_by(id)) {
                                s.retry = Some((Instant::now() + self.cfg.retry, cand.clone(), id));
                                retrying = true;
                            }
                        }
                    } else if d == "foreground" {
                    } else if d == "bad_request" || d == "payload_too_large" {
                        log = Some(("ERROR", format!("push: the gateway refused it ({d})")));
                    } else if d == "unavailable" {
                        if st.logged.is_none() {
                            log = Some(("INFO", "push: the relay has no push gateway".into()));
                        }
                    } else {
                        log = Some(("WARN", format!("push: not delivered ({d})")));
                    }
                }
                Err(RingError::Timeout) => {
                    log = Some(("WARN", "push: no answer in time; not retried".into()));
                }
                Err(e) => log = Some(("WARN", format!("push: not sent: {e}"))),
            }
            if !retrying {
                if let Some(s) = st.slots.get_mut(&key) {
                    s.deb.done(id);
                }
            }
        }
        self.cv.notify_all();
        if let Some((level, m)) = log {
            match level {
                "ERROR" => crate::log!("ERROR", "{m}"),
                "WARN" => crate::log!("WARN", "{m}"),
                _ => crate::log!("INFO", "{m}"),
            }
        }
        if save {
            if let Err(e) = self.save() {
                crate::log!("ERROR", "push: cannot save the registrations: {e}");
            }
        }
    }
}

#[cfg(test)]
#[path = "push_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::role::tests::daemon;
    use crate::server::terminal;
    use ottiri_core::terminal::state::PersistedTerminal;
    use serde_json::Map;

    const W: Duration = Duration::from_secs(10);

    fn same(a: &(u8, u8), b: &(u8, u8)) -> bool {
        a.0 == b.0
    }

    #[test]
    fn debounce_leading_then_trailing() {
        let t0 = Instant::now();
        let mut d = Debounce::new(W);
        assert_eq!(d.offer(t0, (1, 1), same, 1), Some((1, 1)));
        d.sent(t0);
        // Owned: kept.
        assert_eq!(d.offer(t0, (2, 1), same, 2), None);
        assert_eq!(d.due(t0), None);
        assert!(d.done(1));
        // Inside the window: kept, due at its end; the newest per key wins.
        assert_eq!(d.offer(t0 + W / 2, (1, 2), same, 3), None);
        assert_eq!(d.offer(t0 + W / 2, (2, 2), same, 4), None);
        assert_eq!(d.due(t0), Some(t0 + W));
        assert!(d.take(t0 + W / 2, 5).is_empty());
        assert_eq!(d.take(t0 + W, 6), vec![(2, 2), (1, 2)]);
        // Owned again until its own attempt is done.
        assert_eq!(d.offer(t0 + W, (3, 1), same, 7), None);
        d.sent(t0 + W);
        assert!(d.done(6));
        assert_eq!(d.due(t0 + W), Some(t0 + 2 * W));
    }

    #[test]
    fn debounce_only_the_owner_frees_the_slot() {
        let t0 = Instant::now();
        let mut d = Debounce::new(W);
        assert!(d.offer(t0, (1, 1), same, 1).is_some());
        // Another attempt's completion changes nothing.
        assert!(!d.done(9));
        assert!(d.owned_by(1));
        assert_eq!(d.offer(t0 + W, (1, 2), same, 2), None);
        assert!(d.done(1));
        assert_eq!(d.take(t0 + W, 3), vec![(1, 2)]);
        assert!(!d.done(1));
        assert!(d.done(3));
    }

    #[test]
    fn debounce_dropped_attempt_keeps_the_window() {
        let t0 = Instant::now();
        let mut d = Debounce::new(W);
        assert!(d.offer(t0, (1, 1), same, 1).is_some());
        d.sent(t0);
        d.done(1);
        assert_eq!(d.offer(t0 + W / 2, (1, 2), same, 2), None);
        // The trailing one is no longer current: nothing sent, and the window still
        // counts from the leading send.
        assert_eq!(d.take(t0 + W, 3), vec![(1, 2)]);
        d.done(3);
        assert_eq!(d.due(t0 + W), None);
        assert!(d.offer(t0 + W, (1, 3), same, 4).is_some());
    }

    #[test]
    fn debounce_caps_what_it_keeps() {
        let t0 = Instant::now();
        let mut d = Debounce::new(W);
        assert!(d.offer(t0, (0, 0), same, 1).is_some());
        d.sent(t0);
        d.done(1);
        for k in 1..=40u8 {
            d.offer(t0, (k, 0), same, 100 + k as u64);
        }
        let kept = d.take(t0 + W, 2);
        assert_eq!(kept.len(), PENDING_CAP);
        assert_eq!(kept[0], (40, 0));
    }

    #[test]
    fn attendance_lease_runs_out_by_itself() {
        let t0 = Instant::now();
        let (a, b, who) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut at = Attendance::default();
        assert!(!at.is_attended(t0, &a));
        at.set(t0, 1, who, &[a], 90_000);
        assert!(at.is_attended(t0, &a));
        // Only that Terminal.
        assert!(!at.is_attended(t0, &b));
        assert!(at.is_attended(t0 + Duration::from_millis(89_999), &a));
        assert!(!at.is_attended(t0 + Duration::from_millis(90_000), &a));
        // A renewal counts from its own arrival; the report is the whole set.
        at.set(t0 + Duration::from_secs(30), 1, who, &[b], 90_000);
        assert!(!at.is_attended(t0 + Duration::from_secs(31), &a));
        assert!(at.is_attended(t0 + Duration::from_secs(119), &b));
        assert!(!at.is_attended(t0 + Duration::from_secs(120), &b));
        // An empty set, or no time, ends it at once.
        at.set(t0, 1, who, &[a], 90_000);
        at.set(t0, 1, who, &[], 90_000);
        assert!(!at.is_attended(t0, &a));
        at.set(t0, 1, who, &[a], 90_000);
        at.set(t0, 1, who, &[a], 0);
        assert!(!at.is_attended(t0, &a));
        assert!(at.leases.is_empty());
    }

    #[test]
    fn attendance_ttl_is_cut_to_the_maximum() {
        let t0 = Instant::now();
        let a = Uuid::new_v4();
        let mut at = Attendance::default();
        at.set(t0, 1, Uuid::nil(), &[a], u64::MAX);
        let max = Duration::from_millis(ATTENDED_MAX_TTL_MS);
        assert_eq!(max, Duration::from_secs(120));
        assert!(at.is_attended(t0 + max - Duration::from_millis(1), &a));
        assert!(!at.is_attended(t0 + max, &a));
    }

    #[test]
    fn attendance_ends_with_its_connection_and_is_per_attendant() {
        let t0 = Instant::now();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let (w1, w2) = (Uuid::new_v4(), Uuid::new_v4());
        let mut at = Attendance::default();
        // Two Desktop processes behind one connection, and another connection.
        at.set(t0, 1, w1, &[a], 90_000);
        at.set(t0, 1, w2, &[b], 90_000);
        at.set(t0, 2, w1, &[b], 90_000);
        // One attendant's report leaves the other's alone.
        at.set(t0, 1, w1, &[], 0);
        assert!(!at.is_attended(t0, &a));
        assert!(at.is_attended(t0, &b));
        at.drop_conn(1);
        assert!(at.is_attended(t0, &b));
        at.drop_conn(2);
        assert!(!at.is_attended(t0, &b));
        // Expired leases are swept by the next report, and a connection cannot pile up
        // attendants.
        at.set(t0, 3, w1, &[a], 1);
        for _ in 0..40 {
            at.set(t0 + Duration::from_secs(1), 4, Uuid::new_v4(), &[b], 90_000);
        }
        assert_eq!(at.leases.len(), ATTENDANTS_PER_CONN);
        // And a set is cut to the cap.
        let many: Vec<Uuid> = (0..200).map(|_| Uuid::new_v4()).collect();
        at.set(t0, 5, w1, &many, 90_000);
        assert_eq!(at.leases[&(5, w1)].set.len(), ATTENDED_MAX_TERMINALS);
    }

    #[test]
    fn attendants_are_listed_newest_lease_first() {
        let t0 = Instant::now();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let (w1, w2) = (Uuid::new_v4(), Uuid::new_v4());
        let mut at = Attendance::default();
        assert!(at.attendants(t0, &a).is_empty());
        at.set(t0, 1, w1, &[a], 90_000);
        at.set(t0 + Duration::from_secs(5), 2, w1, &[a, b], 90_000);
        // Two attendants behind connection 3: it is listed once.
        at.set(t0 + Duration::from_secs(1), 3, w1, &[a], 90_000);
        at.set(t0 + Duration::from_secs(2), 3, w2, &[a], 90_000);
        assert_eq!(
            at.attendants(t0 + Duration::from_secs(6), &a),
            vec![2, 3, 1]
        );
        assert_eq!(at.attendants(t0 + Duration::from_secs(6), &b), vec![2]);
        // A renewal moves a connection to the front; an expired lease is gone.
        at.set(t0 + Duration::from_secs(10), 1, w1, &[a], 90_000);
        assert_eq!(
            at.attendants(t0 + Duration::from_secs(10), &a),
            vec![1, 2, 3]
        );
        assert_eq!(at.attendants(t0 + Duration::from_secs(93), &a), vec![1, 2]);
        at.drop_conn(1);
        at.set(t0 + Duration::from_secs(10), 2, w1, &[], 0);
        assert!(at.attendants(t0 + Duration::from_secs(10), &b).is_empty());
    }

    #[test]
    fn attendants_rank_by_the_last_report_not_by_its_ttl() {
        let t0 = Instant::now();
        let (a, w) = (Uuid::new_v4(), Uuid::new_v4());
        let mut at = Attendance::default();
        // A reports a long lease, B a shorter one just after: B reported last and wins,
        // although A's lease runs out later.
        at.set(t0, 1, w, &[a], 90_000);
        at.set(t0 + Duration::from_millis(100), 2, w, &[a], 60_000);
        assert_eq!(at.attendants(t0 + Duration::from_secs(1), &a), vec![2, 1]);
        // B's shorter lease runs out first: A is left.
        assert_eq!(
            at.attendants(t0 + Duration::from_millis(60_100), &a),
            vec![1]
        );
    }

    #[test]
    fn a_mobile_is_never_an_attendant() {
        let t = tempfile::tempdir().unwrap();
        let p = Push::new(t.path().join("ring"), cfg());
        let a = Uuid::new_v4();
        p.attend(7, crate::server::Role::Mobile, Uuid::nil(), &[a], 90_000);
        assert!(!lock(&p.inner).attended.is_attended(Instant::now(), &a));
        p.attend(7, crate::server::Role::Desktop, Uuid::nil(), &[a], 90_000);
        assert!(lock(&p.inner).attended.is_attended(Instant::now(), &a));
        p.drop_conn(7);
        assert!(!lock(&p.inner).attended.is_attended(Instant::now(), &a));
    }

    #[test]
    fn debounce_forgets_what_it_is_told_to() {
        let t0 = Instant::now();
        let mut d = Debounce::new(W);
        assert!(d.offer(t0, (1, 1), same, 1).is_some());
        d.sent(t0);
        d.done(1);
        d.offer(t0, (1, 2), same, 2);
        d.offer(t0, (2, 2), same, 3);
        d.forget(|e| e.0 == 1);
        assert_eq!(d.take(t0 + W, 4), vec![(2, 2)]);
    }

    fn mobile(n: u8) -> (SignKey, NoiseKey) {
        let k = DeviceKeys::from_seeds(&[n; 32], &[n + 1; 32]);
        (k.sign_key(), k.noise_key())
    }

    /// `mobiles`: the seeds of each phone's keys.
    fn chain(mobiles: &[(u8, u8)], creator: u8) -> RosterChain {
        use ottiri_protocol::ring::testing;
        let seeds = |s: u8, n: u8| DeviceKeys::from_seeds(&[s; 32], &[n; 32]);
        let desk = seeds(creator, creator + 1);
        let mut v = vec![testing::computer(
            "wss://r.example",
            1,
            &desk,
            &seeds(creator + 100, creator + 101),
        )];
        for (i, (s, n)) in mobiles.iter().enumerate() {
            let head = v.last().unwrap();
            let name = format!("m{i}");
            let next = testing::enroll(head, &desk, 2, &[(&name, Role::Mobile, &seeds(*s, *n))]);
            v.push(next);
        }
        RosterChain::from_chain(v).unwrap()
    }

    fn reg(noise: NoiseKey, gen: u64) -> Reg {
        Reg {
            noise_key: noise,
            blob: "opb1.k.AAAA".into(),
            seal_key: mobile(200).1,
            triggers: PushTriggers {
                needs_you: true,
                finished: true,
                asks_access: false,
            },
            registered_at: 1,
            dormant: None,
            gen,
            seq: 5,
            pi: false,
            notice: false,
            removes: false,
            shown: None,
            gone: Vec::new(),
            told: Vec::new(),
        }
    }

    fn cfg() -> PushConfig {
        PushConfig {
            window: W,
            timeout: W,
            retry: W,
            hold: W,
            hooks: PushHooks::default(),
        }
    }

    #[test]
    fn store_round_trips_and_prunes() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (mobile(10), mobile(20));
        let c = chain(&[(10, 11), (20, 21)], 1);
        let p = Push::new(t.path().join("ring"), cfg());
        p.on_head(1, &c);
        {
            let mut st = lock(&p.inner);
            st.file.mobiles.insert(a.0, reg(a.1, 1));
            st.file.mobiles.insert(b.0, reg(b.1, 2));
        }
        p.inner.save().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(t.path().join("ring").join("push.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let again = Push::new(t.path().join("ring"), cfg());
        assert_eq!(lock(&again.inner).file, lock(&p.inner).file);
        assert_eq!(lock(&again.inner).next_gen, 3);
        // `b` leaves the Roster; `a`'s Noise key changes: both entries go.
        let a2 = (a.0, mobile(30).1);
        let c3 = chain(&[(10, 31)], 1);
        again.on_head(5, &c3);
        assert!(lock(&again.inner).file.mobiles.is_empty());
        // A head adopted earlier than one seen (a callback that lost a race) changes nothing.
        lock(&again.inner).file.mobiles.insert(a2.0, reg(a2.1, 3));
        again.on_head(4, &c);
        assert_eq!(lock(&again.inner).file.mobiles.len(), 1);
        assert_eq!(lock(&again.inner).chain.as_ref(), Some(&c3));
    }

    /// The Host lists its notices again when it starts.
    #[test]
    fn a_notice_is_an_event_once_also_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (phone, t) = (mobile(10), Uuid::new_v4());
        let notice = |seen| Notice {
            seen,
            ..serde_json::from_value(serde_json::json!({
                "id": Uuid::from_u128(1), "kind": "needed", "at": 1
            }))
            .unwrap()
        };
        let waiting = |p: &Push| lock(&p.inner).queue.len();
        let p = Push::new(dir.path().join("ring"), cfg());
        p.on_head(1, &chain(&[(10, 11)], 1));
        lock(&p.inner).file.mobiles.insert(phone.0, reg(phone.1, 1));
        p.notices(t, 1, &[notice(false)]);
        p.notices(t, 1, &[notice(false)]);
        assert_eq!(waiting(&p), 1);
        p.inner.save().unwrap();
        let again = Push::new(dir.path().join("ring"), cfg());
        again.notices(t, 2, &[notice(false)]);
        again.notices(t, 2, &[notice(true)]);
        assert_eq!(waiting(&again), 0);
        // One that still waited for a person at a Desktop was told to nobody.
        let held = lock(&p.inner).queue.pop_front().unwrap();
        lock(&p.inner).held.push((Instant::now() + W, held));
        p.inner.save().unwrap();
        // It waits once more, also when the next run ends before that is over.
        for run in 2..4 {
            let again = Push::new(dir.path().join("ring"), cfg());
            again.restored(t, run, &[notice(false)]);
            again.notices(t, run, &[notice(false)]);
            assert_eq!(waiting(&again), 0);
            assert_eq!(lock(&again.inner).held.len(), 1);
            again.inner.save().unwrap();
        }
    }

    #[test]
    fn another_ring_wipes_the_store() {
        let t = tempfile::tempdir().unwrap();
        let a = mobile(10);
        let c = chain(&[(10, 11)], 1);
        let p = Push::new(t.path().join("ring"), cfg());
        p.on_head(1, &c);
        lock(&p.inner).file.mobiles.insert(a.0, reg(a.1, 1));
        p.inner.save().unwrap();
        // The same Mobile in another Ring.
        let other = chain(&[(10, 11)], 50);
        p.on_head(2, &other);
        // A late callback of the old Ring never switches back.
        p.on_head(1, &c);
        assert_eq!(lock(&p.inner).file.ring_id.as_ref(), Some(other.ring_id()));
        let again = Push::new(t.path().join("ring"), cfg());
        let st = lock(&again.inner);
        assert!(st.file.mobiles.is_empty());
        assert_eq!(st.file.ring_id.as_ref(), Some(other.ring_id()));
    }

    #[test]
    fn registration_is_checked_against_the_adopted_head() {
        let t = tempfile::tempdir().unwrap();
        let mk = DeviceKeys::from_seeds(&[10; 32], &[11; 32]);
        let m = Member::new("m", Role::Mobile, mk.sign_key(), mk.noise_key(), 2);
        let c = chain(&[(10, 11)], 1);
        let p = Push::new(t.path().join("ring"), cfg());
        let sk = mobile(200).1.to_b64();
        let tr = PushTriggers {
            needs_you: true,
            finished: true,
            asks_access: false,
        };
        // No head adopted yet: refused, nothing stored.
        assert!(p
            .register(Some(&m), "opb1.k.AAAA", &sk, tr, Reads::default())
            .is_err());
        assert!(lock(&p.inner).file.ring_id.is_none());
        p.on_head(3, &c);
        assert!(p
            .register(Some(&m), "opb1.k.AAAA", &sk, tr, Reads::default())
            .is_ok());
        // Another Ring adopted, then the old Ring's late callback: the store follows the
        // newer adoption and a registration for the old Ring is refused.
        let other = chain(&[], 50);
        p.on_head(4, &other);
        p.on_head(3, &c);
        assert!(p
            .register(Some(&m), "opb1.k.AAAA", &sk, tr, Reads::default())
            .is_err());
        assert!(lock(&p.inner).file.mobiles.is_empty());
        assert_eq!(lock(&p.inner).file.ring_id.as_ref(), Some(other.ring_id()));
    }

    #[test]
    fn unreadable_store_is_moved_aside() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ring");
        super::super::ring::Store::new(dir.clone())
            .ensure_dir()
            .unwrap();
        write_private(&dir.join("push.json"), b"{nope").unwrap();
        let p = Push::new(t.path().join("ring"), cfg());
        assert!(lock(&p.inner).file.mobiles.is_empty());
        let names: Vec<String> = std::fs::read_dir(t.path().join("ring"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.starts_with("push.json.bad-")),
            "{names:?}"
        );
    }

    #[test]
    fn outcome_classes() {
        for d in DORMANT {
            assert!(!PAUSE.contains(d) && *d != RETRY);
        }
        assert_eq!(next_utc_midnight(86_400_000 + 5), 2 * 86_400_000);
        assert_eq!(next_utc_midnight(0), 86_400_000);
        let t = PushTriggers {
            needs_you: true,
            finished: false,
            asks_access: false,
        };
        let wants = |kind| wants(&t, &What::Notice(Uuid::nil(), kind));
        assert!(wants(NoticeKind::Question) && wants(NoticeKind::Needed));
        assert!(!wants(NoticeKind::Finished) && !wants(NoticeKind::NoNews));
        assert!(!wants(NoticeKind::Access));
    }

    /// A listed Terminal without a process, running `spec`, whose current run needs you.
    fn needs_you(d: &Arc<Daemon>, spec: LaunchSpec, title: &str) -> Arc<Terminal> {
        let mut meta = Map::new();
        meta.insert("title".into(), title.into());
        let t = terminal::unresolved(
            d,
            PersistedTerminal {
                rights: Default::default(),
                terminal: Uuid::new_v4(),
                spec,
                meta,
                cols: 80,
                rows: 24,
                created_at_ms: 0,
                leader: None,
                prompt_id_floor: None,
                closing: false,
                unheard: false,
                ended: None,
            },
        );
        t.reset_status_for_test();
        assert_eq!(t.on_agent_event(d, t.run, AgentStatus::NeedsYou), Ok(true));
        let mut reg = d.reg.lock().unwrap();
        reg.terminals.insert(t.id, t.clone());
        let notice = serde_json::json!({"id": t.id, "kind": "question", "at": 1});
        let told = super::super::notices::Told {
            notices: vec![serde_json::from_value(notice).unwrap()],
            waits_for: None,
        };
        super::super::notices::set(d, &reg, t.id, told);
        drop(reg);
        t
    }

    fn reg_of_a_phone() -> Reg {
        reg(mobile(10).1, 1)
    }

    fn ev(t: &Terminal) -> AgentEvent {
        AgentEvent {
            terminal: t.id,
            run: t.run,
            what: What::Notice(t.id, NoticeKind::Question),
            at: 0,
        }
    }

    #[test]
    fn an_agent_that_needs_you_pushes_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let d = daemon(dir.path());
        let claude = |cwd: &str| LaunchSpec {
            agent: Some("claude".into()),
            shell_mode: Some("claude".into()),
            cwd: cwd.into(),
            ..Default::default()
        };
        let direct = needs_you(&d, claude("/direct"), "seen");
        let reg = d.reg.lock().unwrap();
        let s = Inner::notice_in(&d, &reg, &ev(&direct), &reg_of_a_phone(), &HashSet::new())
            .expect("direct agent pushes");
        assert_eq!(s.project, "/direct");
        assert_eq!(s.title.as_deref(), Some("seen"));
        assert_eq!(s.needs_you, 1);
    }

    /// A title that is a first prompt beginning with a hidden sender's line is
    /// pushed with that line replaced, before the payload clips it.
    #[test]
    fn a_pushed_title_hides_a_sender_the_mobile_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let d = daemon(dir.path());
        let header = "From Ottiri Terminal \"secret\" (claude, elsewhere, 0123abcd):";
        let t = needs_you(
            &d,
            LaunchSpec {
                agent: Some("claude".into()),
                shell_mode: Some("claude".into()),
                cwd: "/direct".into(),
                ..Default::default()
            },
            &format!("{header}\ndeploy it"),
        );
        let reg = d.reg.lock().unwrap();
        let s = Inner::notice_in(&d, &reg, &ev(&t), &reg_of_a_phone(), &HashSet::new()).unwrap();
        assert_eq!(
            s.title.as_deref(),
            Some("From another Ottiri agent:\ndeploy it")
        );
    }
}
