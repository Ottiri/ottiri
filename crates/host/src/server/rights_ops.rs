//! The agent surface (ADR-0012): `agent.op` from `ottirid mcp` on this
//! Host's local socket. A connection whose hello lists `agent.surface` is served here and
//! nowhere else: it is not registered as a client, is sent no `terminals` list and no
//! broadcast, and may send `agent.op` only.
//!
//! Each operation binds its caller first (`super::rights_caller`), then checks the right it
//! needs against the records (`super::rights`; a Link is checked in its target's record), and
//! is logged in one audit line without the text, names or reasons it carries. [`authorize`]
//! is the whole table of who may do what.

use super::inbox::Letter;
use super::letters::From;
use super::outbox::Outbox;
use super::registry::{now_ms, Daemon, Registry, SaveError};
use super::rights::{self, is_agent};
use super::rights_caller::{self, Caller};
use super::role::{self, Role};
use super::terminal::{self, Terminal};
use super::ConnId;
use ottiri_core::launch::LaunchSpec;
use ottiri_protocol::agent_control::InboxAct;
use ottiri_protocol::agent_control::{
    AgentCommand, AgentError, AgentOp, Answered, CallerClaim, CallerKind, ChatSender,
    ChosenProject, Closed, ErrorCode, Grantor, HasRole, Held, InProject, LinkView, Named, Opened,
    ProjectEntry, ReadPage, Relaunched, RequestedRight, RightRequest, RightsChange, SendState,
    Sent, TerminalArg, TerminalEntry, TerminalRef, Whoami, COMMAND_KEEP_MAX_BYTES,
    NOTIFIES_PER_MINUTE, OPENS_PER_MINUTE, OPS_PER_MINUTE, REASON_MAX_CHARS, REQUESTS_MAX,
    REQUESTS_PER_HOUR, SENDER_NAME_MAX_CHARS, SENDS_PER_MINUTE, SEND_HEADER_RESERVE,
    TARGET_HINT_MAX_CHARS,
};
use ottiri_protocol::frame::{Frame, FrameDecoder, MAX_FRAME_LEN};
use ottiri_protocol::msg::{
    decode_inbound, AgentStatus, ClientMsg, DecodeError, Inbound, ReplyState, ReturnReason,
    CHAT_PAGE_MAX, PROMPT_ANSWERED, PROMPT_NO_OPTION, SUBMIT_MAX_BYTES, SUBMIT_NEEDS_YOU,
    SUBMIT_NOT_CHAT, SUBMIT_QUEUE_FULL,
};
use ottiri_protocol::notice::{Notified, NotifyKind, Told, NOTICE_TEXT_MAX_CHARS};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn err(code: ErrorCode, message: impl Into<String>) -> AgentError {
    AgentError::new(code, message)
}

/// The agents an `open` starts, by the name a caller gives.
const AGENTS: &[&str] = &["claude", "codex", "pi", "cursor", "opencode", "antigravity"];
/// The size a Terminal opened from the agent surface starts with, until a Desktop attaches.
const OPEN_SIZE: (u16, u16) = (120, 40);
/// A `read` without `limit`.
const READ_DEFAULT: usize = 50;
/// How long a command waits for the agent's input box before it is taken back.
const COMMAND_WAIT: Duration = Duration::from_secs(5);
/// How long a command that never ended keeps the next one away.
const COMMAND_MAX: Duration = Duration::from_secs(600);
/// How long a sent message's record is kept for `wait`.
const SEND_KEEP: Duration = Duration::from_secs(3600);
/// At most this many sent messages are remembered for `wait` (the oldest go first).
const SENDS_KEPT_MAX: usize = 4096;
/// At most this many (caller, kind) limit windows are tracked; past it the least recently
/// used go.
const LIMITS_TRACKED_MAX: usize = 4096;

// ── Daemon state ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Op,
    Send,
    Open,
    Request,
    RingApprove,
    Notify,
}

impl Kind {
    fn limit(self) -> (usize, Duration) {
        match self {
            Kind::Op => (OPS_PER_MINUTE as usize, Duration::from_secs(60)),
            Kind::Send => (SENDS_PER_MINUTE as usize, Duration::from_secs(60)),
            Kind::Open => (OPENS_PER_MINUTE as usize, Duration::from_secs(60)),
            Kind::Notify => (NOTIFIES_PER_MINUTE as usize, Duration::from_secs(60)),
            Kind::Request => (REQUESTS_PER_HOUR as usize, Duration::from_secs(3600)),
            Kind::RingApprove => (
                ottiri_protocol::ring_admin::APPROVES_PER_10_MIN as usize,
                Duration::from_secs(600),
            ),
        }
    }
}

/// Where a reply id comes from ([`mint_reply`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplyOrigin {
    ThisRun,
    EarlierRun,
    /// Not minted by this Daemon (its key).
    Elsewhere,
}

/// A reply id for a message sent through the surface: a v4-shaped UUID whose first four
/// bytes are the Daemon's run tag, the next four random, and the last eight a keyed hash of
/// the first eight under the Daemon's key, kept across restarts. After a restart an id with a
/// valid hash and another run's tag was this Daemon's and is lost; an id without one never
/// was ([`reply_origin`]).
pub(crate) fn mint_reply(run: [u8; 4], mac: impl Fn(&[u8]) -> [u8; 8]) -> Uuid {
    let mut b = [0u8; 16];
    b[..4].copy_from_slice(&run);
    b[4..8].copy_from_slice(&Uuid::new_v4().as_bytes()[..4]);
    b[6] = (b[6] & 0x0f) | 0x40;
    let m = mac(&b[..8]);
    b[8..].copy_from_slice(&m);
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

pub(crate) fn reply_origin(
    reply: Uuid,
    run: [u8; 4],
    mac: impl Fn(&[u8]) -> [u8; 8],
) -> ReplyOrigin {
    let b = reply.as_bytes();
    let mut m = mac(&b[..8]);
    m[0] = (m[0] & 0x3f) | 0x80;
    if m[..] != b[8..] {
        ReplyOrigin::Elsewhere
    } else if b[..4] == run {
        ReplyOrigin::ThisRun
    } else {
        ReplyOrigin::EarlierRun
    }
}

/// A message sent through the surface, for `wait`.
#[derive(Clone, Debug)]
pub(crate) struct SendRecord {
    pub target: Uuid,
    /// The target's run it was admitted on.
    pub run: u64,
    /// Once its Enter was written: the target's run and its `statusAtMs` right after.
    pub typed: Option<(u64, u64)>,
    /// What tells its text from others.
    pub print: super::attribution::Print,
    /// The target's status as Pi was handed it, and when that was stamped.
    pub handed: Option<(Option<AgentStatus>, u64)>,
    pub at: Instant,
    /// What it is remembered by once typed (`super::attribution`); taken at its Enter.
    pub mark: Option<super::attribution::Typed>,
    /// Its sender, for `term.submit-state` (projected for each Mobile there).
    pub from: Option<ottiri_protocol::agent_control::ChatSender>,
    /// It is a command: how `wait` tells that it is done.
    pub command: Option<Commanded>,
}

/// A command that was given to an agent, with where its session stood before.
#[derive(Clone, Debug)]
pub(crate) struct Commanded {
    pub command: AgentCommand,
    /// The two turns it was given between.
    pub mark: super::rights_fence::TurnMark,
    /// When its Enter was written.
    pub typed: Option<Instant>,
    /// The session it was given in.
    pub session: Option<String>,
    /// That session's file and its length.
    pub file: Option<(ottiri_core::chat::SessionFile, u64)>,
}

/// The agent surface's state in the Daemon.
pub(crate) struct AgentOps {
    limits: Mutex<HashMap<(Uuid, Kind), VecDeque<Instant>>>,
    sends: Mutex<HashMap<Uuid, SendRecord>>,
    /// Signs read cursors: a cursor is accepted only as this Daemon handed it out.
    secret: [u8; 32],
    /// This run of the Daemon, drawn at start: carried by every reply id ([`mint_reply`]).
    run: [u8; 4],
    pub waits: super::rights_wait::Waits,
    /// Between rights changes and the guarded writes they authorize.
    pub fence: super::rights_fence::Fence,
    /// The open surface connections, closed at shutdown.
    surfaces: Mutex<HashMap<ConnId, Arc<Outbox>>>,
    /// Agents' Ring operations.
    pub ring_admin: super::ring_admin::RingAdmin,
    /// The `held` calls that wait for a change: one per caller, `Config::held_waits_max` in all.
    held_waits: Mutex<HeldWaits>,
}

/// At most this many `held` calls wait at once in the Daemon (one per caller: an `ottirid
/// mcp` per agent Terminal); past it a new one is refused `busy`.
pub(crate) const HELD_WAITS_MAX: usize = 64;

/// Who a waiting `held` belongs to: a Terminal, or the user by its process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum HeldKey {
    Terminal(Uuid),
    User(Option<u32>),
}

#[derive(Default)]
struct HeldWaits {
    /// The ticket of each caller's waiting `held`; a newer one ends the older.
    by: HashMap<HeldKey, u64>,
    next: u64,
}

/// A waiting `held`'s place; given back when it ends.
struct HeldSlot<'a> {
    ops: &'a AgentOps,
    key: HeldKey,
    ticket: u64,
}

impl HeldSlot<'_> {
    /// A newer `held` of the same caller took the place.
    fn replaced(&self) -> bool {
        self.ops.held_waits.lock().unwrap().by.get(&self.key) != Some(&self.ticket)
    }
}

impl Drop for HeldSlot<'_> {
    fn drop(&mut self) {
        let mut w = self.ops.held_waits.lock().unwrap();
        if w.by.get(&self.key) == Some(&self.ticket) {
            w.by.remove(&self.key);
        }
    }
}

impl AgentOps {
    /// A place for a waiting `held` of `key`: its own earlier one ends (the newest wins),
    /// and past `max` callers it is refused `busy`.
    fn enter_held(&self, key: HeldKey, max: usize) -> Result<HeldSlot<'_>, AgentError> {
        let ticket = {
            let mut w = self.held_waits.lock().unwrap();
            if !w.by.contains_key(&key) && w.by.len() >= max {
                return Err(err(
                    ErrorCode::Busy,
                    format!("at most {max} callers wait for their rights at once"),
                ));
            }
            w.next += 1;
            let t = w.next;
            w.by.insert(key, t);
            t
        };
        // The one it replaces looks again now.
        self.waits.notify();
        Ok(HeldSlot {
            ops: self,
            key,
            ticket,
        })
    }
}

impl Default for AgentOps {
    fn default() -> Self {
        let mut secret = [0u8; 32];
        secret[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        secret[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let mut run = [0u8; 4];
        run.copy_from_slice(&Uuid::new_v4().as_bytes()[..4]);
        AgentOps {
            limits: Mutex::new(HashMap::new()),
            sends: Mutex::new(HashMap::new()),
            secret,
            run,
            waits: Default::default(),
            fence: Default::default(),
            surfaces: Mutex::new(HashMap::new()),
            ring_admin: Default::default(),
            held_waits: Default::default(),
        }
    }
}

impl AgentOps {
    /// Count one use of `kind` by Terminal `who`, or refuse it (`rate_limited`).
    fn hit(&self, who: Uuid, kind: Kind) -> Result<(), AgentError> {
        let (max, window) = kind.limit();
        let now = Instant::now();
        let mut l = self.limits.lock().unwrap();
        l.retain(|_, q| {
            q.back()
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(3600))
        });
        while l.len() >= LIMITS_TRACKED_MAX && !l.contains_key(&(who, kind)) {
            let oldest = l
                .iter()
                .min_by_key(|(_, q)| q.back().copied())
                .map(|(k, _)| *k);
            match oldest {
                Some(k) => l.remove(&k),
                None => break,
            };
        }
        let q = l.entry((who, kind)).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
            q.pop_front();
        }
        if q.len() >= max {
            let wait = window.saturating_sub(now.duration_since(q[0]));
            return Err(err(
                ErrorCode::RateLimited,
                format!("retry after {} ms", wait.as_millis().max(1)),
            ));
        }
        q.push_back(now);
        Ok(())
    }

    /// Count one operation of a Peer's caller (its key, `rights_caller::peer_key`).
    pub(crate) fn hit_op(&self, who: Uuid) -> Result<(), AgentError> {
        self.hit(who, Kind::Op)
    }

    /// Take back the last use of `kind` by `who` counted by [`AgentOps::hit`]: the use was
    /// refused after all (only admitted sends count).
    fn refund(&self, who: Uuid, kind: Kind) {
        if let Some(q) = self.limits.lock().unwrap().get_mut(&(who, kind)) {
            q.pop_back();
        }
    }

    /// Track an open surface connection until [`AgentOps::closed`].
    pub fn opened(&self, conn: ConnId, ob: &Arc<Outbox>) {
        self.surfaces.lock().unwrap().insert(conn, ob.clone());
    }

    pub fn closed(&self, conn: ConnId) {
        self.surfaces.lock().unwrap().remove(&conn);
    }

    /// Close every surface connection (shutdown): their waits end, their readers see the end.
    pub fn close_all(&self) -> Vec<Arc<Outbox>> {
        let obs: Vec<Arc<Outbox>> = self.surfaces.lock().unwrap().values().cloned().collect();
        for ob in &obs {
            ob.close();
        }
        self.waits.notify();
        obs
    }

    /// The secret read cursors are signed with.
    pub fn secret(&self) -> &[u8] {
        &self.secret
    }

    /// This run of the Daemon: a tag drawn at start, carried by every reply id it mints.
    pub fn run_tag(&self) -> [u8; 4] {
        self.run
    }

    /// The error for a reply id with no record here: `reply_lost` when this Daemon minted it
    /// in an earlier run (it restarted before the message was confirmed), `unknown_reply`
    /// otherwise (never minted here, or minted in this run and no longer kept).
    pub fn unknown_reply(
        &self,
        reply: Uuid,
        mac: impl Fn(&[u8]) -> [u8; 8],
        message: String,
    ) -> AgentError {
        match reply_origin(reply, self.run_tag(), mac) {
            ReplyOrigin::EarlierRun => AgentError::new(
                ErrorCode::ReplyLost,
                "The Daemon restarted before this message was confirmed. It may not have been typed: check with read.",
            ),
            _ => AgentError::new(ErrorCode::UnknownReply, message),
        }
    }

    pub fn send_record(&self, reply: Uuid) -> Option<SendRecord> {
        self.sends.lock().unwrap().get(&reply).cloned()
    }

    pub(crate) fn record_send(&self, reply: Uuid, rec: SendRecord) {
        let mut s = self.sends.lock().unwrap();
        s.retain(|_, r| r.at.elapsed() < SEND_KEEP);
        while s.len() >= SENDS_KEPT_MAX {
            let oldest = s.iter().min_by_key(|(_, r)| r.at).map(|(k, _)| *k);
            match oldest {
                Some(k) => s.remove(&k),
                None => break,
            };
        }
        s.insert(reply, rec);
    }

    /// The command that was typed last into run `run` of `target`.
    fn last_command(&self, target: Uuid, run: u64) -> Option<Commanded> {
        let s = self.sends.lock().unwrap();
        let here = s.values().filter(|r| r.target == target && r.run == run);
        here.filter_map(|r| r.command.clone())
            .filter(|c| c.typed.is_some())
            .max_by_key(|c| c.typed)
    }

