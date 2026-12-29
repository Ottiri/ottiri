//! The Daemon's endpoint: a place that only this user reaches (see `ottiri_platform::local`).

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) use ottiri_platform::local::{accept, bind, remove as remove_endpoint};
pub use ottiri_platform::local::{Listener, Stream};

/// A connected pair, for a connection served in this process.
pub fn pair() -> io::Result<(Stream, Stream)> {
    ottiri_platform::local::pair()
}

/// Connect once to `path`, so a blocked accept returns.
pub(crate) fn wake(path: &Path) {
    let _ = ottiri_platform::local::connect(path, Instant::now() + Duration::from_secs(1));
}
