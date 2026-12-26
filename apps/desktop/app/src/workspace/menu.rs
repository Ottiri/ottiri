//! The menu of a session or a Host. It stays with the one it was opened for, also when rows move
//! or another session is on the screen, and shows what can be done with it now.
use super::*;

/// What the menu offers for `id` on `host`, or for the Host itself. Nothing once it is gone.
/// `short`: beside the title, where the bar has the rest.
fn entries(host: &HostSnapshot, id: Option<Uuid>, short: bool) -> Vec<MenuEntry> {
    let online = host.status.usable();
    let entry = |deed, text: &str, enabled| MenuEntry {
        deed,
        text: text.into(),
        enabled,
    };
    let Some(id) = id else {
        let mut rows = vec![entry(Deed::Create, "New session", online)];
        if !online {
            let text = match host.status.host == LOCAL_HOST_ID {
                true => "Start Host",
                false => "Reconnect",
            };
            rows.push(entry(Deed::Revive, text, true));
        }
        return rows;
    };
    let mut list = host.terminals.iter().flatten();
    let Some(info) = list.find(|info| info.terminal == id) else {
        return Vec::new();
    };
    let mut rows = vec![entry(Deed::Rename, "Rename", online)];
    if !short && info.spec.shell_mode.as_deref() != Some("raw") {
        rows.push(entry(Deed::Options, "Options", online));
        rows.push(entry(Deed::Access, "Access", online));
    }
    let end = match info.exit_code {
        Some(_) => "Remove",
        None => "End session",
    };
    rows.push(entry(Deed::End, end, online));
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
        let rows = of.map_or(Vec::new(), |(id, session, short)| {
            let id = self.hosts.current(&id).unwrap_or(id);
            let host = hosts.iter().find(|host| host.status.host == id);
            host.map_or(Vec::new(), |host| entries(host, session, short))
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
