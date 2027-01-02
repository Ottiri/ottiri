//! The Ottiri Host: serves one computer's Terminals, files and agent sessions to any number of
//! Desktops and phones, over a per-user Unix socket and over the Ring. The program is `ottirid`.

pub mod agent_client;
pub mod build_id;
pub mod cli;
pub mod env;
mod inbox;
pub mod log;
pub mod mcp;
pub mod pair;
pub mod paths;
pub mod server;

use std::path::PathBuf;

/// The licences of the terminal engine.
pub const TERMINAL_LICENSES: &str = concat!(
    "libghostty-vt 1.1.0\n",
    include_str!("../notices/Ghostty.txt"),
    "\nZig\n",
    include_str!("../notices/Zig.txt"),
    "\nHighway\n",
    include_str!("../notices/Highway.txt"),
    "\nsimdutf\n",
    include_str!("../notices/simdutf.txt"),
    "\ntranslate-c\n",
    include_str!("../notices/translate-c.txt"),
    "\nWuffs\n",
    include_str!("../notices/Wuffs.txt"),
    "\nuucode\n",
    include_str!("../notices/uucode.txt"),
    "\n",
    include_str!("../notices/LICENSE_Bjoern_Hoehrmann.txt"),
    "\n",
    include_str!("../notices/LICENSE_unicode.txt"),
);

/// Run the Host until it is stopped; the exit code.
pub fn serve(opts: &cli::Opts) -> i32 {
    let signals = match server::catch_exit_signals() {
        Ok(signals) => signals,
        Err(e) => {
            eprintln!("ottirid: cannot start: {e}");
            return 1;
        }
    };
    let Some(home) = opts.home.clone().or_else(dirs::home_dir) else {
        eprintln!("ottirid: cannot determine the home directory");
        return 1;
    };
    let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let paths = paths::resolve(&home, xdg.as_deref(), opts.socket.as_deref());
    // One starter at a time per home, from before the (slow) login environment to exit.
    // Exit 3: another Host will listen.
    let _start_lock = match paths::hold_exclusive(&paths::start_path(&home)) {
        Ok(Some(f)) => f,
        Ok(None) => {
            crate::log!("INFO", "another ottirid is starting or running; exiting");
            return 3;
        }
        Err(e) => {
            eprintln!("ottirid: cannot start: {e}");
            return 1;
        }
    };
    let stop = std::sync::Arc::new(server::StopLatch::default());
    if let Err(e) = server::watch_exit_signals(signals, stop.clone()) {
        crate::log!("ERROR", "cannot start: {e}");
        return 1;
    }
    env::prepare();
    let mut cfg = server::Config::new(home, paths);
    cfg.idle_timeout = opts.idle_timeout;
    cfg.test_hook = test_hook();
    // Test only: the fake agents echo nothing of a paste.
    if std::env::var_os("OTTIRID_TEST_SUBMIT_SETTLE").is_some_and(|v| v == "off") {
        cfg.submit_settle = false;
    }
    // Test only: notices that no rule made.
    cfg.test_notices = std::env::var_os("OTTIRID_TEST_NOTICES").is_some_and(|v| v == "1");
    server::run_serve(cfg, stop)
}

/// The test hooks the environment asks for (see [`crash_after_replacement_hook`] and
/// [`restore_delay_hook`]).
fn test_hook() -> Option<server::TestHook> {
    let hooks: Vec<server::TestHook> = [crash_after_replacement_hook(), restore_delay_hook()]
        .into_iter()
        .flatten()
        .collect();
    if hooks.is_empty() {
        return None;
    }
    Some(server::TestHook(std::sync::Arc::new(move |id, point| {
        // Every hook runs, whatever an earlier one returned.
        let mut any = false;
        for h in &hooks {
            any |= (h.0)(id, point);
        }
        any
    })))
}

/// Test hook: with `OTTIRID_TEST_RESTORE_DELAY_MS=<ms>`, restore waits that long before
/// each persisted Terminal, so a test can end the parent while a start is in progress.
fn restore_delay_hook() -> Option<server::TestHook> {
    let ms: u64 = std::env::var("OTTIRID_TEST_RESTORE_DELAY_MS")
        .ok()?
        .parse()
        .ok()?;
    Some(server::TestHook(std::sync::Arc::new(move |_, point| {
        if point == server::TestPoint::Restore {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        false
    })))
}

/// Test hook: with `OTTIRID_TEST_CRASH_AFTER_REPLACEMENT=<file>`, `serve` aborts (a crash: no
/// cleanup) as soon as a Relaunch's replacement process exists, once `<file>` names its pid on
/// a line (at most 10 s), so a test knows the replacement is past its startup.
fn crash_after_replacement_hook() -> Option<server::TestHook> {
    let file = std::env::var_os("OTTIRID_TEST_CRASH_AFTER_REPLACEMENT")?;
    Some(server::TestHook(std::sync::Arc::new(move |_, point| {
        if let server::TestPoint::ReplacementSpawned { pid } = point {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let named = || {
                std::fs::read_to_string(&file)
                    .unwrap_or_default()
                    .lines()
                    .any(|l| l.trim() == pid.to_string())
            };
            while !named() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::process::abort();
        }
        false
    })))
}
