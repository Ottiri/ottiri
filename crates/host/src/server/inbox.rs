//! Messages to Pi, from the user and from other agents. Ottiri types a reply into Claude Code and Codex
//! (`super::replies`). Pi has an interface for it: the extension that Ottiri loads into it
//! (`pi_status.js`) keeps `ottirid inbox` running, which waits here for messages, hands each to
//! Pi and confirms it. Pi's own queue decides when its model reads it.
//!
//! Never late: a message waits only while the extension that was there when the user sent it
//! still looks. A new one (a relaunch, another session inside Pi) does not get it.
//!
//! Never twice: a message is handed out once. When the next look does not confirm it, nobody
//! knows whether Pi has it, and it ends `unconfirmed`.
//!
//! One at a time: the next message is handed out, and its right checked, when Pi has confirmed
//! the one before. A stop goes first.
//!
//! An agent's message carries what its sender needs ([`WriteCheck`]), checked as it is handed
//! out: for Pi that is what the Enter is for the others.

use super::registry::Daemon;
use super::replies::{LEDGER_AGE, LEDGER_MAX};
use super::rights_fence::WriteCheck;
use ottiri_protocol::agent_control::{InboxAct, InboxMessage};
use ottiri_protocol::msg::{
    AgentCommand, ReplyState, ReplyStatusEntry, ReturnReason, SUBMIT_QUEUE_FULL, SUBMIT_QUEUE_MAX,
};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Pi listens when it looked this recently: it looks again every second while it waits.
const LISTENING: Duration = Duration::from_secs(15);
pub(crate) const NOT_LISTENING: &str =
    "this Pi session does not listen. Try again in a moment. If that does not help, relaunch it, with Pi 1.4 or newer";

/// A stop that waited longer could end a later turn.
const STOP_MAX: Duration = Duration::from_secs(5);
/// A message that was handed out and not confirmed for so long never will be: the extension
/// gives up sooner.
const CONFIRMING: Duration = Duration::from_secs(30);
/// An extension from before this Host's update.
const OLD: &str = "this Pi session was started by an older Ottiri: relaunch it for that";
/// Pi's own commands that open something on its screen or end it.
const ON_SCREEN: &[&str] = &[
    "settings",
    "model",
    "tree",
    "thinking",
    "scoped-models",
    "export",
    "import",
    "share",
    "bug",
    "copy",
    "name",
    "session",
    "changelog",
    "hotkeys",
    "fork",
    "clone",
    "trust",
    "login",
    "logout",
    "resume",
    "reload",
    "quit",
];

/// What goes to Pi.
#[derive(Default)]
pub(crate) struct Letter {
    pub text: String,
    pub files: Vec<String>,
    /// Keeps the files.
    pub hold: Option<Box<dyn Send>>,
    pub command: bool,
    pub act: Option<InboxAct>,
    pub guard: Option<WriteCheck>,
    /// Only for the turn whose working status has this stamp.
    pub turn: Option<u64>,
}

impl Letter {
    pub fn text(text: String) -> Self {
        Self {
            text,
            ..Default::default()
        }
    }

    pub fn act(act: InboxAct, text: &str) -> Self {
        Self {
            act: Some(act),
            ..Self::text(text.trim().into())
        }
    }
}

struct Message {
    reply: Uuid,
    /// The run of the Terminal it is for.
    run: u64,
    letter: Letter,
    state: ReplyState,
    at: Instant,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Message>,
    /// The run of the Terminal that looked last, and when.
    looked: Option<(u64, Instant)>,
    /// What Pi takes after a `/`, from an extension that says it.
    commands: Option<Vec<AgentCommand>>,
    /// What changed and was not told yet.
    untold: Vec<Change>,
}

impl Queue {
    /// Give back what nobody came for in time, and give up on what nobody confirmed.
    fn expire(&mut self, now: Instant) {
        let waited = |m: &Message| now.saturating_duration_since(m.at);
        self.end(|m| waited(m) >= LISTENING, ReturnReason::NotReady, now);
        for m in &mut self.messages {
            if m.state == ReplyState::Typing && waited(m) >= CONFIRMING {
                m.turn_to(ReplyState::Unconfirmed, now, &mut self.untold);
            }
        }
    }

    /// Give back those that still wait.
    fn end(&mut self, which: impl Fn(&Message) -> bool, reason: ReturnReason, now: Instant) {
        for m in &mut self.messages {
            if m.state == ReplyState::Queued && which(m) {
                m.turn_to(ReplyState::Returned { reason }, now, &mut self.untold);
            }
        }
    }

