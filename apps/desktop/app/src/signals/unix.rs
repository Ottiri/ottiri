//! They have a handler and are not blocked: programs started from here would inherit a blocked
//! signal and could not be ended. A handler does not outlive exec.
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{IntoRawFd, OwnedFd},
    sync::atomic::{AtomicI32, Ordering},
    thread,
};

static PIPE: AtomicI32 = AtomicI32::new(-1);

fn errno() -> *mut libc::c_int {
    // SAFETY: gives the address of this thread's own errno.
    unsafe {
        #[cfg(target_os = "linux")]
        return libc::__errno_location();
        #[cfg(target_os = "macos")]
        return libc::__error();
    }
}

extern "C" fn caught(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: only calls that are allowed in a handler. errno is put back for the code below it.
    unsafe {
        let before = *errno();
        libc::write(PIPE.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
        *errno() = before;
    }
}

/// Take the signals over.
pub fn take() -> io::Result<()> {
    let (read, write) = io::pipe()?;
    PIPE.store(OwnedFd::from(write).into_raw_fd(), Ordering::Relaxed);
    let mut pipe = File::from(OwnedFd::from(read));
    let listen = move || {
        let mut signal = [0];
        while pipe.read_exact(&mut signal).is_ok() {
            super::leave(128 + i32::from(signal[0]));
        }
    };
    thread::Builder::new()
        .name("signals".into())
        .spawn(listen)?;
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: a zeroed action is valid, and the handler does only what a handler may.
        unsafe {
            // One that is ignored stays so: that is how nohup and a shell's `&` ask for it.
            let mut before: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut before);
            if before.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = caught as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}
