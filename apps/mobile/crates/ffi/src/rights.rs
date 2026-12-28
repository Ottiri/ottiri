//! Agent access from the phone (ADR-0012): one change of a Terminal's
//! rights, `term.rights` with one of the six changes a Desktop may send (add a Link, set
//! whether it may answer Permission Prompts, remove it, Control on or off, give or decline a
//! request). The Daemon records the grantor as `{"kind":"mobile"}` and answers with the
//! holder's rights as this phone is shown them; every viewer sees the change in the next
//! Terminal list, which the Daemon sends before the answer.
//!
//! - **Only with the capability.** `term.rights.mobile` must be in both hellos (this app
//!   lists it in every hello, [`crate::caps::MOBILE_CAPABILITIES`]); without it, or without
//!   `agent.control`, the change is [`FfiError::Unsupported`], nothing sent.
//! - **The biometric check is the app's.** An enabling change (Control on, a new Link,
//!   Answer prompts on, a grant) needs a fresh confirmation of that exact change in the app;
//!   the Daemon cannot observe it (ADR-0004). What this module adds is the fence
//!   that makes one confirmation send one change, and only the change confirmed:
//! - **The fence is here, at the queue and at write start**. [`change_rights`]
//!   takes the frozen change and the [`RightsBasis`] it was confirmed against: the Host's
//!   session (`session_epoch`) and its rights revision
//!   ([`crate::types::HostView::rights_revision`]: it moves with every list that changes
//!   which Terminals are listed, whether one runs an agent or has ended, or anyone's rights).
//!   Under the lock that captures the session's channel it checks both again, plus the
//!   holder (listed, a direct agent, running), the target (listed, a direct agent, on this
//!   Host), the request (still pending) and that the right is still in the state the change
//!   expects; anything else is [`FfiError::Stale`] and nothing is sent. The frame is queued
//!   under that same lock with a write gate (`crate::channel::Gate`): when the session's
//!   writer reaches it, the same check runs again under the same locks, together with the
//!   withdrawal and the deadlines, and only then is the frame marked as being written. A list
//!   that arrives while the frame waits behind others stops it.
//! - **One confirmation, one frame.** The app's confirmation step mints a token ([`begin`])
//!   for the exact change (Host, holder, change: [`digest`]) and passes it with the change.
//!   A token is good for one call of that change: another change is `Stale { mismatch }`, a
//!   second call `Stale { used }`. [`cancel`] withdraws it until the writer marks the frame
//!   (the App lock, a trip to the background, a closed sheet); so does [`withdraw_all`] when
//!   the app leaves the foreground. A withdrawn change is never written:
//!   `Stale { cancelled }`. A confirmed change also carries a short send deadline
//!   ([`RIGHTS_SEND_BY`]): past it, it is never written ([`FfiError::Timeout`]).
//! - **Not proof of a biometric.** The state fence and the token prove that the app's own
//!   gate let this exact change through once, against the state it showed. They are not
//!   proof that a biometric check happened: that check is in the app alone.
//! - **Outcome.** `Ok` is the holder's rights after the change. A refusal in the form
//!   `<code>: <message>` (ottiri-protocol `ErrorCode`) is [`FfiError::Rights`]; any other
//!   refusal stays [`FfiError::Daemon`]. Written without an answer: `Indeterminate`.

use crate::channel::{Channel, Gate};
use crate::error::FfiError;
use crate::request;
use crate::ring::{lk, Core};
use crate::types::{RightsView, TerminalView};
use ottiri_protocol::agent_control::{ErrorCode, RightsChange, TerminalRef, TerminalRights};
use ottiri_protocol::cap;
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::ring::{Role, SignKey};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// How long a rights change waits for the Daemon (a durable save of one or two records).
pub(crate) const RIGHTS_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a confirmed change may wait for the session's writer: past it, it is never
/// written ([`FfiError::Timeout`], nothing sent).
pub(crate) const RIGHTS_SEND_BY: Duration = Duration::from_secs(3);

