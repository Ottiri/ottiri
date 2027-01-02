//! This Host's list of Projects and the repositories of its folders ([`ottiri_protocol::projects`],
//! ADR-0018).

use super::registry::{now_ms, Daemon, Registry};
use super::rights_caller::Caller;
use super::role::Role as Peer;
use super::team_notes::changed;
use super::terminal::{Team, Terminal};
use ottiri_protocol::agent_control::{
    AgentError, ChosenProject, ErrorCode, NamedProject, ProjectAction, ProjectEntry,
};
use ottiri_protocol::msg::TerminalInfo;
use ottiri_protocol::projects::{
    self, chosen, Held, Manager, Place, Projects, Started, FOLDERS_MAX,
};
use ottiri_protocol::roles::{self, Role, Roles};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const CALLS: &[&str] = &["projects_get", "projects_merge", "projects_at"];
/// A folder can be on a disk that does not answer.
const GIT_TIME: Duration = Duration::from_secs(5);
/// Then it is asked again.
const SILENT: Duration = Duration::from_secs(60);

/// Git gave no answer at all: not the same as no repository.
#[derive(Debug, PartialEq)]
struct Silent;

#[derive(Default)]
struct State {
    list: Projects,
    roles: Roles,
    /// Of both; none while they are empty.
    digest: Option<String>,
    places: HashMap<String, Option<Place>>,
    /// Folders whose git did not answer, and when.
    silent: HashMap<String, Instant>,
    wanted: BTreeSet<String>,
    looking: bool,
}

impl State {
    /// Whose agents work together in the Project `id`, if they do.
    fn team(&self, id: &str) -> Option<Team> {
        let id = self.list.end(id);
        self.list.talks(id).then(|| Team {
            id: id.to_owned(),
            manager: self.list.acting(&self.roles, id).cloned(),
            answers: self.list.answers(id),
        })
    }

    fn role(
        &self,
        folder: &str,
        meta: &Map<String, Value>,
        place: Option<&Place>,
        terminal: Uuid,
    ) -> Option<Role> {
        let id = self.list.of(meta, folder, place);
        let list = &self.list;
        list.role(&self.roles, id, meta, &terminal.to_string())
    }
}

pub(crate) struct Store {
    file: PathBuf,
    /// Held while the file is written, so that the last list is the one that stays.
    saving: Mutex<()>,
    state: Mutex<State>,
    daemon: Mutex<Weak<Daemon>>,
}

impl Store {
    pub fn open(file: PathBuf) -> std::io::Result<Self> {
        let mut state = State {
            list: Projects::restored(read(&file)?),
            roles: Roles::restored(read(&roles_file(&file))?),
            ..Default::default()
        };
        state.digest = digest(&state.list, &state.roles);
        Ok(Self {
            file,
            saving: Mutex::default(),
            state: Mutex::new(state),
            daemon: Mutex::default(),
        })
    }

    pub fn bind(&self, daemon: Weak<Daemon>) {
        *self.daemon.lock().unwrap_or_else(|e| e.into_inner()) = daemon;
    }

