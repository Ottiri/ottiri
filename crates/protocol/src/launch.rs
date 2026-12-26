use serde::{Deserialize, Serialize};

/// What a new Terminal runs: a shell, or an agent's program with what it is started with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchSpec {
    pub agent: Option<String>,
    pub session_id: Option<String>,
    pub cwd: String,
    /// `raw`: a shell. Anything else is an agent.
    pub shell_mode: Option<String>,
    /// The shell of a raw Terminal (`bash` when unset).
    pub shell_command: Option<String>,
    /// Start the agent with its "skip permission prompts" flag (see `permission_flag` in `ottiri-core`).
    /// `None` is off; agents without such a flag and raw shells ignore it.
    pub skip_permissions: Option<bool>,
    /// Startup Parameters: the entries as the user typed them, trimmed,
    /// each one text such as `--model opus` (not argv words). `None` and empty mean none; the
    /// Daemon stores `None` for an empty list. `ottiri-core` splits them into argv words and
    /// checks them per agent; raw shells have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_parameters: Option<Vec<String>>,
    /// Run the agent from the fully qualified executable found on `PATH` (fully qualified
    /// entries only), never from the working directory: set for an agent that another agent
    /// opened (ADR-0012), whose Project may hold a planted `claude`. Kept through Relaunch and
    /// restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_from_path: Option<bool>,
}

impl LaunchSpec {
    /// Whether this spec runs an agent, not a shell. The Daemon and the Mobile share this one
    /// definition.
    pub fn is_direct_agent(&self) -> bool {
        self.shell_mode.as_deref() != Some("raw")
    }

    /// The agent a direct-agent spec runs: `agent`, or `"claude"` when it is unset or empty
    /// (the launcher's default). `None` when the spec is not a direct agent.
    pub fn direct_agent(&self) -> Option<&str> {
        if !self.is_direct_agent() {
            return None;
        }
        Some(
            self.agent
                .as_deref()
                .filter(|a| !a.is_empty())
                .unwrap_or("claude"),
        )
    }

    /// The agent session this spec runs, as (agent, session id): `agent` (or `"claude"` when
    /// it is unset or empty) and a non-empty `session_id`. `None` for a raw shell and for a
    /// spec without a session id. A Host runs one session in at most one live Terminal (capability
    /// `term.open-existing`); the Daemon and the Mobile share this one key.
    pub fn agent_session(&self) -> Option<(&str, &str)> {
        if !self.is_direct_agent() {
            return None;
        }
        let sid = self.session_id.as_deref().filter(|s| !s.is_empty())?;
        let agent = self
            .agent
            .as_deref()
            .filter(|a| !a.is_empty())
            .unwrap_or("claude");
        Some((agent, sid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(cwd: &str) -> LaunchSpec {
        LaunchSpec {
            agent: Some("claude".into()),
            session_id: Some("s1".into()),
            cwd: cwd.into(),
            ..Default::default()
        }
    }

    fn raw_shell(cwd: &str) -> LaunchSpec {
        LaunchSpec {
            cwd: cwd.into(),
            shell_mode: Some("raw".into()),
            ..Default::default()
        }
    }

    fn not_direct() -> Vec<LaunchSpec> {
        vec![
            raw_shell("/p"),
            LaunchSpec {
                shell_mode: Some("raw".into()),
                ..agent("/p")
            },
        ]
    }

    #[test]
    fn direct_agent_rules() {
        assert!(agent("/p").is_direct_agent());
        assert!(LaunchSpec {
            shell_mode: Some("claude".into()),
            ..agent("/p")
        }
        .is_direct_agent());
        for s in not_direct() {
            assert!(!s.is_direct_agent(), "{s:?}");
        }
    }

    #[test]
    fn direct_agent_defaults_to_claude() {
        let unset = LaunchSpec {
            agent: None,
            ..agent("/p")
        };
        assert_eq!(unset.direct_agent(), Some("claude"));
        let empty = LaunchSpec {
            agent: Some(String::new()),
            ..agent("/p")
        };
        assert_eq!(empty.direct_agent(), Some("claude"));
        assert_eq!(agent("/p").direct_agent(), Some("claude"));
        let codex = LaunchSpec {
            agent: Some("codex".into()),
            ..agent("/p")
        };
        assert_eq!(codex.direct_agent(), Some("codex"));
        for s in not_direct() {
            assert_eq!(s.direct_agent(), None, "{s:?}");
        }
    }

    #[test]
    fn agent_session_rules() {
        assert_eq!(agent("/p").agent_session(), Some(("claude", "s1")));
        // A raw shell never runs a session, even with a stray id.
        assert_eq!(
            LaunchSpec {
                shell_mode: Some("raw".into()),
                ..agent("/p")
            }
            .agent_session(),
            None
        );
        for sid in [None, Some(String::new())] {
            let s = LaunchSpec {
                session_id: sid,
                ..agent("/p")
            };
            assert_eq!(s.agent_session(), None, "{s:?}");
        }
        for a in [None, Some(String::new())] {
            let s = LaunchSpec {
                agent: a,
                ..agent("/p")
            };
            assert_eq!(s.agent_session(), Some(("claude", "s1")), "{s:?}");
        }
        let codex = LaunchSpec {
            agent: Some("codex".into()),
            ..agent("/p")
        };
        assert_eq!(codex.agent_session(), Some(("codex", "s1")));
    }

    #[test]
    fn startup_parameters_omitted_when_none() {
        let v = serde_json::to_value(LaunchSpec::default()).unwrap();
        assert!(v.get("startupParameters").is_none(), "{v}");
    }

    #[test]
    fn startup_parameters_camel_case_roundtrip() {
        let s = LaunchSpec {
            startup_parameters: Some(vec!["--model opus".into()]),
            ..agent("/p")
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["startupParameters"], serde_json::json!(["--model opus"]));
        assert_eq!(serde_json::from_value::<LaunchSpec>(v).unwrap(), s);
        let empty = LaunchSpec {
            startup_parameters: Some(vec![]),
            ..agent("/p")
        };
        let v = serde_json::to_value(&empty).unwrap();
        assert_eq!(v["startupParameters"], serde_json::json!([]));
        assert_eq!(serde_json::from_value::<LaunchSpec>(v).unwrap(), empty);
    }
}
