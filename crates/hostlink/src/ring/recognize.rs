//! Matches a configured SSH Host with the Ring's member that its Daemon is.

use super::desktop::{DesktopRing, LocalIdentity};
use crate::HostHandle;
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// How long a Host's Daemon has to tell its identity.
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(20);

/// Find out whether the Daemon behind a saved SSH Host is a member of this Ring, and store
/// that, so that it shows once. Only asks for the identity, never signs a Roster. Blocks for up to
/// [`IDENTITY_TIMEOUT`]. Returns whether the Host is a member.
pub fn recognize(ring: &DesktopRing, host: &Arc<HostHandle>) -> Result<bool, String> {
    let link = host.status().link_generation;
    let config = host.saved_config().ok_or("not a saved Host")?;
    let (tx, rx) = mpsc::channel();
    host.ring_identity(
        link,
        Box::new(move |reply| {
            let _ = tx.send(reply);
        }),
    );
    let reply = rx
        .recv_timeout(IDENTITY_TIMEOUT)
        .map_err(|_| "no answer to ring.identity")?
        .map_err(|e| e.message)?;
    let identity = LocalIdentity::from_json(&reply)?;
    // The address can lead to another computer than the stored one: show both then.
    ring.host_identity_observed();
    let Some(chain) = ring.chain() else {
        return Ok(false);
    };
    let current = || {
        host.status().link_generation == link
            && host
                .saved_config()
                .is_some_and(|now| !now.connection_differs(&config))
    };
    ring.record_host(
        chain.ring_id(),
        &config.id,
        &config.ssh_target,
        identity.sign_key,
        &current,
    )
}
