//! How the supervisor reaches a Daemon: a [`Dialer`] yields a byte stream ([`LinkIo`]) and
//! the [`Connection`] behind it. A Remote Host runs `ottirid connect` through its transport
//! ([`CommandDialer`]); a Daemon on this machine is reached directly over its local socket
//! ([`LocalDialer`]).

use crate::cancel::CancelToken;
use crate::errors::{classify_ssh_failure, HostErrorHint};
use crate::link::LinkIo;
use crate::process::{self, Proc};
use crate::transport::Transport;
use std::sync::Arc;
use std::time::Duration;

/// A stream to a Daemon, and what owns it.
pub struct Dialed {
    pub io: LinkIo,
    pub conn: Box<dyn Connection>,
}

#[derive(Debug)]
pub enum DialError {
    Cancelled,
    Failed {
        message: String,
        hint: Option<HostErrorHint>,
        /// The OS error behind a local socket failure, so a dialer can tell a missing
        /// Daemon (`NotFound`, `ConnectionRefused`) from any other failure.
        kind: Option<std::io::ErrorKind>,
    },
}

impl DialError {
    /// A failure with no OS error kind attached.
    pub fn failed(message: impl Into<String>, hint: Option<HostErrorHint>) -> Self {
        DialError::Failed {
            message: message.into(),
            hint,
            kind: None,
        }
    }
}

/// Opens one connection per attempt. `dial` returns promptly once `cancel` fires, and is
/// bounded otherwise: a named-pipe dialer must be equally cancellable (`WaitNamedPipe` with
/// a timeout, re-checking the token).
pub trait Dialer: Send + Sync {
    fn dial(&self, cancel: &CancelToken) -> Result<Dialed, DialError>;
    fn describe(&self) -> String;

    /// Current effective authorization, checked again before installing a Link.
    fn authorized(&self) -> bool {
        true
    }

    /// Whether the way there leads through the Relay, where a question to the Host costs.
    fn far(&self) -> bool {
        false
    }
    /// Look closely for the next seconds whether the Relay answers, or ask it `now`.
    fn watch(&self, _now: bool) {}
    /// Whether an answer may wait behind what other Hosts get and send on the same connection.
    fn full(&self) -> bool {
        false
    }
    /// How long an answer of the Relay is overdue.
    fn unanswered(&self) -> Option<Duration> {
        None
    }
    /// End a connection to the Relay that does not answer, or do not wait for the next try.
    fn redial(&self) {}
}

/// What carries a link: the transport child, or a socket. Dropping it ends it too.
pub trait Connection: Send {
    /// The transport child's pid; `None` for a socket.
    fn pid(&self) -> Option<u32>;
    /// Kill and reap the child, or shut the socket down, so the link's reader ends. Bounded.
    fn end(&self);
    /// Why a handshake failed, after the link reported `link_message`.
    fn diagnose(&self, link_message: String) -> Diagnosis;
}

pub struct Diagnosis {
    pub message: String,
    pub hint: Option<HostErrorHint>,
}

/// Runs `remote_cmd` through the Host's transport; the child's stdio is the stream.
pub struct CommandDialer {
    pub transport: Arc<dyn Transport>,
    pub remote_cmd: String,
}

impl Dialer for CommandDialer {
    fn dial(&self, cancel: &CancelToken) -> Result<Dialed, DialError> {
        let cmd = self.transport.command(&self.remote_cmd);
        let mut proc = match process::spawn(&cmd, cancel) {
            Ok(p) => p,
            Err(_) if cancel.is_cancelled() => return Err(DialError::Cancelled),
            Err(e) => {
                return Err(DialError::failed(
                    format!("cannot run {}: {e}", self.transport.describe()),
                    classify_ssh_failure("", Some(&e)),
                ))
            }
        };
        let io = LinkIo {
            read: Box::new(proc.stdout.take().expect("piped stdout")),
            write: Box::new(proc.stdin.take().expect("piped stdin")),
        };
        Ok(Dialed {
            io,
            conn: Box::new(proc),
        })
    }

    fn describe(&self) -> String {
        self.transport.describe()
    }
}

impl Connection for Proc {
    fn pid(&self) -> Option<u32> {
        Some(Proc::pid(self))
    }

    fn end(&self) {
        self.child.kill_and_wait(Duration::from_secs(2));
    }