    fn forget_send(&self, reply: Uuid) {
        self.sends.lock().unwrap().remove(&reply);
    }

    /// Message `reply`'s Enter was written to the target's run `run`; every status after it
    /// is stamped above `at_ms` (called under the target's status lock). What it is
    /// remembered by, the first time, for the caller to record without locks held.
    pub fn typed(&self, reply: Uuid, run: u64, at_ms: u64) -> Option<super::attribution::Typed> {
        let mark = self.sends.lock().unwrap().get_mut(&reply).and_then(|r| {
            r.typed.get_or_insert((run, at_ms));
            if let Some(c) = &mut r.command {
                c.typed.get_or_insert_with(Instant::now);
            }
            r.mark.take()
        });
        self.waits.notify();
        mark
    }

    /// A turn of run `run` of `target` ended, stamped `at_ms`, and the agent still has the
    /// messages `waiting` to read: that end answers none of them, the next one does. Of messages
    /// with one text the newest wait. Called under the target's status lock.
    pub fn not_read(
        &self,
        target: Uuid,
        run: u64,
        waiting: &[super::attribution::Print],
        at_ms: u64,
    ) {
        let mut sends = self.sends.lock().unwrap();
        for print in waiting {
            let same = sends.values_mut().filter(|it| {
                it.target == target && it.typed.is_some_and(|(r, at)| r == run && at < at_ms)
            });
            let newest = same.filter(|it| it.print == *print).max_by_key(|it| it.at);
            if let Some(it) = newest {
                it.typed = Some((run, at_ms));
            }
        }
    }

    /// Pi was handed message `reply`. What it is remembered by, as [`Self::typed`].
    fn handed(
        &self,
        reply: Uuid,
        status: (Option<AgentStatus>, u64),
    ) -> Option<super::attribution::Typed> {
        let mut sends = self.sends.lock().unwrap();
        let r = sends.get_mut(&reply)?;
        r.handed = Some(status);
        r.mark.take()
    }

    /// Pi has message `reply`, and its status is stamped `at_ms` now. A run that went on when
    /// it was handed over may have ended before: its end is not the answer. When Pi was idle
    /// the answer can be there already, so what counts is how it stood then.
    fn accepted(&self, reply: Uuid, run: u64, at_ms: u64) {
        let handed = self.send_record(reply).and_then(|r| r.handed);
        let at = match handed {
            Some((status, at)) if status != Some(AgentStatus::Working) => at,
            _ => at_ms,
        };
        self.typed(reply, run, at);
    }

    /// The sender of message `reply`, if it is one of the surface's.
    pub fn sender_of(&self, reply: Uuid) -> Option<ottiri_protocol::agent_control::ChatSender> {
        self.sends
            .lock()
            .unwrap()
            .get(&reply)
            .and_then(|r| r.from.clone())
    }
}

// ── The connection ───────────────────────────────────────────────────────

/// One connection of the agent surface.
pub(crate) struct Surface {
    pub d: Arc<Daemon>,
    pub ob: Arc<Outbox>,
    pub conn: ConnId,
    /// Whether it is this Host's own: a direct local connection, or `ottirid mcp`.
    /// The SSH bridge and the Relay are not.
    pub local: bool,
    /// The process at the other end, when known.
    pub pid: Option<u32>,
    /// An in-process connection of the program that runs this Daemon.
    pub embedded: bool,
}

impl Surface {
    /// Serve the connection until it ends, the peer is idle for `surface_idle`, or the
    /// Daemon shuts down. Operations run in order on a worker thread while this one keeps
    /// reading, so a disconnect ends a running `wait` at once.
    pub fn serve(self, reader: &mut impl Read) {
        let me = Arc::new(self);
        let cancel = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<(Option<u64>, Option<CallerClaim>, AgentOp)>();
        let worker = {
            let (me, cancel, busy) = (me.clone(), cancel.clone(), busy.clone());
            std::thread::Builder::new()
                .name(format!("surface-{}", me.conn))
                .spawn(move || {
                    for (id, claim, op) in rx {
                        if !cancel.load(Ordering::SeqCst) {
                            let r = me.op(claim.as_ref(), op, &cancel);
                            super::conn::reply(&me.ob, id, r.map_err(|e| e.wire()));
                        }
                        busy.fetch_sub(1, Ordering::SeqCst);
                    }
                })
        };
        let Ok(worker) = worker else {
            crate::log!(
                "WARN",
                "agent surface {}: no worker thread; closing",
                me.conn
            );
            return;
        };
        let mut frames = FrameDecoder::with_max(MAX_FRAME_LEN);
        let mut buf = vec![0u8; 64 * 1024];
        let mut idle = Instant::now();
        'conn: loop {
            if !me.ob.is_open() {
                break;
            }
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if busy.load(Ordering::SeqCst) > 0 {
                        idle = Instant::now();
                    } else if idle.elapsed() >= me.d.cfg.surface_idle {
                        crate::log!("INFO", "agent surface {}: idle; closing", me.conn);
                        break;
                    }
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            idle = Instant::now();
            frames.feed(&buf[..n]);
            loop {
                let mut j = match frames.next_frame() {
                    Ok(Some(Frame::Json(j))) => j,
                    Ok(Some(Frame::Unknown { .. })) => continue,
                    Ok(None) => break,
                    Ok(Some(Frame::Output { .. })) | Err(_) => break 'conn,
                };
                let decoded = decode_inbound(&j);
                // Device Code words: the wire copies go once decoded.
                if matches!(
                    &decoded,
                    Ok(Inbound {
                        msg: ClientMsg::AgentOp {
                            op: AgentOp::RingApprove { .. },
                            ..
                        },
                        ..
                    }) | Err(ottiri_protocol::msg::DecodeError::Invalid { .. })
                ) {
                    ottiri_protocol::ring_admin::wipe(&mut j);
                    ottiri_protocol::ring_admin::wipe(&mut buf[..n]);
                }
                match decoded {
                    Ok(Inbound {
                        id,
                        msg: ClientMsg::AgentOp { caller, op },
                    }) => {
                        busy.fetch_add(1, Ordering::SeqCst);
                        if tx.send((id, caller, op)).is_err() {
                            break 'conn;
                        }
                    }
                    Ok(Inbound { id, .. }) => super::conn::reply(
                        &me.ob,
                        id,
                        Err(err(
                            ErrorCode::Unsupported,
                            "this connection carries agent.op only",
                        )
                        .wire()),
                    ),
                    Err(DecodeError::Malformed(e)) => {
                        crate::log!(
                            "INFO",
                            "agent surface {}: malformed message ({e}); closing",
                            me.conn
                        );
                        break 'conn;
                    }
                    Err(
                        e @ (DecodeError::UnknownType { id, .. } | DecodeError::Invalid { id, .. }),
                    ) => super::conn::reply(
                        &me.ob,
                        id,
                        Err(err(ErrorCode::BadRequest, e.to_string()).wire()),
                    ),
                }
            }
        }
        // Whatever runs ends now: a wait sees `cancel` at its next wake-up.
        cancel.store(true, Ordering::SeqCst);
        me.d.agent_ops.waits.notify();
        drop(tx);
        let _ = worker.join();
    }

    /// One operation: bound, authorized, done and logged.
    fn op(
        &self,
        claim: Option<&CallerClaim>,
        op: AgentOp,
        cancel: &AtomicBool,
    ) -> Result<Value, AgentError> {
        let t0 = Instant::now();
        let name = op.name();
        let mut who = "-".to_string();
        let mut target = "-".to_string();
        let r = self.run(claim, op, &mut who, &mut target, cancel);
        let outcome = match &r {
            Ok(_) => "ok",
            Err(e) => e.code.as_str(),
        };
        crate::log!(
            "INFO",
            "agent-op caller={who} op={name} target={target} outcome={outcome} ms={}",
            t0.elapsed().as_millis()
        );
        r
    }

    fn run(
        &self,
        claim: Option<&CallerClaim>,
        op: AgentOp,
        who: &mut String,
        target: &mut String,
        cancel: &AtomicBool,
    ) -> Result<Value, AgentError> {
        if !self.local {
            return Err(err(
                ErrorCode::NotLocal,
                "the agent surface is served on this Host's own socket only",
            ));
        }
        let caller = {
            let reg = self.d.reg.lock().unwrap();
            if reg.closed {
                return Err(err(ErrorCode::ShuttingDown, "ottirid is exiting"));
            }
            rights_caller::bind(&reg, claim, self.pid, self.embedded)?
        };
        *who = caller.audit();
        if let Some(t) = caller.terminal() {
            // Waiting for the user's messages is not something the agent does.
            if !matches!(op, AgentOp::Inbox { .. }) {
                self.d.agent_ops.hit(t.id, Kind::Op)?;
            }
        }
        Ops {
            d: &self.d,
            caller: &caller,
            target,
            cancel,
        }
        .dispatch(op)
    }
}

fn to_value<T: serde::Serialize>(v: T) -> Result<Value, AgentError> {
    serde_json::to_value(v).map_err(|e| err(ErrorCode::Failed, e.to_string()))
}

/// The Tab name of a Terminal: its custom name, else the Desktop's title.
pub(crate) fn tab_name(meta: &Map<String, Value>) -> Option<String> {
    ottiri_protocol::terminal_meta::custom_title(meta)
        .or_else(|| meta.get("title").and_then(Value::as_str))
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
}

/// What the right to use a Terminal rests on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Basis {
    User,
    Control,
    Link {
        answer_prompts: bool,
    },
    /// Both are agents of one Project whose switch is on (ADR-0019).
    Team,
}

// ── Authorization: the whole table ───────────────────────────────────────

/// The right an operation needs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Need {
    /// Every caller.
    Any,
    /// An agent Terminal, whatever it holds (`request`; the operation refuses the user and a
    /// shell itself). Used for the tools an agent is shown.
    Agent,
    /// The user (a person's own decision: grant, decline, Control).
    User,
    /// Control or the user.
    Powerful,
    /// Control held by a Terminal; the user does it in the Ottiri app (`ring-remove`, which
    /// refuses the user itself). Used for the tools an agent is shown.
    Control,
    /// A Link to the target, its team, Control or the user.
    Use,
    /// Control, the user, or the project manager in its own Project (ADR-0020).
    Start,
    /// Control, the user, or the project manager that started the target.
    Close,
    /// As [`Need::Use`], but not for a team (ADR-0019): it ends what another agent remembers.
    Command,
    /// A Link with Answer prompts, the user (Control is not enough), or the project manager that
    /// started the target, when the user lets it.
    Answer,
    /// A Link of this Host's (the only kind `link-remove` takes from an agent), Control or
    /// the user. Used for the tools an agent is shown.
    RemoveLink,
    /// Control, the user, or a Ring removal of the caller's own still known (`ring-removal`
    /// reads only the caller's own). Used for the tools an agent is shown.
    Removal,
}

/// Whether a caller that holds `h` can meet `need` for at least one target: the one
/// predicate of who may do what. [`authorize`] decides by it where no target is involved;
/// for a target, that target's record decides, and allows only what this allows. `ottirid
/// mcp` lists a tool by it (`crate::mcp::tools`).
pub(crate) fn may(need: Need, h: &Held) -> bool {
    match need {
        Need::Any => true,
        Need::Agent => !h.user && h.agent,
        Need::User => h.user,
        Need::Powerful => h.user || h.control,
        Need::Control => !h.user && h.control,
        Need::Use => h.user || h.control || h.link || h.team,
        Need::Start | Need::Close => h.user || h.control || h.manager,
        Need::Command => h.user || h.control || h.link,
        Need::Answer => h.user || h.answer_prompts || h.manager_answers,
        Need::RemoveLink => h.user || h.control || h.local_link,
        Need::Removal => h.user || h.control || h.removal,
    }
}

/// What `caller` holds, in short, from its records now (`removal` is left out: see
/// `Ops::held`).
pub(crate) fn held(caller: &Caller) -> Held {
    match caller {
        Caller::User { .. } => Held {
            user: true,
            ..Held::default()
        },
        // A Peer's Links are in this Host's targets' records, not its own: only Control.
        Caller::Peer { .. } => Held {
            agent: true,
            control: control(caller),
            ..Held::default()
        },
        Caller::Terminal { t, .. } => {
            let r = t.rights();
            let led = t
                .team_now()
                .filter(|it| it.manager.as_ref().is_some_and(|it| caller.is(it)));
            Held {
                user: false,
                manager: led.is_some(),
                manager_answers: led.is_some_and(|it| it.answers),
                agent: is_agent(&t.spec()),
                control: r.control,
                link: !r.links.is_empty(),
                team: t.team().is_some(),
                answer_prompts: r.links.iter().any(|l| l.answer_prompts),
                local_link: r.links.iter().any(|l| l.target.is_local()),
                removal: false,
            }
        }
    }
}

pub(crate) fn need(op: &AgentOp) -> Need {
    match op {
        AgentOp::Whoami | AgentOp::Rights { .. } | AgentOp::Request { .. } => Need::Any,
        AgentOp::Held { .. } => Need::Any,
        // Only ever the caller's own (checked in the operation).
        AgentOp::ArtifactPublish { .. }
        | AgentOp::ArtifactList
        | AgentOp::ArtifactDelete { .. }
        | AgentOp::Inbox { .. } => Need::Any,
        AgentOp::Terminals | AgentOp::LinkRemove { .. } => Need::Any,
        AgentOp::Grant { .. } | AgentOp::Decline { .. } | AgentOp::Control { .. } => Need::User,
        AgentOp::Projects | AgentOp::Open { .. } | AgentOp::OpenOn { .. } => Need::Start,
        AgentOp::Close { .. } => Need::Close,
        AgentOp::Name { .. }
        | AgentOp::ProjectMove { .. }
        | AgentOp::RoleSet { .. }
        | AgentOp::ProjectEdit { .. }
        | AgentOp::Relaunch { .. }
        | AgentOp::LinkAdd { .. } => Need::Powerful,
        AgentOp::Command { .. } => Need::Command,
        AgentOp::Send { .. } | AgentOp::Read { .. } | AgentOp::Wait { .. } => Need::Use,
        AgentOp::Answer { .. } => Need::Answer,
        AgentOp::Notify { .. } => Need::Agent,
        // Another Host's alone (`serve_peer_op`).
        AgentOp::Receipts { .. } => Need::Any,
        AgentOp::RingStatus | AgentOp::RingApprove { .. } | AgentOp::RingRemove { .. } => {
            Need::Powerful
        }
        // The Terminal that asked, or the user (checked in the operation).
        AgentOp::RingRemoval { .. } => Need::Any,
    }
}

/// Whether `caller` holds Control (a Peer: Control across Hosts in this Host's record).
fn control(caller: &Caller) -> bool {
    match caller {
        Caller::Peer { control, .. } => control.is_some(),
        _ => caller.terminal().is_some_and(|t| t.rights().control),
    }
}