/// One change of a Terminal's rights, as the app froze it when it asked for confirmation.
/// Terminals are ids on the holder's Host (a Link across Hosts is not built yet).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RightsChangeView {
    /// A new Link from the holder to `target` (enabling).
    LinkAdd {
        target: String,
        answer_prompts: bool,
    },
    /// Whether the holder's Link to `target` may answer Permission Prompts (on: enabling).
    LinkSetAnswer {
        target: String,
        answer_prompts: bool,
    },
    /// Removes the holder's Link to `target`.
    LinkRemove { target: String },
    /// Control on (enabling) or off.
    Control { on: bool },
    /// Gives pending request `request`; for a Link, to `target` (the person's pick; `None`:
    /// the target the request names) with `answer_prompts` as the person chose (enabling).
    Grant {
        request: String,
        target: Option<String>,
        answer_prompts: bool,
    },
    /// Declines pending request `request`.
    Decline { request: String },
}

impl RightsChangeView {
    /// Whether it gives a right (needs a fresh confirmation in the app; the app's
    /// `isEnabling` in `src/ui/access.ts` is the same rule, tested against the same cases).
    #[cfg(test)]
    pub(crate) fn is_enabling(&self) -> bool {
        match self {
            RightsChangeView::LinkAdd { .. } | RightsChangeView::Grant { .. } => true,
            RightsChangeView::LinkSetAnswer { answer_prompts, .. } => *answer_prompts,
            RightsChangeView::Control { on } => *on,
            RightsChangeView::LinkRemove { .. } | RightsChangeView::Decline { .. } => false,
        }
    }
}

/// What a change was confirmed against: the Host's session and its rights revision, both as
/// the app read them from the snapshot it showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct RightsBasis {
    pub session_epoch: u64,
    pub rights_revision: u64,
}

fn id(s: &str, what: &str) -> Result<Uuid, FfiError> {
    s.parse()
        .map_err(|_| FfiError::internal(format!("not a {what} id")))
}

/// The wire change for `c` (ids checked).
pub(crate) fn wire_change(c: &RightsChangeView) -> Result<RightsChange, FfiError> {
    let local = |t: &str| id(t, "Terminal").map(TerminalRef::local);
    Ok(match c {
        RightsChangeView::LinkAdd {
            target,
            answer_prompts,
        } => RightsChange::LinkAdd {
            target: local(target)?,
            answer_prompts: *answer_prompts,
        },
        RightsChangeView::LinkSetAnswer {
            target,
            answer_prompts,
        } => RightsChange::LinkSetAnswer {
            target: local(target)?,
            answer_prompts: *answer_prompts,
        },
        RightsChangeView::LinkRemove { target } => RightsChange::LinkRemove {
            target: local(target)?,
        },
        RightsChangeView::Control { on } => RightsChange::Control { on: *on },
        RightsChangeView::Grant {
            request,
            target,
            answer_prompts,
        } => RightsChange::Grant {
            request: id(request, "request")?,
            target: target.as_deref().map(local).transpose()?,
            answer_prompts: *answer_prompts,
        },
        RightsChangeView::Decline { request } => RightsChange::Decline {
            request: id(request, "request")?,
        },
    })
}

/// The `term.rights` for holder `holder` and change `c`.
pub(crate) fn rights_msg(holder: Uuid, c: &RightsChangeView) -> Result<ClientMsg, FfiError> {
    Ok(ClientMsg::TermRights {
        terminal: holder,
        change: wire_change(c)?,
    })
}

fn stale(reason: &str) -> FfiError {
    FfiError::Stale {
        reason: reason.into(),
    }
}

/// A Terminal a right may name or be held by: listed, running, a direct agent.
fn live_agent<'a>(list: &'a [TerminalView], id: &str) -> Option<&'a TerminalView> {
    list.iter()
        .find(|t| t.id == id)
        .filter(|t| t.agent.is_some() && t.exit_code.is_none())
}

fn link_of<'a>(r: Option<&'a RightsView>, target: &str) -> Option<&'a crate::types::LinkView> {
    r?.links
        .iter()
        .find(|l| l.target.host.is_none() && l.target.terminal == target)
}

