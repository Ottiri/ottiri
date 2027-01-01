//! What the properties of the Daemon's modules share: a Daemon without threads or sockets,
//! Terminals without a process, and Host keys.

use super::registry::Daemon;
use super::terminal::{self, Terminal};
use ottiri_core::launch::LaunchSpec;
use ottiri_core::terminal::state::PersistedTerminal;
use ottiri_protocol::agent_control::TerminalRef;
use ottiri_protocol::ring::DeviceKeys;
use proptest::prelude::ProptestConfig;
use serde_json::{Map, Value};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

pub(crate) use super::role::tests::daemon;

/// For properties whose every step saves files.
pub(crate) fn few(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        ..Default::default()
    }
}

/// A `Daemon` of its own in a temp directory, removed with it.
pub(crate) struct Bench {
    pub d: Arc<Daemon>,
    pub dir: tempfile::TempDir,
}

pub(crate) fn bench() -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let d = daemon(dir.path());
    Bench { d, dir }
}

impl Bench {
    /// The Daemon's settings, before a Terminal knows it.
    pub fn cfg(&mut self) -> &mut super::Config {
        &mut Arc::get_mut(&mut self.d).expect("nobody else has it").cfg
    }

    /// Make every save of the state file fail (or work again).
    pub fn break_saves(&self, broken: bool) {
        let p = &self.d.cfg.paths.state;
        if broken && !p.is_dir() {
            let _ = std::fs::remove_file(p);
            std::fs::create_dir_all(p.join("in the way")).unwrap();
        } else if !broken && p.is_dir() {
            std::fs::remove_dir_all(p).unwrap();
        }
    }
}

/// The sign key of Host `n`, as Links name it (`n` < 6).
pub(crate) fn host(n: usize) -> String {
    static KEYS: OnceLock<Vec<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        (1..=6u8)
            .map(|i| {
                DeviceKeys::from_seeds(&[i; 32], &[i; 32])
                    .sign_key()
                    .to_b64()
            })
            .collect()
    })[n]
        .clone()
}

pub(crate) fn id(n: usize) -> Uuid {
    Uuid::from_u128(1000 + n as u128)
}

/// Terminal `n` of Host `h`.
pub(crate) fn there(h: usize, n: usize) -> TerminalRef {
    TerminalRef {
        host: Some(host(h)),
        terminal: id(n),
    }
}

pub(crate) fn agent(name: &str, session: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        agent: Some(name.into()),
        shell_mode: Some(name.into()),
        session_id: session.map(str::to_string),
        cwd: "/w".into(),
        ..Default::default()
    }
}

/// A folder that is there on every computer.
pub(crate) const ROOT: &str = if cfg!(windows) { "C:\\" } else { "/" };

pub(crate) fn shell() -> LaunchSpec {
    LaunchSpec {
        shell_mode: Some("raw".into()),
        // The usual one of Windows has no fixed place.
        shell_command: cfg!(unix).then(|| "/bin/sh".into()),
        cwd: "/w".into(),
        ..Default::default()
    }
}

/// The record of a Terminal that was never closed.
pub(crate) fn record(
    terminal: Uuid,
    spec: LaunchSpec,
    meta: Map<String, Value>,
) -> PersistedTerminal {
    PersistedTerminal {
        rights: Default::default(),
        terminal,
        spec,
        meta,
        cols: 80,
        rows: 24,
        created_at_ms: 0,
        leader: None,
        prompt_id_floor: None,
        closing: false,
        unheard: false,
        ended: None,
    }
}

/// List a Terminal without a process, which counts as running.
pub(crate) fn list(d: &Arc<Daemon>, terminal: Uuid, spec: LaunchSpec) -> Arc<Terminal> {
    let t = terminal::unresolved(d, record(terminal, spec, Map::new()));
    t.revive_for_test();
    d.reg.lock().unwrap().terminals.insert(terminal, t.clone());
    t
}

/// Bind the Daemon to a Ring whose other Daemons are the Hosts `hosts`.
pub(crate) fn join(d: &Daemon, hosts: &[usize]) {
    let mut reg = d.reg.lock().unwrap();
    reg.peer.bound = true;
    reg.peer.hosts = hosts.iter().map(|n| host(*n)).collect();
}
