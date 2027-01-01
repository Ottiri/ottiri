//! The Conversation of Claude Code.

use super::*;
use crate::claude::encode_project_name;
use crate::last_line::{At, TAIL_WINDOW};

pub(super) struct Claude;

impl Conversation for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn takes(&self) -> Takes {
        Takes::Typed
    }

    fn storage(&self) -> &'static str {
        ".claude/projects"
    }

    /// `<Project>/<id>.jsonl`.
    fn find(
        &self,
        _: &HostCtx,
        root: &Path,
        spec: &LaunchSpec,
        sid: &str,
        _: usize,
    ) -> Option<PathBuf> {
        let project = encode_project_name(&spec.cwd);
        (!project.is_empty()).then(|| root.join(project).join(format!("{sid}.jsonl")))
    }

    fn items(&self, line: &Value) -> Vec<ChatItem> {
        items(line)
    }

    fn link(&self, line: &Value) -> Option<Link> {
        link(line)
    }

    fn last_said(&self, f: &mut File) -> Option<At> {
        crate::claude::last_line_at_from(f, TAIL_WINDOW)
    }

    /// Its `/rename`, branch name or summary, else its first prompt.
    fn title(&self, _: &HostCtx, sid: &str, lines: Lines) -> Option<String> {
        let (mut named, mut agent_name, mut summary, mut first) =
            (None, None, None, None::<String>);
        for json in lines {
            if json
                .get("sessionId")
                .and_then(Value::as_str)
                .is_some_and(|s| s != sid)
            {
                return None;
            }
            let text = |k: &str| json.get(k).and_then(Value::as_str).map(str::to_string);
            match json.get("type").and_then(Value::as_str) {
                Some("custom-title") => named = text("customTitle").or(named),
                Some("agent-name") => agent_name = text("agentName").or(agent_name),
                Some("ai-title") => summary = text("aiTitle").or(summary),
                Some("human" | "user") if first.is_none() => {
                    first = crate::claude::user_prompt(&json).filter(|t| !t.is_empty())
                }
                _ => {}
            }
        }
        [named, agent_name, summary, first]
            .into_iter()
            .flatten()
            .find(|t| !t.is_empty())
    }

    /// What a command printed: a line of its own, of the user or the system.
    fn compacted(&self, line: &Value) -> Option<Result<(), String>> {
        let text = line["content"]
            .as_str()
            .or_else(|| line["message"]["content"].as_str())?;
        if text.starts_with("<local-command-stdout>") {
            return Some(Ok(()));
        }
        let why = text.strip_prefix("<local-command-stderr>")?;
        let why = why.split("</local-command-stderr>").next()?.trim();
        Some(Err(why.strip_prefix("Error: ").unwrap_or(why).to_string()))
    }

    fn keeps(&self) -> bool {
        true
    }

    fn new_session(&self) -> &'static str {
        "/clear"
    }
}

/// The text between `open` and `close` in `s`.
fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let from = s.find(open)? + open.len();
    let len = s[from..].find(close)?;
    Some(&s[from..from + len])
}

/// Text Claude Code wraps around a user message: a slash command shows as `/name args`;
/// command output, reminders and notifications it injects are not the user's words.
pub(crate) fn user_text(s: &str) -> Option<String> {
    let t = s.trim();
    if let Some(name) = between(t, "<command-name>", "</command-name>") {
        let name = name.trim();
        let mut out = if name.starts_with('/') {
            name.to_string()
        } else {
            format!("/{name}")
        };
        if let Some(args) = between(t, "<command-args>", "</command-args>").map(str::trim) {
            if !args.is_empty() {
                out.push(' ');
                out.push_str(args);
            }
        }
        return Some(out);
    }
    const WRAPPERS: &[&str] = &[
        "<local-command-",
        "<system-reminder>",
        "<task-notification>",
        "<command-message>",
        "<user-prompt-submit-hook>",
    ];
    if t.is_empty() || WRAPPERS.iter().any(|w| t.starts_with(w)) {
        return None;
    }
    Some(crate::claude::unwrap_pasted(t).to_string())
}

