//! Harness for driving the Desktop's host link (ottiri-hostlink) against a real Host.
#![allow(dead_code)]

use crate::common::{alive, TestHome};
use ottiri_core::launch::LaunchSpec;
use ottiri_host::server::ServerHandle;
use ottiri_hostlink::dial::{connect_local, CONNECT_TIMEOUT};
use ottiri_hostlink::{
    CancelToken, DialError, Dialed, Dialer, HostConfig, HostError, HostHandle, HostStatus, Manager,
    ManagerConfig, Observer, Routes, StatusKind, TermSink, UnixSocketDialer,
};
use ottiri_protocol::msg::{OpenSpec, TerminalInfo};
use serde_json::{Map, Value};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ID: &str = "h_test0001";
pub const W: Duration = Duration::from_secs(30);

// ── Observer ──────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct Recorder {
    pub statuses: Mutex<Vec<HostStatus>>,
    pub lists: Mutex<Vec<Vec<TerminalInfo>>>,
    cv: Condvar,
    list_cv: Condvar,
}

impl Recorder {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn count(&self) -> usize {
        self.statuses.lock().unwrap().len()
    }

    /// The first status at index ≥ `from` matching `pred`; returns it and its index.
    pub fn wait_status_from(
        &self,
        from: usize,
        what: &str,
        pred: impl Fn(&HostStatus) -> bool,
    ) -> (usize, HostStatus) {
        let deadline = Instant::now() + W;
        let mut g = self.statuses.lock().unwrap();
        loop {
            if let Some(i) = (from..g.len()).find(|&i| pred(&g[i])) {
                return (i, g[i].clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "no status {what}; got {:#?}",
                &g[from.min(g.len())..]
            );
            g = self.cv.wait_timeout(g, left).unwrap().0;
        }
    }

    pub fn wait_status(&self, what: &str, pred: impl Fn(&HostStatus) -> bool) -> HostStatus {
        self.wait_status_from(0, what, pred).1
    }

    /// Wait for a list (received at or after list index `from`) matching `pred`.
    pub fn wait_list_from(
        &self,
        from: usize,
        what: &str,
        pred: impl Fn(&[TerminalInfo]) -> bool,
    ) -> Vec<TerminalInfo> {
        let deadline = Instant::now() + W;
        let mut g = self.lists.lock().unwrap();
        loop {
            if let Some(l) = g.iter().skip(from).find(|l| pred(l)) {
                return l.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "no list {what}; got {:#?}", g.last());
            g = self.list_cv.wait_timeout(g, left).unwrap().0;
        }
    }

    pub fn wait_list(
        &self,
        what: &str,
        pred: impl Fn(&[TerminalInfo]) -> bool,
    ) -> Vec<TerminalInfo> {
        self.wait_list_from(0, what, pred)
    }

    pub fn list_count(&self) -> usize {
        self.lists.lock().unwrap().len()
    }
}

impl Observer for Recorder {
    fn status(&self, s: &HostStatus) {
        self.statuses.lock().unwrap().push(s.clone());
        self.cv.notify_all();
    }
    fn terminals(&self, _host: &str, list: &[TerminalInfo]) {
        self.lists.lock().unwrap().push(list.to_vec());
        self.list_cv.notify_all();
    }
}

pub fn usable(s: &HostStatus) -> bool {
    matches!(s.status, StatusKind::Connected)
}

// ── Sinks ─────────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct VecSink {
    pub data: Mutex<Vec<u8>>,
    pub exits: Mutex<Vec<(i32, u64)>>,
}

impl TermSink for VecSink {
    fn data(&self, b: &[u8]) -> bool {
        self.data.lock().unwrap().extend_from_slice(b);
        true
    }
    fn exit(&self, code: i32, bytes: u64) {
        self.exits.lock().unwrap().push((code, bytes));
    }
}

