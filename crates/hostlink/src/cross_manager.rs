//! [`crate::cross_host`] over a [`Manager`]: how a window reaches its Hosts for changes of
//! rights, and the work that goes on in the background while it is open.

use std::sync::Arc;
use std::time::Duration;

use ottiri_protocol::agent_control::{RightsChange, TerminalRights};
use ottiri_protocol::peer::ControlChange;
use uuid::Uuid;

use crate::cross_host::{CrossHost, HostPort, PortHost, RightsRead};
use crate::{Manager, RightsError};

/// How long a blocking call waits for the Host's answer at most (the link has its own,
/// shorter timeout; this only bounds a lost callback).
const CALL_BOUND: Duration = Duration::from_secs(120);
/// How often the background thread looks for Hosts that are back.
const DELIVER_EVERY: Duration = Duration::from_secs(5);
/// How often Control in force is spread and the removals of Control the holders' Hosts owe
/// are delivered.
const HELD_EVERY: Duration = Duration::from_secs(15);
/// How often the delete-only reconcile runs (every this many [`HELD_EVERY`] rounds).
const RECONCILE_ROUNDS: u32 = 4;

/// The Hosts of this Desktop's Manager as [`HostPort`].
pub struct ManagerPort(pub Arc<Manager>);

fn key_string(k: &ottiri_protocol::ring::SignKey) -> Option<String> {
    serde_json::to_value(k).ok()?.as_str().map(str::to_string)
}

fn wait<T>(
    start: impl FnOnce(Box<dyn FnOnce(Result<T, RightsError>) + Send>),
) -> Result<T, RightsError>
where
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    start(Box::new(move |r| {
        let _ = tx.send(r);
    }));
    rx.recv_timeout(CALL_BOUND).unwrap_or_else(|_| {
        Err(RightsError {
            code: "indeterminate".into(),
            message: "no answer from the Host".into(),
        })
    })
}

