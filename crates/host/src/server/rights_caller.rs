//! Who calls the agent surface (ADR-0012). The Daemon decides, not the caller:
//!
//! 1. The calling process is found in a Terminal (its session is the Terminal's, or a
//!    Terminal's leader is among its ancestors): that Terminal, whatever its environment says.
//! 2. Otherwise a claim (`OTTIRI_TERMINAL_ID` and `OTTIRI_TERMINAL_KEY`) that names a listed
//!    Terminal's current run with its key: that Terminal.
//! 3. A claim that does not hold is refused, never taken for the user.
//! 4. No claim: the user.

use super::registry::Registry;
use super::terminal::Terminal;
use ottiri_protocol::agent_control::{AgentError, CallerClaim, ErrorCode, TerminalRef};
use ottiri_protocol::projects::Manager;
use std::sync::Arc;
use uuid::Uuid;

/// The caller of one `agent.op`.
#[derive(Clone)]
pub(crate) enum Caller {
    /// A Terminal's run.
    Terminal { t: Arc<Terminal>, run: u64 },
    /// The user on this Host: a process outside ottiri's Terminals.
    User { pid: Option<u32> },
    /// A Terminal on another Host, calling through that Host's Peer connection.
    /// `host` (its sign key) and `host_name` are the authenticated session's Roster member,
    /// never a request field; `terminal` is which of its own Terminals that Host says calls
    /// (a taken-over Host can name any of its own, never another Host's); `run`, `name` and
    /// `agent` are informational (cleaned). `control`: the generation of Control across Hosts
    /// this Host's record gives that Terminal, as read under the registry lock (rechecked at
    /// every effect, `rights_ops::current_caller`).
    Peer {
        host: String,
        host_name: String,
        terminal: Uuid,
        run: u64,
        name: Option<String>,
        agent: Option<String>,
        control: Option<u64>,
        /// The Control generation the request says it was issued under (a Link write is
        /// refused under any other).
        issued: Option<u64>,
        /// The Project it says it works together in, when the switch of that is on here too.
        team: Option<String>,
        /// What it is called there as a project manager.
        key: Uuid,
        /// The session the request came on: every effect and every PTY write of the request
        /// (a queued message's included) holds it, so nothing happens once it is cut.
        session: super::peer_serve::PeerSession,
    },
}

impl Caller {
    pub fn terminal(&self) -> Option<&Arc<Terminal>> {
        match self {
            Caller::Terminal { t, .. } => Some(t),
            Caller::User { .. } | Caller::Peer { .. } => None,
        }
    }

    /// Whether it works together with `target`: both in one Project whose switch is on (ADR-0019).
    pub fn in_team_with(&self, target: &Terminal) -> bool {
        match self {
            Caller::Terminal { t, .. } => t.id != target.id && same_team(t.team(), target),
            Caller::Peer { team, .. } => same_team(team.clone(), target),
            Caller::User { .. } => false,
        }
    }

    /// What it is called as a project manager. None for the user.
    pub fn manager_key(&self) -> Option<String> {
        match self {
            Caller::Terminal { t, .. } => Some(t.manager_key()),
            Caller::Peer { key, .. } => Some(key.to_string()),
            Caller::User { .. } => None,
        }
    }

    /// Whether `manager` is this one. Another Host speaks for its own Terminals only.
    pub fn is(&self, manager: &Manager) -> bool {
        let here = match self {
            Caller::Peer { host, .. } => manager.host.as_ref() == Some(host),
            _ => true,
        };
        here && self.manager_key().as_ref() == Some(&manager.key)
    }

    /// Whether it started `target` as the project manager that it is, and then whether it may
    /// answer the prompts there (ADR-0020).
    pub fn manages(&self, target: &Terminal) -> Option<bool> {
        let (manager, answers) = target.managed()?;
        (self.is(&manager) && self.in_team_with(target)).then_some(answers)
    }

    /// A Peer caller as the holder of a Link in this Host's records.
    pub fn peer_ref(&self) -> Option<TerminalRef> {
        match self {
            Caller::Peer { host, terminal, .. } => Some(TerminalRef {
                host: Some(host.clone()),
                terminal: *terminal,
            }),
            _ => None,
        }
    }

    /// What this caller's rate limits and waits are counted under: a Terminal's id, a key
    /// for a Peer's (Host, Terminal); the user: none.
    pub fn limit_key(&self) -> Option<Uuid> {
        match self {
            Caller::Terminal { t, .. } => Some(t.id),
            Caller::Peer { host, terminal, .. } => Some(peer_key(host, Some(*terminal))),
            Caller::User { .. } => None,
        }
    }

    /// A Peer caller's session, cut when that session ends.
    pub fn session(&self) -> Option<&super::peer_serve::PeerSession> {
        match self {
            Caller::Peer { session, .. } => Some(session),
            _ => None,
        }
    }

