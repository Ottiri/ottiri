//! A world for pairing and Ring changes: the Relay on local workerd, a fault
//! proxy in front of it, real Computers (a `DesktopRing` with an in-process Daemon as its
//! local counterpart) and phones (the app's `RingHandle`).
//!
//! Build the Relay first (`cd services/relay && npm ci && npm run build` from the repository
//! root; the Mobile’s `scripts/ci-local.sh` does this).
//! `OTTIRI_RELAY_DIR` and `WORKERD` override where it and the workerd binary are looked for;
//! a missing one fails the test (never a skip).
#![allow(dead_code)]

use crate::common::*;

/// Faults at exact protocol frames.
pub mod fault_proxy;
use ottiri_ffi::store::{DeviceFile, Store, VaultBlob};
use ottiri_ffi::vault::{SeedVault, VaultError, Wrapped};
use ottiri_ffi::{FfiError, KeyProtection, Link, Phase, RingHandle};
use ottiri_host::server::ServerHandle;
use ottiri_hostlink::ring::adoption::{AdoptionOutcome, CreateDecision};
use ottiri_hostlink::ring::companion_ipc::CompanionClient;
use ottiri_hostlink::ring::{DesktopRing, DesktopRingConfig};
use ottiri_hostlink::ring::{PairingEvent, PairingObserver};
use ottiri_hostlink::{Dialer, HostConfig, HostStatus, Manager, ManagerConfig, Observer, Routes};
use ottiri_protocol::msg::TerminalInfo;
use ottiri_protocol::ring::membership::EnrollmentKind;
use ottiri_protocol::ring::pairing::PairingOffer;
use ottiri_protocol::ring::relay::contract::{relay_version, RelayTarget};
use ottiri_protocol::ring::relay::pair::{
    adopt_mobile_as_guest_with_ready, MobileAdoptionRequest, MobileEnrollment, PairOptions,
};
use ottiri_protocol::ring::relay::RingTimeouts;
use ottiri_protocol::ring::{b64, DeviceKeys, RingId, Role, RosterChain, SignKey, SignedRoster};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::{fd::AsRawFd, unix::process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const WAIT: Duration = Duration::from_secs(20);

// ---- The production Relay on workerd ---------------------------------------------------

/// The workerd binary npm installed for this platform.
fn installed_workerd(root: &Path) -> PathBuf {
    let package = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "workerd-linux-64",
        ("linux", "aarch64") => "workerd-linux-arm64",
        ("macos", "aarch64") => "workerd-darwin-arm64",
        ("macos", "x86_64") => "workerd-darwin-64",
        (os, arch) => panic!("no workerd package for {os}/{arch}: set WORKERD"),
    };
    root.join("node_modules/@cloudflare")
        .join(package)
        .join("bin/workerd")
}

const CONFIG_VARS: [&str; 11] = [
    "RELAY_ORIGIN",
    "GATEWAY_PUBLIC_KEYS",
    "AUTH_TIMEOUT_MS",
    "QUOTA_FRAMES_PER_DAY",
    "PAIR_OPENS_PER_MINUTE",
    "PAIR_MAX_SLOTS",
    "PAIR_MAX_SLOTS_PER_PREFIX",
    "PAIR_TTL_MS",
    "CLIENT_IP_HEADER",
    "PUSH_GATEWAY_URL",
    "FOREGROUND_LEASE_MS",
];

pub struct Workerd {
    _data: tempfile::TempDir,
    pub port: u16,
    child: Child,
    log: PathBuf,
}

impl Workerd {
    pub fn start() -> Workerd {
        Workerd::start_with(&[])
    }