    fn prune(&mut self, now: Instant) {
        for m in self.messages.iter_mut().filter(|m| m.state.is_final()) {
            m.letter = Letter::default();
        }
        self.messages
            .retain(|m| !m.state.is_final() || now.saturating_duration_since(m.at) < LEDGER_AGE);
        while self.messages.len() > LEDGER_MAX {
            let Some(old) = self.messages.iter().position(|m| m.state.is_final()) else {
                break;
            };
            self.messages.remove(old);
        }
    }
}

impl Message {
    fn turn_to(&mut self, state: ReplyState, now: Instant, untold: &mut Vec<Change>) {
        self.state = state.clone();
        self.at = now;
        untold.push((self.reply, state));
    }
}

/// A state that changed: who to tell about.
pub(crate) type Change = (Uuid, ReplyState);

#[derive(Default)]
pub(crate) struct Inbox(Mutex<HashMap<Uuid, Queue>>);

impl Inbox {
    pub fn submit(
        &self,
        terminal: Uuid,
        run: u64,
        reply: Uuid,
        letter: Letter,
        now: Instant,
    ) -> Result<ReplyState, String> {
        let mut all = self.0.lock().unwrap();
        let queue = all.entry(terminal).or_default();
        queue.expire(now);
        queue.prune(now);
        if let Some(known) = queue.messages.iter().find(|m| m.reply == reply) {
            return Ok(known.state.clone());
        }
        let listens =
            |(by, at): (u64, Instant)| by == run && now.saturating_duration_since(at) < LISTENING;
        if !queue.looked.is_some_and(listens) {
            return Err(NOT_LISTENING.into());
        }
        let new = letter.act.is_some() || !letter.files.is_empty();
        if new && queue.commands.is_none() {
            return Err(OLD.into());
        }
        let waiting = queue.messages.iter().filter(|m| !m.state.is_final());
        if waiting.count() >= SUBMIT_QUEUE_MAX {
            return Err(SUBMIT_QUEUE_FULL.into());
        }
        queue.messages.push_back(Message {
            reply,
            run,
            letter,
            state: ReplyState::Queued,
            at: now,
        });
        Ok(ReplyState::Queued)
    }

    /// What the messages that wait for `terminal` must be checked against.
    pub fn guards(&self, terminal: Uuid) -> Vec<(Uuid, WriteCheck)> {
        let all = self.0.lock().unwrap();
        let queued = all.get(&terminal).into_iter().flat_map(|q| &q.messages);
        queued
            .filter(|m| m.state == ReplyState::Queued)
            .filter_map(|m| Some((m.reply, m.letter.guard.clone()?)))
            .collect()
    }

    /// The messages that wait for `terminal` and are meant for one turn, with its stamp.
    pub fn turns(&self, terminal: Uuid) -> Vec<(Uuid, u64)> {
        let all = self.0.lock().unwrap();
        let queued = all.get(&terminal).into_iter().flat_map(|q| &q.messages);
        queued
            .filter(|m| m.state == ReplyState::Queued)
            .filter_map(|m| Some((m.reply, m.letter.turn?)))
            .collect()
    }

