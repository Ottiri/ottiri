//! Properties of the Codex readers that fixed bugs left behind.

use super::*;
use crate::chat::{items_from_line, ChatAgent};
use crate::testutil::Fixture;
use ottiri_protocol::msg::ChatItem;
use proptest::prelude::*;
use serde_json::{json, Value};
use std::time::Duration;

const ID: &str = "019e0000-0000-7000-8000-000000000001";

fn meta() -> Value {
    json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/p"}})
}

/// A message as Codex before 0.174 writes it, or as later ones do.
fn line(from: Speaker, text: &str, new: bool) -> Value {
    let user = from == Speaker::User;
    json!({"type": "event_msg", "payload": match (new, user) {
        (false, true) => json!({"type": "user_message", "message": text}),
        (false, false) => json!({"type": "agent_message", "message": text}),
        (true, true) => json!({"type": "item_completed",
            "item": {"type": "UserMessage", "content": [{"type": "text", "text": text}]}}),
        (true, false) => json!({"type": "item_completed",
            "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": text}]}}),
    }})
}

fn speaker() -> impl Strategy<Value = Speaker> {
    prop_oneof![Just(Speaker::User), Just(Speaker::Agent)]
}

fn write(fx: &Fixture, lines: &[Value]) -> PathBuf {
    let rel = format!("home/.codex/sessions/2026/01/01/rollout-2026-01-01T00-00-00-{ID}.jsonl");
    fx.write_jsonl(rel, lines)
}

