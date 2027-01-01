//! A new chat from the phone: the Projects a Host's agents know, and starting Claude Code,
//! Codex or Pi in one of them with a first message (`term.open` with `firstMessage`).
//!
//! - **Projects** merge the Daemon's `list_claude_projects` and `list_codex_projects` (both
//!   allowed for a Mobile). The Daemon accepts a Mobile's `term.open` only in a Project its
//!   history knows, so the phone offers no other directory.
//! - **Only with the capability.** An older Daemon ignores `firstMessage` and would start a
//!   chat without it: a start needs `term.first-message` (Unix Hosts only).
//! - **No guard-rail change.** A new chat never sets `skipPermissions`: changing that is a
//!   Relaunch behind a biometric check.
//! - **Outcome unknown.** A `term.open` that was sent without an answer (or that the Daemon
//!   calls `open-indeterminate:`) may have started the chat: [`FfiError::is_indeterminate`].

use crate::error::FfiError;
use crate::hosts::now_ms;
use crate::request::{self, LIST_TIMEOUT};
use crate::ring::Core;
use crate::types::ProjectView;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{ClientMsg, OpenSpec, FIRST_MESSAGE_MAX_BYTES};
use ottiri_protocol::LaunchSpec;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// The capability a start needs (see the module docs); gated through
/// [`crate::caps::HostFeatures::new_chat`].
pub(crate) const FIRST_MESSAGE: &str = crate::caps::TERM_FIRST_MESSAGE;

/// The agents a new chat can run.
pub(crate) const AGENTS: [&str; 3] = ["claude", "codex", "pi"];

/// What a Host needs to start or resume `agent`, past what every start needs.
pub(crate) fn needs(agent: &str) -> &'static [&'static str] {
    match agent {
        "pi" => &[cap::AGENT_PI],
        _ => &[],
    }
}

/// The title the Desktop gives a new chat's Tab until its title sync names it.
const NEW_CHAT_TITLE: &str = "New Chat";

/// The size a new chat's PTY starts at (a Desktop that attaches resizes it).
const COLS: u16 = 120;
const ROWS: u16 = 40;

/// The Projects Host `host` can start a chat in, the most recently used first. One failed
/// list is tolerated (the other agent's Projects are shown); both failing is an error.
pub(crate) async fn list_projects(
    core: Arc<Core>,
    host: String,
) -> Result<Vec<ProjectView>, FfiError> {
    let mut pi = false;
    let t = request::target_checked(&core, &host, &[], |h| {
        pi = h.features().pi;
        Ok(())
    })?;
    let ask = |method: &str| ClientMsg::Call {
        method: method.into(),
        params: json!({}),
    };
    // Both are in flight before either is awaited.
    let claude = t
        .channel
        .request(&ask("list_claude_projects"), LIST_TIMEOUT);
    let codex = t.channel.request(&ask("list_codex_projects"), LIST_TIMEOUT);
    let pi = pi.then(|| t.channel.request(&ask("list_pi_projects"), LIST_TIMEOUT));
    let claude = request::read_outcome(claude.await);
    let codex = request::read_outcome(codex.await);
    let pi = match pi {
        Some(pi) => request::read_outcome(pi.await).unwrap_or(Value::Null),
        None => Value::Null,
    };
    match (claude, codex) {
        (Err(e), Err(_)) => Err(e),
        (a, b) => Ok(merge_projects(
            &a.unwrap_or(Value::Null),
            &b.unwrap_or(Value::Null),
            &pi,
        )),
    }
}

