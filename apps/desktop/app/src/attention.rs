//! Which sessions finished or ask and were not looked at yet, and when to say so outside the
//! window. The marks belong to the profile: every window shows the same ones, and each event
//! is announced by one window only.
//!
//! A Host with the capability `notice` decides itself what the user hears and keeps what they saw
//! (ADR-0021). For its sessions this is only the way from its list to the desktop and back: one
//! notification for each [`Notice`] that nobody saw. For an older Host the events are worked out
//! from the Agent Status, and only this profile knows what was seen.
use crate::access;
use ottiri_hostlink::HostSnapshot;
use ottiri_protocol::{
    cap,
    msg::{AgentStatus, TerminalInfo},
    notice::{Notice, NoticeKind},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

/// An agent that goes on by itself right after a turn, and a prompt that is answered at once,
/// are not worth an interruption. Neither is a notice that somebody sees at once somewhere else.
pub const SETTLE: Duration = Duration::from_millis(1500);
const FILE: &str = "xdg/config/seen.json";
/// What this profile did with notices. Not in [`FILE`]: an older Desktop writes that one without what
/// it does not know, and a mark that waits for its Host would be lost.
const NOTICES: &str = "xdg/config/seen-notices.json";

/// The Host is told again what was seen when it still lists the notice as new after this long.
const AGAIN: Duration = Duration::from_secs(30);
/// A mark goes when its Host has not listed the notice for this long. The list of one window can be
/// older than what another window just marked.
const OVER: Duration = Duration::from_secs(60);

type Key = (String, Uuid);
type Version = (SystemTime, u64);
/// What a notification is about: a session, or one notice of it.
pub type Subject = (Key, Option<Uuid>);

/// What a person has in front of them here: the window has the focus and nothing covers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Front {
    Nothing,
    Session(Key),
    /// Only this request for access of a session.
    Request(Key, Uuid),
}

impl Front {
    fn shows(&self, (key, notice): &Subject, event: &str) -> bool {
        match self {
            Self::Nothing => false,
            Self::Session(shown) => shown == key,
            Self::Request(shown, request) => {
                shown == key
                    && match notice {
                        Some(notice) => notice == request,
                        None => event == asks_access(*request),
                    }
            }
        }
    }
}

