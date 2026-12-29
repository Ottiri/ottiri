//! Properties of what a phone is shown that fixed bugs left behind.

use super::*;
use crate::testutil::Fixture;
use proptest::prelude::*;
use serde_json::json;

const ID: &str = "019e0000-0000-7000-8000-000000000001";

/// Runs `f` as for a phone that may not see the sender `§…§`.
fn hidden<R>(f: impl FnOnce() -> R) -> R {
    let project = |s: &str| {
        s.strip_prefix('§')?
            .split_once('§')
            .map(|r| format!("other{}", r.1))
    };
    with_text_projection(Box::new(project), f)
}

/// Reads `titles` for the computer and for a phone in the given order.
fn check(
    order: &[bool],
    sender: &str,
    titles: impl Fn() -> Vec<String>,
) -> Result<(), TestCaseError> {
    for phone in order {
        let read = if *phone { hidden(&titles) } else { titles() };
        prop_assert!(!read.is_empty());
        for title in read {
            prop_assert!(
                title.starts_with(if *phone { "other" } else { "§" }),
                "{title}"
            );
            if *phone {
                prop_assert!(!title.contains(sender), "{title}");
            }
        }
    }
    Ok(())
}

fn codex(text: &str) -> [serde_json::Value; 2] {
    [
        json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/p"}}),
        json!({"type": "event_msg", "payload": {"type": "user_message", "message": text}}),
    ]
}

const ROLLOUT: &str = "home/.codex/sessions/2026/01/01/rollout-2026-01-01T00-00-00-019e0000-0000-7000-8000-000000000001.jsonl";

proptest! {
    /// Bug: the past sessions and messages on a phone named a Terminal that it may not see, cut in
    /// the middle or taken from what the computer had read before. A phone never gets the sender,
    /// however long it is and whoever read the file first, and the computer always does.
    #[test]
    fn a_phone_never_reads_a_hidden_sender(
        sender in "[A-Z]{4,250}", order in proptest::collection::vec(any::<bool>(), 1..5),
    ) {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let text = format!("§{sender}§ hello");
        let user = json!({"type": "user", "message": {"role": "user", "content": text}});
        let file = fx.write_jsonl(format!("home/.claude/projects/-p/{ID}.jsonl"), &[user]);
        fx.write_jsonl(ROLLOUT, &codex(&text));
        check(&order, &sender, || {
            let past = crate::past::project_sessions(&ctx, "/p", None, None).sessions;
            assert_eq!(past.len(), 2);
            let mut read: Vec<String> = past.into_iter().map(|s| s.title).collect();
            read.push(crate::claude::parse_session(&ctx, &file, "p", "/p").unwrap().title);
            let messages = crate::claude::get_session_messages(&ctx, "-p".into(), ID.into(), 5);
            read.extend(messages.into_iter().map(|m| m.text));
            read
        })?;
    }

    /// The same for the list of a project's sessions, where Codex titles are read.
    #[test]
    fn a_phones_list_of_codex_sessions_has_no_hidden_sender(
        sender in "[A-Z]{4,20}", order in proptest::collection::vec(any::<bool>(), 1..5),
    ) {
        let fx = Fixture::new();
        fx.write_jsonl(ROLLOUT, &codex(&format!("§{sender}§ hello")));
        let list = || crate::sessions::get_sessions(&fx.ctx(), "-p".into()).into_iter().map(|s| s.title).collect();
        check(&order, &sender, list)?;
    }

    /// Bug: and for Pi's sessions, whose titles also came from what the computer had read before.
    #[test]
    fn a_phones_list_of_pi_sessions_has_no_hidden_sender(
        sender in "[A-Z]{4,250}", order in proptest::collection::vec(any::<bool>(), 1..5),
    ) {
        let fx = Fixture::new();
        fx.write_jsonl("home/.pi/agent/sessions/p/a.jsonl", &[
            json!({"type": "session", "version": 3, "id": ID, "cwd": "/p", "timestamp": "2026-01-01T00:00:00.000Z"}),
            json!({"type": "message", "id": "a", "parentId": null, "timestamp": "2026-01-01T00:00:01.000Z",
                "message": {"role": "user", "content": format!("§{sender}§ hello")}}),
        ]);
        check(&order, &sender, || {
            crate::pi::parse_pi_sessions(&fx.ctx()).into_iter().map(|s| s.title).collect()
        })?;
    }
}
