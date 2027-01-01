//! Projects in the window: the list that it carries between Hosts, the choice for a session, and
//! what the menu of a Project does.
use super::*;
use crate::projects::{Choice, NONE, Suggestion, World};
use ottiri_protocol::{
    cap,
    projects::{Carrier, Held, Place, Projects, chosen},
    roles::Roles,
};

const FILE: &str = "projects.json";
const ROLES: &str = "roles.json";

/// What a list of Projects is open for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum For {
    /// The New session dialog.
    #[default]
    New,
    Move(Key),
    Join(String),
    Separate(String),
    Rename(String),
    Delete(String),
}

#[derive(Default)]
pub(super) struct Work {
    carrier: Carrier,
    /// Hosts that know Projects, also when they are away now.
    knows: HashSet<String>,
    pub world: Rc<World>,
    pub all: Vec<String>,
    pub of: For,
    pub choice: Choice,
    pub suggestion: Suggestion,
    /// What is in the field was typed, so only what it could be is offered.
    typing: bool,
}

impl Work {
    pub fn new(root: &Path) -> Self {
        Self {
            carrier: Carrier::new(
                Projects::restored(crate::saved::read(root, FILE).unwrap_or_default()),
                Roles::restored(crate::saved::read(root, ROLES).unwrap_or_default()),
            ),
            ..Default::default()
        }
    }
}

/// Another window of this profile may have written the file meanwhile.
fn keep<T: Default + serde::Serialize + serde::de::DeserializeOwned>(
    root: &Path,
    file: &str,
    add: impl FnOnce(&mut T) -> bool,
) -> std::io::Result<()> {
    let _one = crate::saved::lock(root, file)?;
    let mut all: T = crate::saved::read(root, file).unwrap_or_default();
    add(&mut all);
    crate::saved::replace(root, file, &serde_json::to_vec(&all)?)
}