    /// The extension of run `run` looks: `taken` are the messages Pi took since its last look,
    /// `fresh` says that it has just started, `may` which of the [`Self::guards`] and [`Self::turns`]
    /// hold now (one it does not name goes on waiting). The next message for it, and every
    /// state that changed.
    pub fn look(
        &self,
        terminal: Uuid,
        run: u64,
        taken: Option<&[Uuid]>,
        fresh: bool,
        may: &HashMap<Uuid, bool>,
        now: Instant,
    ) -> (Vec<InboxMessage>, Vec<Change>) {
        let mut all = self.0.lock().unwrap();
        let queue = all.entry(terminal).or_default();
        queue.expire(now);
        let other = fresh || queue.looked.is_some_and(|(by, _)| by != run);
        queue.looked = Some((run, now));
        if other {
            queue.end(|_| true, ReturnReason::NotReady, now);
        }
        let Queue {
            messages, untold, ..
        } = queue;
        for m in messages.iter_mut() {
            let next = match (&m.state, taken) {
                // Only a new question confirms.
                (ReplyState::Typing, Some(taken)) => {
                    // Its extension starts again with the new session.
                    let began = fresh && m.letter.act == Some(InboxAct::NewSession);
                    match began || taken.contains(&m.reply) {
                        true => ReplyState::Sent,
                        false => ReplyState::Unconfirmed,
                    }
                }
                (ReplyState::Queued, _)
                    if may.get(&m.reply) == Some(&false)
                        || m.letter.act == Some(InboxAct::Stop)
                            && now.saturating_duration_since(m.at) > STOP_MAX =>
                {
                    ReplyState::Returned {
                        reason: ReturnReason::Cancelled,
                    }
                }
                _ => continue,
            };
            m.turn_to(next, now, untold);
        }
        let checked = |m: &Message| {
            let unguarded = m.letter.guard.is_none() && m.letter.turn.is_none();
            unguarded || may.get(&m.reply) == Some(&true)
        };
        let ready = |m: &&mut Message| m.state == ReplyState::Queued && checked(m);
        let next = messages
            .iter_mut()
            .filter(ready)
            .min_by_key(|m| m.letter.act != Some(InboxAct::Stop));
        let out = next.map(|m| {
            m.turn_to(ReplyState::Typing, now, untold);
            InboxMessage {
                reply: m.reply,
                text: std::mem::take(&mut m.letter.text),
                files: std::mem::take(&mut m.letter.files),
                command: m.letter.command,
                act: m.letter.act,
            }
        });
        (out.into_iter().collect(), std::mem::take(untold))
    }

    /// The program of run `run` ended: nobody comes for its messages any more.
    pub fn ended(&self, terminal: Uuid, run: u64, now: Instant) -> Vec<Change> {
        let mut all = self.0.lock().unwrap();
        let Some(queue) = all.get_mut(&terminal) else {
            return Vec::new();
        };
        queue.end(|m| m.run == run, ReturnReason::Ended, now);
        for m in queue.messages.iter_mut().filter(|m| m.run == run) {
            if m.state == ReplyState::Typing {
                m.turn_to(ReplyState::Unconfirmed, now, &mut queue.untold);
            }
        }
        std::mem::take(&mut queue.untold)
    }

    /// Pi was handed `replies` and refused them.
    pub fn refused(&self, terminal: Uuid, replies: &[Uuid], now: Instant) -> Vec<Change> {
        let mut all = self.0.lock().unwrap();
        let queue = all.entry(terminal).or_default();
        for m in &mut queue.messages {
            if m.state == ReplyState::Typing && replies.contains(&m.reply) {
                let reason = ReturnReason::NotReady;
                m.turn_to(ReplyState::Returned { reason }, now, &mut queue.untold);
            }
        }
        std::mem::take(&mut queue.untold)
    }

    /// What Pi takes after a `/`, as its extension says with every look.
    pub fn offers(&self, terminal: Uuid, commands: Option<Vec<AgentCommand>>) {
        let mut all = self.0.lock().unwrap();
        all.entry(terminal).or_default().commands = commands;
    }

    pub fn commands(&self, terminal: Uuid) -> Vec<AgentCommand> {
        let all = self.0.lock().unwrap();
        let known = all.get(&terminal).and_then(|q| q.commands.clone());
        let own = |name: &str, about: &str| AgentCommand {
            name: name.into(),
            text: format!("/{name}"),
            about: about.into(),
            in_terminal: false,
        };
        let mut list = known.unwrap_or_default();
        list.push(own("compact", "Summarize the conversation to make room"));
        list.push(own("new", "Start a new session"));
        list.sort_by_key(|it| it.name.to_lowercase());
        list
    }

    /// What a person's `text` is for Pi: a message, or one of its commands.
    pub fn read(&self, terminal: Uuid, text: String) -> Result<Letter, String> {
        let Some((name, rest)) = text.strip_prefix('/').map(|t| {
            let end = t.find(char::is_whitespace).unwrap_or(t.len());
            t.split_at(end)
        }) else {
            return Ok(Letter::text(text));
        };
        Ok(match name {
            "compact" => Letter::act(InboxAct::Compact, rest),
            "new" => Letter::act(InboxAct::NewSession, ""),
            _ if ON_SCREEN.contains(&name) => {
                return Err(format!("Pi runs /{name} only in its Terminal"));
            }
            _ => {
                let all = self.0.lock().unwrap();
                let known = all.get(&terminal).and_then(|q| q.commands.as_ref());
                let command = known.is_some_and(|list| list.iter().any(|it| it.name == name));
                Letter {
                    command,
                    ..Letter::text(text)
                }
            }
        })
    }