    /// With Relay configuration variables (`relay/README.md`) set; the rest unset.
    pub fn start_with(env: &[(&str, &str)]) -> Workerd {
        let manifest = manifest_dir();
        let root = std::env::var_os("OTTIRI_RELAY_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| manifest.join("../../../../services/relay"));
        let root = root.canonicalize().expect("the relay directory");
        let bin = std::env::var_os("WORKERD")
            .map(PathBuf::from)
            .unwrap_or_else(|| installed_workerd(&root));
        assert!(
            root.join("dist/index.js").is_file(),
            "no relay build at {}: run `npm ci && npm run build` in services/relay/",
            root.display()
        );
        assert!(bin.is_file(), "no workerd at {}", bin.display());
        let data = tempfile::Builder::new()
            .prefix("of-workerd")
            .tempdir()
            .unwrap();
        std::fs::create_dir(data.path().join("disk")).unwrap();
        let log = data.path().join("workerd.log");
        let out = std::fs::File::create(&log).unwrap();
        // workerd gets the listening socket itself on Unix, so that nothing else can take
        // the port in between. Elsewhere a lost race fails readiness loudly.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        #[cfg(unix)]
        let socket = format!("--socket-fd=http={}", listener.as_raw_fd());
        #[cfg(not(unix))]
        let socket = {
            drop(listener);
            format!("--socket-addr=http=127.0.0.1:{port}")
        };
        let mut cmd = Command::new(&bin);
        cmd.current_dir(&root)
            .arg("serve")
            .arg("workerd/config.capnp")
            .arg(socket)
            .arg(format!(
                "--directory-path=disk={}",
                data.path().join("disk").display()
            ))
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out);
        for name in CONFIG_VARS {
            cmd.env_remove(name);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        unsafe {
            let fd = listener.as_raw_fd();
            cmd.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let mut child = cmd.spawn().expect("spawn workerd");
        #[cfg(unix)]
        drop(listener);
        let until = Instant::now() + WAIT;
        loop {
            if child.try_wait().unwrap().is_some() || Instant::now() > until {
                let _ = child.kill();
                panic!(
                    "workerd did not start: {}",
                    std::fs::read_to_string(&log).unwrap_or_default()
                );
            }
            if healthy(port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Workerd {
            _data: data,
            port,
            child,
            log,
        }
    }

    /// Whether it stands still: connections stay open, and nothing is answered.
    #[cfg(unix)]
    #[allow(dead_code)]
    pub fn paused(&self, on: bool) {
        let signal = if on { libc::SIGSTOP } else { libc::SIGCONT };
        let pid = self.child.id() as libc::pid_t;
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }

    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    /// The head version the Relay itself holds for `ring` (its challenge), straight to
    /// workerd, past any proxy.
    pub fn head_version(&self, ring: &RingId) -> u64 {
        relay_version(
            &RelayTarget {
                url: self.url(),
                tls: None,
                auth_timeout: Duration::from_secs(10),
                gateway: None,
                quota_frames_per_day: None,
                pair_opens_per_minute: None,
                pair_ttl: None,
                client_ip_header: None,
                fake_gateway: None,
                foreground_lease: None,
            },
            ring,
        )
    }
}

fn healthy(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = s.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut b = [0; 32];
    s.read(&mut b)
        .is_ok_and(|n| b[..n].starts_with(b"HTTP/1.1 200"))
}

impl Drop for Workerd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!(
                "workerd log:\n{}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
        }
    }
}

// ---- A fault proxy in front of the Relay -----------------------------------------------

/// What a proxied connection is, by its upgrade request's path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `…/v1/ring/{id}`: a member's (or a proposal reader's) Ring connection.
    Ring,
    /// `…/v1/pair/{slot}`: a pairing pipe.
    Pair,
    Other,
}

/// The one fault the proxy applies; each cut fires once per [`Proxy::set`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Pass,
    /// Closes every Ring connection and refuses new ones; pairing pipes still work.
    BlockRing,
    /// The next client-to-Relay chunk on a Ring connection numbered below `before`: forward
    /// it (or not), then cut that connection before any answer comes back.
    CutRingAfterUpstream {
        before: usize,
        forward: bool,
    },
    /// The next Relay-to-client chunk on a pairing pipe numbered `from` or later: dropped,
    /// and the pipe cut.
    CutPairDownstream {
        from: usize,
    },
}