    pub fn daemon(&self) -> Weak<Daemon> {
        self.daemon
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn held(&self) -> Held {
        let state = self.lock();
        Held {
            digest: state.list.digest_with(&state.roles),
            list: state.list.clone(),
            roles: state.roles.clone(),
        }
    }

    /// What `info` says about Projects.
    pub fn tell(&self, info: &mut TerminalInfo) {
        let folder = &info.spec.cwd;
        let mut state = self.lock();
        info.projects.clone_from(&state.digest);
        info.place = match Started::of(&info.meta, folder) {
            Some(started) => started.place,
            None => {
                self.want(&mut state, folder);
                state.places.get(folder).cloned().flatten()
            }
        };
    }

    /// Look at the folder of a Terminal that just started, on another thread, which then tells
    /// everyone.
    fn want(&self, state: &mut State, folder: &str) {
        let silent = state.silent.get(folder);
        if silent.is_some_and(|it| it.elapsed() < SILENT) {
            return;
        }
        state.wanted.insert(folder.to_owned());
        if state.looking {
            return;
        }
        let daemon = self.daemon();
        let look = move || {
            if let Some(d) = daemon.upgrade() {
                d.projects.look(&d);
            }
        };
        let started = std::thread::Builder::new()
            .name("projects".into())
            .spawn(look);
        state.looking = started.is_ok();
    }

    fn look(&self, d: &Daemon) {
        let mut news = false;
        loop {
            let folder = {
                let mut state = self.lock();
                match state.wanted.pop_first() {
                    Some(folder) => folder,
                    None => {
                        state.looking = false;
                        break;
                    }
                }
            };
            let Ok(place) = look_up(&folder) else {
                self.lock().silent.insert(folder, Instant::now());
                continue;
            };
            let before = self.lock().places.insert(folder.clone(), place.clone());
            news |= before.as_ref() != Some(&place) && (before.is_some() || place.is_some());
            news |= keep(d, Started { folder, place });
        }
        if news {
            super::artifacts::changed(d);
        }
        let listed: BTreeSet<_> = {
            let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
            reg.terminals.values().map(|it| it.spec().cwd).collect()
        };
        let mut state = self.lock();
        state.places.retain(|folder, _| listed.contains(folder));
        state.silent.retain(|folder, _| listed.contains(folder));
    }

    fn place_of(&self, t: &TerminalInfo) -> Option<Place> {
        match Started::of(&t.meta, &t.spec.cwd) {
            Some(started) => started.place,
            None => {
                let known = self.lock().places.get(&t.spec.cwd).cloned();
                known.unwrap_or_else(|| look_up(&t.spec.cwd).ok().flatten())
            }
        }
    }

    /// Change the list, keep it and tell everyone.
    fn change<T>(
        &self,
        d: &Daemon,
        what: impl FnOnce(&mut Projects) -> Result<T, &'static str>,
    ) -> Result<T, String> {
        self.change_both(d, |list, _| what(list))
    }

    fn change_both<T>(
        &self,
        d: &Daemon,
        what: impl FnOnce(&mut Projects, &mut Roles) -> Result<T, &'static str>,
    ) -> Result<T, String> {
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let (mut list, mut roles) = {
            let state = self.lock();
            (state.list.clone(), state.roles.clone())
        };
        let (old, before) = (list.clone(), roles.clone());
        let done = what(&mut list, &mut roles)?;
        if (&list, &roles) == (&old, &before) {
            return Ok(done);
        }
        if list != old {
            write(&self.file, &list)?;
        }
        if roles != before {
            write(&roles_file(&self.file), &roles)?;
        }
        {
            let mut state = self.lock();
            state.digest = digest(&list, &roles);
            (state.list, state.roles) = (list, roles);
        }
        self.teams(d, &d.reg.lock().unwrap_or_else(|e| e.into_inner()));
        super::artifacts::changed(d);
        Ok(done)
    }

    /// Tell each Terminal with whom it works together: the Project it is in, while the switch of
    /// that is on (ADR-0019). Nothing that the old answer allowed is written after this.
    pub fn teams(&self, d: &Daemon, reg: &Registry) {
        let mut state = self.lock();
        for t in reg.terminals.values() {
            // At once, also while no window is open: later its agent can have changed the folder.
            let (spec, meta) = t.record();
            if super::rights::is_agent(&spec) && Started::of(&meta, &spec.cwd).is_none() {
                self.want(&mut state, &spec.cwd);
            }
        }
        let team = |t: &Terminal| {
            let (spec, meta) = t.record();
            let started = Started::of(&meta, &spec.cwd);
            // What the folder is now says nothing: an agent can have changed it.
            if !super::rights::is_agent(&spec) || started.is_none() && chosen(&meta).is_none() {
                return None;
            }
            let place = started.and_then(|it| it.place);
            let id = state.list.of(&meta, &spec.cwd, place.as_ref())?;
            state.team(id)
        };
        for t in reg.terminals.values() {
            let (spec, meta) = t.record();
            let started = Started::of(&meta, &spec.cwd);
            let place = match started {
                Some(it) => it.place,
                None => state.places.get(&spec.cwd).cloned().flatten(),
            };
            let role = state.role(&spec.cwd, &meta, place.as_ref(), t.id);
            if super::rights::is_agent(&spec) && t.told(|told| changed(told, &role)) {
                super::team_notes::tell(self.daemon(), t.id, t.run);
            }
        }
        self.follow_managers(d, reg, &state);
        let all = reg.terminals.values().map(|t| (t, team(t)));
        let moved: Vec<_> = all.filter(|(t, team)| t.team_now() != *team).collect();
        drop(state);
        if !moved.is_empty() {
            let _fence = d.agent_ops.fence.change();
            for (t, team) in moved {
                t.set_team(team);
                super::started::follow(d, t);
            }
        }
        for t in reg.terminals.values() {
            super::started::restarted(d, t);
        }
    }

    pub fn role(&self, t: &Terminal) -> Option<Role> {
        let info = t.info();
        let place = self.place_of(&info);
        let state = self.lock();
        state.role(&info.spec.cwd, &info.meta, place.as_ref(), t.id)
    }

    /// [`Self::role`] as far as it is known without a look at the disk.
    pub fn role_known(&self, t: &Terminal) -> Option<Role> {
        let (spec, meta) = t.record();
        let state = self.lock();
        let place = match Started::of(&meta, &spec.cwd) {
            Some(started) => started.place,
            None => state.places.get(&spec.cwd).cloned().flatten(),
        };
        state.role(&spec.cwd, &meta, place.as_ref(), t.id)
    }

    /// A person gave `t` the role of the project manager, or another one or none.
    pub fn set_manager(&self, d: &Daemon, t: &Terminal, on: bool) -> Result<(), String> {
        let Some((id, _)) = self.of(t) else {
            return match on {
                true => Err("a project manager needs a project".into()),
                false => Ok(()),
            };
        };
        let key = t.manager_key();
        let host = d.ring.sign_key_if_any();
        self.change(d, |list| {
            let is = list.manager(&id).is_some_and(|it| it.key == key);
            match (on, is) {
                (true, _) => list.set_manager(&id, Some(Manager { host, key }), now_ms()),
                (false, true) => list.set_manager(&id, None, now_ms()),
                (false, false) => Ok(()),
            }
        })
    }

    /// [`Store::set_manager`] for one that just started: it reads its role by itself.
    pub fn starts_as_manager(&self, d: &Daemon, t: &Terminal) -> Result<(), String> {
        t.told(|told| *told = Default::default());
        self.set_manager(d, t, true)
    }

    /// What the list says about the project managers that run here follows them: one that was named
    /// before this Host was in a Ring gets its key, and one that is in another Project by now is
    /// none any more.
    fn follow_managers(&self, d: &Daemon, reg: &Registry, state: &State) {
        let fix = |(id, entry): (&str, &projects::Entry)| {
            let was = entry.manager.as_ref()?;
            let mut all = reg.terminals.values();
            let t = all.find(|t| t.manager_key() == was.key && !t.is_exited())?;
            let (spec, meta) = t.record();
            let started = Started::of(&meta, &spec.cwd);
            if started.is_none() && chosen(&meta).is_none() {
                return None;
            }
            let place = started.and_then(|it| it.place);
            let is = match state.list.of(&meta, &spec.cwd, place.as_ref()) {
                Some(now) if now == id => Some(Manager {
                    host: was.host.clone().or_else(|| d.ring.sign_key_if_any()),
                    key: was.key.clone(),
                }),
                _ => None,
            };
            (is.as_ref() != Some(was)).then(|| (id.to_owned(), was.clone(), is))
        };
        let fixes: Vec<_> = state.list.entries().filter_map(fix).collect();
        if fixes.is_empty() {
            return;
        }
        let daemon = self.daemon();
        let work = move || {
            let Some(d) = daemon.upgrade() else { return };
            let done = d.projects.change(&d, |list| {
                for (id, was, is) in fixes {
                    if list.manager(&id) == Some(&was) {
                        list.set_manager(&id, is, now_ms())?;
                    }
                }
                Ok(())
            });
            if let Err(e) = done {
                crate::log!("WARN", "the project managers here: {e}");
            }
        };
        let name = "manager".to_owned();
        _ = std::thread::Builder::new().name(name).spawn(work);
    }

    /// Those that an agent can give: only a person makes a session the project manager.
    pub fn roles(&self) -> Vec<Role> {
        let mut all = self.lock().roles.all();
        all.retain(|it| it.id != roles::MANAGER);
        all
    }

    /// The role that an agent names by its name or id; `none` is none.
    pub fn role_named(&self, text: &str) -> Result<Option<Role>, AgentError> {
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        let all = self.roles();
        let id = all.iter().position(|it| it.id == text);
        let mut same =
            (0..all.len()).filter(|at| all[*at].name.to_lowercase() == text.to_lowercase());
        match id.or(same.next()) {
            Some(at) => Ok(Some(all[at].clone())),
            None => {
                let manager = self.lock().roles.get(roles::MANAGER);
                if manager.is_some_and(|it| it.id == text || it.name.eq_ignore_ascii_case(text)) {
                    let why =
                        "only the user makes a session the project manager, in the Ottiri app";
                    return Err(AgentError::new(ErrorCode::PersonOnly, why));
                }
                let names: Vec<_> = all.into_iter().map(|it| it.name).collect();
                let why = format!("there is no role {text:?}; there are: {}", names.join(", "));
                Err(AgentError::new(ErrorCode::NotFound, why))
            }
        }
    }

    /// The team that a Terminal of another Host says it is in, as this Host has it.
    pub fn team(&self, id: &str) -> Option<Team> {
        self.lock().team(id)
    }

    /// The Project `id` for what its project manager starts.
    pub fn exactly(&self, id: &str) -> ChosenProject {
        self.pick(&self.lock(), id.to_owned())
    }

    /// The Project `id` alone, and those of `folders` that belong to it.
    pub fn within(&self, id: &str, folders: &mut Vec<ProjectEntry>) -> Vec<NamedProject> {
        folders.retain(|it| {
            let known = self.lock().places.get(&it.path).cloned();
            let place = known.unwrap_or_else(|| look_up(&it.path).ok().flatten());
            self.lock().list.suggested(&it.path, place.as_ref()) == Some(id)
        });
        let state = self.lock();
        vec![NamedProject {
            id: id.to_owned(),
            name: state.list.name(id).to_owned(),
            parts: state.list.parts(id).map(str::to_owned).collect(),
        }]
    }

    /// The id and the name of the Project of a Terminal.
    fn of(&self, t: &Terminal) -> Option<(String, String)> {
        let info = t.info();
        let place = self.place_of(&info);
        let state = self.lock();
        let id = state.list.of(&info.meta, &info.spec.cwd, place.as_ref())?;
        let name = name(&state, id, place.as_ref());
        Some((id.to_owned(), name))
    }

    pub fn name_of(&self, t: &Terminal) -> Option<String> {
        self.of(t).map(|(_, name)| name)
    }

    /// The Projects this Host knows: those that a person named, and those of its Terminals.
    pub fn named(&self, d: &Daemon) -> Vec<NamedProject> {
        let terminals: Vec<_> = {
            let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
            reg.terminals.values().cloned().collect()
        };
        let mut all: HashMap<String, String> = HashMap::new();
        all.extend(terminals.iter().filter_map(|t| self.of(t)));
        let state = self.lock();
        let named = state.list.named();
        all.extend(named.map(|id| (id.to_owned(), state.list.name(id).to_owned())));
        let mut all: Vec<_> = all
            .into_iter()
            .map(|(id, name)| NamedProject {
                parts: state.list.parts(&id).map(str::to_owned).collect(),
                id,
                name,
            })
            .collect();
        all.sort_by_key(|it| (it.name.to_lowercase(), it.id.clone()));
        all
    }

    /// The Project that an agent or a command line names by its name or id; `none` is none.
    pub fn choose(&self, d: &Daemon, text: &str) -> Result<ChosenProject, AgentError> {
        let text = text.trim();
        let all = self.named(d);
        let state = self.lock();
        let id = if text.is_empty() || text.eq_ignore_ascii_case("none") {
            String::new()
        } else if state.list.has(text)
            || all.iter().any(|it| it.id == text)
            // A repository that only another Host has.
            || text.starts_with("git:")
        {
            state.list.end(text).to_owned()
        } else {
            let mut same = all
                .iter()
                .filter(|it| it.name.to_lowercase() == text.to_lowercase());
            match (same.next(), same.next()) {
                (Some(one), None) => one.id.clone(),
                (Some(_), Some(_)) => {
                    let why = format!("more than one project is called {text:?}; give its id");
                    return Err(AgentError::new(ErrorCode::BadRequest, why));
                }
                (None, _) => {
                    let why = format!("there is no project {text:?} (ottiri_projects lists them)");
                    return Err(AgentError::new(ErrorCode::NotFound, why));
                }
            }
        };
        Ok(self.pick(&state, id))
    }

    fn pick(&self, state: &State, id: String) -> ChosenProject {
        ChosenProject {
            known: state.list.only([id.as_str()]),
            id,
        }
    }

    /// The Project for what this caller starts and names none for: its own.
    pub fn own(&self, caller: &Caller) -> Option<ChosenProject> {
        let (id, _) = self.of(caller.terminal()?)?;
        Some(self.pick(&self.lock(), id))
    }

    /// Learn the Project that a Terminal here gets. What this Host already knows about it stays:
    /// only a person's device brings changes from another Host.
    pub fn learn(&self, d: &Daemon, chosen: &ChosenProject) -> Result<(), String> {
        self.change(d, |list| {
            let mut news = chosen.known.only([chosen.id.as_str()]);
            let known: Vec<_> = list.entries().map(|(id, _)| id.to_owned()).collect();
            news.leave_out(&known);
            list.merge(&news.silent(), now_ms());
            Ok(())
        })
    }

    /// An agent with Control, or the user on this Host, organises the Projects. No agent changes
    /// which Project it has itself, also not by changing the list.
    pub fn edit(
        &self,
        d: &Daemon,
        caller: &Caller,
        action: ProjectAction,
    ) -> Result<NamedProject, AgentError> {
        const OWN: &str = "this would move you to another project; ask the user to do it";
        let me = caller.terminal().map(|t| t.info());
        let place = me.as_ref().and_then(|me| self.place_of(me));
        let mine = |list: &Projects| {
            let me = me.as_ref()?;
            let id = list.of(&me.meta, &me.spec.cwd, place.as_ref());
            id.map(str::to_owned)
        };
        let change = |what: &dyn Fn(&mut Projects) -> Result<(), &'static str>| {
            self.change(d, |list| {
                let before = mine(list);
                what(list)?;
                match mine(list) == before {
                    true => Ok(()),
                    false => Err(OWN),
                }
            })
        };
        let id = |text: &str| {
            let one = self.choose(d, text)?.id;
            match one.is_empty() {
                true => Err(AgentError::new(ErrorCode::BadRequest, "name a project")),
                false => Ok(one),
            }
        };
        let now = now_ms();
        let done = match action {
            ProjectAction::Create { name } => {
                let id = Uuid::new_v4().to_string();
                let made = change(&|list| list.create(&id, &name, now));
                made.map(|()| id)
            }
            ProjectAction::Rename { project, name } => {
                let id = id(&project)?;
                change(&|list| list.rename(&id, &name, now)).map(|()| id)
            }
            ProjectAction::Delete { project } => {
                let id = id(&project)?;
                change(&|list| list.delete(&id, now)).map(|()| id)
            }
            ProjectAction::Join { project, into } => {
                let (id, into) = (id(&project)?, id(&into)?);
                change(&|list| list.join(&id, &into, now)).map(|()| into)
            }
            ProjectAction::AddFolder { folder, into } => {
                let into = id(&into)?;
                if !Path::new(&folder).is_absolute() || !Path::new(&folder).is_dir() {
                    let why = format!("{folder} is not a folder (give the whole path)");
                    return Err(AgentError::new(ErrorCode::NotADirectory, why));
                }
                let part = part(&folder, look_up(&folder).ok().flatten().as_ref());
                change(&|list| list.join(&part, &into, now)).map(|()| into)
            }
            ProjectAction::Separate { part } => {
                if !self.lock().list.has(&part) {
                    let why = "give the id of a part, as ottiri_projects lists it";
                    return Err(AgentError::new(ErrorCode::NotFound, why));
                }
                change(&|list| list.separate(&part, now)).map(|()| part)
            }
        };
        let id = done.map_err(|why| {
            let code = match why == OWN {
                true => ErrorCode::SelfTarget,
                false => ErrorCode::BadRequest,
            };
            AgentError::new(code, why)
        })?;
        let state = self.lock();
        Ok(NamedProject {
            name: state.list.name(&id).to_owned(),
            parts: state.list.parts(&id).map(str::to_owned).collect(),
            id,
        })
    }
}

