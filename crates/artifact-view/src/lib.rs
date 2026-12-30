//! Shows an Artifact on this device (ADR-0016). The Desktop opens the address in the browser,
//! the Mobile in its WebView; both get the same page: the Ottiri bar (`bar.html`) around a frame
//! with what the agent made.
//!
//! The agent's page is untrusted. It runs in a sandboxed frame with an origin of its own, so it
//! reaches neither the bar, nor this server's answers, nor another Artifact. It may load
//! scripts, styles, fonts and pictures from the web, but cannot ask for data in the background.
//! It can only hand the bar a text, which the user sees and sends, or drops.
//!
//! The server listens on 127.0.0.1 only. Every address holds a secret; the one given to another
//! program (whose arguments other users can read) works once.

mod http;

use base64::Engine;
use http::{Answer, Request};
use ottiri_protocol::artifact::{link, ArtifactInfo, Bundle, ENTRY, TITLE_MAX_CHARS};
use ottiri_protocol::msg::{ReplyState, ReturnReason, SUBMIT_NEEDS_YOU, SUBMIT_QUEUE_FULL};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Artifacts kept in memory. The one that no page asked about for the longest goes first.
const VIEWS_MAX: usize = 12;
const DOORS_MAX: usize = 16;
const MEMORY_MAX: usize = 150 * 1024 * 1024;
/// How long an address for the browser waits for it.
const TICKET: Duration = Duration::from_secs(120);
/// What a page may offer to send.
const TEXT_MAX_CHARS: usize = 8000;
/// How much of a page one call asks for: small on a slow line, so that its progress moves and no
/// part takes long; large on a fast one, for fewer messages. An older Host always sends 1 MiB.
const PART_MIN: u64 = 16 * 1024;
const PART_FIRST: u64 = 64 * 1024;
const PART_MAX: u64 = 1024 * 1024;
/// Nothing arrived for so long that the user is told.
const QUIET: Duration = Duration::from_secs(4);
/// Why a page did not arrive that somebody stopped with [`Server::stop`].
pub const STOPPED: &str = "it was stopped";
const BAR: &str = include_str!("bar.html");
const PAGE_API: &str = concat!("<script>", include_str!("page.js"), "</script>");

/// The Host of one Artifact, as the app reaches it. Every function may block, except `now`.
pub trait Source: Send + Sync {
    /// A call of the Host (`artifact_open`, `artifact_read`).
    fn call(&self, method: &str, params: Value) -> Result<Value, String>;
    /// The Artifact in the Host's last list, without asking; an error says why it is not there.
    fn now(&self) -> Result<ArtifactInfo, String>;
    /// Give the session's agent `text`. The same `reply` is never given twice.
    fn send(&self, reply: Uuid, text: String) -> Result<ReplyState, String>;
    fn state(&self, reply: Uuid) -> Result<ReplyState, String>;
}

/// The secrets of one page in a browser.
struct Door {
    /// For the bar. The page never learns it.
    bar: String,
    /// For the files of the page.
    files: String,
}

struct Ticket {
    ticket: String,
    bar: String,
    at: Instant,
    used: bool,
}

struct View {
    /// The Host and the Artifact.
    key: (String, Uuid),
    source: Arc<dyn Source>,
    /// One for each time it was opened, the newest last.
    doors: Vec<Door>,
    info: ArtifactInfo,
    files: Arc<HashMap<String, Vec<u8>>>,
    used: Instant,
}

impl View {
    /// The secret for the files that goes with the bar's.
    fn files(&self, bar: &str) -> String {
        let door = self.doors.iter().find(|door| door.bar == bar);
        door.map_or_else(String::new, |door| door.files.clone())
    }
    fn size(&self) -> usize {
        self.info.bytes as usize
    }
}

/// How far a page is that is on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Bytes that arrived, of `size`. Both are 0 until the first part is here.
    pub got: u64,
    pub size: u64,
    /// The agent changed the page meanwhile, and it started again.
    pub again: bool,
    /// How long nothing has arrived.
    pub quiet: Duration,
}

impl Progress {
    /// Part of the whole, once its size is known.
    pub fn part(&self) -> Option<f32> {
        (self.size > 0).then(|| self.got as f32 / self.size as f32)
    }

