//! `ottirid pair` on a machine whose Ottiri app registered with its Host: while the app is
//! closed, busy or stalled, and what its administration socket accepts.
mod common;
use ottiri_hostlink::ring::administration::{
    AdministrationClient, AdministrationRequest as R, AdministrationStatus as S,
};
use ottiri_hostlink::ring::{DesktopRing, DesktopRingConfig, RingObserver, RingView};
use ottiri_hostlink::{Dialer, Manager, ManagerConfig, Observer, Routes};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

struct Quiet;
impl RingObserver for Quiet {
    fn changed(&self, _: &RingView) {}
}
impl Observer for Quiet {
    fn status(&self, _: &ottiri_hostlink::HostStatus) {}
    fn terminals(&self, _: &str, _: &[ottiri_protocol::msg::TerminalInfo]) {}
}
struct NoNetwork;
impl Routes for NoNetwork {
    fn dialer(&self, _: &ottiri_hostlink::HostConfig) -> Box<dyn Dialer> {
        panic!("startup must not dial a Host");
    }
}
fn administration_deadline() -> Instant {
    Instant::now() + Duration::from_secs(8)
}
struct Fixture {
    home: common::TestHome,
    desktop: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let home = common::TestHome::new();
        common::ServeProc::once(&home);
        let desktop = home.desktop();
        home.permit("ws://127.0.0.1:9");
        Self { home, desktop }
    }
    fn daemon_dir(&self) -> PathBuf {
        self.home.paths().ring_dir
    }
    fn socket(&self) -> PathBuf {
        self.home.paths().socket
    }
    /// The app registered with its Host once; both are stopped.
    fn registered() -> Self {
        let f = Self::new();
        let ring = f.ring();
        f.register(&ring);
        ring.quit();
        f
    }
    fn register(&self, ring: &DesktopRing) -> ottiri_protocol::ring::companion::CompanionProfile {
        let config = ottiri_host::server::Config::new(self.home.home(), self.home.paths());
        let host = ottiri_host::server::Server::start(config).unwrap();
        let client =
            ottiri_hostlink::ring::companion_ipc::CompanionClient::for_store(&self.daemon_dir())
                .unwrap();
        let profile = ring.register_companion(&client).unwrap();
        host.shutdown();
        profile
    }
    fn pair_command(&self, relay: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ottirid"));
        command
            .arg("--profile")
            .arg(&self.home.profile().root)
            .args(["pair", "--relay", relay])
            .env("OTTIRI_LOCAL_RELAY", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    fn ring(&self) -> Arc<DesktopRing> {
        let mut cfg = DesktopRingConfig::new(self.desktop.clone(), "local computer".into());
        cfg.owner_retry = Duration::from_millis(20);
        DesktopRing::open(cfg, Arc::new(Quiet))
    }
    fn manager(&self, ring: &DesktopRing) -> Arc<Manager> {
        let manager = Arc::new(Manager::new(ManagerConfig::new(
            "1.5.0",
            Arc::new(NoNetwork),
            Arc::new(Quiet),
        )));
        ring.attach_manager(&manager).unwrap();
        wait(|| AdministrationClient::connect(&self.desktop, administration_deadline()).is_ok());
        manager
    }
    /// How long a pair command takes besides its pairing: this build's (large, unoptimized)
    /// binary hashes itself first.
    fn startup(&self) -> Duration {
        let began = Instant::now();
        let (mut child, _lines) = self.pair(1);
        child.0.wait().unwrap();
        began.elapsed()
    }
    fn pair(&self, ttl: u64) -> (OwnedChild, mpsc::Receiver<String>) {
        self.pair_on_relay(ttl, "ws://127.0.0.1:9")
    }
    fn pair_on_relay(&self, ttl: u64, relay: &str) -> (OwnedChild, mpsc::Receiver<String>) {
        let mut child = self
            .pair_command(relay)
            .env("OTTIRID_PAIR_TTL_MS", ttl.to_string())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let _ = tx.send(common::short_commands(&line.unwrap()));
            }
        });
        (OwnedChild(child), rx)
    }
}
/// 200 ms for the pairing, 100 ms to cancel it, and a margin that no further IO budget fits into.
fn pair_limit() -> Duration {
    Fixture::registered().startup() + Duration::from_millis(600)
}
struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn wait(mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + common::T;
    while !ready() {
        assert!(Instant::now() < until, "startup deadline");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn assert_no_membership(f: &Fixture) {
    assert!(!f.daemon_dir().join("roster.json").exists());
    let store = ottiri_hostlink::ring::store::Store::new(f.desktop.clone());
    assert!(store.load().unwrap().0.is_none());
}
fn expired_pending(f: &Fixture) {
    // Even a future fallback regression must not contact the deployed default Relay.
    // The owned listener also proves that a pending registered CLI makes no Relay dial.
    let relay_sentinel = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    relay_sentinel.set_nonblocking(true).unwrap();
    let relay = format!("ws://{}", relay_sentinel.local_addr().unwrap());
    let (mut child, rx) = f.pair_on_relay(450, &relay);
    let line = rx.recv_timeout(common::T).unwrap();
    assert!(
        line == "Waiting for another device to add this machine...",
        "{line}"
    );
    assert!(
        child.0.try_wait().unwrap().is_none(),
        "must stay pending, not exit success/error immediately"
    );
    wait(|| child.0.try_wait().unwrap().is_some());
    assert_eq!(child.0.wait().unwrap().code(), Some(5));
    assert!(
        matches!(relay_sentinel.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "registered pending CLI must not dial the Relay"
    );
    let rest: Vec<_> = rx.iter().collect();
    assert!(!rest.iter().any(
        |line| ottiri_protocol::ring::device_code::DeviceCode::parse(line).is_ok()
            || line.starts_with("Added this machine")
    ));
    assert!(rest
        .iter()
        .any(|line| line == "These words have expired. Run ottirid pair again for new words."));
    assert_no_membership(f);
}
/// With the words still good for minutes, a registered Computer whose Ottiri app is
/// closed is told to open it (stderr, exit 1) after a short wait: no words, no Relay dial,
/// no membership.
fn closed_desktop_says_to_open_ottiri(f: &Fixture) {
    let relay_sentinel = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    relay_sentinel.set_nonblocking(true).unwrap();
    let mut child = f
        .pair_command(&format!("ws://{}", relay_sentinel.local_addr().unwrap()))
        .env("OTTIRID_PAIR_DESKTOP_WAIT_MS", "300")
        .spawn()
        .unwrap();
    wait(|| child.try_wait().unwrap().is_some());
    let output = child.wait_with_output().unwrap();
    let (out, err) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(output.status.code(), Some(1), "{out}{err}");
    assert_eq!(
        common::short_commands(err.trim()),
        "Ottiri isn't open on this computer. Open Ottiri, then run ottirid pair again."
    );
    assert!(!err.contains("ottirid serve"), "{err}");
    assert!(
        !out.lines()
            .any(|line| line.starts_with("Added this machine")
                || ottiri_protocol::ring::device_code::DeviceCode::parse(line).is_ok()),
        "no words without the open app"
    );
    assert!(
        matches!(relay_sentinel.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "a Computer whose app is closed must not dial the Relay"
    );
    assert_no_membership(f);
}
#[test]
fn pair_waits_for_a_registered_app_that_is_closed() {
    let f = Fixture::new();
    let ring = f.ring();
    let profile = f.register(&ring);
    assert_eq!(Path::new(&profile.daemon_store), f.daemon_dir());
    assert!(f.daemon_dir().join("companion.json").exists());
    assert_no_membership(&f);
    let keys = std::fs::read(f.daemon_dir().join("keys.json")).unwrap();
    let desktop = std::fs::read(f.desktop.join("ring.json")).ok();
    ring.quit();
    drop(ring);
    expired_pending(&f);
    closed_desktop_says_to_open_ottiri(&f);
    let (mut cancel, rx) = f.pair(5_000);
    assert!(
        rx.recv_timeout(common::T).unwrap() == "Waiting for another device to add this machine..."
    );
    unsafe {
        libc::kill(cancel.0.id() as i32, libc::SIGINT);
    }
    wait(|| cancel.0.try_wait().unwrap().is_some());
    assert!(!cancel.0.wait().unwrap().success());
    assert_eq!(
        std::fs::read(f.daemon_dir().join("keys.json")).unwrap(),
        keys
    );
    assert_eq!(std::fs::read(f.desktop.join("ring.json")).ok(), desktop);
    assert!(!f.socket().exists(), "CLI must not autostart GUI or serve");
}
#[test]
fn protected_administration_before_membership_epoch_cancel_follower_and_owner_death() {
    let f = Fixture::new();
    let ring = f.ring();
    let manager = f.manager(&ring);
    let mut cli = AdministrationClient::connect(&f.desktop, administration_deadline()).unwrap();
    let operation = uuid::Uuid::new_v4();
    assert_eq!(
        cli.request(R::Cancel { operation }, administration_deadline())
            .unwrap(),
        S::Cancelled
    );
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 60;
    assert_eq!(
        cli.request(
            R::Start {
                operation,
                expires_at,
                offer: test_offer(expires_at),
                monotonic_expires_at_ns: test_monotonic_deadline(),
            },
            administration_deadline()
        )
        .unwrap(),
        S::Cancelled
    );
    let mut follower =
        AdministrationClient::connect(&f.desktop, administration_deadline()).unwrap();
    assert_eq!(
        follower
            .request(R::Status { operation }, administration_deadline())
            .unwrap(),
        S::Unknown
    );
    let next = uuid::Uuid::new_v4();
    assert_eq!(
        follower
            .request(
                R::Start {
                    operation: next,
                    expires_at,
                    offer: test_offer(expires_at),
                    monotonic_expires_at_ns: test_monotonic_deadline(),
                },
                administration_deadline()
            )
            .unwrap(),
        S::ComputerPending
    );
    assert_eq!(
        follower
            .request(R::InvalidateOrigin {}, administration_deadline())
            .unwrap(),
        S::OriginInvalidated
    );
    assert_eq!(
        follower
            .request(
                R::Start {
                    operation: next,
                    expires_at,
                    offer: test_offer(expires_at),
                    monotonic_expires_at_ns: test_monotonic_deadline(),
                },
                administration_deadline()
            )
            .unwrap(),
        S::OriginInvalidated
    );
    ring.quit();
    assert!(cli
        .request(R::Status { operation }, administration_deadline())
        .is_err());
    manager.shutdown();
    // New owner has a new epoch and no reconstructed pending operations.
    let new_ring = f.ring();
    let new_manager = f.manager(&new_ring);
    let mut new_cli = AdministrationClient::connect(&f.desktop, administration_deadline()).unwrap();
    assert_eq!(
        new_cli
            .request(R::Status { operation }, administration_deadline())
            .unwrap(),
        S::Unknown
    );
    new_ring.quit();
    new_manager.shutdown();
    assert_no_membership(&f);
}
#[test]
fn an_unreadable_registration_never_shows_words() {
    let f = Fixture::registered();
    std::fs::write(f.daemon_dir().join("companion.json"), b"malformed").unwrap();
    let (mut cli, rx) = f.pair(100);
    wait(|| cli.0.try_wait().unwrap().is_some());
    assert_eq!(cli.0.wait().unwrap().code(), Some(1));
    assert!(rx.iter().collect::<Vec<_>>().is_empty());
}

fn send_wire(stream: &mut std::os::unix::net::UnixStream, value: serde_json::Value) {
    let bytes = serde_json::to_vec(&value).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&0u64.to_be_bytes()).unwrap();
    stream.write_all(&bytes).unwrap();
}
fn read_wire(
    stream: &mut std::os::unix::net::UnixStream,
) -> Result<serde_json::Value, std::io::Error> {
    use std::io::Read;
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header) as usize;
    assert!(size < 4096);
    let mut key = [0; 8];
    stream.read_exact(&mut key)?;
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}
fn wire_hello(f: &Fixture) -> (std::os::unix::net::UnixStream, serde_json::Value) {
    use sha2::{Digest, Sha256};
    let mut stream = ottiri_core::local_ipc::protected_connect(
        &f.desktop.join("host-broker.sock"),
        Duration::from_secs(2),
    )
    .unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let profile = format!(
        "{:x}",
        Sha256::digest(f.desktop.as_os_str().as_encoded_bytes())
    );
    send_wire(
        &mut stream,
        serde_json::json!({"type":"hello", "version":1, "profile_id":profile}),
    );
    let welcome = read_wire(&mut stream).unwrap();
    assert_eq!(welcome["type"], "welcome");
    assert_eq!(read_wire(&mut stream).unwrap()["type"], "snapshot");
    (stream, welcome["owner_epoch"].clone())
}
#[test]
fn protected_wire_forged_confirm_cli_flag_and_stale_epoch_release_no_proofs() {
    let f = Fixture::new();
    let ring = f.ring();
    let manager = f.manager(&ring);
    for request in [
        serde_json::json!({"action":"confirm"}),
        serde_json::json!({"action":"sign"}),
        serde_json::json!({"action":"request-owner-focus", "gui":true}),
    ] {
        let (mut stream, epoch) = wire_hello(&f);
        send_wire(
            &mut stream,
            serde_json::json!({"type":"administration", "owner_epoch":epoch, "request_id":1, "request":request}),
        );
        assert!(read_wire(&mut stream).is_err());
    }
    let (mut wrong_epoch, _) = wire_hello(&f);
    send_wire(
        &mut wrong_epoch,
        serde_json::json!({"type":"administration", "owner_epoch":uuid::Uuid::new_v4(), "request_id":1,
        "request":{"action":"start", "operation":uuid::Uuid::new_v4(), "expires_at":1}}),
    );
    assert!(read_wire(&mut wrong_epoch).is_err());
    let out = Command::new(env!("CARGO_BIN_EXE_ottirid"))
        .arg("--profile")
        .arg(&f.home.profile().root)
        .args(["pair", "--confirm"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(!f.daemon_dir().join("keys.json").exists());
    assert!(!f.desktop.join("ring.json").exists());
    ring.quit();
    manager.shutdown();
}

#[test]
fn pair_refuses_a_ring_store_behind_a_link() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    let state = f.home.home().join(ottiri_core::STATE_FOLDER);
    let _ = std::fs::remove_dir_all(&state);
    std::os::unix::fs::symlink(outside.path(), &state).unwrap();
    let (mut cli, rx) = f.pair(100);
    wait(|| cli.0.try_wait().unwrap().is_some());
    assert_eq!(cli.0.wait().unwrap().code(), Some(1));
    assert!(rx.iter().collect::<Vec<_>>().is_empty());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

fn fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
}
#[test]
fn a_fifo_as_the_registration_never_blocks_pair() {
    let f = Fixture::registered();
    let path = f.daemon_dir().join("companion.json");
    std::fs::remove_file(&path).unwrap();
    fifo(&path);
    let (mut cli, rx) = f.pair(100);
    let until = Instant::now() + common::T;
    while cli.0.try_wait().unwrap().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        cli.0.try_wait().unwrap().is_some(),
        "the FIFO must not hold the command"
    );
    assert_eq!(cli.0.wait().unwrap().code(), Some(1));
    assert!(rx.iter().collect::<Vec<_>>().is_empty());
    assert_no_membership(&f);
}

/// How long a CLI with 200 ms for its pairing takes when its Desktop stalls.
fn stalled_administration_cli(stall_hello: bool) -> Duration {
    let f = Fixture::registered();
    let listener =
        ottiri_core::local_ipc::ProtectedListener::bind(f.desktop.join("host-broker.sock"))
            .unwrap();
    let server = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        let mut stream = loop {
            if let Ok(stream) = listener.accept() {
                break stream;
            }
            assert!(Instant::now() < until, "actual CLI did not connect");
            std::thread::sleep(Duration::from_millis(5));
        };
        stream
            .set_read_timeout(Some(Duration::from_millis(700)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_millis(700)))
            .unwrap();
        let hello = read_wire(&mut stream).unwrap();
        if stall_hello {
            std::thread::sleep(Duration::from_millis(800));
            return Vec::new();
        }
        std::thread::sleep(Duration::from_millis(100));
        send_wire(
            &mut stream,
            serde_json::json!({"type":"welcome", "version":1, "profile_id":hello["profile_id"],
            "owner_epoch":uuid::Uuid::new_v4(), "client_id":uuid::Uuid::new_v4()}),
        );
        let start = read_wire(&mut stream).unwrap();
        assert_eq!(start["request"]["action"], "start");
        std::thread::sleep(Duration::from_millis(350));
        // A late result must not release a new focus request after the original CLI TTL.
        let reply = serde_json::to_vec(&serde_json::json!({"type":"reply", "request_id":start["request_id"], "result":{"Ok":"computer-pending"}})).unwrap();
        let sent = stream
            .write_all(&(reply.len() as u32).to_be_bytes())
            .and_then(|()| stream.write_all(&0u64.to_be_bytes()))
            .and_then(|()| stream.write_all(&reply));
        if sent.is_err() {
            return Vec::new();
        }
        read_wire(&mut stream).into_iter().collect::<Vec<_>>()
    });
    let began = Instant::now();
    let (mut cli, rx) = f.pair(200);
    wait(|| cli.0.try_wait().unwrap().is_some());
    let elapsed = began.elapsed();
    assert_eq!(cli.0.wait().unwrap().code(), Some(5));
    let later = server.join().unwrap();
    assert!(
        later
            .iter()
            .all(|message| message["request"]["action"] != "request-owner-focus"),
        "late Start reply must not cause post-expiry focus: {later:?}"
    );
    assert!(!rx
        .iter()
        .any(|line| ottiri_protocol::ring::device_code::DeviceCode::parse(&line).is_ok()));
    elapsed
}
#[test]
fn actual_cli_hello_stall_does_not_extend_original_deadline() {
    common::in_time(pair_limit, || stalled_administration_cli(true));
}
#[test]
fn actual_cli_start_response_stall_does_not_release_focus_or_renew_io_deadline() {
    common::in_time(pair_limit, || stalled_administration_cli(false));
}