/// The caller's basis for using `target`, if any, as `target`'s record has it.
fn basis(caller: &Caller, target: &Terminal) -> Option<Basis> {
    let team = || caller.in_team_with(target).then_some(Basis::Team);
    match caller {
        Caller::User { .. } => Some(Basis::User),
        Caller::Peer { .. } => {
            // A Peer never uses a shell, whatever its records say.
            if !is_agent(&target.spec()) {
                return None;
            }
            let link = caller
                .peer_ref()
                .and_then(|h| target.rights().inbound_from(&h).cloned())
                .map(|l| Basis::Link {
                    answer_prompts: l.answer_prompts,
                });
            match link {
                Some(Basis::Link {
                    answer_prompts: true,
                }) => link,
                _ if control(caller) => Some(Basis::Control),
                _ => link.or_else(team),
            }
        }
        Caller::Terminal { t, .. } => {
            let link = target
                .rights()
                .inbound_from(&TerminalRef::local(t.id))
                .map(|l| Basis::Link {
                    answer_prompts: l.answer_prompts,
                });
            match link {
                Some(Basis::Link {
                    answer_prompts: true,
                }) => link,
                _ if t.rights().control => Some(Basis::Control),
                _ => link.or_else(team),
            }
        }
    }
}

/// Check `need` for `caller` (and `target`, for the uses of a Terminal).
fn authorize(caller: &Caller, need: Need, target: Option<&Terminal>) -> Result<(), AgentError> {
    let ok = match need {
        Need::User => {
            if !may(need, &held(caller)) {
                return Err(err(
                    ErrorCode::PersonOnly,
                    "only a person gives this right, in the Ottiri window",
                ));
            }
            true
        }
        Need::Control if caller.is_user() => {
            return Err(err(
                ErrorCode::PersonOnly,
                "a person does this in the Ottiri app",
            ))
        }
        Need::Close => {
            may(Need::Powerful, &held(caller))
                || target.is_some_and(|t| caller.manages(t).is_some())
        }
        // In which Project: `Ops::may_start`.
        Need::Any
        | Need::Agent
        | Need::Start
        | Need::Powerful
        | Need::Control
        | Need::RemoveLink
        | Need::Removal => may(need, &held(caller)),
        Need::Use => target.is_some_and(|t| basis(caller, t).is_some()),
        Need::Command => {
            target.is_some_and(|t| basis(caller, t).is_some_and(|it| it != Basis::Team))
        }
        Need::Answer => target.is_some_and(|t| {
            matches!(
                basis(caller, t),
                Some(
                    Basis::User
                        | Basis::Link {
                            answer_prompts: true
                        }
                )
            ) || caller.manages(t) == Some(true)
        }),
    };
    if ok {
        return Ok(());
    }
    let msg = match (need, target) {
        (Need::Answer, Some(t)) if caller.manages(t).is_some() => {
            format!("the user answers the prompts of {} themselves", t.id)
        }
        (Need::Close, Some(t)) if held(caller).manager => {
            format!(
                "a project manager closes only what it started, and not {}",
                t.id
            )
        }
        (Need::Answer, Some(t)) => format!(
            "answering {}'s prompts needs a Link with Answer prompts; request one",
            t.id
        ),
        (_, Some(t)) => format!("no Link to {}; request one with request", t.id),
        _ => "this needs Control; request it with request".into(),
    };
    Err(err(ErrorCode::NoRight, msg))
}

// ── Operations ───────────────────────────────────────────────────────────

struct Ops<'a> {
    d: &'a Arc<Daemon>,
    caller: &'a Caller,
    target: &'a mut String,
    /// Set when the connection ended or the Daemon shuts down.
    cancel: &'a AtomicBool,
}

fn local_arg(a: &TerminalArg) -> Result<(), AgentError> {
    if a.host.is_some() {
        return Err(err(
            ErrorCode::RemoteUnsupported,
            "a Terminal on another Host cannot be reached yet",
        ));
    }
    Ok(())
}

/// The Project in which `caller` may start sessions as its project manager, and no others.
pub(crate) fn only_in(d: &Daemon, caller: &Caller) -> Option<String> {
    if caller.is_user() || control(caller) {
        return None;
    }
    let team = match caller {
        Caller::Terminal { t, .. } => t.team_now(),
        Caller::Peer { team, .. } => d.projects.team(team.as_ref()?),
        Caller::User { .. } => None,
    }?;
    caller.is(team.manager.as_ref()?).then_some(team.id)
}

