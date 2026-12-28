//! Blocking local-Linux client for the Host terminal protocol.
//!
//! [`Client`] owns one verified Unix-socket connection. [`Client::attach`] consumes it so the
//! resulting [`Reader`] and [`Writer`] are dedicated to exactly one terminal. The library never
//! starts a Host, reconnects, retries, or resends a request whose outcome is uncertain.
//!
//! Writer request IDs must be in `1..=u64::MAX`; zero is reserved for the attach handshake. A
//! request ID must not be reused until its [`Event::Ack`] or [`Event::Rejected`] arrives.

#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use anyhow::{anyhow, bail, ensure, Context, Result};
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use ottiri_protocol::msg::{decode_server, encode_msg, ClientMsg, Hello, OpenSpec, ServerMsg};
use ottiri_protocol::{cap, negotiate::negotiate, LaunchSpec, PROTOCOL};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const ATTACH_REQUEST: u64 = 0;
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const OPERATION_TIMEOUT: Duration = Duration::from_secs(10);

/// One terminal as listed by the Host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: Uuid,
    pub title: String,
    pub cwd: String,
    pub running: bool,
    pub pid: Option<u32>,
}

/// Events from one attached terminal, in Host wire order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The applied terminal grid. The first event after attach is always its current size.
    Size(u16, u16),
    /// Raw VT bytes. Frame boundaries may split escape sequences and UTF-8 characters.
    Output(Vec<u8>),
    /// The Host accepted the writer request with this ID.
    Ack(u64),
    /// The Host rejected the writer request with this ID without accepting it.
    Rejected(u64, String),
    /// The terminal process ended. No terminal output follows this event on the connection.
    Ended,
}

/// A verified control connection to one local Host.
pub struct Client {
    socket: PathBuf,
    expected_pid: u32,
    stream: UnixStream,
    listed: Vec<ottiri_protocol::msg::TerminalInfo>,
    next_request: u64,
    operation_timeout: Duration,
}

