//! The request path of one Host session: the phone's half of the Desktop ↔ Daemon protocol
//! after `hello`. Shared by every feature that talks to a Daemon (the Chat View today; the
//! Terminal View and replies next).
//!
//! - [`Channel::send`] queues a message without an id (no answer expected).
//! - [`Channel::request_then`] queues a message with a fresh id and a deadline; exactly one
//!   of these follows: the Daemon's `res` with that id ([`Channel::complete`], called by the
//!   Host worker's reader), an error ([`RequestError`]), or nothing at all after
//!   [`Ticket::cancel`]. [`Channel::request`] is the same as a future that cancels when it is
//!   dropped.
//! - When the session ends, [`Channel::fail_all`] completes every waiting request; later
//!   calls fail at once.
//!
//! **Bounded.** A request leaves the pending table when it is answered, when its deadline
//! passes, when it is cancelled, when its write fails and when the session ends; at most
//! [`MAX_PENDING`] wait at a time. Frames waiting for the writer are bounded on their own
//! ([`MAX_QUEUED_FRAMES`], [`MAX_QUEUED_BYTES`], messages without an id included), and a
//! cancelled or expired request's frame leaves the queue at once. Beyond a bound a call is
//! refused ([`NotSent::Busy`]), never queued. A late answer is ignored.
//!
//! **Deadlines** do not depend on the timer thread alone: the writer never writes a
//! request whose deadline has passed ([`NotSent::TimedOut`]), and an answer that comes after
//! the deadline times the request out instead of completing it.
//!
//! **Sent or not.** An error says whether the Daemon may have got the message:
//! [`RequestError::NotSent`] (it never left this phone: the Daemon did nothing) or
//! [`RequestError::Unanswered`] (it was written, or was being written: the Daemon may have
//! acted on it). A request whose deadline passes, or that is cancelled, before its frame is
//! written is never written.
//!
//! **Never blocks the caller.** Frames are encoded on the caller's thread and written, whole
//! and in the order they were queued, by the session's writer thread (a write to the Relay
//! may stall). A frame is never interleaved with another one. Waiters run on the reader, the
//! writer or the timer thread, never under this module's lock, and never inside a call to
//! this module made by the caller.
//!
//! **Identity.** Each channel has a [`Channel::token`], unique in the process: whoever keeps
//! state about a request or a subscription keeps the token with it and ignores anything that
//! arrives with another one (a later session of the same Host).

use crate::ring::lk;
use ottiri_protocol::msg::{encode_msg, ClientMsg, Outcome};
use ottiri_protocol::ring::relay::sessions::SessionStream;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// The most requests waiting for an answer on one session.
pub(crate) const MAX_PENDING: usize = 64;

/// The most frames, and bytes, waiting for the writer on one session (requests and
/// messages without an id alike). One frame is always accepted into an empty queue.
pub(crate) const MAX_QUEUED_FRAMES: usize = 256;
pub(crate) const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;

/// Room kept beyond those bounds for [`Channel::send_control`] (cleanup such as an
/// unsubscribe), so cleanup is never refused because the queue is full of other frames.
pub(crate) const CONTROL_RESERVE_FRAMES: usize = 32;
pub(crate) const CONTROL_RESERVE_BYTES: usize = 64 * 1024;

/// The deadline features use unless they need another one.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a request never reached the Daemon (the Daemon did nothing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotSent {
    /// No session (it is not Ready, or it already ended).
    Closed,
    /// [`MAX_PENDING`] requests, or the most queued frames or bytes, are already waiting.
    Busy,
    /// The message cannot be encoded (it exceeds the frame limit), or a Mobile never sends
    /// it ([`mobile_sends`]).
    Encode(String),
    /// Writing it to the session failed (the session is broken).
    WriteFailed,
    /// The deadline (or its send deadline) passed while it was still queued behind other
    /// frames.
    TimedOut,
    /// [`Channel::cancel_queued`] took it out before the writer reached it.
    Cancelled,
    /// Its write gate ([`Gate`]) refused it when the writer reached it: what it was
    /// confirmed against no longer holds (the reason, e.g. `rights`).
    Stale(String),
}

/// A request's check at write start ([`Channel::request_gated_by`]): run by the writer once
/// it reaches the frame, before any byte goes out. It is called with `mark`, which marks
/// the frame as being written (under this module's lock) and says whether it may still go
/// (not cancelled, its deadlines not passed). The gate calls `mark` last, under whatever
/// locks its own check needs, so nothing it checked can change before the mark:
/// `Ok(true)` writes the frame, `Ok(false)` drops it (cancelled or late), `Err(reason)`
/// drops it as [`NotSent::Stale`].
pub(crate) type Gate = Box<dyn FnOnce(&mut dyn FnMut() -> bool) -> Result<bool, String> + Send>;

/// Why a request that was written got no answer (the Daemon may have acted on it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// The session ended first.
    Ended,
    /// The deadline passed first.
    TimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequestError {
    NotSent(NotSent),
    Unanswered(Unanswered),
}

/// The Daemon's answer: its `ok` value or its `err` text.
pub(crate) type Reply = Result<Value, String>;

/// What a request is completed with (see the module docs for where it runs). It must not
/// block.
pub(crate) type Waiter = Box<dyn FnOnce(Result<Reply, RequestError>) + Send>;

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wire {
    /// Queued for the writer.
    Queued,
    /// The writer has started on it (or finished).
    Written,
}

struct Pending {
    waiter: Waiter,
    deadline: Instant,
    /// The writer must have taken it by then, else it is never written
    /// ([`Channel::request_by`]).
    send_by: Option<Instant>,
    wire: Wire,
}

impl Pending {
    /// Its deadline passed, or its send deadline while it still waits for the writer.
    fn due(&self, now: Instant) -> bool {
        now >= self.deadline
            || (self.wire == Wire::Queued && self.send_by.is_some_and(|s| now >= s))
    }
}

/// A frame for the writer: the request it carries, if any.
struct Out {
    id: Option<u64>,
    frame: Vec<u8>,
    /// Checked at write start (only a request has one).
    gate: Option<Gate>,
}

struct St {
    /// Frames are accepted (`false` once the session is over).
    open: bool,
    /// Frames for the writer, oldest first; a cancelled or expired request's frame is taken
    /// out at once.
    queue: VecDeque<Out>,
    /// The bytes in `queue`.
    queued_bytes: usize,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    /// (deadline, id) of every pending request, and (send deadline, id) of those that have
    /// one, for the timer.
    deadlines: BTreeSet<(Instant, u64)>,
}

