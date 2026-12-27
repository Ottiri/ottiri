//! Stop: the phone ends the turn an agent Terminal works on (`term.stop`); the Daemon types Esc
//! without taking the Terminal's size.
//!
//! The request names the working status the person saw (its stamp). It goes out only on the Host
//! session the person tapped in, and the Daemon refuses it when that turn is over, so a Stop
//! that comes late never meets the next turn, a question or an idle agent.

use crate::error::FfiError;
use crate::request;
use crate::ring::Core;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{ClientMsg, STOP_NOT_NOW, STOP_NOT_WORKING};
use std::sync::Arc;
use std::time::Duration;

/// How long a `term.stop` waits for the Daemon (it only queues a key).
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// What became of a Stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum StopOutcome {
    /// The Daemon typed the key; the status and the conversation show the end.
    Asked,
    /// That turn is over already: nothing was typed.
    NotWorking,
    /// The agent shows something else on its screen: only the Terminal View can stop it now.
    NotNow,
}

/// Stops the turn of Terminal `id` of Host `host` seen working since `status_at_ms`, on session
/// `epoch` of the Host only.
pub(crate) async fn stop_agent(
    core: Arc<Core>,
    host: String,
    id: String,
    status_at_ms: u64,
    epoch: u64,
) -> Result<StopOutcome, FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let t = request::target_checked(&core, &host, &[cap::TERM_STOP], |h| {
        if h.epoch() == epoch {
            Ok(())
        } else {
            Err(FfiError::Stale {
                reason: "session".into(),
            })
        }
    })?;
    let stop = ClientMsg::TermStop {
        terminal,
        status_at_ms,
    };
    outcome(t.call(&stop, STOP_TIMEOUT).await)
}

fn outcome(r: Result<serde_json::Value, FfiError>) -> Result<StopOutcome, FfiError> {
    match r {
        Ok(_) => Ok(StopOutcome::Asked),
        Err(FfiError::Daemon { message }) if message == STOP_NOT_WORKING => {
            Ok(StopOutcome::NotWorking)
        }
        Err(FfiError::Daemon { message }) if message == STOP_NOT_NOW => Ok(StopOutcome::NotNow),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_answers_map() {
        assert_eq!(outcome(Ok(serde_json::Value::Null)), Ok(StopOutcome::Asked));
        let said = |m: &str| outcome(Err(FfiError::Daemon { message: m.into() }));
        assert_eq!(said(STOP_NOT_WORKING), Ok(StopOutcome::NotWorking));
        assert_eq!(said(STOP_NOT_NOW), Ok(StopOutcome::NotNow));
        assert!(said("no such terminal").is_err());
        assert_eq!(
            outcome(Err(FfiError::HostOffline)),
            Err(FfiError::HostOffline)
        );
    }

    #[test]
    fn the_mobile_sends_stops() {
        assert!(crate::channel::mobile_sends(&ClientMsg::TermStop {
            terminal: uuid::Uuid::nil(),
            status_at_ms: 1,
        }));
    }
}
