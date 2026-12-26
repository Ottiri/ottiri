//! Seam 2 harness: the test Relay, in-process Daemons in a Ring the test signs itself, and
//! peers (phones, Desktops) built from the protocol's Connector and sessions.

use super::*;
use ottiri_protocol::ring::relay::contract;
use ottiri_protocol::ring::relay::sessions::{
    SessionEvents, SessionStream, Sessions, SessionsConfig,
};
use ottiri_protocol::ring::relay::test_relay::{TestRelay, TestRelayOptions};
use ottiri_protocol::ring::relay::{Connector, ConnectorConfig, LinkState, RingTimeouts};
use ottiri_protocol::ring::testing;
use ottiri_protocol::ring::{
    b64, DeviceKeys, NoiseKey, Role as RingRole, RosterChain, SignKey, SignedRoster,
};
use std::sync::Arc;

pub fn relay() -> TestRelay {
    relay_with(TestRelayOptions::default())
}

/// A test Relay with a short auth deadline and `opts` otherwise.
pub fn relay_with(opts: TestRelayOptions) -> TestRelay {
    TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        ..opts
    })
}

pub fn timeouts() -> RingTimeouts {
    RingTimeouts {
        connect: Duration::from_secs(5),
        ping_interval: Duration::from_millis(300),
        dead_after: Duration::from_secs(3),
        request: Duration::from_secs(2),
        bye: Duration::from_millis(800),
    }
}

pub fn fast(c: &mut Config) {
    c.ring_backoff_unit = Duration::from_millis(10);
    c.ring_timeouts = timeouts();
}

pub fn wait_until(what: &str, within: Duration, f: impl Fn() -> bool) {
    let deadline = Instant::now() + within;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn identity(srv: &ServerHandle) -> (SignKey, NoiseKey, Value) {
    let mut c = Client::in_process(srv, Role::Desktop);
    let v = c.request(&ClientMsg::RingIdentity).expect("ring.identity");
    c.shutdown();
    (
        SignKey::parse(v["signKey"].as_str().unwrap()).unwrap(),
        NoiseKey::parse(v["noiseKey"].as_str().unwrap()).unwrap(),
        v,
    )
}

pub fn tokens(c: &RosterChain) -> Vec<String> {
    c.versions().iter().map(|r| r.token().to_string()).collect()
}

/// The keys of `h`'s Host, made now if it has none yet. Only while the Host is stopped.
pub fn host_keys(h: &TestHome) -> Arc<DeviceKeys> {
    let file = h.paths().ring_dir.join("keys.json");
    if let Ok(bytes) = fs::read(&file) {
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        let seed = |k: &str| b64::decode_array::<32>(v[k].as_str().unwrap()).unwrap();
        return Arc::new(DeviceKeys::from_seeds(
            &seed("signSeed"),
            &seed("noiseSeed"),
        ));
    }
    let keys = contract::keys();
    let (sign, noise) = keys.seeds();
    let body = json!({"v": 1, "signSeed": b64::encode(&*sign), "noiseSeed": b64::encode(&*noise)});
    ring_file(h, "keys.json", &body);
    keys
}

fn ring_file(h: &TestHome, name: &str, body: &Value) {
    let dir = h.paths().ring_dir;
    fs::create_dir_all(&dir).unwrap();
    let mut at = dir.as_path();
    while at != h.home() {
        fs::set_permissions(at, fs::Permissions::from_mode(0o700)).unwrap();
        at = at.parent().unwrap();
    }
    fs::write(dir.join(name), body.to_string()).unwrap();
    fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o600)).unwrap();
}

/// Make `h`'s Host, which is not running, a member of the Ring of `chain`, as pairing leaves it.
pub fn join(h: &TestHome, chain: &RosterChain) {
    ottiri_profile::permit_enrollment(h.profile(), &chain.head().roster().relay_url).unwrap();
    ring_file(h, "roster.json", &json!({"v": 1, "rosters": tokens(chain)}));
}

pub fn stored_versions(h: &TestHome) -> usize {
    let file = h.paths().ring_dir.join("roster.json");
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    v["rosters"].as_array().unwrap().len()
}

/// The connections once the short-lived local ones are gone.
pub fn settled(srv: &ServerHandle) -> usize {
    std::thread::sleep(Duration::from_millis(200));
    srv.connections()
}

pub fn online(r: &TestRelay, ring: &ottiri_protocol::ring::RingId, key: &SignKey) -> bool {
    r.presence(ring, key).is_some_and(|p| p.online)
}

/// A phone (or a Desktop) on the Relay: a Connector and the sessions over it.
pub struct Peer {
    pub sessions: Sessions,
    pub connector: Arc<Connector>,
}

impl Peer {
    pub fn new(r: &TestRelay, chain: &RosterChain, keys: &Arc<DeviceKeys>) -> Peer {
        Peer::on(&r.target(), chain, keys)
    }

    /// A peer on any Relay (the test Relay or workerd).
    pub fn on(target: &contract::RelayTarget, chain: &RosterChain, keys: &Arc<DeviceKeys>) -> Peer {
        let mut sc = SessionsConfig::new(keys.clone());
        sc.hs_timeout = Duration::from_millis(500);
        sc.open_timeout = Duration::from_secs(5);
        let sessions = Sessions::new(sc, None);
        let mut client = contract::config(target, chain, keys.clone());
        client.timeouts = timeouts();
        let mut cc = ConnectorConfig::new(client);
        cc.backoff_unit = Duration::from_millis(10);
        let connector = Arc::new(
            Connector::start(
                cc,
                Arc::new(SessionEvents {
                    sessions: sessions.clone(),
                    next: None,
                }),
            )
            .unwrap(),
        );
        sessions.attach(&connector);
        wait_until("the peer connected", T, || {
            connector.state() == (LinkState::Connected { limited: false })
        });
        Peer {
            sessions,
            connector,
        }
    }