    /// For the user. `host`: what to call the computer it comes from.
    pub fn words(&self, host: &str) -> String {
        let amount = match self.size {
            0 => None,
            size if size < 1_000_000 => {
                Some(format!("{} of {} KB", self.got / 1000, size.div_ceil(1000)))
            }
            size => Some(format!(
                "{:.1} of {:.1} MB",
                self.got as f64 / 1e6,
                size as f64 / 1e6
            )),
        };
        let quiet = self.quiet >= QUIET;
        match amount {
            Some(amount) if quiet => format!("Waiting for {host}… {amount}"),
            None if quiet => format!("Waiting for {host}…"),
            Some(amount) if self.again => format!("The page changed, loading it again: {amount}"),
            None if self.again => "The page changed, loading it again…".into(),
            Some(amount) => amount,
            None => "Loading…".into(),
        }
    }
}

/// One page on its way.
struct Load {
    key: (String, Uuid),
    got: u64,
    size: u64,
    again: bool,
    heard: Instant,
    stopped: bool,
}

type Way = Arc<Mutex<Load>>;

#[derive(Default)]
struct State {
    /// At most one for each Artifact that was not stopped.
    loads: Vec<Way>,
    views: Vec<View>,
    tickets: Vec<Ticket>,
}

struct Shared {
    port: u16,
    state: Mutex<State>,
    /// A load ended or was stopped.
    ended: Condvar,
}

#[derive(Clone)]
pub struct Server(Arc<Shared>);

fn secret() -> String {
    Uuid::new_v4().simple().to_string()
}

impl Server {
    pub fn start() -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let shared = Arc::new(Shared {
            port,
            state: Mutex::default(),
            ended: Condvar::new(),
        });
        let serve = shared.clone();
        http::listen(listener, port, move |request| serve.answer(request));
        Ok(Self(shared))
    }

    /// Let go of every Artifact. The pages that are open say so.
    pub fn clear(&self) {
        let mut state = self.0.state.lock().unwrap();
        for load in &state.loads {
            load.lock().unwrap().stopped = true;
        }
        *state = State::default();
        self.0.ended.notify_all();
    }

    /// How far the Artifact is, while [`Server::show`] or a page's Reload gets it.
    pub fn progress(&self, host: &str, id: Uuid) -> Option<Progress> {
        self.0.progress(&(host.to_owned(), id))
    }

    /// Get no more of the Artifact. Whoever waits for it hears [`STOPPED`], at the latest when
    /// the part on its way is here; it can be opened again at once.
    pub fn stop(&self, host: &str, id: Uuid) {
        self.0.stop(&(host.to_owned(), id));
    }

    /// Fetch the Artifact, unless this version is here already, and give the address that shows
    /// it. The address works once. If it is on its way already, this waits for that.
    pub fn show(&self, host: &str, id: Uuid, source: Arc<dyn Source>) -> Result<String, String> {
        let key = (host.to_owned(), id);
        let bar = secret();
        let door = Door {
            bar: bar.clone(),
            files: secret(),
        };
        let view = |state: &mut State, info: ArtifactInfo, files: Files| {
            let at = state.views.iter().position(|view| view.key == key);
            let mut doors = at.map_or_else(Vec::new, |at| state.views.remove(at).doors);
            if doors.len() == DOORS_MAX {
                doors.remove(0);
            }
            doors.push(door);
            state.views.push(View {
                key: key.clone(),
                source: source.clone(),
                doors,
                info,
                files,
                used: Instant::now(),
            });
            state.trim();
        };
        self.0.bring(&key, &*source, view)?;
        let mut state = self.0.state.lock().unwrap();
        let ticket = secret();
        state.tickets.retain(|one| one.at.elapsed() < TICKET);
        state.tickets.push(Ticket {
            ticket: ticket.clone(),
            bar,
            at: Instant::now(),
            used: false,
        });
        Ok(format!("http://127.0.0.1:{}/open/{ticket}", self.0.port))
    }
}

impl State {
    /// Let go of what nobody looked at for the longest, but never of the newest.
    fn trim(&mut self) {
        while self.views.len() > 1
            && (self.views.len() > VIEWS_MAX
                || self.views.iter().map(View::size).sum::<usize>() > MEMORY_MAX)
        {
            let last = self.views.len() - 1;
            let oldest = (0..last).min_by_key(|at| self.views[*at].used).unwrap();
            self.views.remove(oldest);
        }
    }
}