/// The Terminals in this folder that did not keep what it was at their start do so now. Whether
/// there was one.
fn keep(d: &Daemon, started: Started) -> bool {
    let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
    let all = reg.terminals.values();
    let kept: Vec<_> = all.filter(|t| t.keep_start(&started)).collect();
    if kept.is_empty() {
        return false;
    }
    // With the session too, for when it is resumed.
    let mut staged = d.stage_settings();
    for t in kept {
        let (spec, meta) = t.record();
        staged.start_known(&spec, &meta, t.id);
    }
    if let Err(e) = d.commit_staged(&reg, None, staged) {
        crate::log!(
            "WARN",
            "what {} was is not saved: {}",
            started.folder,
            String::from(e)
        );
    }
    d.projects.teams(d, &reg);
    true
}

/// What a folder is in the list: the repository that it is the top of, else itself.
fn part(folder: &str, place: Option<&Place>) -> String {
    let own = projects::folder_id(folder);
    match place.filter(|it| projects::folder_id(&it.root) == own) {
        Some(place) => place.id.clone(),
        None => own,
    }
}

fn digest(list: &Projects, roles: &Roles) -> Option<String> {
    (!list.is_empty() || !roles.is_empty()).then(|| list.digest_with(roles))
}

fn roles_file(projects: &Path) -> PathBuf {
    projects.with_file_name("roles.json")
}

