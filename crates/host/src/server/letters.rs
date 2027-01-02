//! Where this Host writes down what the user asked its sessions for, and every letter that its agents
//! send each other (ADR-0021). The rules are in [`ottiri_core::letters`]; this tells them what happens,
//! keeps their [`Book`] in `letters.json`, and acts on what they say.
//!
//! What happens in a Terminal is told while its status is locked, so in the order in which it happened:
//! a message counts as handed over before a hook can name it. A letter is in the file before it is sent
//! ([`Letters::reserve`]); everything else a moment later, by one thread ([`run`]).

use super::attribution::Print;
use super::registry::{now_ms, Daemon, Registry};
use super::terminal::Terminal;
use ottiri_core::agent_status::hook_agent;
use ottiri_core::chat;
use ottiri_core::launch::LaunchSpec;
use ottiri_core::letters::{Book, End, Limits, To, What};
use ottiri_protocol::agent_control::{
    starts_with_sender_line, AgentError, ErrorCode, TerminalRef, WaitOutcome, NOTE,
    SENDER_LINE_USER,
};
use ottiri_protocol::msg::{AgentStatus, ReplyState, TurnBroke, TurnFacts};
use ottiri_protocol::notice::{
    self, Notice, NoticeKind, NoticeSession, Told as Hears, WaitsFor, NOTICE_NAME_MAX_BYTES,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, UNIX_EPOCH};
use uuid::Uuid;

const FILE_MAX_BYTES: u64 = 32 << 20;
/// How many things a session can need the user for at once. The oldest one more than that goes.
pub(super) const NEEDED_MAX: usize = 5;
/// Letters of other Hosts whose reply id is remembered.
const REPLIES_MAX: usize = 1024;
/// Messages of the user that wait to be typed.
const USERS_MAX: usize = 1024;
/// While the Host ends or is updated, nothing is decided.
const FROZEN: u64 = 1_000;
/// How often the conversation of a session that says nothing is looked at, and how many files of its
/// agent are gone through for it.
const LISTENS: u64 = 60_000;
const LOOKS_MAX: usize = 100_000;

#[derive(Serialize, Deserialize)]
struct Stored {
    v: u32,
    book: Book,
    #[serde(default, deserialize_with = "known")]
    notices: HashMap<Uuid, Vec<Notice>>,
}

/// Without the notices that only a newer Ottiri can read.
fn known<'de, D: Deserializer<'de>>(d: D) -> Result<HashMap<Uuid, Vec<Notice>>, D::Error> {
    let all = HashMap::<Uuid, Value>::deserialize(d)?;
    let read = |(id, list)| Some((id, notice::lenient_list(list).ok()?));
    Ok(all.into_iter().filter_map(read).collect())
}

#[derive(Default)]
pub(super) struct St {
    pub book: Book,
    /// The file is older than this.
    dirty: bool,
    /// Something happened since [`run`] looked.
    woke: bool,
    pub stopped: bool,
    /// What the last run told the user, until [`restored`].
    notices: HashMap<Uuid, Vec<Notice>>,
    /// The user's messages that are not typed yet.
    users: HashMap<Uuid, Print>,
    /// The letters of other Hosts with the reply id they have here.
    replies: VecDeque<(Uuid, Uuid)>,
    /// Managed sessions whose end is for the user after all.
    given: Vec<Uuid>,
    /// When [`listens`] looked at the conversation of a session that says nothing.
    listened: HashMap<Uuid, u64>,
    /// The sessions that are being told that messages of theirs came back.
    pub telling: HashSet<Uuid>,
    /// What agents said that they need the user for, which is not listed yet.
    needed: Vec<(Uuid, Notice)>,
}

impl St {
    /// The letter that is message `reply` here.
    fn letter(&self, reply: Uuid) -> Uuid {
        let known = self.replies.iter().rev().find(|it| it.0 == reply);
        known.map_or(reply, |it| it.1)
    }

    /// The message that `letter` is here.
    fn reply(&self, letter: Uuid) -> Uuid {
        let known = self.replies.iter().rev().find(|it| it.1 == letter);
        known.map_or(letter, |it| it.0)
    }
}