impl St {
    /// Takes request `id` out of the pending table, the deadlines and (if not written yet)
    /// the queue.
    fn take(&mut self, id: u64) -> Option<Pending> {
        let p = self.pending.remove(&id)?;
        self.deadlines.remove(&(p.deadline, id));
        if let Some(s) = p.send_by {
            self.deadlines.remove(&(s, id));
        }
        if p.wire == Wire::Queued {
            if let Some(at) = self.queue.iter().position(|o| o.id == Some(id)) {
                if let Some(o) = self.queue.remove(at) {
                    self.queued_bytes -= o.frame.len();
                }
            }
        }
        Some(p)
    }

    /// Room for one more cleanup frame of `len` bytes (the bounds plus the reserve).
    fn room_control(&self, len: usize) -> bool {
        self.queue.len() < MAX_QUEUED_FRAMES + CONTROL_RESERVE_FRAMES
            && self.queued_bytes + len <= MAX_QUEUED_BYTES + CONTROL_RESERVE_BYTES
    }

    /// Room for one more frame of `len` bytes.
    fn room(&self, len: usize) -> bool {
        self.queue.len() < MAX_QUEUED_FRAMES
            && (self.queue.is_empty() || self.queued_bytes + len <= MAX_QUEUED_BYTES)
    }

    /// Ends the channel: nothing more is accepted or written; every pending request, in
    /// the order made.
    fn close(&mut self) -> Vec<(u64, Pending)> {
        self.open = false;
        self.queue.clear();
        self.queued_bytes = 0;
        self.deadlines.clear();
        let mut w: Vec<(u64, Pending)> = self.pending.drain().collect();
        w.sort_by_key(|(id, _)| *id);
        w
    }
}

/// The error of a pending request whose deadline passed.
fn expired(p: &Pending) -> RequestError {
    match p.wire {
        Wire::Queued => RequestError::NotSent(NotSent::TimedOut),
        Wire::Written => RequestError::Unanswered(Unanswered::TimedOut),
    }
}

struct Inner {
    heard: AtomicU64,
    token: u64,
    /// The Ring generation the session was opened under.
    gen: u64,
    st: Mutex<St>,
    /// Wakes the timer (a new earlier deadline, the end).
    timer: Condvar,
    /// Wakes the writer (a frame, the end).
    writer: Condvar,
    /// Ends the session (when cleanup cannot be queued even into the reserve).
    kill: Option<Box<dyn Fn() + Send + Sync>>,
    /// Held by tests to stall the writer (as a slow Relay does).
    hold: Option<Arc<Mutex<()>>>,
}

/// How a channel is made (tests change it).
#[derive(Default)]
pub(crate) struct Opts {
    /// No timer thread (deadlines only at the writer and on answers).
    pub(crate) no_timer: bool,
    /// The writer takes this before each frame.
    pub(crate) hold: Option<Arc<Mutex<()>>>,
    /// Ends the session.
    pub(crate) kill: Option<Box<dyn Fn() + Send + Sync>>,
}

/// One Host session's request path. Cheap to clone; all clones are the same channel.
#[derive(Clone)]
pub(crate) struct Channel {
    inner: Arc<Inner>,
}

/// One request made with [`Channel::request_then`]. Dropping it does nothing; `cancel` ends
/// it.
pub(crate) struct Ticket {
    inner: Weak<Inner>,
    id: u64,
}

impl Ticket {
    /// The request's id on the wire.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Forgets the request: its waiter is dropped without being called, a late answer is
    /// ignored, and a frame not yet written is dropped from the queue (never written).
    /// Idempotent.
    pub(crate) fn cancel(&self) {
        if let Some(inner) = self.inner.upgrade() {
            let p = lk(&inner.st).take(self.id);
            drop(p);
        }
    }
}

impl Channel {
    /// A channel over `stream`, with its writer and timer threads. `None` if no thread could
    /// start.
    pub(crate) fn open(
        stream: SessionStream,
        gen: u64,
        hold: Option<Arc<Mutex<()>>>,
    ) -> Option<Channel> {
        let closer = stream.try_clone();
        Channel::with_writer(
            Box::new(stream),
            gen,
            Opts {
                no_timer: false,
                hold,
                kill: Some(Box::new(move || closer.close("overloaded"))),
            },
        )
    }

    /// A channel whose frames go to `w` (a session; tests pass their own).
    pub(crate) fn with_writer(w: Box<dyn Write + Send>, gen: u64, opts: Opts) -> Option<Channel> {
        let inner = Arc::new(Inner {
            token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            gen,
            st: Mutex::new(St {
                open: true,
                queue: VecDeque::new(),
                queued_bytes: 0,
                next_id: 1,
                pending: HashMap::new(),
                deadlines: BTreeSet::new(),
            }),
            timer: Condvar::new(),
            writer: Condvar::new(),
            heard: AtomicU64::new(0),
            kill: opts.kill,
            hold: opts.hold,
        });
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("ottiri-ffi-writer".into())
            .spawn(move || write_loop(weak, w))
            .ok()?;
        if !opts.no_timer {
            let weak = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("ottiri-ffi-timer".into())
                .spawn(move || timer_loop(weak))
                .ok()?;
        }
        Some(Channel { inner })
    }

    /// Unique per session in this process.
    pub(crate) fn token(&self) -> u64 {
        self.inner.token
    }

    /// Something arrived on this session.
    pub(crate) fn hears(&self, now: u64) {
        self.inner.heard.store(now, Ordering::Relaxed);
    }

    /// When something last arrived (ms since the epoch).
    pub(crate) fn heard(&self) -> u64 {
        self.inner.heard.load(Ordering::Relaxed)
    }

    /// The Ring generation the session belongs to.
    pub(crate) fn generation(&self) -> u64 {
        self.inner.gen
    }

    #[allow(dead_code)] // The tests; features that check before they ask.
    pub(crate) fn is_open(&self) -> bool {
        lk(&self.inner.st).open
    }

    /// Requests waiting for an answer.
    #[allow(dead_code)] // The tests; diagnostics.
    pub(crate) fn pending(&self) -> usize {
        lk(&self.inner.st).pending.len()
    }

    /// Frames and bytes waiting for the writer.
    #[allow(dead_code)] // The tests; diagnostics.
    pub(crate) fn queued(&self) -> (usize, usize) {
        let st = lk(&self.inner.st);
        (st.queue.len(), st.queued_bytes)
    }

    /// Queues `msg` without an id: no answer is expected.
    pub(crate) fn send(&self, msg: &ClientMsg) -> Result<(), NotSent> {
        let frame = encode(msg, None)?;
        let mut st = lk(&self.inner.st);
        if !st.open {
            return Err(NotSent::Closed);
        }
        if !st.room(frame.len()) {
            return Err(NotSent::Busy);
        }
        st.queued_bytes += frame.len();
        st.queue.push_back(Out {
            id: None,
            frame,
            gate: None,
        });
        drop(st);
        self.inner.writer.notify_all();
        Ok(())
    }

