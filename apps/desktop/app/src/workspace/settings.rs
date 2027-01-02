//! The window Settings, and the versions of all computers. The rules are in
//! [`crate::updates`].
use super::interrupts::{Interrupted, interrupted, question};
use super::*;
use crate::{
    hosts::Reach,
    ring::Device,
    updates::{self, Asked, Found},
};
use ottiri_pair::change::is_newer;
use ottiri_protocol::{
    build::BuildId,
    cap::{AGENT_UPDATES, HOST_UPDATE},
};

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
    /// The sessions of each Host that they agreed to interrupt.
    agreed: HashMap<String, HashSet<Uuid>>,
    /// The person wants this computer updated, and has not been told yet that it can be.
    wanted: bool,
    /// The computers that were to be updated together with this one.
    along: Vec<String>,
    /// Why this computer was not updated, until the person has seen it.
    failed: Option<String>,
    /// This computer runs an older build than the newest.
    behind: bool,
    /// The window to open when this one ends.
    pub(super) reopen: Option<PathBuf>,
}

struct Step {
    text: String,
    is: Is,
}

#[derive(Clone, Debug, PartialEq)]
enum Is {
    Working,
    Failed,
    /// This build is there, and somebody has to agree that it interrupts sessions.
    /// Here there may be a newer one by now, or none.
    Waiting(Box<updates::Newest>),
}

impl Is {
    /// Whether it still matters for a Host that runs `build`. `old`: there is a newer one.
    fn counts(&self, build: Option<&BuildId>, old: bool, usable: bool) -> bool {
        match self {
            Is::Working => true,
            // Why it failed no longer matters once the Host runs the newest build.
            Is::Failed => old || !usable,
            // Somebody else can have updated it.
            Is::Waiting(brought) => {
                !usable || build.is_none_or(|build| is_newer(&brought.build, build))
            }
        }
    }
}

/// What the message over the window is about.
#[derive(Debug, PartialEq)]
enum Ask {
    /// That Host has the new build, and sessions started to work there meanwhile.
    Other(String, Box<updates::Newest>),
    Failed(String),
    /// This computer has the new build.
    Ready,
    /// There is a newer one than the build that was downloaded.
    Newer,
}

impl Updates {
    /// Another computer is being updated from this window.
    fn others_work(&self) -> bool {
        let mut steps = self.steps.iter();
        steps.any(|(host, step)| host != LOCAL_HOST_ID && step.is == Is::Working)
    }

    fn is(&self, host: &str) -> Option<&Is> {
        self.steps.get(host).map(|step| &step.is)
    }

    fn newest(&self) -> Option<&updates::Newest> {
        self.found.as_ref()?.newest.as_ref()
    }

    /// The newest build lies on this computer, which runs an older one.
    fn ready(&self) -> bool {
        self.behind && self.newest().is_some_and(|it| it.folder.is_some())
    }

    /// It is downloaded and would be offered now, but the window is needed for the others.
    fn after_others(&self) -> bool {
        self.wanted && self.ready() && self.others_work()
    }

    /// What the person has to answer. It stays until they do.
    fn ask(&self) -> Option<Ask> {
        let waiting = self.steps.iter().filter_map(|(host, step)| match &step.is {
            Is::Waiting(brought) => Some((host, brought)),
            _ => None,
        });
        if let Some((host, brought)) = waiting.min_by_key(|(host, _)| *host) {
            return Some(Ask::Other(host.clone(), brought.clone()));
        }
        if let Some(why) = &self.failed {
            return Some(Ask::Failed(why.clone()));
        }
        // This window ends with its update, and the others need it until they are over.
        let quiet = self.is(LOCAL_HOST_ID).is_none() && !self.others_work();
        match self.wanted && self.behind && quiet {
            true if self.ready() => Some(Ask::Ready),
            true => Some(Ask::Newer),
            false => None,
        }
    }
}

impl App {
    pub(super) fn show_settings(&self) {
        let look = self.look.borrow();
        self.ui.set_default_agent(look.agent.as_str().into());
        self.ui.set_notifies(look.notify);
        self.ui.set_agent_words(look.agent_words);
        let shells = ottiri_platform::process::shells();
        let chosen = shells
            .iter()
            .position(|(_, path)| *path == Path::new(&look.shell));
        self.ui.set_default_shell(chosen.unwrap_or(0) as i32);
        self.ui
            .set_shells(model(shells.iter().map(|(name, _)| (*name).into())));
        self.show_builds(&self.hosts.snapshot());
    }

