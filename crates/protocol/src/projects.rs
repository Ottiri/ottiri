//! Projects (ADR-0018, capability [`crate::cap::PROJECTS`]): the list that every Host of a Ring
//! keeps, which Project a Terminal has, and how Desktops and Mobiles carry changes from one Host
//! to the others. The rules are here once, for the Host, the Desktop and the Mobile.
//!
//! The calls, for a Desktop and a Mobile:
//! - `projects_get`: the Host's list, as [`Held`].
//! - `projects_merge {list, roles}`: take the newer entries of both over (ADR-0019 for `roles`);
//!   answered with [`Held`]. Only a person's connection may.
//! - `projects_at {folders}`: the [`Place`] of each folder, `null` for one outside a repository.
//!
//! A Terminal says its choice in `meta` under [`META`]; without one its folder suggests the
//! Project.

use crate::roles::{Role, Roles, MANAGER};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The Project chosen for a Terminal, in its `meta`: an id, or empty for none.
pub const META: &str = "project";
/// Where a Terminal keeps the place that its folder was when it started ([`Started`]). Its Host
/// alone writes it.
pub const STARTED: &str = "startPlace";
/// What a Terminal that is or was a project manager is called in [`Manager::key`], when that is not
/// its id: its session was resumed in a new Terminal. Its Host alone writes it.
pub const MANAGER_KEY: &str = "managerKey";
/// The [`Manager::key`] of the project manager that started a Terminal. Its Host alone writes it.
pub const STARTED_BY: &str = "startedBy";
/// What only the Host of a Terminal writes in its `meta`.
pub const HOST_ONLY: [&str; 4] = [STARTED, MANAGER_KEY, STARTED_BY, ANSWERS];
/// What the project manager answered in a Terminal: a list of [`Answer`].
pub const ANSWERS: &str = "managerAnswers";
pub const ANSWERS_MAX: usize = 20;

/// A permission prompt that the project manager answered.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Answer {
    pub at: u64,
    pub question: String,
    pub answer: String,
}

impl Answer {
    /// Those of a Terminal, the newest last.
    pub fn all(meta: &Map<String, Value>) -> Vec<Answer> {
        let kept = meta.get(ANSWERS).cloned();
        kept.and_then(|it| serde_json::from_value(it).ok())
            .unwrap_or_default()
    }
}
pub const NAME_MAX_CHARS: usize = 80;
pub const ID_MAX_BYTES: usize = 1024;
/// The most entries a list takes. Those of deleted Projects make room for others.
pub const ENTRIES_MAX: usize = 4000;
/// A change from later than this is from a wrong clock, and would win over every other one.
const AHEAD_MAX_MS: u64 = 24 * 60 * 60 * 1000;
/// The most folders of one `projects_at`.
pub const FOLDERS_MAX: usize = 200;
/// Joined Projects can be joined again, but not without end.
const JOINS_MAX: usize = 32;
const MANAGER_MAX_BYTES: usize = 64;
const FOLDER: &str = "path:";
const REMOTE: &str = "git:";

/// Calls that only a person may make.
pub fn person_only(method: &str) -> bool {
    method == "projects_merge"
}

/// The repository of a folder. Its id is the same on every Host for the same remote.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Place {
    /// The Project it is as long as nobody joined it to another one.
    pub id: String,
    /// The top folder of the repository, or of this worktree of it.
    pub root: String,
    pub name: String,
}

impl Place {
    /// The place of a repository in `root` with this remote. One without a remote, or with one
    /// that is only a folder, counts by `home`: its main worktree.
    pub fn new(root: &str, home: &str, remote: Option<&str>) -> Place {
        let (id, name) = remote
            .and_then(remote_id)
            .unwrap_or_else(|| (folder_id(home), last(home).to_owned()));
        Place {
            id,
            root: root.to_owned(),
            name,
        }
    }
}

/// The id of a folder that a person added to a Project.
pub fn folder_id(path: &str) -> String {
    let path = match path.trim_end_matches(['/', '\\']) {
        "" => path,
        path => path,
    };
    format!("{FOLDER}{path}")
}

fn last(path: &str) -> &str {
    let parts = path.rsplit(['/', '\\']);
    parts.into_iter().find(|it| !it.is_empty()).unwrap_or(path)
}