struct ProxyState {
    rule: Rule,
    next: usize,
    conns: Vec<(Kind, TcpStream, TcpStream)>,
}

/// A TCP proxy that knows which connection is which (from the WebSocket upgrade path).
pub struct Proxy {
    pub port: u16,
    state: Arc<Mutex<ProxyState>>,
    fired: Arc<AtomicBool>,
}

impl Proxy {
    pub fn start(upstream: u16) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(ProxyState {
            rule: Rule::Pass,
            next: 0,
            conns: Vec::new(),
        }));
        let fired = Arc::new(AtomicBool::new(false));
        let (st, fd) = (state.clone(), fired.clone());
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                let (st, fd) = (st.clone(), fd.clone());
                std::thread::spawn(move || serve(client, upstream, st, fd));
            }
        });
        Proxy { port, state, fired }
    }

    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    /// How many connections came so far (the next one gets this number).
    pub fn count(&self) -> usize {
        self.state.lock().unwrap().next
    }

    pub fn set(&self, rule: Rule) {
        let mut st = self.state.lock().unwrap();
        st.rule = rule;
        self.fired.store(false, Ordering::SeqCst);
        if rule == Rule::BlockRing {
            for (kind, c, u) in &st.conns {
                if *kind == Kind::Ring {
                    let _ = c.shutdown(Shutdown::Both);
                    let _ = u.shutdown(Shutdown::Both);
                }
            }
        }
    }

    /// Whether the current rule's cut happened.
    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

