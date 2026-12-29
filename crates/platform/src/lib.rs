//! What differs by operating system, behind one interface. The crates above do not ask which
//! system they run on for these.
//!
//! - `files`: what the standard library has no call for.
//! - `local`: the connection between programs of one user on one computer.
//! - `process`: facts about running processes.

#[cfg(unix)]
#[path = "unix/mod.rs"]
mod system;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod system;

pub use system::*;

#[cfg(test)]
mod tests;
