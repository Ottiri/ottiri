//! Artifacts: pages that agents made. The phone fetches one from its Host when the user opens
//! it and gives the app an address on this phone that shows it (`ottiri-artifact-view`,
//! ADR-0016). Nothing is stored: what was fetched is gone with the app, and with the Ring.

use crate::error::FfiError;
use crate::request::{self, LIST_TIMEOUT};
use crate::ring::Core;
use futures_channel::oneshot;
use ottiri_artifact_view::{Server, Source};
use ottiri_protocol::artifact::ArtifactInfo;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{ClientMsg, ReplyState, ReplyStatusEntry, SubmitAccepted};
use serde_json::Value;
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;
use uuid::Uuid;

/// One part of a page over a slow connection.
const PART_TIMEOUT: Duration = Duration::from_secs(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(20);

/// An Artifact on its way to this phone.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ArtifactProgressView {
    /// For the user, for example "1.2 of 4.8 MB" or "Waiting for desk…".
    pub words: String,
    /// Part of the whole, from 0 to 1. `None`: its size is not known yet.
    pub part: Option<f32>,
}

/// The server of this app: from the first Artifact until the app ends.
#[derive(Default)]
pub(crate) struct Artifacts(Mutex<Option<Server>>);

impl Artifacts {
    fn server(&self) -> Result<Server, String> {
        let mut server = self.0.lock().unwrap();
        if server.is_none() {
            *server = Some(Server::start()?);
        }
        Ok(server.clone().expect("it was started"))
    }

    fn running(&self) -> Option<Server> {
        self.0.lock().unwrap().clone()
    }

    /// The Ring is gone: so is everything that came from it.
    pub(crate) fn forget(&self) {
        if let Some(server) = &*self.0.lock().unwrap() {
            server.clear();
        }
    }
}

/// Waits on a thread of its own: this crate has no async runtime.
fn wait<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// An Artifact on its Host.
struct Place {
    core: Weak<Core>,
    host: String,
    id: Uuid,
}

fn words(error: FfiError) -> String {
    match error {
        FfiError::Daemon { message } => message,
        FfiError::Unsupported { .. } => "its Host runs an older Ottiri".into(),
        // Slow is not offline.
        FfiError::Timeout => "its Host does not answer".into(),
        FfiError::Indeterminate { reason } if reason == "timeout" => {
            "its Host does not answer".into()
        }
        FfiError::HostOffline | FfiError::Indeterminate { .. } => "its Host is offline".into(),
        error => error.to_string(),
    }
}

impl Place {
    fn core(&self) -> Result<Arc<Core>, String> {
        self.core
            .upgrade()
            .ok_or_else(|| "Ottiri was closed".into())
    }

    fn ask(&self, msg: &ClientMsg, timeout: Duration) -> Result<Value, FfiError> {
        let core = self.core.upgrade().ok_or(FfiError::HostOffline)?;
        let target = request::target(&core, &self.host, &[cap::ARTIFACT])?;
        drop(core);
        wait(target.call(msg, timeout))
    }

    /// The Terminal that has it now, which can be another one than before.
    fn session(&self) -> Result<(Uuid, ArtifactInfo), String> {
        let core = self.core()?;
        let mut found = None;
        let checked = request::target_checked(&core, &self.host, &[cap::ARTIFACT], |host| {
            let id = self.id.to_string();
            for terminal in host.current_terminals().unwrap_or_default() {
                let ended = terminal.exit_code.is_some();
                let one = terminal.artifacts.iter().find(|one| one.id == id);
                if let (Some(one), Ok(terminal)) = (one, terminal.id.parse()) {
                    let info = ArtifactInfo {
                        id: self.id,
                        title: one.title.clone(),
                        version: one.version,
                        changed_at_ms: one.changed_at_ms,
                        bytes: 0,
                        unseen: one.unseen,
                    };
                    // A session that ended here and goes on in another Terminal is in both.
                    if !ended || found.is_none() {
                        found = Some((terminal, info));
                    }
                }
            }
            Ok(())
        });
        checked.map_err(|_| "its Host is offline")?;
        found.ok_or_else(|| "its session is closed, or it was deleted".into())
    }
}

