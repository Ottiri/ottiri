//! Properties of the Claude Code readers that fixed bugs left behind.

use super::*;
use crate::testutil::Fixture;
use proptest::prelude::*;
use serde_json::{json, Value};
use std::time::Duration;

fn parsed(fx: &Fixture, lines: &[Value]) -> SessionInfo {
    let path = fx.write_jsonl("home/.claude/projects/-p/abcdef123456.jsonl", lines);
    parse_session(&fx.ctx(), &path, "p", "/p").unwrap()
}

fn user(content: Value) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": content}})
}

/// A command, as Claude Code writes it.
fn command(name: &str, args: &str) -> String {
    format!(
        "<command-name>/{name}</command-name>\n            \
         <command-message>{name}</command-message>\n            \
         <command-args>{args}</command-args>"
    )
}

/// What Claude Code writes as a user message although the user did not type it.
fn injected() -> impl Strategy<Value = Value> {
    ("[a-z]{0,8}", 0usize..9).prop_map(|(t, kind)| {
        let mut line = user(json!(match kind {
            0 => format!("<local-command-stdout>{t}</local-command-stdout>"),
            1 => format!("<system-reminder>{t}</system-reminder>"),
            2 => format!("<task-notification>{t}</task-notification>"),
            3 => command("clear", ""),
            4 => return user(json!([{"type": "tool_result", "tool_use_id": "t", "content": t}])),
            5 => return user(json!([{"type": "text", "text": format!("<system-reminder>{t}")}])),
            6 => format!("<local-command-caveat>{t}</local-command-caveat>"),
            _ => t,
        }));
        match kind {
            7 => line["isMeta"] = json!(true),
            8 => line["isSidechain"] = json!(true),
            _ => {}
        }
        line
    })
}

/// A prompt the user typed and the line it is in: plain, in parts after a reminder, pasted, or a
/// command.
fn typed() -> impl Strategy<Value = (String, Value)> {
    ("[a-zä]([a-zä ]{0,20}[a-zä])?", "[0-9a-f]{4}", 0usize..5).prop_map(
        |(t, id, kind)| match kind {
            0 => (t.clone(), user(json!(t))),
            1 => (t.clone(), user(json!([{"type": "text", "text": t}]))),
            2 => (
                t.clone(),
                user(
                    json!([{"type": "text", "text": "<system-reminder>x</system-reminder>"},
                {"type": "text", "text": t}]),
                ),
            ),
            3 => (
                t.clone(),
                user(json!(format!(
                    "<pasted_content id=\"{id}\">\n{t}\n</pasted_content id=\"{id}\">"
                ))),
            ),
            _ => (format!("/review {t}"), user(json!(command("review", &t)))),
        },
    )
}

proptest! {
    /// Bug: `.` and `_` in a folder's name were kept, so the sessions of such a project were not
    /// found. Claude Code replaces every character that is not an ASCII letter or digit.
    #[test]
    fn a_project_folder_has_only_letters_digits_and_dashes(cwd in "([/\\\\:._ -]|[a-zA-Z0-9]|\\PC){0,60}") {
        let folder = encode_project_name(&cwd);
        prop_assert!(folder.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{folder}");
        prop_assert_eq!(folder.chars().count(), cwd.chars().count());
        for (from, to) in cwd.chars().zip(folder.chars()) {
            prop_assert_eq!(to, if from.is_ascii_alphanumeric() { from } else { '-' });
        }
    }
    /// Bug: Claude Code writes one answer as a line for each of its parts, all with the same
    /// usage, and every line was counted, so the Tokens view showed a multiple. Each answer counts
    /// once, however its lines are split and mixed.
    #[test]
    fn an_answer_counts_its_tokens_once(
        answers in proptest::collection::vec((proptest::array::uniform4(0u64..1000), 1usize..5, 1u32..4), 1..6),
        order in any::<u64>(),
    ) {
        let mut lines: Vec<Value> = Vec::new();
        for (n, ([input, created, read, output], parts, day)) in answers.iter().enumerate() {
            for part in 0..*parts {
                lines.push(json!({"type": "assistant", "timestamp": format!("2026-01-0{day}T10:00:00Z"),
                    "message": {"id": format!("msg_{n}"), "model": "claude-x",
                        "content": [{"type": "text", "text": format!("{part}")}],
                        "usage": {"input_tokens": input, "cache_creation_input_tokens": created,
                            "cache_read_input_tokens": read, "output_tokens": output}}}));
            }
        }
        // Parallel answers can stand between each other.
        lines.sort_by_key(|l| (l.to_string().len() as u64).wrapping_mul(order | 1) % 7);
        let s = parsed(&Fixture::new(), &lines);
        let sum = |k: usize| answers.iter().map(|a| a.0[k]).sum::<u64>();
        let got = [s.total_input_tokens, s.total_cache_creation_tokens, s.total_cache_read_tokens, s.total_output_tokens];
        prop_assert_eq!(got, [sum(0), sum(1), sum(2), sum(3)]);
        for k in 0..4 {
            prop_assert_eq!(s.daily_tokens.values().map(|d| d[k]).sum::<u64>(), sum(k));
        }
    }

    /// Bug: a session after /clear was named by the text Claude Code puts there, and that text and
    /// tool results counted as messages. A session is named by the first prompt the user typed, and
    /// only those count.
    #[test]
    fn a_session_is_named_and_counted_by_what_the_user_typed(
        lines in proptest::collection::vec(
            prop_oneof![injected().prop_map(|l| (None, l)), typed().prop_map(|(t, l)| (Some(t), l))], 0..10),
    ) {
        let written: Vec<Value> = lines.iter().map(|l| l.1.clone()).collect();
        let prompts: Vec<&String> = lines.iter().filter_map(|l| l.0.as_ref()).collect();
        let s = parsed(&Fixture::new(), &written);
        prop_assert_eq!(s.message_count, prompts.len());
        prop_assert_eq!(s.title, prompts.first().map_or("Session abcdef12".into(), |p| p.to_string()));
    }

    /// Bug: every session of a project was parsed again every few seconds, tens of megabytes. A
    /// file whose time did not change is not read again; one that changed is.
    #[test]
    fn an_unchanged_session_is_read_once(first in "[a-m]{5}", second in "[n-z]{5}", later in 0u64..3) {
        let fx = Fixture::new();
        let rel = "home/.claude/projects/-p/abcdef123456.jsonl";
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let title = |text: &str, at: SystemTime| {
            let path = fx.write_jsonl(rel, &[user(json!(text))]);
            fx.set_mtime(&path, at);
            parse_session(&fx.ctx(), &path, "p", "/p").unwrap().title
        };
        prop_assert_eq!(title(&first, at), first.clone());
        let now = title(&second, at + Duration::from_secs(later));
        prop_assert_eq!(now, if later == 0 { first } else { second });
    }
}