    fn diagnose(&self, m: String) -> Diagnosis {
        // Let ssh finish so its stderr and exit code are complete.
        let _ = self.child.wait_timeout(Duration::from_secs(1));
        self.child.kill_and_wait(Duration::from_secs(2));
        self.wait_stderr(Duration::from_millis(500));
        let stderr = self.stderr_text();
        Diagnosis {
            hint: classify_ssh_failure(&stderr, None),
            message: if stderr.is_empty() { m } else { stderr },
        }
    }
}

pub use to_local::{connect_to, LocalDialer, CONNECT_TIMEOUT};

/// The stream to a Daemon on this machine.
pub type LocalStream = ottiri_platform::local::Stream;

/// Connect to the Daemon endpoint `path` on this machine (see [`connect_to`]): bounded by `timeout`, prompt on `cancel`. A missing Daemon fails with
/// [`DialError::no_listener`].
pub fn connect_local(
    path: &std::path::Path,
    cancel: &CancelToken,
    timeout: Duration,
) -> Result<LocalStream, DialError> {
    connect_to(path, cancel, timeout)
}

impl Dialed {
    /// A connected local stream as a link stream, shut down when `cancel` fires, when the
    /// connection ends, and when it is dropped.
    pub fn from_local_stream(s: LocalStream, cancel: &CancelToken) -> std::io::Result<Dialed> {
        Dialed::from_stream(s, cancel)
    }
}

mod to_local {
    use super::*;
    use crate::cancel::CancelHook;
    use ottiri_platform::local;
    use std::io;
    use std::net::Shutdown;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    /// A local socket answers at once or not at all; this only bounds a full backlog.
    pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

    /// The Daemon's own socket on this machine (`ottirid`'s `server.sock`).
    pub struct LocalDialer {
        pub path: PathBuf,
    }

    impl Dialer for LocalDialer {
        fn dial(&self, cancel: &CancelToken) -> Result<Dialed, DialError> {
            let stream = connect_to(&self.path, cancel, CONNECT_TIMEOUT)?;
            Dialed::from_stream(stream, cancel).map_err(|e| failed(&self.path, e))
        }

        fn describe(&self) -> String {
            self.path.display().to_string()
        }
    }

    fn failed(path: &Path, e: io::Error) -> DialError {
        DialError::Failed {
            message: format!("cannot connect to {}: {e}", path.display()),
            hint: None,
            kind: Some(e.kind()),
        }
    }

