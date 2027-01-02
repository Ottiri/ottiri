//! The Terminal View: one agent Terminal of one Host, attached over that Host's [`Channel`]
//! while the view is open (capability `term.mobile`).
//!
//! **One slot.** At most one Terminal View is open; opening another closes the one before.
//! Each opening gets a slot id that is never reused: a handle, a pending attach and a queued
//! event carry it, and anything that carries another one is ignored (an old handle's close
//! or drop never touches a newer view).
//!
//! **Attach.** On a Ready session of the slot's Host, `term.attach` (with an id), then right
//! behind it the phone's size as `term.resize` (no id). The Daemon only records a Mobile's
//! size; the phone's first input claims it. The attach answer (`{exitCode, cols, rows}`)
//! gives `Size`, then `State(Live)`; the replay and new output follow in order. Output,
//! `term.size` and `term.exit` count only while attached on the session they come from.
//!
//! **Sessions.** When the session ends the view waits (`Waiting`) and attaches again on the
//! next Ready session (background → foreground). Forget, dispose and a refusal revoke the
//! slot: nothing more reaches its listener, also nothing already queued.
//!
//! **Events** go to the app from one dispatcher thread, never under a lock. Size, output and
//! exit carry the Host session they came from and are dropped once the slot is no longer
//! attached on it (also when they were queued before the session ended). Adjacent output
//! is merged. When more than [`MAX_QUEUED_OUTPUT`] bytes of output wait (the app stalled),
//! the queued output is dropped and the view attaches again for a fresh replay.
//!
//! **Typing** goes through [`Typing`] (`ottiri_protocol::typing`): while the session is away it is
//! kept for a few seconds, and sent after the next attach once the Daemon said what has arrived.
//! A session on which nothing comes after a key is away too: the Daemon is asked, and with its
//! answer the view attaches again.
//!
//! Lock order: this module's state, then the Core's state, then a channel's, then the event
//! queue.

use crate::channel::{Channel, NotSent, Reply, RequestError, Ticket, Unanswered, REQUEST_TIMEOUT};
use crate::hosts::now_ms;
use crate::ring::{lk, Core};
use crate::LiveListener;
use base64::Engine;
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::ring::SignKey;
use ottiri_protocol::typing::{Arrived, Line, Seen, Step, Stroke, Typing, Why, KEPT_MS};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;
use uuid::Uuid;

/// Output waiting for the app above this many bytes: dropped, and the view attaches again.
pub(crate) const MAX_QUEUED_OUTPUT: usize = 4 * 1024 * 1024;

/// Adjacent output chunks are merged into events of at most this many bytes.
const MAX_MERGED: usize = 1024 * 1024;

/// The smallest and largest size the phone asks for.
const MIN_SIZE: u16 = 2;
const MAX_SIZE: u16 = 1000;

/// What the Terminal View can do.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum LiveState {
    /// No Ready session of the Host (or it is reconnecting): attaches when there is one.
    Waiting,
    /// Attached: output flows and input goes to the Terminal.
    Live,
    /// The Host's Ottiri has no Terminal View (`term.mobile`).
    Unsupported,
    /// The Daemon refused to attach.
    Refused { reason: String },
    /// The Terminal no longer exists.
    Gone,
}

