//! Properties of the automatic title that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, list};
use super::*;
use proptest::prelude::*;
use serde_json::json;

proptest! {
    #![proptest_config(few(64))]
    /// Bug: a session kept the title "Session <id>" or "New chat" for good. It gets its real one as soon as the
    /// session has it, but never over a title that says something, and never over a name.
    #[test]
    fn only_a_title_that_says_nothing_is_replaced(
        had in prop::sample::select(vec![0usize, 1, 2, 3, 4, 5]), named: bool, spoken in prop::bool::weighted(0.8), codex: bool,
        broken in prop::bool::weighted(0.2), frozen in prop::bool::weighted(0.25),
    ) {
        let b = bench();
        let sid = "0198a000-0000-7000-8000-000000000001";
        let t = list(&b.d, id(0), agent(if codex { "codex" } else { "claude" }, Some(sid)));
        let own = ottiri_core::last_line::fallback_title(sid);
        let title = [Some(own.clone()), Some("New chat".into()), Some("New Chat".into()), Some("Session other".into()), Some("My plan".into()), None][had].clone();
        let mut meta = serde_json::Map::new();
        if let Some(title) = &title { meta.insert("title".into(), json!(title)); }
        if named { meta.insert("customTitle".into(), json!("Name")); }
        t.set_record(t.spec(), meta.clone());
        let home = b.dir.path();
        let (path, first, said) = if codex {
            (home.join(format!(".codex/sessions/2026/01/02/rollout-2026-01-02T03-04-05-{sid}.jsonl")),
             json!({"type": "session_meta", "payload": {"id": sid, "cwd": "/w", "source": "cli"}}),
             json!({"type": "event_msg", "payload": {"type": "user_message", "message": "Fix the tests"}}))
        } else {
            (home.join(format!(".claude/projects/-w/{sid}.jsonl")),
             json!({"type": "summary"}),
             json!({"type": "user", "cwd": "/w", "message": {"role": "user", "content": "Fix the tests"}}))
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, if spoken { format!("{first}\n{said}\n") } else { format!("{first}\n") }).unwrap();
        b.d.reg.lock().unwrap().frozen = frozen;
        b.break_saves(broken);
        let lines = LastLines::new(Duration::ZERO);
        prop_assert!(lines.inner.daemon.set(Arc::downgrade(&b.d)).is_ok());
        lines.inner.read(t.id);
        let now = t.info().meta;
        if had < 3 && spoken && !broken && !frozen {
            prop_assert_eq!(now["title"].as_str(), Some("Fix the tests"));
            meta.insert("title".into(), json!("Fix the tests"));
        }
        prop_assert_eq!(serde_json::to_value(&now).unwrap(), serde_json::to_value(&meta).unwrap());
    }
}
