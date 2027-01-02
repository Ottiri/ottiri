//! One worker per Host: while the Relay connection routes and the Host's Daemon is online,
//! a Noise session to it carries the Desktop ↔ Daemon protocol (frames, `hello`, then the
//! `terminals` list the Daemon pushes on every change). A session that ends is opened again
//! with the shared backoff while the Host stays online. No common protocol version is final
//! for that connection of the Host (`NeedsUpdate`): no new session until its presence
//! changes, this phone connects to the Relay again or the app restarts (one fresh
//! negotiation per Relay connection, so an updated Host is found even when its presence
//! looks unchanged).
//!
//! **Version skew** ([`crate::caps`]): the phone's `hello` lists what this app handles;
//! the Daemon's capabilities become the Host's [`HostFeatures`], which gate the Chat View,
//! the Terminal View and requests.
//!
//! **Last known Terminals.** A Host keeps the newest list it got (in memory only) when its
//! session ends, the Daemon goes away or the app goes to the background: the Inbox shows
//! them as stale until the next session has listed them again. Only a refusal, the Host
//! leaving the Roster and forgetting the Ring drop them.
//!
//! **Requests.** While a session is Ready its [`Channel`] is the Host's: features send
//! requests through it and the worker completes them from the Daemon's `res` messages.
//! Pushed conversation entries (`session.append`) go to [`crate::chat`]; Terminal output,
//! `term.size` and `term.exit` to the Terminal View ([`crate::live`]); where this phone's
//! Chat View replies are (`term.submit-state`) to the reply book ([`crate::reply_book`]),
//! which each Ready session asks about the replies an earlier one left waiting.
//!
//! **A bounded `hello`.** A session whose Daemon sends no `hello` within
//! [`HELLO_TIMEOUT`] (it dropped the session, or never took it up) is closed and fails, and
//! is opened again with the backoff, rather than left opening.

use crate::caps::{HostFeatures, MOBILE_CAPABILITIES};
use crate::channel::{Channel, RequestError};
use crate::chat::Target;
use crate::projects::Said;
use crate::ring::{lk, Core};
use crate::types::*;
use ottiri_protocol::backoff::Backoff;
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use ottiri_protocol::msg::{decode_server, ClientMsg, DecodeError, Hello, ServerMsg};
use ottiri_protocol::negotiate::{negotiate, Mismatch, Older};
use ottiri_protocol::ring::relay::sessions::{SessionError, SessionStream, Sessions};
use ottiri_protocol::ring::relay::{Connector, MemberPresence};
use ottiri_protocol::ring::{Role, SignKey};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// How long a new Host session waits for the Daemon's `hello` ([`Config::hello_timeout`]).
///
/// [`Config::hello_timeout`]: crate::ring::Config::hello_timeout
pub(crate) const HELLO_TIMEOUT: Duration = Duration::from_secs(30);

/// What the snapshot shows for one Host, and its worker.
pub(crate) struct Host {
    session: HostSession,
    daemon: Option<DaemonInfo>,
    terminals: Vec<TerminalView>,
    /// Unix ms of the newest list.
    synced_at_ms: Option<u64>,
    /// The current session has delivered its first list: `terminals` are current.
    listed: bool,
    /// Negotiated provenance of the cached list (a new hello is not a new list).
    list_features: Option<HostFeatures>,
    /// What that list says about Projects.
    pub(crate) said: Said,
    worker: Option<Worker>,
    /// `Some(since)`: no common protocol version with the Daemon connected since then, on
    /// this phone's current Relay connection.
    latched: Option<Option<u64>>,
    /// The request path of the current session, while it is Ready.
    conn: Option<Channel>,
    /// Sessions that became Ready so far ([`HostView::session_epoch`]).
    epoch: u64,
    /// Terminal lists received so far ([`HostView::list_revision`]).
    lists: u64,
    /// Lists that changed what a rights change is confirmed against
    /// ([`HostView::rights_revision`]).
    rights_rev: u64,
    /// This phone's push registration with the Host.
    push: PushHostState,
}

impl Host {
    fn new() -> Host {
        Host {
            session: HostSession::Offline,
            daemon: None,
            terminals: vec![],
            synced_at_ms: None,
            listed: false,
            list_features: None,
            said: Said::default(),
            worker: None,
            latched: None,
            conn: None,
            epoch: 0,
            lists: 0,
            rights_rev: 0,
            push: PushHostState::Off,
        }
    }

    /// What a person who types in `terminal` has before them, as the newest list says.
    pub(crate) fn seen(&self, terminal: &uuid::Uuid) -> ottiri_protocol::typing::Seen {
        self.said.typing.get(terminal).copied().unwrap_or_default()
    }

    /// The Daemon of the current (or last) session counts what is typed.
    pub(crate) fn counts_typing(&self) -> bool {
        let it = self.daemon.as_ref();
        it.is_some_and(|d| {
            d.capabilities
                .iter()
                .any(|c| c == ottiri_protocol::cap::TYPED)
        })
    }

