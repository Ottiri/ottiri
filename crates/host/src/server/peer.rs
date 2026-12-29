//! Who is at the other end of a local-socket connection.

use super::transport::Stream;
use ottiri_platform::local::Peer;

/// The peer process of a local-socket connection, if the system names it.
pub(crate) fn peer(sock: &Stream) -> Option<Peer> {
    ottiri_platform::local::peer(sock).ok()
}

/// The pid of the process at the other end of a local-socket connection, whatever it is.
pub(crate) fn peer_pid(sock: &Stream) -> Option<u32> {
    peer(sock).map(|peer| peer.pid)
}