/// Explicit refusal of an identified control request, not a transport failure.
#[derive(Debug)]
pub struct Refused(String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

impl Client {
    /// Connect to `socket`, then verify its Linux `SO_PEERCRED` UID and PID before sending hello.
    ///
    /// The UID must equal this process's effective UID and the PID must equal `expected_pid`.
    /// No endpoint file is read and no Host is started.
    pub fn connect(socket: &Path, expected_pid: u32) -> Result<Client> {
        Self::connect_with_timeout(socket, expected_pid, OPERATION_TIMEOUT)
    }

    /// Connect before an absolute deadline.
    ///
    /// Startup code uses this to share one total budget. Later control operations use
    /// the normal per-operation timeout.
    pub fn connect_until(socket: &Path, expected_pid: u32, deadline: Instant) -> Result<Client> {
        Self::connect_before(socket, expected_pid, deadline, OPERATION_TIMEOUT)
    }

    fn connect_with_timeout(
        socket: &Path,
        expected_pid: u32,
        operation_timeout: Duration,
    ) -> Result<Client> {
        Self::connect_before(
            socket,
            expected_pid,
            deadline_after(operation_timeout),
            operation_timeout,
        )
    }

    fn connect_before(
        socket: &Path,
        expected_pid: u32,
        deadline: Instant,
        operation_timeout: Duration,
    ) -> Result<Client> {
        let (stream, listed) = connect_verified(socket, expected_pid, deadline)?;
        Ok(Self {
            socket: socket.to_path_buf(),
            expected_pid,
            stream,
            listed,
            next_request: 1,
            operation_timeout,
        })
    }

    /// Return a fresh Host list, projected to the stable Ottiri session fields.
    ///
    /// The Host protocol publishes lists rather than offering a list request, so this method opens
    /// a short-lived second verified local connection and uses its initial snapshot. The client's
    /// control connection remains available for later operations.
    pub fn list(&mut self) -> Result<Vec<Session>> {
        let deadline = deadline_after(self.operation_timeout);
        let (stream, listed) = connect_verified(&self.socket, self.expected_pid, deadline)
            .context("refreshing Host terminal list")?;
        drop(stream);
        self.listed = listed;
        Ok(project_sessions(&self.listed))
    }

    /// Open a raw shell at an initial 80×24 grid.
    ///
    /// `cwd` is canonicalized locally; `shell` must be an absolute file path and is preserved so
    /// symlink-selected shell behavior is not changed. The Host owns PTY/process creation and the
    /// caller chooses the durable terminal UUID. A returned error after transmission may describe
    /// an uncertain outcome; this library never retries it.
    pub fn open_shell(&mut self, id: Uuid, cwd: &Path, shell: &Path) -> Result<()> {
        let cwd = cwd
            .canonicalize()
            .with_context(|| format!("canonicalizing working directory {}", cwd.display()))?;
        ensure!(
            cwd.is_dir(),
            "working directory is not a directory: {}",
            cwd.display()
        );
        ensure!(
            shell.is_absolute(),
            "shell path must be absolute: {}",
            shell.display()
        );
        ensure!(shell.is_file(), "shell is not a file: {}", shell.display());

        let cwd_text = cwd
            .to_str()
            .context("working directory path must be valid UTF-8")?;
        let shell_text = shell.to_str().context("shell path must be valid UTF-8")?;
        let title = shell
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(shell_text);
        let mut meta = Map::new();
        meta.insert("title".into(), json!(title));

        let spec = OpenSpec {
            terminal: id,
            launch: LaunchSpec {
                cwd: cwd_text.into(),
                shell_mode: Some("raw".into()),
                shell_command: Some(shell_text.into()),
                ..Default::default()
            },
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
            meta,
            first_message: None,
            adopt_existing: false,
        };
        self.request(ClientMsg::TermOpen { spec }, "term.open")?;
        Ok(())
    }

    /// End and remove a terminal. Closing a viewer connection alone only detaches it.
    pub fn close(&mut self, id: Uuid) -> Result<()> {
        self.request(ClientMsg::TermClose { terminal: id }, "term.close")?;
        Ok(())
    }

    /// Consume this connection and attach it exclusively to terminal `id`.
    ///
    /// The attach response is completed before return. The first reader event is the current
    /// [`Event::Size`], followed by the Host's replay and then live output without a gap. The wire
    /// protocol has no replay-end delimiter, so replay and live [`Event::Output`] are intentionally
    /// one ordered stream.
    pub fn attach(mut self, id: Uuid) -> Result<(Reader, Writer)> {
        let deadline = deadline_after(self.operation_timeout);
        send_message_before(
            &mut self.stream,
            &ClientMsg::TermAttach { terminal: id },
            Some(ATTACH_REQUEST),
            deadline,
            "sending term.attach",
        )
        .context("term.attach outcome uncertain; do not retry automatically")?;

        let attached = loop {
            match read_message_before(&mut self.stream, deadline, "waiting for term.attach")
                .context("term.attach outcome uncertain; do not retry automatically")?
            {
                Incoming::Message(ServerMsg::Res(response)) => {
                    ensure!(
                        response.id == ATTACH_REQUEST,
                        "unexpected response {} while attaching",
                        response.id
                    );
                    break response
                        .outcome
                        .into_result()
                        .map_err(|message| anyhow!(message))?;
                }
                Incoming::Message(ServerMsg::Terminals { list }) => self.listed = list,
                Incoming::Message(ServerMsg::Error { code, message }) => {
                    bail!("Host {code}: {message}")
                }
                Incoming::Output { .. } => bail!("terminal replay arrived before attach response"),
                Incoming::Message(_) | Incoming::Unknown => {}
            }
        };
        let (cols, rows) = attached_size(&attached)?;

        self.stream.set_read_timeout(None)?;
        self.stream.set_write_timeout(None)?;
        let writer_stream = self.stream.try_clone().context("cloning attached socket")?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut pending = VecDeque::new();
        pending.push_back(Event::Size(cols, rows));
        Ok((
            Reader {
                stream: self.stream,
                terminal: id,
                pending,
                shutdown: shutdown.clone(),
                ended: false,
            },
            Writer {
                stream: writer_stream,
                terminal: id,
                shutdown,
                operation_timeout: self.operation_timeout,
            },
        ))
    }

    fn request(&mut self, msg: ClientMsg, operation: &str) -> Result<Value> {
        let result = self.request_once(msg, operation);
        if matches!(&result, Err(error) if !error.is::<Refused>()) {
            // A partial frame or a late response cannot be resynchronized safely.
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        result
    }

    fn request_once(&mut self, msg: ClientMsg, operation: &str) -> Result<Value> {
        let deadline = deadline_after(self.operation_timeout);
        let id = self.next_request;
        self.next_request = self
            .next_request
            .checked_add(1)
            .context("control request ID space exhausted")?;
        send_message_before(
            &mut self.stream,
            &msg,
            Some(id),
            deadline,
            &format!("sending {operation} request {id}"),
        )
        .with_context(|| {
            format!("{operation} request {id} outcome uncertain; do not retry automatically")
        })?;
        loop {
            let incoming = read_message_before(
                &mut self.stream,
                deadline,
                &format!("waiting for {operation} response {id}"),
            )
            .with_context(|| {
                format!("{operation} request {id} outcome uncertain; do not retry automatically")
            })?;
            match incoming {
                Incoming::Message(ServerMsg::Res(response)) => {
                    ensure!(response.id == id, "unexpected response {}", response.id);
                    return response
                        .outcome
                        .into_result()
                        .map_err(|message| Refused(message).into());
                }
                Incoming::Message(ServerMsg::Terminals { list }) => self.listed = list,
                Incoming::Message(ServerMsg::Error { code, message }) => {
                    bail!("Host {code}: {message}")
                }
                Incoming::Output { .. } => {
                    bail!("unexpected terminal output on control connection")
                }
                Incoming::Message(_) | Incoming::Unknown => {}
            }
        }
    }
}

/// Blocking event reader for one attached terminal.
pub struct Reader {
    stream: UnixStream,
    terminal: Uuid,
    pending: VecDeque<Event>,
    shutdown: Arc<AtomicBool>,
    ended: bool,
}

impl Reader {
    /// Read the next terminal event. This blocks until an event, shutdown, or connection failure.
    /// After [`Event::Ended`], it may still be called to drain acknowledgements for requests sent
    /// before the process ended; no further [`Event::Output`] will arrive.
    pub fn next_event(&mut self) -> Result<Event> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(event);
        }
        loop {
            let incoming = match read_message(&mut self.stream) {
                Ok(incoming) => incoming,
                Err(error) if self.shutdown.load(Ordering::SeqCst) => {
                    return Err(error.context("attached connection shut down"));
                }
                Err(error) => return Err(error),
            };
            match incoming {
                Incoming::Output { terminal, data } => {
                    ensure!(
                        terminal == self.terminal,
                        "output for unexpected terminal {terminal}"
                    );
                    return Ok(Event::Output(data));
                }
                Incoming::Message(ServerMsg::TermSize {
                    terminal,
                    cols,
                    rows,
                }) => {
                    ensure!(
                        terminal == self.terminal,
                        "size for unexpected terminal {terminal}"
                    );
                    return Ok(Event::Size(cols, rows));
                }
                Incoming::Message(ServerMsg::Res(response)) => {
                    ensure!(response.id != ATTACH_REQUEST, "duplicate attach response");
                    return Ok(match response.outcome.into_result() {
                        Ok(_) => Event::Ack(response.id),
                        Err(message) => Event::Rejected(response.id, message),
                    });
                }
                Incoming::Message(ServerMsg::TermExit { terminal, .. }) => {
                    ensure!(
                        terminal == self.terminal,
                        "exit for unexpected terminal {terminal}"
                    );
                    if !self.ended {
                        self.ended = true;
                        return Ok(Event::Ended);
                    }
                }
                Incoming::Message(ServerMsg::Error { code, message }) => {
                    bail!("Host {code}: {message}")
                }
                Incoming::Message(ServerMsg::Terminals { .. })
                | Incoming::Message(_)
                | Incoming::Unknown => {}
            }
        }
    }
}

