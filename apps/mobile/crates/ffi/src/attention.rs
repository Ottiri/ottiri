//! Best-effort unsent insertion acknowledgement. Viewing uses local reads only.
use crate::{error::FfiError, request, ring::Core};
use ottiri_protocol::{cap, msg::ClientMsg};
use std::{sync::Arc, time::Duration};

pub(crate) async fn acknowledge_input(
    core: Arc<Core>,
    host: String,
    id: String,
    completion_id: String,
    epoch: u64,
) -> Result<(), FfiError> {
    let terminal = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let completion_id = completion_id
        .parse()
        .map_err(|_| FfiError::internal("not a completion id"))?;
    let t = request::target_checked(&core, &host, &[cap::TERM_COMPLETION_ATTENTION], |h| {
        let t = request::fence_terminal(h, epoch, &id)?;
        if t.exit_code.is_some()
            || !t
                .agent
                .as_deref()
                .is_some_and(|a| ["claude", "codex", "pi"].contains(&a))
        {
            return Err(FfiError::Stale {
                reason: "terminal".into(),
            });
        }
        Ok(())
    })?;
    t.call(
        &ClientMsg::TermInputHandled {
            terminal,
            completion_id,
        },
        Duration::from_secs(5),
    )
    .await?;
    Ok(())
}

/// Optional action-time observation; capability gating must not invent an observation.
pub(crate) fn observed(host: &crate::hosts::Host, id: &Option<String>) -> Option<uuid::Uuid> {
    host.features()
        .completion_attention
        .then(|| id.as_ref().and_then(|s| s.parse().ok()))
        .flatten()
}