/// The id and the name of a remote. Users, passwords, ports and the way to reach it do not
/// count: `git@host:a/b.git` and `https://token@host/a/b` are the same.
fn remote_id(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    // `ext::command`: what follows is no address.
    if url.contains("::") {
        return None;
    }
    let (host, path) = match url.split_once("://") {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("file") => return None,
        Some((_, rest)) => rest.split_once('/')?,
        // `C:\folder` and `./a:b` are folders.
        None => url
            .split_once(':')
            .filter(|(host, _)| host.len() > 1 && !host.contains(['/', '\\']))?,
    };
    let host = host.rsplit('@').next()?;
    let host = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|it| it.is_ascii_digit()) => name,
        _ => host,
    };
    let host = host.to_ascii_lowercase();
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.trim_end_matches('/');
    // With an `@` in the path, a password may have been cut in two.
    if host.is_empty() || path.is_empty() || path.contains('@') {
        return None;
    }
    // These do not tell capital letters apart.
    let same = ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];
    let id = match same.contains(&host.as_str()) {
        true => path.to_ascii_lowercase(),
        false => path.to_owned(),
    };
    Some((format!("{REMOTE}{host}/{id}"), last(path).to_owned()))
}

/// Whether a change is from a wrong clock.
pub(crate) fn ahead(at: u64, now: u64) -> bool {
    at > now.saturating_add(AHEAD_MAX_MS)
}

/// When a change is that replaces one of `at`: later, also when another device's clock is ahead.
pub(crate) fn later(at: u64, now: u64) -> u64 {
    match ahead(at, now) {
        true => now,
        false => now.max(at + 1),
    }
}

/// The project manager (ADR-0020). Only a person's device names one.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Manager {
    /// The Ring key of its Host. Without one it has its right on its own Host only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Its Terminal: [`manager_key`].
    pub key: String,
}

/// What a Terminal is called as a project manager.
pub fn manager_key(meta: &Map<String, Value>, terminal: &str) -> String {
    let kept = meta.get(MANAGER_KEY).and_then(Value::as_str);
    kept.unwrap_or(terminal).to_owned()
}

/// The project manager that started a Terminal.
pub fn started_by(meta: &Map<String, Value>) -> Option<&str> {
    meta.get(STARTED_BY)?.as_str()
}

/// What is known about one id. Each entry is merged on its own, and the later change wins.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(default)]
pub struct Entry {
    /// When it was changed, in Unix milliseconds.
    pub at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The Project that this one, or this folder, was joined to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
    /// Its Terminals have none.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// Its agents may send to, read and wait for each other (ADR-0019). Only a person's device
    /// turns it on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub talk: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager: Option<Manager>,
    /// The project manager may answer the permission prompts of the sessions that it started. Only
    /// a person's device turns it on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub answers: bool,
}

impl Entry {
    /// Without what only a person's device gives.
    fn quiet(&mut self) {
        (self.talk, self.manager, self.answers) = (false, None, false);
    }

    fn valid(&self, id: &str) -> bool {
        let known = |id: &str| !id.is_empty() && id.len() <= ID_MAX_BYTES;
        self.at < u64::MAX / 2
            && known(id)
            && self.into.as_deref().is_none_or(|it| known(it) && it != id)
            && self.manager.as_ref().is_none_or(|it| {
                let short = |it: &str| !it.is_empty() && it.len() <= MANAGER_MAX_BYTES;
                short(&it.key) && it.host.as_deref().is_none_or(short)
            })
            && self
                .name
                .as_deref()
                .is_none_or(|it| name(it).as_deref() == Ok(it))
    }

    fn ahead(&self, now: u64) -> bool {
        ahead(self.at, now)
    }

    /// The same on every device, also for two changes in the same millisecond.
    fn newer(&self, than: &Entry) -> bool {
        let key = |it: &Entry| {
            // On wins: an older Host keeps the same entry without it. Turning it off is later.
            let given = (it.talk, it.manager.clone(), it.answers);
            (it.at, it.deleted, given, it.into.clone(), it.name.clone())
        };
        key(self) > key(than)
    }
}

/// A name as it is kept, or why it cannot be one.
pub fn name(text: &str) -> Result<String, &'static str> {
    if text
        .chars()
        .any(|it| it.is_control() || matches!(it, '\u{2028}' | '\u{2029}'))
    {
        return Err("a project's name is one line");
    }
    match text.trim() {
        "" => Err("a project needs a name"),
        it if it.chars().count() > NAME_MAX_CHARS => Err("this name is too long"),
        it => Ok(it.to_owned()),
    }
}

