//! Which sessions finished or ask and were not looked at yet, and when to say so outside the
//! window. The marks belong to the profile: every window shows the same ones, and each event
//! is announced by one window only.
use crate::access;
use ottiri_hostlink::HostSnapshot;
use ottiri_protocol::msg::{AgentStatus, TerminalInfo};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

/// An agent that goes on by itself right after a turn, and a prompt that is answered at once,
/// are not worth an interruption.
pub const SETTLE: Duration = Duration::from_millis(1500);
const FILE: &str = "xdg/config/seen.json";

type Key = (String, Uuid);
type Version = (SystemTime, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Finished,
    Asks,
    /// It asks for a Link or for Control.
    Access,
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
        return Some((What::Access, format!("access {}", request.id)));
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

type Marks = BTreeMap<String, Mark>;

fn name((host, id): &Key) -> String {
    format!("{host}/{id}")
}

#[derive(Debug, Default, PartialEq)]
pub struct Change {
    /// To announce now.
    pub tell: Vec<(Key, What)>,
    /// Announced before, and settled since.
    pub settled: Vec<Key>,
    /// Something is waiting for [`SETTLE`]: ask again after it.
    pub again: bool,
}

pub struct Attention {
    file: PathBuf,
    read: Option<Version>,
    marks: Marks,
    /// Hosts whose sessions this window has listed. What was there at that moment is no news.
    met: HashSet<String>,
    /// The last event of each session.
    known: HashMap<Key, String>,
    waiting: HashMap<Key, Instant>,
    /// Those whose last event was for their project manager.
    quiet: HashSet<Key>,
    announced: HashSet<Key>,
}

impl Attention {
    pub fn new(root: &Path) -> Self {
        let mut new = Self {
            file: root.join(FILE),
            read: None,
            marks: Marks::new(),
            met: HashSet::new(),
            known: HashMap::new(),
            waiting: HashMap::new(),
            quiet: HashSet::new(),
            announced: HashSet::new(),
        };
        new.load();
        new
    }

    /// Call `changed` when another window changed the marks.
    pub fn watch(root: &Path, changed: impl Fn() + Send + 'static) {
        let file = root.join(FILE);
        std::thread::spawn(move || {
            let mut before = version(&file);
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let now = version(&file);
                if now != before {
                    before = now;
                    changed();
                }
            }
        });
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
    fn store<T>(&mut self, change: impl FnOnce(&mut Marks) -> T) -> T {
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

    pub fn unseen(&self, key: &Key, info: &TerminalInfo, online: bool) -> bool {
        event(info, online).is_some_and(|(_, event)| {
            self.marks
                .get(&name(key))
                .is_none_or(|mark| mark.seen != event)
        })
    }

    /// Follow the Hosts. `looking` is the session a person has in front of them here.
    pub fn update(
        &mut self,
        hosts: &[HostSnapshot],
        looking: Option<&Key>,
        now: Instant,
    ) -> Change {
        self.load();
        let mut change = Change::default();
        let mut current = HashMap::new();
        for host in hosts {
            let id = &host.status.host;
            let (true, Some(list)) = (host.status.usable(), &host.terminals) else {
                // Out of reach: what was known stays known.
                let kept = self.known.iter().filter(|(key, _)| key.0 == *id);
                current.extend(kept.map(|(key, event)| (key.clone(), (None, event.clone()))));
                continue;
            };
            let news = !self.met.insert(id.clone());
            for info in list {
                let Some((what, event)) = event(info, true) else {
                    continue;
                };
                let key = (id.clone(), info.terminal);
                // For the user after all: that is news too.
                let was_quiet = self.quiet.remove(&key);
                if news && (was_quiet || self.known.get(&key) != Some(&event)) {
                    self.waiting.insert(key.clone(), now);
                }
                if info.quiet {
                    self.waiting.remove(&key);
                    self.quiet.insert(key.clone());
                }
                current.insert(key, (Some(what), event));
            }
            let gone = |mark: &String| {
                let terminal = mark
                    .strip_prefix(id.as_str())
                    .and_then(|m| m.strip_prefix('/'));
                terminal.is_some_and(|t| !list.iter().any(|info| info.terminal.to_string() == t))
            };
            if self.marks.keys().any(gone) {
                self.store(|marks| marks.retain(|mark, _| !gone(mark)));
            }
        }
        if let Some((key, (_, event))) = looking.and_then(|key| current.get_key_value(key))
            && self
                .marks
                .get(&name(key))
                .is_none_or(|mark| mark.seen != *event)
        {
            self.store(|marks| marks.entry(name(key)).or_default().seen = event.clone());
        }
        let seen = |marks: &Marks, key: &Key, event: &String| {
            marks
                .get(&name(key))
                .is_some_and(|mark| mark.seen == *event)
        };
        self.waiting.retain(|key, _| {
            let Some((_, event)) = current.get(key) else {
                return false;
            };
            !seen(&self.marks, key, event)
        });
        let ready = |since: &Instant| now.duration_since(*since) >= SETTLE;
        let due: Vec<_> = self.waiting.extract_if(|_, since| ready(since)).collect();
        for (key, _) in due {
            // It waits on while its Host is out of reach.
            let (Some(what), event) = &current[&key] else {
                self.waiting.insert(key, now);
                continue;
            };
            let mine = self.store(|marks| {
                let mark = marks.entry(name(&key)).or_default();
                let mine = mark.told != *event && mark.seen != *event;
                mark.told.clone_from(event);
                mine
            });
            if mine {
                self.announced.insert(key.clone());
                change.tell.push((key, *what));
            }
        }
        let told = std::mem::take(&mut self.announced);
        for key in told {
            let open = current.get(&key).is_some_and(|(_, event)| {
                !seen(&self.marks, &key, event)
                    && self
                        .marks
                        .get(&name(&key))
                        .is_some_and(|mark| mark.told == *event)
            });
            match open {
                true => drop(self.announced.insert(key)),
                false => change.settled.push(key),
            }
        }
        change.again = !self.waiting.is_empty();
        self.known = current
            .into_iter()
            .map(|(key, (_, event))| (key, event))
            .collect();
        change
    }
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
        assert_eq!(one.update(&old, None, start), Change::default(), "no news");
        two.update(&old, None, start);
        assert!(one.unseen(&id(1), &old[0].terminals.as_ref().unwrap()[0], true));

        let done = host(true, &[(1, "finished", 1), (2, "finished", 2)]);
        assert!(one.update(&done, None, start).again);
        two.update(&done, None, start);
        let told = one.update(&done, None, start + LATER);
        assert_eq!(told.tell, [(id(2), What::Finished)]);
        assert_eq!(two.update(&done, None, start + LATER), Change::default());
        assert_eq!(one.update(&done, None, start + LATER), Change::default());
        // The other window shows it.
        two.update(&done, Some(&id(2)), start + LATER);
        assert_eq!(one.update(&done, None, start + LATER).settled, [id(2)]);
        assert!(!one.unseen(&id(2), &done[0].terminals.as_ref().unwrap()[1], true));
        // The next turn is news again, also after a restart of the window.
        let next = host(true, &[(2, "needs-you", 3)]);
        assert!(one.update(&next, None, start + LATER).again);
        assert!(Attention::new(&root).unseen(
            &id(2),
            &next[0].terminals.as_ref().unwrap()[0],
            true
        ));
        assert_eq!(one.marks.len(), 1, "the mark of the ended session is gone");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn short_states_and_watched_sessions_are_not_told() {
        let root = profile();
        let mut window = Attention::new(&root);
        let start = Instant::now();
        let at = |state, turn| host(true, &[(1, state, turn)]);
        window.update(&at("working", 0), None, start);
        assert!(window.update(&at("needs-you", 1), None, start).again);
        assert_eq!(
            window.update(&at("working", 2), None, start + LATER),
            Change::default()
        );
        assert_eq!(
            window.update(&at("finished", 3), Some(&id(1)), start + LATER),
            Change::default()
        );
        assert_eq!(
            window.update(&at("finished", 3), None, start + 2 * LATER),
            Change::default()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_happened_while_the_host_was_away_is_told_after_it_returns() {
        let root = profile();
        let mut window = Attention::new(&root);
        let start = Instant::now();
        window.update(&host(true, &[(1, "finished", 1)]), None, start);
        window.update(&host(false, &[(1, "finished", 1)]), None, start);
        let back = host(true, &[(1, "finished", 1)]);
        assert_eq!(
            window.update(&back, None, start),
            Change::default(),
            "nothing new"
        );
        window.update(&host(false, &[]), None, start);
        let news = host(true, &[(1, "needs-you", 2)]);
        assert!(window.update(&news, None, start).again);
        // It goes away before it was told, and comes back.
        assert!(window.update(&host(false, &[]), None, start + LATER).again);
        let told = window.update(&news, None, start + 3 * LATER);
        assert_eq!(told.tell, [(id(1), What::Asks)]);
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
        window.update(&at("working", 0, false), None, start);
        let none = Change::default();
        assert_eq!(window.update(&at("finished", 1, true), None, start), none);
        let later = start + LATER;
        assert_eq!(window.update(&at("finished", 1, true), None, later), none);
        let same = at("finished", 1, false);
        assert!(window.update(&same, None, later).again);
        let told = window.update(&same, None, later + LATER);
        assert_eq!(told.tell, [(id(1), What::Finished)]);
        fs::remove_dir_all(root).unwrap();
    }
}
