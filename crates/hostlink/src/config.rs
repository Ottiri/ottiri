//! A configured Remote Host, as the frontend stores it in `settings.json` and pushes it in.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The one definition of a Host id. Generated ids are `h_` plus 8 characters of `[a-z0-9]`.
/// The frontend's `parseProjectKey` uses the same pattern; a Vitest reads this line.
pub const HOST_ID_PATTERN: &str = "^h_[a-z0-9]{8}$";

/// The Local Host's id on the wire (`hosts:status`, `hosts:terminals`, `host_term_*`) when
/// its Terminals run in a Daemon ([`crate::Manager::set_local`]). Never a configured Host:
/// it does not match [`HOST_ID_PATTERN`], so `validate` refuses it.
pub const LOCAL_HOST_ID: &str = "local";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostConfig {
    pub id: String,
    pub name: String,
    pub ssh_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl HostConfig {
    /// Whether a change from `old` needs a new connection (the name and color do not).
    pub fn connection_differs(&self, old: &HostConfig) -> bool {
        self.ssh_target != old.ssh_target
    }
}

/// `HOST_ID_PATTERN`, by hand (no regex dependency).
pub fn is_host_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("h_") else {
        return false;
    };
    rest.len() == 8
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Display and launch settings are not SSH authority. Local retains its configured direct
/// route; a Relay route has no HostConfig and cannot reach a transport factory.
#[derive(Clone)]
pub(crate) struct HostDefinition {
    pub id: String,
    pub name: String,
    pub route: HostRoute,
}
#[derive(Clone)]
pub(crate) enum HostRoute {
    Configured(HostConfig),
    Relay(crate::ring::dial::RelayDialer),
}
impl From<HostConfig> for HostDefinition {
    fn from(cfg: HostConfig) -> Self {
        Self {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            route: HostRoute::Configured(cfg),
        }
    }
}
impl HostDefinition {
    pub fn configured(&self) -> Option<&HostConfig> {
        match &self.route {
            HostRoute::Configured(c) => Some(c),
            HostRoute::Relay(_) => None,
        }
    }
    pub fn authorized(&self) -> bool {
        match &self.route {
            HostRoute::Configured(_) => true,
            HostRoute::Relay(d) => d.authorized(),
        }
    }
}

pub fn validate_one(h: &HostConfig) -> Result<(), String> {
    if !is_host_id(&h.id) {
        return Err(format!(
            "invalid host id {:?}: expected {HOST_ID_PATTERN}",
            h.id
        ));
    }
    let t = &h.ssh_target;
    if t.is_empty() {
        return Err(format!("host {}: the SSH target is empty", h.id));
    }
    if t.chars().count() > 255 {
        return Err(format!(
            "host {}: the SSH target is over 255 characters",
            h.id
        ));
    }
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "host {}: the SSH target contains whitespace or control characters",
            h.id
        ));
    }
    if t.starts_with('-') {
        return Err(format!("host {}: the SSH target starts with '-'", h.id));
    }
    Ok(())
}

pub fn validate(hosts: &[HostConfig]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for h in hosts {
        validate_one(h)?;
        if !seen.insert(h.id.as_str()) {
            return Err(format!("duplicate host id {}", h.id));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_host(id: &str, target: &str) -> HostConfig {
    HostConfig {
        id: id.into(),
        name: "Test".into(),
        ssh_target: target.into(),
        color: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_ids_and_targets() {
        let ok = test_host("h_ab12cd34", "user@host");
        assert!(validate(std::slice::from_ref(&ok)).is_ok());
        for bad in [
            "local",
            "h_ABCDEFGH",
            "h_abc",
            "h_abcdefghi",
            "x_abcdefgh",
            "",
        ] {
            assert!(validate(&[test_host(bad, "dev")]).is_err(), "{bad}");
        }
        assert!(validate(&[ok.clone(), ok.clone()]).is_err());
        for bad in ["-oProxyCommand=x", "a b", "", "a\tb", "a\u{7}b"] {
            assert!(
                validate(&[test_host("h_ab12cd34", bad)]).is_err(),
                "{bad:?}"
            );
        }
        assert!(validate(&[test_host("h_ab12cd34", &"x".repeat(256))]).is_err());
    }

    #[test]
    fn json_shape() {
        let h: HostConfig =
            serde_json::from_str(r#"{"id":"h_ab12cd34","name":"Dev","sshTarget":"dev"}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&h).unwrap(),
            r#"{"id":"h_ab12cd34","name":"Dev","sshTarget":"dev"}"#
        );
    }

    #[test]
    fn connection_change_detection() {
        let a = test_host("h_ab12cd34", "dev");
        let mut b = a.clone();
        b.name = "Other".into();
        b.color = Some("#fff".into());
        assert!(!b.connection_differs(&a));
        b.ssh_target = "dev2".into();
        assert!(b.connection_differs(&a));
    }
}
