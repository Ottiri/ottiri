//! The Ottiri MCP server in agent launches (ADR-0012): the arguments that make an
//! agent CLI start `ottirid mcp --terminal-only --socket <socket>` as its MCP server named
//! [`SERVER_NAME`], for this one launch, without writing into the user's agent configuration.
//!
//! Verified against the installed CLIs (2026-12-10):
//! - Claude Code 2.1.341: `--mcp-config <configs...>` takes "JSON files or strings". The
//!   definition goes inline, as one word in the `=` form: the option takes several values, and
//!   only `--mcp-config=<json>` keeps the words after it (Startup Parameters, a first message)
//!   out of it. No file is written. The user's own MCP configuration still loads (we never
//!   pass `--strict-mcp-config`).
//! - Codex 0.175: `-c mcp_servers.ottiri.{command,args,env_vars}`. Codex starts an MCP server
//!   with a short allowlist of environment variables; `env_vars` names the Terminal identity
//!   variables it must forward, so the server can say which Terminal it serves.
//!
//! The server runs with `--terminal-only`: without a complete Terminal identity in its
//! environment it exits 2 and never calls the Daemon, so a CLI that strips the variables gets
//! no Ottiri tools instead of tools acting as the user.
//!
//! Which launches get it: every launch of Claude Code or Codex. The server adds no authority:
//! the Daemon knows its caller by the process tree and by the Terminal's own
//! `OTTIRI_TERMINAL_*` variables, which every process of the Terminal already has.
//!
//! Pi gets the same server from the extension Ottiri loads into it (`pi_status.js`), which
//! registers it for that session. Other agents get nothing: opencode, Cursor and Antigravity have no CLI on the
//! build machine to verify a per-launch mechanism against.

use crate::agent_status::{TERMINAL_ID_ENV, TERMINAL_KEY_ENV};
use std::path::PathBuf;

/// The MCP server's name in every agent's configuration: its tools are `mcp__ottiri__*` in
/// Claude Code.
pub const SERVER_NAME: &str = "ottiri";

/// The flag of `ottirid mcp` that refuses to serve without a Terminal identity.
pub const TERMINAL_ONLY_FLAG: &str = "--terminal-only";

/// Where a launched agent finds the Daemon's MCP server: the `ottirid` executable and the
/// Daemon's local socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSurface {
    pub exe: PathBuf,
    pub socket: String,
}

impl AgentSurface {
    /// Whether an agent CLI gets the server ([`AgentSurface::args_for`] is not empty).
    pub fn takes(agent_bin: &str) -> bool {
        matches!(agent_bin, "claude" | "codex")
    }

    /// The server's own argv after the executable.
    pub fn server_args(&self) -> Vec<String> {
        vec![
            "mcp".into(),
            TERMINAL_ONLY_FLAG.into(),
            "--socket".into(),
            self.socket.clone(),
        ]
    }

    /// The arguments that add the server to one launch of `agent_bin`; empty for an agent
    /// that does not take it.
    pub fn args_for(&self, agent_bin: &str) -> Vec<String> {
        let exe = self.exe.to_string_lossy().into_owned();
        match agent_bin {
            "claude" => vec![format!("--mcp-config={}", self.claude_config())],
            "codex" => {
                // JSON strings and arrays of strings are TOML values too.
                let s = |v: &str| serde_json::to_string(v).expect("strings serialize");
                let list = |v: &[&str]| serde_json::to_string(v).expect("strings serialize");
                let args: Vec<String> = self.server_args();
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                // A later `-c mcp_servers.ottiri.*` among the Startup Parameters replaces any
                // of these: that is the person's own choice (a Terminal caller may pass only
                // the model/effort allowlist), and the server keeps checking the
                // identity whatever runs it.
                vec![
                    "-c".into(),
                    format!("mcp_servers.{SERVER_NAME}.command={}", s(&exe)),
                    "-c".into(),
                    format!("mcp_servers.{SERVER_NAME}.args={}", list(&args)),
                    "-c".into(),
                    format!(
                        "mcp_servers.{SERVER_NAME}.env_vars={}",
                        list(&[TERMINAL_ID_ENV, TERMINAL_KEY_ENV])
                    ),
                ]
            }
            _ => Vec::new(),
        }
    }

    /// Claude Code's `--mcp-config` document: the one server.
    pub fn claude_config(&self) -> String {
        serde_json::json!({
            "mcpServers": {
                SERVER_NAME: {
                    "type": "stdio",
                    "command": self.exe.to_string_lossy(),
                    "args": self.server_args(),
                }
            }
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface() -> AgentSurface {
        AgentSurface {
            exe: PathBuf::from("/opt/x ottiri/ottirid"),
            socket: "/run/user/1000/ottiri/d.sock".into(),
        }
    }

    #[test]
    fn claude_gets_one_inline_word() {
        let a = surface().args_for("claude");
        assert_eq!(
            a,
            vec![
                r#"--mcp-config={"mcpServers":{"ottiri":{"args":["mcp","--terminal-only","--socket","/run/user/1000/ottiri/d.sock"],"command":"/opt/x ottiri/ottirid","type":"stdio"}}}"#
            ]
        );
    }

    #[test]
    fn codex_gets_six_words() {
        assert_eq!(
            surface().args_for("codex"),
            vec![
                "-c",
                r#"mcp_servers.ottiri.command="/opt/x ottiri/ottirid""#,
                "-c",
                r#"mcp_servers.ottiri.args=["mcp","--terminal-only","--socket","/run/user/1000/ottiri/d.sock"]"#,
                "-c",
                r#"mcp_servers.ottiri.env_vars=["OTTIRI_TERMINAL_ID","OTTIRI_TERMINAL_KEY"]"#,
            ]
        );
    }

    #[test]
    fn other_agents_get_nothing() {
        for a in ["pi", "cursor-agent", "opencode", "agy", "bash"] {
            assert!(surface().args_for(a).is_empty(), "{a}");
            assert!(!AgentSurface::takes(a));
        }
    }
}
