//! An Ottiri build is a folder with a window (`ottiri`) and a Host (`ottirid`), or on a
//! computer without a screen only the Host. This crate finds the builds beside the running
//! one, fetches newer ones, and moves a profile between them. The window and the Host both
//! use it.
pub mod ask;
pub mod change;
pub mod feed;
pub mod place;
pub mod startup;

/// The program names of the Host and the window.
pub const HOST: &str = if cfg!(windows) {
    "ottirid.exe"
} else {
    "ottirid"
};
pub const WINDOW: &str = if cfg!(windows) {
    "ottiri.exe"
} else {
    "ottiri"
};
/// The programs of a build. The Host comes first: a build is nothing without it.
pub const PROGRAMS: [&str; 2] = [HOST, WINDOW];
/// The kind of computer this program was built for, as the feed names it.
pub const PLATFORM: &str = match (cfg!(target_arch = "x86_64"), cfg!(target_arch = "aarch64")) {
    (true, _) if cfg!(target_os = "linux") => "linux-x86_64",
    (_, true) if cfg!(target_os = "linux") => "linux-aarch64",
    (true, _) if cfg!(target_os = "macos") => "macos-x86_64",
    (_, true) if cfg!(target_os = "macos") => "macos-aarch64",
    (true, _) if cfg!(windows) => "windows-x86_64",
    (_, true) if cfg!(windows) => "windows-aarch64",
    _ => "unknown",
};
