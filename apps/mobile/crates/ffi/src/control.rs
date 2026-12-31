//! Close and Relaunch from the phone: `term.close` ends a Terminal (or removes an ended one)
//! on every Desktop; `term.relaunch` restarts an agent Terminal with one setting changed and
//! resumes its session: `skipPermissions` set to an explicit value (the agents with a
//! skip-permissions flag), or its Startup Parameters replaced by an explicit list (every
//! direct agent; also an ended Terminal that has a session). Each message carries exactly
//! one setting: the other one stays as the Terminal has it.
//!
//! - **The Daemon decides.** The Mobile role already allows both for the Terminals a phone
//!   sees (ottiri-host `role.rs`); a Relaunch needs an agent session to resume.
//! - **An explicit value, never a toggle.** The app sends the value the user chose; when the
//!   Terminal already has it (a Desktop changed it first), the Daemon answers
//!   `relaunched: false` and starts nothing.
//! - **The biometric check is the app's.** The Daemon cannot observe it (ADR-0004: the
//!   role limits what a stolen phone gets directly, not what an agent can do).
//! - **One session.** The app passes the Host session (`session_epoch`) the user confirmed
//!   in; a request goes out only on that session and only for a Terminal its current list
//!   has (and, for a Relaunch, can restart). Otherwise [`FfiError::Stale`]: nothing sent.
//! - **Outcome unknown.** A request written without an answer is
//!   [`FfiError::Indeterminate`]: the next Terminal list shows what happened.
//! - **Startup Parameters are checked first** with ottiri-protocol's shared rules (limits,
//!   control characters, duplicates): [`FfiError::InvalidParameter`], nothing sent. The rules
//!   per agent are the Daemon's: its refusal is [`FfiError::ParameterRefused`].
//! - **A confirmed Apply goes out promptly or not at all.** It carries a short send deadline
//!   ([`PARAMS_SEND_BY`]) and an operation id the app can withdraw it by
//!   ([`cancel_apply`]) while the writer has not taken it: a confirmation is never spent
//!   late, and a later session never sends it.

use crate::channel::Channel;
use crate::error::FfiError;
use crate::request;
use crate::ring::{lk, Core};
use ottiri_protocol::cap;
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::startup_params::{self, RefusalCode};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// How long a `term.close` waits for the Daemon (it only signals the process).
pub(crate) const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a `term.relaunch` waits: the Daemon's kill grace, the old process's exit and the
/// new start.
pub(crate) const RELAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a confirmed Startup Parameters Relaunch may wait for the session's writer: past
/// it, it is never written ([`FfiError::Timeout`], nothing sent).
pub(crate) const PARAMS_SEND_BY: Duration = Duration::from_secs(3);

fn terminal_id(id: &str) -> Result<uuid::Uuid, FfiError> {
    id.parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))
}

/// The agents a Relaunch can restart (the ones with a skip-permissions flag).
const RELAUNCH_AGENTS: [&str; 2] = ["claude", "codex"];

/// The Host's session is still number `epoch` (the one the user confirmed in), and its
/// current list has Terminal `id`; `relaunch`: one a Relaunch can restart. Checked under the
/// lock that captures the session's channel, so the request goes out on that session or not
/// at all.
fn fence(host: &crate::hosts::Host, epoch: u64, id: &str, relaunch: bool) -> Result<(), FfiError> {
    let t = request::fence_terminal(host, epoch, id)?;
    if relaunch {
        let agent_ok = t
            .agent
            .as_deref()
            .is_some_and(|a| RELAUNCH_AGENTS.contains(&a));
        if t.exit_code.is_some() || !agent_ok || !t.has_session {
            return Err(FfiError::Stale {
                reason: "terminal".into(),
            });
        }
    }
    Ok(())
}

/// The one setting a Relaunch from the phone changes.
pub(crate) enum Change {
    Skip(bool),
    Parameters(Vec<String>),
}

/// The `term.relaunch` for `change`: the other setting is absent (the Terminal keeps it).
pub(crate) fn relaunch_msg(terminal: uuid::Uuid, change: Change) -> ClientMsg {
    match change {
        Change::Skip(skip) => ClientMsg::TermRelaunch {
            terminal,
            skip_permissions: Some(skip),
            startup_parameters: None,
        },
        Change::Parameters(list) => ClientMsg::TermRelaunch {
            terminal,
            skip_permissions: None,
            startup_parameters: Some(list),
        },
    }
}

