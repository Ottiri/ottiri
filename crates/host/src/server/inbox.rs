//! Messages from the user to Pi. Ottiri types a reply into Claude Code and Codex
//! (`super::replies`). Pi has an interface for it: the extension that Ottiri loads into it
//! (`pi_status.js`) keeps `ottirid inbox` running, which waits here for messages, hands each to
//! Pi and confirms it. Pi's own queue decides when its model reads it.
//!
//! Never late: a message waits only while the extension that was there when the user sent it
//! still looks. A new one (a relaunch, another session inside Pi) does not get it.
//!
//! Never twice: a message is handed out once. When the next look does not confirm it, nobody
//! knows whether Pi has it, and it ends `unconfirmed`.

use super::replies::{LEDGER_AGE, LEDGER_MAX};
use ottiri_protocol::agent_control::InboxMessage;
use ottiri_protocol::msg::{ReplyState, ReturnReason, SUBMIT_QUEUE_FULL, SUBMIT_QUEUE_MAX};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Pi listens when it looked this recently: it looks again every second while it waits.
const LISTENING: Duration = Duration::from_secs(15);
pub(crate) const NOT_LISTENING: &str =
    "this Pi session does not listen. Try again in a moment. If that does not help, relaunch it, with Pi 1.4 or newer";

struct Message {
    reply: Uuid,
    text: String,
    state: ReplyState,
    at: Instant,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Message>,
    /// The run of the Terminal that looked last, and when.
    looked: Option<(u64, Instant)>,
}

impl Queue {
    /// Give back what nobody came for in time.
    fn expire(&mut self, now: Instant) {
        let late = |m: &Message| now.saturating_duration_since(m.at) >= LISTENING;
        self.give_back(late, now);
    }

    fn give_back(&mut self, which: impl Fn(&Message) -> bool, now: Instant) -> Vec<Change> {
        let mut changes = Vec::new();
        for m in &mut self.messages {
            if m.state == ReplyState::Queued && which(m) {
                m.state = ReplyState::Returned {
                    reason: ReturnReason::NotReady,
                };
                m.at = now;
                changes.push((m.reply, m.state.clone()));
            }
        }
        changes
    }

    fn prune(&mut self, now: Instant) {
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
        text: String,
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
        let waiting = queue.messages.iter().filter(|m| !m.state.is_final());
        if waiting.count() >= SUBMIT_QUEUE_MAX {
            return Err(SUBMIT_QUEUE_FULL.into());
        }
        queue.messages.push_back(Message {
            reply,
            text,
            state: ReplyState::Queued,
            at: now,
        });
        Ok(ReplyState::Queued)
    }