    /// A protocol client over a session to `daemon`, after its hello.
    pub fn client(&self, daemon: &SignKey) -> Client {
        let s = self.sessions.open(daemon).expect("session opens");
        let mut c = Client::from_io(s.try_clone(), s);
        c.hello(range(1, 1));
        c
    }

    /// [`Peer::client`] whose hello lists `caps` (after `call` and `term`).
    #[allow(dead_code)]
    pub fn client_with(&self, daemon: &SignKey, caps: &[&str]) -> Client {
        let s = self.sessions.open(daemon).expect("session opens");
        let mut c = Client::from_io(s.try_clone(), s);
        let mut all = vec!["call", "term"];
        all.extend_from_slice(caps);
        c.hello_with(range(1, 1), &all);
        c
    }
}

/// Another Daemon's client over a session `sessions` opens to `daemon`, as a Peer, after a
/// hello listing `caps` (a Peer is sent no `terminals`). Also the session, to see how it
/// ends.
pub fn peer_client(
    sessions: &Sessions,
    daemon: &SignKey,
    caps: &[&str],
) -> (Client, SessionStream) {
    let s = sessions
        .open(daemon)
        .expect("a daemon's session to a daemon opens");
    let mut c = Client::from_io(s.try_clone(), s.try_clone());
    c.send(
        &ClientMsg::Hello(ottiri_protocol::msg::Hello {
            protocol: range(1, 1),
            version: "test".into(),
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            build: None,
        }),
        None,
    );
    c.expect_msg("hello", |m| {
        matches!(m, ottiri_protocol::msg::ServerMsg::Hello(_))
    });
    (c, s)
}

/// A Desktop's keys and chain. Version 1 is the Computer of that Desktop and the Host.
pub struct Ring {
    pub desk: Arc<DeviceKeys>,
    pub chain: RosterChain,
}

impl Ring {
    pub fn new(url: &str, host: &DeviceKeys) -> Ring {
        let desk = contract::keys();
        let v1 = testing::genesis(
            url,
            contract::now(),
            &[&[
                ("desk", RingRole::Desktop, &*desk),
                ("host", RingRole::Daemon, host),
            ]],
        );
        Ring {
            desk,
            chain: RosterChain::from_chain(vec![v1]).unwrap(),
        }
    }

    pub fn add(&mut self, k: &DeviceKeys, role: RingRole) -> SignedRoster {
        self.add_named("dev", k, role)
    }

    /// Add the device `k`. A Desktop comes as a Computer, with a Host that never connects.
    pub fn add_named(&mut self, name: &str, k: &DeviceKeys, role: RingRole) -> SignedRoster {
        let own_host = contract::keys();
        let mut device = vec![(name, role, k)];
        if role == RingRole::Desktop {
            device.push(("its host", RingRole::Daemon, &*own_host));
        }
        let at = contract::now();
        self.push(testing::enroll(self.chain.head(), &self.desk, at, &device))
    }

    pub fn remove(&mut self, key: &SignKey) -> SignedRoster {
        self.push(testing::remove(
            self.chain.head(),
            &self.desk,
            contract::now(),
            key,
        ))
    }

    fn push(&mut self, next: SignedRoster) -> SignedRoster {
        self.chain.accept(std::slice::from_ref(&next)).unwrap();
        next
    }

    /// Give the Relay the newest version, which tells every connected member.
    pub fn publish(&self, r: &TestRelay) {
        let (desk, _) = contract::connect(&r.target(), &self.chain, self.desk.clone());
        desk.publish_roster(self.chain.head()).ok();
        assert_eq!(
            contract::relay_version(&r.target(), self.chain.ring_id()),
            self.chain.head().version()
        );
    }
}

/// A Daemon in a Ring the test signs, with a Mobile and a second Desktop added and published.
pub struct Setup {
    pub r: TestRelay,
    pub h: TestHome,
    pub srv: ServerHandle,
    pub ring: Ring,
    pub daemon: SignKey,
    pub mobile: Arc<DeviceKeys>,
    pub desk2: Arc<DeviceKeys>,
}

pub fn setup() -> Setup {
    setup_with(fast)
}

pub fn setup_with(tweak: impl FnOnce(&mut Config)) -> Setup {
    setup_on(relay(), tweak)
}

/// [`setup_with`] on the Relay `r`.
pub fn setup_on(r: TestRelay, tweak: impl FnOnce(&mut Config)) -> Setup {
    let h = TestHome::new();
    let host = host_keys(&h);
    let sign = host.sign_key();
    let mut ring = Ring::new(&r.url(), &host);
    let (mobile, desk2) = (contract::keys(), contract::keys());
    ring.add(&mobile, RingRole::Mobile);
    ring.add(&desk2, RingRole::Desktop);
    join(&h, &ring.chain);
    let srv = start(&h, tweak);
    let id = ring.chain.ring_id().clone();
    wait_until("the daemon is online", T, || online(&r, &id, &sign));
    Setup {
        r,
        h,
        srv,
        ring,
        daemon: sign,
        mobile,
        desk2,
    }
}