/// One event of an open Terminal View, in order.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum LiveEvent {
    State {
        state: LiveState,
    },
    /// The size applied to the Terminal's PTY (on attach, and whenever it changes).
    Size {
        cols: u16,
        rows: u16,
    },
    /// Raw PTY bytes, standard base64.
    Output {
        b64: String,
    },
    /// The agent exited; no output follows.
    Exit {
        code: i32,
    },
    /// What became of typing that could not be sent at once.
    Typing {
        state: TypingState,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TypingState {
    /// It waits for the connection.
    Kept,
    Sent,
    /// It was not sent, or only a `part` of it, and never will be.
    Lost {
        why: TypingLost,
        part: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TypingLost {
    /// The connection was away too long.
    TooLong,
    /// The session was started again.
    Restarted,
    /// There is a question that was not there.
    Asks,
}

/// How long after an outage the app may still show the view from before it.
const SETTLE_MS: u64 = 1_500;

/// After a key with nothing behind it for this long the Daemon is asked; without an answer for
/// that long the session counts as away. The Desktop waits as long (`hostlink::pulse`).
const ASK_AFTER_MS: u64 = 1_000;
const INTERRUPTED_MS: u64 = 2_000;
const LISTEN_EVERY: Duration = Duration::from_millis(200);
/// Nobody looked for this long: the phone stood still.
const STOOD_STILL_MS: u64 = 1_000;
/// Typing after which the Daemon is asked again what has arrived.
const ASK_TIMEOUT: Duration = Duration::from_secs(5);

/// What a Host offers a Terminal View right now (read under the Core's lock).
pub(crate) struct LiveTarget {
    /// The Host's session, while it is Ready.
    pub(crate) channel: Option<Channel>,
    /// The Daemon advertises `term.mobile`.
    pub(crate) supported: bool,
    /// The Host's Terminals are from the current session.
    pub(crate) listed: bool,
    /// The Terminal is in the Host's newest list.
    pub(crate) has_terminal: bool,
    /// The current list shows the Terminal running (no exit code).
    pub(crate) running: bool,
    /// The Daemon counts what is typed (`term.typed`).
    pub(crate) counts: bool,
    /// What the newest list says to somebody who types.
    pub(crate) seen: Seen,
    /// The Host's session epoch.
    pub(crate) epoch: u64,
}

impl LiveTarget {
    fn none() -> LiveTarget {
        LiveTarget {
            channel: None,
            supported: false,
            listed: false,
            has_terminal: false,
            running: false,
            counts: false,
            seen: Seen::default(),
            epoch: 0,
        }
    }
}

enum Remote {
    /// Not attached.
    Idle,
    /// `term.attach` request `seq` is in flight on `ch`.
    Attaching {
        ch: Channel,
        seq: u64,
        ticket: Ticket,
    },
    /// Attached on `ch`.
    Attached { ch: Channel },
}

impl Remote {
    fn channel(&self) -> Option<&Channel> {
        match self {
            Remote::Idle => None,
            Remote::Attaching { ch, .. } | Remote::Attached { ch } => Some(ch),
        }
    }

    fn attached_on(&self, token: u64) -> Option<&Channel> {
        match self {
            Remote::Attached { ch } if ch.token() == token => Some(ch),
            _ => None,
        }
    }
}

struct Slot {
    id: u64,
    host: SignKey,
    terminal: Uuid,
    listener: Arc<dyn LiveListener>,
    /// The phone's own fit, sent after every attach.
    wanted: Option<(u16, u16)>,
    remote: Remote,
    /// The last state told to the app.
    state: Option<LiveState>,
    /// The agent exited (`term.exit`): input is off.
    exited: bool,
    /// The Host session the slot last attached on (until it ends): what that session sent
    /// (the attach answer's size and state, output, `term.size`, `term.exit`) reaches the
    /// app only while this is still it.
    session: Option<u64>,
    typing: Typing<u64>,
    /// The last time without a session, once the view was attached: since and until when.
    away: Option<(u64, Option<u64>)>,
    /// The Host session epoch of the first attach: older observations are of another view.
    first_epoch: Option<u64>,
    counts: bool,
    seen: Seen,
    /// The Host session whose list `seen` is from.
    seen_on: Option<u64>,
    /// The Daemon was asked on this session what has arrived.
    asking: Option<u64>,
    /// The app was told that typing is kept.
    told: bool,
    /// A thread looks when the time is over.
    looks: bool,
    /// The first key after which nothing has come from the session.
    unheard: Option<u64>,
    /// A thread waits for what comes after it.
    listens: bool,
    /// The session that says nothing, until it answers or ends.
    silent: Option<Channel>,
}

impl Slot {
    fn line(&self) -> Line<u64> {
        let open = match &self.remote {
            Remote::Attached { ch } if !self.exited => Some(ch.token()),
            _ => None,
        };
        Line {
            open,
            away: self.away,
        }
    }
}

struct St {
    next_slot: u64,
    next_seq: u64,
    slot: Option<Slot>,
}

enum Ev {
    State(LiveState),
    Size(u16, u16),
    Output(Vec<u8>),
    Exit(i32),
    Typing(TypingState),
}

/// An event on its way: its slot, the Host session it came from (session-bound events:
/// size, output, exit), the event.
type Item = (u64, Option<u64>, Ev);

struct Queue {
    items: VecDeque<Item>,
    /// Output bytes in `items`.
    output: usize,
}

struct Inner {
    core: Weak<Core>,
    st: Mutex<St>,
    q: Mutex<Queue>,
    cv: Condvar,
}

/// The Terminal View's state and its dispatcher thread.
pub(crate) struct Lives {
    inner: Arc<Inner>,
}

impl Lives {
    pub(crate) fn new(core: Weak<Core>) -> Lives {
        let inner = Arc::new(Inner {
            core,
            st: Mutex::new(St {
                next_slot: 1,
                next_seq: 1,
                slot: None,
            }),
            q: Mutex::new(Queue {
                items: VecDeque::new(),
                output: 0,
            }),
            cv: Condvar::new(),
        });
        let w = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-live".into())
            .spawn(move || dispatch(w));
        Lives { inner }
    }

    fn target(&self, host: &SignKey, terminal: &Uuid) -> LiveTarget {
        match self.inner.core.upgrade() {
            Some(core) => target(&core, host, terminal),
            None => LiveTarget::none(),
        }
    }

    /// Opens the Terminal View of `terminal` of `host` (closing the one open before); returns
    /// its slot id. Never blocks.
    pub(crate) fn open(
        &self,
        host: SignKey,
        terminal: Uuid,
        listener: Arc<dyn LiveListener>,
    ) -> u64 {
        let t = self.target(&host, &terminal);
        let mut st = lk(&self.inner.st);
        if let Some(old) = st.slot.take() {
            self.release(old);
        }
        let id = st.next_slot;
        st.next_slot += 1;
        st.slot = Some(Slot {
            id,
            host,
            terminal,
            listener,
            wanted: None,
            remote: Remote::Idle,
            state: None,
            exited: false,
            session: None,
            typing: Typing::default(),
            away: None,
            first_epoch: None,
            counts: false,
            seen: Seen::default(),
            seen_on: None,
            asking: None,
            told: false,
            looks: false,
            unheard: None,
            listens: false,
            silent: None,
        });
        if let Some(slot) = st.slot.as_mut() {
            self.set_state(slot, LiveState::Waiting);
        }
        self.start(&mut st, t);
        id
    }

    /// Closes slot `id`: the Daemon detaches it and nothing more reaches its listener.
    /// Idempotent; a slot that is no longer open is ignored.
    pub(crate) fn close(&self, id: u64) {
        let mut st = lk(&self.inner.st);
        if st.slot.as_ref().is_some_and(|s| s.id == id) {
            if let Some(old) = st.slot.take() {
                self.release(old);
            }
        }
    }

    /// Ends `slot` at the Daemon and drops what is queued for it.
    fn release(&self, slot: Slot) {
        match slot.remote {
            Remote::Idle => {
                if let Some(ch) = slot.silent {
                    let _ = ch.send_control(&ClientMsg::TermDetach {
                        terminal: slot.terminal,
                    });
                }
            }
            Remote::Attaching { ch, ticket, .. } => {
                // The attach goes first on the wire, so the Daemon attaches and detaches.
                ticket.cancel();
                let _ = ch.send_control(&ClientMsg::TermDetach {
                    terminal: slot.terminal,
                });
            }
            Remote::Attached { ch } => {
                let _ = ch.send_control(&ClientMsg::TermDetach {
                    terminal: slot.terminal,
                });
            }
        }
        let mut q = lk(&self.inner.q);
        let mut freed = 0;
        q.items.retain(|(s, _, e)| {
            if *s != slot.id {
                return true;
            }
            if let Ev::Output(b) = e {
                freed += b.len();
            }
            false
        });
        q.output -= freed;
    }

    /// Types `data` into slot `id`'s Terminal: now, or when the session is back within a few
    /// seconds. False when neither is possible (the agent exited, the session's queue is full).
    pub(crate) fn input(
        &self,
        id: u64,
        data: String,
        observed_completion_id: Option<String>,
        epoch: u64,
    ) -> bool {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_mut().filter(|s| s.id == id) else {
            return false;
        };
        if slot.exited {
            return false;
        }
        let Some(core) = self.inner.core.upgrade() else {
            return false;
        };
        let core_st = core.st();
        if !core_st
            .chain
            .as_ref()
            .and_then(|c| c.head().member(&slot.host))
            .is_some_and(|m| m.role == ottiri_protocol::ring::Role::Daemon)
        {
            return false;
        }
        let Some(host) = core_st.hosts.get(&slot.host) else {
            return false;
        };
        // What the app saw last can be of the session before, when that one just ended.
        let just = slot
            .away
            .is_some_and(|(_, back)| back.is_none_or(|back| now_ms() <= back + SETTLE_MS));
        let first = slot.first_epoch.filter(|_| just).unwrap_or(host.epoch());
        if !(first..=host.epoch()).contains(&epoch) {
            return false;
        }
        let terminal = slot.terminal.to_string();
        if let Some(list) = host.current_terminals() {
            let t = list.iter().find(|t| t.id == terminal);
            if t.is_none_or(|t| t.exit_code.is_some()) {
                return false;
            }
        }
        let handled = crate::attention::observed(host, &observed_completion_id);
        let seen = host.seen(&slot.terminal);
        drop(core_st);
        self.types(slot, data, handled, seen)
    }

    fn types(&self, slot: &mut Slot, data: String, handled: Option<Uuid>, seen: Seen) -> bool {
        let line = slot.line();
        let waits = slot.state == Some(LiveState::Waiting);
        let away = waits && slot.away.is_some_and(|it| it.1.is_none());
        if line.open.is_none() && !away {
            return false;
        }
        let pieces = std::iter::once(data.as_str());
        slot.typing.add(pieces, now_ms(), seen, line) && self.go(slot, handled)
    }

    /// Does with what was typed what can be done now. `false`: it was not taken.
    fn go(&self, slot: &mut Slot, handled: Option<Uuid>) -> bool {
        loop {
            let line = slot.line();
            match slot.typing.step(now_ms(), line) {
                Step::Nothing => {
                    if std::mem::take(&mut slot.told) {
                        self.push(slot.id, None, Ev::Typing(TypingState::Sent));
                    }
                    return true;
                }
                Step::Wait => break,
                Step::Ask(on) => match self.ask(slot, on) {
                    Some(step) => {
                        if let Step::Lost(why, part) = step {
                            self.lost(slot, why, part);
                            return false;
                        }
                    }
                    None => break,
                },
                Step::Send(on, piece) => {
                    let Remote::Attached { ch } = &slot.remote else {
                        break;
                    };
                    let writer = slot.typing.writer;
                    let sent = ch.send(&ClientMsg::TermInput {
                        terminal: slot.terminal,
                        data: piece.text,
                        handled_completion_id: handled,
                        typed: Some(Stroke { writer, n: piece.n }),
                    });
                    slot.typing.sent(on);
                    match sent {
                        Ok(()) => self.listen(slot),
                        // Its end is on the way here.
                        Err(NotSent::Closed | NotSent::WriteFailed) => {
                            slot.typing.came_back(piece.n, true);
                            break;
                        }
                        Err(_) => {
                            slot.typing.forget();
                            if slot.told {
                                self.lost(slot, Why::TooLong, false);
                            }
                            return false;
                        }
                    }
                }
                Step::Lost(why, part) => self.lost(slot, why, part),
            }
        }
        if slot.typing.holds() && slot.line().open.is_none() {
            if !std::mem::replace(&mut slot.told, true) {
                self.push(slot.id, None, Ev::Typing(TypingState::Kept));
            }
            self.look(slot);
        }
        true
    }

    fn lost(&self, slot: &mut Slot, why: Why, part: bool) {
        slot.told = false;
        let why = match why {
            Why::TooLong => TypingLost::TooLong,
            Why::OtherRun => TypingLost::Restarted,
            Why::Asks => TypingLost::Asks,
        };
        self.push(slot.id, None, Ev::Typing(TypingState::Lost { why, part }));
    }

    /// Asks the Daemon what has arrived; an older one cannot tell, and its new list has to do.
    fn ask(&self, slot: &mut Slot, on: u64) -> Option<Step<u64>> {
        if !slot.counts {
            let (seen, line) = (slot.seen, slot.line());
            let listed = slot.seen_on == Some(on);
            return listed.then(|| slot.typing.answer(now_ms(), on, None, seen, line));
        }
        let Remote::Attached { ch } = &slot.remote else {
            return None;
        };
        if slot.asking == Some(on) {
            return None;
        }
        let (weak, id) = (Arc::downgrade(&self.inner), slot.id);
        let writer = slot.typing.writer;
        let question = ClientMsg::TermTyped {
            terminal: slot.terminal,
            writer,
        };
        let asked = ch.request_then(&question, ASK_TIMEOUT, move |reply| {
            if let Some(inner) = weak.upgrade() {
                Lives { inner }.arrived(id, on, reply);
            }
        });
        if asked.is_ok() {
            slot.asking = Some(on);
            self.listen(slot);
        }
        None
    }

    fn arrived(&self, id: u64, on: u64, reply: Result<Reply, RequestError>) {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_mut().filter(|s| s.id == id) else {
            return;
        };
        if slot.asking != Some(on) {
            return;
        }
        slot.asking = None;
        let answer = match reply {
            Ok(Ok(it)) => serde_json::from_value::<Arrived>(it).ok(),
            Ok(Err(_)) => None,
            // On another session it is asked again, and on this one too.
            Err(_) => {
                self.go(slot, None);
                return;
            }
        };
        let (last, seen) = answer.map(|it| (it.last, it.seen)).unzip();
        let (seen, line) = (seen.unwrap_or(slot.seen), slot.line());
        match slot.typing.answer(now_ms(), on, last, seen, line) {
            Step::Lost(why, part) => self.lost(slot, why, part),
            // What it says to send is still the next step.
            _ => {
                self.go(slot, None);
            }
        }
    }

    /// A person typed: something has to come from the session now.
    fn listen(&self, slot: &mut Slot) {
        let Remote::Attached { ch } = &slot.remote else {
            return;
        };
        if slot.unheard.is_none_or(|at| ch.heard() >= at) {
            slot.unheard = Some(now_ms());
        }
        if slot.listens {
            return;
        }
        let (weak, id) = (Arc::downgrade(&self.inner), slot.id);
        let listens = std::thread::Builder::new()
            .name("ottiri-ffi-listen".into())
            .spawn(move || {
                let (mut asked, mut last) = (None, now_ms());
                loop {
                    std::thread::sleep(LISTEN_EVERY);
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    let stood_still = now_ms().saturating_sub(last) > STOOD_STILL_MS;
                    last = now_ms();
                    if !(Lives { inner }).listens(id, &mut asked, stood_still) {
                        return;
                    }
                }
            });
        slot.listens = listens.is_ok();
    }

    /// Whether to go on. `asked`: for which key the Daemon was asked. `stood_still`: this phone
    /// did, not the connection.
    fn listens(&self, id: u64, asked: &mut Option<u64>, stood_still: bool) -> bool {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_mut().filter(|s| s.id == id) else {
            return false;
        };
        let now = now_ms();
        if stood_still {
            slot.unheard = slot.unheard.map(|_| now);
        }
        let unheard = match &slot.remote {
            Remote::Attached { ch } => slot.unheard.filter(|at| ch.heard() < *at),
            _ => None,
        };
        let (Some(at), Some(ch)) = (unheard, slot.remote.channel().cloned()) else {
            (slot.listens, slot.unheard) = (false, None);
            return false;
        };
        let silent = now.saturating_sub(at);
        if *asked != Some(at) {
            if silent >= ASK_AFTER_MS && self.calls(id, &ch) {
                *asked = Some(at);
            }
            return true;
        }
        if silent < ASK_AFTER_MS + INTERRUPTED_MS {
            return true;
        }
        (slot.listens, slot.unheard, slot.asking) = (false, None, None);
        slot.remote = Remote::Idle;
        slot.silent = Some(ch);
        slot.away = Some((now, None));
        self.set_state(slot, LiveState::Waiting);
        false
    }

    /// Asks for any answer. The view that waits for it attaches again.
    fn calls(&self, id: u64, ch: &Channel) -> bool {
        let (weak, token, again) = (Arc::downgrade(&self.inner), ch.token(), ch.clone());
        let question = ClientMsg::TermSubmitStatus {
            terminal: Uuid::nil(),
            replies: Vec::new(),
        };
        let asked = ch.request_then(&question, REQUEST_TIMEOUT, move |reply| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let lives = Lives { inner };
            let mut st = lk(&lives.inner.st);
            let silent = |s: &&mut Slot| {
                s.id == id && s.silent.as_ref().is_some_and(|ch| ch.token() == token)
            };
            let Some(slot) = st.slot.as_mut().filter(silent) else {
                return;
            };
            match reply {
                Ok(_) => {
                    slot.silent = None;
                    let (host, terminal) = (slot.host, slot.terminal);
                    let t = lives.target(&host, &terminal);
                    lives.start(&mut st, t);
                }
                Err(RequestError::Unanswered(Unanswered::TimedOut)) => {
                    lives.calls(id, &again);
                }
                // The session ended; the next one attaches.
                Err(_) => {}
            }
        });
        asked.is_ok()
    }

    /// Looks again when what is kept is too old.
    fn look(&self, slot: &mut Slot) {
        let Some((since, None)) = slot.away else {
            return;
        };
        if slot.looks {
            return;
        }
        let (weak, id) = (Arc::downgrade(&self.inner), slot.id);
        let wait = (since + KEPT_MS + 20).saturating_sub(now_ms());
        let looks = std::thread::Builder::new()
            .name("ottiri-ffi-typing".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(wait));
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let lives = Lives { inner };
                let mut st = lk(&lives.inner.st);
                if let Some(slot) = st.slot.as_mut().filter(|s| s.id == id) {
                    slot.looks = false;
                    lives.go(slot, None);
                }
            });
        slot.looks = looks.is_ok();
    }

    #[cfg(test)]
    fn input_for_test(&self, id: u64, data: String) -> bool {
        let mut st = lk(&self.inner.st);
        let slot = st.slot.as_mut().filter(|s| s.id == id && !s.exited);
        slot.is_some_and(|s| {
            self.types(
                s,
                data,
                None,
                Seen {
                    run: Some(1),
                    asks: None,
                },
            )
        })
    }

    /// The phone's fit for slot `id` (clamped); sent now when attached, and after every
    /// attach. The Daemon applies it only once this phone types.
    pub(crate) fn resize(&self, id: u64, cols: u16, rows: u16) {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_mut().filter(|s| s.id == id) else {
            return;
        };
        let size = (
            cols.clamp(MIN_SIZE, MAX_SIZE),
            rows.clamp(MIN_SIZE, MAX_SIZE),
        );
        slot.wanted = Some(size);
        if let Some(ch) = slot.remote.channel() {
            let _ = ch.send(&ClientMsg::TermResize {
                terminal: slot.terminal,
                cols: size.0,
                rows: size.1,
            });
        }
    }

    /// Attaches the slot on what `t` offers, or says why not.
    fn start(&self, st: &mut St, t: LiveTarget) {
        let Some(slot) = st.slot.as_mut() else {
            return;
        };
        if let Remote::Attaching { ticket, .. } = std::mem::replace(&mut slot.remote, Remote::Idle)
        {
            ticket.cancel();
        }
        if t.listed && !t.has_terminal {
            self.set_state(slot, LiveState::Gone);
            return;
        }
        slot.counts = t.counts;
        if t.channel.is_some() {
            slot.first_epoch.get_or_insert(t.epoch);
        }
        Self::note(slot, &t);
        let Some(ch) = t.channel else {
            self.set_state(slot, LiveState::Waiting);
            return;
        };
        if !t.supported {
            self.set_state(slot, LiveState::Unsupported);
            return;
        }
        let seq = st.next_seq;
        st.next_seq += 1;
        self.attach(st.slot.as_mut().expect("the slot"), ch, seq);
    }

    /// What a new list says to somebody who types.
    fn note(slot: &mut Slot, t: &LiveTarget) {
        if t.listed {
            slot.seen = t.seen;
            slot.seen_on = t.channel.as_ref().map(Channel::token);
        }
    }

    /// Sends `term.attach` (and the phone's size right behind it) on `ch`.
    fn attach(&self, slot: &mut Slot, ch: Channel, seq: u64) {
        let id = slot.id;
        let token = ch.token();
        slot.session = Some(token);
        slot.silent = None;
        let weak = Arc::downgrade(&self.inner);
        let sent = ch.request_then(
            &ClientMsg::TermAttach {
                terminal: slot.terminal,
            },
            attach_timeout(&self.inner.core),
            move |r| {
                if let Some(inner) = weak.upgrade() {
                    Lives { inner }.on_attached(id, token, seq, r);
                }
            },
        );
        match sent {
            Ok(ticket) => {
                if let Some((cols, rows)) = slot.wanted {
                    let _ = ch.send(&ClientMsg::TermResize {
                        terminal: slot.terminal,
                        cols,
                        rows,
                    });
                }
                slot.remote = Remote::Attaching { ch, seq, ticket };
            }
            Err(NotSent::Encode(reason)) => {
                slot.remote = Remote::Idle;
                self.set_state(slot, LiveState::Refused { reason });
            }
            Err(NotSent::Busy) => {
                slot.remote = Remote::Idle;
                self.set_state(
                    slot,
                    LiveState::Refused {
                        reason: "busy".into(),
                    },
                );
            }
            // The session just ended; the next one attaches.
            Err(_) => {
                slot.remote = Remote::Idle;
                self.set_state(slot, LiveState::Waiting);
            }
        }
    }

    /// The answer to attach request `seq` of slot `id` on session `token`.
    fn on_attached(&self, id: u64, token: u64, seq: u64, r: Result<Reply, RequestError>) {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_mut().filter(|s| s.id == id) else {
            return;
        };
        let current = matches!(
            &slot.remote,
            Remote::Attaching { ch, seq: s, .. } if ch.token() == token && *s == seq
        );
        if !current {
            return;
        }
        let Remote::Attaching { ch, .. } = std::mem::replace(&mut slot.remote, Remote::Idle) else {
            return;
        };
        match r {
            Ok(Ok(v)) => {
                slot.remote = Remote::Attached { ch };
                slot.exited = false;
                if let Some((cols, rows)) = size_of(&v) {
                    self.push(slot.id, Some(token), Ev::Size(cols, rows));
                }
                self.set_state_from(slot, LiveState::Live, token);
                if let Some((_, back @ None)) = &mut slot.away {
                    *back = Some(now_ms());
                }
                self.go(slot, None);
            }
            Ok(Err(reason)) => {
                let state = if reason.starts_with("unknown terminal") {
                    LiveState::Gone
                } else {
                    LiveState::Refused { reason }
                };
                self.set_state_from(slot, state, token);
            }
            Err(
                e @ (RequestError::NotSent(NotSent::TimedOut)
                | RequestError::Unanswered(Unanswered::TimedOut)),
            ) => {
                // Written but unanswered: the Daemon may have attached; a detach right
                // behind it on the same session ends that either way.
                if e == RequestError::Unanswered(Unanswered::TimedOut) {
                    let _ = ch.send_control(&ClientMsg::TermDetach {
                        terminal: slot.terminal,
                    });
                }
                self.set_state_from(
                    slot,
                    LiveState::Refused {
                        reason: "timed out".into(),
                    },
                    token,
                );
            }
            Err(RequestError::NotSent(NotSent::Encode(reason))) => {
                self.set_state_from(slot, LiveState::Refused { reason }, token);
            }
            // The session ended; the next one attaches.
            Err(_) => self.set_state(slot, LiveState::Waiting),
        }
    }

    /// `host`'s session is Ready: the open view attaches (or learns it cannot).
    pub(crate) fn session_ready(&self, host: SignKey) {
        let Some(terminal) = self.slot_on(&host) else {
            return;
        };
        let t = self.target(&host, &terminal);
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_ref() else {
            return;
        };
        if slot.host != host || slot.terminal != terminal {
            return;
        }
        // Already attaching or attached on this session.
        let token = t.channel.as_ref().map(|c| c.token());
        if token.is_some() && slot.remote.channel().map(|c| c.token()) == token {
            return;
        }
        self.start(&mut st, t);
    }

    /// `host`'s session `token` ended: the open view waits for the next one.
    pub(crate) fn session_ended(&self, host: SignKey, token: u64) {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st.slot.as_mut().filter(|s| s.host == host) else {
            return;
        };
        let on_this = match slot.remote.channel() {
            Some(ch) => ch.token() == token,
            None => true,
        };
        if !on_this {
            return;
        }
        if let Remote::Attaching { ticket, .. } = std::mem::replace(&mut slot.remote, Remote::Idle)
        {
            ticket.cancel();
        }
        if slot.state == Some(LiveState::Live) {
            slot.away = Some((now_ms(), None));
        }
        (slot.asking, slot.silent) = (None, None);
        // Nothing of the ended session reaches the app any more: the next one replays.
        if slot.session == Some(token) {
            slot.session = None;
        }
        self.drop_session(token);
        if slot.state != Some(LiveState::Gone) {
            self.set_state(slot, LiveState::Waiting);
        }
    }

    /// `host`'s session listed its Terminals: a viewed Terminal no longer there is gone; one
    /// that is back attaches again; one that ended and runs again (a Relaunch of an ended
    /// Terminal) attaches again too, for a fresh replay with input on. That fresh attach is
    /// an explicit transition for the app: `Waiting`, then the attach answer's `Live`. An
    /// attach in flight is left alone.
    pub(crate) fn listed(&self, host: SignKey) {
        let Some(terminal) = self.slot_on(&host) else {
            return;
        };
        let t = self.target(&host, &terminal);
        self.listed_with(host, terminal, t);
    }

    fn listed_with(&self, host: SignKey, terminal: Uuid, t: LiveTarget) {
        if !t.listed {
            return;
        }
        let mut st = lk(&self.inner.st);
        let Some(slot) = st
            .slot
            .as_mut()
            .filter(|s| s.host == host && s.terminal == terminal)
        else {
            return;
        };
        Self::note(slot, &t);
        if !t.has_terminal && slot.state != Some(LiveState::Gone) {
            if let Remote::Attaching { ticket, .. } =
                std::mem::replace(&mut slot.remote, Remote::Idle)
            {
                ticket.cancel();
            }
            self.set_state(slot, LiveState::Gone);
            if slot.typing.holds() {
                slot.typing.forget();
                self.lost(slot, Why::TooLong, false);
            }
        } else if t.has_terminal && slot.state == Some(LiveState::Gone) {
            self.start(&mut st, t);
        } else if t.has_terminal
            && t.running
            && slot.exited
            && !matches!(slot.remote, Remote::Attaching { .. })
        {
            self.set_state(slot, LiveState::Waiting);
            let token = t.channel.as_ref().map(Channel::token);
            match slot.remote.channel().cloned() {
                // Attached on the current session: attach again on it.
                Some(ch) if Some(ch.token()) == token => {
                    let seq = st.next_seq;
                    st.next_seq += 1;
                    self.attach(st.slot.as_mut().expect("the slot"), ch, seq);
                }
                _ => self.start(&mut st, t),
            }
        } else if slot.typing.holds() {
            self.go(slot, None);
        }
    }

    /// The open view's Terminal, if it is on `host`.
    fn slot_on(&self, host: &SignKey) -> Option<Uuid> {
        lk(&self.inner.st)
            .slot
            .as_ref()
            .filter(|s| s.host == *host)
            .map(|s| s.terminal)
    }

    /// Output of `terminal` from session `token` of `host`.
    pub(crate) fn output(&self, host: SignKey, token: u64, terminal: Uuid, data: Vec<u8>) {
        let mut st = lk(&self.inner.st);
        let seq = st.next_seq;
        let Some(slot) = st
            .slot
            .as_mut()
            .filter(|s| s.host == host && s.terminal == terminal)
        else {
            return;
        };
        let Some(ch) = slot.remote.attached_on(token).cloned() else {
            return;
        };
        if self.push(slot.id, Some(token), Ev::Output(data)) {
            // The app stalled: what waited is dropped; a fresh replay replaces it.
            self.attach(slot, ch, seq);
            st.next_seq += 1;
        }
    }

    /// The size of `terminal` changed (`term.size` from session `token` of `host`).
    pub(crate) fn size(&self, host: SignKey, token: u64, terminal: Uuid, cols: u16, rows: u16) {
        let st = lk(&self.inner.st);
        let Some(slot) = st
            .slot
            .as_ref()
            .filter(|s| s.host == host && s.terminal == terminal)
        else {
            return;
        };
        if slot.remote.attached_on(token).is_some() {
            self.push(slot.id, Some(token), Ev::Size(cols, rows));
        }
    }

    /// `terminal`'s agent exited (`term.exit` from session `token` of `host`).
    pub(crate) fn exit(&self, host: SignKey, token: u64, terminal: Uuid, code: i32) {
        let mut st = lk(&self.inner.st);
        let Some(slot) = st
            .slot
            .as_mut()
            .filter(|s| s.host == host && s.terminal == terminal)
        else {
            return;
        };
        if slot.remote.attached_on(token).is_some() {
            slot.exited = true;
            self.push(slot.id, Some(token), Ev::Exit(code));
        }
    }

    /// Revokes the open view if it is on `host` (it refused this phone).
    pub(crate) fn revoke_host(&self, host: SignKey) {
        let mut st = lk(&self.inner.st);
        if st.slot.as_ref().is_some_and(|s| s.host == host) {
            if let Some(old) = st.slot.take() {
                self.release(old);
            }
        }
    }

    /// Revokes the open view (forget, dispose, another attachment of the app).
    pub(crate) fn revoke_for_lease(&self, lease: u64) {
        let core = self.inner.core.upgrade();
        let mut st = lk(&self.inner.st);
        if core.as_ref().is_some_and(|core| core.lease_is(lease)) {
            if let Some(old) = st.slot.take() {
                self.release(old);
            }
        }
    }

    pub(crate) fn revoke_all(&self) {
        let mut st = lk(&self.inner.st);
        if let Some(old) = st.slot.take() {
            self.release(old);
        }
    }

    /// A lifecycle state of the slot itself (waiting, unsupported, gone from the list).
    fn set_state(&self, slot: &mut Slot, state: LiveState) {
        self.change_state(slot, state, None);
    }

    /// A state Host session `token` decided (its attach answer): fenced like its output.
    fn set_state_from(&self, slot: &mut Slot, state: LiveState, token: u64) {
        self.change_state(slot, state, Some(token));
    }

    fn change_state(&self, slot: &mut Slot, state: LiveState, token: Option<u64>) {
        if slot.state.as_ref() == Some(&state) {
            return;
        }
        slot.state = Some(state.clone());
        self.push(slot.id, token, Ev::State(state));
    }

    /// Queues `e` for slot `slot` (from Host session `token`, if it is bound to one). Never
    /// blocks, never calls out. True when queued output went over [`MAX_QUEUED_OUTPUT`]: all
    /// of it was dropped.
    fn push(&self, slot: u64, token: Option<u64>, e: Ev) -> bool {
        let mut q = lk(&self.inner.q);
        if let Ev::Output(b) = &e {
            q.output += b.len();
        }
        q.items.push_back((slot, token, e));
        let over = q.output > MAX_QUEUED_OUTPUT;
        if over {
            q.items.retain(|(_, _, e)| !matches!(e, Ev::Output(_)));
            q.output = 0;
        }
        drop(q);
        self.inner.cv.notify_all();
        over
    }

    /// Drops what is queued from Host session `token` (it ended).
    fn drop_session(&self, token: u64) {
        let mut q = lk(&self.inner.q);
        let mut freed = 0;
        q.items.retain(|(_, t, e)| {
            if *t != Some(token) {
                return true;
            }
            if let Ev::Output(b) = e {
                freed += b.len();
            }
            false
        });
        q.output -= freed;
    }

    /// The listener of slot `id`, if it is still the open one and, for an event bound to Host
    /// session `token`, that session is still the slot's.
    fn listener(&self, id: u64, token: Option<u64>) -> Option<Arc<dyn LiveListener>> {
        lk(&self.inner.st)
            .slot
            .as_ref()
            .filter(|s| s.id == id)
            .filter(|s| token.is_none_or(|t| s.session == Some(t)))
            .map(|s| s.listener.clone())
    }

    /// Output bytes waiting for the app (tests).
    #[cfg(test)]
    fn queued_output(&self) -> usize {
        lk(&self.inner.q).output
    }
}