/// A Host's lists as it answers them. `digest` is that of both.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
pub struct Held {
    pub digest: String,
    pub list: Projects,
    #[serde(default, skip_serializing_if = "Roles::is_empty")]
    pub roles: Roles,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(transparent)]
pub struct Projects(BTreeMap<String, Entry>);

impl Projects {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.0.iter().map(|(id, entry)| (id.as_str(), entry))
    }

    pub fn has(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// Two lists that say the same have the same one, on every device.
    pub fn digest(&self) -> String {
        self.digest_with(&Roles::default())
    }

    /// The digest of this list and the roles. Without roles it is that of an older Ottiri.
    pub fn digest_with(&self, roles: &Roles) -> String {
        let mut text = serde_json::to_vec(self).unwrap_or_default();
        if !roles.is_empty() {
            text.extend(serde_json::to_vec(roles).unwrap_or_default());
        }
        let hash = text.iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{hash:016x}")
    }

    /// What was saved here before, without entries that no Ottiri wrote. The clock does not count:
    /// it may not be set yet.
    pub fn restored(saved: Projects) -> Projects {
        let mut list = Projects::default();
        list.merge(&saved, u64::MAX);
        list
    }

    /// Take over what is newer in `other`. Whether that changed anything.
    pub fn merge(&mut self, other: &Projects, now: u64) -> bool {
        let before = self.clone();
        for (id, entry) in &other.0 {
            let mine = self.0.get(id);
            let news = mine.is_none_or(|mine| mine.ahead(now) || entry.newer(mine));
            if news && entry.valid(id) && !entry.ahead(now) {
                self.0.insert(id.clone(), entry.clone());
            }
        }
        self.trim();
        *self != before
    }

    /// Deleted Projects go first, then those that nobody changed for the longest time.
    fn trim(&mut self) {
        let over = self.0.len().saturating_sub(ENTRIES_MAX);
        if over == 0 {
            return;
        }
        let mut all: Vec<_> = self
            .0
            .iter()
            .map(|(id, it)| (!it.deleted, it.at, id))
            .collect();
        all.sort_unstable();
        let over: Vec<_> = all[..over].iter().map(|(.., id)| (*id).clone()).collect();
        self.leave_out(&over);
    }

    /// The entries of these ids and of what they were joined to.
    pub fn only<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Projects {
        let mut list = Projects::default();
        for id in ids {
            let mut next = Some(id);
            while let Some((id, entry)) = next.and_then(|id| self.0.get_key_value(id)) {
                if list.0.insert(id.clone(), entry.clone()).is_some() {
                    break;
                }
                next = entry.into.as_deref();
            }
        }
        list
    }

    /// Without the entries of these ids.
    pub fn leave_out(&mut self, ids: &[String]) {
        self.0.retain(|id, _| !ids.contains(id));
    }

    fn change(
        &mut self,
        id: &str,
        now: u64,
        what: impl FnOnce(&mut Entry),
    ) -> Result<(), &'static str> {
        let full = self.0.len() >= ENTRIES_MAX && self.0.values().all(|it| !it.deleted);
        if !self.has(id) && full {
            return Err("there are too many projects");
        }
        let mut entry = self.0.get(id).cloned().unwrap_or_default();
        entry.at = later(entry.at, now);
        what(&mut entry);
        if !entry.valid(id) {
            return Err("this is no project");
        }
        self.0.insert(id.to_owned(), entry);
        self.trim();
        Ok(())
    }

    pub fn rename(&mut self, id: &str, to: &str, now: u64) -> Result<(), &'static str> {
        let to = name(to)?;
        let id = self.end(id).to_owned();
        self.change(&id, now, |it| (it.name, it.deleted) = (Some(to), false))
    }

    pub fn create(&mut self, id: &str, name: &str, now: u64) -> Result<(), &'static str> {
        match self.has(id) || id.starts_with(FOLDER) || id.starts_with(REMOTE) {
            true => Err("this project is already there"),
            false => self.rename(id, name, now),
        }
    }

    /// A Project, a repository or a folder becomes a part of `into`. Its own switch is off when it
    /// is on its own again.
    pub fn join(&mut self, id: &str, into: &str, now: u64) -> Result<(), &'static str> {
        let into = self.end(into).to_owned();
        if self.chain(&into).any(|it| it == id) || into == id {
            return Err("a project cannot be a part of itself");
        }
        self.restore(&into, now)?;
        self.change(id, now, |it| {
            it.quiet();
            (it.into, it.deleted) = (Some(into), false)
        })
    }

    /// What was joined is on its own again.
    pub fn separate(&mut self, id: &str, now: u64) -> Result<(), &'static str> {
        self.change(id, now, |it| (it.into, it.deleted) = (None, false))
    }

    /// Its Terminals have none, and those of its parts neither.
    pub fn delete(&mut self, id: &str, now: u64) -> Result<(), &'static str> {
        let id = self.end(id).to_owned();
        self.change(&id, now, |it| {
            it.quiet();
            it.deleted = true
        })
    }

    /// A person chose it, so it is there: also the one of a repository that was deleted, or the
    /// deleted one that it was joined to.
    pub fn restore(&mut self, id: &str, now: u64) -> Result<(), &'static str> {
        let id = self.end(id).to_owned();
        match self.0.get(&id).is_some_and(|it| it.deleted) {
            true => self.change(&id, now, |it| it.deleted = false),
            false => Ok(()),
        }
    }

    /// Whether the agents of the Project `id` may work together.
    pub fn set_talk(&mut self, id: &str, on: bool, now: u64) -> Result<(), &'static str> {
        let id = self.end(id).to_owned();
        match self.talks(&id) == on {
            true => Ok(()),
            false => self.change(&id, now, |it| it.talk = on),
        }
    }

    fn entry(&self, id: &str) -> Option<&Entry> {
        self.0.get(self.there(id)?)
    }

    pub fn talks(&self, id: &str) -> bool {
        self.entry(id).is_some_and(|it| it.talk)
    }

    /// The one that was there before is none any more.
    pub fn set_manager(
        &mut self,
        id: &str,
        who: Option<Manager>,
        now: u64,
    ) -> Result<(), &'static str> {
        let id = self.end(id).to_owned();
        match self.manager(&id) == who.as_ref() {
            true => Ok(()),
            false => self.change(&id, now, |it| it.manager = who),
        }
    }

    pub fn manager(&self, id: &str) -> Option<&Manager> {
        self.entry(id)?.manager.as_ref()
    }

    /// The project manager, while there is that role.
    pub fn acting(&self, roles: &Roles, id: &str) -> Option<&Manager> {
        self.manager(id).filter(|_| roles.get(MANAGER).is_some())
    }

    pub fn set_answers(&mut self, id: &str, on: bool, now: u64) -> Result<(), &'static str> {
        let id = self.end(id).to_owned();
        match self.answers(&id) == on {
            true => Ok(()),
            false => self.change(&id, now, |it| it.answers = on),
        }
    }

    pub fn answers(&self, id: &str) -> bool {
        self.entry(id).is_some_and(|it| it.answers)
    }

    /// The same list without what only a person gives: what is learned from another Host.
    pub fn silent(mut self) -> Projects {
        self.0.values_mut().for_each(Entry::quiet);
        self
    }

    /// The role of Terminal `terminal`, which is in the Project `id`.
    pub fn role(
        &self,
        roles: &Roles,
        id: Option<&str>,
        meta: &Map<String, Value>,
        terminal: &str,
    ) -> Option<Role> {
        let manager = id.and_then(|id| self.acting(roles, id));
        match manager.is_some_and(|it| it.key == manager_key(meta, terminal)) {
            true => roles.get(MANAGER),
            false => roles.of(meta),
        }
    }

    fn chain<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        let next = |id: &&'a str| self.0.get(*id)?.into.as_deref();
        std::iter::successors(Some(id), next).take(JOINS_MAX)
    }

    /// The Project that `id` is a part of now, or itself. Two devices can join two Projects to
    /// each other at the same time: then it is the same one for everybody.
    pub fn end<'a>(&'a self, id: &'a str) -> &'a str {
        let chain: Vec<_> = self.chain(id).collect();
        let end = chain[chain.len() - 1];
        match self.0.get(end).and_then(|it| it.into.as_deref()) {
            None => end,
            Some(_) => {
                let from = chain.iter().position(|it| *it == end).unwrap_or(0);
                let around = &chain[from..];
                let around = if around.len() > 1 { around } else { &chain };
                around.iter().min().copied().unwrap_or(end)
            }
        }
    }

    fn there<'a>(&'a self, id: &'a str) -> Option<&'a str> {
        let id = self.end(id);
        (!id.is_empty() && !self.0.get(id).is_some_and(|it| it.deleted)).then_some(id)
    }

    /// The Project that a folder suggests: that of the nearest folder which a person joined to
    /// one, else that of its repository.
    pub fn suggested<'a>(&'a self, folder: &str, place: Option<&'a Place>) -> Option<&'a str> {
        let folder = folder_id(folder);
        let root = place.map_or(0, |it| folder_id(&it.root).len());
        let joined = self.0.iter().filter(|(id, entry)| {
            entry.into.is_some()
                && id.starts_with(FOLDER)
                && id.len() >= root
                && folder.strip_prefix(id.as_str()).is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with(['/', '\\']) || id.ends_with(['/', '\\'])
                })
        });
        let joined = joined
            .max_by_key(|(id, _)| id.len())
            .map(|(id, _)| id.as_str());
        self.there(joined.or(place.map(|it| it.id.as_str()))?)
    }

    /// The Project of a Terminal: the chosen one, else the suggested one.
    pub fn of<'a>(
        &'a self,
        meta: &'a Map<String, Value>,
        folder: &str,
        place: Option<&'a Place>,
    ) -> Option<&'a str> {
        match chosen(meta) {
            Some(id) => self.there(id),
            None => self.suggested(folder, place),
        }
    }

    /// What it is called. A repository has the name of its remote until a person gives it one.
    pub fn name<'a>(&'a self, id: &'a str) -> &'a str {
        let given = self.0.get(id).and_then(|it| it.name.as_deref());
        given.unwrap_or_else(
            || match id.strip_prefix(REMOTE).or_else(|| id.strip_prefix(FOLDER)) {
                Some(path) => last(path),
                None => "Project",
            },
        )
    }

    /// What was joined to the Project `id`, and can be separated.
    pub fn parts<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> {
        let joined = self.0.iter().filter(|(_, entry)| entry.into.is_some());
        let joined = joined.map(|(part, _)| part.as_str());
        joined.filter(move |part| *part != id && self.end(part) == id)
    }

    /// The Projects that a person made or named.
    pub fn named(&self) -> impl Iterator<Item = &str> {
        let own = |it: &&Entry| !it.deleted && it.into.is_none() && it.name.is_some();
        self.0
            .iter()
            .filter(move |(_, it)| own(it))
            .map(|(id, _)| id.as_str())
    }
}

