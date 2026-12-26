//! What stops `serve` from outside: SIGTERM, SIGINT or SIGHUP.

use super::StopLatch;
use std::io;
use std::sync::Arc;

/// Fire `stop` on SIGTERM, SIGINT or SIGHUP, from a thread of its own. The caller must have
/// blocked those signals (see [`block_exit_signals`]) before starting any thread.
pub fn watch_exit_signals(stop: Arc<StopLatch>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || loop {
            let sig = wait_exit_signal();
            crate::log!("INFO", "signal {sig}: shutting down");
            super::host_update::stopped();
            stop.trigger();
        })?;
    Ok(())
}

/// Command lifetime cancellation only; no process-global logger or Daemon is started.
pub fn watch_pair_signals(cancel: Arc<std::sync::atomic::AtomicBool>) -> io::Result<()> {
    std::thread::Builder::new()
        .name("pair-signals".into())
        .spawn(move || {
            let _ = wait_exit_signal();
            cancel.store(true, std::sync::atomic::Ordering::Release);
        })?;
    Ok(())
}

fn exit_signal_set() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        set
    }
}

/// Block the exit signals in this thread and every thread it spawns afterwards, so only the
/// `sigwait` thread sees them. Children get a clean mask: std and portable-pty reset it.
pub fn block_exit_signals() {
    let set = exit_signal_set();
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

fn wait_exit_signal() -> i32 {
    let set = exit_signal_set();
    let mut sig: libc::c_int = 0;
    loop {
        if unsafe { libc::sigwait(&set, &mut sig) } == 0 {
            return sig;
        }
    }
}