impl Ops<'_> {
    /// Whether `caller` may start a session in the Project `chosen`.
    fn may_start(&self, caller: &Caller, chosen: Option<&ChosenProject>) -> Result<(), AgentError> {
        match only_in(self.d, caller) {
            Some(own) if chosen.is_some_and(|it| it.id == own) => Ok(()),
            Some(_) => Err(err(
                ErrorCode::NoRight,
                "a project manager starts sessions in its own project only",
            )),
            None => authorize(caller, Need::Powerful, None),
        }
    }

    fn dispatch(mut self, op: AgentOp) -> Result<Value, AgentError> {
        // This Host knows which Project its Terminal means; another one may not.
        let op = self.chosen(op)?;
        // A Terminal on another Host: that Host decides; nothing of this Host's
        // rights applies to it.
        let op = match super::peer_forward::remote(self.d, op)? {
            super::peer_forward::Route::Local(op) => op,
            super::peer_forward::Route::Remote(host, op) => {
                *self.target = super::peer_forward::audit_target(&host, &op);
                return super::peer_forward::forward(self.d, self.caller, &host, op, self.cancel);
            }
        };
        let need = need(&op);
        if matches!(need, Need::User | Need::Powerful | Need::Start) {
            authorize(self.caller, need, None)?;
        }
        match op {
            AgentOp::Whoami => to_value(self.whoami()),
            AgentOp::Held { after, timeout_s } => self.held(after, timeout_s).and_then(to_value),
            AgentOp::Rights { of } => self.rights(of),
            AgentOp::Request { right, reason } => self.request(right, reason),
            AgentOp::Grant {
                terminal,
                request,
                target,
                answer_prompts,
            } => {
                let target = match target {
                    Some(a) => Some(TerminalRef::local(self.resolve(&a)?.id)),
                    None => None,
                };
                self.person_change(
                    &terminal,
                    RightsChange::Grant {
                        request,
                        target,
                        answer_prompts,
                    },
                )
            }
            AgentOp::Decline { terminal, request } => {
                self.person_change(&terminal, RightsChange::Decline { request })
            }
            AgentOp::Control { terminal, on } => {
                self.person_change(&terminal, RightsChange::Control { on })
            }
            AgentOp::Terminals => {
                let local = self.terminals()?;
                to_value(super::peer_forward::ring_terminals(
                    self.d,
                    self.caller,
                    local,
                    self.cancel,
                ))
            }
            AgentOp::Projects => {
                let local = self.projects()?;
                to_value(super::peer_forward::ring_projects(
                    self.d,
                    self.caller,
                    local,
                    self.cancel,
                ))
            }
            // `remote` sent every other Host's away: this Host's own key.
            AgentOp::OpenOn {
                agent,
                project,
                params,
                first_message,
                skip_permissions,
                chosen,
                role,
                ..
            } => self.open(
                agent,
                project,
                params,
                first_message,
                false,
                skip_permissions,
                chosen,
                role,
                None,
            ),
            AgentOp::Open {
                agent,
                project,
                params,
                first_message,
                shell,
                skip_permissions,
                in_project,
                role,
                ..
            } => {
                let chosen = self.start_in(in_project.as_deref())?;
                self.open(
                    agent,
                    project,
                    params,
                    first_message,
                    shell,
                    skip_permissions,
                    chosen,
                    role,
                    None,
                )
            }
            AgentOp::ProjectMove {
                terminal, chosen, ..
            } => self.project_move(&terminal, chosen),
            AgentOp::RoleSet { terminal, role } => self.role_set(&terminal, &role),
            AgentOp::ProjectEdit { action } => self
                .d
                .projects
                .edit(self.d, self.caller, action)
                .and_then(to_value),
            AgentOp::Close { terminal } => self.close(&terminal),
            AgentOp::Name { terminal, name } => self.name(&terminal, name),
            AgentOp::Relaunch {
                terminal,
                params,
                skip_permissions,
            } => self.relaunch(&terminal, params, skip_permissions),
            AgentOp::Send { target, text, .. } => self.send(&target, text, None),
            AgentOp::Notify { kind, text } => self.notify(kind, &text),
            AgentOp::Receipts { .. } => Err(err(
                ErrorCode::Unsupported,
                "only another Host asks for receipts",
            )),
            AgentOp::Command {
                target,
                command,
                keep,
            } => self.command(&target, command, keep),
            AgentOp::Read {
                target,
                limit,
                before,
            } => self.read(&target, limit, before),
            AgentOp::Wait {
                target,
                reply,
                after,
                run,
                timeout_s,
            } => {
                let t = self.resolve(&target)?;
                authorize(self.caller, Need::Use, Some(&t))?;
                super::rights_wait::wait(
                    self.d,
                    self.caller,
                    &t,
                    target,
                    reply,
                    after,
                    run,
                    timeout_s,
                    self.cancel,
                )
                .inspect(|it| self.d.letters.waited(reply, it.outcome))
                .and_then(to_value)
            }
            AgentOp::Answer {
                target,
                prompt,
                option,
            } => self.answer(&target, prompt, option),
            AgentOp::LinkAdd {
                holder,
                target,
                answer_prompts,
            } => self.link_add(holder, &target, answer_prompts),
            AgentOp::LinkRemove { holder, target } => self.link_remove(holder, &target),
            AgentOp::ArtifactPublish {
                path,
                title,
                artifact,
            } => super::artifacts::publish(
                self.d,
                self.me().map(|t| &**t),
                &path,
                title.as_deref(),
                artifact,
            ),
            AgentOp::Inbox {
                taken,
                refused,
                fresh,
                timeout_s,
                commands,
            } => self.inbox(&taken, &refused, fresh, timeout_s, commands),
            AgentOp::ArtifactList => super::artifacts::of(self.d, self.me().map(|t| &**t)),
            AgentOp::ArtifactDelete { artifact } => {
                super::artifacts::delete(self.d, self.me().map(|t| &**t), artifact)
            }
            AgentOp::RingStatus => self.ring_status(),
            AgentOp::RingApprove { code, expect } => self.ring_approve(code, expect),
            AgentOp::RingRemove { member, reason } => self.ring_remove(member, reason),
            AgentOp::RingRemoval { removal, timeout_s } => super::ring_admin::wait_removal(
                self.d,
                self.caller,
                removal,
                timeout_s,
                self.cancel,
            )
            .and_then(super::ring_admin::value),
        }
    }

    /// A listed Terminal of this Host as the caller names it, among the Terminals the caller
    /// sees: the user and Control see every one, another Terminal itself and its
    /// Links' targets. A hidden Terminal is unknown, whatever is asked of it.
    fn resolve(&mut self, a: &TerminalArg) -> Result<Arc<Terminal>, AgentError> {
        local_arg(a)?;
        let t = {
            let reg = self.d.reg.lock().unwrap();
            let caller = current_caller(&reg, self.caller)?;
            rights_caller::resolve(visible(&reg, &caller), &a.terminal)?
        };
        *self.target = t.id.to_string();
        Ok(t)
    }

    fn me(&self) -> Option<&Arc<Terminal>> {
        self.caller.terminal()
    }

    fn whoami(&self) -> Whoami {
        let host = self.d.ring.sign_key_if_any();
        let host_name = super::ring::host_name();
        match self.caller {
            Caller::User { .. } => Whoami {
                kind: CallerKind::User,
                host,
                host_name,
                terminal: None,
                run: None,
                name: None,
                agent: None,
                project: None,
                in_project: None,
                role: None,
                role_purpose: None,
                team: false,
                manager: false,
                agent_terminal: false,
                rights: None,
            },
            Caller::Peer {
                host,
                host_name,
                terminal,
                run,
                name,
                agent,
                ..
            } => Whoami {
                kind: CallerKind::Terminal,
                host: Some(host.clone()),
                host_name: host_name.clone(),
                terminal: Some(*terminal),
                run: Some(*run),
                name: name.clone(),
                agent: agent.clone(),
                project: None,
                in_project: None,
                role: None,
                role_purpose: None,
                team: false,
                manager: false,
                agent_terminal: true,
                rights: None,
            },
            Caller::Terminal { t, run } => {
                let info = t.info();
                let role = self.d.projects.role(t);
                let manager = role
                    .as_ref()
                    .is_some_and(|it| it.id == ottiri_protocol::roles::MANAGER);
                let (role, role_purpose) = role.map(|it| (it.name, it.purpose)).unzip();
                Whoami {
                    kind: CallerKind::Terminal,
                    host,
                    host_name,
                    terminal: Some(t.id),
                    run: Some(*run),
                    name: tab_name(&info.meta),
                    agent: info.spec.agent.clone(),
                    project: Some(info.spec.cwd.clone()),
                    in_project: self.d.projects.name_of(t),
                    role,
                    role_purpose,
                    team: t.team().is_some(),
                    manager,
                    agent_terminal: is_agent(&info.spec),
                    rights: Some(t.rights()).filter(|r| !r.is_empty()),
                }
            }
        }
    }

    /// `held`: the caller's [`Held`] now, or with `after` the first that differs from it
    /// within the timeout (then the same as `after`). Woken by every published change of the
    /// list (rights changes publish it) and at least once a second; ends with the connection.
    fn held(&self, after: Option<Held>, timeout_s: Option<u64>) -> Result<Held, AgentError> {
        use ottiri_protocol::agent_control::{HELD_WAIT_DEFAULT_S, HELD_WAIT_MAX_S};
        let until = Instant::now()
            + Duration::from_secs(
                timeout_s
                    .unwrap_or(HELD_WAIT_DEFAULT_S)
                    .min(HELD_WAIT_MAX_S),
            );
        let now = || -> Result<Held, AgentError> {
            let reg = self.d.reg.lock().unwrap();
            if reg.closed {
                return Err(err(ErrorCode::ShuttingDown, "ottirid is exiting"));
            }
            let caller = current_caller(&reg, self.caller)?;
            let mut h = held(&caller);
            drop(reg);
            if let Some(t) = caller.terminal() {
                h.removal = super::ring_admin::has_removal(self.d, t.id);
            }
            Ok(h)
        };
        let first = now()?;
        if after != Some(first) {
            return Ok(first);
        }
        let key = match self.caller {
            Caller::Terminal { t, .. } => HeldKey::Terminal(t.id),
            Caller::User { pid } => HeldKey::User(*pid),
            Caller::Peer { .. } => return Err(err(ErrorCode::Unsupported, "held is local")),
        };
        let slot = self
            .d
            .agent_ops
            .enter_held(key, self.d.cfg.held_waits_max)?;
        let waits = &self.d.agent_ops.waits;
        loop {
            let gen = waits.gen();
            let h = now()?;
            if after != Some(h)
                || Instant::now() >= until
                || self.cancel.load(Ordering::SeqCst)
                || slot.replaced()
            {
                return Ok(h);
            }
            waits.sleep(gen, until.min(Instant::now() + Duration::from_secs(1)));
        }
    }

    /// The user's next messages to the calling Pi Terminal, or none after the timeout.
    fn inbox(
        &self,
        taken: &[Uuid],
        refused: &[Uuid],
        mut fresh: bool,
        timeout_s: Option<u64>,
        commands: Option<Vec<ottiri_protocol::msg::AgentCommand>>,
    ) -> Result<Value, AgentError> {
        use ottiri_protocol::agent_control::{InboxMessages, INBOX_WAIT_MAX_S};
        let me = self
            .me()
            .filter(|t| ottiri_core::chat::inbox_agent(&t.spec()).is_some());
        let me = me.ok_or_else(|| err(ErrorCode::NotAgent, "this Terminal has no inbox"))?;
        self.d.inbox.offers(me.id, commands);
        for (reply, state) in self.d.inbox.refused(me.id, refused, Instant::now()) {
            self.d.letters.settled(reply, &state);
            super::replies::tell(self.d, me.id, reply, &state);
            self.d.agent_ops.waits.notify();
        }
        let wait = timeout_s.unwrap_or(INBOX_WAIT_MAX_S).min(INBOX_WAIT_MAX_S);
        let until = Instant::now() + Duration::from_secs(wait);
        let waits = &self.d.agent_ops.waits;
        let mut taken = Some(taken);
        loop {
            let gen = waits.gen();
            {
                let reg = self.d.reg.lock().unwrap();
                if reg.closed {
                    return Err(err(ErrorCode::ShuttingDown, "ottirid is exiting"));
                }
                current_caller(&reg, self.caller)?;
            }
            // Nobody reads the answer any more: hand nothing out.
            if self.cancel.load(Ordering::SeqCst) {
                return to_value(InboxMessages::default());
            }
            let looked = self.hand_out(me, taken.take(), std::mem::take(&mut fresh));
            for (reply, state) in &looked.1 {
                if *state == ReplyState::Sent {
                    let at = me.info().status_at_ms.unwrap_or(0);
                    self.d.agent_ops.accepted(*reply, me.run, at);
                }
                self.d.letters.settled(*reply, state);
                super::replies::tell(self.d, me.id, *reply, state);
            }
            if !looked.1.is_empty() {
                waits.notify();
            }
            if !looked.0.is_empty() || Instant::now() >= until {
                return to_value(InboxMessages { messages: looked.0 });
            }
            waits.sleep(gen, until.min(Instant::now() + Duration::from_secs(1)));
        }
    }

    /// What waits for Pi Terminal `me`, each message only while its sender still may: checked
    /// and handed out with the fence held, as a typed message is (`super::rights_fence`).
    fn hand_out(
        &self,
        me: &Arc<Terminal>,
        taken: Option<&[Uuid]>,
        fresh: bool,
    ) -> (
        Vec<ottiri_protocol::agent_control::InboxMessage>,
        Vec<super::inbox::Change>,
    ) {
        let fence = &self.d.agent_ops.fence;
        let guards = self.d.inbox.guards(me.id);
        let (mut may, mut sessions) = (HashMap::new(), Vec::new());
        let mut held;
        let mut tries = 0;
        loop {
            let resolved: Vec<_> = {
                let reg = self.d.reg.lock().unwrap();
                let all = guards.iter().map(|(_, g)| g.resolve(fence, &reg));
                all.collect()
            };
            held = fence.read();
            let mut moved = false;
            for ((reply, guard), records) in guards.iter().zip(&resolved) {
                let allowed = match guard.enter_session() {
                    Ok(session) => {
                        sessions.push(session);
                        let between =
                            guard.between.is_none() || guard.between == me.between_turns();
                        guard.allows(fence, records, me).map(|ok| ok && between)
                    }
                    Err(()) => Ok(false),
                };
                match allowed {
                    Ok(allowed) => _ = may.insert(*reply, allowed),
                    Err(_) => moved = true,
                }
            }
            tries += 1;
            if !moved || tries == 16 {
                break;
            }
            drop(held);
            may.clear();
            sessions.clear();
        }
        for (reply, status_at) in self.d.inbox.turns(me.id) {
            may.insert(reply, me.in_turn(status_at).is_ok());
        }
        let info = me.info();
        let status = (info.agent_status, info.status_at_ms.unwrap_or(0));
        let looked = self
            .d
            .inbox
            .look(me.id, me.run, taken, fresh, &may, Instant::now());
        for m in &looked.0 {
            self.d.letters.handed(me.id, m.reply);
        }
        // Where the conversation ends now: the message's entry comes after.
        let marks: Vec<_> = looked
            .0
            .iter()
            .filter_map(|m| self.d.agent_ops.handed(m.reply, status)?.at_enter())
            .collect();
        drop(sessions);
        drop(held);
        let session = ottiri_core::chat::stream_session(&info.spec);
        for mark in marks {
            let now = now_ms();
            self.d.attribution.typed(me.id, mark, session, now);
            self.d.last_lines.request(me.id);
        }
        looked
    }

    fn rights(&mut self, of: Option<TerminalArg>) -> Result<Value, AgentError> {
        let t = match of {
            None => self.me().cloned().ok_or_else(|| {
                err(
                    ErrorCode::BadRequest,
                    "the user holds no rights; name a Terminal with of",
                )
            })?,
            Some(a) => {
                let t = self.resolve(&a)?;
                if self.me().is_none_or(|m| m.id != t.id) {
                    authorize(self.caller, Need::Powerful, None)?;
                }
                t
            }
        };
        to_value(t.rights())
    }

    /// The agent tells the user something in its own words.
    fn notify(&self, kind: NotifyKind, text: &str) -> Result<Value, AgentError> {
        let Some(me) = self.me().filter(|t| is_agent(&t.spec())) else {
            return Err(err(
                ErrorCode::NotAgent,
                "only an agent Terminal tells the user something",
            ));
        };
        // Also what a reader takes for a line break, or that turns the text around.
        let plain = |c: char| match c {
            c if c.is_whitespace() || c.is_control() => Some(' '),
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c => Some(c),
        };
        let text: String = text.chars().filter_map(plain).collect();
        let text = text.split(' ').filter(|it| !it.is_empty());
        let text = text.collect::<Vec<_>>().join(" ");
        let chars = text.chars().count();
        if chars == 0 {
            return Err(err(ErrorCode::BadRequest, "the text is empty"));
        }
        if chars > NOTICE_TEXT_MAX_CHARS {
            return Err(err(
                ErrorCode::TooLarge,
                format!("the text has {chars} characters, at most {NOTICE_TEXT_MAX_CHARS}"),
            ));
        }
        self.d.agent_ops.hit(me.id, Kind::Notify)?;
        let managed = me.managed().is_some();
        let told = match kind {
            NotifyKind::Needed => {
                self.d.letters.needs(me.id, text);
                Told::User
            }
            NotifyKind::Done => self.d.letters.says_done(me.id, text, managed),
        };
        to_value(Notified { told })
    }

    fn request(
        &mut self,
        right: RequestedRight,
        reason: Option<String>,
    ) -> Result<Value, AgentError> {
        let Some(me) = self.me().cloned() else {
            return Err(err(
                ErrorCode::NotATerminal,
                "the user needs no rights; only a Terminal requests them",
            ));
        };
        if !is_agent(&me.spec()) {
            return Err(err(
                ErrorCode::NotAgent,
                "a shell holds no rights; only an agent Terminal requests them",
            ));
        }
        let reason = reason
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        if reason
            .as_ref()
            .is_some_and(|r| r.chars().count() > REASON_MAX_CHARS)
        {
            return Err(err(
                ErrorCode::BadRequest,
                format!("the reason is longer than {REASON_MAX_CHARS} characters"),
            ));
        }
        let reg = self.d.reg.lock().unwrap();
        let me = match current_caller(&reg, self.caller)? {
            Caller::Terminal { t, .. } => t,
            Caller::User { .. } | Caller::Peer { .. } => {
                unreachable!("a Terminal caller stays one")
            }
        };
        // Its expired requests end first: they neither count against the limit nor answer
        // for a new one.
        let mut mine = me.rights();
        mine.prune(now_ms());
        let right = match right {
            // A removal is asked with ring-remove, never as a generic request.
            RequestedRight::RingRemove { .. } => {
                return Err(err(
                    ErrorCode::BadRequest,
                    "a removal is asked with ring-remove, not request",
                ))
            }
            RequestedRight::Other { kind } => {
                return Err(err(
                    ErrorCode::BadRequest,
                    format!("unknown right kind {kind:?}: ask for link or control"),
                ))
            }
            RequestedRight::Control => {
                if mine.control {
                    return Err(err(ErrorCode::AlreadyHeld, "this Terminal holds Control"));
                }
                RequestedRight::Control
            }
            RequestedRight::Link {
                target,
                target_hint,
                answer_prompts,
            } => {
                // G2: the target as a full id or as words for the person; never resolved
                // or looked up here, so the answer is the same whether it exists or not.
                let target_hint = target_hint
                    .map(|h| h.trim().to_string())
                    .filter(|h| !h.is_empty());
                if target_hint
                    .as_ref()
                    .is_some_and(|h| h.chars().count() > TARGET_HINT_MAX_CHARS)
                {
                    return Err(err(
                        ErrorCode::BadRequest,
                        format!(
                            "the target hint is longer than {TARGET_HINT_MAX_CHARS} characters"
                        ),
                    ));
                }
                if target.is_none() && target_hint.is_none() {
                    return Err(err(
                        ErrorCode::BadRequest,
                        "name the target: its id, or words that tell the person which it is",
                    ));
                }
                if let Some(target) = &target {
                    if !target.is_local() {
                        return Err(err(
                            ErrorCode::RemoteUnsupported,
                            "a Terminal on another Host cannot be linked yet",
                        ));
                    }
                    if target.terminal == me.id {
                        return Err(err(
                            ErrorCode::SelfTarget,
                            "a Terminal cannot hold a Link to itself",
                        ));
                    }
                    // What it holds already, from its own record only.
                    if let Some(l) = mine.links.iter().find(|l| l.target == *target) {
                        if l.answer_prompts || !answer_prompts {
                            return Err(err(
                                ErrorCode::AlreadyHeld,
                                format!("this Terminal holds a Link to {}", target.terminal),
                            ));
                        }
                    }
                }
                RequestedRight::Link {
                    target: target.map(|t| TerminalRef::local(t.terminal)),
                    target_hint,
                    answer_prompts,
                }
            }
        };
        if let Some(same) = mine.requests.iter().find(|r| r.right == right) {
            return to_value(ottiri_protocol::agent_control::Requested {
                request: same.id,
                pending: true,
            });
        }
        if mine.requests.len() >= REQUESTS_MAX {
            return Err(err(
                ErrorCode::LimitReached,
                format!("at most {REQUESTS_MAX} requests wait at once"),
            ));
        }
        self.d.agent_ops.hit(me.id, Kind::Request)?;
        let id = Uuid::new_v4();
        let mut next = mine;
        next.requests.push(RightRequest {
            id,
            right,
            reason,
            at_ms: now_ms(),
        });
        rights::apply(self.d, &reg, vec![(me.clone(), next)])?;
        crate::log!("INFO", "terminal {} asks for a right (request {id})", me.id);
        to_value(ottiri_protocol::agent_control::Requested {
            request: id,
            pending: true,
        })
    }

    fn person_change(&mut self, a: &TerminalArg, c: RightsChange) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        let mut reg = self.d.reg.lock().unwrap();
        let t = current(&reg, &t)?;
        to_value(rights::change(self.d, &mut reg, &Grantor::User, &t, c)?)
    }

    /// This Host's Terminals the caller sees. A Peer: agent Terminals only, never another
    /// Terminal's pending requests.
    fn terminals(&mut self) -> Result<Vec<TerminalEntry>, AgentError> {
        // Not under the registry lock: git can be asked for it.
        let all: Vec<_> = {
            let reg = self.d.reg.lock().unwrap();
            reg.terminals.values().cloned().collect()
        };
        let name = |t: &Arc<Terminal>| Some((t.id, self.d.projects.name_of(t)?));
        let names: std::collections::HashMap<_, _> = all.iter().filter_map(name).collect();
        let reg = self.d.reg.lock().unwrap();
        let caller = current_caller(&reg, self.caller)?;
        let peer = matches!(caller, Caller::Peer { .. });
        let powerful = caller.is_user() || control(&caller);
        let host = self.d.ring.sign_key_if_any();
        let me = self.me().map(|t| t.id);
        let holder = me.map(TerminalRef::local).or_else(|| caller.peer_ref());
        let mut out = Vec::new();
        for t in reg.terminals.values() {
            if peer && !is_agent(&t.spec()) {
                continue;
            }
            let link = holder.as_ref().and_then(|h| {
                t.rights().inbound_from(h).map(|l| LinkView {
                    answer_prompts: l.answer_prompts,
                })
            });
            let in_team = caller.in_team_with(t);
            if !(powerful || Some(t.id) == me || link.is_some() || in_team) {
                continue;
            }
            let info = t.info();
            out.push(TerminalEntry {
                host: host.clone(),
                terminal: t.id,
                name: tab_name(&info.meta),
                agent: is_agent(&info.spec)
                    .then(|| info.spec.agent.clone().unwrap_or_else(|| "claude".into())),
                project: info.spec.cwd.clone(),
                in_project: names.get(&t.id).cloned(),
                role: self.d.projects.role(t).map(|it| it.name),
                team: in_team,
                yours: caller.manages(t).is_some(),
                takes_no_messages: is_agent(&info.spec)
                    && ottiri_core::chat::chat_agent(&info.spec).is_none(),
                agent_status: info.agent_status,
                status_at_ms: info.status_at_ms,
                exited: info.exit_code.is_some(),
                shell: !is_agent(&info.spec),
                link,
                requests: if powerful && !peer {
                    info.rights.map(|r| r.requests).unwrap_or_default()
                } else {
                    Vec::new()
                },
            });
        }
        Ok(out)
    }

    /// This Host's Projects. For a Peer, shells count for nothing: no shell-only path, no
    /// shell in a count.
    fn projects(&mut self) -> Result<Vec<ProjectEntry>, AgentError> {
        let peer = matches!(self.caller, Caller::Peer { .. });
        let mut by: BTreeMap<String, (Vec<String>, usize)> = BTreeMap::new();
        let mut add = |path: String, agent: Option<&str>, terminal: bool| {
            if path.is_empty() {
                return;
            }
            let e = by.entry(path).or_default();
            if let Some(a) = agent {
                if !e.0.iter().any(|x| x == a) {
                    e.0.push(a.to_string());
                }
            }
            if terminal {
                e.1 += 1;
            }
        };
        let ctx = &self.d.ctx;
        for p in ottiri_core::claude::list_claude_projects(ctx) {
            add(p.path, Some("claude"), false);
        }
        for r in ottiri_core::codex::rollouts(ctx) {
            add(r.meta.cwd, Some("codex"), false);
        }
        for p in ottiri_core::cursor::list_cursor_projects(ctx) {
            add(p.path, Some("cursor"), false);
        }
        for p in ottiri_core::opencode::list_opencode_projects(ctx) {
            add(p.path, Some("opencode"), false);
        }
        for p in ottiri_core::antigravity::list_antigravity_projects(ctx) {
            add(p.path, Some("antigravity"), false);
        }
        {
            let reg = self.d.reg.lock().unwrap();
            for t in reg.terminals.values() {
                let s = t.spec();
                if peer && !is_agent(&s) {
                    continue;
                }
                let agent =
                    is_agent(&s).then(|| s.agent.clone().unwrap_or_else(|| "claude".into()));
                add(s.cwd.clone(), agent.as_deref(), true);
            }
        }
        let host = self.d.ring.sign_key_if_any();
        Ok(by
            .into_iter()
            .map(|(path, (mut agents, terminals))| {
                agents.sort();
                ProjectEntry {
                    host: host.clone(),
                    path,
                    agents,
                    terminals,
                }
            })
            .collect())
    }

    /// Who this caller is as the sender of a message.
    fn sender(&self) -> ChatSender {
        match self.caller {
            Caller::User { .. } => ChatSender::User {
                host_name: super::ring::host_name(),
            },
            Caller::Terminal { t, .. } => terminal_sender(t, super::ring::host_name()),
            // Another Host's Terminal: the Host part is always the session's (its
            // Roster name and verified key's short form); the
            // Terminal's name and agent are as that Host gives them, cleaned.
            Caller::Peer {
                host,
                host_name,
                terminal,
                name,
                agent,
                ..
            } => ChatSender::Terminal {
                terminal: TerminalRef {
                    host: Some(host.clone()),
                    terminal: *terminal,
                },
                name: name
                    .as_deref()
                    .map(super::peer_ops::clean_name)
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| "unnamed".into()),
                agent: agent
                    .as_deref()
                    .filter(|a| AGENTS.contains(a))
                    .unwrap_or("agent")
                    .to_string(),
                host_name: format!(
                    "{} [{}]",
                    super::peer_ops::clean_name(host_name),
                    super::peer_rights::key8(host)
                ),
            },
        }
    }

    /// The first line of a message or first message from this caller.
    fn header(&self) -> String {
        self.sender().line()
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        agent: String,
        project: String,
        params: Vec<String>,
        first_message: Option<String>,
        shell: bool,
        skip_permissions: Option<bool>,
        chosen: Option<ChosenProject>,
        role: Option<String>,
        letter: Option<Uuid>,
    ) -> Result<Value, AgentError> {
        let user = self.caller.is_user();
        if shell && !user {
            return Err(err(
                ErrorCode::PersonOnly,
                "only the user opens a shell; Control opens agents",
            ));
        }
        if skip_permissions.is_some() && !user {
            return Err(err(
                ErrorCode::ForbiddenParam,
                "skipPermissions is set by a person only",
            ));
        }
        if let Some(key) = self.caller.limit_key() {
            self.d.agent_ops.hit(key, Kind::Open)?;
        }
        // Another Host's Terminal opens only in a Project this Host knows.
        if matches!(self.caller, Caller::Peer { .. }) && !role::known_project(&self.d.ctx, &project)
        {
            return Err(err(
                ErrorCode::NotADirectory,
                format!("{project} is not a Project of this Host"),
            ));
        }
        let path = std::path::Path::new(&project);
        if !path.is_absolute() || !path.is_dir() {
            return Err(err(
                ErrorCode::NotADirectory,
                format!("{project} is not a directory (give an absolute path)"),
            ));
        }
        let spec = if shell {
            if !params.is_empty() || first_message.is_some() {
                return Err(err(
                    ErrorCode::BadRequest,
                    "a shell takes no parameters and no first message",
                ));
            }
            LaunchSpec {
                cwd: project.clone(),
                shell_mode: Some("raw".into()),
                shell_command: Some(default_shell()),
                ..Default::default()
            }
        } else {
            if !AGENTS.contains(&agent.as_str()) {
                return Err(err(
                    ErrorCode::UnknownAgent,
                    format!("unknown agent {agent:?} (one of {})", AGENTS.join(", ")),
                ));
            }
            if !user {
                check_allowed_params(&agent, &params)?;
            }
            LaunchSpec {
                agent: Some(agent.clone()),
                cwd: project.clone(),
                skip_permissions: skip_permissions.filter(|s| *s),
                startup_parameters: ottiri_core::startup_params::normalize(
                    (!params.is_empty()).then_some(params),
                ),
                // Opened by an agent: its executable from a fully qualified PATH entry,
                // never a Project's planted one.
                exec_from_path: (!user).then_some(true),
                ..Default::default()
            }
        };
        let first = first_message.map(|m| {
            if user {
                m
            } else {
                format!("{}\n{m}", self.header())
            }
        });
        if let Some(m) = first.as_deref() {
            ottiri_core::first_message_args(&self.d.ctx, &spec, m)
                .map_err(|e| err(ErrorCode::BadRequest, e))?;
        }
        let d = self.d;
        let id = Uuid::new_v4();
        *self.target = id.to_string();
        let role = match role.as_deref() {
            Some(name) if !shell => d.projects.role_named(name)?,
            _ => None,
        };
        let mut meta = super::projects::meta(chosen.as_ref(), role.as_ref());
        if let Some(by) = self.caller.manager_key() {
            meta.insert(ottiri_protocol::projects::STARTED_BY.into(), by.into());
        }
        ottiri_protocol::projects::check_patch(&meta).map_err(|e| err(ErrorCode::BadRequest, e))?;
        // Its own Project is known here. What another Host says about more than that is not for a
        // project manager to bring.
        let learns = may(Need::Powerful, &held(self.caller));
        if let Some(chosen) = chosen.as_ref().filter(|_| learns) {
            let learned = d.projects.learn(d, chosen);
            learned.map_err(|e| err(ErrorCode::SaveFailed, e))?;
        }
        // Given to it as it starts.
        let message = Uuid::new_v4();
        if let Some(text) = first.as_deref() {
            self.writes(message, id, d.attribution.print(text), letter)?;
        }
        let opened = self.start(id, spec, meta, first.as_deref(), message, chosen.as_ref());
        let (t, pid, save_uncertain) = opened.inspect_err(|_| d.letters.returned(message))?;
        d.last_lines.request(id);
        to_value(Opened {
            terminal: id,
            host: d.ring.sign_key_if_any(),
            pid,
            existed: false,
            save_uncertain,
            in_project: d.projects.name_of(&t),
            role: role.map(|it| it.name),
            letter: letter.filter(|_| first.is_some()),
        })
    }

    /// Starts the Terminal `id` of [`Self::open`] with `first`, which is letter `message`: it, its pid
    /// and whether its save is uncertain.
    fn start(
        &self,
        id: Uuid,
        spec: LaunchSpec,
        meta: Map<String, Value>,
        first: Option<&str>,
        message: Uuid,
        chosen: Option<&ChosenProject>,
    ) -> Result<(Arc<Terminal>, Option<u32>, bool), AgentError> {
        let d = self.d;
        let mut reg = d.reg.lock().unwrap();
        if reg.frozen {
            return Err(err(
                ErrorCode::ShuttingDown,
                "ottirid is upgrading or shutting down",
            ));
        }
        self.may_start(&current_caller(&reg, self.caller)?, chosen)?;
        d.check_budget(&reg, id, &spec, &meta)
            .map_err(|e| err(ErrorCode::LimitReached, e))?;
        if first.is_some() {
            d.letters.handed(id, message);
        }
        let t = match terminal::spawn_with(d, id, spec, meta, OPEN_SIZE, now_ms(), first, |_| {}) {
            Ok(t) => t,
            Err(e) => {
                drop(reg);
                if let Some(t) = e.started {
                    t.end_and_wait(d.cfg.kill_grace, Instant::now() + d.cfg.kill_grace * 2);
                }
                return Err(err(ErrorCode::Failed, e.message));
            }
        };
        let pid = t.info().pid;
        reg.terminals.insert(id, t.clone());
        let mut staged = d.stage_settings();
        let (spec, meta) = t.record();
        staged.remember_in(&spec, &meta, t.id);
        let save_uncertain = match d.commit_staged(&reg, None, staged) {
            Ok(()) => false,
            Err(SaveError::Uncertain(e)) => {
                crate::log!(
                    "WARN",
                    "terminal {id} opened, but its save is not confirmed durable: {e}"
                );
                true
            }
            Err(SaveError::NotSaved(e)) => {
                reg.terminals.remove(&id);
                drop(reg);
                t.end_and_wait(d.cfg.kill_grace, Instant::now() + d.cfg.kill_grace * 2);
                return Err(err(ErrorCode::SaveFailed, e));
            }
        };
        d.touch_idle(&mut reg);
        d.broadcast_terminals(&reg);
        Ok((t, pid, save_uncertain))
    }

    /// The Project that this caller names, else its own.
    fn in_project(&self, name: Option<&str>) -> Result<Option<ChosenProject>, AgentError> {
        match name {
            Some(name) => self.d.projects.choose(self.d, name).map(Some),
            None => Ok(self.d.projects.own(self.caller)),
        }
    }

    /// [`Ops::in_project`] for what this caller starts, if it may start it there.
    fn start_in(&self, name: Option<&str>) -> Result<Option<ChosenProject>, AgentError> {
        let chosen = match (name, only_in(self.d, self.caller)) {
            (None, Some(own)) => Some(self.d.projects.exactly(&own)),
            // It learns nothing about the other Projects.
            (Some(name), Some(_)) => self.d.projects.choose(self.d, name).ok(),
            _ => {
                authorize(self.caller, Need::Powerful, None)?;
                self.in_project(name)?
            }
        };
        self.may_start(self.caller, chosen.as_ref())?;
        Ok(chosen)
    }

    /// `op` with the Project it names as another Host can take it. Only for a caller that may
    /// do it here: what this Host knows is not for everyone.
    fn chosen(&self, mut op: AgentOp) -> Result<AgentOp, AgentError> {
        match &mut op {
            AgentOp::OpenOn {
                in_project, chosen, ..
            } => {
                *chosen = self.start_in(in_project.take().as_deref())?;
            }
            AgentOp::ProjectMove {
                project, chosen, ..
            } => {
                authorize(self.caller, Need::Powerful, None)?;
                *chosen = self.in_project(Some(project))?;
            }
            _ => {}
        }
        Ok(op)
    }

    fn project_move(
        &mut self,
        a: &TerminalArg,
        chosen: Option<ChosenProject>,
    ) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        if self.me().is_some_and(|me| me.id == t.id) {
            return Err(err(
                ErrorCode::SelfTarget,
                "no agent moves itself to another project; ask the user to do it",
            ));
        }
        let bad = |e: &str| err(ErrorCode::BadRequest, e);
        let chosen = chosen.ok_or_else(|| bad("name a project, or none"))?;
        let patch = super::projects::meta(Some(&chosen), None);
        ottiri_protocol::projects::check_patch(&patch).map_err(bad)?;
        let learned = self.d.projects.learn(self.d, &chosen);
        learned.map_err(|e| err(ErrorCode::SaveFailed, e))?;
        {
            let reg = self.d.reg.lock().unwrap();
            let t = current(&reg, &t)?;
            recheck(&reg, self.caller, Need::Powerful, Some(&t))?;
            let (spec, meta) = t.updated(None, Some(patch));
            self.d
                .apply_record(&reg, &t, spec, meta)
                .map_err(|e| err(ErrorCode::SaveFailed, String::from(e)))?;
        }
        to_value(InProject {
            in_project: self.d.projects.name_of(&t),
        })
    }

    fn role_set(&mut self, a: &TerminalArg, role: &str) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        if self.me().is_some_and(|me| me.id == t.id) {
            return Err(err(
                ErrorCode::SelfTarget,
                "no agent changes its own role; ask the user to do it",
            ));
        }
        let has = self.d.projects.role(&t);
        if has.is_some_and(|it| it.id == ottiri_protocol::roles::MANAGER) {
            return Err(err(
                ErrorCode::PersonOnly,
                "only the user changes who is the project manager",
            ));
        }
        if !is_agent(&t.spec()) {
            return Err(err(ErrorCode::NotAgent, "a shell has no role"));
        }
        let role = self.d.projects.role_named(role)?;
        let id = role.as_ref().map(|it| it.id.as_str().into());
        let key = ottiri_protocol::roles::META.to_owned();
        let patch = [(key, id.unwrap_or(Value::Null))].into_iter().collect();
        {
            let reg = self.d.reg.lock().unwrap();
            let t = current(&reg, &t)?;
            recheck(&reg, self.caller, Need::Powerful, Some(&t))?;
            let (spec, meta) = t.updated(None, Some(patch));
            self.d
                .apply_record(&reg, &t, spec, meta)
                .map_err(|e| err(ErrorCode::SaveFailed, String::from(e)))?;
        }
        to_value(HasRole {
            role: role.map(|it| it.name),
        })
    }

    fn close(&mut self, a: &TerminalArg) -> Result<Value, AgentError> {
        // Without any right to close it does not learn which Terminals there are. What a Peer
        // started is known only once its target is.
        if self.caller.terminal().is_some() && !may(Need::Close, &held(self.caller)) {
            authorize(self.caller, Need::Close, None)?;
        }
        let t = self.resolve(a)?;
        let mut reg = self.d.reg.lock().unwrap();
        let t = current(&reg, &t)?;
        recheck(&reg, self.caller, Need::Close, Some(&t))?;
        if reg.frozen {
            return Err(err(
                ErrorCode::ShuttingDown,
                "ottirid is upgrading or shutting down",
            ));
        }
        if t.is_unresolved() && t.close_intent() {
            return to_value(Closed {
                closed: true,
                save_uncertain: false,
            });
        }
        if t.persistent() {
            return Err(err(
                ErrorCode::PersonOnly,
                "this Terminal is marked as persistent: only a person can end it, or remove the \
                 mark, in the Ottiri app",
            ));
        }
        if let Some(by) = self.caller.limit_key() {
            self.d.letters.closed_by(t.id, by);
        }
        super::conn::close_listed(self.d, &mut reg, t.clone(), false)
            .map_err(|e| err(ErrorCode::SaveFailed, e))?;
        if self.caller.manages(&t).is_none() {
            let by = match self.caller.is_user() {
                true => "the user",
                false => "another agent",
            };
            super::started::closed(self.d, &t, by);
        } else {
            self.d.letters.closes(self.d, &t, false);
        }
        to_value(Closed {
            closed: true,
            save_uncertain: false,
        })
    }

    fn name(&mut self, a: &TerminalArg, name: Option<String>) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        let mut patch = Map::new();
        patch.insert(
            ottiri_protocol::terminal_meta::CUSTOM_TITLE_KEY.into(),
            name.map_or(Value::Null, Value::String),
        );
        let touched = ottiri_protocol::terminal_meta::normalize_custom_title_patch(&mut patch)
            .map_err(|e| err(ErrorCode::BadName, e.to_string()))?;
        let reg = self.d.reg.lock().unwrap();
        let t = current(&reg, &t)?;
        recheck(&reg, self.caller, Need::Powerful, Some(&t))?;
        let (spec, meta) = t.updated(None, Some(patch));
        self.d
            .apply_record_update(&reg, &t, spec, meta, touched)
            .map_err(|e| match e {
                SaveError::NotSaved(e) => err(ErrorCode::SaveFailed, e),
                SaveError::Uncertain(e) => err(ErrorCode::SaveFailed, e),
            })?;
        let name = ottiri_protocol::terminal_meta::custom_title(&t.info().meta).map(str::to_string);
        to_value(Named { name })
    }

    fn relaunch(
        &mut self,
        a: &TerminalArg,
        params: Option<Vec<String>>,
        skip_permissions: Option<bool>,
    ) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        let user = self.caller.is_user();
        let current_spec = t.spec();
        let startup_parameters = match params {
            None => None,
            Some(p) if user => Some(p),
            Some(p) => {
                // A Terminal caller changes only the allowlisted parameters; everything the
                // user set stays.
                let agent = current_spec
                    .agent
                    .clone()
                    .unwrap_or_else(|| "claude".into());
                check_allowed_params(&agent, &p)?;
                let mut kept: Vec<String> = current_spec
                    .startup_parameters
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| check_allowed_params(&agent, std::slice::from_ref(e)).is_err())
                    .collect();
                kept.extend(p);
                Some(kept)
            }
        };
        if skip_permissions.is_some() && !user {
            return Err(err(
                ErrorCode::ForbiddenParam,
                "skipPermissions is set by a person only",
            ));
        }
        let change = ottiri_core::launch::RelaunchChange {
            skip_permissions,
            startup_parameters,
        };
        // At the replacement, under the lock: the caller still may.
        let recheck: Option<super::relaunch::Recheck> = match self.caller {
            Caller::User { .. } => None,
            Caller::Terminal { .. } | Caller::Peer { .. } => {
                let caller = self.caller.clone();
                Some(super::relaunch::Recheck {
                    session: self.caller.session().cloned(),
                    check: Arc::new(move |reg: &Registry| {
                        recheck(reg, &caller, Need::Powerful, None).map_err(|e| e.wire())
                    }),
                })
            }
        };
        let (tx, rx) = mpsc::channel();
        super::relaunch::start(
            self.d,
            t.id,
            change,
            Role::Desktop,
            recheck,
            Box::new(move |r| {
                let _ = tx.send(r);
            }),
        );
        let r = rx
            .recv()
            .map_err(|_| err(ErrorCode::Failed, "the relaunch ended without an answer"))?;
        match r {
            Ok(v) => to_value(Relaunched {
                pid: v["pid"].as_u64().map(|p| p as u32),
                relaunched: v["relaunched"].as_bool().unwrap_or(false),
            }),
            Err(e) => Err(AgentError::parse(&e)).map_err(|mut e: AgentError| {
                if e.code == ErrorCode::Failed && e.message.contains("startup parameter") {
                    e.code = ErrorCode::ForbiddenParam;
                }
                e
            }),
        }
    }

    /// `letter`: the id that another Host gave the message.
    fn send(
        &mut self,
        a: &TerminalArg,
        text: String,
        letter: Option<Uuid>,
    ) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        if self.me().is_some_and(|m| m.id == t.id) {
            return Err(err(
                ErrorCode::SelfTarget,
                "a Terminal cannot send to itself",
            ));
        }
        authorize(self.caller, Need::Use, Some(&t))?;
        let spec = t.spec();
        check_takes_messages(&t, &spec)?;
        if text.trim().is_empty() {
            return Err(err(ErrorCode::BadRequest, "the message is empty"));
        }
        let max = SUBMIT_MAX_BYTES - SEND_HEADER_RESERVE;
        if text.len() > max {
            return Err(err(
                ErrorCode::TooLarge,
                format!("the message is {} bytes, at most {max}", text.len()),
            ));
        }
        let from = self.sender();
        let full = format!("{}\n{text}", from.line());
        self.type_into(&t, from, full, letter, None)
    }

    /// Type one of the agent's own commands into `a`: only between two turns, and never later
    /// than a moment after it was asked for. A command that waits in a queue would hit a
    /// conversation that has gone on.
    fn command(
        &mut self,
        a: &TerminalArg,
        command: AgentCommand,
        keep: Option<String>,
    ) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        if self.me().is_some_and(|m| m.id == t.id) {
            return Err(err(
                ErrorCode::SelfTarget,
                "a Terminal cannot run a command in itself",
            ));
        }
        authorize(self.caller, Need::Command, Some(&t))?;
        let spec = t.spec();
        check_takes_messages(&t, &spec)?;
        let agent = ottiri_core::chat::chat_agent(&spec);
        let text = command_text(agent, command, keep.as_deref())?;
        // A turn that just began is reported a moment later.
        let mark = loop {
            match t.between_turns() {
                Some(mark) => break mark,
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let info = t.info();
        if info.permission_prompt.is_some() || info.agent_status == Some(AgentStatus::NeedsYou) {
            return Err(err(
                ErrorCode::NeedsYou,
                format!("{} asks the user something first", t.id),
            ));
        }
        let busy = |why: &str| Err(err(ErrorCode::Busy, format!("{} {why}", t.id)));
        if info.agent_status == Some(AgentStatus::Working) {
            return busy("is working: wait until it has finished its turn");
        }
        if info.input_held || info.own_screen {
            return busy("has unsent text or a screen of its own open in its Terminal");
        }
        if self.d.replies.waiting(t.id) > 0 || self.d.inbox.waiting(t.id) {
            return busy("has a message waiting for it: wait until that is answered");
        }
        // No status shows that an agent compacts. One that never says how it ended does not
        // block for ever.
        if let Some(c) = self.d.agent_ops.last_command(t.id, t.run) {
            let ago = c.typed.map_or(COMMAND_MAX, |at| at.elapsed());
            let moved = info.status_at_ms.is_some_and(|at| at > c.mark.status);
            if !moved && ago < COMMAND_MAX && super::rights_wait::command_end(&t, &c).is_none() {
                return busy("still runs the command before this one: wait for that");
            }
        }
        let file: Option<(ottiri_core::chat::SessionFile, u64)> =
            ottiri_core::chat::session_file_within(&self.d.ctx, &spec, 100_000)
                .and_then(|sf| Some((sf.clone(), ottiri_core::chat::open(&sf)?)))
                .and_then(|(sf, f)| Some((sf, f.metadata().ok()?.len())));
        if file.is_none() && command == AgentCommand::Compact {
            return Err(err(
                ErrorCode::BadRequest,
                format!("{} has no conversation to compact yet", t.id),
            ));
        }
        let given = Commanded {
            command,
            mark,
            typed: None,
            session: spec.session_id.clone(),
            file,
        };
        let from = self.sender();
        let mut sent = self.type_into(&t, from, text, None, Some(given))?;
        let reply: Uuid = serde_json::from_value(sent["reply"].clone())
            .map_err(|e| err(ErrorCode::Failed, e.to_string()))?;
        let until = Instant::now() + COMMAND_WAIT;
        loop {
            let states = super::inbox::states(self.d, t.id, &[reply]);
            let mut state = states.into_iter().next().map(|s| s.state);
            if state == Some(ReplyState::Queued) && Instant::now() >= until {
                let pi = self.d.inbox.cancel(t.id, reply);
                state = Some(pi.unwrap_or_else(|| self.d.replies.cancel(t.id, reply)));
            }
            let state = match state {
                Some(ReplyState::Queued | ReplyState::Typing) => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Some(ReplyState::Sent) => SendState::Sent,
                Some(ReplyState::Returned { reason }) => {
                    // Nothing was typed. A right taken back meanwhile says so itself.
                    let t = self.resolve(a)?;
                    authorize(self.caller, Need::Use, Some(&t))?;
                    let (code, why) = match reason {
                        ReturnReason::NeedsYou => {
                            (ErrorCode::NeedsYou, "asks the user something first")
                        }
                        ReturnReason::Ended => (ErrorCode::Exited, "has ended"),
                        ReturnReason::Cancelled if Instant::now() < until => (
                            ErrorCode::Busy,
                            "began a turn: wait until it has finished it",
                        ),
                        _ if agent == Some(ottiri_core::chat::ChatAgent::Pi) => (
                            ErrorCode::Busy,
                            "refused it, as Pi does while its conversation is too short to compact",
                        ),
                        _ => (ErrorCode::Busy, "does not show a free input box"),
                    };
                    return Err(err(code, format!("{} {why}: nothing was changed", t.id)));
                }
                Some(ReplyState::Unconfirmed) => SendState::Unconfirmed,
                // Forgotten with its Terminal, which closed before anything was typed.
                _ => {
                    self.resolve(a)?;
                    return Err(err(ErrorCode::Exited, format!("{} has ended", t.id)));
                }
            };
            sent["state"] = to_value(state)?;
            if state == SendState::Unconfirmed {
                sent["leftInInput"] = ottiri_core::chat::typed_agent(&spec).is_some().into();
            }
            return Ok(sent);
        }
    }

    /// Hand `full` to the reply queue of `t` in the name of `from`: [`Sent`].
    fn type_into(
        &mut self,
        t: &Arc<Terminal>,
        from: ChatSender,
        full: String,
        letter: Option<Uuid>,
        command: Option<Commanded>,
    ) -> Result<Value, AgentError> {
        if t.is_exited() {
            return Err(err(
                ErrorCode::Exited,
                format!("{}'s process has ended", t.id),
            ));
        }
        let me = self.caller.limit_key();
        if let Some(me) = me {
            self.d.agent_ops.hit(me, Kind::Send)?;
        }
        let spec = t.spec();
        let mark = self.d.attribution.typed_as(
            &full,
            from.clone(),
            ottiri_core::chat::stream_session(&spec).map(str::to_string),
            ottiri_core::chat::session_file_within(&self.d.ctx, &spec, 100_000)
                .or_else(|| ottiri_core::chat::coming_file(&self.d.ctx, &spec)),
        );
        let reply = mint_reply(self.d.agent_ops.run_tag(), |b| {
            self.d.attribution.reply_mac(b)
        });
        let run = t.run;
        let check = super::rights_fence::WriteCheck {
            target: t.id,
            target_run: run,
            sender: sender(self.caller),
            answer: false,
            reply: Some(reply),
            between: command.as_ref().map(|c| c.mark),
        };
        let given = command.as_ref().map(|c| c.command);
        if given.is_none() {
            self.writes(reply, t.id, mark.print(), letter)?;
        } else if !self.caller.is_user() {
            // What comes of a command of an agent is no work of the user's.
            let nobody = super::letters::From::Nobody;
            self.d
                .letters
                .reserve(self.d, reply, nobody, t.id, mark.print());
        }
        self.d.agent_ops.record_send(
            reply,
            SendRecord {
                target: t.id,
                run,
                typed: None,
                print: mark.print(),
                handed: None,
                at: Instant::now(),
                mark: Some(mark),
                from: Some(from),
                command,
            },
        );
        let status_at_ms = t.info().status_at_ms;
        let mobile = role::sees(Role::Mobile, &spec);
        let agent = ottiri_core::chat::chat_agent(&spec);
        let make = || -> Result<super::replies::Payload, String> {
            let text = ottiri_protocol::msg::submit_reply(&full, 0).map_err(|e| e.to_string())?;
            let typing = terminal::Typing::reply(&[], text.as_deref()).guarded(check.clone());
            Ok(super::replies::Payload {
                typing,
                handled: None,
                hold: None,
                expect: super::replies::Expect::of(text.as_deref(), 0, agent),
            })
        };
        let r = if agent.is_some_and(|a| a.takes() == ottiri_core::chat::Takes::Inbox) {
            let text = ottiri_protocol::msg::submit_reply(&full, 0).map_err(|e| e.to_string());
            let taken = text.and_then(|text| {
                let text = text.unwrap_or_default();
                let mut letter = match given {
                    Some(AgentCommand::Compact) => {
                        let keep = text.strip_prefix("/compact").unwrap_or_default();
                        Letter::act(InboxAct::Compact, keep)
                    }
                    Some(AgentCommand::NewSession) => Letter::act(InboxAct::NewSession, ""),
                    None => Letter::text(text),
                };
                letter.guard = Some(check.clone());
                self.d
                    .inbox
                    .submit(t.id, run, reply, letter, Instant::now())
            });
            self.d.agent_ops.waits.notify();
            Ok(taken)
        } else {
            let (tx, rx) = mpsc::channel();
            self.d
                .replies
                .submit(self.d, t, reply, mobile, make, move |r| {
                    let _ = tx.send(r);
                });
            rx.recv()
                .map_err(|_| err(ErrorCode::Failed, "the message was not admitted"))
        };
        let state = match r.and_then(|r| {
            r.map_err(|e| {
                let code = match e.as_str() {
                    _ if e == SUBMIT_NEEDS_YOU => ErrorCode::NeedsYou,
                    _ if e == SUBMIT_QUEUE_FULL => ErrorCode::QueueFull,
                    _ if e == SUBMIT_NOT_CHAT => ErrorCode::UnsupportedAgent,
                    "terminal has exited" => ErrorCode::Exited,
                    _ => ErrorCode::Failed,
                };
                err(code, e)
            })
        }) {
            Ok(s) => s,
            Err(e) => {
                // Not admitted: neither counted nor remembered.
                if let Some(me) = me {
                    self.d.agent_ops.refund(me, Kind::Send);
                }
                self.d.agent_ops.forget_send(reply);
                self.d.letters.returned(reply);
                return Err(e);
            }
        };
        let (state, reason) = match state {
            ReplyState::Sent => (SendState::Sent, None),
            ReplyState::Unconfirmed => (SendState::Unconfirmed, None),
            ReplyState::Returned { reason } => {
                self.d.letters.returned(reply);
                (SendState::Returned, Some(reason))
            }
            _ => (SendState::Queued, None),
        };
        to_value(Sent {
            reply,
            state,
            reason,
            left_in_input: state == SendState::Unconfirmed,
            status_at_ms,
            run,
            letter,
        })
    }

    /// Writes down that this caller sends message `reply` to `to`, before it leaves.
    fn writes(
        &self,
        reply: Uuid,
        to: Uuid,
        print: super::attribution::Print,
        letter: Option<Uuid>,
    ) -> Result<(), AgentError> {
        let from = match self.caller {
            Caller::User { .. } => {
                self.d.letters.user_sends(reply, print);
                return Ok(());
            }
            Caller::Terminal { t, .. } => From::Session(t.id),
            Caller::Peer { .. } => From::Away(self.caller.limit_key(), letter),
        };
        let new = self.d.letters.reserve(self.d, reply, from, to, print);
        new.map(|_| ()).ok_or_else(super::letters::had)
    }

    fn read(
        &mut self,
        a: &TerminalArg,
        limit: Option<u32>,
        before: Option<String>,
    ) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        authorize(self.caller, Need::Use, Some(&t))?;
        let info = t.info();
        if !is_agent(&info.spec) {
            return Err(err(
                ErrorCode::NotAgent,
                format!("{} is a shell, not an agent Terminal", t.id),
            ));
        }
        if before.is_none() && self.caller.manages(&t).is_some() {
            t.saw(info.status_at_ms);
            if info.agent_status != Some(AgentStatus::Working) {
                self.d.letters.reported_to_manager(&t.id);
            }
        }
        let mut page = ReadPage {
            agent_status: info.agent_status,
            status_at_ms: info.status_at_ms,
            permission_prompt: info.permission_prompt.clone(),
            last_line: info.last_line.clone(),
            entries: Vec::new(),
            before: None,
            request_pending: info.rights.as_ref().is_some_and(|r| !r.requests.is_empty()),
            entries_unsupported: None,
            run: t.run,
        };
        if ottiri_core::chat::chat_agent(&info.spec).is_none() {
            page.entries_unsupported = Some(format!(
                "the conversation of {} is not read by Ottiri",
                info.spec.agent.as_deref().unwrap_or("this agent")
            ));
            if before.is_some() {
                return Err(err(ErrorCode::SessionChanged, "no conversation to page"));
            }
            return to_value(page);
        }
        let limit = (limit.map_or(READ_DEFAULT, |l| l as usize)).clamp(1, CHAT_PAGE_MAX as usize);
        super::rights_read::page(self.d, &t, &info.spec, limit, before, &mut page)?;
        // A sender this caller may not see is "another agent" (its sender line, which the
        // text keeps, says only what the Daemon typed).
        let reg = self.d.reg.lock().unwrap();
        let seen: std::collections::HashSet<Uuid> =
            visible(&reg, self.caller).map(|t| t.id).collect();
        drop(reg);
        for e in &mut page.entries {
            if let ottiri_protocol::msg::ChatItem::User { from: Some(f), .. } = &mut e.item {
                if matches!(f, ChatSender::Terminal { terminal, .. }
                    if !terminal.is_local() || !seen.contains(&terminal.terminal))
                {
                    *f = ChatSender::OtherAgent;
                }
            }
        }
        to_value(page)
    }

    fn answer(&mut self, a: &TerminalArg, prompt: u64, option: u32) -> Result<Value, AgentError> {
        let t = self.resolve(a)?;
        authorize(self.caller, Need::Answer, Some(&t))?;
        // The key is checked again under the rights fence when it is written.
        let check = super::rights_fence::WriteCheck {
            target: t.id,
            target_run: t.run,
            sender: sender(self.caller),
            answer: true,
            reply: None,
            between: None,
        };
        let gate = super::rights_fence::keys_gate(self.d, &t);
        let gate = match self.caller.manages(&t) {
            Some(_) => super::started::noting(self.d, &t, prompt, option, gate),
            None => gate,
        };
        t.answer_checked(self.d, prompt, option, Some((check, gate)))
            .map_err(|e| {
                let code = match e.as_str() {
                    PROMPT_ANSWERED => ErrorCode::AlreadyAnswered,
                    PROMPT_NO_OPTION => ErrorCode::BadOption,
                    "terminal has exited" => ErrorCode::Exited,
                    _ => ErrorCode::Failed,
                };
                err(code, e)
            })?;
        to_value(Answered { answered: true })
    }

    fn holder(&mut self, holder: Option<TerminalArg>) -> Result<Arc<Terminal>, AgentError> {
        match holder {
            Some(h) => {
                local_arg(&h)?;
                let reg = self.d.reg.lock().unwrap();
                let caller = current_caller(&reg, self.caller)?;
                rights_caller::resolve(visible(&reg, &caller), &h.terminal)
            }
            None => self.me().cloned().ok_or_else(|| {
                err(
                    ErrorCode::BadRequest,
                    "the user holds no Links: name the holder",
                )
            }),
        }
    }

    fn link_add(
        &mut self,
        holder: Option<TerminalArg>,
        target: &TerminalArg,
        answer_prompts: bool,
    ) -> Result<Value, AgentError> {
        if answer_prompts && !self.caller.is_user() {
            return Err(err(
                ErrorCode::PersonOnly,
                "Answer prompts is given by a person only",
            ));
        }
        let h = self.holder(holder)?;
        let t = self.resolve(target)?;
        let by = match self.caller {
            Caller::User { .. } => Grantor::User,
            Caller::Terminal { t: me, .. } => Grantor::Terminal {
                terminal: TerminalRef::local(me.id),
            },
            Caller::Peer { .. } => {
                return Err(err(
                    ErrorCode::RemoteUnsupported,
                    "a Terminal on another Host gives Links to this Host's Terminals only",
                ))
            }
        };
        let reg = self.d.reg.lock().unwrap();
        let (h, t) = (current(&reg, &h)?, current(&reg, &t)?);
        recheck(&reg, self.caller, Need::Powerful, None)?;
        if answer_prompts {
            recheck(&reg, self.caller, Need::User, None)?;
        }
        to_value(rights::link_add(self.d, &reg, &by, &h, &t, answer_prompts)?)
    }

    fn link_remove(
        &mut self,
        holder: Option<TerminalArg>,
        target: &TerminalArg,
    ) -> Result<Value, AgentError> {
        let h = self.holder(holder)?;
        let own = self.me().is_some_and(|m| m.id == h.id);
        if !own {
            authorize(self.caller, Need::Powerful, None)?;
        }
        local_arg(target)?;
        // Named among the holder's own Links only, also one whose target is gone.
        let links = h.rights().links;
        let ids: Vec<Uuid> = links
            .iter()
            .filter(|l| l.target.is_local())
            .map(|l| l.target.terminal)
            .collect();
        let id = rights_caller::resolve_id(&ids, &target.terminal).map_err(|e| match e.code {
            ErrorCode::UnknownTerminal => err(
                ErrorCode::NotFound,
                format!("{} holds no Link to {}", h.id, target.terminal.trim()),
            ),
            _ => e,
        })?;
        *self.target = id.to_string();
        let reg = self.d.reg.lock().unwrap();
        let h = current(&reg, &h)?;
        if !own {
            recheck(&reg, self.caller, Need::Powerful, None)?;
        } else {
            current_caller(&reg, self.caller)?;
        }
        to_value(rights::link_remove(
            self.d,
            &reg,
            &h,
            &TerminalRef::local(id),
        )?)
    }
}

