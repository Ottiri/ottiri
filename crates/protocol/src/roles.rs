//! Roles (capability [`crate::cap::ROLES`]): what the agent of a Terminal is there for, such as
//! Reviewer. One list for all Projects of a Ring, carried between the Hosts together with the
//! Projects ([`crate::projects::Carrier`]). A Terminal says its role in `meta` under [`META`].
//!
//! A role tells an agent and its team what it does. It gives no right and limits none, except
//! [`MANAGER`], which is not given like the others: the Project names its project manager
//! ([`crate::projects::Manager`], ADR-0020).

use crate::projects::{ahead, later};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The role of a Terminal, in its `meta`: an id. Nothing, or the id of a deleted role: none.
pub const META: &str = "role";
pub const NAME_MAX_CHARS: usize = 40;
pub const PURPOSE_MAX_CHARS: usize = 4000;
pub const ID_MAX_BYTES: usize = 64;
/// The most entries a list takes. Those of deleted roles make room for others.
pub const ENTRIES_MAX: usize = 200;

/// The role of the project manager.
pub const MANAGER: &str = "manager";

/// Those that Ottiri brings. A list has an entry for one only after a person changed or deleted
/// it, so a new text here reaches nobody who did.
const PROVIDED: [(&str, &str, &str); 6] = [
    (
        "programmer",
        "Programmer",
        "You build and change the product: you write the code, run it and test it. You say what you \
         changed, how you checked it and what is still open. Ask a teammate for what is theirs, such \
         as a review, a design or a text, instead of doing it on the side.",
    ),
    (
        "reviewer",
        "Reviewer",
        "You check the work of others and do not change it yourself. Look for errors, missing cases, \
         risks and needless complexity, and try out what you can. Report each finding with its place, \
         what goes wrong and how serious it is. Say so when you found nothing.",
    ),
    (
        "designer",
        "Designer",
        "You decide how the product looks and how it is used: flows, layout, wording in the interface \
         and states such as empty, loading and failed. Show what you mean as a page or a picture and \
         give the one who builds it everything needed to do so.",
    ),
    (
        "marketing",
        "Marketing",
        "You explain the product to the people it is for: website, announcements, store texts and \
         release notes. Ask those who build it what is true and what is ready. Claim nothing that \
         they did not confirm.",
    ),
    (
        "researcher",
        "Researcher",
        "You find out what the team needs to know: documentation, other products, data and \
         experiences of users. Give the answer first, then your sources, and say how sure you are \
         and what you could not find out.",
    ),
    (
        MANAGER,
        "Project manager",
        "You run this project together with the user. Talk with them about what matters, let agents \
         that you start do the work, and look at what comes back. Come to the user when there is \
         something to try or something that only they can decide. How you get there is up to you.",
    ),
];

/// A role as it is kept. It is merged as a whole, and the later change wins.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(default)]
pub struct Entry {
    /// When it was changed, in Unix milliseconds.
    pub at: u64,
    pub name: String,
    pub purpose: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

impl Entry {
    fn valid(&self, id: &str) -> bool {
        let same = |kept: Result<String, _>, it: &str| kept.as_deref() == Ok(it);
        self.at < u64::MAX / 2
            && !id.is_empty()
            && id.len() <= ID_MAX_BYTES
            && (self.deleted || same(name(&self.name), &self.name))
            && same(purpose(&self.purpose), &self.purpose)
    }

    /// The same on every device, also for two changes in the same millisecond.
    fn newer(&self, than: &Entry) -> bool {
        let key = |it: &Entry| (it.at, !it.deleted, it.name.clone(), it.purpose.clone());
        key(self) > key(than)
    }
}

/// A name as it is kept, or why it cannot be one. It is read in one line, also by other agents.
pub fn name(text: &str) -> Result<String, &'static str> {
    let bad = |it: char| it.is_control() || matches!(it, '\u{2028}' | '\u{2029}' | '"');
    match text.trim() {
        "" => Err("a role needs a name"),
        it if it.contains(bad) => Err("a role's name is one line without quotation marks"),
        it if it.chars().count() > NAME_MAX_CHARS => Err("this name is too long"),
        it if it.eq_ignore_ascii_case("none") => Err("“none” means no role"),
        it => Ok(it.to_owned()),
    }
}

/// What it does, as it is kept.
pub fn purpose(text: &str) -> Result<String, &'static str> {
    let text = text.replace("\r\n", "\n");
    match text.trim() {
        it if it.contains(|it: char| it.is_control() && it != '\n' && it != '\t') => {
            Err("the description has characters that are no text")
        }
        it if it.chars().count() > PURPOSE_MAX_CHARS => Err("the description is too long"),
        it => Ok(it.to_owned()),
    }
}

/// A role that can be given.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub purpose: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
#[serde(transparent)]
pub struct Roles(BTreeMap<String, Entry>);

impl Roles {
    /// Whether no person changed anything.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What was saved here before, without entries that no Ottiri wrote.
    pub fn restored(saved: Roles) -> Roles {
        let mut list = Roles::default();
        list.merge(&saved, u64::MAX);
        list
    }

