//! Every Host of this window, through the shared connection layer.
//!
//! `hostlink` owns links, reconnects and attachments. This module supplies the two things it
//! cannot know: how to reach the private profile's own Host, and where terminal output goes.
use crate::{
    access::Change,
    project,
    saved::{self, Saved},
    sessions::Start,
    user_shell_env,
};
use ottiri_hostlink::{
    CancelToken, ConversationSink, ConversationUpdate, DialError, Dialed, Dialer, HostAccess,
    HostConfig, HostError, HostErrorCode, HostSnapshot, HostStatus, LOCAL_HOST_ID, Manager,
    ManagerConfig, Observer, RightsError, RingAdminCall, SshTransport, TermSink,
    Transport as Route, connect_local,
    cross_host::{ControlStatus, CrossHost, CrossView, HostState, LinkDone, Store},
    cross_manager::{self, ManagerPort},
    dial::CommandDialer,
    handle::InputTarget,
    ring::hosts::AvailableHost,
};
use ottiri_pair::startup;
use ottiri_protocol::{
    artifact::ArtifactInfo,
    build::BuildId,
    msg::{
        AgentCommand, OpenReply, OpenSpec, ReplyState, ReplyStatusEntry, SessionPage,
        SubmitAccepted, TerminalInfo,
    },
    projects::{self, Held, Place, Projects, Step},
    ring_admin::RingAdminOutcome,
};
use ottiri_terminal::{Event, Transport};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use uuid::Uuid;

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const INPUT_CHUNK: usize = 32 * 1024;
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Reaches only the Host that owns this profile. Never starts or replaces one.
struct ProfileDialer(PathBuf);

impl Dialer for ProfileDialer {
    fn dial(&self, cancel: &CancelToken) -> Result<Dialed, DialError> {
        let failed = |message: String| DialError::failed(message, None);
        let (pid, socket) =
            startup::endpoint(&self.0, user_shell_env()).map_err(|e| failed(format!("{e:#}")))?;
        let stream = connect_local(&socket, cancel, DIAL_TIMEOUT)?;
        // The endpoint file names a process; the socket must belong to that same one.
        let peer = ottiri_platform::local::peer(&stream).map_err(|e| failed(e.to_string()))?;
        if peer.pid != pid || !peer.is_us() {
            return Err(failed("Foreign Host on this profile's socket".into()));
        }
        Dialed::from_local_stream(stream, cancel).map_err(|e| failed(e.to_string()))
    }

    fn describe(&self) -> String {
        "this computer".into()
    }
}

/// Joins the Host that already runs there; it never installs or starts one. The installer
/// links `ottirid` in `~/.local/bin`, which few computers have on the PATH of such a command.
/// `sh`, because the login shell there can be one of another kind.
const CONNECT: &str = r#"exec sh -c 'PATH="$PATH:$HOME/.local/bin"; exec ottirid connect'"#;
const BANNER: &[u8] = b"OTTIRI/1\n";

/// The banner comes before the first frame. Checked on first read, so the link's own
/// handshake timeout also covers a Host that never sends it.
struct AfterBanner {
    read: Box<dyn Read + Send>,
    checked: bool,
}

impl Read for AfterBanner {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.checked {
            let mut banner = [0; BANNER.len()];
            self.read.read_exact(&mut banner)?;
            if banner != BANNER {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "This is not a matching Ottiri Host",
                ));
            }
            self.checked = true;
        }
        self.read.read(buffer)
    }
}

struct SshDialer(CommandDialer);

impl SshDialer {
    fn new(transport: Arc<dyn Route>) -> Self {
        Self(CommandDialer {
            transport,
            remote_cmd: CONNECT.into(),
        })
    }
}

impl Dialer for SshDialer {
    fn dial(&self, cancel: &CancelToken) -> Result<Dialed, DialError> {
        let mut dialed = self.0.dial(cancel)?;
        dialed.io.read = Box::new(AfterBanner {
            read: dialed.io.read,
            checked: false,
        });
        Ok(dialed)
    }

    fn describe(&self) -> String {
        self.0.describe()
    }
}

struct Unknown;

impl Dialer for Unknown {
    fn dial(&self, _: &CancelToken) -> Result<Dialed, DialError> {
        Err(DialError::failed("This Host was removed", None))
    }

    fn describe(&self) -> String {
        "a removed Host".into()
    }
}

/// How this window reaches each Host.
struct Routes {
    root: PathBuf,
    ssh: Arc<Mutex<HashSet<String>>>,
}

impl ottiri_hostlink::Routes for Routes {
    fn dialer(&self, cfg: &HostConfig) -> Box<dyn Dialer> {
        if cfg.id == LOCAL_HOST_ID {
            return Box::new(ProfileDialer(self.root.clone()));
        }
        match self.ssh.lock().unwrap().contains(&cfg.id) {
            true => Box::new(SshDialer::new(Arc::new(SshTransport::new(
                cfg.ssh_target.clone(),
            )))),
            false => Box::new(Unknown),
        }
    }
}

/// Called on link threads. The window reads a snapshot later, on its own thread.
struct Changed(Wake, Page, Arc<OnceLock<RingAdmin>>);

/// An agent asks this window for something about the Ring. Must not block.
pub type RingAdmin = Box<dyn Fn(RingAdminCall) + Send + Sync>;

/// A program in a session of a Host asks for a web page.
pub type Page = Arc<dyn Fn(String, Uuid, String) + Send + Sync>;

impl Observer for Changed {
    fn status(&self, _: &HostStatus) {
        (self.0)();
    }
    fn terminals(&self, _: &str, _: &[TerminalInfo]) {
        (self.0)();
    }
    fn renamed(&self, _: &str) {
        (self.0)();
    }
    fn available(&self, _: &[AvailableHost]) {
        (self.0)();
    }
    /// The Host should ask only the window that shows the session. The window checks that.
    fn open_url(&self, host: &str, id: Uuid, url: &str) {
        (self.1)(host.to_owned(), id, url.to_owned());
    }
    fn ring_admin(&self, call: RingAdminCall) {
        match self.2.get() {
            Some(admin) => admin(call),
            None => call.answer(refused_admin()),
        }
    }
}