/// A kept list, or an empty one. What cannot be read is moved aside and not replaced.
fn read<T: Default + serde::de::DeserializeOwned>(file: &Path) -> std::io::Result<T> {
    let text = match std::fs::read(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        // It would be replaced by an empty one.
        Err(error) => return Err(error),
    };
    serde_json::from_slice(&text).or_else(|error| {
        crate::log!(
            "WARN",
            "{} cannot be read, moved aside: {error}",
            file.display()
        );
        std::fs::rename(file, file.with_extension("json.unreadable"))?;
        Ok(T::default())
    })
}

fn write(file: &Path, list: &impl serde::Serialize) -> Result<(), String> {
    let text = serde_json::to_vec(list).map_err(|e| e.to_string())?;
    super::ring::write_private(file, &text)
        .map_err(|e| format!("cannot save {}: {e}", file.display()))
}

fn name(state: &State, id: &str, place: Option<&Place>) -> String {
    let named = state
        .list
        .entries()
        .any(|(it, entry)| it == id && entry.name.is_some());
    match place.filter(|it| it.id == id && !named) {
        Some(place) => place.name.clone(),
        None => state.list.name(id).to_owned(),
    }
}

/// The choice as a Terminal keeps it, and the role.
pub(crate) fn meta(chosen: Option<&ChosenProject>, role: Option<&Role>) -> Map<String, Value> {
    let one = chosen.map(|it| (projects::META.to_owned(), Value::from(it.id.as_str())));
    let role = role.map(|it| (roles::META.to_owned(), Value::from(it.id.as_str())));
    one.into_iter().chain(role).collect()
}