/// The fence (see the module docs), on Host `host`'s current list, for holder `holder`.
pub(crate) fn fence(
    host: &crate::hosts::Host,
    basis: RightsBasis,
    holder: &str,
    c: &RightsChangeView,
) -> Result<(), FfiError> {
    if host.epoch() != basis.session_epoch {
        return Err(stale("session"));
    }
    let list = host.current_terminals().ok_or_else(|| stale("session"))?;
    if host.rights_revision() != basis.rights_revision {
        return Err(stale("rights"));
    }
    let h = live_agent(list, holder).ok_or_else(|| stale("terminal"))?;
    let rights = h.rights.as_ref();
    let target_ok = |t: &str| t != holder && live_agent(list, t).is_some();
    let request = |r: &str| {
        rights
            .and_then(|x| x.requests.iter().find(|q| q.id == r))
            .ok_or_else(|| stale("request"))
    };
    match c {
        RightsChangeView::LinkAdd { target, .. } => {
            if !target_ok(target) {
                return Err(stale("target"));
            }
            if link_of(rights, target).is_some() {
                return Err(stale("rights"));
            }
        }
        RightsChangeView::LinkSetAnswer {
            target,
            answer_prompts,
        } => {
            if !target_ok(target) {
                return Err(stale("target"));
            }
            match link_of(rights, target) {
                Some(l) if l.answer_prompts != *answer_prompts => {}
                _ => return Err(stale("rights")),
            }
        }
        // A Link this phone is shown, to a Terminal it may have ended: the Daemon removes it.
        RightsChangeView::LinkRemove { target } => {
            if link_of(rights, target).is_none() {
                return Err(stale("rights"));
            }
        }
        RightsChangeView::Control { on } => {
            if rights.is_some_and(|r| r.control) == *on {
                return Err(stale("rights"));
            }
        }
        RightsChangeView::Grant {
            request: r, target, ..
        } => {
            let q = request(r)?;
            match (&q.right, target) {
                (crate::types::RequestedRightView::Link { .. }, Some(t)) => {
                    if !target_ok(t) {
                        return Err(stale("target"));
                    }
                }
                // "Pick one" (no target this phone is shown): a pick is needed.
                (crate::types::RequestedRightView::Link { target: None, .. }, None) => {
                    return Err(stale("target"));
                }
                (
                    crate::types::RequestedRightView::Link {
                        target: Some(named),
                        ..
                    },
                    None,
                ) => {
                    if named.host.is_some() || !target_ok(&named.terminal) {
                        return Err(stale("target"));
                    }
                }
                (crate::types::RequestedRightView::Control, Some(_)) => {
                    return Err(FfiError::internal("a Control request has no target"));
                }
                (crate::types::RequestedRightView::Control, None) => {}
                // Kinds this phone does not give (a Ring removal is given at a computer, an
                // unknown kind not at all): Decline only.
                (
                    crate::types::RequestedRightView::RingRemove { .. }
                    | crate::types::RequestedRightView::Other { .. },
                    _,
                ) => {
                    return Err(stale("request"));
                }
            }
        }
        RightsChangeView::Decline { request: r } => {
            request(r)?;
        }
    }
    Ok(())
}

/// Rights changes by the app's operation id, from [`begin`] until the call ends.
#[derive(Default)]
pub(crate) struct Ops {
    next: u64,
    ops: HashMap<u64, Op>,
}

enum Op {
    /// Begun for exactly one change (its [`digest`]); no call has taken it yet.
    Begun([u8; 32]),
    /// A call took it and checks its fence.
    Claimed,
    /// Withdrawn before its frame existed: never sent. Kept until its call ends (or, never
    /// taken, until the next [`begin`] sweeps it).
    Cancelled,
    /// Its frame: the channel and the id on the wire. Checked again by its write gate.
    Sent(Channel, u64),
}

