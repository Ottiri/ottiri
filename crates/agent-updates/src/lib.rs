//! Keeps the agents of this account at their newest version, each in the way it was installed
//! (ADR-0017). It never puts a second copy beside an install, and it never needs an open session
//! to end: what a session started with stays until it is gone.
mod find;
mod npm;
mod run;
mod update;

pub use find::{find, Install, Kind};
pub use npm::Npm;
pub use run::{run, Env};
pub use update::{add, back, by_commands, may_go_back, tidy, update, Replaced, User};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
    Pi,
}

impl Agent {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Pi];

    /// Its command.
    pub fn command(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Pi => "pi",
        }
    }

    /// Its package at npm, which also names the newest version of every other kind of install.
    pub fn package(self) -> &'static str {
        match self {
            Self::Claude => "@anthropic-ai/claude-code",
            Self::Codex => "@openai/codex",
            Self::Pi => "@earendil-works/pi-coding-agent",
        }
    }

    pub fn of(command: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|it| it.command() == command)
    }
}

/// The first version number in what a program says about itself.
pub fn version_in(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find(|word| numbers(word).is_some())
        .map(str::to_owned)
}

fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|it| it.parse().ok());
    let three = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(three)
}

/// `one` comes after `other`. Not when one of them cannot be read.
pub fn is_newer(one: &str, other: &str) -> bool {
    numbers(one)
        .zip(numbers(other))
        .is_some_and(|(one, other)| one > other)
}

#[cfg(test)]
mod tests;

/// Held while an agent is updated: two Hosts of one account share its agents. An error while the
/// other one has it.
pub fn alone(env: &Env) -> Result<std::fs::File, String> {
    let cannot = |error: std::io::Error| format!("the lock for updates: {error}");
    let folder = env.home.join(".cache").join("ottiri");
    std::fs::create_dir_all(&folder).map_err(cannot)?;
    // Windows locks only a file that is open for reading or for all writing.
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(folder.join("agent-updates.lock"))
        .map_err(cannot)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err("another Ottiri updates the agents here now".into())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(cannot(error)),
    }
}
