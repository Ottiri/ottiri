use super::{confirmed, identity, start_time, Cleanup, KILL_WAIT, POLL};
use ottiri_core::terminal::state::{Leader, ProcIdentity};
use ottiri_platform::process;
use std::time::{Duration, Instant};

/// What a hung-up Terminal's escalation ends: a process group.
pub(crate) type Group = i32;

/// Whether anything of `g` still runs.
pub(crate) fn group_alive(g: &Group) -> bool {
    unsafe { libc::killpg(*g, 0) == 0 }
}

/// End all of `g` now.
pub(crate) fn kill_group(g: &Group) {
    unsafe { libc::killpg(*g, libc::SIGKILL) };
}

/// Tell `g` that its terminal is gone.
pub(crate) fn hang_up_group(g: &Group) {
    unsafe { libc::killpg(*g, libc::SIGHUP) };
}

// ── The leader's session, signalled through handles ────────────────────────

/// Live (non-zombie) processes in session `sid`, except ourselves.
fn session_members(sid: i32) -> Vec<i32> {
    let me = std::process::id() as i32;
    let mut all = process::all();
    all.retain(|&p| p != me && in_session(p, sid));
    all
}

/// `pid` is alive (not a zombie) and in session `sid`.
fn in_session(pid: i32, sid: i32) -> bool {
    process::facts(pid).is_some_and(|it| !it.ended && it.session == sid)
}

/// What happened to one signal.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Signalled,
    /// The pid no longer names a member of the session (it exited, possibly reused).
    NotMember,
    /// The system has no handles (Linux before 5.3); the process was left alone.
    Unsupported,
}

/// Signal `pid` only if it is a member of `sid`: the handle is opened first and membership is
/// checked after, so the signal reaches the process that was checked even if the number is
/// reused in between. Never falls back to a bare `kill`.
fn signal_member(pid: i32, sid: i32, sig: i32) -> Sent {
    match process::Handle::open(pid) {
        Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => Sent::Unsupported,
        Ok(it) if in_session(pid, sid) && it.signal(sig) => Sent::Signalled,
        _ => Sent::NotMember,
    }
}

/// The escalation over an injectable session scan (tests substitute it).
fn escalate_session(
    lead: &ProcIdentity,
    grace: Duration,
    scan: &mut dyn FnMut() -> Vec<i32>,
) -> Cleanup {
    use std::collections::HashSet;
    let sid = lead.pid;
    let hup_until = Instant::now() + grace;
    let give_up = hup_until + KILL_WAIT;
    let mut hupped: HashSet<i32> = HashSet::new();
    loop {
        // A live process numbered like the session with another start time means our
        // session ended and the number now belongs to someone else.
        if start_time(sid).is_some() && !confirmed(lead) {
            return Cleanup::Empty;
        }
        let members = scan();
        if members.is_empty() {
            return Cleanup::Empty;
        }
        let now = Instant::now();
        if now >= give_up {
            crate::log!(
                "WARN",
                "{} leftover process(es) of session {sid} could not be ended",
                members.len()
            );
            return Cleanup::Unresolved;
        }
        for p in members {
            // HUP once per process; KILL on every round until it is gone.
            let sig = if now < hup_until {
                if !hupped.insert(p) {
                    continue;
                }
                libc::SIGHUP
            } else {
                libc::SIGKILL
            };
            if signal_member(p, sid, sig) == Sent::Unsupported {
                crate::log!("WARN", "pidfds unavailable; not signalling leftover {p}");
            }
        }
        std::thread::sleep(POLL);
    }
}

/// End what is left of a Terminal's previous process tree: SIGHUP, then SIGKILL after
/// `grace`, rescanning the session every round (a process forked while handling the hangup
/// is caught too), until no member is left or a bounded wait runs out.
///
/// The session is adopted only if its recorded leader is alive with the recorded start
/// time. A live leader with another start time means the pid was reused, so our session is
/// long gone. Of a dead leader's session one member must name `terminal` in its environment:
/// a session id is not reused while the session has a member, so then all of it is ours.
/// Otherwise its processes may be a stranger's (the id may have been reused), so they are
/// left alone and the outcome is unresolved.
pub(crate) fn end_leftovers(leader: &Leader, terminal: &uuid::Uuid, grace: Duration) -> Cleanup {
    let sid = leader.pid as i32;
    if sid <= 1 {
        return Cleanup::Empty;
    }
    let lead = ProcIdentity {
        pid: sid,
        start_time: leader.start_time,
    };
    match start_time(sid) {
        Some(_) if confirmed(&lead) => escalate_session(&lead, grace, &mut || session_members(sid)),
        Some(_) if lead.start_time.is_some() => Cleanup::Empty,
        _ if session_members(sid).is_empty() => Cleanup::Empty,
        None if session_members(sid).iter().any(|&p| names(p, terminal)) => {
            escalate_session(&lead, grace, &mut || session_members(sid))
        }
        _ => {
            crate::log!(
                "WARN",
                "session {sid} has members but its leader cannot be confirmed; leaving it alone"
            );
            Cleanup::Unresolved
        }
    }
}

