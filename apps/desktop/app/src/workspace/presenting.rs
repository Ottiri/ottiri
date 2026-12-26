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

/// The last one that the user has not seen, and how many more there are.
pub(super) fn newest(artifacts: &[ArtifactInfo]) -> Option<(&ArtifactInfo, usize)> {
    let new = artifacts.iter().filter(|one| one.unseen);
    let more = new.clone().count().checked_sub(1)?;
    Some((new.max_by_key(|one| one.changed_at_ms)?, more))
}

impl App {
    /// The Artifacts of a session, as its Host listed them last.
    pub(super) fn artifacts_of(&self, key: &Key) -> Vec<ArtifactInfo> {
        let hosts = self.hosts.snapshot();
        let host = hosts.iter().find(|host| host.status.host == key.0);
        let mut sessions = host
            .into_iter()
            .flat_map(|host| host.terminals.iter().flatten());
        let session = sessions.find(|info| info.terminal == key.1);
        session
            .map(|info| info.artifacts.clone())
            .unwrap_or_default()
    }

    /// The Host learns that the page arrived, and that takes the bar away on every device.
    pub(super) fn open_new_artifact(&self) {
        self.activity();
        let made = self.made.borrow().clone();
        if let Some((host, id, _)) = made {
            self.open_artifact(&host, id);
        }
    }

    pub(super) fn dismiss_new_artifact(&self) {
        self.activity();
        // The version that the bar names: a newer one keeps its own notice.
        let Some((host, id, version)) = self.made.borrow().clone() else {
            return;
        };
        let args = serde_json::json!({ "artifact": id, "version": version });
        self.tell_host(&host, "artifact_seen", args, "Not dismissed");
    }

    /// A call about an Artifact that answers nothing. `failed` starts what the user reads then.
    fn tell_host(
        &self,
        host: &str,
        method: &'static str,
        args: serde_json::Value,
        failed: &'static str,
    ) {
        let host = self.hosts.reader(host);
        std::thread::spawn(move || {
            let done = host.and_then(|host| {
                let done = host.command(method, args);
                done.map_err(|error| error.message)
            });
            if let Err(error) = done {
                post(move |app| app.tell(&format!("{failed}: {error}"), true));
            }
        });
    }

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
        let args = serde_json::json!({ "artifact": id });
        self.tell_host(&host, "artifact_delete", args, "Artifact not deleted");
    }
}