/// The `reason` of an [`FfiError::InvalidParameter`] for a shared-rule refusal.
fn invalid_reason(code: RefusalCode) -> &'static str {
    match code {
        RefusalCode::Empty => "empty",
        RefusalCode::TooLong => "too-long",
        RefusalCode::Control => "control",
        RefusalCode::TooMany => "too-many",
        RefusalCode::Duplicate => "duplicate",
        // check_entries gives no other code.
        _ => "invalid",
    }
}

/// One entry as it would be stored (trimmed), or why the shared rules refuse it.
pub(crate) fn check_parameter(text: &str) -> Result<String, FfiError> {
    startup_params::check_entry(text).map_err(|r| FfiError::InvalidParameter {
        reason: invalid_reason(r.code).into(),
    })?;
    Ok(text.trim().to_string())
}

/// The list as it is sent (each entry trimmed), or why the shared rules refuse it.
pub(crate) fn check_parameters(list: Vec<String>) -> Result<Vec<String>, FfiError> {
    startup_params::check_entries(&list).map_err(|r| FfiError::InvalidParameter {
        reason: invalid_reason(r.code).into(),
    })?;
    Ok(list.into_iter().map(|e| e.trim().to_string()).collect())
}

/// [`fence`] for Startup Parameters: any direct agent on the session the app captured
/// (`agent_session`), also one whose process ended (a Relaunch starts it again).
fn params_fence(
    host: &crate::hosts::Host,
    epoch: u64,
    id: &str,
    agent_session: &str,
) -> Result<(), FfiError> {
    let t = request::fence_terminal(host, epoch, id)?;
    if t.agent.is_none() || !t.has_session || t.session_id.as_deref() != Some(agent_session) {
        return Err(FfiError::Stale {
            reason: "terminal".into(),
        });
    }
    Ok(())
}

/// Startup Parameters Relaunches by the app's operation id, from [`begin_apply`] until the
/// call ends, so the app can withdraw one ([`cancel_apply`]) until the session's writer
/// takes it.
#[derive(Default)]
pub(crate) struct Applies {
    next: u64,
    ops: HashMap<u64, Op>,
}

enum Op {
    /// Registered, its request not made yet.
    Pending,
    /// Withdrawn before its request existed: it is never sent. Kept until its call consumes
    /// it (no purge: a withdrawal is never forgotten).
    Cancelled,
    /// Its request: the channel and the id on the wire.
    Sent(Channel, u64),
}

/// A new operation id for [`apply_startup_parameters`], registered at once: a withdrawal
/// from now on is kept until that call consumes it.
pub(crate) fn begin_apply(core: &Core) -> u64 {
    let mut a = lk(&core.applies);
    a.next += 1;
    let op = a.next;
    a.ops.insert(op, Op::Pending);
    op
}

/// Withdraws Startup Parameters Relaunch `op`. True: withdrawn before the send (it was not
/// started, or its frame was still queued and is never written; the call ends with
/// `Stale { cancelled }`). False: already sent (once written it is the Daemon's: the call ends
/// as usual and the app reconciles from the next list), or the call has ended, or `op` was
/// never registered.
pub(crate) fn cancel_apply(core: &Core, op: u64) -> bool {
    let sent = {
        let mut a = lk(&core.applies);
        match a.ops.get_mut(&op) {
            Some(Op::Sent(ch, id)) => (ch.clone(), *id),
            Some(o @ Op::Pending) => {
                *o = Op::Cancelled;
                return true;
            }
            Some(Op::Cancelled) => return true,
            None => return false,
        }
    };
    // Outside the registry's lock: the waiter runs here.
    sent.0.cancel_queued(sent.1)
}

