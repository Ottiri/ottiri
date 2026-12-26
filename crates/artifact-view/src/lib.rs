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
use std::sync::{Arc, Mutex};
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

#[derive(Default)]
struct State {
    views: Vec<View>,
    tickets: Vec<Ticket>,
}

struct Shared {
    port: u16,
    state: Mutex<State>,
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
        });
        let serve = shared.clone();
        http::listen(listener, port, move |request| serve.answer(request));
        Ok(Self(shared))
    }

    /// Let go of every Artifact. The pages that are open say so.
    pub fn clear(&self) {
        *self.0.state.lock().unwrap() = State::default();
    }

    /// Fetch the Artifact, unless this version is here already, and give the address that shows
    /// it. The address works once.
    pub fn show(&self, host: &str, id: Uuid, source: Arc<dyn Source>) -> Result<String, String> {
        let key = (host.to_owned(), id);
        let known = {
            let state = self.0.state.lock().unwrap();
            let view = state.views.iter().find(|view| view.key == key);
            view.map(|view| (view.info.version, view.files.clone()))
        };
        let (info, files) = fetch(&*source, id, known)?;
        let mut state = self.0.state.lock().unwrap();
        let at = state.views.iter().position(|view| view.key == key);
        let mut doors = at.map_or_else(Vec::new, |at| state.views.remove(at).doors);
        if doors.len() == DOORS_MAX {
            doors.remove(0);
        }
        let bar = secret();
        doors.push(Door {
            bar: bar.clone(),
            files: secret(),
        });
        state.views.push(View {
            key,
            source,
            doors,
            info,
            files,
            used: Instant::now(),
        });
        state.trim();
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
) -> Result<(ArtifactInfo, Files), String> {
    const ODD: &str = "the Host sent something else";
    let mut why = String::new();
    // The agent can change it while it is on its way.
    for _ in 0..3 {
        let info = source.call("artifact_open", json!({ "artifact": id }))?;
        let info: ArtifactInfo = serde_json::from_value(info).map_err(|_| ODD)?;
        if let Some((_, files)) = known.as_ref().filter(|known| known.0 == info.version) {
            if info.unseen {
                // Reading it would say so. The page opens also when this is lost.
                let args = json!({ "artifact": id, "version": info.version });
                let _ = source.call("artifact_seen", args);
            }
            return Ok((info, files.clone()));
        }
        match download(source, id, info.version) {
            Ok(bytes) => {
                let bundle = Bundle::unpack(&bytes).map_err(|_| ODD)?;
                return Ok((info, Arc::new(bundle.files.into_iter().collect())));
            }
            Err(error) => why = error,
        }
    }
    Err(why)
}

fn download(source: &dyn Source, id: Uuid, version: u32) -> Result<Vec<u8>, String> {
    const ODD: &str = "the Host sent something else";
    // Compressed, so hardly ever as large as its files; never much larger.
    const MOST: usize = ottiri_protocol::artifact::BYTES_MAX * 2;
    let mut bytes = Vec::new();
    loop {
        let part = json!({ "artifact": id, "version": version, "offset": bytes.len() });
        let part = source.call("artifact_read", part)?;
        let size = part["size"].as_u64().ok_or(ODD)? as usize;
        let more = part["bytesBase64"].as_str().ok_or(ODD)?;
        let more = base64::engine::general_purpose::STANDARD.decode(more);
        let more = more.map_err(|_| ODD)?;
        if size > MOST || (more.is_empty() && bytes.len() < size) {
            return Err(ODD.into());
        }
        bytes.extend_from_slice(&more);
        if bytes.len() >= size {
            return Ok(bytes);
        }
    }
}

fn origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

impl Shared {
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
            // Only the bar: a page has another origin, and no other site knows the secret.
            ("a", Some(deed @ ("reload" | "send")))
                if request.method == "POST" && request.origin == Some(origin(self.port)) =>
            {
                match deed {
                    "reload" => self.reload(secret),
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
        let seen = self.view(secret, |view| {
            let known = (view.info.version, view.files.clone());
            (view.source.clone(), view.key.1, known)
        });
        let Some((source, id, known)) = seen else {
            return Answer::gone();
        };
        match fetch(&*source, id, Some(known)) {
            Ok((info, files)) => {
                self.view(secret, |view| {
                    // Two reloads at once: the newer version stays.
                    if info.version >= view.info.version {
                        (view.info, view.files) = (info, files);
                    }
                });
                Answer::json(json!({}))
            }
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