/// Locked after every other lock of the Host.
#[derive(Default)]
pub(crate) struct Letters {
    path: Option<PathBuf>,
    st: Mutex<St>,
    pub(super) cv: Condvar,
    /// Held for each write of the file, before `st`.
    saving: Mutex<()>,
}

/// Who a message that is about to be typed comes from.
pub(crate) enum From {
    /// One of this Host's sessions.
    Session(Uuid),
    /// Ottiri, for that session, to its project manager.
    Note(Uuid),
    /// Ottiri, to the one that sent these letters, which came back.
    Back(Vec<Uuid>),
    /// Nobody whose work waits for it.
    Nobody,
    /// A session on another Host: its key here, and the id that it gave the message.
    Away(Option<Uuid>, Option<Uuid>),
}

/// How a status came to be that no report explains.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum How {
    /// The user stopped the turn.
    Stopped,
    /// The turn stopped, and not by the user.
    Broke,
    /// What was left running is over.
    Waited,
    Seen,
}

/// A file that cannot be read is kept under another name.
fn read_stored(path: &Path) -> Option<Stored> {
    let bad = |why: String| {
        let aside = path.with_extension(format!("json.bad-{}", now_ms()));
        let kept = match std::fs::rename(path, &aside) {
            Ok(()) => format!("kept as {}", aside.display()),
            Err(e) => format!("not kept: {e}"),
        };
        crate::log!("WARN", "{}: {why}; {kept}; starting over", path.display());
        None
    };
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return bad(e.to_string()),
    };
    let mut bytes = Vec::new();
    match file.take(FILE_MAX_BYTES + 1).read_to_end(&mut bytes) {
        Ok(n) if n as u64 <= FILE_MAX_BYTES => {}
        Ok(_) => return bad("too large".into()),
        Err(e) => return bad(e.to_string()),
    }
    match serde_json::from_slice::<Stored>(&bytes) {
        Ok(stored) if stored.v == 1 => Some(stored),
        Ok(stored) => bad(format!("version {}", stored.v)),
        Err(e) => bad(e.to_string()),
    }
}

/// Whether `text` looks like one that Ottiri wrote: another agent's message or a note, and not one of
/// the user.
fn ours(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(NOTE) || starts_with_sender_line(text) && !text.starts_with(SENDER_LINE_USER)
}

/// Whether an agent that is given `text` begins a turn for sure. A command may or may not: then its
/// hook says so.
pub(crate) fn is_message(text: &str) -> bool {
    !text.trim().is_empty() && !text.trim_start().starts_with(['/', '!'])
}

