//! What stops `serve` from outside: SIGTERM, SIGINT or SIGHUP.
//!
//! The signals have a handler and are not blocked: programs that the Host starts would inherit a
//! blocked signal and could not be ended with it. A handler does not outlive exec.

use super::StopLatch;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

static PIPE: AtomicI32 = AtomicI32::new(-1);
static OWNER: AtomicI32 = AtomicI32::new(0);

/// The exit signals of this process, taken over by [`catch_exit_signals`].
pub struct ExitSignals(File);

impl ExitSignals {
    fn wait(&mut self) -> i32 {
        let mut signal = [0];
        // The other end stays open as long as the process lives.
        while self.0.read_exact(&mut signal).is_err() {
            std::thread::park();
        }
        signal[0].into()
    }
}

fn errno() -> *mut libc::c_int {
    // SAFETY: gives the address of this thread's own errno.
    unsafe {
        #[cfg(target_os = "linux")]
        return libc::__errno_location();
        #[cfg(not(target_os = "linux"))]
        return libc::__error();
    }
}

extern "C" fn caught(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: only calls that are allowed in a handler. errno is put back for the code below it.
    unsafe {
        // A child between fork and exec still has the handler, and the Host's pipe.
        if libc::getpid() != OWNER.load(Ordering::Relaxed) {
            libc::_exit(128 + signal);
        }
        let before = *errno();
        libc::write(PIPE.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
        *errno() = before;
    }
}

/// Take SIGTERM, SIGINT and SIGHUP over, once in a process. One that comes before somebody
/// watches is kept.
pub fn catch_exit_signals() -> io::Result<ExitSignals> {
    let (read, write) = io::pipe()?;
    // SAFETY: getpid has no conditions.
    OWNER.store(unsafe { libc::getpid() }, Ordering::Relaxed);
    PIPE.store(OwnedFd::from(write).into_raw_fd(), Ordering::Relaxed);
    // SAFETY: a zeroed set and a zeroed action are valid, and the handler does only what a
    // handler may.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, signal);
            let mut before: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut before);
            // Ignored stays ignored: that is how nohup and a shell's `&` ask for it. SIGTERM
            // must always end a Host.
            if signal != libc::SIGTERM && before.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = caught as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // An older Host that starts this one, for an update, passes its blocked signals on.
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
    }
    Ok(ExitSignals(File::from(OwnedFd::from(read))))
}

/// Fire `stop` on each of `signals`, from a thread of its own.
pub fn watch_exit_signals(mut signals: ExitSignals, stop: Arc<StopLatch>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || loop {
            let sig = signals.wait();
            crate::log!("INFO", "signal {sig}: shutting down");
            super::host_update::stopped();
            stop.trigger();
        })?;
    Ok(())
}

/// Command lifetime cancellation only; no process-global logger or Daemon is started.
pub fn watch_pair_signals(mut signals: ExitSignals, cancel: Arc<AtomicBool>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("pair-signals".into())
        .spawn(move || loop {
            signals.wait();
            cancel.store(true, Ordering::Release);
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    #[test]
    fn a_program_of_the_host_ends_on_each_signal_and_the_host_hears_its_own() {
        const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
        // As an older Host starts a newer one.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in SIGNALS {
                libc::sigaddset(&mut set, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        let mut signals = catch_exit_signals().unwrap();
        for signal in SIGNALS {
            let mut child = Command::new("sleep").arg("20").spawn().unwrap();
            unsafe { libc::kill(child.id() as i32, signal) };
            assert_eq!(child.wait().unwrap().signal(), Some(signal));
            unsafe { libc::raise(signal) };
            assert_eq!(signals.wait(), signal);
        }
        for signal in SIGNALS {
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
    }
}
