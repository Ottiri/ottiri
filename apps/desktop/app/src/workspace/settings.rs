//! The Settings dialog, and the versions of all computers. The rules are in
//! [`crate::updates`].
use super::interrupts::{Interrupted, interrupted, question};
use super::*;
use crate::{
    hosts::Reach,
    updates::{self, Asked, Found},
};
use ottiri_pair::change::is_newer;
use ottiri_protocol::{build::BuildId, cap::HOST_UPDATE};

/// Reading the programs costs a moment, so not every time the window gets the focus.
const LOOK_AGAIN: Duration = Duration::from_secs(600);
/// How often an open window looks for a new version.
pub(super) const POLL: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub(super) struct Updates {
    /// Nothing until the first look is over.
    found: Option<Found>,
    looked: Option<Instant>,
    /// What updates say, by Host: how far they are, or why they failed.
    steps: HashMap<String, Step>,
    /// The Hosts to update once the person agrees to what that interrupts.
    asked: Option<Vec<String>>,
    /// They agreed. Without a question there was nothing to agree to.
    agreed: bool,
    /// This computer is next, once no other update needs this window.
    here_next: bool,
    /// The window to open when this one ends.
    pub(super) reopen: Option<PathBuf>,
}

struct Step {
    text: String,
    failed: bool,
}

impl Updates {
    /// Another computer is being updated from this window.
    fn others_work(&self) -> bool {
        let mut steps = self.steps.iter();
        steps.any(|(host, step)| host != LOCAL_HOST_ID && !step.failed)
    }
}

impl App {
    pub(super) fn show_settings(&self) {
        let look = self.look.borrow();
        self.ui.set_default_agent(look.agent.as_str().into());
        self.ui.set_notifies(look.notify);
        self.show_builds(&self.hosts.snapshot());
    }

    /// The version of every computer with Ottiri, and which of them are behind.
    pub(super) fn show_builds(&self, hosts: &[HostSnapshot]) {
        let updates = self.updates.borrow();
        let found = updates.found.as_ref();
        let newest = found.and_then(|found| found.newest.as_ref());
        let behind = |build: Option<&BuildId>| {
            build
                .zip(newest)
                .is_some_and(|(build, newest)| is_newer(&newest.build, build))
        };
        let text = |build: Option<&BuildId>| build.map_or("unknown".into(), updates::name);
        let mut rows = Vec::new();
        // Its place is kept while the programs are read, so that the dialog does not jump.
        if found.is_none() {
            rows.push(BuildRow {
                host: LOCAL_HOST_ID.into(),
                name: "This computer".into(),
                build: "…".into(),
                ..Default::default()
            });
        }
        if let Some(Found { builds, .. }) = found {
            let (window, host) = (builds.window.as_ref(), builds.host.as_ref());
            let same = window.zip(host).is_some_and(|(a, b)| a.same(b));
            let step = updates.steps.get(LOCAL_HOST_ID);
            rows.push(BuildRow {
                host: LOCAL_HOST_ID.into(),
                name: "This computer".into(),
                state: step.map_or("", |step| &step.text).into(),
                working: step.is_some(),
                build: match same || host.is_none() {
                    true => text(window).into(),
                    false => format!("Window {}, Host {}", text(window), text(host)).into(),
                },
                offer: behind(window) || behind(host),
                ..Default::default()
            });
        }
        for host in hosts {
            let status = &host.status;
            let id = &status.host;
            let build = status.daemon_build.as_ref();
            let old = status.usable() && behind(build);
            // Why it failed no longer matters once the Host runs the newest build.
            let step = updates.steps.get(id);
            let step = step.filter(|step| !step.failed || old || !status.usable());
            if id == LOCAL_HOST_ID {
                continue;
            }
            let can = status
                .daemon_capabilities
                .iter()
                .any(|it| it == HOST_UPDATE);
            let state = match step {
                Some(step) => step.text.clone(),
                None if !status.usable() => match build {
                    Some(build) => format!("{}, offline", updates::name(build)),
                    None => "Offline".into(),
                },
                None => String::new(),
            };
            rows.push(BuildRow {
                host: id.into(),
                name: label(&self.hosts.name(id)).into(),
                build: text(build).into(),
                state: label(&state).into(),
                offer: old && can,
                hand: old && !can,
                working: step.is_some_and(|step| !step.failed),
                failed: step.is_some_and(|step| step.failed),
            });
        }
        self.show_question(hosts);
        self.ui.set_update_waits(
            rows.iter()
                .any(|row| (row.offer || row.hand) && !row.working),
        );
        let offered = rows.iter().filter(|row| row.offer && !row.working);
        self.ui.set_several_updates(offered.count() > 1);
        sync(&self.build_rows, rows);
        let name = newest.map(|newest| updates::name(&newest.build));
        self.ui.set_newest_build(name.unwrap_or_default().into());
        let beside = "A newer version in the folder next to this one is still offered here.";
        let note = match found.map(|found| &found.asked) {
            None => "Looking for new versions…".into(),
            Some(Asked::Answered) => String::new(),
            Some(Asked::Nobody) => {
                format!("This version does not look for updates on ottiri.com. {beside}")
            }
            Some(Asked::Failed(why)) => format!("Could not look for updates: {why}. {beside}"),
        };
        self.ui.set_build_note(label(&note).into());
    }