// ── Serving a Peer ─────────────────────────────────────────

/// A Terminal argument as a Peer names it: relative to this Host (no `host`, or this Host's
/// own key); any other Host is not this Host's to reach for it.
fn peer_arg(d: &Daemon, a: TerminalArg) -> Result<TerminalArg, AgentError> {
    match &a.host {
        None => Ok(a),
        Some(h) if d.ring.sign_key_if_any().as_deref() == Some(h.as_str()) => Ok(TerminalArg {
            host: None,
            terminal: a.terminal,
        }),
        Some(_) => Err(err(
            ErrorCode::RemoteUnsupported,
            "a Peer names Terminals of the Host it calls only",
        )),
    }
}

/// `peer.op` for `caller` (a Terminal on another Host, bound by `super::peer_ops`): this
/// Host's own allowlist of operations, never the user-only or forwarding paths of
/// [`Ops::dispatch`]. Every right is this Host's records' to give.
pub(crate) fn serve_peer_op(
    d: &Arc<Daemon>,
    caller: &Caller,
    write: Option<ottiri_protocol::peer::PeerWrite>,
    op: AgentOp,
    cancel: &AtomicBool,
    target: &mut String,
) -> Result<Value, AgentError> {
    let mut ops = Ops {
        d,
        caller,
        target,
        cancel,
    };
    let unsupported = |what: &str| {
        Err(err(
            ErrorCode::Unsupported,
            format!("{what} is not served to another Host"),
        ))
    };
    match op {
        AgentOp::Whoami => unsupported("whoami"),
        AgentOp::Held { .. } => unsupported("held"),
        AgentOp::Request { .. } => unsupported("request"),
        AgentOp::ArtifactPublish { .. }
        | AgentOp::ArtifactList
        | AgentOp::ArtifactDelete { .. } => unsupported("an Artifact"),
        AgentOp::Inbox { .. } => unsupported("inbox"),
        AgentOp::Notify { .. } => unsupported("notify"),
        AgentOp::Receipts { .. } => unsupported("receipts for an agent"),
        // Ring administration is the caller's own Host's, through its Ottiri app.
        AgentOp::RingStatus
        | AgentOp::RingApprove { .. }
        | AgentOp::RingRemove { .. }
        | AgentOp::RingRemoval { .. } => unsupported("ring administration"),
        AgentOp::Grant { .. } | AgentOp::Decline { .. } | AgentOp::Control { .. } => Err(err(
            ErrorCode::PersonOnly,
            "only a person gives this right, in the Ottiri window",
        )),
        AgentOp::Open { .. } => Err(err(
            ErrorCode::BadRequest,
            "open means the caller's own Host; another Host opens with open-on",
        )),
        AgentOp::Rights { of } => {
            let a = peer_arg(
                d,
                of.ok_or_else(|| err(ErrorCode::BadRequest, "name a Terminal with of"))?,
            )?;
            authorize(caller, Need::Powerful, None)?;
            let t = ops.resolve(&a)?;
            let mut r = t.rights();
            // Never another Terminal's requests.
            r.requests.clear();
            r.answered.clear();
            to_value(r)
        }
        AgentOp::Terminals => to_value(ottiri_protocol::agent_control::TerminalList {
            terminals: ops.terminals()?,
            hosts: Vec::new(),
        }),
        AgentOp::Projects => {
            let own = only_in(d, caller);
            if own.is_none() {
                authorize(caller, Need::Powerful, None)?;
            }
            let mut projects = ops.projects()?;
            let named = match own {
                Some(id) => d.projects.within(&id, &mut projects),
                None => d.projects.named(d),
            };
            to_value(ottiri_protocol::agent_control::ProjectList {
                projects,
                named,
                roles: d.projects.roles(),
                hosts: Vec::new(),
            })
        }
        AgentOp::OpenOn {
            host,
            agent,
            project,
            params,
            first_message,
            skip_permissions,
            chosen,
            role,
            letter,
            ..
        } => {
            if d.ring.sign_key_if_any().as_deref() != Some(host.as_str()) {
                return Err(err(
                    ErrorCode::RemoteUnsupported,
                    "open-on names another Host than the one it was sent to",
                ));
            }
            ops.may_start(caller, chosen.as_ref())?;
            ops.open(
                agent,
                project,
                params,
                first_message,
                false,
                skip_permissions,
                chosen,
                role,
                letter,
            )
        }
        AgentOp::ProjectMove {
            terminal, chosen, ..
        } => {
            authorize(caller, Need::Powerful, None)?;
            ops.project_move(&peer_arg(d, terminal)?, chosen)
        }
        AgentOp::RoleSet { terminal, role } => {
            authorize(caller, Need::Powerful, None)?;
            ops.role_set(&peer_arg(d, terminal)?, &role)
        }
        // The user's devices carry the list from the caller's own Host to this one.
        AgentOp::ProjectEdit { .. } => unsupported("the list of projects"),
        AgentOp::Close { terminal } => ops.close(&peer_arg(d, terminal)?),
        AgentOp::Name { terminal, name } => {
            authorize(caller, Need::Powerful, None)?;
            ops.name(&peer_arg(d, terminal)?, name)
        }
        AgentOp::Relaunch {
            terminal,
            params,
            skip_permissions,
        } => {
            authorize(caller, Need::Powerful, None)?;
            ops.relaunch(&peer_arg(d, terminal)?, params, skip_permissions)
        }
        AgentOp::Send {
            target,
            text,
            letter,
        } => ops.send(&peer_arg(d, target)?, text, letter),
        AgentOp::Command {
            target,
            command,
            keep,
        } => ops.command(&peer_arg(d, target)?, command, keep),
        AgentOp::Read {
            target,
            limit,
            before,
        } => ops.read(&peer_arg(d, target)?, limit, before),
        AgentOp::Wait {
            target,
            reply,
            after,
            run,
            timeout_s,
        } => {
            let target = peer_arg(d, target)?;
            let t = ops.resolve(&target)?;
            authorize(caller, Need::Use, Some(&t))?;
            super::rights_wait::wait(d, caller, &t, target, reply, after, run, timeout_s, cancel)
                .inspect(|it| d.letters.waited(reply, it.outcome))
                .and_then(to_value)
        }
        AgentOp::Answer {
            target,
            prompt,
            option,
        } => ops.answer(&peer_arg(d, target)?, prompt, option),
        AgentOp::LinkAdd {
            holder,
            target,
            answer_prompts,
        } => ops.peer_link(holder, target, Some(answer_prompts), write),
        AgentOp::LinkRemove { holder, target } => ops.peer_link(holder, target, None, write),
    }
}

