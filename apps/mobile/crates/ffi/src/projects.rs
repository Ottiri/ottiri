//! Projects across Hosts (ADR-0018): which Project each Terminal has, for the snapshot, and what
//! a person changes about them. The rules are ottiri-protocol's ([`ottiri_protocol::projects`]);
//! this module asks them and moves the list. The roles of agents ([`crate::roles`]) travel with it.
//!
//! - **The list** is the [`Carrier`]'s. It starts with what this phone kept (`projects.json`),
//!   takes over what each Host has, and goes to every Host that lacks something: [`carry`] runs
//!   after each Terminal list and after each change. A Host that is offline gets it when it is
//!   back.
//! - **A Host without `projects`** says no place and no list. Its Terminals are shown by folder,
//!   and nothing about them can be changed.
//! - **A choice needs its Project on the Host first**: [`bring`] merges it there, then the
//!   request that names it goes out on the same session.

use crate::error::FfiError;
use crate::hosts::now_ms;
use crate::request::{self, fence_terminal, Target};
use crate::ring::{Core, St};
use crate::types::{AnsweredPrompt, HostView, NamedProject, ProjectInfo, ProjectPart};
use ottiri_protocol::msg::{ClientMsg, TerminalInfo};
use ottiri_protocol::projects::{
    self, chosen, folder_id, manager_key, started_by, Answer, Held, Place, Projects, Step, ANSWERS,
    FOLDERS_MAX, MANAGER_KEY, META, NAME_MAX_CHARS, STARTED_BY,
};
use ottiri_protocol::ring::SignKey;
use ottiri_protocol::roles::{self, Roles};
use ottiri_protocol::typing::Seen;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

/// Without it a Host has no Projects ([`crate::caps::HostFeatures::projects`]).
pub(crate) const PROJECTS: &str = ottiri_protocol::cap::PROJECTS;
/// The Host saves its list, or asks Git about a few folders.
const TIMEOUT: Duration = Duration::from_secs(20);

/// What a Host's newest Terminal list says that only this app's core needs.
#[derive(Default)]
pub(crate) struct Said {
    /// The Host's list, by its digest.
    digest: Option<String>,
    terminals: HashMap<String, Own>,
    /// The run and the question of each Terminal, for what is typed there.
    pub(crate) typing: HashMap<uuid::Uuid, Seen>,
}

/// One Terminal's choices, what its Host keeps about its project manager, and the repository of its folder.
#[derive(Default)]
struct Own {
    meta: Map<String, Value>,
    place: Option<Place>,
}

impl Said {
    pub(crate) fn of(list: &[TerminalInfo]) -> Said {
        let own = |t: &TerminalInfo| {
            let project = chosen(&t.meta).map(|id| (META.to_owned(), id.into()));
            let role = roles::chosen(&t.meta).map(|id| (roles::META.to_owned(), id.into()));
            let kept = [MANAGER_KEY, STARTED_BY, ANSWERS].into_iter();
            let kept = kept.filter_map(|it| Some((it.to_owned(), t.meta.get(it)?.clone())));
            Own {
                meta: project.into_iter().chain(role).chain(kept).collect(),
                place: t.place.clone(),
            }
        };
        Said {
            typing: list.iter().map(|t| (t.terminal, Seen::of(t))).collect(),
            digest: list.iter().find_map(|t| t.projects.clone()),
            terminals: list
                .iter()
                .map(|t| (t.terminal.to_string(), own(t)))
                .collect(),
        }
    }
}

/// The list and what repositories call themselves, to name a Project.
struct Names<'a> {
    list: &'a Projects,
    places: HashMap<&'a str, &'a str>,
}

impl<'a> Names<'a> {
    fn new(list: &'a Projects, places: impl Iterator<Item = &'a Place>) -> Self {
        let places = places.map(|p| (p.id.as_str(), p.name.as_str())).collect();
        Names { list, places }
    }

    fn name(&self, id: &str) -> String {
        let given = self
            .list
            .entries()
            .any(|(it, entry)| it == id && entry.name.is_some());
        match self.places.get(id).filter(|_| !given) {
            Some(name) => (*name).to_owned(),
            None => self.list.name(id).to_owned(),
        }
    }

