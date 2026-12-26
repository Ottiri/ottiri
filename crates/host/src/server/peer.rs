//! Who is at the other end of a local-socket connection.

use super::transport::Stream;

/// The peer process of a local-socket connection: its pid and uid (`SO_PEERCRED`).
pub(crate) fn peer_cred(sock: &Stream) -> Option<(i32, u32)> {
    use std::os::unix::io::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (r == 0 && cred.pid > 0).then_some((cred.pid, cred.uid))
}

/// The pid of the process at the other end of a local-socket connection, whatever it is.
pub(crate) fn peer_pid(sock: &Stream) -> Option<u32> {
    peer_cred(sock).and_then(|(p, _)| u32::try_from(p).ok())
}
