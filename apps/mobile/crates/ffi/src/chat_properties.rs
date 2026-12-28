//! The note "a message is still in the input box" ends with that message, not before.

use super::*;
use crate::types::ChatItemView;
use proptest::prelude::*;

fn sender(n: usize) -> ChatSenderView {
    ChatSenderView::User {
        host_name: format!("box-{n}"),
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// A list: of an earlier session, without the Terminal, or whether it works.
    List(Option<Option<bool>>),
    /// New lines of the conversation, by who wrote them (`None`: the person).
    Said(Vec<Option<usize>>),
}

proptest! {
    // Bug: the note went away at once, because the agent was still busy with the work it had
    // before, or because of a message from somebody else; or it stayed for good.
    #[test]
    fn left_in_input_ends_with_its_message(
        working: bool,
        steps in prop::collection::vec(prop_oneof![
            3 => prop::option::weighted(0.9, prop::option::weighted(0.9, any::<bool>())).prop_map(Step::List),
            1 => prop::collection::vec(prop::option::of(0..3usize), 0..4).prop_map(Step::Said),
        ], 0..12),
    ) {
        let mut left = Left { token: 1, reply: Uuid::from_u128(5), from: sender(0), working };
        let mut busy = working;
        for s in steps {
            let (ends, want) = match s {
                Step::List(now) => {
                    let want = match now {
                        None => false,
                        Some(None) => true,
                        Some(Some(w)) => {
                            let started = w && !busy;
                            busy = w;
                            started
                        }
                    };
                    (left.ends_on_list(now), want)
                }
                Step::Said(by) => {
                    let lines: Vec<ChatEntryView> = by.iter().map(|b| ChatEntryView {
                        id: "e".into(),
                        at_ms: None,
                        item: ChatItemView::User { text: "x".into(), truncated: false, from: b.map(sender), uncertain: false },
                    }).collect();
                    (left.ends_on_append(&lines), by.contains(&Some(0)))
                }
            };
            prop_assert_eq!(ends, want);
            if ends { break; }
        }
    }
}
