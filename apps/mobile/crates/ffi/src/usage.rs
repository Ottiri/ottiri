//! Agent-subscription usage from a Host: what the Host's own Daemon reads
//! from its home about Claude Code's and Codex's rate limits.
//!
//! - **Reads only.** Three `call` methods a Mobile may make (the Daemon's `MOBILE_CALLS`):
//!   whether Claude Code's statusline hook is set up, Claude's account-wide 5-hour and weekly
//!   limits, and Codex's limits from its last run. Nothing else goes through here: the app
//!   names one of [`UsageRead`], never a method.
//! - **The answer as JSON.** The Daemon's answer is handed to the app as it came, and the app
//!   reads it defensively: an older or newer Daemon may leave fields out or add some.
//! - **Not sent, or refused.** As for any request ([`crate::request`]); an unanswered read is
//!   simply offline or timed out. An older Daemon that does not allow these for a phone
//!   answers with an error ([`FfiError::Daemon`]).

use crate::error::FfiError;
use crate::request::{self, LIST_TIMEOUT};
use crate::ring::Core;
use ottiri_protocol::msg::ClientMsg;
use serde_json::json;
use std::sync::Arc;

/// One usage read the app can ask a Host for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UsageRead {
    /// Whether Claude Code's statusline hook writes usage on the Host (`probe_statusline_setup`).
    StatuslineSetup,
    /// Claude's 5-hour and weekly limits (`get_global_rate_limits`).
    ClaudeRateLimits,
    /// Codex's limits as of its last run (`get_codex_usage`).
    CodexUsage,
}

impl UsageRead {
    /// The Daemon's `call` method.
    pub(crate) fn method(self) -> &'static str {
        match self {
            UsageRead::StatuslineSetup => "probe_statusline_setup",
            UsageRead::ClaudeRateLimits => "get_global_rate_limits",
            UsageRead::CodexUsage => "get_codex_usage",
        }
    }
}

/// The Daemon's answer to `read` on Host `host`, as JSON text. Needs the Host's session to
/// be Ready.
pub(crate) async fn read_usage(
    core: Arc<Core>,
    host: String,
    read: UsageRead,
) -> Result<String, FfiError> {
    let t = request::target(&core, &host, &[])?;
    let msg = ClientMsg::Call {
        method: read.method().into(),
        params: json!({}),
    };
    // `get_codex_usage` walks every Codex rollout: as long as a Project list.
    let v = request::read_outcome(t.channel.request(&msg, LIST_TIMEOUT).await)?;
    serde_json::to_string(&v).map_err(FfiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_name_the_mobile_methods() {
        assert_eq!(
            [
                UsageRead::StatuslineSetup,
                UsageRead::ClaudeRateLimits,
                UsageRead::CodexUsage
            ]
            .map(UsageRead::method),
            [
                "probe_statusline_setup",
                "get_global_rate_limits",
                "get_codex_usage"
            ]
        );
    }
}