/// What a Terminal's folder was when it started. An agent can change the remote of a repository, and
/// that must not move a Terminal that is there (ADR-0019).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Started {
    pub folder: String,
    pub place: Option<Place>,
}

impl Started {
    /// What is kept for a Terminal in `folder`.
    pub fn of(meta: &Map<String, Value>, folder: &str) -> Option<Started> {
        let kept: Started = serde_json::from_value(meta.get(STARTED)?.clone()).ok()?;
        (kept.folder == folder).then_some(kept)
    }
}

/// The choice for a Terminal: `None` when nobody chose, an empty id for no Project.
pub fn chosen(meta: &Map<String, Value>) -> Option<&str> {
    meta.get(META)?.as_str()
}

/// Check the choice in an update or in a new Terminal. Whether there is one.
pub fn check_patch(meta: &Map<String, Value>) -> Result<bool, &'static str> {
    match meta.get(META) {
        None => Ok(false),
        Some(Value::Null) => Ok(true),
        Some(Value::String(id)) if id.len() <= ID_MAX_BYTES => Ok(true),
        Some(_) => Err("project must be the id of a project, empty for none, or null"),
    }
}

/// Whether a Mobile may send a `term.update` of this shape: the choice alone.
pub fn is_mobile_update(session: Option<&str>, meta: Option<&Map<String, Value>>) -> bool {
    let one = meta.filter(|it| it.len() == 1);
    session.is_none() && one.is_some_and(|it| matches!(check_patch(it), Ok(true)))
}