/// Request writer for one attached terminal.
pub struct Writer {
    stream: UnixStream,
    terminal: Uuid,
    shutdown: Arc<AtomicBool>,
    operation_timeout: Duration,
}

impl Writer {
    /// Send UTF-8 terminal input under a caller-supplied request ID.
    pub fn input(&mut self, request: u64, data: &str) -> Result<()> {
        self.send(
            request,
            ClientMsg::TermInput {
                terminal: self.terminal,
                data: data.into(),
                handled_completion_id: None,
            },
            "term.input",
        )
    }

    /// Request a positive grid of at most 1,000,000 cells.
    pub fn resize(&mut self, request: u64, cols: u16, rows: u16) -> Result<()> {
        check_size(cols, rows)?;
        self.send(
            request,
            ClientMsg::TermResize {
                terminal: self.terminal,
                cols,
                rows,
            },
            "term.resize",
        )
    }

    /// Shut down both directions of this dedicated connection, waking a blocked reader.
    ///
    /// This detaches the viewer; it does not close the terminal process.
    pub fn shutdown(&self) -> Result<()> {
        self.shutdown.store(true, Ordering::SeqCst);
        match self.stream.shutdown(Shutdown::Both) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotConnected => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn send(&mut self, request: u64, msg: ClientMsg, operation: &str) -> Result<()> {
        validate_request(request)?;
        ensure!(
            !self.shutdown.load(Ordering::SeqCst),
            "attached connection is shut down"
        );
        send_message_before(
            &mut self.stream,
            &msg,
            Some(request),
            deadline_after(self.operation_timeout),
            &format!("sending {operation} request {request}"),
        )
        .with_context(|| {
            format!("{operation} request {request} outcome uncertain; do not retry automatically")
        })
    }
}

fn connect_verified(
    socket: &Path,
    expected_pid: u32,
    deadline: Instant,
) -> Result<(UnixStream, Vec<ottiri_protocol::msg::TerminalInfo>)> {
    ensure!(expected_pid != 0, "expected Host PID must be positive");
    let mut stream = connect_unix_before(socket, deadline)
        .with_context(|| format!("connecting local Host socket {}", socket.display()))?;
    verify_peer(&stream, expected_pid)?;

    let hello = Hello {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: vec![cap::TERM.into(), cap::TERM_SIZE_DESKTOP.into()],
        build: None,
    };
    send_message_before(
        &mut stream,
        &ClientMsg::Hello(hello),
        None,
        deadline,
        "sending Host hello",
    )?;

    let mut peer = None;
    let mut listed = None;
    while peer.is_none() || listed.is_none() {
        let waiting_for = match (peer.is_some(), listed.is_some()) {
            (false, false) => "waiting for Host hello and terminal list",
            (false, true) => "waiting for Host hello",
            (true, false) => "waiting for Host terminal list",
            (true, true) => unreachable!(),
        };
        match read_message_before(&mut stream, deadline, waiting_for)? {
            Incoming::Message(ServerMsg::Hello(hello)) => {
                ensure!(peer.is_none(), "Host sent hello twice");
                negotiate(PROTOCOL, hello.protocol)?;
                for capability in [cap::TERM, cap::TERM_SIZE_DESKTOP] {
                    ensure!(
                        hello.capabilities.iter().any(|item| item == capability),
                        "Host lacks required capability {capability}"
                    );
                }
                peer = Some(hello);
            }
            Incoming::Message(ServerMsg::Terminals { list }) => listed = Some(list),
            Incoming::Message(ServerMsg::Error { code, message }) => {
                bail!("Host {code}: {message}")
            }
            Incoming::Output { .. } => bail!("unexpected terminal output during hello"),
            Incoming::Message(_) | Incoming::Unknown => {}
        }
    }
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    Ok((stream, listed.expect("checked above")))
}

fn deadline_after(timeout: Duration) -> Instant {
    Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now)
}

