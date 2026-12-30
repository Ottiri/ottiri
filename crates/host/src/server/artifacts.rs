//! Artifacts ([`ottiri_core::artifacts`]): an agent Terminal's own operations on them, and the
//! calls with which a Desktop or a Mobile opens and deletes them. The list travels with the
//! Terminal (`TerminalInfo.artifacts`), so every device learns of a change by itself.

use super::registry::{now_ms, Daemon, Registry};
use super::rights::is_agent;
use super::role::{self, Role};
use super::terminal::Terminal;
use base64::Engine;
use ottiri_core::artifacts::{collect, Owner, UNKNOWN};
use ottiri_core::transfer::MAX_CHUNK;
use ottiri_protocol::agent_control::{AgentError, ErrorCode};
use ottiri_protocol::artifact::{link, ArtifactInfo};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use uuid::Uuid;

pub(crate) const CALLS: &[&str] = &[
    "artifact_open",
    "artifact_read",
    "artifact_seen",
    "artifact_delete",
];

/// Whose Artifacts `t` shows; a shell has none.
pub(crate) fn owner(t: &Terminal) -> Option<Owner> {
    let spec = t.spec();
    Some(Owner {
        terminal: t.id,
        agent: spec.direct_agent()?.to_owned(),
        session: spec.session_id.clone().filter(|sid| !sid.is_empty()),
    })
}

pub(crate) fn list(d: &Daemon, t: &Terminal) -> Vec<ArtifactInfo> {
    owner(t).map_or_else(Vec::new, |owner| d.artifacts.list(&owner))
}

/// Tell every device about its new list.
pub(crate) fn changed(d: &Daemon) {
    d.broadcast_terminals(&d.reg.lock().unwrap());
}

fn refused(message: impl Into<String>) -> AgentError {
    AgentError::new(ErrorCode::BadRequest, message)
}

fn mine(t: Option<&Terminal>) -> Result<Owner, AgentError> {
    let t = t.ok_or_else(|| {
        let why = "only an agent in a Terminal of Ottiri makes Artifacts";
        AgentError::new(ErrorCode::NotATerminal, why)
    })?;
    let owner = owner(t).filter(|_| is_agent(&t.spec()));
    owner.ok_or_else(|| AgentError::new(ErrorCode::NotAgent, "a shell makes no Artifacts"))
}

fn shown(info: &ArtifactInfo) -> Value {
    json!({
        "artifact": info.id,
        "title": info.title,
        "version": info.version,
        "link": link(info.id),
        "bytes": info.bytes,
    })
}

pub(crate) fn publish(
    d: &Daemon,
    t: Option<&Terminal>,
    path: &str,
    title: Option<&str>,
    artifact: Option<Uuid>,
) -> Result<Value, AgentError> {
    let owner = mine(t)?;
    let (bundle, left_out) = collect(Path::new(path)).map_err(refused)?;
    let store = &d.artifacts;
    let info = store.publish(&owner, artifact, title, &bundle, now_ms());
    let info = info.map_err(refused)?;
    crate::log!("INFO", "artifact {} version {}", info.id, info.version);
    changed(d);
    let mut answer = shown(&info);
    if !left_out.is_empty() {
        answer["leftOut"] = json!(left_out);
    }
    Ok(answer)
}

pub(crate) fn of(d: &Daemon, t: Option<&Terminal>) -> Result<Value, AgentError> {
    let owner = mine(t)?;
    let list = d.artifacts.list(&owner);
    Ok(json!({ "artifacts": list.iter().map(shown).collect::<Vec<_>>() }))
}

pub(crate) fn delete(
    d: &Daemon,
    t: Option<&Terminal>,
    artifact: Uuid,
) -> Result<Value, AgentError> {
    let owner = mine(t)?;
    let deleted = d.artifacts.delete(artifact, Some(&owner));
    deleted.map_err(|why| AgentError::new(ErrorCode::NotFound, why))?;
    changed(d);
    Ok(json!({ "deleted": artifact }))
}

/// Whether `role` may use `id`: a Desktop any, a Mobile those listed with a Terminal it sees.
fn may(reg: &Registry, d: &Daemon, role: Role, id: Uuid) -> bool {
    match role {
        Role::Desktop => true,
        Role::Peer => false,
        Role::Mobile => reg.terminals.values().any(|t| {
            role::sees(role, &t.spec())
                && owner(t).is_some_and(|owner| d.artifacts.holds(&owner, id))
        }),
    }
}

#[derive(Deserialize)]
struct Args {
    artifact: Uuid,
    #[serde(default)]
    version: u32,
    #[serde(default)]
    offset: u64,
    #[serde(default = "most")]
    len: u64,
}

fn most() -> u64 {
    MAX_CHUNK
}

/// A device's call:
/// - `artifact_open {artifact}`: its [`ArtifactInfo`] now. Counts as a use.
/// - `artifact_read {artifact, version, offset, len}`: the next part of its bundle, at most `len`
///   bytes. Without `len`, and always from a Host before 0.3.20, as much as one answer holds.
///   After the last part the user has seen this version.
/// - `artifact_seen {artifact, version}`: the user dismissed the notice of this version, or the
///   device shows it without reading it again.
///   For a device that got `unseen`, so no older Host is asked.
/// - `artifact_delete {artifact}`.
pub(crate) fn call(d: &Daemon, role: Role, method: &str, params: Value) -> Result<Value, String> {
    let args: Args = serde_json::from_value(params).map_err(|error| error.to_string())?;
    if !may(&d.reg.lock().unwrap(), d, role, args.artifact) {
        return Err(UNKNOWN.into());
    }
    let store = &d.artifacts;
    match method {
        "artifact_open" => {
            let info = store.opened(args.artifact, now_ms())?;
            serde_json::to_value(info).map_err(|error| error.to_string())
        }
        "artifact_read" => {
            let (id, version) = (args.artifact, args.version);
            let len = args.len.clamp(1, MAX_CHUNK);
            let (bytes, size) = store.read(id, version, args.offset, len, now_ms())?;
            // The device has the whole page now, and shows it.
            if args.offset + bytes.len() as u64 >= size && store.seen(id, version)? {
                changed(d);
            }
            let text = base64::engine::general_purpose::STANDARD.encode(bytes);
            Ok(json!({ "bytesBase64": text, "size": size }))
        }
        "artifact_seen" => {
            if store.seen(args.artifact, args.version)? {
                changed(d);
            }
            Ok(Value::Null)
        }
        "artifact_delete" => {
            store.delete(args.artifact, None)?;
            changed(d);
            Ok(Value::Null)
        }
        _ => Err(format!("unknown call {method}")),
    }
}
