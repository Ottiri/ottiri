//! The pseudo terminal of a Terminal and the program in it, the same on every system.

#[cfg(unix)]
#[path = "pty/unix.rs"]
mod system;
#[cfg(windows)]
#[path = "pty/windows.rs"]
mod system;

pub(super) use system::{start, write_now, Child, Direct, Master, CLOSING_HANGS_UP};

use super::orphans::Group;
use std::io::{Read, Write};

/// A program that runs in a new pseudo terminal.
pub(super) struct Running {
    pub child: Child,
    pub master: Master,
    /// What ends the program with everything that it started.
    pub group: Option<Group>,
}

/// The two directions of a pseudo terminal.
pub(super) struct Ends {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    /// For a write that must not wait, when the system has one.
    pub direct: Option<Direct>,
}
