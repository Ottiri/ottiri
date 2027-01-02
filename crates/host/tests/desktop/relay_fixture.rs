//! Public pairing fixture shared by owner routing and separate-process broker tests.
// Shared by several test crates, each using only part of it (some parts are feature-gated).
#![allow(unused_imports, dead_code)]
use super::common;
use super::common::TestHome;
use super::workerd::Relay;
use ottiri_host::server::{Config, Server, ServerHandle};
use ottiri_hostlink::ring::adoption::{AdoptionOutcome, CreateDecision};
use ottiri_hostlink::ring::companion_ipc::CompanionClient;
use ottiri_hostlink::ring::hosts::{relay_host_id, AvailableHost};
use ottiri_hostlink::ring::{
    DesktopRing, DesktopRingConfig, PairingEvent, PairingObserver, RingObserver, RingView,
};
use ottiri_hostlink::{
    Dialer, HostConfig, HostError, HostHandle, HostStatus, Manager, ManagerConfig, Observer,
    Routes, TermSink,
};
use ottiri_protocol::msg::TerminalInfo;
use ottiri_protocol::ring::{RosterChain, SignKey};
use serde_json::Value;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
/// Ends only a test that hangs: starting a process takes seconds on a busy computer.
pub(super) const WAIT: Duration = Duration::from_secs(30);
#[derive(Default)]
pub(super) struct Events {
    pub(super) available: Mutex<Vec<Vec<AvailableHost>>>,
    pub(super) statuses: Mutex<std::collections::HashMap<String, HostStatus>>,
    /// Carries out agents' Ring operations this machine's Daemon asks for.
    pub(super) ring_admin: Mutex<Option<Arc<ottiri_hostlink::ring::agent_admin::RingAdmin>>>,
}
impl Observer for Events {
    fn status(&self, status: &HostStatus) {
        self.statuses
            .lock()
            .unwrap()
            .insert(status.host.clone(), status.clone());
    }
    fn terminals(&self, _: &str, _: &[TerminalInfo]) {}
    fn available(&self, hosts: &[AvailableHost]) {
        self.available.lock().unwrap().push(hosts.to_vec());
    }
    fn ring_admin(&self, call: ottiri_hostlink::RingAdminCall) {
        match self.ring_admin.lock().unwrap().clone() {
            Some(admin) => {
                std::thread::spawn(move || admin.handle(call));
            }
            None => call.answer(ottiri_protocol::ring_admin::RingAdminOutcome::Refused {
                code: "unavailable".into(),
                detail: None,
            }),
        }
    }
}
pub(super) struct Quiet;
impl RingObserver for Quiet {
    fn changed(&self, _: &RingView) {}
}
impl PairingObserver for Quiet {
    fn pairing(&self, _: &PairingEvent) {}
}
pub(super) struct NoSsh;
impl Routes for NoSsh {
    fn dialer(&self, _: &HostConfig) -> Box<dyn Dialer> {
        panic!("a Relay Host must not use a configured route")
    }
}
/// Reaches the Local Host on `0`, and a saved Host on the socket its address names.
pub(super) struct SocketRoutes(pub(super) std::path::PathBuf);
impl Routes for SocketRoutes {
    fn dialer(&self, cfg: &HostConfig) -> Box<dyn Dialer> {
        Box::new(ottiri_hostlink::LocalDialer {
            path: if cfg.id == ottiri_hostlink::LOCAL_HOST_ID {
                self.0.clone()
            } else {
                cfg.ssh_target.clone().into()
            },
        })
    }
}
pub(super) fn local_config() -> HostConfig {
    HostConfig {
        id: ottiri_hostlink::LOCAL_HOST_ID.into(),
        name: "Local".into(),
        ssh_target: "local".into(),
        color: None,
    }
}
pub(super) struct Computer {
    pub(super) daemon: Option<ServerHandle>,
    pub(super) ring: Arc<DesktopRing>,
    pub(super) manager: Arc<Manager>,
    pub(super) events: Arc<Events>,
    pub(super) home: TestHome,
}
impl Computer {
    pub(super) fn new(relay: &Relay) -> Self {
        Self::with_config(relay, |_| {})
    }
    pub(super) fn with_config(relay: &Relay, tweak: impl FnOnce(&mut Config)) -> Self {
        Self::with_factory(relay, tweak, |_| Arc::new(NoSsh))
    }
    pub(super) fn with_ring_config(
        relay: &Relay,
        tweak: impl FnOnce(&mut DesktopRingConfig),
    ) -> Self {
        Self::with_options(relay, |_| {}, |_| Arc::new(NoSsh), tweak)
    }
    pub(super) fn with_factory(
        relay: &Relay,
        tweak: impl FnOnce(&mut Config),
        factory: impl FnOnce(&TestHome) -> Arc<dyn Routes>,
    ) -> Self {
        Self::with_options(relay, tweak, factory, |_| {})
    }
    fn with_options(
        relay: &Relay,
        tweak: impl FnOnce(&mut Config),
        factory: impl FnOnce(&TestHome) -> Arc<dyn Routes>,
        ring_config: impl FnOnce(&mut DesktopRingConfig),
    ) -> Self {
        Self::at_url(&relay.url(), tweak, factory, ring_config)
    }
    /// A Computer whose new Rings start on `url` (a fault proxy in front of the Relay, say).
    pub(super) fn at_url(
        url: &str,
        tweak: impl FnOnce(&mut Config),
        factory: impl FnOnce(&TestHome) -> Arc<dyn Routes>,
        ring_config: impl FnOnce(&mut DesktopRingConfig),
    ) -> Self {
        Self::at_url_managed(url, tweak, factory, ring_config, |_| {})
    }
    /// A Computer whose Manager configuration is adjusted by `manager` (its Host backoff, say).
    pub(super) fn with_manager(relay: &Relay, manager: impl FnOnce(&mut ManagerConfig)) -> Self {
        Self::at_url_managed(&relay.url(), |_| {}, |_| Arc::new(NoSsh), |_| {}, manager)
    }
    fn at_url_managed(
        url: &str,
        tweak: impl FnOnce(&mut Config),
        factory: impl FnOnce(&TestHome) -> Arc<dyn Routes>,
        ring_config: impl FnOnce(&mut DesktopRingConfig),
        manager: impl FnOnce(&mut ManagerConfig),
    ) -> Self {
        let home = TestHome::new();
        let mut cfg = Config::new(home.home(), home.paths());
        cfg.ring_backoff_unit = Duration::from_millis(10);
        tweak(&mut cfg);
        let daemon = Server::start(cfg).unwrap();
        home.permit(url);
        let mut cfg = DesktopRingConfig::new(home.desktop(), "same name".into());
        cfg.default_relay_url = url.to_string();
        cfg.owner_retry = Duration::from_millis(20);
        cfg.backoff_unit = Duration::from_millis(10);
        ring_config(&mut cfg);
        let ring = DesktopRing::open(cfg, Arc::new(Quiet));
        let events = Arc::new(Events::default());
        let mut cfg = ManagerConfig::new("1.5.0", factory(&home), events.clone());
        cfg.backoff_unit = Duration::from_millis(20);
        manager(&mut cfg);
        let manager = Arc::new(Manager::new(cfg));
        ring.attach_manager(&manager).unwrap();
        Self {
            daemon: Some(daemon),
            ring,
            manager,
            events,
            home,
        }
    }
    /// Starts this machine's Desktop again on the same home, adjusted by `ring_config`.
    #[allow(dead_code)]
    pub(super) fn restart_desktop(
        &mut self,
        relay: &Relay,
        ring_config: impl FnOnce(&mut DesktopRingConfig),
    ) {
        self.ring.quit();
        let mut cfg = DesktopRingConfig::new(self.home.desktop(), "same name".into());
        cfg.default_relay_url = relay.url();
        cfg.owner_retry = Duration::from_millis(20);
        cfg.backoff_unit = Duration::from_millis(10);
        ring_config(&mut cfg);
        self.ring = DesktopRing::open(cfg, Arc::new(Quiet));
        self.ring.attach_manager(&self.manager).unwrap();
    }
    pub(super) fn companion(&self) -> CompanionClient {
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
    pub(super) fn create(&self) -> RosterChain {
        let companion = self.companion();
        self.ring.register_companion(&companion).unwrap();
        match self
            .ring
            .create_computer(&companion, |p, lease| {
                Ok(CreateDecision::Confirm(lease.confirm(&p.proposal_hash)?))
            })
            .unwrap()
        {
            AdoptionOutcome::Installed { chain, .. } => chain,
            _ => panic!("Create not installed"),
        }
    }
    pub(super) fn join(&self, approver: &Self) -> RosterChain {
        let companion = self.companion();
        self.ring.register_companion(&companion).unwrap();
        let offer = self.ring.begin_join(&companion).unwrap();
        let code = offer.code.clone();
        std::thread::scope(|scope| {
            let approval = scope.spawn(|| approver.ring.approve_device_code(&code));
            // No confirmation on the joining machine: it installs by itself.
            let result = offer.wait().unwrap();
            approval.join().unwrap().unwrap();
            match result {
                AdoptionOutcome::Installed { chain, .. } => chain,
                _ => panic!("Join not installed"),
            }
        })
    }
    /// `ottirid pair` on this machine    /// `ottirid pair` on this machine with no Desktop registered: its Daemon joins
    /// `approver`'s Ring as a standalone member. Returns the Daemon's key.
    pub(super) fn standalone_pair(&self, approver: &Self, relay: &Relay) -> SignKey {
        let (tx, rx) = mpsc::channel();
        let url = relay.url();
        std::thread::scope(|scope| {
            let guest = scope.spawn(|| {
                self.daemon.as_ref().unwrap().adopt_standalone(
                    &url,
                    Duration::from_secs(30),
                    &Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    |code| tx.send(code.clone()).unwrap(),
                    |p, lease| Ok(Some(lease.confirm(&p.proposal_hash)?)),
                )
            });
            let code = rx.recv_timeout(WAIT).unwrap();
            approver.ring.approve_device_code(&code).unwrap();
            guest.join().unwrap().unwrap();
        });
        common::ring::identity(self.daemon.as_ref().unwrap()).0
    }
    /// Stops this machine's Daemon (as a crash or a stopped service would).
    pub(super) fn stop_daemon(&mut self) {
        self.daemon.take().expect("Daemon running").shutdown();
    }
    /// Starts this machine's Daemon again on the same home (the fixture's configuration).
    pub(super) fn restart_daemon(&mut self, tweak: impl FnOnce(&mut Config)) {
        assert!(self.daemon.is_none(), "Daemon still running");
        let mut cfg = Config::new(self.home.home(), self.home.paths());
        cfg.ring_backoff_unit = Duration::from_millis(10);
        tweak(&mut cfg);
        self.daemon = Some(Server::start(cfg).unwrap());
    }
    pub(super) fn relay_host(&self, key: SignKey) -> Arc<HostHandle> {
        let id = relay_host_id(&key);
        wait("Relay Host available and usable", || {
            self.manager.host(&id).is_some_and(|h| h.status().usable())
        });
        self.manager.host(&id).unwrap()
    }
}
impl Drop for Computer {
    fn drop(&mut self) {
        self.ring.quit();
        self.manager.shutdown();
    }
}
pub(super) fn wait(what: &str, f: impl Fn() -> bool) {
    let until = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < until, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
pub(super) fn reply<T: Send + 'static>(
    send: impl FnOnce(Box<dyn FnOnce(Result<T, HostError>) + Send>),
) -> Result<T, HostError> {
    let (tx, rx) = mpsc::channel();
    send(Box::new(move |r| {
        let _ = tx.send(r);
    }));
    rx.recv_timeout(WAIT).unwrap()
}
pub(super) fn call(host: &HostHandle, method: &str, params: Value) -> Value {
    reply(|w| host.call(method.into(), params, w)).unwrap()
}
#[derive(Default)]
pub(super) struct Sink(pub(super) Mutex<Vec<u8>>);
impl TermSink for Sink {
    fn data(&self, b: &[u8]) -> bool {
        self.0.lock().unwrap().extend_from_slice(b);
        true
    }
    fn exit(&self, _: i32, _: u64) {}
}