    /// Every computer and phone once: how this window reaches it, its version, and what can be
    /// done with it.
    pub(super) fn show_builds(&self, hosts: &[HostSnapshot]) {
        self.follow_ids();
        let mut own_behind = false;
        let mut over = Vec::new();
        let updates = self.updates.borrow();
        let found = updates.found.as_ref();
        let newest = found.and_then(|found| found.newest.as_ref());
        let number = newest.and_then(|newest| newest.version.as_deref());
        let behind = |build: Option<&BuildId>| {
            build
                .zip(newest)
                .is_some_and(|(build, newest)| is_newer(&newest.build, build))
        };
        // Without an answer from the server there can be a newer one.
        let known_newest = found.is_some_and(|found| matches!(found.asked, Asked::Answered));
        // What it runs, and what it can have.
        let builds = |build: Option<&BuildId>, version: Option<&str>| match newest {
            Some(newest) if behind(build) => {
                updates::from_to((build, version), (&newest.build, number))
            }
            Some(newest) if known_newest && build.is_some_and(|it| it.same(&newest.build)) => {
                format!("{} · newest", updates::name(build, version))
            }
            _ => updates::name(build, version),
        };
        let own = Some(env!("CARGO_PKG_VERSION"));
        let mut devices = self.ring.view().devices;
        let known = self.hosts.manager().available_hosts();
        let mut rows = Vec::new();
        for host in hosts {
            let status = &host.status;
            let id = &status.host;
            let this = id == LOCAL_HOST_ID;
            let aliases = known.iter().find(|row| row.id == *id);
            let aliases = aliases.map_or(&[][..], |row| &row.aliases);
            let same = |device: &Device| match this {
                true => device.this,
                false => {
                    !device.this && device.host.as_ref().is_some_and(|it| aliases.contains(it))
                }
            };
            let device = devices.iter().position(same).map(|at| devices.remove(at));
            let version = status.daemon_version.as_deref();
            let build = status.daemon_build.as_ref();
            let step = updates.steps.get(id);
            let fits = newest.is_some_and(|it| it.fits(&status.daemon_capabilities));
            let (runs, old) = match (this, found) {
                (false, _) if !fits => (updates::name(build, version), false),
                (false, _) => (builds(build, version), status.usable() && behind(build)),
                // The programs are still being read.
                (true, None) => ("…".into(), false),
                (true, Some(found)) => {
                    let (window, host) = (found.builds.window.as_ref(), found.builds.host.as_ref());
                    let same = window.zip(host).is_some_and(|(a, b)| a.same(b));
                    let text = match same || host.is_none() {
                        true => builds(window, own),
                        false => {
                            let version =
                                version.filter(|_| build.zip(host).is_some_and(|(a, b)| a.same(b)));
                            let (window, host) =
                                (updates::name(window, own), updates::name(host, version));
                            format!("Window {window}, Host {host}")
                        }
                    };
                    (text, behind(window) || behind(host))
                }
            };
            if step.is_some_and(|step| !step.is.counts(build, old, status.usable())) {
                over.push(id.clone());
            }
            let step = step.filter(|_| !over.contains(id));
            let waiting = step.is_some_and(|step| matches!(step.is, Is::Waiting(_)));
            own_behind |= this && old;
            let later = this && old && updates.after_others();
            let working = later || step.is_some_and(|step| step.is == Is::Working);
            let ready = match this {
                true => newest.is_some_and(|it| it.folder.is_some()),
                false => waiting,
            };
            let has = |cap| status.daemon_capabilities.iter().any(|it| it == cap);
            let can = this || has(HOST_UPDATE);
            let (line, line_tone) = match (step, &status.last_error) {
                (Some(step), _) if step.is != Is::Working => (step.text.clone(), Tone::Amber),
                (Some(step), _) => (step.text.clone(), Tone::Mint),
                (None, Some(error)) if !status.usable() => (error.clone(), Tone::Muted),
                (None, _) if !status.usable() && build.is_none() => Default::default(),
                (None, _) if later => ("Downloaded. After the others".into(), Tone::Mint),
                (None, _) if old => (runs, Tone::Mint),
                (None, _) => match self.agents_failed(id) {
                    Some(failed) => (format!("{runs} · {failed}"), Tone::Amber),
                    None => (runs, Tone::Muted),
                },
            };
            let (state, tone) = connection(status);
            let saved = matches!(self.hosts.reach(id), Reach::Ssh);
            let reach = self.hosts.reach(id);
            rows.push(ComputerRow {
                id: id.into(),
                reach: reach.word().into(),
                reach_note: reach.note(device.is_some()).into(),
                key: device.map(|device| device.key).unwrap_or_default().into(),
                name: label(&self.hosts.name(id)).into(),
                state: state.into(),
                tone,
                line: label(&line).into(),
                line_tone,
                phone: false,
                this,
                offer: (old || waiting) && can && !working,
                ready,
                hand: old && !can && !working,
                away: !status.usable(),
                saved,
                agents: has(AGENT_UPDATES),
            });
        }
        // A phone, or a computer that was not reached yet.
        let reach = |this| if this { Reach::Local } else { Reach::Ring };
        rows.extend(devices.into_iter().map(|device| ComputerRow {
            reach: reach(device.this).word().into(),
            reach_note: reach(device.this).note(true).into(),
            key: device.key.into(),
            name: device.name.into(),
            state: device.state.into(),
            tone: if device.online {
                Tone::Mint
            } else {
                Tone::Muted
            },
            line: device.kind.into(),
            phone: device.phone,
            this: device.this,
            away: !device.online,
            ..Default::default()
        }));
        self.show_question(hosts);
        let waits = rows.iter().any(|row| row.offer || row.hand);
        self.ui.set_update_waits(waits);
        let here = rows.iter().find(|row| row.this && row.offer && row.ready);
        let here = here.map(|_| "Update ready".to_owned());
        let working = updates.steps.get(LOCAL_HOST_ID).map(|it| it.text.clone());
        let text = working.or(here).or(waits.then(|| "Update".to_owned()));
        let text = text.unwrap_or_default();
        let short = match text.as_str() {
            "Update ready" => "Ready",
            text => text.strip_prefix("Downloading ").unwrap_or_default(),
        };
        self.ui.set_update_short(short.into());
        self.ui.set_update_text(text.into());
        self.ui
            .set_several_updates(rows.iter().filter(|row| row.offer).count() > 1);
        sync(&self.computer_rows, rows);
        let window = found.and_then(|found| found.builds.window.as_ref());
        self.ui.set_own_build(match window {
            Some(build) => format!("{} · {}", env!("CARGO_PKG_VERSION"), build.name()).into(),
            None => env!("CARGO_PKG_VERSION").into(),
        });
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
        drop(updates);
        {
            let mut updates = self.updates.borrow_mut();
            updates.behind = own_behind;
            updates.steps.retain(|host, _| !over.contains(host));
        }
        self.show_ask();
    }

