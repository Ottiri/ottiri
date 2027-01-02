//! One Host as the Desktop sees it: status, the last `terminals` list, the current link, and
//! the attachment table (Terminal → output sink). Attachments outlive links: after a
//! reconnect, or a replaced configuration, the supervisor attaches them again.
//!
//! Locking: `State` is one mutex. Link methods may be called under it (they only enqueue);
//! `Link::close` and user callbacks never are. Sinks and the observer are called under it,
//! which keeps their events in order; they must not call back into the handle.
//!
//! The sync paths the UI thread uses (input, resize, status snapshots, kick) never take
//! `State`: they read small separately locked copies (`ep`, `sizes`, `snap`) that are only
//! ever held for a copy or an enqueue, so a sink blocked inside a delivery cannot stall them.
//! Stopping never takes `State` either (see `stop_begin`).

use crate::cancel::CancelToken;
use crate::config::{HostConfig, HostDefinition, HostRoute};
use crate::errors::{HostError, HostErrorCode};
use crate::link::{Link, LinkEvents, Waiter};
use crate::manager::ManagerConfig;
use crate::status::{HostSnapshot, HostStatus, StatusKind};
use ottiri_core::transfer::UPLOAD_OUTCOME_UNKNOWN;
use ottiri_protocol::msg::{ClientMsg, OpenReply, OpenSpec, TerminalInfo};
use ottiri_protocol::typing::Stroke;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Where one Tab's output goes.
pub trait TermSink: Send + Sync {
    /// `false`: the receiver is gone; the handle retires this sink.
    fn data(&self, bytes: &[u8]) -> bool;
    /// The Terminal ended. `bytes` is everything this sink received through `data`, so the
    /// receiver can apply the exit only after that much output (the exit watermark).
    fn exit(&self, code: i32, bytes: u64);
    /// The Terminal's PTY size, `cols`×`rows`: at attach and on every change after it, in
    /// wire order with the output. Only from a Daemon with `term.size.desktop`; a sink never
    /// told one treats the size as unknown.
    fn size(&self, _cols: u16, _rows: u16) {}
    /// Before replay from a replacement Link; byte watermarks remain cumulative.
    fn generation_reset(&self) {}
    /// This viewer exceeded its output budget and must explicitly reattach.
    fn resync_required(&self) {
        self.generation_reset();
    }
    /// A shared physical sink may reattach only while at least one viewer still proves
    /// its identity/configuration. Plain low-level sinks retain their existing behavior.
    fn can_reattach(&self) -> bool {
        true
    }
    fn reset_for_generation(&self, _generation: u64) {
        self.generation_reset();
    }
    /// Supply a replay cut to a Direct viewer joining an already attached broker sink.
    fn replay_snapshot(&self) -> Option<Vec<u8>> {
        None
    }
    /// `None` uses the low-level remembered size; `Some(None)` deliberately sends no
    /// resize because no currently authorized shared viewer has actually interacted.
    fn reattach_size(&self) -> Option<Option<(u16, u16)>> {
        None
    }
}

const SAVE_FILE_TIMEOUT: Duration = Duration::from_secs(120);
/// The refusal of a Ring request for a connection that is gone.
const RING_REFUSED: &str =
    "the connection to this host changed, or its Daemon cannot take part in a Ring";
/// The hello capability of Daemons that serve `term.relaunch`.
const RELAUNCH_CAPABILITY: &str = ottiri_protocol::cap::TERM_RELAUNCH;
/// The hello capability of Daemons that serve `ring.identity`.
pub const RING_CAPABILITY: &str = "ring";
/// The hello capability of Daemons that resume an agent session at most once: a `term.open`
/// may set `adoptExisting` and is answered with the Terminal that already runs it.
const OPEN_EXISTING_CAPABILITY: &str = ottiri_protocol::cap::TERM_OPEN_EXISTING;
/// The `call` methods a Daemon serves only with capability `file.transfer`.
const FILE_TRANSFER_METHODS: &[&str] = &[
    "file_stat",
    "file_read",
    "make_dir",
    "upload_begin",
    "upload_chunk",
    "upload_commit",
    "upload_abort",
];

/// A Ring alias is access to an identity on this configured route, not unrestricted
/// access to every later Daemon reached by that route.
#[derive(Clone, Copy)]
pub(crate) struct IdentityTarget {
    daemon_key: ottiri_protocol::ring::SignKey,
    config_generation: u64,
}
impl IdentityTarget {
    fn matches(
        self,
        config_generation: u64,
        identity: Option<ottiri_protocol::ring::SignKey>,
    ) -> bool {
        self.config_generation == config_generation && identity == Some(self.daemon_key)
    }
    fn check(
        self,
        config_generation: u64,
        identity: Option<ottiri_protocol::ring::SignKey>,
    ) -> Result<(), HostError> {
        self.matches(config_generation, identity)
            .then_some(())
            .ok_or_else(|| {
                HostError::offline("this Ring alias is not verified on the current Host connection")
            })
    }
}

pub(crate) struct SinkSlot {
    sink: Arc<dyn TermSink>,
    bytes: u64,
    identity: Option<IdentityTarget>,
}

impl SinkSlot {
    fn new(sink: Arc<dyn TermSink>, identity: Option<IdentityTarget>) -> Self {
        Self {
            sink,
            bytes: 0,
            identity,
        }
    }
}

pub(crate) struct Attachment {
    /// Receives output now. `None`: its receiver went away while a replacement is pending.
    sink: Option<SinkSlot>,
    /// A replacement installed before its `term.attach` was sent; it takes over when that
    /// request's reply arrives (output before the reply belongs to the previous attach).
    pending: Option<(u64, SinkSlot)>,
    /// The link generation of the latest attach that was actually sent.
    pub(crate) attached_gen: u64,
    /// The epoch of the latest attach request.
    epoch: u64,
    /// Attach requests (by epoch) awaiting a reply. Lists never prune an attachment with
    /// one in flight.
    inflight: HashSet<u64>,
}

/// The connection observed at a Desktop input action; checked before enqueue, never replayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputTarget {
    pub config_generation: u64,
    pub link_generation: u64,
}

pub(crate) struct State {
    pub cfg: HostDefinition,
    pub status: HostStatus,
    published: Option<HostStatus>,
    pub terminals: Option<Vec<TerminalInfo>>,
    /// The generation of the newest link (events of older links are ignored).
    pub gen: u64,
    /// The usable link; always of generation `gen`. Change it only through `set_link`.
    link: Option<Arc<Link>>,
    /// Proof for exactly `gen`, cleared before a different Link can be selected.
    identity: Option<ottiri_protocol::ring::SignKey>,
    pub link_closed: bool,
    /// Agents' Ring operations this generation's Daemon sent before the supervisor
    /// adopted its link, as `owner_pending`.
    ring_pending: Vec<crate::link::RingAdminPush>,
    /// The nonce issued per operation on this generation's link, until it is
    /// used once or expires. Cleared with the generation.
    ring_nonces: HashMap<Uuid, (String, Instant)>,
    pub close_reason: Option<String>,
    /// The generation of the newest `terminals` list.
    pub list_gen: u64,
    pub atts: HashMap<Uuid, Attachment>,
    epoch: u64,
}

impl State {
    fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    pub(crate) fn link(&self) -> Option<&Arc<Link>> {
        self.link.as_ref()
    }
}

const NOT_PERSISTENT: &str = "this Host does not know persistent sessions; update it first";
/// The refusal of `term_attended` for a Daemon without the capability.
pub const ATTENDED_UNSUPPORTED: &str = "this Daemon does not take term.attended";

/// This Desktop process as an attendant (`term.attended`): one id for its lifetime, so the
/// Desktops that share one link to a Host keep separate sets there.
pub fn attendant() -> Uuid {
    static ID: std::sync::OnceLock<Uuid> = std::sync::OnceLock::new();
    *ID.get_or_init(Uuid::new_v4)
}

/// What the sync paths need: the link to enqueue on, or why there is none.
struct Endpoint {
    input_target: InputTarget,
    identity: Option<ottiri_protocol::ring::SignKey>,
    completion_attention: bool,
    /// The Daemon of this link takes `term.attended`.
    attended: bool,
    /// What is typed now would go into a connection that may be dead.
    interrupted: bool,
    link: Option<Arc<Link>>,
    down: HostError,
}

pub(crate) struct Shared {
    pub id: String,
    pub mc: Arc<ManagerConfig>,
    pub st: Mutex<State>,
    pub cv: Condvar,
    /// Set by `kick`; the supervisor polls it (no `State` lock needed to kick).
    pub kick: AtomicBool,
    /// The network changed: the connection is asked at once ([`crate::pulse`]).
    pub check: AtomicBool,
    /// Until when a person has a terminal of this Host in view.
    watched: Mutex<Option<Instant>>,
    /// The current transport process (0: none), for tests.
    child_pid: AtomicU32,
    ep: Mutex<Endpoint>,
    relay: Option<crate::ring::dial::RelayDialer>,
    /// Last identity accepted on a current link for this configured target. A contradiction
    /// survives reconnects until new current proof; retarget/reset clears it.
    observed_identity: Mutex<Option<ottiri_protocol::ring::SignKey>>,
    /// The last size this Desktop set per Terminal, re-sent after a re-attach.
    sizes: Mutex<HashMap<Uuid, (u16, u16)>>,
    /// The latest status and list, for `snapshot`.
    snap: Mutex<HostSnapshot>,
    hubs: Mutex<HashMap<Uuid, Arc<crate::attachments::Hub>>>,
    direct_viewer: Uuid,
    /// Locked only inside `st`.
    followers: Mutex<crate::conversation::Followers>,
    facade_lock: Mutex<()>,
    /// This is the Local Host ([`crate::Manager::set_local`]): this machine's own Daemon,
    /// reached by the direct dialer. Only its link registers this Desktop's AppImage and is
    /// heard when it says to restart or to adopt a channel.
    pub(crate) local_host: AtomicBool,
}

type Callback<T> = Box<dyn FnOnce(T) + Send>;
type Reply = Result<Value, HostError>;

/// Joins the replies of `term.open` and its `term.attach`: (how many arrived, the first).
type Joined = Arc<Mutex<(u8, Option<Reply>)>>;

/// Calls the wrapped callback at most once, whichever path gets there first.
struct Once<T>(Mutex<Option<Callback<T>>>);

impl<T> Once<T> {
    fn new(f: Callback<T>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(f))))
    }
    fn call(&self, v: T) {
        let f = self.0.lock().unwrap().take();
        if let Some(f) = f {
            f(v);
        }
    }
}

fn unusable(st: &State) -> HostError {
    match st.status.status {
        StatusKind::Incompatible => HostError::new(
            HostErrorCode::Incompatible,
            st.status
                .last_error
                .clone()
                .unwrap_or_else(|| "the host's ottirid is incompatible".into()),
        ),
        k => HostError::offline(format!(
            "{} is {}",
            st.cfg.name,
            serde_json::to_value(k)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default()
        )),
    }
}