/// This window has no Ring to do something with.
pub fn refused_admin() -> RingAdminOutcome {
    RingAdminOutcome::Refused {
        code: "unavailable".into(),
        detail: None,
    }
}

/// How this window reaches a Host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Local,
    Ssh,
    /// Through the Ring only.
    Ring,
}

impl Reach {
    /// One word beside the name of the Host.
    pub fn word(self) -> &'static str {
        match self {
            Reach::Local => "Local",
            Reach::Ssh => "SSH",
            Reach::Ring => "Relay",
        }
    }

    /// The same in a sentence. A phone reaches only what is in the Ring.
    pub fn note(self, in_ring: bool) -> &'static str {
        match (self, in_ring) {
            (Reach::Local, true) => "This computer. Also in your Ring.",
            (Reach::Local, false) => "This computer.",
            (Reach::Ssh, true) => "Reached over SSH. Also in your Ring.",
            (Reach::Ssh, false) => "Reached over SSH. Not in your Ring.",
            (Reach::Ring, _) => "In your Ring, reached through its Relay.",
        }
    }
}

/// How often a window looks whether another one changed the Host list.
const LOOK: Duration = Duration::from_secs(2);

/// The saved Hosts, the same in every window of the profile.
struct List {
    manager: Arc<Manager>,
    root: PathBuf,
    ssh: Arc<Mutex<HashSet<String>>>,
    /// What the connections were made for. Held during a change, so that changes have an order.
    known: Mutex<Option<Vec<Saved>>>,
    /// Removed Hosts that are still in the Ring, with their ID there.
    former: Mutex<HashMap<String, String>>,
}

impl List {
    fn apply(&self, read: impl FnOnce() -> anyhow::Result<Vec<Saved>>) -> anyhow::Result<()> {
        let mut known = self.known.lock().unwrap();
        let hosts = read()?;
        if known.as_ref() == Some(&hosts) {
            return Ok(());
        }
        for host in known.iter().flatten().filter(|host| !hosts.contains(host)) {
            let mut rows = self.manager.available_hosts().into_iter();
            let Some(row) = rows.find(|row| row.aliases.contains(&host.id)) else {
                continue;
            };
            // The ID in the Ring is the last alias of a Host that is there.
            if let Some(ring) = row.aliases.last().filter(|ring| ring.starts_with("r_")) {
                let mut former = self.former.lock().unwrap();
                former.insert(host.id.clone(), ring.clone());
            }
        }
        *self.ssh.lock().unwrap() = hosts.iter().map(|host| host.id.clone()).collect();
        let configured = self
            .manager
            .configure(hosts.iter().map(Saved::config).collect());
        // Also after a failure: trying the same list again would fail again.
        *known = Some(hosts);
        configured.map_err(anyhow::Error::msg)
    }
}

/// What a followed conversation brings.
pub enum Heard {
    Update(ConversationUpdate),
    /// The connection is gone. Follow it again.
    Ended,
    Failed(HostError),
}

struct Listener<F>(F);

impl<F: Fn(Heard) + Send + Sync> ConversationSink for Listener<F> {
    fn update(&self, update: &ConversationUpdate) -> bool {
        (self.0)(Heard::Update(update.clone()));
        true
    }
    fn ended(&self) {
        (self.0)(Heard::Ended);
    }
}

/// Hand on a Host's answer as what it stands for. One that cannot be read says nothing about
/// what the Host did.
fn typed<T: serde::de::DeserializeOwned>(
    done: impl FnOnce(Result<T, HostError>) + Send + 'static,
) -> ottiri_hostlink::Waiter {
    Box::new(move |reply| {
        done(reply.and_then(|value| {
            serde_json::from_value(value)
                .map_err(|error| HostError::new(HostErrorCode::Indeterminate, error.to_string()))
        }));
    })
}

pub struct Hosts {
    manager: Arc<Manager>,
    root: PathBuf,
    ssh: Arc<Mutex<HashSet<String>>>,
    list: Arc<List>,
    cross: Arc<CrossHost<ManagerPort>>,
    ring_admin: Arc<OnceLock<RingAdmin>>,
}

/// Questions to a Host that are waited for.
pub struct Reader(HostAccess);

/// A file as it was when it was looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct FileStat {
    pub size: u64,
    pub mtime_ms: u64,
    pub is_dir: bool,
}

/// The most that is asked for at once, the Host's own limit.
const CHUNK: u64 = 1024 * 1024;

