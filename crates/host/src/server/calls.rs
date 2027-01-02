//! `call`: any Host-side command through core's dispatch table, each on its own thread so a
//! slow one (a big `git` status) never stalls Terminal input on the same connection.

use super::conn::reply;
use super::outbox::Outbox;
use super::registry::Daemon;
use super::role::{self, Role};
use serde_json::Value;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// `term.commands`, which reads files: off the connection's reader, and counted as a call.
pub(crate) fn spawn_commands(
    d: &Arc<Daemon>,
    ob: &Arc<Outbox>,
    inflight: &Arc<AtomicUsize>,
    id: Option<u64>,
    spec: ottiri_protocol::LaunchSpec,
) {
    if inflight.fetch_add(1, Ordering::SeqCst) >= d.cfg.max_calls_per_conn {
        inflight.fetch_sub(1, Ordering::SeqCst);
        return reply(ob, id, Err("too many concurrent calls".into()));
    }
    let (ctx, ob2, inflight2) = (d.ctx.clone(), ob.clone(), inflight.clone());
    let r = std::thread::Builder::new()
        .name("commands".into())
        .spawn(move || {
            let list = catch_unwind(AssertUnwindSafe(|| {
                let agent = ottiri_core::agent_status::Tracker::new(&spec).agent();
                let list =
                    agent.map(|agent| ottiri_core::commands::commands(&ctx, agent, &spec.cwd));
                serde_json::to_value(list.unwrap_or_default()).map_err(|e| e.to_string())
            }));
            inflight2.fetch_sub(1, Ordering::SeqCst);
            let list = list.unwrap_or_else(|_| Err("the commands could not be read".into()));
            reply(&ob2, id, list);
        });
    if let Err(e) = r {
        inflight.fetch_sub(1, Ordering::SeqCst);
        reply(ob, id, Err(e.to_string()));
    }
}

pub(crate) fn spawn_call(
    d: &Arc<Daemon>,
    ob: &Arc<Outbox>,
    inflight: &Arc<AtomicUsize>,
    (role, who): (Role, super::host_update::Requester),
    id: Option<u64>,
    method: String,
    params: Value,
) {
    if inflight.fetch_add(1, Ordering::SeqCst) >= d.cfg.max_calls_per_conn {
        inflight.fetch_sub(1, Ordering::SeqCst);
        reply(ob, id, Err("too many concurrent calls".into()));
        return;
    }
    let name: String = method
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(24)
        .collect();
    let (ctx, ob2, inflight2) = (d.ctx.clone(), ob.clone(), inflight.clone());
    let artifacts = super::artifacts::CALLS
        .contains(&method.as_str())
        .then(|| d.clone());
    let projects = super::projects::CALLS
        .contains(&method.as_str())
        .then(|| d.clone());
    let native = (role == Role::Desktop
        && (super::host_update::is(&method) || super::agent_updates::is(&method)))
    .then(|| d.clone());
    let notices =
        (role == Role::Desktop && d.cfg.test_notices && method == super::notices::TEST_CALL)
            .then(|| d.clone());
    // A Mobile's results: every first prompt and message preview with the sender lines it
    // may not see replaced, before core clips them (ADR-0012).
    let shown = (role == Role::Mobile)
        .then(|| super::rights_mobile::Shown::of(&d.reg.lock().unwrap_or_else(|e| e.into_inner())));
    let r = std::thread::Builder::new()
        .name(format!("call-{name}"))
        .spawn(move || {
            // Needs `panic = "unwind"`: ottirid release builds use the release-daemon profile.
            // The role's history checks run here, off the connection's reader.
            let res = catch_unwind(AssertUnwindSafe(|| {
                if let Some(d) = native
                    .as_ref()
                    .filter(|_| super::agent_updates::is(&method))
                {
                    return super::agent_updates::call(d, who, &method, params);
                }
                if let Some(d) = &native {
                    return super::host_update::call(d, who, &method, params);
                }
                if let Some(d) = &projects {
                    return super::projects::call(d, role, who, &method, params);
                }
                if let Some(d) = &notices {
                    return super::notices::test_call(d, params);
                }
                if let Some(d) = &artifacts {
                    return super::artifacts::call(d, role, &method, params);
                }
                role::authorize_call(role, &ctx, &method, &params)?;
                match shown {
                    Some(s) => ottiri_core::text_projection::with_text_projection(
                        Box::new(move |t: &str| s.project(t)),
                        || ottiri_core::dispatch(&ctx, &method, params),
                    ),
                    None => ottiri_core::dispatch(&ctx, &method, params),
                }
            }))
            .unwrap_or_else(|_| Err(format!("internal error in {method}")));
            reply(&ob2, id, res);
            if native.is_some() {
                super::host_update::answered();
            }
            inflight2.fetch_sub(1, Ordering::SeqCst);
        });
    if let Err(e) = r {
        inflight.fetch_sub(1, Ordering::SeqCst);
        reply(ob, id, Err(format!("cannot start call: {e}")));
    }
}
