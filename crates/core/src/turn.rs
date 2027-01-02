//! What an agent's own record says of one of its turns ([`TurnFacts`]): which messages it has
//! read, which wait for the next one, and whether it broke off. Read by the hook client, on the
//! Host itself, for every agent in its own way:
//!
//! - **Claude Code**: the hook inputs and the end of the transcript. A hook fires when a message
//!   is handed over, also for one that comes too late for the running turn, so only the
//!   transcript shows what was read.
//! - **Codex**: its `notify` payload lists the messages.
//! - **Pi**: its extension says it ([`of_pi`]).

use crate::chat::claude_user_text;
use ottiri_protocol::msg::{
    TurnBroke, TurnFacts, SUBMIT_MAX_BYTES, TURN_MESSAGES_MAX, TURN_TEXT_MAX_BYTES,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The longest id of a turn that is passed on.
const ID_MAX: usize = 200;
/// How much of the end of a transcript is read.
const TRANSCRIPT_MAX: u64 = 8 * 1024 * 1024;

fn id(v: Option<&Value>) -> Option<String> {
    let id = v?.as_str()?;
    (!id.is_empty() && id.len() <= ID_MAX).then(|| id.to_string())
}

/// `text`, cut to what a message may have. A cut one matches no message of Ottiri's: those fit.
fn cut(text: &str) -> String {
    text[..text.floor_char_boundary(SUBMIT_MAX_BYTES)].to_string()
}

/// The newest of `texts` within the limits, in order.
fn newest(texts: &[String]) -> Vec<String> {
    let mut room = TURN_TEXT_MAX_BYTES;
    let fits = |text: &String| {
        let left = room.checked_sub(text.len());
        room = left.unwrap_or(0);
        left.is_some()
    };
    let mut texts: Vec<String> = texts.iter().rev().map(|text| cut(text)).collect();
    texts.truncate(TURN_MESSAGES_MAX);
    let mut texts: Vec<String> = texts.into_iter().take_while(fits).collect();
    texts.reverse();
    texts
}

/// What Codex's `notify` payload says of the turn that ended.
pub(crate) fn of_codex(payload: &str) -> Option<TurnFacts> {
    let v: Value = serde_json::from_str(payload).ok()?;
    let texts = |list: &Vec<Value>| -> Vec<String> {
        let texts = list.iter().filter_map(Value::as_str);
        texts.map(str::to_string).collect()
    };
    let facts = TurnFacts {
        id: id(v.get("turn-id")),
        read: v
            .get("input-messages")
            .and_then(Value::as_array)
            .map(|list| newest(&texts(list))),
        ..Default::default()
    };
    (facts != TurnFacts::default()).then_some(facts)
}

/// What Pi's extension says, within the limits.
pub(crate) fn of_pi(said: &str) -> Option<TurnFacts> {
    let said: TurnFacts = serde_json::from_str(said).ok()?;
    Some(TurnFacts {
        id: said.id.filter(|id| !id.is_empty() && id.len() <= ID_MAX),
        message: said.message.as_deref().map(cut),
        read: said.read.as_deref().map(newest),
        waiting: newest(&said.waiting),
        ..said
    })
}

/// What a hook input of Claude Code says, with the transcript it names at the end of a turn.
/// `None` for a version that gives its turns no id.
pub(crate) fn of_claude(input: &str) -> Option<TurnFacts> {
    let v: Value = serde_json::from_str(input).ok()?;
    let turn = id(v.get("prompt_id"))?;
    let event = v.get("hook_event_name").and_then(Value::as_str);
    let mut facts = TurnFacts::default();
    match event {
        Some("UserPromptSubmit") => {
            let prompt = v.get("prompt").and_then(Value::as_str).unwrap_or_default();
            facts.by_itself = prompt.trim_start().starts_with("<task-notification>");
            facts.message = claude_user_text(prompt).map(|text| cut(&text));
        }
        Some("Stop" | "StopFailure") => {
            facts.broke = (event == Some("StopFailure")).then_some(TurnBroke::Failed);
            let path = v.get("transcript_path").and_then(Value::as_str);
            let record = path.and_then(|path| tail(Path::new(path)));
            if let Some((read, waiting)) = record.and_then(|record| in_transcript(&record, &turn)) {
                facts.read = Some(newest(&read));
                facts.waiting = newest(&waiting);
            }
        }
        _ => {}
    }
    facts.id = Some(turn);
    Some(facts)
}

/// The last whole lines of the file `path`.
fn tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok().filter(|meta| meta.is_file())?;
    let from = meta.len().saturating_sub(TRANSCRIPT_MAX);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(TRANSCRIPT_MAX).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    match from {
        0 => Some(text.into_owned()),
        _ => text.split_once('\n').map(|(_, whole)| whole.to_string()),
    }
}

/// Which messages turn `turn` has read, and which it has not although Claude Code has them, by
/// the lines of its transcript. `None` when the turn is not there.
///
/// A message that began a turn is a `user` line with the turn's `promptId`, one that the turn
/// took up on its way an attachment after it ([`crate::claude::queued_prompt`]). One that waits
/// was put in the queue (`queue-operation`) and not taken out again. It can be in the next turn
/// already when this is read.
fn in_transcript(lines: &str, turn: &str) -> Option<(Vec<String>, Vec<String>)> {
    let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    let mut queue: VecDeque<String> = VecDeque::new();
    // What this turn has read, once its first line was seen, and what the turns after it have.
    let mut read: Option<Vec<String>> = None;
    let mut after = Vec::new();
    let mut over = false;
    let known = ["\"promptId\"", "\"queued_command\"", "\"queue-operation\""];
    for line in lines.lines() {
        if !known.iter().any(|kind| line.contains(kind)) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if flag(&v, "isSidechain") {
            continue;
        }
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        let said = match text("type") {
            Some("queue-operation") => {
                let content = text("content").unwrap_or_default();
                match text("operation") {
                    Some("enqueue") => queue.push_back(content.to_string()),
                    Some("dequeue") => drop(queue.pop_front()),
                    Some("remove") => {
                        let at = queue.iter().position(|one| one == content);
                        at.and_then(|at| queue.remove(at));
                    }
                    // Back in the input box.
                    Some("popAll") => queue.clear(),
                    _ => {}
                }
                continue;
            }
            Some("user") => {
                match text("promptId") {
                    Some(id) if id == turn => read = read.or(Some(Vec::new())),
                    Some(_) => over |= read.is_some(),
                    None => continue,
                }
                user_message(&v)
            }
            _ => crate::claude::queued_prompt(&v).and_then(claude_user_text),
        };
        match (&mut read, said) {
            (Some(_), Some(said)) if over => after.push(said),
            (Some(read), Some(said)) => read.push(said),
            _ => {}
        }
    }
    let queued = queue.iter().filter_map(|text| claude_user_text(text));
    after.extend(queued);
    Some((read?, after))
}

/// The text of a message on a `user` line, if it is one.
fn user_message(v: &Value) -> Option<String> {
    if crate::claude::injected(v) {
        return None;
    }
    let content = v.get("message")?.get("content")?;
    if let Some(text) = content.as_str() {
        return claude_user_text(text);
    }
    let texts = content.as_array()?.iter();
    let texts: Vec<String> = texts
        .filter_map(|part| claude_user_text(part.get("text")?.as_str()?))
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

#[cfg(test)]
#[path = "turn_properties.rs"]
mod properties;