impl Ops<'_> {
    /// A Peer gives (`answer: Some`) or removes a Link whose target is on this Host and whose
    /// holder is on the Peer's own Host: with Control across Hosts, except that it may
    /// remove exactly its own Link; never Answer prompts; always conditional (`write`).
    fn peer_link(
        &mut self,
        holder: Option<TerminalArg>,
        target: TerminalArg,
        answer: Option<bool>,
        write: Option<ottiri_protocol::peer::PeerWrite>,
    ) -> Result<Value, AgentError> {
        let me = self.caller.peer_ref().expect("a Peer caller");
        let host = me.host.clone().unwrap_or_default();
        if answer == Some(true) {
            return Err(err(
                ErrorCode::PersonOnly,
                "Answer prompts is given by a person only",
            ));
        }
        let write = write.ok_or_else(|| {
            err(
                ErrorCode::BadRequest,
                "a Link across Hosts is written with write {id, expect}",
            )
        })?;
        let holder = match holder {
            None => me.clone(),
            Some(h) if h.host.as_deref() == Some(host.as_str()) => TerminalRef {
                host: Some(host.clone()),
                terminal: Uuid::parse_str(h.terminal.trim()).map_err(|_| {
                    err(
                        ErrorCode::BadRequest,
                        "a holder on another Host is named by its full id",
                    )
                })?,
            },
            Some(_) => {
                return Err(err(
                    ErrorCode::RemoteUnsupported,
                    "a Peer gives or removes Links of its own Host's Terminals only",
                ))
            }
        };
        let own = holder == me;
        let adding = answer.is_some();
        if adding || !own {
            authorize(self.caller, Need::Powerful, None)?;
        }
        let t = self.resolve(&peer_arg(self.d, target)?)?;
        let reg = self.d.reg.lock().unwrap();
        let t = current(&reg, &t)?;
        let caller = current_caller(&reg, self.caller)?;
        let (generation, issued) = match &caller {
            Caller::Peer {
                control, issued, ..
            } => (*control, *issued),
            _ => (None, None),
        };
        if (adding || !own) && generation.is_none() {
            return Err(err(
                ErrorCode::NoRight,
                "this needs Control; request it with request",
            ));
        }
        // A Link given under Control is bound to the generation it was issued under: a delayed
        // write from an earlier grant never lands under a later.
        if adding {
            match issued {
                None => {
                    return Err(err(
                        ErrorCode::BadRequest,
                        "a Link write from another Host names the Control generation it was issued under (caller.generation)",
                    ))
                }
                Some(g) if Some(g) != generation => {
                    return Err(err(
                        ErrorCode::Conflict,
                        format!(
                            "issued under Control generation {g}; Control here is at {}",
                            generation.map_or("none".to_string(), |g| g.to_string())
                        ),
                    ))
                }
                Some(_) => {}
            }
        }
        // The closed-holder barrier on this path too, under the
        // registry lock `peer.forget` takes.
        if adding && reg.peer.is_closed(&holder) {
            return Err(super::peer_rights::closed_holder());
        }
        if adding && !is_agent(&t.spec()) {
            return Err(err(
                ErrorCode::NotAgent,
                format!("the target {} is a shell, not an agent Terminal", t.id),
            ));
        }
        let mut r = t.rights();
        let wrote = if adding {
            super::peer_rights::inbound_add(
                &mut r,
                &holder,
                false,
                Grantor::Terminal { terminal: me },
                generation,
                &write,
            )?
        } else {
            // A Peer never fences an empty slot: only the person's
            // path allocates a tombstone where no Link is.
            super::peer_rights::inbound_remove(&mut r, &holder, &write, false)?
        };
        rights::apply(self.d, &reg, vec![(t.clone(), r)])?;
        let rev = t
            .rights()
            .inbound_from(&holder)
            .map(|l| l.rev)
            .or_else(|| {
                t.rights()
                    .removed
                    .iter()
                    .find(|x| x.holder == holder)
                    .map(|x| x.rev)
            })
            .unwrap_or(0);
        crate::log!(
            "INFO",
            "rights: peer {} {} Link {}:{} -> {} rev={rev}",
            super::peer_rights::key8(&host),
            if adding { "gives" } else { "removes" },
            super::peer_rights::key8(&host),
            holder.terminal,
            t.id
        );
        Ok(serde_json::json!({
            "outcome": if wrote == super::peer_rights::Wrote::Applied { "applied" } else { "unchanged" },
            "holder": holder.terminal,
            "target": t.id,
            "rev": rev,
        }))
    }
}

