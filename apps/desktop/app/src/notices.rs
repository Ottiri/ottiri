//! Desktop notifications of Linux, over D-Bus.
use super::{Clicked, Subject, Text};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{Sender, channel},
    },
    thread,
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::Value,
};

/// The notifications on the screen, by the number the desktop gave them.
type Shown = Arc<Mutex<HashMap<u32, Subject>>>;

const SERVICE: &str = "org.freedesktop.Notifications";
const OBJECT: &str = "/org/freedesktop/Notifications";

enum Notice {
    Show(Subject, Text),
    Close(Subject),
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

    pub fn show(&self, key: Subject, mut text: Text) {
        text.body = text
            .body
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let _ = self.0.send(Notice::Show(key, text));
    }

    pub fn close(&self, key: Subject) {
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
        Notice::Show(_, text) => {
            let sound = match text.sounds {
                true => ("sound-name", Value::from("message-new-instant")),
                false => ("suppress-sound", Value::from(true)),
            };
            let hints = HashMap::from([("desktop-entry", Value::from("ottiri")), sound]);
            let reply = connection.call_method(
                Some(SERVICE),
                OBJECT,
                Some(SERVICE),
                "Notify",
                &(
                    "Ottiri",
                    before.unwrap_or(0),
                    "",
                    &text.title,
                    &text.body,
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
