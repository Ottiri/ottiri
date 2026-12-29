//! The connection between programs of one user on one computer: a Unix socket.
//!
//! Waiting is done with `poll` and not with socket timeouts. macOS refuses to set a timeout on a
//! socket whose other side has closed, also when its last bytes are still to be read.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub type Stream = std::os::unix::net::UnixStream;
#[cfg(target_os = "macos")]
pub use stream::Stream;
pub type Listener = std::os::unix::net::UnixListener;

/// The longest path of an endpoint, in bytes: 107 on Linux, 103 on macOS.
pub const PATH_MAX: usize = std::mem::size_of::<libc::sockaddr_un>()
    - std::mem::offset_of!(libc::sockaddr_un, sun_path)
    - 1;

/// Between two looks at the deadline and at `stop`, and between tries while the queue of the
/// listener is full: there is nothing to wait on then.
const STEP: Duration = Duration::from_millis(10);

/// The process at the other end of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer {
    pub pid: u32,
    pub uid: u32,
}

impl Peer {
    /// Whether it belongs to the user of this process.
    pub fn is_us(&self) -> bool {
        // SAFETY: geteuid has no conditions.
        self.uid == unsafe { libc::geteuid() }
    }
}

/// Who is at the other end. The system tells it, not the other program.
pub fn peer(stream: &Stream) -> io::Result<Peer> {
    #[cfg(target_os = "linux")]
    {
        let cred: libc::ucred = option(stream, libc::SOL_SOCKET, libc::SO_PEERCRED)?;
        named(cred.pid, cred.uid)
    }
    #[cfg(target_os = "macos")]
    {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: both are writable for the call.
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        named(option(stream, libc::SOL_LOCAL, libc::LOCAL_PEERPID)?, uid)
    }
}

fn named(pid: libc::pid_t, uid: u32) -> io::Result<Peer> {
    match u32::try_from(pid) {
        Ok(pid) if pid > 0 => Ok(Peer { pid, uid }),
        _ => Err(io::Error::other("the system does not name the other side")),
    }
}

/// Read one socket option. `T` is plain data for which zero is valid.
fn option<T>(fd: &impl AsRawFd, level: libc::c_int, name: libc::c_int) -> io::Result<T> {
    // SAFETY: see above; `value` and `size` are writable for the call.
    unsafe {
        let mut value: T = std::mem::zeroed();
        let mut size = std::mem::size_of::<T>() as libc::socklen_t;
        let out = (&raw mut value).cast();
        if libc::getsockopt(fd.as_raw_fd(), level, name, out, &mut size) != 0 {
            return Err(io::Error::last_os_error());
        }
        if size as usize != std::mem::size_of::<T>() {
            return Err(io::Error::other("a socket option of another size"));
        }
        Ok(value)
    }
}

/// Serve `path` for this user only. An endpoint that an ended listener left must be removed
/// before.
pub fn bind(path: &Path) -> io::Result<Listener> {
    use std::os::unix::fs::PermissionsExt;
    check_path(path)?;
    let listener = Listener::bind(path)?;
    let only_us = std::fs::Permissions::from_mode(0o600);
    if let Err(error) = std::fs::set_permissions(path, only_us) {
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(listener)
}

/// The next connection.
#[cfg_attr(target_os = "linux", allow(clippy::useless_conversion))]
pub fn accept(listener: &Listener) -> io::Result<Stream> {
    listener.accept().map(|(stream, _)| stream.into())
}

/// Remove what an ended listener left.
pub fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Two ends of one connection within this process.
#[cfg_attr(target_os = "linux", allow(clippy::useless_conversion))]
pub fn pair() -> io::Result<(Stream, Stream)> {
    std::os::unix::net::UnixStream::pair().map(|(one, other)| (one.into(), other.into()))
}

/// Connect to `path` before `deadline`. `TimedOut` after it.
pub fn connect(path: &Path, deadline: Instant) -> io::Result<Stream> {
    connect_unless(path, deadline, &|| false)
}

/// [`connect`], given up soon after `stop` says so, with `ConnectionAborted`.
pub fn connect_unless(
    path: &Path,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> io::Result<Stream> {
    let (address, size) = address(path)?;
    let go_on = || match () {
        _ if stop() => Err(io::ErrorKind::ConnectionAborted.into()),
        _ => left(deadline),
    };
    loop {
        go_on()?;
        let fd = socket()?;
        // SAFETY: `address` is initialized for `size` bytes.
        let result = unsafe { libc::connect(fd.as_raw_fd(), (&raw const address).cast(), size) };
        if result != 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                // Linux: the queue of the listener is full.
                Some(libc::EAGAIN) => {
                    std::thread::sleep(go_on()?.min(STEP));
                    continue;
                }
                Some(libc::EINPROGRESS | libc::EINTR) => {
                    while !ready(&fd, libc::POLLOUT, go_on()?.min(STEP))? {}
                    let error: libc::c_int = option(&fd, libc::SOL_SOCKET, libc::SO_ERROR)?;
                    if error != 0 {
                        return Err(io::Error::from_raw_os_error(error));
                    }
                }
                _ => return Err(error),
            }
        }
        let stream = Stream::from(fd);
        stream.set_nonblocking(false)?;
        return Ok(stream);
    }
}