/// Take a briefly held lock without ever waiting long: the holders only copy or enqueue.
/// Contention past a few retries reports `busy` instead of blocking the caller.
fn quick<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>, HostError> {
    for i in 0..64 {
        match m.try_lock() {
            Ok(g) => return Ok(g),
            Err(TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
            Err(TryLockError::WouldBlock) => {
                if i < 32 {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
        }
    }
    Err(HostError::busy())
}

/// What happened to an attach request.
enum Done<'a> {
    Ok,
    Err(&'a HostError),
}

impl Shared {
    pub(crate) fn new(cfg: HostConfig, mc: Arc<ManagerConfig>, config_generation: u64) -> Self {
        Self::new_definition(cfg.into(), mc, config_generation)
    }

    fn new_definition(cfg: HostDefinition, mc: Arc<ManagerConfig>, config_generation: u64) -> Self {
        mc.action_targets.register(&cfg.id, config_generation);
        let status = HostStatus::initial(&cfg.id, &mc.desktop_version, config_generation);
        let down = HostError::offline(format!("{} is reconnecting", cfg.name));
        Self {
            observed_identity: Mutex::new(None),
            relay: match &cfg.route {
                HostRoute::Relay(d) => Some(d.clone()),
                _ => None,
            },
            id: cfg.id.clone(),
            mc,
            hubs: Mutex::new(HashMap::new()),
            direct_viewer: Uuid::new_v4(),
            followers: Mutex::default(),
            facade_lock: Mutex::new(()),
            local_host: AtomicBool::new(false),
            snap: Mutex::new(HostSnapshot {
                status: status.clone(),
                terminals: None,
            }),
            st: Mutex::new(State {
                cfg,
                status,
                published: None,
                terminals: None,
                gen: 0,
                identity: None,
                link: None,
                link_closed: false,
                ring_pending: Vec::new(),
                ring_nonces: HashMap::new(),
                close_reason: None,
                list_gen: 0,
                atts: HashMap::new(),
                epoch: 0,
            }),
            cv: Condvar::new(),
            kick: AtomicBool::new(false),
            check: AtomicBool::new(false),
            watched: Mutex::new(None),
            child_pid: AtomicU32::new(0),
            ep: Mutex::new(Endpoint {
                identity: None,
                link: None,
                down,
                completion_attention: false,
                attended: false,
                interrupted: false,
                input_target: InputTarget {
                    config_generation,
                    link_generation: 0,
                },
            }),
            sizes: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap()
    }

    fn sync_ep(&self, st: &State) {
        let mut ep = self.ep.lock().unwrap();
        ep.link = st.link.clone();
        ep.identity = st.identity;
        ep.input_target = InputTarget {
            config_generation: st.status.config_generation,
            // Adoption exposes this link before publishing its status. The internal
            // generation already identifies it; status may still name its predecessor.
            link_generation: st.gen,
        };
        ep.completion_attention = st
            .status
            .daemon_capabilities
            .iter()
            .any(|c| c == ottiri_protocol::cap::TERM_COMPLETION_ATTENTION);
        ep.attended = st
            .status
            .daemon_capabilities
            .iter()
            .any(|c| c == ottiri_protocol::cap::TERM_ATTENDED);
        ep.interrupted = st.status.interrupted;
        ep.down = unusable(st);
    }

    /// The only way the usable link changes, so the sync paths see it too.
    pub(crate) fn set_link(&self, st: &mut State, link: Option<Arc<Link>>) {
        st.link = link;
        self.sync_ep(st);
    }

    /// Emit the status if it changed since the last emit.
    pub(crate) fn publish(&self, st: &mut State) {
        st.status.note_away(crate::status::now_ms());
        if st.published.as_ref() != Some(&st.status) {
            st.published = Some(st.status.clone());
            self.snap.lock().unwrap().status = st.status.clone();
            self.sync_ep(st);
            self.mc.observer.status(&st.status);
        }
    }

    /// Whether a person looks at it now. The Host of this computer is not watched: its socket
    /// cannot go silent.
    pub(crate) fn is_watched(&self) -> bool {
        let until = *self.watched.lock().unwrap();
        !self.local_host.load(Ordering::SeqCst) && until.is_some_and(|until| Instant::now() < until)
    }

    pub(crate) fn snapshot(&self) -> HostSnapshot {
        self.snap.lock().unwrap().clone()
    }

    /// Start a new link generation: everything from older links is ignored from now on.
    pub(crate) fn begin_link(&self, child_pid: Option<u32>) -> u64 {
        let mut st = self.lock();
        st.gen += 1;
        st.identity = None;
        self.set_link(&mut st, None);
        for hub in self.hubs.lock().unwrap().values() {
            hub.reset_for_generation(st.gen);
        }
        st.link_closed = false;
        st.ring_pending.clear();
        st.ring_nonces.clear();
        st.close_reason = None;
        self.child_pid
            .store(child_pid.unwrap_or(0), Ordering::SeqCst);
        st.gen
    }

    pub(crate) fn observe_identity(
        self: &Arc<Self>,
        gen: u64,
        key: ottiri_protocol::ring::SignKey,
    ) -> bool {
        let mut st = self.lock();
        if st.gen != gen || st.link_closed || st.link().is_none_or(|link| link.is_closed()) {
            return false;
        }
        *self.observed_identity.lock().unwrap() = Some(key);
        if st.identity.is_some_and(|previous| previous != key) {
            for hub in self.hubs.lock().unwrap().values() {
                hub.generation_reset();
            }
        }
        st.identity = Some(key);
        self.sync_ep(&st);
        for hub in self.hubs.lock().unwrap().values() {
            hub.refresh_proof();
        }
        if let Some(link) = st.link().cloned() {
            if self.reattach_locked(&mut st, gen, &link) > 0 {
                // Adoption may have skipped these while identity was unknown. Reuse the
                // supervisor's bounded retry loop if proof arrives under queue pressure.
                self.kick.store(true, Ordering::SeqCst);
                self.cv.notify_all();
            }
        }
        true
    }

    pub(crate) fn events(self: &Arc<Self>, gen: u64) -> Arc<dyn LinkEvents> {
        Arc::new(LinkObs {
            sh: Arc::downgrade(self),
            gen,
        })
    }

    pub(crate) fn wait_first_list(&self, gen: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = self.lock();
        loop {
            if st.list_gen == gen {
                return true;
            }
            if st.gen != gen || st.link_closed || !st.cfg.authorized() {
                return false;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            st = self.cv.wait_timeout(st, left).unwrap().0;
        }
    }

    /// Make `link` (generation `gen`) the usable one: re-attach every attachment the list
    /// still has, then let `set` publish the status, all in one critical section. Returns
    /// how many attachments could not be sent yet (queue full), or `None` when a newer
    /// generation exists or the link already closed.
    pub(crate) fn adopt(
        self: &Arc<Self>,
        gen: u64,
        link: &Arc<Link>,
        set: impl FnOnce(&mut State),
    ) -> Option<usize> {
        let mut st = self.lock();
        if st.gen != gen || st.link_closed || !st.cfg.authorized() {
            return None;
        }
        self.set_link(&mut st, Some(link.clone()));
        self.followers.lock().unwrap().end();
        for hub in self.hubs.lock().unwrap().values() {
            hub.refresh_proof();
        }
        let listed: HashSet<Uuid> = st
            .terminals
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|i| i.terminal)
            .collect();
        st.atts.retain(|t, _| listed.contains(t));
        let left = self.reattach_locked(&mut st, gen, link);
        set(&mut st);
        st.status.link_generation = gen;
        self.publish(&mut st);
        self.cv.notify_all();
        let ring_pending = std::mem::take(&mut st.ring_pending);
        let owner_link = self.local_host.load(Ordering::SeqCst) && self.relay.is_none();
        drop(st);
        if owner_link {
            for push in ring_pending {
                self.dispatch_ring_admin(gen, link, push);
            }
        }
        Some(left)
    }

    /// An agent's Ring operation from this machine's own Daemon on `link` (of
    /// generation `gen`). A nonce is issued here, once per operation; a request is handed
    /// to the observer only with the nonce issued for its op on this generation, which is
    /// used up (the observer then verifies the Daemon's signature over it).
    fn dispatch_ring_admin(&self, gen: u64, link: &Arc<Link>, push: crate::link::RingAdminPush) {
        use ottiri_protocol::ring_admin::{RingAdminOutcome, NONCE_TTL_MS};
        let now = Instant::now();
        match push {
            crate::link::RingAdminPush::Nonce { op } => {
                let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
                {
                    let mut st = self.lock();
                    if st.gen != gen {
                        return;
                    }
                    st.ring_nonces.retain(|_, (_, at)| {
                        now.duration_since(*at) < Duration::from_millis(NONCE_TTL_MS)
                    });
                    if st.ring_nonces.len() >= RING_NONCES_MAX || st.ring_nonces.contains_key(&op) {
                        return;
                    }
                    st.ring_nonces.insert(op, (nonce.clone(), now));
                }
                crate::manager::RingAdminCall::send_result(
                    Arc::downgrade(link),
                    op,
                    RingAdminOutcome::Nonce { nonce },
                );
            }
            crate::link::RingAdminPush::Request { op, request, auth } => {
                let issued = {
                    let mut st = self.lock();
                    if st.gen != gen {
                        return;
                    }
                    st.ring_nonces.remove(&op)
                };
                let fresh = issued.is_some_and(|(n, at)| {
                    n == auth.nonce && now.duration_since(at) < Duration::from_millis(NONCE_TTL_MS)
                });
                if !fresh {
                    ottiri_protocol::diag!(
                        "ottiri: host {}: ignored a Ring request without a nonce of this link",
                        self.id
                    );
                    return;
                }
                let call =
                    crate::manager::RingAdminCall::new(Arc::downgrade(link), op, request, auth);
                self.mc.observer.ring_admin(call);
            }
        }
    }

    /// Send `term.attach` (and the remembered size) for every attachment not yet attached
    /// on `gen`. An attachment counts as attached only once its request is enqueued; the
    /// ones refused (queue full) are left for a retry. Returns how many are left.
    pub(crate) fn reattach_locked(
        self: &Arc<Self>,
        st: &mut State,
        gen: u64,
        link: &Arc<Link>,
    ) -> usize {
        if st.gen != gen {
            return 0;
        }
        let mut left = 0;
        let ids: Vec<Uuid> = st.atts.keys().copied().collect();
        for t in ids {
            let desired = st
                .atts
                .get(&t)
                .and_then(|a| a.pending.as_ref().map(|p| &p.1).or(a.sink.as_ref()));
            if desired.is_none_or(|slot| {
                !slot.sink.can_reattach()
                    || slot.identity.is_some_and(|target| {
                        !target.matches(st.status.config_generation, st.identity)
                    })
            }) {
                continue;
            }
            match st.atts.get_mut(&t) {
                // An explicit attach on this link already replayed into the newest sink.
                None => continue,
                Some(a) if a.attached_gen == gen => continue,
                // Requests of older links can no longer complete (they are fenced).
                Some(a) => a.inflight.clear(),
            }
            if let Some(slot) = st
                .atts
                .get(&t)
                .and_then(|a| a.pending.as_ref().map(|p| &p.1).or(a.sink.as_ref()))
            {
                slot.sink.reset_for_generation(gen);
            }
            let epoch = st.next_epoch();
            let sh = Arc::downgrade(self);
            let w: Waiter = Box::new(move |r| {
                if let Some(sh) = sh.upgrade() {
                    sh.attach_done(t, epoch, gen, done_of(&r), attach_size(&r));
                }
            });
            match link.request(
                ClientMsg::TermAttach { terminal: t },
                self.mc.term_timeout,
                w,
            ) {
                Ok(()) => {
                    let a = st.atts.get_mut(&t).expect("listed");
                    // The superseded attach intent of an old link takes over now: nothing
                    // reaches this Terminal on the new link before this request's reply.
                    if let Some((_, p)) = a.pending.take() {
                        a.sink = Some(p);
                    }
                    a.attached_gen = gen;
                    a.epoch = epoch;
                    a.inflight.insert(epoch);
                    let size = a
                        .sink
                        .as_ref()
                        .and_then(|slot| slot.sink.reattach_size())
                        .unwrap_or_else(|| self.sizes.lock().unwrap().get(&t).copied());
                    if let Some((cols, rows)) = size {
                        let _ = link.notify(ClientMsg::TermResize {
                            terminal: t,
                            cols,
                            rows,
                        });
                    }
                }
                Err(_) => left += 1,
            }
        }
        left
    }

    /// An attach request finished. Only the request it belongs to, on the link generation
    /// it was sent on, may change anything. A reply promotes its pending sink; a refusal
    /// from the Daemon rolls it back; a timeout on a live link is ambiguous (the late reply
    /// would be dropped), so the link is closed and the reconnect re-attaches everything.
    /// `size`: the PTY size the attach `res` carried; told to the sink now in place when the
    /// Daemon sends `term.size` to this Desktop (else nothing would follow a change).
    fn attach_done(&self, t: Uuid, epoch: u64, gen: u64, done: Done<'_>, size: Option<(u16, u16)>) {
        let closing = {
            let mut st = self.lock();
            if st.gen != gen {
                return;
            }
            let desired = st
                .atts
                .get(&t)
                .and_then(|a| a.pending.as_ref().map(|p| &p.1).or(a.sink.as_ref()));
            if desired.is_some_and(|slot| {
                slot.identity
                    .is_some_and(|target| !target.matches(st.status.config_generation, st.identity))
            }) {
                return;
            }
            let Some(a) = st.atts.get_mut(&t) else {
                return;
            };
            if !a.inflight.remove(&epoch) {
                return;
            }
            let pending_is_ours = a.pending.as_ref().map(|p| p.0) == Some(epoch);
            match done {
                Done::Ok => {
                    if pending_is_ours {
                        a.sink = a.pending.take().map(|p| p.1);
                    }
                    let sizes = st
                        .status
                        .daemon_capabilities
                        .iter()
                        .any(|c| c == ottiri_protocol::cap::TERM_SIZE_DESKTOP);
                    if let (true, Some((cols, rows)), Some(slot)) =
                        (sizes, size, st.atts.get(&t).and_then(|a| a.sink.as_ref()))
                    {
                        slot.sink.size(cols, rows);
                    }
                    None
                }
                Done::Err(e) if e.code == HostErrorCode::Remote => {
                    if pending_is_ours {
                        a.pending = None;
                    }
                    let orphan = a.sink.is_none() && a.pending.is_none();
                    if orphan || (!pending_is_ours && a.epoch == epoch) {
                        Self::detach_locked(&mut st, t, &self.sizes);
                    }
                    None
                }
                Done::Err(e) if e.code == HostErrorCode::Timeout => {
                    let link = st.link.take();
                    self.sync_ep(&st);
                    st.link_closed = true;
                    st.close_reason = Some("term.attach timed out; reconnecting".into());
                    self.cv.notify_all();
                    link
                }
                Done::Err(_) => None,
            }
        };
        if let Some(l) = closing {
            l.close();
        }
    }

    /// Hand `update` of link `gen` to everybody who follows `terminal`.
    fn converse(&self, gen: u64, terminal: Uuid, update: &crate::ConversationUpdate) {
        let st = self.lock();
        if st.gen != gen {
            return;
        }
        let unwanted = self
            .followers
            .lock()
            .unwrap()
            .deliver(terminal, update, |target| {
                target.matches(st.status.config_generation, st.identity)
            });
        if unwanted {
            Self::unsubscribe(&st, terminal);
        }
    }

    fn unsubscribe(st: &State, terminal: Uuid) {
        if let Some(link) = st.link.as_ref().filter(|link| !link.is_closed()) {
            let _ = link.request(
                ClientMsg::SessionUnsubscribe { terminal },
                Duration::from_secs(30),
                Box::new(|_| {}),
            );
        }
    }

    fn usable_link(st: &State) -> Result<(Arc<Link>, u64), HostError> {
        if !st.cfg.authorized() {
            return Err(HostError::offline("the Ring Host authorization changed"));
        }
        match &st.link {
            Some(l) if !l.is_closed() => Ok((l.clone(), st.gen)),
            _ => Err(unusable(st)),
        }
    }

    /// Install `sink` for `t` and send `term.attach`, under the caller's lock.
    fn begin_attach(
        self: &Arc<Self>,
        st: &mut State,
        (link, gen): (&Arc<Link>, u64),
        (t, sink): (Uuid, Arc<dyn TermSink>),
        identity: Option<IdentityTarget>,
        done: Callback<Reply>,
    ) -> Result<(), HostError> {
        let epoch = st.next_epoch();
        let fresh = !st.atts.contains_key(&t);
        if fresh {
            st.atts.insert(
                t,
                Attachment {
                    sink: Some(SinkSlot::new(sink, identity)),
                    pending: None,
                    attached_gen: gen,
                    epoch,
                    inflight: HashSet::from([epoch]),
                },
            );
        } else {
            let a = st.atts.get_mut(&t).expect("exists");
            a.pending = Some((epoch, SinkSlot::new(sink, identity)));
            a.attached_gen = gen;
            a.epoch = epoch;
            a.inflight.insert(epoch);
        }
        let sh = Arc::downgrade(self);
        let w: Waiter = Box::new(move |r| {
            if let Some(sh) = sh.upgrade() {
                sh.attach_done(t, epoch, gen, done_of(&r), attach_size(&r));
            }
            done(r);
        });
        let sent = link.request(
            ClientMsg::TermAttach { terminal: t },
            self.mc.term_timeout,
            w,
        );
        if sent.is_err() {
            // Not sent: undo exactly what this call installed.
            if fresh {
                st.atts.remove(&t);
            } else if let Some(a) = st.atts.get_mut(&t) {
                a.inflight.remove(&epoch);
                if a.pending.as_ref().map(|p| p.0) == Some(epoch) {
                    a.pending = None;
                }
            }
        }
        sent
    }

    fn detach_locked(st: &mut State, t: Uuid, sizes: &Mutex<HashMap<Uuid, (u16, u16)>>) {
        if st.atts.remove(&t).is_some() {
            sizes.lock().unwrap().remove(&t);
            if let Some(l) = &st.link {
                let _ = l.notify(ClientMsg::TermDetach { terminal: t });
            }
        }
    }
}

/// The PTY size an attach `res` carries (`{exitCode, cols, rows}`), if any.
fn attach_size(r: &Result<Value, HostError>) -> Option<(u16, u16)> {
    let v = r.as_ref().ok()?;
    let dim = |k: &str| v.get(k)?.as_u64().and_then(|n| u16::try_from(n).ok());
    Some((dim("cols")?, dim("rows")?))
}

fn done_of(r: &Result<Value, HostError>) -> Done<'_> {
    match r {
        Ok(_) => Done::Ok,
        Err(e) => Done::Err(e),
    }
}

/// Link events for one generation; anything from a link that is no longer current is
/// dropped here (generation fencing).
struct LinkObs {
    sh: Weak<Shared>,
    gen: u64,
}

impl LinkEvents for LinkObs {
    fn output(&self, t: Uuid, data: &[u8]) {
        let Some(sh) = self.sh.upgrade() else { return };
        let mut st = sh.lock();
        if st.gen != self.gen {
            return;
        }
        let config_generation = st.status.config_generation;
        let identity = st.identity;
        let Some(a) = st.atts.get_mut(&t) else {
            return;
        };
        let Some(slot) = a.sink.as_mut() else {
            // The previous sink is retired and the replacement's reply has not arrived:
            // this output belongs to the previous attach.
            return;
        };
        if slot
            .identity
            .is_some_and(|target| !target.matches(config_generation, identity))
        {
            return;
        }
        if slot.sink.data(data) {
            slot.bytes += data.len() as u64;
        } else if a.pending.is_some() {
            // Retire only the gone receiver; the pending replacement stays and takes over
            // when its reply arrives (the reader handles both, in wire order).
            a.sink = None;
        } else {
            Shared::detach_locked(&mut st, t, &sh.sizes);
        }
    }

    fn terminals(&self, list: Vec<TerminalInfo>) {
        let Some(sh) = self.sh.upgrade() else { return };
        let mut st = sh.lock();
        if st.gen != self.gen {
            return;
        }
        let listed: HashSet<Uuid> = list.iter().map(|i| i.terminal).collect();
        st.atts
            .retain(|t, a| listed.contains(t) || !a.inflight.is_empty());
        // Stored first: an observer that only learns of a change reads the snapshot at once.
        sh.snap.lock().unwrap().terminals = Some(list.clone());
        sh.mc.observer.terminals(&sh.id, &list);
        st.terminals = Some(list);
        st.list_gen = self.gen;
        sh.cv.notify_all();
    }

    fn conversation(&self, t: Uuid, update: crate::ConversationUpdate) {
        let Some(sh) = self.sh.upgrade() else { return };
        sh.converse(self.gen, t, &update);
    }

    fn open_url(&self, t: Uuid, url: String) {
        let Some(sh) = self.sh.upgrade() else { return };
        if sh.lock().gen != self.gen {
            return;
        }
        sh.mc.observer.open_url(&sh.id, t, &url);
    }

    fn ring_admin(&self, push: crate::link::RingAdminPush) {
        let Some(sh) = self.sh.upgrade() else { return };
        // Only this machine's own Daemon, on the current Local Host link: the same message
        // over the Ring or SSH is ignored. Held until the link is adopted.
        let link = {
            let mut st = sh.lock();
            let ours =
                st.gen == self.gen && sh.local_host.load(Ordering::SeqCst) && sh.relay.is_none();
            match st.link().cloned() {
                Some(link) if ours => Some(link),
                None if ours && !st.link_closed => {
                    if st.ring_pending.len() < RING_PENDING_MAX {
                        st.ring_pending.push(push);
                    }
                    return;
                }
                _ => None,
            }
        };
        let Some(link) = link else {
            ottiri_protocol::diag!(
                "ottiri: host {}: ignored a Ring request that did not come from this machine's own Daemon",
                sh.id
            );
            return;
        };
        sh.dispatch_ring_admin(self.gen, &link, push);
    }

    fn term_exit(&self, t: Uuid, code: i32) {
        let Some(sh) = self.sh.upgrade() else { return };
        let st = sh.lock();
        if st.gen != self.gen {
            return;
        }
        // The Terminal stays listed, so the attachment stays too.
        if let Some(Some(s)) = st.atts.get(&t).map(|a| a.sink.as_ref()) {
            if s.identity
                .is_none_or(|target| target.matches(st.status.config_generation, st.identity))
            {
                s.sink.exit(code, s.bytes);
            }
        }
    }

    fn term_size(&self, t: Uuid, cols: u16, rows: u16) {
        let Some(sh) = self.sh.upgrade() else { return };
        let st = sh.lock();
        if st.gen != self.gen {
            return;
        }
        if let Some(Some(s)) = st.atts.get(&t).map(|a| a.sink.as_ref()) {
            if s.identity
                .is_none_or(|target| target.matches(st.status.config_generation, st.identity))
            {
                s.sink.size(cols, rows);
            }
        }
    }

    fn closed(&self, why: String) {
        let Some(sh) = self.sh.upgrade() else { return };
        let mut st = sh.lock();
        if st.gen != self.gen {
            return;
        }
        st.link_closed = true;
        st.ring_pending.clear();
        st.ring_nonces.clear();
        st.close_reason = Some(why);
        sh.set_link(&mut st, None);
        sh.followers.lock().unwrap().end();
        sh.cv.notify_all();
    }
}

struct Running {
    cancel: CancelToken,
    join: JoinHandle<()>,
}

struct IdentityAccess {
    owner: Arc<HostHandle>,
    target: IdentityTarget,
}

/// Host access. The canonical instance owns its supervisor; an identity-bound alias view
/// shares its State and owner lifetime, but carries its own immutable admission target.
/// Replacing a configuration restarts the canonical supervisor, not its alias views.
pub struct HostHandle {
    pub(crate) sh: Arc<Shared>,
    identity_access: Option<IdentityAccess>,
    generation_access: Option<InputTarget>,
    run: Mutex<Option<Running>>,
    /// Shut down for good: `start` does nothing any more.
    retired: AtomicBool,
}

/// A `term.open` reply; an older Daemon's `{pid}` (or anything unexpected) reads as a
/// started Terminal with that pid.
fn open_reply(v: &Value) -> OpenReply {
    serde_json::from_value(v.clone()).unwrap_or_else(|_| OpenReply {
        pid: opt_u32(v, "pid"),
        ..OpenReply::default()
    })
}

fn has_capability(st: &State, capability: &str) -> bool {
    let has = &st.status.daemon_capabilities;
    has.iter().any(|x| x == capability)
}

fn opt_u32(v: &Value, k: &str) -> Option<u32> {
    v.get(k).and_then(Value::as_u64).map(|n| n as u32)
}

impl HostHandle {
    pub(crate) fn new(cfg: HostConfig, mc: Arc<ManagerConfig>, config_generation: u64) -> Self {
        Self {
            sh: Arc::new(Shared::new(cfg, mc, config_generation)),
            identity_access: None,
            generation_access: None,
            run: Mutex::new(None),
            retired: AtomicBool::new(false),
        }
    }

    /// An identity-bound view shares the owner Link/attachments, never another supervisor.
    pub(crate) fn for_identity(
        owner: Arc<Self>,
        daemon_key: ottiri_protocol::ring::SignKey,
    ) -> Arc<Self> {
        let config_generation = owner.sh.ep.lock().unwrap().input_target.config_generation;
        Arc::new(Self {
            sh: owner.sh.clone(),
            identity_access: Some(IdentityAccess {
                owner,
                target: IdentityTarget {
                    daemon_key,
                    config_generation,
                },
            }),
            generation_access: None,
            run: Mutex::new(None),
            retired: AtomicBool::new(true),
        })
    }

    /// The connection an input sent now would be bound to (its configuration and the
    /// newest link attempt).
    pub(crate) fn input_target(&self) -> InputTarget {
        self.sh.ep.lock().unwrap().input_target
    }

    /// Whether a Kick through this view may reach its Host. A Kick names no connection, so
    /// a newer link attempt is fine, but an identity-bound view (a configured
    /// representative of a Ring alias) refuses while its endpoint currently proves another
    /// Daemon or its configuration changed. An unproven link (`identity` unknown) is
    /// allowed: retrying is how it gets proven.
    pub(crate) fn kick_admitted(&self) -> Result<(), HostError> {
        let Some(target) = self.identity_target() else {
            return Ok(());
        };
        let ep = self.sh.ep.lock().unwrap();
        if ep.input_target.config_generation != target.config_generation
            || ep.identity.is_some_and(|key| key != target.daemon_key)
        {
            return Err(HostError::offline(
                "this Ring alias is not verified on the current Host connection",
            ));
        }
        Ok(())
    }

    /// A dispatch view checks the expected connection under the actual admission lock.
    pub(crate) fn for_generation(
        owner: Arc<Self>,
        target: InputTarget,
    ) -> Result<Arc<Self>, HostError> {
        // Refuse a guessed future target before it can escape the broker's resolution
        // admission. Every later enqueue still rechecks this exact connection.
        if owner.sh.ep.lock().unwrap().input_target != target {
            return Err(HostError::offline("the broker connection changed"));
        }
        Ok(Arc::new(Self {
            sh: owner.sh.clone(),
            identity_access: owner.identity_access.as_ref().map(|access| IdentityAccess {
                owner: access.owner.clone(),
                target: access.target,
            }),
            generation_access: Some(target),
            run: Mutex::new(None),
            retired: AtomicBool::new(true),
        }))
    }

    fn identity_target(&self) -> Option<IdentityTarget> {
        self.identity_access.as_ref().map(|access| access.target)
    }

    fn usable_link(&self, st: &State) -> Result<(Arc<Link>, u64), HostError> {
        if let Some(target) = self.identity_target() {
            target.check(st.status.config_generation, st.identity)?;
        }
        if self.generation_access.is_some_and(|target| {
            target.config_generation != st.status.config_generation
                || target.link_generation != st.gen
        }) {
            return Err(HostError::offline("the broker connection changed"));
        }
        Shared::usable_link(st)
    }

    /// The link for what a person types. It takes nothing while the Host does not answer: that
    /// would arrive later, on a screen nobody has seen.
    fn typing_endpoint(&self, ep: &Endpoint) -> Result<Arc<Link>, HostError> {
        if ep.interrupted {
            return Err(HostError::offline("the Host does not answer"));
        }
        self.usable_endpoint(ep)
    }

    fn usable_endpoint(&self, ep: &Endpoint) -> Result<Arc<Link>, HostError> {
        if self
            .generation_access
            .is_some_and(|target| target != ep.input_target)
        {
            return Err(HostError::offline("the broker connection changed"));
        }
        if let Some(target) = self.identity_target() {
            target.check(ep.input_target.config_generation, ep.identity)?;
        }
        if self
            .sh
            .relay
            .as_ref()
            .is_some_and(|dialer| !dialer.authorized())
        {
            return Err(HostError::offline("the Ring Host authorization changed"));
        }
        match &ep.link {
            Some(link) if !link.is_closed() => Ok(link.clone()),
            _ => Err(ep.down.clone()),
        }
    }

    /// Start the supervisor. Takes no `State` lock (a blocked sink cannot delay it).
    pub(crate) fn start(&self) {
        let mut run = self.run.lock().unwrap();
        if self.retired.load(Ordering::SeqCst) || run.is_some() {
            return;
        }
        let cancel = CancelToken::new();
        let sh = self.sh.clone();
        let c = cancel.clone();
        let join = std::thread::Builder::new()
            .name(format!("host-{}", self.sh.id))
            .spawn(move || crate::supervisor::run(sh, c))
            .expect("spawn supervisor");
        *run = Some(Running { cancel, join });
    }

    /// Never start again (manager shutdown).
    pub(crate) fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
    }

    /// Cancel the supervisor (killing its children); the caller joins. Needs no lock a
    /// delivery callback could hold: the supervisor polls the token.
    pub(crate) fn stop_begin(&self) -> Option<JoinHandle<()>> {
        let r = self.run.lock().unwrap().take()?;
        r.cancel.cancel();
        if let Ok(_st) = self.sh.st.try_lock() {
            self.sh.cv.notify_all();
        }
        Some(r.join)
    }

    /// After a stop: take the new configuration, fence the old links, keep attachments.
    pub(crate) fn reset(&self, cfg: HostConfig, config_generation: u64) {
        self.sh
            .mc
            .action_targets
            .register(&self.sh.id, config_generation);
        let closing = {
            let mut st = self.sh.lock();
            st.gen += 1;
            let link = st.link.take();
            st.cfg = cfg.into();
            st.identity = None;
            *self.sh.observed_identity.lock().unwrap() = None;
            st.terminals = None;
            st.list_gen = 0;
            st.link_closed = false;
            st.close_reason = None;
            self.sh.child_pid.store(0, Ordering::SeqCst);
            self.sh.kick.store(false, Ordering::SeqCst);
            for a in st.atts.values_mut() {
                a.attached_gen = 0;
                a.inflight.clear();
            }
            st.status =
                HostStatus::initial(&self.sh.id, &self.sh.mc.desktop_version, config_generation);
            self.sh.snap.lock().unwrap().terminals = None;
            self.sh.publish(&mut st);
            link
        };
        if let Some(l) = closing {
            l.close();
        }
    }

    pub fn id(&self) -> &str {
        &self.sh.id
    }

    /// Saved/configured route only; discovered Relay Hosts have no SSH configuration.
    pub fn saved_config(&self) -> Option<HostConfig> {
        self.sh.lock().cfg.configured().cloned()
    }

    pub fn display_name(&self) -> String {
        self.sh.lock().cfg.name.clone()
    }

    pub(crate) fn allows_ring_identity(&self, key: &ottiri_protocol::ring::SignKey) -> bool {
        self.sh
            .observed_identity
            .lock()
            .unwrap()
            .is_none_or(|observed| observed == *key)
    }

    pub(crate) fn relay_route(&self) -> Option<crate::ring::dial::RelayDialer> {
        self.sh.relay.clone()
    }

    pub(crate) fn new_relay(
        dialer: crate::ring::dial::RelayDialer,
        mc: Arc<ManagerConfig>,
        generation: u64,
    ) -> Self {
        let sh = Shared::new_definition(
            HostDefinition {
                id: dialer.host.id(),
                name: dialer.host.name.clone(),
                route: HostRoute::Relay(dialer),
            },
            mc,
            generation,
        );
        Self {
            sh: Arc::new(sh),
            identity_access: None,
            generation_access: None,
            run: Mutex::new(None),
            retired: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_display(&self, cfg: HostConfig) {
        self.sh.lock().cfg = cfg.into();
    }

    pub fn status(&self) -> HostStatus {
        self.snapshot().status
    }

    pub fn terminals(&self) -> Option<Vec<TerminalInfo>> {
        self.snapshot().terminals
    }

    /// The latest status and list. Never waits on deliveries.
    pub fn snapshot(&self) -> HostSnapshot {
        let mut snapshot = self.sh.snapshot();
        if self.identity_access.is_some() {
            snapshot.status.identity_alias = true;
            let admitted = quick(&self.sh.ep).and_then(|ep| self.usable_endpoint(&ep));
            if let Err(error) = admitted {
                snapshot.status.set_kind(StatusKind::Offline);
                snapshot.status.last_error = Some(error.message);
                snapshot.terminals = None;
            }
        }
        snapshot
    }

    pub(crate) fn access_snapshot(&self) -> HostSnapshot {
        let mut snapshot = self.snapshot();
        if let Some(status) = self.sh.mc.action_targets.direct_status(&snapshot.status) {
            snapshot.status = status;
        } else {
            snapshot.status.set_kind(StatusKind::Offline);
            snapshot.status.config_generation = 0;
            snapshot.status.link_generation = 0;
        }
        snapshot
    }
    /// The pid of the current transport process (ssh), for tests.
    #[doc(hidden)]
    pub fn child_pid(&self) -> Option<u32> {
        Some(self.sh.child_pid.load(Ordering::SeqCst)).filter(|p| *p != 0)
    }

    fn request(&self, msg: ClientMsg, timeout: Duration, w: Waiter) {
        self.request_mapped(msg, timeout, w, |e| e)
    }

    /// [`Self::request`], with `in_flight` applied to the errors of a request that was sent
    /// (its timeout, a lost connection); one that never left keeps its error.
    fn request_mapped(
        &self,
        msg: ClientMsg,
        timeout: Duration,
        w: Waiter,
        in_flight: fn(HostError) -> HostError,
    ) {
        let once = Once::new(w);
        let broker_mutation = self.generation_access.is_some();
        let sent = {
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(l, _)| {
                let o = once.clone();
                l.request(
                    msg,
                    timeout,
                    Box::new(move |r| {
                        o.call(r.map_err(|e| {
                            let e = in_flight(e);
                            if broker_mutation {
                                e.mutation_outcome()
                            } else {
                                e
                            }
                        }))
                    }),
                )
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    fn configured_lifecycle_refusal(&self) -> Option<HostError> {
        self.identity_access.as_ref().map(|_| HostError::invalid(
            "Identity-bound alias access cannot manage the Daemon or Ring; use the explicitly configured Host"))
    }

    pub fn call(&self, method: String, params: Value, w: Waiter) {
        if method.starts_with("daemon.") || method.starts_with("ring.") {
            if let Some(error) = self.configured_lifecycle_refusal() {
                w(Err(error));
                return;
            }
        }
        if self.sh.relay.is_some() && (method.starts_with("daemon.") || method.starts_with("ring."))
        {
            w(Err(HostError::invalid(
                "Relay-only access cannot change Daemon lifecycle or Ring membership",
            )));
            return;
        }
        // An older Daemon would answer "unknown method": refuse with the remedy instead.
        if FILE_TRANSFER_METHODS.contains(&method.as_str()) {
            let lacking = {
                let st = self.sh.lock();
                self.usable_link(&st).is_ok()
                    && !st
                        .status
                        .daemon_capabilities
                        .iter()
                        .any(|c| c == ottiri_protocol::cap::FILE_TRANSFER)
            };
            if lacking {
                w(Err(HostError::invalid(
                    "this Host's ottirid cannot transfer files; upgrade it first",
                )));
                return;
            }
        }
        let timeout = match method.as_str() {
            "save_dropped_file" => SAVE_FILE_TIMEOUT,
            "upload_commit" | "file_stat" => self.sh.mc.long_call_timeout,
            _ => self.sh.mc.call_timeout,
        };
        // A commit sent without an answer (timed out, connection lost) may have published
        // the file or not: say so, so the client checks the target instead of retrying.
        let in_flight: fn(HostError) -> HostError = if method == "upload_commit" {
            |e| match e.code {
                HostErrorCode::Timeout | HostErrorCode::Offline => HostError::new(
                    HostErrorCode::Indeterminate,
                    format!("{UPLOAD_OUTCOME_UNKNOWN}: {}", e.message),
                ),
                _ => e,
            }
        } else {
            |e| e
        };
        self.request_mapped(ClientMsg::Call { method, params }, timeout, w, in_flight);
    }

    pub(crate) fn direct_viewer(&self) -> Uuid {
        self.sh.direct_viewer
    }

    fn register_viewer(
        &self,
        terminal: Uuid,
        key: Uuid,
        sink: Arc<dyn TermSink>,
        opening: bool,
    ) -> Result<
        (
            Arc<crate::attachments::Hub>,
            crate::attachments::Registration,
        ),
        HostError,
    > {
        let mut hubs = self.sh.hubs.lock().unwrap();
        hubs.retain(|_, hub| !hub.empty());
        if !hubs.contains_key(&terminal) && hubs.len() >= 64 {
            return Err(HostError::busy());
        }
        let hub = hubs
            .entry(terminal)
            .or_insert_with(|| crate::attachments::Hub::new(self.sh.mc.replay_budget.clone()))
            .clone();
        let direct = key == self.sh.direct_viewer;
        let sink = if direct {
            crate::ring::broker::queued_sink(sink, self.sh.mc.output_bytes.clone())
        } else {
            sink
        };
        let config = self.sh.ep.lock().unwrap().input_target.config_generation;
        let sh = Arc::downgrade(&self.sh);
        let identity = self.identity_target();
        let resize: crate::attachments::ScopedResize = Box::new(move |cols, rows| {
            let sh = sh
                .upgrade()
                .ok_or_else(|| HostError::offline("Host retired"))?;
            let ep = quick(&sh.ep)?;
            if ep.input_target.config_generation != config
                || identity.is_some_and(|target| {
                    !target.matches(ep.input_target.config_generation, ep.identity)
                })
                || sh.relay.as_ref().is_some_and(|route| !route.authorized())
            {
                return Err(HostError::offline("attachment connection changed"));
            }
            ep.link
                .as_ref()
                .filter(|link| !link.is_closed())
                .ok_or_else(|| HostError::offline("Host offline"))?
                .notify(ClientMsg::TermResize {
                    terminal,
                    cols,
                    rows,
                })?;
            quick(&sh.sizes)?.insert(terminal, (cols, rows));
            Ok(())
        });
        let first = hub.register(
            key,
            sink,
            crate::attachments::ViewerAccess {
                fence: self.attachment_fence(),
                config,
                resize,
                direct,
            },
            opening,
        )?;
        Ok((hub, first))
    }
    fn attachment_fence(&self) -> crate::attachments::Fence {
        let sh = Arc::downgrade(&self.sh);
        let identity = self.identity_target();
        let config = self.sh.ep.lock().unwrap().input_target.config_generation;
        Box::new(move || {
            let Some(sh) = sh.upgrade() else {
                return false;
            };
            let ep = sh.ep.lock().unwrap();
            ep.input_target.config_generation == config
                && ep.link.as_ref().is_some_and(|l| !l.is_closed())
                && identity.is_none_or(|target| {
                    target.matches(ep.input_target.config_generation, ep.identity)
                })
                && sh.relay.as_ref().is_none_or(|route| route.authorized())
        })
    }
    pub(crate) fn access_term_open(
        &self,
        key: Uuid,
        spec: OpenSpec,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<OpenReply, HostError>) + Send>,
    ) {
        let admission = self.sh.facade_lock.lock().unwrap();
        let (hub, registration) = match self.register_viewer(spec.terminal, key, sink, true) {
            Ok(hub) => hub,
            Err(error) => {
                drop(admission);
                w(Err(error));
                return;
            }
        };
        let _ = hub.interaction(key, Some((spec.cols, spec.rows)));
        let terminal = spec.terminal;
        let done = hub.clone();
        self.term_open_slot(
            spec,
            hub,
            Box::new(move |result| {
                done.complete(
                    registration.epoch,
                    result.as_ref().map(|_| None).map_err(Clone::clone),
                );
                if result
                    .as_ref()
                    .is_err_and(|e| e.code != HostErrorCode::Indeterminate)
                    || result
                        .as_ref()
                        .is_ok_and(|r| r.existed && r.terminal.is_some_and(|id| id != terminal))
                {
                    done.remove_current(registration.epoch, key);
                }
                w(result);
            }),
            true,
            Some(admission),
        );
    }
    pub(crate) fn access_term_attach(
        &self,
        key: Uuid,
        terminal: Uuid,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<Option<i32>, HostError>) + Send>,
    ) {
        let admission = self.sh.facade_lock.lock().unwrap();
        let (hub, registration) = match self.register_viewer(terminal, key, sink, false) {
            Ok(result) => result,
            Err(e) => {
                drop(admission);
                w(Err(e));
                return;
            }
        };
        if registration.physical {
            let done = hub.clone();
            self.term_attach_slot(
                terminal,
                hub,
                Box::new(move |result| {
                    // Joining error callbacks may retry before this callback returns.
                    if result.is_err() {
                        done.remove_current(registration.epoch, key);
                    }
                    done.complete(registration.epoch, result.clone());
                    w(result);
                }),
                true,
                Some(admission),
            );
        } else {
            drop(admission);
            let done = hub.clone();
            hub.wait(
                registration.epoch,
                Box::new(move |result| {
                    if result.is_err() {
                        done.remove_current(registration.epoch, key);
                    }
                    w(result);
                }),
            );
        }
    }
    pub(crate) fn access_term_detach(&self, key: Uuid, terminal: Uuid) -> Result<(), HostError> {
        let _admission = self.sh.facade_lock.lock().unwrap();
        let hub = self.sh.hubs.lock().unwrap().get(&terminal).cloned();
        if let Some(hub) = hub {
            let (empty, _) = hub.remove(key);
            if empty {
                self.sh.hubs.lock().unwrap().remove(&terminal);
                let mut st = self.sh.lock();
                // Forgetting an invalid alias's own subscription is local, not permission
                // to notify a different Daemon. Independent Direct access remains valid.
                if self.usable_link(&st).is_ok() {
                    Shared::detach_locked(&mut st, terminal, &self.sh.sizes);
                } else {
                    st.atts.remove(&terminal);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn restore_viewer_size(
        &self,
        key: Uuid,
        terminal: Uuid,
        size: (u16, u16),
        sequence: u64,
    ) {
        if let Some(hub) = self.sh.hubs.lock().unwrap().get(&terminal).cloned() {
            hub.restore_viewer_size(key, size, sequence);
        }
    }
    pub(crate) fn access_term_input(
        &self,
        key: Uuid,
        terminal: Uuid,
        data: String,
        observed: Option<Uuid>,
        typed: Option<Stroke>,
        target: Option<InputTarget>,
    ) -> Result<u64, HostError> {
        let hub = self.sh.hubs.lock().unwrap().get(&terminal).cloned();
        let dispatch = |size: Option<(u16, u16)>, config: Option<u64>| {
            let ep = quick(&self.sh.ep)?;
            let target = target
                .map(|target| {
                    if key == self.sh.direct_viewer {
                        self.sh
                            .mc
                            .action_targets
                            .direct(&self.sh.id, target, ep.input_target)
                    } else {
                        Ok(target)
                    }
                })
                .transpose()?;
            if target.is_some_and(|target| target != ep.input_target)
                || config.is_some_and(|config| config != ep.input_target.config_generation)
            {
                return Err(HostError::offline("the input connection changed"));
            }
            let link = self.typing_endpoint(&ep)?;
            if let Some((cols, rows)) = size {
                link.notify(ClientMsg::TermResize {
                    terminal,
                    cols,
                    rows,
                })?;
                quick(&self.sh.sizes)?.insert(terminal, (cols, rows));
            }
            link.notify(ClientMsg::TermInput {
                terminal,
                data,
                handled_completion_id: observed.filter(|_| ep.completion_attention),
                typed,
            })
        };
        if let Some(hub) = hub {
            hub.perform(key, None, dispatch)
        } else {
            dispatch(None, None).map(|_| crate::attachments::interaction())
        }
    }
    pub(crate) fn access_term_resize(
        &self,
        key: Uuid,
        terminal: Uuid,
        cols: u16,
        rows: u16,
    ) -> Result<u64, HostError> {
        let hub = self.sh.hubs.lock().unwrap().get(&terminal).cloned();
        let dispatch = |_: Option<(u16, u16)>, config: Option<u64>| {
            let ep = quick(&self.sh.ep)?;
            if config.is_some_and(|config| config != ep.input_target.config_generation) {
                return Err(HostError::offline("the resize connection changed"));
            }
            self.usable_endpoint(&ep)?.notify(ClientMsg::TermResize {
                terminal,
                cols,
                rows,
            })?;
            quick(&self.sh.sizes)?.insert(terminal, (cols, rows));
            Ok(())
        };
        if let Some(hub) = hub {
            hub.perform(key, Some((cols, rows)), dispatch)
        } else {
            dispatch(None, None).map(|_| crate::attachments::interaction())
        }
    }

    /// `term.open`, then `term.attach` with `sink` installed first. Answers the open's reply.
    ///
    /// `spec.adopt_existing` is the caller's wish; it is sent only to a Daemon with capability
    /// `term.open-existing` (an older one answers just the pid). When the Daemon answers that
    /// another Terminal already runs the session (`existed`), the attach to the requested UUID
    /// fails by design: its sink and size are dropped and the owner's id is answered.
    pub fn term_open(
        &self,
        spec: OpenSpec,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<OpenReply, HostError>) + Send>,
    ) {
        self.term_open_slot(spec, sink, w, false, None);
    }

    fn term_open_slot(
        &self,
        spec: OpenSpec,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<OpenReply, HostError>) + Send>,
        shared: bool,
        admission: Option<MutexGuard<'_, ()>>,
    ) {
        let once = Once::new(w);
        let t = spec.terminal;
        let size = (spec.cols, spec.rows);
        // Both replies are joined; the second one to finish answers.
        let joined: Joined = Arc::new(Mutex::new((0, None)));
        let broker_mutation = self.generation_access.is_some();
        let finish = {
            let once = once.clone();
            let sh = Arc::downgrade(&self.sh);
            let identity = self.identity_target();
            move |open: Option<Reply>, attach: Reply| {
                let open = open.map(|r| {
                    r.map_err(|e| {
                        if broker_mutation {
                            e.mutation_outcome()
                        } else {
                            e
                        }
                    })
                    .map(|v| open_reply(&v))
                });
                let attach = attach.map_err(|e| {
                    if broker_mutation {
                        e.mutation_outcome()
                    } else {
                        e
                    }
                });
                let r = match (open, attach) {
                    // Another Terminal runs the session: nothing listens on `t`.
                    (Some(Ok(o)), _) if o.existed && o.terminal.is_some_and(|o| o != t) => {
                        if let Some(sh) = sh.upgrade() {
                            let mut st = sh.lock();
                            if identity.is_none_or(|target| {
                                target.matches(st.status.config_generation, st.identity)
                            }) {
                                Shared::detach_locked(&mut st, t, &sh.sizes);
                                sh.sizes.lock().unwrap().remove(&t);
                            }
                        }
                        Ok(o)
                    }
                    (Some(Err(e)), _) | (_, Err(e)) => Err(e),
                    (Some(Ok(o)), Ok(_)) => Ok(o),
                    (None, Ok(_)) => Ok(OpenReply::default()),
                };
                once.call(r);
            }
        };
        let finish = Arc::new(Mutex::new(Some(finish)));
        let on_attach = {
            let (j2, f2) = (joined.clone(), finish.clone());
            Arc::new(move |r: Reply| {
                let mut j = j2.lock().unwrap();
                j.0 += 1;
                if j.0 == 2 {
                    let open = j.1.take();
                    drop(j);
                    if let Some(f) = f2.lock().unwrap().take() {
                        f(open, r);
                    }
                } else {
                    j.1 = Some(r);
                }
            })
        };
        let timeout = self.sh.mc.term_timeout;
        let mut spec = spec;
        let sent = {
            let mut st = self.sh.lock();
            self.usable_link(&st).and_then(|(link, gen)| {
                let caps = &st.status.daemon_capabilities;
                spec.adopt_existing &= caps.iter().any(|c| c == OPEN_EXISTING_CAPABILITY);
                let (j1, f1) = (joined.clone(), finish.clone());
                let w_open: Waiter = Box::new(move |r| {
                    let mut j = j1.lock().unwrap();
                    j.0 += 1;
                    if j.0 == 2 {
                        let attach = j.1.take().unwrap_or(Ok(Value::Null));
                        drop(j);
                        if let Some(f) = f1.lock().unwrap().take() {
                            f(Some(r), attach);
                        }
                    } else {
                        j.1 = Some(r);
                    }
                });
                link.request(ClientMsg::TermOpen { spec }, timeout, w_open)?;
                self.sh.sizes.lock().unwrap().insert(t, size);
                let a = on_attach.clone();
                let done: Callback<Reply> = Box::new(move |r| a(r));
                // If this fails, the open still runs: its answer decides (an adopted owner,
                // or the Terminal shows up in the list), so the failure joins it below,
                // outside the lock.
                Ok(self
                    .sh
                    .begin_attach(
                        &mut st,
                        (&link, gen),
                        (t, sink),
                        if shared { None } else { self.identity_target() },
                        done,
                    )
                    .err())
            })
        };
        drop(admission);
        match sent {
            Err(e) => once.call(Err(e)),
            Ok(Some(e)) => on_attach(Err(e)),
            Ok(None) => {}
        }
    }

    /// Attach `sink` to an existing Terminal (replacing any earlier sink once the reply
    /// arrives). Answers the Terminal's exit code, if it already ended.
    pub fn term_attach(
        &self,
        t: Uuid,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<Option<i32>, HostError>) + Send>,
    ) {
        self.term_attach_slot(t, sink, w, false, None);
    }

    fn term_attach_slot(
        &self,
        t: Uuid,
        sink: Arc<dyn TermSink>,
        w: Box<dyn FnOnce(Result<Option<i32>, HostError>) + Send>,
        shared: bool,
        admission: Option<MutexGuard<'_, ()>>,
    ) {
        let once = Once::new(w);
        let o = once.clone();
        let done: Callback<Reply> = Box::new(move |r| {
            o.call(r.map(|v| v.get("exitCode").and_then(Value::as_i64).map(|c| c as i32)))
        });
        let sent = {
            let mut st = self.sh.lock();
            self.usable_link(&st).and_then(|(link, gen)| {
                self.sh.begin_attach(
                    &mut st,
                    (&link, gen),
                    (t, sink),
                    if shared { None } else { self.identity_target() },
                    done,
                )
            })
        };
        drop(admission);
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    /// Forget the sink. Independent configured access can detach offline; an alias must
    /// still prove its current identity before changing shared attachments or notifying.
    pub fn term_detach(&self, t: Uuid) -> Result<(), HostError> {
        let mut st = self.sh.lock();
        if self.identity_access.is_some() {
            self.usable_link(&st)?;
        }
        Shared::detach_locked(&mut st, t, &self.sh.sizes);
        Ok(())
    }

    /// Sync paths check identity and enqueue under the same Endpoint lock that Link
    /// changes/proof observations update. They never wait for a sink's Host State lock.
    pub fn term_input(
        &self,
        t: Uuid,
        data: String,
        observed: Option<Uuid>,
        typed: Option<Stroke>,
        target: Option<InputTarget>,
    ) -> Result<(), HostError> {
        let ep = quick(&self.sh.ep)?;
        if target.is_some_and(|target| target != ep.input_target) {
            return Err(HostError::offline("the input connection changed"));
        }
        self.typing_endpoint(&ep)?.notify(ClientMsg::TermInput {
            terminal: t,
            data,
            handled_completion_id: observed.filter(|_| ep.completion_attention),
            typed,
        })
    }

    /// The size is remembered offline for independent configured access, never from a
    /// refused identity-bound alias that could otherwise resize a different Daemon later.
    pub fn term_resize(&self, t: Uuid, cols: u16, rows: u16) -> Result<(), HostError> {
        if self.identity_access.is_none() {
            quick(&self.sh.sizes)?.insert(t, (cols, rows));
        }
        let ep = quick(&self.sh.ep)?;
        let link = self.usable_endpoint(&ep)?;
        if self.identity_access.is_some() {
            quick(&self.sh.sizes)?.insert(t, (cols, rows));
        }
        link.notify(ClientMsg::TermResize {
            terminal: t,
            cols,
            rows,
        })
    }

    /// `term.attended`: the Terminals a person attends on Desktop process `attendant`, as
    /// a lease of `ttl_ms` on the current link (an empty set ends it). A notice: the Daemon
    /// does not answer. Refused without sending anything when the Daemon of the current link
    /// does not advertise the capability; a new link starts without a lease, so the caller
    /// reports again after a reconnect.
    pub fn term_attended(
        &self,
        attendant: Uuid,
        terminals: Vec<Uuid>,
        ttl_ms: u64,
    ) -> Result<(), HostError> {
        let ep = quick(&self.sh.ep)?;
        let link = self.usable_endpoint(&ep)?;
        if !ep.attended {
            return Err(HostError::invalid(ATTENDED_UNSUPPORTED));
        }
        link.notify(ClientMsg::TermAttended {
            terminals,
            ttl_ms,
            attendant,
        })
    }

    pub fn term_close(&self, t: Uuid, w: Waiter) {
        self.request(
            ClientMsg::TermClose { terminal: t },
            self.sh.mc.term_timeout,
            w,
        );
    }

    pub fn term_end_persistent(&self, terminal: Uuid, w: Waiter) {
        self.gated(
            ClientMsg::TermEndPersistent { terminal },
            &[ottiri_protocol::cap::TERM_PERSISTENT],
            NOT_PERSISTENT,
            None,
            w,
        );
    }

    /// Answer the agent's Permission Prompt `prompt` with its option `option`. The Daemon
    /// refuses when that prompt is no longer the one shown.
    pub fn term_answer(&self, terminal: Uuid, prompt: u64, option: u32, w: Waiter) {
        self.gated(
            ClientMsg::TermAnswer {
                terminal,
                prompt,
                option,
            },
            &[ottiri_protocol::cap::AGENT_PROMPT],
            "this Daemon does not take answers to prompts; answer in the terminal",
            None,
            w,
        );
    }

    /// `notice.seen`: the user saw notice `notice` of `terminal`; `done`: what it needed is dealt
    /// with. It can be said again, and late.
    pub fn notice_seen(&self, terminal: Uuid, notice: Uuid, done: bool, w: Waiter) {
        self.gated(
            ClientMsg::NoticeSeen {
                terminal,
                notice,
                done,
            },
            &[ottiri_protocol::cap::NOTICE],
            "this Daemon does not keep notices",
            None,
            w,
        );
    }

    /// Stop the turn of the agent in `terminal` whose working status is stamped `status_at_ms`.
    /// The Daemon refuses when the agent is not at that any more.
    pub fn term_stop(&self, terminal: Uuid, status_at_ms: u64, w: Waiter) {
        self.gated(
            ClientMsg::TermStop {
                terminal,
                status_at_ms,
            },
            &[ottiri_protocol::cap::TERM_STOP],
            "this Daemon does not stop an agent; stop it in the terminal",
            None,
            w,
        );
    }

    /// The skills and own commands that the agent in `terminal` offers, as a list of
    /// [`ottiri_protocol::msg::AgentCommand`].
    pub fn term_commands(&self, terminal: Uuid, w: Waiter) {
        self.gated(
            ClientMsg::TermCommands { terminal },
            &[ottiri_protocol::cap::TERM_COMMANDS],
            "this Daemon does not list the skills of an agent",
            None,
            w,
        );
    }

    /// How much of what the view `writer` typed has arrived, as
    /// [`ottiri_protocol::typing::Arrived`].
    pub fn term_typed(&self, terminal: Uuid, writer: Uuid, w: Waiter) {
        self.gated(
            ClientMsg::TermTyped { terminal, writer },
            &[ottiri_protocol::cap::TYPED],
            "this Daemon does not count what is typed",
            None,
            w,
        );
    }

    /// Follow the conversation of agent Terminal `terminal` as `follower`: `sink` gets its
    /// newest page and then what is added, until [`Self::conversation_unfollow`] or
    /// [`crate::ConversationSink::ended`]. `w` hears once whether that worked.
    pub fn conversation_follow(
        &self,
        terminal: Uuid,
        follower: Uuid,
        sink: Arc<dyn crate::ConversationSink>,
        w: Waiter,
    ) {
        let once = Once::new(w);
        let sent = {
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(link, gen)| {
                if !has_capability(&st, ottiri_protocol::cap::SESSION_STREAM) {
                    return Err(HostError::invalid(crate::conversation::UNSUPPORTED));
                }
                self.sh.followers.lock().unwrap().add(
                    terminal,
                    follower,
                    crate::conversation::Follower {
                        sink,
                        target: self.identity_target(),
                    },
                );
                let (sh, o) = (Arc::downgrade(&self.sh), once.clone());
                let sent = link.request(
                    ClientMsg::SessionSubscribe {
                        terminal,
                        limit: None,
                    },
                    self.sh.mc.term_timeout,
                    // On the reader thread, so before any `session.append` of this page.
                    Box::new(move |reply| {
                        let Some(sh) = sh.upgrade() else { return };
                        // A refusal leaves the subscription of the others as it was.
                        let refused = matches!(&reply, Err(e) if e.code == HostErrorCode::Remote);
                        let page = reply.and_then(|v| {
                            serde_json::from_value::<ottiri_protocol::msg::SessionPage>(v)
                                .map_err(crate::conversation::unreadable)
                        });
                        o.call(match page {
                            Ok(page) => {
                                sh.converse(gen, terminal, &page.into());
                                Ok(Value::Null)
                            }
                            Err(e) => {
                                let st = sh.lock();
                                let mut followers = sh.followers.lock().unwrap();
                                let mut last = followers.remove(terminal, follower);
                                if !refused && st.gen == gen {
                                    // The Host may have subscribed all the same, in a
                                    // generation whose first page nobody here has.
                                    followers.end_one(terminal);
                                    last = true;
                                }
                                drop(followers);
                                if last {
                                    Shared::unsubscribe(&st, terminal);
                                }
                                drop(st);
                                Err(e)
                            }
                        });
                    }),
                );
                if sent.is_err() {
                    self.sh.followers.lock().unwrap().remove(terminal, follower);
                }
                sent
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    pub fn conversation_unfollow(&self, terminal: Uuid, follower: Uuid) {
        let st = self.sh.lock();
        let last = self.sh.followers.lock().unwrap().remove(terminal, follower);
        if last {
            Shared::unsubscribe(&st, terminal);
        }
    }

    /// An older [`ottiri_protocol::msg::SessionPage`] of generation `gen`, as JSON.
    pub fn conversation_page(&self, terminal: Uuid, gen: u64, before: u64, w: Waiter) {
        self.gated(
            ClientMsg::SessionPage {
                terminal,
                gen,
                before,
                limit: Some(ottiri_protocol::msg::CHAT_PAGE_MAX),
            },
            &[ottiri_protocol::cap::SESSION_STREAM],
            crate::conversation::UNSUPPORTED,
            None,
            w,
        );
    }

    /// `term.submit`: hand `text` to the agent as reply `reply`; answers its state. An error
    /// other than `indeterminate` means that nothing will be typed. After an
    /// `indeterminate` one, ask [`Self::reply_status`] about the same id.
    pub fn reply_submit(
        &self,
        terminal: Uuid,
        reply: Uuid,
        text: String,
        handled: Option<Uuid>,
        w: Waiter,
    ) {
        // As in `typing_endpoint`. The text stays with the person.
        if self.sh.lock().status.interrupted {
            return w(Err(HostError::offline("the Host does not answer")));
        }
        self.gated_mapped(
            ClientMsg::TermSubmit {
                terminal,
                reply,
                text,
                files: Vec::new(),
                handled_completion_id: handled,
            },
            &[ottiri_protocol::cap::TERM_SUBMIT],
            crate::conversation::REPLIES_UNSUPPORTED,
            None,
            w,
            HostError::mutation_outcome,
        );
    }

    /// The states of `replies` the Host knows, as
    /// [`ottiri_protocol::msg::ReplyStatusEntry`]s.
    pub fn reply_status(&self, terminal: Uuid, replies: Vec<Uuid>, w: Waiter) {
        self.gated(
            ClientMsg::TermSubmitStatus { terminal, replies },
            &[ottiri_protocol::cap::TERM_SUBMIT],
            crate::conversation::REPLIES_UNSUPPORTED,
            None,
            w,
        );
    }

    /// Take `reply` back while it still waits; answers its state after that.
    pub fn reply_cancel(&self, terminal: Uuid, reply: Uuid, w: Waiter) {
        self.gated(
            ClientMsg::TermSubmitCancel { terminal, reply },
            &[ottiri_protocol::cap::TERM_SUBMIT],
            crate::conversation::REPLIES_UNSUPPORTED,
            None,
            w,
        );
    }

    pub fn term_update(
        &self,
        t: Uuid,
        session_id: Option<String>,
        meta: Option<Map<String, Value>>,
        w: Waiter,
    ) {
        let custom = meta
            .as_ref()
            .is_some_and(|m| m.contains_key(ottiri_protocol::terminal_meta::CUSTOM_TITLE_KEY));
        let marked = meta
            .as_ref()
            .is_some_and(|m| m.contains_key(ottiri_protocol::terminal_meta::PERSISTENT_KEY));
        let msg = ClientMsg::TermUpdate {
            terminal: t,
            session_id,
            meta,
        };
        let moved = match &msg {
            ClientMsg::TermUpdate { meta, .. } => meta
                .as_ref()
                .is_some_and(|m| m.contains_key(ottiri_protocol::projects::META)),
            _ => false,
        };
        let role = match &msg {
            ClientMsg::TermUpdate { meta, .. } => meta
                .as_ref()
                .is_some_and(|m| m.contains_key(ottiri_protocol::roles::META)),
            _ => false,
        };
        if role {
            let needs = &[ottiri_protocol::cap::ROLES];
            let why = "this Host does not know roles; update it first";
            self.gated(msg, needs, why, None, w);
        } else if moved {
            let needs = &[ottiri_protocol::cap::PROJECTS];
            let why = "this Host does not know projects; update it first";
            self.gated(msg, needs, why, None, w);
        } else if marked {
            let needs = &[ottiri_protocol::cap::TERM_PERSISTENT];
            self.gated(msg, needs, NOT_PERSISTENT, None, w);
        } else if custom {
            self.gated(
                msg,
                &[ottiri_protocol::cap::TERM_CUSTOM_TITLE],
                "this Daemon does not support custom Tab names; update it first",
                None,
                w,
            );
        } else {
            self.request(msg, self.sh.mc.term_timeout, w);
        }
    }

    /// `term.relaunch`: restart the Terminal with `skipPermissions` set to `skip` and its
    /// Startup Parameters replaced by `startup_parameters` (each `None`: keep the
    /// Terminal's). Answers the pid now running it. Refused without sending anything when
    /// the Daemon of the current link does not advertise the `term.relaunch` capability.
    pub fn term_relaunch(
        &self,
        t: Uuid,
        skip: Option<bool>,
        startup_parameters: Option<Vec<String>>,
        w: Box<dyn FnOnce(Result<Option<u32>, HostError>) + Send>,
    ) {
        let once = Once::new(w);
        let broker_mutation = self.generation_access.is_some();
        let sent = {
            // The capability and the link are checked and used under one lock: `adopt`
            // replaces both together.
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(l, _)| {
                if !st
                    .status
                    .daemon_capabilities
                    .iter()
                    .any(|c| c == RELAUNCH_CAPABILITY)
                {
                    return Err(HostError::invalid(
                        "this Host's ottirid cannot restart terminals; upgrade it first",
                    ));
                }
                let o = once.clone();
                l.request(
                    ClientMsg::TermRelaunch {
                        terminal: t,
                        skip_permissions: skip,
                        startup_parameters: startup_parameters.clone(),
                    },
                    self.sh.mc.term_timeout,
                    Box::new(move |r: Reply| {
                        o.call(
                            r.map_err(|e| {
                                if broker_mutation {
                                    e.mutation_outcome()
                                } else {
                                    e
                                }
                            })
                            .map(|v| opt_u32(&v, "pid")),
                        )
                    }),
                )
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    /// `term.rights`: change Terminal `t`'s rights as a person on this Desktop.
    /// Answers its rights after the change. Refused without sending anything when the
    /// Daemon of the current link does not advertise `agent.control`
    /// ([`crate::errors::RIGHTS_UNSUPPORTED`]). The Daemon's refusals come back as
    /// [`HostErrorCode::Remote`] with its `<code>: <message>` text
    /// ([`crate::RightsError::from_host`] reads them).
    pub fn term_rights(
        &self,
        t: Uuid,
        change: ottiri_protocol::agent_control::RightsChange,
        w: Box<
            dyn FnOnce(Result<ottiri_protocol::agent_control::TerminalRights, HostError>) + Send,
        >,
    ) {
        let once = Once::new(w);
        let broker_mutation = self.generation_access.is_some();
        let sent = {
            // The capability and the link are checked and used under one lock: `adopt`
            // replaces both together.
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(l, _)| {
                if !st
                    .status
                    .daemon_capabilities
                    .iter()
                    .any(|c| c == ottiri_protocol::cap::AGENT_CONTROL)
                {
                    return Err(HostError::invalid(format!(
                        "{}: this Host's ottirid has no agent control; update it first",
                        crate::errors::RIGHTS_UNSUPPORTED
                    )));
                }
                let o = once.clone();
                // A grant of a removal is answered after the removal.
                let timeout = match change {
                    ottiri_protocol::agent_control::RightsChange::Grant { .. } => {
                        self.sh.mc.term_timeout.max(GRANT_TIMEOUT)
                    }
                    _ => self.sh.mc.term_timeout,
                };
                l.request(
                    ClientMsg::TermRights {
                        terminal: t,
                        change: change.clone(),
                    },
                    timeout,
                    Box::new(move |r: Reply| {
                        o.call(
                            r.map_err(|e| {
                                if broker_mutation {
                                    e.mutation_outcome()
                                } else {
                                    e.lost_after_send()
                                }
                            })
                            .and_then(|v| {
                                serde_json::from_value(v).map_err(|e| {
                                    HostError::remote(format!(
                                        "the Daemon's rights answer is unreadable: {e}"
                                    ))
                                })
                            }),
                        )
                    }),
                )
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    /// `ring.control`: Control across Hosts as this Host knows it, sent as the
    /// person on this Desktop. Answers the Daemon's JSON (`ControlAnswer` for `set` /
    /// `remove`, `ControlHolders` for `list`). Refused without sending anything when the
    /// Daemon does not advertise `agent.peer` ([`crate::errors::RIGHTS_UNSUPPORTED`]); a
    /// connection lost after sending is `indeterminate`, like [`Self::term_rights`].
    pub fn ring_control(
        &self,
        change: ottiri_protocol::peer::ControlChange,
        w: Box<dyn FnOnce(Result<Value, HostError>) + Send>,
    ) {
        let once = Once::new(w);
        let broker_mutation = self.generation_access.is_some();
        let sent = {
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(l, _)| {
                if !st
                    .status
                    .daemon_capabilities
                    .iter()
                    .any(|c| c == ottiri_protocol::cap::AGENT_PEER)
                {
                    return Err(HostError::invalid(format!(
                        "{}: this Host's ottirid has no rights across Hosts; update it first",
                        crate::errors::RIGHTS_UNSUPPORTED
                    )));
                }
                let o = once.clone();
                l.request(
                    ClientMsg::RingControl {
                        change: change.clone(),
                    },
                    self.sh.mc.term_timeout,
                    Box::new(move |r: Reply| {
                        o.call(r.map_err(|e| {
                            if broker_mutation {
                                e.mutation_outcome()
                            } else {
                                e.lost_after_send()
                            }
                        }))
                    }),
                )
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    /// `term.rights.read`: Terminal `terminal`'s rights as its Daemon holds them now
    /// ([`ottiri_protocol::peer::RightsRead`], read under its registry lock: the proof a
    /// person's change across Hosts is decided on). Gated on `term.rights.read`; a Daemon
    /// without it is refused before anything is sent (`update-needed`). A read changes
    /// nothing, so a lost answer stays a plain error.
    pub fn term_rights_read(
        &self,
        terminal: Uuid,
        w: Box<dyn FnOnce(Result<Value, HostError>) + Send>,
    ) {
        let once = Once::new(w);
        let sent = {
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(l, _)| {
                if !st
                    .status
                    .daemon_capabilities
                    .iter()
                    .any(|c| c == ottiri_protocol::cap::TERM_RIGHTS_READ)
                {
                    return Err(HostError::invalid(format!(
                        "{}: this Host's ottirid cannot report rights authoritatively; update it first",
                        crate::errors::RIGHTS_UNSUPPORTED
                    )));
                }
                let o = once.clone();
                l.request(
                    ClientMsg::TermRightsRead { terminal },
                    self.sh.mc.term_timeout,
                    Box::new(move |r: Reply| o.call(r)),
                )
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    /// `term.control.removed` (final review): a removal of Control across Hosts that
    /// this Host owed Host `host` was delivered there. Sent only to a Daemon that lists
    /// `term.control.debt` (`update-needed` otherwise). Answers `{"cleared": bool}`.
    pub fn term_control_removed(
        &self,
        terminal: Uuid,
        host: String,
        generation: u64,
        w: Box<dyn FnOnce(Result<Value, HostError>) + Send>,
    ) {
        self.gated(
            ClientMsg::TermControlRemoved {
                terminal,
                host,
                generation,
            },
            &[ottiri_protocol::cap::TERM_CONTROL_DEBT],
            &format!(
                "{}: this Host's ottirid cannot keep Control removals across Hosts; update it first",
                crate::errors::RIGHTS_UNSUPPORTED
            ),
            None,
            w,
        );
    }

    /// `term.control.sent`: before this Host's Control generation of
    /// `terminal` is sent to Host `host`, this Host checks Control is on at exactly that
    /// generation and `host` is a member it owes removals to. Gated like
    /// [`Self::term_control_removed`].
    pub fn term_control_sent(
        &self,
        terminal: Uuid,
        host: String,
        generation: u64,
        w: Box<dyn FnOnce(Result<Value, HostError>) + Send>,
    ) {
        self.gated(
            ClientMsg::TermControlSent {
                terminal,
                host,
                generation,
            },
            &[ottiri_protocol::cap::TERM_CONTROL_DEBT],
            &format!(
                "{}: this Host's ottirid cannot keep Control removals across Hosts; update it first",
                crate::errors::RIGHTS_UNSUPPORTED
            ),
            None,
            w,
        );
    }

    /// `desktop.origin`: whether local process `pid` runs inside one of this
    /// Host's Terminals. Answers `Ok(true)`/`Ok(false)`; an error when it cannot be told or
    /// the Daemon has no agent control. Asked of the local Host only, by the Host broker.
    pub fn desktop_origin(&self, pid: u32, w: Box<dyn FnOnce(Result<bool, HostError>) + Send>) {
        self.gated(
            ClientMsg::DesktopOrigin { pid },
            &[ottiri_protocol::cap::AGENT_CONTROL],
            crate::errors::RIGHTS_UNSUPPORTED,
            None,
            Box::new(move |r| {
                w(r.and_then(|v| {
                    v.get("inTerminal").and_then(Value::as_bool).ok_or_else(|| {
                        HostError::remote("the Daemon's origin answer is unreadable")
                    })
                }))
            }),
        );
    }

    /// A request sent only when the Daemon of the current link advertises every one of
    /// `capabilities`; refused with `refusal` without sending anything otherwise. With
    /// `link_gen`, only on that link generation (the connection the caller saw): after a
    /// reconnect it is refused as offline, unsent.
    fn gated(
        &self,
        msg: ClientMsg,
        capabilities: &[&str],
        refusal: &str,
        link_gen: Option<u64>,
        w: Waiter,
    ) {
        self.gated_mapped(msg, capabilities, refusal, link_gen, w, |e| e);
    }

    /// [`Self::gated`], with `in_flight` applied to the errors of a request that was sent.
    fn gated_mapped(
        &self,
        msg: ClientMsg,
        capabilities: &[&str],
        refusal: &str,
        link_gen: Option<u64>,
        w: Waiter,
        in_flight: fn(HostError) -> HostError,
    ) {
        let once = Once::new(w);
        let broker_mutation = self.generation_access.is_some();
        let sent = {
            // The capability, the generation and the link are checked and used under one
            // lock: `adopt` replaces them together.
            let st = self.sh.lock();
            self.usable_link(&st).and_then(|(l, gen)| {
                if link_gen.is_some_and(|g| g != gen) {
                    return Err(HostError::offline(format!("{} reconnected", st.cfg.name)));
                }
                if !capabilities.iter().all(|c| has_capability(&st, c)) {
                    return Err(HostError::invalid(refusal));
                }
                let o = once.clone();
                l.request(
                    msg,
                    self.sh.mc.term_timeout,
                    Box::new(move |r| {
                        o.call(r.map_err(|e| {
                            let e = in_flight(e);
                            if broker_mutation {
                                e.mutation_outcome()
                            } else {
                                e
                            }
                        }))
                    }),
                )
            })
        };
        if let Err(e) = sent {
            once.call(Err(e));
        }
    }

    /// `ring.identity`: the Host's Ring keys, name and membership, on link generation
    /// `link_gen` only ([`HostStatus::link_generation`]). Refused without sending anything
    /// when the Daemon does not advertise the `ring` capability.
    pub fn ring_identity(&self, link_gen: u64, w: Waiter) {
        self.gated(
            ClientMsg::RingIdentity,
            &[RING_CAPABILITY],
            RING_REFUSED,
            Some(link_gen),
            Box::new({
                let sh = self.sh.clone();
                move |reply| {
                    // Identity contradictions are routing evidence, not enrollment results.
                    // Record before a caller can reject the answer.
                    if let Ok(value) = &reply {
                        if let Ok(identity) = crate::ring::LocalIdentity::from_json(value) {
                            sh.observe_identity(link_gen, identity.sign_key);
                        }
                    }
                    w(reply);
                }
            }),
        );
    }

    /// The generation of the newest link: it grows with each connection attempt.
    pub fn link_generation(&self) -> u64 {
        self.sh.lock().gen
    }

    /// Retry now instead of waiting out the backoff. Never waits on `State`.
    /// A person has a terminal of this Host in view for the next `ttl`: a connection that goes
    /// silent is noticed within seconds.
    pub fn watch(&self, ttl: Duration) {
        *self.sh.watched.lock().unwrap() = Some(Instant::now() + ttl);
    }

    pub fn kick(&self) {
        self.sh.check.store(true, Ordering::SeqCst);
        self.sh.kick.store(true, Ordering::SeqCst);
        if let Ok(_st) = self.sh.st.try_lock() {
            self.sh.cv.notify_all();
        }
    }
}

/// How long a `term.rights` grant may take: a removal's is answered once the Desktop removed
/// the device, which the Daemon waits up to 45 s for.
pub(crate) const GRANT_TIMEOUT: Duration = Duration::from_secs(60);
/// Ring operations held before adoption, and nonces open at once, per link.
const RING_PENDING_MAX: usize = 8;
const RING_NONCES_MAX: usize = 16;

#[cfg(test)]
#[path = "handle_properties.rs"]
mod properties;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::OnceLock;

    use crate::link::testpeer::*;
    use crate::manager::tests::{test_config, NullObserver};
    use ottiri_core::launch::LaunchSpec;
    use ottiri_protocol::msg::{Hello, ProtocolRange, ServerMsg};
    use serde_json::json;
    use std::sync::mpsc;

    #[derive(Default)]
    pub struct VecSink {
        pub data: Mutex<Vec<u8>>,
        pub exits: Mutex<Vec<(i32, u64)>>,
        pub sizes: Mutex<Vec<(u16, u16)>>,
        pub gone: std::sync::atomic::AtomicBool,
    }

    impl TermSink for VecSink {
        fn data(&self, b: &[u8]) -> bool {
            if self.gone.load(std::sync::atomic::Ordering::SeqCst) {
                return false;
            }
            self.data.lock().unwrap().extend_from_slice(b);
            true
        }
        fn exit(&self, code: i32, bytes: u64) {
            self.exits.lock().unwrap().push((code, bytes));
        }
        fn size(&self, cols: u16, rows: u16) {
            self.sizes.lock().unwrap().push((cols, rows));
        }
    }

    impl VecSink {
        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.data.lock().unwrap()).into_owned()
        }
        pub fn wait_text(&self, needle: &str) -> String {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let t = self.text();
                if t.contains(needle) {
                    return t;
                }
                assert!(Instant::now() < deadline, "no {needle:?} in {t:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    pub fn info(t: Uuid) -> TerminalInfo {
        TerminalInfo {
            notices: Vec::new(),
            waits_for: None,
            rights: None,
            completion_attention: None,
            terminal: t,
            spec: LaunchSpec::default(),
            meta: Default::default(),
            created_at_ms: 1,
            pid: Some(2),
            exit_code: None,
            agent_status: None,
            background: None,
            status_at_ms: None,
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
        }
    }

    pub(super) fn shared() -> Arc<Shared> {
        shared_with(|_| {})
    }

    pub(crate) fn shared_with(tweak: impl FnOnce(&mut ManagerConfig)) -> Arc<Shared> {
        let mut mc = test_config(Arc::new(NullObserver));
        tweak(&mut mc);
        let mc = Arc::new(mc);
        Arc::new(Shared::new(
            crate::config::test_host("h_ab12cd34", "x"),
            mc,
            1,
        ))
    }

    /// What the supervisor does for one connection, over a scripted peer whose first list
    /// is `list`.
    fn connect(sh: &Arc<Shared>, list: Vec<TerminalInfo>) -> (Peer, Arc<Link>, u64) {
        let (p, l, g, left) = connect_with(sh, list, crate::link::LinkLimits::default());
        assert_eq!(left, 0);
        (p, l, g)
    }

    fn connect_with(
        sh: &Arc<Shared>,
        list: Vec<TerminalInfo>,
        limits: crate::link::LinkLimits,
    ) -> (Peer, Arc<Link>, u64, usize) {
        connect_full(sh, list, limits, &[])
    }

    /// [`connect`] to a Daemon advertising `caps`, adopted the way the supervisor does.
    /// [`connect`] to a Daemon that serves the file-transfer methods.
    fn connect_files(sh: &Arc<Shared>) -> (Peer, Arc<Link>, u64) {
        let (p, l, g, _) = connect_full(
            sh,
            vec![],
            crate::link::LinkLimits::default(),
            &[ottiri_protocol::cap::FILE_TRANSFER],
        );
        (p, l, g)
    }

    pub(crate) fn connect_capable(
        sh: &Arc<Shared>,
        list: Vec<TerminalInfo>,
        caps: &[&str],
    ) -> Peer {
        connect_full(sh, list, crate::link::LinkLimits::default(), caps).0
    }

    pub(crate) fn connect_full(
        sh: &Arc<Shared>,
        list: Vec<TerminalInfo>,
        limits: crate::link::LinkLimits,
        caps: &[&str],
    ) -> (Peer, Arc<Link>, u64, usize) {
        let (io, mut peer) = pair();
        let caps: Vec<String> = caps.iter().map(|c| c.to_string()).collect();
        let mut b = msg_frame(&ServerMsg::Hello(Hello {
            protocol: ProtocolRange { min: 1, max: 1 },
            version: "1.5.0".into(),
            capabilities: caps.clone(),
            build: None,
        }));
        b.extend(terminals_frame(list));
        peer.write(&b);
        let gen = sh.begin_link(None);
        let (link, _, _) = Link::establish_with(
            io,
            ProtocolRange { min: 1, max: 1 },
            "1.5.0",
            sh.events(gen),
            Duration::from_secs(5),
            limits,
        )
        .unwrap();
        assert!(sh.wait_first_list(gen, Duration::from_secs(5)));
        let left = sh
            .adopt(gen, &link, |st| {
                st.status.set_kind(StatusKind::Connected);
                st.status.daemon_capabilities = caps;
            })
            .expect("adopted");
        peer.expect("hello");
        (peer, link, gen, left)
    }

    pub(super) fn handle(sh: &Arc<Shared>) -> HostHandle {
        HostHandle {
            sh: sh.clone(),
            identity_access: None,
            generation_access: None,
            run: Mutex::new(None),
            retired: AtomicBool::new(false),
        }
    }

    #[test]
    fn identity_observations_are_link_bound_and_stale_results_cannot_restore_aliases() {
        let sh = shared();
        let (_old_peer, _old_link, old_gen) = connect(&sh, vec![]);
        let original = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let changed = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let h = handle(&sh);
        assert!(sh.observe_identity(old_gen, original));
        let (_new_peer, _new_link, current_gen) = connect(&sh, vec![]);
        assert!(sh.observe_identity(current_gen, changed));
        assert!(!sh.observe_identity(old_gen, original));
        assert!(
            !h.allows_ring_identity(&original),
            "stale original proof restored a contradictory alias"
        );
        assert!(sh.observe_identity(current_gen, original));
        assert!(!sh.observe_identity(old_gen, changed));
        assert!(
            h.allows_ring_identity(&original),
            "stale contradiction invalidated current proof"
        );
        h.reset(crate::config::test_host("h_ab12cd34", "new-target"), 2);
        let (_retarget_peer, _retarget_link, retarget_gen) = connect(&sh, vec![]);
        assert!(sh.observe_identity(retarget_gen, original));
        assert!(!sh.observe_identity(current_gen, changed));
        assert!(
            h.allows_ring_identity(&original),
            "pre-retarget proof changed the new target's association"
        );
    }

    /// A broker Kick takes the endpoint's newest link generation, but
    /// a configured representative's identity-bound view must not kick a different Daemon
    /// now proven behind the same endpoint (same configuration, newer link).
    #[test]
    fn kick_through_identity_view_refuses_a_proven_foreign_daemon() {
        let sh = shared();
        let a = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let b = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let (_pa, _la, gen_a) = connect(&sh, vec![]);
        assert!(sh.observe_identity(gen_a, a));
        let owner = Arc::new(handle(&sh));
        let alias_a = HostHandle::for_identity(owner.clone(), a);
        let stale = owner.input_target();
        assert!(alias_a.kick_admitted().is_ok(), "A proven: Kick allowed");
        // The same endpoint now reaches B: config unchanged, link generation advanced.
        let (_pb, _lb, gen_b) = connect(&sh, vec![]);
        assert_eq!(
            owner.input_target().config_generation,
            stale.config_generation
        );
        assert_ne!(owner.input_target().link_generation, stale.link_generation);
        // Unproven newer link: retrying is allowed (that is how it gets proven).
        assert!(alias_a.kick_admitted().is_ok());
        assert!(sh.observe_identity(gen_b, b));
        assert_eq!(
            alias_a.kick_admitted().unwrap_err().code,
            HostErrorCode::Offline,
            "a stale Kick for A reached B"
        );
        // The broker's Kick generation (configuration only) would pass; identity refuses.
        assert!(HostHandle::for_generation(
            alias_a.clone(),
            InputTarget {
                config_generation: stale.config_generation,
                link_generation: owner.input_target().link_generation,
            }
        )
        .is_ok());
        // A view for B, and the unbound owner handle, may kick.
        assert!(HostHandle::for_identity(owner.clone(), b)
            .kick_admitted()
            .is_ok());
        assert!(owner.kick_admitted().is_ok());
    }

    fn res_slot<T: Send + 'static>() -> (Box<dyn FnOnce(T) + Send>, mpsc::Receiver<T>) {
        let (tx, rx) = mpsc::channel();
        (
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
            rx,
        )
    }

    const T5: Duration = Duration::from_secs(5);

    fn assert_identity_access_refused(access: &HostHandle, terminal: Uuid) {
        let (waiter, receiver) = slot();
        access.call("list_dir".into(), json!({"path":"/"}), waiter);
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        let (waiter, receiver) = res_slot();
        access.term_open(
            OpenSpec {
                terminal,
                launch: LaunchSpec::default(),
                cols: 80,
                rows: 24,
                meta: Default::default(),
                first_message: None,
                adopt_existing: false,
            },
            Arc::new(VecSink::default()),
            waiter,
        );
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        let (waiter, receiver) = res_slot();
        access.term_attach(terminal, Arc::new(VecSink::default()), waiter);
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        let (waiter, receiver) = res_slot();
        access.term_relaunch(terminal, Some(true), None, waiter);
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        let (waiter, receiver) = slot();
        access.term_close(terminal, waiter);
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        let (waiter, receiver) = slot();
        access.term_update(terminal, Some("session".into()), None, waiter);
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        assert_eq!(
            access
                .term_input(terminal, "must not send".into(), None, None, None)
                .unwrap_err()
                .code,
            HostErrorCode::Offline
        );
        assert_eq!(
            access.term_resize(terminal, 1, 1).unwrap_err().code,
            HostErrorCode::Offline
        );
        assert_eq!(
            access.term_detach(terminal).unwrap_err().code,
            HostErrorCode::Offline
        );
    }

    #[test]
    fn identity_bound_access_admits_only_current_proven_links_and_keeps_direct_access() {
        let sh = shared();
        let terminal = Uuid::new_v4();
        let (mut first, _first_link, first_gen) = connect(&sh, vec![info(terminal)]);
        let owner = Arc::new(handle(&sh));
        let original = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let changed = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let access = HostHandle::for_identity(owner.clone(), original);
        assert!(Arc::ptr_eq(&access.sh, &owner.sh));
        assert!(Arc::ptr_eq(
            &access.identity_access.as_ref().unwrap().owner,
            &owner
        ));
        assert!(
            access.run.lock().unwrap().is_none(),
            "an alias view owns no second supervisor"
        );
        assert_identity_access_refused(&access, terminal);
        assert!(!access.status().usable());
        owner
            .term_input(terminal, "direct unknown".into(), None, None, None)
            .unwrap();
        assert_eq!(
            first.read_json()["data"],
            "direct unknown",
            "refused alias work escaped to the peer"
        );
        assert!(sh.observe_identity(first_gen, original));
        let (waiter, receiver) = slot();
        access.call("get_home_dir".into(), json!({}), waiter);
        let request = first.read_json();
        assert_eq!(request["t"], "call");
        first.reply(request["id"].as_u64().unwrap(), Ok(json!("original home")));
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap(),
            json!("original home")
        );
        {
            let _blocked_delivery = sh.lock();
            let bounded_view = HostHandle::for_identity(owner.clone(), original);
            bounded_view
                .term_input(terminal, "identity proven".into(), None, None, None)
                .unwrap();
            bounded_view.term_resize(terminal, 100, 40).unwrap();
        }
        assert_eq!(first.read_json()["data"], "identity proven");
        assert_eq!(first.read_json()["cols"], 100);
        let (mut replacement, _replacement_link, replacement_gen) =
            connect(&sh, vec![info(terminal)]);
        assert!(
            !sh.observe_identity(first_gen, original),
            "old positive proof was accepted"
        );
        assert_identity_access_refused(&access, terminal);
        assert_eq!(
            sh.sizes.lock().unwrap().get(&terminal),
            Some(&(100, 40)),
            "refused Resize changed later replay state"
        );
        assert!(sh.observe_identity(replacement_gen, changed));
        assert_identity_access_refused(&access, terminal);
        owner
            .term_input(
                terminal,
                "independent changed identity".into(),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            replacement.read_json()["data"],
            "independent changed identity",
            "alias request/notification reached replacement"
        );
        assert!(owner.status().usable());
        assert!(!access.status().usable());
        owner.reset(crate::config::test_host("h_ab12cd34", "retargeted"), 2);
        let (mut retargeted, _retargeted_link, retargeted_gen) = connect(&sh, vec![info(terminal)]);
        assert!(sh.observe_identity(retargeted_gen, original));
        assert_identity_access_refused(&access, terminal);
        owner
            .term_input(terminal, "independent retarget".into(), None, None, None)
            .unwrap();
        assert_eq!(retargeted.read_json()["data"], "independent retarget");
    }

    #[test]
    fn identity_bound_attachments_wait_for_current_proof_without_replaying_to_another_daemon() {
        let sh = shared();
        let terminal = Uuid::new_v4();
        let (mut first, _first_link, first_gen) = connect(&sh, vec![info(terminal)]);
        let owner = Arc::new(handle(&sh));
        let original = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        let changed = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        assert!(sh.observe_identity(first_gen, original));
        let access = HostHandle::for_identity(owner.clone(), original);
        let sink = Arc::new(VecSink::default());
        let (waiter, receiver) = res_slot();
        access.term_attach(terminal, sink.clone(), waiter);
        let request = first.read_json();
        assert_eq!(request["t"], "term.attach");
        first.reply(
            request["id"].as_u64().unwrap(),
            Ok(json!({"exitCode":null})),
        );
        receiver.recv_timeout(T5).unwrap().unwrap();
        access.term_resize(terminal, 100, 40).unwrap();
        assert_eq!(first.read_json()["t"], "term.resize");
        let (mut replacement, _replacement_link, replacement_gen) =
            connect(&sh, vec![info(terminal)]);
        replacement.write(&out_frame(terminal, b"UNPROVEN OUTPUT"));
        assert!(sh.observe_identity(replacement_gen, changed));
        replacement.write(&out_frame(terminal, b"FOREIGN OUTPUT"));
        let (waiter, receiver) = slot();
        owner.call("get_home_dir".into(), json!({}), waiter);
        let request = replacement.read_json();
        assert_eq!(
            request["t"], "call",
            "automatic Attach/Resize escaped before proof or to K2"
        );
        replacement.reply(
            request["id"].as_u64().unwrap(),
            Ok(json!("replacement home")),
        );
        receiver.recv_timeout(T5).unwrap().unwrap();
        assert_eq!(
            sink.text(),
            "",
            "a retained identity-bound sink received another Daemon's output"
        );
        let (mut returning, _returning_link, returning_gen) = connect(&sh, vec![info(terminal)]);
        owner
            .term_input(terminal, "unknown again".into(), None, None, None)
            .unwrap();
        assert_eq!(returning.read_json()["t"], "term.input");
        assert!(sh.observe_identity(returning_gen, original));
        let attach = returning.read_json();
        assert_eq!(attach["t"], "term.attach");
        assert_eq!(returning.read_json()["cols"], 100);
        returning.reply(attach["id"].as_u64().unwrap(), Ok(json!({"exitCode":null})));
        returning.write(&out_frame(terminal, b"ORIGINAL OUTPUT"));
        sink.wait_text("ORIGINAL OUTPUT");
    }

    #[test]
    fn identity_proof_under_backpressure_requests_bounded_attachment_retry() {
        let sh = shared();
        let terminals = [Uuid::new_v4(), Uuid::new_v4()];
        let (mut first, _first_link, first_gen) =
            connect(&sh, terminals.iter().copied().map(info).collect());
        let owner = Arc::new(handle(&sh));
        let key = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        assert!(sh.observe_identity(first_gen, key));
        let access = HostHandle::for_identity(owner.clone(), key);
        for terminal in terminals {
            let (waiter, receiver) = res_slot();
            access.term_attach(terminal, Arc::new(VecSink::default()), waiter);
            let request = first.read_json();
            first.reply(
                request["id"].as_u64().unwrap(),
                Ok(json!({"exitCode":null})),
            );
            receiver.recv_timeout(T5).unwrap().unwrap();
        }
        let (mut returning, _returning_link, returning_gen, left) = connect_with(
            &sh,
            terminals.iter().copied().map(info).collect(),
            crate::link::LinkLimits {
                max_pending: 1,
                ..Default::default()
            },
        );
        assert_eq!(
            left, 0,
            "unknown identity does not start an attachment retry/reconnect loop"
        );
        assert!(sh.observe_identity(returning_gen, key));
        assert!(
            sh.kick.load(Ordering::SeqCst),
            "proof-time backpressure did not wake bounded retries"
        );
        let request = returning.read_json();
        assert_eq!(request["t"], "term.attach");
        returning.reply(
            request["id"].as_u64().unwrap(),
            Ok(json!({"exitCode":null})),
        );
        let until = Instant::now() + T5;
        loop {
            let mut state = sh.lock();
            let link = state.link().unwrap().clone();
            if sh.reattach_locked(&mut state, returning_gen, &link) == 0 {
                break;
            }
            drop(state);
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(returning.read_json()["t"], "term.attach");
    }

    #[test]
    fn an_identity_bound_alias_says_so_and_cannot_call_ring_methods() {
        let sh = shared();
        let mut peer = connect_capable(&sh, vec![], &["term", "ring"]);
        let gen = handle(&sh).link_generation();
        let owner = Arc::new(handle(&sh));
        let key = ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key();
        assert!(sh.observe_identity(gen, key));
        let access = HostHandle::for_identity(owner.clone(), key);
        assert!(access.status().identity_alias);
        assert!(!owner.status().identity_alias);
        let (waiter, receiver) = slot();
        access.call("ring.identity".into(), json!({}), waiter);
        assert_eq!(
            receiver.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Invalid
        );
        assert_nothing_sent(&owner, &mut peer, Uuid::new_v4());
    }

    #[test]
    fn completion_attention_input_captures_token_and_gates_on_exact_link() {
        let sh = shared();
        let t = Uuid::new_v4();
        let f = Uuid::new_v4();
        let mut p = connect_capable(
            &sh,
            vec![info(t)],
            &[ottiri_protocol::cap::TERM_COMPLETION_ATTENTION],
        );
        let h = handle(&sh);
        let original = sh.ep.lock().unwrap().input_target;
        // A newer cached completion never replaces the caller's observation.
        sh.lock().terminals.as_mut().unwrap()[0].completion_attention =
            Some(ottiri_protocol::msg::CompletionAttention {
                completion_id: Uuid::new_v4(),
                input_handled: false,
            });
        h.term_input(t, "ö".into(), Some(f), None, Some(original))
            .unwrap();
        let raw = p.expect("term.input");
        assert_eq!(raw["handledCompletionId"], f.to_string());
        assert_eq!(raw["data"], "ö");
        let mut old = connect_capable(&sh, vec![info(t)], &[]);
        assert!(h
            .term_input(t, "old link".into(), Some(f), None, Some(original))
            .is_err());
        let current = sh.ep.lock().unwrap().input_target;
        assert!(h
            .term_input(
                t,
                "old config".into(),
                Some(f),
                None,
                Some(InputTarget {
                    config_generation: current.config_generation + 1,
                    ..current
                })
            )
            .is_err());
        h.term_input(t, "x".into(), Some(f), None, None).unwrap();
        assert!(old
            .expect("term.input")
            .get("handledCompletionId")
            .is_none());
        sh.set_link(&mut sh.lock(), None);
        assert!(h
            .term_input(t, "not replayed".into(), Some(f), None, None)
            .is_err());
        let mut back = connect_capable(
            &sh,
            vec![info(t)],
            &[ottiri_protocol::cap::TERM_COMPLETION_ATTENTION],
        );
        h.term_input(t, "next action".into(), Some(f), None, None)
            .unwrap();
        assert_eq!(back.expect("term.input")["data"], "next action");
    }

    /// A local link established (reader running) but not yet adopted, the Daemon's hello and
    /// first list already read.
    fn local_unadopted(sh: &Arc<Shared>) -> (Peer, Arc<Link>, u64) {
        sh.local_host.store(true, Ordering::SeqCst);
        let (io, mut peer) = pair();
        let mut b = msg_frame(&ServerMsg::Hello(Hello {
            protocol: ProtocolRange { min: 1, max: 1 },
            version: "1.5.0".into(),
            capabilities: vec![],
            build: None,
        }));
        b.extend(terminals_frame(vec![]));
        peer.write(&b);
        let gen = sh.begin_link(None);
        let (link, _, _) = Link::establish_with(
            io,
            ProtocolRange { min: 1, max: 1 },
            "1.5.0",
            sh.events(gen),
            Duration::from_secs(5),
            crate::link::LinkLimits::default(),
        )
        .unwrap();
        assert!(sh.wait_first_list(gen, Duration::from_secs(5)));
        peer.expect("hello");
        (peer, link, gen)
    }

    /// Reads the snapshot at every notice, as a window that only learns of a change does.
    #[derive(Default)]
    struct Reads(OnceLock<Weak<Shared>>, Mutex<Vec<(usize, Option<usize>)>>);
    impl crate::Observer for Reads {
        fn status(&self, _: &HostStatus) {}
        fn terminals(&self, _: &str, list: &[TerminalInfo]) {
            let sh = self.0.get().and_then(Weak::upgrade).unwrap();
            let stored = sh.snapshot().terminals.map(|stored| stored.len());
            self.1.lock().unwrap().push((list.len(), stored));
        }
    }

    #[test]
    fn a_new_list_is_stored_before_anyone_hears_of_it() {
        let reads = Arc::new(Reads::default());
        let observer = reads.clone();
        let sh = shared_with(move |mc| mc.observer = observer);
        reads.0.set(Arc::downgrade(&sh)).unwrap();
        let (_peer, _link, _) = connect(&sh, vec![info(Uuid::new_v4())]);
        assert_eq!(*reads.1.lock().unwrap(), [(1, Some(1))]);
    }

    /// Records the Ring operations handed to the observer.
    #[derive(Default)]
    struct RingRec(Mutex<Vec<Uuid>>);
    impl crate::Observer for RingRec {
        fn status(&self, _: &HostStatus) {}
        fn terminals(&self, _: &str, _: &[TerminalInfo]) {}
        fn ring_admin(&self, call: crate::manager::RingAdminCall) {
            self.0.lock().unwrap().push(call.op);
        }
    }

    fn ring_request(op: Uuid, nonce: &str) -> ServerMsg {
        ServerMsg::DesktopRingAdmin {
            op,
            request: ottiri_protocol::ring_admin::RingAdminRequest::Status,
            auth: ottiri_protocol::ring_admin::RingAdminAuth {
                ring: "r".into(),
                nonce: nonce.into(),
                expires_at_ms: 1,
                key: "k".into(),
                sig: "s".into(),
            },
        }
    }

    fn nonce_of(peer: &mut Peer, op: Uuid) -> String {
        let r = peer.expect("desktop.ring-admin-result");
        assert_eq!(r["op"], op.to_string());
        assert_eq!(r["outcome"]["kind"], "nonce");
        r["outcome"]["nonce"].as_str().unwrap().to_string()
    }

    fn wait_ring(rec: &RingRec, n: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while rec.0.lock().unwrap().len() < n {
            assert!(
                std::time::Instant::now() < deadline,
                "ring request not delivered"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A Ring request reaches the observer only with the nonce this link
    /// issued for its op, once; held before adoption; never from another Host's link.
    #[test]
    fn ring_admin_heard_only_on_local_host_link_with_its_nonce_once() {
        let rec = Arc::new(RingRec::default());
        let obs = rec.clone();
        let sh = shared_with(move |mc| mc.observer = obs);
        let (mut peer, link, gen) = local_unadopted(&sh);
        // Before adoption: held, then answered.
        let op = Uuid::new_v4();
        peer.write(&msg_frame(&ServerMsg::DesktopRingAdminNonce { op }));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sh.lock().ring_pending.len() != 1 {
            assert!(std::time::Instant::now() < deadline, "not held");
            std::thread::sleep(Duration::from_millis(5));
        }
        sh.adopt(gen, &link, |st| st.status.set_kind(StatusKind::Connected))
            .expect("adopted");
        let nonce = nonce_of(&mut peer, op);
        assert_eq!(nonce.len(), 64);
        // A request without a nonce, with another op's nonce, or a wrong one: ignored.
        peer.write(&msg_frame(&ring_request(Uuid::new_v4(), &nonce)));
        let op2 = Uuid::new_v4();
        peer.write(&msg_frame(&ServerMsg::DesktopRingAdminNonce { op: op2 }));
        let nonce2 = nonce_of(&mut peer, op2);
        assert_ne!(nonce, nonce2);
        peer.write(&msg_frame(&ring_request(op2, "guess")));
        // The right one, then the same again (used up), then op2 with its nonce (used up by
        // the wrong guess).
        peer.write(&msg_frame(&ring_request(op, &nonce)));
        peer.write(&msg_frame(&ring_request(op, &nonce)));
        peer.write(&msg_frame(&ring_request(op2, &nonce2)));
        // A fresh op delivered after all of them proves they were read.
        let op3 = Uuid::new_v4();
        peer.write(&msg_frame(&ServerMsg::DesktopRingAdminNonce { op: op3 }));
        let nonce3 = nonce_of(&mut peer, op3);
        peer.write(&msg_frame(&ring_request(op3, &nonce3)));
        wait_ring(&rec, 2);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(*rec.0.lock().unwrap(), vec![op, op3]);
        // Another Host's link (not this machine's own Daemon): no nonce, nothing delivered.
        sh.local_host.store(false, Ordering::SeqCst);
        let op4 = Uuid::new_v4();
        peer.write(&msg_frame(&ServerMsg::DesktopRingAdminNonce { op: op4 }));
        peer.write(&msg_frame(&ring_request(op4, "x")));
        std::thread::sleep(Duration::from_millis(200));
        assert!(sh.lock().ring_nonces.is_empty());
        assert_eq!(rec.0.lock().unwrap().len(), 2);
    }

    #[test]
    fn open_url_from_the_current_link_reaches_the_observer() {
        let rec = crate::manager::tests::Recorder::new();
        let obs = rec.clone();
        let sh = shared_with(move |mc| mc.observer = obs);
        let t = Uuid::new_v4();
        let mut p = connect_capable(&sh, vec![info(t)], &[ottiri_protocol::cap::TERM_OPEN_URL]);
        p.write(&msg_frame(&ServerMsg::TermOpenUrl {
            terminal: t,
            url: "https://example.com/x".into(),
        }));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while rec.urls.lock().unwrap().is_empty() {
            assert!(std::time::Instant::now() < deadline, "no open_url");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            *rec.urls.lock().unwrap(),
            vec![(sh.id.clone(), t, "https://example.com/x".to_string())]
        );
    }

    #[test]
    fn attended_is_a_notice_gated_on_the_capability_of_the_current_link() {
        let sh = shared();
        let (t, who) = (Uuid::new_v4(), Uuid::new_v4());
        // A Daemon from before the capability: nothing is sent.
        let mut old = connect_capable(&sh, vec![info(t)], &[]);
        let h = handle(&sh);
        let refused = h.term_attended(who, vec![t], 90_000).unwrap_err();
        assert_eq!(refused.code, HostErrorCode::Invalid);
        h.term_resize(t, 80, 24).unwrap();
        assert_eq!(old.expect("term.resize")["terminal"], t.to_string());
        // A capable one: a notice with the whole set, the time and the attendant.
        let mut p = connect_capable(&sh, vec![info(t)], &[ottiri_protocol::cap::TERM_ATTENDED]);
        h.term_attended(who, vec![t], 90_000).unwrap();
        let raw = p.expect("term.attended");
        assert!(raw.get("id").is_none());
        assert_eq!(raw["terminals"], json!([t]));
        assert_eq!(raw["ttlMs"], 90_000);
        assert_eq!(raw["attendant"], who.to_string());
        h.term_attended(who, vec![], 0).unwrap();
        assert_eq!(p.expect("term.attended")["terminals"], json!([]));
        // No link: an error, and nothing replayed on the next one.
        sh.set_link(&mut sh.lock(), None);
        assert!(h.term_attended(who, vec![t], 90_000).is_err());
        // One id for the life of the process.
        assert_eq!(attendant(), attendant());
        assert!(!attendant().is_nil());
    }

    #[test]
    fn completion_attention_input_refuses_predecessor_during_successor_adoption() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (_old_peer, _old_link, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let predecessor = sh.ep.lock().unwrap().input_target;
        let gen = sh.begin_link(None);
        let (io, mut successor) = pair();
        let mut greeting = hello_frame(1, 1, "1.5.0");
        greeting.extend(terminals_frame(vec![info(t)]));
        successor.write(&greeting);
        let (link, _, _) = Link::establish(
            io,
            ProtocolRange { min: 1, max: 1 },
            "1.5.0",
            sh.events(gen),
            T5,
        )
        .unwrap();
        assert!(sh.wait_first_list(gen, T5));
        successor.expect("hello");
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let adopting = sh.clone();
        let adoption = std::thread::spawn(move || {
            adopting.adopt(gen, &link, |st| {
                // The successor endpoint is installed, State is held, and status has not yet
                // been published. Input intentionally uses the separate nonblocking endpoint.
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(T5).unwrap();
                st.status.set_kind(StatusKind::Connected);
            })
        });
        entered_rx.recv_timeout(T5).unwrap();
        assert!(sh.st.try_lock().is_err());
        assert_eq!(h.status().link_generation, predecessor.link_generation);
        let during = h.term_input(t, "obsolete action".into(), None, None, Some(predecessor));
        release_tx.send(()).unwrap();
        assert_eq!(adoption.join().unwrap(), Some(0));
        assert_eq!(during.unwrap_err().code, HostErrorCode::Offline);
        let current = InputTarget {
            config_generation: h.status().config_generation,
            link_generation: gen,
        };
        h.term_input(t, "current action".into(), None, None, Some(current))
            .unwrap();
        // No predecessor bytes may have reached the successor ahead of this action.
        let next = successor.read_json();
        assert_eq!(next["t"], "term.input");
        assert_eq!(next["data"], "current action");
    }

    #[test]
    fn sink_before_attach() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut peer, _link, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, sink.clone(), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        // Reply, replay and live output in one write.
        let mut b = res_frame(id, Ok(json!({"exitCode": null})));
        b.extend(out_frame(t, b"\x1bcREPLAY"));
        b.extend(out_frame(t, b"LIVE"));
        peer.write(&b);
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(None));
        assert_eq!(sink.wait_text("LIVE"), "\x1bcREPLAYLIVE");
    }

    #[test]
    fn attach_error_rolls_back() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut peer, _link, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let (w, rx) = res_slot();
        h.term_attach(t, Arc::new(VecSink::default()), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        peer.reply(id, Err("unknown terminal".into()));
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Remote
        );
        assert!(sh.lock().atts.is_empty());
    }

    #[test]
    fn exit_watermark_counts_delivered_bytes() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut peer, _link, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, sink.clone(), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        let mut b = res_frame(id, Ok(json!({"exitCode": null})));
        b.extend(out_frame(t, b"12345"));
        b.extend(out_frame(t, b"678"));
        b.extend(msg_frame(&ServerMsg::TermExit {
            terminal: t,
            code: 4,
        }));
        peer.write(&b);
        rx.recv_timeout(T5).unwrap().unwrap();
        let deadline = Instant::now() + T5;
        while sink.exits.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sink.exits.lock().unwrap().as_slice(), &[(4, 8)]);
        // The attachment survives the exit: the Terminal is still listed.
        assert!(sh.lock().atts.contains_key(&t));
    }

    /// From a Daemon with `term.size.desktop`, the sink learns the PTY size
    /// from the attach `res` and from every `term.size` after it, in wire order with the output.
    #[test]
    fn term_size_reaches_the_sink() {
        let sh = shared();
        let t = Uuid::new_v4();
        let mut peer = connect_capable(
            &sh,
            vec![info(t)],
            &[ottiri_protocol::cap::TERM_SIZE_DESKTOP],
        );
        let h = handle(&sh);
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, sink.clone(), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        let mut b = res_frame(id, Ok(json!({"exitCode": null, "cols": 120, "rows": 40})));
        b.extend(out_frame(t, b"abc"));
        b.extend(msg_frame(&ServerMsg::TermSize {
            terminal: t,
            cols: 80,
            rows: 20,
        }));
        b.extend(msg_frame(&ServerMsg::TermSize {
            terminal: Uuid::new_v4(),
            cols: 1,
            rows: 1,
        }));
        b.extend(out_frame(t, b"done"));
        peer.write(&b);
        rx.recv_timeout(T5).unwrap().unwrap();
        sink.wait_text("done");
        assert_eq!(
            sink.sizes.lock().unwrap().as_slice(),
            &[(120, 40), (80, 20)]
        );
    }

    /// A Daemon without the capability: the size in its attach `res` is not taken as known
    /// (no notice would follow a change), so the sink hears nothing.
    #[test]
    fn no_term_size_from_a_daemon_without_the_capability() {
        let sh = shared();
        let t = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(t)], &[]);
        let h = handle(&sh);
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, sink.clone(), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        let mut b = res_frame(id, Ok(json!({"exitCode": null, "cols": 120, "rows": 40})));
        b.extend(out_frame(t, b"done"));
        peer.write(&b);
        rx.recv_timeout(T5).unwrap().unwrap();
        sink.wait_text("done");
        assert!(sink.sizes.lock().unwrap().is_empty());
    }

    /// What a person sends while the Host does not answer stays with them: it would arrive later,
    /// for a screen they have not seen.
    #[test]
    fn nothing_a_person_sends_goes_to_a_host_that_does_not_answer() {
        let sh = shared();
        let caps = [ottiri_protocol::cap::TERM_SUBMIT];
        let (mut peer, ..) = connect_full(&sh, vec![], crate::link::LinkLimits::default(), &caps);
        let h = handle(&sh);
        let t = Uuid::from_u128(1);
        let interrupt = |on| {
            let mut st = sh.lock();
            st.status.interrupted = on;
            sh.publish(&mut st);
        };
        interrupt(true);
        let typed = h.term_input(t, "typed late".into(), None, None, None);
        assert_eq!(typed.unwrap_err().code, HostErrorCode::Offline);
        let (tx, rx) = std::sync::mpsc::channel();
        h.reply_submit(
            t,
            t,
            "sent late".into(),
            None,
            Box::new(move |r| tx.send(r).unwrap()),
        );
        interrupt(false);
        h.term_input(t, "now".into(), None, None, None).unwrap();
        // The first that comes is what was typed after the Host answered.
        assert_eq!(peer.read_json()["data"], "now");
        let sent = rx.try_recv().expect("told at once");
        assert_eq!(sent.unwrap_err().code, HostErrorCode::Offline);
    }

    #[test]
    fn old_link_events_are_fenced() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut p1, _l1, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, sink.clone(), w);
        let id = p1.expect("term.attach")["id"].as_u64().unwrap();
        p1.reply(id, Ok(json!({"exitCode": null})));
        rx.recv_timeout(T5).unwrap().unwrap();
        // A second link takes over (the first one never closed: a stalled ssh).
        let (mut p2, _l2, _) = connect(&sh, vec![info(t)]);
        let re = p2.expect("term.attach")["id"].as_u64().unwrap();
        let mut b = res_frame(re, Ok(json!({"exitCode": null})));
        b.extend(out_frame(t, b"NEW"));
        p2.write(&b);
        sink.wait_text("NEW");
        // Late output, exit and close from the old link reach nothing.
        let mut b = out_frame(t, b"OLD");
        b.extend(msg_frame(&ServerMsg::TermExit {
            terminal: t,
            code: 9,
        }));
        b.extend(terminals_frame(vec![]));
        p1.write(&b);
        drop(p1);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!sink.text().contains("OLD"));
        assert!(sink.exits.lock().unwrap().is_empty());
        let st = sh.lock();
        assert!(st.link.is_some() && !st.link_closed);
        assert!(st.atts.contains_key(&t));
        assert_eq!(st.terminals.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn explicit_attach_racing_reconnect_gets_one_replay() {
        let sh = shared();
        let t = Uuid::new_v4();
        let a = Arc::new(VecSink::default());
        // Attached on link 1.
        let (mut p1, _l1, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let (w, rx) = res_slot();
        h.term_attach(t, a.clone(), w);
        let id = p1.expect("term.attach")["id"].as_u64().unwrap();
        p1.reply(id, Ok(json!({"exitCode": null})));
        rx.recv_timeout(T5).unwrap().unwrap();
        // Reconnect: the supervisor re-attaches sink A; the frontend attaches sink B before
        // the re-attach's reply arrives.
        let (mut p2, _l2, _) = connect(&sh, vec![info(t)]);
        let r1 = p2.expect("term.attach")["id"].as_u64().unwrap();
        let b = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, b.clone(), w);
        let r2 = p2.expect("term.attach")["id"].as_u64().unwrap();
        let mut bytes = res_frame(r1, Ok(json!({"exitCode": null})));
        bytes.extend(out_frame(t, b"\x1bcR1"));
        bytes.extend(res_frame(r2, Ok(json!({"exitCode": null}))));
        bytes.extend(out_frame(t, b"\x1bcR2"));
        bytes.extend(out_frame(t, b"live"));
        p2.write(&bytes);
        rx.recv_timeout(T5).unwrap().unwrap();
        assert_eq!(b.wait_text("live"), "\x1bcR2live");
        assert_eq!(a.text().matches("\x1bc").count(), 1, "{:?}", a.text());
        // And when the explicit attach comes first, the supervisor skips its re-attach.
        let c = Arc::new(VecSink::default());
        let gen = sh.begin_link(None);
        let (io, mut p3) = pair();
        let mut hb = hello_frame(1, 1, "1.5.0");
        hb.extend(terminals_frame(vec![info(t)]));
        p3.write(&hb);
        let (l3, _, _) = Link::establish(
            io,
            ProtocolRange { min: 1, max: 1 },
            "1.5.0",
            sh.events(gen),
            T5,
        )
        .unwrap();
        {
            let mut st = sh.lock();
            sh.set_link(&mut st, Some(l3.clone()));
        }
        let (w, _rx) = res_slot();
        h.term_attach(t, c.clone(), w);
        assert_eq!(sh.adopt(gen, &l3, |_| {}), Some(0));
        p3.expect("hello");
        p3.expect("term.attach");
        // No second attach was sent: the next message is our probe.
        h.term_input(t, "probe".into(), None, None, None).unwrap();
        assert_eq!(p3.read_json()["t"], "term.input");
    }

    #[test]
    fn dead_sink_detaches() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut peer, _link, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, sink.clone(), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        peer.reply(id, Ok(json!({"exitCode": null})));
        rx.recv_timeout(T5).unwrap().unwrap();
        sink.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        peer.write(&out_frame(t, b"x"));
        assert_eq!(peer.expect("term.detach")["terminal"], json!(t));
        assert!(sh.lock().atts.is_empty());
    }

    #[test]
    fn upload_commit_timeout_is_outcome_unknown() {
        let sh = shared_with(|mc| mc.long_call_timeout = Duration::from_millis(100));
        let (mut peer, _link, _) = connect_files(&sh);
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("upload_commit".into(), json!({"uploadId": "u"}), w);
        let id = peer.expect("call")["id"].as_u64().unwrap();
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(e.code, HostErrorCode::Indeterminate);
        assert!(e.message.starts_with(UPLOAD_OUTCOME_UNKNOWN), "{e:?}");
        // The commit's late answer reaches nobody; the link still serves calls.
        peer.reply(
            id,
            Ok(json!({"path": "/p", "size": 1, "version": "sha256:00"})),
        );
        let (w, rx) = slot();
        h.call("file_stat".into(), json!({"path": "/p"}), w);
        let id = peer.expect("call")["id"].as_u64().unwrap();
        peer.reply(id, Ok(json!({"size": 1})));
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(json!({"size": 1})));
        // Another call's timeout stays a timeout.
        let sh = shared_with(|mc| mc.call_timeout = Duration::from_millis(100));
        let (mut peer, _link, _) = connect_files(&sh);
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("upload_chunk".into(), json!({}), w);
        peer.expect("call");
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(e.code, HostErrorCode::Timeout);
    }

    #[test]
    fn upload_commit_lost_connection_is_outcome_unknown() {
        // Never sent (no link): the ordinary error.
        let sh = shared();
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("upload_commit".into(), json!({"uploadId": "u"}), w);
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        // Sent, the Daemon published, then the connection dropped before the answer.
        let sh = shared();
        let (mut peer, _link, _) = connect_files(&sh);
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("upload_commit".into(), json!({"uploadId": "u"}), w);
        peer.expect("call");
        drop(peer);
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(e.code, HostErrorCode::Indeterminate);
        assert!(e.message.starts_with(UPLOAD_OUTCOME_UNKNOWN), "{e:?}");
        // Other calls keep a plain offline.
        let sh = shared();
        let (mut peer, _link, _) = connect_files(&sh);
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("upload_chunk".into(), json!({}), w);
        peer.expect("call");
        drop(peer);
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(e.code, HostErrorCode::Offline);
        // The Daemon's own refusal is not ambiguous.
        let sh = shared();
        let (mut peer, _link, _) = connect_files(&sh);
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("upload_commit".into(), json!({"uploadId": "u"}), w);
        let id = peer.expect("call")["id"].as_u64().unwrap();
        peer.reply(id, Err("file exists: /p".into()));
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (HostErrorCode::Remote, "file exists: /p")
        );
    }

    #[test]
    fn transfer_calls_to_a_daemon_without_the_capability_are_refused_unsent() {
        let sh = shared();
        let (mut peer, _link, _) = connect(&sh, vec![]);
        let h = handle(&sh);
        for m in FILE_TRANSFER_METHODS {
            let (w, rx) = slot();
            h.call(m.to_string(), json!({}), w);
            let e = rx.recv_timeout(T5).unwrap().unwrap_err();
            assert_eq!(e.code, HostErrorCode::Invalid, "{m}");
            assert!(e.message.contains("upgrade it first"), "{e:?}");
        }
        // Other calls still go out.
        let (w, rx) = slot();
        h.call("get_home_dir".into(), json!({}), w);
        let id = peer.expect("call")["id"].as_u64().unwrap();
        peer.reply(id, Ok(json!("/home/x")));
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(json!("/home/x")));
    }

    #[test]
    fn calls_fail_fast_when_not_usable() {
        let sh = shared();
        let h = handle(&sh);
        let (w, rx) = slot();
        h.call("get_home_dir".into(), json!({}), w);
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        assert_eq!(
            h.term_input(Uuid::nil(), "x".into(), None, None, None)
                .unwrap_err()
                .code,
            HostErrorCode::Offline
        );
        {
            let mut st = sh.lock();
            st.status.set_kind(StatusKind::Incompatible);
            sh.publish(&mut st);
        }
        assert_eq!(
            h.term_resize(Uuid::nil(), 1, 1).unwrap_err().code,
            HostErrorCode::Incompatible
        );
        assert!(h.term_detach(Uuid::nil()).is_ok());
    }

    #[test]
    fn open_installs_sink_and_returns_pid() {
        let sh = shared();
        let (mut peer, _link, _) = connect(&sh, vec![]);
        let h = handle(&sh);
        let t = Uuid::new_v4();
        let sink = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_open(
            OpenSpec {
                terminal: t,
                launch: LaunchSpec::default(),
                cols: 90,
                rows: 30,
                meta: Map::new(),
                first_message: None,
                adopt_existing: false,
            },
            sink.clone(),
            w,
        );
        let open = peer.expect("term.open");
        assert_eq!(open["spec"]["cols"], 90);
        let attach = peer.expect("term.attach");
        let mut b = terminals_frame(vec![info(t)]);
        b.extend(res_frame(
            open["id"].as_u64().unwrap(),
            Ok(json!({"pid": 77})),
        ));
        b.extend(res_frame(
            attach["id"].as_u64().unwrap(),
            Ok(json!({"exitCode": null})),
        ));
        b.extend(out_frame(t, b"hi"));
        peer.write(&b);
        assert_eq!(rx.recv_timeout(T5).unwrap().map(|r| r.pid), Ok(Some(77)));
        sink.wait_text("hi");
        assert_eq!(sh.sizes.lock().unwrap().get(&t), Some(&(90, 30)));
        // A failed open reports the open's error and removes the attachment.
        let t2 = Uuid::new_v4();
        let (w, rx) = res_slot();
        h.term_open(
            OpenSpec {
                terminal: t2,
                launch: LaunchSpec::default(),
                cols: 80,
                rows: 24,
                meta: Map::new(),
                first_message: None,
                adopt_existing: false,
            },
            Arc::new(VecSink::default()),
            w,
        );
        let open = peer.expect("term.open");
        let attach = peer.expect("term.attach");
        let mut b = res_frame(open["id"].as_u64().unwrap(), Err("no such cwd".into()));
        b.extend(res_frame(
            attach["id"].as_u64().unwrap(),
            Err("unknown terminal".into()),
        ));
        peer.write(&b);
        assert_eq!(
            rx.recv_timeout(T5).unwrap(),
            Err(HostError::remote("no such cwd"))
        );
        assert!(!sh.lock().atts.contains_key(&t2));
    }

    fn adopting_spec(t: Uuid) -> OpenSpec {
        OpenSpec {
            adopt_existing: true,
            ..open_spec(
                t,
                LaunchSpec {
                    agent: Some("claude".into()),
                    session_id: Some("s1".into()),
                    ..LaunchSpec::default()
                },
            )
        }
    }

    #[test]
    fn term_open_sends_adopt_only_with_capability() {
        // An older Daemon would answer a Terminal the caller did not ask for: never sent.
        let sh = shared();
        let mut peer = connect_capable(&sh, vec![], &["term"]);
        let h = handle(&sh);
        let (w, _rx) = res_slot();
        h.term_open(
            adopting_spec(Uuid::new_v4()),
            Arc::new(VecSink::default()),
            w,
        );
        let open = peer.expect("term.open");
        assert!(open["spec"].get("adoptExisting").is_none(), "{open}");

        let sh = shared();
        let mut peer = connect_capable(&sh, vec![], &["term", "term.open-existing"]);
        let h = handle(&sh);
        let (w, _rx) = res_slot();
        h.term_open(
            adopting_spec(Uuid::new_v4()),
            Arc::new(VecSink::default()),
            w,
        );
        let open = peer.expect("term.open");
        assert_eq!(open["spec"]["adoptExisting"], json!(true));
        // The caller's "no" stays no (local migration).
        let (w, _rx) = res_slot();
        h.term_open(
            open_spec(Uuid::new_v4(), LaunchSpec::default()),
            Arc::new(VecSink::default()),
            w,
        );
        let open = peer.expect("term.open");
        assert!(open["spec"].get("adoptExisting").is_none(), "{open}");
    }

    #[test]
    fn term_open_existed_returns_owner_and_drops_requested_sink() {
        let sh = shared();
        let owner = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(owner)], &["term", "term.open-existing"]);
        let h = handle(&sh);
        let t = Uuid::new_v4();
        let (w, rx) = res_slot();
        h.term_open(adopting_spec(t), Arc::new(VecSink::default()), w);
        let open = peer.expect("term.open");
        let attach = peer.expect("term.attach");
        assert_eq!(attach["terminal"], json!(t));
        let mut b = res_frame(
            open["id"].as_u64().unwrap(),
            Ok(json!({"pid": 77, "terminal": owner, "existed": true})),
        );
        // The Daemon has no Terminal under the requested UUID.
        b.extend(res_frame(
            attach["id"].as_u64().unwrap(),
            Err(format!("unknown terminal {t}")),
        ));
        peer.write(&b);
        assert_eq!(
            rx.recv_timeout(T5).unwrap(),
            Ok(OpenReply {
                pid: Some(77),
                terminal: Some(owner),
                existed: true,
                save_uncertain: false
            })
        );
        assert!(!sh.lock().atts.contains_key(&t));
        assert!(!sh.sizes.lock().unwrap().contains_key(&t));
        // An older Daemon's `{pid}` reads as the requested Terminal started.
        let t2 = Uuid::new_v4();
        let (w, rx) = res_slot();
        h.term_open(
            open_spec(t2, LaunchSpec::default()),
            Arc::new(VecSink::default()),
            w,
        );
        let open = peer.expect("term.open");
        let attach = peer.expect("term.attach");
        let mut b = res_frame(open["id"].as_u64().unwrap(), Ok(json!({"pid": 5})));
        b.extend(res_frame(
            attach["id"].as_u64().unwrap(),
            Ok(json!({"exitCode": null})),
        ));
        peer.write(&b);
        assert_eq!(
            rx.recv_timeout(T5).unwrap(),
            Ok(OpenReply {
                pid: Some(5),
                terminal: None,
                existed: false,
                save_uncertain: false
            })
        );
        assert!(sh.lock().atts.contains_key(&t2));
    }

    /// The attach could not even be queued (no request slot left). The open's answer
    /// still decides: an adoption wins, anything else reports the attach's failure.
    #[test]
    fn term_open_attach_enqueue_failure_waits_for_the_open() {
        let sh = shared();
        let owner = Uuid::new_v4();
        let limits = crate::link::LinkLimits {
            max_pending: 1,
            ..Default::default()
        };
        let (mut peer, _l, _, _) = connect_full(
            &sh,
            vec![info(owner)],
            limits,
            &["term", "term.open-existing"],
        );
        let h = handle(&sh);
        let t = Uuid::new_v4();
        let (w, rx) = res_slot();
        h.term_open(adopting_spec(t), Arc::new(VecSink::default()), w);
        let open = peer.expect("term.open");
        // Not answered before the open is.
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        peer.reply(
            open["id"].as_u64().unwrap(),
            Ok(json!({"pid": 9, "terminal": owner, "existed": true})),
        );
        assert_eq!(
            rx.recv_timeout(T5).unwrap(),
            Ok(OpenReply {
                pid: Some(9),
                terminal: Some(owner),
                existed: true,
                save_uncertain: false
            })
        );
        assert!(!sh.lock().atts.contains_key(&t));
        assert!(!sh.sizes.lock().unwrap().contains_key(&t));

        // A started Terminal whose attach was never sent: the attach's failure is answered.
        let t2 = Uuid::new_v4();
        let (w, rx) = res_slot();
        h.term_open(adopting_spec(t2), Arc::new(VecSink::default()), w);
        let open = peer.expect("term.open");
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        peer.reply(
            open["id"].as_u64().unwrap(),
            Ok(json!({"pid": 10, "terminal": t2, "existed": false})),
        );
        let err = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(err.code, HostErrorCode::Busy, "{err:?}");
    }

    /// Attach `sink` and complete it with a reply (no output).
    fn attached(h: &HostHandle, peer: &mut Peer, t: Uuid, sink: Arc<VecSink>) {
        let (w, rx) = res_slot();
        h.term_attach(t, sink, w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        peer.reply(id, Ok(json!({"exitCode": null})));
        rx.recv_timeout(T5).unwrap().unwrap();
    }

    #[test]
    fn retiring_the_old_sink_keeps_the_pending_replacement() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut peer, _link, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let a = Arc::new(VecSink::default());
        attached(&h, &mut peer, t, a.clone());
        // Remount: B's attach is pending while A's receiver goes away.
        let b = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, b.clone(), w);
        let id = peer.expect("term.attach")["id"].as_u64().unwrap();
        a.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut bytes = out_frame(t, b"for A");
        bytes.extend(res_frame(id, Ok(json!({"exitCode": null}))));
        bytes.extend(out_frame(t, b"\x1bcREPLAY"));
        peer.write(&bytes);
        rx.recv_timeout(T5).unwrap().unwrap();
        assert_eq!(b.wait_text("REPLAY"), "\x1bcREPLAY");
        assert!(sh.lock().atts.contains_key(&t));
        // No detach went out: the next message is our probe.
        h.term_input(t, "probe".into(), None, None, None).unwrap();
        assert_eq!(peer.read_json()["t"], "term.input");
    }

    #[test]
    fn stale_attach_completion_is_fenced() {
        let sh = shared();
        let t = Uuid::new_v4();
        let (mut p1, _l1, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        let (w, _rx) = res_slot();
        h.term_attach(t, Arc::new(VecSink::default()), w);
        let old = p1.expect("term.attach")["id"].as_u64().unwrap();
        // A new link takes over and re-attaches; then the old link's reply arrives late.
        let (mut p2, _l2, _) = connect(&sh, vec![info(t)]);
        p2.expect("term.attach");
        let inflight = sh.lock().atts[&t].inflight.clone();
        assert_eq!(inflight.len(), 1);
        p1.reply(old, Ok(json!({"exitCode": null})));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(sh.lock().atts[&t].inflight, inflight);
        // So a list without the Terminal cannot prune it while its re-attach is in flight.
        p2.write(&terminals_frame(vec![]));
        std::thread::sleep(Duration::from_millis(100));
        assert!(sh.lock().atts.contains_key(&t));
    }

    #[test]
    fn attach_timeout_reconnects_and_restores() {
        let sh = shared_with(|c| c.term_timeout = Duration::from_millis(150));
        let t = Uuid::new_v4();
        let (mut p1, _l1, _) = connect(&sh, vec![info(t)]);
        let h = handle(&sh);
        attached(&h, &mut p1, t, Arc::new(VecSink::default()));
        let b = Arc::new(VecSink::default());
        let (w, rx) = res_slot();
        h.term_attach(t, b.clone(), w);
        p1.expect("term.attach"); // never answered
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(e.code, HostErrorCode::Timeout);
        {
            let st = sh.lock();
            assert!(
                st.link_closed && st.link().is_none(),
                "the link is given up"
            );
            assert!(st.atts[&t].pending.is_some(), "the replacement is kept");
        }
        // The reconnect re-attaches into the replacement.
        let (mut p2, _l2, _) = connect(&sh, vec![info(t)]);
        let id = p2.expect("term.attach")["id"].as_u64().unwrap();
        let mut bytes = res_frame(id, Ok(json!({"exitCode": null})));
        bytes.extend(out_frame(t, b"\x1bcBACK"));
        p2.write(&bytes);
        assert_eq!(b.wait_text("BACK"), "\x1bcBACK");
    }

    #[test]
    fn adoption_retries_attachments_refused_by_a_full_queue() {
        let sh = shared();
        let ts: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
        let list: Vec<TerminalInfo> = ts.iter().map(|t| info(*t)).collect();
        let (mut p1, _l1, _) = connect(&sh, list.clone());
        let h = handle(&sh);
        for t in &ts {
            attached(&h, &mut p1, *t, Arc::new(VecSink::default()));
        }
        // The new link takes one request at a time.
        let limits = crate::link::LinkLimits {
            max_pending: 1,
            ..Default::default()
        };
        let (mut p2, l2, gen, left) = connect_with(&sh, list, limits);
        assert_eq!(left, 2);
        let sent_on = |sh: &Shared| {
            sh.lock()
                .atts
                .values()
                .filter(|a| a.attached_gen == gen)
                .count()
        };
        assert_eq!(sent_on(&sh), 1, "only enqueued attaches count as attached");
        for expect_left in [1, 0] {
            let id = p2.expect("term.attach")["id"].as_u64().unwrap();
            // Still full until the reply frees the slot.
            assert_eq!(
                sh.reattach_locked(&mut sh.lock(), gen, &l2),
                expect_left + 1
            );
            p2.reply(id, Ok(json!({"exitCode": null})));
            let deadline = Instant::now() + T5;
            loop {
                let n = sh.reattach_locked(&mut sh.lock(), gen, &l2);
                if n == expect_left {
                    break;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        p2.expect("term.attach");
        assert_eq!(sent_on(&sh), 3);
    }

    /// Sends `term.close` and checks it is the next message on the wire, so nothing was
    /// queued before it.
    fn assert_nothing_sent(h: &HostHandle, peer: &mut Peer, t: Uuid) {
        let (w, _rx) = res_slot();
        h.term_close(t, w);
        let next = peer.read_json();
        assert_eq!(next["t"], "term.close", "{next}");
    }

    fn open_spec(t: Uuid, launch: LaunchSpec) -> OpenSpec {
        OpenSpec {
            terminal: t,
            launch,
            cols: 80,
            rows: 24,
            meta: Map::new(),
            first_message: None,
            adopt_existing: false,
        }
    }

    #[test]
    fn custom_title_update_gate_tracks_current_link_and_classifies_reply() {
        let sh = shared();
        let t = Uuid::new_v4();
        let h = handle(&sh);
        let patch = || {
            Some(
                json!({"customTitle": "Review"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
        };
        let mut peer = connect_capable(&sh, vec![info(t)], &["term"]);
        for value in [
            patch(),
            Some(json!({"customTitle": null}).as_object().unwrap().clone()),
        ] {
            let (w, rx) = res_slot();
            h.term_update(t, None, value, w);
            assert_eq!(
                rx.recv_timeout(T5).unwrap().unwrap_err().code,
                HostErrorCode::Invalid
            );
            assert_nothing_sent(&h, &mut peer, t);
        }
        // Nor the persistent mark, and the end of a session that has it.
        let (w, marked) = res_slot();
        let on = json!({"persistent": true}).as_object().cloned();
        h.term_update(t, None, on, w);
        let (w, ended) = res_slot();
        h.term_end_persistent(t, w);
        for rx in [marked, ended] {
            let error = rx.recv_timeout(T5).unwrap().unwrap_err();
            assert_eq!(error.code, HostErrorCode::Invalid);
        }
        assert_nothing_sent(&h, &mut peer, t);
        // Ordinary title updates remain ungated on the same old Daemon.
        let (w, _rx) = res_slot();
        h.term_update(
            t,
            None,
            Some(json!({"title": "automatic"}).as_object().unwrap().clone()),
            w,
        );
        assert_eq!(peer.expect("term.update")["meta"]["title"], "automatic");

        let mut peer = connect_capable(
            &sh,
            vec![info(t)],
            &[ottiri_protocol::cap::TERM_CUSTOM_TITLE],
        );
        let (w, rx) = res_slot();
        h.term_update(t, None, patch(), w);
        let sent = peer.expect("term.update");
        assert_eq!(sent["meta"]["customTitle"], "Review");
        peer.reply(
            sent["id"].as_u64().unwrap(),
            Err(format!(
                "{} sync failure",
                ottiri_protocol::CUSTOM_TITLE_NOT_DURABLE
            )),
        );
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Indeterminate
        );

        // The old capability must not survive reconnect, even for a clear.
        let mut peer = connect_capable(&sh, vec![info(t)], &["term"]);
        let (w, rx) = res_slot();
        h.term_update(t, None, patch(), w);
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Invalid
        );
        assert_nothing_sent(&h, &mut peer, t);
    }

    #[test]
    fn relaunch_sent_with_capability() {
        let sh = shared();
        let t = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(t)], &["term", "term.relaunch"]);
        let h = handle(&sh);
        let (w, rx) = res_slot();
        h.term_relaunch(t, Some(true), None, w);
        let m = peer.expect("term.relaunch");
        assert_eq!(m["terminal"], json!(t));
        assert_eq!(m["skipPermissions"], json!(true));
        assert!(m.get("startupParameters").is_none(), "{m}");
        peer.reply(
            m["id"].as_u64().unwrap(),
            Ok(json!({"pid": 7, "relaunched": true})),
        );
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(Some(7)));
    }

    #[test]
    fn relaunch_sends_startup_parameters() {
        let sh = shared();
        let t = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(t)], &["term", "term.relaunch"]);
        let h = handle(&sh);
        let (w, rx) = res_slot();
        h.term_relaunch(t, None, Some(vec!["--model opus".into()]), w);
        let m = peer.expect("term.relaunch");
        assert!(m.get("skipPermissions").is_none(), "{m}");
        assert_eq!(m["startupParameters"], json!(["--model opus"]));
        peer.reply(
            m["id"].as_u64().unwrap(),
            Ok(json!({"pid": 8, "relaunched": true})),
        );
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(Some(8)));
        let (w, rx) = res_slot();
        h.term_relaunch(t, Some(false), Some(vec![]), w);
        let m = peer.expect("term.relaunch");
        assert_eq!(m["skipPermissions"], json!(false));
        assert_eq!(m["startupParameters"], json!([]));
        peer.reply(
            m["id"].as_u64().unwrap(),
            Ok(json!({"pid": 9, "relaunched": true})),
        );
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(Some(9)));
    }

    #[test]
    fn term_rights_gated_without_agent_control() {
        use ottiri_protocol::agent_control::RightsChange;
        let sh = shared();
        let t = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(t)], &["term", "term.relaunch"]);
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_rights(
            t,
            RightsChange::Control { on: true },
            Box::new(move |r| tx.send(r).unwrap()),
        );
        let e = rx.recv_timeout(T5).unwrap().unwrap_err();
        assert_eq!(e.code, HostErrorCode::Invalid);
        assert_eq!(crate::RightsError::from_host(e).code, "update-needed");
        assert_nothing_sent(&h, &mut peer, t);
    }

    #[test]
    fn term_rights_wire_shape_and_reply() {
        use ottiri_protocol::agent_control::{RightsChange, TerminalRef};
        let sh = shared();
        let (t, b) = (Uuid::new_v4(), Uuid::new_v4());
        let req = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(t)], &["term", "agent.control"]);
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        let tx2 = tx.clone();
        h.term_rights(
            t,
            RightsChange::Grant {
                request: req,
                target: Some(TerminalRef::local(b)),
                answer_prompts: false,
            },
            Box::new(move |r| tx.send(r).unwrap()),
        );
        let m = peer.expect("term.rights");
        assert_eq!(
            m,
            json!({"t": "term.rights", "id": m["id"], "terminal": t,
                   "change": {"op": "grant", "request": req, "target": {"terminal": b},
                              "answerPrompts": false}})
        );
        let link = json!({"target": {"terminal": b}, "answerPrompts": false,
                          "by": {"kind": "desktop"}, "atMs": 5});
        peer.reply(m["id"].as_u64().unwrap(), Ok(json!({"links": [link]})));
        let rights = rx.recv_timeout(T5).unwrap().unwrap();
        assert_eq!(rights.links.len(), 1);
        assert_eq!(rights.links[0].target, TerminalRef::local(b));

        // A Daemon refusal keeps its code through to the frontend error.
        h.term_rights(
            t,
            RightsChange::Control { on: true },
            Box::new(move |r| tx2.send(r).unwrap()),
        );
        let m = peer.expect("term.rights");
        peer.reply(
            m["id"].as_u64().unwrap(),
            Err("already_held: it already holds Control".into()),
        );
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(
            (e.code.as_str(), e.message.as_str()),
            ("already_held", "it already holds Control")
        );
    }

    #[test]
    fn ring_control_gated_on_agent_peer_and_wire_shape() {
        use ottiri_protocol::agent_control::TerminalRef;
        use ottiri_protocol::peer::ControlChange;
        let sh = shared();
        let t = Uuid::new_v4();
        let holder = TerminalRef {
            host: Some("hkey".into()),
            terminal: t,
        };
        let set = ControlChange::Set {
            holder: holder.clone(),
            generation: 7,
        };
        // A Daemon without rights across Hosts: refused, nothing sent.
        let mut old = connect_capable(&sh, vec![info(t)], &["term", "agent.control"]);
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.ring_control(set.clone(), Box::new(move |r| tx.send(r).unwrap()));
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "update-needed");
        assert_nothing_sent(&h, &mut old, t);

        let sh = shared();
        let mut peer =
            connect_capable(&sh, vec![info(t)], &["term", "agent.control", "agent.peer"]);
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        let tx2 = tx.clone();
        h.ring_control(set, Box::new(move |r| tx.send(r).unwrap()));
        let m = peer.expect("ring.control");
        assert_eq!(
            m,
            json!({"t": "ring.control", "id": m["id"],
                   "change": {"op": "set", "holder": {"host": "hkey", "terminal": t}, "generation": 7}})
        );
        peer.reply(m["id"].as_u64().unwrap(), Ok(json!({"outcome": "applied"})));
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap(),
            json!({"outcome": "applied"})
        );
        // Sent, then the connection closed: the outcome is unknown.
        h.ring_control(
            ControlChange::Remove {
                holder,
                generation: 7,
                at_ms: 9,
            },
            Box::new(move |r| tx2.send(r).unwrap()),
        );
        let m = peer.expect("ring.control");
        assert_eq!(m["change"]["atMs"], json!(9));
        drop(peer);
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "indeterminate", "{e:?}");
    }

    #[test]
    fn term_rights_read_gated_on_its_capability_and_wire_shape() {
        let sh = shared();
        let t = Uuid::new_v4();
        // A Daemon without the read: refused, nothing sent.
        let mut old = connect_capable(&sh, vec![info(t)], &["term", "agent.control", "agent.peer"]);
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_rights_read(t, Box::new(move |r| tx.send(r).unwrap()));
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "update-needed");
        assert_nothing_sent(&h, &mut old, t);

        let sh = shared();
        let mut peer = connect_capable(
            &sh,
            vec![info(t)],
            &["term", "agent.control", "agent.peer", "term.rights.read"],
        );
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        let tx2 = tx.clone();
        h.term_rights_read(t, Box::new(move |r| tx.send(r).unwrap()));
        let m = peer.expect("term.rights.read");
        assert_eq!(
            m,
            json!({"t": "term.rights.read", "id": m["id"], "terminal": t})
        );
        let answer =
            json!({"terminal": t, "rights": {}, "slots": [], "control": [], "bound": true});
        peer.reply(m["id"].as_u64().unwrap(), Ok(answer.clone()));
        assert_eq!(rx.recv_timeout(T5).unwrap().unwrap(), answer);
        // The Daemon's refusal reaches the caller with its code.
        h.term_rights_read(t, Box::new(move |r| tx2.send(r).unwrap()));
        let m = peer.expect("term.rights.read");
        peer.reply(
            m["id"].as_u64().unwrap(),
            Err("unknown_terminal: unknown terminal".into()),
        );
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "unknown_terminal", "{e:?}");
    }

    #[test]
    fn term_control_removed_gated_on_the_debt_capability_and_wire_shape() {
        let sh = shared();
        let t = Uuid::new_v4();
        let mut old = connect_capable(
            &sh,
            vec![info(t)],
            &["term", "agent.control", "agent.peer", "term.rights.read"],
        );
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_control_removed(t, "gkey".into(), 4, Box::new(move |r| tx.send(r).unwrap()));
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "update-needed");
        assert_nothing_sent(&h, &mut old, t);

        let sh = shared();
        let mut peer = connect_capable(
            &sh,
            vec![info(t)],
            &[
                "term",
                "agent.control",
                "agent.peer",
                "term.rights.read",
                "term.control.debt",
            ],
        );
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_control_removed(t, "gkey".into(), 4, Box::new(move |r| tx.send(r).unwrap()));
        let m = peer.expect("term.control.removed");
        assert_eq!(
            m,
            json!({"t": "term.control.removed", "id": m["id"], "terminal": t,
                   "host": "gkey", "generation": 4})
        );
        peer.reply(m["id"].as_u64().unwrap(), Ok(json!({"cleared": true})));
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap(),
            json!({"cleared": true})
        );
    }

    #[test]
    fn term_control_sent_gated_on_the_debt_capability_and_wire_shape() {
        let sh = shared();
        let t = Uuid::new_v4();
        let mut old = connect_capable(
            &sh,
            vec![info(t)],
            &["term", "agent.control", "agent.peer", "term.rights.read"],
        );
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_control_sent(t, "gkey".into(), 4, Box::new(move |r| tx.send(r).unwrap()));
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "update-needed");
        assert_nothing_sent(&h, &mut old, t);

        let sh = shared();
        let mut peer = connect_capable(
            &sh,
            vec![info(t)],
            &[
                "term",
                "agent.control",
                "agent.peer",
                "term.rights.read",
                "term.control.debt",
            ],
        );
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_control_sent(t, "gkey".into(), 4, Box::new(move |r| tx.send(r).unwrap()));
        let m = peer.expect("term.control.sent");
        assert_eq!(
            m,
            json!({"t": "term.control.sent", "id": m["id"], "terminal": t,
                   "host": "gkey", "generation": 4})
        );
        peer.reply(m["id"].as_u64().unwrap(), Ok(json!({"registered": true})));
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap(),
            json!({"registered": true})
        );
    }

    #[test]
    fn term_rights_connection_lost_after_send_is_indeterminate() {
        use ottiri_protocol::agent_control::RightsChange;
        // Not sent (no link): offline, the change certainly did not happen.
        let sh = shared();
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_rights(
            Uuid::new_v4(),
            RightsChange::Control { on: true },
            Box::new(move |r| tx.send(r).unwrap()),
        );
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "offline");
        // Sent, then the peer read it and closed without answering: the Daemon may have
        // applied it.
        let sh = shared();
        let t = Uuid::new_v4();
        let mut peer = connect_capable(&sh, vec![info(t)], &["term", "agent.control"]);
        let h = handle(&sh);
        let (tx, rx) = std::sync::mpsc::channel();
        h.term_rights(
            t,
            RightsChange::Control { on: true },
            Box::new(move |r| tx.send(r).unwrap()),
        );
        peer.expect("term.rights");
        drop(peer);
        let e = crate::RightsError::from_host(rx.recv_timeout(T5).unwrap().unwrap_err());
        assert_eq!(e.code, "indeterminate", "{e:?}");
    }

    #[test]
    fn ring_identity_sent_with_capability() {
        let sh = shared();
        let mut peer = connect_capable(&sh, vec![], &["term", "ring"]);
        let h = handle(&sh);
        let gen = h.status().link_generation;
        assert_eq!(gen, h.link_generation());
        let (w, rx) = res_slot();
        h.ring_identity(gen, w);
        let m = peer.expect("ring.identity");
        peer.reply(m["id"].as_u64().unwrap(), Ok(json!({"name": "x"})));
        assert_eq!(rx.recv_timeout(T5).unwrap(), Ok(json!({"name": "x"})));
    }

    /// A request for the connection the caller saw is never sent on a newer one.
    #[test]
    fn ring_requests_are_fenced_to_their_link_generation() {
        let sh = shared();
        let t = Uuid::new_v4();
        let _old = connect_capable(&sh, vec![], &["term", "ring"]);
        let h = handle(&sh);
        let seen = h.status().link_generation;
        // A reconnect between the caller's check and its dispatch.
        let mut peer = connect_capable(&sh, vec![], &["term", "ring"]);
        assert!(h.status().link_generation > seen);
        let (w, rx) = res_slot();
        h.ring_identity(seen, w);
        assert_eq!(
            rx.recv_timeout(T5).unwrap().unwrap_err().code,
            HostErrorCode::Offline
        );
        assert_nothing_sent(&h, &mut peer, t);
    }
}
