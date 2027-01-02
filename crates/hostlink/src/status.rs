//! The values the frontend sees: `hosts:status` payloads, snapshots and test results.

use crate::errors::HostErrorHint;
use ottiri_protocol::build::BuildId;
use ottiri_protocol::msg::TerminalInfo;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusKind {
    Reconnecting,
    /// Usable.
    Connected,
    Offline,
    Incompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IncompatibleReason {
    DaemonOlder,
    DaemonNewer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostStatus {
    /// Transport-only hint for internal observers; never serialized as authority.
    #[serde(skip)]
    pub(crate) raw_action_target: Option<crate::handle::InputTarget>,
    pub host: String,
    pub status: StatusKind,
    /// Still connected, but the Host has not answered for some seconds.
    #[serde(default)]
    pub interrupted: bool,
    /// The last time that nothing could be typed for it: since when, and until when if that is
    /// over, in ms since the epoch ([`ottiri_protocol::typing`]).
    #[serde(default)]
    pub away: Option<(u64, Option<u64>)>,
    pub last_error: Option<String>,
    pub error_hint: Option<HostErrorHint>,
    pub daemon_version: Option<String>,
    pub desktop_version: String,
    /// The connected (or last) Daemon's build; `None` when unknown or never connected.
    pub daemon_build: Option<BuildId>,
    pub protocol: Option<u32>,
    /// The connected Daemon's hello capabilities; empty while not connected.
    pub daemon_capabilities: Vec<String>,
    pub incompatible_reason: Option<IncompatibleReason>,
    /// ms since the epoch.
    pub next_retry_at: Option<u64>,
    /// When this `status` value began, ms since the epoch.
    pub since_ms: u64,
    /// Changes whenever the Host's connection settings are replaced; Tabs re-attach then.
    pub config_generation: u64,
    /// The link generation that last became usable: a request meant for that connection
    /// names it ([`crate::HostHandle::ring_identity`]).
    pub link_generation: u64,
    /// Read through an identity-bound alias of the Host, not the Host's own route.
    #[serde(default)]
    pub identity_alias: bool,
}

impl HostStatus {
    pub fn initial(host: &str, desktop_version: &str, config_generation: u64) -> Self {
        Self {
            raw_action_target: None,
            host: host.into(),
            status: StatusKind::Reconnecting,
            interrupted: false,
            away: None,
            last_error: None,
            error_hint: None,
            daemon_version: None,
            desktop_version: desktop_version.into(),
            daemon_build: None,
            protocol: None,
            daemon_capabilities: Vec::new(),
            incompatible_reason: None,
            next_retry_at: None,
            since_ms: now_ms(),
            config_generation,
            link_generation: 0,
            identity_alias: false,
        }
    }

    /// Change the kind, restarting `sinceMs` only when it really changes.
    pub fn set_kind(&mut self, k: StatusKind) {
        if self.status != k {
            self.status = k;
            self.interrupted = false;
            self.since_ms = now_ms();
        }
    }

    /// Keep [`Self::away`] up to date.
    pub(crate) fn note_away(&mut self, now: u64) {
        let here = self.usable() && !self.interrupted;
        self.away = match self.away {
            Some((since, None)) if here => Some((since, Some(now))),
            Some((_, None)) => self.away,
            _ if here => self.away,
            _ => Some((now, None)),
        };
    }

    pub fn usable(&self) -> bool {
        self.status == StatusKind::Connected
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSnapshot {
    pub status: HostStatus,
    /// `None`: never connected this run.
    pub terminals: Option<Vec<TerminalInfo>>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_json_shape() {
        let mut s = HostStatus::initial("h_ab12cd34", "1.5.0", 7);
        s.since_ms = 1;
        s.incompatible_reason = Some(IncompatibleReason::DaemonOlder);
        s.error_hint = Some(HostErrorHint::HostKey);
        s.daemon_build = Some(BuildId {
            commit: "85ee920a1b2c".into(),
            dirty: None,
            time: 1,
        });
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "host": "h_ab12cd34", "status": "reconnecting", "lastError": null,
                "errorHint": "host-key", "daemonVersion": null, "desktopVersion": "1.5.0",
                "daemonBuild": {"commit": "85ee920a1b2c", "dirty": null, "time": 1},
                "protocol": null, "daemonCapabilities": [],
                "incompatibleReason": "daemon-older", "nextRetryAt": null, "sinceMs": 1,
                "configGeneration": 7, "linkGeneration": 0, "identityAlias": false, "interrupted": false, "away": null
            })
        );
        assert_eq!(serde_json::from_value::<HostStatus>(v).unwrap(), s);
    }

    #[test]
    fn only_a_connected_host_is_usable() {
        let mut s = HostStatus::initial("h_ab12cd34", "1.5.0", 7);
        for (kind, usable) in [
            (StatusKind::Connected, true),
            (StatusKind::Offline, false),
            (StatusKind::Reconnecting, false),
            (StatusKind::Incompatible, false),
        ] {
            s.set_kind(kind);
            assert_eq!(s.usable(), usable, "{kind:?}");
        }
    }
}