    pub(super) fn open_settings(&self) {
        {
            let mut updates = self.updates.borrow_mut();
            updates.looked = None;
            updates.asked = None;
        }
        self.look_for_builds();
        self.ui.set_change_message(Default::default());
    }

    pub(super) fn look_for_builds(&self) {
        let mut updates = self.updates.borrow_mut();
        let recent = updates.looked.is_some_and(|at| at.elapsed() < LOOK_AGAIN);
        if recent || self.ui.get_changing_build() {
            return;
        }
        updates.looked = Some(Instant::now());
        let root = self.root.clone();
        std::thread::spawn(move || {
            let found = updates::look(&root);
            post(move |app| {
                app.updates.borrow_mut().found = Some(found);
                app.show_settings();
            });
        });
    }

    fn keep_look(&self, change: impl FnOnce(&mut Look)) {
        let saved = {
            let mut look = self.look.borrow_mut();
            change(&mut look);
            look.save(&self.root)
        };
        if let Err(error) = saved {
            self.notice(&format!("{error:#}"));
        }
        self.show_settings();
    }

    pub(super) fn choose_agent(&self, id: &str) {
        self.keep_look(|look| look.agent = id.to_owned());
    }

    pub(super) fn flip_notifies(&self) {
        self.keep_look(|look| look.notify = !look.notify);
    }

    /// What to do on a computer that cannot be updated from here.
    pub(super) fn explain_update(&self, host: &str) {
        let updates = self.updates.borrow();
        let newest = updates.found.as_ref().and_then(|it| it.newest.as_ref());
        let Some(newest) = newest else { return };
        let folder = match &newest.folder {
            Some(folder) => folder.display().to_string(),
            None => "with the new build".into(),
        };
        let ssh = matches!(self.hosts.reach(host), Reach::Ssh);
        let (profile, which) = match ssh {
            true => ("~/.ottiri-local", ""),
            false => (
                "PROFILE",
                "PROFILE is the folder that its Host was started with. ",
            ),
        };
        let mut text = format!(
            "This Host is from before Ottiri could update other computers, so it needs one step \
             there. After that it updates from here.\n\n\
             1. Copy the folder {folder} to that computer, beside the one it uses now.\n\
             2. Run there: NEW_FOLDER/ottirid --profile {profile} update\n"
        );
        if ssh {
            text.push_str(
                "3. Let the command ottirid there be the new one. SSH needs it to connect.\n",
            );
        }
        text.push_str(&format!(
            "\n{which}A session of that computer in this window will do for step 2. Its sessions \
             start again."
        ));
        self.ui.set_by_hand(text.into());
    }

    /// Update `host`, or with an empty one every computer that is offered. When that interrupts
    /// sessions, nothing starts: the answer is yes, and the dialog asks first.
    pub(super) fn update_asks(&self, host: &str) -> bool {
        let targets = match host {
            "" => {
                let rows = self.build_rows.iter();
                let offered = rows.filter(|row| row.offer && !row.working);
                offered.map(|row| row.host.to_string()).collect()
            }
            host => vec![host.to_owned()],
        };
        let hosts = self.hosts.snapshot();
        self.updates.borrow_mut().agreed = false;
        if self.interrupted_on(&hosts, &targets).is_empty() {
            self.update_these(&targets);
            return false;
        }
        self.updates.borrow_mut().asked = Some(targets);
        self.show_question(&hosts);
        true
    }

    fn interrupted_on(&self, hosts: &[HostSnapshot], targets: &[String]) -> Vec<Interrupted> {
        let state = self.state.borrow();
        let named = |host: &str, info: &TerminalInfo| title(host, info, &state.titles);
        interrupted(hosts, targets, |host| self.hosts.name(host), named)
    }

    /// The question follows what the sessions do while it is open. It never answers itself.
    fn show_question(&self, hosts: &[HostSnapshot]) {
        let asked = self.updates.borrow().asked.clone();
        let Some(targets) = asked else { return };
        let sessions = self.interrupted_on(hosts, &targets);
        let asked = question(&sessions);
        self.ui.set_interrupts(!sessions.is_empty());
        self.ui.set_interrupts_text(asked.text.into());
        let rows = asked.rows.into_iter().map(|(title, detail)| Interruption {
            title: title.into(),
            detail: detail.into(),
        });
        sync(&self.interrupt_rows, rows.collect());
        self.ui.set_interrupts_more(asked.more as i32);
    }

