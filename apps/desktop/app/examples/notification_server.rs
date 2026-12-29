//! Stands in for the desktop's notification service in tests/attention.py: writes every call to
//! the file LOG as one JSON line, and clicks a notification when its number appears in CLICK.
#[cfg(target_os = "linux")]
#[path = "notification_server/linux.rs"]
mod linux;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    return linux::run();
    #[cfg(not(target_os = "linux"))]
    Err("only Linux has this service".into())
}