impl Letters {
    /// What is in the file at `path`.
    pub fn load(path: PathBuf, limits: Limits) -> Letters {
        let stored = read_stored(&path);
        let (mut book, notices) = stored.map(|it| (it.book, it.notices)).unwrap_or_default();
        book.limits = limits;
        let st = Mutex::new(St {
            book,
            notices,
            ..St::default()
        });
        Letters {
            path: Some(path),
            st,
            ..Letters::default()
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn with<T>(&self, what: impl FnOnce(&mut St, u64) -> T) -> T {
        let mut st = self.lock();
        let r = what(&mut st, now_ms());
        (st.dirty, st.woke) = (true, true);
        self.cv.notify_all();
        r
    }

    /// Something that the user is told of may be different now.
    pub fn look(&self) {
        self.lock().woke = true;
        self.cv.notify_all();
    }

    /// The end of `id` is for the user: its project manager does not hear of it.
    pub fn give(&self, id: Uuid) {
        self.with(|st, _| st.given.push(id));
    }

    /// The agent of `id` needs the user, in its own words.
    pub fn needs(&self, id: Uuid, text: String) {
        self.with(|st, now| {
            let at = st.book.needs(id, now);
            let notice = Notice {
                text: Some(text),
                ..Notice::new(NoticeKind::Needed, at)
            };
            st.needed.push((id, notice));
        });
    }

    /// The user pressed Enter in the Terminal of `id`, as far as that can answer what it needs.
    pub fn writes(&self, id: Uuid) {
        if self.lock().book.runs(&id) {
            self.with(|st, now| st.book.writes(id, now));
        }
    }

    /// The user dealt with the last thing of those that are listed for `id`. It can have said by now
    /// that it needs them for another one. With the registry locked, as [`decide`] has it.
    pub fn needs_no_more(&self, id: Uuid) {
        self.with(|st, now| {
            if !st.needed.iter().any(|it| it.0 == id) {
                st.book.needs_no_more(id, now);
            }
        });
    }

    /// The agent of `id` is done, in its own words. Who hears them.
    pub fn says_done(&self, id: Uuid, text: String, managed: bool) -> Hears {
        self.with(|st, now| st.book.says_done(id, text, managed, now))
    }

    /// What the agent of `id` said for its project manager.
    pub fn report(&self, id: &Uuid) -> Option<String> {
        self.lock().book.report(id)
    }

    /// Its project manager has read that.
    pub fn reported_to_manager(&self, id: &Uuid) {
        if self.report(id).is_some() {
            self.with(|st, _| st.book.takes_report(id));
        }
    }

    /// The notices changed: they are in the file, too.
    pub fn notices_changed(&self) {
        self.with(|_, _| ());
    }

    pub(super) fn save(&self, d: &Daemon) {
        let Some(path) = &self.path else { return };
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let notices = d.notices.all();
        let bytes = {
            let mut st = self.lock();
            if !std::mem::take(&mut st.dirty) || st.stopped {
                return;
            }
            serde_json::to_vec(&Stored {
                v: 1,
                book: st.book.clone(),
                notices,
            })
        };
        let bytes = bytes.map_err(std::io::Error::other);
        if let Err(e) = bytes.and_then(|b| super::ring::write_private(path, &b)) {
            crate::log!("WARN", "cannot save {}: {e}", path.display());
            self.lock().dirty = true;
        }
    }

    /// The last save. The file may be another Host's from now on.
    pub fn stop(&self, d: &Daemon) {
        self.save(d);
        self.lock().stopped = true;
        self.cv.notify_all();
    }

    // Messages.

    /// `reply` from `from` is about to be given to `to`. In the file when this returns, and then its id
    /// as a letter. `None`: this Host has that letter already.
    pub fn reserve(
        &self,
        d: &Daemon,
        reply: Uuid,
        from: From,
        to: Uuid,
        print: Print,
    ) -> Option<Uuid> {
        let letter = self.with(|st, now| {
            let (by, note) = match from {
                From::Session(by) => (by, false),
                From::Note(by) => (by, true),
                From::Back(letters) => {
                    st.book.tells_back(to, &letters, reply, Some(print), now);
                    return Some(reply);
                }
                From::Nobody => {
                    st.book.arrives(reply, None, to, Some(print), now);
                    return Some(reply);
                }
                From::Away(key, None) => {
                    st.book.arrives(reply, key, to, Some(print), now);
                    return Some(reply);
                }
                From::Away(key, Some(letter)) => {
                    if !st.book.arrives(letter, key, to, Some(print), now) {
                        return None;
                    }
                    st.replies.push_back((reply, letter));
                    if st.replies.len() > REPLIES_MAX {
                        st.replies.pop_front();
                    }
                    return Some(letter);
                }
            };
            let to = To::Here(to);
            st.book.sends(by, reply, to, Some(print), note, now);
            Some(reply)
        });
        self.save(d);
        letter
    }

    /// The user's message `reply` waits to be typed.
    pub fn user_sends(&self, reply: Uuid, print: Print) {
        let mut st = self.lock();
        if st.users.len() < USERS_MAX {
            st.users.insert(reply, print);
        }
    }

    /// The agent of `terminal` is given `reply` right now. Called before anything can come of it.
    pub fn handed(&self, terminal: Uuid, reply: Uuid) {
        self.with(|st, now| match st.users.remove(&reply) {
            Some(print) => st.book.user_says(terminal, reply, print, now),
            None => {
                let letter = st.letter(reply);
                st.book.handed(letter, now);
            }
        });
    }

    /// What became of `reply`.
    pub fn settled(&self, reply: Uuid, state: &ReplyState) {
        if !state.is_final() {
            return;
        }
        self.with(|st, now| {
            st.users.remove(&reply);
            let letter = st.letter(reply);
            match state {
                ReplyState::Returned { reason } => st.book.dropped(letter, *reason, now),
                // It may stand in the input box, or be read. Only the agent knows.
                _ => st.book.handed(letter, now),
            }
        });
    }

    /// `reply` is not typed, and whoever sent it knows that.
    pub fn returned(&self, reply: Uuid) {
        self.with(|st, _| {
            st.users.remove(&reply);
            let letter = st.letter(reply);
            st.book.returned(letter);
        });
    }

    /// The messages that wait to be typed, with the session of each.
    pub fn held(&self) -> Vec<(Uuid, Uuid)> {
        let st = self.lock();
        let all = st.book.held_back().into_iter();
        all.map(|(session, letter)| (session, st.reply(letter)))
            .collect()
    }

    /// `by` (a session of this Host, or the key of one of another) closes `session` itself: it needs no word of what waits there.
    pub fn closed_by(&self, session: Uuid, by: Uuid) {
        self.with(|st, _| st.book.closed_by(session, by));
    }

    /// The sender of the message that another Host calls `reply` was told that it came back.
    pub fn returned_there(&self, reply: Uuid) {
        self.with(|st, _| st.book.returned_there(reply));
    }

    /// The sender of `reply` was told this of it.
    pub fn waited(&self, reply: Option<Uuid>, outcome: WaitOutcome) {
        match (reply, outcome) {
            (Some(reply), WaitOutcome::Finished) => self.answer_read(reply),
            (Some(reply), WaitOutcome::Returned) => self.returned(reply),
            _ => {}
        }
    }

    /// The sender of `reply` has the answer.
    fn answer_read(&self, reply: Uuid) {
        self.with(|st, _| {
            let letter = st.letter(reply);
            st.book.answer_read(letter);
        });
    }

    // Sessions.

    /// A hook of `id` reported. With the status locked, after it took that.
    pub fn reported(&self, id: Uuid, it: Reported) {
        let Said { turn, .. } = it.said;
        match it.status {
            AgentStatus::Working => {
                {
                    // Every tool says that it works: that alone is not worth a file.
                    let mut st = self.lock();
                    let now = now_ms();
                    st.book.alive(id, now);
                    if it.aside {
                        return st.book.asks_user(id, false, now);
                    }
                    if turn.message.is_none() && st.book.runs(&id) {
                        return;
                    }
                }
                let message = it.said.message.clone();
                self.with(|st, now| {
                    st.book.asks_user(id, false, now);
                    if let Some(print) = message.as_ref().filter(|it| it.1).map(|it| &it.0) {
                        st.book.names(id, print, Uuid::new_v4, now);
                    }
                    let print = message.map(|it| it.0);
                    st.book.begins(id, print, turn.by_itself, Uuid::new_v4, now);
                });
            }
            AgentStatus::NeedsYou => self.with(|st, now| st.book.asks_user(id, true, now)),
            // Pi says so when it starts, and after a dialog while it did nothing.
            AgentStatus::Finished if it.now.is_none() || it.only_asked => {
                self.with(|st, now| st.book.asks_user(id, false, now));
            }
            AgentStatus::Finished => {
                let end = End {
                    id: turn.id.clone(),
                    read: it.said.read.clone(),
                    whole: it.whole,
                    waiting: it.said.waiting.clone(),
                    ours: it.said.ours.clone(),
                    broke: turn.broke,
                    works: it.now == Some(AgentStatus::Working),
                    owes: it.owes,
                };
                self.with(|st, now| {
                    st.book.asks_user(id, false, now);
                    st.book.ends(id, end, Uuid::new_v4, now);
                });
            }
            // Its program ends too.
            AgentStatus::Ended => {}
        }
    }

    /// The status of `id` changed to `status` without a report. With the status locked.
    pub fn changed(&self, id: Uuid, status: Option<AgentStatus>, how: How, managed: bool) {
        self.with(|st, now| match status {
            Some(AgentStatus::NeedsYou) => st.book.asks_user(id, true, now),
            Some(AgentStatus::Working) => {
                st.book.asks_user(id, false, now);
                st.book.begins(id, None, false, Uuid::new_v4, now);
            }
            Some(AgentStatus::Finished) => {
                st.book.asks_user(id, false, now);
                if how == How::Waited {
                    return st.book.works_no_more(id, managed, now);
                }
                let end = End {
                    broke: match how {
                        How::Stopped => Some(TurnBroke::Aborted),
                        How::Broke => Some(TurnBroke::Failed),
                        How::Waited | How::Seen => None,
                    },
                    owes: managed,
                    ..End::default()
                };
                st.book.ends(id, end, Uuid::new_v4, now);
            }
            None => st.book.asks_user(id, false, now),
            Some(AgentStatus::Ended) => {}
        });
    }

    /// The program of `id` ended. `tells`: its project manager is going to be told.
    pub fn exits(&self, id: Uuid, tells: bool) {
        self.with(|st, now| st.book.exits(id, tells, now));
    }

    /// Another program takes the place of the one of `id`.
    pub fn relaunches(&self, id: Uuid, tells: bool) {
        self.with(|st, now| st.book.relaunches(id, tells, now));
    }

    /// `t` is closed. `tells`: its project manager is going to be told.
    pub fn closes(&self, d: &Daemon, t: &Terminal, tells: bool) {
        let name = called(d, t);
        self.with(|st, now| st.book.closes(t.id, name, tells, now));
    }

    /// The project manager of `id` knows of its last end, or is not going to.
    pub fn manager_told(&self, id: Uuid) {
        self.with(|st, now| st.book.manager_told(id, now));
    }
}

/// What a hook said about a turn, its texts as the rules compare them. Made before the status is locked.
pub(crate) struct Said<'a> {
    turn: &'a TurnFacts,
    /// The message, and whether Ottiri wrote it.
    message: Option<(Print, bool)>,
    read: Option<Vec<Print>>,
    pub waiting: Vec<Print>,
    ours: Vec<Print>,
}

impl<'a> Said<'a> {
    pub fn of(d: &Daemon, id: Uuid, turn: &'a TurnFacts) -> Said<'a> {
        let prints = |all: &[String]| d.attribution.prints(all);
        // The user can have pasted a message of an agent and written something below it.
        let typed = |print: &Print| {
            d.letters.lock().book.knows(id, print) || d.attribution.knows(&id, print)
        };
        let is_ours = |text: &str, print: &Print| {
            ours(text) && (text.trim_start().starts_with(NOTE) || typed(print))
        };
        let written = |all: &[String]| -> Vec<Print> {
            let all: Vec<String> = all.iter().filter(|it| ours(it)).cloned().collect();
            let prints = d.attribution.prints(&all).into_iter();
            let known = prints
                .zip(&all)
                .filter(|(print, text)| is_ours(text, print));
            known.map(|it| it.0).collect()
        };
        let mut by_ottiri = written(turn.read.as_deref().unwrap_or_default());
        by_ottiri.extend(written(&turn.waiting));
        let message = turn.message.as_ref();
        let print = |text: &String| prints(std::slice::from_ref(text)).pop();
        Said {
            turn,
            message: message.and_then(|text| {
                let print = print(text)?;
                let ours = is_ours(text, &print);
                Some((print, ours))
            }),
            read: turn.read.as_deref().map(prints),
            waiting: prints(&turn.waiting),
            ours: by_ottiri,
        }
    }
}

/// For [`Letters::reported`].
pub(crate) struct Reported<'a> {
    pub said: &'a Said<'a>,
    /// The status that was reported, and the one that the Terminal has now.
    pub status: AgentStatus,
    pub now: Option<AgentStatus>,
    /// A subagent did it.
    pub aside: bool,
    /// It says only that a dialog is gone.
    pub only_asked: bool,
    /// Codex names all that the session has read.
    pub whole: bool,
    /// Its project manager is going to be told.
    pub owes: bool,
}

/// That letter came before, and what it was answered is not known any more.
pub(crate) fn had() -> AgentError {
    let why = "This message came before. What became of it is not known: check with read.";
    AgentError::new(ErrorCode::ReplyLost, why)
}

/// The Terminals of the last run are there again, as far as they will be (registry locked).
pub(crate) fn restored(d: &Daemon, reg: &Registry) {
    let notices = std::mem::take(&mut d.letters.lock().notices);
    for (id, notices) in notices {
        if let Some(t) = reg.terminals.get(&id) {
            d.push.restored(id, t.run, &notices);
            d.notices.restore(id, notices);
        }
    }
    let again = reg.terminals.values().filter(|t| t.restarted());
    let again: HashSet<Uuid> = again.map(|t| t.id).collect();
    d.letters.with(|st, now| {
        for id in st.book.sessions() {
            if !reg.terminals.contains_key(&id) {
                st.book.manager_told(id, now);
                st.book.closes(id, None, false, now);
            }
        }
        st.book.restarts(|id| again.contains(id), now);
    });
}

/// Saves what happened and tells the user what comes of it, until the Host ends.
pub(crate) fn run(weak: Weak<Daemon>, letters: Arc<Letters>) {
    let mut due = None;
    loop {
        {
            let mut st = letters.lock();
            while !st.woke && !st.stopped {
                let left = due.map(|due: u64| due.saturating_sub(now_ms()));
                if left == Some(0) {
                    break;
                }
                let left = Duration::from_millis(left.unwrap_or(60_000));
                let woken = letters.cv.wait_timeout(st, left);
                st = woken.unwrap_or_else(|e| e.into_inner()).0;
            }
            if st.stopped {
                return;
            }
            st.woke = false;
        }
        let Some(d) = weak.upgrade() else { return };
        let again = super::came_back::look(&d);
        due = decide(&d).into_iter().chain(again).min();
        d.letters.save(&d);
    }
}

/// Not every agent reports while it works. A longer conversation is a sign of life too, and is looked
/// for before a session counts as silent. Without the registry locked.
pub(super) fn listens(d: &Daemon) {
    let now = now_ms();
    let silent = {
        let mut st = d.letters.lock();
        let silent = st.book.silent(now);
        st.listened.retain(|id, _| silent.contains(id));
        let again = st.book.limits.silent.min(LISTENS);
        let mut look = silent;
        look.retain(|id| st.listened.get(id).is_none_or(|at| at + again <= now));
        st.listened.extend(look.iter().map(|id| (*id, now)));
        look
    };
    if silent.is_empty() {
        return;
    }
    let specs: Vec<(Uuid, LaunchSpec)> = {
        let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
        let all = silent.iter().filter_map(|id| reg.terminals.get(id));
        all.map(|t| (t.id, t.spec())).collect()
    };
    for (id, spec) in specs {
        let file = chat::session_file_within(&d.ctx, &spec, LOOKS_MAX);
        let file = file.and_then(|it| chat::open(&it)?.metadata().ok()?.modified().ok());
        let grew = file.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
        if let Some(at) = grew.map(|at| (at.as_millis() as u64).min(now)) {
            d.letters.lock().book.alive(id, at);
        }
    }
}

/// What the user is told now, and when to look again.
fn decide(d: &Daemon) -> Option<u64> {
    listens(d);
    // Not in the match: that would keep the letters locked while the Hosts are asked.
    let out = d.letters.lock().book.reaches_out();
    let hosts = match out {
        true => host_names(d),
        false => HashMap::new(),
    };
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    if reg.frozen {
        return Some(now_ms() + FROZEN);
    }
    let now = now_ms();
    // The Terminals are asked first: a turn is written down while the status of one is locked.
    let sessions = Sessions {
        all: reg
            .terminals
            .values()
            .map(|t| (t.id, asked(d, t)))
            .collect(),
        hosts,
    };
    let mut st = d.letters.lock();
    let mut news: HashMap<Uuid, Vec<Notice>> = HashMap::new();
    for told in st.book.tick(now) {
        let notice = notice(&sessions, told.at, told.what);
        news.entry(told.session).or_default().push(notice);
    }
    for id in std::mem::take(&mut st.given) {
        // Its project manager did not hear of its end. When that was part of a request in this session
        // itself, that one has an end of its own, which the user can know already.
        if !st.book.is_settled(&id) {
            let notice = Notice {
                text: st.book.takes_report(&id),
                ..Notice::new(NoticeKind::Finished, now)
            };
            news.entry(id).or_default().push(notice);
        }
    }
    for (id, mut notice) in std::mem::take(&mut st.needed) {
        if !st.book.spoke_since(&id, notice.at) {
            notice.belongs_to = belongs_to(&sessions, &st.book, &id);
            news.entry(id).or_default().push(notice);
        }
    }
    st.dirty |= !news.is_empty();
    let due = st.book.next(now);
    if d.cfg.test_notices {
        return due;
    }
    let mut all = Vec::new();
    for id in sessions.all.keys() {
        let mut told = d.notices.of(id);
        standing(&sessions, &st.book, id, &mut told.notices);
        for notice in news.remove(id).unwrap_or_default() {
            if ends(notice.kind) {
                told.notices.retain(|it| !is_about_a_request(it.kind));
            }
            put(&mut told.notices, notice);
        }
        let waits = st.book.waits_for(id);
        told.waits_for = waits.first().map(|who| WaitsFor {
            who: known_as(&sessions, who),
            more: waits.len() as u32 - 1,
            text: st.book.words(id).map(|it| it.text.clone()),
        });
        all.push((*id, told));
    }
    drop(st);
    let mut changed = false;
    for (id, told) in all {
        changed |= super::notices::set(d, &reg, id, told);
    }
    if changed {
        d.broadcast_terminals(&reg);
    }
    due
}

/// What a Terminal says of itself.
pub(super) struct Session {
    /// [`called`].
    pub name: Option<String>,
    /// Since when it shows a question that is for the user.
    question: Option<u64>,
    /// The right that it asked for last, and when.
    access: Option<(Uuid, u64)>,
}

pub(super) struct Sessions {
    pub all: HashMap<Uuid, Session>,
    /// The names of the other Hosts.
    pub hosts: HashMap<String, String>,
}

/// Not while the registry is locked.
fn host_names(d: &Daemon) -> HashMap<String, String> {
    let all = d.peers.hosts().into_iter();
    all.map(|it| (it.key.to_b64(), super::peer_ops::clean_name(&it.name)))
        .collect()
}

/// What the texts call `t`: as the user does, else by its role or its agent. Never by its automatic
/// title, which can be words of the conversation.
pub(super) fn called(d: &Daemon, t: &Terminal) -> Option<String> {
    let (spec, meta) = t.record();
    let named = ottiri_protocol::terminal_meta::custom_title(&meta).map(str::to_string);
    let role = || d.projects.role_known(t).map(|it| it.name);
    let agent = || Some(super::session_link::agent_name(hook_agent(&spec)?).to_string());
    named.or_else(role).or_else(agent)
}

pub(super) fn asked(d: &Daemon, t: &Terminal) -> Session {
    let (status, at) = t.status_now();
    let asks = status == Some(AgentStatus::NeedsYou) && t.for_user();
    Session {
        name: called(d, t),
        question: asks.then_some(at.unwrap_or(0)),
        access: t.rights().requests.last().map(|it| (it.id, it.at_ms)),
    }
}

fn is_about_a_request(kind: NoticeKind) -> bool {
    !kind.needs_user()
}

/// After these nothing that was said of the request before is of use.
fn ends(kind: NoticeKind) -> bool {
    matches!(kind, NoticeKind::Finished | NoticeKind::Stopped)
}

/// Each thing that an agent needs the user for stands for itself. Of everything else the newest does.
fn put(all: &mut Vec<Notice>, notice: Notice) {
    let same = |it: &Notice| it.kind == notice.kind;
    let keeps = match notice.kind {
        NoticeKind::Needed => NEEDED_MAX - 1,
        _ => 0,
    };
    let mut over = all
        .iter()
        .filter(|it| same(it))
        .count()
        .saturating_sub(keeps);
    all.retain(|it| {
        !same(it) || over == 0 || {
            over -= 1;
            false
        }
    });
    all.push(notice);
}

/// Brings what stands as long as its cause does in line with the session `id`, and takes away what the
/// user has answered by asking again.
fn standing(sessions: &Sessions, book: &Book, id: &Uuid, all: &mut Vec<Notice>) {
    all.retain(|it| !is_about_a_request(it.kind) || !book.asked_since(id, it.at));
    all.retain(|it| it.kind != NoticeKind::Needed || !book.spoke_since(id, it.at));
    all.retain(|it| ends(it.kind) || it.kind.needs_user() || book.is_asked(id));

    let Session {
        question, access, ..
    } = &sessions.all[id];
    all.retain(|it| it.kind != NoticeKind::Question || Some(it.at) == *question);
    if let Some(at) = question.filter(|_| !all.iter().any(|it| it.kind == NoticeKind::Question)) {
        all.push(Notice {
            belongs_to: belongs_to(sessions, book, id),
            ..Notice::new(NoticeKind::Question, at)
        });
    }

    // Each request for a right is news of its own.
    let id = access.map(|it| it.0);
    all.retain(|it| it.kind != NoticeKind::Access || Some(it.id) == id);
    if let Some((id, at)) = access.filter(|it| !all.iter().any(|one| one.id == it.0)) {
        all.push(Notice {
            id,
            ..Notice::new(NoticeKind::Access, at)
        });
    }
}

/// The other session that the user asked for what `id` is busy with.
fn belongs_to(sessions: &Sessions, book: &Book, id: &Uuid) -> Option<NoticeSession> {
    let who = NoticeSession {
        terminal: Some(TerminalRef::local(book.for_whom(id)?)),
        name: None,
    };
    Some(named(sessions, &who))
}

fn notice(sessions: &Sessions, at: u64, what: What) -> Notice {
    let others = |who: &[NoticeSession]| {
        let more = who.len().saturating_sub(1) as u32;
        (who.first().map(|who| named(sessions, who)), more)
    };
    match what {
        What::Finished {
            worked,
            took,
            lost,
            words,
            ..
        } => {
            let all: Vec<NoticeSession> = lost.iter().map(|it| it.0.clone()).collect();
            let (who, more) = others(&all);
            Notice {
                worked,
                took_ms: Some(took),
                why: lost.first().map(|it| it.1),
                who,
                more,
                text_at: words.as_ref().filter(|it| it.older).map(|it| it.at),
                text: words.map(|it| it.text),
                ..Notice::new(NoticeKind::Finished, at)
            }
        }
        What::Stopped(why) => Notice {
            why: Some(why),
            ..Notice::new(NoticeKind::Stopped, at)
        },
        What::NoNews(who, why, words) => {
            let (who, more) = others(&who);
            Notice {
                why: Some(why),
                who,
                more,
                text: words.map(|it| it.text),
                ..Notice::new(NoticeKind::NoNews, at)
            }
        }
        What::StillGoing(who) => {
            let (who, more) = others(&who);
            Notice {
                who,
                more,
                ..Notice::new(NoticeKind::StillGoing, at)
            }
        }
    }
}

/// `who` as it is called, or as its computer is when that is all that is known of it in the end.
fn named(sessions: &Sessions, who: &NoticeSession) -> NoticeSession {
    let mut who = known_as(sessions, who);
    let away = who.terminal.as_ref().and_then(|it| it.host.as_ref());
    let host = || sessions.hosts.get(away?).cloned();
    who.name = who.name.or_else(host);
    who
}

/// `who` as it is called.
pub(super) fn known_as(sessions: &Sessions, who: &NoticeSession) -> NoticeSession {
    let here = who.terminal.as_ref().filter(|it| it.host.is_none());
    let name = here.and_then(|it| sessions.all.get(&it.terminal)?.name.clone());
    let mut name = name.or_else(|| who.name.clone());
    if let Some(name) = &mut name {
        let end = (0..=NOTICE_NAME_MAX_BYTES.min(name.len())).rev();
        let end = end.into_iter().find(|n| name.is_char_boundary(*n));
        name.truncate(end.unwrap_or(0));
    }
    NoticeSession {
        terminal: who.terminal.clone(),
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an agent needs is not hidden by the next thing, up to a limit. Of the rest the newest stands.
    #[test]
    fn each_thing_that_is_needed_stands_for_itself() {
        let mut all = Vec::new();
        for at in 0..9 {
            put(&mut all, Notice::new(NoticeKind::Needed, at));
            put(&mut all, Notice::new(NoticeKind::NoNews, at));
        }
        let of = |kind| all.iter().filter(move |it| it.kind == kind).map(|it| it.at);
        assert_eq!(of(NoticeKind::Needed).collect::<Vec<_>>(), [4, 5, 6, 7, 8]);
        assert_eq!(of(NoticeKind::NoNews).collect::<Vec<_>>(), [8]);
    }
}