/// Whether `path` can name an endpoint.
pub fn check_path(path: &Path) -> io::Result<()> {
    let bytes = path.as_os_str().as_bytes();
    let wrong = |why: String| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    if bytes.is_empty() || bytes.contains(&0) {
        return wrong("not a socket path".into());
    }
    if bytes.len() > PATH_MAX {
        return wrong(format!(
            "socket path is {} bytes, the limit is {PATH_MAX}: {}",
            bytes.len(),
            path.display()
        ));
    }
    Ok(())
}

fn address(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    check_path(path)?;
    // SAFETY: zero is valid for sockaddr_un.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let size = std::mem::size_of_val(&address);
    #[cfg(target_os = "macos")]
    {
        address.sun_len = size as u8;
    }
    for (to, from) in address.sun_path.iter_mut().zip(path.as_os_str().as_bytes()) {
        *to = *from as libc::c_char;
    }
    Ok((address, size as libc::socklen_t))
}

/// A socket that no program we start inherits, and whose `connect` does not wait.
fn socket() -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    #[cfg(target_os = "macos")]
    let kind = libc::SOCK_STREAM;
    // SAFETY: no pointers. A new descriptor is ours alone.
    let fd = unsafe {
        let fd = libc::socket(libc::AF_UNIX, kind, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    #[cfg(target_os = "macos")]
    // SAFETY: calls on our own descriptor.
    unsafe {
        let on: libc::c_int = 1;
        let size = std::mem::size_of_val(&on) as libc::socklen_t;
        if libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) < 0
            || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) < 0
            || libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&raw const on).cast(),
                size,
            ) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(fd)
}

fn left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(left)
}

/// Wait at most `time` until `fd` is ready for `events`. The end of the other side counts.
fn ready(fd: &impl AsRawFd, events: libc::c_short, time: Duration) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    };
    let time = time.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
    // SAFETY: one initialized pollfd.
    match unsafe { libc::poll(&mut poll, 1, time) } {
        0 => Ok(false),
        1.. => Ok(true),
        _ => match io::Error::last_os_error() {
            error if error.kind() == io::ErrorKind::Interrupted => Ok(false),
            error => Err(error),
        },
    }
}

/// A socket that waits with `poll` and only then reads. A read of macOS that waits by itself
/// can miss a `shutdown` at that moment, on either side, and then waits forever: with a timeout
/// too, and whatever is shut down after it.
#[cfg(target_os = "macos")]
mod stream {
    use std::io::{self, Read, Write};
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[derive(Debug)]
    pub struct Stream {
        socket: UnixStream,
        /// How long a read waits, in ms, for all clones as with a socket. 0: as long as it takes.
        /// The socket itself refuses a timeout once the other side has closed.
        patience: Arc<AtomicU64>,
    }

    impl Stream {
        pub fn try_clone(&self) -> io::Result<Self> {
            Ok(Self {
                socket: self.socket.try_clone()?,
                patience: self.patience.clone(),
            })
        }

