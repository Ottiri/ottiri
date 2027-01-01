//! The Conversation of Codex.

use super::*;
use crate::codex;
use crate::last_line::{At, TAIL_WINDOW};

pub(super) struct Codex;

impl Conversation for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn takes(&self) -> Takes {
        Takes::Typed
    }

    fn storage(&self) -> &'static str {
        ".codex/sessions"
    }

    /// The rollout that ends in `-<id>.jsonl`, in a folder per day.
    fn find(
        &self,
        ctx: &HostCtx,
        _: &Path,
        _: &LaunchSpec,
        sid: &str,
        max: usize,
    ) -> Option<PathBuf> {
        codex::rollout_for_within(ctx, sid, max)
    }

    fn items(&self, line: &Value) -> Vec<ChatItem> {
        items(line)
    }

    fn last_said(&self, f: &mut File) -> Option<At> {
        codex::last_line_at_from(f, TAIL_WINDOW)
    }

    /// Its rename (`session_index.jsonl`), else its first prompt.
    fn title(&self, ctx: &HostCtx, sid: &str, lines: Lines) -> Option<String> {
        let mut meta_ok = false;
        let mut first = None;
        for json in lines {
            if json.get("type").and_then(Value::as_str) == Some("session_meta") {
                meta_ok = json["payload"]["id"].as_str() == Some(sid);
                if !meta_ok {
                    return None;
                }
                continue;
            }
            // A picture alone gives no title; the words may come with a later prompt.
            first = codex::message(&json)
                .filter(|m| codex::typed(m) && !m.text.trim().is_empty())
                .map(|m| m.text.trim().replace('\n', " ").chars().take(120).collect());
            if first.is_some() {
                break;
            }
        }
        let renamed = codex::session_names_for(ctx, &[sid]).remove(sid);
        if !meta_ok {
            return None;
        }
        renamed.or(first)
    }

    fn compacted(&self, line: &Value) -> Option<Result<(), String>> {
        (line["type"] == "compacted").then_some(Ok(()))
    }
}

/// The files an `apply_patch` input touches, from its `*** Add/Update/Delete File:` lines.
fn patch_files(patch: &str) -> String {
    patch
        .lines()
        .filter_map(|l| {
            ["*** Add File: ", "*** Update File: ", "*** Delete File: "]
                .iter()
                .find_map(|p| l.strip_prefix(p))
        })
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A Codex tool output: plain text, or JSON `{output, metadata: {exit_code}}`, or an object
/// `{content, success}`, or (0.174) a list of content entries. A non-zero exit code,
/// `success: false` or a script that failed is an error; a command that failed inside a script
/// has a line of its own ([`failed_command`]).
fn output(output: Option<&Value>) -> (String, bool) {
    let (text, error) = output_text(output);
    // What `exec` and `wait` put before the output.
    let Some((head, body)) = text.split_once("\nOutput:\n") else {
        return (text, error);
    };
    let mut lines = head.lines();
    let state = lines.next().unwrap_or_default();
    let script = state == "Script completed"
        || state == "Script failed"
        || state.starts_with("Script running with cell ID ");
    if !script || !lines.all(|l| l.starts_with("Wall time ")) {
        return (text, error);
    }
    let body = body.strip_prefix("Script error:\n").unwrap_or(body);
    // `text(result)`: the output is one of its fields.
    let whole = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        let named = v.get("chunk_id").is_some() || v.get("wall_time_seconds").is_some();
        let out = v.get("output").filter(|_| named)?.as_str()?;
        Some(out.to_string())
    });
    let body = whole.as_deref().unwrap_or(body);
    // The model's scripts often print this last.
    let body = body.strip_suffix("exit_code=0").unwrap_or(body);
    (body.to_string(), error || state == "Script failed")
}

/// A command that Codex ran for the agent and that did not succeed.
fn failed_command(json: &Value) -> Option<ChatItem> {
    let p = json.get("payload")?;
    let item = p.get("item")?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    if s(json, "type")? != "event_msg"
        || s(p, "type")? != "item_completed"
        || s(item, "type")? != "CommandExecution"
        || s(item, "status")? != "failed"
        // The person's own `!command`.
        || s(item, "source").as_deref() == Some("user_shell")
    {
        return None;
    }
    let command = command_line(item.get("command")?.as_array()?)?;
    let code = item.get("exit_code").and_then(Value::as_i64).unwrap_or(-1);
    steps::failed(&command, code).then(|| ChatItem::CommandFailed {
        command: one_line(&command, CHAT_STEP_TEXT_MAX_CHARS),
    })
}