fn timeout_error(operation: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, format!("{operation} timed out"))
}

fn remaining(deadline: Instant, operation: &str) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| timeout_error(operation))
}

fn connect_unix_before(socket: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let path = socket.as_os_str().as_bytes();
    if path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unix socket path contains NUL",
        ));
    }
    let path_capacity = std::mem::size_of::<libc::sockaddr_un>()
        - std::mem::offset_of!(libc::sockaddr_un, sun_path);
    if path.len() + 1 > path_capacity {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unix socket path is too long",
        ));
    }

    'retry: loop {
        remaining(deadline, "Unix socket connect")?;
        // Linux reports EAGAIN rather than EINPROGRESS when an AF_UNIX listen
        // backlog is full. A fresh socket may connect once the listener drains it.
        // SAFETY: socket returns a new descriptor or -1 and takes no pointers.
        let raw = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
            )
        };
        if raw == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw is a newly-owned descriptor after the successful socket call.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: zero is a valid initial representation for sockaddr_un.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        // SAFETY: capacity was checked and both ranges are valid and non-overlapping.
        unsafe {
            std::ptr::copy_nonoverlapping(
                path.as_ptr().cast::<libc::c_char>(),
                address.sun_path.as_mut_ptr(),
                path.len(),
            );
        }
        let address_len =
            (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1) as libc::socklen_t;
        // SAFETY: address and its exact initialized length remain valid for the call.
        let connected = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                address_len,
            )
        };
        if connected == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EAGAIN) {
                drop(fd);
                let wait = remaining(deadline, "Unix socket connect")?;
                std::thread::sleep(wait.min(Duration::from_millis(10)));
                continue 'retry;
            }
            let pending = matches!(
                error.raw_os_error(),
                Some(libc::EINPROGRESS | libc::EALREADY)
            );
            if !pending {
                return Err(error);
            }
            loop {
                let wait = remaining(deadline, "Unix socket connect")?;
                let millis = wait.as_millis().clamp(1, i32::MAX as u128) as i32;
                let mut poll_fd = libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: poll_fd points to one initialized pollfd for the call.
                let result = unsafe { libc::poll(&mut poll_fd, 1, millis) };
                if result == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Unix socket connect timed out",
                    ));
                }
                if result == -1 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                let mut socket_error: libc::c_int = 0;
                let mut error_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                // SAFETY: socket_error and error_len are valid writable output arguments.
                let result = unsafe {
                    libc::getsockopt(
                        fd.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_ERROR,
                        (&mut socket_error as *mut libc::c_int).cast(),
                        &mut error_len,
                    )
                };
                if result == -1 {
                    return Err(io::Error::last_os_error());
                }
                if socket_error != 0 {
                    return Err(io::Error::from_raw_os_error(socket_error));
                }
                break;
            }
        }
        remaining(deadline, "Unix socket connect")?;

        // SAFETY: F_GETFL and F_SETFL operate on this valid descriptor.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        if flags == -1
            || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) }
                == -1
        {
            return Err(io::Error::last_os_error());
        }
        return Ok(UnixStream::from(fd));
    }
}

