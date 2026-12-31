//! What a Host says about the versions of its agents (capability [`crate::cap::AGENT_UPDATES`]).
use serde::{Deserialize, Serialize};

/// The most commands a person can set for one agent, and the most bytes of each.
pub const COMMANDS_MAX: usize = 20;
pub const COMMAND_MAX: usize = 2000;

/// Calls that only a person may make: what they set runs on this Host outside every Terminal.
pub fn person_only(method: &str) -> bool {
    method.starts_with("agent_updates_") && method != "agent_updates_info"
}

/// A session that runs an older version than a new one would.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct OlderAgent {
    pub runs: String,
    pub installed: String,
}

/// The answer to `agent_updates_info`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentUpdates {
    /// This Host updates its agents by itself.
    pub on: bool,
    /// It looks for new versions now.
    pub looking: bool,
    /// Why the newest versions are not known.
    pub problem: Option<String>,
    /// Those that are installed.
    pub agents: Vec<AgentState>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentState {
    /// Its command: `claude`, `codex` or `pi`.
    pub agent: String,
    /// How it was installed, in words.
    pub how: String,
    pub version: Option<String>,
    pub newest: Option<String>,
    /// Ottiri can update it, in the way it was installed or by the commands of a person.
    pub can: bool,
    pub updating: bool,
    /// Its updater worked, and has nothing newer yet.
    pub waits: bool,
    /// Why the last update did not work.
    pub failed: Option<String>,
    /// The version that `agent_updates_back` returns to.
    pub back: Option<String>,
    /// A person went back from the newest version: it waits for the next one.
    pub held: bool,
    /// What updates it in place of Ottiri's own way.
    pub commands: Vec<String>,
}
