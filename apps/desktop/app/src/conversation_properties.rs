//! Properties of the Conversation that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use serde_json::json;

const NOBODY: Now = Now {
    works: false,
    asks: false,
    cwd: String::new(),
};

/// Entry `n` of a session's file.
fn entry(session: usize, n: u64) -> serde_json::Value {
    json!({"id": n.to_string(), "kind": if n.is_multiple_of(4) { "user" } else { "agent" }, "text": format!("{session} says {n}")})
}

fn entries(session: usize, range: std::ops::Range<u64>) -> serde_json::Value {
    range.map(|n| entry(session, n)).collect()
}

fn update(
    r#gen: u64,
    reset: bool,
    session: usize,
    range: std::ops::Range<u64>,
) -> ConversationUpdate {
    let before = (reset && range.start > 0).then_some(range.start);
    serde_json::from_value(
        json!({"gen": r#gen, "reset": reset, "session": session.to_string(),
                                  "items": entries(session, range), "before": before}),
    )
    .unwrap()
}

/// What can happen while a Conversation is on the screen.
#[derive(Clone, Debug)]
enum Step {
    /// The Host starts it over: with another session or not, and how much its page has.
    Reset(bool, u64),
    /// The agent goes on.
    Add(u64),
    Ask,
    /// An answer arrives, not always the oldest one. `None`: it failed.
    Answer(prop::sample::Index, Option<u64>),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        2 => (prop::bool::weighted(0.3), 1u64..12).prop_map(|(other, size)| Step::Reset(other, size)),
        3 => (1u64..5).prop_map(Step::Add),
        4 => Just(Step::Ask),
        4 => (any::<prop::sample::Index>(), prop::option::weighted(0.8, 1u64..8)).prop_map(|(at, size)| Step::Answer(at, size)),
    ]
}

/// A page of a message in the thread, by the person or not.
fn told(from: u64, said: &[(bool, String)]) -> serde_json::Value {
    let entry = |(n, (own, text)): (usize, &(bool, String))| json!({"id": (from + n as u64).to_string(), "kind": if *own { "user" } else { "agent" }, "text": text});
    said.iter().enumerate().map(entry).collect()
}

fn thread(said: &[(bool, String)]) -> Thread {
    let mut thread = Thread::default();
    let update = json!({"gen": 1, "reset": true, "session": "s", "items": told(0, said)});
    thread
        .apply(serde_json::from_value(update).unwrap())
        .unwrap();
    thread
}

fn go_on(thread: &mut Thread, said: &[(bool, String)]) {
    let from = thread.items.len() as u64;
    let update = json!({"gen": 1, "reset": false, "session": "s", "items": told(from, said)});
    thread
        .apply(serde_json::from_value(update).unwrap())
        .unwrap();
}

fn messages(most: usize) -> impl Strategy<Value = Vec<(bool, String)>> {
    prop::collection::vec((any::<bool>(), "yes|no|go on|stop"), 0..most)
}

/// Every place where the words of the person can be.
fn kept(talk: &Talk) -> String {
    let replies = talk.replies.iter().map(|reply| reply.text.as_str());
    let all: Vec<_> = replies.chain([talk.draft.as_str()]).collect();
    all.join("\n")
}

