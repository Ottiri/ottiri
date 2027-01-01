//! Roles in the window: the one of a session, and the list of them. The rules are in
//! [`ottiri_protocol::roles`].
use super::*;
use ottiri_protocol::{cap, roles};

/// Fits beside the other text of a menu entry.
const SHORT: usize = 18;

/// The role that was chosen for a new session, as its Host has to be told. `resumed`: it has the
/// one from before, unless the person chose another one or none.
pub(super) fn wanted(id: &str, resumed: bool) -> Option<serde_json::Value> {
    match id {
        "" => None,
        NONE => resumed.then(|| "".into()),
        id => Some(id.into()),
    }
}

pub(super) fn short(name: &str) -> String {
    match name.chars().count() > SHORT {
        true => name.chars().take(SHORT - 1).chain(['…']).collect(),
        false => name.into(),
    }
}

impl App {
    /// Whether the agents of this Host can have a role. One outside the Ring has other people.
    pub(super) fn gives_roles(&self, host: &HostSnapshot) -> bool {
        let mut can = host.status.daemon_capabilities.iter();
        can.any(|it| it == cap::ROLES) && !self.hosts.apart(&host.status.host)
    }

    /// Why the session chosen by [`App::aim`], or a new one, cannot be the project manager.
    pub(super) fn no_manager(&self, new: bool) -> Option<&'static str> {
        let (host, project) = match new {
            true => (self.ui.get_new_host().to_string(), self.new_has_project()),
            false => {
                let key = self.about()?;
                let info = self.info(&key)?;
                let id = self.known_work().of(&key.0, &info);
                (key.0, id.is_some())
            }
        };
        let hosts = self.hosts.snapshot();
        let host = hosts.iter().find(|it| it.status.host == host)?;
        let mut can = host.status.daemon_capabilities.iter();
        match can.any(|it| it == cap::MANAGER) {
            false => Some("Update its Host first"),
            true => (!project).then_some("Needs a project"),
        }
    }

    /// The menu of roles, for the session chosen by [`App::aim`] or for a new one.
    pub(super) fn offer_roles(&self, new: bool) -> bool {
        let chosen = match new {
            true => match (self.ui.get_new_role(), self.ui.get_new_past()) {
                (role, past) if role.is_empty() && past.is_empty() => Some(NONE.into()),
                (role, _) => Some(role.to_string()),
            },
            false => {
                let found = self.about().and_then(|key| Some((self.info(&key)?, key)));
                let Some((info, key)) = found else {
                    return false;
                };
                let role = self.known_work().role(&key.0, &info);
                Some(role.map_or(NONE.into(), |it| it.id))
            }
        };
        let icons = self.ui.global::<Icons>();
        let row = |id: &str, name: &str, detail: &str| MenuEntry {
            deed: Deed::Role,
            id: id.into(),
            text: name.into(),
            detail: detail.into(),
            icon: icons.get_person(),
            enabled: true,
            marked: chosen.as_deref() == Some(id),
            ..Default::default()
        };
        let all = self.known_work().roles.all();
        let mut rows = vec![row(NONE, "No role", "An agent for everything")];
        let no_manager = self.no_manager(new);
        rows.extend(all.iter().map(|it| {
            let why = no_manager.filter(|_| it.id == roles::MANAGER);
            MenuEntry {
                enabled: why.is_none(),
                ..row(&it.id, &label(&it.name), why.unwrap_or(&label(&it.purpose)))
            }
        }));
        if !new {
            rows.push(MenuEntry {
                deed: Deed::Roles,
                icon: icons.get_pencil(),
                ..row("", "Edit roles…", "Or add your own")
            });
        }
        sync(&self.role_rows, rows);
        true
    }

    /// Give the session chosen by [`App::aim`] this role.
    pub(super) fn give_role(&self, id: &str) {
        let Some(key) = self.about() else {
            return;
        };
        let role = match id {
            NONE => serde_json::Value::Null,
            id => id.into(),
        };
        if id == roles::MANAGER
            && let Some(info) = self.info(&key)
            && let Some(project) = self.known_work().of(&key.0, &info)
            && !self.known_work().list.talks(&project)
        {
            let name = self.known_work().name(&project);
            self.notice(&format!(
                "It can work once you let the agents of “{name}” communicate, in the menu of the \
                 project."
            ));
        }
        let host = key.0.clone();
        let meta = [(roles::META.to_owned(), role)].into_iter().collect();
        self.hosts.mark(&key.0, key.1, meta, move |result| {
            if let Err(error) = result {
                post(move |app| {
                    let doubt = "The role may be changed: the list shows it then.";
                    app.not_done(&error, &host, "Role not changed", doubt);
                });
            }
        });
    }

    pub(super) fn show_roles(&self) {
        let all = self.known_work().roles.all();
        let rows = all.into_iter().map(|it| RoleRow {
            line: label(&it.purpose).into(),
            id: it.id.into(),
            name: it.name.into(),
            purpose: it.purpose.into(),
        });
        sync(&self.role_list, rows.collect());
    }

    /// An empty `id`: a new role. `false`: it says why not.
    pub(super) fn save_role(&self, id: &str, name: &str, purpose: &str) -> bool {
        let new = Uuid::new_v4().to_string();
        let id = if id.is_empty() { new.as_str() } else { id };
        self.change_roles(|list, now| list.set(id, name, purpose, now))
    }

    pub(super) fn delete_role(&self, id: &str) -> bool {
        self.change_roles(|list, now| list.delete(id, now))
    }

    fn change_roles(
        &self,
        what: impl FnOnce(&mut roles::Roles, u64) -> Result<(), &'static str>,
    ) -> bool {
        let done = self.reorganise(|carrier| carrier.change_roles(|list| what(list, now())));
        let why = done.err().map(organising::sentence).unwrap_or_default();
        let ui = self.ui.global::<RolesState>();
        ui.set_error(why.as_str().into());
        done.is_ok()
    }
}
