//! What a person types while the connection to a Host is gone for a moment: it is kept, and sent
//! when the same session is back ([`Typing`], for a Desktop and a Mobile).
//!
//! Every piece of input of one view has a number ([`Stroke`], capability [`crate::cap::TYPED`]),
//! and the Host takes each number once. After the connection was replaced the view asks
//! ([`crate::msg::ClientMsg::TermTyped`]) which was the last that arrived, and sends what came
//! after it: nothing is lost with the old connection and nothing comes twice. Without the
//! capability only what was certainly never sent goes out.
//!
//! All or nothing: after more than [`KEPT_MS`], in another run of the session, or with a question
//! on the screen that was not there when the person typed, nothing of it is sent, and they are told.

use crate::msg::{AgentStatus, TerminalInfo};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use uuid::Uuid;

/// The longest outage whose typing is sent afterwards.
pub const KEPT_MS: u64 = 5_000;
/// Nothing older is sent. An outage is noticed after up to three seconds, and what was typed
/// until then went into the dead connection. The return takes its time too.
const FRESH_MS: u64 = KEPT_MS + 4_000;
/// What was sent this long before an outage was noticed had arrived before it began.
const BEFORE_MS: u64 = 4_000;
/// Kept and unconfirmed text together.
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// How many views a Host remembers per Terminal.
const MAX_WRITERS: usize = 64;

/// The number of one piece of input, counted from 1 by the view `writer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stroke {
    pub writer: Uuid,
    pub n: u64,
}

/// What the keys of a person would reach.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Seen {
    /// The process of the session; `None` when it has ended.
    #[serde(default)]
    pub run: Option<u32>,
    /// The question that is open.
    #[serde(default)]
    pub asks: Option<Question>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Question {
    /// [`crate::msg::PermissionPrompt::id`]
    Prompt(u64),
    /// One that the Host cannot read, by the time of the status.
    Status(u64),
}

impl Seen {
    pub fn of(info: &TerminalInfo) -> Self {
        let status = || match info.agent_status {
            Some(AgentStatus::NeedsYou) => {
                Some(Question::Status(info.status_at_ms.unwrap_or_default()))
            }
            _ => None,
        };
        Self {
            run: info.pid.filter(|_| info.exit_code.is_none()),
            asks: (info.permission_prompt.as_ref())
                .map(|it| Question::Prompt(it.id))
                .or_else(status),
        }
    }
}

/// The answer to [`crate::msg::ClientMsg::TermTyped`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Arrived {
    /// The last number of this writer that the session got; 0: none.
    pub last: u64,
    pub seen: Seen,
}

/// The Host's side: the last number of each view of one Terminal, and the connection that it uses.
/// Connections are counted, so an older one that still brings something has a smaller name. What it
/// brings is not taken any more: the view has sent it again, or told the person that it is lost.
#[derive(Debug, Default, Clone)]
pub struct Writers(VecDeque<(Uuid, u64, u64)>);

impl Writers {
    pub fn last(&self, writer: Uuid) -> u64 {
        let found = self.0.iter().find(|it| it.0 == writer);
        found.map_or(0, |it| it.1)
    }

    /// Whether `stroke`, which came over the connection `on`, is still to be written.
    pub fn is_new(&self, stroke: Stroke, on: u64) -> bool {
        let found = self.0.iter().find(|it| it.0 == stroke.writer);
        found.is_none_or(|it| stroke.n > it.1 && on >= it.2)
    }

    pub fn wrote(&mut self, stroke: Stroke, on: u64) {
        self.put(stroke.writer, stroke.n, on);
    }

    /// `writer` asks over the connection `on` what its last number is, and goes on there.
    pub fn asks(&mut self, writer: Uuid, on: u64) -> u64 {
        let last = self.last(writer);
        self.put(writer, last, on);
        last
    }

    fn put(&mut self, writer: Uuid, last: u64, on: u64) {
        self.0.retain(|it| it.0 != writer);
        self.0.push_back((writer, last, on));
        if self.0.len() > MAX_WRITERS {
            self.0.pop_front();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub n: u64,
    pub text: String,
    /// It goes on with what the piece before it began, as the rest of a paste does.
    rest: bool,
    /// It was refused after it was sent, so the session certainly did not get it.
    back: bool,
    at: u64,
    seen: Seen,
}

/// The way to the Host as the view knows it now. `C` tells one connection from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line<C> {
    /// The connection that takes input now, once the screen of the session came over it.
    pub open: Option<C>,
    /// The last outage, in the clock of `now`: since when, and until when if it is over.
    pub away: Option<(u64, Option<u64>)>,
}

impl<C> Line<C> {
    /// The outage, unless it was over before `at`.
    fn since(&self, at: u64) -> Option<(u64, Option<u64>)> {
        self.away.filter(|it| it.1.is_none_or(|back| back >= at))
    }

