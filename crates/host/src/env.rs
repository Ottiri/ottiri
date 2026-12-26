//! The terminal type every Terminal inherits. Runs once at the start of `serve`, before any
//! thread that reads the environment exists: a Terminal copies the process environment.

/// Give this process a usable terminal type.
pub fn prepare() {
    let term = std::env::var_os("TERM");
    if term.is_none() || term.as_deref() == Some("dumb".as_ref()) {
        std::env::set_var("TERM", "xterm-256color");
    }
    if std::env::var_os("COLORTERM").is_none() {
        std::env::set_var("COLORTERM", "truecolor");
    }
}
