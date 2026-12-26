//! How a remote command runs: the system `ssh` in production, `sh -c` locally in tests. One
//! function builds each command line, so tests substitute a transport and nothing else.

use crate::config::HostConfig;
use crate::dial::Dialer;
use std::ffi::OsString;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// Added to the inherited environment.
    pub env: Vec<(OsString, OsString)>,
}

pub trait Transport: Send + Sync {
    /// The local command that runs `remote_cmd` (a POSIX `sh` command line) on the Host.
    fn command(&self, remote_cmd: &str) -> CommandSpec;
    fn describe(&self) -> String;
}

/// How to reach each configured Host.
pub trait Routes: Send + Sync {
    fn dialer(&self, cfg: &HostConfig) -> Box<dyn Dialer>;
}

/// `ssh -T -o BatchMode=yes … -- <target> <remote_cmd>`. The user's `~/.ssh/config` applies.
#[derive(Debug, Clone)]
pub struct SshTransport {
    pub ssh: OsString,
    pub target: String,
}

impl SshTransport {
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            ssh: "ssh".into(),
            target: target.into(),
        }
    }
}

impl Transport for SshTransport {
    fn command(&self, remote_cmd: &str) -> CommandSpec {
        let mut args: Vec<OsString> = [
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ConnectTimeout=15",
            "--",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        args.push(self.target.clone().into());
        args.push(remote_cmd.into());
        CommandSpec {
            program: self.ssh.clone(),
            args,
            env: Vec::new(),
        }
    }

    fn describe(&self) -> String {
        format!("ssh {}", self.target)
    }
}

/// `sh -c <remote_cmd>` on this machine, with extra environment (a temp `HOME`).
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub struct LocalShellTransport {
    pub env: Vec<(OsString, OsString)>,
}

#[cfg(test)]
impl Transport for LocalShellTransport {
    fn command(&self, remote_cmd: &str) -> CommandSpec {
        CommandSpec {
            program: "sh".into(),
            args: vec!["-c".into(), remote_cmd.into()],
            env: self.env.clone(),
        }
    }

    fn describe(&self) -> String {
        "local sh".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_args_exact() {
        let c = SshTransport::new("dev").command("C");
        assert_eq!(c.program, OsString::from("ssh"));
        let args: Vec<&str> = c.args.iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ConnectTimeout=15",
                "--",
                "dev",
                "C"
            ]
        );
        assert!(c.env.is_empty());
    }
}