type Files = Arc<HashMap<String, Vec<u8>>>;

/// The newest version of an Artifact. `known` is not fetched again.
fn fetch(
    source: &dyn Source,
    id: Uuid,
    known: Option<(u32, Files)>,
    load: &Mutex<Load>,
) -> Result<(ArtifactInfo, Files), String> {
    const ODD: &str = "the Host sent something else";
    let mut why = String::new();
    // What arrived of a version, so that a try after a lost connection goes on from there.
    let mut here: Option<(u32, Vec<u8>)> = None;
    // The agent can change it while it is on its way.
    for _ in 0..3 {
        if load.lock().unwrap().stopped {
            return Err(STOPPED.into());
        }
        let asked = Instant::now();
        let info = source.call("artifact_open", json!({ "artifact": id }))?;
        let there_and_back = asked.elapsed();
        let info: ArtifactInfo = serde_json::from_value(info).map_err(|_| ODD)?;
        if let Some((_, files)) = known.as_ref().filter(|known| known.0 == info.version) {
            if info.unseen {
                // Reading it would say so. The page opens also when this is lost.
                let args = json!({ "artifact": id, "version": info.version });
                let _ = source.call("artifact_seen", args);
            }
            return Ok((info, files.clone()));
        }
        if here.as_ref().is_some_and(|here| here.0 != info.version) {
            here = None;
            let mut load = load.lock().unwrap();
            (load.got, load.size, load.again) = (0, 0, true);
        }
        let (_, bytes) = here.get_or_insert_with(|| (info.version, Vec::new()));
        match download(source, id, info.version, there_and_back, load, bytes) {
            Ok(()) => {
                let bundle = Bundle::unpack(bytes).map_err(|_| ODD)?;
                return Ok((info, Arc::new(bundle.files.into_iter().collect())));
            }
            Err(error) => why = error,
        }
    }
    Err(why)
}

/// The next part's length, after one of `len` bytes that was on the line for `took`. Between two
/// parts the line waits, so they are as long as steady progress allows.
fn next_part(len: u64, took: Duration) -> u64 {
    match took.as_millis() {
        0..=500 => (len * 2).min(PART_MAX),
        501..=2500 => len,
        _ => (len / 2).max(PART_MIN),
    }
}

/// Add to `bytes` what is missing of the version.
fn download(
    source: &dyn Source,
    id: Uuid,
    version: u32,
    there_and_back: Duration,
    load: &Mutex<Load>,
    bytes: &mut Vec<u8>,
) -> Result<(), String> {
    const ODD: &str = "the Host sent something else";
    // Compressed, so hardly ever as large as its files; never much larger.
    const MOST: usize = ottiri_protocol::artifact::BYTES_MAX * 2;
    let mut len = PART_FIRST;
    loop {
        if load.lock().unwrap().stopped {
            return Err(STOPPED.into());
        }
        let asked = Instant::now();
        let part = json!({ "artifact": id, "version": version, "offset": bytes.len(), "len": len });
        let part = source.call("artifact_read", part)?;
        let size = part["size"].as_u64().ok_or(ODD)? as usize;
        let more = part["bytesBase64"].as_str().ok_or(ODD)?;
        let more = base64::engine::general_purpose::STANDARD.decode(more);
        let more = more.map_err(|_| ODD)?;
        if size > MOST || (more.is_empty() && bytes.len() < size) {
            return Err(ODD.into());
        }
        bytes.extend_from_slice(&more);
        len = next_part(len, asked.elapsed().saturating_sub(there_and_back));
        {
            let mut load = load.lock().unwrap();
            (load.got, load.size) = (bytes.len() as u64, size as u64);
            load.heard = Instant::now();
        }
        if bytes.len() >= size {
            return Ok(());
        }
    }
}

/// Takes the load away however its fetching ends.
struct OnItsWay<'a>(&'a Shared, &'a Way);

impl Drop for OnItsWay<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.loads.retain(|one| !Arc::ptr_eq(one, self.1));
        }
        self.0.ended.notify_all();
    }
}

fn origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