fn verify_peer(stream: &UnixStream, expected_pid: u32) -> Result<()> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("reading Host SO_PEERCRED");
    }
    ensure!(
        len as usize == std::mem::size_of::<libc::ucred>(),
        "Host SO_PEERCRED had unexpected length {len}"
    );
    ensure!(
        cred.pid > 0,
        "Host SO_PEERCRED had invalid PID {}",
        cred.pid
    );
    let actual_pid = u32::try_from(cred.pid).context("Host PID does not fit u32")?;
    let effective_uid = unsafe { libc::geteuid() };
    ensure!(
        cred.uid == effective_uid,
        "Host UID {} does not match effective UID {effective_uid}",
        cred.uid
    );
    ensure!(
        actual_pid == expected_pid,
        "Host PID {actual_pid} does not match expected PID {expected_pid}"
    );
    Ok(())
}

fn send_message_before(
    stream: &mut UnixStream,
    msg: &ClientMsg,
    id: Option<u64>,
    deadline: Instant,
    operation: &str,
) -> Result<()> {
    let encoded = encode_msg(msg, id)?;
    let mut writer = DeadlineIo {
        stream,
        deadline,
        operation,
    };
    writer.write_all(&encoded)?;
    Ok(())
}

struct DeadlineIo<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
    operation: &'a str,
}

impl Read for DeadlineIo<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream
            .set_read_timeout(Some(remaining(self.deadline, self.operation)?))?;
        let count = match self.stream.read(buffer) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(timeout_error(self.operation));
            }
            result => result?,
        };
        remaining(self.deadline, self.operation)?;
        Ok(count)
    }
}

impl Write for DeadlineIo<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(remaining(self.deadline, self.operation)?))?;
        let count = match self.stream.write(buffer) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(timeout_error(self.operation));
            }
            result => result?,
        };
        remaining(self.deadline, self.operation)?;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        remaining(self.deadline, self.operation)?;
        self.stream.flush()?;
        remaining(self.deadline, self.operation).map(|_| ())
    }
}