impl VecSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn len(&self) -> usize {
        self.data.lock().unwrap().len()
    }

    pub fn text_from(&self, from: usize) -> String {
        let d = self.data.lock().unwrap();
        String::from_utf8_lossy(&d[from.min(d.len())..]).into_owned()
    }

    /// Wait until the output after byte `from` contains `needle`.
    pub fn wait_from(&self, from: usize, needle: &str) -> String {
        let deadline = Instant::now() + W;
        loop {
            let t = self.text_from(from);
            if t.contains(needle) {
                return t;
            }
            assert!(Instant::now() < deadline, "no {needle:?} in {t:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn wait_exit(&self) -> (i32, u64) {
        let deadline = Instant::now() + W;
        loop {
            if let Some(e) = self.exits.lock().unwrap().first() {
                return *e;
            }
            assert!(Instant::now() < deadline, "no exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

// ── Blocking wrappers over the callback API ───────────────────────────────

fn sync<T: Send + 'static>(f: impl FnOnce(Box<dyn FnOnce(T) + Send>)) -> T {
    let (tx, rx) = mpsc::channel();
    f(Box::new(move |r| {
        let _ = tx.send(r);
    }));
    rx.recv_timeout(Duration::from_secs(40)).expect("no reply")
}

pub fn call(h: &HostHandle, method: &str, params: Value) -> Result<Value, HostError> {
    sync(|w| h.call(method.into(), params, w))
}

pub fn open(h: &HostHandle, t: Uuid, launch: LaunchSpec, sink: Arc<VecSink>) -> Option<u32> {
    sync(|w| {
        h.term_open(
            OpenSpec {
                terminal: t,
                launch,
                cols: 80,
                rows: 24,
                meta: Map::new(),
                first_message: None,
                adopt_existing: false,
            },
            sink,
            w,
        )
    })
    .unwrap_or_else(|e| panic!("term_open: {e:?}"))
    .pid
}

pub fn attach(h: &HostHandle, t: Uuid, sink: Arc<VecSink>) -> Option<i32> {
    sync(|w| h.term_attach(t, sink, w)).unwrap_or_else(|e| panic!("term_attach: {e:?}"))
}

pub fn close(h: &HostHandle, t: Uuid) {
    sync(|w| h.term_close(t, w)).unwrap_or_else(|e| panic!("term_close: {e:?}"));
}

pub fn relaunch(h: &HostHandle, t: Uuid, skip: bool) -> Result<Option<u32>, HostError> {
    sync(|w| h.term_relaunch(t, Some(skip), None, w))
}

/// Type `echo/// Type `echo ab""c` and wait for the joined word in the sink.
pub fn marker(h: &HostHandle, sink: &VecSink, t: Uuid, word: &str) {
    let from = sink.len();
    let (a, b) = word.split_at(word.len() / 2);
    h.term_input(t, format!("echo {a}\"\"{b}\n"), None, None)
        .unwrap();
    sink.wait_from(from, word);
}

// ── Routes and fixtures ───────────────────────────────────────────────────

pub fn manager_config(routes: Arc<dyn Routes>, rec: Arc<Recorder>) -> ManagerConfig {
    let mut c = ManagerConfig::new(VERSION, routes, rec);
    c.backoff_unit = Duration::from_millis(100);
    c.hello_timeout = Duration::from_secs(15);
    c
}

pub fn host_config(ssh_target: &str) -> HostConfig {
    HostConfig {
        id: ID.into(),
        name: "Test".into(),
        ssh_target: ssh_target.into(),
        color: None,
    }
}

/// A Desktop (manager) connected to a test home's Host.
pub struct Desk {
    pub m: Manager,
    pub rec: Arc<Recorder>,
}

impl Desk {
    pub fn new(cfg: ManagerConfig, rec: Arc<Recorder>, host: HostConfig) -> Desk {
        let m = Manager::new(cfg);
        m.configure(vec![host]).unwrap();
        Desk { m, rec }
    }

    pub fn host(&self) -> Arc<HostHandle> {
        self.m.host(ID).expect("host configured")
    }

    pub fn wait_usable(&self) -> HostStatus {
        self.rec.wait_status("connected", usable)
    }
}

/// Every connection a socket Desktop dialed/// Every connection a socket Desktop dialed, in order (clones of its end of the socket).
#[derive(Default)]
pub struct Tap {
    streams: Mutex<Vec<UnixStream>>,
    /// Per connection: set when the link's reader dropped its read half (its thread ended).
    readers_done: Mutex<Vec<Arc<AtomicBool>>>,
}

impl Tap {
    pub fn dials(&self) -> usize {
        self.streams.lock().unwrap().len()
    }

    /// Cut the latest connection, as a dropped ssh would end.
    pub fn sever(&self) {
        let s = self.streams.lock().unwrap();
        s.last()
            .expect("a dialed connection")
            .shutdown(Shutdown::Both)
            .unwrap();
    }

    /// Wait (bounded) until connection `i` reads EOF, draining what is still buffered.
    /// Polls and reads without blocking, so the socket's own options stay untouched. Only
    /// a read of 0 bytes is EOF; any error but a retryable one fails.
    pub fn reads_eof(&self, i: usize, within: Duration) -> Result<(), String> {
        use std::io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
        let fd = self.streams.lock().unwrap()[i].try_clone().unwrap();
        let deadline = Instant::now() + within;
        let mut buf = [0u8; 4096];
        while Instant::now() < deadline {
            let mut p = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let r = unsafe { libc::poll(&mut p, 1, 50) };
            if r < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == Interrupted {
                    continue;
                }
                return Err(format!("poll: {e}"));
            }
            if r == 0 {
                continue;
            }
            let n = unsafe {
                libc::recv(
                    fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n == 0 {
                return Ok(());
            }
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if !matches!(e.kind(), WouldBlock | TimedOut | Interrupted) {
                    return Err(format!("recv: {e}"));
                }
            }
        }
        Err(format!("no EOF within {within:?}"))
    }

    /// Wait (bounded) until connection `i`'s link reader has ended.
    pub fn reader_ended(&self, i: usize, within: Duration) -> bool {
        let done = self.readers_done.lock().unwrap()[i].clone();
        let deadline = Instant::now() + within;
        while !done.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

/// The link's read half; dropping it marks the reader thread as ended.
struct TapRead {
    inner: Box<dyn std::io::Read + Send>,
    done: Arc<AtomicBool>,
}

impl std::io::Read for TapRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Drop for TapRead {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
    }
}

struct TapDialer {
    path: PathBuf,
    tap: Arc<Tap>,
}

impl Dialer for TapDialer {
    fn dial(&self, cancel: &CancelToken) -> Result<Dialed, DialError> {
        let s = connect_local(&self.path, cancel, CONNECT_TIMEOUT)?;
        let failed = |e: std::io::Error| DialError::failed(e.to_string(), None);
        self.tap
            .streams
            .lock()
            .unwrap()
            .push(s.try_clone().map_err(failed)?);
        let mut d = Dialed::from_local_stream(s, cancel).map_err(failed)?;
        let done = Arc::new(AtomicBool::new(false));
        self.tap.readers_done.lock().unwrap().push(done.clone());
        d.io.read = Box::new(TapRead {
            inner: d.io.read,
            done,
        });
        Ok(d)
    }

    fn describe(&self) -> String {
        self.path.display().to_string()
    }
}

/// Every Host is reached on one socket, whatever its configuration says.
pub struct SocketRoute {
    pub path: PathBuf,
    pub tap: Arc<Tap>,
}

impl Routes for SocketRoute {
    fn dialer(&self, _: &HostConfig) -> Box<dyn Dialer> {
        Box::new(TapDialer {
            path: self.path.clone(),
            tap: self.tap.clone(),
        })
    }
}

/// Each Host reached on its own socket, by Host id (several in-process Hosts, each in its
/// own test home).
pub struct SocketRoutes {
    pub paths: std::collections::HashMap<String, PathBuf>,
}

impl Routes for SocketRoutes {
    fn dialer(&self, cfg: &HostConfig) -> Box<dyn Dialer> {
        Box::new(UnixSocketDialer {
            path: self.paths[&cfg.id].clone(),
        })
    }
}

/// A Desktop on the socket of a Host served in this process.
pub struct Fx {
    pub a: Desk,
    pub server: ServerHandle,
    pub home: TestHome,
    pub tap: Arc<Tap>,
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.a.m.shutdown();
    }
}

impl Fx {
    pub fn new() -> Fx {
        Self::with(|_| {})
    }

    pub fn with(tweak: impl FnOnce(&mut ManagerConfig)) -> Fx {
        let home = TestHome::new();
        let server = crate::common::start(&home, |_| {});
        let tap = Arc::new(Tap::default());
        let a = socket_desk(&server.socket, tap.clone(), tweak);
        Fx {
            a,
            server,
            home,
            tap,
        }
    }

    /// A second Desktop on the same Host.
    pub fn another_desk(&self, tweak: impl FnOnce(&mut ManagerConfig)) -> Desk {
        socket_desk(&self.server.socket, Arc::new(Tap::default()), tweak)
    }

    pub fn project(&self) -> LaunchSpec {
        crate::common::sh_spec(&self.home.project("p"))
    }

    /// Where Desktop A's connection stands: the number of dials so far.
    pub fn mark(&self) -> usize {
        self.tap.dials()
    }

    /// Cut Desktop A's connection from under it.
    pub fn sever(&self) -> usize {
        let m = self.mark();
        self.tap.sever();
        m
    }

    /// Desktop A connected anew since `m`.
    pub fn redialed_since(&self, m: usize) -> bool {
        self.tap.dials() > m
    }

    /// The connection at `m` is shut down.
    pub fn assert_conn_gone(&self, m: usize) {
        if let Err(e) = self.tap.reads_eof(m - 1, Duration::from_secs(2)) {
            panic!("connection {m} is not closed: {e}");
        }
    }

    /// The link reader of the connection at `m` ended.
    pub fn assert_reader_ended(&self, m: usize) {
        assert!(
            self.tap.reader_ended(m - 1, Duration::from_secs(2)),
            "the reader of connection {m} did not end"
        );
    }

    pub fn assert_no_new_conn(&self, m: usize) {
        assert_eq!(self.tap.dials(), m, "a new connection was dialed");
    }
}

pub fn socket_desk(
    socket: &std::path::Path,
    tap: Arc<Tap>,
    tweak: impl FnOnce(&mut ManagerConfig),
) -> Desk {
    let rec = Recorder::new();
    let route = Arc::new(SocketRoute {
        path: socket.into(),
        tap,
    });
    let mut cfg = manager_config(route, rec.clone());
    tweak(&mut cfg);
    Desk::new(cfg, rec, host_config("test"))
}

pub fn pid_alive(pid: i32) -> bool {
    alive(pid)
}