fn output_text(output: Option<&Value>) -> (String, bool) {
    match output {
        Some(Value::String(s)) => {
            if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(s) {
                if let Some(out) = o.get("output").and_then(Value::as_str) {
                    let code = o
                        .get("metadata")
                        .and_then(|m| m.get("exit_code"))
                        .and_then(Value::as_i64);
                    return (out.to_string(), code.is_some_and(|c| c != 0));
                }
            }
            (s.clone(), false)
        }
        Some(Value::Object(o)) => (
            o.get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            o.get("success").and_then(Value::as_bool) == Some(false),
        ),
        // Codex 0.174: content entries, the text ones (`input_text`) joined as they are, the
        // images as `[image]`. They carry no status.
        Some(Value::Array(parts)) => {
            let mut text = String::new();
            for p in parts {
                match p.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text" | "text") => {
                        text.push_str(p.get("text").and_then(Value::as_str).unwrap_or_default());
                    }
                    Some("input_image") => text.push_str("[image]"),
                    _ => {}
                }
            }
            (text, false)
        }
        _ => (String::new(), false),
    }
}

/// Codex's note that a person ended the turn: Esc, or the "No" of an approval.
fn interrupted(json: &Value) -> bool {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    s(json, "type").as_deref() == Some("event_msg")
        && json.get("payload").is_some_and(|p| {
            s(p, "type").as_deref() == Some("turn_aborted")
                && s(p, "reason").as_deref() == Some("interrupted")
        })
}

fn items(json: &Value) -> Vec<ChatItem> {
    if let Some(m) = codex::message(json) {
        // A user message's images show as one `[image]` each after its text, as Claude's do.
        if m.images == 0 {
            return text_item(m.from, &m.text).into_iter().collect();
        }
        let parts: Vec<&str> = (!m.text.trim().is_empty())
            .then_some(m.text.as_str())
            .into_iter()
            .chain(std::iter::repeat_n("[image]", m.images))
            .collect();
        return text_item(m.from, &parts.join("\n\n")).into_iter().collect();
    }
    if interrupted(json) {
        return text_item(Speaker::User, INTERRUPTED).into_iter().collect();
    }
    if let Some(failed) = failed_command(json) {
        return vec![failed];
    }
    // Older versions also write an `event_msg` `context_compacted` for it, which says no more.
    if json.get("type").and_then(Value::as_str) == Some("compacted") {
        let summary = json.get("payload").and_then(|p| p.get("message"));
        return vec![compacted(
            summary.and_then(Value::as_str).unwrap_or_default(),
        )];
    }
    if json.get("type").and_then(Value::as_str) != Some("response_item") {
        return vec![];
    }
    let Some(p) = json.get("payload") else {
        return vec![];
    };
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    let call = s("call_id");
    let item = match s("type") {
        Some("function_call") => {
            let name = s("name").unwrap_or("tool");
            let raw = p.get("arguments");
            let args = match raw {
                Some(Value::String(a)) => serde_json::from_str(a).unwrap_or(Value::Null),
                Some(v) => v.clone(),
                None => Value::Null,
            };
            let input = match raw {
                Some(Value::String(a)) => Some(a.clone()),
                Some(v) => Some(v.to_string()),
                None => None,
            };
            tool_call(call, name, &tool_summary(&args), input.as_deref(), &args)
        }
        Some("local_shell_call") => {
            let action = p.get("action").unwrap_or(&Value::Null);
            let summary = action
                .get("command")
                .and_then(Value::as_array)
                .and_then(|a| command_line(a))
                .unwrap_or_default();
            tool_call(call, "shell", &summary, Some(&action.to_string()), action)
        }
        Some("custom_tool_call") => {
            let name = s("name").unwrap_or("tool");
            let input = s("input").unwrap_or_default();
            let summary = if name == "apply_patch" {
                patch_files(input)
            } else {
                input.to_string()
            };
            tool_call(call, name, &summary, Some(input), &input.into())
        }
        Some("function_call_output" | "custom_tool_call_output") => {
            let (text, error) = output(p.get("output"));
            tool_result(call, &text, error)
        }
        // Messages repeat the event_msg ones (and role `user` holds injected context);
        // reasoning is not shown.
        _ => return vec![],
    };
    vec![item]
}