proptest! {
    /// Bug: Codex 0.174 writes its messages in a new form, and its sessions had no title, no
    /// messages in the Conversation and no last line. A message reads the same in both forms,
    /// also where a session was continued with the newer Codex.
    #[test]
    fn a_message_reads_the_same_in_both_forms(
        messages in proptest::collection::vec((speaker(), "[a-zä]([a-zä \n]{0,20}[a-zä])?", any::<bool>()), 0..8),
    ) {
        let fx = Fixture::new();
        let mut lines = vec![meta()];
        for (from, text, new) in &messages {
            let v = line(*from, text, *new);
            let items: Vec<ChatItem> = items_from_line(ChatAgent::Codex, &v, 1, 0).into_iter().map(|e| e.item).collect();
            prop_assert_eq!(items, vec![match from {
                Speaker::User => ChatItem::User { text: text.clone(), truncated: false, from: None },
                Speaker::Agent => ChatItem::Agent { text: text.clone(), truncated: false },
            }]);
            lines.push(v);
        }
        let path = write(&fx, &lines);
        let typed: Vec<&String> = messages.iter().filter(|m| m.0 == Speaker::User).map(|m| &m.1).collect();
        let s = parse_codex_session(&path, &HashMap::new()).unwrap();
        prop_assert_eq!(s.message_count, typed.len());
        prop_assert_eq!(s.title, typed.first().map_or("Session 019e0000".into(), |t| t.replace('\n', " ")));
        let past = crate::past::project_sessions(&fx.ctx(), "/p", None, None);
        prop_assert_eq!(past.sessions.len(), 1);
        prop_assert_eq!(past.sessions[0].message_count as usize, typed.len());
        let last = last_line_at_from(&mut fs::File::open(&path).unwrap(), 1 << 20).map(|l| (l.0.from, l.0.text));
        let want = messages.last().map(|m| (m.0, m.1.split_whitespace().collect::<Vec<_>>().join(" ")));
        prop_assert_eq!(last, want);
    }

    /// Bug: the output of a Codex 0.174 tool, a list of parts, was empty in the Conversation, and
    /// one whose own text ended in `exit_code=1` read as a failure. All text parts show, in order,
    /// and only a status makes an error.
    #[test]
    fn a_tool_output_in_parts_shows_all_its_text(
        parts in proptest::collection::vec(prop_oneof!["[a-z \n]{1,12}", "exit_code=[1-9]"], 1..5),
        kind in prop_oneof![Just("function_call_output"), Just("custom_tool_call_output")],
    ) {
        let output: Vec<Value> = parts.iter().map(|p| json!({"type": "input_text", "text": p})).collect();
        let v = json!({"type": "response_item", "payload": {"type": kind, "call_id": "c", "output": output}});
        let items: Vec<ChatItem> = items_from_line(ChatAgent::Codex, &v, 1, 0).into_iter().map(|e| e.item).collect();
        prop_assert_eq!(items, vec![ChatItem::ToolResult {
            call: Some("c".into()), text: parts.concat(), error: false, truncated: false, declined: false,
        }]);
    }

    /// Bug: a session renamed in Codex kept its first prompt as title. The last name given to it
    /// wins, a blank one does not count, and a rename shows although the session's own file did not
    /// change.
    #[test]
    fn the_last_name_of_a_session_is_its_title(
        renames in proptest::collection::vec((any::<bool>(), "[a-z ]{0,6}"), 0..8),
    ) {
        let fx = Fixture::new();
        let path = write(&fx, &[meta(), line(Speaker::User, "First prompt", false)]);
        let title = || parse_codex_session(&path, &codex_session_names(&fx.ctx())).unwrap().title;
        prop_assert_eq!(title(), "First prompt");
        let index: Vec<Value> = renames.iter()
            .map(|(own, name)| json!({"id": if *own { ID } else { "other" }, "thread_name": name})).collect();
        fx.write_jsonl("home/.codex/session_index.jsonl", &index);
        let named = renames.iter().rev().find(|(own, name)| *own && !name.trim().is_empty());
        let want = named.map_or("First prompt", |n| &n.1);
        prop_assert_eq!(title(), want);
        let short = session_names_for(&fx.ctx(), &[ID]).remove(ID);
        prop_assert_eq!(short.as_deref(), named.map(|n| n.1.as_str()));
    }

    /// The usage limits shown are the newest that any session wrote. One that has none, or no
    /// longer says any, does not hide them: old figures never stand for today's.
    #[test]
    fn the_newest_known_limits_are_shown(
        files in proptest::collection::hash_map(0u64..1000, (0usize..6, 0u32..100, 0u32..100), 0..8),
    ) {
        let fx = Fixture::new();
        for (at, (kind, before, pct)) in &files {
            let count = |pct: &u32| json!({"type": "event_msg", "payload": {"type": "token_count",
                "rate_limits": {"primary": {"used_percent": pct, "window_minutes": 300}}}});
            let lines = match kind {
                0 | 1 => vec![meta(), count(before), count(pct), line(Speaker::User, "hi", true)],
                2 => vec![meta(), json!({"type": "event_msg", "payload": {"type": "token_count"}})],
                3 => vec![meta(), json!({"type": "event_msg", "payload": {"type": "token_count", "rate_limits": null}})],
                4 => vec![meta(), count(pct), json!({"type": "event_msg", "payload": {"type": "token_count",
                    "rate_limits": {"primary": null, "secondary": null}}})],
                _ => vec![meta()],
            };
            let path = fx.write_jsonl(format!("home/.codex/sessions/2026/01/01/r{at}.jsonl"), &lines);
            fx.set_mtime(&path, SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + at));
        }
        let shown = get_codex_usage(&fx.ctx()).primary.and_then(|p| p.used_percent);
        let want = files.iter().filter(|f| matches!(f.1 .0, 0 | 1 | 4)).max_by_key(|f| f.0);
        prop_assert_eq!(shown, want.map(|w| f64::from(w.1 .2)));
    }

    /// Bug: hundreds of megabytes of Codex history were parsed again on every change of a status.
    /// A file with the same time and length is not read again; any other is.
    #[test]
    fn an_unchanged_history_is_read_once(first in "[a-m]{5}", second in "[n-z]{5}", more in "[n-z]{0,2}", later in 0u64..2) {
        let fx = Fixture::new();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let title = |text: &str, at: SystemTime| {
            let path = write(&fx, &[meta(), line(Speaker::User, text, true)]);
            fx.set_mtime(&path, at);
            parse_codex_session(&path, &HashMap::new()).unwrap().title
        };
        prop_assert_eq!(title(&first, at), first.clone());
        let second = second + &more;
        let now = title(&second, at + Duration::from_secs(later));
        prop_assert_eq!(now, if later == 0 && more.is_empty() { first } else { second });
    }
}