fn items(json: &Value) -> Vec<ChatItem> {
    if let Some(p) = crate::claude::queued_prompt(json) {
        return self::user_text(p)
            .and_then(|t| text_item(Speaker::User, &t))
            .into_iter()
            .collect();
    }
    let from = match json.get("type").and_then(Value::as_str) {
        Some("user") => Speaker::User,
        Some("assistant") => Speaker::Agent,
        _ => return vec![],
    };
    let flag = |k: &str| json.get(k).and_then(Value::as_bool) == Some(true);
    if flag("isSidechain") {
        return vec![];
    }
    if flag("isCompactSummary") {
        let content = json.get("message").and_then(|m| m.get("content"));
        return vec![compacted(&parts_text(content))];
    }
    if crate::claude::injected(json) {
        return vec![];
    }
    let Some(content) = json.get("message").and_then(|m| m.get("content")) else {
        return vec![];
    };
    let user_text = |s: &str| match from {
        Speaker::User => self::user_text(s),
        Speaker::Agent => Some(s.to_string()),
    };
    if let Some(s) = content.as_str() {
        return user_text(s)
            .and_then(|t| text_item(from, &t))
            .into_iter()
            .collect();
    }
    let Some(parts) = content.as_array() else {
        return vec![];
    };
    let mut items = Vec::new();
    // Adjacent text (and image) parts make one message.
    let mut text: Vec<String> = Vec::new();
    let flush = |text: &mut Vec<String>, items: &mut Vec<ChatItem>| {
        if !text.is_empty() {
            items.extend(text_item(from, &text.join("\n\n")));
            text.clear();
        }
    };
    for p in parts {
        match p.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = p.get("text").and_then(Value::as_str).and_then(user_text) {
                    text.push(t);
                }
            }
            Some("image") => text.push("[image]".into()),
            Some("tool_use") => {
                flush(&mut text, &mut items);
                let input = p.get("input").unwrap_or(&Value::Null);
                items.push(tool_call(
                    p.get("id").and_then(Value::as_str),
                    p.get("name").and_then(Value::as_str).unwrap_or("tool"),
                    &tool_summary(input),
                    (!input.is_null()).then(|| input.to_string()).as_deref(),
                    input,
                ));
            }
            Some("tool_result") => {
                flush(&mut text, &mut items);
                items.push(tool_result(
                    p.get("tool_use_id").and_then(Value::as_str),
                    &parts_text(p.get("content")),
                    p.get("is_error").and_then(Value::as_bool) == Some(true),
                ));
            }
            // Thinking, and anything newer.
            _ => {}
        }
    }
    flush(&mut text, &mut items);
    items
}

fn link(json: &Value) -> Option<Link> {
    let uuid = json.get("uuid")?.as_str()?.to_string();
    // Progress records (older Claude versions gave them uuids) are not part of the tree:
    // Claude does not parent the next line on them.
    if json.get("isSidechain").and_then(Value::as_bool) == Some(true)
        || json.get("type").and_then(Value::as_str) == Some("progress")
    {
        return None;
    }
    let content = json.get("message").and_then(|m| m.get("content"));
    // The summary of a compaction is one too: it goes on from the line it names.
    let is_prompt = json.get("type").and_then(Value::as_str) == Some("user")
        && json.get("isMeta").and_then(Value::as_bool) != Some(true)
        && match content {
            Some(Value::String(_)) => true,
            Some(Value::Array(parts)) => !parts
                .iter()
                .any(|p| p.get("type").and_then(Value::as_str) == Some("tool_result")),
            _ => false,
        };
    let parent = is_prompt.then(|| {
        json.get("parentUuid")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    Some(Link { uuid, parent })
}