impl Shared {
    fn progress(&self, key: &(String, Uuid)) -> Option<Progress> {
        let state = self.state.lock().unwrap();
        let mut loads = state.loads.iter().map(|load| load.lock().unwrap());
        let load = loads.find(|load| load.key == *key && !load.stopped)?;
        Some(Progress {
            got: load.got,
            size: load.size,
            again: load.again,
            quiet: load.heard.elapsed(),
        })
    }

    fn stop(&self, key: &(String, Uuid)) {
        let state = self.state.lock().unwrap();
        for load in &state.loads {
            let mut load = load.lock().unwrap();
            load.stopped |= load.key == *key;
        }
        self.ended.notify_all();
    }

    /// Get the newest version of an Artifact and `keep` it. Two never get the same one at once:
    /// the second waits, and then finds it here.
    fn bring(
        &self,
        key: &(String, Uuid),
        source: &dyn Source,
        keep: impl FnOnce(&mut State, ArtifactInfo, Files),
    ) -> Result<(), String> {
        let load = Arc::new(Mutex::new(Load {
            key: key.clone(),
            got: 0,
            size: 0,
            again: false,
            heard: Instant::now(),
            stopped: false,
        }));
        let known = {
            let mut state = self.state.lock().unwrap();
            loop {
                let mut loads = state.loads.iter();
                let other = loads.find(|other| {
                    let other = other.lock().unwrap();
                    other.key == *key && !other.stopped
                });
                let Some(other) = other.cloned() else { break };
                state = self.ended.wait(state).unwrap();
                if other.lock().unwrap().stopped {
                    return Err(STOPPED.into());
                }
            }
            state.loads.push(load.clone());
            let view = state.views.iter().find(|view| view.key == *key);
            view.map(|view| (view.info.version, view.files.clone()))
        };
        let on_its_way = OnItsWay(self, &load);
        load.lock().unwrap().heard = Instant::now();
        let got = fetch(source, key.1, known, &load);
        let mut state = self.state.lock().unwrap();
        let stopped = load.lock().unwrap().stopped;
        let done = match got {
            _ if stopped => Err(STOPPED.into()),
            Ok((info, files)) => {
                keep(&mut state, info, files);
                Ok(())
            }
            Err(error) => Err(error),
        };
        // Together with `keep`: who waits must find one or the other.
        state.loads.retain(|one| !Arc::ptr_eq(one, &load));
        drop(state);
        drop(on_its_way);
        done
    }

    fn answer(&self, request: Request) -> Answer {
        let path = request.path.clone();
        let mut parts = path.trim_start_matches('/').splitn(3, '/');
        let first = parts.next().unwrap_or_default();
        let secret = parts.next().unwrap_or_default();
        let rest = parts.next();
        let get = request.method == "GET";
        match (first, rest) {
            ("open", None) if get => self.redeem(secret),
            ("p", Some(rest)) if get => self.file(secret, rest),
            ("a", Some("")) if get => match self.view(secret, |_| ()) {
                Some(()) => self.bar(secret),
                None => Answer::gone(),
            },
            ("a", Some("state")) if get => self.state(secret, &request),
            ("a", Some("progress")) if get => match self.view(secret, |view| view.key.clone()) {
                Some(key) => Answer::json(match self.progress(&key) {
                    Some(now) => json!({ "words": now.words("its computer") }),
                    None => Value::Null,
                }),
                None => Answer::gone(),
            },
            // Only the bar: a page has another origin, and no other site knows the secret.
            ("a", Some(deed @ ("reload" | "stop" | "send")))
                if request.method == "POST" && request.origin == Some(origin(self.port)) =>
            {
                match deed {
                    "reload" => self.reload(secret),
                    "stop" => match self.view(secret, |view| view.key.clone()) {
                        Some(key) => {
                            self.stop(&key);
                            Answer::json(json!({}))
                        }
                        None => Answer::gone(),
                    },
                    _ => self.send(secret, &request.body),
                }
            }
            _ => Answer::not_found(),
        }
    }

    fn view<T>(&self, bar: &str, read: impl FnOnce(&mut View) -> T) -> Option<T> {
        let mut state = self.state.lock().unwrap();
        let opens = |view: &&mut View| view.doors.iter().any(|door| door.bar == bar);
        let view = state.views.iter_mut().find(opens)?;
        view.used = Instant::now();
        Some(read(view))
    }

