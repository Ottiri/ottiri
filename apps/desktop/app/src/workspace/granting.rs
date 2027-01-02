//! The Agent access dialog: one session, one change at a time. The rules are in
//! [`crate::access`]; what is shown is always what the Hosts list.
use super::*;
use crate::access::{self, Change, Press, Question, World};
use ottiri_hostlink::cross_host::ControlStatus;

/// How often the other Hosts are asked about Control while the dialog is open.
const ASK: Duration = Duration::from_secs(5);

enum Page {
    List,
    /// The session a new Link, or the one a request asks for, goes to.
    Choose(Option<Uuid>),
    Confirm(Question),
}

pub(super) struct Dialog {
    of: Key,
    page: Page,
    report: Option<ControlStatus>,
    asked: Option<Instant>,
    message: String,
    busy: bool,
}

impl App {
    /// Agent access beside the terminal, for the session on the screen.
    pub(super) fn toggle_access(&self) {
        if self.ui.get_access_docked() {
            self.close_access();
            return self.ui.invoke_focus_terminal();
        }
        let Some(key) = self.state.borrow().active.clone() else {
            return;
        };
        // One place for every panel.
        self.ui.set_files_open(false);
        self.open_access(key);
        self.ui.set_access_open(false);
        self.ui.set_access_docked(true);
    }

    /// The panel belongs to the session on the screen, never to the one before it.
    pub(super) fn follow_access(&self, hosts: &[HostSnapshot]) {
        if !self.ui.get_access_docked() {
            return;
        }
        let active = self.state.borrow().active.clone();
        if active.as_ref().map(|key| key.1) == self.reviewed().map(|key| key.1) {
            return;
        }
        let agent = active.filter(|key| {
            let host = hosts.iter().find(|host| host.status.host == key.0);
            let mut list = host.iter().flat_map(|host| host.terminals.iter().flatten());
            list.any(|info| info.terminal == key.1 && info.spec.direct_agent().is_some())
        });
        match agent {
            Some(key) => self.look_at_access(key),
            None => {
                *self.access.borrow_mut() = None;
                self.ui.set_access_docked(false);
                post(|app| app.ui.invoke_access_gone());
            }
        }
    }

    /// The session whose access a person looks at.
    pub(super) fn reviewed(&self) -> Option<Key> {
        self.access
            .borrow()
            .as_ref()
            .map(|dialog| dialog.of.clone())
    }

    /// The request for access that the page shows: the latest in the list, or the one that is being
    /// answered.
    pub(super) fn reviewed_request(&self, hosts: &[HostSnapshot]) -> Option<(Key, Uuid)> {
        let dialog = self.access.borrow();
        let dialog = dialog.as_ref()?;
        let request = match &dialog.page {
            Page::List => {
                let host = hosts.iter().find(|it| it.status.host == dialog.of.0)?;
                let mut list = host.terminals.iter().flatten();
                let info = list.find(|it| it.terminal == dialog.of.1)?;
                access::waiting(info)?.id
            }
            Page::Choose(request) => (*request)?,
            Page::Confirm(question) => question.request()?,
        };
        Some((dialog.of.clone(), request))
    }

    fn world<T>(&self, run: impl FnOnce(&World) -> T) -> T {
        let (hosts, known) = (self.hosts.snapshot(), self.hosts.known());
        let apart = self.apart(&hosts);
        run(&World {
            hosts: &hosts,
            known: &known,
            titles: &self.state.borrow().titles,
            work: &self.known_work(),
            apart: &apart,
        })
    }

    pub(super) fn open_access(&self, of: Key) {
        self.look_at_access(of);
        self.ui.set_access_docked(false);
        self.ui.set_access_open(true);
        self.refresh();
    }

    fn look_at_access(&self, of: Key) {
        // A change goes on when the dialog closes. Only one at a time for a session.
        let busy = self.changing_access.borrow().contains(&of.1);
        *self.access.borrow_mut() = Some(Dialog {
            of,
            page: Page::List,
            report: None,
            asked: None,
            message: String::new(),
            busy,
        });
    }

    pub(super) fn close_access(&self) {
        *self.access.borrow_mut() = None;
        self.ui.set_access_open(false);
        self.ui.set_access_docked(false);
        self.refresh();
    }

    /// Change the open dialog, then show it.
    fn turn(&self, change: impl FnOnce(&mut Dialog)) {
        if let Some(dialog) = self.access.borrow_mut().as_mut() {
            change(dialog);
        }
        self.show_access();
    }

    pub(super) fn access_back(&self) {
        self.turn(|dialog| {
            dialog.page = Page::List;
            dialog.message.clear();
        });
    }