fn serve(
    mut client: TcpStream,
    upstream: u16,
    state: Arc<Mutex<ProxyState>>,
    fired: Arc<AtomicBool>,
) {
    let Ok(mut up) = TcpStream::connect(("127.0.0.1", upstream)) else {
        return;
    };
    let mut first = vec![0; 16 * 1024];
    let Ok(n) = client.read(&mut first) else {
        return;
    };
    first.truncate(n);
    let line = String::from_utf8_lossy(&first[..n.min(512)]).to_string();
    let kind = if line.contains("/v1/ring/") {
        Kind::Ring
    } else if line.contains("/v1/pair/") {
        Kind::Pair
    } else {
        Kind::Other
    };
    let id = {
        let mut st = state.lock().unwrap();
        let id = st.next;
        st.next += 1;
        if kind == Kind::Ring && st.rule == Rule::BlockRing {
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
        st.conns
            .push((kind, client.try_clone().unwrap(), up.try_clone().unwrap()));
        id
    };
    if up.write_all(&first).is_err() {
        return;
    }
    let cut = |a: &TcpStream, b: &TcpStream| {
        let _ = a.shutdown(Shutdown::Both);
        let _ = b.shutdown(Shutdown::Both);
    };
    // Relay -> client.
    {
        let (mut from, mut to) = (up.try_clone().unwrap(), client.try_clone().unwrap());
        let (state, fired) = (state.clone(), fired.clone());
        std::thread::spawn(move || {
            let mut b = vec![0; 64 * 1024];
            while let Ok(n) = from.read(&mut b) {
                if n == 0 {
                    break;
                }
                let rule = state.lock().unwrap().rule;
                if let Rule::CutPairDownstream { from: min } = rule {
                    if kind == Kind::Pair && id >= min && !fired.swap(true, Ordering::SeqCst) {
                        cut(&from, &to);
                        return;
                    }
                }
                if to.write_all(&b[..n]).is_err() {
                    break;
                }
            }
            cut(&from, &to);
        });
    }
    // Client -> Relay.
    let mut b = vec![0; 64 * 1024];
    while let Ok(n) = client.read(&mut b) {
        if n == 0 {
            break;
        }
        let rule = state.lock().unwrap().rule;
        if let Rule::CutRingAfterUpstream { before, forward } = rule {
            if kind == Kind::Ring && id < before && !fired.swap(true, Ordering::SeqCst) {
                if forward {
                    let _ = up.write_all(&b[..n]);
                    let _ = up.flush();
                    // The Relay gets the frame; its answer never reaches the client.
                    let _ = client.shutdown(Shutdown::Both);
                    std::thread::sleep(Duration::from_millis(300));
                }
                cut(&client, &up);
                return;
            }
        }
        if up.write_all(&b[..n]).is_err() {
            break;
        }
    }
    cut(&client, &up);
}

// ---- A Computer: the real Desktop with its local Daemon --------------------------------

struct NoRoutes;
impl Routes for NoRoutes {
    fn dialer(&self, _: &HostConfig) -> Box<dyn Dialer> {
        panic!("no configured Hosts in these tests")
    }
}
struct NoHosts;
impl Observer for NoHosts {
    fn status(&self, _: &HostStatus) {}
    fn terminals(&self, _: &str, _: &[TerminalInfo]) {}
}

/// Timeouts for a Computer whose Relay connection should stay quiet (no pings) while a
/// fault is armed.
pub fn quiet_timeouts() -> RingTimeouts {
    RingTimeouts {
        ping_interval: Duration::from_secs(60),
        dead_after: Duration::from_secs(180),
        ..timeouts()
    }
}

pub struct Computer {
    pub(crate) home: DaemonHome,
    daemon: Option<ServerHandle>,
    pub ring: Arc<DesktopRing>,
    manager: Arc<Manager>,
}

impl Computer {
    pub fn new(relay: &Workerd) -> Computer {
        Computer::on(&relay.url(), |_| {})
    }

    pub fn with(relay: &Workerd, tweak: impl FnOnce(&mut DesktopRingConfig)) -> Computer {
        Computer::on(&relay.url(), tweak)
    }

    /// A Computer whose Ring names `url` as its Relay (the proxy's, say).
    pub fn on(url: &str, tweak: impl FnOnce(&mut DesktopRingConfig)) -> Computer {
        let mut home = DaemonHome::new();
        // The Daemon's Relay deadlines as shipped: a Join's companion steps outlast the
        // short test ones.
        home.tweak = Some(Arc::new(|c: &mut ottiri_host::server::Config| {
            c.ring_timeouts = RingTimeouts::default();
        }));
        let daemon = home.start();
        ottiri_profile::permit_enrollment(&home.profile, url).unwrap();
        let mut cfg = DesktopRingConfig::new(home.profile.desktop_ring(), "desk".into());
        cfg.default_relay_url = url.into();
        cfg.hosted_relay_url = url.into();
        cfg.owner_retry = Duration::from_millis(20);
        cfg.backoff_unit = Duration::from_millis(10);
        tweak(&mut cfg);
        let ring = DesktopRing::open(cfg, Arc::new(Quiet));
        let mut m = ManagerConfig::new("1.5.0", Arc::new(NoRoutes), Arc::new(NoHosts));
        m.backoff_unit = Duration::from_millis(20);
        let manager = Arc::new(Manager::new(m));
        ring.attach_manager(&manager).unwrap();
        Computer {
            home,
            daemon: Some(daemon),
            ring,
            manager,
        }
    }

    pub fn desk(&self) -> Desk {
        Desk::new(self.daemon.as_ref().unwrap())
    }

    pub fn companion(&self) -> CompanionClient {
        CompanionClient::for_store(
            self.daemon
                .as_ref()
                .unwrap()
                .companion_endpoint()
                .unwrap()
                .parent()
                .unwrap(),
        )
        .unwrap()
    }

    /// Stops the local Daemon (its Relay connection goes with it).
    pub fn stop_daemon(&mut self) {
        if let Some(d) = self.daemon.take() {
            d.shutdown();
        }
    }

    /// Create: a Ring with this Computer as its first unit.
    pub fn create(&self) -> RosterChain {
        let companion = self.companion();
        self.ring.register_companion(&companion).unwrap();
        let chain = match self
            .ring
            .create_computer(&companion, |p, lease| {
                Ok(CreateDecision::Confirm(lease.confirm(&p.proposal_hash)?))
            })
            .unwrap()
        {
            AdoptionOutcome::Installed { chain, .. } => chain,
            _ => panic!("Create not installed"),
        };
        self.connected();
        chain
    }

    /// Join: this Computer into `approver`'s Ring (a device code approved there).
    pub fn join(&self, approver: &Computer) -> RosterChain {
        let companion = self.companion();
        self.ring.register_companion(&companion).unwrap();
        let offer = self.ring.begin_join(&companion).unwrap();
        let code = offer.code.clone();
        let chain = std::thread::scope(|scope| {
            let approval = scope.spawn(|| approver.ring.approve_device_code(&code));
            approval.join().unwrap().unwrap();
            // No confirmation on the joining machine.
            match offer.wait().unwrap() {
                AdoptionOutcome::Installed { chain, .. } => chain,
                _ => panic!("Join not installed"),
            }
        });
        self.connected();
        chain
    }

    pub fn connected(&self) {
        wait_until("the desktop is connected", WAIT, || {
            self.ring.view().connection == "connected"
        });
    }

    pub fn head(&self) -> SignedRoster {
        self.ring.chain().unwrap().head().clone()
    }

    pub fn wait_head(&self, head: &SignedRoster) {
        wait_until("the desktop holds the head", WAIT, || &self.head() == head);
    }

    pub fn sign_key(&self) -> SignKey {
        self.ring
            .view()
            .members
            .iter()
            .find(|m| m.this_app)
            .unwrap()
            .sign_key
    }

    pub fn offer(&self) -> (String, Arc<PairEvents>) {
        self.connected();
        let ev = Arc::new(PairEvents::default());
        let o = self.ring.pair_phone(ev.clone()).unwrap();
        (o.payload, ev)
    }

    /// A phone with `keys` enrolled through the protocol's guest library (no app).
    pub fn enroll_guest(&self, keys: &Arc<DeviceKeys>) -> MobileEnrollment {
        let (offer, _) = self.offer();
        guest(&offer, keys).expect("the guest enrolls")
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.ring.quit();
        self.manager.shutdown();
        let _ = &self.home;
    }
}

/// How a Desktop's pairing went, event by event.
#[derive(Default)]
pub struct PairEvents(pub Mutex<Vec<PairingEvent>>);
impl PairingObserver for PairEvents {
    fn pairing(&self, e: &PairingEvent) {
        self.0.lock().unwrap().push(e.clone());
    }
}

struct Quiet;
impl ottiri_hostlink::ring::RingObserver for Quiet {
    fn changed(&self, _: &ottiri_hostlink::ring::RingView) {}
}

/// The protocol's guest (the FFI entry point) with `keys`, auto-approving.
pub fn guest(
    offer: &str,
    keys: &Arc<DeviceKeys>,
) -> Result<MobileEnrollment, ottiri_protocol::ring::pairing::PairError> {
    let offer = PairingOffer::parse(offer).unwrap();
    adopt_mobile_as_guest_with_ready(
        &MobileAdoptionRequest {
            offer: &offer,
            keys: keys.clone(),
            name: "guest",
            until: Instant::now() + Duration::from_secs(60),
        },
        &PairOptions::default(),
        None,
        || Ok(()),
        |_| Ok(true),
    )
}

pub fn seeded(sign: u8, noise: u8) -> Arc<DeviceKeys> {
    Arc::new(DeviceKeys::from_seeds(&[sign; 32], &[noise; 32]))
}

// ---- Phones ----------------------------------------------------------------------------

/// A vault that keeps the seeds as they are (tests choose a phone's keys with it).
pub struct PlainVault;
impl SeedVault for PlainVault {
    fn wrap(&self, plain: &[u8], _: &[u8]) -> Result<Wrapped, VaultError> {
        Ok(Wrapped {
            alg: "test-plain".into(),
            blob: plain.to_vec(),
            protection: KeyProtection::Software,
        })
    }
    fn unwrap(
        &self,
        _: &str,
        blob: &[u8],
        _: &[u8],
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, VaultError> {
        Ok(zeroize::Zeroizing::new(blob.to_vec()))
    }
    fn destroy(&self) -> Result<(), VaultError> {
        Ok(())
    }
}

/// A phone whose (not yet used) identity is `keys`, as if it had made them itself.
pub fn phone_with_keys(keys: &DeviceKeys, tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> Phone {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().to_path_buf());
    store.ensure_dir().unwrap();
    let (sign, noise) = keys.seeds();
    let mut seeds = sign.to_vec();
    seeds.extend_from_slice(&noise[..]);
    store
        .save_device(&DeviceFile {
            v: 1,
            sign_key: keys.sign_key(),
            noise_key: keys.noise_key(),
            name: "Pixel test".into(),
            protection: "software".into(),
            vault: VaultBlob {
                alg: "test-plain".into(),
                blob: b64::encode(&seeds),
            },
        })
        .unwrap();
    let mut cfg = phone_config(dir.path());
    cfg.vault = Arc::new(PlainVault);
    tweak(&mut cfg);
    let rec = Arc::new(Recorder::default());
    let h = RingHandle::open_with(cfg, rec.clone()).unwrap();
    Phone { dir, rec, h }
}

/// The phone's identity on disk (`device.json`): signing and Noise keys.
pub fn identity(phone: &Phone) -> (SignKey, ottiri_protocol::ring::NoiseKey) {
    let d = Store::new(phone.dir.path().to_path_buf())
        .load_device()
        .unwrap()
        .expect("device.json");
    (d.sign_key, d.noise_key)
}

pub fn pair_code(r: Result<ottiri_ffi::RingSummary, FfiError>) -> String {
    match r {
        Err(FfiError::Pairing { code }) => code,
        other => panic!("expected a pairing error, got {other:?}"),
    }
}

pub fn stored(phone: &Phone) -> RosterChain {
    Store::new(phone.dir.path().to_path_buf())
        .load_chain()
        .unwrap()
        .expect("a stored chain")
}

pub fn has_chain(phone: &Phone) -> bool {
    phone.path(ottiri_ffi::store::RING_FILE).exists()
}

pub fn key_of(s: &ottiri_ffi::RingSummary) -> SignKey {
    SignKey::parse(&s.me.sign_key).unwrap()
}

/// The head lists `key` as its own Mobile unit.
pub fn assert_mobile_unit(chain: &RosterChain, key: &SignKey) {
    let head = chain.head();
    assert_eq!(head.member(key).unwrap().role, Role::Mobile);
    let m = &head.roster().membership;
    let unit = m.unit_for(key).unwrap();
    assert_eq!(unit.kind, EnrollmentKind::Mobile);
    assert_eq!(unit.members, vec![*key]);
}

/// The phone is connected to the Relay at roster `version`.
pub fn wait_connected(phone: &Phone, version: u64) {
    phone.rec.wait("the phone is connected at the head", |s| {
        matches!(s.link, Link::Connected { .. }) && s.roster_version == version
    });
}

pub type Slot = Arc<std::sync::OnceLock<std::sync::Weak<RingHandle>>>;
pub type Hook = Arc<dyn Fn(Phase) + Send + Sync>;

/// A hook that runs `f` with the phone's own handle at `at`; [`bind`] it once the phone
/// exists.
pub fn self_hook(at: Phase, f: impl Fn(&RingHandle) + Send + Sync + 'static) -> (Slot, Hook) {
    let me: Slot = Arc::default();
    let slot = me.clone();
    let hook: Hook = Arc::new(move |p| {
        if p == at {
            if let Some(h) = slot.get().and_then(|w| w.upgrade()) {
                f(&h);
            }
        }
    });
    (me, hook)
}

pub fn bind(slot: &Slot, phone: &Phone) {
    slot.set(Arc::downgrade(&phone.h)).unwrap();
}

/// A phone that runs `f` with its own handle at `at`.
pub fn hooked(at: Phase, f: impl Fn(&RingHandle) + Send + Sync + 'static) -> Phone {
    let (slot, hook) = self_hook(at, f);
    let phone = Phone::with(|c| c.hook = Some(hook));
    bind(&slot, &phone);
    phone
}
