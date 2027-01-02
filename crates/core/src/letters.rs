//! What the user asked each session of this Host for, and what came out of it (ADR-0021): the rules
//! of [`ottiri_protocol::notice`], without a clock and without I/O. The caller says what happened and
//! when, keeps the [`Book`] in a file, and passes on what [`Book::tick`] tells.
//!
//! Everything that a session is given to read is an [`Item`]: a message of the user (then it has an
//! [`Ask`], the request) or a letter of an agent. Each letter that the session sends is noted with
//! every item that it had been handed before and has not dealt with. A letter is thus always younger
//! than what it is noted with, so following them has an end. A request is over when nothing that can
//! be reached from it is open. What is not certain counts as open: at worst an end comes late.

use ottiri_protocol::agent_control::TerminalRef;
use ottiri_protocol::msg::{ReturnReason, TurnBroke};
use ottiri_protocol::notice::{
    LetterRef, NoticeSession, NoticeWhy, Receipt, ReceiptState, Told as Hears, RECEIPT_SENT_MAX,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The fingerprint of a message: equal for equal texts.
pub type Print = (u32, String);

/// How long all has to be quiet before the user is told of the end: when the session worked alone,
/// and when others worked for it.
pub const PAUSE_ALONE: u64 = 1_500;
pub const PAUSE_TEAM: u64 = 5_000;
/// Without a sign of life for this long there is no news. A message that nothing proves to be read is
/// given up after the same time.
pub const SILENT: u64 = 30 * 60_000;
/// Likewise for a Host that does not answer.
pub const OFFLINE: u64 = 10 * 60_000;
/// The sender of what came back is told by its own Host. While that one does not answer for this long,
/// nobody waits for it.
pub const GONE: u64 = 60_000;
/// After this long the user is told that it still goes on.
pub const LONG: u64 = 2 * 60 * 60_000;
/// A Host that has a request asks for its letters more often than this.
const ASKED: u64 = 60_000;
/// Requests of one session. The oldest one more than that ends with "no news".
const ASKS_MAX: usize = 16;
/// Items of this Host, and the longest that one is kept after it was dealt with.
const ITEMS_MAX: usize = 1024;
const KEPT: u64 = 7 * 24 * 60 * 60_000;
/// Letters on other Hosts. What one of them names beyond that cannot be checked.
const AWAY_MAX: usize = 4096;
/// Messages of the last end that are remembered.
const LISTED_MAX: usize = 64;

/// When the user is told that something takes long.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Limits {
    pub silent: u64,
    pub offline: u64,
    pub gone: u64,
    pub long: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            silent: SILENT,
            offline: OFFLINE,
            gone: GONE,
            long: LONG,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Book {
    sessions: BTreeMap<Uuid, Session>,
    items: BTreeMap<Uuid, Item>,
    /// The letters that are on other Hosts.
    away: BTreeMap<Uuid, Away>,
    /// When another Host last answered.
    hosts: BTreeMap<String, u64>,
    /// Letters that another Host says it sent here and that are not here yet: since when. 0: they do
    /// not come any more.
    coming: BTreeMap<Uuid, u64>,
    /// How many messages were handed over.
    count: u64,
    #[serde(skip)]
    told: Vec<Told>,
    #[serde(skip)]
    pub limits: Limits,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
struct Session {
    /// A turn goes on.
    turn: bool,
    began: u64,
    /// What it sent in this turn.
    sent: Vec<Sent>,
    /// The turn is over, and the agent waits for work that it left running.
    works: bool,
    /// The agent said that it needs the user, and nothing happened since.
    needs: bool,
    /// The user wrote to it since then. Until a turn begins with that, it waits for the agent.
    replied: bool,
    /// Nobody knows yet what this turn began with.
    unknown: bool,
    /// How often the user pressed Enter in this turn, and how often of that before it said so. What
    /// they sent only the end of the turn tells.
    entered: usize,
    before: usize,
    /// When they last did after it. 0: not at all.
    wrote: u64,
    /// The user's message in this turn answers that.
    answering: bool,
    /// Its project manager is still to be told of the last end.
    owes: bool,
    /// The user knows how the last turn ended, or ended it.
    settled: bool,
    /// It is closed, and only kept for that.
    closed: bool,
    /// It shows a question that only the user can answer.
    asks: bool,
    /// What the last turn had read, and whether a request was in it.
    last: Vec<Uuid>,
    last_asked: bool,
    /// That end said nothing of what it had read, and these were taken for it. A later report can be
    /// of the same turn.
    blind: Option<Vec<(Uuid, Option<Print>)>>,
    /// What the last end named as read, and the turn.
    listed: Vec<Print>,
    id: Option<String>,
    /// The last sign of life, and when it last needed the user.
    alive: u64,
    needed: u64,
    /// When the user last wrote to it.
    spoke: u64,
    /// The agent's own words: for the user at the end, and for its project manager.
    said: Vec<Said>,
    report: Option<String>,
}

/// Words of an agent for the user, and the requests that its turn belonged to when it said them.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Said {
    words: Words,
    asks: Vec<Uuid>,
    /// Said in the last turn, of which more can become known.
    fresh: bool,
}

/// What an agent said when it was done.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Words {
    pub text: String,
    pub at: u64,
    /// Something came of the request after that.
    pub older: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
enum State {
    /// Written down, not handed over yet.
    Reserved,
    /// Handed over. Nothing proves that it was read.
    Waiting,
    /// A turn has read it, and something of that goes on.
    Reading,
    Ended,
    Returned,
    /// [`Item::broke`] says why.
    Lost,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Item {
    session: Uuid,
    /// The place in the order in which messages were handed over.
    #[serde(default)]
    order: u64,
    /// The name of a session that is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    at: u64,
    /// Absent: a turn began, and nobody said with what.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    print: Option<Print>,
    state: State,
    /// It was handed over while the session had something else to read.
    #[serde(default)]
    mid: bool,
    /// A turn ended since then that did not prove it.
    #[serde(default)]
    passed: bool,
    /// The agent's hook named it.
    #[serde(default)]
    hooked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    broke: Option<NoticeWhy>,
    /// When that was.
    #[serde(default)]
    broke_at: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sent: Vec<Sent>,
    /// There were more than fit.
    #[serde(default)]
    cut: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ask: Option<Ask>,
    /// When another Host last asked for it.
    #[serde(default)]
    asked: u64,
    /// The session of this Host that sent it. Not for what Ottiri says itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<Uuid>,
    /// The session of another Host that sent it, under the key that this Host has for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<Uuid>,
    /// It had to wait and came back, and its sender does not know that yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    back: Option<ReturnReason>,
}

/// The user's request that an [`Item`] began.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
struct Ask {
    /// Since when nothing of it is open.
    over: Option<u64>,
    /// The user was told that there is no news, or that it goes on.
    hinted: bool,
    /// They wrote again after that, and wait for news since then.
    again: u64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
struct Sent {
    #[serde(flatten)]
    to: LetterRef,
    #[serde(default)]
    at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    print: Option<Print>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Away {
    host: String,
    /// The session there that it is for, as far as its sender knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<Uuid>,
    /// It is being sent: an answer that its Host does not know it says nothing yet.
    #[serde(default)]
    flying: bool,
    /// Its Host did not know it, once.
    #[serde(default)]
    missed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Receipt>,
    /// The last sign of life, by the clock of this Host, and when it last needed the user.
    alive: u64,
    #[serde(default)]
    needed: u64,
    #[serde(default)]
    asked: u64,
    /// Since when it is lost.
    #[serde(default)]
    lost: u64,
    /// Its Host is an older one that keeps no receipts.
    #[serde(default)]
    older: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    follow: Option<Follow>,
    /// The session of this Host that sent it. Not for what Ottiri says itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<Uuid>,
    /// It waits there for a free input, under this id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queued: Option<Uuid>,
    /// It came back from there, and its sender does not know that yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    back: Option<ReturnReason>,
    /// Its sender knows that it came back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    known: bool,
}

/// A message of `by` that came back after it had waited.
#[derive(Clone, PartialEq, Debug)]
pub struct Back {
    pub letter: Uuid,
    pub by: Uuid,
    /// The id that its sender has of it.
    pub reply: Uuid,
    /// Whom it was for.
    pub who: NoticeSession,
    pub why: ReturnReason,
}

/// How this Host sees what becomes of a letter that it sent to an older one: by waiting for the turn
/// that reads it. It tells other Hosts of it as if the letter were its own.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Follow {
    /// The session that sent it.
    pub from: Uuid,
    /// The other one, as it was named there, and the id of the message there.
    pub to: String,
    /// None for the first message of a session that this one opened there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<Uuid>,
    pub at: u64,
}

/// What the end of a turn says.
#[derive(Clone, Debug, Default)]
pub struct End {
    /// The agent's id of the turn.
    pub id: Option<String>,
    /// What it has read. `None`: not known.
    pub read: Option<Vec<Print>>,
    /// `read` also names what the turns before have read.
    pub whole: bool,
    /// What the next turn reads, which then goes on already.
    pub waiting: Vec<Print>,
    /// Those of `read` and `waiting` that Ottiri wrote: never the user's, also when this book does not
    /// know them.
    pub ours: Vec<Print>,
    pub broke: Option<TurnBroke>,
    /// The agent waits for work that it left running.
    pub works: bool,
    /// Its project manager is going to be told: [`Book::manager_told`] follows.
    pub owes: bool,
}

/// Where a letter goes.
#[derive(Clone, PartialEq, Debug)]
pub enum To {
    Here(Uuid),
    /// Another Host, by its Ring sign key.
    Host(String),
}

/// What the user is told about `session`.
#[derive(Clone, PartialEq, Debug)]
pub struct Told {
    pub session: Uuid,
    pub at: u64,
    pub what: What,
}

#[derive(Clone, PartialEq, Debug)]
pub enum What {
    Finished {
        /// The requests that are over.
        asks: Vec<Uuid>,
        /// How many other sessions worked for them.
        worked: u32,
        took: u64,
        /// What was lost on the way and not made up for.
        lost: Vec<(NoticeSession, NoticeWhy)>,
        words: Option<Words>,
    },
    Stopped(NoticeWhy),
    /// Whom it waits for, and what the agent said already.
    NoNews(Vec<NoticeSession>, NoticeWhy, Option<Words>),
    StillGoing(Vec<NoticeSession>),
}

/// Everything that can be reached from one request.
#[derive(Default)]
struct Walk {
    seen: BTreeSet<Uuid>,
    open: Vec<NoticeSession>,
    /// Those whose sender is still to be told that a letter came back, or may have to be. In `open` when
    /// nothing else is.
    pending: Vec<NoticeSession>,
    lost: Vec<(NoticeSession, NoticeWhy)>,
    worked: BTreeSet<Uuid>,
    /// Letters on other Hosts, by Host.
    away: BTreeMap<String, Vec<Uuid>>,
    alive: u64,
    needed: u64,
    needs: bool,
    /// One that is open, on the Host that was silent the longest.
    offline: Option<(u64, NoticeSession)>,
}

impl Book {
    // What the Host does.

    /// A message of the user is about to be handed over to `session`.
    pub fn user_says(&mut self, session: Uuid, id: Uuid, print: Print, now: u64) {
        self.says(session, id, print, now);
    }

    /// `from` sends `letter`. Written down before it leaves. `note`: Ottiri sends it for `from` to its
    /// project manager, which the user does not wait for when they asked `from` themselves.
    pub fn sends(
        &mut self,
        from: Uuid,
        letter: Uuid,
        to: To,
        print: Option<Print>,
        note: bool,
        now: u64,
    ) {
        let host = match &to {
            To::Here(_) => None,
            To::Host(host) => Some(host.clone()),
        };
        let sent = Sent {
            to: LetterRef { letter, host },
            at: now,
            print: print.clone(),
        };
        let open = |it: &Item| matches!(it.state, State::Waiting | State::Reading);
        let mut with: Vec<Uuid> = self.of(from, open);
        let s = self.session(from, now);
        if with.is_empty() {
            with = s.last.clone();
        }
        if s.turn && !note {
            s.sent.push(sent.clone());
        }
        for id in with {
            if let Some(it) = self.items.get_mut(&id) {
                if !(note && it.ask.is_some()) {
                    it.add(sent.clone());
                }
            }
        }
        let by = (!note).then_some(from);
        match to {
            To::Here(session) => {
                let mut it = Item::new(session, print, State::Reserved, now);
                it.by = by;
                self.items.entry(letter).or_insert(it);
            }
            To::Host(host) => {
                self.hosts.entry(host.clone()).or_insert(now);
                let away = self.away.entry(letter);
                let it = away.or_insert(Away::new(host, now));
                (it.flying, it.by) = (true, by);
            }
        }
    }

    /// A letter of another Host came for `session`, from its session `from`. `false`: this Host had it
    /// already.
    pub fn arrives(
        &mut self,
        letter: Uuid,
        from: Option<Uuid>,
        session: Uuid,
        print: Option<Print>,
        now: u64,
    ) -> bool {
        if self.items.contains_key(&letter) {
            return false;
        }
        let mut it = Item::new(session, print, State::Reserved, now);
        it.from = from;
        self.items.insert(letter, it);
        self.coming.remove(&letter);
        true
    }

    /// `letter` is about to be typed.
    pub fn handed(&mut self, letter: Uuid, now: u64) {
        let Some(it) = self.items.get(&letter) else {
            return;
        };
        if it.state == State::Reserved {
            let (session, print) = (it.session, it.print.clone());
            self.hand_over(session, letter, print, false, now);
        }
    }

    /// `letter` was not typed and never will be, and its sender knows that.
    pub fn returned(&mut self, letter: Uuid) {
        if let Some(it) = self.items.get_mut(&letter) {
            let dropped = it.state == State::Lost && it.broke == Some(NoticeWhy::Unchecked);
            let told = it.back.take().is_some();
            if told || dropped || matches!(it.state, State::Reserved | State::Waiting) {
                (it.state, it.broke) = (State::Returned, None);
            }
        } else if let Some(it) = self.away.get_mut(&letter) {
            (it.back, it.queued, it.known) = (None, None, true);
            it.is_known();
        }
    }

    /// The same of the one that another Host calls `reply`.
    pub fn returned_there(&mut self, reply: Uuid) {
        let mut all = self.away.iter();
        if let Some((letter, _)) = all.find(|(_, it)| it.queued == Some(reply)) {
            let letter = *letter;
            self.returned(letter);
        }
    }

    /// `letter` had to wait, and now it is not typed any more. Its sender still thinks that it is, until
    /// it is told ([`Self::backs`]).
    pub fn dropped(&mut self, letter: Uuid, why: ReturnReason, now: u64) {
        if let Some(it) = self.items.get_mut(&letter) {
            if matches!(it.state, State::Reserved | State::Waiting) {
                (it.state, it.broke) = (State::Lost, Some(NoticeWhy::Unchecked));
                (it.broke_at, it.back) = (now, Some(why));
            }
        }
    }

    /// `letter` waits on its Host for a free input. `reply`: its id there.
    pub fn waits_there(&mut self, letter: Uuid, reply: Uuid) {
        if let Some(it) = self.away.get_mut(&letter) {
            it.queued = it.by.map(|_| reply);
        }
    }

    /// The letters that wait here for a free input, with the session of each.
    pub fn held_back(&self) -> Vec<(Uuid, Uuid)> {
        let held = self.items.iter();
        held.filter(|(_, it)| it.state == State::Reserved)
            .map(|(id, it)| (it.session, *id))
            .collect()
    }

    /// What came back and whose sender, a session of this Host, is still to be told.
    pub fn backs(&self) -> Vec<Back> {
        let here = self.items.iter().filter_map(|(id, it)| {
            let (letter, reply, who) = (*id, *id, it.who());
            let (by, why) = (it.by?, it.back?);
            Some(Back {
                letter,
                by,
                reply,
                who,
                why,
            })
        });
        let away = self.away.iter().filter_map(|(id, it)| {
            Some(Back {
                letter: *id,
                by: it.by?,
                reply: it.queued?,
                who: it.who(&it.host),
                why: it.back?,
            })
        });
        here.chain(away).collect()
    }

    /// Ottiri tells `by` with `note` that `letters` came back. What they belonged to goes on with that.
    pub fn tells_back(
        &mut self,
        by: Uuid,
        letters: &[Uuid],
        note: Uuid,
        print: Option<Print>,
        now: u64,
    ) {
        let to = LetterRef {
            letter: note,
            host: None,
        };
        let sent = Sent {
            to,
            at: now,
            print: None,
        };
        let of = |it: &Sent| letters.contains(&it.to.letter);
        for it in self.items.values_mut().filter(|it| it.sent.iter().any(of)) {
            it.add(sent.clone());
        }
        for s in self.sessions.values_mut() {
            if s.sent.iter().any(of) {
                s.sent.push(sent.clone());
            }
        }
        let it = Item::new(by, print, State::Reserved, now);
        self.items.insert(note, it);
    }

    /// The sender of `letter` cannot be told that it came back.
    pub fn back_unheard(&mut self, letter: Uuid) {
        if let Some(it) = self.items.get_mut(&letter) {
            it.back = None;
        } else if let Some(it) = self.away.get_mut(&letter) {
            (it.back, it.queued) = (None, None);
        }
    }

    /// The session `by`, of this Host or under its key of another, closes `session`: it knows what
    /// comes of its messages that wait there.
    pub fn closed_by(&mut self, session: Uuid, by: Uuid) {
        let waits = |it: &Item| it.state == State::Reserved && [it.by, it.from].contains(&Some(by));
        for letter in self.of(session, waits) {
            self.returned(letter);
        }
    }

    /// The attempt to send `letter` to another Host is over. `refused`: that one said that it does not
    /// take it. Otherwise only its receipt tells.
    pub fn landed(&mut self, letter: Uuid, refused: bool) {
        if refused {
            self.away.remove(&letter);
            for it in self.items.values_mut() {
                it.sent.retain(|sent| sent.to.letter != letter);
            }
        } else if let Some(it) = self.away.get_mut(&letter) {
            it.flying = false;
        }
    }

    /// `letter` is for that session of the other Host.
    pub fn is_for(&mut self, letter: Uuid, session: Uuid) {
        if let Some(it) = self.away.get_mut(&letter) {
            it.to = Some(session);
        }
    }

    /// `letter` is on a Host that keeps no receipts.
    pub fn follows(&mut self, letter: Uuid, follow: Follow) {
        if let Some(it) = self.away.get_mut(&letter) {
            (it.flying, it.older, it.follow) = (false, true, Some(follow));
        }
    }

    /// What is still to be seen of those, with the Host of each. [`Self::learns`] takes it.
    pub fn followed(&self) -> Vec<(Uuid, String, Follow)> {
        let open = self.away.iter().filter(|(_, it)| it.open());
        open.filter_map(|(id, it)| Some((*id, it.host.clone(), it.follow.clone()?)))
            .collect()
    }

    /// The one that sent `letter` has read the answer to it.
    pub fn answer_read(&mut self, letter: Uuid) {
        if let Some(it) = self.items.get_mut(&letter) {
            if it.state == State::Waiting && it.passed {
                it.state = State::Ended;
            }
        }
    }

    /// The project manager of `session` was told of its last end, or nobody has to be.
    pub fn manager_told(&mut self, session: Uuid, now: u64) {
        let s = self.session(session, now);
        s.owes = false;
        let closed = s.closed;
        self.release(session);
        if closed {
            self.sessions.remove(&session);
        }
    }

    /// Whether an agent's message with that text was for `session`.
    pub fn knows(&self, session: Uuid, print: &Print) -> bool {
        let same = |it: &Item| it.ask.is_none() && it.print.as_ref() == Some(print);
        !self.of(session, same).is_empty()
    }

    /// `session` names a message that Ottiri wrote. One that this book does not know (its file was lost)
    /// is a letter of nobody: it is not the user's.
    pub fn names(&mut self, session: Uuid, print: &Print, id: impl FnOnce() -> Uuid, now: u64) {
        let known = |it: &Item| it.state == State::Waiting && it.print.as_ref() == Some(print);
        if self.of(session, known).is_empty() {
            self.hand_over(session, id(), Some(print.clone()), false, now);
        }
    }

    // What the agents do.

    /// A turn begins in `session`, or the running one is handed a message. `message` is the one that
    /// the agent names. `by_itself`: it goes on after work that it had left running. `id` makes the id of
    /// a request that begins here.
    pub fn begins(
        &mut self,
        session: Uuid,
        message: Option<Print>,
        by_itself: bool,
        id: impl FnOnce() -> Uuid,
        now: u64,
    ) {
        let message = message.filter(|_| !by_itself);
        let mut typed = None;
        let runs = self.session(session, now).turn;
        if let Some(print) = message {
            let named = self.of(session, |it| {
                it.state == State::Waiting && !it.hooked && it.print.as_ref() == Some(&print)
            });
            let first = named.iter().min_by_key(|id| self.items[id].order);
            match first.and_then(|id| self.items.get_mut(id)) {
                // Named while a turn goes on, it can be for the next one.
                Some(it) => (it.hooked, it.mid) = (true, runs || it.mid),
                None => typed = Some(print),
            }
        }
        let answers = self.answers(session, now);
        let s = self.session(session, now);
        s.alive = now;
        if s.turn {
            if let Some(print) = typed {
                let id = id();
                self.says(session, id, print, now).hooked = true;
            }
            return;
        }
        // What it reads is known, or it is what it was busy with.
        let goes_on = s.works || answers;
        let new = typed.is_some() || !self.of(session, |it| it.state == State::Waiting).is_empty();
        let mut unknown = false;
        let continues = by_itself || (self.session(session, now).works && !new);
        if let Some(print) = typed {
            let id = id();
            self.says(session, id, print, now).hooked = true;
        } else if !goes_on && self.of(session, |it| it.state == State::Waiting).is_empty() {
            let again = by_itself && self.again(session);
            unknown = !again;
            if !again {
                self.hand_over(session, id(), None, true, now);
            }
        }
        for it in self.items.values_mut().filter(|it| it.session == session) {
            match it.state {
                // It goes on with what had stopped, when it had got that.
                State::Lost if it.order > 0 => (it.state, it.broke) = (State::Reading, None),
                State::Reading => it.broke = None,
                _ => {}
            }
        }
        let s = self.session(session, now);
        (s.turn, s.began, s.works, s.needs) = (true, now, false, false);
        s.answering = answers;
        (s.unknown, s.entered, s.wrote, s.settled) = (unknown, 0, 0, false);
        if !s.owes || !continues {
            // Its project manager knows what it had said, or that was about another turn.
            s.report = None;
        }
        s.said.iter_mut().for_each(|it| it.fresh = false);
        s.sent.clear();
        s.more_comes();
    }

    /// The turn of `session` is over. `id` makes the id of a request that is only known now.
    pub fn ends(&mut self, session: Uuid, end: End, mut id: impl FnMut() -> Uuid, now: u64) {
        let blind = end.read.is_none() && end.id.is_none() && end.broke.is_none();
        let s = self.session(session, now);
        // No turn began since an end without a report: this is that report.
        let late = s.blind.take().filter(|_| !s.turn);
        if late.is_some() && blind {
            s.blind = late;
            return;
        }
        if !s.turn && late.is_none() {
            self.begins(session, None, false, &mut id, now);
        }
        let s = self.session(session, now);
        let again = s.id.is_some() && s.id == end.id;
        let read = end.read.as_ref().map(|all| match end.whole || again {
            true => news(&s.listed, all, end.whole),
            false => all.clone(),
        });
        if let Some(all) = &end.read {
            s.listed = all[all.len().saturating_sub(LISTED_MAX)..].to_vec();
        }
        s.id = end.id.clone();
        s.alive = now;
        let (began, sent, mut answering) = (s.began, s.sent.clone(), s.answering);
        if let Some(known) = late {
            let read = read.unwrap_or_default();
            return self.proves(session, known, read, &end.ours, id, now);
        }

        let mut waiting = self.of(session, |it| it.state == State::Waiting);
        waiting.sort_by_key(|id| self.items[id].order);
        let named = |book: &Self, left: &mut Vec<Uuid>, print: &Print| {
            let at = left
                .iter()
                .position(|id| book.items[id].print.as_ref() == Some(print))?;
            Some(left.remove(at))
        };
        let mut done = Vec::new();
        // Messages that nobody handed over: the user typed them.
        let (mut typed, mut strange) = (0usize, false);
        for print in read.iter().flatten() {
            match named(self, &mut waiting, print) {
                Some(id) => done.push(id),
                None if end.ours.contains(print) => strange = true,
                None => typed += 1,
            }
        }
        let mut next = Vec::new();
        let mut typed_next = Vec::new();
        for print in &end.waiting {
            match named(self, &mut waiting, print) {
                Some(id) => next.push(id),
                None if end.ours.contains(print) => {}
                None => typed_next.push(print.clone()),
            }
        }
        // The turn can have begun with one of them, which its hook can have called something else.
        let hooked = |id: &Uuid| self.items[id].hooked && !self.items[id].mid;
        let first = self.sessions[&session].unknown || waiting.iter().any(hooked);
        let more = typed.saturating_sub(usize::from(first));
        answering |= self.proves_answer(session, more, now);
        let some = !done.is_empty() || typed > 0 || strange;
        for id in waiting {
            let it = self.items.get_mut(&id).expect("listed above");
            if it.print.is_none() {
                // Who began the turn is known only now. When it stays unknown, the project manager
                // that is told of it did.
                if typed > 0 || (!some && !(end.owes && read.is_none())) {
                    done.push(id);
                    typed = 0;
                } else {
                    self.items.remove(&id);
                }
            } else if it.hooked && !it.mid {
                // Its hook began this turn, whatever the record calls it.
                done.push(id);
                typed = typed.saturating_sub(1);
            } else if it.passed || (read.is_none() && !it.mid) {
                done.push(id);
            } else {
                it.passed = true;
            }
        }
        if typed > 0 {
            let s = self.session(session, now);
            s.spoke = s.spoke.max(began);
        }
        if typed > 0 && !answering {
            let mut it = Item::new(session, None, State::Waiting, began);
            it.ask = Some(Ask::default());
            it.sent = sent;
            let id = id();
            self.items.insert(id, it);
            self.limit(session, now);
            done.push(id);
        }
        self.one_request(&mut done);
        for id in &done {
            self.items.get_mut(id).expect("read").state = State::Reading;
        }
        let all = self.of(session, |it| it.state == State::Reading);
        let asked = answering || all.iter().any(|id| self.items[id].ask.is_some());
        if !blind {
            self.binds_words(session, &all);
        }
        let taken = done.iter().map(|id| (*id, self.items[id].print.clone()));
        let taken = blind.then(|| taken.collect());
        let s = self.session(session, now);
        s.blind = taken;
        (s.turn, s.works, s.owes) = (false, end.works, end.owes);
        (s.last, s.last_asked, s.answering) = (all.clone(), asked, false);
        if !blind {
            s.sent.clear();
        }
        match end.broke {
            Some(TurnBroke::Failed) => self.breaks(session, &all, NoticeWhy::Failed, now),
            Some(TurnBroke::Aborted) => {
                self.session(session, now).settled = true;
                let part = self.part_of(session, &all);
                self.drops_words(session, &part);
                self.release(session);
                // What waits is back in the input box and comes again.
                for it in self.items.values_mut() {
                    it.hooked &= it.session != session || it.state != State::Waiting;
                }
                // The user stopped it themselves. What it had sent still goes on.
                for id in all {
                    let asks = self.items.get(&id).is_some_and(|it| it.ask.is_some());
                    if asks && self.walk(id).open.is_empty() {
                        self.items.remove(&id);
                    }
                }
            }
            None => self.release(session),
        }
        let goes_on = end.broke != Some(TurnBroke::Aborted) && !end.waiting.is_empty();
        for id in next {
            self.items.get_mut(&id).expect("waits").passed = true;
        }
        for print in typed_next {
            self.hand_over(session, id(), Some(print), true, now);
        }
        if goes_on {
            let s = self.session(session, now);
            (s.turn, s.began, s.works, s.needs) = (true, now, false, false);
            (s.unknown, s.entered, s.wrote) = (false, 0, 0);
            (s.settled, s.report) = (false, None);
        }
        self.leaves_open(session);
    }

    /// A turn of `session` is over. What it said of the result is not the last word when something goes on.
    fn leaves_open(&mut self, session: Uuid) {
        let asks = self.of(session, |it| it.ask.is_some()).into_iter();
        let open = asks.into_iter().any(|id| !self.walk(id).open.is_empty());
        let goes_on = open || !self.quiet(&session);
        if let Some(s) = self.sessions.get_mut(&session).filter(|_| goes_on) {
            s.more_comes();
        }
    }

    /// The turn that ended without a report had read these.
    fn proves(
        &mut self,
        session: Uuid,
        known: Vec<(Uuid, Option<Print>)>,
        read: Vec<Print>,
        ours: &[Print],
        id: impl FnOnce() -> Uuid,
        now: u64,
    ) {
        let s = self.session(session, now);
        let (began, sent, asked) = (s.began, std::mem::take(&mut s.sent), s.last_asked);
        let (mut typed, first) = (0usize, s.unknown);
        let (mut done, prints): (Vec<Uuid>, Vec<Option<Print>>) = known.into_iter().unzip();
        let mut known: Vec<Print> = prints.into_iter().flatten().collect();
        done.retain(|id| self.items.contains_key(id));
        for print in read {
            if let Some(at) = known.iter().position(|it| *it == print) {
                known.remove(at);
                continue;
            }
            let named = self.of(session, |it| {
                it.state == State::Waiting && it.print.as_ref() == Some(&print)
            });
            match named.iter().min_by_key(|id| self.items[id].order) {
                Some(id) => {
                    let it = self.items.get_mut(id).expect("listed above");
                    it.state = State::Reading;
                    it.sent.extend(sent.iter().cloned());
                    done.push(*id);
                }
                None => typed += usize::from(!ours.contains(&print)),
            }
        }
        let more = typed.saturating_sub(usize::from(first));
        let answers = self.proves_answer(session, more, now);
        if typed > 0 && !asked && !answers {
            let mut it = Item::new(session, None, State::Reading, began);
            it.ask = Some(Ask::default());
            it.sent = sent;
            self.items.insert(id(), it);
            self.limit(session, now);
            let s = self.session(session, now);
            (s.last_asked, s.spoke) = (true, s.spoke.max(began));
        }
        self.one_request(&mut done);
        let mut all = self.sessions[&session].last.clone();
        all.extend(&done);
        self.binds_words(session, &all);
        self.release(session);
        self.leaves_open(session);
    }

    /// The work that `session` had left running is over, and it does not go on. `managed`: it still has
    /// the project manager that is told of it.
    pub fn works_no_more(&mut self, session: Uuid, managed: bool, now: u64) {
        let s = self.session(session, now);
        (s.works, s.alive) = (false, now);
        s.owes &= managed;
        self.release(session);
    }

    /// The agent says that it needs the user. The time of that: not before their last message, which is
    /// no answer to it.
    pub fn needs(&mut self, session: Uuid, now: u64) -> u64 {
        let s = self.session(session, now);
        s.before = s.entered;
        let at = now.max(s.spoke);
        (s.needs, s.replied, s.needed, s.wrote) = (true, false, at, 0);
        if !s.turn {
            self.again(session);
        }
        at
    }

    /// The user pressed Enter in the Terminal of `session`.
    pub fn writes(&mut self, session: Uuid, now: u64) {
        if let Some(s) = self.sessions.get_mut(&session) {
            // Else it begins a turn, or answers a question on the screen.
            if s.turn && !s.asks {
                s.entered += 1;
                s.wrote = now.max(s.needed + 1);
            }
        }
    }

    /// The turn of `session` has read so many messages that the user typed while it went on. When that is
    /// more than they sent before it said that it needs them, the last one is the answer. Whether that
    /// goes on with a request that is open.
    fn proves_answer(&mut self, session: Uuid, typed: usize, now: u64) -> bool {
        let answers = self.answers(session, now);
        let s = self.session(session, now);
        if typed <= s.before || !s.needs || s.wrote == 0 {
            return false;
        }
        (s.needs, s.replied) = (false, false);
        s.spoke = s.spoke.max(s.wrote);
        answers
    }

    /// What it needed is dealt with.
    pub fn needs_no_more(&mut self, session: Uuid, now: u64) {
        let s = self.session(session, now);
        if s.needs {
            (s.needs, s.needed) = (false, now);
            self.release(session);
        }
    }

    /// The agent says that it is done, in these words. They are for the user at the end, when they
    /// asked `session` or nobody else did, and for its project manager when it is `managed`. What only
    /// another agent asked for is for that one, who reads the answer.
    pub fn says_done(&mut self, session: Uuid, text: String, managed: bool, now: u64) -> Hears {
        let asked = self.is_asked(&session);
        let user = asked || (!managed && self.held(session).is_empty());
        let held = self.held(session);
        let mut asks = self.part_of(session, &held);
        self.drops_words(session, &[]);
        if asks.is_empty() {
            asks = self.of(session, |it| it.ask.is_some());
        }
        let s = self.session(session, now);
        s.report = managed.then(|| text.clone());
        let older = false;
        let words = Words {
            text,
            at: now,
            older,
        };
        let fresh = true;
        // Only its last words of a turn count. Older ones stay until their request is told of.
        s.said.retain(|it| !it.fresh);
        s.said.extend(user.then_some(Said { words, asks, fresh }));
        let over = s.said.len().saturating_sub(ASKS_MAX);
        s.said.drain(..over);
        match (user, managed) {
            (true, true) => Hears::ManagerAndUser,
            (true, false) => Hears::UserAtTheEnd,
            (false, true) => Hears::Manager,
            (false, false) => Hears::Asker,
        }
    }

    /// Those for the project manager.
    pub fn report(&self, session: &Uuid) -> Option<String> {
        self.sessions.get(session)?.report.clone()
    }

    pub fn takes_report(&mut self, session: &Uuid) -> Option<String> {
        self.sessions.get_mut(session)?.report.take()
    }

    /// The last ones for the user.
    pub fn words(&self, session: &Uuid) -> Option<&Words> {
        Some(&self.sessions.get(session)?.said.last()?.words)
    }

    /// The requests in `session` that one of these messages belongs to.
    fn part_of(&self, session: Uuid, messages: &[Uuid]) -> Vec<Uuid> {
        let mut all = self.of(session, |it| it.ask.is_some());
        all.retain(|id| {
            let seen = self.walk(*id).seen;
            messages.iter().any(|it| seen.contains(it))
        });
        all
    }

    /// The last turn belonged to `all`: what `session` said in it is for the requests among those, and
    /// not for one that still waits. What came from another Host can belong to one that waits for
    /// something there, without it being known yet.
    fn binds_words(&mut self, session: Uuid, all: &[Uuid]) {
        let part = self.part_of(session, all);
        let mut before = self.of(session, |it| it.ask.is_some() && it.state != State::Waiting);
        before.retain(|id| !self.walk(*id).open.is_empty());
        let Some(s) = self.sessions.get_mut(&session) else {
            return;
        };
        s.said.retain_mut(|it| {
            if !std::mem::take(&mut it.fresh) || all.is_empty() {
                return true;
            }
            let known = |id: &Uuid| part.contains(id);
            match it.asks.iter().any(known) {
                true => it.asks.retain(known),
                false if !part.is_empty() => it.asks = part.clone(),
                false => it.asks = before.clone(),
            }
            // Words for what only an agent asked for are for that one.
            !it.asks.is_empty()
        });
    }

    /// The last words that `session` said for `asks`, or for nothing that is still open. They are told
    /// once. Older ones stay for its other requests.
    fn takes_words(&mut self, session: Uuid, asks: &[Uuid]) -> Option<Words> {
        let open = self.of(session, |it| it.ask.is_some());
        let s = self.sessions.get_mut(&session)?;
        let theirs = |it: &Said| {
            let of = |id: &Uuid| asks.contains(id);
            it.asks.iter().any(of) || !it.asks.iter().any(|id| open.contains(id))
        };
        let last = s.said.iter().rposition(theirs)?;
        let words = s.said.remove(last).words;
        self.drops_words(session, asks);
        Some(words)
    }

    /// What `session` said for `asks`, or for nothing that is still open, counts no more.
    fn drops_words(&mut self, session: Uuid, asks: &[Uuid]) {
        let mut open = self.of(session, |it| it.ask.is_some());
        open.retain(|id| !asks.contains(id));
        if let Some(s) = self.sessions.get_mut(&session) {
            s.said.retain_mut(|it| {
                it.asks.retain(|id| open.contains(id));
                !it.asks.is_empty()
            });
        }
    }

    /// `session` shows a question to the user, or not any more.
    pub fn asks_user(&mut self, session: Uuid, asks: bool, now: u64) {
        let s = self.session(session, now);
        if s.asks || asks {
            (s.asks, s.needed, s.alive) = (asks, now, now);
        }
    }

    /// A sign of life.
    pub fn alive(&mut self, session: Uuid, now: u64) {
        let s = self.session(session, now);
        s.alive = s.alive.max(now);
    }

    /// Those that work and gave no sign of life for so long that they count as silent.
    pub fn silent(&self, now: u64) -> Vec<Uuid> {
        let silent = |s: &Session| (s.turn || s.works) && s.alive + self.limits.silent <= now;
        let all = self.sessions.iter().filter(|(_, s)| silent(s));
        all.map(|(id, _)| *id).collect()
    }

    /// The program of `session` ended. `owes` as in [`End::owes`].
    pub fn exits(&mut self, session: Uuid, owes: bool, now: u64) {
        let cut = self.cut(session);
        self.session(session, now).needs = false;
        // Every request in it has stopped, also one that waits for others.
        let asks = self.of(session, |it| it.ask.is_some());
        let all: Vec<Uuid> = cut.into_iter().chain(asks).collect();
        self.session(session, now).owes = owes;
        self.breaks(session, &all, NoticeWhy::Closed, now);
    }

    /// The user closed `session`, which they call `name`. They do not wait for it any more; those who
    /// wrote to it do.
    pub fn closes(&mut self, session: Uuid, name: Option<String>, owes: bool, now: u64) {
        if self.sessions.get(&session).is_some_and(|s| s.closed) {
            return;
        }
        self.items
            .retain(|_, it| it.session != session || it.ask.is_none());
        self.exits(session, owes, now);
        self.told.retain(|it| it.session != session);
        match owes {
            true => self.session(session, now).closed = true,
            false => _ = self.sessions.remove(&session),
        }
        for it in self.items.values_mut().filter(|it| it.session == session) {
            it.name = name.clone();
            if it.state == State::Reserved {
                (it.state, it.back) = (State::Returned, Some(ReturnReason::Ended));
            }
        }
    }

    /// The Host starts with this book. The result is the sessions that were cut off in the middle of
    /// something. `managed`: the project manager of that one is told ([`Self::manager_told`]).
    pub fn restarts(&mut self, managed: impl Fn(&Uuid) -> bool, now: u64) -> Vec<Uuid> {
        for it in self.away.values_mut() {
            it.flying = false;
        }
        for at in self.hosts.values_mut() {
            *at = now;
        }
        // It waited for a free input and was not typed, and nobody was told that.
        for it in self.items.values_mut() {
            if it.state == State::Reserved {
                (it.state, it.broke) = (State::Lost, Some(NoticeWhy::Restarted));
                (it.broke_at, it.back) = (now, Some(ReturnReason::Stopping));
            }
        }
        let ids: Vec<Uuid> = self.sessions.keys().copied().collect();
        let cut = ids.into_iter();
        cut.filter(|id| self.relaunches(*id, managed(id), now))
            .collect()
    }

    /// Another program takes the place of the one of `session` and goes on with its conversation.
    /// Whether that one was in the middle of something. `owes` as in [`End::owes`].
    pub fn relaunches(&mut self, session: Uuid, owes: bool, now: u64) -> bool {
        let s = self.session(session, now);
        s.alive = now;
        let idle = !s.turn && !s.works;
        let owed = s.owes;
        let waits = !self.of(session, |it| it.state == State::Waiting).is_empty();
        if idle && !waits {
            if owed && !owes {
                self.manager_told(session, now);
            }
            return false;
        }
        let cut = self.cut(session);
        self.session(session, now).owes = owes;
        self.breaks(session, &cut, NoticeWhy::Restarted, now);
        true
    }

    /// Whether its project manager is still to be told of its last end.
    pub fn owes(&self, session: &Uuid) -> bool {
        self.sessions.get(session).is_some_and(|s| s.owes)
    }

    // What the Hosts say to each other.

    /// The letters to ask each other Host for. [`Self::learns`] takes the answers.
    pub fn questions(&self, now: u64) -> BTreeMap<String, Vec<Uuid>> {
        let mut all: BTreeMap<String, BTreeSet<Uuid>> = BTreeMap::new();
        for id in self.asks() {
            for (host, letters) in self.walk(id).away {
                all.entry(host).or_default().extend(letters);
            }
        }
        for (id, it) in self.away.iter().filter(|(_, it)| it.is_watched(now)) {
            all.entry(it.host.clone()).or_default().insert(*id);
        }
        let order = |letters: BTreeSet<Uuid>| {
            let mut letters: Vec<Uuid> = letters.into_iter().collect();
            letters.sort_by_key(|id| self.away.get(id).map_or(0, |it| it.asked));
            letters
        };
        // One that is still on its way is asked for when it is there.
        let asks = |id: &Uuid| {
            let it = self.away.get(id);
            it.is_none_or(|it| it.follow.is_none() && !it.flying)
        };
        all.into_iter()
            .map(|(host, letters)| (host, order(letters.into_iter().filter(asks).collect())))
            .filter(|(_, letters): &(String, Vec<Uuid>)| !letters.is_empty())
            .collect()
    }

    /// Whether a letter of anybody here is on another Host.
    pub fn reaches_out(&self) -> bool {
        !self.away.is_empty()
    }

    /// `host` is not one of the user's computers now. After a time it is not waited for any more.
    pub fn misses(&mut self, host: &str, now: u64) {
        if self
            .hosts
            .get(host)
            .is_some_and(|at| at + self.limits.silent <= now)
        {
            let there = |it: &&mut Away| it.host == host && it.open();
            self.away
                .values_mut()
                .filter(there)
                .for_each(|it| it.unchecked(now));
        }
    }

    /// Of [`Self::questions`], whether one was never asked.
    pub fn is_new(&self, letter: &Uuid) -> bool {
        self.away.get(letter).is_some_and(|it| it.asked == 0)
    }

    /// `host` does not know that question: it is an older one.
    pub fn refuses(&mut self, host: &str, letters: &[Uuid], now: u64) {
        self.hosts.insert(host.to_string(), now);
        for id in letters {
            if let Some(it) = self.away.get_mut(id).filter(|it| it.host == host) {
                (it.asked, it.older) = (now, true);
            }
        }
    }

    /// The receipts of `letters`, which another Host asks for.
    pub fn answers_for(&mut self, letters: &[Uuid], now: u64) -> Vec<Receipt> {
        letters.iter().map(|id| self.receipt(*id, now)).collect()
    }

    fn receipt(&mut self, letter: Uuid, now: u64) -> Receipt {
        let backs: Vec<Uuid> = self.backs().into_iter().map(|it| it.letter).collect();
        let mut receipt = Receipt::new(letter, ReceiptState::Unknown);
        let Some(it) = self.items.get_mut(&letter).filter(|it| it.ask.is_none()) else {
            if let Some(it) = self.away.get(&letter).filter(|it| it.follow.is_some()) {
                receipt.state = ReceiptState::Waiting;
                receipt.silent_ms = Some(now.saturating_sub(it.alive));
                if let Some(seen) = &it.receipt {
                    (receipt.state, receipt.why) = (seen.state, seen.why);
                    receipt.session.clone_from(&seen.session);
                    receipt.needs_you = seen.needs_you;
                }
            }
            return receipt;
        };
        it.asked = now;
        receipt.state = match it.state {
            State::Reserved | State::Waiting => ReceiptState::Waiting,
            State::Reading => ReceiptState::Reading,
            State::Ended => ReceiptState::Ended,
            State::Returned => ReceiptState::Returned,
            State::Lost => ReceiptState::Lost,
        };
        let away = &self.away;
        // The Host that it goes to cannot know yet what is still on its way: until then this one is open.
        let flies = |sent: &Sent| away.get(&sent.to.letter).is_some_and(|it| it.flying);
        if matches!(it.state, State::Ended | State::Lost) && it.sent.iter().any(flies) {
            receipt.state = ReceiptState::Reading;
        }
        let comes_back = |sent: &Sent| {
            let id = &sent.to.letter;
            backs.contains(id) || away.get(id).is_some_and(|it| it.is_watched(now))
        };
        receipt.pending = it.sent.iter().any(comes_back);
        let sent = it.sent.iter().map(|sent| {
            let mut to = sent.to.clone();
            let follows = |it: &Away| it.follow.is_some();
            to.host = to
                .host
                .filter(|_| !away.get(&to.letter).is_some_and(follows));
            to
        });
        receipt.sent = sent.collect();
        receipt.cut = it.cut;
        receipt.why = it.broke.filter(|_| receipt.state == ReceiptState::Lost);
        (receipt.back, receipt.held) = (it.back, it.state == State::Reserved);
        receipt.session = Some(it.who());
        if let Some(s) = self.sessions.get(&it.session) {
            receipt.silent_ms = Some(now.saturating_sub(s.alive));
            receipt.needs_you = s.needs_user();
        }
        receipt
    }

    /// What `host` answered. `me` is the key of this one.
    pub fn learns(&mut self, host: &str, me: &str, receipts: Vec<Receipt>, now: u64) {
        self.hosts.insert(host.to_string(), now);
        for mut receipt in receipts {
            let known = self.away.len();
            let Some(it) = self.away.get_mut(&receipt.letter) else {
                continue;
            };
            if it.host != host {
                continue;
            }
            it.asked = now;
            if receipt.state == ReceiptState::Unknown {
                // It may still be on its way, or its Host lost what it knew. What it had sent by then
                // stays known.
                match &it.receipt {
                    Some(had) if had.state != ReceiptState::Unknown => {
                        if it.open() {
                            it.unchecked(now);
                        }
                    }
                    _ if it.flying => {}
                    // It was an older one when it got that.
                    _ if it.older => it.unchecked(now),
                    _ if it.missed => it.receipt = Some(receipt),
                    _ => it.missed = true,
                }
                continue;
            }
            for sent in &mut receipt.sent {
                let to = sent.host.take().unwrap_or_else(|| host.to_string());
                sent.host = (to != me).then_some(to);
            }
            if let Some(who) = receipt.session.as_mut().and_then(|s| s.terminal.as_mut()) {
                let on = who.host.take().unwrap_or_else(|| host.to_string());
                who.host = (on != me).then_some(on);
            }
            it.alive = it
                .alive
                .max(now.saturating_sub(receipt.silent_ms.unwrap_or(0)));
            if receipt.needs_you {
                it.needed = now;
            }
            if it.queued.is_some() && it.back.is_none() {
                it.back = receipt.back;
                // Typed by now, or its Host is an older one that does not say.
                it.queued = it.queued.filter(|_| receipt.held || it.back.is_some());
            }
            let was = it.receipt.as_ref().map(|had| had.state);
            if receipt.state == ReceiptState::Lost && was != Some(ReceiptState::Lost) {
                it.lost = now;
            }
            if known + receipt.sent.len() > AWAY_MAX {
                (receipt.cut, receipt.sent) = (true, Vec::new());
            }
            receipt.sent.truncate(RECEIPT_SENT_MAX);
            let sent = receipt.sent.clone();
            (it.older, it.receipt) = (it.follow.is_some(), Some(receipt));
            it.is_known();
            for to in sent {
                if let Some(host) = to.host {
                    self.hosts.entry(host.clone()).or_insert(now);
                    let away = self.away.entry(to.letter);
                    let it = away.or_insert_with(|| Away::new(host.clone(), now));
                    if it.host != host && it.follow.is_none() {
                        // Its sender found out that it has to answer for it.
                        *it = Away::new(host, now);
                    }
                } else if !self.items.contains_key(&to.letter) {
                    self.coming.entry(to.letter).or_insert(now);
                }
            }
        }
    }

    // What comes of it.

    /// What the user is told now. To be called after each of the above, and at [`Self::next`].
    pub fn tick(&mut self, now: u64) -> Vec<Told> {
        self.reaches(now);
        self.give_up(now);
        let mut of: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
        for id in self.asks() {
            of.entry(self.items[&id].session).or_default().push(id);
        }
        // What an agent says that nobody asked here is for the user, too.
        for (id, s) in &self.sessions {
            if !s.said.is_empty() {
                of.entry(*id).or_default();
            }
        }
        for (session, asks) in of {
            match asks.is_empty() {
                true => self.tell_words(session, now),
                false => self.tell(session, asks, now),
            }
        }
        self.forget(now);
        std::mem::take(&mut self.told)
    }

    /// When to call [`Self::tick`] again, though nothing happens.
    pub fn next(&self, now: u64) -> Option<u64> {
        // Those of one session that are over are told together, when the last one has settled.
        let mut settles: BTreeMap<Uuid, u64> = BTreeMap::new();
        for id in self.asks() {
            let it = &self.items[&id];
            if let Some(over) = it.ask.as_ref().and_then(|ask| ask.over) {
                let at = settles.entry(it.session).or_default();
                *at = (*at).max(over + self.walk(id).pause());
            }
        }
        let over = settles.into_values().map(|at| at.max(now + 1));
        let waits = |it: &Item| it.ask.is_some() || it.state == State::Waiting;
        let slow = self
            .items
            .values()
            .any(waits)
            .then_some(now + self.limits.silent.min(15_000));
        let said = self
            .sessions
            .iter()
            .filter(|(id, s)| !s.said.is_empty() && !self.is_asked(id) && self.may_tell_words(id));
        let said = said.map(|(_, s)| (s.alive + PAUSE_ALONE).max(now + 1));
        over.chain(slow).chain(said).min()
    }

    /// Whom `session` waits for, when it has nothing to do itself and a request in it is open.
    pub fn waits_for(&self, session: &Uuid) -> Vec<NoticeSession> {
        if !self.quiet(session) {
            return Vec::new();
        }
        let here = Some(TerminalRef::local(*session));
        let asks = self.of(*session, |it| it.ask.is_some()).into_iter();
        let mut all: Vec<NoticeSession> = Vec::new();
        for who in asks.flat_map(|id| self.walk(id).open) {
            if who.terminal != here && !all.contains(&who) {
                all.push(who);
            }
        }
        all
    }

    /// Whether a turn goes on in `session`, and it asks nothing.
    pub fn runs(&self, session: &Uuid) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|s| s.turn && !s.asks)
    }

    /// Every session that this book knows something of.
    pub fn sessions(&self) -> BTreeSet<Uuid> {
        let items = self.items.values().map(|it| it.session);
        self.sessions.keys().copied().chain(items).collect()
    }

    /// Whether the user asked `session` for something that is not over.
    pub fn is_asked(&self, session: &Uuid) -> bool {
        !self.of(*session, |it| it.ask.is_some()).is_empty()
    }

    /// Whether the user hears without more how the last turn of `session` ended, or has heard it.
    pub fn is_settled(&self, session: &Uuid) -> bool {
        self.is_asked(session) || self.sessions.get(session).is_some_and(|s| s.settled)
    }

    /// Whether the user asked `session` for something after `at`.
    pub fn asked_since(&self, session: &Uuid, at: u64) -> bool {
        let newer = |it: &Item| it.ask.is_some() && it.at > at;
        !self.of(*session, newer).is_empty()
    }

    /// Whether the user wrote to `session` after `at`.
    pub fn spoke_since(&self, session: &Uuid, at: u64) -> bool {
        self.sessions.get(session).is_some_and(|s| s.spoke > at)
    }

    /// The other session that the user asked for what `session` is busy with.
    pub fn for_whom(&self, session: &Uuid) -> Option<Uuid> {
        let held = self.held(*session);
        let mut asks = self.asks().into_iter();
        let ask = asks.find(|id| {
            let other = self.items[id].session != *session;
            other && held.iter().any(|it| self.walk(*id).seen.contains(it))
        })?;
        Some(self.items[&ask].session)
    }

    /// Whether `session`, which nobody here asked, has nothing left to do.
    fn may_tell_words(&self, session: &Uuid) -> bool {
        let open = [State::Reserved, State::Waiting, State::Reading];
        let busy = self.of(*session, |it| open.contains(&it.state));
        let needs = self.sessions.get(session).is_some_and(|s| s.needs);
        self.quiet(session) && busy.is_empty() && !needs
    }

    fn tell_words(&mut self, session: Uuid, now: u64) {
        let may = self.may_tell_words(&session);
        let s = self.session(session, now);
        if !may || s.alive + PAUSE_ALONE > now {
            return;
        }
        let took = now.saturating_sub(s.began);
        let what = What::Finished {
            asks: Vec::new(),
            worked: 0,
            took,
            lost: Vec::new(),
            words: self.takes_words(session, &[]),
        };
        self.say(session, what, now);
    }

    fn tell(&mut self, session: Uuid, asks: Vec<Uuid>, now: u64) {
        let quiet = self.quiet(&session);
        let mut over = Vec::new();
        let mut settles = false;
        for id in asks {
            let walk = self.walk(id);
            let it = self.items.get_mut(&id).expect("an ask");
            let ask = it.ask.as_mut().expect("an ask");
            let since = it.at.max(ask.again);
            if quiet && walk.open.is_empty() {
                let at = *ask.over.get_or_insert(now);
                settles |= at + walk.pause() > now;
                over.push((id, walk));
                continue;
            }
            ask.over = None;
            if ask.hinted || walk.needs {
                continue;
            }
            let since = since.max(walk.needed);
            let offline = walk.offline.filter(|(at, _)| {
                (*at).max(walk.needed).max(ask.again) + self.limits.offline <= now
            });
            let words = || {
                let said = &self.sessions.get(&session)?.said;
                let of = said.iter().rfind(|it| it.asks.contains(&id));
                of.map(|it| it.words.clone())
            };
            let what = if let Some((_, who)) = offline {
                What::NoNews(vec![who], NoticeWhy::Offline, words())
            } else if walk.alive.max(since) + self.limits.silent <= now {
                let who = others(&walk.open, session);
                What::NoNews(who, NoticeWhy::Silent, words())
            } else if since + self.limits.long <= now {
                What::StillGoing(others(&walk.open, session))
            } else {
                continue;
            };
            ask.hinted = true;
            self.say(session, what, now);
        }
        // Those that end in the same moment are one.
        if over.is_empty() || settles {
            return;
        }
        let mut all = Walk::default();
        let mut began = now;
        for (id, walk) in &over {
            all.worked.extend(&walk.worked);
            for lost in &walk.lost {
                if !all.lost.contains(lost) {
                    all.lost.push(lost.clone());
                }
            }
            let it = self.items.remove(id).expect("an ask");
            began = began.min(it.at);
        }
        let asks: Vec<Uuid> = over.into_iter().map(|(id, _)| id).collect();
        let words = self.takes_words(session, &asks);
        let what = What::Finished {
            asks,
            worked: all.worked.len() as u32,
            took: now - began,
            lost: all.lost,
            words,
        };
        self.say(session, what, now);
    }

    fn say(&mut self, session: Uuid, what: What, at: u64) {
        if matches!(what, What::Finished { .. } | What::Stopped(_)) {
            self.session(session, at).settled = true;
        }
        self.told.push(Told { session, at, what });
    }

    /// A letter that a session here sent to another Host for somebody else's work is forgotten, until a
    /// request of this Host turns out to lead to it.
    fn reaches(&mut self, now: u64) {
        for id in self.asks() {
            for (host, letters) in self.walk(id).away {
                for letter in letters {
                    self.hosts.entry(host.clone()).or_insert(now);
                    let new = || Away::new(host.clone(), now);
                    self.away.entry(letter).or_insert_with(new);
                }
            }
        }
    }

    /// Nothing will prove any more that these were read.
    fn give_up(&mut self, now: u64) {
        for at in self
            .coming
            .values_mut()
            .filter(|at| **at + self.limits.offline <= now)
        {
            *at = 0;
        }
        for it in self.away.values_mut() {
            let heard = self.hosts.get(&it.host).copied().unwrap_or(0);
            if let Some(receipt) = &mut it.receipt {
                receipt.pending &= heard.saturating_add(self.limits.gone) > now;
            }
        }
        for it in self.away.values_mut().filter(|it| it.open() && !it.flying) {
            if it.older && it.follow.is_none() && it.alive + self.limits.silent <= now {
                it.unchecked(now);
            }
        }
        for id in self.of_all(|it| it.state == State::Waiting) {
            let it = &self.items[&id];
            let (session, at) = (it.session, it.at);
            let silent = self.sessions.get(&session).is_none_or(|s| {
                !(s.turn || s.works || s.asks)
                    && s.alive.max(at).max(s.needed) + self.limits.silent <= now
            });
            if !silent {
                continue;
            }
            let it = self.items.get_mut(&id).expect("listed");
            if it.ask.as_ref().is_some_and(|ask| !it.passed && !ask.hinted) {
                // The agent never took it.
                self.items.remove(&id);
                let what = What::NoNews(Vec::new(), NoticeWhy::Silent, None);
                self.say(session, what, now);
            } else {
                (it.state, it.broke) = (State::Lost, Some(NoticeWhy::Unchecked));
                it.broke_at = now;
            }
        }
    }

    /// What nobody can ask for any more.
    fn forget(&mut self, now: u64) {
        let mut used = BTreeSet::new();
        for id in self.asks() {
            used.extend(self.walk(id).seen);
        }
        self.away.retain(|id, it| {
            let others = it.follow.is_some() && (it.open() || it.alive + KEPT > now);
            it.flying || used.contains(id) || others || it.back.is_some() || it.is_watched(now)
        });
        self.coming.retain(|id, _| used.contains(id));
        let hosts: BTreeSet<&String> = self.away.values().map(|it| &it.host).collect();
        self.hosts.retain(|host, _| hosts.contains(host));
        let open = |it: &Item| {
            let open = [State::Reserved, State::Waiting, State::Reading];
            it.ask.is_some() || open.contains(&it.state) || (it.by.is_some() && it.back.is_some())
        };
        self.items
            .retain(|id, it| open(it) || used.contains(id) || it.at.max(it.asked) + KEPT > now);
        let mut spare: Vec<(u64, Uuid)> = self
            .items
            .iter()
            .filter(|(id, it)| !open(it) && !used.contains(id))
            .map(|(id, it)| (it.at.max(it.asked), *id))
            .collect();
        spare.sort();
        let over = self.items.len().saturating_sub(ITEMS_MAX);
        for (_, id) in spare.into_iter().take(over) {
            self.items.remove(&id);
        }
    }

    // The parts.

    fn session(&mut self, id: Uuid, now: u64) -> &mut Session {
        self.sessions.entry(id).or_insert_with(|| Session {
            alive: now,
            ..Session::default()
        })
    }

    fn of(&self, session: Uuid, pick: impl Fn(&Item) -> bool) -> Vec<Uuid> {
        self.of_all(|it| it.session == session && pick(it))
    }

    fn of_all(&self, pick: impl Fn(&Item) -> bool) -> Vec<Uuid> {
        let all = self.items.iter().filter(|(_, it)| pick(it));
        all.map(|(id, _)| *id).collect()
    }

    fn asks(&self) -> Vec<Uuid> {
        self.of_all(|it| it.ask.is_some())
    }

    /// Neither a turn nor work that it waits for goes on in `session`.
    fn quiet(&self, session: &Uuid) -> bool {
        self.sessions
            .get(session)
            .is_none_or(|s| !s.turn && !s.works)
    }

    /// A message of the user. One that answers what the agent needs is no request of its own: what the
    /// agent needed it for waits for it.
    fn says(&mut self, session: Uuid, id: Uuid, print: Print, now: u64) -> &mut Item {
        let s = self.session(session, now);
        // It comes after that, also within the same millisecond.
        s.spoke = now.max(s.needed + 1);
        let answers = self.answers(session, now);
        let s = self.session(session, now);
        // The turn that said so goes on with the answer, and no other has to begin. An idle one keeps
        // what it is busy with until the turn with the answer.
        s.needs &= !s.turn;
        s.replied = s.needs;
        if answers {
            let to = LetterRef {
                letter: id,
                host: None,
            };
            let sent = Sent {
                to,
                at: now,
                print: None,
            };
            for id in self.held(session) {
                self.items.get_mut(&id).expect("listed").add(sent.clone());
            }
            // Who began the turn can be known only at its end.
            let s = self.session(session, now);
            if s.turn {
                s.sent.push(sent);
            }
        }
        self.hand_over(session, id, Some(print), !answers, now);
        self.items.get_mut(&id).expect("just handed over")
    }

    fn hand_over(&mut self, session: Uuid, id: Uuid, print: Option<Print>, ask: bool, now: u64) {
        let before = !self.of(session, |it| it.state == State::Waiting).is_empty();
        let s = self.session(session, now);
        let mid = s.turn || s.works || before;
        s.alive = now;
        let mut it = Item::new(session, print, State::Waiting, now);
        self.count += 1;
        (it.order, it.mid) = (self.count, mid);
        it.ask = ask.then(Ask::default);
        self.items.insert(id, it);
        if ask {
            self.limit(session, now);
        }
    }

    fn limit(&mut self, session: Uuid, now: u64) {
        let mut asks = self.of(session, |it| it.ask.is_some());
        asks.sort_by_key(|id| self.items[id].at);
        for id in asks.iter().take(asks.len().saturating_sub(ASKS_MAX)) {
            let open = self.walk(*id).open;
            self.items.remove(id);
            let what = What::NoNews(others(&open, session), NoticeWhy::Unchecked, None);
            self.say(session, what, now);
        }
    }

    /// What the last turn was about goes on. `false`: that was a request that is over.
    fn again(&mut self, session: Uuid) -> bool {
        let Some(s) = self.sessions.get(&session) else {
            return false;
        };
        let (last, asked) = (s.last.clone(), s.last_asked);
        let mut any = false;
        for id in last {
            if let Some(it) = self.items.get_mut(&id) {
                if it.state == State::Ended {
                    it.state = State::Reading;
                }
                any |= it.ask.is_some() || !asked;
            }
        }
        any
    }

    /// What `session` is busy with. The running turn proves only at its end what it has read.
    fn held(&self, session: Uuid) -> Vec<Uuid> {
        let turn = self.sessions.get(&session).is_some_and(|s| s.turn);
        self.of(session, |it| match it.state {
            State::Reading => true,
            State::Waiting => turn,
            _ => false,
        })
    }

    /// Whether a message of the user in `session` answers what its agent needs, and so goes on with a
    /// request that is open, here or on another Host.
    fn answers(&self, session: Uuid, now: u64) -> bool {
        if !self.sessions.get(&session).is_some_and(|s| s.needs) {
            return false;
        }
        self.is_for_open(&self.held(session), now)
    }

    /// Whether one of these messages belongs to a request that is open, here or on another Host.
    fn is_for_open(&self, messages: &[Uuid], now: u64) -> bool {
        let asked = |id: &Uuid| self.items[id].asked + ASKED > now;
        messages.iter().any(asked)
            || self.asks().into_iter().any(|id| {
                let seen = self.walk(id).seen;
                messages.iter().any(|it| seen.contains(it))
            })
    }

    /// The messages that one turn has read are one request.
    fn one_request(&mut self, done: &mut Vec<Uuid>) {
        let asks = |book: &Self, id: &Uuid| book.items[id].ask.is_some();
        let first = done.iter().copied().filter(|id| asks(self, id));
        let Some(first) = first.min_by_key(|id| self.items[id].at) else {
            return;
        };
        let (rest, keep): (Vec<Uuid>, Vec<Uuid>) =
            done.iter().partition(|id| **id != first && asks(self, id));
        *done = keep;
        for id in rest {
            let it = self.items.remove(&id).expect("read");
            let all = self.items.get_mut(&first).expect("read");
            all.cut |= it.cut;
            if let (Some(ask), Some(new)) = (&mut all.ask, &it.ask) {
                if ask.hinted && !new.hinted {
                    (ask.hinted, ask.again) = (false, it.at.max(new.again));
                }
            }
            it.sent.into_iter().for_each(|sent| all.add(sent));
        }
    }

    /// Ends what `session` has read, unless something of it goes on.
    fn release(&mut self, session: Uuid) {
        let Some(s) = self.sessions.get(&session) else {
            return;
        };
        if s.turn || s.works || s.needs {
            return;
        }
        let owes = s.owes;
        for it in self.items.values_mut() {
            if it.session != session || it.state != State::Reading {
                continue;
            }
            if it.ask.is_some() {
                it.state = State::Ended;
            } else if !owes {
                it.state = it.broke.map_or(State::Ended, |_| State::Lost);
            }
        }
    }

    /// Takes everything from `session` that it was busy with.
    fn cut(&mut self, session: Uuid) -> Vec<Uuid> {
        let busy = |it: &Item| matches!(it.state, State::Waiting | State::Reading);
        let all = self.of(session, busy);
        for id in &all {
            self.items.get_mut(id).expect("listed").state = State::Reading;
        }
        if let Some(s) = self.sessions.get_mut(&session) {
            // What an idle one had said that it needs, it still does.
            s.needs &= !s.turn && !s.works;
            (s.turn, s.works, s.asks) = (false, false, false);
            s.sent.clear();
            if !all.is_empty() {
                s.last = all.clone();
                s.last_asked = all.iter().any(|id| self.items[id].ask.is_some());
            }
        }
        all
    }

    /// `session` stopped in the middle of `all`. Each request in it that this belongs to has stopped:
    /// the user is told at once, and of its end only when something else of it is open.
    fn breaks(&mut self, session: Uuid, all: &[Uuid], why: NoticeWhy, now: u64) {
        for id in all {
            if let Some(it) = self.items.get_mut(id).filter(|it| it.ask.is_none()) {
                (it.broke, it.broke_at) = (Some(why), now);
            }
        }
        self.release(session);
        let mut stopped = Vec::new();
        for id in self.of(session, |it| it.ask.is_some()) {
            let walk = self.walk(id);
            if !all.iter().any(|it| walk.seen.contains(it)) {
                continue;
            }
            stopped.push(id);
            if walk.open.is_empty() {
                self.items.remove(&id);
            }
        }
        if !stopped.is_empty() {
            self.drops_words(session, &stopped);
            self.say(session, What::Stopped(why), now);
        }
    }

    fn walk(&self, ask: Uuid) -> Walk {
        let mut walk = Walk::default();
        let home = self.items[&ask].session;
        // With each letter: when the same text was sent again.
        let mut left = vec![(
            0,
            LetterRef {
                letter: ask,
                host: None,
            },
        )];
        while let Some((again, to)) = left.pop() {
            if !walk.seen.insert(to.letter) {
                continue;
            }
            match to.host {
                None => self.visit(&mut walk, to.letter, home, again, &mut left),
                Some(host) => self.visit_away(&mut walk, to.letter, &host, again, &mut left),
            }
        }
        if walk.open.is_empty() {
            walk.open.append(&mut walk.pending);
        }
        let s = self.sessions.get(&home);
        walk.add(s);
        walk.worked.remove(&home);
        walk
    }

    fn visit(
        &self,
        walk: &mut Walk,
        id: Uuid,
        home: Uuid,
        again: u64,
        left: &mut Vec<(u64, LetterRef)>,
    ) {
        let Some(it) = self.items.get(&id) else {
            match self.coming.get(&id) {
                Some(0) => {}
                Some(_) => walk.open.push(NoticeSession::default()),
                None => walk
                    .lost
                    .push((NoticeSession::default(), NoticeWhy::Unchecked)),
            }
            return;
        };
        // One that came back goes on with what its sender does then.
        let back = it.by.is_some() && it.back.is_some();
        let open = matches!(it.state, State::Reserved | State::Waiting | State::Reading);
        if back {
            walk.pending.push(it.who());
        }
        if open {
            walk.open.push(it.who());
            walk.add(self.sessions.get(&it.session));
        }
        if it.state != State::Returned && it.session != home {
            walk.worked.insert(it.session);
        }
        if let (State::Lost, Some(why), false) = (it.state, it.broke, back) {
            if again <= it.broke_at {
                walk.lost.push((it.who(), why));
            }
        }
        if it.cut {
            walk.lost.push((it.who(), NoticeWhy::Unchecked));
        }
        for sent in &it.sent {
            let same = |other: &&Sent| sent.print.is_some() && other.print == sent.print;
            let again = it.sent.iter().filter(same).map(|same| same.at).max();
            left.push((again.unwrap_or(0), sent.to.clone()));
        }
    }

    fn visit_away(
        &self,
        walk: &mut Walk,
        id: Uuid,
        host: &str,
        again: u64,
        left: &mut Vec<(u64, LetterRef)>,
    ) {
        walk.away.entry(host.to_string()).or_default().push(id);
        let away = self.away.get(&id);
        let receipt = away.and_then(|it| it.receipt.as_ref());
        let who = away.map(|it| it.who(host)).unwrap_or_default();
        let state = receipt.map(|it| it.state);
        let open = [
            None,
            Some(ReceiptState::Waiting),
            Some(ReceiptState::Reading),
        ];
        let back = away.is_some_and(|it| it.back.is_some());
        if back || receipt.is_some_and(|it| it.pending) {
            walk.pending.push(who.clone());
        }
        if !back && open.contains(&state) {
            walk.open.push(who.clone());
            let heard = self.hosts.get(host).copied().unwrap_or(0);
            if walk.offline.as_ref().is_none_or(|(at, _)| heard < *at) {
                walk.offline = Some((heard, who.clone()));
            }
            if let Some(it) = away {
                walk.alive = walk.alive.max(it.alive);
                walk.needed = walk.needed.max(it.needed);
                walk.needs |= receipt.is_some_and(|it| it.needs_you);
            }
        }
        let Some(receipt) = receipt else {
            return;
        };
        if !matches!(state, Some(ReceiptState::Returned | ReceiptState::Unknown)) {
            let id = who.terminal.as_ref().map_or(id, |it| it.terminal);
            walk.worked.insert(id);
        }
        let lost = away.map_or(0, |it| it.lost);
        if state == Some(ReceiptState::Lost) && again <= lost && !back {
            let why = receipt.why.unwrap_or(NoticeWhy::Unchecked);
            walk.lost.push((who.clone(), why));
        }
        if receipt.cut {
            walk.lost.push((who, NoticeWhy::Unchecked));
        }
        left.extend(receipt.sent.iter().map(|to| (0, to.clone())));
    }
}

impl Session {
    fn needs_user(&self) -> bool {
        self.asks || (self.needs && !self.replied)
    }

    fn more_comes(&mut self) {
        self.said.iter_mut().for_each(|it| it.words.older = true);
    }
}

impl Walk {
    fn add(&mut self, s: Option<&Session>) {
        if let Some(s) = s {
            self.alive = self.alive.max(s.alive);
            self.needed = self.needed.max(s.needed);
            self.needs |= s.needs_user();
        }
    }

    fn pause(&self) -> u64 {
        match self.seen.len() {
            0 | 1 => PAUSE_ALONE,
            _ => PAUSE_TEAM,
        }
    }
}

impl Away {
    fn new(host: String, now: u64) -> Away {
        Away {
            host,
            to: None,
            flying: false,
            missed: false,
            receipt: None,
            alive: now,
            needed: 0,
            asked: 0,
            lost: 0,
            older: false,
            follow: None,
            by: None,
            queued: None,
            back: None,
            known: false,
        }
    }

    fn who(&self, host: &str) -> NoticeSession {
        let receipt = self.receipt.as_ref();
        let mut who = receipt
            .and_then(|it| it.session.clone())
            .unwrap_or_default();
        who.terminal = who.terminal.or_else(|| {
            Some(TerminalRef {
                host: Some(host.to_string()),
                terminal: self.to?,
            })
        });
        who
    }

    /// Whether its Host is asked for it also when no request leads to it: it may come back.
    fn is_watched(&self, now: u64) -> bool {
        let asks = self.follow.is_none() && !self.older && self.alive.max(self.asked) + KEPT > now;
        self.queued.is_some() && self.back.is_none() && self.open() && asks
    }

    /// What its sender knows is not lost.
    fn is_known(&mut self) {
        if let Some(it) = self.receipt.as_mut().filter(|_| self.known) {
            if it.state == ReceiptState::Lost {
                (it.state, it.why) = (ReceiptState::Returned, None);
            }
        }
    }

    fn open(&self) -> bool {
        let state = self.receipt.as_ref().map(|it| it.state);
        matches!(
            state,
            None | Some(ReceiptState::Waiting | ReceiptState::Reading)
        )
    }

    /// What became of it cannot be found out.
    fn unchecked(&mut self, now: u64) {
        let none = || Receipt::new(Uuid::nil(), ReceiptState::Lost);
        let it = self.receipt.get_or_insert_with(none);
        (it.state, it.why, it.needs_you) = (ReceiptState::Lost, Some(NoticeWhy::Unchecked), false);
        self.lost = now;
    }
}

impl Item {
    fn new(session: Uuid, print: Option<Print>, state: State, at: u64) -> Item {
        Item {
            session,
            order: 0,
            name: None,
            at,
            print,
            state,
            mid: false,
            passed: false,
            hooked: false,
            broke: None,
            broke_at: 0,
            sent: Vec::new(),
            cut: false,
            ask: None,
            asked: 0,
            from: None,
            by: None,
            back: None,
        }
    }

    fn who(&self) -> NoticeSession {
        NoticeSession {
            terminal: Some(TerminalRef::local(self.session)),
            name: self.name.clone(),
        }
    }

    fn add(&mut self, sent: Sent) {
        if self.sent.iter().any(|it| it.to.letter == sent.to.letter) {
            return;
        }
        match self.sent.len() < RECEIPT_SENT_MAX {
            true => self.sent.push(sent),
            false => self.cut = true,
        }
    }
}

/// Each of `open` once, without `session` itself.
fn others(open: &[NoticeSession], session: Uuid) -> Vec<NoticeSession> {
    let here = Some(TerminalRef::local(session));
    let mut all: Vec<NoticeSession> = Vec::new();
    for who in open.iter().filter(|who| who.terminal != here) {
        if !all.contains(who) {
            all.push(who.clone());
        }
    }
    all
}

/// What `now` names and `before` did not, when each list goes on from the one before or begins a
/// little later. Of lists that do not fit together (the agent began a new record) all that is not in
/// `before`. With `some`, a turn has read at least the last one.
fn news(before: &[Print], now: &[Print], some: bool) -> Vec<Print> {
    let most = before.len().min(now.len());
    let fits = |n: &usize| before[before.len() - n..] == now[..*n];
    let new: Vec<Print> = match (1..=most).rev().find(fits) {
        Some(n) => now[n..].to_vec(),
        None => {
            let new = now.iter().filter(|it| !before.contains(it));
            new.cloned().collect()
        }
    };
    match new.is_empty() && some {
        true => now.last().cloned().into_iter().collect(),
        false => new,
    }
}

#[cfg(test)]
#[path = "letters_properties.rs"]
mod properties;
