use crate::{
    npm::Npm,
    run::{run, Env},
    version_in, Agent,
};
use ottiri_platform::files::canonical;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// For a question that a program answers at once.
pub(crate) const ASK: Duration = Duration::from_secs(60);

/// How an agent came to this computer, with what is needed to update it.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// The installer of Claude Code, which keeps a folder for each version itself.
    Own,
    Npm(Npm),
    Mise {
        mise: PathBuf,
        tool: String,
    },
    Brew {
        brew: PathBuf,
        name: String,
        cask: bool,
    },
    /// It belongs to the system, by the package of that name if one is known.
    System(Option<String>),
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Install {
    /// The command that a new session starts.
    pub command: PathBuf,
    /// The file it leads to.
    pub program: PathBuf,
    pub kind: Kind,
    pub version: Option<String>,
}

impl Kind {
    /// How it was installed, for the user.
    pub fn words(&self) -> String {
        match self {
            Self::Own => "its own installer".into(),
            Self::Npm(_) => "npm".into(),
            Self::Mise { .. } => "mise".into(),
            Self::Brew { .. } => "Homebrew".into(),
            Self::System(Some(package)) => format!("the system package {package}"),
            Self::System(None) => "the system".into(),
            Self::Unknown => "a way Ottiri does not know".into(),
        }
    }

    /// Ottiri knows how to update it, and may.
    pub fn known(&self) -> bool {
        !matches!(self, Self::System(_) | Self::Unknown)
    }
}

impl Install {
    /// The folder with all files of this install, or of this version where each has its own.
    pub(crate) fn tree(&self) -> PathBuf {
        if let Kind::Npm(npm) = &self.kind {
            return canonical(&npm.prefix).unwrap_or_else(|_| npm.prefix.clone());
        }
        for folders in [&["mise", "installs"][..], &["Cellar"], &["Caskroom"]] {
            if let Some((before, rest)) = has(&self.program, folders) {
                let version = rest.iter().take(2);
                return folders
                    .iter()
                    .map(|it| it.to_string())
                    .chain(version.cloned())
                    .fold(before, |all, it| all.join(it));
            }
        }
        self.program.clone()
    }
}

/// The agent as a new Terminal would start it, or nothing when it is not installed.
pub fn find(agent: Agent, env: &Env) -> Option<Install> {
    let command = env.which(agent.command())?;
    let (program, kind) = kind(agent, &command, env);
    Some(Install {
        version: version(&command, env).ok(),
        command,
        program,
        kind,
    })
}

pub(crate) fn version(command: &Path, env: &Env) -> Result<String, String> {
    let mut ask = env.command(command);
    ask.arg("--version");
    let said = run(ask, ASK)?;
    version_in(&said).ok_or_else(|| "it does not say its version".into())
}

fn kind(agent: Agent, command: &Path, env: &Env) -> (PathBuf, Kind) {
    let program = canonical(command).unwrap_or_else(|_| command.into());
    let shim = has(command, &["mise", "shims"]).is_some();
    if shim || has(&program, &["mise", "installs"]).is_some() {
        return mise(agent, command, &program, shim, env).unwrap_or((program, Kind::Unknown));
    }
    for (folder, cask) in [("Cellar", false), ("Caskroom", true)] {
        if let Some((prefix, rest)) = has(&program, &[folder]) {
            let brew = prefix.join("bin/brew");
            let name = rest.first().filter(|_| brew.is_file());
            let kind = name.map_or(Kind::Unknown, |name| Kind::Brew {
                brew,
                name: name.clone(),
                cask,
            });
            return (program, kind);
        }
    }
    if let Some(npm) = Npm::of(agent, command, &program) {
        let kind = match npm.writable() {
            true => Kind::Npm(npm),
            false => Kind::System(owner(&program, env)),
        };
        return (program, kind);
    }
    if agent == Agent::Claude {
        let own = env.home.join(".local/bin/claude.exe");
        if has(&program, &["claude", "versions"]).is_some()
            || has(&program, &[".claude", "local"]).is_some()
            || cfg!(windows) && canonical(own).is_ok_and(|own| own == program)
        {
            return (program, Kind::Own);
        }
    }
    let kind = match program.parent().is_some_and(may_write) {
        true => Kind::Unknown,
        false => Kind::System(owner(&program, env)),
    };
    (program, kind)
}

/// Where these folders follow each other in `path`: what is before them, and what after.
fn has(path: &Path, folders: &[&str]) -> Option<(PathBuf, Vec<String>)> {
    let parts: Vec<_> = path.components().collect();
    let at = parts.windows(folders.len()).position(|some| {
        some.iter()
            .zip(folders)
            .all(|(part, name)| part.as_os_str() == *name)
    })?;
    let after = parts[at + folders.len()..].iter();
    let after = after.map(|it| it.as_os_str().to_string_lossy().into_owned());
    Some((parts[..at].iter().collect(), after.collect()))
}

/// A shim of mise leads to mise itself, so mise has to say what it starts.
fn mise(
    agent: Agent,
    command: &Path,
    program: &Path,
    shim: bool,
    env: &Env,
) -> Option<(PathBuf, Kind)> {
    let itself = program.file_stem().is_some_and(|it| it == "mise");
    let mise = match shim && itself {
        true => program.to_owned(),
        false => env.which("mise")?,
    };
    let ask = |words: &[&str]| {
        let mut ask = env.command(&mise);
        ask.args(words);
        run(ask, ASK).ok()
    };
    let command = match shim {
        true => PathBuf::from(ask(&["which", agent.command()])?.lines().last()?.trim()),
        false => command.to_owned(),
    };
    let program = canonical(&command).ok()?;
    let said = ask(&["ls", "--json"])?;
    let list: serde_json::Value = serde_json::from_str(&said[said.find('{')?..]).ok()?;
    let tool = list.as_object()?.iter().find(|(_, versions)| {
        let mut versions = versions.as_array().into_iter().flatten();
        versions.any(|it| {
            let folder = it["install_path"]
                .as_str()
                .and_then(|it| canonical(it).ok());
            folder.is_some_and(|folder| program.starts_with(folder))
        })
    })?;
    let tool = tool.0.clone();
    // `npm install -g` with the Node of mise. A newer Node would not have the agent.
    if ["node", "core:node"].contains(&tool.as_str()) {
        let npm = Npm::of(agent, &command, &program).filter(Npm::writable);
        return Some((program, npm.map_or(Kind::Unknown, Kind::Npm)));
    }
    Some((program, Kind::Mise { mise, tool }))
}

/// The system package that `program` belongs to.
fn owner(program: &Path, env: &Env) -> Option<String> {
    for (manager, words) in [
        ("pacman", &["-Qoq"][..]),
        ("dpkg", &["-S"]),
        ("rpm", &["-qf", "--qf", "%{NAME}"]),
    ] {
        let Some(manager) = env.which(manager) else {
            continue;
        };
        let mut ask = env.command(manager);
        ask.args(words).arg(program);
        if let Ok(said) = run(ask, ASK) {
            let name = said.lines().next().unwrap_or_default();
            let name = name.split(": ").next().unwrap_or_default().trim();
            return (!name.is_empty()).then(|| name.to_owned());
        }
    }
    None
}

/// Whether this account can change what is in `folder`. Trying is the only sure way.
pub(crate) fn may_write(folder: &Path) -> bool {
    let probe = folder.join(format!(".ottiri-{}", std::process::id()));
    let made = std::fs::File::create_new(&probe).is_ok();
    made && std::fs::remove_file(probe).is_ok()
}
