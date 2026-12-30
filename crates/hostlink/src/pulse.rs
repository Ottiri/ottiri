//! Whether a connection that says nothing is still there. A shell can be silent for hours, so
//! silence is judged only after a question: every Host answers one, and any byte that arrives
//! counts as the answer. First the connection counts as interrupted, which changes only what is
//! shown; it is given up a little later.

use std::time::{Duration, Instant};

/// A watched connection is asked after this much silence.
pub(crate) const ASK_AFTER: Duration = Duration::from_secs(1);
/// The same through the Relay, where a question wakes the Relay's store. Whether the Relay itself
/// answers is asked every [`ASK_AFTER`] there too: that is free.
pub(crate) const ASK_FAR_AFTER: Duration = Duration::from_secs(60);
/// No answer for this long: interrupted.
pub(crate) const INTERRUPTED: Duration = Duration::from_secs(2);
/// No answer for this long: given up, and dialed again.
pub(crate) const GONE: Duration = Duration::from_secs(7);
/// The same after a change of network or a sleep.
pub(crate) const GONE_AFTER_A_CHANGE: Duration = Duration::from_secs(3);
/// Bytes a second of a slow line: an answer waits behind what was sent before the question.
const SLOW: u64 = 32 * 1024;
/// Nobody looked for this long: this computer stood still, not the connection.
const STOOD_STILL: Duration = Duration::from_secs(1);

/// What went over a link lately.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Traffic {
    /// Something arrived.
    pub heard: Instant,
    /// The first that a person typed since then.
    pub typed: Option<Instant>,
    /// A slow line has carried everything that was sent.
    pub busy_until: Instant,
    /// Bytes sent so far.
    pub total: u64,
}

impl Traffic {
    pub fn new(now: Instant) -> Self {
        Self {
            heard: now,
            typed: None,
            busy_until: now,
            total: 0,
        }
    }

    pub fn sent(&mut self, bytes: usize, now: Instant) {
        self.busy_until = self.busy_until.max(now) + takes(bytes as u64);
        self.total += bytes as u64;
    }

    pub fn typed(&mut self, now: Instant) {
        if self.typed.is_none_or(|typed| typed <= self.heard) {
            self.typed = Some(now);
        }
    }

    /// The question that was sent after `before` bytes is answered: they have all arrived.
    pub fn answered(&mut self, before: u64, now: Instant) {
        self.busy_until = self.busy_until.min(now + takes(self.total - before));
    }
}

fn takes(bytes: u64) -> Duration {
    Duration::from_micros(bytes * 1_000_000 / SLOW)
}

/// How closely a connection is watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Watch {
    /// Nobody looks at it.
    No,
    Near,
    /// Through the Relay.
    Far,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sign {
    Alive,
    Interrupted,
    Gone,
}

#[derive(Debug, Default)]
pub(crate) struct Pulse {
    asked: Option<Instant>,
    /// Since when the answer is due: the question waits behind what was sent before it. What is
    /// sent later delays nothing.
    due: Option<Instant>,
    last: Option<Instant>,
    /// The network changed, or the computer slept: no waiting for a silence.
    changed: bool,
    /// It was called interrupted, and only an answer ends that: a new question does not.
    interrupted: bool,
    looked: Option<Instant>,
}

impl Pulse {
    /// The network changed: ask now.
    pub fn check(&mut self) {
        // A second change does not give a dead connection more time.
        if !self.changed {
            (self.changed, self.asked) = (true, None);
        }
    }

    /// Whether to ask now, and how it stands. `relay`: how long an answer of the Relay is overdue.
    /// `full`: other Hosts fill the connection that this one shares with them.
    pub fn look(
        &mut self,
        now: Instant,
        traffic: Traffic,
        watch: Watch,
        relay: Option<Duration>,
        full: bool,
    ) -> (bool, Sign) {
        let stood_still = self.looked.is_some_and(|at| now - at > STOOD_STILL);
        self.looked = Some(now);
        if self.asked.is_some_and(|asked| traffic.heard > asked) {
            (self.changed, self.asked) = (false, None);
        }
        if stood_still {
            self.asked = self.asked.map(|_| now);
            self.due = self.due.map(|due| due.max(now));
        }
        let silent = |since: Instant| now.saturating_duration_since(since);
        let mut ask = false;
        if self.asked.is_none() {
            let unseen = traffic
                .typed
                .filter(|typed| *typed > traffic.heard && silent(*typed) >= ASK_AFTER);
            // While much is on its way, a question tells what of it has arrived.
            let much = traffic.busy_until > now + ASK_AFTER
                && self.last.is_none_or(|last| silent(last) >= ASK_AFTER);
            ask = self.changed
                || much && watch != Watch::No
                || match watch {
                    Watch::No => false,
                    Watch::Near => silent(traffic.heard) >= ASK_AFTER,
                    Watch::Far => unseen.is_some() || silent(traffic.heard) >= ASK_FAR_AFTER,
                };
            self.asked = ask.then_some(now);
            self.last = self.asked.or(self.last);
            self.due = ask.then(|| now.max(traffic.busy_until));
        }
        if full {
            self.due = self.due.map(|due| due.max(now));
        }
        let waited = self.due.map_or(Duration::ZERO, silent);
        let relay = relay.filter(|_| !stood_still).unwrap_or_default();
        let gone = if self.changed {
            GONE_AFTER_A_CHANGE
        } else {
            GONE
        };
        let sign = match waited.max(relay) {
            it if it >= gone => Sign::Gone,
            it if it >= INTERRUPTED => Sign::Interrupted,
            _ if self.interrupted && (self.asked.is_some() || stood_still) => Sign::Interrupted,
            _ => Sign::Alive,
        };
        self.interrupted = sign != Sign::Alive;
        (ask, sign)
    }
}

#[cfg(test)]
#[path = "pulse_properties.rs"]
mod properties;