/// The caller as the records have it now (registry locked): a Terminal caller is the listed
/// Terminal in the run that called, not being closed.
pub(crate) fn current_caller(reg: &Registry, caller: &Caller) -> Result<Caller, AgentError> {
    match caller {
        Caller::User { pid } => Ok(Caller::User { pid: *pid }),
        // Its Control as this Host's record has it now (rechecked at every effect).
        Caller::Peer {
            host,
            host_name,
            terminal,
            run,
            name,
            agent,
            session,
            issued,
            team,
            key,
            ..
        } => {
            if session.0.is_cut() {
                return Err(err(ErrorCode::Failed, "the Peer session ended"));
            }
            // Effective membership at the effect.
            if !reg.peer.member(host) {
                return Err(err(
                    ErrorCode::UnknownHost,
                    "the calling Host is no Daemon of this Ring now",
                ));
            }
            let holder = TerminalRef {
                host: Some(host.clone()),
                terminal: *terminal,
            };
            Ok(Caller::Peer {
                host: host.clone(),
                host_name: host_name.clone(),
                terminal: *terminal,
                run: *run,
                name: name.clone(),
                agent: agent.clone(),
                control: reg.peer.active(&holder),
                issued: *issued,
                team: team.clone(),
                key: *key,
                session: session.clone(),
            })
        }
        Caller::Terminal { t, run } => match reg.terminals.get(&t.id) {
            Some(now) if now.run == *run && !now.close_intent() => Ok(Caller::Terminal {
                t: now.clone(),
                run: *run,
            }),
            _ => Err(err(
                ErrorCode::CallerStaleRun,
                format!("the calling terminal {} was relaunched or closed", t.id),
            )),
        },
    }
}

