//! A new build for this Host, asked for by a window of its owner on another computer, behind
//! the capability `host.update`:
//!
//! - `host_update_info`: what this Host needs, and how far it is.
//! - `host_update_fetch {build}`: get that build from ottiri.com, in the background.
//! - `host_update_begin {build, programs}`, `host_update_put {name, offset, data}` and
//!   `host_update_end`: take it from the window, for a Host that cannot reach the server.
//! - `host_update_apply {build}`: end the sessions and go on as that build.
//!
//! The new build is put beside the running one, which stays as the way back. Only a build
//! with a later commit is taken. One from ottiri.com is signed. One from a window needs no
//! signature: a Desktop of the Ring, or this account over SSH, can run any program here
//! already. A phone cannot ask for any of this.
use super::registry::Daemon;
use super::ExitReason;
use base64::Engine;
use ottiri_pair::{
    change,
    feed::{Feed, Program},
    place::{room, Place},
    PLATFORM, WINDOW,
};
use ottiri_protocol::build::BuildId;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static ROOT: OnceLock<PathBuf> = OnceLock::new();
/// The folder to go on with, and whether this Host was connected to its Ring.
static NEXT: Mutex<Option<(PathBuf, bool)>> = Mutex::new(None);
/// Somebody stopped this Host: then it does not go on as another build.
static STOPPED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::Idle);
/// Ends a download when its Host ends.
static STOP: AtomicBool = AtomicBool::new(false);
/// A window that sends nothing for this long is gone.
const SILENT: Duration = Duration::from_secs(60);

/// Who asks for a new build.
#[derive(Clone, Copy)]
pub(crate) struct Requester {
    pub conn: super::ConnId,
    /// `None`: this machine's user, over the local socket or SSH.
    pub peer: Option<ottiri_protocol::ring::SignKey>,
    /// How it came here, for what only a person may do.
    pub ingress: super::conn::Ingress,
    pub pid: Option<u32>,
}

/// Its connection is still there, and from the Ring only a Desktop may ask.
pub(super) fn authorized(d: &Daemon, who: Requester) -> Result<(), String> {
    let reg = d.reg.lock().unwrap();
    if !reg.conns.contains_key(&who.conn) {
        return Err("the requesting connection is gone".into());
    }
    let Some(key) = who.peer else {
        return Ok(());
    };
    let desktop = d.ring.trusted_chain().is_some_and(|chain| {
        chain
            .head()
            .member(&key)
            .is_some_and(|member| member.role == ottiri_protocol::ring::Role::Desktop)
    });
    if desktop {
        Ok(())
    } else {
        Err("only a Desktop in this Ring may update this machine".into())
    }
}

enum State {
    Idle,
    /// From ottiri.com, on a thread of its own.
    Fetching {
        build: BuildId,
        done: u64,
        total: u64,
    },
    /// From a window.
    Receiving {
        conn: super::ConnId,
        place: Box<Place>,
        build: BuildId,
        last: Instant,
    },
    Ready {
        build: BuildId,
        folder: PathBuf,
    },
    Failed(String),
}

/// This process serves the Ottiri profile at `root`.
pub fn enable(root: &Path) {
    let _ = ROOT.set(root.to_owned());
}

pub(super) fn enabled() -> bool {
    ROOT.get().is_some()
}

pub(super) fn stopped() {
    STOPPED.store(true, Ordering::SeqCst);
}