    /// Connect to `path` without ever blocking past `timeout` or a cancel.
    pub fn connect_to(
        path: &Path,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<LocalStream, DialError> {
        let stop = || cancel.is_cancelled();
        local::connect_unless(path, Instant::now() + timeout, &stop).map_err(|e| match stop() {
            true => DialError::Cancelled,
            false => failed(path, e),
        })
    }

    /// A socket has no process to kill: shutting it down ends the link's reader and writer.
    struct SocketConn {
        stream: LocalStream,
        _hook: CancelHook,
    }

    impl Connection for SocketConn {
        fn pid(&self) -> Option<u32> {
            None
        }

        fn end(&self) {
            let _ = self.stream.shutdown(Shutdown::Both);
        }

        fn diagnose(&self, link_message: String) -> Diagnosis {
            Diagnosis {
                message: link_message,
                hint: None,
            }
        }
    }

    impl Drop for SocketConn {
        fn drop(&mut self) {
            self.end();
        }
    }

    impl Dialed {
        /// A connected socket as a link stream, shut down when `cancel` fires (at once when
        /// it already has), when the connection ends, and when it is dropped.
        pub fn from_stream(stream: LocalStream, cancel: &CancelToken) -> io::Result<Dialed> {
            let read = stream.try_clone()?;
            let write = stream.try_clone()?;
            let on_cancel = stream.try_clone()?;
            let hook = cancel.on_cancel(move || {
                let _ = on_cancel.shutdown(Shutdown::Both);
            });
            Ok(Dialed {
                io: LinkIo {
                    read: Box::new(read),
                    write: Box::new(write),
                },
                conn: Box::new(SocketConn {
                    stream,
                    _hook: hook,
                }),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::testpeer::{hello_frame, terminals_frame, Ev, Rec};
    use crate::link::Link;
    use ottiri_protocol::msg::ProtocolRange;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::time::Instant;

    const R11: ProtocolRange = ProtocolRange { min: 1, max: 1 };
    const T5: Duration = Duration::from_secs(5);

    /// Accepts once and greets like a Daemon; hands the server side back.
    fn greeter(path: &Path) -> std::thread::JoinHandle<LocalStream> {
        let l = UnixListener::bind(path).unwrap();
        std::thread::spawn(move || {
            let mut s = ottiri_platform::local::accept(&l).unwrap();
            let mut b = hello_frame(1, 1, "1.5.0");
            b.extend(terminals_frame(vec![]));
            s.write_all(&b).unwrap();
            s
        })
    }

    fn dial(path: &Path, cancel: &CancelToken) -> Dialed {
        LocalDialer { path: path.into() }
            .dial(cancel)
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// Read until EOF (bounded); bytes the Desktop sent (its hello) are skipped. Only a
    /// read of 0 bytes is EOF; any other error fails.
    fn reads_eof(s: &mut LocalStream, within: Duration) -> Result<(), String> {
        use std::io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
        s.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let deadline = Instant::now() + within;
        let mut buf = [0u8; 4096];
        while Instant::now() < deadline {
            match s.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), WouldBlock | TimedOut | Interrupted) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(format!("no EOF within {within:?}"))
    }

    #[test]
    fn socket_dial_establishes_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let peer = greeter(&path);
        let d = dial(&path, &CancelToken::new());
        assert_eq!(d.conn.pid(), None);
        let rec = Rec::new();
        let (link, hello, _) = Link::establish(d.io, R11, "1.5.0", rec.clone(), T5).unwrap();
        assert_eq!(hello.version, "1.5.0");
        link.close();
        drop(peer.join().unwrap());
    }

    #[test]
    fn socket_dial_missing_path_fails_with_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.sock");
        match (LocalDialer { path: path.clone() }).dial(&CancelToken::new()) {
            Err(DialError::Failed {
                message,
                hint,
                kind,
            }) => {
                assert!(message.contains(&path.display().to_string()), "{message}");
                assert_eq!(hint, None);
                assert_eq!(kind, Some(std::io::ErrorKind::NotFound));
            }
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("connected to nothing"),
        }
    }

    #[test]
    fn socket_cancel_shuts_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let peer = greeter(&path);
        let cancel = CancelToken::new();
        let d = dial(&path, &cancel);
        let rec = Rec::new();
        let (_link, _, _) = Link::establish(d.io, R11, "1.5.0", rec.clone(), T5).unwrap();
        let _server = peer.join().unwrap();
        let start = Instant::now();
        cancel.cancel();
        rec.wait_for(|e| e.iter().any(|e| matches!(e, Ev::Closed(_))));
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );
        drop(d.conn);
    }

    #[test]
    fn socket_end_and_drop_shut_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let peer = greeter(&path);
        let d = dial(&path, &CancelToken::new());
        let mut server = peer.join().unwrap();
        d.conn.end();
        reads_eof(&mut server, Duration::from_secs(2)).expect("EOF after end");

        let peer = {
            std::fs::remove_file(&path).unwrap();
            greeter(&path)
        };
        let d = dial(&path, &CancelToken::new());
        let mut server = peer.join().unwrap();
        // The link halves are still open: only dropping the connection shuts the socket.
        let io = d.io;
        drop(d.conn);
        reads_eof(&mut server, Duration::from_secs(2)).expect("EOF after drop");
        drop(io);
    }

    /// A listener that never accepts, its backlog full: the dial must not block on it. A Mac
    /// refuses at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn socket_dial_with_full_backlog_returns_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock");
        let l = UnixListener::bind(&path).unwrap();
        // Shrink the backlog, then fill it.
        use std::os::fd::AsRawFd;
        assert_eq!(unsafe { libc::listen(l.as_raw_fd(), 0) }, 0);
        let mut queued = Vec::new();
        loop {
            let soon = Instant::now() + Duration::from_millis(100);
            match ottiri_platform::local::connect(&path, soon) {
                Ok(s) => queued.push(s),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => break,
                Err(e) => panic!("{e}"),
            }
            assert!(queued.len() < 1000, "the backlog never filled");
        }
        let cancel = CancelToken::new();
        let c = cancel.clone();
        let p = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let r = (LocalDialer { path: p }).dial(&c);
            let _ = tx.send(r.err().map(|e| matches!(e, DialError::Cancelled)));
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            rx.try_recv().is_err(),
            "the dial did not wait for the backlog"
        );
        let start = Instant::now();
        cancel.cancel();
        let cancelled = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("dial returned");
        assert_eq!(cancelled, Some(true));
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(l);
    }
}