        pub fn set_read_timeout(&self, time: Option<Duration>) -> io::Result<()> {
            let ms = match time {
                None => 0,
                Some(Duration::ZERO) => return Err(io::ErrorKind::InvalidInput.into()),
                Some(time) => time.as_millis().clamp(1, i32::MAX as u128) as u64,
            };
            self.patience.store(ms, Ordering::Relaxed);
            Ok(())
        }
    }

    /// What does not read is as it is with the socket.
    impl std::ops::Deref for Stream {
        type Target = UnixStream;
        fn deref(&self) -> &UnixStream {
            &self.socket
        }
    }

    impl Read for &Stream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let time = match self.patience.load(Ordering::Relaxed) {
                0 => -1,
                ms => ms as libc::c_int,
            };
            loop {
                let mut poll = libc::pollfd {
                    fd: self.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one initialized pollfd.
                match unsafe { libc::poll(&mut poll, 1, time) } {
                    0 => return Err(io::ErrorKind::WouldBlock.into()),
                    1.. => {}
                    _ => return Err(io::Error::last_os_error()),
                }
                let (at, size) = (buffer.as_mut_ptr().cast(), buffer.len());
                // SAFETY: `at` is writable for `size` bytes.
                let count = unsafe { libc::recv(self.as_raw_fd(), at, size, libc::MSG_DONTWAIT) };
                if let Ok(count) = usize::try_from(count) {
                    return Ok(count);
                }
                let error = io::Error::last_os_error();
                // Another clone was faster.
                if error.kind() != io::ErrorKind::WouldBlock {
                    return Err(error);
                }
            }
        }
    }

    impl Read for Stream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            (&*self).read(buffer)
        }
    }

    impl Write for &Stream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            (&self.socket).write(buffer)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Write for Stream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            (&self.socket).write(buffer)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl From<UnixStream> for Stream {
        fn from(socket: UnixStream) -> Self {
            Self {
                socket,
                patience: Arc::default(),
            }
        }
    }

    impl From<OwnedFd> for Stream {
        fn from(fd: OwnedFd) -> Self {
            UnixStream::from(fd).into()
        }
    }

    impl AsRawFd for Stream {
        fn as_raw_fd(&self) -> RawFd {
            self.socket.as_raw_fd()
        }
    }

    impl AsFd for Stream {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.socket.as_fd()
        }
    }
}

/// Reads and writes that end with `TimedOut` at `until`. The stream itself stays as it is.
pub struct Bounded<'a> {
    pub stream: &'a Stream,
    pub until: Instant,
}

impl Bounded<'_> {
    fn go(
        &self,
        events: libc::c_short,
        call: impl Fn(libc::c_int) -> libc::ssize_t,
    ) -> io::Result<usize> {
        loop {
            while !ready(self.stream, events, left(self.until)?)? {}
            if let Ok(count) = usize::try_from(call(self.stream.as_raw_fd())) {
                return Ok(count);
            }
            let error = io::Error::last_os_error();
            // Another clone of the stream was faster, or the buffer has too little room.
            if !matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) {
                return Err(error);
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

impl Read for Bounded<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let (at, size) = (buffer.as_mut_ptr(), buffer.len());
        // SAFETY: `at` is writable for `size` bytes for as long as `buffer` is borrowed.
        self.go(libc::POLLIN, |fd| unsafe {
            libc::recv(fd, at.cast(), size, libc::MSG_DONTWAIT)
        })
    }
}

impl Write for Bounded<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        // SAFETY: `buffer` is readable for its length.
        #[cfg(target_os = "linux")]
        return self.go(libc::POLLOUT, |fd| unsafe {
            let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
            libc::send(fd, buffer.as_ptr().cast(), buffer.len(), flags)
        });
        // macOS ignores MSG_DONTWAIT here and waits for room for the whole buffer. It takes no
        // timeout once the other side has closed, and then nobody reads this either.
        #[cfg(target_os = "macos")]
        {
            let gone = |_| io::Error::from(io::ErrorKind::BrokenPipe);
            let before = self.stream.write_timeout()?;
            let left = left(self.until)?;
            self.stream.set_write_timeout(Some(left)).map_err(gone)?;
            let written = (&mut &*self.stream).write(buffer);
            let _ = self.stream.set_write_timeout(before);
            written.map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock => io::ErrorKind::TimedOut.into(),
                _ => error,
            })
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