    fn redeem(&self, ticket: &str) -> Answer {
        let mut state = self.state.lock().unwrap();
        let mut tickets = state.tickets.iter_mut();
        let known = tickets.find(|one| one.ticket == ticket && one.at.elapsed() < TICKET);
        let Some(one) = known else {
            return Answer::gone();
        };
        let bar = one.bar.clone();
        if !std::mem::replace(&mut one.used, true) {
            return Answer::go(format!("/a/{bar}/"));
        }
        // Two had the address, and one of them is not the user's browser.
        for view in &mut state.views {
            view.doors.retain(|door| door.bar != bar);
        }
        Answer::gone()
    }

    fn bar(&self, secret: &str) -> Answer {
        let Some(files) = self.view(secret, |view| view.files(secret)) else {
            return Answer::gone();
        };
        let nonce = crate::secret();
        let page = format!("{}/p/{files}/", origin(self.port));
        let policy = format!(
            "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; \
             connect-src 'self'; frame-src {page}; frame-ancestors 'none'; base-uri 'none'; \
             form-action 'none'"
        );
        Answer::ok("text/html; charset=utf-8", BAR.replace("{nonce}", &nonce))
            .with("Content-Security-Policy", policy)
            .with("X-Frame-Options", "DENY".into())
            .with("Cross-Origin-Opener-Policy", "same-origin".into())
    }

    /// A file of the version that is open. An older one is gone with its version.
    fn file(&self, files_secret: &str, rest: &str) -> Answer {
        let (version, path) = rest.split_once('/').unwrap_or((rest, ""));
        let files = {
            let mut state = self.state.lock().unwrap();
            let view = state
                .views
                .iter_mut()
                .find(|view| view.doors.iter().any(|door| door.files == files_secret));
            let Some(view) = view.filter(|view| view.info.version.to_string() == version) else {
                return Answer::not_found();
            };
            view.used = Instant::now();
            view.files.clone()
        };
        let path = if path.is_empty() { ENTRY } else { path };
        let Some(bytes) = files.get(path) else {
            return Answer::not_found();
        };
        let kind = http::kind(path);
        let body = match kind.starts_with("text/html") {
            true => with_api(bytes),
            false => bytes.clone(),
        };
        let base = format!("{}/p/{files_secret}/", origin(self.port));
        let policy = format!(
            "sandbox allow-scripts; default-src 'none'; \
             script-src {base} https: blob: 'unsafe-inline' 'unsafe-eval'; \
             style-src {base} https: 'unsafe-inline'; font-src {base} https: data:; \
             img-src {base} https: data: blob:; media-src {base} https: data: blob:; \
             worker-src blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; \
             base-uri 'none'; form-action 'none'; frame-ancestors {}",
            origin(self.port)
        );
        Answer::ok(kind, body)
            .with("Content-Security-Policy", policy)
            // The page has no origin: modules and fonts of its own need the permission.
            .with("Access-Control-Allow-Origin", "*".into())
    }

    fn state(&self, secret: &str, request: &Request) -> Answer {
        let seen = self.view(secret, |view| {
            (view.source.clone(), view.info.clone(), view.files(secret))
        });
        let Some((source, info, files)) = seen else {
            return Answer::gone();
        };
        let now = source.now();
        let newest = now.as_ref().map_or(info.version, |now| now.version);
        let reply = request.query("reply").and_then(|id| id.parse().ok());
        let reply = reply.map(|id: Uuid| match source.state(id) {
            Ok(state) => told(&state),
            // The next look asks again.
            Err(_) => json!({ "state": "asking" }),
        });
        Answer::json(json!({
            "title": info.title,
            "version": info.version,
            "newest": newest,
            "page": format!("/p/{files}/{}/{ENTRY}", info.version),
            "away": now.err().map(|why| sentence(&why)),
            "reply": reply,
        }))
    }

