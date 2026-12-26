//! Diagnostics go to stderr as `<rfc3339> <LEVEL> <message>`.

#[doc(hidden)]
pub fn write(level: &str, msg: std::fmt::Arguments<'_>) {
    use std::io::Write;
    // One write per line, so lines from concurrent writers never interleave.
    let line = ottiri_core::log_file::line(level, msg);
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

#[macro_export]
macro_rules! log {
    ($level:literal, $($arg:tt)*) => {
        $crate::log::write($level, format_args!($($arg)*))
    };
}
