//! What the window exchanges with the rest of the desktop: links, notifications, the mouse
//! selection and images from the clipboard.
use crate::clipboard::{self, Found};
use anyhow::{Context, Result, ensure};
use arboard::{Clipboard, GetExtLinux, ImageData, LinuxClipboardKind, SetExtLinux};
use ottiri_protocol::link::checked_url;
use std::{
    collections::HashMap,
    ffi::OsStr,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::Value,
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

/// The ways out of this computer: interface and gateway of each default route.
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
pub fn is_starter(path: &Path) -> bool {
    path.extension()
        .is_some_and(|end| end.eq_ignore_ascii_case("desktop"))
}

/// Open a file of this computer in the program the desktop has for it.
pub fn open_file(path: &Path) -> Result<()> {
    let path = path.canonicalize()?;
    ensure!(
        !is_starter(&path),
        "this file starts a program; look at its text here"
    );
    desktop_open(path.as_os_str())
}

fn desktop_open(what: &OsStr) -> Result<()> {
    let mut command = Command::new("xdg-open");
    command.arg(what).stdin(Stdio::null()).stdout(Stdio::null());
    if std::env::var_os("OTTIRI_BROWSER_ID").is_some() {
        // This window was started inside a session. That BROWSER would ask this window again.
        command
            .env_remove("BROWSER")
            .env_remove("OTTIRI_BROWSER_ID");
    }
    let mut child = command.spawn().context("Cannot start xdg-open")?;
    thread::spawn(move || child.wait());
    Ok(())
}

/// Gets `None` while the desktop offers no clipboard to this window.
type Job = Box<dyn FnOnce(Option<&mut Clipboard>) + Send>;

type Clicked = Arc<dyn Fn((String, Uuid)) + Send + Sync>;
/// The notifications on the screen, by the number the desktop gave them.
type Shown = Arc<Mutex<HashMap<u32, (String, Uuid)>>>;

const SERVICE: &str = "org.freedesktop.Notifications";
const OBJECT: &str = "/org/freedesktop/Notifications";

enum Notice {
    Show((String, Uuid), String, String),
    Close((String, Uuid)),
}

/// Desktop notifications, on their own thread: the desktop may answer late or never.
pub struct Notices(Sender<Notice>);

impl Notices {
    /// `clicked` runs on another thread.
    pub fn new(clicked: Clicked) -> Self {
        let (sender, notices) = channel();
        thread::spawn(move || {
            let shown = Shown::default();
            let mut bus = None;
            for notice in notices {
                if bus.is_none() {
                    bus = connect(&shown, &clicked).ok();
                }
                let Some(connection) = &bus else { continue };
                if let Err(error) = deliver(connection, &shown, notice) {
                    eprintln!("Desktop notification not shown: {error}");
                    // The next one gets a new connection when this one is gone.
                    if !matches!(error, zbus::Error::MethodError(..)) {
                        bus = None;
                    }
                }
            }
        });
        Self(sender)
    }

    /// `body` may hold any text.
    pub fn show(&self, key: (String, Uuid), title: String, body: &str) {
        let escaped = body
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let _ = self.0.send(Notice::Show(key, title, escaped));
    }

    pub fn close(&self, key: (String, Uuid)) {
        let _ = self.0.send(Notice::Close(key));
    }
}

fn connect(shown: &Shown, clicked: &Clicked) -> zbus::Result<Connection> {
    let connection = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(5))
        .build()?;
    let proxy = Proxy::new(&connection, SERVICE, OBJECT, SERVICE)?;
    let actions = proxy.receive_signal("ActionInvoked")?;
    let (shown, clicked) = (shown.clone(), clicked.clone());
    thread::spawn(move || {
        for action in actions {
            let Ok((number, _)) = action.body().deserialize::<(u32, String)>() else {
                continue;
            };
            // Other programs' notifications are reported here too.
            let key = shown.lock().unwrap().remove(&number);
            if let Some(key) = key {
                clicked(key);
            }
        }
    });
    Ok(connection)
}

fn deliver(connection: &Connection, shown: &Shown, notice: Notice) -> zbus::Result<()> {
    let mut shown = shown.lock().unwrap();
    let key = match &notice {
        Notice::Show(key, ..) | Notice::Close(key) => key.clone(),
    };
    let before = shown
        .iter()
        .find(|(_, other)| **other == key)
        .map(|(number, _)| *number);
    match notice {
        Notice::Show(_, title, body) => {
            let hints = HashMap::from([
                ("desktop-entry", Value::from("ottiri")),
                ("sound-name", Value::from("message-new-instant")),
            ]);
            let reply = connection.call_method(
                Some(SERVICE),
                OBJECT,
                Some(SERVICE),
                "Notify",
                &(
                    "Ottiri",
                    before.unwrap_or(0),
                    "",
                    &title,
                    &body,
                    &["default", "Open"][..],
                    &hints,
                    -1i32,
                ),
            )?;
            let number = reply.body().deserialize()?;
            shown.retain(|_, other| *other != key);
            shown.insert(number, key);
        }
        Notice::Close(_) => {
            if let Some(number) = before {
                shown.remove(&number);
                connection.call_method(
                    Some(SERVICE),
                    OBJECT,
                    Some(SERVICE),
                    "CloseNotification",
                    &number,
                )?;
            }
        }
    }
    Ok(())
}

/// The clipboard on its own thread. Reading waits for the program that owns the content, and
/// that can be this one.
pub struct Outside(Sender<Job>);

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
        Self(sender)
    }

    /// Offer `text` as the mouse selection.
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

fn png(image: &ImageData) -> Result<Vec<u8>> {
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
    fn a_loop_opens_a_few_pages_only() {
        let (mut limiter, start) = (Limiter::default(), Instant::now());
        let admitted = (0..50).filter(|_| limiter.admit(start)).count();
        assert_eq!(admitted, 5);
        assert!(limiter.admit(start + Duration::from_secs(10)));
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
        let folder = std::env::temp_dir().join(format!("ottiri-open-{}", Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let starter = folder.join("Notes.Desktop");
        std::fs::write(&starter, "[Desktop Entry]").unwrap();
        // The name of a link does not say what it leads to.
        let link = folder.join("notes.txt");
        std::os::unix::fs::symlink(&starter, &link).unwrap();
        assert!(open_file(&starter).is_err());
        assert!(open_file(&link).is_err());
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