    pub fn is_user(&self) -> bool {
        matches!(self, Caller::User { .. })
    }

    /// The caller in the audit line: `<uuid>.<run>` or `user(<pid>)`.
    pub fn audit(&self) -> String {
        match self {
            Caller::Terminal { t, run } => format!("{}.{run}", t.id),
            Caller::User { pid: Some(p) } => format!("user({p})"),
            Caller::User { pid: None } => "user(-)".into(),
            Caller::Peer {
                host,
                terminal,
                run,
                ..
            } => format!("peer:{}:{terminal}.{run}", &host[..host.len().min(8)]),
        }
    }
}

pub(crate) fn same_team(team: Option<String>, target: &Terminal) -> bool {
    team.is_some() && team == target.team()
}

/// A stable key for a Peer Host (`terminal: None`) or one of its Terminals, to count limits
/// and waits under.
pub(crate) fn peer_key(host: &str, terminal: Option<Uuid>) -> Uuid {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"ottiri-peer\0");
    h.update(host.as_bytes());
    h.update(b"\0");
    if let Some(t) = terminal {
        h.update(t.as_bytes());
    }
    let mut b = [0u8; 16];
    b.copy_from_slice(&h.finalize()[..16]);
    Uuid::from_bytes(b)
}

fn err(code: ErrorCode, message: impl Into<String>) -> AgentError {
    AgentError::new(code, message)
}

/// Bind the caller of an operation (registry locked): `pid` is the process at the other end
/// of the connection, when known; `embedded`: an in-process connection of the program that
/// runs this Daemon.
///
/// A reading that failed is not a verified non-member: without a valid claim such a caller is refused
/// (`caller_unverified`), never taken for the user.
pub(crate) fn bind(
    reg: &Registry,
    claim: Option<&CallerClaim>,
    pid: Option<u32>,
    embedded: bool,
) -> Result<Caller, AgentError> {
    let seen = match pid {
        Some(p) => seen(reg, p),
        // The process that runs this Daemon in-process (the Desktop, a test): the user.
        None if embedded => Seen::Outside,
        None => Seen::Unknown,
    };
    if let Seen::In(t) = seen {
        let run = t.run;
        if let Some(c) = claim {
            if c.terminal != t.id {
                crate::log!(
                    "INFO",
                    "agent surface: a caller in terminal {} claims {}; taken for {}",
                    t.id,
                    c.terminal,
                    t.id
                );
            }
        }
        return Ok(Caller::Terminal { t, run });
    }
    let Some(c) = claim else {
        return match seen {
            Seen::Unknown => Err(err(
                ErrorCode::CallerUnverified,
                "the calling process could not be checked; run it from a Terminal of Ottiri \
                 (with its OTTIRI_TERMINAL_ID and OTTIRI_TERMINAL_KEY) or outside Ottiri",
            )),
            _ => Ok(Caller::User { pid }),
        };
    };
    let t = reg.terminals.get(&c.terminal).ok_or_else(|| {
        err(
            ErrorCode::CallerUnknown,
            format!("no terminal {} on this Host", c.terminal),
        )
    })?;
    if t.run != c.run {
        return Err(err(
            ErrorCode::CallerStaleRun,
            format!(
                "terminal {} was relaunched or restarted since this process started",
                c.terminal
            ),
        ));
    }
    if !t.caller_key_is(&c.key) {
        return Err(err(
            ErrorCode::CallerUnverified,
            format!("the key does not match terminal {}", c.terminal),
        ));
    }
    if t.is_exited() {
        return Err(err(
            ErrorCode::CallerStaleRun,
            format!("terminal {}'s process has ended", c.terminal),
        ));
    }
    Ok(Caller::Terminal {
        t: t.clone(),
        run: c.run,
    })
}

/// What reading a process's membership found.
pub(crate) enum Seen {
    /// It runs in this listed Terminal.
    In(Arc<Terminal>),
    /// Verified: in none of them.
    Outside,
    /// It could not be read.
    Unknown,
}

/// The listed Terminal process `pid` belongs to: its session is a Terminal's (the
/// leader started it with `setsid`; the session lives on, and its id stays reserved, while
/// any process of it runs, also after the leader ended), or a Terminal's leader is among its
/// ancestors (a process that left the session with its own `setsid`).
#[cfg(unix)]
pub(crate) fn seen(reg: &Registry, pid: u32) -> Seen {
    observe_with(reg, pid, &stat_fields)
}

/// The listed Terminal whose Job holds process `pid`.
#[cfg(windows)]
pub(crate) fn seen(reg: &Registry, pid: u32) -> Seen {
    let mut seen = Seen::Outside;
    for t in reg.terminals.values() {
        match t.group().map(|job| job.holds(pid as i32)) {
            Some(Ok(true)) => return Seen::In(t.clone()),
            Some(Err(_)) => seen = Seen::Unknown,
            _ => {}
        }
    }
    seen
}

