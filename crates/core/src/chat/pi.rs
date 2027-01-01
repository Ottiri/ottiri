//! The Conversation of Pi.

use super::*;
use crate::last_line::{newest_in_tail_at, At, TAIL_WINDOW};
use crate::pi;
use ottiri_protocol::agent_control::NOTE;

pub(super) struct Pi;

impl Conversation for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }

    /// Its extension, `pi_status.js`, asks for them.
    fn takes(&self) -> Takes {
        Takes::Inbox
    }

    fn storage(&self) -> &'static str {
        ".pi/agent/sessions"
    }

    /// The one file of the Project whose header names it.
    fn find(
        &self,
        ctx: &HostCtx,
        _: &Path,
        spec: &LaunchSpec,
        sid: &str,
        max: usize,
    ) -> Option<PathBuf> {
        let mut budget = pi::LookupBudget::default();
        budget.entries = budget.entries.min(max);
        match pi::lookup_session(ctx, &spec.cwd, sid, &mut budget) {
            pi::PiLookup::Here(path) => Some(path),
            _ => None,
        }
    }

    fn items(&self, line: &Value) -> Vec<ChatItem> {
        items(line)
    }

    fn link(&self, line: &Value) -> Option<Link> {
        link(line)
    }

    fn last_said(&self, f: &mut File) -> Option<At> {
        newest_in_tail_at(f, TAIL_WINDOW, pi::said)
    }

    /// Its `/name`, else its first prompt.
    fn title(&self, _: &HostCtx, sid: &str, lines: Lines) -> Option<String> {
        let (mut named, mut first) = (None, None);
        for json in lines {
            if json["type"] == "session" && json["id"] != sid {
                return None;
            }
            if json["type"] == "session_info" {
                named = json["name"].as_str().map(|n| n.trim().to_string());
            }
            if first.is_none() {
                first = pi::said(&json)
                    .filter(|(from, text)| *from == Speaker::User && !text.starts_with(NOTE))
                    .map(|(_, text)| text.trim().replace('\n', " ").chars().take(120).collect());
            }
        }
        named.filter(|n| !n.is_empty()).or(first)
    }

    fn compacted(&self, line: &Value) -> Option<Result<(), String>> {
        (line["type"] == "compaction").then_some(Ok(()))
    }

    fn keeps(&self) -> bool {
        true
    }
}

fn items(json: &Value) -> Vec<ChatItem> {
    match json["type"].as_str() {
        Some("message") => {}
        Some("compaction") => {
            return vec![compacted(json["summary"].as_str().unwrap_or_default())];
        }
        _ => return vec![],
    }
    let m = &json["message"];
    let from = match m["role"].as_str() {
        Some("user") => Speaker::User,
        Some("assistant") => Speaker::Agent,
        Some("toolResult") => {
            return vec![tool_result(
                m["toolCallId"].as_str(),
                &parts_text(m.get("content")),
                m["isError"] == true,
            )];
        }
        // The instructions, the person's own `!command`, what extensions keep.
        _ => return vec![],
    };
    if let Some(s) = m["content"].as_str() {
        return text_item(from, s).into_iter().collect();
    }
    let mut items = Vec::new();
    let mut text: Vec<&str> = Vec::new();
    for p in m["content"].as_array().into_iter().flatten() {
        match p["type"].as_str() {
            Some("text") => text.extend(p["text"].as_str().filter(|t| !t.trim().is_empty())),
            Some("image") => text.push("[image]"),
            Some("toolCall") => {
                items.extend(text_item(from, &std::mem::take(&mut text).join("\n\n")));
                let args = &p["arguments"];
                items.push(tool_call(
                    p["id"].as_str(),
                    p["name"].as_str().unwrap_or("tool"),
                    &tool_summary(args),
                    (!args.is_null()).then(|| args.to_string()).as_deref(),
                    args,
                ));
            }
            // Thinking, and anything newer.
            _ => {}
        }
    }
    items.extend(text_item(from, &text.join("\n\n")));
    match m["stopReason"].as_str() {
        Some("aborted") => items.extend(text_item(Speaker::User, INTERRUPTED)),
        // Pi shows it in place of an answer, and nothing else says why there is none.
        Some("error") => items.extend(text_item(
            Speaker::Agent,
            m["errorMessage"]
                .as_str()
                .unwrap_or("The model gave no answer."),
        )),
        _ => {}
    }
    items
}

fn link(json: &Value) -> Option<Link> {
    // The header has an id too, but no parent.
    let parent = json.get("parentId")?;
    Some(Link {
        uuid: json["id"].as_str()?.to_string(),
        parent: Some(parent.as_str().map(str::to_string)),
    })
}

/// Stands for the file of a Pi session that has none yet: Pi writes it with its first answer,
/// and only then is the time in its name known. [`is_coming`] knows it again.
pub fn coming_file(ctx: &HostCtx, spec: &LaunchSpec) -> Option<SessionFile> {
    let agent = chat_agent(spec).filter(|a| *a == ChatAgent::Pi)?;
    let sid = stream_session(spec)?;
    let root = ctx.home()?.join(".pi/agent/sessions");
    let path = root.join(format!("*_{sid}.jsonl"));
    Some(SessionFile { agent, root, path })
}

/// Whether `path` is what [`coming_file`] gave for the session whose file is `sf`.
pub fn is_coming(path: &str, sf: &SessionFile) -> bool {
    let id = |p: &std::path::Path| {
        let name = p.file_name()?.to_str()?;
        name.split_once('_').map(|(_, id)| id.to_string())
    };
    let path = std::path::Path::new(path);
    sf.agent == ChatAgent::Pi
        && path.parent() == Some(&sf.root)
        && path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("*_"))
        && id(path).is_some_and(|it| id(&sf.path) == Some(it))
}
