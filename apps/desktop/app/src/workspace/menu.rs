//! The menu of a session or a Host. It stays with the one it was opened for, also when rows move
//! or another session is on the screen, and shows what can be done with it now.
use super::*;
use ottiri_protocol::cap::TERM_PERSISTENT;

fn entry(deed: Deed, icon: &str, text: &str, enabled: bool) -> MenuEntry {
    MenuEntry {
        deed,
        icon: icon.into(),
        text: text.into(),
        enabled,
        danger: matches!(deed, Deed::End | Deed::Disconnect | Deed::Leave),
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
fn of_session(icons: &Icons, host: &HostSnapshot, id: Uuid, short: bool) -> Vec<MenuEntry> {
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
        self.state.borrow_mut().menu = Some((host.to_owned(), id, short));
        self.show_menu(&self.hosts.snapshot());
    }

    pub(super) fn close_menu(&self) {
        self.state.borrow_mut().menu = None;
        self.show_menu(&[]);
    }

    pub(super) fn show_menu(&self, hosts: &[HostSnapshot]) {
        let of = self.state.borrow().menu.clone();
        let icons = self.ui.global::<Icons>();
        let rows = of.map_or(Vec::new(), |(id, session, short)| {
            let id = self.hosts.current(&id).unwrap_or(id);
            let Some(session) = session else {
                let ring = self.ui.global::<RingState>().get_ready();
                let newest = (!self.ui.get_changing_build()).then(|| self.newest_name());
                return of_computer(&icons, &self.computer(&id), ring, newest.as_deref());
            };
            let host = hosts.iter().find(|host| host.status.host == id);
            host.map_or(Vec::new(), |host| of_session(&icons, host, session, short))
        });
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