#[cfg(unix)]
fn observe_with(reg: &Registry, pid: u32, stat: &dyn Fn(u32) -> Option<Stat>) -> Seen {
    let sessions: Vec<(u32, &Arc<Terminal>)> = reg
        .terminals
        .values()
        .filter_map(|t| t.session_leader().map(|p| (p, t)))
        .collect();
    let leaders: Vec<(u32, &Arc<Terminal>)> = reg
        .terminals
        .values()
        .filter_map(|t| t.leader_pid().map(|p| (p, t)))
        .collect();
    let find = |list: &[(u32, &Arc<Terminal>)], p: u32| {
        list.iter()
            .find(|(l, _)| *l == p)
            .map(|(_, t)| (*t).clone())
    };
    let Some(me) = stat(pid) else {
        return Seen::Unknown;
    };
    if let Some(t) = find(&sessions, me.session) {
        return Seen::In(t);
    }
    let mut p = pid;
    let mut st = me;
    for _ in 0..64 {
        if let Some(t) = find(&leaders, p) {
            return Seen::In(t);
        }
        match st.parent {
            0 | 1 => return Seen::Outside,
            pp if pp == p => return Seen::Outside,
            pp => {
                p = pp;
                st = match stat(p) {
                    Some(s) => s,
                    // The parent ended meanwhile: its child was re-parented (to 1 or a
                    // subreaper); read the child again.
                    None => return Seen::Unknown,
                };
            }
        }
    }
    Seen::Unknown
}

/// A process's place.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    pub parent: u32,
    pub session: u32,
}

#[cfg(unix)]
fn stat_fields(pid: u32) -> Option<Stat> {
    let facts = ottiri_platform::process::facts(pid.try_into().ok()?)?;
    Some(Stat {
        parent: facts.parent.try_into().ok()?,
        session: facts.session.try_into().ok()?,
    })
}

/// The session id of process `pid`.
#[cfg(all(test, unix))]
fn session_of(pid: u32) -> Option<u32> {
    stat_fields(pid).map(|s| s.session)
}

/// A Terminal named by a caller: a full UUID, or a unique prefix of at least 8 hex digits
/// among `candidates` (the Terminals the caller sees).
pub(crate) fn resolve<'a>(
    candidates: impl Iterator<Item = &'a Arc<Terminal>>,
    name: &str,
) -> Result<Arc<Terminal>, AgentError> {
    let all: Vec<&Arc<Terminal>> = candidates.collect();
    // A project manager whose session went on in another Terminal keeps what it was called.
    let key = name.trim().to_ascii_lowercase();
    let moved = |t: &&&Arc<Terminal>| t.manager_key() == key;
    if let Some(t) = all.iter().find(moved) {
        return Ok((*t).clone());
    }
    let ids: Vec<Uuid> = all.iter().map(|t| t.id).collect();
    let id = resolve_id(&ids, name)?;
    Ok(all
        .into_iter()
        .find(|t| t.id == id)
        .expect("resolved among them")
        .clone())
}

/// [`resolve`] among ids.
pub(crate) fn resolve_id(ids: &[Uuid], name: &str) -> Result<Uuid, AgentError> {
    let name = name.trim().to_ascii_lowercase();
    if let Ok(id) = Uuid::parse_str(&name) {
        return ids.iter().find(|t| **t == id).copied().ok_or_else(|| {
            err(
                ErrorCode::UnknownTerminal,
                format!("unknown terminal {id}; one on another Host is named <host>:<id>"),
            )
        });
    }
    let hex: String = name.chars().filter(|c| *c != '-').collect();
    if hex.len() < 8 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(err(
            ErrorCode::BadRequest,
            format!("{name:?} is no terminal id (a UUID or at least 8 hex digits)"),
        ));
    }
    let mut hits = ids
        .iter()
        .filter(|t| t.simple().to_string().starts_with(&hex));
    match (hits.next(), hits.next()) {
        (Some(t), None) => Ok(*t),
        (None, _) => Err(err(
            ErrorCode::UnknownTerminal,
            format!("no terminal starts with {name}"),
        )),
        (Some(_), Some(_)) => Err(err(
            ErrorCode::AmbiguousTerminal,
            format!("more than one terminal starts with {name}"),
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn this_process_has_a_session_and_a_parent() {
        let me = std::process::id();
        assert!(session_of(me).is_some());
        assert!(stat_fields(me).is_some_and(|s| s.parent > 0));
        assert_eq!(session_of(u32::MAX), None);
    }
}

#[cfg(all(test, unix))]
#[path = "rights_caller_properties.rs"]
mod properties;
