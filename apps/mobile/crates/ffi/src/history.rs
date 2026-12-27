//! Past sessions and resuming: a Project's Claude Code and Codex sessions from the Host's
//! history (`call get_project_sessions`, capability `project.sessions`), and starting one
//! again in a new agent Terminal (`term.open` with its `sessionId`).
//!
//! - **Pages.** Newest first by the session file's time, [`PAGE`] at a time, with the typed
//!   cursor of ottiri-protocol. The phone keeps them in memory only: titles are never written
//!   to its disk.
//! - **Resume is a plain open.** The same `term.open` a Desktop sends to resume a session:
//!   no first message, no skip-permissions, no capability beyond the base `term`.
//!   The Daemon accepts it only in a Project its history knows.
//! - **Never twice.** A session that is already open in a live Terminal of the Host (the
//!   same agent, the same session id, not ended) is that Terminal: nothing is sent, as the
//!   Desktop focuses its Tab. The check needs the Host's current list (its session has
//!   listed its Terminals) and runs under the lock that captures the channel, so what it saw
//!   is what the request goes out on. A Ready session that has not listed yet is waited for
//!   ([`crate::Config::resume_list_wait`]), then refused with [`FfiError::Stale`] `list`:
//!   nothing was sent. One resume of a session runs at a time.
//! - **Reserved until listed.** From just before its `term.open` until the Host's list shows
//!   the new Terminal, the session is reserved: resuming it again is that Terminal (the
//!   answer and the list can arrive in either order, and lists coalesce). The reservation
//!   names the Terminal the answer returned. A wait running out never frees it; only the
//!   list showing it, an answer that the Terminal existed already (the Daemon lists it), a
//!   definite refusal (nothing started), a new session with the Host (whose list is the
//!   answer then) or Forget do.
//! - **Decided again by the Daemon.** The check above saves a round trip, and is all an
//!   older Daemon has. A Daemon with `term.open-existing` ([`HostFeatures::atomic_resume`])
//!   decides it again in the step that starts the agent: the open asks for the Terminal that
//!   already runs the session (`adoptExisting`), and the answer ([`OpenReply`]) names the
//!   Terminal to open, so two devices resuming one session at once share one agent. An
//!   older Daemon answers `{pid}` only: the Terminal asked for. The refusals
//!   [`SESSION_OPEN`] (a Terminal this phone may not open) and the retryable
//!   [`SESSION_CLOSING`] started nothing.
//! - **Outcome unknown.** As for a new chat ([`crate::newchat`]):
//!   [`FfiError::is_indeterminate`] means it may have started; check the Inbox.
//!
//! [`HostFeatures::atomic_resume`]: crate::caps::HostFeatures::atomic_resume
//! [`SESSION_OPEN`]: ottiri_protocol::msg::SESSION_OPEN
//! [`SESSION_CLOSING`]: ottiri_protocol::msg::SESSION_CLOSING

use crate::error::FfiError;
use crate::hosts::now_ms;
use crate::newchat::{self, AGENTS};
use crate::request::{self, Target, LIST_TIMEOUT};
use crate::ring::{lk, Core, Phase};
use crate::types::{
    PastSessionView, PastSessionsCursorView, PastSessionsPageView, ResumeOutcome, TerminalView,
};
use ottiri_protocol::cap;
use ottiri_protocol::msg::{
    ClientMsg, OpenReply, PastSessionsCursor, PastSessionsPage, PAST_SESSION_BRANCH_MAX_CHARS,
    PAST_SESSION_TITLE_MAX_CHARS,
};
use ottiri_protocol::ring::SignKey;
use serde::Deserialize;
use serde_json::json;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Sessions per page.
pub(crate) const PAGE: u32 = 50;
/// The title of a resumed session's Terminal when the session has none.
pub(crate) const RESUMED_TITLE: &str = "Resumed chat";
/// How long a resume waits for the Host's current Terminal list by default.
pub(crate) const LIST_WAIT: Duration = Duration::from_secs(5);
/// How long a started resume waits for the Host's list to show its Terminal before it
/// returns (the session stays reserved until it does).
pub(crate) const SHOWN_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(20);