/// What one confirmation is for: the Host, the holder and the exact change (SHA-256 of
/// their canonical form). The token from [`begin`] is bound to it; a call with any other
/// change is refused (`Stale { mismatch }`).
pub(crate) fn digest(host: &str, holder: &str, c: &RightsChangeView) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for part in [host, holder, &format!("{c:?}")] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().into()
}

/// The most operation ids kept that no call took (a sheet that confirmed and then never
/// called): the oldest go first.
const OPS_MAX: usize = 64;

/// A confirmation token for one [`change_rights`] call of exactly `change` to `holder` on
/// `host`: minted by the app's confirmation step (after the person confirmed that change),
/// consumed by the write, single use. It proves only that the app's own gate let this exact
/// change through once; it is not proof of a biometric (that check is in the app only).
pub(crate) fn begin(core: &Core, host: &str, holder: &str, change: &RightsChangeView) -> u64 {
    let d = digest(host, holder, change);
    let mut o = lk(&core.rights_ops);
    o.next += 1;
    let op = o.next;
    if o.ops.len() >= OPS_MAX {
        let mut idle: Vec<u64> = o
            .ops
            .iter()
            .filter(|(_, v)| matches!(v, Op::Begun(_) | Op::Cancelled))
            .map(|(k, _)| *k)
            .collect();
        idle.sort_unstable();
        for k in idle.into_iter().take(o.ops.len() + 1 - OPS_MAX) {
            o.ops.remove(&k);
        }
    }
    o.ops.insert(op, Op::Begun(d));
    op
}

/// Withdraws operation `op`. True: it will never be written (not taken yet, or its frame
/// still queued). False: it went out already, its call ended, or it was never begun.
pub(crate) fn cancel(core: &Core, op: u64) -> bool {
    let sent = {
        let mut o = lk(&core.rights_ops);
        match o.ops.get_mut(&op) {
            // Its write gate sees the withdrawal too (it checks for `Sent`).
            Some(v @ Op::Sent(..)) => {
                let Op::Sent(ch, id) = std::mem::replace(v, Op::Cancelled) else {
                    unreachable!()
                };
                (ch, id)
            }
            Some(v @ (Op::Begun(_) | Op::Claimed)) => {
                *v = Op::Cancelled;
                return true;
            }
            Some(Op::Cancelled) => return true,
            None => return false,
        }
    };
    // Outside the lock: the waiter runs here.
    sent.0.cancel_queued(sent.1)
}

/// Withdraws every operation not written yet (the app left the foreground).
pub(crate) fn withdraw_all(core: &Core) {
    let ids: Vec<u64> = lk(&core.rights_ops).ops.keys().copied().collect();
    for op in ids {
        cancel(core, op);
    }
}

/// Changes the rights of Terminal `holder` of Host `host` by `change`, as confirmed against
/// `basis`, under operation `op` (from [`begin`]).
pub(crate) async fn change_rights(
    core: Arc<Core>,
    host: String,
    holder: String,
    change: RightsChangeView,
    basis: RightsBasis,
    op: u64,
) -> Result<RightsView, FfiError> {
    {
        let mut o = lk(&core.rights_ops);
        match o.ops.get_mut(&op) {
            Some(Op::Begun(d)) if *d != digest(&host, &holder, &change) => {
                // Confirmed for another change: this one was never confirmed.
                o.ops.remove(&op);
                return Err(stale("mismatch"));
            }
            Some(v @ Op::Begun(_)) => *v = Op::Claimed,
            Some(Op::Cancelled) => {
                o.ops.remove(&op);
                return Err(stale("cancelled"));
            }
            // Taken by another call, or ended: one operation sends one change.
            _ => return Err(stale("used")),
        }
    }
    let r = change_inner(&core, &host, &holder, &change, basis, op).await;
    lk(&core.rights_ops).ops.remove(&op);
    r
}

