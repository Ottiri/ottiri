//! One request to a Host's Daemon, for the app's async exports (a new chat; Close and
//! Relaunch next). A thin layer over the Host session's [`Channel`]: it finds the Host's
//! current session and turns the channel's outcome into an [`FfiError`] the app can act on.
//!
//! **Sent or not.** The split the channel makes survives the mapping:
//! - nothing reached the Daemon: [`FfiError::UnknownHost`], [`FfiError::HostOffline`],
//!   [`FfiError::Unsupported`], [`FfiError::Busy`], [`FfiError::Timeout`] (it waited in the
//!   queue past its deadline). Safe to retry.
//! - it was written and no answer came: [`FfiError::Indeterminate`]. The Daemon may have
//!   acted on it; check before retrying.
//! - the Daemon answered: `Ok` or [`FfiError::Daemon`].
//!
//! Deadlines, cancellation and the bound on waiting requests are the channel's: the future
//! cancels its request when dropped, and a late answer is ignored.

use crate::channel::{Channel, NotSent, Reply, RequestError, Unanswered};
use crate::error::FfiError;
use crate::ring::Core;
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::ring::{Role, SignKey};
use serde_json::Value;
use std::time::Duration;

/// How long a `term.open` waits for the Daemon (it starts a process and saves it).
pub(crate) const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a Project list waits (`list_codex_projects` reads every Codex rollout).
pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// A Host's current session, ready for requests.
pub(crate) struct Target {
    pub(crate) key: SignKey,
    pub(crate) channel: Channel,
}

/// The Host `host_b64` names, if it is a Host of this Ring whose session is Ready. The
/// feature each capability in `needs` gates must be on ([`HostFeatures::allows`]).
///
/// [`HostFeatures::allows`]: crate::caps::HostFeatures::allows
pub(crate) fn target(core: &Core, host_b64: &str, needs: &[&str]) -> Result<Target, FfiError> {
    target_checked(core, host_b64, needs, |_| Ok(()))
}

/// [`target`], and `check` on the Host under the same lock that captures its session's
/// channel: what `check` saw is what the request goes out on.
pub(crate) fn target_checked(
    core: &Core,
    host_b64: &str,
    needs: &[&str],
    check: impl FnOnce(&crate::hosts::Host) -> Result<(), FfiError>,
) -> Result<Target, FfiError> {
    let key = SignKey::parse(host_b64).map_err(|_| FfiError::UnknownHost)?;
    let st = core.st();
    let member = st
        .chain
        .as_ref()
        .and_then(|c| c.head().member(&key).cloned());
    if !member.is_some_and(|m| m.role == Role::Daemon) {
        return Err(FfiError::UnknownHost);
    }
    let host = st.hosts.get(&key).ok_or(FfiError::HostOffline)?;
    let channel = host.channel().ok_or(FfiError::HostOffline)?;
    let features = host.features();
    if let Some(c) = needs.iter().find(|c| !features.allows(c)) {
        return Err(FfiError::Unsupported {
            capability: c.to_string(),
        });
    }
    check(host)?;
    Ok(Target { key, channel })
}

fn stale(reason: &str) -> FfiError {
    FfiError::Stale {
        reason: reason.into(),
    }
}

/// The Host's session is still number `epoch` (the one the user confirmed in), and its
/// current list has Terminal `id`; otherwise [`FfiError::Stale`] (`session`, `terminal`).
/// Used in a [`target_checked`] check, so the request goes out on that session or not at
/// all (Close and Relaunch, a Chat View reply).
pub(crate) fn fence_terminal<'h>(
    host: &'h crate::hosts::Host,
    epoch: u64,
    id: &str,
) -> Result<&'h crate::types::TerminalView, FfiError> {
    if host.epoch() != epoch {
        return Err(stale("session"));
    }
    host.current_terminal(id).ok_or_else(|| stale("terminal"))
}

/// The channel's outcome as the app sees it (see the module docs).
pub(crate) fn outcome(r: Result<Reply, RequestError>) -> Result<Value, FfiError> {
    match r {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(message)) => Err(FfiError::Daemon { message }),
        Err(RequestError::NotSent(n)) => Err(match n {
            NotSent::Closed | NotSent::WriteFailed => FfiError::HostOffline,
            NotSent::Busy => FfiError::Busy,
            NotSent::Encode(m) => FfiError::internal(m),
            NotSent::TimedOut => FfiError::Timeout,
            // Withdrawn by the app before it went out (control.rs, Startup Parameters).
            NotSent::Cancelled => FfiError::Stale {
                reason: "cancelled".into(),
            },
            // Its write gate refused it (rights.rs): what it was confirmed against moved.
            NotSent::Stale(reason) => FfiError::Stale { reason },
        }),
        Err(RequestError::Unanswered(u)) => Err(FfiError::Indeterminate {
            reason: match u {
                Unanswered::Ended => "ended",
                Unanswered::TimedOut => "timeout",
            }
            .into(),
        }),
    }
}

/// For a request that changes nothing (a list): an unanswered one is simply offline or
/// timed out.
pub(crate) fn read_outcome(r: Result<Reply, RequestError>) -> Result<Value, FfiError> {
    outcome(r).map_err(|e| match e {
        FfiError::Indeterminate { reason } if reason == "ended" => FfiError::HostOffline,
        FfiError::Indeterminate { .. } => FfiError::Timeout,
        e => e,
    })
}

impl Target {
    /// Sends `msg` and waits for the Daemon's answer, at most `timeout`. Dropping the future
    /// cancels the request.
    pub(crate) async fn call(&self, msg: &ClientMsg, timeout: Duration) -> Result<Value, FfiError> {
        outcome(self.channel.request(msg, timeout).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn outcomes_keep_sent_and_not_sent_apart() {
        assert_eq!(outcome(Ok(Ok(json!(1)))), Ok(json!(1)));
        assert_eq!(
            outcome(Ok(Err("forbidden for mobile: x".into()))),
            Err(FfiError::Daemon {
                message: "forbidden for mobile: x".into()
            })
        );
        let not_sent = [
            (NotSent::Closed, FfiError::HostOffline),
            (NotSent::WriteFailed, FfiError::HostOffline),
            (NotSent::Busy, FfiError::Busy),
            (NotSent::TimedOut, FfiError::Timeout),
        ];
        for (n, e) in not_sent {
            let got = outcome(Err(RequestError::NotSent(n))).unwrap_err();
            assert!(!got.is_indeterminate());
            assert_eq!(got, e);
        }
        for (u, reason) in [
            (Unanswered::Ended, "ended"),
            (Unanswered::TimedOut, "timeout"),
        ] {
            let got = outcome(Err(RequestError::Unanswered(u.clone()))).unwrap_err();
            assert!(got.is_indeterminate());
            assert_eq!(
                got,
                FfiError::Indeterminate {
                    reason: reason.into()
                }
            );
            // A read is never "indeterminate".
            assert!(!read_outcome(Err(RequestError::Unanswered(u)))
                .unwrap_err()
                .is_indeterminate());
        }
    }

    #[test]
    fn daemon_message_helpers() {
        let d = |m: &str| FfiError::Daemon { message: m.into() };
        assert!(d("forbidden for mobile: not a known project").is_forbidden());
        assert!(!d("a first message needs a new chat").is_forbidden());
        assert!(d("open-indeterminate: could not save").is_indeterminate());
        assert!(!d("forbidden for mobile: x").is_indeterminate());
        assert!(!FfiError::HostOffline.is_forbidden());
    }
}
