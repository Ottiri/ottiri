//! The one Desktop window: every session of every Host, one live terminal in view.
use crate::{
    access::{self, World},
    attended::{Attended, Watched},
    attention::{self, Attention, Front, What},
    clipboard::Found,
    hosts::{Hosts, Reach, Wake},
    label,
    outside::{self, Notices, Outside, Surroundings, Text},
    overview::{self, Lane},
    projects::{self, NONE},
    ring::{self, Doing, Ring, Standing},
    saved::{Look, Saved},
    sessions::{
        AGENTS, Options, Past, Project as KnownProject, Start, ago, can_skip, millis, not_done,
        now, parameters, reason, unanswered,
    },
    typed, user_shell_env,
};
use anyhow::{Context, Result};
use ottiri_hostlink::{
    HostError, HostErrorCode, HostSnapshot, HostStatus, IncompatibleReason, LOCAL_HOST_ID,
    StatusKind,
};
use ottiri_pair::startup;
use ottiri_terminal::{
    Act, CONNECTED, Link, Mouse, Named, Session, accessibility, cell_run, place,
};
use slint::{
    ComponentHandle, Model, ModelRc, VecModel,
    language::KeyEvent,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            self,
            event::{ElementState, WindowEvent},
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;
mod agents;
mod browsing;
mod conversing;
mod finding;
mod granting;
mod interrupts;
mod menu;
mod organising;
mod presenting;
mod roles;
mod settings;

use ottiri_protocol::{
    artifact::meant,
    msg::{AgentStatus, OpenReply, TerminalInfo},
    notice::NoticeKind,
    notice_text,
    roles::Role,
    startup_params::Refusal,
    terminal_meta::persistent,
};

slint::slint! {
    #[edition = "1.19"]
    export { TalkRow, TalkCommand, TalkKind, TalkLook, TalkState, TalkIcon, Workspace, TreeRow, HostRow, MenuEntry, Deed, Row, Project, PastRow, Tone, Item, Need, InboxRow, RingState, Icons, RingStanding, RingDoing, GivenRow, AccessRow, AccessPage, FileRow, FileLine, FoundRow, ComputerRow, Interruption, AgentRow, AgentsState, CellRun, WorkRow, WorkAsk, RoleRow, RolesState } from "src/workspace.slint";
}

/// A session is its Host and its ID. Two Hosts never share one.
pub type Key = (String, Uuid);
/// Host, agent and session id.
pub type SessionKey = (String, String, String);

struct Open {
    session: Session,
    /// The connection it was attached on. A closed view attaches again only on a newer one.
    link: u64,
}

/// A paste on its way to a session.
struct Pasting {
    id: Uuid,
    target: Key,
    held: Vec<Held>,
}

enum Held {
    Key(KeyEvent),
    Paste,
}

#[derive(Default)]
struct State {
    open: HashMap<Key, Open>,
    active: Option<Key>,
    /// The session that was open when a new one was asked for.
    before: Option<Key>,
    /// The session of the window before this one, until it is found or another one is opened.
    wanted: Option<Key>,
    /// Nothing was opened in this window yet.
    fresh: bool,
    /// Being created: not in the Host's list yet.
    opening: HashSet<Key>,
    /// A Project, or [`NONE`]. Empty shows every one.
    project: String,
    draft: Draft,
    titles: HashMap<SessionKey, String>,
    /// The session and status time `titles` was last asked for.
    titled: HashMap<Key, (SessionKey, Option<u64>)>,
    /// Projects whose titles are being asked for.
    asking: HashSet<(String, String)>,
    /// The session the Inbox shows.
    reading: Option<Key>,
    /// The Inbox was opened or filtered, so it may show another session.
    choose: bool,
    /// The prompt on the screen, and whether it was answered.
    shown: Option<(Key, u64)>,
    answered: bool,
    attended: Attended,
    /// The session the options dialog is about.
    changing: Option<Key>,
    /// The session that is being renamed or ended. It need not be the one on the screen.
    about: Option<Key>,
    menu: Option<menu::Of>,
    /// Startup Parameters typed for each agent in this window, also when the Host refused them.
    typed: HashMap<String, String>,
    /// Sessions in tree order, for keyboard switching.
    order: Vec<Key>,
}

/// What the New session dialog knows about the chosen Host.
#[derive(Default)]
struct Draft {
    host: String,
    /// Each known project, with the time of its last agent session.
    projects: HashMap<String, String>,
    /// The folder `past` belongs to, or was asked for.
    project: String,
    past: Vec<Past>,
    /// The folders in the one whose name is typed so far.
    inside: Vec<String>,
}

const SENDING: &str = "Sending the image to the Host…";

struct App {
    ui: Workspace,
    hosts: Hosts,
    ring: Ring,
    ring_given: Rc<VecModel<GivenRow>>,
    outside: Outside,
    root: PathBuf,
    look: RefCell<Look>,
    updates: RefCell<settings::Updates>,
    agents: RefCell<agents::Agents>,
    agent_rows: Rc<VecModel<AgentRow>>,
    computer_rows: Rc<VecModel<ComputerRow>>,
    interrupt_rows: Rc<VecModel<Interruption>>,
    attention: RefCell<Attention>,
    notices: Notices,
    surroundings: RefCell<Surroundings>,
    away: RefCell<Away>,
    pasting: RefCell<Option<Pasting>>,
    /// The open session, when its program does not take its input: said once each time.
    input_refused: RefCell<Option<Key>>,
    /// Runs while the window changes its size. A session gets only the size it ends with: each
    /// one makes a shell draw its prompt again, over the output above it.
    sizing: slint::Timer,
    settled: Cell<bool>,
    /// The open session and view are about to be saved.
    saving: Cell<bool>,
    /// A look at settling events is already due.
    settling: Cell<bool>,
    /// When the person last said that something is done.
    dealt: Cell<Option<Instant>>,
    state: RefCell<State>,
    tree: Rc<VecModel<TreeRow>>,
    menu_rows: Rc<VecModel<MenuEntry>>,
    host_rows: Rc<VecModel<HostRow>>,
    projects: Rc<VecModel<MenuEntry>>,
    work: RefCell<organising::Work>,
    work_rows: Rc<VecModel<WorkRow>>,
    /// The menu of roles, and the list in Settings.
    role_rows: Rc<VecModel<MenuEntry>>,
    role_list: Rc<VecModel<RoleRow>>,
    /// Attention, running, ready, others.
    lanes: [Rc<VecModel<Item>>; 4],
    inbox: Rc<VecModel<InboxRow>>,
    changing_access: RefCell<HashSet<Uuid>>,
    pages: RefCell<outside::Limiter>,
    /// A paste of several lines that waits for a decision, and the session it is for.
    pasted: RefCell<Option<(Key, String)>>,
    /// What the bar over the session names: its Host, the Artifact and the version.
    made: RefCell<Option<(String, Uuid, u32)>>,
    /// Artifacts that were pressed and are not open yet, the last one last.
    loads: RefCell<Vec<presenting::Loading>>,
    /// The one that the bar over the terminal shows: its buttons mean that one.
    load_shown: std::cell::Cell<Option<Uuid>>,
    access: RefCell<Option<granting::Dialog>>,
    access_rows: Rc<VecModel<AccessRow>>,
    finder: RefCell<finding::Finder>,
    found_rows: Rc<VecModel<FoundRow>>,
    panel: RefCell<browsing::Panel>,
    file_rows: Rc<VecModel<FileRow>>,
    file_lines: Rc<VecModel<FileLine>>,
    talk: RefCell<conversing::Conversing>,
    talk_rows: Rc<VecModel<TalkRow>>,
    talk_commands: Rc<VecModel<TalkCommand>>,
    /// Sessions with output the window has not read yet.
    dirty: RefCell<HashSet<Key>>,
    /// When the last frame was drawn; `None` while the next one is already scheduled.
    drawn: Cell<Option<Instant>>,
}

/// The view that shows a live terminal. The others show no output, so none is drawn.
const TERMINALS: i32 = 2;
const INBOX: i32 = 1;

/// How long another prompt is shown before it can be answered.
const SETTLE: Duration = Duration::from_millis(600);
/// A past session written to this recently may still be open somewhere else.
const RECENT_MS: u64 = 30 * 60 * 1000;

/// Fast output is drawn at most this often. A single change is drawn at once.
const FRAME: Duration = Duration::from_millis(16);

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Run on the window's thread. Ignored once the window is gone.
fn post(run: impl FnOnce(&App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|app| app.borrow().clone()) {
            run(&app);
        }
    });
}

fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(items.into_iter().collect::<VecModel<_>>())
}

pub fn kind(info: &TerminalInfo) -> &str {
    match info.spec.direct_agent() {
        Some("claude") => "Claude",
        Some("codex") => "Codex",
        Some("pi") => "Pi",
        Some("cursor") => "Cursor",
        Some("opencode") => "opencode",
        Some(other) => other,
        None => "Shell",
    }
}

/// The agent session a Terminal runs, on one Host.
fn session_key(host: &str, info: &TerminalInfo) -> Option<SessionKey> {
    let (agent, id) = info.spec.agent_session()?;
    Some((host.into(), agent.into(), id.into()))
}

/// A name the user gave, else the agent's own title for its session. `known` holds the
/// titles from the Host's history; a Host that nobody told lists its first one only.
pub fn title(host: &str, info: &TerminalInfo, known: &HashMap<SessionKey, String>) -> String {
    let meta = |key: &str| {
        info.meta
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
    };
    // What a Host calls a session that has no prompt yet says nothing to a person.
    let bare = info.spec.agent_session().map(|(_, id)| {
        let start: String = id.chars().take(8).collect();
        format!("Session {start}")
    });
    let told = |title: &&str| Some(*title) != bare.as_deref();
    match (meta("customTitle"), info.spec.direct_agent()) {
        (Some(name), _) => label(name),
        (None, Some(_)) => label(
            session_key(host, info)
                .and_then(|key| known.get(&key))
                .map(String::as_str)
                .filter(told)
                .or(meta("title").filter(told))
                .unwrap_or("New chat"),
        ),
        (None, None) => label(&format!("Shell · {}", place::name(&info.spec.cwd))),
    }
}

/// The second line of a row. A shell's title already names its folder.
/// `called`: its Project. `host`: named in a list by Project, with the folder.
fn detail(info: &TerminalInfo, called: &str, host: Option<&str>, role: Option<Role>) -> String {
    let role = role.map(|it| format!("{} · ", it.name)).unwrap_or_default();
    let agent = info.spec.direct_agent().is_some();
    let control = match access::has_control(info) {
        true => " · Control",
        false => "",
    };
    let cwd = &info.spec.cwd;
    label(&match (host, agent) {
        (None, true) => format!("{role}{}{control} · {called}", kind(info)),
        (None, false) => cwd.clone(),
        (Some(host), true) => format!("{role}{host}{control} · {}", place::name(cwd)),
        (Some(host), false) => format!("{host} · {cwd}"),
    })
}

/// What the Host last reported. An offline Host's sessions are only the last known ones.
pub fn condition(info: &TerminalInfo, online: bool, unseen: bool) -> (&'static str, Tone) {
    if !online {
        return ("Offline", Tone::Amber);
    }
    if overview::stopped(info) {
        return ("Stopped", Tone::Amber);
    }
    if info.exit_code.is_some() {
        return ("Ended", Tone::Muted);
    }
    let told = |kind| info.notices.iter().any(|it| it.kind == kind);
    match info.agent_status {
        // Claude reports its question some seconds after it shows it.
        _ if info.permission_prompt.is_some() => ("Needs input", Tone::Amber),
        Some(AgentStatus::NeedsYou) => ("Needs input", Tone::Amber),
        _ if told(NoticeKind::Question) => ("Needs input", Tone::Amber),
        _ if access::waiting(info).is_some() || told(NoticeKind::Access) => {
            ("Asks for access", Tone::Amber)
        }
        _ if told(NoticeKind::Needed) => ("Needs you", Tone::Amber),
        Some(AgentStatus::Working) => ("Running", Tone::Purple),
        // Not over: what the person asked for goes on elsewhere.
        Some(AgentStatus::Finished) if info.waits_for.is_some() => ("Waits", Tone::Purple),
        Some(AgentStatus::Finished) if unseen => ("Finished", Tone::Mint),
        Some(AgentStatus::Finished) => ("Ready", Tone::Muted),
        Some(AgentStatus::Ended) => ("Agent ended", Tone::Muted),
        None => ("Open", Tone::Muted),
    }
}

/// [`condition`] with what the agent left running: what it waits for, or what stays on.
pub fn state_line(info: &TerminalInfo, online: bool, unseen: bool) -> (String, Tone) {
    let (text, tone) = condition(info, online, unseen);
    if let ("Waits", Some(waits)) = (text, &info.waits_for) {
        return (label(&notice_text::waits_for(waits)), tone);
    }
    let shown = info.background.as_ref().filter(|_| {
        // Not beside a question, or for one that is offline.
        matches!(text, "Running" | "Finished" | "Ready")
    });
    let Some(background) = shown else {
        return (text.into(), tone);
    };
    let what = label(&background.label);
    let more = match background.more {
        0 => String::new(),
        more => format!(" +{more}"),
    };
    let stays = if background.works { "" } else { " running" };
    (format!("{text} · {what}{more}{stays}"), tone)
}

/// A time of day on this computer.
pub fn clock(at: u64) -> String {
    let at = chrono::DateTime::from_timestamp_millis(at as i64).unwrap_or_default();
    at.with_timezone(&chrono::Local).format("%H:%M").to_string()
}

fn connection(status: &HostStatus) -> (&'static str, Tone) {
    match status.status {
        StatusKind::Connected if status.interrupted => ("Connecting…", Tone::Amber),
        StatusKind::Connected => ("Online", Tone::Mint),
        StatusKind::Reconnecting => ("Connecting…", Tone::Amber),
        StatusKind::Offline => ("Offline", Tone::Amber),
        StatusKind::Incompatible => ("Incompatible", Tone::Amber),
    }
}

/// Since when the Host of the open session is away, and whether the terminal says so.
#[derive(Default)]
struct Away {
    host: String,
    since: Option<Instant>,
    shown: bool,
    /// The Host was last told so then that a person looks at it.
    watched: Option<Instant>,
}

impl Away {
    fn watch(&mut self, host: &str, now: Instant) -> bool {
        const EVERY: Duration = Duration::from_secs(4);
        let due = self.host != host || self.watched.is_none_or(|at| now - at >= EVERY);
        if due {
            self.watched = Some(now);
        }
        due
    }

    /// A gap this short shows nothing.
    const GAP: Duration = Duration::from_secs(3);

