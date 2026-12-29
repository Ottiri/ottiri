//! Ending processes a previous `serve` left behind (it was SIGKILLed or crashed), before
//! their Terminals are relaunched, so an agent never runs twice.
//!
//! Nothing is signalled unless it is confirmed to be ours: a recorded pid alone may have been
//! reused by an unrelated process. When cleanup cannot establish that nothing of ours is left,
//! it reports [`Cleanup::Unresolved`] and the Terminal is not relaunched.

use ottiri_core::terminal::state::ProcIdentity;
use ottiri_platform::process;
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "orphans/unix.rs"]
mod system;
#[cfg(windows)]
#[path = "orphans/windows.rs"]
mod system;

pub(crate) use system::{end_leftovers, group_alive, hang_up_group, kill_group, Group, Session};

/// After SIGKILL, how long to wait for leftovers to disappear before giving up.
const KILL_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(20);

/// Kill each group in `groups` that still has a process at `at`, waiting until then while
/// any does: an orderly exit never leaves a hangup-ignoring member of a Terminal running once
/// the Daemon, and with it every kill timer, is gone.
pub(crate) fn escalate_groups(groups: &[Group], at: Instant) {
    loop {
        let left: Vec<&Group> = groups.iter().filter(|g| group_alive(g)).collect();
        if left.is_empty() {
            return;
        }
        if Instant::now() >= at {
            for g in left {
                kill_group(g);
            }
            return;
        }
        std::thread::sleep(POLL);
    }
}

/// Kill each group in `groups` that still has a process (a kill timer that ran out).
pub(crate) fn kill_remaining(groups: &[Group]) {
    for g in groups {
        if group_alive(g) {
            kill_group(g);
        }
    }
}

/// Hung-up groups whose kill is due at a given time, until their kill timer has run. A
/// Terminal closed by a Desktop leaves the list at once, but its timer may still be pending
/// when the Daemon exits; [`Escalations::drain`] fires those first.
#[derive(Default)]
pub(crate) struct Escalations {
    pending: std::sync::Mutex<std::collections::HashMap<u64, (Vec<Group>, Instant)>>,
    next: std::sync::atomic::AtomicU64,
}

impl Escalations {
    /// `groups` get killed at `at`; returns the entry for [`Escalations::done`].
    pub fn add(&self, groups: Vec<Group>, at: Instant) -> u64 {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.pending.lock().unwrap().insert(id, (groups, at));
        id
    }

    pub fn done(&self, id: u64) {
        self.pending.lock().unwrap().remove(&id);
    }

    /// Escalate every pending entry now, each when it is due but no later than `deadline`.
    pub fn drain(&self, deadline: Instant) {
        let mut all: Vec<(Vec<Group>, Instant)> = self
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, v)| v)
            .collect();
        all.sort_by_key(|(_, at)| *at);
        for (groups, at) in all {
            escalate_groups(&groups, at.min(deadline));
        }
    }
}

/// The outcome of ending a Terminal's leftovers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleanup {
    /// Nothing of the Terminal's previous run is alive (or it never was).
    Empty,
    /// Something may still be running and could not be ended or confirmed: relaunching
    /// would risk a second instance of the agent.
    Unresolved,
}

/// A process's start time, to tell a reused pid from the original. `None` if the process does not exist (or is a zombie).
pub(crate) fn start_time(pid: i32) -> Option<u64> {
    process::start(pid)
}

/// The identity of `pid` right now.
#[cfg(unix)]
pub(crate) fn identity(pid: i32) -> ProcIdentity {
    ProcIdentity {
        pid,
        start_time: start_time(pid),
    }
}

/// `who` is still the very process that was recorded.
fn confirmed(who: &ProcIdentity) -> bool {
    who.pid > 1 && who.start_time.is_some() && start_time(who.pid) == who.start_time
}

/// `work` on every item at the same time, the results in their order. What gets no thread is
/// done here.
pub(crate) fn side_by_side<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    std::thread::scope(|scope| {
        let work = &work;
        let started: Vec<_> = items
            .iter()
            .map(|item| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || work(item))
                    .map_err(|_| item)
            })
            .collect();
        started
            .into_iter()
            .map(|one| match one {
                Ok(thread) => thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(item) => work(item),
            })
            .collect()
    })
}
