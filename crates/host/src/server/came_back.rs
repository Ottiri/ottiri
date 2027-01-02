//! Tells an agent that a message of its came back after it had waited (ADR-0021). `ottiri_send` said
//! `queued`, so its sender goes on with its work and would wait for an answer that never comes. The
//! Host of the sender tells it, as soon as its input is free. What the sender learned by itself, with
//! `ottiri_wait`, is not told again.

use super::letters::From;
use super::registry::{now_ms, Daemon};
use super::team_notes::{deliver, End};
use ottiri_core::letters::Back;
use ottiri_protocol::agent_control::NOTE;
use ottiri_protocol::msg::{ReplyState, ReturnReason};
use std::collections::HashSet;
use std::sync::{Arc, PoisonError, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A sender that waits for its message hears it by then.
const SETTLES: Duration = Duration::from_secs(2);
/// How often a sender that cannot be told is tried again, and for how long.
const AGAIN: Duration = Duration::from_secs(20);
const GIVES_UP: Duration = Duration::from_secs(600);
/// How often the messages that wait for a Pi are looked after: one that hangs never asks for them.
const LOOKS: u64 = 10_000;

/// Begins to tell everyone who is to be told. When to look again, though nothing happens.
pub(crate) fn look(d: &Arc<Daemon>) -> Option<u64> {
    let held = d.letters.held();
    for (session, reply) in &held {
        match d.inbox.state(*session, *reply, Instant::now()) {
            Some(state @ ReplyState::Returned { .. }) => d.letters.settled(*reply, &state),
            _ => continue,
        }
    }
    let new: Vec<Uuid> = {
        let mut st = d.letters.lock();
        let by: HashSet<Uuid> = st.book.backs().into_iter().map(|it| it.by).collect();
        by.into_iter().filter(|by| st.telling.insert(*by)).collect()
    };
    for by in new {
        let weak = Arc::downgrade(d);
        let work = move || {
            tell(&weak, by);
            if let Some(d) = weak.upgrade() {
                d.letters.lock().telling.remove(&by);
                // What came back since the last look.
                d.letters.look();
            }
        };
        let name = "came-back".to_owned();
        if std::thread::Builder::new().name(name).spawn(work).is_err() {
            d.letters.lock().telling.remove(&by);
        }
    }
    (!held.is_empty()).then(|| now_ms() + LOOKS)
}

fn backs(d: &Daemon, by: Uuid) -> Vec<Back> {
    let mut all = d.letters.lock().book.backs();
    all.retain(|it| it.by == by);
    all
}

/// Tells `by` of all that came back, until there is no more.
fn tell(weak: &Weak<Daemon>, by: Uuid) {
    let began = Instant::now();
    let mut pause = SETTLES;
    loop {
        let until = Instant::now() + pause;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(200));
            if weak.strong_count() == 0 {
                return;
            }
        }
        let Some(d) = weak.upgrade() else { return };
        let all = backs(&d, by);
        if all.is_empty() {
            return;
        }
        let letters: Vec<Uuid> = all.iter().map(|it| it.letter).collect();
        let to = {
            let reg = d.reg.lock().unwrap_or_else(PoisonError::into_inner);
            reg.terminals.get(&by).cloned()
        };
        let end = match &to {
            // It is closed.
            None => End::Never,
            Some(t) if t.is_exited() => End::Failed,
            Some(t) => {
                let text = text(&d, &all);
                let still = |d: &Arc<Daemon>| {
                    let now = backs(d, by);
                    letters
                        .iter()
                        .all(|id| now.iter().any(|it| it.letter == *id))
                };
                deliver(d.clone(), From::Back(letters.clone()), t, text, &still)
            }
        };
        match end {
            End::Done => {
                d.letters.with(|st, _| {
                    letters.iter().for_each(|id| st.book.returned(*id));
                });
                pause = Duration::ZERO;
            }
            // It knows one of them by now, or runs again.
            End::Old if began.elapsed() < GIVES_UP => pause = Duration::from_secs(1),
            End::Failed if began.elapsed() < GIVES_UP => pause = AGAIN,
            _ => {
                return d.letters.with(|st, _| {
                    letters.iter().for_each(|id| st.book.back_unheard(*id));
                });
            }
        }
    }
}

fn text(d: &Arc<Daemon>, all: &[Back]) -> String {
    let mut text = NOTE.to_string();
    for it in all {
        let (who, here) = whom(d, it);
        let held_up = here.and_then(|id| d.replies.held_up(id, it.reply));
        let why = held_up
            .filter(|_| it.why == ReturnReason::NotReady)
            .unwrap_or_else(|| words(it.why));
        text += &format!(
            "Your message {} to {who} came back. Nothing was typed there: {why}.\n",
            it.reply
        );
    }
    text + "Nobody works on it. Look with ottiri_terminals how it stands there, and send it again if it \
            is still needed."
}

/// The one that a message was for, as its sender can name it, and its id when it is on this Host.
fn whom(d: &Daemon, back: &Back) -> (String, Option<Uuid>) {
    let Some(to) = &back.who.terminal else {
        return ("a session on another computer".into(), None);
    };
    let here = to.host.is_none().then_some(to.terminal);
    let listed = here.and_then(|id| {
        let reg = d.reg.lock().unwrap_or_else(PoisonError::into_inner);
        reg.terminals.get(&id).cloned()
    });
    let name = listed.and_then(|t| super::rights_ops::tab_name(&t.record().1));
    let name = name.or_else(|| back.who.name.clone());
    let id = match &to.host {
        Some(host) => format!("{host}:{}", to.terminal),
        None => to.terminal.to_string(),
    };
    let who = match name.map(|it| super::peer_ops::clean_name(&it)) {
        Some(name) if !name.trim().is_empty() => format!("\"{name}\" ({id})"),
        _ => id,
    };
    (who, here)
}

fn words(why: ReturnReason) -> &'static str {
    match why {
        ReturnReason::NeedsYou => {
            "the agent there asks the user something, who has to answer first"
        }
        ReturnReason::Ended => "that session has ended",
        ReturnReason::Expired => "it had waited too long for a free input box",
        ReturnReason::NotReady => "its input box did not become free",
        ReturnReason::Cancelled => "it was taken back before its turn",
        ReturnReason::Stopping => "Ottiri was started again there while it waited",
        ReturnReason::Stuck => "the Terminal there takes no input",
        ReturnReason::Other => "Ottiri there could not type it",
    }
}