/// Relaunches agent Terminal `id` of Host `host` with exactly `parameters` as its Startup
/// Parameters (`[]` clears them), skip-permissions untouched, on session `epoch` and agent
/// session `agent_session` only. `false`: it already had them. Any direct agent with a
/// session, also an ended one. `op`, from [`begin_apply`], names the call for
/// [`cancel_apply`].
///
/// Not checked at the writer: the agent session is checked before the request is queued,
/// not under the Daemon's reservation lock (that needs a wire change; the parameters belong
/// to the Terminal and follow its session).
pub(crate) async fn apply_startup_parameters(
    core: Arc<Core>,
    host: String,
    id: String,
    parameters: Vec<String>,
    agent_session: String,
    epoch: u64,
    op: u64,
) -> Result<bool, FfiError> {
    if !lk(&core.applies).ops.contains_key(&op) {
        return Err(FfiError::internal("startup parameters operation not begun"));
    }
    let r = apply_inner(&core, host, id, parameters, agent_session, epoch, op).await;
    lk(&core.applies).ops.remove(&op);
    r
}

async fn apply_inner(
    core: &Arc<Core>,
    host: String,
    id: String,
    parameters: Vec<String>,
    agent_session: String,
    epoch: u64,
    op: u64,
) -> Result<bool, FfiError> {
    let terminal = terminal_id(&id)?;
    let list = check_parameters(parameters)?;
    // No capability: every Daemon of this pin has Startup Parameters.
    let t = request::target_checked(core, &host, &[], |h| {
        params_fence(h, epoch, &id, &agent_session)
    })?;
    let msg = relaunch_msg(terminal, Change::Parameters(list));
    let req = {
        let mut a = lk(&core.applies);
        if matches!(a.ops.get(&op), Some(Op::Cancelled)) {
            return Err(FfiError::Stale {
                reason: "cancelled".into(),
            });
        }
        let req = t
            .channel
            .request_by(&msg, Some(PARAMS_SEND_BY), RELAUNCH_TIMEOUT);
        if let Some(rid) = req.id() {
            a.ops.insert(op, Op::Sent(t.channel.clone(), rid));
        }
        req
    };
    let v = request::outcome(req.await).map_err(crate::error::refusal)?;
    relaunched(&v)
}

/// Closes Terminal `id` of Host `host` (removes it when it already ended), on session
/// `epoch` of the Host only. `persistent`: the user confirmed that also a persistent one ends.
pub(crate) async fn close_terminal(
    core: Arc<Core>,
    host: String,
    id: String,
    persistent: bool,
    epoch: u64,
) -> Result<(), FfiError> {
    let terminal = terminal_id(&id)?;
    // No feature gates the usual Close (`term` is every Daemon's).
    let (msg, needs): (_, &[&str]) = match persistent {
        true => (
            ClientMsg::TermEndPersistent { terminal },
            &[cap::TERM_PERSISTENT],
        ),
        false => (ClientMsg::TermClose { terminal }, &[]),
    };
    let t = request::target_checked(&core, &host, needs, |h| fence(h, epoch, &id, false))?;
    t.call(&msg, CLOSE_TIMEOUT).await?;
    Ok(())
}

/// Marks Terminal `id` of Host `host` as persistent, or removes the mark, on session `epoch`
/// of the Host only.
pub(crate) async fn persist_terminal(
    core: Arc<Core>,
    host: String,
    id: String,
    on: bool,
    epoch: u64,
) -> Result<(), FfiError> {
    let terminal = terminal_id(&id)?;
    let key = ottiri_protocol::terminal_meta::PERSISTENT_KEY;
    let msg = ClientMsg::TermUpdate {
        terminal,
        session_id: None,
        meta: Some([(key.to_owned(), on.into())].into_iter().collect()),
    };
    let needs = &[cap::TERM_PERSISTENT];
    let t = request::target_checked(&core, &host, needs, |h| fence(h, epoch, &id, false))?;
    t.call(&msg, crate::rename::RENAME_TIMEOUT).await?;
    Ok(())
}

/// Relaunches agent Terminal `id` of Host `host` with `skipPermissions` = `skip`, on session
/// `epoch` of the Host only. `false`: it already had that value, nothing was restarted.
pub(crate) async fn relaunch_terminal(
    core: Arc<Core>,
    host: String,
    id: String,
    skip: bool,
    epoch: u64,
) -> Result<bool, FfiError> {
    let terminal = terminal_id(&id)?;
    let t = request::target_checked(&core, &host, &[cap::TERM_RELAUNCH], |h| {
        fence(h, epoch, &id, true)
    })?;
    let v = t
        .call(
            &relaunch_msg(terminal, Change::Skip(skip)),
            RELAUNCH_TIMEOUT,
        )
        .await?;
    relaunched(&v)
}

