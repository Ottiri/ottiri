//! The SSH Hosts of one profile, in the profile's configuration folder. The profile's root
//! may hold nothing else: the Host refuses to start on one that does.
use anyhow::{Context, Result, ensure};
use ottiri_hostlink::HostConfig;
use ottiri_platform::files::{self, Open as _};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
};
use uuid::Uuid;

const FOLDER: &str = "xdg/config";
const FILE: &str = "hosts.json";
const LOOK: &str = "window.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Saved {
    pub id: String,
    pub name: String,
    pub ssh_target: String,
}

impl Saved {
    pub fn new(name: &str, ssh_target: &str) -> Self {
        let (name, ssh_target) = (name.trim(), ssh_target.trim());
        Self {
            id: format!("h_{}", &Uuid::new_v4().simple().to_string()[..8]),
            name: crate::label(if name.is_empty() { ssh_target } else { name }),
            ssh_target: ssh_target.into(),
        }
    }

    pub fn config(&self) -> HostConfig {
        HostConfig {
            id: self.id.clone(),
            name: self.name.clone(),
            ssh_target: self.ssh_target.clone(),
            color: None,
        }
    }
}

fn check(hosts: &[Saved]) -> Result<()> {
    let configs: Vec<_> = hosts.iter().map(Saved::config).collect();
    ottiri_hostlink::config::validate(&configs).map_err(anyhow::Error::msg)?;
    for (index, host) in hosts.iter().enumerate() {
        ensure!(
            !hosts[..index]
                .iter()
                .any(|other| other.ssh_target == host.ssh_target),
            "{} is already in the list",
            host.ssh_target
        );
    }
    Ok(())
}

pub fn load(root: &Path) -> Result<Vec<Saved>> {
    let path = root.join(FOLDER).join(FILE);
    let text = match fs::read(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        text => text.with_context(|| format!("reading {}", path.display()))?,
    };
    let hosts: Vec<Saved> =
        serde_json::from_slice(&text).with_context(|| format!("reading {}", path.display()))?;
    check(&hosts)?;
    Ok(hosts)
}

/// Read the list again, change it, and replace the file in one step. Another window of the
/// profile may have changed it since this one started.
pub fn change(root: &Path, change: impl FnOnce(&mut Vec<Saved>)) -> Result<Vec<Saved>> {
    let mut hosts = load(root)?;
    change(&mut hosts);
    check(&hosts)?;
    replace(root, FILE, &serde_json::to_vec_pretty(&hosts)?).context("saving the Host list")?;
    Ok(hosts)
}

/// A file of this profile's configuration folder. `None` when it is missing or damaged.
pub fn read<T: serde::de::DeserializeOwned>(root: &Path, name: &str) -> Option<T> {
    let text = fs::read(root.join(FOLDER).join(name)).ok()?;
    serde_json::from_slice(&text).ok()
}

/// The windows of a profile change one of its files one after the other: until this is dropped.
pub fn lock(root: &Path, name: &str) -> std::io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .private()
        .open(root.join(FOLDER).join(format!(".{name}.lock")))?;
    // Each holds it for one read and one write. One that is stopped meanwhile must not stop
    // the others too.
    for _ in 0..30 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    Err(ErrorKind::TimedOut.into())
}

