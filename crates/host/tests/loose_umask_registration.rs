//! Registering with the Host on a fresh profile under the usual group-writable umask (0002).
//! Its own test binary: the umask is process-wide and must not leak into other tests.
mod common;
use ottiri_host::server::{Config, Server};
use ottiri_hostlink::ring::companion_ipc::CompanionClient;
use ottiri_hostlink::ring::{DesktopRing, DesktopRingConfig, RingObserver, RingView};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

struct Quiet;
impl RingObserver for Quiet {
    fn changed(&self, _: &RingView) {}
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().mode() & 0o777
}

#[test]
fn a_group_writable_umask_never_reaches_the_ring_stores() {
    unsafe { libc::umask(0o002) };
    let home = common::TestHome::new();
    common::ServeProc::once(&home);
    home.permit("ws://127.0.0.1:9");
    let ring_dir = home.paths().ring_dir;
    let host = Server::start(Config::new(home.home(), home.paths())).unwrap();
    let ring = DesktopRing::open(
        DesktopRingConfig::new(home.desktop(), "local computer".into()),
        Arc::new(Quiet),
    );
    ring.register_companion(&CompanionClient::for_store(&ring_dir).unwrap())
        .unwrap();
    let shared = home.home().join(ottiri_core::STATE_FOLDER);
    for dir in [&shared, &shared.join("daemon"), &ring_dir, &home.desktop()] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
    for file in [ring_dir.join("companion.json"), ring_dir.join("keys.json")] {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
    ring.quit();
    host.shutdown();

    // Other users may have had rename authority over a group-writable root: `pair` refuses it
    // and leaves it as it is.
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o775)).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ottirid"))
        .arg("--profile")
        .arg(&home.profile().root)
        .args(["pair", "--relay", "ws://127.0.0.1:9"])
        .env("OTTIRI_LOCAL_RELAY", "1")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains(&shared.display().to_string()), "{error}");
    assert_eq!(mode(&shared), 0o775);
}
