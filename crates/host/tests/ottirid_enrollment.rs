//! `ottirid pair`: a profile joins an existing Ring as an additional standalone Host,
//! through the real executable and the production Relay code on local workerd. Requires
//! `WORKERD` and `OTTIRI_ADOPTION_RELAY_DIR`.
mod common;
#[path = "desktop/relay_fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "desktop/workerd.rs"]
mod workerd;

use fixture::*;
use ottiri_protocol::ring::device_code::DeviceCode;
use ottiri_protocol::ring::membership::EnrollmentKind;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use workerd::Relay;

struct Host(Child);
impl Host {
    fn start(root: &Path) -> Host {
        let host = Host(ottirid(root, &["serve"]).spawn().unwrap());
        wait("Host listens", || {
            std::os::unix::net::UnixStream::connect(socket(root)).is_ok()
        });
        host
    }
    fn stop(mut self) {
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        assert!(self.0.wait().unwrap().success());
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ottirid(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ottirid"));
    command
        .arg("--profile")
        .arg(root)
        .args(args)
        .env("OTTIRI_LOCAL_RELAY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}
fn output(root: &Path, args: &[&str]) -> Output {
    ottirid(root, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}
fn socket(root: &Path) -> PathBuf {
    root.join("xdg/runtime/ottirid.sock")
}
fn roster(root: &Path) -> PathBuf {
    root.join("home")
        .join(ottiri_core::STATE_FOLDER)
        .join("daemon/ring/roster.json")
}
fn identity(root: &Path) -> serde_json::Value {
    let mut client = common::Client::connect(&socket(root));
    client.hello(common::range(1, 1));
    client
        .request(&ottiri_protocol::msg::ClientMsg::RingIdentity)
        .unwrap()
}
fn wait_connected(root: &Path) {
    wait("Host connected to the Relay", || {
        identity(root)["ring"]["state"] == "connected"
    });
}

fn pair(root: &Path, relay: &Relay, approver: &Computer) {
    let mut child = ottirid(root, &["pair", "--relay", &relay.url()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut words = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut words)
        .unwrap();
    let code = DeviceCode::parse(words.trim()).unwrap();
    approver.ring.approve_device_code(&code).unwrap();
    assert!(child.wait().unwrap().success());
}

fn setup() -> (tempfile::TempDir, PathBuf, Relay, Computer) {
    common::isolate_home();
    let temp = tempfile::Builder::new()
        .prefix("oe-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap().join("profile");
    let relay = Relay::start();
    let computer = Computer::new(&relay);
    computer.create();
    (temp, root, relay, computer)
}

#[test]
fn a_native_host_joins_with_its_own_identity_and_reconnects_after_restart() {
    let (_temp, root, relay, computer) = setup();

    // Never creates a profile, and never leaves this machine.
    let missing = output(&root, &["pair", "--relay", &relay.url()]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(!root.exists());
    let host = Host::start(&root);
    let hosted = output(&root, &["pair", "--relay", "wss://relay.example.invalid"]);
    assert_eq!(hosted.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&hosted.stderr).contains("on this machine"));
    assert!(!root.join("xdg/state/host.enrollment").exists());

    pair(&root, &relay, &computer);
    wait_connected(&root);
    let key = identity(&root)["signKey"].clone();
    let chain = computer.ring.chain().unwrap();
    let membership = &chain.head().roster().membership;
    // The existing Computer keeps its own unit; the Host is a second, separate one.
    assert_eq!(membership.enrollments.len(), 2);
    let added = membership.enrollments.last().unwrap();
    assert_eq!(added.kind, EnrollmentKind::Daemon);
    assert_eq!(added.members.len(), 1);
    assert_eq!(serde_json::to_value(added.members[0]).unwrap(), key);

    host.stop();
    let saved = std::fs::read(roster(&root)).unwrap();
    let host = Host::start(&root);
    wait_connected(&root);
    assert_eq!(identity(&root)["signKey"], key);
    assert_eq!(std::fs::read(roster(&root)).unwrap(), saved);
    host.stop();

    // Ring state without the receipt of an explicit pairing stays refused.
    std::fs::remove_file(root.join("xdg/state/host.enrollment")).unwrap();
    let refused = output(&root, &["serve"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("enrolled Host state"));
}

/// A same-user client on the Host socket cannot register its own Desktop.
#[test]
fn only_the_pair_command_creates_a_membership() {
    let (_temp, root, relay, computer) = setup();
    let host = Host::start(&root);
    let companion = ottiri_hostlink::ring::companion_ipc::CompanionClient::for_store(
        roster(&root).parent().unwrap(),
    )
    .unwrap();
    let other = Computer::new(&relay);
    assert!(other.ring.register_companion(&companion).is_err());
    let ring = roster(&root).parent().unwrap().to_path_buf();
    assert!(!ring.join("roster.json").exists() && !ring.join("companion.json").exists());
    // None of it kept the profile from starting, or from pairing properly.
    host.stop();
    let host = Host::start(&root);
    pair(&root, &relay, &computer);
    wait_connected(&root);
    host.stop();
}

#[test]
fn a_removed_native_host_stays_removed_after_restart() {
    let (_temp, root, relay, computer) = setup();
    let host = Host::start(&root);
    pair(&root, &relay, &computer);
    wait_connected(&root);
    let chain = computer.ring.chain().unwrap();
    let membership = &chain.head().roster().membership;
    let key = membership.enrollments.last().unwrap().members[0];
    // Removed while the Host is offline: it must learn that by itself at its next start.
    host.stop();
    computer.ring.remove_member(&key).unwrap();
    let host = Host::start(&root);
    wait("removed membership set aside", || !roster(&root).exists());
    host.stop();
    let host = Host::start(&root);
    assert!(identity(&root)["ring"].is_null());
    host.stop();
}