    pub fn waiting(&self, terminal: Uuid) -> bool {
        let all = self.0.lock().unwrap();
        let queue = all.get(&terminal);
        queue.is_some_and(|q| q.messages.iter().any(|m| !m.state.is_final()))
    }

    pub fn state(&self, terminal: Uuid, reply: Uuid, now: Instant) -> Option<ReplyState> {
        let mut all = self.0.lock().unwrap();
        let queue = all.get_mut(&terminal)?;
        queue.expire(now);
        let found = queue.messages.iter().find(|m| m.reply == reply);
        found.map(|m| m.state.clone())
    }

    /// Take a message back while nobody has it; its state afterwards.
    pub fn cancel(&self, terminal: Uuid, reply: Uuid) -> Option<ReplyState> {
        let mut all = self.0.lock().unwrap();
        let mut messages = all.get_mut(&terminal)?.messages.iter_mut();
        let found = messages.find(|m| m.reply == reply)?;
        if found.state == ReplyState::Queued {
            found.state = ReplyState::Returned {
                reason: ReturnReason::Cancelled,
            };
        }
        Some(found.state.clone())
    }

    pub fn closed(&self, terminal: Uuid) {
        self.0.lock().unwrap().remove(&terminal);
    }
}

/// The states of messages to `terminal`, whichever way they went.
pub(crate) fn states(d: &Daemon, terminal: Uuid, replies: &[Uuid]) -> Vec<ReplyStatusEntry> {
    let mut states = d.replies.status(terminal, replies);
    let now = Instant::now();
    for one in &mut states {
        if let Some(state) = d.inbox.state(terminal, one.reply, now) {
            one.state = state;
        }
    }
    states
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Uuid = Uuid::from_u128(1);

    #[test]
    fn a_message_is_handed_out_once_and_confirmed() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        let (a, b) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let send = |id, now| inbox.submit(T, 1, id, Letter::text("hi".into()), now);
        assert_eq!(send(a, now), Err(NOT_LISTENING.into()));
        assert!(inbox
            .look(T, 1, Some(&[]), false, &HashMap::new(), now)
            .0
            .is_empty());
        assert_eq!(send(a, now), Ok(ReplyState::Queued));
        assert_eq!(send(b, now), Ok(ReplyState::Queued));
        let (out, changes) = inbox.look(T, 1, None, false, &HashMap::new(), now);
        assert_eq!(out.iter().map(|m| m.reply).collect::<Vec<_>>(), [a]);
        assert_eq!(changes, [(a, ReplyState::Typing)]);
        // A repeated send brings nothing new.
        assert_eq!(send(a, now), Ok(ReplyState::Typing));
        // Pi has it, so nobody can take it back and send it again.
        assert_eq!(inbox.cancel(T, a), Some(ReplyState::Typing));
        let (more, changes) = inbox.look(T, 1, Some(&[a]), false, &HashMap::new(), now);
        assert_eq!(more[0].reply, b);
        assert_eq!(changes, [(a, ReplyState::Sent), (b, ReplyState::Typing)]);
        // Another session in the same Pi: one it has is not sent again, and nobody knows of `b`.
        let (more, changes) = inbox.look(T, 1, Some(&[]), true, &HashMap::new(), now);
        assert!(more.is_empty());
        assert_eq!(changes, [(b, ReplyState::Unconfirmed)]);
        assert_eq!(send(a, now), Ok(ReplyState::Sent));
        assert_eq!(send(b, now), Ok(ReplyState::Unconfirmed));
        assert_eq!(inbox.state(T, a, now), Some(ReplyState::Sent));
        assert_eq!(inbox.state(T, Uuid::from_u128(12), now), None);
    }

    #[test]
    fn only_the_run_that_listens_gets_messages() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        inbox.look(T, 1, Some(&[]), false, &HashMap::new(), now);
        let id = Uuid::from_u128(10);
        assert!(inbox
            .submit(T, 2, id, Letter::text("x".into()), now)
            .is_err());
        let later = now + LISTENING;
        assert!(inbox
            .submit(T, 1, id, Letter::text("x".into()), later)
            .is_err());
        inbox.look(T, 2, Some(&[]), false, &HashMap::new(), later);
        assert!(inbox
            .submit(T, 2, id, Letter::text("x".into()), later)
            .is_ok());
        let back = ReplyState::Returned {
            reason: ReturnReason::Cancelled,
        };
        assert_eq!(inbox.cancel(T, id), Some(back));
        assert!(inbox
            .look(T, 2, None, false, &HashMap::new(), later)
            .0
            .is_empty());
        inbox.closed(T);
        assert_eq!(inbox.state(T, id, now), None);
    }

    #[test]
    fn a_message_does_not_wait_for_another_run_or_session() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        let send = |run, id: u128| {
            inbox.submit(T, run, Uuid::from_u128(id), Letter::text("x".into()), now)
        };
        let state = |id: u128, now| inbox.state(T, Uuid::from_u128(id), now);
        let back = Some(ReplyState::Returned {
            reason: ReturnReason::NotReady,
        });
        inbox.look(T, 1, Some(&[]), true, &HashMap::new(), now);
        send(1, 1).unwrap();
        // Another session in the same Pi, then a relaunch.
        let (out, changes) = inbox.look(T, 1, Some(&[]), true, &HashMap::new(), now);
        assert!(out.is_empty() && changes.len() == 1);
        assert_eq!(state(1, now), back);
        send(1, 2).unwrap();
        assert!(inbox
            .look(T, 2, Some(&[]), false, &HashMap::new(), now)
            .0
            .is_empty());
        assert_eq!(state(2, now), back);
        // Pi hangs: the user hears of it soon, and nothing arrives hours later.
        send(2, 3).unwrap();
        assert_eq!(state(3, now), Some(ReplyState::Queued));
        assert_eq!(state(3, now + LISTENING), back);
        let later = now + LISTENING * 2;
        assert!(inbox
            .look(T, 2, Some(&[]), false, &HashMap::new(), later)
            .0
            .is_empty());
        // Also when nobody asked about the message meanwhile.
        let unasked = Uuid::from_u128(4);
        inbox
            .submit(T, 2, unasked, Letter::text("x".into()), later)
            .unwrap();
        let later = later + LISTENING;
        assert!(inbox
            .look(T, 2, None, false, &HashMap::new(), later)
            .0
            .is_empty());
        assert_eq!(state(4, later), back);
    }

    /// A message that has to be checked is handed out only with a check that held for it: one
    /// that came after the check waits for the next.
    #[test]
    fn what_was_not_checked_waits() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        let (stop, text) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let look = |may: &[(Uuid, bool)], now| {
            let may = may.iter().copied().collect();
            let (out, changes) = inbox.look(T, 1, None, false, &may, now);
            (out.first().map(|m| m.reply), changes)
        };
        let back = ReplyState::Returned {
            reason: ReturnReason::Cancelled,
        };
        look(&[], now);
        inbox.offers(T, Some(Vec::new()));
        let send = |id| {
            let act = Letter {
                turn: Some(5),
                ..Letter::act(InboxAct::Stop, "")
            };
            inbox.submit(T, 1, id, act, now).unwrap();
        };
        send(stop);
        assert_eq!(inbox.turns(T), [(stop, 5)]);
        assert_eq!(look(&[], now), (None, vec![]));
        assert_eq!(look(&[(stop, false)], now), (None, vec![(stop, back)]));
        // Of two that may go, the stop goes first.
        inbox
            .submit(T, 1, text, Letter::text("x".into()), now)
            .unwrap();
        let stop = Uuid::from_u128(3);
        send(stop);
        assert_eq!(look(&[(stop, true)], now).0, Some(stop));
    }

    /// Every message ends, also when Pi ends or never says that it has it, and each end is told.
    #[test]
    fn no_message_is_left_open() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        let ids = [1, 2, 3].map(Uuid::from_u128);
        let send = |id| {
            inbox
                .submit(T, 1, id, Letter::text("x".into()), now)
                .unwrap()
        };
        let look = |taken, now| inbox.look(T, 1, taken, false, &HashMap::new(), now);
        look(None, now);
        send(ids[0]);
        send(ids[1]);
        look(None, now);
        let ended = ReplyState::Returned {
            reason: ReturnReason::Ended,
        };
        assert!(inbox.ended(T, 2, now).is_empty(), "another run");
        assert_eq!(
            inbox.ended(T, 1, now),
            [(ids[1], ended), (ids[0], ReplyState::Unconfirmed)]
        );
        send(ids[2]);
        look(None, now);
        let late = now + CONFIRMING;
        assert_eq!(inbox.state(T, ids[2], late), Some(ReplyState::Unconfirmed));
        assert_eq!(look(None, late).1, [(ids[2], ReplyState::Unconfirmed)]);
    }
}