    fn named(&self, id: &str) -> NamedProject {
        NamedProject {
            id: id.to_owned(),
            name: self.name(id),
        }
    }

    /// The Project a folder suggests. One that was deleted is still offered: whoever chooses it
    /// wants it back.
    fn offered(&self, folder: &str, place: Option<&Place>) -> Option<NamedProject> {
        let there = self.list.suggested(folder, place);
        let id = there.or(place.map(|it| self.list.end(&it.id)))?;
        Some(self.named(id))
    }
}

/// Says each Terminal's Project and role in `hosts`, and all Projects in the order they are shown.
pub(crate) fn fill(st: &St, hosts: &mut [HostView]) -> Vec<ProjectInfo> {
    let none = Own::default();
    let list = st.carrier.shown();
    let said = |key: &str| {
        let key = SignKey::parse(key).ok()?;
        st.hosts.get(&key).map(|h| &h.said)
    };
    let places = st.hosts.values().flat_map(|h| h.said.terminals.values());
    let names = Names::new(&list, places.filter_map(|own| own.place.as_ref()));
    let mut all: BTreeMap<String, bool> = list.named().map(|id| (id.to_owned(), true)).collect();
    let roles = st.carrier.roles();
    let mut starters = HashMap::new();
    for h in hosts.iter() {
        let said = said(&h.member.sign_key);
        for t in &h.terminals {
            let Some(own) = said.and_then(|it| it.terminals.get(&t.id)) else {
                continue;
            };
            let name = t.custom_title.clone().or(t.title.clone());
            let key = manager_key(&own.meta, &t.id).to_owned();
            starters.insert(key, name.unwrap_or_default());
        }
    }
    for h in hosts {
        let can = h.features.is_some_and(|f| f.projects);
        let said = said(&h.member.sign_key);
        for t in &mut h.terminals {
            let own = said.and_then(|it| it.terminals.get(&t.id)).unwrap_or(&none);
            let place = own.place.as_ref();
            let (id, offered) = match can {
                true => (
                    list.of(&own.meta, &t.cwd, place).map(str::to_owned),
                    names.offered(&t.cwd, place),
                ),
                false => (Some(folder_id(&t.cwd)), None),
            };
            t.suggested_project = offered;
            t.project_name = id.as_deref().map(|id| names.name(id));
            if let Some(id) = &id {
                *all.entry(id.clone()).or_default() |= can;
            }
            t.project = id;
            let role = h.features.filter(|f| f.roles);
            let role = role.and_then(|_| list.role(roles, t.project.as_deref(), &own.meta, &t.id));
            (t.role, t.role_name) = role.map(|it| (it.id, it.name)).unzip();
            if let Some(by) = started_by(&own.meta) {
                let acts = t.project.as_deref().filter(|id| list.talks(id));
                let acts = acts.and_then(|id| list.acting(roles, id));
                t.managed = acts.is_some_and(|it| it.key == by);
                t.started_by = Some(starters.get(by).cloned().unwrap_or_default());
                let all = Answer::all(&own.meta).into_iter().rev();
                let view = |it: Answer| AnsweredPrompt {
                    question: it.question,
                    answer: it.answer,
                };
                t.answered = all.map(view).collect();
            }
        }
    }
    let mut all: Vec<_> = all
        .into_iter()
        .map(|(id, changeable)| ProjectInfo {
            name: names.name(&id),
            parts: parts(&names, &id),
            communicates: list.talks(&id),
            manager_answers: list.acting(roles, &id).map(|_| list.answers(&id)),
            id,
            changeable,
        })
        .collect();
    all.sort_by_cached_key(|it| (it.name.to_lowercase(), it.id.clone()));
    all
}

fn parts(names: &Names, id: &str) -> Vec<ProjectPart> {
    let part = |id: &str| ProjectPart {
        id: id.to_owned(),
        name: names.name(id),
        // The folder, or the address of the repository.
        place: id.split_once(':').map(|(_, place)| place.to_owned()),
    };
    names.list.parts(id).map(part).collect()
}

