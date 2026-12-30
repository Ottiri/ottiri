//! The Ring client's IO thread: the one owner of the socket. Non-blocking, driven by `poll`
//! on the socket and a loopback wake-up socket, so a stalled peer
//! never blocks it. rustls and tungstenite keep their state across `WouldBlock`; tungstenite
//! buffers what the socket refuses, up to a cap, and the outbound queue in front of it is
//! byte-bounded, so a peer that stops reading surfaces as `Backpressure`, not as memory
//! growth. Keepalive and goodbye deadlines run on the monotonic clock, independent of
//! reads.
//!
//! A private seam: the client sees only [`Outbox`] and [`Handler`], so this loop can move to
//! another readiness API or an async runtime without changing the client's API.

use super::super::RingError;
use super::transport::{is_would_block, Conn};
use super::wire::{ByeReason, ClientFrame, CloseReason, PING, PONG};
use std::io;
use std::net::{TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

/// What the IO thread delivers. Called on the IO thread, in wire order.
pub(crate) trait Handler: Send {
    /// First, before any frame.
    fn start(&mut self) {}
    fn text(&mut self, text: &str);
    /// Exactly once, last.
    fn closed(&mut self, why: CloseReason);
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct IoConfig {
    pub ping_interval: Duration,
    pub dead_after: Duration,
    pub bye_timeout: Duration,
    pub queue_bytes: usize,
}

enum Out {
    Text(String),
    /// Where the goodbye stands in the queue; the request itself is in `Outbox::bye`.
    Bye,
}

/// A goodbye, timestamped when it was requested: its deadline does not wait for the queue.
struct ByeRequest {
    deadline: Instant,
    done: mpsc::SyncSender<Result<(), RingError>>,
    /// Taken when written.
    frame: Option<String>,
}

/// What went over the connection lately, in both directions, reckoned as if the line carried
/// only [`Traffic::SLOW`] a second. While more than [`Traffic::MUCH`] of it is left, an answer
/// can wait behind it for longer than anyone wants to wait: silence is no sign of a dead line.
struct Traffic {
    left: usize,
    at: Instant,
    /// Everything so far.
    total: u64,
}

impl Traffic {
    /// Bytes a second.
    const SLOW: usize = 32 * 1024;
    const MUCH: usize = 64 * 1024;

    fn new(at: Instant) -> Traffic {
        Traffic {
            left: 0,
            at,
            total: 0,
        }
    }

    fn add(&mut self, bytes: usize, now: Instant) {
        self.left = self.left(now).saturating_add(bytes);
        self.at = now;
        self.total += bytes as u64;
    }

    /// The first `before` bytes are known to have arrived.
    fn arrived(&mut self, before: u64, now: Instant) {
        self.left = self.left(now).min((self.total - before) as usize);
        self.at = now;
    }

    /// How long a slow line needs for what is left.
    fn takes(&self, now: Instant) -> Duration {
        Duration::from_millis((self.left(now) * 1000 / Self::SLOW) as u64)
    }

    fn left(&self, now: Instant) -> usize {
        let gone = now.saturating_duration_since(self.at).as_millis() as usize;
        self.left
            .saturating_sub(gone.saturating_mul(Self::SLOW) / 1000)
    }

    fn busy(&self, now: Instant) -> bool {
        self.left(now) > Self::MUCH
    }
}

/// Whether someone wants to know soon that the Relay stopped answering. Nobody does on a phone.
#[derive(Default)]
struct Watch {
    until: Option<Instant>,
    now: bool,
    /// The oldest ping without an answer. Whatever arrives answers it.
    asked: Option<Instant>,
    /// When its answer is due: it waits behind what was sent before it.
    due: Option<Instant>,
    last: Option<Instant>,
    looked: Option<Instant>,
    /// What is on the line both ways, and of that what we sent. Unlike [`Outbox::is_busy`] this
    /// knows from each pong what has arrived.
    line: Option<Traffic>,
    out: Option<Traffic>,
    /// For each ping without its pong, how much there was before it: both ways, and sent.
    pings: std::collections::VecDeque<[u64; 2]>,
}

/// How long one [`Outbox::watch`] lasts.
const WATCH: Duration = Duration::from_secs(3);
/// While it lasts, a silence this long is asked about.
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// The loop did not come round for this long: this computer slept, or stood still.
const STOOD_STILL: Duration = Duration::from_millis(2500);

impl Watch {
    fn moved(&mut self, bytes: usize, ours: bool, now: Instant) {
        let new = || Traffic::new(now);
        self.line.get_or_insert_with(new).add(bytes, now);
        self.out
            .get_or_insert_with(new)
            .add(if ours { bytes } else { 0 }, now);
    }

    fn pinged(&mut self) {
        let total = |it: &Option<Traffic>| it.as_ref().map_or(0, |it| it.total);
        self.pings.push_back([total(&self.line), total(&self.out)]);
    }

    /// The oldest ping is answered, so what was on the line before it has arrived.
    fn ponged(&mut self, now: Instant) {
        let Some([line, out]) = self.pings.pop_front() else {
            return;
        };
        for (it, before) in [(&mut self.line, line), (&mut self.out, out)] {
            if let Some(it) = it {
                it.arrived(before, now);
            }
        }
    }

    /// Whether to ping now. `heard`: when the last byte came.
    fn look(&mut self, now: Instant, heard: Instant) -> bool {
        if self.looked.is_some_and(|at| now - at > STOOD_STILL) {
            self.due = self.due.map(|due| due.max(now));
        }
        self.looked = Some(now);
        if self.asked.is_some_and(|asked| heard > asked) {
            (self.asked, self.due) = (None, None);
        }
        let backlog = self.out.as_ref().map_or(Duration::ZERO, |it| it.takes(now));
        let line = self
            .line
            .as_ref()
            .map_or(Duration::ZERO, |it| it.takes(now));
        let since = |at: Instant| now.saturating_duration_since(at);
        let watched = self.until.is_some_and(|until| now < until);
        // A full line is asked too, to learn what has arrived.
        let quiet = since(heard) >= WATCH_EVERY
            || line > WATCH_EVERY && self.last.is_none_or(|at| since(at) >= WATCH_EVERY);
        let ask = self.asked.is_none() && (self.now || watched && quiet);
        self.now = false;
        if ask {
            (self.asked, self.last) = (Some(now), Some(now));
            self.due = Some(now + backlog);
        }
        ask
    }

    fn unanswered(&self, now: Instant) -> Option<Duration> {
        self.due.and_then(|due| now.checked_duration_since(due))
    }
}

/// The sending half, shared by the client and its handler.
#[derive(Clone)]
pub(crate) struct Outbox {
    tx: Sender<Out>,
    queued: Arc<AtomicUsize>,
    traffic: Arc<Mutex<Traffic>>,
    watch: Arc<Mutex<Watch>>,
    cap: usize,
    waker: Arc<UdpSocket>,
    closed: Arc<Mutex<Option<CloseReason>>>,
    local_close: Arc<AtomicBool>,
    tcp: Arc<TcpStream>,
    bye: Arc<Mutex<Option<ByeRequest>>>,
    bye_timeout: Duration,
}

impl Outbox {
    fn closed_error(&self) -> Option<RingError> {
        let c = self.closed.lock().unwrap_or_else(|e| e.into_inner());
        c.clone().map(RingError::Closed)
    }

    /// Queues one text frame. Fails with `Backpressure` when the queue is over its byte cap.
    pub(crate) fn send_text(&self, text: String) -> Result<(), RingError> {
        if let Some(e) = self.closed_error() {
            return Err(e);
        }
        let n = text.len();
        let prev = self.queued.fetch_add(n, Ordering::AcqRel);
        if prev + n > self.cap {
            self.queued.fetch_sub(n, Ordering::AcqRel);
            return Err(RingError::Backpressure);
        }
        if self.tx.send(Out::Text(text)).is_err() {
            self.queued.fetch_sub(n, Ordering::AcqRel);
            return Err(self
                .closed_error()
                .unwrap_or(RingError::Closed(CloseReason::Local)));
        }
        self.moved(n, true);
        self.wake();
        Ok(())
    }

    /// Queues the goodbye behind everything already queued. The receiver gets `Ok` once the
    /// Relay closed after it, `Err(Timeout)` when the goodbye deadline passed first.
    pub(crate) fn bye(
        &self,
        reason: ByeReason,
    ) -> Result<Receiver<Result<(), RingError>>, RingError> {
        if let Some(e) = self.closed_error() {
            return Err(e);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut slot = self.bye.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_some() {
                return Err(RingError::Invalid("goodbye already requested".into()));
            }
            *slot = Some(ByeRequest {
                deadline: Instant::now() + self.bye_timeout,
                done: tx,
                frame: Some(ClientFrame::Bye { reason }.encode()),
            });
        }
        self.tx
            .send(Out::Bye)
            .map_err(|_| RingError::Closed(CloseReason::Local))?;
        self.wake();
        Ok(rx)
    }

    fn wake(&self) {
        // Best effort: the loop also wakes on its own timers.
        let _ = self.waker.send(&[1]);
    }

    /// Drops the connection without a goodbye.
    pub(crate) fn shutdown(&self) {
        self.local_close.store(true, Ordering::Release);
        let _ = self.tcp.shutdown(std::net::Shutdown::Both);
        self.wake();
    }

    /// Counted when it is queued: what waits here is as much in the way as what is on the line.
    fn moved(&self, bytes: usize, ours: bool) {
        self.watched().moved(bytes, ours, Instant::now());
        let mut t = self.traffic.lock().unwrap_or_else(|e| e.into_inner());
        t.add(bytes, Instant::now());
    }

    /// Whether an answer may be late only because of what else is on the line ([`Traffic`]).
    pub(crate) fn is_busy(&self) -> bool {
        let t = self.traffic.lock().unwrap_or_else(|e| e.into_inner());
        t.busy(Instant::now())
    }

    fn watched(&self) -> std::sync::MutexGuard<'_, Watch> {
        self.watch.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn watch(&self, now: bool) {
        let mut w = self.watched();
        let fresh = w.until.is_none_or(|until| until <= Instant::now());
        w.until = Some(Instant::now() + WATCH);
        w.now |= now;
        drop(w);
        if fresh || now {
            self.wake();
        }
    }

    pub(crate) fn unanswered(&self) -> Option<Duration> {
        self.watched().unanswered(Instant::now())
    }

    /// Whether what others send and get over this connection may hold up an answer.
    pub(crate) fn is_full(&self) -> bool {
        let w = self.watched();
        w.line
            .as_ref()
            .is_some_and(|line| line.busy(Instant::now()))
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed_error().is_some()
    }
}

fn waker_pair() -> io::Result<(UdpSocket, UdpSocket)> {
    let rx = UdpSocket::bind("127.0.0.1:0")?;
    let tx = UdpSocket::bind("127.0.0.1:0")?;
    tx.connect(rx.local_addr()?)?;
    rx.connect(tx.local_addr()?)?;
    rx.set_nonblocking(true)?;
    tx.set_nonblocking(true)?;
    Ok((tx, rx))
}

/// Starts the IO thread over an authenticated, non-blocking connection.
pub(crate) fn spawn(
    ws: WebSocket<Conn>,
    cfg: IoConfig,
    handler: impl FnOnce(Outbox) -> Box<dyn Handler>,
) -> io::Result<Outbox> {
    let (wake_tx, wake_rx) = waker_pair()?;
    let tcp = Arc::new(ws.get_ref().tcp().try_clone()?);
    let (tx, rx) = mpsc::channel();
    let outbox = Outbox {
        tx,
        queued: Arc::new(AtomicUsize::new(0)),
        traffic: Arc::new(Mutex::new(Traffic::new(Instant::now()))),
        watch: Arc::default(),
        cap: cfg.queue_bytes,
        waker: Arc::new(wake_tx),
        closed: Arc::new(Mutex::new(None)),
        local_close: Arc::new(AtomicBool::new(false)),
        tcp,
        bye: Arc::new(Mutex::new(None)),
        bye_timeout: cfg.bye_timeout,
    };
    let mut io = Io {
        ws,
        rx,
        wake: wake_rx,
        outbox: outbox.clone(),
        cfg,
        handler: handler(outbox.clone()),
        pending: None,
        want_write: false,
        bye_reached: false,
        bye_timed_out: false,
    };
    std::thread::Builder::new()
        .name("ottiri-ring-io".into())
        .spawn(move || io.run())?;
    Ok(outbox)
}

struct Io {
    ws: WebSocket<Conn>,
    rx: Receiver<Out>,
    wake: UdpSocket,
    outbox: Outbox,
    cfg: IoConfig,
    handler: Box<dyn Handler>,
    /// A frame tungstenite refused because its buffer is full.
    pending: Option<Message>,
    /// The socket refused bytes; poll for writability.
    want_write: bool,
    /// The queue reached the goodbye's place.
    bye_reached: bool,
    bye_timed_out: bool,
}

/// Messages read per turn before the loop serves writes and timers.
const READ_BURST: usize = 64;
/// Bytes read from the stream per turn. Bounds the work a peer can cause between two turns
/// even with frames that never complete a message (empty continuation fragments).
const READ_BUDGET: usize = 64 * 1024;

impl Io {
    fn run(&mut self) {
        self.handler.start();
        let why = self.run_loop();
        let local = self.outbox.local_close.load(Ordering::Acquire);
        let why = if local { CloseReason::Local } else { why };
        let bye = self
            .outbox
            .bye
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(b) = bye {
            // The goodbye succeeded if it was fully written and the Relay then closed.
            let flushed = b.frame.is_none() && self.pending.is_none() && !self.want_write;
            let relay_closed = matches!(why, CloseReason::Relay { .. } | CloseReason::Io(_));
            let ok = flushed && relay_closed && !self.bye_timed_out;
            let _ = b
                .done
                .send(if ok { Ok(()) } else { Err(RingError::Timeout) });
            *self.outbox.closed.lock().unwrap_or_else(|e| e.into_inner()) = Some(CloseReason::Bye);
            let _ = self.ws.get_ref().tcp().shutdown(std::net::Shutdown::Both);
            self.handler.closed(CloseReason::Bye);
            return;
        }
        *self.outbox.closed.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.clone());
        let _ = self.ws.get_ref().tcp().shutdown(std::net::Shutdown::Both);
        self.handler.closed(why);
    }

    fn run_loop(&mut self) -> CloseReason {
        let start = Instant::now();
        let mut last_rx = start;
        let mut next_ping = start + self.cfg.ping_interval;
        let (mut heard, mut received) = (start, 0);
        // A ping that waits for room.
        let mut owed = false;
        loop {
            if self.outbox.local_close.load(Ordering::Acquire) {
                return CloseReason::Local;
            }
            // 1. Inbound, bounded per turn in messages and in bytes.
            let mut more_to_read = false;
            self.ws.get_mut().set_read_budget(Some(READ_BUDGET));
            for i in 0..READ_BURST {
                match self.ws.read() {
                    Ok(Message::Text(t)) => {
                        last_rx = Instant::now();
                        self.outbox.moved(t.len(), false);
                        if t.as_str() == PONG {
                            self.outbox.watched().ponged(last_rx);
                        }
                        self.handler.text(t.as_str());
                    }
                    Ok(Message::Close(frame)) => {
                        let code = frame.map(|f| u16::from(f.code));
                        // Let tungstenite queue its close reply; then we are done.
                        let _ = self.ws.flush();
                        return CloseReason::Relay {
                            close_code: code,
                            error: None,
                        };
                    }
                    // A v1 Relay never sends binary frames; control frames count as life.
                    Ok(_) => last_rx = Instant::now(),
                    Err(tungstenite::Error::Io(e)) if is_would_block(&e) => break,
                    Err(e) => return self.read_error(e),
                }
                if i == READ_BURST - 1 {
                    more_to_read = true;
                }
            }
            // A spent budget may leave decrypted bytes that poll cannot see: come back soon.
            if self.ws.get_ref().read_budget_spent() {
                more_to_read = true;
            }
            self.ws.get_mut().set_read_budget(None);

            // 2. Outbound: the refused frame, the queue, the goodbye, then flush.
            if let Err(why) = self.pump_out() {
                return why;
            }

            // 3. Timers.
            let now = Instant::now();
            if now.duration_since(last_rx) >= self.cfg.dead_after {
                return CloseReason::Dead;
            }
            if self.ws.get_ref().received() != received {
                (heard, received) = (now, self.ws.get_ref().received());
            }
            let watched = {
                let mut w = self.outbox.watched();
                owed |= w.look(now, heard);
                w.until.is_some_and(|until| now < until)
            };
            if owed && self.pending.is_none() {
                (next_ping, owed) = (now, false);
            }
            let bye_deadline = self.bye_deadline();
            if bye_deadline.is_some_and(|d| now >= d) {
                self.bye_timed_out = true;
                return CloseReason::Bye;
            }
            if now >= next_ping {
                next_ping = now + self.cfg.ping_interval;
                if self.pending.is_none() {
                    self.outbox.watched().pinged();
                    if let Err(why) = self.write(Message::text(PING)) {
                        return why;
                    }
                    if let Err(why) = self.flush() {
                        return why;
                    }
                }
            }

            // 4. Wait.
            if more_to_read {
                continue;
            }
            let mut deadline = (last_rx + self.cfg.dead_after).min(next_ping);
            if let Some(d) = bye_deadline {
                deadline = deadline.min(d);
            }
            let timeout = deadline
                .saturating_duration_since(Instant::now())
                .min(if watched {
                    WATCH_EVERY / 4
                } else {
                    WATCH_EVERY
                });
            let want_write = self.want_write || self.pending.is_some();
            match poll::wait(self.ws.get_ref().tcp(), want_write, &self.wake, timeout) {
                Ok(r) => {
                    if r.woken {
                        let mut buf = [0u8; 64];
                        while self.wake.recv(&mut buf).is_ok() {}
                    }
                }
                Err(e) => return CloseReason::Io(format!("poll: {e}")),
            }
        }
    }

    fn bye_deadline(&self) -> Option<Instant> {
        let slot = self.outbox.bye.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|b| b.deadline)
    }

    fn read_error(&self, e: tungstenite::Error) -> CloseReason {
        if self.outbox.local_close.load(Ordering::Acquire) {
            return CloseReason::Local;
        }
        match e {
            tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
                CloseReason::Relay {
                    close_code: None,
                    error: None,
                }
            }
            tungstenite::Error::Io(e) => CloseReason::Io(e.to_string()),
            other => CloseReason::Protocol(other.to_string()),
        }
    }

    /// Hands one frame to tungstenite. `WouldBlock` means it is buffered; a full buffer keeps
    /// the frame in `pending`.
    fn write(&mut self, msg: Message) -> Result<(), CloseReason> {
        match self.ws.write(msg) {
            Ok(()) => Ok(()),
            Err(tungstenite::Error::Io(e)) if is_would_block(&e) => {
                self.want_write = true;
                Ok(())
            }
            Err(tungstenite::Error::WriteBufferFull(m)) => {
                self.pending = Some(*m);
                Ok(())
            }
            Err(e) => Err(self.read_error(e)),
        }
    }

    fn flush(&mut self) -> Result<(), CloseReason> {
        match self.ws.flush() {
            Ok(()) => {
                self.want_write = false;
                Ok(())
            }
            Err(tungstenite::Error::Io(e)) if is_would_block(&e) => {
                self.want_write = true;
                Ok(())
            }
            Err(e) => Err(self.read_error(e)),
        }
    }

    fn pump_out(&mut self) -> Result<(), CloseReason> {
        if let Some(m) = self.pending.take() {
            self.write(m)?;
        }
        while self.pending.is_none() {
            // The goodbye goes out after everything queued before it.
            if self.bye_reached {
                let frame = {
                    let mut slot = self.outbox.bye.lock().unwrap_or_else(|e| e.into_inner());
                    slot.as_mut().and_then(|b| b.frame.take())
                };
                if let Some(f) = frame {
                    self.write(Message::text(f))?;
                }
                break;
            }
            match self.rx.try_recv() {
                Ok(Out::Text(t)) => {
                    self.outbox.queued.fetch_sub(t.len(), Ordering::AcqRel);
                    self.write(Message::text(t))?;
                }
                Ok(Out::Bye) => self.bye_reached = true,
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        self.flush()
    }
}

/// Readiness of the socket and the wake-up socket.
pub(super) mod poll {
    use std::io;
    use std::net::{TcpStream, UdpSocket};
    use std::time::Duration;

    #[cfg(windows)]
    use std::os::windows::io::AsRawSocket as _;
    #[cfg(windows)]
    use windows_sys::Win32::Networking::WinSock::{
        WSAPoll as poll, POLLIN, POLLOUT, WSAPOLLFD as pollfd,
    };
    #[cfg(unix)]
    use {
        libc::{poll, pollfd, POLLIN, POLLOUT},
        std::os::fd::AsRawFd as _,
    };

    #[derive(Default)]
    pub(super) struct Ready {
        pub woken: bool,
    }

    fn millis(t: Duration) -> i32 {
        // Round up, so a sub-millisecond wait does not spin.
        let ms = t.as_millis() + u128::from(!t.subsec_nanos().is_multiple_of(1_000_000));
        ms.min(i32::MAX as u128) as i32
    }

    /// Wait until the socket can be read, or written. Also returns early: then it still cannot.
    pub(in crate::ring::relay) fn wait_one(
        tcp: &TcpStream,
        write: bool,
        timeout: Duration,
    ) -> io::Result<()> {
        #[cfg(unix)]
        let fd = tcp.as_raw_fd();
        #[cfg(windows)]
        let fd = tcp.as_raw_socket() as usize;
        let mut entry = pollfd {
            fd,
            events: if write { POLLOUT } else { POLLIN },
            revents: 0,
        };
        // SAFETY: one valid entry for the duration of the call.
        if unsafe { poll(&mut entry, 1, millis(timeout)) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        Ok(())
    }

    pub(super) fn wait(
        tcp: &TcpStream,
        want_write: bool,
        wake: &UdpSocket,
        timeout: Duration,
    ) -> io::Result<Ready> {
        #[cfg(unix)]
        let (tcp, wake) = (tcp.as_raw_fd(), wake.as_raw_fd());
        #[cfg(windows)]
        let (tcp, wake) = (tcp.as_raw_socket() as usize, wake.as_raw_socket() as usize);
        let entry = |fd, events| pollfd {
            fd,
            events,
            revents: 0,
        };
        let write = if want_write { POLLOUT } else { 0 };
        let mut fds = [entry(tcp, POLLIN | write), entry(wake, POLLIN)];
        // SAFETY: `fds` is a valid array of two entries for the duration of the call.
        let n = unsafe { poll(fds.as_mut_ptr(), 2, millis(timeout)) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(Ready::default());
            }
            return Err(e);
        }
        Ok(Ready {
            woken: fds[1].revents != 0,
        })
    }
}

#[cfg(test)]
#[path = "io_properties.rs"]
mod properties;
