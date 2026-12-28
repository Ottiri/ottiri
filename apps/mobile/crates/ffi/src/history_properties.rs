//! One past session is never opened twice, whatever comes first: the answer or the list.

use super::*;
use proptest::prelude::*;
use uuid::Uuid;

fn terminal(id: u128, agent: &str, sid: &str, ended: bool) -> TerminalView {
    let info: ottiri_protocol::msg::TerminalInfo = serde_json::from_value(serde_json::json!({
        "terminal": Uuid::from_u128(id), "spec": {"cwd": "/p"}, "meta": {}, "createdAtMs": 1,
        "pid": null, "exitCode": null
    }))
    .unwrap();
    let mut v = TerminalView::from(&info);
    v.agent = (!agent.is_empty()).then(|| agent.into());
    v.session_id = Some(sid.into());
    v.exit_code = ended.then_some(0);
    v
}

proptest! {
    // Bug: tapping a past session again before the computer had listed the new Terminal
    // started a second agent on the same session.
    #[test]
    fn a_session_is_open_or_reserved_until_listed(
        running in prop::collection::vec((0..4u128, "claude|codex|", "s[12]", any::<bool>()), 0..5),
        reserved_id in 0..4u128,
        epoch in 1..3u64,
        now in 1..3u64,
    ) {
        let mut ids = std::collections::HashSet::new();
        let list: Vec<TerminalView> = running
            .iter()
            .filter(|r| ids.insert(r.0))
            .map(|(id, a, s, ended)| terminal(*id, a, s, *ended))
            .collect();
        let open = open_match(&list, "claude", "s1");
        let want = list.iter().find(|t| t.agent.as_deref() == Some("claude") && t.session_id.as_deref() == Some("s1") && t.exit_code.is_none());
        prop_assert_eq!(open, want);

        let p = PendingResume { terminal: Uuid::from_u128(reserved_id).to_string(), epoch };
        let shown = list.iter().any(|t| t.id == p.terminal);
        prop_assert_eq!(reserved(Some(&p), now, &list).is_some(), epoch == now && !shown);
        prop_assert_eq!(reserved(None, now, &list), None);
    }

    // Bug: a computer that found the session running already was not believed, and the phone
    // opened a Terminal that is not there; with an older one there was no Terminal at all.
    #[test]
    fn the_answer_names_the_terminal_to_open(answer in prop::option::of(1..9u128), existed: bool, more in "[a-z]{0,4}") {
        let mut v = serde_json::json!({ "pid": 5, "new": more });
        if let Some(t) = answer {
            v["terminal"] = serde_json::json!(Uuid::from_u128(t));
            v["existed"] = existed.into();
        }
        let (id, was) = opened(&v, "asked");
        prop_assert_eq!(id, answer.map_or("asked".to_string(), |t| Uuid::from_u128(t).to_string()));
        prop_assert_eq!(was, answer.is_some() && existed);
    }

    // Bug: a session of an agent the phone cannot resume was offered, and titles were cut in
    // the middle of a character.
    #[test]
    fn a_page_lists_what_can_be_resumed(sessions in prop::collection::vec(("claude|codex|other", "[s]{0,2}", "[aé😀]{0,300}", prop::option::of("[bü]{0,300}")), 0..5)) {
        let page = PastSessionsPage {
            sessions: sessions.iter().map(|(agent, id, title, branch)| ottiri_protocol::msg::PastSession {
                id: id.clone(), agent: agent.clone(), title: title.clone(), modified_ms: 1, message_count: 1, git_branch: branch.clone(),
            }).collect(),
            next: None,
        };
        let shown = page_view(page).sessions;
        let want: Vec<_> = sessions.iter().filter(|s| s.0 != "other" && !s.1.is_empty()).collect();
        prop_assert_eq!(shown.len(), want.len());
        for (s, w) in shown.iter().zip(want) {
            prop_assert_eq!(&s.id, &w.1);
            prop_assert!(w.2.starts_with(&s.title) && s.title.chars().count() == w.2.chars().count().min(PAST_SESSION_TITLE_MAX_CHARS));
            let branch = w.3.clone().filter(|b| !b.is_empty()).map(|b| b.chars().take(PAST_SESSION_BRANCH_MAX_CHARS).collect::<String>());
            prop_assert_eq!(&s.git_branch, &branch);
        }
    }
}