    /// Queues cleanup `msg` without an id (an unsubscribe): beyond the normal bounds it may
    /// use the reserve. If even that is full the session is ended (which ends everything the
    /// Daemon holds for it) and [`NotSent::Busy`] is returned. Never calls a waiter.
    pub(crate) fn send_control(&self, msg: &ClientMsg) -> Result<(), NotSent> {
        let frame = encode(msg, None)?;
        let mut st = lk(&self.inner.st);
        if !st.open {
            return Err(NotSent::Closed);
        }
        if !st.room_control(frame.len()) {
            // Nothing more goes out on this session; the waiting requests complete when it
            // has ended (its reader calls `fail_all`). No waiter runs here: the caller may
            // hold its own locks.
            st.open = false;
            st.queue.clear();
            st.queued_bytes = 0;
            drop(st);
            self.inner.writer.notify_all();
            self.inner.timer.notify_all();
            if let Some(kill) = &self.inner.kill {
                kill();
            }
            return Err(NotSent::Busy);
        }
        st.queued_bytes += frame.len();
        st.queue.push_back(Out {
            id: None,
            frame,
            gate: None,
        });
        drop(st);
        self.inner.writer.notify_all();
        Ok(())
    }

    /// Queues `msg` with a fresh id; `then` gets the Daemon's answer, or an error once
    /// `timeout` has passed or the session ends (see the module docs). On an `Err` here (the
    /// request was refused at once, nothing was sent) `then` is never called.
    pub(crate) fn request_then(
        &self,
        msg: &ClientMsg,
        timeout: Duration,
        then: impl FnOnce(Result<Reply, RequestError>) + Send + 'static,
    ) -> Result<Ticket, NotSent> {
        self.request_then_by(msg, None, timeout, None, then)
    }

    /// [`Channel::request_then`] with a send deadline: unless the writer has taken the frame
    /// within `send_by`, it is never written and `then` gets [`NotSent::TimedOut`].
    fn request_then_by(
        &self,
        msg: &ClientMsg,
        send_by: Option<Duration>,
        timeout: Duration,
        gate: Option<Gate>,
        then: impl FnOnce(Result<Reply, RequestError>) + Send + 'static,
    ) -> Result<Ticket, NotSent> {
        let mut st = lk(&self.inner.st);
        if !st.open {
            return Err(NotSent::Closed);
        }
        if st.pending.len() >= MAX_PENDING {
            return Err(NotSent::Busy);
        }
        let id = st.next_id;
        let frame = encode(msg, Some(id))?;
        if !st.room(frame.len()) {
            return Err(NotSent::Busy);
        }
        let now = Instant::now();
        let deadline = now + timeout;
        let send_by = send_by.map(|d| now + d).filter(|s| *s < deadline);
        st.next_id += 1;
        st.pending.insert(
            id,
            Pending {
                waiter: Box::new(then),
                deadline,
                send_by,
                wire: Wire::Queued,
            },
        );
        st.queued_bytes += frame.len();
        st.queue.push_back(Out {
            id: Some(id),
            frame,
            gate,
        });
        let first = send_by.unwrap_or(deadline);
        let earliest = st.deadlines.first().is_none_or(|(d, _)| first < *d);
        st.deadlines.insert((deadline, id));
        if let Some(s) = send_by {
            st.deadlines.insert((s, id));
        }
        drop(st);
        self.inner.writer.notify_all();
        if earliest {
            self.inner.timer.notify_all();
        }
        Ok(Ticket {
            inner: Arc::downgrade(&self.inner),
            id,
        })
    }

    /// [`Channel::request_then`] as a future (a Promise in an async export). Dropping the
    /// future cancels the request.
    #[allow(dead_code)] // The Terminal View and replies use it.
    pub(crate) fn request(&self, msg: &ClientMsg, timeout: Duration) -> Request {
        self.request_by(msg, None, timeout)
    }

    /// [`Channel::request`] with a send deadline (`send_by`): a frame the writer has not
    /// taken by then is never written ([`NotSent::TimedOut`]). For a request whose user
    /// confirmation must not reach the Daemon late (a Startup Parameters Relaunch).
    pub(crate) fn request_by(
        &self,
        msg: &ClientMsg,
        send_by: Option<Duration>,
        timeout: Duration,
    ) -> Request {
        self.request_gated_by(msg, send_by, timeout, None)
    }

    /// [`Channel::request_by`] with a write gate: the writer runs `gate` when it reaches the
    /// frame, and writes it only if the gate allows it then (see [`Gate`]).
    pub(crate) fn request_gated_by(
        &self,
        msg: &ClientMsg,
        send_by: Option<Duration>,
        timeout: Duration,
        gate: Option<Gate>,
    ) -> Request {
        let (tx, rx) = futures_channel::oneshot::channel();
        match self.request_then_by(msg, send_by, timeout, gate, move |r| {
            let _ = tx.send(r);
        }) {
            Ok(ticket) => Request {
                rx: Some(rx),
                ticket: Some(ticket),
                early: None,
            },
            Err(e) => Request {
                rx: None,
                ticket: None,
                early: Some(e),
            },
        }
    }

    /// Takes request `id` out if the writer has not taken its frame yet: it is never written
    /// and its waiter gets [`NotSent::Cancelled`]. True when it was taken out; false when it
    /// is written (or being written) already, or no longer pending: the Daemon may act on
    /// it, and its waiter is called as usual.
    pub(crate) fn cancel_queued(&self, id: u64) -> bool {
        let p = {
            let mut st = lk(&self.inner.st);
            match st.pending.get(&id) {
                Some(p) if p.wire == Wire::Queued => st.take(id),
                _ => None,
            }
        };
        match p {
            Some(p) => {
                (p.waiter)(Err(RequestError::NotSent(NotSent::Cancelled)));
                true
            }
            None => false,
        }
    }

    /// The Daemon answered request `id` (a `res`). An unknown id (never asked, answered,
    /// expired, cancelled) is ignored. An answer after the deadline counts as none: the
    /// request times out (also when the timer has not got to it yet).
    pub(crate) fn complete(&self, id: u64, outcome: Outcome) {
        let p = lk(&self.inner.st).take(id);
        if let Some(p) = p {
            if Instant::now() >= p.deadline {
                let e = expired(&p);
                (p.waiter)(Err(e));
            } else {
                (p.waiter)(Ok(outcome.into_result()));
            }
        }
    }