/// One page of Project `cwd`'s past sessions on Host `host`, starting after `before`.
pub(crate) async fn list_past_sessions(
    core: Arc<Core>,
    host: String,
    cwd: String,
    before: Option<PastSessionsCursorView>,
) -> Result<PastSessionsPageView, FfiError> {
    if cwd.is_empty() {
        return Err(FfiError::internal("no project"));
    }
    let t = request::target(&core, &host, &[cap::PROJECT_SESSIONS])?;
    let before = before.as_ref().map(PastSessionsCursor::from);
    let call = ClientMsg::Call {
        method: "get_project_sessions".into(),
        params: json!({"cwd": cwd, "limit": PAGE, "before": before}),
    };
    let v = request::read_outcome(t.channel.request(&call, LIST_TIMEOUT).await)?;
    let page: PastSessionsPage = serde_json::from_value(v)
        .map_err(|e| FfiError::internal(format!("a get_project_sessions answer: {e}")))?;
    Ok(page_view(page))
}

/// The page as the app sees it: only the agents a phone can resume, the Daemon's bounds on
/// the text kept.
fn page_view(page: PastSessionsPage) -> PastSessionsPageView {
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    PastSessionsPageView {
        sessions: page
            .sessions
            .iter()
            .filter(|s| AGENTS.contains(&s.agent.as_str()) && !s.id.is_empty())
            .map(|s| PastSessionView {
                id: s.id.clone(),
                agent: s.agent.clone(),
                title: cut(&s.title, PAST_SESSION_TITLE_MAX_CHARS),
                modified_ms: s.modified_ms,
                message_count: s.message_count,
                git_branch: s
                    .git_branch
                    .as_deref()
                    .filter(|b| !b.is_empty())
                    .map(|b| cut(b, PAST_SESSION_BRANCH_MAX_CHARS)),
            })
            .collect(),
        next: page.next.as_ref().map(Into::into),
    }
}

/// The live Terminal of `list` that runs `agent` on session `sid`, if any.
pub(crate) fn open_match<'a>(
    list: &'a [TerminalView],
    agent: &str,
    sid: &str,
) -> Option<&'a TerminalView> {
    list.iter().find(|t| {
        t.exit_code.is_none()
            && t.agent.as_deref() == Some(agent)
            && t.session_id.as_deref() == Some(sid)
    })
}

fn not_listed() -> FfiError {
    FfiError::Stale {
        reason: "list".into(),
    }
}

/// What the Host's current list says about session `sid` of `agent`.
enum Decision {
    /// Open already, in this Terminal.
    Existing(String),
    /// Not open: start it on this session; `adopt`: the Daemon may answer with the Terminal
    /// that runs it after all ([`crate::caps::HostFeatures::atomic_resume`]).
    Open { target: Target, adopt: bool },
}

/// [`Decision`] for Host `host`, under the lock that captures its channel, with the Host
/// session's number.
fn decide(core: &Core, host: &str, agent: &str, sid: &str) -> Result<(Decision, u64), FfiError> {
    let mut found = None;
    let mut epoch = 0;
    let mut adopt = false;
    let target = request::target_checked(core, host, &[], |h| {
        let list = h.current_terminals().ok_or_else(not_listed)?;
        epoch = h.epoch();
        adopt = h.features().atomic_resume;
        let key = (
            SignKey::parse(host).map_err(|_| FfiError::UnknownHost)?,
            agent.to_string(),
            sid.to_string(),
        );
        let mut pending = lk(&core.pending_resumes);
        match reserved(pending.get(&key), epoch, list) {
            Some(p) => found = Some(p.terminal.clone()),
            None => {
                pending.remove(&key);
                found = open_match(list, agent, sid).map(|t| t.id.clone());
            }
        }
        Ok(())
    })?;
    Ok((
        match found {
            Some(id) => Decision::Existing(id),
            None => Decision::Open { target, adopt },
        },
        epoch,
    ))
}