impl Reader {
    /// One call, with the kind of its failure.
    pub fn command(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, HostError> {
        let (sender, answer) = std::sync::mpsc::channel();
        let answered = Box::new(move |reply| drop(sender.send(reply)));
        self.0.call(method.into(), params, answered);
        // The connection ends every question in time, also when it breaks.
        let ended = |_| Err(HostError::offline("the connection ended"));
        answer.recv().unwrap_or_else(ended)
    }

    pub fn ask<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<T, String> {
        let value = self
            .command(method, params)
            .map_err(|error| error.message)?;
        serde_json::from_value(value).map_err(|_| "the Host sent something else".into())
    }

    /// Which connection this is, and the build at its other end while it works.
    pub fn link(&self) -> (u64, Option<BuildId>) {
        let status = self.0.status();
        let build = status.usable().then(|| status.daemon_build.clone());
        (status.link_generation, build.flatten())
    }

    pub fn status(&self, cwd: &str) -> Result<project::Status, String> {
        self.ask("get_git_status", serde_json::json!({ "cwd": cwd }))
    }

    pub fn diff(&self, cwd: &str, path: &str, mode: project::Mode) -> Result<String, String> {
        let params = serde_json::json!({"cwd": cwd, "path": path, "mode": mode.word()});
        self.ask("git_diff", params)
    }

    pub fn folder(&self, path: &str) -> Result<Vec<project::Entry>, String> {
        self.ask("list_dir", serde_json::json!({ "path": path }))
    }

    pub fn search(&self, root: &str, query: &str) -> Result<Vec<project::Entry>, String> {
        let params = serde_json::json!({"root": root, "query": query, "limit": 300});
        self.ask("search_dir", params)
    }

    pub fn stat(&self, path: &str) -> Result<FileStat, String> {
        self.ask("file_stat", serde_json::json!({ "path": path }))
    }

    /// The first `most` bytes of a file, given to `keep` piece by piece.
    pub fn read(
        &self,
        path: &str,
        most: u64,
        mut keep: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        use base64::{Engine, prelude::BASE64_STANDARD};
        #[derive(serde::Deserialize)]
        struct Chunk {
            bytes_base64: String,
            eof: bool,
        }
        let mut offset = 0;
        while offset < most {
            let len = CHUNK.min(most - offset);
            let params = serde_json::json!({"path": path, "offset": offset, "len": len});
            let chunk: Chunk = self.ask("file_read", params)?;
            let bytes = BASE64_STANDARD
                .decode(chunk.bytes_base64)
                .map_err(|_| "the Host sent something else")?;
            keep(&bytes)?;
            offset += bytes.len() as u64;
            if chunk.eof || bytes.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

/// One Artifact on its Host, for the page that shows it.
pub struct Artifact {
    manager: Arc<Manager>,
    host: String,
    id: Uuid,
}

/// How long a page waits for its Host's word about a message.
const WORD: Duration = Duration::from_secs(20);

impl Artifact {
    fn host(&self) -> Result<HostAccess, String> {
        access(&self.manager, &self.host).map_err(|error| error.message)
    }

    /// The session that has it now, which can be another Terminal than before.
    fn session(&self) -> Result<(Uuid, ArtifactInfo), String> {
        let hosts = self.manager.snapshot();
        let host = hosts.iter().find(|host| host.status.host == self.host);
        let host = host.filter(|host| host.status.usable());
        let host = host.ok_or("its Host is offline")?;
        let sessions = host.terminals.iter().flatten();
        // A session that ended here and goes on in another Terminal is in both.
        let found = sessions.filter_map(|info| {
            let one = info.artifacts.iter().find(|one| one.id == self.id)?;
            Some((info.exit_code.is_some(), info.terminal, one.clone()))
        });
        let found = found.min_by_key(|one| one.0);
        let found = found.map(|(_, terminal, one)| (terminal, one));
        found.ok_or_else(|| "its session is closed, or it was deleted".into())
    }
}

impl ottiri_artifact_view::Source for Artifact {
    fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
        let answer = Reader(self.host()?).command(method, params);
        answer.map_err(|error| match error.code {
            HostErrorCode::Offline => "its Host is offline".into(),
            HostErrorCode::Timeout => "its Host does not answer".into(),
            _ => error.message,
        })
    }

    fn now(&self) -> Result<ArtifactInfo, String> {
        self.session().map(|(_, info)| info)
    }

    fn send(&self, reply: Uuid, text: String) -> Result<ReplyState, String> {
        let (session, _) = self.session()?;
        let (sender, answer) = std::sync::mpsc::channel();
        let done = move |got: Result<SubmitAccepted, HostError>| drop(sender.send(got));
        let host = self.host()?;
        host.reply_submit(session, reply, text, None, typed(done));
        match answer.recv_timeout(WORD) {
            Ok(Ok(it)) => Ok(it.state),
            Ok(Err(error)) if error.code != HostErrorCode::Indeterminate => Err(error.message),
            // It may have arrived: the page asks what became of it.
            _ => Ok(ReplyState::Queued),
        }
    }

    fn state(&self, reply: Uuid) -> Result<ReplyState, String> {
        let (session, _) = self.session()?;
        let (sender, answer) = std::sync::mpsc::channel();
        let done = move |got: Result<Vec<ReplyStatusEntry>, HostError>| drop(sender.send(got));
        self.host()?.reply_status(session, vec![reply], typed(done));
        let states = answer
            .recv_timeout(WORD)
            .map_err(|error| error.to_string())?;
        let states = states.map_err(|error| error.message)?;
        let state = states.into_iter().find(|one| one.reply == reply);
        Ok(state.map_or(ReplyState::Unknown, |one| one.state))
    }
}

impl Hosts {
    /// Connect to the Host of the profile at `root`; [`Hosts::load`] adds the saved ones.
    /// `changed` may be called from any thread.
    pub fn open(root: &Path, changed: Wake, page: Page) -> Self {
        let ssh = Arc::<Mutex<HashSet<_>>>::default();
        let ring_admin = Arc::<OnceLock<RingAdmin>>::default();
        let manager = Arc::new(Manager::new(ManagerConfig::new(
            env!("CARGO_PKG_VERSION"),
            Arc::new(Routes {
                root: root.to_owned(),
                ssh: ssh.clone(),
            }),
            Arc::new(Changed(changed.clone(), page, ring_admin.clone())),
        )));
        manager.set_local(HostConfig {
            id: LOCAL_HOST_ID.into(),
            name: "This computer".into(),
            ssh_target: String::new(),
            color: None,
        });
        let list = Arc::new(List {
            manager: manager.clone(),
            root: root.to_owned(),
            ssh: ssh.clone(),
            known: Mutex::default(),
            former: Mutex::default(),
        });
        let owed = Store::open(root.join("xdg/config/cross-host.json"));
        let cross = Arc::new(CrossHost::new(ManagerPort(manager.clone()), owed));
        let wake = changed.clone();
        cross.on_change(move || wake());
        if let Err(error) = cross_manager::keep_up(cross.clone(), move |_| changed()) {
            eprintln!("Removed Links and Control may stay on other Hosts: {error}");
        }
        Self {
            manager,
            root: root.to_owned(),
            ssh,
            list,
            cross,
            ring_admin,
        }
    }

    /// Who answers what agents ask about the Ring. Set once.
    pub fn on_ring_admin(&self, admin: RingAdmin) {
        let _ = self.ring_admin.set(admin);
    }

    /// Connect to the saved Hosts, and follow what other windows do with the list.
    pub fn load(&self) -> anyhow::Result<()> {
        let list = Arc::downgrade(&self.list);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(LOOK);
                let Some(list) = list.upgrade() else { return };
                // A list that cannot be read was reported at the start or by its writer.
                let _ = list.apply(|| saved::load(&list.root));
            }
        });
        self.list.apply(|| saved::load(&self.root))
    }