/// `relaunched` of a `term.relaunch` answer (`{pid, relaunched}`).
fn relaunched(v: &Value) -> Result<bool, FfiError> {
    v.get("relaunched")
        .and_then(Value::as_bool)
        .ok_or_else(|| FfiError::internal("a term.relaunch answer without `relaunched`"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn relaunch_answers() {
        assert_eq!(relaunched(&json!({"pid": 4, "relaunched": true})), Ok(true));
        assert_eq!(
            relaunched(&json!({"pid": null, "relaunched": false})),
            Ok(false)
        );
        assert!(matches!(
            relaunched(&json!({"pid": 4})),
            Err(FfiError::Internal { .. })
        ));
    }

    #[test]
    fn relaunch_messages_send_one_setting() {
        let id = uuid::Uuid::nil();
        let json = |c| serde_json::to_value(relaunch_msg(id, c)).unwrap();
        let skip = json(Change::Skip(true));
        assert_eq!(skip["t"], "term.relaunch");
        assert_eq!(skip["skipPermissions"], true);
        assert!(skip.get("startupParameters").is_none(), "{skip}");
        let params = json(Change::Parameters(vec!["--model opus".into()]));
        assert_eq!(params["startupParameters"], json!(["--model opus"]));
        assert!(params.get("skipPermissions").is_none(), "{params}");
        let clear = json(Change::Parameters(vec![]));
        assert_eq!(clear["startupParameters"], json!([]));
        assert!(clear.get("skipPermissions").is_none(), "{clear}");
    }

    #[test]
    fn params_checked_before_sending() {
        let reason =
            |l: Vec<&str>| match check_parameters(l.into_iter().map(String::from).collect()) {
                Err(FfiError::InvalidParameter { reason }) => reason,
                other => panic!("{other:?}"),
            };
        assert_eq!(reason(vec!["  "]), "empty");
        assert_eq!(reason(vec![&format!("--{}", "a".repeat(199))]), "too-long");
        assert_eq!(reason(vec!["--a\tb"]), "control");
        let seventeen: Vec<String> = (0..17).map(|i| format!("--p{i}")).collect();
        assert_eq!(
            reason(seventeen.iter().map(String::as_str).collect()),
            "too-many"
        );
        assert_eq!(reason(vec!["--a", " --a "]), "duplicate");
        assert_eq!(
            check_parameters(vec![" --model opus ".into(), "--effort high".into()]),
            Ok(vec!["--model opus".into(), "--effort high".into()])
        );
        assert_eq!(check_parameters(vec![]), Ok(vec![]));
    }

    #[test]
    fn check_startup_parameter_rules() {
        let r = |t: &str| match crate::check_startup_parameter(t.into()) {
            Ok(e) => Ok(e),
            Err(FfiError::InvalidParameter { reason }) => Err(reason),
            Err(e) => panic!("{e:?}"),
        };
        assert_eq!(r("  --model opus "), Ok("--model opus".into()));
        assert_eq!(r(" \t "), Err("empty".into()));
        let ok = format!("--{}", "a".repeat(198));
        assert_eq!(r(&ok), Ok(ok.clone()));
        assert_eq!(r(&format!("--{}", "a".repeat(199))), Err("too-long".into()));
        // A multibyte character at the edge counts in bytes.
        assert_eq!(
            r(&format!("--{}é", "a".repeat(197))),
            Err("too-long".into())
        );
        for c in ["--a\tb", "--a\nb", "--a\u{7f}b", "--a\u{85}b"] {
            assert_eq!(r(c), Err("control".into()), "{c:?}");
        }
    }

    #[test]
    fn ids_are_checked_before_anything_is_sent() {
        assert!(terminal_id("6f1c1a52-77d4-4f43-9a8e-4b8f0c0a2d11").is_ok());
        assert!(matches!(
            terminal_id("nope"),
            Err(FfiError::Internal { .. })
        ));
    }
}
