//! The menu of a session or a Host. It stays with the one it was opened for, also when rows move
//! or another session is on the screen, and shows what can be done with it now.
use super::*;
use ottiri_protocol::cap::{PROJECTS, TERM_PERSISTENT};
use ottiri_protocol::roles::Role;

/// What an open menu belongs to.
#[derive(Clone)]
pub(super) enum Of {
    Host(String),
    /// `true`: the short menu beside the title.
    Session(Key, bool),
    Project(String),
}

fn entry(deed: Deed, icon: &str, text: &str, enabled: bool) -> MenuEntry {
    MenuEntry {
        deed,
        icon: icon.into(),
        text: text.into(),
        enabled,
        danger: matches!(
            deed,
            Deed::End | Deed::Disconnect | Deed::Leave | Deed::DeleteProject
        ),
        ..Default::default()
    }
}

/// Whether the Host knows persistent sessions.
fn keeps(host: &HostSnapshot) -> bool {
    let mut can = host.status.daemon_capabilities.iter();
    can.any(|it| it == TERM_PERSISTENT)
}

/// What the menu offers for `id` on `host`. Nothing once it is gone. `short`: beside the title,
/// where the bar has the rest.
/// `role`: what it has, when its Host knows roles.
fn of_session(
    icons: &Icons,
    host: &HostSnapshot,
    id: Uuid,
    short: bool,
    role: Option<Option<Role>>,
) -> Vec<MenuEntry> {
    let online = host.status.usable();
    let mut list = host.terminals.iter().flatten();
    let Some(info) = list.find(|info| info.terminal == id) else {
        return Vec::new();
    };
    let mut rows = vec![entry(Deed::Rename, &icons.get_pencil(), "Rename", online)];
    if !short && info.spec.shell_mode.as_deref() != Some("raw") {
        rows.push(entry(
            Deed::Options,
            &icons.get_options(),
            "Options",
            online,
        ));
        rows.push(entry(Deed::Access, &icons.get_link(), "Access", online));
    }
    if keeps(host) {
        let text = "Persistent: ask before closing";
        rows.push(MenuEntry {
            marked: persistent(&info.meta),
            ..entry(Deed::Persist, &icons.get_pin(), text, online)
        });
    }
    let sorts = host.status.daemon_capabilities.iter();
    let sorts = online && sorts.into_iter().any(|it| it == PROJECTS);
    rows.push(MenuEntry {
        note: match online && !sorts {
            true => "Update its Host".into(),
            false => Default::default(),
        },
        ..entry(Deed::Move, &icons.get_folder(), "Move to project…", sorts)
    });
    if info.spec.direct_agent().is_some() {
        let can = online && role.is_some();
        rows.push(MenuEntry {
            note: match &role {
                Some(Some(role)) => roles::short(&label(&role.name)).into(),
                Some(None) => Default::default(),
                None if online && !sorts => "Update its Host".into(),
                None => Default::default(),
            },
            ..entry(Deed::Role, &icons.get_person(), "Role…", can)
        });
    }
    // In a list by Project its Host has no row of its own.
    if !online && !short {
        let text = match host.status.host == LOCAL_HOST_ID {
            true => "Start Host",
            false => "Reconnect",
        };
        rows.push(entry(Deed::Revive, &icons.get_again(), text, true));
    }
    let end = match info.exit_code {
        Some(_) => "Remove",
        None => "End session",
    };
    rows.push(entry(Deed::End, &icons.get_cross(), end, online));
    rows
}

/// The same for a computer or a phone. `ring`: the Ring can be changed now. `newest`: what an
/// update brings, unless this window is busy with its own.
fn of_computer(
    icons: &Icons,
    row: &ComputerRow,
    ring: bool,
    newest: Option<&str>,
) -> Vec<MenuEntry> {
    let mut rows = Vec::new();
    if !row.id.is_empty() {
        rows.push(entry(
            Deed::Create,
            &icons.get_plus(),
            "New session",
            // The window closes when its own update is ready, and what is typed would be lost.
            !row.away && newest.is_some(),
        ));
        if row.away {
            let text = if row.this { "Start Host" } else { "Reconnect" };
            rows.push(entry(Deed::Revive, &icons.get_again(), text, true));
        }
    }
    if row.offer {
        rows.push(MenuEntry {
            note: newest.unwrap_or_default().into(),
            ..entry(
                Deed::Update,
                &icons.get_update(),
                "Update",
                newest.is_some(),
            )
        });
    }
    if row.hand {
        rows.push(entry(
            Deed::ByHand,
            &icons.get_update(),
            "How to update",
            true,
        ));
    }
    if row.agents {
        let icon = icons.get_terminal();
        rows.push(entry(Deed::Agents, &icon, "Agents", !row.away));
    }
    if row.saved {
        let text = "Remove SSH connection…";
        rows.push(entry(Deed::Disconnect, &icons.get_cross(), text, true));
    }
    if !row.key.is_empty() {
        let text = match row.this {
            true => "Leave the Ring…",
            false => "Remove from the Ring…",
        };
        rows.push(entry(Deed::Leave, &icons.get_cross(), text, ring));
    }
    rows
}