/// Why something was refused, for a person.
pub(super) fn sentence(why: &str) -> String {
    let mut letters = why.chars();
    let first = letters.next().map(|it| it.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

/// What a part of a Project is, for a person.
fn part(id: &str) -> &str {
    let folder = id.strip_prefix("path:");
    folder.or_else(|| id.strip_prefix("git:")).unwrap_or("")
}

impl App {
    pub(super) fn known_work(&self) -> Rc<World> {
        self.work.borrow().world.clone()
    }

    /// Learn what the Hosts say about Projects, and bring each what it lacks.
    pub(super) fn follow_projects(&self, hosts: &[HostSnapshot]) {
        let mut work = self.work.borrow_mut();
        let work = &mut *work;
        for host in hosts {
            let id = &host.status.host;
            if !host.status.usable() {
                work.carrier.gone(id);
                continue;
            }
            let mut can = host.status.daemon_capabilities.iter();
            if !can.any(|it| it == cap::PROJECTS) {
                work.knows.remove(id);
                continue;
            }
            work.knows.insert(id.clone());
            let digest = host.terminals.iter().flatten().next();
            let digest = digest.and_then(|info| info.projects.clone());
            let apart = self.hosts.apart(id);
            let used = apart.then(|| {
                let sessions = host.terminals.iter().flatten();
                let ids = sessions.filter_map(|info| match chosen(&info.meta) {
                    Some(id) => Some(id.to_owned()),
                    None => info.place.as_ref().map(|it| it.id.clone()),
                });
                ids.collect()
            });
            let step = work
                .carrier
                .next(id, used.as_ref(), digest.as_deref(), now());
            if let Some(step) = step {
                let of = id.clone();
                self.hosts.carry(id, step, move |held| {
                    post(move |app| app.carried(&of, apart, held));
                });
            }
        }
        let world = World::new(
            (work.carrier.shown(), work.carrier.roles().clone()),
            hosts,
            &work.knows,
        );
        work.all = world.all(hosts);
        work.world = Rc::new(world);
    }

    fn carried(&self, host: &str, apart: bool, held: Result<Held, HostError>) {
        match held {
            Ok(held) => {
                let changed = self.work.borrow_mut().carrier.got(host, apart, held, now());
                if changed && !apart {
                    self.keep_projects();
                }
                self.refresh();
            }
            Err(error) => {
                eprintln!("ottiri: the projects of {host}: {error}");
                self.work.borrow_mut().carrier.failed(host);
            }
        }
    }

    fn keep_projects(&self) {
        // The Hosts have the list too, so this is only for the next start.
        let work = self.work.borrow();
        let (list, roles) = (work.carrier.list(), work.carrier.roles());
        let saved = keep(&self.root, FILE, |all: &mut Projects| {
            all.merge(list, now())
        });
        let saved =
            saved.and_then(|()| keep(&self.root, ROLES, |all: &mut Roles| all.merge(roles, now())));
        if let Err(error) = saved {
            eprintln!("ottiri: the projects and roles are not saved: {error}");
        }
    }

    /// Change the list, here and then on every Host.
    fn organise<T>(
        &self,
        ids: &[&str],
        what: impl FnOnce(&mut Projects, u64) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.reorganise(|carrier| {
            // One that only a Host outside the Ring told about is the Ring's from now on.
            let known = carrier.shown().only(ids.iter().copied());
            carrier.change(|list| {
                list.merge(&known, now());
                what(list, now())
            })
        })
    }

    pub(super) fn reorganise<T>(&self, what: impl FnOnce(&mut Carrier) -> T) -> T {
        let done = what(&mut self.work.borrow_mut().carrier);
        self.keep_projects();
        self.refresh();
        done
    }

    /// Let the project manager answer the prompts of the sessions that it started, or not any more.
    pub(super) fn let_answer(&self, id: &str) {
        let on = !self.known_work().list.answers(id);
        if let Err(why) = self.organise(&[id], |list, now| list.set_answers(id, on, now)) {
            self.notice(&sentence(why));
        }
    }

    /// Let the agents of a Project communicate, or not any more.
    pub(super) fn let_talk(&self, id: &str) {
        let on = !self.known_work().list.talks(id);
        if let Err(why) = self.organise(&[id], |list, now| list.set_talk(id, on, now)) {
            return self.notice(&sentence(why));
        }
        // What `give_role` said about it is done.
        self.notice("");
        let of = self.hosts_of(id);
        let hosts = self.hosts.snapshot();
        let apart = of.iter().filter(|id| self.hosts.apart(id));
        let apart: Vec<_> = apart.map(|id| self.hosts.name(id)).collect();
        if on && !apart.is_empty() {
            let which = apart.join(", ");
            self.notice(&format!(
                "Agents on {which} take no part: it is not in your Ring."
            ));
        }
        let old = hosts.iter().filter(|host| {
            let host = &host.status;
            of.contains(&host.host)
                && host.usable()
                && !host.daemon_capabilities.iter().any(|it| it == cap::ROLES)
        });
        let old: Vec<_> = old.map(|it| self.hosts.name(&it.status.host)).collect();
        if on && !old.is_empty() {
            let which = old.join(", ");
            self.notice(&format!(
                "Update {which}: agents there take part after that."
            ));
        }
    }

    /// Those of the Hosts that are only reached over SSH.
    pub(super) fn apart(&self, hosts: &[HostSnapshot]) -> HashSet<String> {
        let all = hosts.iter().map(|it| it.status.host.clone());
        all.filter(|id| self.hosts.apart(id)).collect()
    }

    /// The Hosts that have sessions of a Project, the one used last first.
    fn hosts_of(&self, project: &str) -> Vec<String> {
        let world = self.known_work();
        let mut found: Vec<(Option<u64>, String)> = Vec::new();
        for host in self.hosts.snapshot() {
            let id = &host.status.host;
            let sessions = host.terminals.iter().flatten();
            let sessions = sessions.filter(|it| row_id(world.of(id, it)) == project);
            let used = sessions.map(|it| it.status_at_ms.max(Some(it.created_at_ms)));
            if let Some(last) = used.max() {
                found.push((last, id.clone()));
            }
        }
        found.sort_by(|a, b| b.cmp(a));
        found.into_iter().map(|(_, id)| id).collect()
    }

    /// Where a new session of this Project starts, unless the person chooses another Host.
    pub(super) fn host_for(&self, project: &str) -> String {
        let hosts = self.hosts.snapshot();
        let usable = |id: &String| {
            let mut hosts = hosts.iter();
            hosts.any(|host| host.status.host == *id && host.status.usable())
        };
        let mut found = self.hosts_of(project);
        found.retain(usable);
        let state = self.state.borrow();
        let open = state.active.as_ref().map(|key| &key.0);
        let open = open.filter(|id| found.contains(id));
        let host = open.or(found.first()).cloned();
        host.unwrap_or_else(|| self.ui.get_new_host().into())
    }

    /// Whether sessions of this Host can get a Project.
    pub(super) fn sorts(&self, host: &str) -> bool {
        self.work.borrow().knows.contains(host)
    }

    /// The New session dialog opened, for a Project or for none in particular.
    pub(super) fn begin_choice(&self, project: &str) {
        let mut work = self.work.borrow_mut();
        work.of = For::New;
        work.typing = false;
        work.choice = match project {
            "" => Choice::Folder,
            NONE => Choice::None,
            id => Choice::Known(id.into()),
        };
    }

    /// The folder of the new session is in `place`.
    pub(super) fn suggest_project(&self, folder: &str, place: Option<Place>) {
        {
            let mut work = self.work.borrow_mut();
            let world = Rc::make_mut(&mut work.world);
            if let Some(place) = &place {
                world.learn(place);
            }
            work.suggestion = Suggestion::new(&work.world.list, folder, place.as_ref());
        }
        self.show_choice();
    }

    pub(super) fn type_project(&self, text: &str) {
        {
            let work = &mut *self.work.borrow_mut();
            work.typing = true;
            work.choice = Choice::typed(text, &work.world, &work.all, &work.suggestion);
        }
        self.show_choice();
    }

    pub(super) fn pick_project(&self, id: &str) {
        {
            let mut work = self.work.borrow_mut();
            work.typing = false;
            work.choice = match id {
                NONE => Choice::None,
                "" => return,
                id => Choice::Known(id.into()),
            };
        }
        self.show_choice();
    }

    /// The next one in the list. Where it is now.
    pub(super) fn step_project(&self, by: i32) -> i32 {
        let rows: Vec<_> = self.work_rows.iter().collect();
        let last = rows.len() as i32 - 1;
        let at = rows.iter().position(|row| row.marked);
        let next = match at {
            Some(at) => at as i32 + by,
            None => 0,
        };
        let next = next.min(last).max(0);
        if let Some(row) = rows.get(next as usize) {
            self.pick_project(&row.id);
        }
        // Without what was typed the list is a longer one.
        let at = self.work_rows.iter().position(|row| row.marked);
        at.unwrap_or(0) as i32
    }

    /// What the list offers, and the chosen one.
    fn show_choice(&self) {
        let mut places = HashMap::<String, Vec<String>>::new();
        let world = self.known_work();
        for host in self.hosts.snapshot() {
            let id = &host.status.host;
            let all: HashSet<_> = host
                .terminals
                .iter()
                .flatten()
                .filter_map(|info| world.of(id, info))
                .collect();
            for project in all {
                places
                    .entry(project)
                    .or_default()
                    .push(label(&self.hosts.name(id)));
            }
        }
        let work = self.work.borrow();
        let row = |id: &str, marked: bool| WorkRow {
            id: id.into(),
            name: world.name(id).into(),
            detail: places
                .get(id)
                .map(|it| it.join(", "))
                .unwrap_or_default()
                .into(),
            marked,
        };
        let text = work.choice.text(&world, &work.suggestion);
        let chosen = match &work.choice {
            Choice::Folder => Some(work.suggestion.now.as_deref().unwrap_or(NONE)),
            Choice::None => Some(NONE),
            Choice::Known(id) => Some(id.as_str()),
            Choice::New(_) => None,
        };
        let needle = match (&work.choice, work.typing) {
            (Choice::New(text), true) => text.to_lowercase(),
            _ => String::new(),
        };
        let found = |id: &&String| world.name(id).to_lowercase().contains(&needle);
        let mut rows = Vec::new();
        match &work.of {
            For::Separate(of) => {
                rows.extend(world.list.parts(of).map(|id| WorkRow {
                    detail: label(part(id)).into(),
                    ..row(id, chosen == Some(id))
                }));
            }
            For::Join(of) => {
                let others = work.all.iter().filter(|id| *id != of).filter(found);
                rows.extend(others.map(|id| row(id, chosen == Some(id))));
            }
            _ => {
                if let Choice::New(name) = &work.choice {
                    rows.push(WorkRow {
                        name: label(name).into(),
                        detail: "New project".into(),
                        marked: true,
                        ..Default::default()
                    });
                }
                let own = work.suggestion.own.as_ref();
                rows.extend(own.filter(found).map(|id| WorkRow {
                    detail: "Suggested by the folder".into(),
                    ..row(id, chosen == Some(id))
                }));
                let others = work.all.iter().filter(|id| Some(*id) != own).filter(found);
                rows.extend(others.map(|id| row(id, chosen == Some(id))));
                if needle.is_empty() {
                    rows.push(WorkRow {
                        id: NONE.into(),
                        name: "No project".into(),
                        detail: Default::default(),
                        marked: chosen == Some(NONE),
                    });
                }
            }
        }
        let ready = match &work.of {
            For::Join(_) | For::Separate(_) => rows.iter().any(|row| row.marked),
            _ => true,
        };
        if !work.typing {
            self.ui.set_work_text(text.as_str().into());
        }
        self.ui.set_work_ready(ready);
        self.ui.set_work_error(Default::default());
        sync(&self.work_rows, rows);
    }

    /// Ask about a Project, or about the session chosen by [`App::aim`]. `false`: it is gone.
    pub(super) fn ask_project(&self, ask: WorkAsk, project: &str) -> bool {
        let world = self.known_work();
        let id = project.to_owned();
        let (of, choice, suggestion) = match ask {
            WorkAsk::Move => {
                let Some(key) = self.about() else {
                    return false;
                };
                let Some(info) = self.info(&key) else {
                    return false;
                };
                let place = world.place(&key.0, &info);
                let suggestion = Suggestion::new(&world.list, &info.spec.cwd, place.as_ref());
                let now = world.of(&key.0, &info);
                (
                    For::Move(key),
                    now.map_or(Choice::None, Choice::Known),
                    suggestion,
                )
            }
            WorkAsk::Join => (For::Join(id), Choice::None, Default::default()),
            WorkAsk::Separate => (For::Separate(id), Choice::None, Default::default()),
            WorkAsk::Rename => (
                For::Rename(id.clone()),
                Choice::Known(id),
                Default::default(),
            ),
            WorkAsk::Delete => (For::Delete(id), Choice::None, Default::default()),
            WorkAsk::None => return false,
        };
        self.ui.set_work_about(match &of {
            For::Move(_) => self.ui.get_about_title(),
            _ => world.name(project).into(),
        });
        {
            let mut work = self.work.borrow_mut();
            (work.of, work.choice, work.suggestion) = (of, choice, suggestion);
            work.typing = false;
        }
        self.show_choice();
        true
    }

    /// What the dialog asked for. `false`: it says why not, and stays.
    pub(super) fn do_project(&self) -> bool {
        let (of, choice) = {
            let work = self.work.borrow();
            (work.of.clone(), work.choice.clone())
        };
        let text = self.ui.get_work_text();
        let done = match (of, choice) {
            (For::Move(key), _) => return self.move_session(key),
            (For::Join(id), Choice::Known(into)) => {
                self.organise(&[&id, &into], |list, now| list.join(&id, &into, now))
            }
            (For::Separate(_), Choice::Known(part)) => {
                self.organise(&[&part], |list, now| list.separate(&part, now))
            }
            (For::Rename(id), _) => self.organise(&[&id], |list, now| list.rename(&id, &text, now)),
            (For::Delete(id), _) => self.organise(&[&id], |list, now| list.delete(&id, now)),
            _ => Err("Choose a project"),
        };
        self.say_refused(done)
    }

    fn say_refused(&self, done: Result<(), &'static str>) -> bool {
        if let Err(why) = done {
            self.ui.set_work_error(sentence(why).into());
        }
        done.is_ok()
    }

    /// The Project that was chosen, as a Host has to be told.
    /// Whether the session that is about to start gets a Project.
    pub(super) fn new_has_project(&self) -> bool {
        let work = self.work.borrow();
        match &work.choice {
            Choice::Folder => work.suggestion.now.is_some(),
            Choice::None => false,
            Choice::Known(_) | Choice::New(_) => true,
        }
    }

    pub(super) fn settle_choice(
        &self,
        resumed: bool,
    ) -> Result<(Projects, Option<serde_json::Value>), &'static str> {
        let (choice, suggestion) = {
            let work = self.work.borrow();
            (work.choice.clone(), work.suggestion.clone())
        };
        let ids = match &choice {
            Choice::Folder | Choice::None => {
                return choice.settle(&mut Projects::default(), &suggestion, resumed, 0);
            }
            Choice::Known(id) => vec![id.as_str()],
            Choice::New(_) => Vec::new(),
        };
        self.organise(&ids, |list, now| {
            choice.settle(list, &suggestion, resumed, now)
        })
    }

    fn move_session(&self, key: Key) -> bool {
        let (known, value) = match self.settle_choice(false) {
            Ok((known, value)) => (known, value.unwrap_or_default()),
            Err(why) => return self.say_refused(Err(why)),
        };
        let host = key.0.clone();
        self.hosts
            .move_to(&key.0, key.1, (known, value), move |result| {
                if let Err(error) = result {
                    post(move |app| {
                        let doubt = "The session may be moved: the list shows it then.";
                        app.not_done(&error, &host, "Not moved", doubt);
                    });
                }
            });
        true
    }

    /// List the sessions by Project, or by Host again. Only in the windows of this computer.
    pub(super) fn group_by(&self, project: bool) {
        let saved = {
            let mut look = self.look.borrow_mut();
            look.by_project = project;
            look.save(&self.root)
        };
        if let Err(error) = saved {
            self.notice(&format!("{error:#}"));
        }
        self.refresh();
        self.ui.set_bring(self.ui.get_bring().wrapping_add(1));
    }
}

/// What the list and the filter call it.
pub(super) fn row_id(project: Option<String>) -> String {
    project.unwrap_or_else(|| NONE.into())
}