async fn change_inner(
    core: &Arc<Core>,
    host: &str,
    holder: &str,
    change: &RightsChangeView,
    basis: RightsBasis,
    op: u64,
) -> Result<RightsView, FfiError> {
    let msg = rights_msg(id(holder, "Terminal")?, change)?;
    let key = SignKey::parse(host).map_err(|_| FfiError::UnknownHost)?;
    let req = {
        // Lock order: this module's, then the Core's state, then the channel's.
        let mut o = lk(&core.rights_ops);
        if !matches!(o.ops.get(&op), Some(Op::Claimed)) {
            return Err(stale("cancelled"));
        }
        let st = core.st();
        let member = st
            .chain
            .as_ref()
            .and_then(|c| c.head().member(&key).cloned());
        if !member.is_some_and(|m| m.role == Role::Daemon) {
            return Err(FfiError::UnknownHost);
        }
        let h = st.hosts.get(&key).ok_or(FfiError::HostOffline)?;
        let channel = h.channel().ok_or(FfiError::HostOffline)?;
        let features = h.features();
        for c in [cap::AGENT_CONTROL, cap::TERM_RIGHTS_MOBILE] {
            if !features.allows(c) {
                return Err(FfiError::Unsupported {
                    capability: c.to_string(),
                });
            }
        }
        fence(h, basis, holder, change)?;
        // The same fence again when the writer reaches the frame, under the same locks, then
        // the mark that it is being written: a list, a withdrawal or the deadline that comes
        // while the frame waits behind others stops it (channel.rs, `Gate`).
        let gate: Gate = {
            let (weak, key, holder, change) = (
                Arc::downgrade(core),
                key,
                holder.to_string(),
                change.clone(),
            );
            Box::new(move |mark: &mut dyn FnMut() -> bool| {
                let core = weak.upgrade().ok_or("cancelled")?;
                let o = lk(&core.rights_ops);
                if !matches!(o.ops.get(&op), Some(Op::Sent(..))) {
                    return Err("cancelled".into());
                }
                let st = core.st();
                let h = st.hosts.get(&key).ok_or("session")?;
                fence(h, basis, &holder, &change).map_err(|e| match e {
                    FfiError::Stale { reason } => reason,
                    e => e.to_string(),
                })?;
                Ok(mark())
            })
        };
        let req = channel.request_gated_by(&msg, Some(RIGHTS_SEND_BY), RIGHTS_TIMEOUT, Some(gate));
        if let Some(rid) = req.id() {
            o.ops.insert(op, Op::Sent(channel.clone(), rid));
        }
        drop(st);
        req
    };
    let v = request::outcome(req.await).map_err(refusal)?;
    rights_of(v)
}

/// The holder's rights from a `term.rights` answer.
fn rights_of(v: Value) -> Result<RightsView, FfiError> {
    let r: TerminalRights = serde_json::from_value(v).map_err(|e| {
        FfiError::internal(format!("a term.rights answer that does not parse: {e}"))
    })?;
    Ok((&r).into())
}

