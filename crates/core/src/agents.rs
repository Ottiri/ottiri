use serde::{Deserialize, Serialize};

// ── Agent binary detection ────────────────────────────────────────────
// Settings → Agents shows whether each supported CLI agent is installed on this machine.
// The version probe then runs the binary once with `--version`.

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentBinaryProbe {
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
}

pub fn detect_agent_binary(binary: String) -> Result<AgentBinaryProbe, String> {
    // The name ends up in a process invocation — only accept known agent binaries.
    if binary != "claude"
        && binary != "codex"
        && binary != "cursor-agent"
        && binary != "opencode"
        && binary != "agy"
        && binary != "pi"
    {
        return Err(format!("Unknown agent binary: {}", binary));
    }
    use std::process::Command;

    let mut lookup = Command::new("which");
    lookup.arg(&binary);
    // CREATE_NO_WINDOW

    // `where` can return multiple matches (e.g. claude.cmd + claude.ps1) — the first line is
    // the one PATH order would pick, same as what a terminal would run.
    let path = lookup
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
        .filter(|s| !s.is_empty());

    let Some(path) = path else {
        return Ok(AgentBinaryProbe {
            installed: false,
            path: None,
            version: None,
        });
    };

    let mut ver_cmd = {
        let mut c = Command::new(&binary);
        c.arg("--version");
        c
    };

    let version = ver_cmd
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
        .filter(|s| !s.is_empty());

    Ok(AgentBinaryProbe {
        installed: true,
        path: Some(path),
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_binary_is_allowlisted_but_unknown_commands_are_not() {
        assert!(detect_agent_binary("pi".into()).is_ok());
        for binary in ["unknown", "pi --version", "pi; echo injected"] {
            assert!(detect_agent_binary(binary.into())
                .unwrap_err()
                .starts_with("Unknown agent binary:"));
        }
    }
}