    /// How long the outage was, for what was typed at `at`.
    fn outage(&self, at: u64, now: u64) -> u64 {
        self.since(at)
            .map_or(0, |(since, back)| back.unwrap_or(now).saturating_sub(since))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    TooLong,
    /// The session ended, or runs anew.
    OtherRun,
    /// A question is open that was not there.
    Asks,
}

/// What a view has to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step<C> {
    Nothing,
    /// Look again in a moment.
    Wait,
    /// Ask the Host over this connection, and hand over the answer with [`Typing::answer`].
    Ask(C),
    /// Send this piece over this connection, and say with [`Typing::sent`] that it is on its way.
    Send(C, Piece),
    /// Tell the person that what they typed was not sent, or not all of it.
    Lost(Why, bool),
}

/// What one view typed into one session, in its order.
#[derive(Debug)]
pub struct Typing<C> {
    pub writer: Uuid,
    next: u64,
    /// The connection that took the last piece.
    on: Option<C>,
    /// What it took lately. It may be lost with it.
    unsure: VecDeque<Piece>,
    kept: VecDeque<Piece>,
    /// Something was held back, and the Host was not asked since.
    held: bool,
    /// Something that was sent came back, so the connection does not tell what arrived.
    doubt: bool,
    /// This connection's answer is there.
    asked: Option<C>,
    /// Told that it was not sent. Until the outage is over nothing more is kept.
    gave_up: Option<(Why, bool)>,
}

impl<C: Copy + PartialEq> Default for Typing<C> {
    fn default() -> Self {
        Self {
            writer: Uuid::new_v4(),
            next: 1,
            on: None,
            unsure: VecDeque::new(),
            kept: VecDeque::new(),
            held: false,
            doubt: false,
            asked: None,
            gave_up: None,
        }
    }
}

impl<C: Copy + PartialEq> Typing<C> {
    /// Take what was typed on the screen `seen`, in pieces of the size that the connection likes.
    /// `false`: it is not kept and will not be sent.
    pub fn add<'a>(
        &mut self,
        pieces: impl Iterator<Item = &'a str>,
        now: u64,
        seen: Seen,
        line: Line<C>,
    ) -> bool {
        let pieces: Vec<_> = pieces.collect();
        let held: usize = self
            .unsure
            .iter()
            .chain(&self.kept)
            .map(|it| it.text.len())
            .sum();
        let more: usize = pieces.iter().map(|it| it.len()).sum();
        let long = line.open.is_none() && line.outage(now, now) > KEPT_MS;
        if self.gave_up.is_some() || long || (self.holds() && held + more > MAX_BYTES) {
            return false;
        }
        for (index, text) in pieces.into_iter().enumerate() {
            self.kept.push_back(Piece {
                n: self.next,
                text: text.to_owned(),
                rest: index > 0,
                back: false,
                at: now,
                seen,
            });
            self.next += 1;
        }
        true
    }

    /// Whether something typed waits here.
    pub fn holds(&self) -> bool {
        !self.kept.is_empty()
    }

    /// Whether [`Self::step`] has to be called again without anything new being typed.
    pub fn busy(&self, line: Line<C>) -> bool {
        self.holds() || self.gave_up.is_some() || (!self.unsure.is_empty() && !self.sure(line))
    }

    /// What was sent last went over the connection of now, and nothing of it came back.
    fn sure(&self, line: Line<C>) -> bool {
        self.on == line.open && !self.doubt
    }

