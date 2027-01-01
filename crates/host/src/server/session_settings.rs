//! The settings of agent sessions (Startup Parameters, P-6 to P-8): the
//! pair (skip-permissions, Startup Parameters) per agent session, kept in the state file
//! beside the Terminal records. Opening a session that no Terminal runs starts it with its
//! stored settings, whatever the request carries.
//!
//! Key: the agent and the session id, for Pi also the Project of the working directory (Pi
//! session ids are Project-scoped, as in `Terminal::runs_session`). An entry is written
//! whenever a Terminal that runs a session has its spec applied (open, Relaunch, session
//! link); both settings off removes it. Bounded by entries and bytes, the oldest write
//! evicted first.
//!
//! Lock order: `Daemon.session_settings` is taken only under the registry lock and released
//! before anything else is locked, so a snapshot taken under the registry lock sees
//! Terminals and settings together. A change is staged on a copy and installed only with the
//! snapshot that holds it (`Daemon::commit_record`).

use ottiri_core::launch::LaunchSpec;
use ottiri_core::startup_params::normalize;
use ottiri_core::terminal::state::PersistedSessionSettings;
use ottiri_protocol::projects::{chosen, manager_key, started_by, Started};
use ottiri_protocol::roles;
use serde_json::{Map, Value};
use uuid::Uuid;

/// What an entry keeps besides the settings of the agent.
#[derive(Default)]
struct About {
    project: Option<String>,
    role: Option<String>,
    started: Option<Started>,
    manager_key: Option<String>,
    started_by: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SessionSettings {
    /// Oldest write first.
    entries: Vec<PersistedSessionSettings>,
    max: usize,
    max_bytes: usize,
}

fn project(agent: &str, cwd: &str) -> String {
    if agent == "pi" {
        ottiri_core::pi::project_key(cwd)
    } else {
        String::new()
    }
}

fn same_key(e: &PersistedSessionSettings, agent: &str, sid: &str, cwd: &str) -> bool {
    e.agent == agent && e.session_id == sid && project(agent, &e.cwd) == project(agent, cwd)
}

fn bytes(e: &PersistedSessionSettings) -> usize {
    e.agent.len()
        + e.session_id.len()
        + e.cwd.len()
        + e.startup_parameters.iter().map(String::len).sum::<usize>()
        + e.project.as_ref().map_or(0, String::len)
        + e.role.as_ref().map_or(0, String::len)
        + e.started.as_ref().map_or(0, started_bytes)
        + e.manager_key.as_ref().map_or(0, String::len)
        + e.started_by.as_ref().map_or(0, String::len)
}

fn started_bytes(it: &Started) -> usize {
    let place = it.place.as_ref();
    it.folder.len() + place.map_or(0, |it| it.id.len() + it.name.len() + it.root.len())
}

/// Whether a person set something in it.
fn set(e: &PersistedSessionSettings) -> bool {
    e.skip_permissions
        || !e.startup_parameters.is_empty()
        || e.project.is_some()
        || e.role.is_some()
}

/// Why a loaded entry is not one the Daemon could have written, if it is not: its shape, the
/// agent-free entry checks and the agent's own rules (a managed option stored in it would
/// override every open of the session and the planner would refuse each one).
fn invalid(e: &PersistedSessionSettings) -> Option<String> {
    if e.agent.is_empty() || e.session_id.is_empty() {
        return Some("no agent or session id".into());
    }
    if !set(e) && e.started.is_none() && e.started_by.is_none() {
        return Some("no settings".into());
    }
    let bin = ottiri_core::launch::agent_binary(Some(&e.agent));
    ottiri_core::startup_params::words(bin, &e.startup_parameters)
        .err()
        .map(|r| r.to_string())
}

impl SessionSettings {
    pub fn new(max: usize, max_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            max,
            max_bytes,
        }
    }

    /// The store a state file held: invalid entries dropped, of duplicates the last kept,
    /// then the bound applied.
    pub fn from_loaded(
        entries: Vec<PersistedSessionSettings>,
        max: usize,
        max_bytes: usize,
    ) -> Self {
        let mut s = Self::new(max, max_bytes);
        for e in entries {
            if let Some(why) = invalid(&e) {
                crate::log!(
                    "WARN",
                    "dropping the stored settings of {} session {:?}: {why}",
                    e.agent,
                    e.session_id.chars().take(64).collect::<String>()
                );
                continue;
            }
            s.entries
                .retain(|o| !same_key(o, &e.agent, &e.session_id, &e.cwd));
            s.entries.push(e);
        }
        s.evict();
        s
    }