fn attach_timeout(core: &Weak<Core>) -> Duration {
    core.upgrade()
        .map_or(REQUEST_TIMEOUT, |c| c.cfg.chat_timeout)
}

/// `{cols, rows}` of an attach answer.
fn size_of(v: &Value) -> Option<(u16, u16)> {
    let n = |k: &str| v.get(k)?.as_u64().and_then(|n| u16::try_from(n).ok());
    Some((n("cols")?, n("rows")?))
}

fn target(core: &Core, host: &SignKey, terminal: &Uuid) -> LiveTarget {
    let st = core.st();
    match st.hosts.get(host) {
        Some(h) => {
            let t = h.chat_target(&terminal.to_string());
            LiveTarget {
                channel: t.channel,
                supported: h.features().terminal_view,
                listed: t.listed,
                has_terminal: t.has_terminal,
                running: h
                    .current_terminal(&terminal.to_string())
                    .is_some_and(|v| v.exit_code.is_none()),
                counts: h.counts_typing(),
                seen: h.seen(terminal),
                epoch: h.epoch(),
            }
        }
        None => LiveTarget::none(),
    }
}

/// The next event to deliver, with adjacent output of the same slot merged.
fn next(inner: &Weak<Inner>) -> Option<Item> {
    loop {
        let i = inner.upgrade()?;
        let mut q = lk(&i.q);
        if let Some((slot, token, e)) = q.items.pop_front() {
            let e = match e {
                Ev::Output(mut b) => {
                    q.output -= b.len();
                    while b.len() < MAX_MERGED {
                        match q.items.front() {
                            Some((s, t, Ev::Output(_))) if *s == slot && *t == token => {}
                            _ => break,
                        }
                        if let Some((_, _, Ev::Output(more))) = q.items.pop_front() {
                            q.output -= more.len();
                            b.extend_from_slice(&more);
                        }
                    }
                    Ev::Output(b)
                }
                e => e,
            };
            return Some((slot, token, e));
        }
        let (g, _) =
            i.cv.wait_timeout(q, Duration::from_secs(1))
                .unwrap_or_else(|e| e.into_inner());
        drop(g);
        if Arc::strong_count(&i) == 1 {
            return None;
        }
    }
}