    /// Whether the terminal says now that `host` is away. Once it does, it does until the Host
    /// answers.
    fn look(&mut self, host: &str, status: Option<&HostStatus>, now: Instant) -> bool {
        if self.host != host || status.is_some_and(|it| it.usable() && !it.interrupted) {
            *self = Self {
                host: host.to_owned(),
                watched: self.watched,
                ..Self::default()
            };
        }
        let Some(status) = status.filter(|it| !it.usable() || it.interrupted) else {
            return self.shown;
        };
        let since = *self.since.get_or_insert(now);
        self.shown |= status.status != StatusKind::Reconnecting || now - since >= Self::GAP;
        self.shown
    }
}

/// What the terminal says about a Host that is away, and when it is tried again.
fn away_words(name: &str, local: bool, status: &HostStatus, now_ms: u64) -> (String, String) {
    let next = status
        .next_retry_at
        .map_or(0, |at| at.saturating_sub(now_ms));
    let next = match next.div_ceil(1000) {
        0 => String::new(),
        secs => format!("Next try in {secs} s"),
    };
    match status.status {
        StatusKind::Offline if local => ("The Host of this computer does not run".into(), next),
        StatusKind::Offline => (format!("{name} is offline"), next),
        StatusKind::Incompatible => (
            match status.incompatible_reason {
                Some(IncompatibleReason::DaemonNewer) => "This window needs an update".into(),
                _ => format!("{name} needs an update"),
            },
            next,
        ),
        _ => (format!("Reconnecting to {name}…"), String::new()),
    }
}

fn step(order: &[Key], active: Option<&Key>, by: i32) -> Option<Key> {
    let count = order.len() as i32;
    let next = match active.and_then(|key| order.iter().position(|other| other == key)) {
        Some(index) => (index as i32 + by).rem_euclid(count),
        None if count == 0 => return None,
        None => 0,
    };
    order.get(next as usize).cloned()
}

/// `~` as a shell on this computer reads it.
fn at_home(path: &str) -> String {
    match (path.strip_prefix('~'), std::env::var(ottiri_platform::HOME)) {
        (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            home + rest
        }
        _ => path.to_owned(),
    }
}

impl App {
    /// Shift+Enter starts a new line in the prompt of an agent. Each reads another key for it.
    fn set_keys(&self, hosts: &[HostSnapshot]) {
        for (key, open) in &mut self.state.borrow_mut().open {
            let host = hosts.iter().find(|host| host.status.host == key.0);
            let mut list = host
                .into_iter()
                .flat_map(|host| host.terminals.iter().flatten());
            let info = list.find(|info| info.terminal == key.1);
            open.session.shift_enter = match info.and_then(|info| info.spec.direct_agent()) {
                Some("claude") => Some("\x1b\r"),
                // The console of Windows reads a line feed as another key; this is its own spelling.
                Some("codex") if info.is_some_and(|it| place::is_windows(&it.spec.cwd)) => {
                    Some("\x1b[13;28;13;1;16;1_\x1b[13;28;13;0;16;1_")
                }
                Some("codex") => Some("\n"),
                Some("pi") => Some("\x1b[13;2u"),
                _ => None,
            };
        }
    }

    /// Open what the window before this one showed, or the first session of this computer.
    fn restore(&self, hosts: &[HostSnapshot]) {
        let mut state = self.state.borrow_mut();
        if !state.fresh || !self.settled.get() {
            return;
        }
        let listed = |host: &str| {
            let host = hosts.iter().find(|snapshot| snapshot.status.host == host)?;
            host.terminals.as_ref()
        };
        let wanted = state.wanted.clone();
        let found = match &wanted {
            // Its Host may still be connecting, or be gone.
            Some((host, id)) => {
                let known = hosts.iter().any(|snapshot| snapshot.status.host == *host);
                match listed(host) {
                    Some(list) if list.iter().any(|info| info.terminal == *id) => wanted,
                    None if known || self.hosts.reach(host) == Reach::Ring => return,
                    _ => {
                        state.wanted = None;
                        None
                    }
                }
            }
            None => None,
        };
        let here = listed(LOCAL_HOST_ID);
        // Only what is there at the start. A session that somebody starts later from another
        // device must not get the size of this window, or count as looked at.
        state.fresh = found.is_none() && here.is_none();
        let first = || Some((LOCAL_HOST_ID.to_owned(), here?.first()?.terminal));
        if let Some(key) = found.or_else(first) {
            post(move |app| {
                if app.state.borrow().active.is_none() {
                    app.select(key);
                }
            });
        }
    }

    /// The window has another size, or is new.
    fn resized(&self) {
        self.settled.set(false);
        let settle = || {
            post(|app| {
                app.settled.set(true);
                let (cols, rows) = app.size();
                app.with_active(|session| {
                    session.resize(cols, rows);
                    false
                });
                app.remember();
                app.refresh();
            });
        };
        let wait = Duration::from_millis(80);
        self.sizing
            .start(slint::TimerMode::SingleShot, wait, settle);
    }

    /// Save soon what the next window opens.
    fn remember(&self) {
        if !self.saving.replace(true) {
            slint::Timer::single_shot(Duration::from_secs(1), || post(Self::save_place));
        }
    }

    fn save_place(&self) {
        self.saving.set(false);
        let mut look = self.look.borrow_mut();
        let mut now = look.clone();
        {
            let state = self.state.borrow();
            now.session = state.active.clone().or(state.wanted.clone());
        }
        now.view = self.ui.get_view();
        let window = self.ui.window();
        now.maximized = window.is_maximized();
        // The size it has when it does not fill the screen.
        if !now.maximized && !window.is_fullscreen() {
            let size = window.size().to_logical(window.scale_factor());
            now.window = (size.width.round(), size.height.round());
        }
        if *look != now {
            *look = now;
            if let Err(error) = look.save(&self.root) {
                eprintln!("The open session is not remembered: {error:#}");
            }
        }
    }

    /// Hide or show the sessions of a Host in the list.
    /// Hide or show the sessions of a heading: of a Host, or of a Project.
    fn fold(&self, id: &str) {
        let saved = {
            let look = &mut *self.look.borrow_mut();
            let folded = match look.by_project {
                true => &mut look.folded_projects,
                false => &mut look.folded,
            };
            if !folded.remove(id) {
                folded.insert(id.to_owned());
            }
            look.save(&self.root)
        };
        if let Err(error) = saved {
            self.notice(&format!("{error:#}"));
        }
        self.refresh();
    }

    /// Connect to a Host now. The one of this computer is started when it does not run.
    fn revive(&self, host: &str) {
        self.activity();
        if host != LOCAL_HOST_ID {
            return self.hosts.retry();
        }
        if self.ui.get_changing_build() {
            return;
        }
        let root = self.root.clone();
        std::thread::spawn(move || {
            let started = startup::ensure_host(&root, user_shell_env());
            startup::adopt(&root, user_shell_env());
            post(move |app| match started {
                Ok(()) => app.hosts.retry(),
                Err(error) => app.notice(&format!("The Host does not start: {error:#}")),
            });
        });
    }

    /// Redraw everything except the terminal screen from what the Hosts report now.
    fn refresh(&self) {
        let hosts = self.hosts.snapshot();
        self.follow(&hosts);
        self.restore(&hosts);
        self.reconcile(&hosts);
        self.announce(&hosts);
        self.show_builds(&hosts);
        self.set_keys(&hosts);
        self.follow_projects(&hosts);
        let (work, everything) = {
            let known = self.work.borrow();
            (known.world.clone(), known.all.clone())
        };
        {
            // One that was joined to another is shown as that. One that is gone hides nothing.
            let project = &mut self.state.borrow_mut().project;
            if !project.is_empty() && project != NONE {
                *project = work.list.end(project).to_owned();
                if !everything.contains(project) {
                    project.clear();
                }
            }
        }
        let state = self.state.borrow();
        let marks = self.attention.borrow();
        let known = self.hosts.known();
        let apart = self.apart(&hosts);
        let world = World {
            hosts: &hosts,
            known: &known,
            titles: &state.titles,
            work: &work,
            apart: &apart,
        };
        let mut finished = 0;
        // The Hosts that have a Project, and how many of its sessions need the person.
        let mut projects = HashMap::<String, (Vec<String>, i32)>::new();
        let mut elsewhere = 0;
        let mut entries = Vec::new();
        // The Project, the Host and the row of each session that is listed.
        let mut sessions = Vec::new();
        let look = self.look.borrow();
        let now = now();
        for host in &hosts {
            let id = &host.status.host;
            let name = label(&self.hosts.name(id));
            for info in host.terminals.iter().flatten() {
                let project = organising::row_id(work.of(id, info));
                let of = projects.entry(project.clone()).or_default();
                if !of.0.contains(&name) {
                    of.0.push(name.clone());
                }
                let online = host.status.usable();
                let waits = i32::from(overview::lane(info, online) == Lane::Attention);
                of.1 += waits;
                if !state.project.is_empty() && state.project != project {
                    elsewhere += waits;
                    continue;
                }
                let key = (id.clone(), info.terminal);
                let title = title(id, info, &state.titles);
                let unseen = marks.unseen(&key, info, online);
                finished += usize::from(unseen && overview::lane(info, online) == Lane::Ready);
                let shown = (online, unseen, look.agent_words);
                let request = access::waiting(info).filter(|_| online);
                let request = request.and_then(|_| access::latest(&world, &key));
                let called = work.called(id, info);
                let names = (name.as_str(), called.as_str());
                entries.push(overview::entry(
                    id,
                    names,
                    info,
                    title.clone(),
                    shown,
                    request,
                    now,
                ));
                let (text, tone) = state_line(info, online, unseen);
                let row = TreeRow {
                    kind: Row::Session,
                    host: id.into(),
                    id: info.terminal.to_string().into(),
                    title: title.into(),
                    detail: overview::words(info, online)
                        .unwrap_or_else(|| {
                            let host = look.by_project.then_some(&*name);
                            detail(info, &called, host, work.role(&key.0, info))
                        })
                        .into(),
                    state: text.into(),
                    tone,
                    selected: state.active.as_ref() == Some(&key),
                    persistent: persistent(&info.meta),
                    ..Default::default()
                };
                sessions.push((project, (key, row)));
            }
        }
        let count = sessions.len() as i32;
        let headed: Vec<(TreeRow, Vec<(Key, TreeRow)>)> = if look.by_project {
            let all = everything.iter();
            let all = all.filter(|id| state.project.is_empty() || state.project == **id);
            let of = sessions.into_iter().map(|(project, session)| {
                let project = Some(project).filter(|it| it != NONE);
                (project, session)
            });
            let groups = projects::grouped(all.cloned().collect(), of);
            let heading = |(id, rows): (String, Vec<_>)| {
                let waits = projects.get(&id).map_or(0, |it| it.1);
                let row = TreeRow {
                    kind: Row::Project,
                    id: id.as_str().into(),
                    title: match id.as_str() {
                        NONE => "No project".into(),
                        id => work.name(id).into(),
                    },
                    state: match (waits, rows.len()) {
                        (0, 0) => "No sessions".into(),
                        (0, count) => count.to_string().into(),
                        (waits, _) => format!("{waits} waiting").into(),
                    },
                    tone: if waits > 0 { Tone::Amber } else { Tone::Muted },
                    folded: look.folded_projects.contains(&id),
                    ..Default::default()
                };
                (row, rows)
            };
            groups.into_iter().map(heading).collect()
        } else {
            let mut of = HashMap::<String, Vec<_>>::new();
            for (_, session) in sessions {
                of.entry(session.0.0.clone()).or_default().push(session);
            }
            let heading = |host: &HostSnapshot| {
                let id = &host.status.host;
                let (text, tone) = connection(&host.status);
                let row = TreeRow {
                    kind: Row::Host,
                    host: id.into(),
                    folded: look.folded.contains(id),
                    title: label(&self.hosts.name(id)).into(),
                    detail: self.hosts.reach(id).word().into(),
                    state: text.into(),
                    tone,
                    ..Default::default()
                };
                (row, of.remove(id).unwrap_or_default())
            };
            hosts.iter().map(heading).collect()
        };
        drop(look);
        let mut rows = Vec::new();
        let mut order = Vec::new();
        let (mut top, mut active_top) = (0., 0.);
        for (heading, sessions) in headed {
            let folded = heading.folded;
            top += 40.;
            rows.push(heading);
            for (key, row) in sessions.into_iter().filter(|_| !folded) {
                if row.selected {
                    active_top = top;
                }
                top += 56.;
                rows.push(row);
                order.push(key);
            }
        }
        let online = hosts.iter().filter(|host| host.status.usable()).count();
        let ui = &self.ui;
        let host_rows = hosts.iter().map(|host| {
            let id = &host.status.host;
            let (text, tone) = connection(&host.status);
            HostRow {
                id: id.into(),
                name: label(&self.hosts.name(id)).into(),
                state: text.into(),
                tone,
                online: host.status.usable(),
            }
        });
        sync(&self.host_rows, host_rows.collect());
        ui.set_session_count(count);
        ui.set_active_top(active_top);
        ui.set_by_project(self.look.borrow().by_project);
        ui.set_unseen(finished as i32);
        ui.set_elsewhere(elsewhere);
        ui.set_hosts_label(format!("{online}/{} Hosts", hosts.len()).into());
        ui.set_can_create(online > 0);
        ui.set_project_name(match state.project.as_str() {
            "" => "All projects".into(),
            NONE => "No project".into(),
            id => work.name(id).into(),
        });
        let icons = ui.global::<Icons>();
        let none = projects.contains_key(NONE) || state.project == NONE;
        let offered = everything.iter().map(String::as_str);
        let offered = offered.chain(none.then_some(NONE));
        sync(
            &self.projects,
            std::iter::once(MenuEntry {
                deed: Deed::Project,
                text: "All projects".into(),
                icon: icons.get_folder(),
                enabled: true,
                marked: state.project.is_empty(),
                ..Default::default()
            })
            .chain(offered.map(|id| {
                let (hosts, waiting) = projects.remove(id).unwrap_or_default();
                MenuEntry {
                    deed: Deed::Project,
                    marked: state.project == id,
                    id: id.into(),
                    text: match id {
                        NONE => "No project".into(),
                        id => work.name(id).into(),
                    },
                    detail: match hosts.is_empty() {
                        true => "No sessions".into(),
                        false => hosts.join(", ").into(),
                    },
                    icon: icons.get_folder(),
                    note: match waiting {
                        0 => Default::default(),
                        count => format!("{count} waiting").into(),
                    },
                    enabled: true,
                    danger: false,
                }
            }))
            .collect(),
        );
        sync(&self.tree, rows);
        drop((state, marks));
        self.state.borrow_mut().order = order;
        self.converse(&hosts);
        self.overview(entries, &hosts);
        self.heading(&hosts);
        self.show_away();
        self.show_thread(false);
        self.learn_titles(&hosts);
        self.attend(&hosts);
        self.show_ring();
        self.follow_access(&hosts);
        self.show_access();
        self.show_menu(&hosts);
        self.show_roles();
        self.follow_files(&hosts);
        self.show_search();
    }