    fn reload(&self, secret: &str) -> Answer {
        let seen = self.view(secret, |view| (view.source.clone(), view.key.clone()));
        let Some((source, key)) = seen else {
            return Answer::gone();
        };
        let view = |state: &mut State, info: ArtifactInfo, files: Files| {
            if let Some(view) = state.views.iter_mut().find(|view| view.key == key) {
                (view.info, view.files) = (info, files);
            }
        };
        match self.bring(&key, &*source, view) {
            Ok(()) => Answer::json(json!({})),
            Err(error) if error == STOPPED => Answer::json(json!({ "stopped": true })),
            Err(error) => Answer::json(json!({ "error": error })),
        }
    }

    /// The user pressed Send in the bar.
    fn send(&self, secret: &str, body: &[u8]) -> Answer {
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        let reply = body["reply"].as_str().and_then(|id| id.parse().ok());
        let version = body["version"].as_u64();
        let text = body["text"].as_str().map(str::trim);
        let (Some(reply), Some(version), Some(text)) = (reply, version, text) else {
            return Answer::not_found();
        };
        let error = |text: &str| Answer::json(json!({ "error": text }));
        if text.is_empty() {
            return error("There is nothing to send.");
        }
        if text.chars().count() > TEXT_MAX_CHARS {
            return error("The text is too long.");
        }
        let seen = self.view(secret, |view| (view.source.clone(), view.info.clone()));
        let Some((source, info)) = seen else {
            return Answer::gone();
        };
        match source.send(reply, message(&info, version, text)) {
            Ok(state) => Answer::json(told(&state)),
            Err(why) => error(&refusal(&why)),
        }
    }
}

/// What the agent reads. It starts with words, so no agent takes it for a command.
fn message(info: &ArtifactInfo, version: u64, text: &str) -> String {
    let title = info.title.chars().filter(|c| !c.is_control());
    let title: String = title.take(TITLE_MAX_CHARS).collect();
    let link = link(info.id);
    format!("From your Artifact \"{title}\" (version {version}, {link}):\n\n{text}")
}

fn sentence(why: &str) -> String {
    let mut chars = why.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).chain(['.']).collect()
}

const NEEDS_YOU: &str = "The agent is asking you something. Answer that first, then send this.";

fn refusal(why: &str) -> String {
    match why {
        SUBMIT_NEEDS_YOU => NEEDS_YOU.into(),
        SUBMIT_QUEUE_FULL => "Too many messages already wait for this agent.".into(),
        _ => format!("Not sent: {why}."),
    }
}

/// A state for the bar: `state` is `sent`, `waiting` or `back` (the text was not sent).
fn told(state: &ReplyState) -> Value {
    let back = |text: &str| json!({ "state": "back", "text": text });
    match state {
        ReplyState::Queued | ReplyState::Typing => json!({ "state": "waiting" }),
        ReplyState::Sent => json!({ "state": "sent" }),
        ReplyState::Unconfirmed => {
            back("The agent may not have got this. Look at the session before you send it again.")
        }
        ReplyState::Unknown => back("Ottiri does not know whether this was sent."),
        ReplyState::Returned { reason } => back(match reason {
            ReturnReason::NeedsYou => NEEDS_YOU,
            ReturnReason::Ended => "Not sent: the session has ended.",
            ReturnReason::Expired => "Not sent: the agent worked for too long. Send it again.",
            ReturnReason::Cancelled => "It was taken back.",
            ReturnReason::Stopping => "Not sent: Ottiri was restarted. Send it again.",
            _ => "Not sent: the agent did not take it. Send it again.",
        }),
    }
}

/// A page with `ottiri.send`, before any script of its own. After the doctype, or the browser
/// would show the page in its mode for very old ones.
fn with_api(html: &[u8]) -> Vec<u8> {
    let bom = if html.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let mut at = bom;
    loop {
        let rest = &html[at..];
        let blank = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        let rest = &rest[blank..];
        let end = |mark: &[u8]| rest.windows(mark.len()).position(|w| w == mark);
        if rest.starts_with(b"<!--") {
            let Some(end) = end(b"-->") else { break };
            at += blank + end + 3;
        } else if rest.len() > 9 && rest[..9].eq_ignore_ascii_case(b"<!doctype") {
            let Some(end) = end(b">") else { break };
            at += blank + end + 1;
            break;
        } else {
            at = bom;
            break;
        }
    }
    [&html[..at], PAGE_API.as_bytes(), &html[at..]].concat()
}

#[cfg(test)]
mod tests;