impl Source for Place {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let msg = ClientMsg::Call {
            method: method.into(),
            params,
        };
        self.ask(&msg, PART_TIMEOUT).map_err(words)
    }

    fn now(&self) -> Result<ArtifactInfo, String> {
        self.session().map(|(_, info)| info)
    }

    fn send(&self, reply: Uuid, text: String) -> Result<ReplyState, String> {
        let (terminal, _) = self.session()?;
        let msg = ClientMsg::TermSubmit {
            handled_completion_id: None,
            terminal,
            reply,
            text,
            files: vec![],
        };
        match self.ask(&msg, SEND_TIMEOUT) {
            Ok(answer) => serde_json::from_value::<SubmitAccepted>(answer)
                .map(|it| it.state)
                .map_err(|error| error.to_string()),
            // It may have arrived: the page asks what became of it.
            Err(FfiError::Indeterminate { .. }) => Ok(ReplyState::Queued),
            Err(error) => Err(words(error)),
        }
    }

    fn state(&self, reply: Uuid) -> Result<ReplyState, String> {
        let (terminal, _) = self.session()?;
        let msg = ClientMsg::TermSubmitStatus {
            terminal,
            replies: vec![reply],
        };
        let answer = self.ask(&msg, SEND_TIMEOUT).map_err(words)?;
        let states: Vec<ReplyStatusEntry> =
            serde_json::from_value(answer).map_err(|error| error.to_string())?;
        let state = states.into_iter().find(|one| one.reply == reply);
        Ok(state.map_or(ReplyState::Unknown, |one| one.state))
    }
}

fn parsed(id: &str) -> Result<Uuid, FfiError> {
    id.parse()
        .map_err(|_| FfiError::internal("not an Artifact id"))
}

/// Fetches Artifact `id` of Host `host`, unless this version is here already. The address
/// that shows it: on this phone, and it works once.
pub(crate) async fn open(core: Arc<Core>, host: String, id: String) -> Result<String, FfiError> {
    let id = parsed(&id)?;
    request::target(&core, &host, &[cap::ARTIFACT])?;
    let (done, opened) = oneshot::channel();
    std::thread::spawn(move || {
        let place = Arc::new(Place {
            core: Arc::downgrade(&core),
            host: host.clone(),
            id,
        });
        let server = core.artifacts.server();
        let opened = server.and_then(|server| server.show(&host, id, place));
        // Forgotten while it was on its way.
        if core.st().chain.is_none() {
            core.artifacts.forget();
        }
        drop(core);
        let _ = done.send(opened.map_err(|message| FfiError::Daemon { message }));
    });
    opened.await.map_err(FfiError::internal)?
}

/// How far Artifact `id` is while [`open`] or its page gets it. `name`: what to call its Host.
pub(crate) fn progress(
    core: &Core,
    host: &str,
    id: &str,
    name: &str,
) -> Option<ArtifactProgressView> {
    let now = core.artifacts.running()?.progress(host, id.parse().ok()?)?;
    Some(ArtifactProgressView {
        words: now.words(name),
        part: now.part(),
    })
}

/// Get no more of it: its [`open`] fails.
pub(crate) fn stop(core: &Core, host: &str, id: &str) {
    if let (Some(server), Ok(id)) = (core.artifacts.running(), id.parse()) {
        server.stop(host, id);
    }
}

pub(crate) async fn delete(core: Arc<Core>, host: String, id: String) -> Result<(), FfiError> {
    let params = serde_json::json!({ "artifact": parsed(&id)? });
    tell(core, host, "artifact_delete", params).await
}

pub(crate) async fn seen(
    core: Arc<Core>,
    host: String,
    id: String,
    version: u32,
) -> Result<(), FfiError> {
    let params = serde_json::json!({ "artifact": parsed(&id)?, "version": version });
    tell(core, host, "artifact_seen", params).await
}

async fn tell(core: Arc<Core>, host: String, method: &str, params: Value) -> Result<(), FfiError> {
    let msg = ClientMsg::Call {
        method: method.into(),
        params,
    };
    let target = request::target(&core, &host, &[cap::ARTIFACT])?;
    drop(core);
    target.call(&msg, LIST_TIMEOUT).await.map(drop)
}
