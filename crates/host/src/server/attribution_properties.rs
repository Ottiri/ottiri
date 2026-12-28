//! Properties of who sent a message that fixed bugs left behind.

use super::*;
use ottiri_core::chat::ChatAgent;
use ottiri_protocol::agent_control::TerminalRef;
use proptest::prelude::*;
use std::io::Write;

const T: Uuid = Uuid::from_u128(7);

fn sender(n: usize) -> ChatSender {
    ChatSender::Terminal {
        terminal: TerminalRef::local(Uuid::from_u128(n as u128 + 1)),
        name: format!("t{n}"),
        agent: "claude".into(),
        host_name: "h".into(),
    }
}

/// A Claude Code session file, and what a perfect reader would say about its user messages.
struct Talk {
    dir: tempfile::TempDir,
    sf: SessionFile,
    truth: Vec<Option<usize>>,
}

impl Talk {
    fn new() -> Talk {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects");
        std::fs::create_dir_all(root.join("p")).unwrap();
        let path = root.join("p").join("s.jsonl");
        std::fs::write(&path, "{}\n").unwrap();
        Talk {
            dir,
            sf: SessionFile {
                agent: ChatAgent::Claude,
                root,
                path,
            },
            truth: Vec::new(),
        }
    }

    fn line(&self, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.sf.path)
            .unwrap();
        let v = serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
        writeln!(f, "{v}").unwrap();
    }

    fn typed(&self, a: &Attribution, text: &str, from: usize) {
        let t = a.typed_as(text, sender(from), Some("s".into()), Some(self.sf.clone()));
        a.typed(T, t.at_enter().unwrap(), Some("s"), now_ms());
    }

    /// Who sent each user message, by what the Daemon shows; `last`: only the newest is read.
    fn shown(&self, a: &Attribution, last: bool) -> Vec<Option<ChatSender>> {
        let mut f = chat::open(&self.sf).unwrap();
        let len = f.metadata().unwrap().len();
        let mut items = chat::read_forward(&mut f, ChatAgent::Claude, 3, 0, len, 1000, None).items;
        if last {
            items.drain(..items.len().saturating_sub(1));
        }
        a.mark(T, Some(&self.sf), chat::identity(&f), &mut items);
        items
            .iter()
            .filter_map(|e| match &e.item {
                ChatItem::User { from, .. } => Some(from.clone()),
                _ => None,
            })
            .collect()
    }

    fn told(&self) -> Vec<Option<ChatSender>> {
        self.truth.iter().map(|n| n.map(sender)).collect()
    }
}

#[derive(Clone, Debug)]
enum Step {
    /// A person sends text `.0`.
    Person(usize),
    /// Terminals `.1` send text `.0`, one after the other, before the agent writes any of them.
    Agents(usize, Vec<usize>),
    /// Somebody reads the conversation, or only its last line.
    Read {
        last: bool,
    },
    Restart,
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..Default::default() })]
    /// Bug: a person's message with the same words as one an agent had sent was shown as the
    /// agent's, because whichever was read first took the sender. The order of the conversation
    /// decides, whatever is read first and across a restart.
    #[test]
    fn the_sender_stays_with_the_message_it_typed(steps in prop::collection::vec(prop_oneof![
        3 => (0usize..2).prop_map(Step::Person),
        3 => (0usize..2, prop::collection::vec(0usize..4, 1..3)).prop_map(|(t, s)| Step::Agents(t, s)),
        3 => any::<bool>().prop_map(|last| Step::Read { last }),
        1 => Just(Step::Restart),
    ], 1..16)) {
        let mut talk = Talk::new();
        let saved = talk.dir.path().join("attribution.json");
        let mut a = Attribution::load(Some(saved.clone()));
        let text = |n: usize| format!("From somebody:\nrun test {n}");
        for s in steps {
            match s {
                Step::Person(n) => {
                    talk.line(&text(n));
                    talk.truth.push(None);
                }
                Step::Agents(n, who) => {
                    for w in &who {
                        talk.typed(&a, &text(n), *w);
                    }
                    for w in who {
                        // As the agent stores it: other line ends.
                        talk.line(&text(n).replace('\n', "\r\n"));
                        talk.truth.push(Some(w));
                    }
                }
                Step::Read { last } => {
                    let want = talk.told();
                    let want = if last { want[want.len().saturating_sub(1)..].to_vec() } else { want };
                    prop_assert_eq!(talk.shown(&a, last), want);
                }
                Step::Restart => a = Attribution::load(Some(saved.clone())),
            }
        }
        prop_assert_eq!(talk.shown(&a, false), talk.told());
    }

    /// Bug: after the session file had been replaced or rewritten, or the agent had gone to another
    /// session, a sender was shown on whatever stood at that place. Then nobody is named.
    #[test]
    fn a_changed_file_or_session_names_nobody(
        n in 1usize..4, change in 0usize..4, looked in 0usize..3,
    ) {
        let talk = Talk::new();
        let a = Attribution::load(None);
        for i in 0..n {
            if change == 3 {
                let t = a.typed_as("same", sender(i), Some("s".into()), Some(talk.sf.clone()));
                a.typed(T, t.at_enter().unwrap(), Some("another"), now_ms());
            } else {
                talk.typed(&a, "same", i);
            }
            // The file is known, the message not there yet.
            if looked == 1 {
                talk.shown(&a, false);
            }
            talk.line("same");
        }
        if looked == 2 && change != 3 {
            prop_assert!(talk.shown(&a, false).iter().all(Option::is_some));
        }
        let path = &talk.sf.path;
        let body = std::fs::read_to_string(path).unwrap();
        match change {
            // The same bytes in another file.
            0 => {
                let other = path.with_extension("new");
                std::fs::write(&other, &body).unwrap();
                std::fs::rename(&other, path).unwrap();
            }
            // Other words of the same length, in the same file.
            1 => {
                let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
                f.write_all(body.replace("same", "SAME").as_bytes()).unwrap();
            }
            // Cut short, then written anew.
            2 => {
                std::fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
                talk.line("other words");
            }
            _ => {}
        }
        prop_assert!(talk.shown(&a, false).iter().all(Option::is_none));
    }

    /// Bug: what the Daemon keeps about senders grew without end, and a damaged file was taken
    /// over. It holds at most so many per Terminal, and anything unreadable starts over.
    #[test]
    fn what_is_kept_is_bounded_and_checked(
        over in 0usize..6, junk in prop::collection::vec(any::<u8>(), 0..200),
    ) {
        let talk = Talk::new();
        let saved = talk.dir.path().join("attribution.json");
        let a = Attribution::load(Some(saved.clone()));
        for i in 0..MARKS_MAX + over {
            talk.typed(&a, &format!("m{i}"), 1);
        }
        prop_assert_eq!(a.count(T), MARKS_MAX);
        prop_assert_eq!(Attribution::load(Some(saved.clone())).count(T), MARKS_MAX);
        std::fs::write(&saved, junk).unwrap();
        prop_assert_eq!(Attribution::load(Some(saved)).count(T), 0);
    }
}