/// This Host serves now. When it is on trial, the watcher waits for it to reach its Ring.
pub(super) fn serving(probe: super::DaemonProbe) {
    let Some(root) = ROOT.get().filter(|root| change::must_connect(root)) else {
        return;
    };
    let wait = move || {
        while !probe.ring_connected() {
            if probe.exiting() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        change::connected(root);
    };
    let started = std::thread::Builder::new()
        .name("host-trial".into())
        .spawn(wait);
    if let Err(error) = started {
        crate::log!("WARN", "cannot wait for the Ring: {error}");
    }
}

/// After serving ended: the folder of the build to go on with, when that is why it ended,
/// and whether the Ring was connected.
pub fn next() -> Option<(PathBuf, bool)> {
    if STOPPED.load(Ordering::SeqCst) {
        return None;
    }
    NEXT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn own_folder() -> Result<PathBuf, String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    if !program.is_file() {
        return Err("the program of this Host is gone; start it again there first".into());
    }
    let folder = ottiri_platform::files::canonical(&program).map_err(|e| e.to_string())?;
    Ok(folder.parent().ok_or("this Host has no folder")?.to_owned())
}

/// `build` comes after the running one.
fn newer(build: &BuildId) -> Result<(), String> {
    match crate::build_id::BUILD.as_ref() {
        Some(own) if change::is_newer(build, own) => Ok(()),
        _ => Err("this Host is not older than that build".into()),
    }
}

fn info() -> Value {
    let window = own_folder().is_ok_and(|own| own.join(WINDOW).is_file());
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = match &*state {
        State::Idle => json!({ "is": "idle" }),
        State::Fetching { build, done, total } => {
            json!({ "is": "fetching", "build": build, "done": done, "total": total })
        }
        State::Receiving { build, .. } => json!({ "is": "receiving", "build": build }),
        State::Ready { build, .. } => json!({ "is": "ready", "build": build }),
        State::Failed(why) => json!({ "is": "failed", "why": why }),
    };
    json!({
        "platform": PLATFORM,
        "window": window,
        "state": state,
        "lastFailure": ROOT.get().and_then(|root| change::last_failure(root)),
    })
}

#[derive(Deserialize)]
struct Wanted {
    build: BuildId,
}

#[derive(Deserialize)]
struct Announced {
    build: BuildId,
    programs: Vec<Program>,
}

#[derive(Deserialize)]
struct Piece {
    name: String,
    offset: u64,
    data: String,
}

const BUSY: &str = "another window updates this Host now";

fn fetch(wanted: BuildId) -> Result<Value, String> {
    newer(&wanted)?;
    let own = own_folder()?;
    let feed = Feed::new()?.ok_or("this Host has no address for updates")?;
    {
        let mut state = STATE.lock().unwrap();
        match &*state {
            State::Fetching { build, .. } | State::Ready { build, .. } if build.same(&wanted) => {
                return Ok(Value::Null)
            }
            State::Fetching { .. } => return Err(BUSY.into()),
            State::Receiving { last, .. } if last.elapsed() < SILENT => return Err(BUSY.into()),
            _ => {}
        }
        *state = State::Fetching {
            build: wanted.clone(),
            done: 0,
            total: 0,
        };
    }
    let work = move || {
        let got = (|| {
            let release = feed.latest()?;
            if !release.build().same(&wanted) {
                return Err(format!("{} offers another build", feed.name()));
            }
            let mut place = Place::begin(&own, &release.build(), &release.programs)?;
            let whole = place.wanted().iter().map(|program| program.size).sum();
            feed.fetch(&release, &mut place, |so_far| {
                if let State::Fetching { done, total, .. } = &mut *STATE.lock().unwrap() {
                    (*done, *total) = (so_far, whole);
                }
                !STOP.load(Ordering::SeqCst)
            })?;
            place.finish()
        })();
        *STATE.lock().unwrap() = match got {
            Ok(folder) => State::Ready {
                build: wanted,
                folder,
            },
            Err(why) => {
                crate::log!("WARN", "update: {why}");
                State::Failed(why)
            }
        };
    };
    let started = std::thread::Builder::new()
        .name("host-update".into())
        .spawn(work);
    if let Err(error) = started {
        *STATE.lock().unwrap() = State::Idle;
        return Err(error.to_string());
    }
    Ok(Value::Null)
}

fn begin(who: Requester, announced: Announced) -> Result<Value, String> {
    newer(&announced.build)?;
    let own = own_folder()?;
    let mut state = STATE.lock().unwrap();
    match &*state {
        State::Fetching { .. } => return Err(BUSY.into()),
        State::Receiving { conn, last, .. } if *conn != who.conn && last.elapsed() < SILENT => {
            return Err(BUSY.into())
        }
        _ => {}
    }
    // What another window left behind goes first.
    *state = State::Idle;
    let place = Place::begin(&own, &announced.build, &announced.programs)?;
    let wanted: Vec<_> = place.wanted().into_iter().map(|it| it.name).collect();
    *state = State::Receiving {
        conn: who.conn,
        place: Box::new(place),
        build: announced.build,
        last: Instant::now(),
    };
    Ok(json!({ "wanted": wanted }))
}

const NOT_YOURS: &str = "this update was not started, or another window took over";

fn put(who: Requester, piece: Piece) -> Result<Value, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(piece.data)
        .map_err(|_| "a piece of the new build is not readable")?;
    let mut state = STATE.lock().unwrap();
    let State::Receiving {
        conn, place, last, ..
    } = &mut *state
    else {
        return Err(NOT_YOURS.into());
    };
    if *conn != who.conn {
        return Err(NOT_YOURS.into());
    }
    *last = Instant::now();
    let put = place.put(&piece.name, piece.offset, &bytes);
    if let Err(why) = put {
        *state = State::Idle;
        return Err(why);
    }
    Ok(Value::Null)
}