/// The dispatcher: calls the open view's listener in order, never under a lock. An event of
/// a slot that is no longer open, or of a Host session the slot is no longer attached on, is
/// dropped. A listener that fails (a stale JS runtime) is closed.
fn dispatch(inner: Weak<Inner>) {
    while let Some((slot, token, e)) = next(&inner) {
        let Some(i) = inner.upgrade() else { return };
        let lives = Lives { inner: i };
        let listener = lives.listener(slot, token);
        drop(lives);
        let Some(l) = listener else { continue };
        let event = match e {
            Ev::State(state) => LiveEvent::State { state },
            Ev::Size(cols, rows) => LiveEvent::Size { cols, rows },
            Ev::Output(b) => LiveEvent::Output {
                b64: base64::engine::general_purpose::STANDARD.encode(b),
            },
            Ev::Exit(code) => LiveEvent::Exit { code },
            Ev::Typing(state) => LiveEvent::Typing { state },
        };
        if l.on_event(event).is_err() {
            if let Some(i) = inner.upgrade() {
                Lives { inner: i }.close(slot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FfiError;
    use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
    use ottiri_protocol::msg::Outcome;
    use serde_json::json;
    use std::time::Instant;

    /// A session for tests: every frame written, as JSON.
    #[derive(Clone, Default)]
    struct Wire(Arc<Mutex<Vec<Value>>>);

    impl std::io::Write for Wire {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            match read_frame(&mut &b[..], MAX_FRAME_LEN).unwrap().unwrap() {
                Frame::Json(j) => lk(&self.0).push(serde_json::from_slice(&j).unwrap()),
                _ => panic!("not json"),
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Wire {
        fn types(&self) -> Vec<String> {
            lk(&self.0)
                .iter()
                .map(|v| v["t"].as_str().unwrap_or("").to_string())
                .collect()
        }
        fn frames(&self) -> Vec<Value> {
            lk(&self.0).clone()
        }
    }

    /// The Daemon answers request `id` once its frame was written (an answer to a frame
    /// still queued would take it out of the queue).
    fn answer(w: &Wire, ch: &Channel, id: u64, ok: Value) {
        wait("the request", || {
            w.frames().iter().any(|f| f["id"] == json!(id))
        });
        ch.complete(id, Outcome::Ok { ok });
    }

    fn answer_err(w: &Wire, ch: &Channel, id: u64, err: &str) {
        wait("the request", || {
            w.frames().iter().any(|f| f["id"] == json!(id))
        });
        ch.complete(id, Outcome::Err { err: err.into() });
    }

    fn chan() -> (Channel, Wire) {
        let w = Wire::default();
        (
            Channel::with_writer(Box::new(w.clone()), 0, Default::default()).unwrap(),
            w,
        )
    }

    /// Records events; can be held (a stalled JS thread).
    #[derive(Default)]
    struct Rec {
        events: Mutex<Vec<LiveEvent>>,
        hold: Mutex<()>,
    }

    impl LiveListener for Rec {
        fn on_event(&self, e: LiveEvent) -> Result<(), FfiError> {
            let _g = lk(&self.hold);
            lk(&self.events).push(e);
            Ok(())
        }
    }

    impl Rec {
        fn states(&self) -> Vec<LiveState> {
            lk(&self.events)
                .iter()
                .filter_map(|e| match e {
                    LiveEvent::State { state } => Some(state.clone()),
                    _ => None,
                })
                .collect()
        }
        fn output(&self) -> usize {
            lk(&self.events)
                .iter()
                .map(|e| match e {
                    LiveEvent::Output { b64 } => base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .unwrap()
                        .len(),
                    _ => 0,
                })
                .sum()
        }
    }

    fn wait(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn key() -> SignKey {
        static KEY: std::sync::OnceLock<SignKey> = std::sync::OnceLock::new();
        *KEY.get_or_init(|| {
            ottiri_protocol::ring::DeviceKeys::generate()
                .unwrap()
                .sign_key()
        })
    }

    fn ready(ch: &Channel, supported: bool) -> LiveTarget {
        LiveTarget {
            channel: Some(ch.clone()),
            supported,
            listed: true,
            has_terminal: true,
            running: true,
            ..LiveTarget::none()
        }
    }

    /// A view open on `ch` (no Core: the target is given).
    fn open(lives: &Lives, rec: &Arc<Rec>, ch: &Channel, supported: bool) -> u64 {
        let id = lives.open(key(), Uuid::nil(), rec.clone());
        let mut st = lk(&lives.inner.st);
        lives.start(&mut st, ready(ch, supported));
        id
    }

    #[test]
    fn unsupported_without_term_mobile_capability() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        let id = open(&lives, &rec, &ch, false);
        wait("unsupported", || {
            rec.states().last() == Some(&LiveState::Unsupported)
        });
        assert!(!lives.input_for_test(id, "x".into()));
        lives.resize(id, 40, 20);
        std::thread::sleep(Duration::from_millis(50));
        assert!(w.frames().is_empty(), "never sends: {:?}", w.frames());
    }

    #[test]
    fn attach_then_size_then_live_and_input() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        let id = lives.open(key(), Uuid::nil(), rec.clone());
        lives.resize(id, 40, 20);
        {
            let mut st = lk(&lives.inner.st);
            lives.start(&mut st, ready(&ch, true));
        }
        assert!(!lives.input_for_test(id, "x".into()), "not attached yet");
        wait("attach and resize", || w.frames().len() == 2);
        assert_eq!(w.types(), ["term.attach", "term.resize"]);
        assert_eq!(w.frames()[1]["cols"], json!(40));
        answer(
            &w,
            &ch,
            1,
            json!({"exitCode": null, "cols": 100, "rows": 30}),
        );
        lives.output(key(), ch.token(), Uuid::nil(), b"hi".to_vec());
        wait("live", || lk(&rec.events).len() >= 4);
        assert_eq!(
            lk(&rec.events)[..4],
            [
                LiveEvent::State {
                    state: LiveState::Waiting
                },
                LiveEvent::Size {
                    cols: 100,
                    rows: 30
                },
                LiveEvent::State {
                    state: LiveState::Live
                },
                LiveEvent::Output { b64: "aGk=".into() },
            ]
        );
        assert!(lives.input_for_test(id, "x".into()));
        lives.close(id);
        lives.close(id);
        wait("input and detach", || w.frames().len() == 4);
        assert_eq!(
            w.types(),
            ["term.attach", "term.resize", "term.input", "term.detach"]
        );
        assert!(!lives.input_for_test(id, "y".into()));
    }

    #[test]
    fn output_queue_overflow_reattaches() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        open(&lives, &rec, &ch, true);
        answer(&w, &ch, 1, json!({"cols": 80, "rows": 24}));
        wait("live", || rec.states().contains(&LiveState::Live));
        // The app stalls.
        let hold = lk(&rec.hold);
        let chunk = vec![b'x'; 256 * 1024];
        for _ in 0..30 {
            lives.output(key(), ch.token(), Uuid::nil(), chunk.clone());
        }
        assert!(lives.queued_output() <= MAX_QUEUED_OUTPUT);
        wait("attached again", || {
            w.types().iter().filter(|t| *t == "term.attach").count() == 2
        });
        // Output while attaching again belongs to the old stream: dropped.
        lives.output(key(), ch.token(), Uuid::nil(), chunk.clone());
        assert!(lives.queued_output() < 5 * 1024 * 1024);
        drop(hold);
        let id2 = w.frames().last().unwrap()["id"].as_u64().unwrap();
        answer(&w, &ch, id2, json!({"cols": 80, "rows": 24}));
        lives.output(key(), ch.token(), Uuid::nil(), b"fresh".to_vec());
        wait("fresh output", || {
            lk(&rec.events).last().is_some_and(|e| {
                *e == LiveEvent::Output {
                    b64: "ZnJlc2g=".into(),
                }
            })
        });
        assert!(
            rec.output() < 30 * 256 * 1024,
            "the stalled output was dropped"
        );
    }

    #[test]
    fn opening_another_and_dropping_the_old_handle_leaves_the_new_one() {
        let lives = Lives::new(Weak::new());
        let (ch, w) = chan();
        let a = Arc::new(Rec::default());
        let ida = open(&lives, &a, &ch, true);
        answer(&w, &ch, 1, json!({}));
        let b = Arc::new(Rec::default());
        let idb = open(&lives, &b, &ch, true);
        assert_ne!(ida, idb);
        // A's close (its handle dropped) does nothing to B.
        lives.close(ida);
        answer(&w, &ch, 2, json!({}));
        wait("b live", || b.states().contains(&LiveState::Live));
        assert!(lives.input_for_test(idb, "b".into()));
        assert!(!lives.input_for_test(ida, "a".into()));
        wait("frames", || w.frames().len() >= 4);
        // A was detached when B opened; nothing more for A.
        assert_eq!(
            w.types(),
            ["term.attach", "term.detach", "term.attach", "term.input"]
        );
        let before = lk(&a.events).len();
        lives.output(key(), ch.token(), Uuid::nil(), b"x".to_vec());
        wait("b output", || b.output() == 1);
        assert_eq!(lk(&a.events).len(), before);
    }

    #[test]
    fn a_delayed_answer_of_an_old_session_is_ignored() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (old, _) = chan();
        let id = open(&lives, &rec, &old, true);
        lives.session_ended(key(), old.token());
        let (new, new_w) = chan();
        {
            let mut st = lk(&lives.inner.st);
            lives.start(&mut st, ready(&new, true));
        }
        // The old session's answer arrives late (its seq was 1).
        lives.on_attached(id, old.token(), 1, Ok(Ok(json!({"cols": 1, "rows": 1}))));
        // Output of the old session is ignored too.
        lives.output(key(), old.token(), Uuid::nil(), b"old".to_vec());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!rec.states().contains(&LiveState::Live));
        assert!(!lives.input_for_test(id, "x".into()));
        answer(&new_w, &new, 1, json!({"cols": 9, "rows": 9}));
        wait("live on the new session", || {
            rec.states().last() == Some(&LiveState::Live)
        });
        assert!(lk(&rec.events).contains(&LiveEvent::Size { cols: 9, rows: 9 }));
        assert_eq!(rec.output(), 0);
    }

    #[test]
    fn rapid_session_end_and_ready_keeps_one_attach() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (mut ch, mut w) = chan();
        let id = open(&lives, &rec, &ch, true);
        for _ in 0..20 {
            lives.session_ended(key(), ch.token());
            ch.fail_all();
            (ch, w) = chan();
            let mut st = lk(&lives.inner.st);
            lives.start(&mut st, ready(&ch, true));
        }
        answer(&w, &ch, 1, json!({}));
        wait("live", || rec.states().last() == Some(&LiveState::Live));
        assert!(lives.input_for_test(id, "x".into()));
    }

    #[test]
    fn attach_errors() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        open(&lives, &rec, &ch, true);
        answer_err(
            &w,
            &ch,
            1,
            "unknown terminal 00000000-0000-0000-0000-000000000000",
        );
        wait("gone", || rec.states().last() == Some(&LiveState::Gone));
        let rec = Arc::new(Rec::default());
        open(&lives, &rec, &ch, true);
        answer_err(&w, &ch, 2, "forbidden: a shell");
        wait("refused", || {
            rec.states().last()
                == Some(&LiveState::Refused {
                    reason: "forbidden: a shell".into(),
                })
        });
    }

    #[test]
    fn listed_running_after_exit_attaches_again() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        let id = open(&lives, &rec, &ch, true);
        answer(
            &w,
            &ch,
            1,
            json!({"exitCode": null, "cols": 80, "rows": 24}),
        );
        wait("live", || rec.states().contains(&LiveState::Live));
        lives.exit(key(), ch.token(), Uuid::nil(), 3);
        assert!(!lives.input_for_test(id, "x".into()), "ended: input off");
        // A list that still shows it ended sends nothing.
        let ended = LiveTarget {
            running: false,
            ..ready(&ch, true)
        };
        lives.listed_with(key(), Uuid::nil(), ended);
        std::thread::sleep(Duration::from_millis(50));
        let attaches = || w.types().iter().filter(|t| *t == "term.attach").count();
        assert_eq!(attaches(), 1);
        // Running again (a Relaunch): a fresh attach, Waiting then Live, input on.
        lives.listed_with(key(), Uuid::nil(), ready(&ch, true));
        wait("attached again", || attaches() == 2);
        // Another list while that attach is in flight does not replace it.
        lives.listed_with(key(), Uuid::nil(), ready(&ch, true));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(attaches(), 2);
        assert!(
            !lives.input_for_test(id, "x".into()),
            "not before the answer"
        );
        let id2 = w
            .frames()
            .iter()
            .rev()
            .find(|f| f["t"] == "term.attach")
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        answer(
            &w,
            &ch,
            id2,
            json!({"exitCode": null, "cols": 80, "rows": 24}),
        );
        wait("live again", || {
            rec.states()
                .ends_with(&[LiveState::Live, LiveState::Waiting, LiveState::Live])
        });
        assert!(lives.input_for_test(id, "x".into()), "input on again");
        // Once attached and running, more lists send nothing more.
        lives.listed_with(key(), Uuid::nil(), ready(&ch, true));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(attaches(), 2);
    }

    /// What is typed while the connection is away for a moment goes out after the Daemon said
    /// what it has, and into the same run only.
    #[test]
    fn typing_survives_a_short_time_without_a_connection() {
        let seen = |run| Seen {
            run: Some(run),
            asks: None,
        };
        let attached = |w: &Wire, ch: &Channel, id| {
            wait("attach", || w.types().contains(&"term.attach".into()));
            answer(w, ch, id, json!({"exitCode": null, "cols": 80, "rows": 24}));
        };
        let types = |lives: &Lives, text: &str| {
            let mut st = lk(&lives.inner.st);
            let slot = st.slot.as_mut().unwrap();
            lives.types(slot, text.into(), None, seen(1))
        };
        let said = |rec: &Rec| {
            let events = lk(&rec.events);
            let last = events.iter().rev().find_map(|e| match e {
                LiveEvent::Typing { state } => Some(*state),
                _ => None,
            });
            last
        };
        for (run, arrives) in [(1, true), (2, false)] {
            let lives = Lives::new(Weak::new());
            let rec = Arc::new(Rec::default());
            let (ch, w) = chan();
            open(&lives, &rec, &ch, true);
            lk(&lives.inner.st).slot.as_mut().unwrap().counts = true;
            attached(&w, &ch, 1);
            // The second one never got there.
            assert!(types(&lives, "a") && types(&lives, "b"));
            lives.session_ended(key(), ch.token());
            assert!(types(&lives, "c") && types(&lives, "d"));
            wait("kept", || said(&rec) == Some(TypingState::Kept));
            let (ch, w) = chan();
            {
                let mut st = lk(&lives.inner.st);
                let target = LiveTarget {
                    counts: true,
                    ..ready(&ch, true)
                };
                lives.start(&mut st, target);
            }
            attached(&w, &ch, 1);
            wait("the question", || w.types().contains(&"term.typed".into()));
            assert!(
                !w.types().contains(&"term.input".into()),
                "before the answer"
            );
            let arrived = Arrived {
                last: 1,
                seen: seen(run),
            };
            answer(&w, &ch, 2, serde_json::to_value(arrived).unwrap());
            let end = match arrives {
                true => TypingState::Sent,
                false => TypingState::Lost {
                    why: TypingLost::Restarted,
                    part: false,
                },
            };
            wait("its end", || said(&rec) == Some(end));
            let typed = || {
                let frames = w.frames().into_iter().filter(|f| f["t"] == "term.input");
                frames.map(|f| f["data"].clone()).collect::<Vec<_>>()
            };
            if arrives {
                wait("what was typed", || typed().len() == 3);
                assert_eq!(typed(), ["b", "c", "d"]);
            }
            // The next key is typed on the new screen.
            assert!(lives.input_for_test(1, "e".into()));
            if !arrives {
                // It was told of a loss: what is there now is asked before anything goes out.
                let asks = || w.types().iter().filter(|t| *t == "term.typed").count();
                wait("the next question", || asks() == 2);
                let now = Arrived {
                    last: 1,
                    seen: seen(1),
                };
                answer(&w, &ch, 3, serde_json::to_value(now).unwrap());
            }
            wait("the next key", || typed().last() == Some(&json!("e")));
            assert_eq!(typed().len(), if arrives { 4 } else { 1 });
        }
    }

    #[test]
    fn typing_in_a_long_time_without_a_connection_is_never_sent() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        let id = open(&lives, &rec, &ch, true);
        wait("attach", || w.types().contains(&"term.attach".into()));
        answer(
            &w,
            &ch,
            1,
            json!({"exitCode": null, "cols": 80, "rows": 24}),
        );
        lives.session_ended(key(), ch.token());
        assert!(lives.input_for_test(id, "late".into()));
        // As if that was long ago.
        let long = now_ms() - KEPT_MS - 1;
        {
            let mut st = lk(&lives.inner.st);
            let slot = st.slot.as_mut().unwrap();
            slot.away = Some((long, None));
            lives.go(slot, None);
        }
        let lost = LiveEvent::Typing {
            state: TypingState::Lost {
                why: TypingLost::TooLong,
                part: false,
            },
        };
        wait("told", || lk(&rec.events).contains(&lost));
        assert!(!lives.input_for_test(id, "later".into()), "not kept either");
        let (ch, w) = chan();
        lives.start(&mut lk(&lives.inner.st), ready(&ch, true));
        wait("attach", || w.types().contains(&"term.attach".into()));
        answer(
            &w,
            &ch,
            1,
            json!({"exitCode": null, "cols": 80, "rows": 24}),
        );
        wait("back", || rec.states().last() == Some(&LiveState::Live));
        assert!(lives.input_for_test(id, "now".into()));
        wait("the next key", || w.types().contains(&"term.input".into()));
        let frames = w.frames().into_iter().filter(|f| f["t"] == "term.input");
        assert_eq!(
            frames.map(|f| f["data"].clone()).collect::<Vec<_>>(),
            ["now"]
        );
    }

    #[test]
    fn exit_turns_input_off() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        let (ch, w) = chan();
        let id = open(&lives, &rec, &ch, true);
        answer(&w, &ch, 1, json!({}));
        wait("live", || rec.states().contains(&LiveState::Live));
        lives.exit(key(), ch.token(), Uuid::nil(), 3);
        wait("exit", || {
            lk(&rec.events).contains(&LiveEvent::Exit { code: 3 })
        });
        assert!(!lives.input_for_test(id, "x".into()));
    }

    #[test]
    fn queued_events_of_an_ended_session_never_reach_the_app() {
        let lives = Lives::new(Weak::new());
        let rec = Arc::new(Rec::default());
        // The app stalls on the first event (Waiting).
        let hold = lk(&rec.hold);
        let (a, aw) = chan();
        open(&lives, &rec, &a, true);
        answer(&aw, &a, 1, json!({"cols": 80, "rows": 24}));
        lives.output(key(), a.token(), Uuid::nil(), b"old".to_vec());
        lives.exit(key(), a.token(), Uuid::nil(), 1);
        // The session ends (background), the next one attaches, then the app catches up.
        lives.session_ended(key(), a.token());
        a.fail_all();
        let (b, bw) = chan();
        {
            let mut st = lk(&lives.inner.st);
            lives.start(&mut st, ready(&b, true));
        }
        // The app catches up while B's attach is still pending: nothing of A, also not its
        // Live.
        drop(hold);
        wait("caught up", || rec.states().len() == 2);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(rec.states(), [LiveState::Waiting, LiveState::Waiting]);
        assert_eq!(lk(&rec.events).len(), 2, "{:?}", lk(&rec.events));
        answer(&bw, &b, 1, json!({"cols": 90, "rows": 30}));
        lives.output(key(), b.token(), Uuid::nil(), b"new".to_vec());
        wait("new output", || rec.output() == 3);
        assert_eq!(
            rec.states(),
            [LiveState::Waiting, LiveState::Waiting, LiveState::Live]
        );
        std::thread::sleep(Duration::from_millis(50));
        let ev = lk(&rec.events).clone();
        assert!(!ev.contains(&LiveEvent::Exit { code: 1 }), "{ev:?}");
        assert!(
            !ev.contains(&LiveEvent::Size { cols: 80, rows: 24 }),
            "{ev:?}"
        );
        assert!(
            !ev.contains(&LiveEvent::Output { b64: "b2xk".into() }),
            "{ev:?}"
        );
        assert!(ev.contains(&LiveEvent::Size { cols: 90, rows: 30 }));
        assert_eq!(lives.queued_output(), 0);
    }
}

#[cfg(test)]
#[path = "live_properties.rs"]
mod properties;
