//! Artifacts: pages the agents made. They open in the browser of this desktop, from a private
//! server of this window (ADR-0016). The tab beside the terminal lists those of the session.
use super::browsing::SLOW;
use super::*;
use crate::{hosts::Artifact, sessions};
use ottiri_artifact_view::Server;
use ottiri_protocol::artifact::ArtifactInfo;
use std::{
    sync::{Mutex, atomic::AtomicBool},
    time::Instant,
};

/// It runs from the first Artifact until the window closes.
static SERVER: Mutex<Option<Server>> = Mutex::new(None);

/// An Artifact that was pressed and is not open yet.
pub(super) struct Loading {
    /// This press, and not a later one of the same Artifact.
    turn: Uuid,
    host: String,
    id: Uuid,
    title: String,
    since: Instant,
    /// The user cancelled it, so the browser must not open.
    cancelled: Arc<AtomicBool>,
    /// Why it did not open. It stays until the user takes it away or tries again.
    failed: Option<String>,
}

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

    /// Open an Artifact in the browser. One that is on its way already is not asked for again.
    pub(super) fn open_artifact(&self, host: &str, id: Uuid) {
        let mut loads = self.loads.borrow_mut();
        let known = loads
            .iter()
            .position(|one| one.id == id && one.host == host);
        if let Some(at) = known {
            // The one that was pressed last is shown.
            let one = loads.remove(at);
            if one.failed.is_none() {
                loads.push(one);
                drop(loads);
                return self.show_loads();
            }
        }
        let turn = Uuid::new_v4();
        let cancelled = Arc::new(AtomicBool::new(false));
        let source = self.hosts.artifact(host, id);
        loads.push(Loading {
            turn,
            host: host.to_owned(),
            id,
            title: self.artifact_title(host, id),
            since: Instant::now(),
            cancelled: cancelled.clone(),
            failed: source.as_ref().err().cloned(),
        });
        drop(loads);
        self.show_loads();
        let Ok(source) = source else { return };
        let host = host.to_owned();
        std::thread::spawn(move || {
            let opened = show(&host, id, source).and_then(|url| {
                if cancelled.load(Ordering::Acquire) {
                    return Ok(());
                }
                outside::open_link(&url).map_err(|error| format!("{error:#}"))
            });
            post(move |app| {
                let mut loads = app.loads.borrow_mut();
                // It is not there any more when the user cancelled it.
                if let Some(at) = loads.iter().position(|one| one.turn == turn) {
                    match opened {
                        Ok(()) => drop(loads.remove(at)),
                        Err(error) => loads[at].failed = Some(error),
                    }
                }
                drop(loads);
                app.show_loads();
            });
        });
    }

    fn artifact_title(&self, host: &str, id: Uuid) -> String {
        let hosts = self.hosts.snapshot();
        let host = hosts.iter().find(|one| one.status.host == host);
        let mut sessions = host
            .into_iter()
            .flat_map(|one| one.terminals.iter().flatten());
        let title = sessions.find_map(|info| {
            let one = info.artifacts.iter().find(|one| one.id == id)?;
            Some(label(&one.title).to_string())
        });
        title.unwrap_or_else(|| "Artifact".into())
    }

    /// Say how far the Artifacts are: over the terminal the one that was pressed last, and in
    /// the panel each at its row.
    pub(super) fn show_loads(&self) {
        let loads = self.loads.borrow();
        let ui = &self.ui;
        ui.set_loads_run(loads.iter().any(|one| one.failed.is_none()));
        let shown = loads
            .iter()
            .rev()
            .find_map(|one| Some((one, self.how_far(one)?)));
        let made = self.made.borrow();
        let is_new = |one: &Loading| {
            let made = made.as_ref();
            made.is_some_and(|(host, id, _)| (host, *id) == (&one.host, one.id))
        };
        self.load_shown.set(shown.as_ref().map(|(one, _)| one.turn));
        ui.set_load_is_new(shown.as_ref().is_some_and(|(one, _)| is_new(one)));
        let (title, (text, part)) = match &shown {
            Some((one, far)) => (one.title.clone(), far.clone()),
            None => Default::default(),
        };
        ui.set_load_failed(shown.is_some_and(|(one, _)| one.failed.is_some()));
        ui.set_load_text(text.into());
        ui.set_load_part(part);
        ui.set_load_title(title.into());
        drop(made);
        drop(loads);
        if ui.get_files_tab() == super::browsing::ARTIFACTS {
            self.mark_loads();
        }
    }

    /// In words and as a part of the whole. Nothing for one that was only just pressed: a small
    /// page is here before anybody could read it.
    fn how_far(&self, one: &Loading) -> Option<(String, f32)> {
        if let Some(error) = &one.failed {
            return Some((format!("Not opened: {error}"), -1.));
        }
        if one.since.elapsed() < SLOW {
            return None;
        }
        let server = SERVER.lock().unwrap().clone();
        let now = server.and_then(|server| server.progress(&one.host, one.id));
        Some(match now {
            Some(now) => {
                let words = now.words(&self.in_a_sentence(&one.host));
                (words, now.part().unwrap_or(-1.))
            }
            None => ("Loading…".into(), -1.),
        })
    }

    /// The rows of the panel, each with its progress. The list stays as it is.
    pub(super) fn mark_loads(&self) {
        let (host, plain) = {
            let panel = self.panel.borrow();
            let Some(key) = &panel.key else { return };
            (key.0.clone(), rows(&panel.artifacts, sessions::now()))
        };
        let loads = self.loads.borrow();
        for (at, mut row) in plain.into_iter().enumerate() {
            let one = loads.iter().find(|one| {
                one.host == host && one.failed.is_none() && row.id == one.id.to_string().as_str()
            });
            if let Some((words, part)) = one.and_then(|one| self.how_far(one)) {
                (row.detail, row.part) = (words.into(), part);
                (row.loading, row.removable) = (true, false);
            }
            let now = self.file_rows.row_data(at);
            if now.is_some_and(|now| now.id == row.id && now != row) {
                self.file_rows.set_row_data(at, row);
            }
        }
    }

    /// Cancel what the bar over the terminal shows, or take its error away.
    pub(super) fn stop_shown_load(&self) {
        self.activity();
        let shown = self.load_shown.get();
        self.stop_load(|one| Some(one.turn) == shown);
    }

    /// Cancel the one of a row in the panel.
    pub(super) fn stop_row_load(&self, id: &str) {
        self.activity();
        let host = self.panel.borrow().key.as_ref().map(|key| key.0.clone());
        self.stop_load(|one| Some(&one.host) == host.as_ref() && one.id.to_string() == id);
    }

    fn stop_load(&self, which: impl Fn(&Loading) -> bool) {
        let mut loads = self.loads.borrow_mut();
        if let Some(at) = loads.iter().position(which) {
            let one = loads.remove(at);
            one.cancelled.store(true, Ordering::Release);
            let server = SERVER.lock().unwrap().clone();
            if let Some(server) = server.filter(|_| one.failed.is_none()) {
                server.stop(&one.host, one.id);
            }
        }
        drop(loads);
        self.show_loads();
    }

    pub(super) fn load_again(&self) {
        self.activity();
        let shown = self.load_shown.get();
        let one = {
            let loads = self.loads.borrow();
            let one = loads.iter().find(|one| Some(one.turn) == shown);
            one.map(|one| (one.host.clone(), one.id))
        };
        if let Some((host, id)) = one {
            self.open_artifact(&host, id);
        }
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