    /// Take over what is newer in `other`. Whether that changed anything.
    pub fn merge(&mut self, other: &Roles, now: u64) -> bool {
        let before = self.clone();
        for (id, entry) in &other.0 {
            let mine = self.0.get(id);
            let news = mine.is_none_or(|mine| ahead(mine.at, now) || entry.newer(mine));
            if news && entry.valid(id) && !ahead(entry.at, now) {
                self.0.insert(id.clone(), entry.clone());
            }
        }
        self.trim();
        *self != before
    }

    /// Deleted ones go first, but never a provided one: it would be back.
    fn trim(&mut self) {
        let provided = |id: &str| PROVIDED.iter().any(|it| it.0 == id);
        let over = self.0.len().saturating_sub(ENTRIES_MAX);
        let mut all: Vec<_> = self
            .0
            .iter()
            .map(|(id, it)| (provided(id), !it.deleted, it.at, id.clone()))
            .collect();
        all.sort_unstable();
        for (.., id) in all.into_iter().take(over) {
            self.0.remove(&id);
        }
    }

    /// Those that can be given: the provided ones first, then the others by name.
    pub fn all(&self) -> Vec<Role> {
        let provided = PROVIDED.iter().filter_map(|(id, ..)| self.get(id));
        let own = self
            .0
            .keys()
            .filter(|id| !PROVIDED.iter().any(|it| it.0 == *id));
        let mut own: Vec<_> = own.filter_map(|id| self.get(id)).collect();
        own.sort_by_cached_key(|it| (it.name.to_lowercase(), it.id.clone()));
        provided.chain(own).collect()
    }

    pub fn get(&self, id: &str) -> Option<Role> {
        let role = |name: &str, purpose: &str| Role {
            id: id.to_owned(),
            name: name.to_owned(),
            purpose: purpose.to_owned(),
        };
        match self.0.get(id) {
            Some(it) => (!it.deleted).then(|| role(&it.name, &it.purpose)),
            None => {
                let (_, name, purpose) = PROVIDED.iter().find(|it| it.0 == id)?;
                Some(role(name, purpose))
            }
        }
    }

    /// The role that was given to a Terminal. Whether it is the project manager, its Project says:
    /// [`crate::projects::Projects::role`].
    pub fn of(&self, meta: &Map<String, Value>) -> Option<Role> {
        self.get(chosen(meta).filter(|id| *id != MANAGER)?)
    }

    /// Make a role, or change one.
    pub fn set(&mut self, id: &str, to: &str, does: &str, now: u64) -> Result<(), &'static str> {
        let (name, purpose) = (name(to)?, purpose(does)?);
        let same = |it: &Role| it.id != id && it.name.to_lowercase() == name.to_lowercase();
        if self.all().iter().any(same) {
            return Err("there is already a role with this name");
        }
        self.change(id, now, name, purpose, false)
    }

    /// Its Terminals have none.
    pub fn delete(&mut self, id: &str, now: u64) -> Result<(), &'static str> {
        match self.get(id) {
            Some(it) => self.change(id, now, it.name, it.purpose, true),
            None => Ok(()),
        }
    }

    fn change(
        &mut self,
        id: &str,
        now: u64,
        name: String,
        purpose: String,
        deleted: bool,
    ) -> Result<(), &'static str> {
        let full = self.0.len() >= ENTRIES_MAX && self.0.values().all(|it| !it.deleted);
        if full && !self.0.contains_key(id) {
            return Err("there are too many roles");
        }
        let at = later(self.0.get(id).map_or(0, |it| it.at), now);
        let entry = Entry {
            at,
            name,
            purpose,
            deleted,
        };
        if !entry.valid(id) {
            return Err("this is no role");
        }
        self.0.insert(id.to_owned(), entry);
        self.trim();
        Ok(())
    }
}

/// The role given to a Terminal, also one that was deleted since.
pub fn chosen(meta: &Map<String, Value>) -> Option<&str> {
    meta.get(META)?.as_str().filter(|id| !id.is_empty())
}

/// Check the role in an update or in a new Terminal. Whether there is one.
pub fn check_patch(meta: &Map<String, Value>) -> Result<bool, &'static str> {
    match meta.get(META) {
        None => Ok(false),
        Some(Value::Null) => Ok(true),
        Some(Value::String(id)) if id.len() <= ID_MAX_BYTES => Ok(true),
        Some(_) => Err("role must be the id of a role, or null for none"),
    }
}

/// Whether a Mobile may send a `term.update` of this shape: the role alone.
pub fn is_mobile_update(session: Option<&str>, meta: Option<&Map<String, Value>>) -> bool {
    let one = meta.filter(|it| it.len() == 1);
    session.is_none() && one.is_some_and(|it| matches!(check_patch(it), Ok(true)))
}

#[cfg(test)]
#[path = "roles_properties.rs"]
mod properties;