/// `need` checked again for the caller and `target` as the records have them now (registry
/// locked), right before the effect it authorizes.
fn recheck(
    reg: &Registry,
    caller: &Caller,
    need: Need,
    target: Option<&Terminal>,
) -> Result<(), AgentError> {
    authorize(&current_caller(reg, caller)?, need, target)
}

/// The listed Terminal under `t`'s id now (a Relaunch may have replaced it).
fn current(reg: &Registry, t: &Arc<Terminal>) -> Result<Arc<Terminal>, AgentError> {
    reg.terminals.get(&t.id).cloned().ok_or_else(|| {
        err(
            ErrorCode::UnknownTerminal,
            format!("terminal {} was closed", t.id),
        )
    })
}

/// The Terminals `caller` sees (registry locked): all for the user and Control; else itself
/// and its Links' targets.
/// Terminal `t` as the sender of a message typed now, on Host `host_name`.
pub(crate) fn terminal_sender(t: &Terminal, host_name: String) -> ChatSender {
    let info = t.info();
    let name = tab_name(&info.meta)
        .and_then(|n| ottiri_protocol::terminal_meta::normalize_custom_title(&n).ok())
        .unwrap_or_else(|| "unnamed".into());
    let name: String = name
        .chars()
        .filter(|c| *c != '"' && !c.is_control())
        .take(SENDER_NAME_MAX_CHARS)
        .collect();
    let agent = info.spec.agent.clone().unwrap_or_else(|| "agent".into());
    ChatSender::Terminal {
        terminal: TerminalRef::local(t.id),
        name,
        agent,
        host_name,
    }
}

fn visible<'a>(reg: &'a Registry, caller: &'a Caller) -> impl Iterator<Item = &'a Arc<Terminal>> {
    let me = caller.terminal().map(|t| t.id);
    let holder = me.map(TerminalRef::local).or_else(|| caller.peer_ref());
    let peer = matches!(caller, Caller::Peer { .. });
    let all = caller.is_user() || control(caller);
    reg.terminals.values().filter(move |t| {
        // A Peer never sees a shell.
        if peer && !is_agent(&t.spec()) {
            return false;
        }
        all || Some(t.id) == me
            || holder
                .as_ref()
                .is_some_and(|h| t.rights().inbound_from(h).is_some())
            || caller.in_team_with(t)
    })
}

/// Who sends a guarded write.
fn sender(caller: &Caller) -> super::rights_fence::Sender {
    use super::rights_fence::Sender;
    match caller {
        Caller::Terminal { t, run } => Sender::Local(t.id, *run),
        Caller::User { .. } => Sender::User,
        Caller::Peer {
            session, team, key, ..
        } => {
            let holder = caller.peer_ref().expect("a Peer caller");
            Sender::Peer(holder, session.clone(), team.clone(), *key)
        }
    }
}

/// Whether a Terminal takes messages from the surface: Claude Code, Codex and Pi, run directly.
fn check_takes_messages(t: &Terminal, spec: &LaunchSpec) -> Result<(), AgentError> {
    if !is_agent(spec) {
        return Err(err(
            ErrorCode::NotAgent,
            format!("{} is a shell, not an agent Terminal", t.id),
        ));
    }
    if ottiri_core::chat::chat_agent(spec).is_none() {
        let agent = spec.agent.as_deref().unwrap_or("claude");
        let how = if spec.is_direct_agent() {
            String::new()
        } else {
            " run through a shell or wrapper".to_string()
        };
        return Err(err(
            ErrorCode::UnsupportedAgent,
            format!(
                "{agent}{how} does not take messages from Ottiri yet (Claude Code, Codex and Pi do)"
            ),
        ));
    }
    Ok(())
}

/// What is typed for `command`.
fn command_text(
    agent: Option<ottiri_core::chat::ChatAgent>,
    command: AgentCommand,
    keep: Option<&str>,
) -> Result<String, AgentError> {
    use ottiri_core::chat::ChatAgent;
    // On one line: a second one would be a message of its own.
    let keep = keep.unwrap_or_default();
    let keep: Vec<_> = keep
        .split(|c: char| c.is_whitespace() || c.is_control())
        .collect();
    let keep = keep.join(" ").trim().to_string();
    if keep.len() > COMMAND_KEEP_MAX_BYTES {
        return Err(err(
            ErrorCode::TooLarge,
            format!(
                "keep is {} bytes, at most {COMMAND_KEEP_MAX_BYTES}",
                keep.len()
            ),
        ));
    }
    let keeps = agent.is_some_and(ChatAgent::keeps);
    if !keep.is_empty() && !(keeps && command == AgentCommand::Compact) {
        return Err(err(
            ErrorCode::BadRequest,
            "keep works only with compact, and only for Claude Code and Pi",
        ));
    }
    Ok(match command {
        AgentCommand::Compact if keep.is_empty() => "/compact".into(),
        AgentCommand::Compact => format!("/compact {keep}"),
        AgentCommand::NewSession => agent.map_or("/new", ChatAgent::new_session).into(),
    })
}

/// The shell a user's `open --shell` starts.
fn default_shell() -> String {
    if cfg!(windows) {
        let shell = ottiri_platform::process::usual_shell();
        return shell.to_string_lossy().into_owned();
    }
    std::env::var("SHELL")
        .ok()
        .filter(|s| std::path::Path::new(s).is_absolute())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// The Startup Parameters a Terminal caller may set: the model and the reasoning effort,
/// as each agent spells them. Anything else, and any value that is not a plain word, is
/// refused (`forbidden_param`).
pub(crate) fn check_allowed_params(agent: &str, params: &[String]) -> Result<(), AgentError> {
    let value_ok = |v: &str| {
        !v.is_empty()
            && v.len() <= 100
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:/-[]".contains(c))
    };
    let options: &[&str] = match agent {
        "claude" => &["--model"],
        "codex" => &["--model", "-m"],
        "pi" => &["--model", "--thinking"],
        "opencode" => &["--model", "-m"],
        "cursor" => &["--model"],
        _ => &[],
    };
    for raw in params {
        let words = ottiri_core::startup_params::split_words(raw.trim())
            .map_err(|e| err(ErrorCode::ForbiddenParam, e))?;
        let ok = match words.as_slice() {
            [opt, v] if options.contains(&opt.as_str()) => value_ok(v),
            [one] => one.split_once('=').is_some_and(|(opt, v)| {
                opt.starts_with("--") && options.contains(&opt) && value_ok(v)
            }),
            [c, kv] if agent == "codex" && (c == "-c" || c == "--config") => kv
                .split_once('=')
                .is_some_and(|(k, v)| k == "model_reasoning_effort" && value_ok(v)),
            _ => false,
        };
        if !ok {
            return Err(err(
                ErrorCode::ForbiddenParam,
                format!(
                    "a Terminal may set only the model and the reasoning effort of {agent}; not {:?}",
                    raw.trim()
                ),
            ));
        }
    }
    Ok(())
}

// ── Ring administration ───────────────────────────────────────

impl Ops<'_> {
    fn ring_status(&mut self) -> Result<Value, AgentError> {
        let cancel = self.cancel;
        let wait = self.d.cfg.ring_admin_wait.status;
        match super::ring_admin::ask(
            self.d,
            &ottiri_protocol::ring_admin::RingAdminRequest::Status,
            wait,
            cancel,
            &|_| Ok(()),
        )? {
            ottiri_protocol::ring_admin::RingAdminOutcome::Status { status } => {
                super::ring_admin::value(*status)
            }
            ottiri_protocol::ring_admin::RingAdminOutcome::Refused { code, .. } => {
                Err(super::ring_admin::refused(&code))
            }
            _ => Err(err(
                ErrorCode::Failed,
                "the Ottiri app answered something else",
            )),
        }
    }

    fn ring_approve(
        &mut self,
        code: ottiri_protocol::ring_admin::DeviceCodeWords,
        expect: Option<ottiri_protocol::ring_admin::PairExpect>,
    ) -> Result<Value, AgentError> {
        // A local parse error, never counted and never quoting the input.
        if code.is_empty()
            || ottiri_protocol::ring::device_code::DeviceCode::parse(code.expose()).is_err()
        {
            return Err(err(
                ErrorCode::BadCode,
                "a Device Code is the eight words that Ottiri shows on the new device",
            ));
        }
        let who = self.me().map(|t| t.id);
        let ra = &self.d.agent_ops.ring_admin;
        let _slot = ra.admit_approve(who)?;
        if !super::ring_admin::has_desktop(self.d) {
            return Err(err(
                ErrorCode::NoDesktop,
                "no Ottiri app runs on this Host; run this on a Host where the Ottiri app runs",
            ));
        }
        let req = ottiri_protocol::ring_admin::RingAdminRequest::Approve { code, expect };
        // Counted at dispatch: when the signed request goes to a Desktop that
        // gave a nonce, once, however many Desktops are tried.
        let charged = std::cell::Cell::new(false);
        let r = super::ring_admin::ask(
            self.d,
            &req,
            self.d.cfg.ring_admin_wait.approve,
            self.cancel,
            &|_| {
                if let (Some(w), false) = (who, charged.replace(true)) {
                    self.d.agent_ops.hit(w, Kind::RingApprove)?;
                }
                Ok(())
            },
        );
        drop(req);
        match r? {
            ottiri_protocol::ring_admin::RingAdminOutcome::Approved(a) => {
                super::ring_admin::value(a)
            }
            ottiri_protocol::ring_admin::RingAdminOutcome::Refused { code, .. } => {
                if code == "code_refused" {
                    ra.approve_failed(who);
                }
                Err(super::ring_admin::refused(&code))
            }
            _ => Err(err(
                ErrorCode::Failed,
                "the Ottiri app answered something else",
            )),
        }
    }

    fn ring_remove(&mut self, member: String, reason: Option<String>) -> Result<Value, AgentError> {
        // A removal always needs a person at a Desktop.
        let Some(me) = self.me().cloned() else {
            return Err(err(
                ErrorCode::PersonOnly,
                "remove it in the Ottiri app: Settings → Ring",
            ));
        };
        let member = member.trim().to_string();
        if member.is_empty() || member.len() > 128 {
            return Err(err(
                ErrorCode::BadRequest,
                "name the member by its key (see ring-status)",
            ));
        }
        let reason = super::ring_admin::reason(reason)?;
        if super::ring_admin::pending_of(self.d, me.id) {
            return Err(err(
                ErrorCode::LimitReached,
                "this Terminal already has a removal waiting for a person",
            ));
        }
        {
            let mut mine = me.rights();
            mine.prune(now_ms());
            if mine.requests.len() >= REQUESTS_MAX {
                return Err(err(
                    ErrorCode::LimitReached,
                    format!("at most {REQUESTS_MAX} requests wait at once"),
                ));
            }
        }
        let status = match super::ring_admin::ask(
            self.d,
            &ottiri_protocol::ring_admin::RingAdminRequest::Status,
            self.d.cfg.ring_admin_wait.status,
            self.cancel,
            &|_| Ok(()),
        )? {
            ottiri_protocol::ring_admin::RingAdminOutcome::Status { status } => *status,
            ottiri_protocol::ring_admin::RingAdminOutcome::Refused { code, .. } => {
                return Err(super::ring_admin::refused(&code))
            }
            _ => {
                return Err(err(
                    ErrorCode::Failed,
                    "the Ottiri app answered something else",
                ))
            }
        };
        let resolved = super::ring_admin::resolve(&status, &member)?;
        self.d.agent_ops.hit(me.id, Kind::Request)?;
        let reg = self.d.reg.lock().unwrap();
        let (t, run) = match current_caller(&reg, self.caller)? {
            Caller::Terminal { t, run } => (t, run),
            Caller::User { .. } | Caller::Peer { .. } => {
                unreachable!("a Terminal caller stays one")
            }
        };
        authorize(
            &Caller::Terminal { t: t.clone(), run },
            Need::Powerful,
            None,
        )?;
        let state = super::ring_admin::request_removal(self.d, &reg, &t, run, resolved, reason)?;
        drop(reg);
        super::ring_admin::value(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_refuse_with_a_retry_time() {
        let ops = AgentOps::default();
        let t = Uuid::new_v4();
        for _ in 0..OPENS_PER_MINUTE {
            ops.hit(t, Kind::Open).unwrap();
        }
        let e = ops.hit(t, Kind::Open).unwrap_err();
        assert_eq!(e.code, ErrorCode::RateLimited);
        assert!(e
            .retry_after_ms()
            .is_some_and(|ms| ms > 30_000 && ms <= 60_000));
        // Another Terminal and another kind are counted apart.
        ops.hit(Uuid::new_v4(), Kind::Open).unwrap();
        ops.hit(t, Kind::Send).unwrap();
    }
}

#[cfg(test)]
#[path = "rights_ops_properties.rs"]
mod properties;
