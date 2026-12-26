//! Stands in for the desktop's notification service in tests/attention.py: writes every call to
//! the file LOG as one JSON line, and clicks a notification when its number appears in CLICK.
use std::{env, fs, io::Write, sync::Mutex, time::Duration};
use zbus::{blocking::connection::Builder, interface, zvariant::OwnedValue};

struct Server(Mutex<(fs::File, u32)>);

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app: String,
        replaces: u32,
        _icon: String,
        title: String,
        body: String,
        actions: Vec<String>,
        _hints: std::collections::HashMap<String, OwnedValue>,
        _timeout: i32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> u32 {
        let mut state = self.0.lock().unwrap();
        state.1 += 1;
        let id = if replaces == 0 { state.1 } else { replaces };
        let call = serde_json::json!({"show": id, "app": app, "title": title, "body": body, "actions": actions,
            "from": header.sender().map(ToString::to_string)});
        writeln!(state.0, "{call}").unwrap();
        id
    }

    fn close_notification(&self, id: u32) {
        let mut state = self.0.lock().unwrap();
        writeln!(state.0, "{}", serde_json::json!({"close": id})).unwrap();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let log = fs::File::create(env::var("LOG")?)?;
    let connection = Builder::session()?
        .name("org.freedesktop.Notifications")?
        .serve_at(
            "/org/freedesktop/Notifications",
            Server(Mutex::new((log, 0))),
        )?
        .build()?;
    let click = env::var("CLICK")?;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        if let Ok(Ok(id)) = fs::read_to_string(&click).map(|text| text.trim().parse::<u32>()) {
            fs::remove_file(&click)?;
            connection.emit_signal(
                None::<&str>,
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "ActionInvoked",
                &(id, "default"),
            )?;
        }
    }
}
