//! What Ottiri knows about the Conversation of an agent, in one place. docs/adding-an-agent.md
//! says how to add one.

use super::*;
use crate::last_line::At;

/// The whole lines of the start of a session file.
pub(crate) type Lines<'a> = &'a mut dyn Iterator<Item = Value>;

/// How an agent gets a message, a picture, a command and the order to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    /// Not at all: its Conversation can be read only.
    Nothing,
    /// They are typed into its terminal. Its input box must be known for that
    /// (`core::prompt`, `core::unsent`).
    Typed,
    /// It asks the Daemon for them itself (`ottirid inbox`).
    Inbox,
}

/// The Conversation of one agent. Its session is a file of JSON lines that only grows. The
/// limits on reading, and the check that the file is in the agent's own folder, are not up to it.
pub(crate) trait Conversation: Sync {
    /// As `LaunchSpec::agent` names it.
    fn name(&self) -> &'static str;

    fn takes(&self) -> Takes {
        Takes::Nothing
    }

    /// The folder of its sessions, in the home folder.
    fn storage(&self) -> &'static str;

    /// The file of session `sid` in `root`, looking at no more than `max` directory entries.
    fn find(
        &self,
        ctx: &HostCtx,
        root: &Path,
        spec: &LaunchSpec,
        sid: &str,
        max: usize,
    ) -> Option<PathBuf>;

    /// What the Conversation shows of a line. Nothing for what it does not know.
    fn items(&self, line: &Value) -> Vec<ChatItem>;

    /// Where the line stands in the tree of a conversation that can branch.
    fn link(&self, _line: &Value) -> Option<Link> {
        None
    }

    /// The newest message, for the list of sessions.
    fn last_said(&self, f: &mut File) -> Option<At>;

    /// The name of session `sid`. Nothing when a line is of another session.
    fn title(&self, ctx: &HostCtx, sid: &str, lines: Lines) -> Option<String>;

    /// Whether the line says that the conversation was compacted, or why it was not.
    fn compacted(&self, _line: &Value) -> Option<Result<(), String>> {
        None
    }

    /// Whether `/compact` can be told what to keep.
    fn keeps(&self) -> bool {
        false
    }

    /// The command that starts a new conversation.
    fn new_session(&self) -> &'static str {
        "/new"
    }
}

/// An agent whose Conversation Ottiri reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatAgent {
    Claude,
    Codex,
    Pi,
}

impl ChatAgent {
    const ALL: [ChatAgent; 3] = [ChatAgent::Claude, ChatAgent::Codex, ChatAgent::Pi];

    pub(crate) fn it(self) -> &'static dyn Conversation {
        match self {
            ChatAgent::Claude => &claude::Claude,
            ChatAgent::Codex => &codex::Codex,
            ChatAgent::Pi => &pi::Pi,
        }
    }

    pub fn takes(self) -> Takes {
        self.it().takes()
    }

    /// Whether its `/compact` can be told what to keep.
    pub fn keeps(self) -> bool {
        self.it().keeps()
    }

    /// Its command that starts a new conversation.
    pub fn new_session(self) -> &'static str {
        self.it().new_session()
    }
}

/// The agent a spec's conversation is read for. It must run directly, not in a shell.
pub fn chat_agent(spec: &LaunchSpec) -> Option<ChatAgent> {
    let name = spec.direct_agent()?;
    ChatAgent::ALL.into_iter().find(|a| a.it().name() == name)
}

/// [`chat_agent`], when messages to it are typed into its terminal.
pub fn typed_agent(spec: &LaunchSpec) -> Option<ChatAgent> {
    chat_agent(spec).filter(|a| a.takes() == Takes::Typed)
}

/// [`chat_agent`], when it asks the Daemon for its messages.
pub fn inbox_agent(spec: &LaunchSpec) -> Option<ChatAgent> {
    chat_agent(spec).filter(|a| a.takes() == Takes::Inbox)
}
