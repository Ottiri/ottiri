//! Linux and macOS.

pub mod files;
pub mod local;
pub mod process;

/// The name of this computer as the system knows it; empty when it does not tell.
pub fn computer_name() -> String {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is writable for its whole length, and its last byte stays zero.
    let result = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) };
    if result != 0 {
        return String::new();
    }
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

/// The variable that names the home folder of the user.
pub const HOME: &str = "HOME";