    /// The push registration's state ([`crate::push::register_host`]).
    pub(crate) fn set_push(&mut self, s: PushHostState) {
        self.push = s;
    }

    /// The Daemon of the current (or last) session said what it supports.
    pub(crate) fn daemon_known(&self) -> bool {
        self.daemon.is_some()
    }

    /// The current session's request path, while it is Ready.
    pub(crate) fn channel(&self) -> Option<Channel> {
        if self.session == HostSession::Ready {
            self.conn.clone()
        } else {
            None
        }
    }

    /// What the Daemon of the current (or last) session supports; all off before a `hello`.
    pub(crate) fn features(&self) -> HostFeatures {
        self.daemon
            .as_ref()
            .map(|d| HostFeatures::of(&d.capabilities))
            .unwrap_or_default()
    }

    pub(crate) fn read_features(&self) -> Option<HostFeatures> {
        self.daemon
            .as_ref()
            .map(|_| self.list_features.unwrap_or_else(|| self.features()))
    }

    /// What a Chat View watch of Terminal `id` can do now.
    pub(crate) fn chat_target(&self, id: &str) -> Target {
        Target {
            channel: self.channel(),
            supported: self.features().chat_view,
            listed: self.current(),
            has_terminal: self.has_terminal(id),
        }
    }

    /// What the snapshot shows; `unread` is filled in by the caller.
    pub(crate) fn view(&self, member: MemberView) -> HostView {
        HostView {
            member,
            session: self.session.clone(),
            daemon: self.daemon.clone(),
            features: self.read_features(),
            terminals: self.terminals.clone(),
            stale: self.synced_at_ms.is_some() && !self.current(),
            synced_at_ms: self.synced_at_ms,
            session_epoch: self.epoch,
            list_revision: self.lists,
            rights_revision: self.rights_rev,
            push_thread: String::new(),
            push: match self.daemon.as_ref().map(|_| self.features()) {
                None => PushHostState::Off,
                Some(f) if !f.push => PushHostState::Unsupported,
                Some(_) => self.push.clone(),
            },
        }
    }

    /// The current session's number ([`HostView::session_epoch`]).
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// A new list of the current session, received at `at_ms`.
    fn install_list(&mut self, mut list: Vec<TerminalView>, at_ms: u64) {
        self.list_features = Some(self.features());
        // Rights are read only from a Daemon that projects them for a Mobile
        // (`term.rights.mobile`); from any other they are not shown at all (no screen, marks,
        // cards or Inbox state), and the app says to update Ottiri there.
        if !self.features().rights_edit {
            for t in &mut list {
                t.rights = None;
            }
        }
        if rights_basis(&self.terminals) != rights_basis(&list) {
            self.rights_rev += 1;
        }
        self.terminals = list;
        self.synced_at_ms = Some(at_ms);
        self.lists += 1;
        self.listed = true;
    }

    /// The rights revision ([`HostView::rights_revision`]).
    pub(crate) fn rights_revision(&self) -> u64 {
        self.rights_rev
    }

    /// Terminal `id` as the current session listed it; `None` when it is not listed or the
    /// list is not the current session's.
    pub(crate) fn current_terminal(&self, id: &str) -> Option<&TerminalView> {
        if !self.current() {
            return None;
        }
        self.terminals.iter().find(|t| t.id == id)
    }

    /// The current session's Terminals; `None` until this session has listed them (or
    /// while it is not Ready): last known Terminals are no answer to "is it open now".
    pub(crate) fn current_terminals(&self) -> Option<&[TerminalView]> {
        self.current().then_some(self.terminals.as_slice())
    }

    /// The newest list (current or last known).
    pub(crate) fn known_terminals(&self) -> &[TerminalView] {
        &self.terminals
    }

    pub(crate) fn known_terminal(&self, id: &str) -> Option<&TerminalView> {
        self.terminals.iter().find(|t| t.id == id)
    }

    /// `id` is in the newest list (current or last known).
    pub(crate) fn has_terminal(&self, id: &str) -> bool {
        self.terminals.iter().any(|t| t.id == id)
    }

    /// The Terminals come from the current session.
    fn current(&self) -> bool {
        self.session == HostSession::Ready && self.listed
    }

    /// The session is gone (or a new one is starting): the Terminals become last known.
    fn set_session(&mut self, s: HostSession) {
        if s != HostSession::Ready {
            self.listed = false;
            self.conn = None;
        }
        self.session = s;
    }

    /// The Daemon refused this phone: what it showed before is not this phone's to keep.
    fn refused(&mut self, reason: String) {
        self.set_session(HostSession::Refused { reason });
        self.terminals.clear();
        self.synced_at_ms = None;
    }

    pub(crate) fn stop_worker(&mut self) -> Option<Worker> {
        let w = self.worker.take();
        self.conn = None;
        if self.latched.is_none() {
            self.set_session(HostSession::Offline);
            // Capability provenance survives, but a stopped session's registration does not.
            self.push = PushHostState::Off;
        }
        w
    }