// ---- Carrying the list ----------------------------------------------------------------------

/// Another session of a Host: nothing that was asked before is still on its way.
pub(crate) fn session_ready(core: &Core, host: SignKey) {
    core.st().carrier.gone(&host.to_b64());
}

/// Asks each Host for its list, or brings it what it lacks.
pub(crate) fn carry(core: &Arc<Core>) {
    let mut steps = vec![];
    {
        let mut st = core.st();
        let st = &mut *st;
        for (key, h) in &st.hosts {
            if h.current_terminals().is_none() || !h.features().projects {
                continue;
            }
            let Some(channel) = h.channel() else { continue };
            let digest = h.said.digest.as_deref();
            if let Some(step) = st.carrier.next(&key.to_b64(), None, digest, now_ms()) {
                steps.push((*key, channel, step, h.features().roles));
            }
        }
    }
    // Not under the state's lock, which the answer takes.
    for (key, channel, step, knows_roles) in steps {
        let msg = match &step {
            Step::Get => call("projects_get", json!({})),
            Step::Merge(list, roles) => merge(list, knows_roles.then_some(roles)),
        };
        let (weak, token) = (Arc::downgrade(core), channel.token());
        let sent = channel.request_then(&msg, TIMEOUT, move |answer| {
            let held = answer.ok().and_then(Result::ok);
            let held = held.and_then(|it| serde_json::from_value(it).ok());
            if let Some(core) = weak.upgrade() {
                answered(&core, key, token, held);
            }
        });
        if sent.is_err() {
            answered(core, key, token, None);
        }
    }
}

fn answered(core: &Arc<Core>, host: SignKey, token: u64, held: Option<Held>) {
    {
        let mut st = core.st();
        let st = &mut *st;
        // An answer of an earlier session says nothing about this one.
        let now = st.hosts.get_mut(&host);
        let Some(h) = now.filter(|h| h.channel().is_some_and(|c| c.token() == token)) else {
            return;
        };
        let name = host.to_b64();
        let Some(held) = held else {
            return st.carrier.failed(&name);
        };
        // Newer than what its last Terminal list said.
        h.said.digest = Some(held.digest.clone());
        if st.carrier.got(&name, false, held, now_ms()) {
            core.save_projects();
        }
    }
    core.changed();
    carry(core);
}

fn call(method: &str, params: Value) -> ClientMsg {
    ClientMsg::Call {
        method: method.into(),
        params,
    }
}

/// `roles`: only for a Host that knows them.
fn merge(list: &Projects, roles: Option<&Roles>) -> ClientMsg {
    let mut params = json!({ "list": list });
    if let Some(roles) = roles {
        params["roles"] = json!(roles);
    }
    call("projects_merge", params)
}

/// The Host of `t` knows the Project `id` before something there gets it. One that was deleted
/// is there again: a person chose it.
pub(crate) async fn bring(core: &Arc<Core>, t: &Target, id: &str) -> Result<(), FfiError> {
    if id.is_empty() {
        return Ok(());
    }
    let list = {
        let mut st = core.st();
        let restored = st.carrier.change(|list| list.restore(id, now_ms()));
        restored.map_err(FfiError::internal)?;
        st.carrier.list().only([id])
    };
    changed(core);
    if list.is_empty() {
        return Ok(());
    }
    // It names only a Project: without an answer nothing else happened.
    request::read_outcome(t.channel.request(&merge(&list, None), TIMEOUT).await)?;
    Ok(())
}

/// The Host of `t` knows role `id` before an agent there gets it: the agent reads what it does
/// when it starts.
pub(crate) async fn bring_role(core: &Arc<Core>, t: &Target, id: &str) -> Result<(), FfiError> {
    let news = {
        let st = core.st();
        let (list, roles) = (st.carrier.list(), st.carrier.roles());
        if roles.get(id).is_none() {
            return Err(FfiError::internal("there is no such role"));
        }
        let held = st.hosts.get(&t.key).and_then(|h| h.said.digest.clone());
        let same = roles.is_empty() || held == Some(list.digest_with(roles));
        (!same).then(|| merge(&Projects::default(), Some(roles)))
    };
    if let Some(news) = news {
        request::read_outcome(t.channel.request(&news, TIMEOUT).await)?;
    }
    Ok(())
}