    pub fn get(&self, agent: &str, sid: &str, cwd: &str) -> Option<&PersistedSessionSettings> {
        self.entries.iter().find(|e| same_key(e, agent, sid, cwd))
    }

    /// Store `spec`'s settings for the session it runs. Raw shells and specs without a
    /// session store nothing. Both off, and no Project chosen, removes the entry; otherwise it is
    /// written and moved to the end, then the oldest entries are evicted while over the bound.
    /// Whether anything changed.
    pub fn remember(&mut self, spec: &LaunchSpec) -> bool {
        let of = spec.agent_session();
        let had = of.and_then(|(agent, sid)| self.get(agent, sid, &spec.cwd));
        let about = had.map(|it| About {
            project: it.project.clone(),
            role: it.role.clone(),
            started: it.started.clone(),
            manager_key: it.manager_key.clone(),
            started_by: it.started_by.clone(),
        });
        self.keep(spec, about.unwrap_or_default())
    }

    /// [`SessionSettings::remember`], with what the `meta` of `terminal` says about the Project,
    /// the role and the start of the session.
    pub fn remember_in(
        &mut self,
        spec: &LaunchSpec,
        meta: &Map<String, Value>,
        terminal: Uuid,
    ) -> bool {
        let about = About {
            project: chosen(meta).map(str::to_owned),
            role: roles::chosen(meta).map(str::to_owned),
            started: Started::of(meta, &spec.cwd),
            manager_key: Some(manager_key(meta, &terminal.to_string())),
            started_by: started_by(meta).map(str::to_owned),
        };
        self.keep(spec, about)
    }

    /// What the folder was when the session started, learned later. No setting of a person: the
    /// entry keeps its age.
    pub fn start_known(&mut self, spec: &LaunchSpec, meta: &Map<String, Value>, terminal: Uuid) {
        let of = spec.agent_session();
        let entry = of.and_then(|(agent, sid)| {
            let mut all = self.entries.iter_mut();
            all.find(|e| same_key(e, agent, sid, &spec.cwd))
        });
        match entry {
            Some(entry) => {
                entry.started = Started::of(meta, &spec.cwd);
                self.evict();
            }
            None => _ = self.remember_in(spec, meta, terminal),
        }
    }

    fn keep(&mut self, spec: &LaunchSpec, about: About) -> bool {
        let About {
            project,
            role,
            started,
            manager_key,
            started_by,
        } = about;
        let Some((agent, sid)) = spec.agent_session() else {
            return false;
        };
        let skip = spec.skip_permissions == Some(true);
        let params = normalize(spec.startup_parameters.clone()).unwrap_or_default();
        let before = self.entries.clone();
        self.entries.retain(|e| !same_key(e, agent, sid, &spec.cwd));
        let known = project.is_some() || role.is_some() || started.is_some();
        if skip || !params.is_empty() || known || started_by.is_some() {
            self.entries.push(PersistedSessionSettings {
                agent: agent.to_string(),
                session_id: sid.to_string(),
                cwd: spec.cwd.clone(),
                skip_permissions: skip,
                startup_parameters: params,
                project,
                role,
                started,
                manager_key,
                started_by,
            });
            self.evict();
        }
        self.entries != before
    }

    fn evict(&mut self) {
        let mut total: usize = self.entries.iter().map(bytes).sum();
        while !self.entries.is_empty() && (self.entries.len() > self.max || total > self.max_bytes)
        {
            // What a person set goes last: a folder can be looked at again.
            let first = self.entries.iter().position(|e| !set(e)).unwrap_or(0);
            total -= bytes(&self.entries.remove(first));
        }
    }