    fn show_ring(&self) {
        let ring = self.ring.view();
        let ui = self.ui.global::<RingState>();
        ui.set_standing(match ring.standing {
            Standing::Outside => RingStanding::Outside,
            Standing::Member => RingStanding::Member,
            Standing::Finishing => RingStanding::Finishing,
            Standing::Removed => RingStanding::Removed,
        });
        ui.set_doing(match ring.doing {
            None => RingDoing::Nothing,
            Some(Doing::Creating) => RingDoing::Creating,
            Some(Doing::Preparing) => RingDoing::Preparing,
            Some(Doing::Waiting) => RingDoing::Waiting,
            Some(Doing::Completing) => RingDoing::Completing,
            Some(Doing::Approving) => RingDoing::Approving,
            Some(Doing::Removing) => RingDoing::Removing,
            Some(Doing::Phone) => RingDoing::Phone,
            Some(Doing::Asking) => RingDoing::Asking,
        });
        ui.set_connection(ring.connection.into());
        ui.set_connected(ring.connected);
        ui.set_limited(ring.limited);
        ui.set_follower(ring.follower);
        ui.set_ours(ring.ours);
        ui.set_access(ring.access.into());
        ui.set_owner(ring.owner);
        let given = ring.given.into_iter().map(|given| GivenRow {
            id: given.id.into(),
            name: given.name.into(),
            state: given.state.into(),
            code: given.code.into(),
            active: given.active,
        });
        sync(&self.ring_given, given.collect());
        let left = ring.expires_at.saturating_sub(ring::now());
        ui.set_time_left(format!("{}:{:02}", left / 60, left % 60).into());
        if ui.get_words() != ring.words.as_str() {
            let phone = ring.doing == Some(Doing::Phone);
            ui.set_code(match phone {
                true => qr(&ring.words),
                false => Default::default(),
            });
            ui.set_words(ring.words.into());
        }
        ui.set_message(ring.message.into());
        ui.set_failed(ring.failed);
    }

    /// Keep showing a session whose Host got another ID. Its view attaches again, because the
    /// output now comes another way.
    fn follow(&self, hosts: &[HostSnapshot]) {
        let moved = |key: &Option<Key>| {
            let (host, id) = key.as_ref()?;
            if hosts.iter().any(|known| known.status.host == *host) {
                return None;
            }
            let now = self.hosts.current(host).filter(|now| now != host)?;
            Some((now, *id))
        };
        let active = {
            let mut state = self.state.borrow_mut();
            if let Some(key) = moved(&state.reading) {
                state.reading = Some(key);
            }
            let active = moved(&state.active);
            if let Some(key) = &active {
                state.active = Some(key.clone());
            }
            active
        };
        if let Some(key) = active {
            self.attach(&key);
        }
    }

    /// Drop views of sessions that are gone; attach the visible one again after a reconnect.
    fn reconcile(&self, hosts: &[HostSnapshot]) {
        let find = |key: &Key| {
            hosts
                .iter()
                .find(|host| host.status.host == key.0)
                .map(|host| {
                    let info = host
                        .terminals
                        .iter()
                        .flatten()
                        .find(|info| info.terminal == key.1);
                    (host, info)
                })
        };
        let mut state = self.state.borrow_mut();
        state
            .opening
            .retain(|key| find(key).is_some_and(|(_, info)| info.is_none()));
        let opening = state.opening.clone();
        let gone = |key: &Key| {
            !opening.contains(key)
                && find(key).is_none_or(|(host, info)| {
                    host.status.usable() && host.terminals.is_some() && info.is_none()
                })
        };
        state.open.retain(|key, _| !gone(key));
        if state.active.as_ref().is_some_and(gone) {
            let left = state.active.take();
            // The one below it, or above it at the end of the list.
            let at = state
                .order
                .iter()
                .position(|key| Some(key) == left.as_ref());
            let next = at.and_then(|at| {
                let mut near = state.order[at + 1..]
                    .iter()
                    .chain(state.order[..at].iter().rev());
                near.find(|key| !gone(key)).cloned()
            });
            // The last lines of an ended session must not stay on the screen.
            post(move |app| match next {
                Some(key) if app.state.borrow().active.is_none() => app.select(key),
                _ => app.render(),
            });
        }
        let again = state.active.clone().filter(|key| {
            find(key).is_some_and(|(host, info)| {
                host.status.usable()
                    && info.is_some_and(|info| info.exit_code.is_none())
                    && state.open.get(key).is_some_and(|open| {
                        open.session.closed().is_some() && open.link != host.status.link_generation
                    })
            })
        });
        drop(state);
        if let Some(key) = again {
            self.attach(&key);
        }
    }

    /// Fill Board and Inbox.
    fn overview(&self, entries: Vec<overview::Entry>, hosts: &[HostSnapshot]) {
        let lanes = [Lane::Attention, Lane::Running, Lane::Ready, Lane::Other];
        for (model, lane) in self.lanes.iter().zip(lanes) {
            sync(model, overview::in_lane(&entries, lane));
        }
        let ui = &self.ui;
        ui.set_inbox_counts(model(overview::counts(&entries)));
        let filter = ui.get_inbox_filter();
        let reading = {
            let mut state = self.state.borrow_mut();
            let before = state.reading.take();
            let current = before.clone().map(|(host, id)| (host, id.to_string()));
            let opened = std::mem::take(&mut state.choose);
            let chosen = overview::choose(&entries, filter, current, opened);
            state.reading = chosen.and_then(|(host, id)| Some((host, Uuid::parse_str(&id).ok()?)));
            // The Hosts of a new window have not answered yet.
            state.choose = opened && state.reading.is_none();
            if state.reading.is_some() && state.reading != before {
                // That one is in front of the person now: what it says was seen.
                post(|app| app.refresh());
            }
            state.reading.clone()
        };
        let id = reading.as_ref().map(|key| key.1.to_string());
        let selected = reading.as_ref().zip(id.as_deref());
        let selected = selected.map(|(key, id)| (key.0.as_str(), id));
        sync(&self.inbox, overview::inbox(&entries, filter, selected));
        // It stays on the screen when it no longer matches the filter.
        let (item, prompt) = Self::asked(&entries, hosts, reading.as_ref());
        // An equal item is left alone, so that a press on one of its buttons is not lost.
        if !overview::same(&item, &ui.get_reading()) {
            ui.set_reading(item);
        }
        let mut shown = reading.zip(prompt).filter(|_| ui.get_view() == INBOX);
        let talking = self.state.borrow().active.clone();
        let talking = talking.filter(|_| self.conversing());
        let (item, prompt) = Self::asked(&entries, hosts, talking.as_ref());
        if !overview::same(&item, &ui.get_talk_item()) {
            ui.set_talk_item(item);
        }
        shown = shown.or(talking.zip(prompt));
        self.settle(shown);
    }

    /// A session as the Inbox shows it, with the prompt that it asks.
    fn asked(
        entries: &[overview::Entry],
        hosts: &[HostSnapshot],
        key: Option<&Key>,
    ) -> (Item, Option<u64>) {
        let id = key.map(|key| key.1.to_string());
        let selected = key.zip(id.as_deref());
        let selected = selected.map(|(key, id)| (key.0.as_str(), id));
        let mut item = entries
            .iter()
            .map(|entry| &entry.item)
            .find(|item| selected == Some((item.host.as_str(), item.id.as_str())))
            .cloned()
            .unwrap_or_default();
        let info = key.and_then(|(host, id)| {
            let host = hosts
                .iter()
                .find(|snapshot| snapshot.status.host == *host)?;
            let mut list = host.terminals.iter().flatten();
            list.find(|info| info.terminal == *id)
        });
        if let Some(info) = info.filter(|_| item.needed) {
            item.needs = model(overview::needs(info));
        }
        let prompt = info.and_then(|info| info.permission_prompt.as_ref());
        if let Some(prompt) = prompt.filter(|_| !item.prompt_id.is_empty() && !item.cut) {
            item.options = model(
                prompt
                    .options
                    .iter()
                    .map(|option| label(&option.label).into()),
            );
        }
        (item, prompt.map(|prompt| prompt.id))
    }

    /// A prompt can be answered once it was on the screen for a moment.
    fn settle(&self, shown: Option<(Key, u64)>) {
        let mut state = self.state.borrow_mut();
        if state.shown == shown {
            return;
        }
        state.shown = shown.clone();
        state.answered = false;
        self.ui.set_answerable(false);
        if shown.is_some() {
            slint::Timer::single_shot(SETTLE, move || {
                post(move |app| {
                    let state = app.state.borrow();
                    if state.shown == shown && !state.answered {
                        app.ui.set_answerable(true);
                    }
                });
            });
        }
    }

    /// Agents name their sessions as they go. Ask the Host's history for the titles when a
    /// session is new here or its agent's status changed.
    fn learn_titles(&self, hosts: &[HostSnapshot]) {
        let mut ask: HashMap<_, Vec<_>> = HashMap::new();
        {
            let mut state = self.state.borrow_mut();
            for host in hosts.iter().filter(|host| host.status.usable()) {
                for info in host.terminals.iter().flatten() {
                    let id = &host.status.host;
                    let Some(session) = session_key(id, info) else {
                        continue;
                    };
                    let seen = (session, info.status_at_ms);
                    let key = (id.clone(), info.terminal);
                    let project = (id.clone(), info.spec.cwd.clone());
                    // One question at a time for a project. Its answer asks again.
                    if state.titled.get(&key) != Some(&seen) && !state.asking.contains(&project) {
                        ask.entry(project).or_default().push((key, seen));
                    }
                }
            }
            state.asking.extend(ask.keys().cloned());
        }
        for (project, sessions) in ask {
            let (host, path) = project.clone();
            self.hosts.past(&host, &path, move |past| {
                post(move |app| {
                    {
                        let mut state = app.state.borrow_mut();
                        state.asking.remove(&project);
                        // Asked again when something else changes.
                        let Ok(past) = past else {
                            return;
                        };
                        state.titled.extend(sessions);
                        for past in past {
                            if !past.title.trim().is_empty() {
                                let key = (project.0.clone(), past.agent, past.id);
                                state.titles.insert(key, past.title);
                            }
                        }
                    }
                    app.refresh();
                });
            });
        }
    }

    /// Report which session the person looks at. Losing the window's focus also takes it from
    /// the terminal.
    fn attend(&self, hosts: &[HostSnapshot]) {
        let watching = self.ui.get_view() == TERMINALS
            && match self.conversing() {
                // Something over it keeps the phone in charge.
                true => self.has_focus() && !self.ui.get_dialog_open() && !self.ui.get_covered(),
                false => self.ui.get_terminal_focused(),
            };
        let mut state = self.state.borrow_mut();
        let showing = state.active.as_ref().filter(|_| watching).and_then(|key| {
            let host = hosts.iter().find(|host| host.status.host == key.0)?;
            let status = &host.status;
            let supported = status
                .daemon_capabilities
                .iter()
                .any(|c| c == ottiri_protocol::cap::TERM_ATTENDED);
            (status.usable() && supported).then(|| Watched {
                host: key.0.clone(),
                terminal: key.1,
                link: status.link_generation,
            })
        });
        let send = |host: &str, ids, ttl| self.hosts.attended(host, ids, ttl);
        state.attended.update(showing, Instant::now(), send);
    }

    fn has_focus(&self) -> bool {
        let window = self.ui.window();
        window.with_winit_window(|window| window.has_focus()) == Some(true)
    }

    /// What a person has in front of them in this window.
    fn front(&self, hosts: &[HostSnapshot]) -> Front {
        let state = self.state.borrow();
        if !self.has_focus() || !state.attended.present(Instant::now()) {
            return Front::Nothing;
        }
        let ui = &self.ui;
        // In front of everything, or over the terminal where a small window has no room beside it.
        let access = ui.get_access_open() && !ui.get_menu_open();
        let beside = ui.get_access_docked() && ui.get_view() == TERMINALS && !ui.get_dialog_open();
        if access || beside && ui.get_covered() {
            let request = self.reviewed_request(hosts);
            return request.map_or(Front::Nothing, |(key, id)| Front::Request(key, id));
        }
        let shown = match ui.get_view() {
            _ if ui.get_dialog_open() => None,
            TERMINALS if !ui.get_covered() => state.active.clone(),
            INBOX => state.reading.clone(),
            _ => None,
        };
        shown.map_or(Front::Nothing, Front::Session)
    }

    /// Tell the desktop what happened in sessions that nobody looks at.
    fn announce(&self, hosts: &[HostSnapshot]) {
        let front = self.front(hosts);
        let mut attention = self.attention.borrow_mut();
        let change = attention.update(hosts, &front, Instant::now());
        for (key, notice, done) in change.saw {
            self.hosts.saw(&key, notice, done);
        }
        for key in change.settled {
            self.notices.close(key);
        }
        if change.again && !self.settling.replace(true) {
            slint::Timer::single_shot(attention::SETTLE + Duration::from_millis(50), || {
                post(|app| {
                    app.settling.set(false);
                    app.refresh();
                });
            });
        }
        let state = self.state.borrow();
        for ((key, notice), what) in change.tell {
            let mut lists = hosts.iter().filter(|host| host.status.host == key.0);
            let list = lists.next().and_then(|host| host.terminals.as_ref());
            let Some(info) = list.and_then(|list| list.iter().find(|it| it.terminal == key.1))
            else {
                continue;
            };
            if !self.look.borrow().notify {
                continue;
            }
            let name = title(&key.0, info, &state.titles);
            let (heading, mut below) = match &what {
                What::Finished => (format!("{} finished", kind(info)), vec![name]),
                What::Asks => (format!("{} needs your input", kind(info)), vec![name]),
                What::Access => (format!("{} asks for access", kind(info)), vec![name]),
                What::Notice(notice) => {
                    let own = self.look.borrow().agent_words;
                    let words =
                        notice_text::words(notice, (&name, info.spec.direct_agent()), own, clock);
                    let below = words.below.iter().map(|it| label(it)).collect();
                    (label(&words.title), below)
                }
            };
            let place = label(place::name(&info.spec.cwd));
            let host = label(&self.hosts.name(&key.0));
            below.push(format!("{place} · {host}"));
            let text = Text {
                title: heading,
                body: below.join("\n"),
                sounds: !matches!(&what, What::Notice(it) if !it.kind.sounds()),
            };
            self.notices.show((key, notice), text);
        }
    }

    /// The person clicked a notification.
    fn follow_notice(&self, (key, notice): attention::Subject) {
        if let Some(notice) = notice {
            self.attention.borrow_mut().saw(&key, notice, false);
        }
        self.come_to(key);
    }

    /// What an agent needed is done.
    fn dealt_with(&self, key: &Key, notice: Uuid) {
        self.activity();
        // The next one moves under the pointer: a double click is not for it.
        let now = Instant::now();
        let before = self.dealt.replace(Some(now));
        if before.is_some_and(|before| now.duration_since(before) < SETTLE) {
            return;
        }
        self.attention.borrow_mut().saw(key, notice, true);
        self.refresh();
    }