    pub fn step(&mut self, now: u64, line: Line<C>) -> Step<C> {
        if let Some((why, part)) = self.gave_up {
            let Some(open) = line.open else {
                return Step::Wait;
            };
            self.gave_up = None;
            self.unsure.clear();
            self.doubt = false;
            self.on = Some(open);
            // The new screen has wiped the words.
            return Step::Lost(why, part);
        }
        // Long arrived, if the connection is still the same.
        if self.sure(line) {
            while (self.unsure.front()).is_some_and(|it| now.saturating_sub(it.at) > FRESH_MS) {
                self.unsure.pop_front();
            }
        }
        if !self.holds() && (self.unsure.is_empty() || self.sure(line)) {
            self.held = false;
            return Step::Nothing;
        }
        let Some(open) = line.open else {
            self.held = true;
            return if !self.holds() || !self.late(now, line) {
                Step::Wait
            } else {
                self.give_up(Why::TooLong, false)
            };
        };
        // On a new connection also with nothing at stake: what is open there may be unseen yet.
        let new = self.on.is_some() && !self.sure(line);
        if (self.held || new) && self.asked != Some(open) {
            return Step::Ask(open);
        }
        if self.held && self.late(now, line) {
            return self.give_up(Why::TooLong, true);
        }
        match self.kept.front() {
            Some(piece) => Step::Send(open, piece.clone()),
            None => Step::Nothing,
        }
    }

    /// The Host's answer over `open`. `last` is `None` when it does not know the numbers.
    pub fn answer(
        &mut self,
        now: u64,
        open: C,
        last: Option<u64>,
        seen: Seen,
        line: Line<C>,
    ) -> Step<C> {
        if line.open != Some(open) {
            return Step::Wait;
        }
        let replaced = !self.sure(line);
        self.doubt = false;
        let mut unsure = std::mem::take(&mut self.unsure);
        // What was typed after it is there without it.
        let gap = match last {
            Some(last) => unsure.iter().any(|it| it.back && it.n < last),
            None => unsure.iter().skip_while(|it| !it.back).any(|it| !it.back),
        };
        // Sent so long before the outage, it is there, also when the Host was started again since.
        unsure.retain(|it| {
            let since = line.since(it.at).map_or(now, |it| it.0);
            it.back || it.at + BEFORE_MS >= since
        });
        unsure.retain(|it| last.map_or(it.back, |last| it.n > last));
        unsure.iter_mut().for_each(|it| it.back = false);
        if replaced {
            // They go first.
            unsure.append(&mut self.kept);
            self.kept = unsure;
        } else {
            self.unsure = unsure;
        }
        (self.asked, self.held) = (Some(open), true);
        if !self.holds() {
            self.on = Some(open);
            (self.held, self.asked) = (false, None);
            return if gap {
                Step::Lost(Why::TooLong, true)
            } else {
                Step::Nothing
            };
        }
        let run = |it: &Piece| it.seen.run.is_none() || it.seen.run == seen.run;
        let other = seen.run.is_none() || !self.kept.iter().all(run);
        let asks = seen.asks.is_some() && self.kept.iter().any(|it| it.seen.asks != seen.asks);
        match () {
            _ if gap => {
                self.give_up(Why::TooLong, true);
                Step::Lost(Why::TooLong, true)
            }
            _ if other => self.give_up(Why::OtherRun, true),
            _ if self.late(now, line) => self.give_up(Why::TooLong, true),
            _ if asks => self.give_up(Why::Asks, true),
            _ => self.step(now, line),
        }
    }

    /// The first piece is on its way over `open`.
    pub fn sent(&mut self, open: C) {
        if self.on != Some(open) {
            self.unsure.clear();
        }
        self.on = Some(open);
        self.unsure.extend(self.kept.pop_front());
        if !self.holds() {
            (self.held, self.asked) = (false, None);
        }
    }

    /// Piece `n` was refused after [`Self::sent`]. `certain`: the session did not get it.
    pub fn came_back(&mut self, n: u64, certain: bool) {
        if let Some(piece) = self.unsure.iter_mut().find(|it| it.n == n) {
            piece.back |= certain;
            (self.doubt, self.asked) = (true, None);
        }
    }

    /// Nothing that waits will ever be taken.
    pub fn forget(&mut self) {
        self.kept.clear();
        self.unsure.clear();
        self.doubt = false;
        (self.held, self.asked) = (false, None);
    }

    fn late(&self, now: u64, line: Line<C>) -> bool {
        self.kept.front().is_some_and(|it| {
            line.outage(it.at, now) > KEPT_MS || now.saturating_sub(it.at) > FRESH_MS
        })
    }

    fn give_up(&mut self, why: Why, back: bool) -> Step<C> {
        let part = self.kept.front().is_some_and(|it| it.rest);
        self.kept.clear();
        (self.held, self.asked) = (false, None);
        if !back {
            self.gave_up = Some((why, part));
        }
        Step::Lost(why, part)
    }
}

#[cfg(test)]
#[path = "typing_properties.rs"]
mod properties;
