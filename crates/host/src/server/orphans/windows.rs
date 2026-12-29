use super::{confirmed, Cleanup, KILL_WAIT, POLL};
use ottiri_core::terminal::state::{Leader, ProcIdentity};
use ottiri_platform::job::Job;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What a hung-up Terminal's escalation ends: the Job with everything that it started.
pub(crate) type Group = Arc<Job>;

/// Whether anything of `g` still runs.
pub(crate) fn group_alive(g: &Group) -> bool {
    g.active_processes().is_ok_and(|left| left > 0)
}

/// End all of `g` now.
pub(crate) fn kill_group(g: &Group) {
    let _ = g.terminate(1);
}

/// The programs hear it from their console, which closes.
pub(crate) fn hang_up_group(_: &Group) {}

/// Wait for the end of a Terminal's previous process tree. The system ends it with the Host
/// that held its Job, but takes a moment for that.
pub(crate) fn end_leftovers(leader: &Leader, _: &uuid::Uuid, grace: Duration) -> Cleanup {
    let lead = ProcIdentity {
        pid: leader.pid as i32,
        start_time: leader.start_time,
    };
    let until = Instant::now() + grace + KILL_WAIT;
    while confirmed(&lead) {
        if Instant::now() >= until {
            return Cleanup::Unresolved;
        }
        std::thread::sleep(POLL);
    }
    Cleanup::Empty
}

/// A Terminal's session before its hangup. Its Job holds all of it, so nothing is left to find.
pub(crate) struct Session;

impl Session {
    pub fn of(_: Leader, _: uuid::Uuid) -> Self {
        Self
    }

    pub fn end(&self, _: Duration) {}
}
