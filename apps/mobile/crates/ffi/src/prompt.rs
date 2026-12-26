//! Permission Prompt buttons: the phone answers the prompt an agent Terminal shows with
//! one of its options (`term.answer`); the Daemon types that option's key without taking the
//! Terminal's size.
//!
//! - **Whoever answers first wins.** Each showing of a prompt has an id (the Daemon's); an
//!   answer names it. The Daemon refuses one whose prompt is no longer current: answered at a
//!   Desktop or another phone, typed at, or gone ([`PROMPT_ANSWERED`]).
//! - **A local fence first** (as in control.rs): the answer goes out only on the Host session
//!   the user tapped in (`session_epoch`; otherwise [`FfiError::Stale`]), and only while that
//!   session's current list still shows prompt `id` with option `option`. Otherwise nothing
//!   is sent and the outcome is [`AnswerOutcome::AlreadyAnswered`]: the list the phone has
//!   already says the prompt changed.
//! - **The list changed under the phone.** The Daemon's [`PROMPT_ANSWERED`] and
//!   [`PROMPT_NO_OPTION`] are [`AnswerOutcome::AlreadyAnswered`] too: the newer list follows.
//! - **Outcome unknown.** An answer written without a reply is [`FfiError::Indeterminate`]:
//!   the key may have been typed; the next list shows it.

use crate::error::FfiError;
use crate::request;
use crate::ring::Core;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{ClientMsg, PROMPT_ANSWERED, PROMPT_NO_OPTION};
use std::sync::Arc;
use std::time::Duration;

/// How long a `term.answer` waits for the Daemon (it only queues a key).
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// What became of an answer the Daemon could have typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AnswerOutcome {
    /// The Daemon typed the option's key; the next list drops the prompt.
    Answered,
    /// The prompt is no longer the one shown (someone answered or typed first, or it went
    /// away): nothing was typed.
    AlreadyAnswered,
}

/// Whether the Host's current list shows prompt `prompt` with an option `option` on
/// Terminal `id`. `Stale` when the Host's session is no longer number `epoch`. Checked under
/// the lock that captures the session's channel, so the answer goes out on that session, for
/// what its list shows, or not at all.
fn fence(
    host: &crate::hosts::Host,
    epoch: u64,
    id: &str,
    prompt: u64,
    option: u32,
) -> Result<bool, FfiError> {
    if host.epoch() != epoch {
        return Err(FfiError::Stale {
            reason: "session".into(),
        });
    }
    Ok(host
        .current_terminal(id)
        .and_then(|t| t.prompt.as_ref())
        .is_some_and(|p| p.id == prompt && (option as usize) < p.options.len()))
}

/// Answers prompt `prompt` of Terminal `id` of Host `host` with option `option` (0-based), on
/// session `epoch` of the Host only.
pub(crate) async fn answer_prompt(
    core: Arc<Core>,
    host: String,
    id: String,
    prompt: u64,
    option: u32,
    epoch: u64,
) -> Result<AnswerOutcome, FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let mut shown = false;
    let t = request::target_checked(&core, &host, &[cap::AGENT_PROMPT], |h| {
        shown = fence(h, epoch, &id, prompt, option)?;
        Ok(())
    })?;
    if !shown {
        // The list this phone has already dropped it: nothing is sent.
        return Ok(AnswerOutcome::AlreadyAnswered);
    }
    outcome(
        t.call(
            &ClientMsg::TermAnswer {
                terminal,
                prompt,
                option,
            },
            ANSWER_TIMEOUT,
        )
        .await,
    )
}

/// The Daemon's reply as an [`AnswerOutcome`] (see the module docs).
fn outcome(r: Result<serde_json::Value, FfiError>) -> Result<AnswerOutcome, FfiError> {
    match r {
        Ok(_) => Ok(AnswerOutcome::Answered),
        Err(FfiError::Daemon { message })
            if message == PROMPT_ANSWERED || message == PROMPT_NO_OPTION =>
        {
            Ok(AnswerOutcome::AlreadyAnswered)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::mobile_sends;
    use serde_json::json;

    #[test]
    fn daemon_errors_map() {
        assert_eq!(outcome(Ok(json!(null))), Ok(AnswerOutcome::Answered));
        for m in [PROMPT_ANSWERED, PROMPT_NO_OPTION] {
            assert_eq!(
                outcome(Err(FfiError::Daemon { message: m.into() })),
                Ok(AnswerOutcome::AlreadyAnswered),
                "{m}"
            );
        }
        // Other refusals pass through: the role, an unknown Terminal.
        for m in ["forbidden for mobile: term.answer", "no such terminal"] {
            let e = FfiError::Daemon { message: m.into() };
            assert_eq!(outcome(Err(e.clone())), Err(e));
        }
        // Not sent, or sent without a reply: as the channel said.
        let ind = FfiError::Indeterminate {
            reason: "timeout".into(),
        };
        let got = outcome(Err(ind.clone())).unwrap_err();
        assert!(got.is_indeterminate());
        assert_eq!(got, ind);
        assert_eq!(
            outcome(Err(FfiError::HostOffline)),
            Err(FfiError::HostOffline)
        );
    }

    #[test]
    fn the_mobile_sends_answers() {
        assert!(mobile_sends(&ClientMsg::TermAnswer {
            terminal: uuid::Uuid::nil(),
            prompt: 1,
            option: 0,
        }));
    }
}