/// The entries of a file that holds a list, each as it is. `Ok(None)`: there is no such file,
/// or it is no list or larger than `max`, and was moved aside.
pub fn entries(
    root: &Path,
    name: &str,
    max: u64,
) -> std::io::Result<Option<Vec<serde_json::Value>>> {
    let path = root.join(FOLDER).join(name);
    let file = match fs::File::open(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut text = Vec::new();
    file.take(max + 1).read_to_end(&mut text)?;
    if text.len() as u64 <= max
        && let Ok(entries) = serde_json::from_slice(&text)
    {
        return Ok(Some(entries));
    }
    let aside = format!("{name}.unreadable-{}", Uuid::new_v4().simple());
    eprintln!("{name} is not readable. It is kept as {aside}");
    fs::rename(&path, path.with_file_name(aside))?;
    Ok(None)
}

/// Replace such a file in one step. Only this user can read it.
pub fn replace(root: &Path, name: &str, content: &[u8]) -> std::io::Result<()> {
    let folder = root.join(FOLDER);
    let temporary = folder.join(format!(".{name}.{}", Uuid::new_v4()));
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .private()
            .open(&temporary)?;
        file.write_all(content)?;
        file.sync_all()?;
        ottiri_platform::files::replace(&temporary, &folder.join(name))?;
        files::sync_dir(&folder)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// How the windows of this profile look. A missing or damaged file means the defaults: it
/// must never keep the window from opening.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Look {
    /// Terminal text, in logical pixels.
    pub text_size: f32,
    /// Whether the desktop shows notifications.
    pub notify: bool,
    /// Whether they say what an agent wrote for the user.
    pub agent_words: bool,
    /// What the New session dialog offers first. Empty for a shell.
    pub agent: String,
    /// The program that a shell of this computer starts. Empty for the usual one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub shell: String,
    /// The Startup Parameters each agent was started with last.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    /// Board, Inbox or Terminals, and the session that was open, for the next window.
    pub view: i32,
    /// Width and height of the window in logical pixels, and whether it filled the screen.
    pub window: (f32, f32),
    pub maximized: bool,
    pub session: Option<(String, Uuid)>,
    /// Hosts whose sessions are not shown in the list.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub folded: BTreeSet<String>,
    /// The same for Projects.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub folded_projects: BTreeSet<String>,
    /// The list is by Project and not by Host.
    pub by_project: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            text_size: 14.,
            notify: true,
            agent_words: true,
            agent: "claude".into(),
            shell: String::new(),
            parameters: BTreeMap::new(),
            view: 2,
            window: (1280., 800.),
            maximized: false,
            session: None,
            folded: BTreeSet::new(),
            folded_projects: BTreeSet::new(),
            by_project: false,
        }
    }
}

impl Look {
    pub fn load(root: &Path) -> Self {
        let look: Self = read(root, LOOK).unwrap_or_default();
        Self {
            text_size: look.text_size.clamp(8., 32.),
            view: look.view.clamp(0, 2),
            window: (
                look.window.0.clamp(720., 16000.),
                look.window.1.clamp(480., 16000.),
            ),
            agent: match look.agent.as_str() {
                "" | "claude" | "codex" | "pi" => look.agent,
                _ => Self::default().agent,
            },
            ..look
        }
    }

    /// Larger or smaller by whole pixels; 0 is the usual size.
    pub fn zoom(&mut self, by: i32) {
        self.text_size = match by {
            0 => Self::default().text_size,
            by => (self.text_size + by as f32).clamp(8., 32.),
        };
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        replace(root, LOOK, &serde_json::to_vec_pretty(self)?).context("saving window.json")
    }
}

#[cfg(test)]
#[path = "saved_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_survives_and_damage_means_the_defaults() {
        let root = std::env::temp_dir().join(format!("ottiri-look-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join(FOLDER)).unwrap();
        let mut look = Look::load(&root);
        assert_eq!(look, Look::default());
        look.zoom(2);
        look.save(&root).unwrap();
        assert_eq!(Look::load(&root).text_size, 16.);
        for (text, size) in [("{", 14.), ("{\"textSize\": 900}", 32.), ("{}", 14.)] {
            fs::write(root.join(FOLDER).join(LOOK), text).unwrap();
            assert_eq!(Look::load(&root).text_size, size);
        }
        for (text, agent) in [("{\"agent\": \"x\"}", "claude"), ("{\"agent\": \"\"}", "")] {
            fs::write(root.join(FOLDER).join(LOOK), text).unwrap();
            assert_eq!(Look::load(&root).agent, agent);
        }
        look.zoom(0);
        assert_eq!(look, Look::default());
        look.zoom(-100);
        assert_eq!(look.text_size, 8.);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hosts_survive_and_bad_changes_leave_the_file_alone() {
        let root = std::env::temp_dir().join(format!("ottiri-saved-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join(FOLDER)).unwrap();
        assert!(load(&root).unwrap().is_empty());
        let host = Saved::new("", " me@tower ");
        assert_eq!((&*host.name, &*host.ssh_target), ("me@tower", "me@tower"));
        change(&root, |hosts| hosts.push(host.clone())).unwrap();
        let file = root.join(FOLDER).join(FILE);
        assert!(ottiri_platform::files::access(&file).unwrap().private);
        for bad in ["", "-oProxyCommand=x", "two words", "me@tower"] {
            let bad = Saved::new("x", bad);
            assert!(change(&root, |hosts| hosts.push(bad)).is_err());
        }
        assert_eq!(load(&root).unwrap(), [host]);
        assert_eq!(fs::read_dir(root.join(FOLDER)).unwrap().count(), 1);
        fs::write(root.join(FOLDER).join(FILE), "[{}]").unwrap();
        assert!(load(&root).is_err(), "a damaged list must not become empty");
        fs::remove_dir_all(&root).unwrap();
    }
}
