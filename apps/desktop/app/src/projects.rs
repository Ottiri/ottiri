//! Which Project each session of every Host has, and what it is called: the rules of
//! `ottiri_protocol::projects` for what this window shows.
use crate::label;
use ottiri_hostlink::HostSnapshot;
use ottiri_protocol::{
    msg::TerminalInfo,
    projects::{Place, Projects},
    roles::{Role, Roles},
};
use ottiri_terminal::place;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The rows and the filter for sessions without a Project. No Project has this id.
pub const NONE: &str = "none";

#[derive(Clone, Default)]
pub struct World {
    pub list: Projects,
    pub roles: Roles,
    /// What each repository is called that nobody gave a name.
    names: HashMap<String, String>,
    /// Hosts that know Projects.
    knows: HashSet<String>,
}

impl World {
    /// `knows` are the Hosts that said so, also when they are away now.
    pub fn new(
        (list, roles): (Projects, Roles),
        hosts: &[HostSnapshot],
        knows: &HashSet<String>,
    ) -> Self {
        let mut world = Self {
            list,
            roles,
            names: HashMap::new(),
            knows: knows.clone(),
        };
        for host in hosts {
            for info in host.terminals.iter().flatten() {
                if let Some(place) = world.place(&host.status.host, info) {
                    world.names.insert(place.id, place.name);
                }
            }
        }
        world
    }

    /// The repository of a session. On a Host that does not know Projects each folder counts as
    /// one.
    pub fn place(&self, host: &str, info: &TerminalInfo) -> Option<Place> {
        match self.knows.contains(host) {
            true => info.place.clone(),
            false => Some(Place::new(&info.spec.cwd, &info.spec.cwd, None)),
        }
    }

    pub fn of(&self, host: &str, info: &TerminalInfo) -> Option<String> {
        let place = self.place(host, info);
        let id = self.list.of(&info.meta, &info.spec.cwd, place.as_ref());
        id.map(str::to_owned)
    }

    pub fn name(&self, id: &str) -> String {
        let mut given = self.list.entries();
        let given = given.any(|(it, entry)| it == id && entry.name.is_some());
        let own = self.names.get(id).filter(|_| !given);
        label(own.map_or_else(|| self.list.name(id), String::as_str))
    }

    pub fn role(&self, host: &str, info: &TerminalInfo) -> Option<Role> {
        info.spec.direct_agent()?;
        let id = self.of(host, info);
        let terminal = info.terminal.to_string();
        self.list
            .role(&self.roles, id.as_deref(), &info.meta, &terminal)
    }

    /// The name of the Project of a session, else that of its folder.
    pub fn called(&self, host: &str, info: &TerminalInfo) -> String {
        match self.of(host, info) {
            Some(id) => self.name(&id),
            None => label(place::name(&info.spec.cwd)),
        }
    }

    /// What to call a folder of a Host in which no session has to be: the Project of a session in
    /// the same repository, else its own name.
    pub fn folder(&self, host: &HostSnapshot, folder: &str) -> String {
        let id = &host.status.host;
        let mut places = host.terminals.iter().flatten();
        let place = places.find_map(|info| {
            let place = self.place(id, info)?;
            let inside = place::upwards(folder).any(|it| place::same(it, &place.root));
            inside.then_some(place)
        });
        match self.list.suggested(folder, place.as_ref()) {
            Some(id) => self.name(id),
            None => label(place::name(folder)),
        }
    }

    /// Learn how a repository is called that no session is in.
    pub fn learn(&mut self, place: &Place) {
        let name = self.names.entry(place.id.clone());
        name.or_insert_with(|| place.name.clone());
    }

