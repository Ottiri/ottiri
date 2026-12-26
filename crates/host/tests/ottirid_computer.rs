//! A profile's Desktop and Host as one Computer of a Ring: the real `ottirid`, the
//! Desktop side in this process, and the production Relay code on local workerd. Requires
//! `WORKERD` and `OTTIRI_ADOPTION_RELAY_DIR`.
mod common;
#[path = "desktop/relay_fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "desktop/workerd.rs"]
mod workerd;

use fixture::*;
use ottiri_hostlink::ring::adoption::{AdoptionOutcome, CreateDecision};
use ottiri_hostlink::ring::companion_ipc::CompanionClient;
use ottiri_hostlink::ring::{
    AdoptionTestHook, AdoptionTestPoint, DesktopRing, DesktopRingConfig, MembershipState,
};
use ottiri_protocol::ring::membership::EnrollmentKind;
use ottiri_protocol::ring::relay::transport::restrict_to_loopback;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use workerd::Relay;

struct Host(Child);
impl Host {
    fn start(root: &Path) -> Host {
        let host = Host(ottirid(root, &["serve"]).spawn().unwrap());
        wait("the Host listens", || {
            std::os::unix::net::UnixStream::connect(socket(root)).is_ok()
        });
        // The endpoint for the Desktop opens after the socket.
        wait("the Host takes the Desktop", || {
            std::os::unix::net::UnixStream::connect(client(root).endpoint()).is_ok()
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
    wait("the Host connected to the Relay", || {
        identity(root)["ring"]["state"] == "connected"
    });
}

/// The Desktop side as a window opens it: its state in the same profile.
fn desktop(root: &Path, hook: Option<AdoptionTestHook>) -> Arc<DesktopRing> {
    let mut cfg = DesktopRingConfig::new(root.join("xdg/data/ring"), "river".into());
    cfg.default_relay_url = ottiri_profile::LOOPBACK_RELAY_URL.into();
    cfg.hosted_relay_url = ottiri_profile::LOOPBACK_RELAY_URL.into();
    cfg.owner_retry = Duration::from_millis(20);
    cfg.backoff_unit = Duration::from_millis(10);
    cfg.adoption_test_hook = hook;
    let ring = DesktopRing::open(cfg, Arc::new(Quiet));
    ring.start_reconciler();
    ring
}

fn client(root: &Path) -> CompanionClient {
    CompanionClient::for_store(roster(root).parent().unwrap()).unwrap()
}

fn permit(root: &Path, relay: &str) {
    ottiri_profile::permit_enrollment(&ottiri_profile::inspect(root).unwrap(), relay).unwrap();
}

fn create(ring: &DesktopRing, root: &Path, relay: &str) -> Result<(), String> {
    match ring.create_computer_on(&client(root), relay, |p, lease| {
        Ok(CreateDecision::Confirm(lease.confirm(&p.proposal_hash)?))
    })? {
        AdoptionOutcome::Installed { .. } => Ok(()),
        AdoptionOutcome::Declined { .. } => Err("declined".into()),
    }
}

/// The members of this Desktop's own unit in the Ring.
fn unit(ring: &DesktopRing) -> (usize, Vec<serde_json::Value>) {
    let chain = ring.chain().unwrap();
    let membership = &chain.head().roster().membership;
    let unit = membership.enrollments.last().unwrap();
    assert_eq!(unit.kind, EnrollmentKind::Computer);
    let members = unit.members.iter();
    let members = members.map(|key| serde_json::to_value(key).unwrap());
    (membership.enrollments.len(), members.collect())
}

fn is_member(ring: &DesktopRing) -> bool {
    ring.chain().is_some() && matches!(ring.membership_state(), Ok(MembershipState::Member))
}

fn setup() -> (tempfile::TempDir, PathBuf, Relay) {
    common::isolate_home();
    restrict_to_loopback();
    let temp = tempfile::Builder::new()
        .prefix("oc-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap().join("profile");
    (temp, root, Relay::start())
}

#[test]
fn desktop_and_host_of_one_profile_become_one_computer() {
    let (temp, root, relay) = setup();
    let host = Host::start(&root);
    let ring = desktop(&root, None);

    // Nothing happens before the user asked for it: no registration, not even keys.
    assert!(create(&ring, &root, &relay.url()).is_err());
    assert!(!roster(&root).with_file_name("keys.json").exists());
    assert!(!roster(&root).with_file_name("companion.json").exists());

    permit(&root, &relay.url());
    // Another Desktop cannot take this Host, with or without that permission.
    let mut cfg = DesktopRingConfig::new(temp.path().join("other"), "other".into());
    cfg.owner_retry = Duration::from_millis(20);
    let other = DesktopRing::open(cfg, Arc::new(Quiet));
    let refused = other.register_companion(&client(&root)).unwrap_err();
    assert!(refused.contains("desktop_refused"), "{refused}");
    other.quit();

    create(&ring, &root, &relay.url()).unwrap();
    wait_connected(&root);
    let key = identity(&root)["signKey"].clone();
    let (units, members) = unit(&ring);
    assert_eq!((units, members.len()), (1, 2));
    assert!(members.contains(&key));

    // Both come back with the same keys.
    host.stop();
    ring.quit();
    drop(ring);
    let host = Host::start(&root);
    let ring = desktop(&root, None);
    wait_connected(&root);
    assert_eq!(identity(&root)["signKey"], key);
    assert_eq!(unit(&ring), (1, members));
    wait("the Desktop is a member again", || is_member(&ring));
    ring.quit();
    host.stop();
}

/// The Relay has accepted the new Computer, and the Host dies before it learns that.
#[test]
fn an_interrupted_create_is_finished_after_a_restart() {
    let (_temp, root, relay) = setup();
    let host = Host::start(&root);
    permit(&root, &relay.url());
    let pid = host.0.id() as i32;
    let hook = AdoptionTestHook(Arc::new(move |point| {
        if matches!(point, AdoptionTestPoint::AcceptedBeforeCompanionInstall) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            std::thread::sleep(Duration::from_millis(200));
        }
    }));
    let ring = desktop(&root, Some(hook));
    assert!(create(&ring, &root, &relay.url()).is_err());
    ring.quit();
    drop((ring, host));

    let host = Host::start(&root);
    let ring = desktop(&root, None);
    wait("the reconciler finishes Create", || is_member(&ring));
    wait_connected(&root);
    let (units, members) = unit(&ring);
    assert_eq!((units, members.len()), (1, 2));
    ring.quit();
    host.stop();
}

#[test]
fn joining_cancelling_leaving_and_starting_over() {
    let (_temp, root, relay) = setup();
    let approver = Computer::new(&relay);
    approver.create();
    let mut host = Host::start(&root);
    permit(&root, &relay.url());
    let ring = desktop(&root, None);
    let join = || {
        ring.begin_join_cancellable(
            &client(&root),
            Arc::new(AtomicBool::new(false)),
            Some(&relay.url()),
        )
        .unwrap()
    };

    let offer = join();
    offer.cancel_join();
    drop(offer);
    assert!(!is_member(&ring));
    // The registration that stays behind does not keep the Host from starting.
    host.stop();
    host = Host::start(&root);

    let offer = join();
    let code = offer.code.clone();
    std::thread::scope(|scope| {
        let approval = scope.spawn(|| approver.ring.approve_device_code(&code));
        assert!(matches!(
            offer.wait().unwrap(),
            AdoptionOutcome::Installed { .. }
        ));
        approval.join().unwrap().unwrap();
    });
    wait_connected(&root);
    let (units, members) = unit(&ring);
    assert_eq!((units, members.len()), (2, 2));
    assert!(members.contains(&identity(&root)["signKey"]));

    // Leave: both identities go.
    let own = ring.view().members;
    let own = own.iter().find(|member| member.this_app).unwrap().sign_key;
    ring.remove_member(&own).unwrap();
    wait("the Host has left", || !roster(&root).exists());
    wait("the Desktop has left", || !is_member(&ring));
    host.stop();
    let host = Host::start(&root);
    assert!(identity(&root)["ring"].is_null());
    let until = std::time::Instant::now() + WAIT;
    while let Err(error) = create(&ring, &root, &relay.url()) {
        assert!(std::time::Instant::now() < until, "Create again: {error}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(unit(&ring).0, 1);
    wait_connected(&root);
    ring.quit();
    host.stop();
}

/// Whoever names it, a Relay on another machine is never contacted. This machine's own
/// outside address stands in for one, so that a contact would be seen.
#[test]
fn another_machines_relay_is_never_contacted() {
    let (_temp, root, relay) = setup();
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    // Chooses the outside address. Nothing is sent.
    probe.connect("192.0.2.1:9").unwrap();
    let address = probe.local_addr().unwrap().ip();
    assert!(!address.is_loopback());
    let listener = std::net::TcpListener::bind((address, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let foreign = format!("wss://{address}:{}", listener.local_addr().unwrap().port());

    let host = Host::start(&root);
    permit(&root, &relay.url());
    let ring = desktop(&root, None);
    assert!(create(&ring, &root, &foreign).is_err());
    let offer = ring.begin_join_cancellable(
        &client(&root),
        Arc::new(AtomicBool::new(false)),
        Some(&foreign),
    );
    assert!(offer.is_err());
    std::thread::sleep(Duration::from_millis(500));
    assert!(listener.accept().is_err(), "contacted {foreign}");
    // The refusals leave nothing behind that keeps the profile from being used.
    create(&ring, &root, &relay.url()).unwrap();
    wait_connected(&root);
    ring.quit();
    host.stop();
}