#[derive(Deserialize)]
struct Merge {
    #[serde(default)]
    list: Projects,
    #[serde(default)]
    roles: Roles,
}

#[derive(Deserialize)]
struct At {
    folders: Vec<String>,
}

pub(crate) fn call(
    d: &Daemon,
    role: Peer,
    who: super::host_update::Requester,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let bad = |e: serde_json::Error| e.to_string();
    if projects::person_only(method) {
        let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
        super::rights_person::check(&reg, who.ingress, who.pid).map_err(|it| it.to_string())?;
    }
    match method {
        "projects_get" => {}
        "projects_merge" => {
            let Merge { list, roles } = serde_json::from_value(params).map_err(bad)?;
            d.projects.change_both(d, |mine, own| {
                Ok(mine.merge(&list, now_ms()) | own.merge(&roles, now_ms()))
            })?;
        }
        "projects_at" => {
            let At { mut folders } = serde_json::from_value(params).map_err(bad)?;
            folders.truncate(FOLDERS_MAX);
            // A Mobile learns nothing about a folder in which no agent worked.
            let known = (role == Peer::Mobile).then(|| super::role::known_folders(&d.ctx));
            let places = folders.iter().map(|folder| {
                let may = known.as_ref().is_none_or(|it| it.contains(folder));
                may.then(|| look_up(folder).ok().flatten()).flatten()
            });
            return Ok(json!(places.collect::<Vec<_>>()));
        }
        _ => return Err(format!("unknown method {method}")),
    }
    Ok(json!(d.projects.held()))
}