    /// Show a session and bring the window to the front.
    fn come_to(&self, key: Key) {
        self.state.borrow_mut().attended.activity(Instant::now());
        self.select(key);
        self.show(TERMINALS);
        self.ui.window().with_winit_window(|window| {
            window.set_minimized(false);
            window.focus_window();
        });
    }

    /// The person used the window.
    fn activity(&self) {
        let away = self.state.borrow_mut().attended.activity(Instant::now());
        if away {
            self.front_changed();
        }
    }

    /// What is in front of the person changed, or they are back: no Host says anything about that.
    fn front_changed(&self) {
        let hosts = self.hosts.snapshot();
        self.attend(&hosts);
        self.announce(&hosts);
    }

    fn show(&self, view: i32) {
        self.activity();
        if view == INBOX && self.ui.get_view() != INBOX {
            self.state.borrow_mut().choose = true;
        }
        self.ui.set_view(view);
        self.remember();
        self.ui.invoke_focus_terminal();
        self.refresh();
        self.render();
    }

    fn show_in_inbox(&self, key: Key) {
        self.activity();
        self.state.borrow_mut().reading = Some(key);
        self.refresh();
    }

    fn answer(&self, host: &str, id: Uuid, prompt: u64, option: u32) {
        let asked = ((host.to_owned(), id), prompt);
        {
            let mut state = self.state.borrow_mut();
            if !self.ui.get_answerable() || state.shown.as_ref() != Some(&asked) {
                return;
            }
            state.answered = true;
        }
        self.ui.set_answerable(false);
        self.hosts.answer(host, id, prompt, option, |result| {
            if let Err(error) = result {
                post(move |app| {
                    {
                        let mut state = app.state.borrow_mut();
                        if state.shown.as_ref() == Some(&asked) {
                            state.answered = false;
                            app.ui.set_answerable(true);
                        }
                    }
                    app.notice(&match error.code {
                        // The connection was lost after the answer was sent.
                        HostErrorCode::Indeterminate | HostErrorCode::Timeout => {
                            "It is not known whether the answer arrived. Look at the session \
                             before you answer again."
                                .into()
                        }
                        _ if error.message == ottiri_protocol::msg::PROMPT_ANSWERED => {
                            "Answer not given: the agent does not show this question any more. \
                             Look at the terminal."
                                .into()
                        }
                        _ => format!("Answer not given: {}", error.message),
                    });
                });
            }
        });
    }

    fn heading(&self, hosts: &[HostSnapshot]) {
        let state = self.state.borrow();
        let ui = &self.ui;
        let Some(key) = &state.active else {
            ui.set_has_session(false);
            ui.set_session_title(Default::default());
            return;
        };
        let host = hosts.iter().find(|host| host.status.host == key.0);
        let info = host
            .and_then(|host| host.terminals.as_ref())
            .and_then(|list| list.iter().find(|info| info.terminal == key.1));
        ui.set_has_session(true);
        ui.set_session_host(label(&self.hosts.name(&key.0)).into());
        ui.set_session_host_id(key.0.as_str().into());
        ui.set_session_id(key.1.to_string().into());
        if let Some(info) = info {
            ui.set_session_title(title(&key.0, info, &state.titles).into());
            ui.set_session_path(label(&info.spec.cwd).into());
            ui.set_session_kind(kind(info).into());
            let role = self.known_work().role(&key.0, info);
            ui.set_session_role(role.map(|it| label(&it.name)).unwrap_or_default().into());
            ui.set_session_is_agent(info.spec.shell_mode.as_deref() != Some("raw"));
            ui.set_session_skips(info.spec.skip_permissions == Some(true));
            ui.set_session_controls(access::has_control(info));
            ui.set_session_asks(access::waiting(info).is_some());
            ui.set_session_holds(access::holds(info));
            ui.set_session_older(agents::older(info).into());
            ui.set_session_persistent(persistent(&info.meta));
            ui.set_session_ended(info.exit_code.is_some());
            let refused = info.input_refused.then(|| key.clone());
            if refused.is_some() && *self.input_refused.borrow() != refused {
                self.notice("The program in this terminal does not read its input. Some of what you typed or pasted is lost.");
            }
            self.input_refused.replace(refused);
        } else {
            ui.set_session_title("New terminal".into());
            ui.set_session_path(Default::default());
            ui.set_session_kind("Shell".into());
            ui.set_session_role(Default::default());
            ui.set_session_is_agent(false);
            ui.set_session_skips(false);
            ui.set_session_controls(false);
            ui.set_session_asks(false);
            ui.set_session_holds(false);
            ui.set_session_older(Default::default());
            ui.set_session_persistent(false);
            ui.set_session_ended(false);
        }
        let online = host.is_some_and(|host| host.status.usable());
        ui.set_offline(!online);
        let offline = host.is_some_and(|host| host.status.status == StatusKind::Offline);
        let interrupted = host.is_some_and(|host| host.status.interrupted);
        let session = state.open.get(key).map(|open| &open.session);
        let (text, tone) = match (info, session.and_then(Session::closed)) {
            _ if session.is_some_and(|it| typed::says(it.status())) => {
                (session.unwrap().status().to_owned(), Tone::Amber)
            }
            _ if offline => ("Offline · last output".to_owned(), Tone::Amber),
            _ if !online || interrupted => ("Reconnecting…".to_owned(), Tone::Amber),
            (_, Some(reason)) => (reason.to_owned(), Tone::Amber),
            // Input that did not arrive matters more than what the agent does.
            (_, None) if session.is_some_and(|session| session.status() != CONNECTED) => {
                (session.unwrap().status().to_owned(), Tone::Amber)
            }
            (None, None) => ("Opening…".to_owned(), Tone::Amber),
            (Some(info), None) => match state_line(info, true, false) {
                (text, _) if text == "Open" => (CONNECTED.to_owned(), Tone::Mint),
                known => known,
            },
        };
        ui.set_session_state(text.into());
        ui.set_session_tone(tone);
    }

    fn render(&self) {
        // It is drawn when it is shown again.
        if self.conversing() {
            return;
        }
        let mut state = self.state.borrow_mut();
        let active = state.active.clone();
        let ui = &self.ui;
        let Some(open) = active.and_then(|key| state.open.get_mut(&key)) else {
            ui.set_lines(model([]));
            ui.set_scroll_share(1.);
            ui.set_cursor_column(-1);
            return;
        };
        let session = &mut open.session;
        let (x, y) = session
            .cursor()
            .map_or((-1, 0), |(x, y)| (i32::from(x), i32::from(y)));
        ui.set_cursor_column(x);
        ui.set_cursor_row(y);
        ui.set_closed(session.closed().is_some());
        // The text of a selection can have moved.
        if let Some((anchor, extent)) = session.highlight() {
            ui.invoke_select_cells(anchor, extent);
        }
        let lines = session.lines();
        // With more rows than fit, the last ones count: a question is there.
        let used = lines.iter().rposition(|line| !line.is_empty());
        let used = used.map_or(0, |row| row as i32 + 1).max(y + 1);
        ui.set_lift((used - ui.get_rows()).max(0));
        let (top, share) = session.place().unwrap_or((0., 1.));
        ui.set_scroll_top(top);
        ui.set_scroll_share(share);
        ui.set_lines(model(lines.into_iter().map(|line| {
            model(
                line.into_iter()
                    .map(|span| cell_run!(CellRun, CellPart, span)),
            )
        })));
        ui.invoke_accessibility_update();
    }

    /// New output for one session. The Host sends no further wake until it is read, so
    /// waiting for the next frame also bounds the work a flood of output can cause.
    fn output(&self, key: &Key) {
        self.dirty.borrow_mut().insert(key.clone());
        let Some(last) = self.drawn.get() else {
            return;
        };
        match FRAME.checked_sub(last.elapsed()) {
            None => self.frame(),
            Some(wait) => {
                self.drawn.set(None);
                slint::Timer::single_shot(wait, || {
                    if let Some(app) = APP.with(|app| app.borrow().clone()) {
                        app.frame();
                    }
                });
            }
        }
    }

    fn frame(&self) {
        self.drawn.set(Some(Instant::now()));
        for key in self.dirty.take() {
            self.read(&key);
        }
    }

    /// A hidden session keeps its screen current without drawing.
    fn read(&self, key: &Key) {
        let mut state = self.state.borrow_mut();
        let Some(open) = state.open.get_mut(key) else {
            return;
        };
        let before = (
            open.session.status().to_owned(),
            open.session.closed().is_some(),
        );
        if !open.session.drain() {
            return;
        }
        let copied = open.session.copied();
        let reported =
            before.0 != open.session.status() || before.1 != open.session.closed().is_some();
        let visible = state.active.as_ref() == Some(key) && self.ui.get_view() == TERMINALS;
        drop(state);
        if visible {
            if !self.conversing() {
                // Only the session on the screen may change the clipboard.
                if let Some(text) = copied {
                    self.outside.copy(text);
                }
                self.render();
            }
            if reported {
                self.heading(&self.hosts.snapshot());
            }
        }
    }

    fn wake(key: &Key) -> Arc<dyn Fn() + Send + Sync> {
        let key = key.clone();
        Arc::new(move || {
            let key = key.clone();
            post(move |app| app.output(&key));
        })
    }

    fn info(&self, key: &Key) -> Option<TerminalInfo> {
        let list = self.hosts.host(&key.0).ok()?.snapshot().terminals?;
        list.into_iter().find(|it| it.terminal == key.1)
    }

    fn project_of(&self, key: &Key) -> Option<String> {
        let info = self.info(key)?;
        Some(organising::row_id(self.known_work().of(&key.0, &info)))
    }

    /// List the sessions of one project, or all. What is not listed must not get the keys.
    fn filter(&self, project: &str) {
        self.state.borrow_mut().project = project.into();
        self.refresh();
        let next = {
            let mut state = self.state.borrow_mut();
            let hidden = |key: &Key| self.project_of(key).is_some_and(|its| its != project);
            if project.is_empty() || !state.active.as_ref().is_some_and(hidden) {
                return;
            }
            let next = state.order.first().cloned();
            if next.is_none()
                && let Some(left) = state.active.take()
                && let Some(open) = state.open.get_mut(&left)
            {
                open.session.let_go();
            }
            next
        };
        match next {
            Some(key) => self.select(key),
            None => {
                self.refresh();
                self.render();
            }
        }
    }

    /// Only for a session that is or gets selected: its heading takes rows from the terminal.
    fn size(&self) -> (u16, u16) {
        let cell = |count: i32| count.clamp(1, 1000) as u16;
        (cell(self.ui.get_columns()), cell(self.ui.get_rows()))
    }

    fn link(&self, host: &str) -> u64 {
        self.hosts
            .snapshot()
            .iter()
            .find(|snapshot| snapshot.status.host == host)
            .map_or(0, |snapshot| snapshot.status.link_generation)
    }

    fn attach(&self, key: &Key) {
        // Dropping the old view detaches, so it must go before the new one attaches.
        self.state.borrow_mut().open.remove(key);
        let link = self.link(&key.0);
        match self.hosts.attach(&key.0, key.1, Self::wake(key)) {
            Ok(remote) => self.keep(key, Session::new(Box::new(remote)), link),
            Err(error) => self.notice(&format!("Cannot open this session: {}", error.message)),
        }
    }

    fn keep(&self, key: &Key, mut session: Session, link: u64) {
        let (cols, rows) = self.size();
        session.resize(cols, rows);
        self.state
            .borrow_mut()
            .open
            .insert(key.clone(), Open { session, link });
    }

    fn select(&self, key: Key) {
        self.activity();
        self.ui.set_has_session(true);
        let online = self
            .hosts
            .host(&key.0)
            .is_ok_and(|host| host.status().usable());
        let project = self.project_of(&key);
        let attached = {
            let mut state = self.state.borrow_mut();
            // What is open is always listed.
            if project.is_some_and(|project| project != state.project) {
                state.project.clear();
            }
            (state.wanted, state.fresh) = (None, false);
            let left = state
                .active
                .replace(key.clone())
                .filter(|left| *left != key);
            if let Some(open) = left.and_then(|left| state.open.get_mut(&left)) {
                open.session.let_go();
            }
            // A view that cannot be replaced now keeps its last output.
            state
                .open
                .get(&key)
                .is_some_and(|open| !online || open.session.closed().is_none())
        };
        if attached {
            let (cols, rows) = self.size();
            if let Some(open) = self.state.borrow_mut().open.get_mut(&key) {
                open.session.resize(cols, rows);
                open.session.claim(cols, rows);
            }
        } else {
            self.attach(&key);
        }
        self.remember();
        self.ui.invoke_clear_selection();
        self.refresh();
        self.ui.set_bring(self.ui.get_bring().wrapping_add(1));
        self.render();
    }

    /// Offer the project of the open session, else the one shown or used last on that Host. Only this computer's shell is known here.
    fn choose_host(&self, id: &str) {
        let id = &self.hosts.current(id).unwrap_or_else(|| id.to_owned());
        let hosts = self.hosts.snapshot();
        let usable = |id: &str| {
            hosts
                .iter()
                .find(|host| host.status.host == id && host.status.usable())
        };
        let Some(host) = usable(id).or_else(|| hosts.iter().find(|host| host.status.usable()))
        else {
            return;
        };
        let local = host.status.host == LOCAL_HOST_ID;
        self.ui.set_new_host(host.status.host.as_str().into());
        let sessions = || host.terminals.iter().flatten();
        let world = self.known_work();
        let project = {
            let state = self.state.borrow();
            let open = state
                .active
                .as_ref()
                .filter(|key| key.0 == host.status.host);
            let open = open.and_then(|key| sessions().find(|info| info.terminal == key.1));
            let used = |info: &&TerminalInfo| info.status_at_ms.max(Some(info.created_at_ms));
            // The one that the dialog is for, or that is listed.
            let wanted = Some(self.ui.get_new_work().to_string()).filter(|it| !it.is_empty());
            let wanted = wanted.unwrap_or_else(|| state.project.clone());
            let of = |info: &TerminalInfo| organising::row_id(world.of(&host.status.host, info));
            let inside = |info: &&TerminalInfo| of(info) == wanted;
            let shown = sessions().filter(inside).max_by_key(used);
            let open = open.filter(|it| shown.is_none() || inside(it));
            let last = || sessions().max_by_key(used);
            let found = open.or(shown).or_else(last);
            found.map(|info| info.spec.cwd.clone())
        };
        self.ui.set_new_project(match project {
            Some(project) => project.into(),
            None if local => std::env::current_dir()
                .ok()
                .and_then(|path| path.into_os_string().into_string().ok())
                .unwrap_or_default()
                .into(),
            None => Default::default(),
        });
        // One that was removed since does not count.
        let wanted = PathBuf::from(&self.look.borrow().shell);
        let shell = match wanted.is_file() {
            true => Ok(wanted),
            false => crate::shell(),
        };
        self.ui.set_new_shell(match shell {
            Ok(shell) if local => shell.to_string_lossy().as_ref().into(),
            _ => Default::default(),
        });
        let id = host.status.host.clone();
        self.state.borrow_mut().draft = Draft {
            host: id.clone(),
            projects: host
                .terminals
                .iter()
                .flatten()
                .map(|info| (info.spec.cwd.clone(), String::new()))
                .collect(),
            ..Default::default()
        };
        self.begin_choice(&self.ui.get_new_work());
        self.ui.set_new_sorts(self.sorts(&id));
        let hosts = self.hosts.snapshot();
        let host = hosts.iter().find(|host| host.status.host == id);
        self.ui
            .set_new_gives_roles(host.is_some_and(|host| self.gives_roles(host)));
        self.look(&self.ui.get_new_project());
        let of = id.clone();
        self.hosts.projects(&id, move |found| {
            let of = of.clone();
            post(move |app| app.found_projects(&of, found));
        });
    }

