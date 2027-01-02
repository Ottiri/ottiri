//! Tells a running agent that its role changed ([`ottiri_protocol::roles`]). One that starts reads
//! its role in the introduction of the MCP server (`crate::mcp::team`); nothing there reaches an
//! agent that runs already, so this types a line for it, as soon as its input is free.

use super::inbox::Letter;
use super::letters::From;
use super::registry::Daemon;
use super::terminal::{self, Terminal};
use ottiri_protocol::agent_control::NOTE;
use ottiri_protocol::msg::{ReplyState, ReturnReason};
use ottiri_protocol::roles::{Role, MANAGER};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A person who tries out roles, or corrects what they wrote, is waited for.
const SETTLES: Duration = Duration::from_secs(1);
/// How often a line that waits for a free input is looked after.
const LOOK: Duration = Duration::from_secs(2);

/// What an agent knows about its role.
#[derive(Default)]
pub(crate) enum Told {
    /// It is just starting: its introduction says it.
    #[default]
    Starting,
    Knows(Option<Role>),
    /// A line is on its way; it knew this before.
    Telling(Option<Role>),
}

/// The role that `t` has is `role` now. Whether a line has to go out: [`tell`] sends it.
pub(crate) fn changed(told: &mut Told, role: &Option<Role>) -> bool {
    match std::mem::take(told) {
        Told::Starting => *told = Told::Knows(role.clone()),
        Told::Knows(known) if known != *role => {
            *told = Told::Telling(known);
            return true;
        }
        same => *told = same,
    }
    false
}

pub(crate) fn tell(d: Weak<Daemon>, id: Uuid, run: u64) {
    let work = move || {
        std::thread::sleep(SETTLES);
        let Some(d) = d.upgrade() else { return };
        let Some(t) = listed(&d, id, run) else { return };
        let role = d.projects.role(&t);
        let known = t.told(|told| match told {
            Told::Telling(known) => known.clone(),
            Told::Starting | Told::Knows(_) => None,
        });
        let weak = Arc::downgrade(&d);
        let end = match role == known {
            true => End::Done,
            false => {
                let still = |d: &Arc<Daemon>| d.projects.role(&t) == role;
                deliver(d, From::Nobody, &t, line(role.as_ref()), &still)
            }
        };
        let knows = if matches!(end, End::Done | End::Never) {
            role
        } else {
            known
        };
        t.told(|told| *told = Told::Knows(knows));
        // What changed while this waited. One that did not arrive goes with the next change of
        // anything in the list.
        if let Some(d) = weak.upgrade().filter(|_| end != End::Failed) {
            d.projects
                .teams(&d, &d.reg.lock().unwrap_or_else(|e| e.into_inner()));
        }
    };
    let name = "role-note".to_owned();
    _ = std::thread::Builder::new().name(name).spawn(work);
}

fn listed(d: &Daemon, id: Uuid, run: u64) -> Option<Arc<Terminal>> {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let t = reg.terminals.get(&id).filter(|t| t.run == run);
    t.filter(|t| !t.is_exited()).cloned()
}

fn line(role: Option<&Role>) -> String {
    match role {
        Some(Role { id, name, purpose }) => {
            let can = match id == MANAGER {
                true => format!("\n{}", crate::mcp::team::MANAGER),
                false => String::new(),
            };
            format!(
                "{NOTE}Your role is {name} now. {purpose}{can}\nThis is for your information: go \
                 on with what you were doing, or wait for work. ottiri_whoami shows your role and \
                 your project, ottiri_terminals your team."
            )
        }
        None => format!(
            "{NOTE}You have no role now. This is for your information: go on with what you \
                 were doing."
        ),
    }
}

#[derive(PartialEq)]
pub(crate) enum End {
    Done,
    /// Ottiri cannot write to this agent.
    Never,
    /// Taken back: the role is another one by now, or the agent was started again.
    Old,
    Failed,
}

/// Waits as long as the agent works. `from`: whose work the line is about.
/// `still`: whether the line still says what is so.
pub(crate) fn deliver(
    d: Arc<Daemon>,
    from: From,
    t: &Arc<Terminal>,
    text: String,
    still: &dyn Fn(&Arc<Daemon>) -> bool,
) -> End {
    let reply = Uuid::new_v4();
    let letters = d.letters.clone();
    letters.reserve(&d, reply, from, t.id, d.attribution.print(&text));
    let end = give(d, t, reply, text, still);
    if end != End::Done {
        letters.returned(reply);
    }
    end
}

fn give(
    d: Arc<Daemon>,
    t: &Arc<Terminal>,
    reply: Uuid,
    text: String,
    still: &dyn Fn(&Arc<Daemon>) -> bool,
) -> End {
    let spec = t.spec();
    if ottiri_core::chat::inbox_agent(&spec).is_some() {
        let taken = d
            .inbox
            .submit(t.id, t.run, reply, Letter::text(text), Instant::now());
        d.agent_ops.waits.notify();
        let Ok(mut state) = taken else {
            return End::Failed;
        };
        let weak = Arc::downgrade(&d);
        drop(d);
        while !state.is_final() {
            std::thread::sleep(LOOK);
            let Some(d) = weak.upgrade() else {
                return End::Done;
            };
            let old = listed(&d, t.id, t.run).is_none() || !still(&d);
            let now = match old {
                true => d.inbox.cancel(t.id, reply),
                false => d.inbox.state(t.id, reply, Instant::now()),
            };
            match now {
                Some(now) => state = now,
                None => return End::Failed,
            }
            if old && matches!(state, ReplyState::Returned { .. }) {
                return End::Old;
            }
        }
        return match state {
            ReplyState::Returned { .. } => End::Failed,
            _ => End::Done,
        };
    }
    let Some(agent) = ottiri_core::chat::chat_agent(&spec) else {
        return End::Never;
    };
    let payload = || {
        Ok(super::replies::Payload {
            typing: terminal::Typing::reply(&[], Some(&text)),
            handled: None,
            hold: None,
            expect: super::replies::Expect::of(Some(&text), 0, Some(agent)),
        })
    };
    let (tx, admitted) = std::sync::mpsc::channel();
    let mobile = super::role::sees(super::role::Role::Mobile, &spec);
    d.replies.submit(&d, t, reply, mobile, payload, move |it| {
        _ = tx.send(it);
    });
    let Ok(Ok(mut state)) = admitted.recv() else {
        return End::Failed;
    };
    // Not held while this waits: the Host could not end.
    let weak = Arc::downgrade(&d);
    drop(d);
    let taken_back = ReplyState::Returned {
        reason: ReturnReason::Cancelled,
    };
    while !state.is_final() {
        std::thread::sleep(LOOK);
        let Some(d) = weak.upgrade() else {
            return End::Done;
        };
        if (listed(&d, t.id, t.run).is_none() || !still(&d))
            && d.replies.cancel(t.id, reply) == taken_back
        {
            return End::Old;
        }
        match d.replies.known(t.id, reply) {
            Some(now) => state = now,
            None => return End::Failed,
        }
    }
    match state {
        ReplyState::Returned { .. } => End::Failed,
        _ => End::Done,
    }
}
