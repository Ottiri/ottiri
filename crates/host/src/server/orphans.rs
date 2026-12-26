//! Ending processes a previous `serve` left behind (it was SIGKILLed or crashed), before
//! their Terminals are relaunched, so an agent never runs twice.
//!
//! Nothing is signalled unless it is confirmed to be ours: a recorded pid alone may have been
//! reused by an unrelated process. When cleanup cannot establish that nothing of ours is left,
//! it reports [`Cleanup::Unresolved`] and the Terminal is not relaunched.

use ottiri_core::terminal::state::Leader;
use ottiri_core::terminal::state::ProcIdentity;
use std::time::{Duration, Instant};

/// After SIGKILL, how long to wait for leftovers to disappear before giving up.
const KILL_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(20);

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

/// The fields of `/proc/<pid>/stat` after the command name: index 0 is field 3 (state).
pub(crate) fn stat_fields(pid: i32) -> Option<Vec<String>> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &s[s.rfind(')')? + 1..];
    Some(rest.split_whitespace().map(str::to_string).collect())
}

/// A process's start time, to tell a reused pid from the original. field 22 of
/// `/proc/<pid>/stat`. `None` if the process does not exist (or is a zombie).
pub(crate) fn start_time(pid: i32) -> Option<u64> {
    let f = stat_fields(pid)?;
    if f.first().map(String::as_str) == Some("Z") {
        return None;
    }
    f.get(19)?.parse().ok()
}

/// The identity of `pid` right now.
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

// ── Linux: the leader's session, signalled through pidfds ──────────────────

/// Live (non-zombie) processes in session `sid`, except ourselves.
fn session_members(sid: i32) -> Vec<i32> {
    let me = std::process::id() as i32;
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|&p| p != me && in_session(p, sid))
        .collect()
}

/// `pid` is alive (not a zombie) and in session `sid`.
fn in_session(pid: i32, sid: i32) -> bool {
    stat_fields(pid).is_some_and(|f| {
        f.first().map(String::as_str) != Some("Z")
            && f.get(3).and_then(|s| s.parse::<i32>().ok()) == Some(sid)
    })
}

/// What happened to one signal.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Signalled,
    /// The pid no longer names a member of the session (it exited, possibly reused).
    NotMember,
    /// pidfds are unavailable (kernel < 5.3); the process was left alone.
    Unsupported,
}

/// Signal `pid` only if it is a member of `sid`, pinned by a pidfd: the pidfd is opened
/// first and membership is checked after, so the signal reaches the process that was
/// checked even if the number is reused in between. Never falls back to a bare `kill`.
fn signal_member(pid: i32, sid: i32, sig: i32) -> Sent {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    if fd < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOSYS) => Sent::Unsupported,
            _ => Sent::NotMember,
        };
    }
    let sent = if in_session(pid, sid) {
        let r = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd,
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if r == 0 {
            Sent::Signalled
        } else {
            Sent::NotMember
        }
    } else {
        Sent::NotMember
    };
    unsafe { libc::close(fd) };
    sent
}

/// The Linux escalation over an injectable session scan (tests substitute it).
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
    std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|env| {
        env.split(|&b| b == 0)
            .any(|v| v.starts_with(want.as_bytes()))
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

    fn reaped(c: &mut Child, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if c.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(POLL);
        }
        false
    }

    fn leader_of(pid: i32, start_time: Option<u64>) -> Leader {
        Leader {
            pid: pid as u32,
            start_time,
            groups: vec![ProcIdentity { pid, start_time }],
        }
    }

    #[test]
    fn ends_a_confirmed_leftover() {
        let mut c = session_leader("sleep", &["1000"]);
        let pid = c.id() as i32;
        let st = start_time(pid);
        assert!(st.is_some());
        assert_eq!(
            end_leftovers(
                &leader_of(pid, st),
                &uuid::Uuid::nil(),
                Duration::from_millis(200)
            ),
            Cleanup::Empty
        );
        assert!(reaped(&mut c, Duration::from_secs(3)));
    }

    /// A live process whose start time differs is a reused pid: never signalled, and our
    /// session is gone.
    #[test]
    fn never_signals_an_unconfirmed_pid() {
        let mut c = session_leader("sleep", &["1000"]);
        let pid = c.id() as i32;
        let wrong = start_time(pid).map(|t| t + 1).or(Some(1));
        let r = end_leftovers(
            &leader_of(pid, wrong),
            &uuid::Uuid::nil(),
            Duration::from_millis(100),
        );
        assert_eq!(r, Cleanup::Empty);

        assert!(
            c.try_wait().unwrap().is_none(),
            "an unconfirmed process was signalled"
        );
        c.kill().unwrap();
        c.wait().unwrap();
    }

    /// A session whose leader has exited cannot be confirmed: its surviving members are
    /// left alone and the outcome is unresolved.
    #[test]
    fn leaderless_session_is_not_adopted() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("kid");
        let script = format!("sleep 1000 & echo $! > '{}'", pidfile.display());
        let mut lead = session_leader("sh", &["-c", &script]);
        let sid = lead.id() as i32;
        let st = start_time(sid);
        lead.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let kid: i32 = loop {
            if let Some(k) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                break k;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(POLL);
        };
        assert!(in_session(kid, sid));
        let r = end_leftovers(
            &leader_of(sid, st),
            &uuid::Uuid::nil(),
            Duration::from_millis(100),
        );
        let survived = in_session(kid, sid);
        unsafe { libc::kill(kid, libc::SIGKILL) };
        assert_eq!(r, Cleanup::Unresolved);
        assert!(survived, "a member of an unconfirmed session was signalled");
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