fn end(who: Requester) -> Result<Value, String> {
    let mut state = STATE.lock().unwrap();
    match std::mem::replace(&mut *state, State::Idle) {
        State::Receiving {
            conn, place, build, ..
        } if conn == who.conn => {
            let folder = place.finish()?;
            *state = State::Ready { build, folder };
            Ok(Value::Null)
        }
        other => {
            *state = other;
            Err(NOT_YOURS.into())
        }
    }
}

fn apply(d: &Arc<Daemon>, wanted: BuildId) -> Result<Value, String> {
    newer(&wanted)?;
    own_folder()?;
    let root = ROOT.get().ok_or("this is not an Ottiri Host")?;
    let folder = match &*STATE.lock().unwrap() {
        State::Ready { build, folder } if build.same(&wanted) => folder.clone(),
        _ => return Err("that build is not here yet".into()),
    };
    // Whoever could write there could have changed it since.
    let pair = change::pair(&folder);
    if !pair.is_some_and(|pair| pair.build.same(&wanted)) {
        *STATE.lock().unwrap() = State::Idle;
        return Err("the new build was changed meanwhile".into());
    }
    // A Host that cannot write cannot start either, the old one neither.
    room(root, 0)?;
    let ring = super::ring_connected(d);
    let _settled = super::session_link::settle_all(d);
    let mut reg = d.reg.lock().unwrap();
    if reg.frozen || d.exiting.load(Ordering::SeqCst) {
        return Err("this Host is ending already".into());
    }
    // The last word on disk before the sessions end. When it cannot be written, they stay.
    d.try_persist(&reg)?;
    let (sender, answered) = std::sync::mpsc::channel::<()>();
    let worker = d.clone();
    std::thread::Builder::new()
        .name("host-update".into())
        .spawn(move || {
            let _ = answered.recv();
            // The answer is on its way; the exit waits until it left.
            worker.exit(ExitReason::Upgrade);
        })
        .map_err(|error| error.to_string())?;
    change::note_failure(root, None);
    *NEXT.lock().unwrap() = Some((folder, ring));
    d.freeze(&mut reg);
    drop(reg);
    AFTER.lock().unwrap().replace(sender);
    Ok(Value::Null)
}

/// Held until the answer to `host_update_apply` is queued.
static AFTER: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);

pub(super) fn is(method: &str) -> bool {
    enabled() && method.starts_with("host_update_")
}

/// One call. It can take a moment, so not on the reader of the connection.
pub(super) fn call(
    d: &Arc<Daemon>,
    who: Requester,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    fn read<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
        serde_json::from_value(params).map_err(|error| error.to_string())
    }
    if method == "host_update_info" {
        return Ok(info());
    }
    // A removed device must not finish what it began.
    authorized(d, who)?;
    match method {
        "host_update_fetch" => fetch(read::<Wanted>(params)?.build),
        "host_update_begin" => begin(who, read(params)?),
        "host_update_put" => put(who, read(params)?),
        "host_update_end" => end(who),
        "host_update_apply" => apply(d, read::<Wanted>(params)?.build),
        _ => Err(format!("unknown method {method}")),
    }
}

/// The answer to a call was queued.
pub(super) fn answered() {
    AFTER.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// The Host ends: so does a download.
pub(super) fn stop() {
    STOP.store(true, Ordering::SeqCst);
    // Also removes what a window had sent so far.
    if let Ok(mut state) = STATE.try_lock() {
        if matches!(*state, State::Receiving { .. }) {
            *state = State::Idle;
        }
    }
}