    /// The message about an update, over whatever the window shows.
    fn show_ask(&self) {
        let updates = self.updates.borrow();
        let name = |host: &str| self.in_a_sentence(host);
        let newest = || format!("Ottiri {}", self.newest_name());
        let now = match updates.ready() {
            true => "Update now",
            false => "Try again",
        };
        let ask = updates.ask();
        self.ui
            .set_update_failed(matches!(ask, Some(Ask::Failed(_))));
        let (says, yes, no) = match ask {
            _ if self.ui.get_changing_build() => {
                let says = "Ottiri is updated now. This window closes and opens again.";
                (says.to_owned(), "", "")
            }
            None => Default::default(),
            Some(Ask::Other(host, brought)) => (
                format!(
                    "Ottiri {} is ready on {}, but sessions work there now.",
                    updates::name(Some(&brought.build), brought.version.as_deref()),
                    name(&host)
                ),
                "Update now",
                "Later",
            ),
            Some(Ask::Failed(why)) => {
                let mut rest = why.chars();
                let first = rest.next().map(char::to_uppercase);
                let first = first.into_iter().flatten();
                let why: String = first.chain(rest).collect();
                (format!("Ottiri was not updated. {why}"), now, "Dismiss")
            }
            Some(Ask::Ready) => {
                let along = updates.along.iter();
                let bad = along.filter(|host| updates.is(host) == Some(&Is::Failed));
                let bad: Vec<_> = bad.map(|host| name(host)).collect();
                let bad = match bad.as_slice() {
                    [] => String::new(),
                    [one] => format!(" {one} was not updated."),
                    many => format!(" Not updated: {}.", many.join(", ")),
                };
                (
                    format!("{} is ready.{bad}", newest()),
                    "Update now",
                    "Later",
                )
            }
            Some(Ask::Newer) => (
                format!("{} is newer than the one just downloaded.", newest()),
                "Update",
                "Later",
            ),
        };
        self.ui.set_update_says(label(&says).into());
        self.ui.set_update_yes(yes.into());
        self.ui.set_update_no(no.into());
        let failed = updates.failed.as_deref().map(label);
        self.ui
            .set_change_message(failed.unwrap_or_default().into());
    }

