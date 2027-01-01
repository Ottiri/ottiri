//! The skills and own commands an agent offers (`term.commands`), which complete a reply.

use crate::error::FfiError;
use crate::request;
use crate::ring::Core;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{AgentCommand, ClientMsg};
use std::sync::Arc;
use std::time::Duration;

/// How long the Daemon may read the folders.
const TIMEOUT: Duration = Duration::from_secs(10);

/// One skill or own command.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentCommandView {
    /// What it is called: `tidy`, `plugin:tidy`.
    pub name: String,
    /// What a message starts with to call it: `/tidy`, or `$tidy` for Codex.
    pub text: String,
    /// What it says about itself, or empty.
    pub about: String,
}

pub(crate) async fn agent_commands(
    core: Arc<Core>,
    host: String,
    id: String,
) -> Result<Vec<AgentCommandView>, FfiError> {
    let terminal = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let t = request::target(&core, &host, &[cap::TERM_COMMANDS])?;
    let list = t
        .call(&ClientMsg::TermCommands { terminal }, TIMEOUT)
        .await?;
    read(list)
}

fn read(list: serde_json::Value) -> Result<Vec<AgentCommandView>, FfiError> {
    let list: Vec<AgentCommand> =
        serde_json::from_value(list).map_err(|e| FfiError::internal(e.to_string()))?;
    let view = |it: AgentCommand| AgentCommandView {
        name: it.name,
        text: it.text,
        about: it.about,
    };
    // The phone could not show what the others open in the agent's terminal.
    let here = list.into_iter().filter(|it| !it.in_terminal);
    Ok(here.map(view).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_read_and_the_question_may_be_sent() {
        let list = read(serde_json::json!([
            { "name": "mcp", "text": "/mcp", "in_terminal": true },
            { "name": "tidy", "text": "$tidy" }
        ]))
        .unwrap();
        assert_eq!(
            (list[0].text.as_str(), list[0].about.as_str()),
            ("$tidy", "")
        );
        assert!(read(serde_json::json!({ "name": "tidy" })).is_err());
        let terminal = uuid::Uuid::nil();
        assert!(crate::channel::mobile_sends(&ClientMsg::TermCommands {
            terminal
        }));
    }
}