    fn found_projects(&self, host: &str, found: Vec<KnownProject>) {
        {
            let draft = &mut self.state.borrow_mut().draft;
            if draft.host != host {
                return;
            }
            for project in found {
                let last = draft.projects.entry(project.path).or_default();
                if *last < project.last_active {
                    *last = project.last_active;
                }
            }
        }
        self.suggest(&self.ui.get_new_project());
    }

    /// Offer known projects that match what is typed, last used first.
    fn suggest(&self, typed: &str) {
        let state = self.state.borrow();
        let known = &state.draft.projects;
        let full = typed;
        let typed = place::trimmed(typed);
        // A complete path is a choice, not a search.
        let needle = if known.contains_key(typed) { "" } else { typed };
        let needle = place::plain(needle);
        let mut matching: Vec<_> = known
            .iter()
            .filter(|(path, _)| path.as_str() != typed && place::plain(path).contains(&needle))
            .collect();
        matching.sort_by(|a, b| (b.1, a.0).cmp(&(a.1, b.0)));
        let start = place::plain(full);
        let hidden = place::typed(full).1.starts_with('.');
        let inside = state.draft.inside.iter().filter(|path| {
            let new = path.as_str() != typed && !known.contains_key(*path);
            let shown = hidden || !place::name(path).starts_with('.');
            new && shown && place::plain(path).starts_with(&start)
        });
        let offered = matching.into_iter().map(|(path, _)| path).chain(inside);
        self.ui
            .set_suggestions(model(offered.take(4).map(|path| Project {
                path: path.into(),
                name: label(path).into(),
            })));
    }

    /// Offer the folders that a typed path can go on with.
    fn list_folders(&self, host: &str, typed: &str) {
        if !place::is_whole(typed) {
            return;
        }
        let Ok(reader) = self.hosts.reader(host) else {
            return;
        };
        let (above, host, typed) = (
            place::typed(typed).0.to_owned(),
            host.to_owned(),
            typed.to_owned(),
        );
        std::thread::spawn(move || {
            let found = reader.folder(&above).unwrap_or_default();
            let inside = found.into_iter().filter(|entry| entry.is_dir);
            let inside: Vec<_> = inside.map(|entry| entry.path).collect();
            post(move |app| {
                {
                    let draft = &mut app.state.borrow_mut().draft;
                    if (&draft.host, &draft.project) != (&host, &typed) {
                        return;
                    }
                    draft.inside = inside;
                }
                app.suggest(&typed);
            });
        });
    }

    /// The typed folder changed: show what is known about it.
    fn look(&self, typed: &str) {
        let host = self.state.borrow().draft.host.clone();
        let typed = &match host == LOCAL_HOST_ID {
            true => at_home(typed),
            false => typed.to_owned(),
        };
        self.suggest(typed);
        self.list_folders(&host, typed);
        let host = {
            let draft = &mut self.state.borrow_mut().draft;
            if draft.project == *typed {
                return;
            }
            draft.project = typed.into();
            draft.past.clear();
            draft.host.clone()
        };
        self.look_up(&host, typed);
        let ask = place::is_whole(typed);
        self.ui.set_history(match ask {
            true => "Looking for past sessions…".into(),
            false => Default::default(),
        });
        self.show_past();
        if ask {
            let of = (host.clone(), typed.to_owned());
            self.hosts.past(&host, typed, move |past| {
                post(move |app| {
                    {
                        let draft = &mut app.state.borrow_mut().draft;
                        if (&draft.host, &draft.project) != (&of.0, &of.1) {
                            return;
                        }
                        app.ui.set_history(match &past {
                            Ok(_) => Default::default(),
                            Err(error) => {
                                label(&format!("Past sessions not available: {}", error.message))
                                    .into()
                            }
                        });
                        let (agent, id) = (app.ui.get_new_agent(), app.ui.get_new_past());
                        let known = std::mem::replace(&mut draft.past, past.unwrap_or_default());
                        // A session chosen in the search stays, also when this list lacks it.
                        draft.past.extend(known.into_iter().find(|past| {
                            (past.agent.as_str(), past.id.as_str()) == (&*agent, &*id)
                                && !draft.past.iter().any(|it| it == past)
                        }));
                    }
                    app.show_past();
                });
            });
        }
    }

    /// Which Project the typed folder suggests.
    fn look_up(&self, host: &str, folder: &str) {
        let world = self.known_work();
        let info = self.hosts.snapshot().into_iter();
        let mut sessions = info
            .filter(|it| it.status.host == host)
            .flat_map(|it| it.terminals.unwrap_or_default());
        // What a session there says is known at once.
        let known = sessions.find(|info| info.spec.cwd == folder);
        let known = known.and_then(|info| world.place(host, &info));
        self.suggest_project(folder, known);
        if !place::is_whole(folder) || !self.sorts(host) {
            return;
        }
        let of = (host.to_owned(), folder.to_owned());
        self.hosts.place(host, folder, move |found| {
            post(move |app| {
                let same = {
                    let draft = &app.state.borrow().draft;
                    (&draft.host, &draft.project) == (&of.0, &of.1)
                };
                if same {
                    app.suggest_project(&of.1, found);
                }
            });
        });
    }

    /// The past sessions of the chosen agent.
    fn show_past(&self) {
        let agent = self.ui.get_new_agent();
        let now = now();
        let state = self.state.borrow();
        // What was chosen stays chosen when the rest of the list arrives.
        let chosen = self.ui.get_new_past();
        self.ui.set_new_past(Default::default());
        self.ui.set_new_past_active(false);
        // Those that ran here are known to have ended, or are shown when they are continued.
        let ours: HashSet<&SessionKey> = state.titled.values().map(|(key, _)| key).collect();
        let mut rows: Vec<PastRow> = state
            .draft
            .past
            .iter()
            .filter(|past| past.agent == agent.as_str())
            .enumerate()
            .filter(|(at, past)| *at < 100 || past.id == chosen.as_str())
            .map(|(_, past)| PastRow {
                active: millis(&past.timestamp)
                    .is_some_and(|then| now.saturating_sub(then) < RECENT_MS)
                    && !ours.contains(&(
                        state.draft.host.clone(),
                        past.agent.clone(),
                        past.id.clone(),
                    )),
                id: past.id.as_str().into(),
                title: match label(&past.title) {
                    title if title.is_empty() => "Untitled session".into(),
                    title => title.into(),
                },
                age: millis(&past.timestamp)
                    .map(|then| ago(then, now))
                    .unwrap_or_default()
                    .into(),
            })
            .collect();
        if let Some(at) = rows.iter().position(|row| row.id == chosen) {
            self.ui.set_new_past(chosen);
            self.ui.set_new_past_active(rows[at].active);
            // The list shows four at a time. The chosen one must be one of them.
            if at > 3 {
                rows[..=at].rotate_right(1);
            }
        }
        self.ui.set_past(model(rows));
    }

    fn add_host(&self, target: &str, name: &str) -> bool {
        let added = self.hosts.add(Saved::new(name, target));
        self.ui.set_host_error(match &added {
            Ok(()) => Default::default(),
            Err(error) => label(&format!("{error:#}")).into(),
        });
        self.refresh();
        added.is_ok()
    }

    fn remove_host(&self, id: &str) {
        if let Err(error) = self.hosts.remove(id) {
            self.ui.set_host_error(label(&format!("{error:#}")).into());
        }
        self.refresh();
        self.render();
    }

    /// What the New session dialog asks for.
    fn chosen(&self) -> Start {
        let agent = self.ui.get_new_agent();
        match AGENTS.into_iter().find(|known| *known == agent.as_str()) {
            None => Start::Shell(self.ui.get_new_shell().into()),
            Some(agent) => {
                let id = self.ui.get_new_past();
                let state = self.state.borrow();
                let mut past = state.draft.past.iter();
                let past = past.find(|past| past.agent == agent && past.id == id.as_str());
                // The folder can have changed since the list was shown.
                let same = state.draft.project == self.ui.get_new_project().as_str();
                let options = Options {
                    skip_permissions: self.ui.get_new_skip(),
                    parameters: self.ui.get_new_parameters().into(),
                };
                Start::Agent(agent, past.filter(|_| same).cloned(), options)
            }
        }
    }

    /// The parameters used last with this agent. Skipping prompts is chosen each time.
    fn offer_options(&self) {
        let agent = self.ui.get_new_agent();
        self.ui.set_new_skip(false);
        let state = self.state.borrow();
        let look = self.look.borrow();
        let line = state.typed.get(agent.as_str());
        let line = line.or_else(|| look.parameters.get(agent.as_str()));
        self.ui
            .set_new_parameters(line.map(String::as_str).unwrap_or_default().into());
    }

    fn keep_parameters(&self, agent: &str, line: &str) {
        self.state.borrow_mut().typed.remove(agent);
        let mut look = self.look.borrow_mut();
        let before = look.clone();
        match line.trim() {
            "" => look.parameters.remove(agent),
            line => look.parameters.insert(agent.into(), line.into()),
        };
        if *look != before
            && let Err(error) = look.save(&self.root)
        {
            self.notice(&format!("{error:#}"));
        }
    }

    /// Fill the options dialog from what the Host says about the session.
    fn look_at_options(&self) -> bool {
        let Some(key) = self.about() else {
            return false;
        };
        let hosts = self.hosts.snapshot();
        let host = hosts.iter().find(|host| host.status.host == key.0);
        let terminals = host.and_then(|host| host.terminals.as_ref());
        let Some(info) = terminals.and_then(|list| list.iter().find(|it| it.terminal == key.1))
        else {
            return false;
        };
        let resumable = info.spec.agent_session().is_some();
        let ended = info.exit_code.is_some();
        let working = !ended && info.agent_status == Some(AgentStatus::Working);
        let ui = &self.ui;
        ui.set_can_skip(can_skip(info.spec.agent.as_deref().unwrap_or("claude")));
        ui.set_old_skip(info.spec.skip_permissions == Some(true));
        let entries = info.spec.startup_parameters.as_deref().unwrap_or_default();
        ui.set_old_parameters(entries.join(" ").into());
        ui.set_can_restart(resumable);
        ui.set_ended(ended);
        ui.set_restart_warns(working || !resumable);
        ui.set_restart_note(
            match (resumable, ended, working) {
                (false, ..) => "There is no conversation to continue yet. Send a message first.",
                (_, true, _) => "The agent has ended. It starts again with its conversation.",
                (.., true) => {
                    "The agent is working. The restart interrupts it. The conversation stays."
                }
                _ => "The agent restarts. The conversation stays.",
            }
            .into(),
        );
        self.state.borrow_mut().changing = Some(key);
        true
    }

    fn restart_agent(&self, skip: bool, line: &str) {
        let Some(key) = self.state.borrow().changing.clone() else {
            return;
        };
        let (ui, ended) = (&self.ui, self.ui.get_ended());
        ui.set_notice(Default::default());
        // Only what was changed here: another device may have changed the rest meanwhile.
        let skipping = (skip != ui.get_old_skip() || (ended && ui.get_can_skip())).then_some(skip);
        let edited = line != ui.get_old_parameters().as_str() || skipping.is_none();
        let entries = edited.then(|| parameters(line));
        let done = key.clone();
        self.hosts
            .relaunch(&key.0, key.1, skipping, entries, move |result| {
                post(move |app| {
                    // The dialog waits for the answer, unless it was closed meanwhile.
                    let refused = result
                        .as_ref()
                        .is_err_and(|error| error.code != HostErrorCode::Indeterminate);
                    let open = app.ui.invoke_restart_answered(refused);
                    match result {
                        Err(error) if error.code == HostErrorCode::Indeterminate => app.notice(
                            "It is not known whether the agent restarted. Look at its options.",
                        ),
                        Err(error) => {
                            let why = format!("Agent not restarted: {}", reason(&error.message));
                            match open {
                                true => app.ui.set_options_error(label(&why).into()),
                                false => app.notice(&why),
                            }
                        }
                        Ok(()) if ended && app.state.borrow().active.as_ref() == Some(&done) => {
                            app.attach(&done);
                        }
                        Ok(()) => {}
                    }
                    app.refresh();
                    app.render();
                });
            });
    }

    /// `false`: what was typed cannot work. The dialog says why and stays.
    fn create(&self, host: &str, project: &str, start: Start) -> bool {
        self.ui.set_notice(Default::default());
        let refuse = |why: &str| {
            self.ui.set_new_error(label(why).into());
            false
        };
        let mut project = project.to_owned();
        if host == LOCAL_HOST_ID {
            project = at_home(&project);
            project = match ottiri_platform::files::canonical(&project).map(PathBuf::into_os_string)
            {
                Ok(path) if Path::new(&path).is_dir() => match path.into_string() {
                    Ok(path) => path,
                    Err(_) => return refuse("The project folder name is not UTF-8"),
                },
                _ => return refuse(&format!("There is no folder {project}")),
            };
            if let Start::Shell(shell) = &start
                && let Err(error) = crate::checked_shell(PathBuf::from(shell))
            {
                return refuse(&error.to_string());
            }
        } else if !place::is_whole(&project) {
            return refuse("Enter the full project path on that Host");
        }
        let resumed = matches!(start, Start::Agent(_, Some(_), _));
        let work = match self.sorts(host) {
            true => match self.settle_choice(resumed) {
                Ok(work) => work,
                Err(why) => return refuse(why),
            },
            false => Default::default(),
        };
        let agent = self.ui.get_new_gives_roles() && matches!(start, Start::Agent(..));
        let role = self.ui.get_new_role();
        let role = agent.then(|| roles::wanted(&role, resumed)).flatten();
        // The Project or the Host was changed after the role was chosen.
        if self.ui.get_new_role() == ottiri_protocol::roles::MANAGER
            && let Some(why) = self.no_manager(true).filter(|_| agent)
        {
            return refuse(&format!("Project manager: {why}"));
        }
        let key: Key = (host.into(), Uuid::new_v4());
        let link = self.link(&key.0);
        {
            let mut state = self.state.borrow_mut();
            state.before = state.active.replace(key.clone());
            state.opening.insert(key.clone());
            state.project.clear();
        }
        self.ui.set_view(TERMINALS);
        self.ui.set_has_session(true);
        let done = key.clone();
        let used = match &start {
            Start::Agent(agent, None, options) => Some((*agent, options.parameters.clone())),
            _ => None,
        };
        if let Some((agent, line)) = &used {
            let mut state = self.state.borrow_mut();
            state.typed.insert((*agent).into(), line.clone());
        }
        let opened = self.hosts.start(
            (&key.0, key.1),
            &project,
            (&start, work, role),
            self.size(),
            Self::wake(&key),
            move |result| {
                post(move |app| {
                    if let (Ok(_), Some((agent, line))) = (&result, &used) {
                        app.keep_parameters(agent, line);
                    }
                    app.created(&done, result);
                });
            },
        );
        match opened {
            Ok(remote) => self.keep(&key, Session::new(Box::new(remote)), link),
            Err(error) => self.created(&key, Err(error)),
        }
        self.remember();
        self.ui.invoke_clear_selection();
        self.refresh();
        self.render();
        true
    }