    pub fn add(&self, host: Saved) -> anyhow::Result<()> {
        self.list
            .apply(|| saved::change(&self.root, |hosts| hosts.push(host)))
    }

    /// Forget a Host. Nothing changes on the Host itself.
    pub fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.list
            .apply(|| saved::change(&self.root, |hosts| hosts.retain(|host| host.id != id)))
    }

    /// What owns the connections, for the Ring to add its Hosts to.
    pub fn manager(&self) -> &Arc<Manager> {
        &self.manager
    }

    pub fn reach(&self, id: &str) -> Reach {
        if id == LOCAL_HOST_ID {
            return Reach::Local;
        }
        match self.ssh.lock().unwrap().contains(id) {
            true => Reach::Ssh,
            false => Reach::Ring,
        }
    }

    pub fn snapshot(&self) -> Vec<HostSnapshot> {
        let mut hosts = self.manager.snapshot();
        for list in hosts.iter_mut().filter_map(|host| host.terminals.as_mut()) {
            in_order(list);
        }
        hosts
    }

    /// A person has a session of this Host in view for the next while.
    pub fn watch(&self, id: &str) {
        if let Ok(host) = self.host(id) {
            host.watch(Duration::from_secs(12));
        }
    }

    /// Connect now to every Host that is away, instead of after the usual wait.
    pub fn retry(&self) {
        self.manager.kick_all();
    }

    /// The ID a Host has now. A Ring Host takes over the ID of the saved SSH Host that turns
    /// out to be the same one, and has its own again when that entry is removed.
    pub fn current(&self, id: &str) -> Option<String> {
        let hosts = self.manager.available_hosts();
        let find = |id: &str| {
            let mut hosts = hosts.iter();
            let host = hosts.find(|host| host.aliases.iter().any(|alias| alias == id))?;
            Some(host.id.clone())
        };
        find(id).or_else(|| find(self.list.former.lock().unwrap().get(id)?))
    }

    pub fn name(&self, id: &str) -> String {
        let hosts = self.manager.available_hosts();
        let host = hosts.into_iter().find(|host| host.id == id);
        host.map_or_else(|| id.to_owned(), |host| host.name)
    }

    fn remote(&self, host: HostAccess, id: Uuid, output: Arc<Output>) -> Remote {
        Remote {
            manager: self.manager.clone(),
            host: host.id().to_owned(),
            attached: host,
            id,
            output,
        }
    }

    /// Save an image on a Host. `done` gets its path there, unless the connection changed
    /// meanwhile. It runs on another thread.
    pub fn save_image(
        &self,
        id: &str,
        image: &[u8],
        ending: &str,
        done: impl FnOnce(Result<String, String>) + Send + 'static,
    ) {
        use base64::{Engine, prelude::BASE64_STANDARD};
        let host = match self.host(id) {
            Ok(host) => host,
            Err(error) => return done(Err(error.message)),
        };
        let link = host.link_generation();
        let asked = host.clone();
        host.call(
            "save_dropped_file".into(),
            serde_json::json!({"bytesBase64": BASE64_STANDARD.encode(image), "name": format!("clipboard.{ending}")}),
            Box::new(move |reply| {
                done(match reply {
                    Err(error) if error.code == HostErrorCode::Offline => {
                        Err("the computer of this session cannot be reached".into())
                    }
                    Err(error) => Err(error.message),
                    Ok(_) if asked.link_generation() != link => {
                        Err("the connection changed meanwhile".into())
                    }
                    Ok(path) => match path.as_str() {
                        Some(path) if !path.chars().any(char::is_control) => Ok(path.to_owned()),
                        _ => Err("the Host sent no path".into()),
                    },
                });
            }),
        );
    }

    /// Read files and Git changes on a Host. Its answers are waited for, so not on the
    /// window's thread.
    pub fn reader(&self, id: &str) -> Result<Reader, String> {
        Ok(Reader(self.host(id).map_err(|error| error.message)?))
    }

    pub fn artifact(&self, host: &str, id: Uuid) -> Result<Arc<Artifact>, String> {
        let hosts = self.snapshot();
        let status = hosts.iter().map(|host| &host.status);
        let status = status.into_iter().find(|status| status.host == host);
        let status = status.filter(|status| status.usable());
        let can = &status.ok_or("its Host is offline")?.daemon_capabilities;
        if !can.iter().any(|one| one == ottiri_protocol::cap::ARTIFACT) {
            return Err("its Host runs an older Ottiri".into());
        }
        Ok(Arc::new(Artifact {
            manager: self.manager.clone(),
            host: host.into(),
            id,
        }))
    }

    pub fn host(&self, id: &str) -> Result<HostAccess, HostError> {
        access(&self.manager, id)
    }

    /// Show an existing session. Output starts with the Host's replay of its screen.
    pub fn attach(&self, host: &str, id: Uuid, wake: Wake) -> Result<Remote, HostError> {
        let host = self.host(host)?;
        let output = Output::new(wake);
        let result = output.clone();
        host.term_attach(
            id,
            output.clone(),
            Box::new(move |reply| {
                if let Err(error) = reply {
                    result.close(&error.message);
                }
            }),
        );
        Ok(self.remote(host, id, output))
    }

    /// Start a session and show it. A past agent session that already runs on that Host is
    /// not started twice: the reply then names its Terminal. `work` is what the Host has to know
    /// about the Project that was `chosen` for it. `done` runs once, on another
    /// thread. An error after the request was sent can mean the session exists; it is never
    /// sent again.
    pub fn start(
        &self,
        (host, id): (&str, Uuid),
        project: &str,
        (start, (work, chosen), role): (
            &Start,
            (Projects, Option<serde_json::Value>),
            Option<serde_json::Value>,
        ),
        (cols, rows): (u16, u16),
        wake: Wake,
        done: impl FnOnce(Result<OpenReply, HostError>) + Send + 'static,
    ) -> Result<Remote, HostError> {
        let host = self.host(host)?;
        let (launch, title) = start.launch(project);
        let title = ("title".to_owned(), title.into());
        let chosen = chosen.map(|it| (projects::META.to_owned(), it));
        let role = role.map(|it| (ottiri_protocol::roles::META.to_owned(), it));
        if !work.is_empty() {
            let params = serde_json::json!({ "list": work });
            host.call("projects_merge".into(), params, Box::new(|_| ()));
        }
        let spec = OpenSpec {
            terminal: id,
            launch,
            cols,
            rows,
            meta: std::iter::once(title).chain(chosen).chain(role).collect(),
            first_message: None,
            adopt_existing: matches!(start, Start::Agent(_, Some(_), _)),
        };
        let output = Output::new(wake);
        let result = output.clone();
        host.term_open(
            spec,
            output.clone(),
            Box::new(move |reply| {
                if let Err(error) = &reply {
                    result.close(&error.message);
                }
                done(reply);
            }),
        );
        Ok(self.remote(host, id, output))
    }

    /// Restart an agent on the same conversation. `None` keeps what the session has.
    pub fn relaunch(
        &self,
        host: &str,
        id: Uuid,
        skip_permissions: Option<bool>,
        parameters: Option<Vec<String>>,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        match self.host(host) {
            Ok(host) => host.term_relaunch(
                id,
                skip_permissions,
                parameters,
                Box::new(move |reply| done(reply.map(|_| ()))),
            ),
            Err(error) => done(Err(error)),
        }
    }

    /// Name a session for every viewer. An empty name restores the reported title.
    pub fn rename(
        &self,
        host: &str,
        id: Uuid,
        name: &str,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        let name = match name.trim() {
            "" => serde_json::Value::Null,
            name => name.into(),
        };
        let meta = [("customTitle".to_owned(), name)].into_iter().collect();
        match self.host(host) {
            Ok(host) => host.term_update(
                id,
                None,
                Some(meta),
                Box::new(move |reply| done(reply.map(|_| ()))),
            ),
            Err(error) => done(Err(error)),
        }
    }

    /// Whether this Host is only reached over SSH: then it can belong to somebody else's Ring.
    pub fn apart(&self, id: &str) -> bool {
        let mut hosts = self.manager.available_hosts().into_iter();
        let host = hosts.find(|host| host.id == id);
        let in_ring = host.is_some_and(|it| it.aliases.iter().any(|it| it.starts_with("r_")));
        self.reach(id) == Reach::Ssh && !in_ring
    }

    /// Ask a Host for its list of Projects, or bring it what is new.
    pub fn carry(
        &self,
        host: &str,
        step: Step,
        done: impl FnOnce(Result<Held, HostError>) + Send + 'static,
    ) {
        let (method, params) = match step {
            Step::Get => ("projects_get", serde_json::json!({})),
            Step::Merge(list, roles) => {
                let both = serde_json::json!({ "list": list, "roles": roles });
                ("projects_merge", both)
            }
        };
        match self.host(host) {
            Ok(host) => host.call(method.into(), params, typed(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// The repository of a folder on a Host. `done` runs on another thread.
    pub fn place(
        &self,
        host: &str,
        folder: &str,
        done: impl FnOnce(Option<Place>) + Send + 'static,
    ) {
        let params = serde_json::json!({ "folders": [folder] });
        let done = |found: Result<Vec<Option<Place>>, HostError>| {
            done(found.ok().and_then(|it| it.into_iter().next().flatten()));
        };
        match self.host(host) {
            Ok(host) => host.call("projects_at".into(), params, typed(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// Move a session to another Project. `known` is what its Host has to know about that one.
    pub fn move_to(
        &self,
        host: &str,
        id: Uuid,
        (known, value): (Projects, serde_json::Value),
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        let meta = [(projects::META.to_owned(), value)].into_iter().collect();
        let to = match self.host(host) {
            Ok(host) => host,
            Err(error) => return done(Err(error)),
        };
        let then = to.clone();
        let update = move || {
            let done = Box::new(move |reply: Result<_, _>| done(reply.map(|_| ())));
            then.term_update(id, None, Some(meta), done);
        };
        if known.is_empty() {
            return update();
        }
        let params = serde_json::json!({ "list": known });
        // Should this fail, the Host gets the name with the rest of the list.
        to.call("projects_merge".into(), params, Box::new(move |_| update()));
    }

    /// Report the sessions a person attends here. Returns whether the report went out.
    pub fn attended(&self, host: &str, ids: Vec<Uuid>, ttl_ms: u64) -> bool {
        self.host(host)
            .and_then(|host| host.term_attended(ids, ttl_ms))
            .is_ok()
    }

    /// Choose an option of the Permission Prompt `prompt`. Refused when another one shows.
    pub fn answer(
        &self,
        host: &str,
        id: Uuid,
        prompt: u64,
        option: u32,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        let done = move |reply: Result<serde_json::Value, HostError>| done(reply.map(|_| ()));
        match self.host(host) {
            Ok(host) => host.term_answer(id, prompt, option, Box::new(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// The user saw a notice of a session; `done`: what it needed is dealt with. Nothing waits for
    /// the answer: [`crate::attention`] says it again while the Host still lists it as new.
    pub fn saw(&self, (host, id): &(String, Uuid), notice: Uuid, done: bool) {
        if let Ok(host) = self.host(host) {
            host.notice_seen(*id, notice, done, Box::new(|_| {}));
        }
    }

    /// Stop the turn an agent works on since `status_at`. Refused when it is at something else.
    pub fn stop(
        &self,
        host: &str,
        id: Uuid,
        status_at: u64,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        let done = move |reply: Result<serde_json::Value, HostError>| done(reply.map(|_| ()));
        match self.host(host) {
            Ok(host) => host.term_stop(id, status_at, Box::new(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// The skills and own commands that the agent of a session offers.
    pub fn commands(
        &self,
        (host, id): &(String, Uuid),
        done: impl FnOnce(Result<Vec<AgentCommand>, HostError>) + Send + 'static,
    ) {
        let done = move |reply: Result<serde_json::Value, HostError>| {
            done(reply.and_then(|list| {
                serde_json::from_value(list).map_err(|error| HostError::invalid(error.to_string()))
            }))
        };
        match self.host(host) {
            Ok(host) => host.term_commands(*id, Box::new(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// Follow the conversation of a session as `follower`, a new id each time. `heard` runs on
    /// another thread, in order.
    pub fn converse(
        &self,
        (host, id): &(String, Uuid),
        follower: Uuid,
        heard: impl Fn(Heard) + Send + Sync + 'static,
    ) {
        let listener = Arc::new(Listener(heard));
        let failed = listener.clone();
        match self.host(host) {
            Ok(host) => host.conversation_follow(
                *id,
                follower,
                listener,
                Box::new(move |done| {
                    if let Err(error) = done {
                        (failed.0)(Heard::Failed(error));
                    }
                }),
            ),
            Err(error) => (failed.0)(Heard::Failed(error)),
        }
    }

    /// Whether conversations of this Host can be asked for over its connection.
    pub fn takes_conversations(&self, host: &str) -> bool {
        self.host(host).is_ok_and(|host| host.conversations())
    }

    /// Whether an agent of this Host can be stopped over its connection.
    pub fn takes_stops(&self, host: &str) -> bool {
        self.host(host).is_ok_and(|host| host.stops())
    }

    /// The same for what it offers.
    pub fn takes_commands(&self, host: &str) -> bool {
        self.host(host).is_ok_and(|host| host.lists_commands())
    }

    pub fn stop_conversing(&self, (host, id): &(String, Uuid), follower: Uuid) {
        if let Ok(host) = self.host(host) {
            host.conversation_unfollow(*id, follower);
        }
    }

    pub fn older_page(
        &self,
        (host, id): &(String, Uuid),
        (generation, before): (u64, u64),
        done: impl FnOnce(Result<SessionPage, HostError>) + Send + 'static,
    ) {
        match self.host(host) {
            Ok(host) => host.conversation_page(*id, generation, before, typed(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// Reply to the agent of a session. `handled` is the end of its work that was read.
    pub fn reply(
        &self,
        (host, id): &(String, Uuid),
        (reply, text): (Uuid, String),
        handled: Option<Uuid>,
        done: impl FnOnce(Result<ReplyState, HostError>) + Send + 'static,
    ) {
        let done = |got: Result<SubmitAccepted, HostError>| done(got.map(|it| it.state));
        match self.host(host) {
            Ok(host) => host.reply_submit(*id, reply, text, handled, typed(done)),
            Err(error) => done(Err(error)),
        }
    }

    pub fn reply_states(
        &self,
        (host, id): &(String, Uuid),
        replies: Vec<Uuid>,
        done: impl FnOnce(Result<Vec<ReplyStatusEntry>, HostError>) + Send + 'static,
    ) {
        match self.host(host) {
            Ok(host) => host.reply_status(*id, replies, typed(done)),
            Err(error) => done(Err(error)),
        }
    }

    pub fn take_back(
        &self,
        (host, id): &(String, Uuid),
        reply: Uuid,
        done: impl FnOnce(Result<ReplyState, HostError>) + Send + 'static,
    ) {
        let done = |got: Result<SubmitAccepted, HostError>| done(got.map(|it| it.state));
        match self.host(host) {
            Ok(host) => host.reply_cancel(*id, reply, typed(done)),
            Err(error) => done(Err(error)),
        }
    }

    /// What owns or knows a Host, for the names the Ring uses.
    pub fn known(&self) -> Vec<AvailableHost> {
        self.manager.available_hosts()
    }

    /// Change what an agent may do. A change that concerns two Hosts goes to the one that
    /// decides first. `done` runs on another thread.
    pub fn change_access(
        &self,
        change: Change,
        done: impl FnOnce(Result<LinkDone, RightsError>) + Send + 'static,
    ) {
        let none = |_| LinkDone::default();
        match change {
            Change::Here((host, id), change) => match self.host(&host) {
                Ok(host) => host.term_rights(id, change, Box::new(move |r| done(r.map(none)))),
                Err(error) => done(Err(error.into())),
            },
            Change::Across(ends, change) => {
                let cross = self.cross.clone();
                std::thread::spawn(move || done(cross.link(&ends, change)));
            }
            Change::Control { of, on, request } => {
                let cross = self.cross.clone();
                std::thread::spawn(move || {
                    done(
                        cross
                            .control(&of.0, of.1, on, request)
                            .map(|report| LinkDone {
                                pending: report.hosts.iter().any(|it| it.state != HostState::Done),
                                ..Default::default()
                            }),
                    );
                });
            }
        }
    }

    /// What every Host of the Ring says about the Control of a session. `None`: its own Host
    /// is in no Ring, or could not say.
    pub fn control_report(
        &self,
        (host, id): &(String, Uuid),
        done: impl FnOnce(Option<ControlStatus>) + Send + 'static,
    ) {
        let (cross, host, id) = (self.cross.clone(), host.clone(), *id);
        std::thread::spawn(move || done(cross.control_report(&host, id).ok()));
    }

    /// Removed Links that a Host could not be told about yet.
    pub fn owed(&self) -> CrossView {
        self.cross.view()
    }

    /// Whether this session needs its own confirmation before it ends.
    pub fn persist(
        &self,
        host: &str,
        id: Uuid,
        on: bool,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        let key = ottiri_protocol::terminal_meta::PERSISTENT_KEY;
        let meta = [(key.to_owned(), on.into())].into_iter().collect();
        self.mark(host, id, meta, done);
    }

    /// Change what a person set for a session.
    pub fn mark(
        &self,
        host: &str,
        id: Uuid,
        meta: serde_json::Map<String, serde_json::Value>,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        match self.host(host) {
            Ok(host) => {
                let done = Box::new(move |reply: Result<_, _>| done(reply.map(|_| ())));
                host.term_update(id, None, Some(meta), done)
            }
            Err(error) => done(Err(error)),
        }
    }

    /// End a session for every viewer. `persistent`: the user confirmed that also a persistent
    /// one ends. `done` runs once, on another thread.
    pub fn end(
        &self,
        host: &str,
        id: Uuid,
        persistent: bool,
        done: impl FnOnce(Result<(), HostError>) + Send + 'static,
    ) {
        match self.host(host) {
            Ok(host) => {
                let done =
                    Box::new(move |reply: Result<serde_json::Value, _>| done(reply.map(|_| ())));
                match persistent {
                    true => host.term_end_persistent(id, done),
                    false => host.term_close(id, done),
                }
            }
            Err(error) => done(Err(error)),
        }
    }

    pub fn shutdown(&self) {
        self.manager.shutdown();
    }
}

#[derive(Default)]
struct Queue {
    events: Vec<Event>,
    bytes: usize,
    /// The size asked for last: used when the Host does not report the real one.
    asked: Option<(u16, u16)>,
    sized: bool,
    closed: bool,
    /// A program printed faster than this window reads. Nothing more is taken until the
    /// window asks the Host for the screen as it is then.
    behind: bool,
}

/// Output of one attachment, from the link thread to the window.
struct Output {
    queue: Mutex<Queue>,
    wake: Wake,
}

impl Output {
    fn new(wake: Wake) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::default(),
            wake,
        })
    }

    /// Change the queue, then wake the window if it was empty. `false`: already closed.
    fn push(&self, change: impl FnOnce(&mut Queue)) -> bool {
        let mut queue = self.queue.lock().unwrap();
        if queue.closed {
            return false;
        }
        let idle = queue.events.is_empty();
        change(&mut queue);
        let open = !queue.closed;
        let notify = idle && !queue.events.is_empty();
        drop(queue);
        if notify {
            (self.wake)();
        }
        open
    }

    fn close(&self, reason: &str) {
        let reason = crate::label(reason);
        self.push(|queue| {
            queue.closed = true;
            queue.events.push(Event::Closed(reason));
        });
    }
}

impl TermSink for Output {
    fn data(&self, bytes: &[u8]) -> bool {
        self.push(|queue| {
            if queue.behind {
                return;
            }
            if queue.bytes + bytes.len() > OUTPUT_LIMIT {
                queue.behind = true;
                queue.bytes = 0;
                queue.events.clear();
                // It also wakes the window.
                queue.events.push(Event::Reset);
                return;
            }
            if !queue.sized {
                let (cols, rows) = queue.asked.unwrap_or((80, 24));
                queue.events.push(Event::Size(cols, rows));
                queue.sized = true;
            }
            queue.bytes += bytes.len();
            match queue.events.last_mut() {
                Some(Event::Output(last)) => last.extend_from_slice(bytes),
                _ => queue.events.push(Event::Output(bytes.to_vec())),
            }
        })
    }

    fn exit(&self, code: i32, _: u64) {
        // A Host lists a session with -1 when it did not start it after its own restart.
        self.close(&match code {
            -1 => "Not started again: its agent may still be running".to_owned(),
            code => format!("Session ended with code {code}"),
        });
    }

    fn size(&self, cols: u16, rows: u16) {
        self.push(|queue| {
            queue.sized = true;
            queue.events.push(Event::Size(cols, rows));
        });
    }

    fn generation_reset(&self) {
        self.push(|queue| {
            // Undelivered output is part of the replay that follows.
            queue.events.clear();
            queue.bytes = 0;
            queue.sized = false;
            queue.behind = false;
            queue.events.push(Event::Reset);
        });
        (self.wake)();
    }
}

/// The window's side of one attachment. Dropping it detaches; the session keeps running.
pub struct Remote {
    manager: Arc<Manager>,
    host: String,
    /// Kept to detach, also when the Host is gone by then.
    attached: HostAccess,
    id: Uuid,
    output: Arc<Output>,
}

/// The way to a Host now. A Ring Host gets a new one when another window takes over the
/// connection, so it is asked for each time.
fn access(manager: &Manager, id: &str) -> Result<HostAccess, HostError> {
    manager
        .access(id)
        .ok_or_else(|| HostError::new(HostErrorCode::UnknownHost, "This Host was removed"))
}

impl Remote {
    /// Attach again. The Host sends its screen and history as they are now.
    fn catch_up(&mut self) {
        let _ = self.attached.term_detach(self.id);
        let output = Output::new(self.output.wake.clone());
        let asked = self.output.queue.lock().unwrap().asked;
        output.queue.lock().unwrap().asked = asked;
        self.output = output.clone();
        match access(&self.manager, &self.host) {
            Ok(host) => self.attached = host,
            Err(error) => return output.close(&error.message),
        }
        let result = output.clone();
        self.attached.term_attach(
            self.id,
            output,
            Box::new(move |reply| {
                if let Err(error) = reply {
                    result.close(&error.message);
                }
            }),
        );
        if let Some((cols, rows)) = asked {
            let _ = self.attached.term_resize(self.id, cols, rows);
        }
    }

    fn notice(&self, message: String) {
        self.output
            .push(|queue| queue.events.push(Event::Status(message)));
    }
}

/// A Host lists its sessions by ID. A person looks for them where they were.
fn in_order(list: &mut [TerminalInfo]) {
    list.sort_by_key(|info| (info.created_at_ms, info.terminal));
}

fn chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let (first, rest) = text.split_at(text.floor_char_boundary(INPUT_CHUNK));
        text = rest;
        Some(first)
    })
}

impl Transport for Remote {
    fn drain(&mut self) -> Vec<Event> {
        let mut queue = self.output.queue.lock().unwrap();
        queue.bytes = 0;
        let events = std::mem::take(&mut queue.events);
        let behind = queue.behind;
        drop(queue);
        if behind {
            self.catch_up();
            // What came after it, such as the end of the session, comes again.
            return vec![Event::Reset];
        }
        events
    }

    fn input(&mut self, data: &[u8]) {
        let Ok(text) = std::str::from_utf8(data) else {
            return self.notice("Unsupported terminal encoding; not sent".into());
        };
        let host = match access(&self.manager, &self.host) {
            Ok(host) => host,
            Err(error) => return self.notice(format!("Not sent: {}", error.message)),
        };
        let status = host.status();
        // One input belongs to one connection. A reconnect in between must not deliver the
        // rest of a paste to a screen the user has not seen.
        let target = InputTarget {
            config_generation: status.config_generation,
            link_generation: status.link_generation,
        };
        for (index, chunk) in chunks(text).enumerate() {
            if let Err(error) = host.term_input(self.id, chunk.into(), None, Some(target)) {
                let sent = if index == 0 {
                    "Not sent"
                } else {
                    "Partly sent"
                };
                return self.notice(format!("{sent}: {}", crate::label(&error.message)));
            }
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.output.queue.lock().unwrap().asked = Some((cols, rows));
        // Offline: the Host layer remembers the size and applies it when it attaches again.
        // Until then fit the last output here, or its newest lines would be cut off.
        let resized = access(&self.manager, &self.host)
            .and_then(|host| host.term_resize(self.id, cols, rows));
        if resized.is_err() {
            self.output.push(|queue| {
                if queue.sized {
                    queue.events.push(Event::Size(cols, rows));
                }
            });
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.attached.term_detach(self.id);
    }
}

#[cfg(test)]
#[path = "hosts_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn output() -> (Arc<Output>, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let wake = Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        (Output::new(wake), wakes)
    }

    fn events(output: &Output) -> Vec<Event> {
        std::mem::take(&mut output.queue.lock().unwrap().events)
    }

    #[test]
    fn a_burst_wakes_the_window_once_and_keeps_size_order() {
        let (output, wakes) = output();
        output.size(80, 24);
        for _ in 0..1000 {
            assert!(output.data(b"x"));
        }
        output.size(90, 30);
        assert!(output.data(b"y"));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(
            events(&output),
            [
                Event::Size(80, 24),
                Event::Output(vec![b'x'; 1000]),
                Event::Size(90, 30),
                Event::Output(b"y".to_vec()),
            ]
        );
    }

    #[test]
    fn a_host_without_sizes_uses_the_requested_one() {
        let (output, _) = output();
        output.queue.lock().unwrap().asked = Some((100, 40));
        output.data(b"x");
        assert_eq!(events(&output)[0], Event::Size(100, 40));
    }

    #[test]
    fn a_reconnect_drops_stale_output_and_asks_for_a_new_size() {
        let (output, _) = output();
        output.size(80, 24);
        output.data(b"old");
        output.generation_reset();
        output.size(80, 24);
        output.data(b"replay");
        assert_eq!(
            events(&output),
            [
                Event::Reset,
                Event::Size(80, 24),
                Event::Output(b"replay".to_vec())
            ]
        );
    }

    #[test]
    fn falling_behind_drops_everything_until_the_screen_comes_anew() {
        let (output, wakes) = output();
        assert!(output.data(&vec![0; OUTPUT_LIMIT]));
        assert!(output.data(b"x") && output.data(b"y"));
        assert!(output.queue.lock().unwrap().behind);
        assert_eq!(events(&output), [Event::Reset]);
        // Also when nothing was waiting: the window has to hear of it.
        output.generation_reset();
        events(&output);
        let before = wakes.load(Ordering::SeqCst);
        assert!(output.data(&vec![0; OUTPUT_LIMIT + 1]));
        assert_eq!(wakes.load(Ordering::SeqCst), before + 1);
        // A new connection brings the screen by itself.
        output.generation_reset();
        output.data(b"replay");
        let kept = events(&output);
        assert_eq!(kept.last(), Some(&Event::Output(b"replay".to_vec())));
    }

    #[test]
    fn input_chunks_keep_characters_whole() {
        let text = format!("{}{}", "a".repeat(INPUT_CHUNK - 1), "界".repeat(50_000));
        assert!(chunks(&text).all(|chunk| chunk.len() <= INPUT_CHUNK));
        assert_eq!(chunks(&text).collect::<String>(), text);
    }

    #[test]
    fn a_wrong_banner_is_not_an_ottiri_host() {
        let read = |bytes: &'static [u8]| {
            let mut text = String::new();
            AfterBanner {
                read: Box::new(bytes),
                checked: false,
            }
            .read_to_string(&mut text)
            .map(|_| text)
        };
        assert_eq!(read(b"OTTIRI/1\nframes").unwrap(), "frames");
        assert!(read(b"Welcome to this machine, please log in").is_err());
        assert!(read(b"OTTIRI/").is_err());
    }
}