    /// Another connection of the Host lifts a `NeedsUpdate`.
    pub(crate) fn presence_changed(&mut self, p: &MemberPresence) {
        if let Some(since) = self.latched {
            let same = matches!(p, MemberPresence::Online { since: s, .. } if *s == since);
            if !same {
                self.latched = None;
                self.set_session(HostSession::Offline);
            }
        }
    }

    /// This phone connected to the Relay again (after the background or a lost connection):
    /// a `NeedsUpdate` gets one fresh negotiation, as the Host may have been updated
    /// meanwhile while its presence looks the same (`since` has a resolution of a second).
    pub(crate) fn relay_connected(&mut self) {
        if self.latched.take().is_some() {
            self.set_session(HostSession::Offline);
        }
    }
}

#[cfg(test)]
impl Host {
    /// A Host whose session number `epoch` is Ready and has listed `list`, from a Daemon
    /// that projects rights for a Mobile.
    pub(crate) fn listed_for_test(list: Vec<TerminalView>, epoch: u64) -> Host {
        let mut h = Host::new();
        h.session = HostSession::Ready;
        h.epoch = epoch;
        h.daemon = Some(DaemonInfo {
            version: "1".into(),
            protocol: 1,
            capabilities: vec![
                ottiri_protocol::cap::AGENT_CONTROL.into(),
                ottiri_protocol::cap::TERM_RIGHTS_MOBILE.into(),
            ],
        });
        h.install_list(list, 1);
        h
    }

    /// A newer list of the same session.
    pub(crate) fn relist_for_test(&mut self, list: Vec<TerminalView>) {
        self.install_list(list, 2);
    }
}

pub(crate) struct Worker {
    id: u64,
    stop: Arc<AtomicBool>,
    stream: Arc<Mutex<Option<SessionStream>>>,
    /// The next wait before another session is skipped ([`hurry`]).
    hurry: Arc<AtomicBool>,
}

impl Worker {
    /// Stops it; the session is closed in order.
    pub(crate) fn stop(self) {
        self.stop.store(true, Ordering::Release);
        if let Some(s) = lk(&self.stream).take() {
            s.close("closed");
        }
    }