/// What to do for one Host next.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Step {
    /// `projects_get`
    Get,
    /// `projects_merge` with these
    Merge(Projects, Roles),
}

/// The digest of the Host's list and of the one it should have.
type Try = (Option<String>, String);

#[derive(Default)]
struct Known {
    list: Projects,
    roles: Roles,
    /// The digest that the Host gave with that list.
    digest: Option<String>,
    /// What it is asked at now, while it did not answer.
    asking: Option<Try>,
    /// What it was sent, or could not be asked at: not again.
    tried: Option<Try>,
}

/// The lists of all Hosts on one Desktop or Mobile, and what each Host still has to get.
#[derive(Default)]
pub struct Carrier {
    list: Projects,
    roles: Roles,
    hosts: BTreeMap<String, Known>,
    /// Those reached only over SSH: they can belong to another Ring.
    apart: Projects,
}

impl Carrier {
    /// With what this device kept from the last time.
    pub fn new(list: Projects, roles: Roles) -> Carrier {
        Carrier {
            list,
            roles,
            ..Default::default()
        }
    }

    /// What this device shows. A Host apart names the Projects that were made there; what it says
    /// about a repository or a folder does not count for the same one on other Hosts.
    pub fn shown(&self) -> Projects {
        let mut all = self.apart.clone();
        all.0
            .retain(|id, _| !id.starts_with(FOLDER) && !id.starts_with(REMOTE));
        all.0.extend(self.list.0.clone());
        all
    }

