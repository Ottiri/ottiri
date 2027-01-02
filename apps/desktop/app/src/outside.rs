//! What the window exchanges with the rest of the desktop: links, notifications, the mouse
//! selection and images from the clipboard.
use crate::clipboard::{self, Found};
use anyhow::{Context, Result, ensure};
use arboard::{Clipboard, ImageData};
#[cfg(target_os = "linux")]
use arboard::{GetExtLinux, LinuxClipboardKind, SetExtLinux};
use ottiri_protocol::link::checked_url;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::{
    ffi::OsStr,
    path::Path,
    sync::{
        Arc,
        mpsc::{Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// The Host's own limit for a dropped file.
const IMAGE_LIMIT: usize = 25 * 1024 * 1024;

/// Open a web link in the browser of this desktop. Anything else is refused: the link comes
/// from a program in a session, possibly on another computer.
pub fn open_link(url: &str) -> Result<()> {
    let url = checked_url(url).map_err(anyhow::Error::msg)?;
    desktop_open(url.as_ref())
}

/// How many pages programs may open. A loop must not fill the browser.
#[derive(Default)]
pub struct Limiter(Vec<Instant>);

impl Limiter {
    pub fn admit(&mut self, now: Instant) -> bool {
        self.0.retain(|at| now - *at < Duration::from_secs(10));
        let admitted = self.0.len() < 5;
        if admitted {
            self.0.push(now);
        }
        admitted
    }
}

/// Notices what makes a new try to connect worthwhile: the end of a sleep, or another network.
pub struct Surroundings {
    clock: Instant,
    wall: SystemTime,
    way: String,
}

/// The way out of this computer: the address that it would send from. Nothing is sent.
#[cfg(not(target_os = "linux"))]
fn ways() -> String {
    let way = || {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
        socket.connect("192.0.2.1:9")?;
        socket.local_addr()
    };
    way().map_or_else(|_| String::new(), |it| it.ip().to_string())
}

/// The ways out of this computer: interface and gateway of each default route.
#[cfg(target_os = "linux")]
fn ways() -> String {
    let table = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    let fields = table
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>());
    let routes = fields.filter(|field| field.get(1) == Some(&"00000000"));
    routes
        .map(|field| format!("{} {}\n", field[0], field.get(2).unwrap_or(&"")))
        .collect()
}

impl Surroundings {
    pub fn new() -> Self {
        Self {
            clock: Instant::now(),
            wall: SystemTime::now(),
            way: ways(),
        }
    }

    pub fn changed(&mut self) -> bool {
        let now = Self::new();
        let slept = now.after_sleep(self);
        let moved = !now.way.is_empty() && now.way != self.way;
        *self = now;
        slept || moved
    }

    /// The clock of this process stands still while the computer sleeps.
    fn after_sleep(&self, before: &Self) -> bool {
        let wall = self.wall.duration_since(before.wall).unwrap_or_default();
        wall > self.clock - before.clock + Duration::from_secs(10)
    }
}

/// A file that says how to start a program. The desktop may start it instead of showing it.
#[cfg(target_os = "linux")]
pub fn is_starter(path: &Path) -> bool {
    path.extension()
        .is_some_and(|end| end.eq_ignore_ascii_case("desktop"))
}

/// A file that `open` would start, or that says what to start.
#[cfg(target_os = "macos")]
pub fn is_starter(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    const ENDS: [&str; 13] = [
        "app",
        "command",
        "tool",
        "terminal",
        "workflow",
        "action",
        "scpt",
        "applescript",
        "pkg",
        "mpkg",
        "fileloc",
        "inetloc",
        "prefpane",
    ];
    let end = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    ENDS.iter().any(|it| it.eq_ignore_ascii_case(end))
        || path
            .metadata()
            .is_ok_and(|it| it.is_file() && it.permissions().mode() & 0o111 != 0)
}

/// A file that Windows would start, or that says what to start.
#[cfg(windows)]
pub fn is_starter(path: &Path) -> bool {
    // Git and the languages bring the ones for sh, pl and rb.
    const ENDS: [&str; 43] = [
        "appinstaller",
        "application",
        "appref-ms",
        "appx",
        "appxbundle",
        "bat",
        "chm",
        "cmd",
        "com",
        "cpl",
        "diagcab",
        "exe",
        "gadget",
        "hta",
        "inf",
        "iso",
        "jar",
        "js",
        "jse",
        "library-ms",
        "lnk",
        "msc",
        "msi",
        "msix",
        "msixbundle",
        "msp",
        "pif",
        "pl",
        "ps1",
        "py",
        "pyw",
        "rb",
        "reg",
        "scf",
        "scr",
        "search-ms",
        "settingcontent-ms",
        "sh",
        "url",
        "vbe",
        "vbs",
        "wsf",
        "wsh",
    ];
    let end = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    ENDS.iter().any(|it| it.eq_ignore_ascii_case(end))
}

/// Open a file of this computer in the program the desktop has for it.
pub fn open_file(path: &Path) -> Result<()> {
    let path = ottiri_platform::files::canonical(path)?;
    ensure!(
        !is_starter(&path),
        "this file starts a program; look at its text here"
    );
    desktop_open(path.as_os_str())
}

#[cfg(windows)]
fn desktop_open(what: &OsStr) -> Result<()> {
    ottiri_platform::process::open_in_desktop(what).context("Windows does not open it")
}

#[cfg(unix)]
fn desktop_open(what: &OsStr) -> Result<()> {
    let opener = match cfg!(target_os = "macos") {
        true => "/usr/bin/open",
        false => "xdg-open",
    };
    let mut command = Command::new(opener);
    command.arg(what).stdin(Stdio::null()).stdout(Stdio::null());
    if std::env::var_os("OTTIRI_BROWSER_ID").is_some() {
        // This window was started inside a session. That BROWSER would ask this window again.
        command
            .env_remove("BROWSER")
            .env_remove("OTTIRI_BROWSER_ID");
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("Cannot start {opener}"))?;
    thread::spawn(move || child.wait());
    Ok(())
}

/// Gets `None` while the desktop offers no clipboard to this window.
type Job = Box<dyn FnOnce(Option<&mut Clipboard>) + Send>;

use crate::attention::Subject;
type Clicked = Arc<dyn Fn(Subject) + Send + Sync>;

/// A notification of this desktop. The texts may hold anything.
pub struct Text {
    pub title: String,
    pub body: String,
    /// It comes with a sound.
    pub sounds: bool,
}

#[cfg(target_os = "linux")]
#[path = "notices.rs"]
mod notices;
#[cfg(target_os = "macos")]
#[path = "notices_macos.rs"]
mod notices;
#[cfg(windows)]
#[path = "notices_windows.rs"]
mod notices;
pub use notices::Notices;

/// The clipboard on its own thread. Reading waits for the program that owns the content, and
/// that can be this one.
pub struct Outside(
    Sender<Job>,
    /// What the mouse selected, where the system keeps no such thing.
    #[cfg(not(target_os = "linux"))]
    std::cell::RefCell<String>,
);

impl Outside {
    pub fn new() -> Self {
        let (sender, jobs) = channel::<Job>();
        thread::spawn(move || {
            let mut clipboard = None;
            for job in jobs {
                if clipboard.is_none() {
                    clipboard = Clipboard::new().ok();
                }
                job(clipboard.as_mut());
            }
        });
        Self(
            sender,
            #[cfg(not(target_os = "linux"))]
            Default::default(),
        )
    }

    /// Keep `text` as the mouse selection. Only this window has it.
    #[cfg(not(target_os = "linux"))]
    pub fn select(&self, text: String) {
        self.1.replace(text);
    }

    #[cfg(not(target_os = "linux"))]
    pub fn selected(&self, done: impl FnOnce(String) + Send + 'static) {
        done(self.1.borrow().clone());
    }

    /// Offer `text` as the mouse selection.
    #[cfg(target_os = "linux")]
    pub fn select(&self, text: String) {
        let _ = self.0.send(Box::new(move |clipboard| {
            if let Some(clipboard) = clipboard {
                let primary = clipboard.set().clipboard(LinuxClipboardKind::Primary);
                let _ = primary.text(text);
            }
        }));
    }

    /// Put `text` in the clipboard.
    pub fn copy(&self, text: String) {
        let _ = self.0.send(Box::new(move |clipboard| {
            if let Some(clipboard) = clipboard {
                let _ = clipboard.set_text(text);
            }
        }));
    }

    #[cfg(target_os = "linux")]
    pub fn selected(&self, done: impl FnOnce(String) + Send + 'static) {
        let _ = self.0.send(Box::new(move |clipboard| {
            let primary = clipboard.map(|c| c.get().clipboard(LinuxClipboardKind::Primary));
            if let Some(Ok(text)) = primary.map(|primary| primary.text()) {
                done(text);
            }
        }));
    }

    /// What Ctrl+V means now. `None`: only the window itself can ask this desktop.
    pub fn contents(&self, done: impl FnOnce(Option<Result<Found>>) + Send + 'static) {
        let _ = self
            .0
            .send(Box::new(move |_| done(clipboard::read(IMAGE_LIMIT))));
    }

    /// The image in the clipboard as PNG. `None`: there is no image.
    pub fn image(&self, done: impl FnOnce(Option<Result<Vec<u8>>>) + Send + 'static) {
        let _ = self.0.send(Box::new(move |clipboard| {
            done(match clipboard {
                Some(clipboard) => clipboard.get_image().ok().map(|image| png(&image)),
                None => Some(Err(anyhow::anyhow!("the clipboard cannot be read"))),
            });
        }));
    }
}

pub fn png(image: &ImageData) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(
        &mut bytes,
        image.width.try_into()?,
        image.height.try_into()?,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()?
        .write_image_data(&image.bytes)
        .context("cannot read the image")?;
    ensure!(bytes.len() <= IMAGE_LIMIT, "the image is larger than 25 MB");
    Ok(bytes)
}

#[cfg(test)]
#[path = "outside_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_links_open() {
        for bad in [
            "file:///etc/passwd",
            "--help",
            "https://",
            "https://a b",
            "",
        ] {
            assert!(open_link(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_sleep_is_noticed() {
        let mut around = Surroundings::new();
        assert!(!around.changed());
        around.wall -= Duration::from_secs(60);
        assert!(around.changed() && !around.changed());
    }

    #[test]
    fn a_program_starter_is_not_opened() {
        let folder = std::env::temp_dir().join(format!("ottiri-open-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let starter = folder.join(if cfg!(target_os = "macos") {
            "Notes.Command"
        } else if cfg!(windows) {
            "Notes.Cmd"
        } else {
            "Notes.Desktop"
        });
        std::fs::write(&starter, "[Desktop Entry]").unwrap();
        // The name of a link does not say what it leads to.
        #[cfg(unix)]
        {
            let link = folder.join("notes.txt");
            std::os::unix::fs::symlink(&starter, &link).unwrap();
            assert!(open_file(&link).is_err());
        }
        assert!(open_file(&starter).is_err());
        assert!(open_file(&folder.join("missing")).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_image_becomes_a_png() {
        let image = ImageData {
            width: 2,
            height: 1,
            bytes: vec![255, 0, 0, 255, 0, 0, 255, 255].into(),
        };
        assert!(png(&image).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        let short = ImageData { width: 3, ..image };
        assert!(png(&short).is_err());
    }
}
