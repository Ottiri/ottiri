//! This Host's list of Projects and the repositories of its folders ([`ottiri_protocol::projects`],
//! ADR-0018).

use super::registry::{now_ms, Daemon};
use super::rights_caller::Caller;
use super::role::Role;
use super::terminal::Terminal;
use ottiri_protocol::agent_control::{
    AgentError, ChosenProject, ErrorCode, NamedProject, ProjectAction,
};
use ottiri_protocol::msg::TerminalInfo;
use ottiri_protocol::projects::{self, chosen, Held, Place, Projects, FOLDERS_MAX};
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
/// A folder can become a repository, and a repository can get another remote.
const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// A folder can be on a disk that does not answer.
const GIT_TIME: Duration = Duration::from_secs(5);

struct Seen {
    place: Option<Place>,
    at: Instant,
}

#[derive(Default)]
struct State {
    list: Projects,
    /// Of `list`; none while it is empty.
    digest: Option<String>,
    places: HashMap<String, Seen>,
    wanted: BTreeSet<String>,
    looking: bool,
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
        let mut state = State::default();
        match std::fs::read(&file) {
            Ok(text) => match serde_json::from_slice::<Projects>(&text) {
                Ok(list) => state.list = Projects::restored(list),
                Err(error) => {
                    let aside = file.with_extension("json.unreadable");
                    crate::log!("WARN", "projects.json cannot be read, moved aside: {error}");
                    std::fs::rename(&file, aside)?;
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // It would be replaced by an empty one.
            Err(error) => return Err(error),
        }
        state.digest = digest(&state.list);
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

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn held(&self) -> Held {
        let list = self.lock().list.clone();
        Held {
            digest: list.digest(),
            list,
        }
    }

    /// What `info` says about Projects. A folder that was not looked at for a while is looked at
    /// on another thread, which then tells everyone.
    pub fn tell(&self, info: &mut TerminalInfo) {
        let folder = &info.spec.cwd;
        let mut state = self.lock();
        info.projects.clone_from(&state.digest);
        let seen = state.places.get(folder);
        info.place = seen.and_then(|it| it.place.clone());
        if seen.is_some_and(|it| it.at.elapsed() < LOOK_AGAIN) {
            return;
        }
        state.wanted.insert(folder.clone());
        if state.looking {
            return;
        }
        let daemon = self
            .daemon
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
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
            let place = place(&folder);
            let at = Instant::now();
            let seen = Seen { place, at };
            let mut state = self.lock();
            let before = state.places.get(&folder).map(|it| &it.place);
            news |= before != Some(&seen.place) && (before.is_some() || seen.place.is_some());
            state.places.insert(folder, seen);
        }
        if news {
            super::artifacts::changed(d);
        }
        let listed: BTreeSet<_> = {
            let reg = d.reg.lock().unwrap_or_else(|e| e.into_inner());
            reg.terminals.values().map(|it| it.spec().cwd).collect()
        };
        self.lock()
            .places
            .retain(|folder, _| listed.contains(folder));
    }

    /// The place of a folder now, for one that is asked about directly.
    fn place(&self, folder: &str) -> Option<Place> {
        let known = self.lock().places.get(folder).map(|it| it.place.clone());
        known.unwrap_or_else(|| place(folder))
    }

    /// Change the list, keep it and tell everyone.
    fn change<T>(
        &self,
        d: &Daemon,
        what: impl FnOnce(&mut Projects) -> Result<T, &'static str>,
    ) -> Result<T, String> {
        let _one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = self.lock().list.clone();
        let done = what(&mut list)?;
        if list == self.lock().list {
            return Ok(done);
        }
        let text = serde_json::to_vec(&list).map_err(|e| e.to_string())?;
        super::ring::write_private(&self.file, &text)
            .map_err(|e| format!("cannot save the list of projects: {e}"))?;
        {
            let mut state = self.lock();
            (state.digest, state.list) = (digest(&list), list);
        }
        super::artifacts::changed(d);
        Ok(done)
    }

    /// The id and the name of the Project of a Terminal.
    fn of(&self, t: &Terminal) -> Option<(String, String)> {
        let info = t.info();
        let place = self.place(&info.spec.cwd);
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
            list.merge(&news, now_ms());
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
        let place = me.as_ref().and_then(|me| self.place(&me.spec.cwd));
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
                let part = part(&folder, self.place(&folder).as_ref());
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

/// What a folder is in the list: the repository that it is the top of, else itself.
fn part(folder: &str, place: Option<&Place>) -> String {
    let own = projects::folder_id(folder);
    match place.filter(|it| projects::folder_id(&it.root) == own) {
        Some(place) => place.id.clone(),
        None => own,
    }
}

fn digest(list: &Projects) -> Option<String> {
    (!list.is_empty()).then(|| list.digest())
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

/// The choice as a Terminal keeps it.
pub(crate) fn meta(chosen: Option<&ChosenProject>) -> Map<String, Value> {
    let one = chosen.map(|it| (projects::META.to_owned(), Value::from(it.id.as_str())));
    one.into_iter().collect()
}

/// The choice to keep with the agent session, so that it is there when it is resumed.
pub(crate) fn kept(meta: &Map<String, Value>) -> Option<String> {
    chosen(meta).map(str::to_owned)
}

#[derive(Deserialize)]
struct Merge {
    list: Projects,
}

#[derive(Deserialize)]
struct At {
    folders: Vec<String>,
}

pub(crate) fn call(
    d: &Daemon,
    role: Role,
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
            let Merge { list } = serde_json::from_value(params).map_err(bad)?;
            d.projects
                .change(d, |mine| Ok(mine.merge(&list, now_ms())))?;
        }
        "projects_at" => {
            let At { mut folders } = serde_json::from_value(params).map_err(bad)?;
            folders.truncate(FOLDERS_MAX);
            // A Mobile learns nothing about a folder in which no agent worked.
            let known = (role == Role::Mobile).then(|| super::role::known_folders(&d.ctx));
            let places = folders.iter().map(|folder| {
                let may = known.as_ref().is_none_or(|it| it.contains(folder));
                may.then(|| d.projects.place(folder)).flatten()
            });
            return Ok(json!(places.collect::<Vec<_>>()));
        }
        _ => return Err(format!("unknown method {method}")),
    }
    Ok(json!(d.projects.held()))
}

/// The repository of `folder`, as its own git says it.
fn place(folder: &str) -> Option<Place> {
    let folder = Path::new(folder);
    if !folder.is_absolute() || !folder.is_dir() {
        return None;
    }
    let until = Instant::now() + GIT_TIME;
    let ask = |args: &[&str]| git(folder, args, until);
    let found = ask(&["rev-parse", "--show-toplevel", "--git-common-dir"])?;
    let mut found = found.lines();
    let (root, common) = (found.next()?, found.next()?);
    let common = ottiri_platform::files::canonical(folder.join(common)).ok()?;
    // The main one, whichever worktree this is.
    let home = match common.file_name().is_some_and(|it| it == ".git") {
        true => common.parent()?,
        false => &common,
    };
    let remotes = ask(&["remote"]).unwrap_or_default();
    let mut remotes: Vec<_> = remotes.lines().collect();
    remotes.sort_by_key(|it| *it != "origin");
    let url = remotes
        .first()
        .and_then(|it| ask(&["remote", "get-url", it]));
    // Git writes `/` on Windows too.
    let root = match cfg!(windows) {
        true => root.replace('/', "\\"),
        false => root.to_owned(),
    };
    Some(Place::new(&root, home.to_str()?, url.as_deref()))
}

fn git(folder: &Path, args: &[&str], until: Instant) -> Option<String> {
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
    let mut child = command.spawn().ok()?;
    let mut tree = Tree::of(&child).ok();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                tree.as_mut().map(Tree::kill);
                _ = child.kill();
                _ = child.wait();
                return None;
            }
        }
    }
    // A few lines: they fit in the pipe.
    let mut text = String::new();
    child.stdout.take()?.read_to_string(&mut text).ok()?;
    Some(text.trim_end().to_owned())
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
            git(folder, args, until).unwrap_or_else(|| panic!("git {args:?}"))
        };
        let of = |folder: &Path| place(folder.to_str().unwrap());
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
