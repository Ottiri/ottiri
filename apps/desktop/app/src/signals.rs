//! A logout, a shutdown and `kill` close the window as a person does, so that drafts are kept.
use std::{
    process,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(unix)]
#[path = "signals/unix.rs"]
mod system;
#[cfg(windows)]
#[path = "signals/windows.rs"]
mod system;
pub use system::take;

static LEAVE: OnceLock<fn()> = OnceLock::new();
static ASKED: AtomicBool = AtomicBool::new(false);

/// Close the window, or end with `code` when that is not possible.
fn leave(code: i32) {
    match LEAVE.get() {
        Some(leave) if !ASKED.swap(true, Ordering::SeqCst) => leave(),
        // No window yet, or one that does not answer.
        _ => process::exit(code),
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
