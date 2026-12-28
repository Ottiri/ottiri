//! Properties of drafts and replies in several windows that fixed bugs left behind.

use super::*;
use crate::conversation::Thread;
use ottiri_protocol::msg::{ReplyState, ReturnReason};
use proptest::prelude::*;
use std::fs;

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
    fn read(&self) -> Vec<Value> {
        serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(n: usize) -> Key {
    ("local".to_owned(), Uuid::from_u128(n as u128))
}

/// What a window has of the words of the person: its draft and the messages it shows.
fn words(talks: &Talks, key: &Key) -> Vec<String> {
    let talk = talks.get(key).cloned().unwrap_or_default();
    let replies = talk.replies.into_iter().filter(|reply| !reply.gone);
    let all = replies.map(|reply| reply.text).chain([talk.draft]);
    all.filter(|text| !text.is_empty()).collect()
}

proptest! {
    // Each case writes real files.
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: two windows of one profile undid each other: the one that wrote last put back all
    /// that it had read before. A cleared draft came back that way too.
    #[test]
    fn each_window_writes_only_what_it_changed(
        steps in prop::collection::vec((0usize..2, 0usize..3, prop::option::of("[a-z]{0,6}"), any::<bool>()), 1..24),
    ) {
        let root = Root::new();
        let mut windows = [root.load(), root.load()];
        let mut drafts: HashMap<(usize, usize), String> = HashMap::new();
        let mut chosen = HashMap::new();
        for (window, n, draft, view) in steps {
            let talks = &mut windows[window];
            match draft {
                // Each writes the drafts of its own three sessions.
                Some(text) => {
                    talks.edit(&at(window * 10 + n)).draft = text.clone();
                    drafts.insert((window, n), text);
                }
                // One chooses the view in the sessions of the other.
                None => {
                    let other = (1 - window) * 10 + n;
                    talks.edit(&at(other)).chosen = view;
                    chosen.insert(other, view);
                }
            }
            talks.save().unwrap();
            let again = root.load();
            for ((window, n), text) in &drafts {
                let found = again.get(&at(window * 10 + n)).map_or("", |talk| talk.draft.as_str());
                prop_assert_eq!(found, text);
            }
            for (n, view) in &chosen {
                prop_assert_eq!(again.get(&at(*n)).is_some_and(|talk| talk.chosen), *view);
            }
        }
    }

    /// Bug: one entry that this version cannot read cost all the other drafts, or was lost itself
    /// with the next write.
    #[test]
    fn what_cannot_be_read_costs_nothing(
        odd in prop::collection::vec(prop::sample::select(vec![
            json!(7), json!("x"), json!(null), json!([1]), json!({"host": "local"}),
            json!({"host": 3, "terminal": "x"}), json!({"later": {"a": [1]}}),
        ]), 0..5),
        field in "[a-z]{6,9}",
        draft in "[a-z]{1,9}",
        place in any::<prop::sample::Index>(),
        new in "[a-z]{1,9}",
    ) {
        let root = Root::new();
        let mut entries = odd.clone();
        let mine = json!({"host": "local", "terminal": at(1).1, "draft": draft, (field.clone()): [1, 2],
                          "replies": [{"id": "of a later version"}, 5]});
        entries.insert(place.index(entries.len() + 1), mine);
        fs::write(root.file(), Value::from(entries).to_string()).unwrap();
        let mut talks = root.load();
        prop_assert_eq!(&talks.get(&at(1)).unwrap().draft, &draft);
        talks.edit(&at(1)).draft = format!("{new}!");
        talks.edit(&at(2)).draft = new;
        talks.save().unwrap();
        let after = root.read();
        for entry in &odd {
            let count = |all: &[Value]| all.iter().filter(|it| *it == entry).count();
            prop_assert_eq!(count(&after), count(&odd), "{} is lost", entry);
        }
        let entry = after.iter().find(|entry| key(entry) == Some(at(1))).unwrap();
        prop_assert_eq!(&entry[&field], &json!([1, 2]));
        prop_assert_eq!(&entry["replies"], &json!([{"id": "of a later version"}, 5]));
        prop_assert_eq!(after.len(), odd.len() + 2);
    }

    /// Bug: of a message that came back, two windows took the text, or none did, or not the one
    /// that had sent it. Where it went away the user was not told.
    #[test]
    fn a_message_that_comes_back_is_in_one_window(
        polls in prop::collection::vec(0usize..3, 1..12),
        closed: bool,
        newer in prop::option::of("[a-z]{3}"),
    ) {
        let root = Root::new();
        let mut sender = root.load();
        sender.edit(&at(1)).draft = "MESSAGE".into();
        let id = sender.edit(&at(1)).send(&Thread::default()).unwrap().0;
        sender.save().unwrap();
        sender.edit(&at(1)).draft = newer.clone().unwrap_or_default();
        let mut windows = vec![sender, root.load(), root.load()];
        let reason = ReturnReason::Expired;
        let hear = |talks: &mut Talks| talks.change(&at(1), |talk| talk.now(id, ReplyState::Returned { reason }));
        if closed {
            // Its window is gone. After some seconds another one takes the text.
            windows.remove(0);
            for talks in &mut windows {
                hear(talks);
                prop_assert!(!talks.get(&at(1)).unwrap().draft.contains("MESSAGE"), "too early");
                talks.edit(&at(1)).replies[0].heard = Some(1);
            }
        }
        let mut first = None;
        for poll in polls {
            let n = poll % windows.len();
            hear(&mut windows[n]);
            if closed || n == 0 {
                first.get_or_insert(n);
            }
        }
        // All hear of it in the end.
        for (n, talks) in windows.iter_mut().enumerate() {
            hear(talks);
            // The window that sent it has had its time.
            for reply in &mut talks.edit(&at(1)).replies {
                reply.heard = Some(1);
            }
            hear(talks);
            first.get_or_insert(n);
        }
        // Over newer words it does not go into the draft: then every window offers it.
        let offered = !closed && newer.is_some();
        for (n, talks) in windows.iter().enumerate() {
            let talk = talks.get(&at(1)).unwrap();
            prop_assert_eq!(talk.draft == "MESSAGE", !offered && Some(n) == first);
            let shown = talk.replies.iter().filter(|reply| !reply.gone && reply.text == "MESSAGE");
            prop_assert_eq!(shown.count(), usize::from(offered));
            prop_assert!(talk.draft == "MESSAGE" || offered || !talk.why.is_empty());
        }
    }

    /// Bug: when two windows had written a draft for one session, the draft of the one that was
    /// closed was gone.
    #[test]
    fn a_window_that_closes_leaves_its_draft(drafts in prop::collection::vec((0usize..2, "[a-z]{4,8}"), 2..8), order: bool) {
        let root = Root::new();
        let mut windows = [root.load(), root.load()];
        for (window, text) in &drafts {
            windows[*window].edit(&at(1)).draft = text.clone();
            windows[*window].save().unwrap();
        }
        let last = [0, 1].map(|window| drafts.iter().rfind(|(at, _)| *at == window).map(|(_, text)| text.clone()));
        let [one, two] = &mut windows;
        for window in if order { [one, two] } else { [two, one] } {
            window.close().unwrap();
        }
        let again = words(&root.load(), &at(1)).join("\n");
        for text in last.into_iter().flatten() {
            prop_assert!(again.contains(&text), "{text} is not in {again:?}");
        }
    }

    /// Bug: a draft that is too large for the file took the earlier one with it.
    #[test]
    fn a_draft_that_is_too_large_leaves_the_earlier_one(small in "[a-z]{1,9}", over in 1usize..99, later in "[a-z]{1,9}", view: bool) {
        let root = Root::new();
        let mut talks = root.load();
        talks.edit(&at(1)).draft = small.clone();
        talks.save().unwrap();
        talks.edit(&at(1)).draft = "x".repeat(LARGE + over);
        // Something else about the session is written.
        talks.edit(&at(1)).chosen = view;
        talks.edit(&at(2)).draft = later.clone();
        talks.save().unwrap();
        prop_assert_eq!(words(&root.load(), &at(1)), [small]);
        talks.edit(&at(1)).draft = later.clone();
        talks.save().unwrap();
        prop_assert_eq!(words(&root.load(), &at(1)), [later]);
    }
}