/// The environment `pid` was started with names `terminal` (`OTTIRI_TERMINAL_ID`, which is
/// `<terminal>.<run>`).
fn names(pid: i32, terminal: &uuid::Uuid) -> bool {
    let want = format!("{}={terminal}.", ottiri_core::agent_status::TERMINAL_ID_ENV);
    process::environment(pid).is_ok_and(|env| {
        env.iter()
            .any(|v| v.as_encoded_bytes().starts_with(want.as_bytes()))
    })
}

/// A Terminal's session as it was before its hangup.
pub(crate) struct Session {
    leader: Leader,
    terminal: uuid::Uuid,
    /// Its processes, seen while the leader was alive: they are ours, whatever they did to
    /// their environment. Empty when the leader had ended before.
    members: Vec<ProcIdentity>,
}

impl Session {
    pub fn of(leader: Leader, terminal: uuid::Uuid) -> Self {
        let sid = leader.pid as i32;
        let lead = ProcIdentity {
            pid: sid,
            start_time: leader.start_time,
        };
        let mut members: Vec<_> = session_members(sid).into_iter().map(identity).collect();
        // Asked after the look: the leader lived all through it.
        if !confirmed(&lead) {
            members.clear();
        }
        Self {
            leader,
            terminal,
            members,
        }
    }

    /// End what the hung-up session still runs beside its leader (background jobs), so that
    /// nothing outlives the Daemon. The leader has `grace` to end first.
    pub fn end(&self, grace: Duration) {
        let sid = self.leader.pid as i32;
        let lead = ProcIdentity {
            pid: sid,
            start_time: self.leader.start_time,
        };
        let until = Instant::now() + grace;
        while confirmed(&lead) && Instant::now() < until {
            std::thread::sleep(POLL);
        }
        // A session id is not reused while one of its processes lives.
        let ours = |who: &ProcIdentity| confirmed(who) && in_session(who.pid, sid);
        if self.members.iter().any(ours) {
            escalate_session(&lead, grace, &mut || session_members(sid));
        } else {
            end_leftovers(&self.leader, &self.terminal, grace);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    /// `program args` leading its own session (and process group), like a Terminal's leader.
    fn session_leader(program: &str, args: &[&str]) -> Child {
        let mut c = Command::new(program);
        c.args(args);
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        c.spawn().unwrap()
    }

    /// A scanned pid that is no longer a member when it is signalled (it exited and the
    /// number now names another process) is never signalled, and keeps the outcome
    /// unresolved while the scan reports it.
    #[test]
    fn pid_reused_between_scan_and_signal_is_spared() {
        // The stranger: a process outside the session the scan claims it is in.
        let mut stranger = Command::new("sleep").arg("1000").spawn().unwrap();
        let spid = stranger.id() as i32;
        let mut lead = session_leader("sleep", &["1000"]);
        let lead_id = identity(lead.id() as i32);
        assert_eq!(
            signal_member(spid, lead_id.pid, libc::SIGKILL),
            Sent::NotMember
        );
        let r = escalate_session(&lead_id, Duration::from_millis(50), &mut || vec![spid]);
        assert_eq!(r, Cleanup::Unresolved);
        assert!(
            stranger.try_wait().unwrap().is_none(),
            "the stranger was signalled"
        );
        for c in [&mut stranger, &mut lead] {
            c.kill().unwrap();
            c.wait().unwrap();
        }
    }

    #[test]
    fn identity_tracks_start_time() {
        let me = identity(std::process::id() as i32);
        assert!(confirmed(&me));

        assert!(!confirmed(&ProcIdentity {
            pid: me.pid,
            start_time: None
        }));
    }
}

#[cfg(test)]
#[path = "../orphans_properties.rs"]
mod properties;