impl HostPort for ManagerPort {
    fn hosts(&self) -> Vec<PortHost> {
        self.0
            .available_hosts()
            .into_iter()
            .filter_map(|row| {
                Some(PortHost {
                    key: key_string(row.daemon_key.as_ref()?)?,
                    id: row.id,
                    name: row.name,
                })
            })
            .collect()
    }
    fn ready(&self, id: &str) -> Result<(), RightsError> {
        let Some(access) = self.0.access(id) else {
            return Err(RightsError {
                code: "unknown-host".into(),
                message: format!("unknown host {id}"),
            });
        };
        let status = access.status();
        if !status.usable() {
            return Err(RightsError {
                code: "offline".into(),
                message: format!("{id} is not connected"),
            });
        }
        let has = |c: &str| status.daemon_capabilities.iter().any(|x| x == c);
        if !has(ottiri_protocol::cap::AGENT_CONTROL)
            || !has(ottiri_protocol::cap::AGENT_PEER)
            || !has(ottiri_protocol::cap::TERM_RIGHTS_READ)
            || !has(ottiri_protocol::cap::TERM_CONTROL_DEBT)
        {
            return Err(RightsError {
                code: RightsError::UPDATE_NEEDED.into(),
                message: format!("{id} needs an update for rights across Hosts"),
            });
        }
        Ok(())
    }
    /// `term.rights.read` on the direct link or through the broker owner: the Daemon's own
    /// record at the moment of the read (never the cached `terminals` list). A Terminal the
    /// Host answers it does not have is `None`.
    fn read_rights(&self, id: &str, terminal: Uuid) -> Result<Option<RightsRead>, RightsError> {
        self.ready(id)?;
        let access = self.0.access(id).ok_or_else(|| RightsError {
            code: "unknown-host".into(),
            message: format!("unknown host {id}"),
        })?;
        match wait(|w| access.term_rights_read(terminal, w)) {
            Ok(read) => RightsRead::from_daemon(read).map(Some),
            Err(e) if e.code == "unknown_terminal" => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn term_rights(
        &self,
        id: &str,
        terminal: Uuid,
        change: RightsChange,
    ) -> Result<TerminalRights, RightsError> {
        let access = self.0.access(id).ok_or_else(|| RightsError {
            code: "unknown-host".into(),
            message: format!("unknown host {id}"),
        })?;
        wait(|w| access.term_rights(terminal, change, w))
    }
    fn ring_control(
        &self,
        id: &str,
        change: ControlChange,
    ) -> Result<serde_json::Value, RightsError> {
        let access = self.0.access(id).ok_or_else(|| RightsError {
            code: "unknown-host".into(),
            message: format!("unknown host {id}"),
        })?;
        wait(|w| access.ring_control(change, w))
    }
    fn control_removed(
        &self,
        id: &str,
        terminal: Uuid,
        host: &str,
        generation: u64,
    ) -> Result<bool, RightsError> {
        let access = self.0.access(id).ok_or_else(|| RightsError {
            code: "unknown-host".into(),
            message: format!("unknown host {id}"),
        })?;
        let host = host.to_string();
        wait(|w| access.term_control_removed(terminal, host, generation, w))
    }
    fn control_sent(
        &self,
        id: &str,
        terminal: Uuid,
        host: &str,
        generation: u64,
    ) -> Result<(), RightsError> {
        let access = self.0.access(id).ok_or_else(|| RightsError {
            code: "unknown-host".into(),
            message: format!("unknown host {id}"),
        })?;
        let host = host.to_string();
        wait(|w| access.term_control_sent(terminal, host, generation, w))
    }
    /// The agent Terminals in the Host's list: only which Terminals to read.
    fn terminals(&self, id: &str) -> Vec<Uuid> {
        self.0
            .access(id)
            .and_then(|a| a.terminals())
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t.spec.agent.is_some())
            .map(|t| t.terminal)
            .collect()
    }
}

/// Start the background work, for as long as the process runs. One thread starts, every few
/// seconds, one delivery per Host a Link removal is owed to, so one slow Host never holds up
/// another. A second one spreads the Control generation each holder's Host has in force to
/// every Host that does not report it, delivers the removals of Control the holders' Hosts
/// owe (whoever turned Control on or off: this Desktop, another, a Mobile), and runs the
/// delete-only reconcile. `changed` gets the number of records the reconcile removed.
pub fn keep_up(
    cross: Arc<CrossHost<ManagerPort>>,
    changed: impl Fn(usize) + Send + 'static,
) -> std::io::Result<()> {
    let deliver = cross.clone();
    std::thread::Builder::new()
        .name("cross-host".into())
        .spawn(move || loop {
            std::thread::sleep(DELIVER_EVERY);
            deliver.spawn_deliveries();
        })?;
    std::thread::Builder::new()
        .name("cross-host-reconcile".into())
        .spawn(move || {
            let mut round = 0u32;
            loop {
                std::thread::sleep(HELD_EVERY);
                if cross.deliver_held() > 0 {
                    changed(0);
                }
                round += 1;
                if !round.is_multiple_of(RECONCILE_ROUNDS) {
                    continue;
                }
                let n = cross.reconcile();
                if n > 0 {
                    changed(n);
                }
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_host;
    use crate::link::testpeer::{hello_frame, terminals_frame};
    use crate::manager::tests::{script, test_config, Recorder};
    use serde_json::json;
    use std::time::Instant;

    /// Every agent Terminal of a Host is asked what it owes, whatever its row says about
    /// Control: right after an Off, when the removals are owed, the row shows none.
    #[test]
    fn every_agent_terminal_is_asked_for_owed_removals() {
        let row = |n: u128, agent: Option<&str>, control: Option<bool>| {
            let rights = control.map(|c| json!({"control": c}));
            let row = json!({
                "terminal": Uuid::from_u128(n), "spec": {"agent": agent, "cwd": "/w"},
                "meta": {}, "createdAtMs": 0, "rights": rights,
            });
            serde_json::from_value(row).unwrap()
        };
        let list = vec![
            row(1, Some("claude"), Some(true)),
            row(2, Some("codex"), Some(false)),
            row(3, Some("pi"), None),
            row(4, None, None),
        ];
        let dir = tempfile::tempdir().unwrap();
        let frames = dir.path().join("frames");
        let mut sent = hello_frame(1, 1, "1.5.0");
        sent.extend(terminals_frame(list));
        std::fs::write(&frames, sent).unwrap();
        let mut config = test_config(Recorder::new());
        config.routes = script(&format!("cat '{}'; exec sleep 60", frames.display()));
        let manager = Arc::new(Manager::new(config));
        manager
            .configure(vec![test_host("h_aaaaaaaa", "a")])
            .unwrap();
        let port = ManagerPort(manager.clone());
        let end = Instant::now() + Duration::from_secs(30);
        let asked = loop {
            let asked = port.terminals("h_aaaaaaaa");
            if !asked.is_empty() || Instant::now() > end {
                break asked;
            }
            std::thread::yield_now();
        };
        manager.shutdown();
        assert_eq!(asked, [1, 2, 3].map(Uuid::from_u128));
    }
}
