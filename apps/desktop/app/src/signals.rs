//! A logout, a shutdown and `kill` close the window as a person does, so that drafts are kept.
//!
//! The signals have a handler and are not blocked: programs started from here would inherit a
//! blocked signal and could not be ended. A handler does not outlive exec.
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{FromRawFd, IntoRawFd, OwnedFd},
    process,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
};

static LEAVE: OnceLock<fn()> = OnceLock::new();
static ASKED: AtomicBool = AtomicBool::new(false);
static PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn caught(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: only calls that are allowed in a handler. errno is put back for the code below it.
    unsafe {
        let errno = *libc::__errno_location();
        libc::write(PIPE.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
        *libc::__errno_location() = errno;
    }
}

/// Take the signals over.
pub fn take() -> io::Result<()> {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for both.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both were just opened and belong to nobody else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    PIPE.store(write.into_raw_fd(), Ordering::Relaxed);
    thread::Builder::new()
        .name("signals".into())
        .spawn(move || listen(File::from(read)))?;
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

fn listen(mut pipe: File) {
    let mut signal = [0];
    while pipe.read_exact(&mut signal).is_ok() {
        match LEAVE.get() {
            Some(leave) if !ASKED.swap(true, Ordering::SeqCst) => leave(),
            // No window yet, or one that does not answer.
            _ => process::exit(128 + i32::from(signal[0])),
        }
    }
}

/// The window can be closed with `leave` from now on.
pub fn ready(leave: fn()) {
    let _ = LEAVE.set(leave);
}

/// Whether a signal ended the window.
pub fn asked() -> bool {
    ASKED.load(Ordering::SeqCst)
}