    pub(super) fn show_access(&self) {
        self.ask_other_hosts();
        let mut dialog = self.access.borrow_mut();
        let Some(dialog) = dialog.as_mut() else {
            return;
        };
        if let Some(host) = self.hosts.current(&dialog.of.0) {
            dialog.of.0 = host;
        }
        let ui = &self.ui;
        let owed = self.hosts.owed();
        let mut rows = Vec::new();
        let (name, why) = self.world(|world| {
            let why = world.unavailable(&dialog.of);
            if why.is_none() {
                rows = match &dialog.page {
                    Page::List => access::rows(world, &dialog.of, dialog.report.as_ref(), &owed),
                    Page::Choose(request) => {
                        access::candidates(world, &dialog.of, request.is_some())
                    }
                    Page::Confirm(_) => Vec::new(),
                };
            }
            (world.title(&dialog.of), why)
        });
        if why.is_some() {
            dialog.page = Page::List;
        }
        let rows = rows.into_iter().map(|row| AccessRow {
            id: row.id.into(),
            heading: row.heading.into(),
            title: row.title.into(),
            detail: row.detail.into(),
            warning: row.warning.into(),
            check: row.check.into(),
            on: row.on,
            first: row.first.into(),
            second: row.second.into(),
        });
        sync(&self.access_rows, rows.collect());
        ui.set_access_name(name.into());
        ui.set_access_busy(dialog.busy);
        ui.set_access_message(why.unwrap_or(&dialog.message).into());
        ui.set_access_page(match &dialog.page {
            Page::List => AccessPage::List,
            Page::Choose(_) => AccessPage::Choose,
            Page::Confirm(question) => {
                ui.set_access_question(question.title.into());
                ui.set_access_body(question.body.as_str().into());
                ui.set_access_ok(question.ok.into());
                ui.set_access_offers(question.offers_answers);
                AccessPage::Confirm
            }
        });
    }

    pub(super) fn press_access(&self, id: &str, what: i32) {
        let press = {
            let dialog = self.access.borrow();
            let Some(dialog) = dialog.as_ref().filter(|dialog| !dialog.busy) else {
                return;
            };
            self.world(|world| match (&dialog.page, access::picked(id)) {
                (Page::Choose(request), Some(target)) => {
                    let request = *request;
                    Ok(Press::Confirm(access::Wish::Link { target, request }))
                }
                _ => access::press(world, &dialog.of, id, what),
            })
        };
        match press {
            Ok(Press::Send(change)) => self.send_access(change),
            Ok(Press::Choose(request)) => self.turn(|dialog| {
                dialog.page = Page::Choose(request);
                dialog.message.clear();
            }),
            Ok(Press::Confirm(wish)) => self.turn(|dialog| {
                match self.world(|world| access::question(world, &dialog.of, wish)) {
                    Ok(question) => {
                        dialog.page = Page::Confirm(question);
                        dialog.message.clear();
                    }
                    Err(why) => dialog.message = why,
                }
            }),
            Err(why) => self.turn(|dialog| dialog.message = why),
        }
    }

    pub(super) fn confirm_access(&self, answers: bool) {
        let change = {
            let dialog = self.access.borrow();
            let Some(dialog) = dialog.as_ref().filter(|dialog| !dialog.busy) else {
                return;
            };
            let Page::Confirm(question) = &dialog.page else {
                return;
            };
            self.world(|world| access::confirm(world, &dialog.of, question, answers))
        };
        match change {
            Ok(change) => self.send_access(change),
            Err(why) => self.turn(|dialog| {
                dialog.page = Page::List;
                dialog.message = why;
            }),
        }
    }

    fn send_access(&self, change: Change) {
        let Some(of) = self.reviewed() else { return };
        self.turn(|dialog| {
            dialog.page = Page::List;
            dialog.message.clear();
            dialog.busy = true;
        });
        self.changing_access.borrow_mut().insert(of.1);
        let sent = change.clone();
        self.hosts.change_access(change, move |result| {
            let owed = result.as_ref().is_ok_and(|done| done.pending);
            let message = match &result {
                Ok(done) => access::note(&sent, done).map(str::to_owned),
                Err(error) => access::failure(&sent, error),
            };
            post(move |app| {
                app.changing_access.borrow_mut().remove(&of.1);
                let open = app
                    .access
                    .borrow()
                    .as_ref()
                    .is_some_and(|it| it.of.1 == of.1);
                // The dialog lists what is still open, for as long as it is.
                let message = message.filter(|_| !(open && owed));
                match message {
                    // The dialog is closed, or shows another session.
                    Some(message) if !open => app.notice(&message),
                    message => app.turn(|dialog| {
                        if dialog.of.1 == of.1 {
                            dialog.busy = false;
                            dialog.asked = None;
                            dialog.message = message.unwrap_or_default();
                        }
                    }),
                }
                app.refresh();
            });
        });
    }

    /// Control reaches several Hosts. Each says for itself whether it has it.
    fn ask_other_hosts(&self) {
        let of = {
            let mut dialog = self.access.borrow_mut();
            let Some(dialog) = dialog.as_mut() else {
                return;
            };
            if dialog.asked.is_some_and(|asked| asked.elapsed() < ASK) {
                return;
            }
            // A panel can stay open for days. It asks only while a person can see it.
            let seen = self.ui.get_view() == TERMINALS
                && self.state.borrow().attended.present(Instant::now());
            if self.ui.get_access_docked() && !seen {
                return;
            }
            dialog.asked = Some(Instant::now());
            dialog.of.clone()
        };
        slint::Timer::single_shot(ASK, || post(App::show_access));
        self.hosts.control_report(&of, move |report| {
            post(move |app| {
                app.turn(|dialog| {
                    if dialog.of.1 == of.1 {
                        dialog.report = report;
                    }
                });
            });
        });
    }
}