/// Runs `f` until it answers, on a thread of its own every [`POLL`] (the first try here),
/// at most `within`; `None` when it never did.
fn poll_for<T: Send + 'static>(
    within: Duration,
    mut f: impl FnMut() -> Option<T> + Send + 'static,
) -> impl Future<Output = Option<T>> {
    let first = f();
    let rx = if first.is_none() {
        let (tx, rx) = futures_channel::oneshot::channel();
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-wait".into())
            .spawn(move || {
                let deadline = Instant::now() + within;
                loop {
                    if let Some(v) = f() {
                        let _ = tx.send(v);
                        return;
                    }
                    if Instant::now() >= deadline || tx.is_canceled() {
                        return;
                    }
                    std::thread::sleep(POLL);
                }
            });
        Some(rx)
    } else {
        None
    };
    async move {
        match (first, rx) {
            (Some(v), _) => Some(v),
            (None, Some(rx)) => rx.await.ok(),
            (None, None) => None,
        }
    }
}

/// A session reserved by a resume: the Terminal it opened, on Host session `epoch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingResume {
    pub(crate) terminal: String,
    pub(crate) epoch: u64,
}

/// What a reservation means against the Host's current list on session `epoch`: still the
/// answer (`Some`), or done (`None`: its Terminal is listed, or it is of an earlier session).
pub(crate) fn reserved<'a>(
    p: Option<&'a PendingResume>,
    epoch: u64,
    list: &[TerminalView],
) -> Option<&'a PendingResume> {
    p.filter(|p| p.epoch == epoch && !list.iter().any(|t| t.id == p.terminal))
}

/// One resume of (Host, agent, session) in flight; leaves the set when dropped.
struct Resuming {
    core: Arc<Core>,
    key: (SignKey, String, String),
}

impl Resuming {
    fn begin(core: &Arc<Core>, key: (SignKey, String, String)) -> Result<Resuming, FfiError> {
        if !lk(&core.resuming).insert(key.clone()) {
            return Err(FfiError::Busy);
        }
        Ok(Resuming {
            core: core.clone(),
            key,
        })
    }
}

impl Drop for Resuming {
    fn drop(&mut self) {
        lk(&self.core.resuming).remove(&self.key);
    }
}

/// Frees `key`'s reservation if it is still the one for Terminal `id`.
fn unreserve(core: &Core, key: &(SignKey, String, String), id: &str) {
    let mut pending = lk(&core.pending_resumes);
    if pending.get(key).is_some_and(|p| p.terminal == id) {
        pending.remove(key);
    }
}

/// Resumes session `sid` of `agent` in Project `cwd` of Host `host` (see the module docs).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resume_session(
    core: Arc<Core>,
    host: String,
    cwd: String,
    agent: String,
    sid: String,
    title: String,
    project_name: String,
) -> Result<ResumeOutcome, FfiError> {
    if !AGENTS.contains(&agent.as_str()) {
        return Err(FfiError::internal(format!("cannot resume {agent}")));
    }
    if cwd.is_empty() {
        return Err(FfiError::internal("no project"));
    }
    if sid.trim().is_empty() {
        return Err(FfiError::internal("no session"));
    }
    let key = SignKey::parse(&host).map_err(|_| FfiError::UnknownHost)?;
    let _one = Resuming::begin(&core, (key, agent.clone(), sid.clone()))?;
    let sid_key = sid.clone();

    // The Host's current list, waited for while its session is Ready but has not listed.
    let decision = {
        let (c, h, a, s) = (core.clone(), host.clone(), agent.clone(), sid.clone());
        poll_for(core.cfg.resume_list_wait, move || {
            match decide(&c, &h, &a, &s) {
                Err(FfiError::Stale { reason }) if reason == "list" => None,
                r => Some(r),
            }
        })
        .await
        .unwrap_or_else(|| Err(not_listed()))?
    };
    let (decision, epoch) = decision;
    let (t, adopt) = match decision {
        Decision::Existing(terminal) => {
            return Ok(ResumeOutcome {
                terminal,
                existing: true,
            })
        }
        Decision::Open { target, adopt } => (target, adopt),
    };

    let terminal = newchat::random_uuid()?;
    let title: String = match title.trim() {
        "" => RESUMED_TITLE.to_string(),
        t => t.chars().take(PAST_SESSION_TITLE_MAX_CHARS).collect(),
    };
    let mut spec = newchat::open_spec(
        terminal,
        Some(sid),
        &cwd,
        &agent,
        None,
        &title,
        &project_name,
        now_ms(),
    );
    spec.adopt_existing = adopt;
    let id = terminal.to_string();
    let pkey = (key, agent.clone(), sid_key);
    // Reserved before it is sent: whatever the answer, until the list shows it.
    lk(&core.pending_resumes).insert(
        pkey.clone(),
        PendingResume {
            terminal: id.clone(),
            epoch,
        },
    );
    let answer = match t
        .call(&ClientMsg::TermOpen { spec }, core.cfg.start_chat_timeout)
        .await
    {
        Ok(v) => v,
        Err(e) => {
            // Nothing started (a refusal, `SESSION_OPEN` and `SESSION_CLOSING` too): free
            // it. It may have started: keep it.
            if !e.is_indeterminate() {
                unreserve(&core, &pkey, &id);
            }
            return Err(e);
        }
    };
    let (opened, existed) = opened(&answer, &id);
    if existed {
        // Nothing started: the Daemon lists that Terminal already.
        unreserve(&core, &pkey, &id);
    } else if opened != id {
        let mut pending = lk(&core.pending_resumes);
        if let Some(p) = pending.get_mut(&pkey).filter(|p| p.terminal == id) {
            p.terminal = opened.clone();
        }
    }
    core.hook(Phase::ResumeSent);
    let shown = {
        let (c, id) = (core.clone(), opened.clone());
        poll_for(core.cfg.resume_shown_wait, move || {
            let st = c.st();
            let shown = st
                .hosts
                .get(&key)
                .and_then(|h| h.current_terminals())
                .is_some_and(|l| l.iter().any(|t| t.id == id));
            shown.then_some(())
        })
        .await
        .is_some()
    };
    if shown {
        unreserve(&core, &pkey, &opened);
    } else if !existed {
        core.hook(Phase::ResumeReserved);
    }
    Ok(ResumeOutcome {
        terminal: opened,
        existing: existed,
    })
}

