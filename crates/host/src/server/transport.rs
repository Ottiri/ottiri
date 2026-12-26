//! The Daemon's endpoint: a Unix socket (0600).

use std::io;
use std::path::Path;

pub type Stream = std::os::unix::net::UnixStream;
pub type Listener = std::os::unix::net::UnixListener;

/// Listen on `path`: the socket file is made 0600 (removed again if that fails); the
/// caller removed a stale one.
pub(crate) fn bind(path: &Path) -> io::Result<Listener> {
    {
        use std::os::unix::fs::PermissionsExt;
        let l = Listener::bind(path)?;
        if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(l)
    }
}

/// The next connection.
pub(crate) fn accept(l: &Listener) -> io::Result<Stream> {
    l.accept().map(|(s, _)| s)
}

/// A connected pair, for a connection served in this process.
pub fn pair() -> io::Result<(Stream, Stream)> {
    Stream::pair()
}

/// Connect once to `path`, so a blocked accept returns.
pub(crate) fn wake(path: &Path) {
    let _ = Stream::connect(path);
}

/// Remove a socket file. A pipe has none: it is gone with the last handle.
pub(crate) fn remove_endpoint(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    Ok(())
}