/// Merges the lists by exact path: the newest use wins, the agents are ordered by their
/// own newest use. Malformed entries are skipped.
pub(crate) fn merge_projects(claude: &Value, codex: &Value, pi: &Value) -> Vec<ProjectView> {
    struct P {
        name: Option<String>,
        uses: Vec<(String, &'static str)>,
    }
    let mut by_path: HashMap<String, P> = HashMap::new();
    let mut order: Vec<String> = vec![];
    for (list, agent) in [(claude, "claude"), (codex, "codex"), (pi, "pi")] {
        let Some(items) = list.as_array() else {
            continue;
        };
        for it in items {
            let Some(path) = it
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
            else {
                continue;
            };
            let last = it
                .get("last_active")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = it
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            let p = by_path.entry(path.to_string()).or_insert_with(|| {
                order.push(path.to_string());
                P {
                    name: None,
                    uses: vec![],
                }
            });
            if p.name.is_none() {
                p.name = name;
            }
            match p.uses.iter_mut().find(|(_, a)| *a == agent) {
                Some(u) if u.0 < last => u.0 = last,
                Some(_) => {}
                None => p.uses.push((last, agent)),
            }
        }
    }
    let mut out: Vec<ProjectView> = order
        .into_iter()
        .map(|path| {
            let mut p = by_path.remove(&path).expect("listed");
            // Newest first; a tie keeps Claude Code before Codex.
            p.uses.sort_by(|a, b| b.0.cmp(&a.0));
            ProjectView {
                name: p.name.unwrap_or_else(|| basename(&path)),
                last_active: p.uses.first().map(|u| u.0.clone()).unwrap_or_default(),
                agents: p.uses.iter().map(|u| u.1.to_string()).collect(),
                path,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.last_active
            .cmp(&a.last_active)
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

pub(crate) fn basename(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Why a first message cannot be sent, if it cannot (the Daemon checks the same).
pub(crate) fn check_message(m: &str) -> Result<(), FfiError> {
    if m.trim().is_empty() {
        return Err(FfiError::internal("the first message is blank"));
    }
    if m.len() > FIRST_MESSAGE_MAX_BYTES {
        return Err(FfiError::internal("the first message is too long"));
    }
    if m.contains('\0') {
        return Err(FfiError::internal("the first message contains NUL"));
    }
    Ok(())
}

pub(crate) fn random_uuid() -> Result<uuid::Uuid, FfiError> {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).map_err(FfiError::internal)?;
    Ok(uuid::Builder::from_random_bytes(b).into_uuid())
}

/// What a start sends: a new direct `agent` chat in `cwd` titled `title` (on session
/// `session`), with `first_message` (a new chat) or without (a resumed session,
/// [`crate::history`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_spec(
    terminal: uuid::Uuid,
    session: Option<String>,
    cwd: &str,
    agent: &str,
    first_message: Option<&str>,
    title: &str,
    project_name: &str,
    created_at_ms: u64,
) -> OpenSpec {
    let mut meta = Map::new();
    meta.insert("title".into(), json!(title));
    let project = if project_name.trim().is_empty() {
        basename(cwd)
    } else {
        project_name.to_string()
    };
    meta.insert("projectName".into(), json!(project));
    meta.insert("createdAt".into(), json!(created_at_ms));
    OpenSpec {
        terminal,
        launch: LaunchSpec {
            agent: Some(agent.into()),
            session_id: session,
            cwd: cwd.into(),
            shell_mode: Some("claude".into()),
            // Never set here (see the module docs).
            skip_permissions: None,
            ..Default::default()
        },
        cols: COLS,
        rows: ROWS,
        meta,
        first_message: first_message.map(str::to_string),
        // A new chat never adopts; a resume sets it when the Host can ([`crate::history`]).
        adopt_existing: false,
    }
}

/// Starts `agent` in `cwd` on Host `host` with `first_message`; the new Terminal's id.
/// `chosen`: the Project a person chose, empty for none; without it the folder's. `role`: its
/// agent's role, if it gets one. On success the Host becomes the default of the next new chat.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn start_chat(
    core: Arc<Core>,
    host: String,
    cwd: String,
    agent: String,
    first_message: String,
    project_name: String,
    chosen: Option<String>,
    role: Option<String>,
) -> Result<String, FfiError> {
    if !AGENTS.contains(&agent.as_str()) {
        return Err(FfiError::internal(format!("cannot start {agent}")));
    }
    if cwd.is_empty() {
        return Err(FfiError::internal("no project"));
    }
    check_message(&first_message)?;
    let mut needs = vec![FIRST_MESSAGE];
    needs.extend(self::needs(&agent));
    needs.extend(chosen.as_ref().map(|_| crate::projects::PROJECTS));
    needs.extend(role.as_ref().map(|_| crate::roles::ROLES));
    let manager = role.as_deref() == Some(ottiri_protocol::roles::MANAGER);
    needs.extend(manager.then_some(ottiri_protocol::cap::MANAGER));
    let t = request::target(&core, &host, &needs)?;
    if let Some(id) = &chosen {
        crate::projects::bring(&core, &t, id).await?;
    }
    if let Some(id) = &role {
        crate::projects::bring_role(&core, &t, id).await?;
    }
    let terminal = random_uuid()?;
    // Claude Code and Pi take the session id they will write; Codex picks its own.
    let session = if agent != "codex" {
        Some(random_uuid()?.to_string())
    } else {
        None
    };
    let mut spec = open_spec(
        terminal,
        session,
        &cwd,
        &agent,
        Some(&first_message),
        NEW_CHAT_TITLE,
        &project_name,
        now_ms(),
    );
    if let Some(id) = chosen {
        let meta = ottiri_protocol::projects::META;
        spec.meta.insert(meta.into(), id.into());
    }
    if let Some(id) = role {
        let meta = ottiri_protocol::roles::META;
        spec.meta.insert(meta.into(), id.into());
    }
    let timeout = core.cfg.start_chat_timeout;
    t.call(&ClientMsg::TermOpen { spec }, timeout).await?;
    core.set_last_chat_host(t.key.to_b64());
    Ok(terminal.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_projects_unit() {
        let claude = json!([
            {"name": "web", "path": "/p/web", "last_active": "2026-10-01T00:00:00Z"},
            {"name": "", "path": "/p/api/", "last_active": "2026-10-02T00:00:00Z"},
            {"name": "docs", "path": "/p/docs", "last_active": "2026-09-01T00:00:00Z"},
            {"name": "bad"},
            {"name": "empty", "path": ""},
            7,
        ]);
        let codex = json!([
            {"path": "/p/api/", "last_active": "2026-10-05T00:00:00Z"},
            {"path": "/p/docs", "last_active": "2026-08-01T00:00:00Z"},
            {"path": "/p/only-codex"},
        ]);
        let got = merge_projects(&claude, &codex, &Value::Null);
        let rows: Vec<(&str, &str, &str, Vec<&str>)> = got
            .iter()
            .map(|p| {
                (
                    p.path.as_str(),
                    p.name.as_str(),
                    p.last_active.as_str(),
                    p.agents.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "/p/api/",
                    "api",
                    "2026-10-05T00:00:00Z",
                    vec!["codex", "claude"]
                ),
                ("/p/web", "web", "2026-10-01T00:00:00Z", vec!["claude"]),
                (
                    "/p/docs",
                    "docs",
                    "2026-09-01T00:00:00Z",
                    vec!["claude", "codex"]
                ),
                ("/p/only-codex", "only-codex", "", vec!["codex"]),
            ]
        );
        // One list missing (failed): the other alone.
        assert_eq!(merge_projects(&Value::Null, &codex, &Value::Null).len(), 3);
        assert!(merge_projects(&Value::Null, &json!({"x": 1}), &Value::Null).is_empty());
    }

    #[test]
    fn messages_are_checked_like_the_daemon_does() {
        assert!(check_message("hello").is_ok());
        assert!(check_message("  \n\t").is_err());
        assert!(check_message("a\0b").is_err());
        assert!(check_message(&"x".repeat(FIRST_MESSAGE_MAX_BYTES)).is_ok());
        assert!(check_message(&"x".repeat(FIRST_MESSAGE_MAX_BYTES + 1)).is_err());
    }

    #[test]
    fn the_spec_is_a_new_direct_chat_without_skip_permissions() {
        let id = random_uuid().unwrap();
        let s = open_spec(
            id,
            Some("sid".into()),
            "/p/web",
            "claude",
            Some("hi"),
            NEW_CHAT_TITLE,
            "",
            5,
        );
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["firstMessage"], json!("hi"));
        assert_eq!(v["agent"], json!("claude"));
        assert_eq!(v["sessionId"], json!("sid"));
        assert_eq!(v["shellMode"], json!("claude"));
        assert!(v["skipPermissions"].is_null());
        assert_eq!(
            v["meta"],
            json!({"title": "New Chat", "projectName": "web", "createdAt": 5})
        );
        assert!(s.launch.is_direct_agent());
        assert_ne!(random_uuid().unwrap(), id);
        assert_eq!(random_uuid().unwrap().get_version_num(), 4);
        // Without a first message (a resume): none on the wire.
        let s = open_spec(
            id,
            Some("sid".into()),
            "/p/web",
            "codex",
            None,
            "T",
            "web",
            5,
        );
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("firstMessage").is_none_or(Value::is_null), "{v}");
        assert_eq!(v["meta"]["title"], json!("T"));
    }
}

#[cfg(test)]
#[path = "newchat_properties.rs"]
mod properties;