#[test]
fn actual_cli_cancel_cleanup_is_limited_to_explicit_100ms_allowance() {
    common::in_time(pair_limit, stalled_cancel_cli);
}

/// The same when its Desktop does not answer the cancel.
fn stalled_cancel_cli() -> Duration {
    let f = Fixture::registered();
    let listener =
        ottiri_core::local_ipc::ProtectedListener::bind(f.desktop.join("host-broker.sock"))
            .unwrap();
    let server = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        let mut stream = loop {
            if let Ok(stream) = listener.accept() {
                break stream;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let hello = read_wire(&mut stream).unwrap();
        send_wire(
            &mut stream,
            serde_json::json!({"type":"welcome", "version":1, "profile_id":hello["profile_id"],
            "owner_epoch":uuid::Uuid::new_v4(), "client_id":uuid::Uuid::new_v4()}),
        );
        loop {
            let request = read_wire(&mut stream).unwrap();
            let action = request["request"]["action"].as_str().unwrap();
            if action == "cancel" {
                std::thread::sleep(Duration::from_millis(800));
                return;
            }
            let status = match action {
                "start" | "status" => "computer-pending",
                "request-owner-focus" => "owner-focus-requested",
                _ => panic!("unexpected administration action"),
            };
            send_wire(
                &mut stream,
                serde_json::json!({"type":"reply", "request_id":request["request_id"], "result":{"Ok":status}}),
            );
        }
    });
    let began = Instant::now();
    let (mut cli, rx) = f.pair(200);
    wait(|| cli.0.try_wait().unwrap().is_some());
    let elapsed = began.elapsed();
    assert_eq!(cli.0.wait().unwrap().code(), Some(5));
    server.join().unwrap();
    assert!(!rx
        .iter()
        .any(|line| ottiri_protocol::ring::device_code::DeviceCode::parse(&line).is_ok()));
    elapsed
}