/// The Terminal a `term.open` of Terminal `requested` answered with, and whether it existed
/// already ([`OpenReply`]). An older Daemon answers `{pid}` only: the requested Terminal.
fn opened(answer: &serde_json::Value, requested: &str) -> (String, bool) {
    let r = OpenReply::deserialize(answer).unwrap_or_default();
    match r.terminal {
        Some(t) => (t.to_string(), r.existed),
        None => (requested.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::tests::host_with;
    use ottiri_protocol::msg::PastSession;

    fn term(id: &str, agent: Option<&str>, sid: Option<&str>, exit: Option<i32>) -> TerminalView {
        TerminalView {
            id: id.into(),
            agent: agent.map(str::to_string),
            cwd: "/p".into(),
            title: None,
            custom_title: None,
            project_name: None,
            agent_status: None,
            status_at_ms: None,
            background: None,
            completion_attention: None,
            last_line: None,
            artifacts: Vec::new(),
            unread: false,
            exit_code: exit,
            created_at_ms: 0,
            skip_permissions: false,
            has_session: sid.is_some(),
            startup_parameters: vec![],
            prompt: None,
            input_held: false,
            own_screen: false,
            session_id: sid.map(str::to_string),
            rights: None,
        }
    }

    #[test]
    fn already_open_match() {
        let list = vec![
            term("ended", Some("claude"), Some("s1"), Some(0)),
            term("other-agent", Some("codex"), Some("s1"), None),
            term("shell", None, Some("s1"), None),
            term("live", Some("claude"), Some("s1"), None),
        ];
        assert_eq!(
            open_match(&list, "claude", "s1").map(|t| t.id.as_str()),
            Some("live")
        );
        assert_eq!(
            open_match(&list, "codex", "s1").map(|t| t.id.as_str()),
            Some("other-agent")
        );
        assert!(open_match(&list, "claude", "s2").is_none());
        // Only an ended one: no match (a resume starts a new Terminal).
        assert!(open_match(&list[..1], "claude", "s1").is_none());
        // A list that is not the current session's is no answer at all.
        let stale = host_with(list.clone(), false);
        assert!(stale.current_terminals().is_none());
        let current = host_with(list, true);
        assert_eq!(
            current
                .current_terminals()
                .and_then(|l| open_match(l, "claude", "s1"))
                .map(|t| t.id.as_str()),
            Some("live")
        );
    }

    #[test]
    fn the_answer_names_the_terminal_to_open() {
        let asked = "11111111-1111-4111-8111-111111111111";
        let held = uuid::Uuid::new_v4();
        // A Daemon with `term.open-existing`: its Terminal, existing or started.
        let existed = json!({"pid": 7, "terminal": held, "existed": true});
        assert_eq!(opened(&existed, asked), (held.to_string(), true));
        let started = json!({"pid": 8, "terminal": asked, "existed": false});
        assert_eq!(opened(&started, asked), (asked.to_string(), false));
        // An older Daemon: `{pid}` only, or a bare answer.
        for old in [
            json!({"pid": 7}),
            json!({"pid": null}),
            json!(null),
            json!(7),
        ] {
            assert_eq!(opened(&old, asked), (asked.to_string(), false), "{old}");
        }
        // `existed` without a Terminal names nothing to open: the requested one, started.
        let odd = json!({"pid": 7, "existed": true});
        assert_eq!(opened(&odd, asked), (asked.to_string(), false));
    }

    #[test]
    fn a_reservation_holds_until_listed_or_a_new_session() {
        let p = PendingResume {
            terminal: "new".into(),
            epoch: 3,
        };
        let other = vec![term("old", Some("claude"), Some("s1"), None)];
        // Not listed yet on that session: still the answer, however long it has been.
        assert_eq!(reserved(Some(&p), 3, &other), Some(&p));
        assert_eq!(reserved(Some(&p), 3, &[]), Some(&p));
        // Listed (live or ended): the list is the answer now.
        let listed = vec![term("new", Some("claude"), Some("s1"), None)];
        assert_eq!(reserved(Some(&p), 3, &listed), None);
        let ended = vec![term("new", Some("claude"), Some("s1"), Some(0))];
        assert_eq!(reserved(Some(&p), 3, &ended), None);
        // Another session with the Host: its list is the answer.
        assert_eq!(reserved(Some(&p), 4, &other), None);
        assert_eq!(reserved(None, 3, &other), None);
    }

    #[test]
    fn pages_keep_resumable_agents_and_bounds() {
        let s = |id: &str, agent: &str, title: String, branch: Option<&str>| PastSession {
            id: id.into(),
            agent: agent.into(),
            title,
            modified_ms: 9,
            message_count: 2,
            git_branch: branch.map(str::to_string),
        };
        let page = PastSessionsPage {
            sessions: vec![
                s("a", "claude", "x".repeat(500), Some("")),
                s("b", "cursor", "t".into(), None),
                s("c", "codex", "".into(), Some(&"b".repeat(300))),
                s("", "codex", "".into(), None),
            ],
            next: Some(PastSessionsCursor {
                modified_ms: 9,
                agent: "codex".into(),
                id: "c".into(),
            }),
        };
        let v = page_view(page);
        let ids: Vec<&str> = v.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        assert_eq!(
            v.sessions[0].title.chars().count(),
            PAST_SESSION_TITLE_MAX_CHARS
        );
        assert_eq!(v.sessions[0].git_branch, None);
        assert_eq!(
            v.sessions[1].git_branch.as_deref().map(|b| b.len()),
            Some(PAST_SESSION_BRANCH_MAX_CHARS)
        );
        let next = v.next.unwrap();
        assert_eq!(
            (next.modified_ms, next.agent.as_str(), next.id.as_str()),
            (9, "codex", "c")
        );
        // The cursor goes back unchanged.
        assert_eq!(
            PastSessionsCursor::from(&next),
            PastSessionsCursor {
                modified_ms: 9,
                agent: "codex".into(),
                id: "c".into()
            }
        );
    }

    #[test]
    fn poll_for_answers_or_gives_up() {
        let mut n = 0;
        let got = block(poll_for(Duration::from_secs(2), move || {
            n += 1;
            (n >= 3).then_some(n)
        }));
        assert_eq!(got, Some(3));
        let none: Option<u8> = block(poll_for(Duration::from_millis(60), || None));
        assert_eq!(none, None);
    }

    fn block<F: Future>(f: F) -> F::Output {
        use std::task::{Context, Poll, Wake, Waker};
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let mut f = std::pin::pin!(f);
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }
}