/// The repository of `folder`, as its own git says it.
fn look_up(folder: &str) -> Result<Option<Place>, Silent> {
    let folder = Path::new(folder);
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(Silent);
    }
    let until = Instant::now() + GIT_TIME;
    let ask = |args: &[&str]| git(folder, args, until);
    let Some(found) = ask(&["rev-parse", "--show-toplevel", "--git-common-dir"])? else {
        return Ok(None);
    };
    let remotes = ask(&["remote"])?.unwrap_or_default();
    let mut remotes: Vec<_> = remotes.lines().collect();
    remotes.sort_by_key(|it| *it != "origin");
    let url = match remotes.first() {
        Some(it) => ask(&["remote", "get-url", it])?,
        None => None,
    };
    Ok(placed(folder, &found, url.as_deref()))
}

fn placed(folder: &Path, found: &str, url: Option<&str>) -> Option<Place> {
    let mut found = found.lines();
    let (root, common) = (found.next()?, found.next()?);
    let common = ottiri_platform::files::canonical(folder.join(common)).ok()?;
    // The main one, whichever worktree this is.
    let home = match common.file_name().is_some_and(|it| it == ".git") {
        true => common.parent()?,
        false => &common,
    };
    // Git writes `/` on Windows too.
    let root = match cfg!(windows) {
        true => root.replace('/', "\\"),
        false => root.to_owned(),
    };
    Some(Place::new(&root, home.to_str()?, url))
}

