//! Artifacts: pages the agents made. They open in the browser of this desktop, from a private
//! server of this window (ADR-0016). The tab beside the terminal lists those of the session.
use super::browsing::SLOW;
use super::*;
use crate::{hosts::Artifact, sessions};
use ottiri_artifact_view::Server;
use ottiri_protocol::artifact::ArtifactInfo;
use std::sync::{Mutex, atomic::AtomicBool};

/// It runs from the first Artifact until the window closes.
static SERVER: Mutex<Option<Server>> = Mutex::new(None);

fn show(host: &str, id: Uuid, source: Arc<Artifact>) -> Result<String, String> {
    let server = {
        let mut server = SERVER.lock().unwrap();
        if server.is_none() {
            *server = Some(Server::start()?);
        }
        server.clone().expect("it was started")
    };
    server.show(host, id, source)
}

pub(super) fn rows(artifacts: &[ArtifactInfo], now: u64) -> Vec<FileRow> {
    let mut newest: Vec<_> = artifacts.iter().collect();
    newest.sort_by_key(|one| std::cmp::Reverse(one.changed_at_ms));
    let row = |one: &ArtifactInfo| FileRow {
        id: one.id.to_string().into(),
        name: label(&one.title).into(),
        detail: match one.version {
            1 => sessions::ago(one.changed_at_ms, now),
            version => format!(
                "{} · version {version}",
                sessions::ago(one.changed_at_ms, now)
            ),
        }
        .into(),
        removable: true,
        ..Default::default()
    };
    newest.into_iter().map(row).collect()
}

impl App {
    pub(super) fn open_artifact(&self, host: &str, id: Uuid) {
        let source = match self.hosts.artifact(host, id) {
            Ok(source) => source,
            Err(error) => return self.tell(&format!("Artifact not opened: {error}"), true),
        };
        let host = host.to_owned();
        let done = Arc::new(AtomicBool::new(false));
        let late = done.clone();
        const OPENING: &str = "Opening the Artifact…";
        slint::Timer::single_shot(SLOW, move || {
            post(move |app| {
                if !late.load(Ordering::Acquire) {
                    app.tell(OPENING, false);
                }
            });
        });
        std::thread::spawn(move || {
            let opened = show(&host, id, source)
                .and_then(|url| outside::open_link(&url).map_err(|error| format!("{error:#}")));
            done.store(true, Ordering::Release);
            post(move |app| match opened {
                Err(error) => app.tell(&format!("Artifact not opened: {error}"), true),
                Ok(()) if app.ui.get_remark() == OPENING => app.tell("", true),
                Ok(()) => {}
            });
        });
    }

    /// Delete an Artifact of the session on the screen.
    pub(super) fn delete_artifact(&self, id: &str) {
        let active = self.state.borrow().active.clone();
        let (Some((host, _)), Ok(id)) = (active, id.parse::<Uuid>()) else {
            return;
        };
        let host = self.hosts.reader(&host);
        std::thread::spawn(move || {
            let args = serde_json::json!({ "artifact": id });
            let done = host.and_then(|host| {
                let done = host.command("artifact_delete", args);
                done.map_err(|error| error.message)
            });
            if let Err(error) = done {
                post(move |app| app.tell(&format!("Artifact not deleted: {error}"), true));
            }
        });
    }
}