    /// The extension of run `run` looks: `taken` are the messages Pi took since its last look,
    /// `fresh` says that it has just started. The messages for it now, and every state that
    /// changed.
    pub fn look(
        &self,
        terminal: Uuid,
        run: u64,
        taken: Option<&[Uuid]>,
        fresh: bool,
        now: Instant,
    ) -> (Vec<InboxMessage>, Vec<Change>) {
        let mut all = self.0.lock().unwrap();
        let queue = all.entry(terminal).or_default();
        queue.expire(now);
        let other = fresh || queue.looked.is_some_and(|(by, _)| by != run);
        queue.looked = Some((run, now));
        let mut changes = queue.give_back(|_| other, now);
        let mut out = Vec::new();
        for m in &mut queue.messages {
            // Only a new question confirms; one that goes on waiting hands out nothing twice.
            let next = match (&m.state, taken) {
                (ReplyState::Typing, Some(taken)) if taken.contains(&m.reply) => ReplyState::Sent,
                (ReplyState::Typing, Some(_)) => ReplyState::Unconfirmed,
                (ReplyState::Queued, _) => {
                    out.push(InboxMessage {
                        reply: m.reply,
                        text: std::mem::take(&mut m.text),
                    });
                    ReplyState::Typing
                }
                _ => continue,
            };
            m.state = next.clone();
            m.at = now;
            changes.push((m.reply, next));
        }
        (out, changes)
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

#[cfg(test)]
mod tests {
    use super::*;

    const T: Uuid = Uuid::from_u128(1);

    #[test]
    fn a_message_is_handed_out_once_and_confirmed() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        let (a, b) = (Uuid::from_u128(10), Uuid::from_u128(11));
        let send = |id, now| inbox.submit(T, 1, id, "hi".into(), now);
        assert_eq!(send(a, now), Err(NOT_LISTENING.into()));
        assert!(inbox.look(T, 1, Some(&[]), false, now).0.is_empty());
        assert_eq!(send(a, now), Ok(ReplyState::Queued));
        assert_eq!(send(b, now), Ok(ReplyState::Queued));
        assert_eq!(inbox.look(T, 1, None, false, now).0.len(), 2);
        // The same question goes on, and a repeated send types nothing new.
        assert!(inbox.look(T, 1, None, false, now).0.is_empty());
        assert_eq!(send(a, now), Ok(ReplyState::Typing));
        // Pi has it, so nobody can take it back and send it again.
        assert_eq!(inbox.cancel(T, a), Some(ReplyState::Typing));
        let (more, changes) = inbox.look(T, 1, Some(&[a]), false, now);
        assert!(more.is_empty());
        assert_eq!(
            changes,
            [(a, ReplyState::Sent), (b, ReplyState::Unconfirmed)]
        );
        assert_eq!(inbox.state(T, a, now), Some(ReplyState::Sent));
        assert_eq!(inbox.state(T, Uuid::from_u128(12), now), None);
    }

    #[test]
    fn only_the_run_that_listens_gets_messages() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        inbox.look(T, 1, Some(&[]), false, now);
        let id = Uuid::from_u128(10);
        assert!(inbox.submit(T, 2, id, "x".into(), now).is_err());
        let later = now + LISTENING;
        assert!(inbox.submit(T, 1, id, "x".into(), later).is_err());
        inbox.look(T, 2, Some(&[]), false, later);
        assert!(inbox.submit(T, 2, id, "x".into(), later).is_ok());
        let back = ReplyState::Returned {
            reason: ReturnReason::Cancelled,
        };
        assert_eq!(inbox.cancel(T, id), Some(back));
        assert!(inbox.look(T, 2, None, false, later).0.is_empty());
        inbox.closed(T);
        assert_eq!(inbox.state(T, id, now), None);
    }

    #[test]
    fn a_message_does_not_wait_for_another_run_or_session() {
        let (inbox, now) = (Inbox::default(), Instant::now());
        let send = |run, id: u128| inbox.submit(T, run, Uuid::from_u128(id), "x".into(), now);
        let state = |id: u128, now| inbox.state(T, Uuid::from_u128(id), now);
        let back = Some(ReplyState::Returned {
            reason: ReturnReason::NotReady,
        });
        inbox.look(T, 1, Some(&[]), true, now);
        send(1, 1).unwrap();
        // Another session in the same Pi, then a relaunch.
        let (out, changes) = inbox.look(T, 1, Some(&[]), true, now);
        assert!(out.is_empty() && changes.len() == 1);
        assert_eq!(state(1, now), back);
        send(1, 2).unwrap();
        assert!(inbox.look(T, 2, Some(&[]), false, now).0.is_empty());
        assert_eq!(state(2, now), back);
        // Pi hangs: the user hears of it soon, and nothing arrives hours later.
        send(2, 3).unwrap();
        assert_eq!(state(3, now), Some(ReplyState::Queued));
        assert_eq!(state(3, now + LISTENING), back);
        let later = now + LISTENING * 2;
        assert!(inbox.look(T, 2, Some(&[]), false, later).0.is_empty());
        // Also when nobody asked about the message meanwhile.
        let unasked = Uuid::from_u128(4);
        inbox.submit(T, 2, unasked, "x".into(), later).unwrap();
        let later = later + LISTENING;
        assert!(inbox.look(T, 2, None, false, later).0.is_empty());
        assert_eq!(state(4, later), back);
    }
}