    /// What this device keeps and carries.
    pub fn list(&self) -> &Projects {
        &self.list
    }

    /// Change the list here. [`Carrier::next`] then brings it to the Hosts.
    pub fn change<T>(&mut self, what: impl FnOnce(&mut Projects) -> T) -> T {
        what(&mut self.list)
    }

    pub fn roles(&self) -> &Roles {
        &self.roles
    }

    pub fn change_roles<T>(&mut self, what: impl FnOnce(&mut Roles) -> T) -> T {
        what(&mut self.roles)
    }

    /// What a usable Host needs now. `digest`: the one in its list of Terminals, if it has any.
    /// `apart`: for a Host reached only over SSH, the ids that its Terminals have.
    /// The answer goes to [`Carrier::got`] or [`Carrier::failed`].
    pub fn next(
        &mut self,
        host: &str,
        apart: Option<&BTreeSet<String>>,
        digest: Option<&str>,
        now: u64,
    ) -> Option<Step> {
        let known = self.hosts.entry(host.to_owned()).or_default();
        if known.asking.is_some() {
            return None;
        }
        let news =
            known.digest.is_none() || digest.is_some_and(|it| known.digest.as_deref() != Some(it));
        let (list, roles) = match apart {
            // It gets what is new about the Projects that it knows and uses.
            Some(used) => {
                let mut list = known.list.clone();
                let used = used.iter().map(String::as_str).filter(|id| list.has(id));
                let mut news = self.list.only(used);
                // Who works together there is for its own people to say, as the roles are.
                for (id, entry) in &mut news.0 {
                    entry.quiet();
                    if let Some(there) = list.0.get(id) {
                        entry.talk = there.talk;
                        entry.manager.clone_from(&there.manager);
                        entry.answers = there.answers;
                    }
                }
                list.merge(&news, now);
                // The roles there are those of its own people.
                (list, known.roles.clone())
            }
            None => (self.list.clone(), self.roles.clone()),
        };
        let try_ = (
            digest.or(known.digest.as_deref()).map(str::to_owned),
            list.digest_with(&roles),
        );
        if known.tried.as_ref() == Some(&try_) {
            return None;
        }
        let step = match news {
            true => Step::Get,
            false if known.digest.as_deref() == Some(&try_.1) => return None,
            false => Step::Merge(list, roles),
        };
        if step != Step::Get {
            known.tried = Some(try_.clone());
        }
        known.asking = Some(try_);
        Some(step)
    }

    /// Whether what is shown changed.
    pub fn got(&mut self, host: &str, apart: bool, held: Held, now: u64) -> bool {
        let known = self.hosts.entry(host.to_owned()).or_default();
        (known.asking, known.digest) = (None, Some(held.digest));
        let changed = match apart {
            true => self.apart.merge(&held.list, now),
            false => self.list.merge(&held.list, now) | self.roles.merge(&held.roles, now),
        };
        (known.list, known.roles) = (held.list, held.roles);
        changed
    }

    /// The Host did not answer. It is asked again when something changes or it comes back.
    pub fn failed(&mut self, host: &str) {
        let known = self.hosts.entry(host.to_owned()).or_default();
        known.tried = known.asking.take().or(known.tried.take());
    }

    /// The Host cannot be reached now.
    pub fn gone(&mut self, host: &str) {
        self.hosts.remove(host);
    }
}

#[cfg(test)]
#[path = "projects_properties.rs"]
mod properties;
