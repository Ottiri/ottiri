//! An Ottiri build is a folder with a window (`ottiri`) and a Host (`ottirid`), or on a
//! computer without a screen only the Host. This crate finds the builds beside the running
//! one, fetches newer ones, and moves a profile between them. The window and the Host both
//! use it.
pub mod ask;
pub mod change;
pub mod feed;
pub mod place;
pub mod startup;

/// The programs of a build. The Host comes first: a build is nothing without it.
pub const PROGRAMS: [&str; 2] = ["ottirid", "ottiri"];
/// The kind of computer this program was built for, as the feed names it.
pub const PLATFORM: &str = if cfg!(target_arch = "x86_64") {
    "linux-x86_64"
} else if cfg!(target_arch = "aarch64") {
    "linux-aarch64"
} else {
    "unknown"
};
