//! The search dialog. An open session is shown at once. A past session or a project fills the
//! New session dialog, which knows what to warn about.
use super::*;
use crate::{
    search::{self, Entry, Group},
    sessions::Recent,
};

/// A history that was read this recently is not asked for again.
const FRESH: Duration = Duration::from_secs(20);

/// What a Host said about its history, and when. An error has no time: it is asked again.
type History = (Option<Instant>, Result<Vec<Recent>, String>);

#[derive(Default)]
pub(super) struct Finder {
    open: bool,
    past: HashMap<String, History>,
    asking: HashSet<String>,
}

/// What a row leads to, in its `id`: this has to survive a new list.
enum Target<'a> {
    Open(&'a str, Uuid),
    Past(&'a str, &'a str, &'a str),
    Project(&'a str, &'a str),
}

impl<'a> Target<'a> {
    fn id(&self) -> String {
        match self {
            Self::Open(host, id) => format!("o\n{host}\n{id}"),
            Self::Past(host, agent, id) => format!("s\n{host}\n{agent}\n{id}"),
            Self::Project(host, path) => format!("p\n{host}\n{path}"),
        }
    }

    fn read(id: &'a str) -> Option<Self> {
        let (kind, rest) = id.split_once('\n')?;
        let (host, rest) = rest.split_once('\n')?;
        Some(match kind {
            "o" => Self::Open(host, Uuid::parse_str(rest).ok()?),
            "s" => {
                let (agent, id) = rest.split_once('\n')?;
                Self::Past(host, agent, id)
            }
            _ => Self::Project(host, rest),
        })
    }
}

impl App {
    pub(super) fn open_search(&self) {
        self.finder.borrow_mut().open = true;
        self.ui.set_search_text(Default::default());
        self.ui.set_search_at(0);
        self.ask_histories();
        self.show_search();
        // The first row, not its heading.
        self.ui.set_search_at(1);
    }

    pub(super) fn close_search(&self) {
        self.finder.borrow_mut().open = false;
    }

    fn ask_histories(&self) {
        let mut finder = self.finder.borrow_mut();
        for host in self.hosts.snapshot() {
            let id = host.status.host.clone();
            let asked = finder.past.get(&id).and_then(|(at, _)| *at);
            if !host.status.usable()
                || asked.is_some_and(|at| at.elapsed() < FRESH)
                || !finder.asking.insert(id.clone())
            {
                continue;
            }
            let of = id.clone();
            self.hosts.recent(&id, move |past| {
                post(move |app| {
                    {
                        let mut finder = app.finder.borrow_mut();
                        finder.asking.remove(&of);
                        let past = past.map_err(|error| error.message);
                        let at = past.is_ok().then(Instant::now);
                        // An old history is better than none.
                        if past.is_ok() || !matches!(finder.past.get(&of), Some((_, Ok(_)))) {
                            finder.past.insert(of, (at, past));
                        }
                    }
                    app.show_search();
                });
            });
        }
    }

    fn entries(&self, hosts: &[HostSnapshot]) -> Vec<Entry> {
        let state = self.state.borrow();
        let finder = self.finder.borrow();
        let world = self.known_work();
        let mut entries = Vec::new();
        for host in hosts {
            let id = &host.status.host;
            let name = label(&self.hosts.name(id));
            let online = host.status.usable();
            let mut projects = BTreeMap::<&str, u64>::new();
            let mut running = HashSet::new();
            let called = |path: &str| world.folder(host, path);
            for info in host.terminals.iter().flatten() {
                running.extend(info.spec.agent_session());
                let when = info.status_at_ms.unwrap_or(info.created_at_ms);
                let last = projects.entry(&info.spec.cwd).or_default();
                *last = when.max(*last);
                entries.push(Entry {
                    group: Group::Open,
                    id: Target::Open(id, info.terminal).id(),
                    title: title(id, info, &state.titles),
                    detail: format!("{} · {} · {name}", kind(info), world.called(id, info)),
                    more: label(&info.spec.cwd),
                    when,
                    lane: Some(overview::lane(info, online)),
                });
            }
            let Some((_, Ok(past))) = finder.past.get(id) else {
                continue;
            };
            for recent in past.iter().filter(|_| online) {
                let (past, path) = (&recent.past, recent.project_path.as_str());
                let when = millis(&past.timestamp).unwrap_or(0);
                let last = projects.entry(path).or_default();
                *last = when.max(*last);
                if running.contains(&(past.agent.as_str(), past.id.as_str())) {
                    continue;
                }
                let title = label(&past.title);
                let agent = match past.agent.as_str() {
                    "claude" => "Claude",
                    "codex" => "Codex",
                    _ => "Pi",
                };
                entries.push(Entry {
                    group: Group::Past,
                    id: Target::Past(id, &past.agent, &past.id).id(),
                    title: match title.is_empty() {
                        true => "Untitled session".into(),
                        false => title,
                    },
                    detail: format!("{agent} · {} · {name}", called(path)),
                    more: label(path),
                    when,
                    lane: None,
                });
            }
            entries.extend(
                projects
                    .into_iter()
                    .filter(|_| online)
                    .map(|(path, when)| Entry {
                        group: Group::Project,
                        id: Target::Project(id, path).id(),
                        title: called(path),
                        detail: format!("{name} · {}", label(path)),
                        more: String::new(),
                        when,
                        lane: None,
                    }),
            );
        }
        entries
    }

    pub(super) fn show_search(&self) {
        if !self.finder.borrow().open {
            return;
        }
        let ui = &self.ui;
        let hosts = self.hosts.snapshot();
        let entries = self.entries(&hosts);
        let now = now();
        let mut rows = Vec::new();
        let mut last = None;
        for entry in search::find(&entries, &ui.get_search_text()) {
            if last.replace(entry.group) != Some(entry.group) {
                rows.push(FoundRow {
                    heading: entry.group.heading().into(),
                    ..Default::default()
                });
            }
            let (state, tone) = match Target::read(&entry.id) {
                Some(Target::Open(host, id)) => {
                    let host = hosts.iter().find(|it| it.status.host == host);
                    let info = host.and_then(|host| {
                        let mut list = host.terminals.iter().flatten();
                        Some((list.find(|info| info.terminal == id)?, host))
                    });
                    info.map_or(("", Tone::Muted), |(info, host)| {
                        condition(info, host.status.usable(), false)
                    })
                }
                _ => ("", Tone::Muted),
            };
            let age = match entry.when {
                0 => String::new(),
                when => ago(when, now),
            };
            rows.push(FoundRow {
                heading: Default::default(),
                id: entry.id.as_str().into(),
                title: entry.title.as_str().into(),
                detail: entry.detail.as_str().into(),
                state: if state.is_empty() {
                    age.into()
                } else {
                    state.into()
                },
                tone,
                group: entry.group as i32,
            });
        }
        let finder = self.finder.borrow();
        let names = |ids: Vec<&String>| {
            let names: Vec<_> = ids.iter().map(|id| label(&self.hosts.name(id))).collect();
            names.join(", ")
        };
        let failed = finder.past.iter().filter(|(_, (_, past))| past.is_err());
        let failed = names(failed.map(|(id, _)| id).collect());
        let asking = names(finder.asking.iter().collect());
        ui.set_search_note(match (asking.is_empty(), failed.is_empty()) {
            (false, _) => format!("Reading the history of {asking}…").into(),
            (_, false) => format!("The history of {failed} is not available.").into(),
            _ if rows.is_empty() => "Nothing found".into(),
            _ => Default::default(),
        });
        // More rows arrive while a person chooses. The choice stays on what they see.
        let at = ui.get_search_at() as usize;
        let chosen = self.found_rows.row_data(at).map(|row| row.id);
        let place =
            chosen.and_then(|id| rows.iter().position(|row| !id.is_empty() && row.id == id));
        sync(&self.found_rows, rows);
        if let Some(place) = place {
            ui.set_search_at(place as i32);
        }
    }

    pub(super) fn search_changed(&self) {
        // The best match is chosen.
        self.ui.set_search_at(0);
        self.show_search();
        self.ui.set_search_at(1);
    }

    /// `true`: the New session dialog shall open.
    pub(super) fn go_to(&self, id: &str) -> bool {
        let Some(target) = Target::read(id) else {
            return false;
        };
        let (host, path, past) = match target {
            Target::Open(host, id) => {
                let key = (host.to_owned(), id);
                // The project filter must not hide the session that was asked for.
                self.state.borrow_mut().project.clear();
                // Nor may its folded heading.
                let project = self.project_of(&key).unwrap_or_default();
                let heading = {
                    let look = self.look.borrow();
                    let (of, id) = match look.by_project {
                        true => (&look.folded_projects, project.as_str()),
                        false => (&look.folded, host),
                    };
                    of.contains(id).then(|| id.to_owned())
                };
                if let Some(id) = heading {
                    self.fold(&id);
                }
                self.select(key);
                self.show(TERMINALS);
                return false;
            }
            Target::Project(host, path) => (host, path.to_owned(), None),
            Target::Past(host, agent, id) => {
                let finder = self.finder.borrow();
                let known = finder
                    .past
                    .get(host)
                    .and_then(|(_, past)| past.as_ref().ok());
                let found = known
                    .into_iter()
                    .flatten()
                    .find(|recent| recent.past.agent == agent && recent.past.id == id);
                let Some(recent) = found else { return false };
                (host, recent.project_path.clone(), Some(recent.past.clone()))
            }
        };
        let ui = &self.ui;
        ui.set_new_work(Default::default());
        self.choose_host(host);
        if ui.get_new_host() != host {
            self.notice("That Host is offline");
            return false;
        }
        ui.set_new_project(path.as_str().into());
        self.look(&path);
        if let Some(past) = past {
            ui.set_new_agent(past.agent.as_str().into());
            ui.set_new_past(past.id.as_str().into());
            // The rest of the project's history follows.
            let mut state = self.state.borrow_mut();
            if state.draft.past.is_empty() {
                state.draft.past.push(past);
            }
        }
        self.show_past();
        self.offer_options();
        true
    }
}
