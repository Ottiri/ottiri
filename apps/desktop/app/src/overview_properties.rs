//! Properties of the Board and the Inbox that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use serde_json::json;

const STATES: [Option<&str>; 5] = [
    None,
    Some("working"),
    Some("needs-you"),
    Some("finished"),
    Some("ended"),
];

#[derive(Clone, Debug)]
struct Session {
    id: u128,
    state: usize,
    asks: Option<String>,
    ended: bool,
    online: bool,
    at: u64,
}

fn session() -> impl Strategy<Value = Session> {
    let asks = prop::option::of(Just("Run it?".to_owned()));
    let flags = (prop::bool::weighted(0.2), prop::bool::weighted(0.8));
    (0u128..5, 0..STATES.len(), asks, flags, 0u64..9).prop_map(
        |(id, state, asks, (ended, online), at)| Session {
            id,
            state,
            asks,
            ended,
            online,
            at,
        },
    )
}

fn info(session: &Session) -> TerminalInfo {
    let prompt = session
        .asks
        .as_ref()
        .map(|text| json!({"id": 7, "text": text, "options": []}));
    serde_json::from_value(json!({
        "terminal": uuid::Uuid::from_u128(session.id), "meta": {}, "createdAtMs": 1, "pid": 1,
        "exitCode": session.ended.then_some(0), "statusAtMs": session.at,
        "agentStatus": STATES[session.state], "permissionPrompt": prompt,
        "spec": {"agent": "claude", "cwd": "/home/me/river", "shellMode": "claude"},
    }))
    .unwrap()
}

fn shown(session: &Session) -> Entry {
    let states = (session.online, false, true);
    entry(
        "h",
        ("Tulip", "river"),
        &info(session),
        "T".into(),
        states,
        None,
        9,
    )
}

/// Every session once.
fn list(sessions: Vec<Session>) -> Vec<Entry> {
    let mut found: Vec<Session> = Vec::new();
    for session in sessions {
        if found.iter().all(|other| other.id != session.id) {
            found.push(session);
        }
    }
    found.iter().map(shown).collect()
}

fn key(id: u128) -> (String, String) {
    ("h".into(), uuid::Uuid::from_u128(id).to_string())
}

proptest! {
    /// Bug: sessions on a computer that is off counted as waiting for an answer that nobody
    /// could give, and an agent whose Host saw the question before the agent reported it was
    /// not counted at all.
    #[test]
    fn what_waits_is_what_somebody_can_answer(session in session()) {
        let entry = shown(&session);
        let asks = session.asks.is_some() || STATES[session.state] == Some("needs-you");
        let can = session.online && !session.ended;
        prop_assert_eq!(entry.lane == Lane::Attention, asks && can);
        prop_assert!(session.online || entry.item.prompt.is_empty());
    }

    /// Bug: after an answer the Inbox went on to the next session, and a second click on the
    /// same button approved something that nobody had read.
    #[test]
    fn the_inbox_changes_its_session_only_when_somebody_asks(
        before in prop::collection::vec(session(), 0..5),
        after in prop::collection::vec(session(), 0..5),
        filter in 0..4,
        next in 0..4,
    ) {
        let Some(read) = choose(&list(before), filter, None, true) else {
            return Ok(());
        };
        let after = list(after);
        let now = choose(&after, filter, Some(read.clone()), false);
        let there = after.iter().any(|entry| entry.item.id == read.1.as_str());
        prop_assert_eq!(now, there.then_some(read.clone()));
        prop_assert_eq!(choose(&after, filter, None, false), None);
        // Another filter shows one of its own.
        let chosen = choose(&after, next, Some(read), true);
        let rows = inbox(&after, next, None);
        let mut listed = rows.iter().filter(|row| row.heading.is_empty());
        prop_assert_eq!(chosen.is_some(), listed.clone().next().is_some());
        if let Some((_, id)) = chosen {
            prop_assert!(listed.any(|row| row.item.id == id.as_str()));
        }
    }

    /// Bug: the Inbox opened on a session that needed nothing while another one waited.
    #[test]
    fn the_inbox_opens_on_what_waits(sessions in prop::collection::vec(session(), 1..5), current in 0u128..5) {
        let entries = list(sessions);
        let waits = |id: &str| entries.iter().any(|e| e.lane == Lane::Attention && e.item.id == id);
        if entries.iter().any(|entry| entry.lane == Lane::Attention) {
            let (_, id) = choose(&entries, 0, Some(key(current)), true).unwrap();
            prop_assert!(waits(&id));
        }
    }

    /// Bug: text that the Host had left out of a question was missing without a word, so a
    /// command was approved that had not been shown.
    #[test]
    fn a_question_with_missing_text_says_so(
        lines in prop::collection::vec("[a-z ]{0,9}", 1..5),
        gap in prop::option::of(any::<prop::sample::Index>()),
        spaces in " {0,2}",
    ) {
        let mut lines = lines;
        if let Some(gap) = &gap {
            let line = gap.index(lines.len());
            lines[line] += &format!("…{spaces}");
        }
        let session = Session {
            id: 1, state: 2, asks: Some(lines.join("\n")), ended: false, online: true, at: 1,
        };
        prop_assert_eq!(shown(&session).item.cut, gap.is_some());
    }
}