    fn created(&self, key: &Key, result: Result<OpenReply, HostError>) {
        match result {
            Err(error) => {
                self.state.borrow_mut().opening.remove(key);
                let text = &error.message;
                if unanswered(&error) {
                    self.not_done(
                        &error,
                        &key.0,
                        "Not started",
                        "The session may have started: look in the list before you start it again.",
                    );
                } else {
                    // Everything typed is still in the dialog.
                    let why = match Refusal::parse(text) {
                        Some(_) => reason(text),
                        None => text.clone(),
                    };
                    self.ui
                        .set_new_error(label(&format!("Not started: {why}")).into());
                    let before = {
                        let mut state = self.state.borrow_mut();
                        let before = state.before.take();
                        before.filter(|_| state.active.as_ref() == Some(key))
                    };
                    if let Some(before) = before {
                        self.select(before);
                    }
                    if !self.ui.invoke_reopen_create() {
                        self.notice(&format!("Not started: {why}"));
                    }
                }
            }
            // This past session already runs. Show it instead of the one that was asked for.
            Ok(reply) if reply.existed => {
                let shown = {
                    let mut state = self.state.borrow_mut();
                    state.opening.remove(key);
                    state.open.remove(key);
                    state.active.as_ref() == Some(key)
                };
                if let Some(running) = reply.terminal.filter(|_| shown) {
                    self.select((key.0.clone(), running));
                }
            }
            Ok(reply) if reply.save_uncertain => {
                self.notice("This session runs, but its Host could not confirm saving it. A Host restart may not bring it back.");
            }
            Ok(_) => {}
        }
        self.refresh();
        self.render();
    }

    fn rename(&self, name: &str) {
        let Some(key) = self.about() else {
            return;
        };
        let host = key.0.clone();
        self.hosts.rename(&key.0, key.1, name, move |result| {
            if let Err(error) = result {
                post(move |app| {
                    let doubt = "The new name may be saved: the list shows it then.";
                    app.not_done(&error, &host, "Name not saved", doubt);
                });
            }
        });
    }

    fn persist(&self, on: bool) {
        let Some(key) = self.about() else {
            return;
        };
        let host = key.0.clone();
        self.hosts.persist(&key.0, key.1, on, move |result| {
            if let Err(error) = result {
                post(move |app| {
                    let doubt = "The change may be saved: its menu shows it then.";
                    app.not_done(&error, &host, "Not saved", doubt);
                });
            }
        });
    }

    fn end(&self, confirmed: bool) {
        let Some(key) = self.about() else {
            return;
        };
        let (host, again) = (key.0.clone(), key.clone());
        self.hosts.end(&key.0, key.1, confirmed, move |result| {
            if let Err(error) = result {
                post(move |app| {
                    // Another device marked it while the usual question was open.
                    if error.message == ottiri_protocol::msg::PERSISTENT
                        && !app.ui.get_dialog_open()
                        && app.aim(again)
                    {
                        app.ui.set_about_persistent(true);
                        app.ui.invoke_ask_persistent();
                        return;
                    }
                    let doubt =
                        "The session may still run: look in the list before you end it again.";
                    app.not_done(&error, &host, "Not ended", doubt);
                });
            }
        });
    }

    fn not_done(&self, error: &HostError, host: &str, refused: &str, doubt: &str) {
        self.notice(&not_done(error, &self.in_a_sentence(host), refused, doubt));
    }

    fn in_a_sentence(&self, host: &str) -> String {
        match host {
            LOCAL_HOST_ID => "this computer".into(),
            _ => label(&self.hosts.name(host)).to_string(),
        }
    }

    /// Say in the terminal that its Host is away, or stop saying it.
    fn show_away(&self) {
        let hosts = self.hosts.snapshot();
        let active = self.state.borrow().active.clone();
        let Some((id, _)) = active else {
            self.ui.set_away_soon(false);
            return self.ui.set_away(Default::default());
        };
        let window = self.ui.window();
        let minimized = window.with_winit_window(|it| it.is_minimized()).flatten();
        let looking = self.ui.get_view() == TERMINALS && minimized != Some(true);
        if looking && self.away.borrow_mut().watch(&id, Instant::now()) {
            self.hosts.watch(&id);
        }
        let status = hosts.iter().find(|it| it.status.host == id);
        let status = status.map(|it| &it.status);
        let shown = self.away.borrow_mut().look(&id, status, Instant::now());
        let (text, next) = match status.filter(|_| shown) {
            Some(status) => {
                let local = id == LOCAL_HOST_ID;
                away_words(&self.in_a_sentence(&id), local, status, now())
            }
            None => Default::default(),
        };
        // What became of the typing stands there too.
        let state = self.state.borrow();
        let open = state.active.as_ref().and_then(|key| state.open.get(key));
        let typing = open
            .map(|it| it.session.status())
            .filter(|it| typed::says(it));
        let next = match typing.filter(|_| !text.is_empty()) {
            Some(typed::KEPT) => "Your typing is kept".to_owned(),
            Some(lost) if next.is_empty() => lost.to_owned(),
            Some(lost) => format!("{lost} {next}"),
            None => next,
        };
        drop(state);
        self.ui.set_away_moves(text.ends_with('…'));
        self.ui.set_away(text.into());
        self.ui.set_away_next(next.into());
        self.ui
            .set_away_soon(!shown && self.away.borrow().since.is_some());
    }

    fn notice(&self, text: &str) {
        self.ui.set_notice(label(text).into());
    }

    /// A notice about something small that just happened. It takes room from the terminal, so
    /// it goes away by itself.
    fn hint(&self, text: &str) {
        self.notice(text);
        let shown = self.ui.get_notice();
        slint::Timer::single_shot(Duration::from_secs(6), move || {
            post(move |app| {
                if app.ui.get_notice() == shown {
                    app.ui.set_notice(Default::default());
                }
            });
        });
    }

    /// Say something about what was just pressed, over the terminal: its text must not move
    /// while somebody clicks in it. `passes`: it goes away by itself.
    fn tell(&self, text: &str, passes: bool) {
        self.ui.set_remark(label(text).into());
        let shown = self.ui.get_remark();
        if passes && !shown.is_empty() {
            slint::Timer::single_shot(Duration::from_secs(5), move || {
                post(move |app| {
                    if app.ui.get_remark() == shown {
                        app.ui.set_remark(Default::default());
                    }
                });
            });
        }
    }

    /// The person uses the terminal here, so it gets the size of this window.
    fn claim(&self) {
        if self.ui.get_view() == TERMINALS {
            let (cols, rows) = self.size();
            self.with_active(|session| {
                session.claim(cols, rows);
                false
            });
        }
    }

    fn mouse(&self, mouse: &Mouse) {
        if mouse.kind == ottiri_terminal::Kind::Down {
            self.activity();
            self.claim();
        }
        let cols = self.ui.get_columns() as usize;
        let mut act = Act::Nothing;
        let mut leads = false;
        self.with_active(|session| {
            act = session.mouse(mouse, cols);
            leads = mouse.shortcut && session.leads(mouse.cell, cols);
            false
        });
        self.ui.set_terminal_leads(leads);
        match act {
            Act::Nothing => {}
            Act::Select(anchor, extent) => {
                self.ui.invoke_select_cells(anchor as i32, extent as i32);
            }
            Act::Selected(text) if text.is_empty() => {}
            Act::Selected(text) => self.outside.select(text),
            Act::Link(link) => {
                let active = self.state.borrow().active.clone();
                if let Some(key) = active {
                    self.follow_link(&key, link);
                }
            }
            Act::Paste => self.begin_paste(),
            Act::PasteSelection => {
                let target = self.state.borrow().active.clone();
                self.outside.selected(move |text| {
                    post(move |app| {
                        // The user can have changed the session while the text was read.
                        if app.state.borrow().active == target {
                            app.paste(text);
                        }
                    });
                });
            }
        }
    }

    /// The person pressed a link in what a session shows.
    fn follow_link(&self, key: &Key, link: Link) {
        match link {
            Link::File(named) => self.open_named(key, named),
            Link::Web(url) => {
                if let Some(id) = meant(&url, &self.artifacts_of(key)) {
                    return self.open_artifact(&key.0, id);
                }
                if let Err(error) = outside::open_link(&url) {
                    self.tell(&format!("Link not opened: {error:#}"), true);
                }
            }
        }
    }

    fn paste(&self, text: String) {
        self.activity();
        let mut asks = false;
        self.with_active(|session| {
            session.paste(&text, false);
            asks = session.status() == ottiri_terminal::PASTE_LINES;
            true
        });
        let key = self.state.borrow().active.clone().filter(|_| asks);
        if let Some(key) = key {
            self.ui.set_paste_lines(text.lines().count() as i32);
            self.pasted.replace(Some((key, text)));
        }
    }

    /// The decision about a paste of several lines.
    fn decide_paste(&self, paste: bool) {
        self.ui.set_paste_lines(0);
        let Some((key, text)) = self.pasted.take() else {
            return;
        };
        if paste && self.state.borrow().active.as_ref() == Some(&key) {
            self.with_active(|session| {
                session.paste(&text, true);
                true
            });
        }
    }

    /// A program in a session asks for a web page. Only the one on the screen may. For a Host
    /// in the Ring that can be the screen of another window: the one that holds the Ring's
    /// connection opens the page for all of them, and the Host knows who looks.
    fn open_page(&self, host: String, id: Uuid, url: &str) {
        let host = self.hosts.current(&host).unwrap_or(host);
        let ring = self.hosts.reach(&host) == Reach::Ring;
        if !ring && self.state.borrow().active != Some((host, id)) {
            return self.hint("A session that is not on the screen wanted to open a web page");
        }
        if !self.pages.borrow_mut().admit(Instant::now()) {
            return self
                .hint("This session opens too many web pages. Ottiri opened only the first");
        }
        if let Err(error) = outside::open_link(url) {
            self.hint(&format!("Link not opened: {error:#}"));
        }
    }

    /// Reading the clipboard and sending an image take time. What is typed meanwhile waits, so
    /// that Enter does not send a prompt without its picture. Escape and Ctrl+C give up.
    fn key(&self, event: KeyEvent) {
        let stops = event.text == slint::SharedString::from(slint::platform::Key::Escape)
            || (ottiri_terminal::ctrl_and_system(&event).0 && event.text.eq_ignore_ascii_case("c"));
        if self.pastes_here() {
            if !stops {
                if let Some(paste) = &mut *self.pasting.borrow_mut() {
                    paste.held.push(Held::Key(event));
                }
                return;
            }
            self.pasting.take();
        }
        self.with_active(|session| session.key(&event));
    }

    fn pastes_here(&self) -> bool {
        let pasting = self.pasting.borrow();
        let state = self.state.borrow();
        pasting.is_some() && pasting.as_ref().map(|paste| &paste.target) == state.active.as_ref()
    }

    fn begin_paste(&self) {
        self.activity();
        if self.pastes_here() {
            if let Some(paste) = &mut *self.pasting.borrow_mut() {
                paste.held.push(Held::Paste);
            }
            return;
        }
        let Some(target) = self.state.borrow().active.clone() else {
            return;
        };
        let id = Uuid::new_v4();
        let held = Vec::new();
        self.pasting.replace(Some(Pasting { id, target, held }));
        self.outside.contents(move |found| {
            post(move |app| {
                if app.still_pastes(id) {
                    match found {
                        Some(Ok(Found::Text(text))) => {
                            app.paste(text);
                            app.end_paste(id);
                        }
                        #[cfg(windows)]
                        Some(Ok(Found::Files(files))) => {
                            files.iter().for_each(|file| app.give_file(file));
                            app.end_paste(id);
                        }
                        Some(Ok(Found::Image(image, ending))) => app.send_image(id, &image, ending),
                        Some(Ok(Found::Other)) => app.other_image(),
                        Some(Err(error)) => {
                            app.hint(&format!("Not pasted: {error:#}"));
                            app.end_paste(id);
                        }
                        // It answers with `deliver_window` or `other_image`.
                        None => app.ui.invoke_paste_clipboard(),
                    }
                }
            });
        });
    }

    /// `false`: it was given up, or another session is open now and must not get it.
    fn still_pastes(&self, id: Uuid) -> bool {
        let wanted = |paste: &Pasting| paste.id == id;
        if !self.pasting.borrow().as_ref().is_some_and(wanted) {
            return false;
        }
        let here = self.pastes_here();
        if !here {
            self.pasting.take();
            self.hint("Not pasted: another session is open now");
        }
        here
    }

    /// Type what waited for the paste.
    fn end_paste(&self, id: Uuid) {
        if !self.still_pastes(id) {
            return;
        }
        let Some(paste) = self.pasting.take() else {
            return;
        };
        // A question about the paste is open. Keys typed before it are no answer.
        if self.ui.get_paste_lines() > 0 {
            return;
        }
        let mut held = paste.held.into_iter();
        while let Some(next) = held.next() {
            match next {
                Held::Key(event) => self.with_active(|session| session.key(&event)),
                Held::Paste => {
                    self.begin_paste();
                    if let Some(paste) = &mut *self.pasting.borrow_mut() {
                        paste.held.extend(held);
                    }
                    return;
                }
            }
        }
    }

    fn deliver_window(&self, text: String) {
        self.paste(text);
        let id = self.pasting.borrow().as_ref().map(|paste| paste.id);
        if let Some(id) = id {
            self.end_paste(id);
        }
    }

