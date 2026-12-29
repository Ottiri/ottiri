//! What is kept of every session's Conversation: the view, the draft and the open replies. All
//! windows of a profile share one file. Each writes only what it changed itself, field by field
//! and reply by reply, and leaves alone what it cannot read.
use crate::{
    conversation::{Reply, Stand, Talk, seconds},
    saved,
    workspace::Key,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const FILE: &str = "conversations.json";
/// Sessions kept in the file, and how large one draft may be there.
const KEPT: usize = 200;
pub const LARGE: usize = 256 * 1024;
/// How large the file may become, and how much of one is read.
const WRITTEN: usize = 32 * 1024 * 1024;
const READ: u64 = 64 * 1024 * 1024;

fn key(entry: &Value) -> Option<Key> {
    let terminal = Uuid::parse_str(entry["terminal"].as_str()?).ok()?;
    Some((entry["host"].as_str()?.to_owned(), terminal))
}

fn id(reply: &Value) -> Option<Uuid> {
    Uuid::parse_str(reply["id"].as_str()?).ok()
}

fn replies(entry: &Value) -> impl Iterator<Item = &Value> {
    entry["replies"].as_array().into_iter().flatten()
}

/// What can be read of an entry. A later version may write more.
fn talk(entry: &Value) -> Talk {
    let known = |reply: &Value| serde_json::from_value(reply.clone()).ok();
    Talk {
        chosen: entry["chosen"].as_bool().unwrap_or_default(),
        draft: entry["draft"].as_str().unwrap_or_default().to_owned(),
        replies: replies(entry).filter_map(known).collect(),
        why: String::new(),
    }
}

/// Whether there is nothing to write about a session. A draft that is too large is not written,
/// and a reply that another window settled is not in the file any more.
fn same(mine: Option<&Talk>, base: Option<&Talk>) -> bool {
    let (Some(mine), Some(base)) = (mine, base) else {
        return mine.is_none() && base.is_none();
    };
    let replies = mine.replies.iter().filter(|reply| !reply.gone);
    mine.chosen == base.chosen
        && (mine.draft == base.draft || mine.draft.len() > LARGE)
        && replies.clone().count() == base.replies.len()
        && replies
            .zip(&base.replies)
            .all(|(mine, base)| mine.same(base))
}

fn find(talk: &Talk, id: Uuid) -> Option<&Reply> {
    talk.replies.iter().find(|reply| reply.id == id)
}

#[derive(Default)]
pub struct Talks {
    root: PathBuf,
    known: HashMap<Key, Talk>,
    /// `known` as it was when it was read or written last. The difference is what this window
    /// changed.
    base: HashMap<Key, Talk>,
    /// Sessions whose draft in the file was written by this window.
    own: HashSet<Key>,
}

impl Talks {
    pub fn load(root: &Path) -> Self {
        let read = saved::lock(root, FILE).and_then(|_lock| saved::entries(root, FILE, READ));
        let entries = read.unwrap_or_else(|error| {
            eprintln!("Drafts are not read: {error}");
            None
        });
        let mut known = HashMap::new();
        for entry in entries.iter().flatten() {
            let Some(key) = key(entry) else { continue };
            let mut talk = talk(entry);
            for reply in &mut talk.replies {
                reply.others = true;
                // Its window closed before the answer came, or still waits for it.
                if reply.stand == Stand::Sending {
                    (reply.stand, reply.early) = (Stand::Unsure, true);
                }
            }
            known.insert(key, talk);
        }
        Self {
            root: root.to_owned(),
            base: known.clone(),
            known,
            own: HashSet::new(),
        }
    }

    pub fn get(&self, key: &Key) -> Option<&Talk> {
        self.known.get(key)
    }

    /// To change its view or draft. `save` writes it.
    pub fn edit(&mut self, key: &Key) -> &mut Talk {
        self.known.entry(key.clone()).or_default()
    }

    /// Change what is known, in step with the other windows: of a reply that comes back, only
    /// the first one gets the text. `false`: there is nothing to change, and nothing was
    /// written.
    pub fn change(&mut self, key: &Key, change: impl Fn(&mut Talk)) -> bool {
        let Some(now) = self.known.get(key) else {
            return false;
        };
        let mut next = now.clone();
        change(&mut next);
        if next == *now {
            return false;
        }
        // What only this window has to know.
        if same(Some(&next), Some(now)) && next.draft == now.draft && next.why == now.why {
            self.known.insert(key.clone(), next);
            return false;
        }
        let written = self.write(|talks, _| {
            if let Some(talk) = talks.known.get_mut(key) {
                change(talk);
            }
        });
        if let Err(error) = written {
            eprintln!("Drafts are not saved: {error}");
        }
        true
    }

    pub fn waiting(&self) -> Vec<(Key, Vec<Uuid>)> {
        let asks = self
            .known
            .iter()
            .map(|(key, talk)| (key.clone(), talk.asks()));
        asks.filter(|(_, ids)| !ids.is_empty()).collect()
    }

    /// Sessions that ended are forgotten; `now` gives a Host's new id.
    pub fn tidy(&mut self, gone: impl Fn(&Key) -> bool, now: impl Fn(&str) -> Option<String>) {
        let keys: Vec<_> = self.known.keys().cloned().collect();
        for key in keys {
            if let Some(host) = now(&key.0).filter(|host| *host != key.0) {
                let old = self.known.remove(&key).unwrap_or_default();
                let new = self.known.entry((host, key.1)).or_default();
                new.chosen |= old.chosen;
                if new.draft.trim().is_empty() {
                    new.draft = old.draft;
                } else if !new.draft.contains(old.draft.trim()) {
                    new.draft = format!("{}\n\n{}", new.draft.trim_end(), old.draft);
                }
                for reply in old.replies {
                    if find(new, reply.id).is_none() {
                        new.replies.push(reply);
                    }
                }
            } else if gone(&key) {
                self.known.remove(&key);
            }
        }
    }

    fn changed(&self) -> Vec<Key> {
        let mut keys: Vec<_> = self.known.keys().chain(self.base.keys()).cloned().collect();
        keys.sort();
        keys.dedup();
        keys.retain(|key| !same(self.known.get(key), self.base.get(key)));
        keys
    }

    /// Write what changed here.
    pub fn save(&mut self) -> io::Result<()> {
        if self.changed().is_empty() {
            return Ok(());
        }
        self.write(|_, _| {})
    }

    /// The window goes. What it wrote is lost with it where the file has got another draft since:
    /// that text is kept as a message that was not sent.
    pub fn close(&mut self) -> io::Result<()> {
        if self.own.is_empty() {
            return self.save();
        }
        self.write(|talks, entries| {
            for entry in entries {
                let Some(key) = key(entry).filter(|key| talks.own.contains(key)) else {
                    continue;
                };
                let theirs = talk(entry).draft;
                let (Some(mine), Some(base)) = (talks.known.get_mut(&key), talks.base.get(&key))
                else {
                    continue;
                };
                let text = mine.draft.trim();
                let kept = theirs.contains(text) || mine.draft != base.draft;
                if !kept && !theirs.trim().is_empty() {
                    mine.replies.push(Reply::left(text.to_owned()));
                }
            }
        })
    }

    /// Take over what the other windows did, `change` this one, and write the difference.
    fn write(&mut self, change: impl FnOnce(&mut Self, &[Value])) -> io::Result<()> {
        let read = saved::lock(&self.root, FILE)
            .and_then(|lock| Ok((lock, saved::entries(&self.root, FILE, READ)?)));
        let (_lock, entries) = match read {
            Ok(read) => read,
            Err(error) => {
                change(self, &[]);
                return Err(error);
            }
        };
        let mut entries = entries.unwrap_or_else(|| {
            // The file is gone. All that is known here is new to the next one.
            self.base.clear();
            Vec::new()
        });
        for entry in &entries {
            if let Some(key) = key(entry) {
                self.take(&key, entry);
            }
        }
        let listed: Vec<_> = entries.iter().filter_map(key).collect();
        let lost = self.base.keys().filter(|key| !listed.contains(key));
        for key in lost.cloned().collect::<Vec<_>>() {
            self.take(&key, &Value::Null);
        }
        change(self, &entries);

        let changed = self.changed();
        if changed.is_empty() {
            return Ok(());
        }
        for key in &changed {
            let at = entries
                .iter()
                .position(|entry| self::key(entry).as_ref() == Some(key));
            let old = at.map(|at| entries.swap_remove(at));
            entries.extend(self.entry(key, old));
        }
        // What was sent and is not settled goes last.
        entries.sort_by_key(|entry| {
            let open = replies(entry).next().is_some();
            std::cmp::Reverse((open, entry["at"].as_u64()))
        });
        entries.truncate(KEPT);
        let mut text = String::from("[");
        for entry in entries {
            let entry = entry.to_string();
            if text.len() + entry.len() > WRITTEN {
                break;
            }
            if text.len() > 1 {
                text.push(',');
            }
            text += &entry;
        }
        text.push(']');
        saved::replace(&self.root, FILE, text.as_bytes())?;
        for key in changed {
            let Some(talk) = self.known.get(&key) else {
                self.base.remove(&key);
                self.own.remove(&key);
                continue;
            };
            let mut now = talk.clone();
            now.replies.retain(|reply| !reply.gone);
            let base = self.base.remove(&key).unwrap_or_default();
            if now.draft.len() > LARGE {
                // The file still has the one before.
                now.draft = base.draft;
            } else if now.draft != base.draft {
                self.own.insert(key.clone());
            }
            self.base.insert(key, now);
        }
        Ok(())
    }

    /// Another window settled a reply that is known here: it is not in the file any more, or was
    /// given back. How a reply goes on otherwise comes from its Host, and so does what became of
    /// one that waited here. The other drafts stay in their windows.
    fn take(&mut self, key: &Key, entry: &Value) {
        let Some(mine) = self.known.get_mut(key) else {
            return;
        };
        let there: Vec<_> = replies(entry).filter_map(id).collect();
        for reply in &mut mine.replies {
            // With a Host's new id its session has another entry.
            reply.gone &= !there.contains(&reply.id);
        }
        let Some(base) = self.base.get_mut(key) else {
            return;
        };
        mine.replies.retain_mut(|reply| {
            if there.contains(&reply.id) || find(base, reply.id).is_none() {
                return true;
            }
            reply.gone = reply.stand == Stand::Sending || reply.stand.open();
            reply.gone
        });
        base.replies.retain(|reply| there.contains(&reply.id));
        for theirs in talk(entry).replies {
            if matches!(theirs.stand, Stand::Returned(_)) {
                for talk in [&mut *mine, &mut *base] {
                    let known = talk.replies.iter_mut().find(|reply| reply.id == theirs.id);
                    if let Some(reply) = known {
                        reply.stand = theirs.stand.clone();
                    }
                }
            }
        }
    }

    /// The entry of `key` with what changed here. `None`: nothing is left to keep.
    fn entry(&self, key: &Key, old: Option<Value>) -> Option<Value> {
        let mine = self.known.get(key)?;
        let none = Talk::default();
        let base = self.base.get(key).unwrap_or(&none);
        let old = old.unwrap_or_default();
        let theirs = talk(&old);
        let mut raw: Vec<Value> = replies(&old).cloned().collect();
        let mut entry = match old {
            Value::Object(entry) => entry,
            _ => Map::new(),
        };
        entry.insert("host".into(), json!(key.0));
        entry.insert("terminal".into(), json!(key.1));
        entry.insert("at".into(), json!(seconds()));
        if mine.chosen != base.chosen {
            entry.insert("chosen".into(), json!(mine.chosen));
        }
        // One that was sent or removed here is not the one that was written elsewhere since.
        let other = mine.draft.is_empty() && theirs.draft != base.draft;
        if mine.draft != base.draft && mine.draft.len() <= LARGE && !other {
            entry.insert("draft".into(), json!(mine.draft));
        }
        raw.retain(|reply| {
            let dropped = |id| find(base, id).is_some() && find(mine, id).is_none();
            !id(reply).is_some_and(dropped)
        });
        for reply in &mine.replies {
            if reply.gone || find(base, reply.id).is_some_and(|base| base.same(reply)) {
                continue;
            }
            let Ok(Value::Object(new)) = serde_json::to_value(reply) else {
                continue;
            };
            match raw.iter_mut().find(|raw| id(raw) == Some(reply.id)) {
                Some(Value::Object(raw)) => raw.extend(new),
                _ => raw.push(Value::Object(new)),
            }
        }
        let empty = |name: &str| {
            entry
                .get(name)
                .is_none_or(|it| *it == json!("") || *it == json!(false))
        };
        if raw.is_empty() && empty("chosen") && empty("draft") {
            return None;
        }
        entry.insert("replies".into(), Value::Array(raw));
        Some(Value::Object(entry))
    }
}

#[cfg(test)]
#[path = "talks_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Thread;
    use ottiri_hostlink::{HostError, HostErrorCode};
    use ottiri_protocol::msg::{ReplyState, ReturnReason};
    use std::{fs, os::unix::fs::PermissionsExt};

    struct Root(PathBuf);
    impl Root {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("ottiri-talks-{}", Uuid::new_v4()));
            fs::create_dir_all(root.join("xdg/config")).unwrap();
            Self(root)
        }
        fn load(&self) -> Talks {
            Talks::load(&self.0)
        }
        fn file(&self) -> PathBuf {
            self.0.join("xdg/config").join(FILE)
        }
        fn write(&self, value: &Value) {
            fs::write(self.file(), value.to_string()).unwrap();
        }
        fn read(&self) -> Vec<Value> {
            serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
        }
        /// Changes with each write: the file is replaced.
        fn written(&self) -> std::time::SystemTime {
            fs::metadata(self.file()).unwrap().modified().unwrap()
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn at(n: u128) -> Key {
        ("local".to_owned(), Uuid::from_u128(n))
    }
    fn send(talks: &mut Talks, key: &Key, text: &str) -> Uuid {
        talks.edit(key).draft = text.into();
        let id = talks.edit(key).send(&Thread::default()).unwrap().0;
        talks.save().unwrap();
        id
    }
    /// Time goes by, and the window that sent what waits in `key` does nothing.
    fn late(talks: &mut Talks, key: &Key) {
        for reply in &mut talks.edit(key).replies {
            reply.heard = Some(1);
        }
    }
    fn back(id: Uuid) -> impl Fn(&mut Talk) {
        let reason = ReturnReason::Expired;
        move |talk| {
            talk.now(id, ReplyState::Returned { reason });
        }
    }

    #[test]
    fn drafts_belong_to_their_session_and_survive_a_restart() {
        let root = Root::new();
        let mut one = root.load();
        let mut two = root.load();
        one.edit(&at(1)).draft = "for one".into();
        one.edit(&at(1)).chosen = true;
        let id = send(&mut one, &at(3), "on its way");
        // Another window writes only what it changed.
        two.edit(&at(2)).draft = "for two".into();
        two.save().unwrap();
        let mut again = root.load();
        assert_eq!(again.get(&at(1)).unwrap().draft, "for one");
        assert!(again.get(&at(1)).unwrap().chosen);
        assert_eq!(again.get(&at(2)).unwrap().draft, "for two");
        // It may have arrived: the Host is asked.
        assert_eq!(again.waiting(), [(at(3), vec![id])]);
        let mode = fs::metadata(root.file()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        again.tidy(|key| *key == at(2), |_| None);
        again.save().unwrap();
        let last = root.load();
        assert!(last.known.len() == 2 && last.get(&at(2)).is_none());
    }

    #[test]
    fn a_host_with_a_new_id_keeps_every_draft() {
        let root = Root::new();
        let mut talks = root.load();
        let new = ("ring".to_owned(), at(1).1);
        let id = send(&mut talks, &at(1), "sent");
        talks.edit(&at(1)).draft = "old words".into();
        talks.edit(&at(1)).chosen = true;
        talks.edit(&new).draft = "new words".into();
        talks.edit(&at(2)).draft = "alone".into();
        talks.save().unwrap();
        talks.tidy(|_| false, |_| Some("ring".into()));
        talks.save().unwrap();
        let again = root.load();
        let talk = again.get(&new).unwrap();
        assert_eq!(talk.draft, "new words\n\nold words");
        assert!(talk.chosen && talk.replies[0].id == id);
        assert_eq!(again.get(&("ring".into(), at(2).1)).unwrap().draft, "alone");
        assert_eq!(again.known.len(), 2);
    }

    #[test]
    fn two_windows_do_not_undo_each_other() {
        let root = Root::new();
        let mut one = root.load();
        let first = send(&mut one, &at(1), "first");
        let mut two = root.load();
        two.edit(&at(1)).draft = "written in two".into();
        two.save().unwrap();
        // The Host's answers to one window leave the other one's draft alone.
        assert!(one.change(&at(1), |talk| talk.now(first, ReplyState::Queued)));
        let second = send(&mut one, &at(1), "second");
        one.edit(&at(1)).chosen = true;
        one.save().unwrap();
        two.edit(&at(1)).draft = "written in two, and more".into();
        two.save().unwrap();
        let now = root.load();
        let talk = now.get(&at(1)).unwrap();
        assert_eq!(talk.draft, "written in two, and more");
        assert!(talk.chosen);
        let ids: Vec<_> = talk.replies.iter().map(|reply| reply.id).collect();
        assert_eq!(ids, [first, second]);
        assert_eq!(talk.replies[0].stand, Stand::Queued);

        // Both read one draft. One goes on with it, and the other sends it as it was.
        one.edit(&at(2)).draft = "begun".into();
        one.save().unwrap();
        let mut two = root.load();
        two.edit(&at(2)).draft = "begun, and more".into();
        two.save().unwrap();
        send(&mut one, &at(2), "begun");
        assert_eq!(root.load().get(&at(2)).unwrap().draft, "begun, and more");
    }

    #[test]
    fn what_comes_back_is_the_draft_of_one_window() {
        let root = Root::new();
        let mut one = root.load();
        let id = send(&mut one, &at(1), "come back");
        one.change(&at(1), |talk| talk.now(id, ReplyState::Queued));
        let mut two = root.load();
        assert_eq!(two.waiting(), [(at(1), vec![id])]);
        // Both ask the Host, and both hear that it was not typed.
        assert!(
            !two.change(&at(1), back(id)),
            "the window that sent it comes first"
        );
        assert!(one.change(&at(1), back(id)));
        late(&mut two, &at(1));
        assert!(two.change(&at(1), back(id)));
        assert_eq!(one.get(&at(1)).unwrap().draft, "come back");
        let other = two.get(&at(1)).unwrap();
        assert!(other.draft.is_empty() && other.replies.is_empty());
        assert!(other.why.contains("Another window has the text"));
        two.save().unwrap();
        assert_eq!(root.load().get(&at(1)).unwrap().draft, "come back");

        // With newer words in the way it waits below, and only one window can use it.
        let id = send(&mut one, &at(2), "again");
        one.change(&at(2), |talk| talk.now(id, ReplyState::Queued));
        one.edit(&at(2)).draft = "newer".into();
        one.save().unwrap();
        let mut two = root.load();
        two.edit(&at(2)).draft.clear();
        one.change(&at(2), back(id));
        late(&mut two, &at(2));
        two.change(&at(2), back(id));
        assert!(two.get(&at(2)).unwrap().draft.is_empty());
        one.change(&at(2), |talk| talk.reuse(id));
        two.change(&at(2), |talk| talk.reuse(id));
        assert_eq!(one.get(&at(2)).unwrap().draft, "newer\n\nagain");
        let other = two.get(&at(2)).unwrap();
        assert!(other.draft.is_empty() && other.replies.is_empty());
    }

    #[test]
    fn a_message_never_disappears_without_a_word() {
        let root = Root::new();
        let mut one = root.load();
        let id = send(&mut one, &at(1), "waits");
        let sent = send(&mut one, &at(1), "is sent");
        for id in [id, sent] {
            one.change(&at(1), |talk| talk.now(id, ReplyState::Queued));
        }
        // The window that sent it says nothing for a while.
        let mut two = root.load();
        assert!(!two.change(&at(1), back(id)));
        late(&mut two, &at(1));
        assert!(two.change(&at(1), back(id)));
        assert_eq!(two.get(&at(1)).unwrap().draft, "waits");
        two.change(&at(1), |talk| {
            talk.now(sent, ReplyState::Sent);
            talk.replies.clear();
        });
        // Something else changes first. Both are shown until the Host says what became of them.
        one.edit(&at(1)).chosen = true;
        one.save().unwrap();
        assert_eq!(one.waiting(), [(at(1), vec![id, sent])]);
        let left = root.load();
        assert!(
            left.get(&at(1)).unwrap().replies.is_empty(),
            "written again"
        );
        one.change(&at(1), |talk| talk.now(sent, ReplyState::Sent));
        assert!(one.get(&at(1)).unwrap().why.is_empty());
        one.change(&at(1), back(id));
        let talk = one.get(&at(1)).unwrap();
        assert!(talk.replies.is_empty() && talk.draft.is_empty());
        assert_eq!(
            talk.why,
            "Not sent: the agent was busy for too long. Another window has the text."
        );
    }

    #[test]
    fn the_window_that_sent_it_gets_it_back_under_a_new_host_id() {
        let root = Root::new();
        let new = ("ring".to_owned(), at(1).1);
        let mut one = root.load();
        let id = send(&mut one, &at(1), "moves");
        one.change(&at(1), |talk| talk.now(id, ReplyState::Queued));
        let mut two = root.load();
        two.tidy(|_| false, |_| Some("ring".into()));
        two.save().unwrap();
        // The first window notices only later.
        one.edit(&at(2)).chosen = true;
        one.save().unwrap();
        one.tidy(|_| false, |_| Some("ring".into()));
        one.save().unwrap();
        assert!(!two.change(&new, back(id)));
        assert!(one.change(&new, back(id)));
        assert_eq!(one.get(&new).unwrap().draft, "moves");
        late(&mut two, &new);
        assert!(two.change(&new, back(id)));
        let other = two.get(&new).unwrap();
        assert!(other.draft.is_empty() && !other.why.is_empty());
    }

    #[test]
    fn who_takes_it_back_gets_it() {
        let root = Root::new();
        let mut one = root.load();
        let id = send(&mut one, &at(1), "back");
        one.change(&at(1), |talk| talk.now(id, ReplyState::Queued));
        let mut two = root.load();
        let cancelled = |talk: &mut Talk| {
            let reason = ReturnReason::Cancelled;
            talk.now(id, ReplyState::Returned { reason });
        };
        two.change(&at(1), |talk| talk.claim(id));
        assert!(!one.change(&at(1), cancelled));
        assert!(two.change(&at(1), cancelled));
        assert_eq!(two.get(&at(1)).unwrap().draft, "back");
        late(&mut one, &at(1));
        assert!(one.change(&at(1), cancelled));
        assert!(one.get(&at(1)).unwrap().why.contains("Another window"));
    }

    #[test]
    fn a_window_that_closes_leaves_its_draft_beside_another() {
        let root = Root::new();
        let mut one = root.load();
        let id = send(&mut one, &at(1), "came back");
        let mut two = root.load();
        one.change(&at(1), back(id));
        two.edit(&at(1)).draft = "typed in two".into();
        two.save().unwrap();
        // Read, but never changed here: that is not this window's.
        let mut three = root.load();
        one.close().unwrap();
        two.edit(&at(1)).draft = "typed in two, and more".into();
        two.close().unwrap();
        three.close().unwrap();
        let last = root.load();
        let talk = last.get(&at(1)).unwrap();
        assert_eq!(talk.draft, "typed in two, and more");
        assert_eq!(talk.replies.len(), 1);
        assert_eq!(talk.replies[0].text, "came back");
        assert!(talk.replies[0].stand.over());
    }

    #[test]
    fn nothing_is_written_without_a_change() {
        let root = Root::new();
        let mut talks = root.load();
        let id = send(&mut talks, &at(1), "waits");
        let queued = |talk: &mut Talk| talk.now(id, ReplyState::Queued);
        assert!(talks.change(&at(1), queued));
        let written = root.written();
        std::thread::sleep(std::time::Duration::from_millis(20));
        for _ in 0..3 {
            assert!(!talks.change(&at(1), queued));
            talks.edit(&at(1));
            talks.edit(&at(9));
            talks.base.insert(at(9), Talk::default());
            talks.save().unwrap();
        }
        assert_eq!(root.written(), written);
    }

    #[test]
    fn a_reply_of_a_window_that_still_sends_is_not_given_up() {
        let root = Root::new();
        let mut one = root.load();
        let id = send(&mut one, &at(1), "on its way");
        let mut two = root.load();
        // The Host does not have it yet.
        let unknown = |talk: &mut Talk| talk.now(id, ReplyState::Unknown);
        assert!(!two.change(&at(1), unknown));
        assert_eq!(two.waiting().len(), 1);
        two.edit(&at(1)).replies[0].at -= 60;
        assert!(two.change(&at(1), unknown));
        assert!(two.waiting().is_empty());
        // The window that sent it knows better.
        let refused = HostError::new(HostErrorCode::Remote, "no");
        assert!(one.change(&at(1), |talk| talk.sent(id, Err(refused.clone()))));
        assert_eq!(one.get(&at(1)).unwrap().draft, "on its way");
    }

    #[test]
    fn what_cannot_be_read_costs_nothing_else() {
        let root = Root::new();
        let (good, odd) = (Uuid::new_v4(), Uuid::new_v4());
        let later = json!({"id": odd, "text": "later", "stand": "from-tomorrow", "x": 1});
        let known = json!({"id": good, "text": "known", "stand": "queued", "more": true});
        let entry = json!({"host": "local", "terminal": at(1).1, "at": 5, "draft": "kept",
                           "replies": [later, known], "color": "blue"});
        let strange = json!({"session": 7});
        let other = json!({"host": "local", "terminal": at(2).1, "at": "x", "draft": 3,
                           "chosen": true});
        root.write(&json!([entry, strange, other]));
        let mut talks = root.load();
        assert_eq!(talks.get(&at(1)).unwrap().draft, "kept");
        assert_eq!(talks.waiting(), [(at(1), vec![good])]);
        assert!(talks.get(&at(2)).unwrap().chosen);
        talks.change(&at(1), |talk| talk.now(good, ReplyState::Typing));
        talks.edit(&at(1)).draft = "changed".into();
        talks.edit(&at(3)).draft = "new".into();
        talks.save().unwrap();
        let file = root.read();
        assert_eq!(file.len(), 4);
        assert!(file.contains(&strange) && file.contains(&other));
        let entry = file.iter().find(|it| it["color"] == "blue").unwrap();
        assert_eq!(entry["draft"], "changed");
        assert_eq!(entry["replies"][0], later);
        assert_eq!(entry["replies"][1]["stand"], "typing");
        assert_eq!(entry["replies"][1]["more"], true);
        // An entry is not dropped while something unknown is in it.
        talks.edit(&at(1)).draft.clear();
        talks.change(&at(1), |talk| talk.replies.clear());
        assert!(root.read().iter().any(|it| it["replies"] == json!([later])));
    }

    #[test]
    fn a_damaged_file_is_kept_aside() {
        let aside = |root: &Root| {
            let files = fs::read_dir(root.0.join("xdg/config")).unwrap();
            let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
            names.filter(|name| name.contains("unreadable")).count()
        };
        let root = Root::new();
        fs::write(root.file(), "[{\"draft\": \"half").unwrap();
        let mut talks = root.load();
        assert_eq!((talks.known.len(), aside(&root)), (0, 1));
        let id = send(&mut talks, &at(1), "sent");
        talks.edit(&at(2)).draft = "two".into();
        talks.save().unwrap();
        // What this window knows is written again when the file is damaged under it.
        root.write(&json!({"version": 2}));
        talks.edit(&at(3)).draft = "three".into();
        talks.save().unwrap();
        assert_eq!(aside(&root), 2);
        let again = root.load();
        assert_eq!(again.known.len(), 3);
        assert_eq!(again.waiting(), [(at(1), vec![id])]);
        // One of any size is not read.
        fs::File::create(root.file())
            .unwrap()
            .set_len(READ + 1)
            .unwrap();
        assert!(root.load().known.is_empty());
        assert_eq!(aside(&root), 3);
    }

    #[test]
    fn a_draft_that_is_too_large_leaves_the_earlier_one() {
        let root = Root::new();
        let mut talks = root.load();
        talks.edit(&at(1)).draft = "earlier".into();
        talks.save().unwrap();
        talks.edit(&at(1)).draft = "x".repeat(LARGE + 1);
        talks.save().unwrap();
        assert_eq!(root.load().get(&at(1)).unwrap().draft, "earlier");
        // Nothing of it is in the file, so there is nothing to write again either.
        let written = root.written();
        std::thread::sleep(std::time::Duration::from_millis(20));
        talks.edit(&at(1)).draft.push('y');
        talks.save().unwrap();
        assert_eq!(root.written(), written);
        talks.edit(&at(1)).draft.clear();
        talks.save().unwrap();
        assert!(
            root.load().get(&at(1)).is_none(),
            "the earlier draft is back"
        );
        talks.edit(&at(1)).draft = "short again".into();
        talks.save().unwrap();
        assert_eq!(root.load().get(&at(1)).unwrap().draft, "short again");
    }
}