enum Incoming {
    Message(ServerMsg),
    Output { terminal: Uuid, data: Vec<u8> },
    Unknown,
}

fn read_message(stream: &mut UnixStream) -> Result<Incoming> {
    decode_frame(read_frame(stream, MAX_FRAME_LEN)?.context("Host disconnected")?)
}

fn read_message_before(
    stream: &mut UnixStream,
    deadline: Instant,
    operation: &str,
) -> Result<Incoming> {
    let mut reader = DeadlineIo {
        stream,
        deadline,
        operation,
    };
    decode_frame(read_frame(&mut reader, MAX_FRAME_LEN)?.context("Host disconnected")?)
}

fn decode_frame(frame: Frame) -> Result<Incoming> {
    match frame {
        Frame::Json(json) => Ok(Incoming::Message(decode_server(&json)?)),
        Frame::Output { terminal, data } => Ok(Incoming::Output { terminal, data }),
        Frame::Unknown { .. } => Ok(Incoming::Unknown),
    }
}

fn attached_size(value: &Value) -> Result<(u16, u16)> {
    let dimension = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|number| u16::try_from(number).ok())
            .with_context(|| format!("invalid term.attach {name}"))
    };
    let size = (dimension("cols")?, dimension("rows")?);
    check_size(size.0, size.1)?;
    Ok(size)
}

fn validate_request(request: u64) -> Result<()> {
    ensure!(
        request != ATTACH_REQUEST,
        "request ID 0 is reserved; expected 1..=u64::MAX"
    );
    Ok(())
}

fn check_size(cols: u16, rows: u16) -> Result<()> {
    ensure!(
        cols > 0 && rows > 0 && u32::from(cols) * u32::from(rows) <= 1_000_000,
        "invalid grid {cols}x{rows} (expected positive dimensions and at most 1,000,000 cells)"
    );
    Ok(())
}

fn project_sessions(listed: &[ottiri_protocol::msg::TerminalInfo]) -> Vec<Session> {
    listed
        .iter()
        .map(|terminal| Session {
            id: terminal.terminal,
            title: session_title(terminal),
            cwd: terminal.spec.cwd.clone(),
            running: terminal.exit_code.is_none(),
            pid: terminal.pid,
        })
        .collect()
}