    pub fn list(&self) -> Vec<PersistedSessionSettings> {
        self.entries.clone()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(agent: &str, sid: &str, skip: bool, params: &[&str]) -> LaunchSpec {
        LaunchSpec {
            agent: Some(agent.into()),
            session_id: Some(sid.into()),
            cwd: "/w".into(),
            skip_permissions: skip.then_some(true),
            startup_parameters: (!params.is_empty())
                .then(|| params.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        }
    }

    fn sids(s: &SessionSettings) -> Vec<String> {
        s.list().into_iter().map(|e| e.session_id).collect()
    }

    #[test]
    fn remember_upserts_and_moves_to_end() {
        let mut s = SessionSettings::new(10, 1 << 20);
        assert!(s.remember(&spec("claude", "a", true, &[])));
        assert!(s.remember(&spec("codex", "b", false, &["-m o3"])));
        assert!(s.remember(&spec("claude", "a", false, &["--model opus"])));
        assert_eq!(sids(&s), ["b", "a"]);
        let a = s.get("claude", "a", "/w").unwrap();
        assert!(!a.skip_permissions);
        assert_eq!(a.startup_parameters, ["--model opus"]);
        // The same values again change nothing.
        assert!(!s.remember(&spec("claude", "a", false, &["--model opus"])));
    }

    #[test]
    fn remember_off_and_empty_removes() {
        let mut s = SessionSettings::new(10, 1 << 20);
        s.remember(&spec("claude", "a", true, &["--x"]));
        assert!(s.remember(&spec("claude", "a", false, &[])));
        assert!(s.get("claude", "a", "/w").is_none());
        // An empty list counts as none.
        let mut empty = spec("claude", "b", false, &[]);
        empty.startup_parameters = Some(vec![]);
        assert!(!s.remember(&empty));
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn remember_ignores_raw_shells_and_specs_without_session() {
        let mut s = SessionSettings::new(10, 1 << 20);
        let mut raw = spec("claude", "a", true, &["--x"]);
        raw.shell_mode = Some("raw".into());
        assert!(!s.remember(&raw));
        let mut new_chat = spec("codex", "a", true, &["--x"]);
        new_chat.session_id = None;
        assert!(!s.remember(&new_chat));
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn bound_evicts_oldest_write_first_by_count() {
        let mut s = SessionSettings::new(2, 1 << 20);
        for sid in ["a", "b", "c"] {
            s.remember(&spec("claude", sid, true, &[]));
        }
        assert_eq!(sids(&s), ["b", "c"]);
        // Rewriting b makes c the oldest.
        s.remember(&spec("claude", "b", false, &["--m"]));
        s.remember(&spec("claude", "d", true, &[]));
        assert_eq!(sids(&s), ["b", "d"]);
    }

    #[test]
    fn pi_entries_scoped_by_project() {
        let mut s = SessionSettings::new(10, 1 << 20);
        let mut a = spec("pi", "x", false, &["--thinking high"]);
        a.cwd = "/p1".into();
        let mut b = spec("pi", "x", false, &["--thinking low"]);
        b.cwd = "/p2".into();
        s.remember(&a);
        s.remember(&b);
        assert_eq!(s.len(), 2);
        assert_eq!(
            s.get("pi", "x", "/p1").unwrap().startup_parameters,
            ["--thinking high"]
        );
        assert_eq!(
            s.get("pi", "x", "/p2").unwrap().startup_parameters,
            ["--thinking low"]
        );
        // Claude ids are global: another directory is the same session.
        s.remember(&spec("claude", "c", true, &[]));
        assert!(s.get("claude", "c", "/elsewhere").is_some());
    }

    #[test]
    fn from_loaded_drops_invalid_and_keeps_last_duplicate() {
        let e = |sid: &str, skip: bool, params: &[&str]| PersistedSessionSettings {
            project: None,
            role: None,
            started: None,
            manager_key: None,
            started_by: None,
            agent: "claude".into(),
            session_id: sid.into(),
            cwd: "/w".into(),
            skip_permissions: skip,
            startup_parameters: params.iter().map(|s| s.to_string()).collect(),
        };
        let s = SessionSettings::from_loaded(
            vec![
                e("a", true, &[]),
                e("", true, &[]),
                e("off", false, &[]),
                e("bad", false, &["--x\ty"]),
                // Well-shaped, but a managed option: it would lock the session out.
                e("managed", false, &["--resume other"]),
                e("b", true, &[]),
                e("a", false, &["--model opus"]),
            ],
            10,
            1 << 20,
        );
        assert_eq!(sids(&s), ["b", "a"]);
        assert_eq!(
            s.get("claude", "a", "/w").unwrap().startup_parameters,
            ["--model opus"]
        );
        let bounded = SessionSettings::from_loaded(
            vec![e("a", true, &[]), e("b", true, &[]), e("c", true, &[])],
            2,
            1 << 20,
        );
        assert_eq!(sids(&bounded), ["b", "c"]);
    }
}

#[cfg(test)]
#[path = "session_settings_properties.rs"]
mod properties;