fn asks_access(request: Uuid) -> String {
    format!("access {request}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Finished,
    Asks,
    /// It asks for a Link or for Control.
    Access,
    Notice(Box<Notice>),
}

/// The state of a session that a person should know about, and its identity: the next turn or
/// question is another one.
pub fn event(info: &TerminalInfo, online: bool) -> Option<(What, String)> {
    if !online || info.exit_code.is_some() {
        return None;
    }
    let changed = info.status_at_ms.unwrap_or_default();
    if info.agent_status != Some(AgentStatus::NeedsYou)
        && let Some(request) = access::waiting(info)
    {
        return Some((What::Access, asks_access(request.id)));
    }
    match (info.agent_status?, &info.completion_attention) {
        (AgentStatus::NeedsYou, _) => Some((What::Asks, format!("asks {changed}"))),
        // Someone went on with it, here or on another device.
        (AgentStatus::Finished, Some(completion)) if completion.input_handled => None,
        (AgentStatus::Finished, Some(completion)) => {
            Some((What::Finished, format!("done {}", completion.completion_id)))
        }
        (AgentStatus::Finished, None) => Some((What::Finished, format!("done {changed}"))),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Mark {
    seen: String,
    told: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    told: bool,
    /// Kept until the Host says so itself: it can be out of reach now.
    seen: bool,
    done: bool,
}

/// The marks of each session, by [`name`].
type Marks = BTreeMap<String, Mark>;
type Notices = BTreeMap<String, BTreeMap<Uuid, Known>>;

fn name((host, id): &Key) -> String {
    format!("{host}/{id}")
}

#[derive(Debug, Default, PartialEq)]
pub struct Change {
    /// To announce now.
    pub tell: Vec<(Subject, What)>,
    /// Announced before, and settled since.
    pub settled: Vec<Subject>,
    /// To tell the Host: a notice of this session was seen, and whether what it needed is done.
    pub saw: Vec<(Key, Uuid, bool)>,
    /// Something is waiting for [`SETTLE`]: ask again after it.
    pub again: bool,
}

/// Marks in a file that every window of the profile uses.
struct Kept<T> {
    file: PathBuf,
    read: Option<Version>,
    marks: T,
}

impl<T: Clone + Default + PartialEq + Serialize + DeserializeOwned> Kept<T> {
    fn new(file: PathBuf) -> Self {
        let mut new = Self {
            file,
            read: None,
            marks: T::default(),
        };
        new.load();
        new
    }

    fn load(&mut self) {
        let now = version(&self.file);
        if now != self.read {
            self.read = now;
            let text = fs::read(&self.file).unwrap_or_default();
            // Damaged marks are only marks: sessions show as not seen once more.
            self.marks = serde_json::from_slice(&text).unwrap_or_default();
        }
    }

    /// Change the marks under a lock, so that two windows do not both announce one event.
    fn store<R>(&mut self, change: impl FnOnce(&mut T) -> R) -> R {
        let lock = fs::File::create(self.file.with_extension("lock"));
        // A window that hangs with the lock must not stop this one.
        let until = Instant::now() + Duration::from_millis(200);
        while let Ok(lock) = &lock
            && lock.try_lock().is_err()
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.read = None;
        self.load();
        let before = self.marks.clone();
        let result = change(&mut self.marks);
        if self.marks != before {
            // Without a sync: after a power failure some sessions show as not seen.
            let next = self.file.with_extension("next");
            let _ = serde_json::to_vec(&self.marks)
                .map_err(std::io::Error::from)
                .and_then(|text| fs::write(&next, text))
                .and_then(|()| ottiri_platform::files::replace(&next, &self.file));
            self.read = version(&self.file);
        }
        result
    }
}

pub struct Attention {
    marks: Kept<Marks>,
    notices: Kept<Notices>,
    /// Hosts whose sessions this window has listed. What was there at that moment is no news.
    met: HashSet<String>,
    /// Those of them that say what the user hears.
    noticing: HashSet<String>,
    /// The last event of each session.
    known: HashMap<Subject, String>,
    waiting: HashMap<Subject, Instant>,
    /// Those whose last event was for their project manager.
    quiet: HashSet<Key>,
    announced: HashSet<Subject>,
    /// What the Hosts were told: over which connection, and when.
    sent: HashMap<(Key, Uuid, bool), (u64, Instant)>,
    /// The marks of notices that their Host does not list, and since when.
    missing: HashMap<(String, Uuid), Instant>,
}

impl Attention {
    pub fn new(root: &Path) -> Self {
        Self {
            marks: Kept::new(root.join(FILE)),
            notices: Kept::new(root.join(NOTICES)),
            met: HashSet::new(),
            noticing: HashSet::new(),
            known: HashMap::new(),
            waiting: HashMap::new(),
            quiet: HashSet::new(),
            announced: HashSet::new(),
            sent: HashMap::new(),
            missing: HashMap::new(),
        }
    }

    /// Whether a person saw it, or went on with it.
    fn seen(&self, (key, notice): &Subject, event: &str) -> bool {
        match notice {
            None => {
                let mark = self.marks.marks.get(&name(key));
                mark.is_some_and(|mark| mark.seen == event)
            }
            Some(id) => self.known_notice(key, id).seen,
        }
    }

    fn told(&self, (key, notice): &Subject, event: &str) -> bool {
        match notice {
            None => {
                let mark = self.marks.marks.get(&name(key));
                mark.is_some_and(|mark| mark.told == event)
            }
            Some(id) => self.known_notice(key, id).told,
        }
    }

    fn known_notice(&self, key: &Key, id: &Uuid) -> Known {
        let of = self.notices.marks.get(&name(key));
        of.and_then(|it| it.get(id)).copied().unwrap_or_default()
    }

    /// Call `changed` when another window changed the marks.
    pub fn watch(root: &Path, changed: impl Fn() + Send + 'static) {
        let files = [root.join(FILE), root.join(NOTICES)];
        std::thread::spawn(move || {
            let version = || files.each_ref().map(|file| version(file));
            let mut before = version();
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let now = version();
                if now != before {
                    before = now;
                    changed();
                }
            }
        });
    }

    /// The person clicked the notification of a notice, or says that what it needs is `done`. The
    /// next [`Self::update`] tells the Host.
    pub fn saw(&mut self, key: &Key, notice: Uuid, done: bool) {
        self.notices.store(|marks| {
            let of = marks.entry(name(key)).or_default();
            let known = of.entry(notice).or_default();
            (known.seen, known.done) = (true, known.done || done);
        });
    }

    /// Whether what came of it was not looked at yet.
    pub fn unseen(&self, key: &Key, info: &TerminalInfo, online: bool) -> bool {
        if self.noticing.contains(&key.0) {
            let over = |it: &&Notice| matches!(it.kind, NoticeKind::Finished | NoticeKind::Stopped);
            let mut over = info.notices.iter().filter(over);
            return online && over.any(|it| !it.seen && !self.known_notice(key, &it.id).seen);
        }
        event(info, online).is_some_and(|(_, event)| !self.seen(&(key.clone(), None), &event))
    }

    /// Follow the Hosts. `front` is what a person has in front of them here.
    pub fn update(&mut self, hosts: &[HostSnapshot], front: &Front, now: Instant) -> Change {
        self.marks.load();
        self.notices.load();
        let mut change = Change::default();
        let mut current = HashMap::new();
        let mut tell_host = Vec::new();
        for host in hosts {
            let id = &host.status.host;
            let link = host.status.link_generation;
            let (true, Some(list)) = (host.status.usable(), &host.terminals) else {
                // Out of reach: what was known stays known.
                let kept = self.known.iter().filter(|(subject, _)| subject.0.0 == *id);
                current.extend(kept.map(|(key, event)| (key.clone(), (None, event.clone()))));
                continue;
            };
            let news = !self.met.insert(id.clone());
            if offers(host) {
                self.noticing.insert(id.clone());
            } else {
                self.noticing.remove(id);
            }
            for info in list {
                let key = (id.clone(), info.terminal);
                if self.noticing.contains(id) {
                    for notice in &info.notices {
                        let mark = self.known_notice(&key, &notice.id);
                        if mark.done || mark.seen && !notice.seen {
                            tell_host.push(((key.clone(), notice.id, mark.done), link));
                        }
                        if notice.seen {
                            continue;
                        }
                        let subject = (key.clone(), Some(notice.id));
                        // Also one from before this window: each is announced once.
                        if !mark.told && !self.known.contains_key(&subject) {
                            self.waiting.insert(subject.clone(), now);
                        }
                        let what = What::Notice(Box::new(notice.clone()));
                        current.insert(subject, (Some(what), String::new()));
                    }
                    continue;
                }
                let Some((what, event)) = event(info, true) else {
                    continue;
                };
                let subject = (key, None);
                // For the user after all: that is news too.
                let was_quiet = self.quiet.remove(&subject.0);
                if news && (was_quiet || self.known.get(&subject) != Some(&event)) {
                    self.waiting.insert(subject.clone(), now);
                }
                if info.quiet {
                    self.waiting.remove(&subject);
                    self.quiet.insert(subject.0.clone());
                }
                current.insert(subject, (Some(what), event));
            }
            let find = |mark: &str| {
                let terminal = mark
                    .strip_prefix(id.as_str())
                    .and_then(|m| m.strip_prefix('/'));
                terminal.map(|t| list.iter().find(|info| info.terminal.to_string() == t))
            };
            let gone = |mark: &String| matches!(find(mark), Some(None));
            // A notice that the Host does not list any more is over, here too. A list without any, over
            // an older window, says nothing about them.
            if self.noticing.contains(id) {
                let mut over = HashSet::new();
                for (mark, it) in &self.notices.marks {
                    let Some(info) = find(mark) else { continue };
                    for notice in it.keys() {
                        let what = (mark.clone(), *notice);
                        if info.is_some_and(|it| it.notices.iter().any(|it| it.id == *notice)) {
                            self.missing.remove(&what);
                            continue;
                        }
                        let since = *self.missing.entry(what.clone()).or_insert(now);
                        if now.duration_since(since) >= OVER {
                            self.missing.remove(&what);
                            over.insert(what);
                        }
                    }
                }
                if !over.is_empty() {
                    self.notices.store(|marks| {
                        marks.retain(|mark, it| {
                            it.retain(|id, _| !over.contains(&(mark.clone(), *id)));
                            !it.is_empty()
                        });
                    });
                }
            }
            if self.marks.marks.keys().any(gone) {
                self.marks
                    .store(|marks| marks.retain(|mark, _| !gone(mark)));
            }
        }
        let shown = current
            .iter()
            .filter(|(subject, (_, event))| {
                front.shows(subject, event) && !self.seen(subject, event)
            })
            .map(|(subject, (_, event))| (subject.clone(), event.clone()))
            .collect::<Vec<_>>();
        if !shown.is_empty() {
            for ((key, notice), event) in &shown {
                match notice {
                    None => self.marks.store(|marks| {
                        let mark = marks.entry(name(key)).or_default();
                        mark.seen.clone_from(event);
                    }),
                    Some(id) => self.saw(key, *id, false),
                }
            }
            for ((key, notice), _) in shown {
                let (Some(id), Some(host)) =
                    (notice, hosts.iter().find(|it| it.status.host == key.0))
                else {
                    continue;
                };
                // One that is out of reach lists it again when it is back.
                if host.status.usable() {
                    tell_host.push(((key, id, false), host.status.link_generation));
                }
            }
        }
        for (what, link) in tell_host {
            let before = self.sent.get(&what);
            if before.is_none_or(|(over, at)| *over != link || now.duration_since(*at) >= AGAIN) {
                self.sent.insert(what.clone(), (link, now));
                change.saw.push(what);
            }
        }
        self.sent
            .retain(|_, (_, at)| now.duration_since(*at) < AGAIN);
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.retain(|subject, _| {
            let current = current.get(subject);
            current.is_some_and(|(_, event)| !self.seen(subject, event))
        });
        self.waiting = waiting;
        let ready = |since: &Instant| now.duration_since(*since) >= SETTLE;
        let due: Vec<_> = self.waiting.extract_if(|_, since| ready(since)).collect();
        for (subject, _) in due {
            // It waits on while its Host is out of reach.
            let (Some(what), event) = &current[&subject] else {
                self.waiting.insert(subject, now);
                continue;
            };
            // Under the lock: another window may be about to announce it too.
            let mine = match subject.1 {
                None => self.marks.store(|marks| {
                    let mark = marks.entry(name(&subject.0)).or_default();
                    let mine = mark.told != *event && mark.seen != *event;
                    mark.told.clone_from(event);
                    mine
                }),
                Some(id) => self.notices.store(|marks| {
                    let known = marks.entry(name(&subject.0)).or_default();
                    let known = known.entry(id).or_default();
                    let mine = !known.told && !known.seen;
                    known.told = true;
                    mine
                }),
            };
            if mine {
                self.announced.insert(subject.clone());
                change.tell.push((subject, what.clone()));
            }
        }
        for subject in std::mem::take(&mut self.announced) {
            let open = current.get(&subject).is_some_and(|(_, event)| {
                !self.seen(&subject, event) && self.told(&subject, event)
            });
            match open {
                true => drop(self.announced.insert(subject)),
                false => change.settled.push(subject),
            }
        }
        change.again = !self.waiting.is_empty();
        self.known = current
            .into_iter()
            .map(|(subject, (_, event))| (subject, event))
            .collect();
        change
    }
}

/// Whether this Host decides what the user hears.
fn offers(host: &HostSnapshot) -> bool {
    let offered = &host.status.daemon_capabilities;
    offered.iter().any(|it| it == cap::NOTICE)
}

/// Which file it is now. Each change replaces it; the time alone is too coarse for two changes
/// right after each other.
fn version(file: &Path) -> Option<Version> {
    let file = fs::File::open(file).ok()?;
    let number = ottiri_platform::files::identity(&file).ok()?.1;
    Some((file.metadata().ok()?.modified().ok()?, number))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ottiri_hostlink::{HostStatus, StatusKind};
    use serde_json::json;

    const LATER: Duration = Duration::from_secs(2);

    fn id(id: u8) -> Key {
        ("h".into(), Uuid::from_u128(id.into()))
    }

    fn host(online: bool, sessions: &[(u8, &str, u8)]) -> Vec<HostSnapshot> {
        let mut status = HostStatus::initial("h", "1", 0);
        if online {
            status.status = StatusKind::Connected;
        }
        let list = sessions.iter().map(|(terminal, state, turn)| {
            serde_json::from_value(json!({
                "terminal": id(*terminal).1, "meta": {}, "createdAtMs": 1, "pid": 1, "exitCode": null,
                "spec": {"agent": "claude", "cwd": "/", "shellMode": "claude"},
                "agentStatus": state, "statusAtMs": turn,
                "completionAttention": {"completionId": Uuid::from_u128((*turn).into()), "inputHandled": false},
            }))
            .unwrap()
        });
        vec![HostSnapshot {
            status,
            terminals: Some(list.collect()),
        }]
    }

    fn profile() -> PathBuf {
        let root = std::env::temp_dir().join(format!("ottiri-seen-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("xdg/config")).unwrap();
        root
    }

    #[test]
    fn news_is_told_once_by_one_window_and_settles_when_it_is_seen() {
        let root = profile();
        let (mut one, mut two) = (Attention::new(&root), Attention::new(&root));
        let start = Instant::now();
        let old = host(true, &[(1, "finished", 1), (2, "working", 0)]);
        assert_eq!(
            one.update(&old, &Front::Nothing, start),
            Change::default(),
            "no news"
        );
        two.update(&old, &Front::Nothing, start);
        assert!(one.unseen(&id(1), &old[0].terminals.as_ref().unwrap()[0], true));

        let done = host(true, &[(1, "finished", 1), (2, "finished", 2)]);
        assert!(one.update(&done, &Front::Nothing, start).again);
        two.update(&done, &Front::Nothing, start);
        let told = one.update(&done, &Front::Nothing, start + LATER);
        assert_eq!(told.tell, [((id(2), None), What::Finished)]);
        assert_eq!(
            two.update(&done, &Front::Nothing, start + LATER),
            Change::default()
        );
        assert_eq!(
            one.update(&done, &Front::Nothing, start + LATER),
            Change::default()
        );
        // The other window shows it.
        two.update(&done, &Front::Session(id(2)), start + LATER);
        assert_eq!(
            one.update(&done, &Front::Nothing, start + LATER).settled,
            [(id(2), None)]
        );
        assert!(!one.unseen(&id(2), &done[0].terminals.as_ref().unwrap()[1], true));
        // The next turn is news again, also after a restart of the window.
        let next = host(true, &[(2, "needs-you", 3)]);
        assert!(one.update(&next, &Front::Nothing, start + LATER).again);
        assert!(Attention::new(&root).unseen(
            &id(2),
            &next[0].terminals.as_ref().unwrap()[0],
            true
        ));
        assert_eq!(
            one.marks.marks.len(),
            1,
            "the mark of the ended session is gone"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn short_states_and_watched_sessions_are_not_told() {
        let root = profile();
        let mut window = Attention::new(&root);
        let start = Instant::now();
        let at = |state, turn| host(true, &[(1, state, turn)]);
        window.update(&at("working", 0), &Front::Nothing, start);
        assert!(
            window
                .update(&at("needs-you", 1), &Front::Nothing, start)
                .again
        );
        assert_eq!(
            window.update(&at("working", 2), &Front::Nothing, start + LATER),
            Change::default()
        );
        assert_eq!(
            window.update(&at("finished", 3), &Front::Session(id(1)), start + LATER),
            Change::default()
        );
        assert_eq!(
            window.update(&at("finished", 3), &Front::Nothing, start + 2 * LATER),
            Change::default()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_happened_while_the_host_was_away_is_told_after_it_returns() {
        let root = profile();
        let mut window = Attention::new(&root);
        let start = Instant::now();
        window.update(&host(true, &[(1, "finished", 1)]), &Front::Nothing, start);
        window.update(&host(false, &[(1, "finished", 1)]), &Front::Nothing, start);
        let back = host(true, &[(1, "finished", 1)]);
        assert_eq!(
            window.update(&back, &Front::Nothing, start),
            Change::default(),
            "nothing new"
        );
        window.update(&host(false, &[]), &Front::Nothing, start);
        let news = host(true, &[(1, "needs-you", 2)]);
        assert!(window.update(&news, &Front::Nothing, start).again);
        // It goes away before it was told, and comes back.
        assert!(
            window
                .update(&host(false, &[]), &Front::Nothing, start + LATER)
                .again
        );
        let told = window.update(&news, &Front::Nothing, start + 3 * LATER);
        assert_eq!(told.tell, [((id(1), None), What::Asks)]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_its_project_manager_hears_is_told_only_once_it_is_for_the_user() {
        let root = profile();
        let mut window = Attention::new(&root);
        let start = Instant::now();
        let at = |state, turn, quiet| {
            let mut hosts = host(true, &[(1, state, turn)]);
            hosts[0].terminals.as_mut().unwrap()[0].quiet = quiet;
            hosts
        };
        window.update(&at("working", 0, false), &Front::Nothing, start);
        let none = Change::default();
        assert_eq!(
            window.update(&at("finished", 1, true), &Front::Nothing, start),
            none
        );
        let later = start + LATER;
        assert_eq!(
            window.update(&at("finished", 1, true), &Front::Nothing, later),
            none
        );
        let same = at("finished", 1, false);
        assert!(window.update(&same, &Front::Nothing, later).again);
        let told = window.update(&same, &Front::Nothing, later + LATER);
        assert_eq!(told.tell, [((id(1), None), What::Finished)]);
        fs::remove_dir_all(root).unwrap();
    }

    /// A Host that says itself what the user hears: a session with these notices, and whether they
    /// were seen. Its status alone announces nothing.
    fn saying(link: u64, notices: &[(u128, &str, bool)]) -> Vec<HostSnapshot> {
        let mut hosts = host(true, &[(1, "finished", 9)]);
        hosts[0].status.daemon_capabilities = vec![cap::NOTICE.into()];
        hosts[0].status.link_generation = link;
        let list = notices.iter().map(|(id, kind, seen)| {
            let id = Uuid::from_u128(*id);
            serde_json::from_value(json!({"id": id, "kind": kind, "at": 1, "seen": seen})).unwrap()
        });
        hosts[0].terminals.as_mut().unwrap()[0].notices = list.collect();
        hosts
    }

    fn ids(list: &[(Subject, What)]) -> Vec<u128> {
        let id = |(subject, _): &(Subject, What)| subject.1.unwrap().as_u128();
        list.iter().map(id).collect()
    }

    #[test]
    fn a_notice_is_told_once_and_goes_when_it_was_seen_anywhere() {
        let root = profile();
        let (mut one, mut two) = (Attention::new(&root), Attention::new(&root));
        let start = Instant::now();
        let info = |hosts: &[HostSnapshot]| hosts[0].terminals.as_ref().unwrap()[0].clone();
        assert_eq!(
            one.update(&saying(1, &[]), &Front::Nothing, start),
            Change::default()
        );
        two.update(&saying(1, &[]), &Front::Nothing, start);
        let both = saying(1, &[(5, "needed", false), (6, "finished", false)]);
        for window in [&mut one, &mut two] {
            assert!(window.update(&both, &Front::Nothing, start).again);
        }
        let mut told = ids(&one.update(&both, &Front::Nothing, start + LATER).tell);
        told.sort();
        assert_eq!(told, [5, 6]);
        assert_eq!(
            two.update(&both, &Front::Nothing, start + LATER),
            Change::default()
        );
        assert!(one.unseen(&id(1), &info(&both), true));
        // On another device.
        let seen = saying(1, &[(5, "needed", false), (6, "finished", true)]);
        let change = one.update(&seen, &Front::Nothing, start + LATER);
        assert_eq!(change.settled, [(id(1), Some(Uuid::from_u128(6)))]);
        assert!(change.saw.is_empty() && !one.unseen(&id(1), &info(&seen), true));
        // A window that is opened later does not repeat it, and tells what it has not told.
        let mut third = Attention::new(&root);
        let more = saying(1, &[(5, "needed", false), (7, "no-news", false)]);
        third.update(&more, &Front::Nothing, start);
        assert_eq!(
            ids(&third.update(&more, &Front::Nothing, start + LATER).tell),
            [7]
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// The page Agent access shows one request of a session, and nothing else of it.
    #[test]
    fn a_page_about_one_request_says_nothing_about_the_others() {
        let root = profile();
        let mut window = Attention::new(&root);
        let (both, start) = (
            saying(1, &[(5, "access", false), (6, "finished", false)]),
            Instant::now(),
        );
        let five = Uuid::from_u128(5);
        let mut saw = |session| {
            let front = Front::Request(id(session), five);
            window.update(&both, &front, start).saw
        };
        assert_eq!(saw(2), []);
        assert_eq!(saw(1), [(id(1), five, false)]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_host_learns_what_was_seen_here_also_later() {
        let root = profile();
        let mut window = Attention::new(&root);
        let start = Instant::now();
        let listed = |link| saying(link, &[(5, "needed", false)]);
        let five = Uuid::from_u128(5);
        // Seen while the Host is away: it learns that over the next connection, and nothing is told.
        window.update(&listed(1), &Front::Nothing, start);
        let mut away = listed(1);
        away[0].status.status = StatusKind::Offline;
        assert!(
            window
                .update(&away, &Front::Session(id(1)), start)
                .saw
                .is_empty()
        );
        drop(window);
        let mut window = Attention::new(&root);
        let change = window.update(&listed(2), &Front::Nothing, start + LATER);
        assert_eq!(change.saw, [(id(1), five, false)]);
        assert!(change.tell.is_empty() && !change.again);
        // Over an older window the Host lists none, and an older Desktop writes its marks: it waits.
        let mut older = saying(2, &[]);
        older[0].status.daemon_capabilities.clear();
        window.update(&older, &Front::Nothing, start + LATER);
        fs::write(root.join(FILE), "{}").unwrap();
        assert!(window.known_notice(&id(1), &five).seen);
        // Once for each connection, and again when the Host still has it as new after a while.
        assert!(
            window
                .update(&listed(2), &Front::Nothing, start + 2 * LATER)
                .saw
                .is_empty()
        );
        assert_eq!(
            window
                .update(&listed(3), &Front::Nothing, start + 2 * LATER)
                .saw
                .len(),
            1
        );
        let much_later = start + 3 * LATER + AGAIN;
        assert_eq!(
            window
                .update(&listed(3), &Front::Nothing, much_later)
                .saw
                .len(),
            1
        );
        // "Done" goes out although it was seen before.
        window.saw(&id(1), five, true);
        let seen = saying(3, &[(5, "needed", true)]);
        assert_eq!(
            window.update(&seen, &Front::Nothing, much_later).saw,
            [(id(1), five, true)]
        );
        // Another window has an older list, without it: the mark is not its to remove.
        let mut other = Attention::new(&root);
        other.update(&saying(3, &[]), &Front::Nothing, much_later);
        let change = window.update(
            &saying(4, &[(5, "needed", false)]),
            &Front::Nothing,
            much_later,
        );
        assert_eq!(change.saw, [(id(1), five, true)]);
        assert!(change.tell.is_empty() && !change.again);
        // The Host does not list it any more: after a while nothing is left of it here.
        window.update(&saying(4, &[]), &Front::Nothing, much_later);
        window.update(&saying(4, &[]), &Front::Nothing, much_later + OVER);
        assert!(window.notices.marks.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