    /// The answer to the message. Whether the person has to agree first that it interrupts
    /// sessions: the message stays until they do.
    pub(super) fn answer_update(&self, yes: bool) -> bool {
        let ask = self.updates.borrow().ask();
        let host = match &ask {
            _ if self.ui.get_changing_build() => return false,
            None => return false,
            Some(Ask::Other(host, _)) => host.clone(),
            Some(_) => LOCAL_HOST_ID.to_owned(),
        };
        if yes {
            return self.update_asks(&host);
        }
        {
            let mut updates = self.updates.borrow_mut();
            match ask {
                Some(Ask::Other(host, _)) => drop(updates.steps.remove(&host)),
                Some(Ask::Failed(_)) => updates.failed = None,
                _ => updates.wanted = false,
            }
        }
        self.show_builds(&self.hosts.snapshot());
        false
    }

    /// The ID that a Host has now. It can change while a menu or a question about it is open.
    fn now(&self, id: &str) -> String {
        self.hosts.current(id).unwrap_or_else(|| id.into())
    }

    /// The row of a Host, or of a device in the Ring.
    pub(super) fn computer(&self, id: &str) -> ComputerRow {
        let id = self.now(id);
        let mut rows = self.computer_rows.iter();
        rows.find(|row| row.id == id || row.id.is_empty() && row.key == id)
            .unwrap_or_default()
    }

    /// How a menu names the newest build.
    pub(super) fn newest_name(&self) -> String {
        let updates = self.updates.borrow();
        let newest = updates.found.as_ref().and_then(|it| it.newest.as_ref());
        newest.map_or_else(String::new, |it| {
            updates::name(Some(&it.build), it.version.as_deref())
        })
    }

    pub(super) fn open_settings(&self) {
        self.look_now();
        self.look_at_agents();
    }