    /// From a destructor: the flag only, the worker sees its session end.
    pub(crate) fn stop_nowait(self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// What a rights change is confirmed against, of one list (`rights.rs`): which Terminals it
/// has, in which order, whether each runs an agent and has ended, and each one's rights.
/// Agent Status, last lines and titles are not part of it: they change all the time and
/// never change what a confirmed rights change does.
fn rights_basis(list: &[TerminalView]) -> Vec<(&str, Option<&str>, bool, Option<&RightsView>)> {
    list.iter()
        .map(|t| {
            (
                t.id.as_str(),
                t.agent.as_deref(),
                t.exit_code.is_some(),
                t.rights.as_ref(),
            )
        })
        .collect()
}

/// Brings the workers in line with the head, the link and presence: one per online
/// `daemon` member while the connection routes.
pub(crate) fn reconcile(core: &Arc<Core>) {
    let Some((gen, sessions)) = core.live_sessions() else {
        return;
    };
    let mut stop = vec![];
    {
        let mut st = core.st();
        let routing = st.link == Link::Connected { limited: false };
        let Some(chain) = st.chain.clone() else {
            return;
        };
        let daemons: Vec<SignKey> = chain
            .head()
            .roster()
            .members
            .iter()
            .filter(|m| m.role == Role::Daemon)
            .map(|m| m.sign_key)
            .collect();
        // Hosts no longer in the head.
        let gone: Vec<SignKey> = st
            .hosts
            .keys()
            .filter(|k| !daemons.contains(k))
            .copied()
            .collect();
        for k in gone {
            if let Some(mut h) = st.hosts.remove(&k) {
                stop.extend(h.stop_worker());
            }
            // Out of the Hosts first: a send that still finds it entered before this.
            core.replies.fail_host(k);
            st.reads.retain(|(host, _), _| *host != k);
            st.completion_reads.retain(|(host, _), _| *host != k);
            st.notices.only(|host| *host != k);
            st.carrier.gone(&k.to_b64());
        }
        for k in daemons {
            let since = match st.presence.get(&k) {
                Some(MemberPresence::Online { since, .. }) => Some(*since),
                _ => None,
            };
            let h = st.hosts.entry(k).or_insert_with(Host::new);
            let wanted = routing && since.is_some() && h.latched.is_none();
            if wanted && h.worker.is_none() {
                let w = Worker {
                    id: core.next_worker_id(),
                    stop: Arc::new(AtomicBool::new(false)),
                    stream: Arc::new(Mutex::new(None)),
                    hurry: Arc::new(AtomicBool::new(false)),
                };
                h.set_session(HostSession::Opening);
                let ctx = Ctx {
                    core: Arc::downgrade(core),
                    gen,
                    key: k,
                    id: w.id,
                    stop: w.stop.clone(),
                    slot: w.stream.clone(),
                    hurry: w.hurry.clone(),
                    sessions: sessions.clone(),
                };
                let spawned = std::thread::Builder::new()
                    .name("ottiri-ffi-host".into())
                    .spawn(move || ctx.run());
                if spawned.is_ok() {
                    h.worker = Some(w);
                } else {
                    h.set_session(HostSession::Failed {
                        reason: "no thread".into(),
                    });
                }
            } else if !wanted && h.worker.is_some() {
                stop.extend(h.stop_worker());
            } else if !wanted && h.latched.is_none() {
                h.set_session(HostSession::Offline);
                h.push = PushHostState::Off;
            }
        }
    }
    for w in stop {
        w.stop();
    }
}

/// How a session ended.
enum End {
    /// No common version with the Daemon of that version: final for this connection of the
    /// Host.
    Mismatch(Mismatch, String),
    Refused(String),
    Failed(String),
}

struct Ctx {
    core: Weak<Core>,
    gen: u64,
    key: SignKey,
    id: u64,
    stop: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<SessionStream>>>,
    hurry: Arc<AtomicBool>,
    sessions: Sessions,
}

/// The person asks for the newest state. A Host whose session waits to be opened again is tried
/// now. One that looks connected must answer within `within`, else its session is ended and
/// opened again: the Relay can answer while the Host behind it does not. On a full `line` nobody
/// is judged. Never blocks.
pub(crate) fn hurry(core: &Core, line: &Arc<Connector>, within: Duration) {
    // A second `hello` changes nothing, and every Daemon answers it.
    let ask = mobile_hello(core.protocol(), &core.cfg.app_version);
    let mut ready = vec![];
    for h in core.st().hosts.values() {
        let Some(w) = &h.worker else { continue };
        match (h.channel(), lk(&w.stream).as_ref()) {
            (Some(ch), Some(s)) => ready.push((ch, s.try_clone(), w.hurry.clone())),
            _ => w.hurry.store(true, Ordering::Release),
        }
    }
    // Not under the state's lock: what completes a request may take it.
    for (ch, stream, hurry) in ready {
        let (again, line) = (hurry.clone(), line.clone());
        if line.is_busy() {
            continue;
        }
        // Until it has answered it counts as hurried ([`settled`]).
        hurry.store(true, Ordering::Release);
        let sent = ch.request_then(&ask, within, move |r| match r {
            // Its worker opens the next session at once.
            Err(RequestError::Unanswered(_)) if !line.is_busy() => stream.abort(NO_ANSWER),
            // It never left, or it is only late.
            _ => again.store(false, Ordering::Release),
        });
        if sent.is_err() {
            hurry.store(false, Ordering::Release);
        }
    }
}

/// Whether nothing that [`hurry`] started is still on its way: each Host that can be reached
/// has listed its Terminals or failed.
pub(crate) fn settled(core: &Core) -> bool {
    core.st().hosts.values().all(|h| {
        h.worker.as_ref().is_none_or(|w| {
            let opens = match h.session {
                HostSession::Ready => !h.listed,
                HostSession::Opening => true,
                _ => false,
            };
            !opens && !w.hurry.load(Ordering::Acquire)
        })
    })
}

const NO_ANSWER: &str = "no answer";

impl Ctx {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
            || self
                .core
                .upgrade()
                .is_none_or(|c| c.generation() != self.gen)
    }

    /// Updates this Host if this worker is still its worker.
    fn update(&self, f: impl FnOnce(&mut Host)) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        if self.stopped() {
            return;
        }
        {
            let mut st = core.st();
            match st.hosts.get_mut(&self.key) {
                Some(h) if h.worker.as_ref().is_some_and(|w| w.id == self.id) => f(h),
                _ => return,
            }
        }
        core.changed();
    }

