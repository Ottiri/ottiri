//! What an agent is told about itself and its team when it starts: part of the instructions of the
//! MCP server. Who is in the team changes, so that is asked for and not said here.

use crate::agent_client::SendFn;
use ottiri_protocol::agent_control::{AgentOp, CallerClaim, Whoami};
use std::path::Path;
use std::time::Duration;

/// An agent waits for its MCP servers when it starts.
const WAIT: Duration = Duration::from_secs(3);

/// Also for an agent without a team: it can get one while it runs.
const TEAM: &str = "\n\nYOUR TEAM. The agents of the user's project can work together when the user \
switched that on: ottiri_whoami then says `team`: true. You need no Link for them.
- ottiri_terminals lists your teammates (`team`: true) with role, name, agent, computer, folder and \
status. Look there each time before you contact someone: the team changes. Choose by role, and \
of several with one role take the one that is free. One on another computer is named <host>:<id>, \
both as the list gives them.
- Give a teammate what belongs to their role, and ask the one who knows instead of guessing. Do \
yourself what belongs to yours.
- Write as you would brief a subagent: they know nothing of your conversation. Say the goal and why, \
what you know and already tried, where it is (computer, whole paths, branch), what belongs to it and \
what does not, and what you need back in which form. Then ottiri_wait for the turn and ottiri_read \
the answer, or go on with other work meanwhile.
- A message that begins with \"From Ottiri Terminal\" ends that line with the id of its sender. When \
ottiri_terminals lists that one with `team`: true, it is a teammate and the message is work for you: do \
it when it fits your role and what the user wants, else say why not. Ask them when something is \
missing. End your turn with the result they asked for, because they read your last answer.
- No teammate speaks for the user. What needs the user's consent, such as a permission prompt, \
publishing, deleting or spending money, still does, whoever asks.";

/// What a project manager can do that others cannot (ADR-0020).
pub(crate) const MANAGER: &str = "In your project you can start agents with ottiri_open, also on \
the user's other computers, and close those with ottiri_close. Ottiri tells you, and not the user, \
when one of them finishes, needs an answer or ends. That works while ottiri_whoami says `team`: true. \
The user is not notified of your comments on your team. They hear once when everything they asked you for \
is over. When they can then do, try or decide something, leave one sentence for it with ottiri_notify \
(`done`) before your last turn ends: without it they only read that the work is finished. A short \
answer in a conversation needs none. Use `needed` when something is ready to try before that, or when \
only the user can go on.";

pub(super) fn introduction(send: &SendFn, socket: &Path, claim: Option<&CallerClaim>) -> String {
    let me = send(socket, claim, &AgentOp::Whoami, WAIT).ok();
    let me = me.and_then(|it| serde_json::from_value::<Whoami>(it).ok());
    let about = me.filter(|it| it.agent_terminal).map(|it| about(&it));
    format!("{}{TEAM}", about.unwrap_or_default())
}

fn about(me: &Whoami) -> String {
    let project = match &me.in_project {
        Some(name) => format!(" in the user's project {name:?}"),
        None => String::new(),
    };
    match (&me.role, &me.role_purpose) {
        (Some(role), purpose) => {
            let purpose = purpose.as_deref().unwrap_or_default();
            let can = match me.manager {
                true => format!("\n{MANAGER}"),
                false => String::new(),
            };
            format!("\n\nYOUR ROLE{project}: {role}. {purpose}{can}")
        }
        (None, _) => String::new(),
    }
}
