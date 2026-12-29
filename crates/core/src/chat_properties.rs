//! Properties of the Conversation that fixed bugs left behind.

use super::*;
use crate::testutil::Fixture;
use proptest::prelude::*;
use serde_json::json;

/// What happens in a Claude Code session, as far as its file shows it.
#[derive(Debug, Clone)]
enum Op {
    Ask,
    Answer,
    /// The user goes back to one of the prompts shown and asks something else.
    Rewind(prop::sample::Index),
    /// The user stops the agent.
    Interrupt,
    /// A line of the tree that shows nothing.
    TurnEnd,
    /// A line that is not part of the conversation's tree.
    Snapshot,
    Progress,
    /// Claude Code makes room: a boundary, then its summary in the user's name.
    Compact,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => Just(Op::Ask),
        4 => Just(Op::Answer),
        2 => any::<prop::sample::Index>().prop_map(Op::Rewind),
        1 => Just(Op::Interrupt),
        1 => Just(Op::TurnEnd),
        1 => Just(Op::Snapshot),
        1 => Just(Op::Progress),
        1 => Just(Op::Compact),
    ]
}

/// The lines Claude Code appends for `ops`, which of them rewind, and the texts the user then
/// sees in the terminal.
fn session(ops: &[Op]) -> (Vec<String>, Vec<bool>, Vec<String>) {
    let mut active: Vec<(String, bool)> = Vec::new();
    let (mut lines, mut rewinds) = (Vec::new(), Vec::new());
    for (n, op) in ops.iter().enumerate() {
        let id = format!("n{n}");
        let mut rewind = false;
        if let Op::Rewind(to) = op {
            let prompts: Vec<usize> = (0..active.len()).filter(|i| active[*i].1).collect();
            if !prompts.is_empty() {
                active.truncate(prompts[to.index(prompts.len())]);
                rewind = true;
            }
        }
        let parent = active.last().map(|a| a.0.clone());
        let line = match op {
            Op::Ask | Op::Rewind(_) => {
                active.push((id.clone(), true));
                json!({"type": "user", "uuid": id, "parentUuid": parent,
                    "message": {"role": "user", "content": id}})
            }
            Op::Answer => {
                active.push((id.clone(), false));
                json!({"type": "assistant", "uuid": id, "parentUuid": parent,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": id}]}})
            }
            Op::Interrupt => {
                active.push((id.clone(), false));
                json!({"type": "user", "uuid": id, "parentUuid": parent,
                    "message": {"role": "user", "content": [{"type": "text", "text": id}]}})
            }
            Op::TurnEnd => {
                let id = format!("end{n}");
                active.push((id.clone(), false));
                json!({"type": "system", "subtype": "turn_duration", "uuid": id, "parentUuid": parent})
            }
            Op::Snapshot => json!({"type": "file-history-snapshot", "messageId": id}),
            Op::Progress => {
                json!({"type": "progress", "uuid": id, "parentUuid": parent, "data": {}})
            }
            Op::Compact => {
                let edge = format!("edge{n}");
                let line = json!({"type": "system", "subtype": "compact_boundary", "uuid": edge,
                    "parentUuid": null, "logicalParentUuid": parent});
                lines.push(format!("{line}\n"));
                rewinds.push(false);
                active.push((id.clone(), false));
                json!({"type": "user", "uuid": id, "parentUuid": edge, "isCompactSummary": true,
                    "isVisibleInTranscriptOnly": true, "message": {"role": "user", "content": id}})
            }
        };
        lines.push(format!("{line}\n"));
        rewinds.push(rewind);
    }
    let shown = active.into_iter().map(|a| a.0);
    let shown = shown.filter(|id| !id.starts_with("end")).collect();
    (lines, rewinds, shown)
}

fn texts(items: &[ChatEntry]) -> Vec<String> {
    let text = |e: &ChatEntry| match &e.item {
        ChatItem::User { text, .. } | ChatItem::Agent { text, .. } => text.clone(),
        ChatItem::Compacted { summary, .. } => summary.clone(),
        other => format!("{other:?}"),
    };
    items.iter().map(text).collect()
}

/// Every page before `upper`, oldest first, and the newest uuid the first one gives.
fn pages(f: &mut File, mut upper: u64, limit: usize, b: Bounds) -> (Vec<String>, Option<String>) {
    let (mut seen, mut back, mut newest) = (Vec::new(), Back::Free, None);
    for n in 0.. {
        let page = page_with(f, ChatAgent::Claude, 1, upper, limit, back, b);
        let mut all = texts(&page.items);
        all.append(&mut seen);
        seen = all;
        if n == 0 {
            newest = page.newest;
        }
        back = page.back;
        match page.before {
            Some(at) => {
                assert!(at < upper, "a page goes back");
                upper = at;
            }
            None => break,
        }
    }
    (seen, newest)
}

proptest! {
    /// Bug: after the user went back to an earlier message, the Conversation still showed what was
    /// taken back. Pages of any size show exactly the branch the session is on; what is appended
    /// follows it, and the reader starts over when, and only when, the user goes back.
    #[test]
    fn the_conversation_is_the_branch_the_session_is_on(
        ops in proptest::collection::vec(op(), 1..24), cut in any::<prop::sample::Index>(),
        limit in 1usize..6, chunk in 16usize..700, scan in 1u64..5,
    ) {
        let (lines, rewinds, want) = session(&ops);
        let fx = Fixture::new();
        let path = fx.write("s.jsonl", lines.concat());
        let mut f = File::open(path).unwrap();
        let end = lines.concat().len() as u64;
        // A page may stop anywhere in a long abandoned branch.
        let b = Bounds { chunk, max_line: 400, page_scan: scan * 800, forward_scan: scan * 800, bytes: 1 << 20 };
        prop_assert_eq!(&pages(&mut f, end, limit, b).0, &want);

        let cut = cut.index(lines.len() + 1);
        let mut from = lines[..cut].concat().len() as u64;
        let (mut shown, _) = pages(&mut f, from, limit, b);
        let mut last = page_with(&mut f, ChatAgent::Claude, 1, from, 1000, Back::Free, BOUNDS).newest;
        let fork = loop {
            let read = read_forward_with(&mut f, ChatAgent::Claude, 1, from, end, limit, last, b);
            shown.extend(texts(&read.items));
            if read.fork || !read.more {
                break read.fork;
            }
            (from, last) = (read.next, read.last);
        };
        prop_assert_eq!(fork, rewinds[cut..].contains(&true));
        if !fork {
            prop_assert_eq!(shown, want);
        }
    }

    /// Bug: a pasted message showed Claude Code's `<pasted_content>` tags, and what the user wrote
    /// while Claude Code worked did not show at all, again so when 2.1.345 changed its record. The
    /// Conversation has every message as it was written; what other senders queue is not the user's.
    #[test]
    fn a_message_shows_as_the_user_wrote_it(
        text in "[a-zä]([a-zä <>/\n]{0,30}[a-zä])?", id in "[0-9a-f]{4}",
        pasted in any::<bool>(), way in 0usize..6,
    ) {
        let raw = if pasted {
            format!("<pasted_content id=\"{id}\">\n{text}\n</pasted_content id=\"{id}\">")
        } else {
            text.clone()
        };
        let queued = |mark: Value| {
            let mut a = json!({"type": "queued_command", "commandMode": "prompt", "prompt": raw});
            for (k, v) in mark.as_object().unwrap() {
                a[k] = v.clone();
            }
            json!({"type": "attachment", "attachment": a})
        };
        let (line, own) = match way {
            0 => (json!({"type": "user", "message": {"role": "user", "content": raw}}), true),
            1 => (queued(json!({"origin": {"kind": "human"}, "humanTurn": true})), true),
            2 => (queued(json!({"humanTurn": true})), true),
            3 => (queued(json!({"origin": {"kind": "peer"}, "humanTurn": true})), false),
            4 => (queued(json!({"origin": {"kind": "task-notification"}})), false),
            _ => (queued(json!({})), false),
        };
        let items = items_from_line(ChatAgent::Claude, &line, 1, 0);
        prop_assert_eq!(texts(&items), if own { vec![text.clone()] } else { vec![] });
        // The last line under the session's name is the same message.
        let fx = Fixture::new();
        let path = fx.write_jsonl("s.jsonl", &[line]);
        let last = crate::claude::last_line_at_from(&mut File::open(path).unwrap(), 1 << 20);
        let want = text.split_whitespace().collect::<Vec<_>>().join(" ");
        prop_assert_eq!(last.map(|l| l.0.text), own.then_some(want));
    }

    /// The other side of the property above: only the exact form that Claude Code writes is taken
    /// off, a tag that the user typed stays.
    #[test]
    fn a_typed_tag_stays(
        id in "[0-9a-f]{4}", other in "[0-9a-f]{4}|[0-9A-F]{3}|[a-z]{5}", text in "[a-z]{1,8}",
        around in prop_oneof![Just(("x ", "")), Just(("", " x")), Just(("", ""))],
    ) {
        prop_assume!(id != other);
        let typed = if around == ("", "") {
            format!("<pasted_content id=\"{id}\">\n{text}\n</pasted_content id=\"{other}\">")
        } else {
            format!("{}<pasted_content id=\"{id}\">\n{text}\n</pasted_content id=\"{id}\">{}", around.0, around.1)
        };
        let line = json!({"type": "user", "message": {"role": "user", "content": typed}});
        prop_assert_eq!(texts(&items_from_line(ChatAgent::Claude, &line, 1, 0)), vec![typed]);
    }

    /// Bug: the summary that Claude Code writes when it compacts a conversation showed as a long
    /// message of the user, as the last line of the session, in its count and as its title.
    /// Nothing that the user typed goes missing for it.
    #[test]
    fn a_compaction_is_nobodys_message(
        said in proptest::collection::vec((any::<bool>(), any::<bool>(), "[a-z]{1,12}"), 1..12),
    ) {
        let line = |(n, (summary, parts, text)): (usize, &(bool, bool, String))| {
            let text = format!("{text}{n}");
            let content = if *parts { json!([{"type": "text", "text": text}]) } else { json!(text) };
            let mut line = json!({"type": "user", "message": {"role": "user", "content": content}});
            if *summary {
                line["isCompactSummary"] = json!(true);
            }
            (*summary, text, line)
        };
        let lines: Vec<_> = said.iter().enumerate().map(line).collect();
        for (summary, text, line) in &lines {
            let want = if *summary {
                ChatItem::Compacted { summary: text.clone(), truncated: false }
            } else {
                ChatItem::User { text: text.clone(), truncated: false, from: None }
            };
            let items: Vec<_> = items_from_line(ChatAgent::Claude, line, 1, 0).into_iter().map(|e| e.item).collect();
            prop_assert_eq!(items, vec![want]);
            prop_assert_eq!(crate::claude::user_prompt(line), (!summary).then(|| text.clone()));
        }
        let fx = Fixture::new();
        let all: Vec<_> = lines.iter().map(|l| l.2.clone()).collect();
        let path = fx.write_jsonl("s.jsonl", &all);
        let last = crate::claude::last_line_at_from(&mut File::open(path).unwrap(), 1 << 20);
        let want = lines.iter().rev().find(|l| !l.0).map(|l| l.1.clone());
        prop_assert_eq!(last.map(|l| l.0.text), want);
    }
}
