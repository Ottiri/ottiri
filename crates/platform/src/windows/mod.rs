//! Windows.

pub mod console;
pub mod files;
pub mod job;
pub mod local;
pub mod pipe;
pub mod process;
pub mod window;

/// The name of this computer as the system knows it; empty when it does not tell.
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// The variable that names the home folder of the user.
pub const HOME: &str = "USERPROFILE";
