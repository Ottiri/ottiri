//! What `ottirid` runs in a Host's Terminals (agent hooks, the link opener and the MCP
//! server), and the options of the Host itself and of `pair`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts {
    /// The home whose files the Host serves.
    pub home: Option<PathBuf>,
    /// The Host's socket.
    pub socket: Option<PathBuf>,
    /// Exit after this long with no Terminals and no connections (tests).
    pub idle_timeout: Option<Duration>,
    /// `pair`: the Relay to meet the other device on (default: the Hosted Relay).
    pub relay: Option<String>,
    /// `pair`: this computer's name in the Roster (default: the hostname).
    pub name: Option<String>,
    /// The profile, for the commands that messages name.
    pub profile: Option<PathBuf>,
}

/// Run `event`, `inbox`, `open-url` or `mcp` with `args`; `None` for any other command. They
/// need no login environment and write no log.
pub fn terminal_command(command: &str, args: &[OsString]) -> Option<i32> {
    let env = |name: &str| std::env::var_os(name);
    Some(match command {
        "event" => ottiri_core::agent_status::event_main(args, &env),
        "open-url" => ottiri_core::open_url::open_url_cli(args, &env),
        "mcp" => crate::mcp::mcp_cli(args),
        "inbox" => crate::inbox::inbox_cli(args),
        _ => return None,
    })
}