    /// The session is over: nothing more is sent, and every waiting request completes (in
    /// the order they were made): [`Unanswered::Ended`] if it was written,
    /// [`NotSent::Closed`] if it was still queued. Idempotent.
    pub(crate) fn fail_all(&self) {
        let done = lk(&self.inner.st).close();
        self.inner.timer.notify_all();
        self.inner.writer.notify_all();
        for (_, p) in done {
            let e = match p.wire {
                Wire::Queued => RequestError::NotSent(NotSent::Closed),
                Wire::Written => RequestError::Unanswered(Unanswered::Ended),
            };
            (p.waiter)(Err(e));
        }
    }
}

/// A request as a future ([`Channel::request`]); dropping it cancels the request.
pub(crate) struct Request {
    rx: Option<futures_channel::oneshot::Receiver<Result<Reply, RequestError>>>,
    ticket: Option<Ticket>,
    early: Option<NotSent>,
}

impl Request {
    /// The request's id on the wire, while it is pending ([`Channel::cancel_queued`]).
    pub(crate) fn id(&self) -> Option<u64> {
        self.ticket.as_ref().map(Ticket::id)
    }
}

impl std::future::Future for Request {
    type Output = Result<Reply, RequestError>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        if let Some(e) = self.early.take() {
            return std::task::Poll::Ready(Err(RequestError::NotSent(e)));
        }
        let Some(rx) = self.rx.as_mut() else {
            return std::task::Poll::Ready(Err(RequestError::NotSent(NotSent::Closed)));
        };
        match std::pin::Pin::new(rx).poll(cx) {
            std::task::Poll::Ready(r) => {
                self.ticket = None;
                self.rx = None;
                // The waiter is always called or dropped with the channel; a dropped one
                // means the channel is gone.
                std::task::Poll::Ready(
                    r.unwrap_or(Err(RequestError::Unanswered(Unanswered::Ended))),
                )
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(t) = self.ticket.take() {
            t.cancel();
        }
    }
}

/// What the writer takes next: a frame to write, or nothing (the channel is over).
enum Next {
    Frame(Out),
    /// A request with a write gate, still queued: the writer runs the gate, outside this
    /// module's lock (the gate takes its own locks first, then this one in `mark`).
    Gated(Out, Gate),
    /// A request whose deadline passed before its turn: never written.
    Expired(Pending),
    End,
}

fn next_frame(inner: &Weak<Inner>) -> Next {
    loop {
        let Some(i) = inner.upgrade() else {
            return Next::End;
        };
        let mut st = lk(&i.st);
        loop {
            if !st.open {
                return Next::End;
            }
            if let Some(o) = st.queue.pop_front() {
                st.queued_bytes -= o.frame.len();
                let Some(id) = o.id else {
                    return Next::Frame(o);
                };
                // A frame whose request is gone (cancelled, expired) was already taken out.
                let Some(p) = st.pending.get_mut(&id) else {
                    continue;
                };
                if p.due(Instant::now()) {
                    let p = st.take(id).expect("pending");
                    return Next::Expired(p);
                }
                let mut o = o;
                if let Some(g) = o.gate.take() {
                    return Next::Gated(o, g);
                }
                p.wire = Wire::Written;
                return Next::Frame(o);
            }
            // Nobody else holds the channel: it is gone.
            if Arc::strong_count(&i) == 1 {
                return Next::End;
            }
            st = i
                .writer
                .wait_timeout(st, Duration::from_secs(1))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if Arc::strong_count(&i) == 1 && st.queue.is_empty() {
                break;
            }
        }
    }
}

/// Writes queued frames in order; a failed write fails the channel.
fn write_loop(inner: Weak<Inner>, mut w: Box<dyn Write + Send>) {
    loop {
        match next_frame(&inner) {
            Next::End => return,
            Next::Expired(p) => {
                let e = expired(&p);
                (p.waiter)(Err(e));
            }
            Next::Gated(o, gate) => {
                let Some(i) = inner.upgrade() else { return };
                let id = o.id.expect("a gated frame is a request");
                let mut mark = || {
                    let mut st = lk(&i.st);
                    match st.pending.get_mut(&id) {
                        Some(p) if p.wire == Wire::Queued && !p.due(Instant::now()) => {
                            p.wire = Wire::Written;
                            true
                        }
                        _ => false,
                    }
                };
                match gate(&mut mark) {
                    Ok(true) => {}
                    verdict => {
                        // Never written: refused by its gate, or cancelled or late meanwhile.
                        let p = {
                            let mut st = lk(&i.st);
                            match st.pending.get(&id) {
                                Some(p) if p.wire == Wire::Queued => st.take(id),
                                _ => None,
                            }
                        };
                        if let Some(p) = p {
                            let e = match verdict {
                                Err(reason) => RequestError::NotSent(NotSent::Stale(reason)),
                                _ => expired(&p),
                            };
                            (p.waiter)(Err(e));
                        }
                        continue;
                    }
                }
                drop(i);
                let hold = inner.upgrade().and_then(|i| i.hold.clone());
                let _held = hold.as_ref().map(|h| lk(h));
                if w.write_all(&o.frame).and_then(|_| w.flush()).is_err() {
                    let Some(i) = inner.upgrade() else { return };
                    write_failed(&i, o.id);
                    return;
                }
            }
            Next::Frame(o) => {
                let hold = inner.upgrade().and_then(|i| i.hold.clone());
                let _held = hold.as_ref().map(|h| lk(h));
                if w.write_all(&o.frame).and_then(|_| w.flush()).is_err() {
                    let Some(i) = inner.upgrade() else { return };
                    write_failed(&i, o.id);
                    return;
                }
            }
        }
    }
}

/// The write of request `id` (or of a message without one) failed: the session is broken.
fn write_failed(i: &Inner, id: Option<u64>) {
    let done = lk(&i.st).close();
    i.timer.notify_all();
    for (k, p) in done {
        // The failed frame never arrived whole, and nothing after it was written.
        let e = if Some(k) == id || p.wire == Wire::Queued {
            RequestError::NotSent(NotSent::WriteFailed)
        } else {
            RequestError::Unanswered(Unanswered::Ended)
        };
        (p.waiter)(Err(e));
    }
}

/// Expires requests at their deadlines. Ends with the channel.
fn timer_loop(inner: Weak<Inner>) {
    loop {
        let Some(i) = inner.upgrade() else { return };
        let mut st = lk(&i.st);
        if !st.open {
            return;
        }
        let now = Instant::now();
        let mut due = vec![];
        while let Some(&(d, id)) = st.deadlines.first() {
            if d > now {
                break;
            }
            match st.pending.get(&id) {
                // Its deadline, or its send deadline while it still waits for the writer.
                Some(p) if p.due(now) => due.extend(st.take(id)),
                // A send deadline of a request already written: only the entry goes.
                Some(_) => {
                    st.deadlines.remove(&(d, id));
                }
                None => {
                    st.deadlines.pop_first();
                }
            }
        }
        if !due.is_empty() {
            drop(st);
            for p in due {
                let e = expired(&p);
                (p.waiter)(Err(e));
            }
            continue;
        }
        // Wake at the next deadline, and at least once a second to notice the end.
        let wait = st
            .deadlines
            .first()
            .map(|(d, _)| d.saturating_duration_since(now))
            .unwrap_or(Duration::from_secs(1))
            .min(Duration::from_secs(1));
        let (g, _) = i
            .timer
            .wait_timeout(st, wait)
            .unwrap_or_else(|e| e.into_inner());
        drop(g);
    }
}

/// Whether a Mobile ever sends `m`. Every frame this module writes passes it: a refused
/// message is never queued ([`NotSent::Encode`]). No `_` arm, as in the Daemon's role check:
/// a new message must be classified when ottiri-protocol changes.
pub(crate) fn mobile_sends(m: &ClientMsg) -> bool {
    match m {
        ClientMsg::Hello(_)
        | ClientMsg::Call { .. }
        | ClientMsg::TermOpen { .. }
        | ClientMsg::TermAttach { .. }
        | ClientMsg::TermDetach { .. }
        | ClientMsg::TermInput { .. }
        | ClientMsg::TermTyped { .. }
        | ClientMsg::TermInputHandled { .. }
        | ClientMsg::TermResize { .. }
        | ClientMsg::TermClose { .. }
        | ClientMsg::TermEndPersistent { .. }
        | ClientMsg::TermRelaunch { .. }
        | ClientMsg::TermAnswer { .. }
        | ClientMsg::TermStop { .. }
        | ClientMsg::NoticeSeen { .. }
        | ClientMsg::TermCommands { .. }
        | ClientMsg::TermSubmit { .. }
        // Where this phone's replies are, and taking one back.
        | ClientMsg::TermSubmitStatus { .. }
        | ClientMsg::TermSubmitCancel { .. }
        | ClientMsg::PushRegister { .. }
        | ClientMsg::PushUnregister
        | ClientMsg::SessionSubscribe { .. }
        | ClientMsg::SessionPage { .. }
        | ClientMsg::SessionUnsubscribe { .. } => true,
        // A rename or its clear (rename.rs), the persistent mark (control.rs), or the choice of
        // a Project (projects.rs) or a role (roles.rs), in the shapes the Daemon allows a phone.
        ClientMsg::TermUpdate {
            session_id, meta, ..
        } => {
            use ottiri_protocol::terminal_meta as shapes;
            let (session, meta) = (session_id.as_deref(), meta.as_ref());
            shapes::is_mobile_custom_title_update(session, meta)
                || shapes::is_mobile_persistent_update(session, meta)
                || ottiri_protocol::projects::is_mobile_update(session, meta)
                || ottiri_protocol::roles::is_mobile_update(session, meta)
        }
        // A Desktop's attendance report and the Host's own link helper; the
        // Daemon refuses both from a Mobile.
        ClientMsg::TermAttended { .. } | ClientMsg::TermOpenUrl { .. } => false,
        // Agent hooks on the Host and Ring membership.
        ClientMsg::TermEvent { .. }
        | ClientMsg::RingIdentity => false,
        // The agent surface (`ottirid mcp` on the Host's local socket only).
        ClientMsg::AgentOp { .. } => false,
        // A change of a Terminal's rights (Agent access, rights.rs): the six
        // changes, on the Terminals the Daemon shows this phone (it checks).
        ClientMsg::TermRights { .. } => true,
        // The Host broker's origin check and Ring administration by an agent: the
        // local Desktop's, never a Mobile's.
        ClientMsg::DesktopOrigin { .. }
        | ClientMsg::DesktopRingAdminResult { .. }
        | ClientMsg::DesktopRingAdminCheck { .. } => false,
        // One Terminal's rights read on demand: this app reads them from the
        // `terminals` lists, which carry the same projection, and does not send it.
        ClientMsg::TermRightsRead { .. } => false,
        // Control across Hosts and the Peer protocol (ADR-0012): a Desktop spreads
        // Control and Daemons talk to Daemons; never a Mobile.
        ClientMsg::TermControlRemoved { .. }
        | ClientMsg::TermControlSent { .. }
        | ClientMsg::RingControl { .. }
        | ClientMsg::PeerOp { .. }
        | ClientMsg::PeerForget { .. }
        | ClientMsg::PeerLinks { .. } => false,
    }
}

/// `msg` as a frame, if a Mobile sends it.
fn encode(msg: &ClientMsg, id: Option<u64>) -> Result<Vec<u8>, NotSent> {
    if !mobile_sends(msg) {
        let t = serde_json::to_value(msg)
            .ok()
            .and_then(|v| v.get("t").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        return Err(NotSent::Encode(format!("not sent by a phone: {t}")));
    }
    encode_msg(msg, id).map_err(|e| NotSent::Encode(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
    use serde_json::json;

    type Got = Arc<Mutex<Vec<(u64, Result<Reply, RequestError>)>>>;

    /// A session for tests: frames go to a channel; it can be held (a stalled write) or
    /// made to fail.
    #[derive(Clone, Default)]
    struct Wire2 {
        frames: Arc<Mutex<Vec<Value>>>,
        hold: Arc<Mutex<()>>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Write for Wire2 {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let _g = lk(&self.hold);
            if self.fail.load(Ordering::Acquire) {
                return Err(std::io::Error::other("broken"));
            }
            match read_frame(&mut &b[..], MAX_FRAME_LEN).unwrap().unwrap() {
                Frame::Json(j) => lk(&self.frames).push(serde_json::from_slice(&j).unwrap()),
                _ => panic!("not json"),
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn chan() -> (Channel, Wire2) {
        let w = Wire2::default();
        (
            Channel::with_writer(Box::new(w.clone()), 0, Opts::default()).unwrap(),
            w,
        )
    }

    /// A channel without the timer thread: deadlines only at the writer and on answers.
    fn chan_no_timer() -> (Channel, Wire2) {
        let w = Wire2::default();
        (
            Channel::with_writer(
                Box::new(w.clone()),
                0,
                Opts {
                    no_timer: true,
                    ..Opts::default()
                },
            )
            .unwrap(),
            w,
        )
    }

    fn unsub() -> ClientMsg {
        ClientMsg::SessionUnsubscribe {
            terminal: uuid::Uuid::nil(),
        }
    }

    fn wait(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    const LONG: Duration = Duration::from_secs(60);

    fn record(got: &Got, n: u64) -> impl FnOnce(Result<Reply, RequestError>) + Send + 'static {
        let g = got.clone();
        move |r| g.lock().unwrap().push((n, r))
    }

    #[test]
    fn requests_get_ids_in_order_and_complete_by_id() {
        let (ch, w) = chan();
        let got: Got = Arc::default();
        for n in 0..3u64 {
            let t = ch.request_then(&unsub(), LONG, record(&got, n)).unwrap();
            assert_eq!(t.id(), n + 1);
        }
        ch.send(&unsub()).unwrap();
        wait("4 frames", || lk(&w.frames).len() == 4);
        let frames = lk(&w.frames).clone();
        assert_eq!(frames[0]["id"], json!(1));
        assert_eq!(frames[2]["id"], json!(3));
        assert!(frames[3].get("id").is_none(), "send has no id");
        ch.complete(2, Outcome::Ok { ok: json!(7) });
        ch.complete(2, Outcome::Ok { ok: json!(8) }); // twice: ignored
        ch.complete(99, Outcome::Err { err: "x".into() }); // unknown: ignored
        assert_eq!(*got.lock().unwrap(), vec![(1, Ok(Ok(json!(7))))]);
        assert_eq!(ch.pending(), 2);
    }

    #[test]
    fn fail_all_ends_waiters_in_order_and_closes() {
        let (ch, w) = chan();
        let got: Got = Arc::default();
        for n in 0..2u64 {
            ch.request_then(&unsub(), LONG, record(&got, n)).unwrap();
        }
        wait("written", || lk(&w.frames).len() == 2);
        // A third one stuck behind a stalled write.
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap();
        ch.request_then(&unsub(), LONG, record(&got, 2)).unwrap();
        ch.fail_all();
        ch.fail_all();
        drop(hold);
        assert_eq!(
            *got.lock().unwrap(),
            vec![
                (0, Err(RequestError::Unanswered(Unanswered::Ended))),
                (1, Err(RequestError::Unanswered(Unanswered::Ended))),
                (2, Err(RequestError::NotSent(NotSent::Closed))),
            ]
        );
        assert!(!ch.is_open());
        assert_eq!(ch.send(&unsub()), Err(NotSent::Closed));
        let called = Arc::new(Mutex::new(false));
        let c2 = called.clone();
        assert!(matches!(
            ch.request_then(&unsub(), LONG, move |_| *c2.lock().unwrap() = true),
            Err(NotSent::Closed)
        ));
        assert!(!*called.lock().unwrap(), "never called after an Err");
        std::thread::sleep(Duration::from_millis(50));
        let frames = lk(&w.frames).clone();
        assert!(
            frames.iter().all(|f| f.get("id") != Some(&json!(3))),
            "the queued request is never written"
        );
    }

    #[test]
    fn unanswered_requests_expire_and_leave_nothing_pending() {
        let (ch, w) = chan();
        let got: Got = Arc::default();
        for n in 0..20u64 {
            ch.request_then(&unsub(), Duration::from_millis(30), record(&got, n))
                .unwrap();
        }
        wait("all expired", || got.lock().unwrap().len() == 20);
        assert_eq!(ch.pending(), 0);
        assert!(got
            .lock()
            .unwrap()
            .iter()
            .all(|(_, r)| *r == Err(RequestError::Unanswered(Unanswered::TimedOut))));
        // A late answer is ignored.
        ch.complete(3, Outcome::Ok { ok: json!(1) });
        assert_eq!(got.lock().unwrap().len(), 20);
        assert_eq!(lk(&w.frames).len(), 20);
        assert!(ch.is_open(), "the session goes on");
    }

    #[test]
    fn a_request_expiring_while_queued_is_never_written() {
        let (ch, w) = chan();
        let got: Got = Arc::default();
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap(); // the writer stalls on this one
        ch.request_then(&unsub(), Duration::from_millis(20), record(&got, 0))
            .unwrap();
        wait("expired", || got.lock().unwrap().len() == 1);
        assert_eq!(
            got.lock().unwrap()[0].1,
            Err(RequestError::NotSent(NotSent::TimedOut))
        );
        drop(hold);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(lk(&w.frames).len(), 1, "only the send");
    }

    #[test]
    fn a_send_deadline_keeps_a_late_frame_off_the_wire() {
        for timer in [true, false] {
            let (ch, w) = if timer { chan() } else { chan_no_timer() };
            let hold = lk(&w.hold);
            ch.send(&unsub()).unwrap(); // the writer stalls on this one
            let mut f = ch.request_by(&unsub(), Some(Duration::from_millis(30)), LONG);
            if timer {
                // The timer ends it at its send deadline, long before its answer deadline.
                wait("send deadline", || ch.pending() == 0);
                assert_eq!(
                    poll_now(&mut f),
                    Some(Err(RequestError::NotSent(NotSent::TimedOut)))
                );
            } else {
                std::thread::sleep(Duration::from_millis(60));
            }
            drop(hold);
            if !timer {
                // Without the timer the writer refuses it when it gets to it.
                wait("writer refuses it", || ch.pending() == 0);
                assert_eq!(
                    poll_now(&mut f),
                    Some(Err(RequestError::NotSent(NotSent::TimedOut)))
                );
            }
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(lk(&w.frames).len(), 1, "only the send");
        }
    }

    /// The write gate runs when the writer reaches the frame (not at queueing): its verdict
    /// then decides, and a refused frame is never written.
    #[test]
    fn the_write_gate_decides_at_write_start() {
        let (ch, w) = chan();
        let ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let gate = |ok: &Arc<std::sync::atomic::AtomicBool>| -> Option<Gate> {
            let ok = ok.clone();
            Some(Box::new(move |mark: &mut dyn FnMut() -> bool| {
                if ok.load(Ordering::Acquire) {
                    Ok(mark())
                } else {
                    Err("rights".into())
                }
            }))
        };
        let hold = lk(&w.hold);
        // The writer stalls on this send. The request is fine when queued, stale by the
        // time the writer gets to it.
        ch.send(&unsub()).unwrap();
        let mut f = ch.request_gated_by(&unsub(), None, LONG, gate(&ok));
        let id = f.id().unwrap();
        ok.store(false, Ordering::Release);
        drop(hold);
        wait("refused", || ch.pending() == 0);
        assert_eq!(
            poll_now(&mut f),
            Some(Err(RequestError::NotSent(NotSent::Stale("rights".into()))))
        );
        assert!(!ch.cancel_queued(id));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(lk(&w.frames).len(), 1, "only the send");
        // A gate that holds lets it out, marked written (no longer withdrawable).
        ok.store(true, Ordering::Release);
        let mut f = ch.request_gated_by(&unsub(), None, LONG, gate(&ok));
        wait("written", || lk(&w.frames).len() == 2);
        assert!(!ch.cancel_queued(f.id().unwrap()));
        ch.complete(f.id().unwrap(), Outcome::Ok { ok: json!(1) });
        assert_eq!(poll_now(&mut f), Some(Ok(Ok(json!(1)))));
        // Withdrawn inside the gate (cancelled before the mark): never written.
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap();
        let ch2 = ch.clone();
        let cell: Arc<Mutex<Option<u64>>> = Arc::default();
        let c2 = cell.clone();
        let mut f = ch.request_gated_by(
            &unsub(),
            None,
            LONG,
            Some(Box::new(move |mark: &mut dyn FnMut() -> bool| {
                let id = lk(&c2).expect("id");
                assert!(ch2.cancel_queued(id), "still queued inside the gate");
                Ok(mark())
            })),
        );
        *lk(&cell) = f.id();
        drop(hold);
        wait("cancelled", || ch.pending() == 0);
        assert_eq!(
            poll_now(&mut f),
            Some(Err(RequestError::NotSent(NotSent::Cancelled)))
        );
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(lk(&w.frames).len(), 3, "the two sends and the one written");
    }

    #[test]
    fn a_send_deadline_does_not_cut_the_answer_short() {
        let (ch, w) = chan();
        let mut f = ch.request_by(&unsub(), Some(Duration::from_millis(20)), LONG);
        wait("written", || lk(&w.frames).len() == 1);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ch.pending(), 1, "written in time: it waits for its answer");
        ch.complete(f.id().unwrap(), Outcome::Ok { ok: json!(7) });
        assert_eq!(poll_now(&mut f), Some(Ok(Ok(json!(7)))));
    }

    #[test]
    fn cancel_queued_only_before_the_writer_takes_it() {
        let (ch, w) = chan();
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap(); // the writer stalls on this one
        let mut f = ch.request(&unsub(), LONG);
        let id = f.id().unwrap();
        assert!(ch.cancel_queued(id));
        assert!(!ch.cancel_queued(id), "once");
        assert_eq!(
            poll_now(&mut f),
            Some(Err(RequestError::NotSent(NotSent::Cancelled)))
        );
        drop(hold);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(lk(&w.frames).len(), 1, "never written");
        // Once written, it is the Daemon's: cancel_queued leaves it, the answer still comes.
        let mut f = ch.request(&unsub(), LONG);
        wait("written", || lk(&w.frames).len() == 2);
        assert!(!ch.cancel_queued(f.id().unwrap()));
        ch.complete(f.id().unwrap(), Outcome::Ok { ok: json!(1) });
        assert_eq!(poll_now(&mut f), Some(Ok(Ok(json!(1)))));
    }

    #[test]
    fn a_queued_request_never_reaches_the_next_session() {
        let (ch, w) = chan();
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap();
        let mut f = ch.request(&unsub(), LONG);
        ch.fail_all();
        assert_eq!(
            poll_now(&mut f),
            Some(Err(RequestError::NotSent(NotSent::Closed)))
        );
        drop(hold);
        // A new session is a new channel: it starts empty.
        let (next, w2) = chan();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(next.pending(), 0);
        assert!(lk(&w2.frames).is_empty());
    }

    #[test]
    fn cancel_and_dropped_futures_leave_nothing_pending() {
        let (ch, w) = chan();
        let got: Got = Arc::default();
        let t = ch.request_then(&unsub(), LONG, record(&got, 0)).unwrap();
        t.cancel();
        t.cancel();
        assert_eq!(ch.pending(), 0);
        ch.complete(t.id(), Outcome::Ok { ok: json!(1) });
        assert!(
            got.lock().unwrap().is_empty(),
            "a cancelled waiter is never called"
        );
        for _ in 0..10 {
            drop(ch.request(&unsub(), LONG));
        }
        assert_eq!(ch.pending(), 0);
        std::thread::sleep(Duration::from_millis(50));
        // Cancelled before the writer got to them, they were skipped.
        assert!(lk(&w.frames).len() <= 11);
        assert_eq!(ch.pending(), 0);
    }

    #[test]
    fn at_most_max_pending() {
        let (ch, _w) = chan();
        let mut tickets = vec![];
        for _ in 0..MAX_PENDING {
            tickets.push(ch.request_then(&unsub(), LONG, |_| {}).unwrap());
        }
        assert!(matches!(
            ch.request_then(&unsub(), LONG, |_| {}),
            Err(NotSent::Busy)
        ));
        tickets.pop().unwrap().cancel();
        assert!(ch.request_then(&unsub(), LONG, |_| {}).is_ok());
    }

    #[test]
    fn a_failed_write_fails_the_request_as_not_sent() {
        let (ch, w) = chan();
        let got: Got = Arc::default();
        ch.request_then(&unsub(), LONG, record(&got, 0)).unwrap();
        wait("written", || lk(&w.frames).len() == 1);
        w.fail.store(true, Ordering::Release);
        ch.request_then(&unsub(), LONG, record(&got, 1)).unwrap();
        wait("both done", || got.lock().unwrap().len() == 2);
        let g = got.lock().unwrap().clone();
        assert!(g.contains(&(0, Err(RequestError::Unanswered(Unanswered::Ended)))));
        assert!(g.contains(&(1, Err(RequestError::NotSent(NotSent::WriteFailed)))));
        assert!(!ch.is_open());
    }

    #[test]
    fn request_future_resolves() {
        let (ch, _w) = chan();
        let mut f = ch.request(&unsub(), LONG);
        ch.complete(1, Outcome::Err { err: "no".into() });
        let r = poll_now(&mut f);
        assert_eq!(r, Some(Ok(Err("no".into()))));
        ch.fail_all();
        let mut f = ch.request(&unsub(), LONG);
        assert_eq!(
            poll_now(&mut f),
            Some(Err(RequestError::NotSent(NotSent::Closed)))
        );
    }

    fn poll_now(f: &mut Request) -> Option<Result<Reply, RequestError>> {
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match std::future::Future::poll(std::pin::Pin::new(f), &mut cx) {
            std::task::Poll::Ready(r) => Some(r),
            std::task::Poll::Pending => None,
        }
    }

    #[test]
    fn without_the_timer_the_writer_never_writes_an_expired_request() {
        let (ch, w) = chan_no_timer();
        let got: Got = Arc::default();
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap(); // the writer stalls on this one
        ch.request_then(&unsub(), Duration::from_millis(20), record(&got, 0))
            .unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert!(got.lock().unwrap().is_empty(), "no timer to expire it");
        drop(hold);
        wait("expired at the writer", || got.lock().unwrap().len() == 1);
        assert_eq!(
            got.lock().unwrap()[0],
            (0, Err(RequestError::NotSent(NotSent::TimedOut)))
        );
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(lk(&w.frames).len(), 1, "only the send was written");
        assert_eq!(ch.pending(), 0);
        assert_eq!(ch.queued(), (0, 0));
    }

    #[test]
    fn without_the_timer_a_late_answer_times_the_request_out() {
        let (ch, w) = chan_no_timer();
        let got: Got = Arc::default();
        let t = ch
            .request_then(&unsub(), Duration::from_millis(20), record(&got, 0))
            .unwrap();
        wait("written", || lk(&w.frames).len() == 1);
        std::thread::sleep(Duration::from_millis(40));
        ch.complete(t.id(), Outcome::Ok { ok: json!(1) });
        assert_eq!(
            *got.lock().unwrap(),
            vec![(0, Err(RequestError::Unanswered(Unanswered::TimedOut)))]
        );
        assert_eq!(ch.pending(), 0);
        // In time, it completes.
        let t = ch.request_then(&unsub(), LONG, record(&got, 1)).unwrap();
        ch.complete(t.id(), Outcome::Ok { ok: json!(2) });
        assert_eq!(got.lock().unwrap()[1], (1, Ok(Ok(json!(2)))));
    }

    #[test]
    fn queued_frames_stay_bounded_and_dropped_requests_leave_the_queue() {
        let (ch, w) = chan();
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap(); // the writer stalls on this one
        wait("the writer took it", || ch.queued().0 == 0);
        for _ in 0..10_000 {
            drop(ch.request(&unsub(), LONG));
            let t = ch.request_then(&unsub(), LONG, |_| {}).unwrap();
            t.cancel();
        }
        assert_eq!(ch.pending(), 0);
        assert_eq!(ch.queued(), (0, 0), "cancelled frames leave the queue");
        // Messages without an id are bounded too.
        let mut sent = 0;
        while ch.send(&unsub()).is_ok() {
            sent += 1;
            assert!(sent <= MAX_QUEUED_FRAMES);
        }
        assert_eq!(sent, MAX_QUEUED_FRAMES);
        assert!(matches!(
            ch.request_then(&unsub(), LONG, |_| {}),
            Err(NotSent::Busy)
        ));
        drop(hold);
        wait("drained", || ch.queued() == (0, 0));
        // Bytes: big frames fill the byte bound before the frame bound.
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap();
        wait("the writer took it", || ch.queued().0 == 0);
        let big = ClientMsg::TermInput {
            handled_completion_id: None,
            terminal: uuid::Uuid::nil(),
            data: "x".repeat(1024 * 1024),
            typed: None,
        };
        let mut n = 0;
        while ch.send(&big).is_ok() {
            n += 1;
        }
        assert!(n < 5, "{n} MiB queued");
        assert!(ch.queued().1 <= MAX_QUEUED_BYTES);
        drop(hold);
    }

    #[test]
    fn cleanup_uses_the_reserve_and_a_full_reserve_ends_the_session() {
        let w = Wire2::default();
        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let k2 = killed.clone();
        let ch = Channel::with_writer(
            Box::new(w.clone()),
            0,
            Opts {
                kill: Some(Box::new(move || k2.store(true, Ordering::Release))),
                ..Opts::default()
            },
        )
        .unwrap();
        let hold = lk(&w.hold);
        ch.send(&unsub()).unwrap();
        wait("the writer took it", || ch.queued().0 == 0);
        while ch.send(&unsub()).is_ok() {}
        assert_eq!(ch.queued().0, MAX_QUEUED_FRAMES);
        // Cleanup still goes in.
        for _ in 0..CONTROL_RESERVE_FRAMES {
            ch.send_control(&unsub()).unwrap();
        }
        assert!(!killed.load(Ordering::Acquire));
        // Past the reserve: the session ends rather than drop it.
        assert_eq!(ch.send_control(&unsub()), Err(NotSent::Busy));
        assert!(killed.load(Ordering::Acquire));
        assert!(!ch.is_open());
        drop(hold);
    }

    #[test]
    fn mobile_never_sends_desktop_only() {
        assert!(!mobile_sends(&ClientMsg::RingIdentity));
        assert!(!mobile_sends(&ClientMsg::DesktopOrigin { pid: 1 }));
        assert!(!mobile_sends(&ClientMsg::AgentOp {
            caller: None,
            op: ottiri_protocol::agent_control::AgentOp::Held {
                after: None,
                timeout_s: None,
            },
        }));
        assert!(mobile_sends(&unsub()));
    }

    #[test]
    fn mobile_sends_term_submit() {
        assert!(mobile_sends(&ClientMsg::TermSubmit {
            handled_completion_id: None,
            terminal: uuid::Uuid::nil(),
            reply: uuid::Uuid::nil(),
            text: "fix it".into(),
            files: vec![],
        }));
    }

    #[test]
    fn refused_message_writes_nothing() {
        for msg in [ClientMsg::RingIdentity, ClientMsg::DesktopOrigin { pid: 1 }] {
            let (ch, w) = chan();
            let got: Got = Arc::default();
            let refused = |e: NotSent| matches!(e, NotSent::Encode(m) if m.starts_with("not sent by a phone"));
            assert!(refused(ch.send(&msg).unwrap_err()));
            assert!(refused(ch.send_control(&msg).unwrap_err()));
            assert!(refused(
                ch.request_then(&msg, LONG, record(&got, 0)).err().unwrap()
            ));
            let mut f = ch.request(&msg, LONG);
            assert!(matches!(
                poll_now(&mut f),
                Some(Err(RequestError::NotSent(NotSent::Encode(_))))
            ));
            assert_eq!((ch.pending(), ch.queued()), (0, (0, 0)));
            // The next message is the first frame written, with the first id.
            ch.request_then(&unsub(), LONG, record(&got, 1)).unwrap();
            wait("written", || lk(&w.frames).len() == 1);
            assert_eq!(lk(&w.frames)[0]["id"], json!(1));
            assert!(got.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn tokens_are_unique() {
        let (a, _) = chan();
        let (b, _) = chan();
        assert_ne!(a.token(), b.token());
        assert_eq!(a.clone().token(), a.token());
    }
}

#[cfg(test)]
#[path = "channel_properties.rs"]
mod properties;