    pub(super) fn look_for_builds(&self) {
        let mut updates = self.updates.borrow_mut();
        let recent = updates.looked.is_some_and(|at| at.elapsed() < LOOK_AGAIN);
        if recent || self.ui.get_changing_build() {
            return;
        }
        let started = Some(Instant::now());
        updates.looked = started;
        let root = self.root.clone();
        let known = updates.newest().cloned();
        std::thread::spawn(move || {
            let found = updates::look(&root, known);
            post(move |app| {
                let mut updates = app.updates.borrow_mut();
                // What a later look finds counts, also when it is over first.
                if updates.looked != started {
                    return;
                }
                updates.found = Some(found);
                drop(updates);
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

    pub(super) fn choose_shell(&self, at: i32) {
        let shells = ottiri_platform::process::shells();
        let Some((_, path)) = usize::try_from(at).ok().and_then(|at| shells.get(at)) else {
            return;
        };
        self.keep_look(|look| look.shell = path.to_string_lossy().into_owned());
    }

    pub(super) fn flip_notifies(&self) {
        self.keep_look(|look| look.notify = !look.notify);
    }

    pub(super) fn flip_agent_words(&self) {
        self.keep_look(|look| look.agent_words = !look.agent_words);
        self.refresh();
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
        let ssh = matches!(self.hosts.reach(&self.now(host)), Reach::Ssh);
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
    /// sessions, nothing starts: the answer is yes, and the dialog asks first. A download
    /// interrupts nothing, so for this computer the question comes after it.
    pub(super) fn update_asks(&self, host: &str) -> bool {
        {
            // Somebody can have deleted it since the last look, for example because it is damaged.
            let mut updates = self.updates.borrow_mut();
            if let Some(newest) = updates.found.as_mut().and_then(|it| it.newest.as_mut()) {
                newest.folder = newest.folder.take().filter(|it| it.exists());
            }
        }
        let targets = match host {
            "" => {
                let offered = self.computer_rows.iter().filter(|row| row.offer);
                offered.map(|row| row.id.to_string()).collect()
            }
            host => vec![self.now(host)],
        };
        let hosts = self.hosts.snapshot();
        let now = {
            let updates = self.updates.borrow();
            let here = targets.iter().any(|host| host == LOCAL_HOST_ID);
            !here || (targets.len() == 1 && updates.ready() && !updates.others_work())
        };
        let mut risks = targets.clone();
        risks.retain(|host| now || host != LOCAL_HOST_ID);
        if self.interrupted_on(&hosts, &risks).is_empty() {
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
        let Some(mut targets) = asked else { return };
        // With others, this computer is only downloaded to, and asks for itself after that.
        if targets.len() > 1 {
            targets.retain(|host| host != LOCAL_HOST_ID);
        }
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
            self.update_these(&targets);
        }
    }

    pub(super) fn update_not(&self) {
        self.updates.borrow_mut().asked = None;
    }

    /// Update these computers. This one is only downloaded to when others are updated with it:
    /// the message about it comes when they are over.
    fn update_these(&self, targets: &[String]) {
        let newest = self.updates.borrow().newest().cloned();
        let (here, others): (Vec<_>, Vec<_>) = targets
            .iter()
            .cloned()
            .partition(|host| host == LOCAL_HOST_ID);
        let hosts = self.hosts.snapshot();
        for host in &others {
            let sessions = self.interrupted_on(&hosts, std::slice::from_ref(host));
            let sessions = sessions.into_iter().map(|it| it.id).collect();
            self.updates
                .borrow_mut()
                .agreed
                .insert(host.clone(), sessions);
            let is = self.updates.borrow().is(host).cloned();
            match (is, &newest) {
                // What they agreed to is there already, or is brought again when that Host was
                // restarted and has forgotten it.
                (Some(Is::Waiting(brought)), _) => self.update_there(host, *brought),
                (_, Some(newest)) => self.update_there(host, newest.clone()),
                (_, None) => {}
            }
        }
        let Some(newest) = newest.filter(|_| !here.is_empty()) else {
            return;
        };
        let alone = others.is_empty();
        self.updates.borrow_mut().along = others;
        self.update_here(newest, alone);
    }

    /// Download the build to this computer, or with `now` change to one that is here already.
    fn update_here(&self, newest: updates::Newest, now: bool) {
        {
            let mut updates = self.updates.borrow_mut();
            if self.ui.get_changing_build() || updates.is(LOCAL_HOST_ID).is_some() {
                return;
            }
            updates.failed = None;
            updates.wanted = updates.behind;
            if !updates.behind {
                // Never a change to the build that runs already.
                let asked = updates.found.as_ref().map(|found| &found.asked);
                updates.failed = Some(match asked {
                    Some(Asked::Failed(why)) => format!("Could not look for updates: {why}"),
                    _ => "There is no newer version than this one".into(),
                });
                drop(updates);
                self.show_builds(&self.hosts.snapshot());
                return self.look_now();
            }
        }
        let Some(folder) = newest.folder.clone() else {
            return self.fetch_here(newest);
        };
        // This window ends with its update, and the others need it until they are over.
        if !now || self.updates.borrow().others_work() {
            return self.show_builds(&self.hosts.snapshot());
        }
        self.updates.borrow_mut().wanted = false;
        self.change_here(newest, folder);
    }

    fn fetch_here(&self, newest: updates::Newest) {
        self.step(LOCAL_HOST_ID, Some(("Downloading…".into(), Is::Working)));
        let root = self.root.clone();
        std::thread::spawn(move || {
            let say = |text: String| {
                post(move |app| app.step(LOCAL_HOST_ID, Some((text, Is::Working))));
            };
            let fetched = updates::fetch_here(&root, &newest, &say);
            post(move |app| {
                {
                    let mut updates = app.updates.borrow_mut();
                    match fetched {
                        Ok(here) => {
                            let found = updates.found.as_mut().and_then(|it| it.newest.as_mut());
                            if let Some(now) = found.filter(|it| it.build.same(&newest.build)) {
                                now.folder = Some(here.folder);
                            }
                            // The window that downloaded it says so.
                            updates.wanted &= !here.by_other;
                        }
                        Err(error) => {
                            updates.failed = Some(format!("{error:#}"));
                            updates.wanted = false;
                        }
                    }
                }
                app.step(LOCAL_HOST_ID, None);
                app.look_now();
            });
        });
    }

    /// From here on the window has to stay until the change is over.
    fn change_here(&self, newest: updates::Newest, folder: PathBuf) {
        self.ui.set_changing_build(true);
        self.step(LOCAL_HOST_ID, Some(("Restarting…".into(), Is::Working)));
        let root = self.root.clone();
        std::thread::spawn(move || {
            let changed = updates::change_here(&root, &newest, &folder);
            post(move |app| {
                app.ui.set_changing_build(false);
                match changed {
                    Ok(window) => {
                        app.updates.borrow_mut().reopen = Some(window);
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => {
                        app.updates.borrow_mut().failed = Some(format!("{error:#}"));
                        app.step(LOCAL_HOST_ID, None);
                        app.look_now();
                    }
                }
            });
        });
    }

    fn look_now(&self) {
        self.updates.borrow_mut().looked = None;
        self.look_for_builds();
    }

    fn update_there(&self, host: &str, newest: updates::Newest) {
        if self.updates.borrow().is(host) == Some(&Is::Working) {
            return;
        }
        let reader = match self.hosts.reader(host) {
            Ok(reader) => reader,
            Err(error) => return self.step(host, Some((error, Is::Failed))),
        };
        self.step(host, Some(("Asking…".into(), Is::Working)));
        let (host, root) = (host.to_owned(), self.root.clone());
        std::thread::spawn(move || {
            let brought = updates::bring_there(&root, &reader, &newest, &saying(&host));
            post(move |app| match brought {
                Ok(()) => app.restart_there(&host, newest),
                Err(error) => app.updated_there(&host, Err(error)),
            });
        });
    }

    /// The download took its time. Sessions that started to work there meanwhile are not
    /// interrupted without a question.
    fn restart_there(&self, host: &str, brought: updates::Newest) {
        // A computer can have got another ID meanwhile, and its sessions are listed under that.
        self.follow_ids();
        let host = self.now(host);
        let sessions = self.interrupted_on(&self.hosts.snapshot(), std::slice::from_ref(&host));
        let agreed = self.updates.borrow_mut().agreed.remove(&host);
        let agreed = agreed.unwrap_or_default();
        if sessions.iter().any(|it| !agreed.contains(&it.id)) {
            let text = "Downloaded there. Sessions work there now".to_owned();
            return self.step(&host, Some((text, Is::Waiting(Box::new(brought)))));
        }
        let reader = match self.hosts.reader(&host) {
            Ok(reader) => reader,
            Err(error) => return self.updated_there(&host, Err(anyhow::Error::msg(error))),
        };
        self.step(&host, Some(("Restarting…".into(), Is::Working)));
        std::thread::spawn(move || {
            let changed = updates::restart_there(&reader, &brought.build, &saying(&host));
            post(move |app| app.updated_there(&host, changed));
        });
    }

    fn updated_there(&self, host: &str, changed: anyhow::Result<()>) {
        self.follow_ids();
        let host = &self.now(host);
        let failed = changed.err().map(|error| format!("{error:#}"));
        if let Some(why) = &failed {
            let name = self.hosts.name(host);
            self.notice(&format!("{name} was not updated. {why}"));
        }
        self.step(host, failed.map(|why| (why, Is::Failed)));
        // It may have been downloaded here on the way.
        self.look_now();
    }

    /// What is known about an update stays with its computer when that gets another ID.
    fn follow_ids(&self) {
        let known: Vec<_> = self.updates.borrow().steps.keys().cloned().collect();
        for old in known {
            let now = self.now(&old);
            if now == old {
                continue;
            }
            let mut updates = self.updates.borrow_mut();
            if let Some(step) = updates.steps.remove(&old) {
                updates.steps.insert(now.clone(), step);
            }
            if let Some(agreed) = updates.agreed.remove(&old) {
                updates.agreed.insert(now.clone(), agreed);
            }
            for host in updates.along.iter_mut().filter(|host| **host == old) {
                host.clone_from(&now);
            }
        }
    }

    /// How far the update of a computer is. Nothing when it is over.
    fn step(&self, host: &str, step: Option<(String, Is)>) {
        {
            let mut updates = self.updates.borrow_mut();
            match step {
                Some((text, is)) => {
                    updates.steps.insert(host.to_owned(), Step { text, is });
                }
                None => drop(updates.steps.remove(host)),
            }
        }
        self.show_builds(&self.hosts.snapshot());
    }
}

/// Shows how far the update of `host` is, from another thread.
fn saying(host: &str) -> impl Fn(String) + use<> {
    let host = host.to_owned();
    move |text| {
        let host = host.clone();
        post(move |app| app.step(&host, Some((text, Is::Working))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message about another computer goes when it is answered there or elsewhere, not before.
    #[test]
    fn a_build_waits_on_another_computer_until_that_runs_it() {
        let build = |commit: &str, time| BuildId {
            commit: commit.repeat(12),
            dirty: None,
            time,
        };
        let (old, brought, newer) = (build("a", 1), build("b", 2), build("c", 3));
        let mut there = updates::Newest::lying_in("/new");
        there.build = brought.clone();
        let waits = Is::Waiting(Box::new(there));
        // `old` says whether there is something newer here: that does not matter.
        for newest_known in [true, false] {
            assert!(waits.counts(Some(&old), newest_known, true));
            assert!(!waits.counts(Some(&brought), newest_known, true));
            assert!(!waits.counts(Some(&newer), newest_known, true));
            assert!(waits.counts(Some(&brought), newest_known, false), "away");
        }
        assert!(!Is::Failed.counts(Some(&brought), false, true));
        assert!(Is::Failed.counts(Some(&old), true, true));
    }

    /// What a person is asked, and when: never before it can be done, and only once.
    #[test]
    fn the_message_comes_when_this_computer_can_be_updated() {
        let step = |is| Step {
            text: String::new(),
            is,
        };
        let here = LOCAL_HOST_ID.to_owned();
        let mut updates = Updates {
            found: Some(Found {
                newest: Some(updates::Newest::lying_in("/new")),
                ..Default::default()
            }),
            behind: true,
            ..Default::default()
        };
        assert_eq!(updates.ask(), None, "nobody asked for an update");
        updates.wanted = true;
        assert_eq!(updates.ask(), Some(Ask::Ready));

        // Not while it is downloaded, and not while the window is needed for another computer.
        updates.steps.insert(here.clone(), step(Is::Working));
        assert_eq!(updates.ask(), None);
        updates.steps.remove(&here);
        updates.steps.insert("mars".into(), step(Is::Working));
        assert_eq!((updates.ask(), updates.after_others()), (None, true));
        updates.steps.insert("mars".into(), step(Is::Failed));
        assert_eq!(updates.ask(), Some(Ask::Ready));

        // One at a time, and the other computer first.
        let there = Box::new(updates::Newest::lying_in("/there"));
        let waits = Is::Waiting(there.clone());
        updates.steps.insert("mars".into(), step(waits));
        let asks = Some(Ask::Other("mars".into(), there));
        assert_eq!(updates.ask(), asks);
        // Whatever is the newest here meanwhile, that build waits there.
        let found = updates.found.take();
        assert_eq!(updates.ask(), asks);
        updates.found = found;
        updates.steps.clear();

        // A newer one appeared: that one is offered, in the same message.
        updates
            .found
            .as_mut()
            .unwrap()
            .newest
            .as_mut()
            .unwrap()
            .folder = None;
        assert_eq!(updates.ask(), Some(Ask::Newer));
        updates.failed = Some("why".into());
        assert_eq!(updates.ask(), Some(Ask::Failed("why".into())));
        updates.failed = None;
        // Another window updated this computer.
        updates.behind = false;
        assert_eq!(updates.ask(), None);
    }
}