// ---- What a person changes ------------------------------------------------------------------

/// `text` as a Project's name would be kept, or why it cannot be one.
pub(crate) fn check_name(text: &str) -> Result<String, FfiError> {
    projects::name(text).map_err(|_| FfiError::InvalidName {
        reason: match text.trim() {
            "" => "blank",
            it if it.chars().count() > NAME_MAX_CHARS => "too-long",
            _ => "controls",
        }
        .into(),
        max_chars: NAME_MAX_CHARS as u32,
    })
}

/// Changes the list here, keeps it and brings it to every Host.
pub(crate) fn change(
    core: &Arc<Core>,
    what: impl FnOnce(&mut Projects, u64) -> Result<(), &'static str>,
) -> Result<(), FfiError> {
    {
        let mut st = core.st();
        if st.chain.is_none() {
            return Err(FfiError::NotPaired);
        }
        st.carrier
            .change(|list| what(list, now_ms()))
            .map_err(FfiError::internal)?;
    }
    changed(core);
    Ok(())
}

fn changed(core: &Arc<Core>) {
    core.save_projects();
    core.changed();
    carry(core);
}

pub(crate) fn create(core: &Arc<Core>, name: &str) -> Result<String, FfiError> {
    let name = check_name(name)?;
    let id = crate::newchat::random_uuid()?.to_string();
    change(core, |list, now| list.create(&id, &name, now))?;
    Ok(id)
}

/// Puts Terminal `id` of Host `host` into `project` (empty: none), on session `epoch` of the
/// Host only. The one its folder suggests is no choice of its own: the Terminal follows its
/// folder again.
pub(crate) async fn move_terminal(
    core: Arc<Core>,
    host: String,
    id: String,
    project: String,
    epoch: u64,
) -> Result<(), FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let t = request::target_checked(&core, &host, &[PROJECTS], |h| {
        fence_terminal(h, epoch, &id).map(|_| ())
    })?;
    bring(&core, &t, &project).await?;
    let follows = {
        let st = core.st();
        let h = st.hosts.get(&t.key);
        let folder = h.and_then(|h| h.known_terminal(&id)).map(|v| &v.cwd);
        let own = h.and_then(|h| h.said.terminals.get(&id));
        let list = st.carrier.list();
        folder
            .zip(own)
            .and_then(|(folder, own)| list.suggested(folder, own.place.as_ref()))
            == Some(&project)
    };
    let choice = match follows {
        true => Value::Null,
        false => project.into(),
    };
    let msg = ClientMsg::TermUpdate {
        terminal,
        session_id: None,
        meta: Some([(META.to_owned(), choice)].into_iter().collect()),
    };
    t.call(&msg, crate::rename::RENAME_TIMEOUT).await?;
    Ok(())
}

/// The Project each of `folders` on Host `host` suggests, in their order; none for a folder that
/// suggests nothing or in which no agent worked.
pub(crate) async fn projects_at(
    core: Arc<Core>,
    host: String,
    mut folders: Vec<String>,
) -> Result<Vec<Option<NamedProject>>, FfiError> {
    let t = request::target(&core, &host, &[PROJECTS])?;
    folders.truncate(FOLDERS_MAX);
    let ask = call("projects_at", json!({ "folders": folders }));
    let got = request::read_outcome(t.channel.request(&ask, TIMEOUT).await)?;
    let places: Vec<Option<Place>> = serde_json::from_value(got).map_err(FfiError::internal)?;
    let st = core.st();
    let list = st.carrier.shown();
    let names = Names::new(&list, places.iter().flatten());
    let at = |(folder, place): (&String, &Option<Place>)| {
        let id = list.suggested(folder, place.as_ref())?;
        Some(names.named(id))
    };
    Ok(folders.iter().zip(&places).map(at).collect())
}