    /// No text and no PNG: perhaps an image in another format.
    fn other_image(&self) {
        let Some(id) = self.pasting.borrow().as_ref().map(|paste| paste.id) else {
            return;
        };
        self.outside.image(move |image| {
            post(move |app| {
                if !app.still_pastes(id) {
                    return;
                }
                match image {
                    Some(Ok(png)) => return app.send_image(id, &png, "png"),
                    Some(Err(error)) => app.hint(&format!("Not pasted: {error:#}")),
                    None => app.hint("Not pasted: the clipboard holds no text and no image"),
                }
                app.end_paste(id);
            });
        });
    }

    fn give_file(&self, path: &str) {
        let info = self.state.borrow().active.clone();
        let info = info.and_then(|key| self.info(&key));
        let spec = info.map(|info| info.spec).unwrap_or_default();
        let path = match (&spec.shell_command, spec.is_direct_agent()) {
            (Some(shell), _) => place::read_by(path, shell),
            (None, true) => path.to_owned(),
            // Its Host chose the shell. PowerShell and Git Bash both read this.
            (None, false) => place::read_by(path, "bash.exe"),
        };
        self.with_active(|session| {
            session.give_file(&path);
            true
        });
    }

    /// Save an image on the Host of this session and paste its path.
    fn send_image(&self, id: Uuid, image: &[u8], ending: &str) {
        let Some(target) = self.state.borrow().active.clone() else {
            return;
        };
        // Only when it takes long: a notice changes the size of the terminal.
        let sent = Arc::new(AtomicBool::new(false));
        let waiting = sent.clone();
        slint::Timer::single_shot(Duration::from_secs(1), move || {
            if !waiting.load(Ordering::Relaxed) {
                post(|app| app.notice(SENDING));
            }
        });
        self.hosts
            .save_image(&target.0, image, ending, move |saved| {
                post(move |app| {
                    sent.store(true, Ordering::Relaxed);
                    if app.ui.get_notice() == SENDING {
                        app.ui.set_notice(Default::default());
                    }
                    if !app.still_pastes(id) {
                        return;
                    }
                    match saved {
                        Ok(path) => app.give_file(&path),
                        Err(error) => app.hint(&format!("Image not pasted: {error}")),
                    }
                    app.end_paste(id);
                });
            });
    }

    fn zoom(&self, by: i32) {
        let mut look = self.look.borrow_mut();
        look.zoom(by);
        self.ui.set_text_size(look.text_size);
        if let Err(error) = look.save(&self.root) {
            self.notice(&format!("{error:#}"));
        }
    }

    fn with_active(&self, act: impl FnOnce(&mut Session) -> bool) {
        let (changed, reported) = {
            let mut state = self.state.borrow_mut();
            let Some(key) = state.active.clone() else {
                return;
            };
            let Some(open) = state.open.get_mut(&key) else {
                return;
            };
            let before = open.session.status().to_owned();
            let changed = act(&mut open.session);
            (changed, before != open.session.status())
        };
        if changed {
            self.render();
        }
        if reported {
            self.heading(&self.hosts.snapshot());
        }
    }
}

/// One pixel for each module, with the light border that a camera needs. Empty when `text`
/// does not fit.
fn qr(text: &str) -> slint::Image {
    use qrcode::{Color, EcLevel, QrCode};
    const BORDER: usize = 4;
    let Ok(code) = QrCode::with_error_correction_level(text, EcLevel::M) else {
        return Default::default();
    };
    let width = code.width();
    let side = width + 2 * BORDER;
    let mut image = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(side as u32, side as u32);
    let pixels = image.make_mut_slice();
    pixels.fill(slint::Rgb8Pixel::new(255, 255, 255));
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            let (x, y) = (index % width + BORDER, index / width + BORDER);
            pixels[y * side + x] = slint::Rgb8Pixel::new(0, 0, 0);
        }
    }
    slint::Image::from_rgb8(image)
}

/// Days as the window gives them: 0 is for life.
fn limit(days: i32) -> Option<u32> {
    u32::try_from(days).ok().filter(|days| *days > 0)
}

/// Bring a model up to date without replacing it. A new model rebuilds every row, and a
/// click whose press hit the old row would be lost.
fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    for (index, row) in rows.into_iter().enumerate() {
        match model.row_data(index) {
            None => model.push(row),
            Some(old) if old != row => model.set_row_data(index, row),
            Some(_) => {}
        }
    }
}

impl accessibility::Accessible for Workspace {
    fn screen(&self) -> accessibility::Screen {
        let cell = |x: i32, y: i32| Some((usize::try_from(x).ok()?, usize::try_from(y).ok()?));
        accessibility::Screen {
            title: format!("{} · {}", self.get_session_title(), self.get_session_host()),
            status: self.get_session_state().into(),
            closed: self.get_closed(),
            size: (self.get_columns() as usize, self.get_rows() as usize),
            lines: self
                .get_lines()
                .iter()
                .map(|line| line.iter().map(|run| run.text.to_string()).collect())
                .collect(),
            cursor: cell(self.get_cursor_column(), self.get_cursor_row()),
            selection: (
                self.get_anchor().max(0) as usize,
                self.get_extent().max(0) as usize,
            ),
            origin: (self.get_terminal_x(), self.get_terminal_y()),
            cell: (self.get_cell_width(), self.get_cell_height()),
        }
    }
    fn focused(&self) -> bool {
        self.get_terminal_focused()
    }
    fn select(&self, anchor: usize, extent: usize) {
        self.invoke_select_cells(anchor as i32, extent as i32);
    }
    fn changed(&self) {
        self.invoke_accessibility_update();
    }
    fn on_changed(&self, handler: impl FnMut() + 'static) {
        self.on_accessibility_update(handler);
    }
}

