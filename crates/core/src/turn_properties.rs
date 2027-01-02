//! Which message a turn has read: a Claude Code is played that gets messages at any moment and
//! writes its transcript, as 2.1.358 does.

use super::*;
use crate::agent_status::{AgentStatus, Tracker};
use ottiri_protocol::LaunchSpec;
use proptest::prelude::*;
use proptest::sample::select;
use serde_json::json;

#[derive(Debug, Clone)]
enum Step {
    /// The user or Ottiri sends a message.
    Message(&'static str),
    /// Work in the background is over.
    Notice,
    /// A tool ran: the turn takes up what came meanwhile.
    Tool,
    /// The turn ends. `late`: the next one began before the hook client read the transcript.
    Ends { late: bool },
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => select(vec!["fix it", "a\nb", "/review x", "fix it "]).prop_map(Step::Message),
        1 => Just(Step::Notice),
        2 => Just(Step::Tool),
        3 => any::<bool>().prop_map(|late| Step::Ends { late }),
    ]
}

const NOTICE: &str = "<task-notification>\n<task-id>b1</task-id>\n</task-notification>";

#[derive(Default)]
struct Claude {
    lines: Vec<String>,
    queue: VecDeque<&'static str>,
    turns: usize,
    running: bool,
    read: Vec<String>,
}

impl Claude {
    fn write(&mut self, line: Value) {
        self.lines.push(line.to_string());
    }

    fn id(&self) -> String {
        format!("turn-{}", self.turns)
    }

    fn reads(&mut self, text: &str) {
        self.read.extend(claude_user_text(text));
    }

    fn begins(&mut self, text: &str) {
        self.turns += 1;
        self.running = true;
        self.read.clear();
        let id = self.id();
        self.write(
            json!({"type": "user", "promptId": id, "message": {"role": "user", "content": text}}),
        );
        self.write(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "promptId"}]}}));
        self.reads(text);
    }

    fn next(&mut self) {
        if let Some(text) = self.queue.pop_front() {
            self.write(json!({"type": "queue-operation", "operation": "dequeue"}));
            self.begins(text);
        }
    }

    fn tool(&mut self) {
        let id = self.id();
        self.write(json!({"type": "user", "promptId": id, "message": {"content": [{"type": "tool_result", "content": "ok"}]}}));
        for text in std::mem::take(&mut self.queue) {
            self.write(json!({"type": "queue-operation", "operation": "remove", "reason": "absorbed_mid_turn", "content": text}));
            let human = text != NOTICE;
            self.write(
                json!({"type": "attachment", "attachment": {"type": "queued_command",
                "commandMode": "prompt", "prompt": text, "humanTurn": human,
                "origin": {"kind": if human { "human" } else { "task-notification" }}}}),
            );
            self.reads(text);
        }
    }

    fn hook(&self, dir: &Path, event: &str, id: &str, prompt: Option<&str>) -> TurnFacts {
        let path = dir.join("s.jsonl");
        std::fs::write(&path, self.lines.join("\n") + "\n").unwrap();
        let input = json!({"hook_event_name": event, "prompt_id": id, "prompt": prompt,
            "transcript_path": path});
        of_claude(&input.to_string()).unwrap()
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..Default::default() })]
    /// Each message is read by exactly one turn, and until then every end says that it waits.
    /// Each turn has one end, also one that no hook began (#102).
    #[test]
    fn a_message_is_read_in_one_turn_and_each_turn_ends_once(
        steps in prop::collection::vec(step(), 1..25),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut claude = Claude::default();
        let mut tracker = Tracker::new(&LaunchSpec { agent: Some("claude".into()), ..Default::default() });
        for step in steps {
            match step {
                Step::Message(_) | Step::Notice => {
                    let text = if let Step::Message(text) = step { text } else { NOTICE };
                    if claude.running {
                        claude.write(json!({"type": "queue-operation", "operation": "enqueue", "content": text}));
                        claude.queue.push_back(text);
                    } else {
                        claude.begins(text);
                    }
                    // The hook names the turn that runs, whichever reads it.
                    let facts = claude.hook(dir.path(), "UserPromptSubmit", &claude.id(), Some(text));
                    prop_assert_eq!(facts.by_itself, text == NOTICE);
                    prop_assert_eq!(facts.message, claude_user_text(text));
                    prop_assert_eq!((facts.read, facts.waiting), (None, vec![]));
                    tracker.in_turn(facts.id.as_deref());
                    tracker.on_event(AgentStatus::Working).unwrap();
                }
                Step::Tool if claude.running => claude.tool(),
                Step::Ends { late } if claude.running => {
                    let (id, read) = (claude.id(), claude.read.clone());
                    let waiting: Vec<_> = claude.queue.iter().filter_map(|it| claude_user_text(it)).collect();
                    claude.running = false;
                    if late {
                        claude.next();
                    }
                    let facts = claude.hook(dir.path(), "Stop", &id, None);
                    if !late {
                        claude.next();
                    }
                    prop_assert_eq!(facts.read, Some(read));
                    prop_assert_eq!(facts.waiting, waiting);
                    tracker.in_turn(facts.id.as_deref());
                    prop_assert!(tracker.on_turn_end(false).unwrap());
                    prop_assert!(!tracker.on_turn_end(false).unwrap());
                }
                _ => {}
            }
        }
    }

    /// What goes to the Host stays within its limits, and it is the newest.
    #[test]
    fn only_the_newest_messages_are_told(sizes in prop::collection::vec(0usize..40_000, 0..40)) {
        let texts: Vec<String> = sizes.iter().enumerate().map(|(n, size)| format!("{n}é{}", "é".repeat(*size))).collect();
        let payload = json!({"turn-id": "t", "input-messages": texts});
        let read = of_codex(&payload.to_string()).unwrap().read.unwrap();
        prop_assert!(read.len() <= TURN_MESSAGES_MAX);
        prop_assert!(read.iter().map(String::len).sum::<usize>() <= TURN_TEXT_MAX_BYTES);
        prop_assert_eq!(read.is_empty(), texts.is_empty());
        for (told, text) in read.iter().rev().zip(texts.iter().rev()) {
            prop_assert!(text.starts_with(told.as_str()));
            prop_assert!(told.len() == text.len() || told.len() + 1 >= SUBMIT_MAX_BYTES);
        }
    }
}