/// What git says; `None` when it refuses, or is not there.
fn git(folder: &Path, args: &[&str], until: Instant) -> Result<Option<String>, Silent> {
    use ottiri_platform::process::Tree;
    let mut command = std::process::Command::new("git");
    // Those of an own Terminal would name another repository.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(name);
    }
    command
        .args(args)
        .current_dir(folder)
        .env("GIT_OPTIONAL_LOCKS", "0");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Tree::prepare(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Silent),
    };
    let mut tree = Tree::of(&child).ok();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) if status.code().is_some() => return Ok(None),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                tree.as_mut().map(Tree::kill);
                _ = child.kill();
                _ = child.wait();
                return Err(Silent);
            }
        }
    }
    // A few lines: they fit in the pipe.
    let mut text = String::new();
    let mut out = child.stdout.take().ok_or(Silent)?;
    out.read_to_string(&mut text).map_err(|_| Silent)?;
    Ok(Some(text.trim_end().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_is_found_from_every_folder_and_worktree_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let top = ottiri_platform::files::canonical(dir.path()).unwrap();
        let (one, two) = (top.join("one"), top.join("two"));
        std::fs::create_dir_all(one.join("deep/er")).unwrap();
        let run = |folder: &Path, args: &[&str]| {
            let until = Instant::now() + GIT_TIME * 4;
            git(folder, args, until)
                .unwrap()
                .unwrap_or_else(|| panic!("git {args:?}"))
        };
        let of = |folder: &Path| look_up(folder.to_str().unwrap()).unwrap();
        assert_eq!(of(&one), None);
        run(&one, &["init", "-q"]);
        let name = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
        run(
            &one,
            &[&name[..], &["commit", "-qm", "x", "--allow-empty"]].concat(),
        );
        run(&one, &["worktree", "add", "-q", two.to_str().unwrap()]);
        // Without a remote it is known by its folder, on every worktree.
        let own = projects::folder_id(one.to_str().unwrap());
        assert_eq!(of(&one).unwrap().id, own);
        assert_eq!(of(&two).unwrap().id, own);
        run(
            &one,
            &["remote", "add", "fork", "https://example.com/me/thing"],
        );
        run(
            &one,
            &["remote", "add", "origin", "git@example.com:team/thing.git"],
        );
        let found = of(&one.join("deep/er")).unwrap();
        assert_eq!(
            (found.id.as_str(), found.name.as_str()),
            ("git:example.com/team/thing", "thing")
        );
        assert_eq!(found.root, one.to_str().unwrap());
        let other = of(&two).unwrap();
        assert_eq!(
            (other.id, other.root.as_str()),
            (found.id, two.to_str().unwrap())
        );
        assert_eq!(
            part(two.to_str().unwrap(), of(&two).as_ref()),
            "git:example.com/team/thing"
        );
    }

    /// A list that cannot be read is never replaced by an empty one.
    #[test]
    fn a_damaged_list_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("projects.json");
        std::fs::write(&file, b"{ half").unwrap();
        assert!(Store::open(file.clone()).unwrap().held().list.is_empty());
        assert_eq!(
            std::fs::read(file.with_extension("json.unreadable")).unwrap(),
            b"{ half"
        );
    }
}
