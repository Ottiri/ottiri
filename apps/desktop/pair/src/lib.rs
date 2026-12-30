//! An Ottiri build is a folder with a window (`ottiri`) and a Host (`ottirid`), or on a
//! computer without a screen only the Host. This crate finds the builds beside the running
//! one, fetches newer ones, and moves a profile between them. The window and the Host both
//! use it.
pub mod app;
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
/// The files of a build. The Host comes first: a build is nothing without it. On Windows
/// Microsoft's console lies beside it, else a Terminal gets the older one of the system.
pub const PROGRAMS: &[&str] = if cfg!(windows) {
    &[HOST, WINDOW, "conpty.dll", "OpenConsole.exe"]
} else if cfg!(target_os = "macos") {
    &[
        HOST,
        WINDOW,
        app::PARTS[0].0,
        app::PARTS[1].0,
        app::PARTS[2].0,
    ]
} else {
    &[HOST, WINDOW]
};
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
