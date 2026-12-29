//! What stops `serve` from outside.

#[cfg(unix)]
#[path = "signals/unix.rs"]
mod system;
#[cfg(windows)]
#[path = "signals/windows.rs"]
mod system;

pub use system::{catch_exit_signals, ExitSignals};

use super::StopLatch;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