#[test]
fn actual_registered_cli_expires_while_classification_lock_is_still_held() {
    let f = Fixture::registered();
    let admin = ottiri_core::local_ipc::ProtectedListener::bind(f.desktop.join("host-broker.sock"))
        .unwrap();
    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    relay.set_nonblocking(true).unwrap();
    let relay_url = format!("ws://{}", relay.local_addr().unwrap());
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.daemon_dir().join("ring.lock"))
        .unwrap();
    lock.lock().unwrap();
    let began = Instant::now();
    let (mut cli, rx) = f.pair_on_relay(200, &relay_url);
    // The lock is held all the time: a CLI that waits for it never ends by itself.
    let test_until = began + common::T;
    while cli.0.try_wait().unwrap().is_none() && Instant::now() < test_until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let exited_before_unlock = cli.0.try_wait().unwrap().is_some();
    // Bounded pre-fix RED cleanup: kill/reap the child without releasing its awaited lock.
    if !exited_before_unlock {
        cli.0.kill().unwrap();
    }
    let status = cli.0.wait().unwrap();
    let lines: Vec<_> = rx.iter().collect();
    assert!(
        matches!(admin.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "no administration connection/Start/focus may escape blocked classification"
    );
    assert!(
        matches!(relay.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "classification must not fall back to a Relay dial"
    );
    assert!(!f.daemon_dir().join("roster.json").exists());
    assert!(!lines
        .iter()
        .any(|line| ottiri_protocol::ring::device_code::DeviceCode::parse(line).is_ok()));
    drop(lock);
    assert!(
        exited_before_unlock,
        "original 200ms deadline must expire before classification lock release"
    );
    assert_eq!(status.code(), Some(5));
    assert!(lines
        .iter()
        .any(|line| line == "These words have expired. Run ottirid pair again for new words."));
}

fn test_offer(expires_at: u64) -> ottiri_hostlink::ring::adoption::JoinOfferInput {
    ottiri_hostlink::ring::adoption::JoinOfferInput {
        operation: ottiri_protocol::ring::b64::encode(&[1; 32]),
        code: ottiri_protocol::ring::device_code::DeviceCode::from_bytes([2; 12]),
        relay_url: "ws://127.0.0.1:9".into(),
        expires_at,
    }
}

fn test_monotonic_deadline() -> u64 {
    static BOUND: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *BOUND.get_or_init(|| {
        ottiri_hostlink::ring::administration::monotonic::capture(
            Instant::now() + Duration::from_secs(600),
        )
        .unwrap()
    })
}
