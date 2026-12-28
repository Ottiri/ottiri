//! Properties of reading another agent's conversation that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, list, Bench};
use super::*;
use ottiri_protocol::msg::{ChatEntry, ChatItem};
use proptest::prelude::*;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

/// A Terminal in Claude Code session `s1`, whose conversation is `texts`.
fn talk(texts: &[String]) -> (Bench, Arc<Terminal>, PathBuf) {
    let b = bench();
    let t = list(&b.d, id(0), agent("claude", Some("s1")));
    let dir = b
        .dir
        .path()
        .join(".claude/projects")
        .join(ottiri_core::claude::encode_project_name("/w"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s1.jsonl");
    std::fs::write(&path, texts.iter().map(|t| line(t)).collect::<String>()).unwrap();
    (b, t, path)
}

fn line(text: &str) -> String {
    serde_json::json!({"type": "user", "cwd": "/w", "message": {"role": "user", "content": text}})
        .to_string()
        + "\n"
}

fn read(
    b: &Bench,
    t: &Terminal,
    limit: usize,
    before: Option<String>,
) -> Result<ReadPage, AgentError> {
    let mut p = ReadPage {
        agent_status: None,
        status_at_ms: None,
        permission_prompt: None,
        last_line: None,
        entries: Vec::new(),
        before: None,
        request_pending: false,
        entries_unsupported: None,
        run: t.run,
    };
    page(&b.d, t, &t.spec(), limit, before, &mut p)?;
    Ok(p)
}

fn words(items: &[ChatEntry]) -> Vec<String> {
    items
        .iter()
        .filter_map(|e| match &e.item {
            ChatItem::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// What happens between two pages.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Between {
    Nothing,
    MoreWords,
    /// Other words of the same length, far back.
    RewrittenBack,
    Relaunched,
    /// Another session, and back to this one.
    SessionAndBack,
    /// The same bytes in another file.
    Replaced,
    Shortened,
}

proptest! {
    #![proptest_config(few(96))]
    /// Bug: the next page of a conversation came from another one: after the Terminal was started
    /// again or had been in another session meanwhile, or after an old part of the file had been
    /// rewritten. Pages of one reading fit together, or the reader is told to begin again.
    #[test]
    fn pages_fit_together_or_the_reader_begins_again(
        n in 4usize..14, limit in 1usize..4,
        what in prop::sample::select(vec![
            Between::Nothing, Between::MoreWords, Between::RewrittenBack, Between::Relaunched,
            Between::SessionAndBack, Between::Replaced, Between::Shortened,
        ]),
    ) {
        let texts: Vec<String> = (0..n).map(|i| format!("message {i:03}")).collect();
        let (b, t, path) = talk(&texts);
        let first = read(&b, &t, limit, None).unwrap();
        prop_assert_eq!(words(&first.entries), &texts[n - limit..]);
        let body = std::fs::read_to_string(&path).unwrap();
        let mut now = t.clone();
        match what {
            Between::Nothing => {}
            Between::MoreWords => {
                let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
                f.write_all(line("later").as_bytes()).unwrap();
            }
            Between::RewrittenBack => {
                let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.write_all(body.replace("message 000", "MESSAGE 000").as_bytes()).unwrap();
            }
            Between::Relaunched => now = list(&b.d, id(0), t.spec()),
            Between::SessionAndBack => {
                t.set_record(agent("claude", Some("s2")), Default::default());
                t.set_record(agent("claude", Some("s1")), Default::default());
            }
            Between::Replaced => {
                let other = path.with_extension("new");
                std::fs::write(&other, &body).unwrap();
                std::fs::rename(&other, &path).unwrap();
            }
            Between::Shortened => {
                let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.set_len(line(&texts[0]).len() as u64).unwrap();
            }
        }
        let mut all = first.entries;
        let mut before = first.before;
        prop_assert!(before.is_some());
        while let Some(c) = before.take() {
            match read(&b, &now, limit, Some(c)) {
                Ok(p) => {
                    prop_assert!(matches!(what, Between::Nothing | Between::MoreWords));
                    all.splice(0..0, p.entries);
                    before = p.before;
                }
                Err(e) => {
                    prop_assert!(!matches!(what, Between::Nothing | Between::MoreWords));
                    prop_assert_eq!(e.code, ErrorCode::SessionChanged);
                    return Ok(());
                }
            }
        }
        prop_assert_eq!(words(&all), texts);
    }

    /// Bug: a place in a conversation could be made up or taken from another Terminal.
    #[test]
    fn only_a_place_this_daemon_gave_is_taken(at in any::<prop::sample::Index>(), c in "[A-Za-z0-9._-]") {
        let texts: Vec<String> = (0..6).map(|i| format!("message {i}")).collect();
        let (b, t, _) = talk(&texts);
        let given = read(&b, &t, 2, None).unwrap().before.unwrap();
        let mut forged = given.clone();
        let i = at.index(forged.len());
        forged.replace_range(i..i + 1, &c);
        prop_assert_eq!(read(&b, &t, 2, Some(forged.clone())).is_ok(), forged == given);
        let other = list(&b.d, id(1), t.spec());
        prop_assert_eq!(read(&b, &other, 2, Some(given)).unwrap_err().code, ErrorCode::SessionChanged);
    }
}