/// The same for a Project. `parts`: something was joined to it. `talks`: its agents communicate.
/// `answers`: whether its project manager may answer permission prompts, if it has one.
fn of_project(
    icons: &Icons,
    id: &str,
    (parts, talks, answers): (bool, bool, Option<bool>),
    can_start: bool,
) -> Vec<MenuEntry> {
    let folder = icons.get_folder();
    let start = entry(Deed::Create, &icons.get_plus(), "New session", can_start);
    if id == NONE {
        return vec![start];
    }
    let mut rows = vec![
        start,
        entry(Deed::RenameProject, &icons.get_pencil(), "Rename", true),
        entry(Deed::Join, &icons.get_link(), "Join with…", true),
        MenuEntry {
            marked: talks,
            ..entry(
                Deed::Talk,
                &icons.get_talk(),
                "Let its agents communicate",
                true,
            )
        },
    ];
    if let Some(answers) = answers {
        let text = "Let manager answer prompts";
        rows.push(MenuEntry {
            marked: answers,
            ..entry(Deed::Answers, &icons.get_person(), text, talks)
        });
    }
    if parts {
        rows.push(entry(Deed::Separate, &folder, "Separate…", true));
    }
    let cross = icons.get_cross();
    rows.push(entry(Deed::DeleteProject, &cross, "Delete…", true));
    rows
}

impl App {
    /// Rename, Options and End are about this session from now on. `false`: it is gone.
    pub(super) fn aim(&self, (host, id): Key) -> bool {
        let key = (self.hosts.current(&host).unwrap_or(host), id);
        let hosts = self.hosts.snapshot();
        let host = hosts.iter().find(|host| host.status.host == key.0);
        let mut list = host.iter().flat_map(|host| host.terminals.iter().flatten());
        let info = list.find(|info| info.terminal == key.1);
        // One that was just started is not in its Host's list yet.
        let opening = self.state.borrow().open.contains_key(&key);
        if info.is_none() && !opening {
            return false;
        }
        let ui = &self.ui;
        ui.set_about_title(match info {
            Some(info) => title(&key.0, info, &self.state.borrow().titles).into(),
            None => ui.get_session_title(),
        });
        ui.set_about_ended(info.is_some_and(|info| info.exit_code.is_some()));
        // A Host that does not know the mark ends it like every other session.
        let kept = host.is_some_and(keeps) && info.is_some_and(|info| persistent(&info.meta));
        ui.set_about_persistent(kept);
        ui.set_about_host(self.in_a_sentence(&key.0).into());
        self.state.borrow_mut().about = Some(key);
        true
    }

    /// The session chosen by [`App::aim`], under the ID that its Host has now.
    pub(super) fn about(&self) -> Option<Key> {
        let (host, id) = self.state.borrow().about.clone()?;
        Some((self.hosts.current(&host).unwrap_or(host), id))
    }

    pub(super) fn open_menu(&self, host: &str, id: Option<Uuid>, short: bool) {
        self.activity();
        let host = host.to_owned();
        self.state.borrow_mut().menu = Some(match id {
            Some(id) => Of::Session((host, id), short),
            None => Of::Host(host),
        });
        self.show_menu(&self.hosts.snapshot());
    }

    pub(super) fn open_project_menu(&self, id: &str) {
        self.activity();
        self.state.borrow_mut().menu = Some(Of::Project(id.into()));
        self.show_menu(&self.hosts.snapshot());
    }

    pub(super) fn close_menu(&self) {
        self.state.borrow_mut().menu = None;
        self.show_menu(&[]);
    }

    pub(super) fn show_menu(&self, hosts: &[HostSnapshot]) {
        let of = self.state.borrow().menu.clone();
        let icons = self.ui.global::<Icons>();
        let now = |id: String| self.hosts.current(&id).unwrap_or(id);
        let rows = match of {
            None => Vec::new(),
            Some(Of::Host(id)) => {
                let ring = self.ui.global::<RingState>().get_ready();
                let newest = (!self.ui.get_changing_build()).then(|| self.newest_name());
                of_computer(&icons, &self.computer(&now(id)), ring, newest.as_deref())
            }
            Some(Of::Session((id, session), short)) => {
                let id = now(id);
                let host = hosts.iter().find(|host| host.status.host == id);
                host.map_or(Vec::new(), |host| {
                    let info = host.terminals.iter().flatten();
                    let info = info.into_iter().find(|info| info.terminal == session);
                    let work = self.known_work();
                    let role = self.gives_roles(host).then(|| work.role(&id, info?));
                    of_session(&icons, host, session, short, role)
                })
            }
            Some(Of::Project(id)) => {
                let work = self.work.borrow();
                let there = id == NONE || work.all.contains(&id);
                let list = &work.world.list;
                let manager = list.acting(&work.world.roles, &id);
                let parts = (
                    list.parts(&id).next().is_some(),
                    list.talks(&id),
                    manager.map(|_| list.answers(&id)),
                );
                let can_start = self.ui.get_can_create();
                match there {
                    true => of_project(&icons, &id, parts, can_start),
                    false => Vec::new(),
                }
            }
        };
        let open = !rows.is_empty();
        if !open {
            self.state.borrow_mut().menu = None;
        }
        let was = self.ui.get_menu_open();
        sync(&self.menu_rows, rows);
        self.ui.set_menu_open(open);
        if was && !open {
            self.ui.invoke_menu_closed();
        }
    }
}