    /// Every Project with a session, and those that a person made or named, by name.
    pub fn all(&self, hosts: &[HostSnapshot]) -> Vec<String> {
        let mut all: HashSet<String> = self.list.named().map(str::to_owned).collect();
        for host in hosts {
            let sessions = host.terminals.iter().flatten();
            all.extend(sessions.filter_map(|info| self.of(&host.status.host, info)));
        }
        let mut all: Vec<_> = all.into_iter().collect();
        all.sort_by_cached_key(|id| (self.name(id).to_lowercase(), id.clone()));
        all
    }
}

/// The Project of a new session, or of one that is moved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    /// Nobody chose: the one of its folder, also when that changes.
    #[default]
    Folder,
    None,
    Known(String),
    New(String),
}

/// What a folder suggests, and what it would be when nobody had changed anything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suggestion {
    pub now: Option<String>,
    /// The Project of its repository, also when that was deleted.
    pub own: Option<String>,
}

impl Suggestion {
    pub fn new(list: &Projects, folder: &str, place: Option<&Place>) -> Self {
        let now = list.suggested(folder, place).map(str::to_owned);
        let own = place.map(|it| list.end(&it.id).to_owned());
        Self {
            own: now.clone().or(own),
            now,
        }
    }
}

impl Choice {
    /// What was typed: a Project that is there, or the name of a new one.
    pub fn typed(text: &str, world: &World, all: &[String], suggestion: &Suggestion) -> Self {
        let text = text.trim();
        let same = |id: &&String| world.name(id).to_lowercase() == text.to_lowercase();
        if text.is_empty() {
            return Self::None;
        }
        // Of two with the same name, the one of the folder.
        match suggestion.own.iter().chain(all).find(same) {
            Some(id) => Self::Known(id.clone()),
            None => Self::New(text.into()),
        }
    }

    pub fn text(&self, world: &World, suggestion: &Suggestion) -> String {
        let id = match self {
            Self::Folder => suggestion.now.as_ref(),
            Self::None => None,
            Self::Known(id) => Some(id),
            Self::New(name) => return name.clone(),
        };
        id.map(|id| world.name(id)).unwrap_or_default()
    }

    /// Make the Project if it is not there, and what its Host has to be told: the entries of the
    /// list, and the value for the session. `resumed`: the Host remembers a choice for it, so a
    /// person's own has to be said also when it is what the folder suggests.
    pub fn settle(
        &self,
        list: &mut Projects,
        suggestion: &Suggestion,
        resumed: bool,
        now: u64,
    ) -> Result<(Projects, Option<Value>), &'static str> {
        let id = match self {
            Self::Folder => return Ok(Default::default()),
            Self::None => return Ok((Projects::default(), Some("".into()))),
            Self::Known(id) => {
                list.restore(id, now)?;
                list.end(id).to_owned()
            }
            Self::New(name) => {
                let id = uuid::Uuid::new_v4().to_string();
                list.create(&id, name, now)?;
                id
            }
        };
        let known = list.only([id.as_str()]);
        // Nobody has to move it when the folder leads there anyway.
        let follows = suggestion.own.as_ref() == Some(&id) && !resumed;
        let value = if follows { Value::Null } else { id.into() };
        Ok((known, Some(value)))
    }
}

/// The sessions of each Project, in the order of `all`. Those without one come last.
pub fn grouped<T>(
    all: Vec<String>,
    sessions: impl IntoIterator<Item = (Option<String>, T)>,
) -> Vec<(String, Vec<T>)> {
    let mut of: BTreeMap<Option<String>, Vec<T>> = BTreeMap::new();
    for (project, session) in sessions {
        of.entry(project).or_default().push(session);
    }
    let alone = of.remove(&None);
    let mut groups: Vec<_> = all
        .into_iter()
        .map(|id| {
            let sessions = of.remove(&Some(id.clone())).unwrap_or_default();
            (id, sessions)
        })
        .collect();
    debug_assert!(of.is_empty(), "every Project of a session is in `all`");
    groups.extend(alone.map(|sessions| (NONE.to_owned(), sessions)));
    groups
}

#[cfg(test)]
#[path = "projects_properties.rs"]
mod properties;
