//! Properties of a Terminal's title that fixed bugs left behind.

use super::*;
use crate::testutil::Fixture;
use crate::{claude, codex};
use ottiri_protocol::agent_control::NOTE;
use proptest::prelude::*;
use serde_json::json;
use std::collections::HashMap;

const ID: &str = "019e0000-0000-7000-8000-000000000001";

fn spec(agent: &str) -> LaunchSpec {
    LaunchSpec {
        agent: Some(agent.into()),
        session_id: Some(ID.into()),
        cwd: "/p".into(),
        ..Default::default()
    }
}

/// The title a listing shows, `None` for the one it makes up.
fn named(title: String) -> Option<String> {
    (title != fallback_title(ID)).then_some(title)
}

fn codex_titles(
    prompts: &[(String, bool)],
    rename: Option<&str>,
) -> (Option<String>, Option<String>) {
    let fx = Fixture::new();
    let mut lines = vec![json!({"type": "session_meta", "payload": {"id": ID, "cwd": "/p"}})];
    for (text, new) in prompts {
        let image = json!({"type": "local_image", "path": "/i.png"});
        lines.push(json!({"type": "event_msg", "payload": if *new {
            let mut content = vec![image];
            if !text.is_empty() {
                content.push(json!({"type": "text", "text": text}));
            }
            json!({"type": "item_completed", "item": {"type": "UserMessage", "content": content}})
        } else {
            json!({"type": "user_message", "message": text, "local_images": ["/i.png"]})
        }}));
    }
    let path = fx.write_jsonl(
        format!("home/.codex/sessions/2026/01/01/rollout-2026-01-01T00-00-00-{ID}.jsonl"),
        &lines,
    );
    let mut names = HashMap::new();
    if let Some(name) = rename {
        fx.write_jsonl(
            "home/.codex/session_index.jsonl",
            &[json!({"id": ID, "thread_name": name})],
        );
        names.insert(ID.to_string(), name.to_string());
    }
    let listed = codex::parse_codex_session(&path, &names).unwrap().title;
    (session_title(&fx.ctx(), &spec("codex")), named(listed))
}

proptest! {
    /// Bug: the title of a Codex Terminal stayed `Session 019e0000` although its session had a
    /// prompt, or got that made-up title for a rename. A Terminal has the title its session is
    /// listed with, and none while the list only makes one up.
    #[test]
    fn a_codex_terminal_has_the_title_of_its_session(
        prompts in proptest::collection::vec(("[a-zä]([a-zä \n]{0,150}[a-zä])?", any::<bool>()), 0..4),
        rename in proptest::option::of(prop_oneof!["[a-z]{1,12}", Just(fallback_title(ID))]),
        note in any::<bool>(),
    ) {
        let mut prompts = prompts;
        if note {
            prompts.insert(0, (format!("{NOTE}Your role is Reviewer now."), false));
        }
        let (terminal, listed) = codex_titles(&prompts, rename.as_deref());
        prop_assert!(!listed.as_ref().is_some_and(|it| it.starts_with('[')));
        prop_assert_eq!(terminal, listed);
    }

    /// The same where a message can be only a picture.
    #[test]
    fn a_picture_before_the_first_words_keeps_the_title(
        prompts in proptest::collection::vec(("([a-z]{1,8})?", any::<bool>()), 0..4),
    ) {
        let (terminal, listed) = codex_titles(&prompts, None);
        prop_assert_eq!(terminal, listed);
    }

    /// Bug: as for Codex. Also a prompt that Claude Code wrote itself never names the Terminal.
    #[test]
    fn a_claude_terminal_has_the_title_of_its_session(
        lines in proptest::collection::vec((0usize..9, "[a-zä]([a-zä ]{0,150}[a-zä])?"), 0..8),
    ) {
        let fx = Fixture::new();
        let user = |text: String| json!({"type": "user", "sessionId": ID, "message": {"role": "user", "content": text}});
        let lines: Vec<Value> = lines.into_iter().map(|(kind, t)| match kind {
            0 => json!({"type": "custom-title", "customTitle": t, "sessionId": ID}),
            1 => json!({"type": "ai-title", "aiTitle": t, "sessionId": ID}),
            2 => json!({"type": "agent-name", "agentName": t, "sessionId": ID}),
            3 => user("<command-name>/clear</command-name>".into()),
            4 => user(format!("<local-command-stdout>{t}</local-command-stdout>")),
            5 => json!({"type": "user", "message": {"content": [{"type": "image"}]}}),
            6 => user(format!("{NOTE}{t}")),
            _ => user(t),
        }).collect();
        let path = fx.write_jsonl(format!("home/.claude/projects/-p/{ID}.jsonl"), &lines);
        let listed = claude::parse_session(&fx.ctx(), &path, "p", "/p").unwrap().title;
        prop_assert!(!listed.starts_with('['));
        prop_assert_eq!(session_title(&fx.ctx(), &spec("claude")), named(listed));
    }
}
