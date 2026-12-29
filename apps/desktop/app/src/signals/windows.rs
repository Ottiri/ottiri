//! There are no signals: another program of this user asks with an event.
use ottiri_platform::process::StopRequest;
use std::{io, thread};

/// Listen for it.
pub fn take() -> io::Result<()> {
    let request = StopRequest::listen()?;
    let listen = move || {
        loop {
            request.wait();
            super::leave(1);
        }
    };
    let listening = thread::Builder::new().name("signals".into());
    listening.spawn(listen).map(drop)
}