    /// A new list from this worker's session: the Host's Terminals now, and the read marks
    /// of Terminals no longer in it go.
    fn listed(&self, list: Vec<TerminalView>, said: Said) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        if self.stopped() {
            return;
        }
        let pruned = {
            let mut st = core.st();
            let st = &mut *st;
            match st.hosts.get_mut(&self.key) {
                Some(h) if h.worker.as_ref().is_some_and(|w| w.id == self.id) => {
                    h.install_list(list, now_ms());
                    h.said = said;
                    // A Host before the notices lists none: that says nothing about them.
                    let tells = h.features().notices;
                    let seen = tells && st.notices.listed(self.key, &h.terminals);
                    let before = st.reads.len() + st.completion_reads.len();
                    st.reads.retain(|(host, t), _| {
                        *host != self.key || h.terminals.iter().any(|v| v.id == *t)
                    });
                    st.completion_reads.retain(|(host, t), _| {
                        *host != self.key || h.terminals.iter().any(|v| v.id == *t)
                    });
                    seen || st.reads.len() + st.completion_reads.len() != before
                }
                _ => return,
            }
        };
        if pruned {
            core.save_reads();
        }
        core.changed();
        crate::notices::send(&core, self.key);
        core.note_seen_parameters();
        core.chats.listed(self.key);
        core.lives.listed(self.key);
        crate::projects::carry(&core);
    }

    fn config(&self) -> Option<(ottiri_protocol::msg::ProtocolRange, String, Duration)> {
        let core = self.core.upgrade()?;
        Some((
            core.protocol(),
            core.cfg.app_version.clone(),
            core.cfg.backoff_unit,
        ))
    }

    /// Aborts `stream` unless the Daemon's valid `hello` comes within the Core's
    /// [`HELLO_TIMEOUT`]. The valid `hello`, the timeout and the session's end compete for
    /// one decision ([`HelloWatch`]): when the timeout wins, the stream is aborted (never a
    /// clean close, which could wait behind the writer) and a `hello` read after it is not
    /// taken: the session fails without Ready and without resetting the backoff.
    fn watch_hello(&self, stream: &SessionStream) -> Option<HelloWatch> {
        let wait = self.core.upgrade()?.cfg.hello_timeout;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let decided = Arc::new(AtomicU8::new(HELLO_WAITING));
        let d = decided.clone();
        let s = stream.try_clone();
        std::thread::Builder::new()
            .name("ottiri-ffi-hello".into())
            .spawn(move || {
                if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(wait) {
                    if HelloWatch::decide(&d, HELLO_TIMED_OUT) {
                        s.abort(NO_HELLO);
                    }
                }
            })
            .ok()?;
        Some(HelloWatch { decided, _wake: tx })
    }

    fn run(self) {
        let Some((ours, version, unit)) = self.config() else {
            return;
        };
        let mut backoff = Backoff::default();
        while !self.stopped() {
            let end = match self.sessions.open(&self.key) {
                Ok(stream) => {
                    *lk(&self.slot) = Some(stream.try_clone());
                    if self.stopped() {
                        stream.close("closed");
                        return;
                    }
                    let end = self.speak(stream, ours, &version, &mut backoff);
                    lk(&self.slot).take();
                    end
                }
                Err(SessionError::Refused(r)) => End::Refused(r),
                Err(e) => End::Failed(e.to_string()),
            };
            if self.stopped() {
                return;
            }
            match end {
                End::Mismatch(m, daemon_version) => {
                    let since =
                        self.core
                            .upgrade()
                            .and_then(|c| match c.st().presence.get(&self.key) {
                                Some(MemberPresence::Online { since, .. }) => Some(*since),
                                _ => None,
                            });
                    self.update(|h| {
                        h.set_session(needs_update(m, daemon_version));
                        // Nothing this phone can use: no features until a Daemon it speaks with.
                        h.daemon = None;
                        h.latched = Some(since.flatten());
                        h.worker = None;
                    });
                    return;
                }
                End::Refused(reason) => {
                    self.update(|h| h.refused(reason));
                    if !self.stopped() {
                        if let Some(core) = self.core.upgrade() {
                            core.chats.revoke_host(self.key);
                            core.lives.revoke_host(self.key);
                        }
                    }
                }
                End::Failed(reason) => {
                    self.update(|h| h.set_session(HostSession::Failed { reason }))
                }
            }
            let wait = backoff.failed(unit);
            let until = Instant::now() + wait;
            while Instant::now() < until && !self.hurry.load(Ordering::Acquire) {
                if self.stopped() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20).min(wait));
            }
            self.update(|h| h.set_session(HostSession::Opening));
            self.hurry.store(false, Ordering::Release);
        }
    }

    /// `hello`, then the Daemon's messages until the session ends; then every request still
    /// waiting fails and the watches wait for the next session.
    fn speak(
        &self,
        stream: SessionStream,
        ours: ottiri_protocol::msg::ProtocolRange,
        version: &str,
        backoff: &mut Backoff,
    ) -> End {
        let hold = self.core.upgrade().and_then(|c| c.cfg.channel_hold.clone());
        let Some(ch) = Channel::open(stream.try_clone(), self.gen, hold) else {
            return End::Failed("no thread".into());
        };
        let end = self.converse(&stream, &ch, ours, version, backoff);
        ch.fail_all();
        if let Some(core) = self.core.upgrade() {
            core.chats.session_ended(self.key, ch.token());
            core.lives.session_ended(self.key, ch.token());
        }
        end
    }

    fn converse(
        &self,
        stream: &SessionStream,
        ch: &Channel,
        ours: ottiri_protocol::msg::ProtocolRange,
        version: &str,
        backoff: &mut Backoff,
    ) -> End {
        if let Err(e) = ch.send(&mobile_hello(ours, version)) {
            return End::Failed(format!("{e:?}"));
        }
        // Dropped when this returns: the session ended, if nothing was decided before.
        let hello_watch = match self.watch_hello(stream) {
            Some(w) => w,
            None => return End::Failed("no thread".into()),
        };
        let mut r = stream.try_clone();
        loop {
            let frame = match read_frame(&mut r, MAX_FRAME_LEN) {
                Ok(Some(f)) => f,
                Ok(None) => {
                    return End::Failed(stream.ended().unwrap_or_else(|| "closed".into()));
                }
                Err(e) => return End::Failed(e.to_string()),
            };
            ch.hears(now_ms());
            let json = match frame {
                Frame::Json(json) => json,
                Frame::Output { terminal, data } => {
                    if let Some(core) = self.core.upgrade() {
                        core.lives.output(self.key, ch.token(), terminal, data);
                    }
                    continue;
                }
                Frame::Unknown { .. } => continue,
            };
            match decode_server(&json) {
                Ok(ServerMsg::Hello(h)) => match negotiate(ours, h.protocol) {
                    Ok(v) => {
                        // Only the first `hello` decides; one after the timeout is not taken.
                        if !hello_watch.got() {
                            if hello_watch.timed_out() {
                                return End::Failed(NO_HELLO.into());
                            }
                            continue;
                        }
                        backoff.failures = 0;
                        self.hurry.store(false, Ordering::Release);
                        self.update(|host| {
                            // Ready, but the Terminals are last known until this session
                            // lists them.
                            host.listed = false;
                            host.session = HostSession::Ready;
                            host.epoch += 1;
                            host.daemon = Some(DaemonInfo {
                                version: shown_version(&h),
                                protocol: v,
                                capabilities: h.capabilities.clone(),
                            });
                            host.conn = Some(ch.clone());
                            // A new session registers again: the last one's answer is not
                            // this one's.
                            host.push = PushHostState::Off;
                        });
                        if !self.stopped() {
                            if let Some(core) = self.core.upgrade() {
                                core.chats.session_ready(self.key);
                                core.lives.session_ready(self.key);
                                crate::projects::session_ready(&core, self.key);
                                // Every session to a `push` Daemon registers (PUSH.md 1).
                                crate::push::register_host(&core, self.key, ch);
                                // Replies an earlier session left waiting: where are they?
                                core.replies.session_ready(self.key, ch);
                            }
                        }
                    }
                    Err(m) => {
                        stream.close("protocol_mismatch");
                        return End::Mismatch(m, shown_version(&h));
                    }
                },
                Ok(ServerMsg::Terminals { list }) => {
                    let said = Said::of(&list);
                    let list: Vec<TerminalView> = list.iter().map(TerminalView::from).collect();
                    if let Some(core) = self.core.upgrade() {
                        if core.cfg.list_gate.as_ref().is_some_and(|g| !g(&list)) {
                            continue;
                        }
                        core.hook(crate::ring::Phase::Listing);
                    }
                    self.listed(list, said);
                }
                Ok(ServerMsg::Error { code, message }) => {
                    return if code == "forbidden" {
                        End::Refused(message)
                    } else {
                        End::Failed(format!("{code}: {message}"))
                    };
                }
                Ok(ServerMsg::Res(r)) => ch.complete(r.id, r.outcome),
                Ok(ServerMsg::SessionAppend {
                    terminal,
                    gen,
                    reset,
                    session,
                    items,
                    before,
                }) => {
                    if !self.stopped() {
                        if let Some(core) = self.core.upgrade() {
                            core.chats.append(
                                self.key, ch, terminal, gen, reset, session, &items, before,
                            );
                        }
                    }
                }
                Ok(ServerMsg::TermExit { terminal, code }) => {
                    if let Some(core) = self.core.upgrade() {
                        core.lives.exit(self.key, ch.token(), terminal, code);
                    }
                }
                Ok(ServerMsg::TermSize {
                    terminal,
                    cols,
                    rows,
                }) => {
                    if let Some(core) = self.core.upgrade() {
                        core.lives.size(self.key, ch.token(), terminal, cols, rows);
                    }
                }
                Ok(ServerMsg::TermSubmitState {
                    terminal,
                    reply,
                    state,
                    from,
                    left_in_input,
                }) => {
                    if let Some(core) = self.core.upgrade() {
                        // An agent's message (ADR-0012): never one of this phone's replies.
                        if let Some(from) = from {
                            let left = left_in_input
                                && state == ottiri_protocol::msg::ReplyState::Unconfirmed;
                            core.chats.agent_send(
                                self.key,
                                ch,
                                terminal,
                                reply,
                                (&from).into(),
                                left,
                            );
                        } else {
                            core.replies.state(self.key, terminal, reply, state);
                        }
                    }
                }
                // Sent only to the Desktop attending the Terminal, never to a Mobile.
                Ok(ServerMsg::TermOpenUrl { .. }) => {}
                // Ring administration by an agent: sent only to the local Desktop.
                Ok(ServerMsg::DesktopRingAdminNonce { .. })
                | Ok(ServerMsg::DesktopRingAdmin { .. }) => {}
                Err(DecodeError::UnknownType { .. }) => {}
                Err(e) => {
                    stream.close("protocol");
                    return End::Failed(format!("bad message: {e:?}"));
                }
            }
        }
    }
}