/// A refusal in the agent surface's form (`<code>: <message>`, a known code) is
/// [`FfiError::Rights`]; anything else stays as it was.
pub(crate) fn refusal(e: FfiError) -> FfiError {
    let FfiError::Daemon { message } = &e else {
        return e;
    };
    match message.split_once(": ") {
        Some((code, rest)) if ErrorCode::parse(code).is_some() => FfiError::Rights {
            code: code.to_string(),
            message: rest.to_string(),
        },
        _ => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::mobile_sends;
    use serde_json::json;

    const T: &str = "00000000-0000-0000-0000-000000000002";
    const R: &str = "00000000-0000-0000-0000-000000000009";

    #[test]
    fn the_six_changes_on_the_wire() {
        let h = Uuid::from_u128(1);
        let w = |c: RightsChangeView| {
            let m = rights_msg(h, &c).unwrap();
            assert!(mobile_sends(&m), "{m:?}");
            serde_json::to_value(m).unwrap()
        };
        let base = |change: Value| json!({"t": "term.rights", "terminal": h, "change": change});
        assert_eq!(
            w(RightsChangeView::LinkAdd {
                target: T.into(),
                answer_prompts: false
            }),
            base(json!({"op": "link-add", "target": {"terminal": T}, "answerPrompts": false}))
        );
        assert_eq!(
            w(RightsChangeView::LinkSetAnswer {
                target: T.into(),
                answer_prompts: true
            }),
            base(
                json!({"op": "link-set-answer", "target": {"terminal": T}, "answerPrompts": true})
            )
        );
        assert_eq!(
            w(RightsChangeView::LinkRemove { target: T.into() }),
            base(json!({"op": "link-remove", "target": {"terminal": T}}))
        );
        assert_eq!(
            w(RightsChangeView::Control { on: true }),
            base(json!({"op": "control", "on": true}))
        );
        assert_eq!(
            w(RightsChangeView::Grant {
                request: R.into(),
                target: Some(T.into()),
                answer_prompts: false
            }),
            base(
                json!({"op": "grant", "request": R, "target": {"terminal": T}, "answerPrompts": false})
            )
        );
        assert_eq!(
            w(RightsChangeView::Grant {
                request: R.into(),
                target: None,
                answer_prompts: false
            }),
            base(json!({"op": "grant", "request": R, "answerPrompts": false}))
        );
        assert_eq!(
            w(RightsChangeView::Decline { request: R.into() }),
            base(json!({"op": "decline", "request": R}))
        );
        assert!(matches!(
            rights_msg(h, &RightsChangeView::LinkRemove { target: "x".into() }),
            Err(FfiError::Internal { .. })
        ));
    }

    #[test]
    fn enabling_changes() {
        let t = || T.to_string();
        let on = [
            RightsChangeView::LinkAdd {
                target: t(),
                answer_prompts: false,
            },
            RightsChangeView::LinkSetAnswer {
                target: t(),
                answer_prompts: true,
            },
            RightsChangeView::Control { on: true },
            RightsChangeView::Grant {
                request: R.into(),
                target: None,
                answer_prompts: false,
            },
        ];
        let off = [
            RightsChangeView::LinkSetAnswer {
                target: t(),
                answer_prompts: false,
            },
            RightsChangeView::LinkRemove { target: t() },
            RightsChangeView::Control { on: false },
            RightsChangeView::Decline { request: R.into() },
        ];
        assert!(on.iter().all(RightsChangeView::is_enabling));
        assert!(!off.iter().any(RightsChangeView::is_enabling));
    }

    #[test]
    fn refusals_with_a_code() {
        let d = |m: &str| FfiError::Daemon { message: m.into() };
        for code in ErrorCode::ALL {
            assert_eq!(
                refusal(d(&format!("{}: why", code.as_str()))),
                FfiError::Rights {
                    code: code.as_str().into(),
                    message: "why".into()
                }
            );
        }
        let not_negotiated = "term.rights unsupported: term.rights.mobile was not negotiated";
        assert_eq!(refusal(d(not_negotiated)), d(not_negotiated));
        assert_eq!(
            refusal(d("forbidden for mobile: term.rights")),
            d("forbidden for mobile: term.rights")
        );
        assert_eq!(refusal(FfiError::HostOffline), FfiError::HostOffline);
    }

    const H: &str = "00000000-0000-0000-0000-000000000001";
    const S: &str = "00000000-0000-0000-0000-000000000003";

    fn term(id: &str, agent: Option<&str>) -> TerminalView {
        let info: ottiri_protocol::msg::TerminalInfo = serde_json::from_value(json!({
            "terminal": id, "spec": {"cwd": "/p"}, "meta": {}, "createdAtMs": 1,
            "pid": null, "exitCode": null
        }))
        .unwrap();
        let mut v = TerminalView::from(&info);
        v.agent = agent.map(String::from);
        v
    }

    fn rights(v: Value) -> Option<RightsView> {
        Some((&serde_json::from_value::<TerminalRights>(v).unwrap()).into())
    }

    /// Holder H (a link to T with answers off, a pending pick-one request R), target T, a
    /// shell S.
    fn host() -> crate::hosts::Host {
        let mut h = term(H, Some("claude"));
        h.rights = rights(json!({
            "links": [{"target": {"terminal": T}, "by": {"kind": "desktop"}}],
            "requests": [{"id": R, "right": {"kind": "link", "targetHint": "api"}}]
        }));
        crate::hosts::Host::listed_for_test(vec![h, term(T, Some("codex")), term(S, None)], 4)
    }

    fn basis(h: &crate::hosts::Host) -> RightsBasis {
        RightsBasis {
            session_epoch: 4,
            rights_revision: h.rights_revision(),
        }
    }

    fn reason(r: Result<(), FfiError>) -> String {
        match r {
            Err(FfiError::Stale { reason }) => reason,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_fence_holds_the_confirmed_state() {
        let h = host();
        let b = basis(&h);
        let ok = |c: RightsChangeView| fence(&h, b, H, &c).unwrap();
        let no = |c: RightsChangeView| reason(fence(&h, b, H, &c));
        ok(RightsChangeView::LinkSetAnswer {
            target: T.into(),
            answer_prompts: true,
        });
        ok(RightsChangeView::LinkRemove { target: T.into() });
        ok(RightsChangeView::Control { on: true });
        ok(RightsChangeView::Grant {
            request: R.into(),
            target: Some(T.into()),
            answer_prompts: true,
        });
        ok(RightsChangeView::Decline { request: R.into() });
        // The state the change expects is gone.
        assert_eq!(
            no(RightsChangeView::LinkAdd {
                target: T.into(),
                answer_prompts: false
            }),
            "rights"
        );
        assert_eq!(
            no(RightsChangeView::LinkSetAnswer {
                target: T.into(),
                answer_prompts: false
            }),
            "rights"
        );
        assert_eq!(no(RightsChangeView::Control { on: false }), "rights");
        // Targets: not a shell, not itself, listed.
        for t in [S, H, "00000000-0000-0000-0000-0000000000ff"] {
            assert_eq!(
                no(RightsChangeView::LinkAdd {
                    target: t.into(),
                    answer_prompts: false
                }),
                "target",
                "{t}"
            );
        }
        // A pick-one request needs a pick.
        assert_eq!(
            no(RightsChangeView::Grant {
                request: R.into(),
                target: None,
                answer_prompts: false
            }),
            "target"
        );
        let gone = "00000000-0000-0000-0000-0000000000aa";
        assert_eq!(
            no(RightsChangeView::Decline {
                request: gone.into()
            }),
            "request"
        );
        // The holder: listed, an agent.
        assert_eq!(
            reason(fence(&h, b, S, &RightsChangeView::Control { on: true })),
            "terminal"
        );
        assert_eq!(
            reason(fence(&h, b, gone, &RightsChangeView::Control { on: true })),
            "terminal"
        );
    }

    /// A Ring removal and a kind this phone does not know, as the Daemon sends them: mapped
    /// read-only (never Control or a Link), a broken entry dropped with the rest of the rights
    /// kept, the answered outcome passed through; the fence gives neither, only declines.
    #[test]
    fn ring_removal_and_other_kinds_are_declined_only() {
        use crate::types::{OutcomeStateView, OutcomeView, RequestStateView, RequestedRightView};
        const Q: &str = "00000000-0000-0000-0000-00000000000a";
        let mut hv = term(H, Some("claude"));
        hv.rights = rights(json!({
            "control": true,
            "links": [{"target": {"terminal": T}, "by": {"kind": "desktop"}}],
            "requests": [
                {"id": R, "right": {"kind": "ring-remove",
                    "member": {"key": "k", "name": "old-laptop", "role": "desktop", "kind": "computer"},
                    "enrollment": "e", "ring": "r", "expiresAtMs": 1_796_940_600_000u64,
                    "removal": "00000000-0000-0000-0000-0000000000bb"},
                 "reason": "sold it", "atMs": 1},
                {"id": Q, "right": {"kind": "time-travel", "when": "yesterday"}, "atMs": 2},
                {"id": "00000000-0000-0000-0000-0000000000cc", "right": {"kind": "link", "answerPrompts": "no"}, "atMs": 3},
                {"id": "00000000-0000-0000-0000-0000000000dd", "right": {"answerPrompts": true}, "atMs": 4}
            ],
            "answered": [{"id": "00000000-0000-0000-0000-0000000000ee",
                "right": {"kind": "ring-remove",
                    "member": {"key": "k", "name": "tablet", "role": "mobile", "kind": "mobile"},
                    "enrollment": "e", "ring": "r", "expiresAtMs": 9u64,
                    "removal": "00000000-0000-0000-0000-0000000000ff"},
                "state": "given", "atMs": 1, "answeredAtMs": 2,
                "outcome": {"state": "failed", "code": "member_changed"}}]
        }));
        let r = hv.rights.clone().expect("the rights stay");
        assert!(r.control);
        assert_eq!(r.links.len(), 1);
        let rights_of: Vec<_> = r.requests.iter().map(|q| q.right.clone()).collect();
        assert_eq!(
            rights_of,
            [
                RequestedRightView::RingRemove {
                    device: "old-laptop".into(),
                    expires_at_ms: 1_796_940_600_000
                },
                RequestedRightView::Other {
                    kind: "time-travel".into()
                },
            ],
            "the two broken entries are left out"
        );
        assert_eq!(r.answered[0].state, RequestStateView::Given);
        assert_eq!(
            r.answered[0].outcome,
            Some(OutcomeView {
                state: OutcomeStateView::Failed,
                code: Some("member_changed".into())
            })
        );
        let h = crate::hosts::Host::listed_for_test(vec![hv, term(T, Some("codex"))], 4);
        let b = basis(&h);
        for q in [R, Q] {
            for target in [None, Some(T.to_string())] {
                assert_eq!(
                    reason(fence(
                        &h,
                        b,
                        H,
                        &RightsChangeView::Grant {
                            request: q.into(),
                            target,
                            answer_prompts: false
                        }
                    )),
                    "request"
                );
            }
            fence(&h, b, H, &RightsChangeView::Decline { request: q.into() }).unwrap();
        }
    }

    #[test]
    fn a_moved_session_or_rights_revision_is_stale() {
        let mut h = host();
        let b = basis(&h);
        let c = RightsChangeView::Control { on: true };
        let other = RightsBasis {
            session_epoch: 5,
            ..b
        };
        assert_eq!(reason(fence(&h, other, H, &c)), "session");
        // Status and titles change nothing.
        let mut list = h.known_terminals().to_vec();
        list[1].title = Some("busy".into());
        h.relist_for_test(list.clone());
        fence(&h, b, H, &c).unwrap();
        // Any Terminal's rights do (here the target's: a Control on another Terminal).
        list[1].rights = rights(json!({"control": true}));
        h.relist_for_test(list.clone());
        assert_eq!(reason(fence(&h, b, H, &c)), "rights");
        // The holder ended.
        let mut h = host();
        let b = basis(&h);
        let mut list = h.known_terminals().to_vec();
        list[0].exit_code = Some(0);
        h.relist_for_test(list);
        let b2 = basis(&h);
        assert_ne!(b, b2);
        assert_eq!(reason(fence(&h, b2, H, &c)), "terminal");
    }

    #[test]
    fn answers_map_to_views() {
        let v = json!({"links": [{"target": {"terminal": T}, "answerPrompts": true,
            "by": {"kind": "mobile"}, "atMs": 5}], "control": true,
            "requests": [{"id": R, "right": {"kind": "link", "targetHint": "the api one"}, "atMs": 7}]});
        let r = rights_of(v).unwrap();
        assert!(r.control);
        assert_eq!(r.links[0].by, crate::types::GrantorView::Mobile);
        assert!(r.links[0].answer_prompts);
        assert_eq!(
            r.requests[0].right,
            crate::types::RequestedRightView::Link {
                target: None,
                target_hint: Some("the api one".into()),
                answer_prompts: false
            }
        );
        assert_eq!(
            rights_of(json!({})).unwrap(),
            (&TerminalRights::default()).into()
        );
        assert!(rights_of(json!("x")).is_err());
    }
}

#[cfg(test)]
#[path = "rights_properties.rs"]
mod properties;
