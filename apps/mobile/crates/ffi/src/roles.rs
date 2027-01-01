//! The roles of agents: one list for the whole Ring, edited on a Desktop. The phone shows it,
//! gives a role to an agent session, and carries the list between the Hosts together with the
//! Projects ([`crate::projects::carry`]). A Host without `roles` is never sent any.

use crate::error::FfiError;
use crate::request::{self, fence_terminal};
use crate::ring::{Core, St};
use crate::types::AgentRole;
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::roles::{MANAGER, META};
use serde_json::Value;
use std::sync::Arc;

/// Without it a Host knows no roles ([`crate::caps::HostFeatures::roles`]).
pub(crate) const ROLES: &str = ottiri_protocol::cap::ROLES;

/// Those that can be given, in the order they are shown.
pub(crate) fn all(st: &St) -> Vec<AgentRole> {
    let view = |it: ottiri_protocol::roles::Role| AgentRole {
        id: it.id,
        name: it.name,
        purpose: it.purpose,
    };
    st.carrier.roles().all().into_iter().map(view).collect()
}

/// Gives the agent of Terminal `id` of Host `host` the role `role` (empty: none), on session
/// `epoch` of the Host only.
pub(crate) async fn give(
    core: Arc<Core>,
    host: String,
    id: String,
    role: String,
    epoch: u64,
) -> Result<(), FfiError> {
    let terminal: uuid::Uuid = id
        .parse()
        .map_err(|_| FfiError::internal("not a Terminal id"))?;
    let mut needs = vec![ROLES];
    needs.extend((role == MANAGER).then_some(ottiri_protocol::cap::MANAGER));
    let t = request::target_checked(&core, &host, &needs, |h| {
        let view = fence_terminal(h, epoch, &id)?;
        match view.agent {
            Some(_) => Ok(()),
            None => Err(FfiError::internal("only an agent has a role")),
        }
    })?;
    let choice = match role.is_empty() {
        true => Value::Null,
        false => {
            crate::projects::bring_role(&core, &t, &role).await?;
            role.into()
        }
    };
    let msg = ClientMsg::TermUpdate {
        terminal,
        session_id: None,
        meta: Some([(META.to_owned(), choice)].into_iter().collect()),
    };
    t.call(&msg, crate::rename::RENAME_TIMEOUT).await?;
    Ok(())
}
