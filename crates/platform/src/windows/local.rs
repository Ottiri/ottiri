//! The connection between programs of one user on one computer: a named pipe that only this user
//! can open. Its name is the path that the endpoint has on other systems.

use super::pipe::{self, PIPE_NAME_MAX, PIPE_PREFIX};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub type Stream = pipe::PipeStream;
pub type Listener = pipe::PipeListener;

const OURS: &str = "ottiri-";

/// The longest path of an endpoint, in UTF-16 units.
pub const PATH_MAX: usize = PIPE_NAME_MAX - PIPE_PREFIX.len() - OURS.len();

/// The process at the other end of a connection. A pipe of another user is refused before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer {
    pub pid: u32,
}

impl Peer {
    /// Whether it belongs to the user of this process.
    pub fn is_us(&self) -> bool {
        true
    }
}

/// Who is at the other end. The system tells it, not the other program.
pub fn peer(stream: &Stream) -> io::Result<Peer> {
    let (server, client) = (stream.server_process_id()?, stream.client_process_id()?);
    let pid = if stream.is_server() { client } else { server };
    Ok(Peer { pid })
}

/// Whether `path` can name an endpoint.
pub fn check_path(path: &Path) -> io::Result<()> {
    name(path).map(drop)
}

/// A pipe name holds no backslash, and Windows takes `A` and `a` for the same in both.
fn name(path: &Path) -> io::Result<PathBuf> {
    let wrong = |why: String| io::Error::new(io::ErrorKind::InvalidInput, why);
    let text = path
        .to_str()
        .filter(|it| !it.is_empty() && !it.contains('\0'));
    let text = text.ok_or_else(|| wrong("not an endpoint path".into()))?;
    let size = text.encode_utf16().count();
    if size > PATH_MAX {
        return Err(wrong(format!(
            "endpoint path is {size} characters, the limit is {PATH_MAX}: {text}"
        )));
    }
    Ok(format!("{PIPE_PREFIX}{OURS}{}", text.replace('\\', "/")).into())
}

/// Serve `path` for this user only. `AddrInUse` while another process does.
pub fn bind(path: &Path) -> io::Result<Listener> {
    Listener::bind(&name(path)?)
}

/// The next connection.
pub fn accept(listener: &Listener) -> io::Result<Stream> {
    listener.accept()
}

/// Remove what an ended listener left: a pipe leaves nothing.
pub fn remove(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Two ends of one connection within this process.
pub fn pair() -> io::Result<(Stream, Stream)> {
    pipe::pair()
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
    pipe::connect(&name(path)?, deadline, stop).map_err(|error| match error.kind() {
        io::ErrorKind::Interrupted => io::ErrorKind::ConnectionAborted.into(),
        _ => error,
    })
}

/// Reads and writes that end with `TimedOut` at `until`. The stream itself stays as it is.
pub struct Bounded<'a> {
    pub stream: &'a Stream,
    pub until: Instant,
}

impl Bounded<'_> {
    fn left(&self) -> io::Result<Option<std::time::Duration>> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(left))
    }
}

impl Read for Bounded<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.read_within(buffer, self.left()?)
    }
}

impl Write for Bounded<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.write_within(buffer, self.left()?)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