/// Why a session without the Daemon's `hello` was closed.
const NO_HELLO: &str = "no hello";

const HELLO_WAITING: u8 = 0;
const HELLO_GOT: u8 = 1;
const HELLO_TIMED_OUT: u8 = 2;
const HELLO_ENDED: u8 = 3;

/// The one decision about a session's `hello` (`Ctx::watch_hello`): the first of a
/// valid `hello`, the timeout and the session's end.
struct HelloWatch {
    decided: Arc<AtomicU8>,
    /// Dropped with the watch: the timer thread wakes and ends.
    _wake: std::sync::mpsc::Sender<()>,
}

impl HelloWatch {
    /// True when `to` is the decision (nothing was decided before).
    fn decide(d: &AtomicU8, to: u8) -> bool {
        d.compare_exchange(HELLO_WAITING, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// A valid `hello` came: true when it is the decision.
    fn got(&self) -> bool {
        Self::decide(&self.decided, HELLO_GOT)
    }

    fn timed_out(&self) -> bool {
        self.decided.load(Ordering::Acquire) == HELLO_TIMED_OUT
    }
}

impl Drop for HelloWatch {
    fn drop(&mut self) {
        Self::decide(&self.decided, HELLO_ENDED);
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(ms)
        .unwrap_or(0)
}

/// The phone's `hello`: its protocol range, app version and what this app handles.
pub(crate) fn mobile_hello(ours: ottiri_protocol::msg::ProtocolRange, version: &str) -> ClientMsg {
    ClientMsg::Hello(Hello {
        protocol: ours,
        version: version.to_string(),
        capabilities: MOBILE_CAPABILITIES.iter().map(|c| c.to_string()).collect(),
        // A build identity is for Ottiri and ottiri-host builds, not the app.
        build: None,
    })
}

/// The version of a Host as people see it: its build, as in Ottiri's window.
fn shown_version(h: &Hello) -> String {
    match &h.build {
        Some(build) => build.name(),
        None => h.version.clone(),
    }
}

/// Which side must update when there is no common version (ottiri-protocol's rule, shared
/// with the Desktop): the Daemon when it is the older side, the app otherwise.
pub(crate) fn needs_update(m: Mismatch, daemon_version: String) -> HostSession {
    let update = match m.older() {
        Older::Theirs => UpdateSide::Daemon,
        Older::Ours => UpdateSide::App,
    };
    HostSession::NeedsUpdate {
        update,
        ours: m.ours.into(),
        theirs: m.theirs.into(),
        daemon_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member() -> MemberView {
        MemberView {
            sign_key: "k".into(),
            name: "h".into(),
            role: RosterRole::Daemon,
            presence: PresenceView::Unknown,
            is_me: false,
        }
    }

    fn listed_host() -> Host {
        let mut h = Host::new();
        h.session = HostSession::Ready;
        h.terminals = vec![TerminalView {
            id: "t".into(),
            agent: Some("claude".into()),
            cwd: "/p".into(),
            title: None,
            custom_title: None,
            persistent: false,
            project: None,
            project_name: None,
            suggested_project: None,
            role: None,
            role_name: None,
            started_by: None,
            managed: false,
            answered: Vec::new(),
            agent_status: None,
            status_at_ms: None,
            background: None,
            completion_attention: None,
            last_line: None,
            notices: vec![],
            waits_for: None,
            waits_text: None,
            artifacts: Vec::new(),
            unread: false,
            exit_code: None,
            created_at_ms: 0,
            skip_permissions: false,
            has_session: true,
            startup_parameters: vec![],
            prompt: None,
            input_held: false,
            own_screen: false,
            talks: true,
            takes_replies: true,
            session_id: Some("sid".into()),
            rights: None,
        }];
        h.synced_at_ms = Some(5);
        h.listed = true;
        h
    }

    #[test]
    fn an_ottiri_host_shows_its_build() {
        let ClientMsg::Hello(mut h) = mobile_hello(ottiri_protocol::PROTOCOL, "1.6.1") else {
            panic!("no hello")
        };
        h.capabilities.clear();
        h.build = Some(ottiri_protocol::build::BuildId {
            commit: "54b4d21fcfeb".into(),
            dirty: None,
            time: 1_798_172_284,
        });
        assert_eq!(shown_version(&h), "2026-12-25 · 54b4d21fcfeb");
        h.build = None;
        assert_eq!(shown_version(&h), "1.6.1");
    }

    #[test]
    fn mobile_hello_lists_its_capabilities() {
        let r = ottiri_protocol::PROTOCOL;
        match mobile_hello(r, "1.2.3") {
            ClientMsg::Hello(h) => {
                assert_eq!(h.protocol, r);
                assert_eq!(h.version, "1.2.3");
                assert!(!h.capabilities.is_empty());
                assert_eq!(h.capabilities, MOBILE_CAPABILITIES);
            }
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn features_follow_the_daemon_and_are_none_before_hello() {
        let mut h = listed_host();
        assert_eq!(h.view(member()).features, None);
        assert!(!h.chat_target("t").supported);
        h.daemon = Some(DaemonInfo {
            version: "1".into(),
            protocol: 1,
            capabilities: vec!["session.stream".into()],
        });
        let f = h.view(member()).features.expect("after hello");
        assert!(f.chat_view && !f.terminal_view);
        assert!(h.chat_target("t").supported);
    }

    #[test]
    fn completion_attention_offline_provenance_does_not_reuse_push_registration() {
        let mut h = listed_host();
        h.daemon = Some(DaemonInfo {
            version: "new".into(),
            protocol: 1,
            capabilities: vec!["term.completion-attention".into(), "push".into()],
        });
        h.list_features = Some(h.features());
        h.push = PushHostState::Registered;
        drop(h.stop_worker());
        let view = h.view(member());
        assert!(view.features.unwrap().completion_attention);
        assert_eq!(view.push, PushHostState::Off);
    }

    #[test]
    fn completion_attention_cached_list_keeps_negotiated_provenance_until_relisted() {
        let mut h = listed_host();
        h.daemon = Some(DaemonInfo {
            version: "new".into(),
            protocol: 1,
            capabilities: vec!["term.completion-attention".into()],
        });
        h.list_features = Some(h.features());
        h.set_session(HostSession::Offline);
        assert!(h.read_features().unwrap().completion_attention);
        drop(h.stop_worker());
        assert!(h.read_features().unwrap().completion_attention);
        // A downgraded new hello is not provenance for the still-cached old list.
        h.daemon = Some(DaemonInfo {
            version: "old".into(),
            protocol: 1,
            capabilities: vec![],
        });
        h.session = HostSession::Ready;
        assert!(!h.features().completion_attention);
        assert!(h.read_features().unwrap().completion_attention);
        // Unknown/cleared provenance must not activate numeric fallback.
        h.daemon = None;
        assert_eq!(h.read_features(), None);
    }

    #[test]
    fn relay_connected_lifts_the_latch_once() {
        let mut h = Host::new();
        h.set_session(needs_update(
            Mismatch {
                ours: ottiri_protocol::PROTOCOL,
                theirs: ottiri_protocol::msg::ProtocolRange { min: 2, max: 2 },
            },
            "9.0.0".into(),
        ));
        h.latched = Some(Some(7));
        // The same presence on the same connection: still latched.
        h.presence_changed(&MemberPresence::Online {
            since: Some(7),
            foreground_until: None,
        });
        assert!(h.latched.is_some());
        h.relay_connected();
        assert_eq!((h.latched, h.session.clone()), (None, HostSession::Offline));
        // Not latched: nothing changes.
        h.set_session(HostSession::Ready);
        h.relay_connected();
        assert_eq!(h.session, HostSession::Ready);
    }

    #[test]
    fn a_failed_or_stopped_session_keeps_terminals_as_stale() {
        let mut h = listed_host();
        assert!(!h.view(member()).stale);
        h.set_session(HostSession::Failed { reason: "x".into() });
        let v = h.view(member());
        assert_eq!(v.terminals.len(), 1);
        assert!(v.stale);
        assert_eq!(v.synced_at_ms, Some(5));
        // Ready again, not listed yet: still stale.
        h.session = HostSession::Ready;
        assert!(h.view(member()).stale);
        drop(h.stop_worker());
        let v = h.view(member());
        assert_eq!(
            (v.session, v.terminals.len(), v.stale),
            (HostSession::Offline, 1, true)
        );
    }

    /// A valid `hello`, the timeout and the session's end make one
    /// decision; a `hello` after the timeout won is not taken (no Ready, no backoff reset).
    #[test]
    fn hello_at_the_deadline_is_one_decision() {
        let watch = || {
            let (tx, _rx) = std::sync::mpsc::channel();
            HelloWatch {
                decided: Arc::new(AtomicU8::new(HELLO_WAITING)),
                _wake: tx,
            }
        };
        // The timeout first: the `hello` read just after it is refused.
        let w = watch();
        assert!(HelloWatch::decide(&w.decided, HELLO_TIMED_OUT));
        assert!(!w.got());
        assert!(w.timed_out());
        // The `hello` first: the timer's decision is refused (no abort).
        let w = watch();
        assert!(w.got());
        assert!(!HelloWatch::decide(&w.decided, HELLO_TIMED_OUT));
        assert!(!w.timed_out());
        // The session ended first: neither the timer nor a late `hello` decide.
        let w = watch();
        let d = w.decided.clone();
        drop(w);
        assert!(!HelloWatch::decide(&d, HELLO_TIMED_OUT));
        assert!(!HelloWatch::decide(&d, HELLO_GOT));
    }
}

#[cfg(test)]
#[path = "hosts_properties.rs"]
mod properties;