    pub(super) fn update_anyway(&self) {
        let asked = self.updates.borrow_mut().asked.take();
        if let Some(targets) = asked {
            self.updates.borrow_mut().agreed = true;
            self.update_these(&targets);
        }
    }

    pub(super) fn update_not(&self) {
        self.updates.borrow_mut().asked = None;
    }

    fn update_build(&self, host: &str) {
        let newest = {
            let updates = self.updates.borrow();
            updates.found.as_ref().and_then(|it| it.newest.clone())
        };
        let Some(newest) = newest else { return };
        self.ui.set_change_message(Default::default());
        if host != LOCAL_HOST_ID {
            return self.update_there(host, newest);
        }
        // This window ends with its update, and the others need it until they are over.
        if self.updates.borrow().others_work() {
            self.updates.borrow_mut().here_next = true;
            return self.step(host, Some(("After the others".into(), false)));
        }
        self.update_here(newest);
    }

    /// Update these computers, this one last.
    fn update_these(&self, targets: &[String]) {
        let (here, others): (Vec<_>, Vec<_>) =
            targets.iter().partition(|host| *host == LOCAL_HOST_ID);
        for host in &others {
            self.update_build(host);
        }
        let failed = |host: &&String| {
            let updates = self.updates.borrow();
            updates
                .steps
                .get(host.as_str())
                .is_some_and(|step| step.failed)
        };
        if !here.is_empty() && !others.iter().any(failed) {
            self.update_build(LOCAL_HOST_ID);
        }
    }

    /// An update of another computer is over. This one follows the last of them, unless one
    /// failed: the window would take the reason with it, and the build may be no good.
    fn after_other(&self, failed: bool) {
        let mut updates = self.updates.borrow_mut();
        if !updates.here_next || (updates.others_work() && !failed) {
            return;
        }
        updates.here_next = false;
        let agreed = updates.agreed;
        drop(updates);
        self.step(LOCAL_HOST_ID, None);
        // The others took their time, and sessions here can have started to work meanwhile.
        let hosts = self.hosts.snapshot();
        let interrupts = !self
            .interrupted_on(&hosts, &[LOCAL_HOST_ID.into()])
            .is_empty();
        if !failed && !agreed && interrupts {
            self.notice(
                "This computer is not updated yet: sessions work here now. Update it in Settings.",
            );
        } else if !failed {
            self.update_build(LOCAL_HOST_ID);
        }
    }

    fn update_here(&self, newest: updates::Newest) {
        if self.ui.get_changing_build() {
            return;
        }
        self.ui.set_changing_build(true);
        self.step(LOCAL_HOST_ID, Some(("Starting…".into(), false)));
        let root = self.root.clone();
        std::thread::spawn(move || {
            let say = |text: String| {
                post(move |app| app.step(LOCAL_HOST_ID, Some((text, false))));
            };
            let changed = updates::update_here(&root, &newest, &say);
            post(move |app| {
                app.ui.set_changing_build(false);
                match changed {
                    Ok(window) => {
                        app.updates.borrow_mut().reopen = Some(window);
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => {
                        app.step(LOCAL_HOST_ID, None);
                        let text = label(&format!("{error:#}"));
                        app.ui.set_change_message(text.as_str().into());
                        app.updates.borrow_mut().looked = None;
                        app.look_for_builds();
                    }
                }
            });
        });
    }

    fn update_there(&self, host: &str, newest: updates::Newest) {
        let working = |step: &Step| !step.failed;
        if self.updates.borrow().steps.get(host).is_some_and(working) {
            return;
        }
        let reader = match self.hosts.reader(host) {
            Ok(reader) => reader,
            Err(error) => return self.step(host, Some((error, true))),
        };
        self.step(host, Some(("Asking…".into(), false)));
        let host = host.to_owned();
        std::thread::spawn(move || {
            let say = |text: String| {
                let host = host.clone();
                post(move |app| app.step(&host, Some((text, false))));
            };
            let changed = updates::update_there(&reader, &newest, &say);
            let failed = changed.err().map(|error| (format!("{error:#}"), true));
            post(move |app| {
                if let Some((why, _)) = &failed {
                    let name = app.hosts.name(&host);
                    app.notice(&format!("{name} was not updated. {why}"));
                }
                let bad = failed.is_some();
                app.step(&host, failed);
                app.after_other(bad);
                // It may have been downloaded here on the way.
                app.updates.borrow_mut().looked = None;
                app.look_for_builds();
            });
        });
    }

    /// How far the update of a computer is. Nothing when it is over.
    fn step(&self, host: &str, step: Option<(String, bool)>) {
        {
            let mut updates = self.updates.borrow_mut();
            match step {
                Some((text, failed)) => {
                    updates.steps.insert(host.to_owned(), Step { text, failed });
                }
                None => drop(updates.steps.remove(host)),
            }
        }
        self.show_builds(&self.hosts.snapshot());
    }
}