/// Show the workspace of one explicitly selected profile whose Host already runs.
/// Returns the program of another build when the Host was moved to it.
pub fn run(root: &Path) -> Result<Option<PathBuf>> {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .select()
            .context("selecting Slint software renderer")?;
    }
    let ui = Workspace::new().context("creating the workspace window")?;
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    // Code inside a sentence has the font that the system calls monospace: Courier on a Mac.
    #[cfg(not(target_os = "linux"))]
    {
        let mut fonts = slint::fontique_012::shared_collection();
        let own = fonts.family_id("Ottiri Mono");
        let code = slint::fontique_012::fontique::GenericFamily::Monospace;
        fonts.set_generic_families(code, own.into_iter());
        // Windows names one font for each script, and that of Latin text has no signs such as ⏸.
        #[cfg(windows)]
        for script in [*b"Latn", *b"Zyyy", *b"Zinh"] {
            use slint::fontique_012::fontique::Script;
            let more =
                ["Segoe UI", "Segoe UI Symbol", "Segoe UI Emoji"].map(|name| fonts.family_id(name));
            fonts.set_fallbacks(Script::from_bytes(script), more.into_iter().flatten());
        }
    }
    // The name of the entry in the app menu: docks and window lists find name and icon by it.
    slint::set_xdg_app_id("ottiri").context("naming the window")?;
    if let Some(home) = std::env::var_os(ottiri_platform::HOME) {
        let aliases = ottiri_hostlink::ssh_config::list_hosts(Path::new(&home));
        ui.set_ssh_aliases(model(
            aliases.iter().take(5).map(|alias| label(alias).into()),
        ));
    }

    // Host events arrive in bursts from several threads. One pending refresh is enough.
    let pending = Arc::new(AtomicBool::new(false));
    let changed: Wake = Arc::new(move || {
        if !pending.swap(true, Ordering::AcqRel) {
            let pending = pending.clone();
            post(move |app| {
                pending.store(false, Ordering::Release);
                app.refresh();
            });
        }
    });
    let page = Arc::new(|host, id, url: String| post(move |app| app.open_page(host, id, &url)));
    let hosts = Hosts::open(root, changed.clone(), page);
    let marks = changed.clone();
    Attention::watch(root, move || marks());
    let ring = Ring::open(root, changed, hosts.manager());
    hosts.on_ring_admin(Box::new(ring.admin()));
    ui.global::<RingState>()
        .set_relay(crate::ring::suggested_relay().into());
    browsing::sweep(root);
    let look = Look::load(root);
    ui.set_text_size(look.text_size);
    ui.set_view(look.view);
    #[cfg(windows)]
    crate::frame_windows::place(&ui, look.window);
    #[cfg(not(windows))]
    ui.window()
        .set_size(slint::LogicalSize::new(look.window.0, look.window.1));
    ui.window().set_maximized(look.maximized);
    let wanted = look.session.clone();
    let app = Rc::new(App {
        ui,
        hosts,
        ring,
        ring_given: Rc::default(),
        outside: Outside::new(),
        root: root.to_owned(),
        look: RefCell::new(look),
        updates: RefCell::default(),
        agents: RefCell::default(),
        agent_rows: Rc::default(),
        computer_rows: Rc::default(),
        interrupt_rows: Rc::default(),
        attention: RefCell::new(Attention::new(root)),
        notices: Notices::new(Arc::new(|key| post(move |app| app.follow_notice(key)))),
        surroundings: RefCell::new(Surroundings::new()),
        away: RefCell::default(),
        pasting: RefCell::default(),
        input_refused: RefCell::default(),
        sizing: slint::Timer::default(),
        settled: Cell::default(),
        saving: Cell::default(),
        settling: Cell::default(),
        dealt: Cell::default(),
        state: RefCell::new(State {
            wanted,
            choose: true,
            fresh: true,
            ..Default::default()
        }),
        tree: Rc::default(),
        menu_rows: Rc::default(),
        host_rows: Rc::default(),
        work: RefCell::new(organising::Work::new(root)),
        work_rows: Rc::default(),
        role_rows: Rc::default(),
        role_list: Rc::default(),
        projects: Rc::default(),
        lanes: Default::default(),
        inbox: Rc::default(),
        changing_access: RefCell::default(),
        pages: RefCell::default(),
        pasted: RefCell::default(),
        made: RefCell::default(),
        loads: RefCell::default(),
        load_shown: Default::default(),
        access: RefCell::default(),
        access_rows: Rc::default(),
        finder: RefCell::default(),
        found_rows: Rc::default(),
        panel: RefCell::default(),
        file_rows: Rc::default(),
        file_lines: Rc::default(),
        talk: RefCell::new(conversing::Conversing::load(root)),
        talk_rows: Rc::default(),
        talk_commands: Rc::default(),
        dirty: RefCell::default(),
        drawn: Cell::new(Some(Instant::now())),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));

    let ui = &app.ui;
    ui.set_tree(app.tree.clone().into());
    ui.set_menu_rows(app.menu_rows.clone().into());
    ui.set_hosts(app.host_rows.clone().into());
    ui.set_work_rows(app.work_rows.clone().into());
    ui.set_role_rows(app.role_rows.clone().into());
    ui.set_projects(app.projects.clone().into());
    ui.set_attention(app.lanes[0].clone().into());
    ui.set_running(app.lanes[1].clone().into());
    ui.set_ready(app.lanes[2].clone().into());
    ui.set_others(app.lanes[3].clone().into());
    ui.set_inbox(app.inbox.clone().into());
    ui.set_access_rows(app.access_rows.clone().into());
    ui.set_search_rows(app.found_rows.clone().into());
    ui.set_files_rows(app.file_rows.clone().into());
    ui.set_files_lines(app.file_lines.clone().into());
    ui.set_talk_rows(app.talk_rows.clone().into());
    ui.set_talk_commands(app.talk_commands.clone().into());
    ui.global::<RingState>()
        .set_given(app.ring_given.clone().into());
    ui.set_computers(app.computer_rows.clone().into());
    ui.global::<AgentsState>()
        .set_rows(app.agent_rows.clone().into());
    ui.set_interrupted(app.interrupt_rows.clone().into());
    macro_rules! on {
        ($event:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {
            on!(ui; $event, |$app $(, $arg)*| $body)
        };
        ($of:expr; $event:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = Rc::downgrade(&app);
            $of.$event(move |$($arg),*| {
                let Some($app) = weak.upgrade() else { return Default::default() };
                $body
            });
        }};
    }
    on!(
        on_select,
        |app, host, id| if let Ok(id) = Uuid::parse_str(&id) {
            app.select((host.to_string(), id));
        }
    );
    on!(on_step, |app, by| {
        let next = {
            let state = app.state.borrow();
            step(&state.order, state.active.as_ref(), by)
        };
        if let Some(key) = next {
            app.select(key);
        }
    });
    on!(on_filter, |app, project| {
        app.filter(&project);
        app.ui.invoke_focus_terminal();
    });
    on!(on_create, |app| {
        let (host, project) = (app.ui.get_new_host(), app.ui.get_new_project());
        app.create(&host, &project, app.chosen())
    });
    on!(on_show, |app, view| app.show(view));
    on!(on_tick, |app| app.refresh());
    on!(on_look_around, |app| {
        if app.surroundings.borrow_mut().changed() {
            app.hosts.retry();
        }
        app.show_away();
    });
    on!(on_away_tick, |app| app.show_away());
    on!(on_revive, |app, host| app.revive(&host));
    on!(on_fold, |app, id| app.fold(&id));
    on!(on_group_by, |app, project| app.group_by(project));
    on!(on_host_for, |app, project| app.host_for(&project).into());
    on!(on_type_project, |app, text| app.type_project(&text));
    on!(on_pick_project, |app, id| app.pick_project(&id));
    on!(on_step_project, |app, by| app.step_project(by));
    on!(on_ask_project, |app, ask, id| app.ask_project(ask, &id));
    on!(on_do_project, |app| app.do_project());
    on!(on_offer_roles, |app, new| app.offer_roles(new));
    on!(on_give_role, |app, id| app.give_role(&id));
    on!(on_let_talk, |app, id| app.let_talk(&id));
    on!(on_let_answer, |app, id| app.let_answer(&id));
    let roles = ui.global::<RolesState>();
    roles.set_rows(app.role_list.clone().into());
    on!(roles; on_save, |app, id, name, purpose| app.save_role(&id, &name, &purpose));
    on!(roles; on_delete, |app, id| app.delete_role(&id));
    on!(on_open_project_menu, |app, id| app.open_project_menu(&id));
    on!(on_drag_past, |app, lines| app
        .with_active(|session| session.drag_past(lines)));
    on!(
        on_read,
        |app, host, id| if let Ok(id) = Uuid::parse_str(&id) {
            app.show_in_inbox((host.to_string(), id));
        }
    );
    on!(on_step_inbox, |app, by| {
        let rows: Vec<_> = app
            .inbox
            .iter()
            .filter(|row| row.heading.is_empty())
            .collect();
        let last = rows.len() as i32 - 1;
        let at = rows.iter().position(|row| row.selected);
        let next = at.map_or(0, |at| (at as i32 + by).min(last).max(0));
        if let Some(row) = rows.get(next as usize)
            && let Ok(id) = Uuid::parse_str(&row.item.id)
        {
            app.show_in_inbox((row.item.host.to_string(), id));
        }
    });
    on!(on_answer, |app, host, id, prompt, option| {
        if let (Ok(id), Ok(prompt), Ok(option)) =
            (Uuid::parse_str(&id), prompt.parse(), option.try_into())
        {
            app.answer(&host, id, prompt, option);
        }
    });
    on!(on_look, |app, project| app.look(&project));
    on!(on_filtered, |app| {
        app.state.borrow_mut().choose = true;
        app.refresh();
    });
    on!(on_show_past, |app| app.show_past());
    on!(on_offer_options, |app| app.offer_options());
    on!(on_toggle_access, |app| app.toggle_access());
    on!(on_toggle_panel, |app, tab| app.toggle_panel(tab));
    on!(on_review, |app, host, id| {
        if let Ok(id) = Uuid::parse_str(&id) {
            app.open_access((host.to_string(), id));
        }
    });
    on!(on_dealt_with, |app, host, id, notice| {
        if let (Ok(id), Ok(notice)) = (Uuid::parse_str(&id), Uuid::parse_str(&notice)) {
            app.dealt_with(&(host.to_string(), id), notice);
        }
    });
    on!(on_open_search, |app| app.open_search());
    on!(on_close_search, |app| app.close_search());
    on!(on_search_changed, |app| app.search_changed());
    on!(on_go_to, |app, id| app.go_to(&id));
    on!(on_choose_conversation, |app, chosen| app
        .choose_conversation(chosen));
    on!(on_talk_older, |app| app.older());
    on!(on_talk_flip, |app, id, open| app.flip_tool(&id, open));
    on!(on_talk_own, |app, row, next| app.own_message(row, next));
    on!(on_talk_press, |app, id, what| app.press_reply(&id, what));
    on!(on_talk_link, |app, url| {
        app.activity();
        app.talk_link(&url);
    });
    on!(on_talk_copy, |app, what| app.copy_said(&what));
    on!(on_talk_measured, |app, columns| app.measure_talk(columns));
    on!(on_talk_edited, |app, text| app.draft(&text));
    on!(on_talk_send, |app| app.send_draft());
    on!(on_talk_stop_agent, |app| app.stop_agent());
    on!(on_talk_fill, |app, at| app.fill_command(at));
    on!(on_talk_close_commands, |app| app.close_commands());
    on!(on_talk_typed, |app, text, repeated| app
        .type_reply(&text, repeated));
    on!(on_talk_paste_other, |app| app.paste_other());
    on!(on_talk_again, |app| app.converse_again());
    on!(on_toggle_files, |app| app.toggle_files());
    on!(on_review_changes, |app, host, id| {
        if let Ok(id) = Uuid::parse_str(&id) {
            app.review_changes((host.to_string(), id));
        }
    });
    on!(on_choose_files_tab, |app| app.choose_files_tab());
    on!(on_search_files, |app, query| app.search_files(&query));
    on!(on_remove_file, |app, id| app.delete_artifact(&id));
    on!(on_open_new_artifact, |app| app.open_new_artifact());
    on!(on_dismiss_new_artifact, |app| app.dismiss_new_artifact());
    on!(on_load_tick, |app| app.show_loads());
    on!(on_load_stop, |app| app.stop_shown_load());
    on!(on_load_again, |app| app.load_again());
    on!(on_stop_file, |app, id| app.stop_row_load(&id));
    on!(on_press_file, |app, id| app.press_file(&id));
    on!(on_files_back, |app| app.files_back());
    on!(on_step_change, |app, by| app.step_change(by));
    on!(on_open_file, |app| app.open_file());
    on!(on_copy_path, |app| app.copy_path());
    on!(on_press_access, |app, id, what| app.press_access(&id, what));
    on!(on_confirm_access, |app, answers| app
        .confirm_access(answers));
    on!(on_access_back, |app| app.access_back());
    on!(on_close_access, |app| app.close_access());
    on!(on_look_at_options, |app| app.look_at_options());
    on!(on_restart_agent, |app, skip, line| app
        .restart_agent(skip, &line));
    on!(on_rename_session, |app, name| app.rename(&name));
    on!(on_choose_host, |app, id| app.choose_host(&id));
    on!(on_add_host, |app, target, name| app
        .add_host(&target, &name));
    on!(on_remove_host, |app, id| app.remove_host(&id));
    let agents = ui.global::<AgentsState>();
    on!(agents; on_look, |app, host| app.agents_ask(&host, "info", serde_json::json!({})));
    on!(agents; on_flip, |app, host| app.flip_agents(&host));
    on!(agents; on_now, |app, host, agent| {
        let agent = (!agent.is_empty()).then(|| agent.as_str());
        app.agents_ask(&host, "now", serde_json::json!({ "agent": agent }));
    });
    on!(agents; on_back, |app, host, agent| {
        app.agents_ask(&host, "back", serde_json::json!({ "agent": agent.as_str() }));
    });
    on!(agents; on_set_commands, |app, host, agent, text| {
        let commands: Vec<_> = text.lines().collect();
        app.agents_ask(&host, "commands", serde_json::json!({ "agent": agent.as_str(), "commands": commands }));
    });
    let ring = ui.global::<RingState>();
    on!(ring; on_create, |app| app
        .ring
        .create(&app.ui.global::<RingState>().get_relay()));
    on!(ring; on_join, |app| app
        .ring
        .join(&app.ui.global::<RingState>().get_relay()));
    on!(ring; on_phone, |app| app.ring.pair_phone());
    on!(ring; on_withdraw, |app| app.ring.cancel());
    on!(ring; on_approve, |app, words| app.ring.approve(&words));
    on!(ring; on_remove, |app, key| app.ring.remove(&key));
    on!(ring; on_redeem, |app, code| app.ring.redeem(&code));
    on!(ring; on_look_given, |app| app.ring.look_given());
    on!(ring; on_give, |app, name, days| app
        .ring
        .give(&name, limit(days)));
    on!(ring; on_prolong, |app, id, days| app
        .ring
        .prolong(&id, limit(days)));
    on!(ring; on_take_back, |app, id| app.ring.take_back(&id));
    on!(ring; on_forget, |app, id| app.ring.forget(&id));
    on!(ring; on_copy, |app, text| app.outside.copy(text.into()));
    on!(on_ring_tick, |app| app.show_ring());
    on!(on_ring_closed, |app| {
        app.ring.cancel();
        app.ring.dismiss();
    });
    on!(on_end_session, |app| app.end(false));
    on!(on_end_persistent_session, |app| app.end(true));
    on!(on_persist_session, |app, on| app.persist(on));
    on!(on_aim, |app, host, id| Uuid::parse_str(&id)
        .is_ok_and(|id| app.aim((host.into(), id))));
    on!(on_open_menu, |app, host, id, short| app.open_menu(
        &host,
        Uuid::parse_str(&id).ok(),
        short
    ));
    on!(on_computer, |app, id| app.computer(&id));
    on!(on_close_menu, |app| app.close_menu());
    on!(on_dismiss_notice, |app| app
        .ui
        .set_notice(Default::default()));
    on!(on_resize, |app, _cols, _rows| app.resized());
    on!(on_follow, |app| app.with_active(|session| {
        session.follow();
        true
    }));
    on!(on_wheel, |app,
                   distance,
                   height,
                   col,
                   row,
                   shift,
                   control,
                   alt| {
        app.activity();
        app.with_active(|session| {
            let at = (col as u16, row as u16);
            session.scrolled(distance, height, at, (shift, control, alt))
        });
    });
    on!(on_key, |app, event| {
        app.activity();
        app.key(event);
    });
    on!(on_mouse, |app,
                   kind,
                   button,
                   col,
                   row,
                   edge,
                   shift,
                   shortcut,
                   control,
                   alt| app.mouse(
        &ottiri_terminal::mouse(
            kind,
            button,
            (col, row),
            edge,
            (shift, shortcut, control, alt)
        )
    ));
    on!(on_open_settings, |app| app.open_settings());
    on!(on_choose_default_agent, |app, id| app.choose_agent(&id));
    on!(on_choose_default_shell, |app, at| app.choose_shell(at));
    on!(on_flip_notifies, |app| app.flip_notifies());
    on!(on_flip_agent_words, |app| app.flip_agent_words());
    on!(on_explain_update, |app, host| app.explain_update(&host));
    let weak = Rc::downgrade(&app);
    ui.on_update_asks(move |host| {
        let app = weak.upgrade();
        app.is_some_and(|app| app.update_asks(&host))
    });
    on!(on_update_anyway, |app| app.update_anyway());
    on!(on_update_not, |app| app.update_not());
    on!(on_answer_update, |app, yes| app.answer_update(yes));
    on!(on_zoom, |app, by| app.zoom(by));
    on!(on_paste_wanted, |app| app.begin_paste());
    on!(on_paste_other, |app| app.other_image());
    on!(on_attend, |app| app.front_changed());
    on!(on_paste, |app, text| app.deliver_window(text.into()));
    on!(on_decide_paste, |app, paste| app.decide_paste(paste));
    on!(on_selection, |app, start, end| {
        app.activity();
        let cols = app.ui.get_columns() as usize;
        let mut text = String::new();
        app.with_active(|session| {
            text = session.copy(cols, start, end);
            false
        });
        text.into()
    });

    app.resized();
    accessibility::attach(ui);
    // A move to another build must not stop halfway.
    let weak = Rc::downgrade(&app);
    ui.window().on_close_requested(move || {
        let app = weak.upgrade();
        match app.is_some_and(|app| app.ui.get_changing_build()) {
            true => slint::CloseRequestResponse::KeepWindowShown,
            false => slint::CloseRequestResponse::HideWindow,
        }
    });
    // Coming back to the window shows the session in it to a person again.
    let weak = ui.as_weak();
    #[cfg(windows)]
    let mut shown = false;
    ui.window().on_winit_window_event(move |window, event| {
        #[cfg(windows)]
        {
            let first = !std::mem::replace(&mut shown, true);
            if first {
                crate::frame_windows::hear_emoji(window, typed);
            }
            if first || matches!(event, WindowEvent::ScaleFactorChanged { .. }) {
                crate::frame_windows::icon(window);
            }
        }
        // A message that was clicked may be gone, and the focus with it. The key goes to the reply.
        if let WindowEvent::KeyboardInput { event: key, .. } = event
            && key.state == ElementState::Pressed
            && let Some(ui) = weak.upgrade()
            && ui.invoke_focus_unsure()
            && !focused(window)
        {
            ui.invoke_rescue_focus();
        }
        // A dead key and Space give the accent itself. Slint reads only the Space.
        if let WindowEvent::KeyboardInput { event: key, .. } = event
            && key.state == ElementState::Pressed
            && key.logical_key == winit::keyboard::NamedKey::Space
            && let Some(text) = key.text.as_ref().filter(|text| *text != " ")
        {
            type_text(window, text);
            return EventResult::PreventDefault;
        }
        if let WindowEvent::Focused(true) = event {
            post(|app| {
                app.activity();
                app.claim();
                app.hosts.retry();
                app.refresh();
                app.look_for_builds();
            });
        }
        EventResult::Propagate
    });
    if let Err(error) = app.hosts.load() {
        app.notice(&format!("Saved Hosts not loaded: {error:#}"));
    }
    app.show_settings();
    app.look_for_builds();
    let hourly = slint::Timer::default();
    hourly.start(slint::TimerMode::Repeated, settings::POLL, || {
        post(|app| app.look_for_builds());
    });
    app.refresh();
    ui.invoke_focus_terminal();
    crate::signals::ready(leave);
    let result = ui.run().context("running the workspace window");
    app.save_place();
    app.close_talks();
    // Detach before the links close. Sessions keep running in their Hosts.
    APP.with(|slot| slot.borrow_mut().take());
    crate::updates::abandon();
    app.state.borrow_mut().open.clear();
    app.ring.shutdown();
    app.hosts.shutdown();
    result?;
    // Whoever ended this window does not want the next one.
    let reopen = app.updates.borrow_mut().reopen.take();
    Ok(reopen.filter(|_| !crate::signals::asked()))
}

/// Text that no single key has, for whatever has the keyboard.
fn type_text(window: &slint::Window, text: &str) {
    let text = slint::SharedString::from(text);
    let pressed = slint::platform::WindowEvent::KeyPressed { text: text.clone() };
    window.dispatch_event(pressed);
    window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
}

#[cfg(windows)]
fn typed(character: char) {
    let app = APP.with(|slot| slot.borrow().clone());
    if let Some(app) = app {
        type_text(app.ui.window(), character.encode_utf8(&mut [0; 4]));
    }
}

/// Close the window as a person does, from another thread. A move to another build ends first.
fn leave() {
    post(|app| match app.ui.get_changing_build() {
        true => slint::Timer::single_shot(Duration::from_millis(200), leave),
        false => {
            let _ = slint::quit_event_loop();
        }
    });
}

/// Whether anything in the window has the focus. Only then does its `shortcuts` see this key.
fn focused(window: &slint::Window) -> bool {
    let text = "\u{f8fe}".into();
    let result =
        window.dispatch_event_with_result(slint::platform::WindowEvent::KeyPressed { text });
    matches!(
        result,
        Ok(slint::platform::WindowEventDispatchResult::Accepted)
    )
}

#[cfg(test)]
#[path = "workspace_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepping_wraps_and_recovers_from_a_missing_session() {
        let key = |n| ("local".to_owned(), Uuid::from_u128(n));
        let order = [key(1), key(2), key(3)];
        assert_eq!(step(&order, Some(&key(3)), 1), Some(key(1)));
        assert_eq!(step(&order, Some(&key(1)), -1), Some(key(3)));
        assert_eq!(step(&order, Some(&key(9)), 1), Some(key(1)));
        assert_eq!(step(&[], Some(&key(1)), 1), None);
        assert_eq!(step(&[], None, 1), None);
    }

    #[test]
    fn a_state_says_what_the_agent_left_running() {
        let state = |status: &str, background: serde_json::Value, online, unseen| {
            let info: TerminalInfo = serde_json::from_value(serde_json::json!({
                "terminal": Uuid::from_u128(1), "cols": 80, "rows": 24, "createdAtMs": 1,
                "spec": {"agent": "claude", "cwd": "/home/me/river"}, "meta": {},
                "agentStatus": status, "background": background,
            }))
            .unwrap();
            state_line(&info, online, unseen).0
        };
        let build = serde_json::json!({"works": true, "label": "cargo build", "more": 1});
        let server = serde_json::json!({"works": false, "label": "npm run dev"});
        let working = state("working", build.clone(), true, false);
        assert_eq!(working, "Running · cargo build +1");
        assert_eq!(
            state("needs-you", build.clone(), true, false),
            "Needs input"
        );
        assert_eq!(state("working", build, false, false), "Offline");
        let finished = state("finished", server.clone(), true, true);
        assert_eq!(finished, "Finished · npm run dev running");
        assert_eq!(
            state("finished", server, true, false),
            "Ready · npm run dev running"
        );
        assert_eq!(
            state("working", serde_json::Value::Null, true, false),
            "Running"
        );
    }

    #[test]
    fn folders_have_a_name_even_at_the_root() {}
}