fn session_title(terminal: &ottiri_protocol::msg::TerminalInfo) -> String {
    ottiri_protocol::terminal_meta::custom_title(&terminal.meta)
        .or_else(|| terminal.meta.get("title").and_then(Value::as_str))
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .or_else(|| {
            terminal
                .spec
                .shell_command
                .as_deref()
                .and_then(|command| Path::new(command).file_name())
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Terminal".into())
}

#[cfg(test)]
#[path = "lib_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicUsize;
    use std::thread;
    use tempfile::TempDir;

    const TEST_TIMEOUT: Duration = Duration::from_millis(150);

    fn fake_endpoint() -> (TempDir, PathBuf, UnixListener) {
        let root = tempfile::Builder::new()
            .prefix("ottiri-client-deadline-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = root.path().join("host.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        (root, socket, listener)
    }

    fn greeting(include_list: bool) -> Vec<u8> {
        let mut bytes = encode_msg(
            &ServerMsg::Hello(Hello {
                protocol: PROTOCOL,
                version: "test".into(),
                capabilities: vec![cap::TERM.into(), cap::TERM_SIZE_DESKTOP.into()],
                build: None,
            }),
            None,
        )
        .unwrap();
        if include_list {
            bytes.extend(encode_msg(&ServerMsg::Terminals { list: vec![] }, None).unwrap());
        }
        bytes
    }

    fn stalling_client() -> (Client, TempDir, Arc<AtomicUsize>, thread::JoinHandle<()>) {
        let (root, socket, listener) = fake_endpoint();
        let accepts = Arc::new(AtomicUsize::new(0));
        let server_accepts = accepts.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            server_accepts.fetch_add(1, Ordering::SeqCst);
            stream.write_all(&greeting(true)).unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).unwrap();
        });
        let client =
            Client::connect_with_timeout(&socket, std::process::id(), TEST_TIMEOUT).unwrap();
        (client, root, accepts, server)
    }

    fn assert_timed_out(error: &anyhow::Error, operation: &str) {
        let message = format!("{error:#}");
        assert!(message.contains("timed out"), "{operation}: {message}");
        assert!(
            message.contains("do not retry automatically"),
            "{operation}: {message}"
        );
    }

    #[test]
    fn request_ids_and_grid_bounds_are_exact() {
        assert!(validate_request(0).is_err());
        assert!(validate_request(1).is_ok());
        assert!(validate_request(u64::MAX).is_ok());
        assert!(check_size(80, 24).is_ok());
        assert!(check_size(0, 24).is_err());
        assert!(check_size(u16::MAX, u16::MAX).is_err());
    }

    #[test]
    fn accepted_endpoint_that_never_replies_has_absolute_hello_deadline() {
        let (_root, socket, listener) = fake_endpoint();
        let accepts = Arc::new(AtomicUsize::new(0));
        let server_accepts = accepts.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            server_accepts.fetch_add(1, Ordering::SeqCst);
            let mut received = Vec::new();
            stream.read_to_end(&mut received).unwrap();
        });
        let started = Instant::now();
        let error = Client::connect_with_timeout(&socket, std::process::id(), TEST_TIMEOUT)
            .err()
            .expect("silent endpoint must time out");
        assert!(format!("{error:#}").contains("timed out"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn list_open_attach_and_end_stalls_are_bounded_and_not_retried() {
        let (mut open_client, open_root, open_accepts, open_server) = stalling_client();
        let terminal = Uuid::new_v4();
        let error = open_client
            .open_shell(terminal, open_root.path(), Path::new("/bin/sh"))
            .unwrap_err();
        assert_timed_out(&error, "term.open");
        drop(open_client);
        open_server.join().unwrap();
        assert_eq!(open_accepts.load(Ordering::SeqCst), 1);

        let (attach_client, _attach_root, attach_accepts, attach_server) = stalling_client();
        let error = attach_client
            .attach(terminal)
            .err()
            .expect("term.attach must time out");
        assert_timed_out(&error, "term.attach");
        attach_server.join().unwrap();
        assert_eq!(attach_accepts.load(Ordering::SeqCst), 1);

        let (mut end_client, _end_root, end_accepts, end_server) = stalling_client();
        let error = end_client.close(terminal).unwrap_err();
        assert_timed_out(&error, "term.close");
        drop(end_client);
        end_server.join().unwrap();
        assert_eq!(end_accepts.load(Ordering::SeqCst), 1);

        let (root, socket, listener) = fake_endpoint();
        let accepts = Arc::new(AtomicUsize::new(0));
        let server_accepts = accepts.clone();
        let server = thread::spawn(move || {
            let (mut control, _) = listener.accept().unwrap();
            server_accepts.fetch_add(1, Ordering::SeqCst);
            control.write_all(&greeting(true)).unwrap();
            let (mut refresh, _) = listener.accept().unwrap();
            server_accepts.fetch_add(1, Ordering::SeqCst);
            let mut received = Vec::new();
            refresh.read_to_end(&mut received).unwrap();
        });
        let mut client =
            Client::connect_with_timeout(&socket, std::process::id(), TEST_TIMEOUT).unwrap();
        let error = client.list().unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("timed out"), "{message}");
        drop(client);
        server.join().unwrap();
        assert_eq!(accepts.load(Ordering::SeqCst), 2);
        drop(root);
    }

    #[test]
    fn full_unix_backlog_retries_eagain_only_until_deadline() {
        let (_root, socket, _listener) = fake_endpoint();
        let mut queued = Vec::new();
        let started = loop {
            let attempt = Instant::now();
            match connect_unix_before(&socket, attempt + Duration::from_millis(100)) {
                Ok(stream) => queued.push(stream),
                Err(error) if error.kind() == io::ErrorKind::TimedOut => break attempt,
                Err(error) => panic!("filling Unix backlog failed: {error}"),
            }
        };
        assert!(!queued.is_empty());
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn attach_size_requires_valid_u16_dimensions() {
        assert_eq!(
            attached_size(&json!({"cols": 80, "rows": 24})).unwrap(),
            (80, 24)
        );
        for value in [
            json!({"cols": 0, "rows": 24}),
            json!({"cols": 80}),
            json!({"cols": 70000, "rows": 24}),
        ] {
            assert!(attached_size(&value).is_err(), "{value}");
        }
    }
}