fn state() -> impl Strategy<Value = ReplyState> {
    let reason = prop::sample::select(vec![
        ReturnReason::Cancelled,
        ReturnReason::NeedsYou,
        ReturnReason::Ended,
        ReturnReason::Expired,
        ReturnReason::Stuck,
    ]);
    prop_oneof![
        1 => Just(ReplyState::Queued),
        1 => Just(ReplyState::Typing),
        1 => Just(ReplyState::Unconfirmed),
        1 => Just(ReplyState::Unknown),
        3 => reason.prop_map(|reason| ReplyState::Returned { reason }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Bug: earlier messages that arrived late were put above another Conversation, and a new
    /// connection threw away the earlier messages that somebody was reading. The thread is always
    /// one piece of one session, up to its newest entry.
    #[test]
    fn a_thread_is_one_piece_of_one_session(steps in prop::collection::vec(step(), 1..40)) {
        let mut thread = Thread::default();
        let (mut r#gen, mut session, mut end) = (1, 0, 20);
        thread.apply(update(1, true, 0, 15..20)).unwrap();
        let mut asked: Vec<((u64, u64), usize)> = Vec::new();
        let first = |thread: &Thread| offset(&thread.items[0].id).unwrap().0;
        for step in steps {
            let from = first(&thread);
            match step {
                Step::Reset(other, size) => {
                    r#gen += 1;
                    if other {
                        (session, end) = (session + 1, 20);
                    }
                    let page = end - size.min(end)..end;
                    let change = thread.apply(update(r#gen, true, session, page.clone())).unwrap();
                    prop_assert_eq!(change, Change { reset: true, other });
                    // The new page goes on from what is there.
                    let expected = if other || page.start < from { page.start } else { from };
                    prop_assert_eq!(first(&thread), expected);
                }
                Step::Add(count) => {
                    // The Host can repeat the last one.
                    thread.apply(update(r#gen, false, session, end - 1..end + count)).unwrap();
                    end += count;
                    // One that is late says nothing any more.
                    prop_assert_eq!(thread.apply(update(r#gen - 1, false, 99, 0..9)), None);
                }
                Step::Ask => {
                    let ask = thread.ask_older();
                    asked.extend(ask.map(|ask| (ask, session)));
                    prop_assert_eq!(thread.ask_older(), None, "one at a time");
                }
                Step::Answer(at, size) => {
                    if asked.is_empty() {
                        continue;
                    }
                    let (ask, of) = asked.remove(at.index(asked.len()));
                    let page = size.map(|size| {
                        let start = ask.1.saturating_sub(size);
                        serde_json::from_value(json!({"gen": ask.0, "session": of.to_string(),
                            "items": entries(of, start..ask.1), "before": (start > 0).then_some(start)})).unwrap()
                    });
                    thread.older(ask, page);
                }
            }
            let from = first(&thread);
            let expected: Vec<ChatEntry> = serde_json::from_value(entries(session, from..end)).unwrap();
            prop_assert_eq!(&thread.items, &expected);
            // It can always go on from there, unless an answer is still to come.
            prop_assert_eq!(thread.before, (from > 0).then_some(from));
            let waits = asked.iter().any(|(ask, _)| *ask == (r#gen, from));
            prop_assert_eq!(thread.fetching, waits);
        }
    }

    /// Bug: a message that waited disappeared when the same words were in the thread. It could
    /// still come back, and then its text was gone.
    #[test]
    fn a_waiting_message_is_settled_by_its_host_only(
        before in messages(5),
        after in messages(5),
        stand in prop::sample::select(vec![Stand::Sending, Stand::Queued, Stand::Typing, Stand::Unsure, Stand::Returned("x".into())]),
        text in "yes|no|go on",
        other: bool,
    ) {
        let mut thread = thread(&before);
        let mut talk = Talk { draft: text, ..Default::default() };
        let id = talk.send(&thread).unwrap().0;
        talk.replies[0].stand = stand;
        go_on(&mut thread, &after);
        talk.arrived(&thread, other);
        prop_assert_eq!(talk.replies.len(), 1);
        prop_assert_eq!(talk.replies[0].id, id);
    }

    /// Bug: the same words from an earlier turn settled a new message, and one message in the
    /// thread settled two. The user did not see that the second one never arrived.
    #[test]
    fn each_message_in_the_thread_counts_for_one_reply(
        before in messages(6),
        texts in prop::collection::vec("yes|no|go on", 1..4),
        after in messages(6),
        again in 1usize..3,
    ) {
        let mut thread = thread(&before);
        let mut talk = Talk::default();
        for text in &texts {
            talk.draft = text.clone();
            let id = talk.send(&thread).unwrap().0;
            talk.now(id, ReplyState::Sent);
        }
        talk.arrived(&thread, false);
        prop_assert_eq!(talk.replies.len(), texts.len(), "nothing new was said");
        go_on(&mut thread, &after);
        for _ in 0..again {
            talk.arrived(&thread, false);
            let own = after.iter().filter(|(own, _)| *own).count();
            prop_assert!(texts.len() - talk.replies.len() <= own);
        }
        // And what was typed in order does leave.
        let rest: Vec<_> = talk.replies.iter().map(|reply| (true, reply.text.clone())).collect();
        go_on(&mut thread, &rest);
        talk.arrived(&thread, false);
        prop_assert!(talk.replies.is_empty());
    }

    /// Bug: a message that came back replaced what the user had written since, or disappeared
    /// without a word.
    #[test]
    fn no_words_are_lost(steps in prop::collection::vec((0usize..4, any::<prop::sample::Index>(), state()), 1..40)) {
        let mut talk = Talk::default();
        let mut words: Vec<String> = Vec::new();
        let thread = Thread::default();
        for (step, at, state) in steps {
            let id = (!talk.replies.is_empty()).then(|| talk.replies[at.index(talk.replies.len())].id);
            match (step, id) {
                (0, _) => {
                    words.push(format!("w{}.", words.len()));
                    let word = words.last().unwrap();
                    talk.draft = format!("{} {word}", talk.draft).trim().to_owned();
                }
                (1, _) => drop(talk.send(&thread)),
                (2, Some(id)) => {
                    // Another window has nothing to say here: the user took it back in this one.
                    talk.claim(id);
                    talk.now(id, state);
                }
                (_, Some(id)) => talk.reuse(id),
                _ => {}
            }
            let kept = kept(&talk);
            for word in &words {
                prop_assert_eq!(kept.matches(word.as_str()).count(), 1, "{} in {}", word, kept);
            }
        }
    }

    /// Bug: a text that was refused as too long was said to have exactly the length that is
    /// allowed. And it was gone from the box.
    #[test]
    fn a_text_that_is_too_long_says_so(over in 1usize..3000) {
        let text = "x".repeat(msg::SUBMIT_MAX_BYTES + over);
        let mut talk = Talk { draft: text.clone(), ..Default::default() };
        let why = talk.send(&Thread::default()).unwrap_err();
        let said = why.split(' ').find_map(|word| word.parse::<f64>().ok()).unwrap();
        prop_assert!(said * 1024. > msg::SUBMIT_MAX_BYTES as f64, "{why}");
        prop_assert!(said * 1024. - 103. < text.len() as f64, "{why}");
        prop_assert_eq!(talk.draft, text);
        prop_assert!(talk.replies.is_empty());
    }

    /// Bug: when a turn was stopped, the note of the agent about it stood there as a message of
    /// the user, and it settled a message that had not arrived.
    #[test]
    fn a_stopped_turn_is_no_message_of_the_person(before in messages(4), tool: bool, times in 1usize..3) {
        let note = format!("[Request interrupted by user{}]", if tool { " for tool use" } else { "" });
        let mut thread = thread(&before);
        let mut talk = Talk { draft: "yes".into(), ..Default::default() };
        let id = talk.send(&thread).unwrap().0;
        talk.now(id, ReplyState::Sent);
        let own = |thread: &Thread| {
            let rows = thread.rows("Agent", &NOBODY, &[]);
            rows.iter().filter(|row| row.look == TalkLook::Mine && row.starts).count()
        };
        let was = own(&thread);
        go_on(&mut thread, &vec![(true, note); times]);
        prop_assert_eq!(own(&thread), was);
        talk.arrived(&thread, false);
        prop_assert_eq!(talk.replies.len(), 1);
        let rows = thread.rows("Agent", &NOBODY, &[]);
        prop_assert_eq!(rows.iter().filter(|row| row.note == "Stopped by you").count(), times);
    }

    /// Bug: a step that the user had opened closed itself when the agent did more, and a folded
    /// group did not say that something in it had failed.
    #[test]
    fn a_group_tells_its_failures_and_keeps_what_is_open(
        steps in prop::collection::vec((any::<bool>(), 0usize..4), 1..12),
        open in any::<prop::sample::Index>(),
        works: bool,
    ) {
        let kinds = ["run", "read", "edit", "other"];
        let item = |n: usize, (failed, kind): (bool, usize)| [
            json!({"id": n.to_string(), "kind": "tool-call", "call": n.to_string(), "name": "x", "summary": "x",
                   "step": {"kind": kinds[kind], "target": format!("t{n}")}}),
            json!({"id": format!("{n}.1"), "kind": "tool-result", "call": n.to_string(), "text": "out", "error": failed}),
        ];
        let now = Now { works, ..NOBODY };
        let mut thread = Thread::default();
        let update = json!({"gen": 1, "reset": true, "session": "s", "items": []});
        thread.apply(serde_json::from_value(update).unwrap()).unwrap();
        let open = open.index(steps.len());
        for (n, step) in steps.iter().enumerate() {
            let update = json!({"gen": 1, "reset": false, "session": "s", "items": item(n, *step)});
            thread.apply(serde_json::from_value(update).unwrap()).unwrap();
            if n == open {
                thread.flip(&n.to_string(), false);
            }
            let rows = thread.rows("Agent", &now, &[]);
            if n >= open {
                let shown = rows.iter().any(|row| row.kind == TalkKind::Step && row.open && row.id == open.to_string());
                prop_assert!(shown, "step {open} of {n} is gone");
            }
            let failed = steps[..=n].iter().filter(|(failed, _)| *failed).count();
            if let Some(fold) = rows.iter().find(|row| row.kind == TalkKind::Fold) {
                prop_assert_eq!(fold.note.contains("failed"), failed > 0);
                prop_assert!(failed == 0 || fold.note.starts_with(&format!("{failed} failed")), "{}", fold.note);
            }
        }
    }
}
