//! The Relay contract against the Relay Worker on workerd.
//!
//! Every scenario of `ottiri_protocol::ring::relay::contract` (the definition of a conforming
//! Relay, RELAY.md section 19) runs against the production bundle (`dist/index.js`) on the
//! production workerd config, plus what only the Worker has: HTTP routing, the runtime's
//! auto-answered pings, hibernation, restarts and a configured origin.
//!
//! `npm run test:contract` builds the bundle first. Filters work as usual:
//! `cargo test --manifest-path contract/Cargo.toml -- presence_online`.
//!
//! With `RELAY_TARGET_URL` set (e.g. `ws://127.0.0.1:8080`, the Docker image), nothing is
//! spawned: every scenario that needs only one default-configured Relay runs against that Relay
//! (all of `SCENARIOS` and `PUSH_UNAVAILABLE_SCENARIOS`), and the ignored `smoke_seed` /
//! `smoke_persisted` trials check that a Ring survives a restart. What needs a Hosted, quota,
//! push or lease configuration, or the test config is skipped with a "skipped: needs ..." line.

use libtest_mimic::{Arguments, Failed, Trial};
use ottiri_protocol::ring::relay::contract::{
    self, connect, fresh_slot, keys, now, relay_version, Event, FakeGateway, Raw, RawConn,
    RelayTarget, TestRing, FOREGROUND_LEASE_SCENARIOS, HOSTED_SCENARIOS, PAIR_CAP_SCENARIOS,
    PAIR_RATE_SCENARIOS, PAIR_TTL_SCENARIOS, PUSH_SCENARIOS, PUSH_UNAVAILABLE_SCENARIOS, QUIET,
    QUOTA_SCENARIOS, SCENARIOS, WAIT,
};
use ottiri_protocol::ring::relay::membership_contract::{
    PROPOSAL_QUOTA_SCENARIOS, PROPOSAL_SCENARIOS, SCENARIOS as MEMBERSHIP_SCENARIOS,
};
use ottiri_protocol::ring::relay::wire::{
    close, ClientFrame, ErrorCode, MemberPresence, PairRelayFrame, RelayFrame,
    HOSTED_QUOTA_FRAMES_PER_DAY, PAIR_OPENS_PER_MINUTE, PING, PONG, QUOTA_REFUSALS_BEFORE_CLOSE,
};
use ottiri_protocol::ring::relay::{PushRequest, RingClient};
use ottiri_protocol::ring::{testing, DeviceKeys, Role, Roster, RosterChain, SignedRoster, Signer};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---- workerd instances --------------------------------------------------------------------

fn relay_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("relay/")
        .to_path_buf()
}

fn workerd_bin() -> PathBuf {
    if let Ok(p) = std::env::var("WORKERD") {
        return PathBuf::from(p);
    }
    let base = relay_dir().join("node_modules/@cloudflare");
    let entries = std::fs::read_dir(&base).expect("relay/node_modules: run npm ci");
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let bin = e.path().join("bin/workerd");
        if name.starts_with("workerd-") && bin.exists() {
            return bin;
        }
    }
    panic!("no workerd binary under {}", base.display());
}

const CONFIG_VARS: [&str; 12] = [
    "RELAY_ORIGIN",
    "HOSTED",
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

/// One workerd process serving the Relay, on its own port and storage directory.
struct Relay {
    name: &'static str,
    /// workerd/config.capnp, or workerd/config.test.capnp for the hibernation tests.
    test_config: bool,
    env: Vec<(&'static str, String)>,
    port: u16,
    dir: PathBuf,
    child: Mutex<Option<Child>>,
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("free port")
}

impl Relay {
    fn start(name: &'static str, test_config: bool, env: &[(&'static str, &str)]) -> Relay {
        let dir = std::env::temp_dir().join(format!(
            "ottiri-relay-contract-{}-{name}-{}",
            std::process::id(),
            now()
        ));
        std::fs::create_dir_all(dir.join("data")).expect("storage dir");
        let r = Relay {
            name,
            test_config,
            env: env.iter().map(|(k, v)| (*k, v.to_string())).collect(),
            port: free_port(),
            dir,
            child: Mutex::new(None),
        };
        r.spawn();
        r
    }

    fn spawn(&self) {
        let config = if self.test_config {
            "workerd/config.test.capnp"
        } else {
            "workerd/config.capnp"
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let log = std::fs::File::create(self.dir.join("workerd.log")).expect("log file");
            let mut cmd = Command::new(workerd_bin());
            cmd.current_dir(relay_dir())
                .arg("serve")
                .arg(config)
                .arg(format!("--socket-addr=http=127.0.0.1:{}", self.port))
                .arg(format!(
                    "--directory-path=disk={}",
                    self.dir.join("data").display()
                ))
                .stdin(Stdio::null())
                .stdout(log.try_clone().expect("log"))
                .stderr(log);
            if self.test_config {
                cmd.arg("--experimental");
            }
            for k in CONFIG_VARS {
                cmd.env_remove(k);
            }
            for (k, v) in &self.env {
                cmd.env(k, v);
            }
            let mut child = cmd.spawn().expect("spawn workerd");
            let up = Instant::now() + Duration::from_secs(15);
            while Instant::now() < up {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                if http(self.port, "GET", "/healthz", false).0 == 200 {
                    *self.child.lock().unwrap() = Some(child);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
            if Instant::now() > deadline {
                let log = std::fs::read_to_string(self.dir.join("workerd.log")).unwrap_or_default();
                panic!("workerd {} did not start:\n{log}", self.name);
            }
            // The port may still be held by a process that just died.
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Kills the process (SIGKILL: no close events reach the Relay).
    fn kill(&self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn restart(&self) {
        self.kill();
        self.spawn();
    }

    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    fn target(&self) -> RelayTarget {
        let ms = |k: &str, d: u64| {
            self.env
                .iter()
                .find(|(n, _)| *n == k)
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(d)
        };
        let hosted = self.env.iter().any(|(k, _)| *k == "GATEWAY_PUBLIC_KEYS");
        let quota = self
            .env
            .iter()
            .find(|(k, _)| *k == "QUOTA_FRAMES_PER_DAY")
            .and_then(|(_, v)| v.parse().ok())
            .or(hosted.then_some(HOSTED_QUOTA_FRAMES_PER_DAY));
        let var = |k: &str| {
            self.env
                .iter()
                .find(|(n, _)| *n == k)
                .and_then(|(_, v)| v.parse::<u64>().ok())
        };
        RelayTarget {
            url: self.url(),
            tls: None,
            auth_timeout: Duration::from_millis(ms("AUTH_TIMEOUT_MS", 10_000)),
            gateway: hosted.then(|| gateway() as Arc<dyn Signer>),
            quota_frames_per_day: quota,
            // The Worker always limits pairing opens (default: the protocol's 10 a minute).
            pair_opens_per_minute: Some(
                var("PAIR_OPENS_PER_MINUTE").map_or(PAIR_OPENS_PER_MINUTE, |n| n as u32),
            ),
            pair_ttl: var("PAIR_TTL_MS").map(Duration::from_millis),
            client_ip_header: self
                .env
                .iter()
                .find(|(k, _)| *k == "CLIENT_IP_HEADER")
                .map(|(_, v)| v.clone()),
            // Every Relay with a gateway here forwards to the one fake gateway.
            fake_gateway: self
                .env
                .iter()
                .any(|(k, _)| *k == "PUSH_GATEWAY_URL")
                .then(fake_gateway),
            foreground_lease: var("FOREGROUND_LEASE_MS").map(Duration::from_millis),
        }
    }

    fn stop(&self) {
        self.kill();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A raw HTTP/1.1 request: the status code and the body.
fn http(port: u16, method: &str, path: &str, upgrade: bool) -> (u16, String) {
    http_with(port, method, path, upgrade, &[])
}

/// `http` with extra request headers.
fn http_with(
    port: u16,
    method: &str,
    path: &str,
    upgrade: bool,
    headers: &[(&str, &str)],
) -> (u16, String) {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return (0, String::new());
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let extra = if upgrade {
        "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    } else {
        "Connection: close\r\n"
    };
    let mut extra = extra.to_string();
    for (k, v) in headers {
        extra.push_str(&format!("{k}: {v}\r\n"));
    }
    let req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return (0, String::new());
    }
    // Read the head, then the body as framed (the server may keep the connection open).
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let complete = |buf: &[u8]| -> bool {
        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            return false;
        };
        if upgrade {
            return true;
        }
        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
        let body = &buf[end + 4..];
        if let Some(len) = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            return body.len() >= len;
        }
        if head.contains("transfer-encoding: chunked") {
            return body.ends_with(b"0\r\n\r\n");
        }
        false
    };
    while !complete(&buf) {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let code = text
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let mut body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    if text
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        // One chunk is all these endpoints send.
        body = body.split("\r\n").nth(1).unwrap_or("").to_string();
    }
    (code, body)
}

/// The fake Push Gateway every Relay with `PUSH_GATEWAY_URL` here forwards to. Its tests script
/// its replies, so they hold `gateway_lock` (PUSH_SCENARIOS run one at a time).
fn fake_gateway() -> Arc<FakeGateway> {
    static G: OnceLock<Arc<FakeGateway>> = OnceLock::new();
    G.get_or_init(|| Arc::new(FakeGateway::start())).clone()
}

fn gateway_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

fn gateway() -> Arc<DeviceKeys> {
    // The gateway key of testdata/ring/entitlement.json.
    Arc::new(DeviceKeys::from_seeds(&[0x61; 32], &[0x62; 32]))
}

macro_rules! instance {
    ($fn:ident, $name:literal, $test:expr, [$($k:literal => $v:expr),* $(,)?]) => {
        fn $fn() -> &'static Relay {
            static R: OnceLock<Relay> = OnceLock::new();
            R.get_or_init(|| {
                let env: Vec<(&'static str, String)> = vec![$(($k, $v.to_string())),*];
                let refs: Vec<(&'static str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
                let r = Relay::start($name, $test, &refs);
                STARTED.lock().unwrap().push(&R);
                r
            })
        }
    };
}

static STARTED: Mutex<Vec<&'static OnceLock<Relay>>> = Mutex::new(Vec::new());

// Every scenario without a Relay of its own. All clients of the contract suite have the same
// (unknown) address, so the pairing rate limit and the per-prefix slot cap are raised out of the
// way.
instance!(relay_a, "a", false, ["AUTH_TIMEOUT_MS" => "3000", "PAIR_OPENS_PER_MINUTE" => "10000", "PAIR_MAX_SLOTS_PER_PREFIX" => "1000"]);
// The proposal scenarios: relay_a's pairing limits, but the default (production) auth timeout.
// Their clients stage whole chains before `auth` (up to 16 MiB, or 4096 versions), and that has
// to fit the window a real Relay gives, not relay_a's 3 s (short for auth_timeout_closes).
instance!(relay_m, "m", false, ["PAIR_OPENS_PER_MINUTE" => "10000", "PAIR_MAX_SLOTS_PER_PREFIX" => "1000"]);
// Hosted: the gateway key of entitlement.json.
instance!(relay_h, "h", false, ["GATEWAY_PUBLIC_KEYS" => gateway().sign_key().to_b64()]);
// A small daily quota.
instance!(relay_q, "q", false, ["QUOTA_FRAMES_PER_DAY" => "40"]);
// A configured origin, written un-normalized.
instance!(relay_o, "o", false, ["RELAY_ORIGIN" => "WSS://Relay.Example.COM:443/x/"]);
// A short pairing slot lifetime (PAIR_TTL_SCENARIOS).
instance!(relay_e, "e", false, ["PAIR_TTL_MS" => "2000", "PAIR_OPENS_PER_MINUTE" => "10000", "PAIR_MAX_SLOTS_PER_PREFIX" => "1000"]);
// A small pairing rate limit (PAIR_RATE_SCENARIOS); no address header, so one shared bucket.
instance!(relay_l, "l", false, ["PAIR_OPENS_PER_MINUTE" => "20"]);
// Client addresses from a proxy header, and a tiny rate limit.
instance!(relay_p, "p", false, ["CLIENT_IP_HEADER" => "X-Real-IP", "PAIR_OPENS_PER_MINUTE" => "2"]);
// The default slot caps with client addresses from a proxy header (PAIR_CAP_SCENARIOS, sharing it:
// each uses prefixes of its own).
instance!(relay_k, "k", false, ["CLIENT_IP_HEADER" => "X-Forwarded-For", "PAIR_OPENS_PER_MINUTE" => "10000"]);
// The default slot caps without an address header: every open counts against one shared prefix,
// so each PAIR_CAP_SCENARIOS entry gets a Relay of its own.
instance!(relay_n0, "n0", false, ["PAIR_OPENS_PER_MINUTE" => "10000"]);
instance!(relay_n1, "n1", false, ["PAIR_OPENS_PER_MINUTE" => "10000"]);
instance!(relay_n2, "n2", false, ["PAIR_OPENS_PER_MINUTE" => "10000"]);
// A tiny slot cap.
instance!(relay_c, "c", false, ["PAIR_MAX_SLOTS" => "3", "PAIR_OPENS_PER_MINUTE" => "10000"]);
// Forwards pushes to the fake gateway (PUSH_SCENARIOS). The test config: only it lets the
// Worker's fetch reach loopback, where the fake gateway listens.
instance!(relay_g, "g", true, ["PUSH_GATEWAY_URL" => fake_gateway().url()]);
// A short foreground lease (FOREGROUND_LEASE_SCENARIOS), also forwarding to the fake gateway.
instance!(relay_f, "f", true, ["FOREGROUND_LEASE_MS" => "3000", "PUSH_GATEWAY_URL" => fake_gateway().url()]);
// The same, for the test that forces hibernation (it evicts every object on its Relay).
instance!(relay_fh, "fh", true, ["FOREGROUND_LEASE_MS" => "3000", "PUSH_GATEWAY_URL" => fake_gateway().url()]);
// Restarted by its test.
instance!(relay_r, "r", false, ["AUTH_TIMEOUT_MS" => "3000"]);
// The test config: forced hibernation, restarts, message counts. The quota is 64, the frames
// after which the counter is written, so a hibernation does not lose it.
instance!(relay_t, "t", true, ["AUTH_TIMEOUT_MS" => "3000", "QUOTA_FRAMES_PER_DAY" => "64", "PAIR_OPENS_PER_MINUTE" => "10000", "PAIR_MAX_SLOTS_PER_PREFIX" => "1000"]);
// The test config again, for the abort (restart) test, which would disturb the others.
instance!(relay_u, "u", true, ["AUTH_TIMEOUT_MS" => "3000"]);

/// The tests on `t` evict every object on it: one at a time.
fn t_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

fn stop_all() {
    for r in STARTED.lock().unwrap().iter() {
        if let Some(r) = r.get() {
            r.stop();
        }
    }
}

// ---- Helpers ------------------------------------------------------------------------------

fn signer(k: &Arc<DeviceKeys>) -> Arc<dyn Signer> {
    k.clone()
}

fn evict(r: &Relay, ws: &str) {
    let (code, body) = http(r.port, "GET", &format!("/__test/evict?ws={ws}"), false);
    assert_eq!((code, body.as_str()), (200, "evicted"), "evict");
}

fn probe(r: &Relay, ring: &str) -> serde_json::Value {
    let (code, body) = http(r.port, "GET", &format!("/__test/messages/{ring}"), false);
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).expect("json")
}

/// How many messages reached the Ring object's webSocketMessage.
fn messages(r: &Relay, ring: &str) -> u64 {
    probe(r, ring)["messages"].as_u64().expect("count")
}

/// How many times the Ring object was constructed (a wake from hibernation constructs it again).
fn constructed(r: &Relay, ring: &str) -> u64 {
    probe(r, ring)["constructed"].as_u64().expect("count")
}

/// Forces the Ring's object to hibernate and checks that it really was evicted.
fn hibernate(r: &Relay, ring: &str) {
    let before = constructed(r, ring);
    evict(r, "hibernate");
    assert!(constructed(r, ring) > before, "the object was not evicted");
}

fn roster_get(id: u64, since: u64) -> String {
    ClientFrame::RosterGet { id, since }.encode()
}

fn presence_in(c: &RingClient, key: &ottiri_protocol::ring::SignKey) -> MemberPresence {
    c.members()
        .into_iter()
        .find(|m| &m.member.sign_key == key)
        .expect("listed")
        .presence
}

fn expect_chain_reply(c: &mut RawConn, id: u64) {
    match c.frame(WAIT) {
        Some(RelayFrame::RosterChain { id: got, .. }) => assert_eq!(got, id),
        other => panic!("expected roster.chain {id}, got {other:?}"),
    }
}

fn expect_quota(c: &mut RawConn, id: u64) {
    match c.frame(WAIT) {
        Some(RelayFrame::Error { code, id: got, .. }) => {
            assert_eq!((code, got), (ErrorCode::Quota, Some(id)))
        }
        other => panic!("expected a quota error for {id}, got {other:?}"),
    }
}

// ---- Worker-only tests --------------------------------------------------------------------

/// Section 6: `/healthz`, a Ring path without upgrade (426), anything else (404).
fn http_routes() {
    let r = relay_a();
    let ring = "abcdefghijklmnopqrstuvwxyz";
    assert_eq!(http(r.port, "GET", "/healthz", false), (200, "ok".into()));
    for path in [
        format!("/v1/ring/{ring}"),
        format!("/some/base/v1/ring/{ring}"),
    ] {
        assert_eq!(http(r.port, "GET", &path, false).0, 426, "{path}");
    }
    for path in [
        "/",
        "/v1/ring/short",
        "/v1/ring/",
        "/v1/ringx/abcdefghijklmnopq",
        "/v1/ring/abcdefghijklmnopq/x",
        "/v1/ring/abcdefghijklmnop=",
    ] {
        assert_eq!(http(r.port, "GET", path, true).0, 404, "{path} (upgrade)");
        assert_eq!(http(r.port, "GET", path, false).0, 404, "{path}");
    }
    assert_eq!(http(r.port, "POST", "/healthz", false).0, 404);
    // Section 16: the pairing pipe, by suffix; a slot is exactly 43 b64u characters.
    let slot = fresh_slot();
    for path in [
        format!("/v1/pair/{slot}"),
        format!("/some/base/v1/pair/{slot}"),
    ] {
        assert_eq!(http(r.port, "GET", &path, false).0, 426, "{path}");
    }
    for path in [
        format!("/v1/pair/{}", &slot[1..]),
        format!("/v1/pair/{slot}A"),
        format!("/v1/pair/{}=", &slot[1..]),
        format!("/v1/pair/{slot}/"),
        format!("/v1/pairs/{slot}"),
        "/v1/pair/".to_string(),
    ] {
        assert_eq!(http(r.port, "GET", &path, true).0, 404, "{path} (upgrade)");
        assert_eq!(http(r.port, "GET", &path, false).0, 404, "{path}");
    }
    assert_eq!(
        http(r.port, "GET", &format!("/v1/pair/{slot}"), true).0,
        101
    );
    // A Ring path with an upgrade is the WebSocket.
    assert_eq!(
        http(r.port, "GET", &format!("/v1/ring/{ring}"), true).0,
        101
    );
}

/// Section 6: a relayUrl with a path is served by suffix.
fn relay_url_with_a_path_is_served() {
    let base = relay_a().target();
    let t = RelayTarget {
        url: format!("{}/some/base", base.url),
        ..base
    };
    let r = TestRing::new(&t.url);
    let (a, _) = connect(&t, &r.chain, signer(&r.desktop));
    assert!(!a.is_closed());
    assert_eq!(relay_version(&t, &r.ring_id()), 2);
}

/// Section 6: `auth` and `auth.chain` after authentication are bad_request; the socket stays.
fn auth_after_auth_is_bad_request() {
    let t = relay_a().target();
    let r = TestRing::new(&t.url);
    let (_a, rec_a) = connect(&t, &r.chain, signer(&r.desktop));
    let mut d = RawConn::login(&t, &r.chain, &*r.daemon);
    d.auth_chain(&[r.chain.genesis()]);
    assert_eq!(d.error(WAIT).map(|e| e.0), Some(ErrorCode::BadRequest));
    d.auth(&*r.daemon, &t.origin(), &r.ring_id(), "AAAA");
    assert_eq!(d.error(WAIT).map(|e| e.0), Some(ErrorCode::BadRequest));
    d.env(&r.desktop.sign_key(), b"still open");
    assert!(rec_a
        .wait_for(
            WAIT,
            |e| matches!(e, Event::Envelope { payload, .. } if payload == b"still open")
        )
        .is_some());
}

/// Section 7: auth.chain frames sent back to back, auth right after them, without waiting.
fn pipelined_auth_chain_then_auth() {
    let t = relay_a().target();
    let mut r = TestRing::new(&t.url);
    for _ in 0..3 {
        r.touch();
    }
    let ring = r.ring_id();
    let mut c = RawConn::open(&t, &ring).expect("open");
    let (nonce, v) = c.challenge();
    assert_eq!(v, 0);
    for version in r.chain.versions() {
        c.auth_chain(&[version]);
    }
    c.auth(&*r.daemon, &t.origin(), &ring, &nonce);
    match c.frame(WAIT) {
        Some(RelayFrame::Welcome { roster_version, .. }) => assert_eq!(roster_version, 5),
        other => panic!("expected welcome, got {other:?}"),
    }
    assert_eq!(relay_version(&t, &ring), 5);
}

/// Section 13: exact pings are answered by the runtime and never reach the Ring object, before
/// and after auth; a ping written any other way does.
fn exact_pings_never_reach_the_object() {
    let _t = t_lock();
    let rel = relay_t();
    let t = rel.target();
    let r = TestRing::new(&t.url);
    let ring = r.ring_id().to_string();
    let mut pre = RawConn::open(&t, &r.ring_id()).expect("open");
    let _ = pre.challenge();
    let base = messages(rel, &ring);
    for _ in 0..10 {
        pre.send(PING).expect("ping");
    }
    for _ in 0..10 {
        assert_eq!(pre.recv(WAIT), Raw::Text(PONG.into()));
    }
    assert_eq!(
        messages(rel, &ring),
        base,
        "an exact ping before auth reached the object"
    );
    let mut a = RawConn::login(&t, &r.chain, &*r.desktop);
    let base = messages(rel, &ring);
    for _ in 0..20 {
        a.send(PING).expect("ping");
    }
    for _ in 0..20 {
        assert_eq!(a.recv(WAIT), Raw::Text(PONG.into()));
    }
    assert_eq!(
        messages(rel, &ring),
        base,
        "an exact ping after auth reached the object"
    );
    a.send(r#"{"t": "ping"}"#).expect("spaced ping");
    assert_eq!(a.recv(WAIT), Raw::Text(PONG.into()));
    assert_eq!(
        messages(rel, &ring),
        base + 1,
        "a spaced ping did not reach the object"
    );
}

/// Section 14: a spaced ping counts against the quota, an exact one does not.
fn spaced_ping_counts_against_the_quota() {
    let t = relay_q().target();
    let limit = t.quota_frames_per_day.expect("quota");
    let r = TestRing::new(&t.url);
    let mut a = RawConn::login(&t, &r.chain, &*r.desktop);
    for id in 0..limit - 1 {
        a.send(&roster_get(id, 2)).expect("send");
        expect_chain_reply(&mut a, id);
    }
    a.send(PING).expect("exact ping");
    assert_eq!(a.recv(WAIT), Raw::Text(PONG.into()));
    a.send(&roster_get(500, 2)).expect("send");
    expect_chain_reply(&mut a, 500);
    a.send(r#"{"t": "ping"}"#).expect("spaced ping");
    expect_quota_or_pong_refused(&mut a);
    a.send(&roster_get(501, 2)).expect("send");
    expect_quota(&mut a, 501);
}

/// The spaced ping after the quota is used up is itself refused (no pong).
fn expect_quota_or_pong_refused(a: &mut RawConn) {
    match a.recv(WAIT) {
        Raw::Text(t) => assert!(t.contains(r#""code":"quota""#), "{t}"),
        other => panic!("expected a quota error, got {other:?}"),
    }
}

/// Section 14: the refusal streak survives hibernation (it lives in the socket's attachment).
fn quota_streak_survives_hibernation() {
    let _t = t_lock();
    let rel = relay_t();
    let t = rel.target();
    let limit = t.quota_frames_per_day.expect("quota");
    let r = TestRing::new(&t.url);
    let mut a = RawConn::login(&t, &r.chain, &*r.desktop);
    for id in 0..limit {
        a.send(&roster_get(id, 2)).expect("send");
        expect_chain_reply(&mut a, id);
    }
    let first = 10;
    for id in 0..first {
        a.send(&roster_get(1000 + id, 2)).expect("send");
        expect_quota(&mut a, 1000 + id);
    }
    hibernate(rel, r.ring_id().as_str());
    let left = QUOTA_REFUSALS_BEFORE_CLOSE as u64 - first;
    for id in 0..left {
        a.send(&roster_get(2000 + id, 2)).expect("send");
        expect_quota(&mut a, 2000 + id);
    }
    assert_eq!(a.close_code(WAIT), Some(close::QUOTA));
}

/// Sections 5 and 7: with RELAY_ORIGIN unset, the origin fixed at the challenge and the staged
/// candidate both survive a hibernation between challenge and auth.
fn hibernation_between_challenge_and_auth() {
    let _t = t_lock();
    let rel = relay_t();
    let t = rel.target();
    let r = TestRing::new(&t.url);
    let ring = r.ring_id();
    let mut c = RawConn::open(&t, &ring).expect("open");
    let (nonce, _) = c.challenge();
    c.auth_chain(&[r.chain.genesis()]);
    c.auth_chain(&[&r.chain.versions()[1]]);
    std::thread::sleep(Duration::from_millis(200));
    hibernate(rel, ring.as_str());
    c.auth(&*r.daemon, &t.origin(), &ring, &nonce);
    match c.frame(WAIT) {
        Some(RelayFrame::Welcome { roster_version, .. }) => assert_eq!(roster_version, 2),
        other => panic!("expected welcome, got {other:?}"),
    }
    // Authenticated sockets stay authenticated across another hibernation.
    let (_a, rec_a) = connect(&t, &r.chain, signer(&r.desktop));
    hibernate(rel, ring.as_str());
    c.env(&r.desktop.sign_key(), b"after hibernation");
    assert!(rec_a
        .wait_for(
            WAIT,
            |e| matches!(e, Event::Envelope { payload, .. } if payload == b"after hibernation")
        )
        .is_some());
}

/// Section 8: a wake while a replaced socket's close handshake is incomplete keeps the new
/// socket online and the old one replaced.
fn wake_with_a_replaced_socket_keeps_the_new_one() {
    let _t = t_lock();
    let rel = relay_t();
    let t = rel.target();
    let r = TestRing::new(&t.url);
    let (a, rec_a) = connect(&t, &r.chain, signer(&r.desktop));
    let mut old = RawConn::login(&t, &r.chain, &*r.daemon);
    let mut new = RawConn::login(&t, &r.chain, &*r.daemon);
    // The old socket never answers the Relay's close.
    std::thread::sleep(QUIET);
    hibernate(rel, r.ring_id().as_str());
    let (m, _) = connect(&t, &r.chain, signer(&r.mobile));
    assert!(matches!(
        presence_in(&m, &r.daemon.sign_key()),
        MemberPresence::Online { .. }
    ));
    assert!(matches!(
        presence_in(&a, &r.daemon.sign_key()),
        MemberPresence::Online { .. }
    ));
    assert!(!rec_a.events().iter().any(|e| matches!(
        e,
        Event::Presence { key, presence: MemberPresence::Unreachable { .. } } if key == &r.daemon.sign_key()
    )));
    // The new socket routes; the old one can no longer send for the key.
    new.env(&r.desktop.sign_key(), b"new");
    let _ = old.send(
        &ClientFrame::Env {
            to: r.desktop.sign_key(),
            payload: "b2xk".into(),
        }
        .encode(),
    );
    assert!(rec_a
        .wait_for(
            WAIT,
            |e| matches!(e, Event::Envelope { payload, .. } if payload == b"new")
        )
        .is_some());
    std::thread::sleep(QUIET);
    assert!(!rec_a.envelopes().iter().any(|(_, p)| p == b"old"));
    drop(old);
    std::thread::sleep(QUIET);
    assert!(matches!(
        presence_in(&a, &r.daemon.sign_key()),
        MemberPresence::Online { .. }
    ));
}

/// Sections 8 and 17: after a restart the Ring is still there, and members that were online
/// without a goodbye are reported unreachable.
fn state_survives_restart_and_online_becomes_unreachable() {
    let rel = relay_r();
    let t = rel.target();
    let mut r = TestRing::new(&t.url);
    let phone2 = keys();
    let v3 = r.add("phone-2", Role::Mobile, &phone2);
    let (a, _) = connect(&t, &r.up_to(2), signer(&r.desktop));
    a.publish_roster(&v3).expect("publish");
    let _d = RawConn::login(&t, &r.chain, &*r.daemon);
    let token = contract::fake_entitlement(&r.ring_id());
    a.put_entitlement(&token).expect("entitlement");
    rel.restart();
    assert_eq!(relay_version(&t, &r.ring_id()), 3);
    let (m, _) = connect(&t, &r.chain, signer(&r.mobile));
    assert_eq!(m.entitlement().as_deref(), Some(token.as_str()));
    for k in [r.desktop.sign_key(), r.daemon.sign_key()] {
        assert!(
            matches!(
                presence_in(&m, &k),
                MemberPresence::Unreachable { at: Some(_) }
            ),
            "{:?}",
            presence_in(&m, &k)
        );
    }
    assert_eq!(
        presence_in(&m, &phone2.sign_key()),
        MemberPresence::NeverConnected
    );
    // The same after an abort without a process restart (a redeploy).
    let rel_t = relay_u();
    let tt = rel_t.target();
    let rr = TestRing::new(&tt.url);
    let (_x, _) = connect(&tt, &rr.chain, signer(&rr.desktop));
    let (code, _) = http(rel_t.port, "GET", "/__test/abort", false);
    assert_eq!(code, 200);
    let (y, _) = connect(&tt, &rr.chain, signer(&rr.daemon));
    assert!(matches!(
        presence_in(&y, &rr.desktop.sign_key()),
        MemberPresence::Unreachable { .. }
    ));
}

/// Section 5: RELAY_ORIGIN, normalized, is the origin devices sign.
fn relay_origin_override_is_normalized() {
    let t = relay_o().target();
    let r = TestRing::new(&t.url);
    let ring = r.ring_id();
    let login = |origin: &str, k: &DeviceKeys, chain: bool| {
        let mut c = RawConn::open(&t, &ring).expect("open");
        let (nonce, _) = c.challenge();
        if chain {
            c.auth_chain(&r.chain.versions().iter().collect::<Vec<_>>());
        }
        c.auth(k, origin, &ring, &nonce);
        c.frame(WAIT)
    };
    match login("wss://relay.example.com", &r.desktop, true) {
        Some(RelayFrame::Welcome { .. }) => {}
        other => panic!("expected welcome, got {other:?}"),
    }
    match login(&t.origin(), &r.daemon, false) {
        Some(RelayFrame::Error { code, .. }) => assert_eq!(code, ErrorCode::BadSignature),
        other => panic!("expected bad_signature, got {other:?}"),
    }
}

/// Section 16: the rate limit is per client address. Off Cloudflare the address is the configured
/// proxy header's (its last entry), CF-Connecting-IP is never trusted there, IPv6 counts by /64,
/// and requests without an address share one bucket. Opens without an upgrade are not counted.
fn pair_rate_limit_is_per_address() {
    let r = relay_p();
    let open = |headers: &[(&str, &str)]| {
        http_with(
            r.port,
            "GET",
            &format!("/v1/pair/{}", fresh_slot()),
            true,
            headers,
        )
        .0
    };
    let plain = |headers: &[(&str, &str)]| {
        http_with(
            r.port,
            "GET",
            &format!("/v1/pair/{}", fresh_slot()),
            false,
            headers,
        )
        .0
    };
    let a = [("X-Real-IP", "198.51.100.1")];
    assert_eq!(plain(&a), 426);
    assert_eq!(open(&a), 101);
    assert_eq!(plain(&a), 426);
    assert_eq!(open(&a), 101);
    assert_eq!(open(&a), 429);
    assert_eq!(
        open(&[
            ("X-Real-IP", "198.51.100.1"),
            ("CF-Connecting-IP", "203.0.113.9")
        ]),
        429,
        "CF-Connecting-IP is trusted off Cloudflare"
    );
    assert_eq!(open(&[("X-Real-IP", "evil, 198.51.100.2")]), 101);
    assert_eq!(open(&[("X-Real-IP", "198.51.100.2")]), 101);
    assert_eq!(open(&[("X-Real-IP", "198.51.100.2")]), 429);
    // An IPv4-mapped IPv6 address is its IPv4 address, brackets or not.
    assert_eq!(open(&[("X-Real-IP", "::ffff:198.51.100.2")]), 429);
    assert_eq!(open(&[("X-Real-IP", "[::FFFF:198.51.100.2]")]), 429);
    assert_eq!(open(&[("X-Real-IP", "2001:db8:1:2::1")]), 101);
    assert_eq!(open(&[("X-Real-IP", "2001:db8:1:2:ffff::7")]), 101);
    assert_eq!(open(&[("X-Real-IP", "2001:db8:1:2::9")]), 429);
    assert_eq!(open(&[("X-Real-IP", "2001:db8:1:3::1")]), 101);
    // No address: one shared bucket, whatever else the request says.
    assert_eq!(open(&[]), 101);
    assert_eq!(open(&[("CF-Connecting-IP", "203.0.113.10")]), 101);
    assert_eq!(open(&[("X-Real-IP", "not an address")]), 429);
}

/// Section 16: at most PAIR_MAX_SLOTS slots are outstanding; an open of a slot the Relay already
/// holds is not a new slot. An unused slot stays outstanding after its only socket left.
fn pair_slot_cap() {
    let r = relay_c();
    let slots: Vec<String> = (0..3).map(|_| fresh_slot()).collect();
    for s in &slots {
        assert_eq!(http(r.port, "GET", &format!("/v1/pair/{s}"), true).0, 101);
    }
    assert_eq!(
        http(r.port, "GET", &format!("/v1/pair/{}", fresh_slot()), true).0,
        503
    );
    // The first slot's only socket left before anyone came: it may be opened again.
    let t = r.target();
    std::thread::sleep(QUIET);
    let mut a = RawConn::open_pair(&t, &slots[0]).expect("open again");
    match a.pair_frame(WAIT) {
        Some(PairRelayFrame::Wait { v: 1 }) => {}
        other => panic!("expected pair.wait, got {other:?}"),
    }
}

/// Section 16 on a Durable Object that hibernates: the waiting socket, the pairing and the message
/// counts survive forced hibernation; exact pings are answered by the runtime.
fn pair_pipe_survives_hibernation() {
    let _t = t_lock();
    let rel = relay_t();
    let t = rel.target();
    let slot = fresh_slot();
    let pair_frame = |c: &mut RawConn| c.pair_frame(WAIT);
    let mut a = RawConn::open_pair(&t, &slot).expect("open a");
    assert_eq!(pair_frame(&mut a), Some(PairRelayFrame::Wait { v: 1 }));
    evict(rel, "hibernate");
    let mut b = RawConn::open_pair(&t, &slot).expect("open b");
    assert_eq!(pair_frame(&mut b), Some(PairRelayFrame::Peer));
    assert_eq!(pair_frame(&mut a), Some(PairRelayFrame::Peer));
    for i in 0..4u8 {
        a.pair_msg(&[i]);
    }
    for _ in 0..4 {
        assert!(matches!(
            pair_frame(&mut b),
            Some(PairRelayFrame::Msg { .. })
        ));
    }
    evict(rel, "hibernate");
    a.send(PING).expect("ping");
    assert_eq!(a.recv(WAIT), Raw::Text(PONG.into()));
    b.pair_msg(b"after hibernation");
    match pair_frame(&mut a) {
        Some(PairRelayFrame::Msg { payload }) => {
            assert_eq!(
                payload,
                ottiri_protocol::ring::b64::encode(b"after hibernation")
            )
        }
        other => panic!("expected b's message, got {other:?}"),
    }
    // a's count (4) survived: four more pass, the ninth is too many.
    for i in 0..4u8 {
        a.pair_msg(&[i]);
    }
    for _ in 0..4 {
        assert!(matches!(
            pair_frame(&mut b),
            Some(PairRelayFrame::Msg { .. })
        ));
    }
    a.pair_msg(b"ninth");
    match pair_frame(&mut a) {
        Some(PairRelayFrame::Error { code, .. }) => assert_eq!(code, ErrorCode::TooMany),
        other => panic!("expected too_many, got {other:?}"),
    }
    assert_eq!(a.close_code(WAIT), Some(close::BAD_REQUEST));
    assert_eq!(b.close_code(WAIT), Some(close::NORMAL));
}

/// The vectors the unit tests read are the local protocol's.
fn vectors_match_local_protocol() {
    // Only the host's dependencies are fetched by `cargo test`; filter so `--offline` works.
    let host = Command::new("rustc")
        .arg("-vV")
        .output()
        .expect("rustc -vV");
    let host = String::from_utf8_lossy(&host.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .expect("host triple");
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--offline",
            "--filter-platform",
        ])
        .arg(&host)
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()
        .expect("cargo metadata");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).expect("metadata json");
    let manifest = meta["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"] == "ottiri-protocol")
        .and_then(|p| p["manifest_path"].as_str())
        .expect("ottiri-protocol in the metadata");
    let protocol = Path::new(manifest)
        .parent()
        .expect("crate dir")
        .join("testdata/ring");
    let ours = relay_dir().join("test/vectors/ring");
    let names = |d: &Path| {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap_or_else(|e| panic!("{}: {e}", d.display()))
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        v.sort();
        v
    };
    assert_eq!(names(&ours), names(&protocol), "run npm run vectors:sync");
    for n in names(&protocol) {
        let a = std::fs::read(protocol.join(&n)).expect("read");
        let b = std::fs::read(ours.join(&n)).expect("read");
        assert!(
            a == b,
            "{n} differs from the local protocol's: run npm run vectors:sync"
        );
    }
}

fn scenario_counts() {
    // contract.rs and this runner must not drift apart.
    assert_eq!(SCENARIOS.len(), 41);
    assert_eq!(MEMBERSHIP_SCENARIOS.len(), 4);
    assert_eq!(PUSH_SCENARIOS.len(), 5);
    assert_eq!(PUSH_UNAVAILABLE_SCENARIOS.len(), 1);
    assert_eq!(FOREGROUND_LEASE_SCENARIOS.len(), 1);
    assert_eq!(HOSTED_SCENARIOS.len(), 6);
    assert_eq!(QUOTA_SCENARIOS.len(), 1);
    assert_eq!(PAIR_TTL_SCENARIOS.len(), 2);
    assert_eq!(PAIR_RATE_SCENARIOS.len(), 1);
    assert_eq!(PAIR_CAP_SCENARIOS.len(), 3);
}

// ---- Foreground and push (sections 17 and 18) ----------------------------------------------

fn push_frame(id: u64, req: &PushRequest) -> String {
    ClientFrame::Push {
        id,
        blob: req.blob.clone(),
        sealed_payload: req.sealed_payload.clone(),
        collapse_id: req.collapse_id.clone(),
    }
    .encode()
}

fn forwarded(gw: &FakeGateway, req: &PushRequest) -> usize {
    gw.requests()
        .iter()
        .filter(|v| v["blob"] == req.blob.as_str())
        .count()
}

/// A Mobile in the foreground whose socket goes silent (half open: no frames, no pings) keeps
/// pushes off until its lease runs out, then the flag clears and pushes go through.
fn push_waits_for_a_silent_mobiles_lease() {
    let _g = gateway_lock();
    let t = relay_f().target();
    let lease = t.foreground_lease.expect("short lease");
    let gw = fake_gateway();
    let r = TestRing::new(&t.url);
    let (_a, rec_d) = connect(&t, &r.chain, signer(&r.desktop));
    let mut d = RawConn::login(&t, &r.chain, &*r.daemon);
    let mut m = RawConn::login(&t, &r.chain, &*r.mobile);
    let mk = r.mobile.sign_key();
    m.send(&ClientFrame::State { foreground: true }.encode())
        .expect("state");
    let since = Instant::now();
    assert!(rec_d.wait_presence(&mk, |p| p.is_foreground(contract::now_ms())));
    let req = contract::push_request();
    d.send(&push_frame(1, &req)).expect("push");
    assert_eq!(
        d.error(WAIT),
        Some((ErrorCode::PushFailed, Some(1), Some("foreground".into())))
    );
    // Silent until the lease ran out: the Relay clears the flag and broadcasts that.
    assert!(rec_d
        .wait_for(lease * 2 + WAIT, |e| matches!(
            e,
            Event::Presence { key, presence } if key == &mk
                && since.elapsed() > lease / 2
                && matches!(presence, MemberPresence::Online { foreground_until: None, .. })
        ))
        .is_some());
    assert!(
        since.elapsed() >= lease - Duration::from_millis(100),
        "cleared early"
    );
    assert_eq!(forwarded(&gw, &req), 0, "forwarded while foreground");
    d.send(&push_frame(2, &req)).expect("push");
    loop {
        match d.frame(WAIT) {
            Some(RelayFrame::Ok { id: 2 }) => break,
            Some(RelayFrame::Presence(_)) => {}
            other => panic!("expected ok 2, got {other:?}"),
        }
    }
    assert_eq!(forwarded(&gw, &req), 1);
    drop(m);
}

/// At most 8 pushes per Ring are forwarded at once; the 9th is refused with `busy`, and all 8
/// are answered once the gateway answers.
fn push_busy_beyond_eight_in_flight() {
    let _g = gateway_lock();
    let t = relay_g().target();
    let gw = fake_gateway();
    let r = TestRing::new(&t.url);
    let mut d = RawConn::login(&t, &r.chain, &*r.daemon);
    gw.hold(true);
    let before = gw.requests().len();
    for id in 1..=8 {
        d.send(&push_frame(id, &contract::push_request()))
            .expect("push");
    }
    assert_eq!(gw.wait_requests(before + 8, WAIT).len(), before + 8);
    d.send(&push_frame(9, &contract::push_request()))
        .expect("push");
    let busy = d.error(WAIT);
    gw.hold(false);
    assert_eq!(
        busy,
        Some((ErrorCode::PushFailed, Some(9), Some("busy".into())))
    );
    let mut oks = Vec::new();
    while oks.len() < 8 {
        match d.frame(WAIT) {
            Some(RelayFrame::Ok { id }) => oks.push(id),
            Some(RelayFrame::Presence(_)) => {}
            other => panic!("expected ok, got {other:?}"),
        }
    }
    oks.sort();
    assert_eq!(oks, (1..=8).collect::<Vec<_>>());
}

/// A Mobile's foreground lives in its socket's attachment and its lease follows the runtime's
/// auto-answered pings: across a forced hibernation, pings that never wake the object carry the
/// lease past its first expiry (the alarm renews it), pushes stay off, and a device connecting
/// after the wake reads it in `welcome`.
fn foreground_lease_renews_across_hibernation() {
    let _g = gateway_lock();
    let rel = relay_fh();
    let t = rel.target();
    let lease = t.foreground_lease.expect("short lease");
    let gw = fake_gateway();
    let r = TestRing::new(&t.url);
    let (_a, rec_a) = connect(&t, &r.chain, signer(&r.desktop));
    let mut d = RawConn::login(&t, &r.chain, &*r.daemon);
    let mut m = RawConn::login(&t, &r.chain, &*r.mobile);
    let mk = r.mobile.sign_key();
    m.send(&ClientFrame::State { foreground: true }.encode())
        .expect("state");
    assert!(rec_a.wait_presence(&mk, |p| p.is_foreground(contract::now_ms())));
    let first = match rec_a.presence_of(&mk) {
        Some(MemberPresence::Online {
            foreground_until: Some(u),
            ..
        }) => u,
        other => panic!("expected a lease, got {other:?}"),
    };
    hibernate(rel, r.ring_id().as_str());
    let before = messages(rel, r.ring_id().as_str());
    let end = Instant::now() + lease * 2;
    while Instant::now() < end {
        m.send(PING).expect("ping");
        let _ = m.recv(lease / 8);
    }
    assert!(contract::now_ms() > first, "still inside the first lease");
    assert_eq!(
        messages(rel, r.ring_id().as_str()),
        before,
        "a ping reached the object"
    );
    match rec_a.presence_of(&mk) {
        Some(
            p @ MemberPresence::Online {
                foreground_until: Some(u),
                ..
            },
        ) => assert!(
            u > first && p.is_foreground(contract::now_ms()),
            "not renewed: {u}"
        ),
        other => panic!("a pinging Mobile lost foreground: {other:?}"),
    }
    let req = contract::push_request();
    d.send(&push_frame(1, &req)).expect("push");
    assert_eq!(
        d.error(WAIT),
        Some((ErrorCode::PushFailed, Some(1), Some("foreground".into())))
    );
    assert_eq!(forwarded(&gw, &req), 0);
    let (d2, _) = connect(&t, &r.chain, signer(&r.desktop2));
    assert!(presence_in(&d2, &mk).is_foreground(contract::now_ms()));
}

// ---- Smoke test against an external Relay (Docker) ----------------------------------------

fn external(url: &str) -> RelayTarget {
    RelayTarget {
        url: url.to_string(),
        tls: None,
        auth_timeout: Duration::from_secs(10),
        gateway: None,
        quota_frames_per_day: None,
        pair_opens_per_minute: None,
        pair_ttl: None,
        client_ip_header: None,
        fake_gateway: None,
        foreground_lease: None,
    }
}

/// Where `smoke_seed` leaves its Ring's chain for `smoke_persisted`, a run of its own.
fn smoke_chain(url: &str) -> PathBuf {
    let port = url.rsplit(':').next().unwrap_or(url);
    std::env::temp_dir().join(format!("ottiri-relay-smoke-{port}.json"))
}

/// The smoke Ring's Desktop and Daemon, from fixed seeds.
fn smoke_keys() -> (Arc<DeviceKeys>, Arc<DeviceKeys>) {
    (
        Arc::new(DeviceKeys::from_seeds(&[0x11; 32], &[0x12; 32])),
        Arc::new(DeviceKeys::from_seeds(&[0x31; 32], &[0x32; 32])),
    )
}

fn external_trials(url: String) -> Vec<Trial> {
    let u1 = url.clone();
    let u2 = url.clone();
    let mut trials = Vec::new();
    // A default-configured Relay (auth timeout 10 s, no quota, origin from the request).
    for &(name, f) in SCENARIOS
        .iter()
        .chain(MEMBERSHIP_SCENARIOS.iter())
        .chain(PROPOSAL_SCENARIOS.iter())
    {
        let url = url.clone();
        trials.push(Trial::test(name, move || {
            f(&external(&url));
            Ok(())
        }));
    }
    for &(name, _) in HOSTED_SCENARIOS {
        eprintln!("skipped: {name} (needs a Hosted Relay and its gateway key)");
    }
    for &(name, _) in QUOTA_SCENARIOS
        .iter()
        .chain(PROPOSAL_QUOTA_SCENARIOS.iter())
    {
        eprintln!("skipped: {name} (needs a small QUOTA_FRAMES_PER_DAY)");
    }
    for &(name, _) in PAIR_TTL_SCENARIOS {
        eprintln!("skipped: {name} (needs a short PAIR_TTL_MS)");
    }
    for &(name, _) in PAIR_RATE_SCENARIOS {
        eprintln!("skipped: {name} (needs a small PAIR_OPENS_PER_MINUTE)");
    }
    for &(name, _) in PUSH_SCENARIOS {
        eprintln!("skipped: {name} (needs a Relay forwarding to the fake gateway)");
    }
    for &(name, f) in PUSH_UNAVAILABLE_SCENARIOS {
        // A default-configured Relay has no gateway.
        let url = url.clone();
        trials.push(Trial::test(name, move || {
            f(&external(&url));
            Ok(())
        }));
    }
    for &(name, _) in FOREGROUND_LEASE_SCENARIOS {
        eprintln!("skipped: {name} (needs a short FOREGROUND_LEASE_MS)");
    }
    for &(name, _) in PAIR_CAP_SCENARIOS {
        eprintln!("skipped: {name} (needs a Relay of its own or a trusted CLIENT_IP_HEADER)");
    }
    eprintln!("skipped: worker::* (need the test config, process restarts or env overrides)");
    trials.extend(vec![
        Trial::test("smoke_seed", move || {
            let t = external(&u1);
            let (desktop, daemon) = smoke_keys();
            let chain = one_computer(&t, now(), &desktop, &daemon);
            let tokens: Vec<_> = chain.versions().iter().map(SignedRoster::token).collect();
            std::fs::write(smoke_chain(&u1), serde_json::to_vec(&tokens).expect("json"))
                .expect("write the chain");
            let (_a, _) = connect(&t, &chain, signer(&desktop));
            let _d = RawConn::login(&t, &chain, &*daemon);
            assert_eq!(relay_version(&t, chain.ring_id()), 1);
            Ok(())
        })
        .with_ignored_flag(true),
        Trial::test("smoke_persisted", move || {
            let t = external(&u2);
            let (desktop, daemon) = smoke_keys();
            let tokens = std::fs::read(smoke_chain(&u2)).expect("smoke_seed ran first");
            let tokens: Vec<String> = serde_json::from_slice(&tokens).expect("json");
            let chain = RosterChain::from_tokens(&tokens).expect("chain");
            assert_eq!(
                relay_version(&t, chain.ring_id()),
                1,
                "the Ring did not survive the restart"
            );
            let (a, _) = connect(&t, &chain, signer(&daemon));
            assert!(matches!(
                presence_in(&a, &desktop.sign_key()),
                MemberPresence::Unreachable { .. }
            ));
            Ok(())
        })
        .with_ignored_flag(true),
    ]);
    trials
}

// ---- Clock skew between machines and the Relay -------------------------------------------

/// A Ring of one computer, created at `at`.
fn one_computer(
    t: &RelayTarget,
    at: u64,
    desktop: &DeviceKeys,
    daemon: &DeviceKeys,
) -> RosterChain {
    let computer: testing::Device<'_> = &[
        ("desktop", Role::Desktop, desktop),
        ("daemon", Role::Daemon, daemon),
    ];
    let v1 = testing::genesis(&t.url, at, &[computer]);
    RosterChain::from_chain(vec![v1]).expect("chain")
}

fn skew_enroll(head: &SignedRoster, by: &DeviceKeys, guest: &DeviceKeys, at: u64) -> Roster {
    let device: testing::Device<'_> = &[("skew guest", Role::Daemon, guest)];
    testing::enroll_draft(head, by.sign_key(), at, device)
}

/// The Enroll completed with `guest`'s Pairing consent expiring at `expires`, signed by `by`.
fn skew_complete(mut r: Roster, by: &DeviceKeys, guest: &DeviceKeys, expires: u64) -> SignedRoster {
    use ottiri_protocol::ring::membership::{
        consent_message, pairing_consent_context, ConsentProof, RosterChange,
    };
    let context = pairing_consent_context(&r, &[42; 32]).unwrap();
    let proof = ConsentProof {
        key: guest.sign_key(),
        expires_at: expires,
        context: context.clone(),
        signature: ottiri_protocol::ring::Signature::from_bytes(
            guest
                .sign(&consent_message(&r, expires, &context).unwrap())
                .unwrap(),
        ),
    };
    let mut m = r.membership.clone();
    if let RosterChange::Enroll { proofs, .. } = &mut m.change {
        *proofs = vec![proof];
    }
    r.membership = m;
    r.sign(by).unwrap()
}

/// The Relay's bounded clock tolerance (`ring::MAX_CLOCK_SKEW_SECS`, 300 s): an Enroll proposal
/// and a completed Roster stamped by an approver 30 s off the Relay's clock either way, and an
/// intent expiry from a joining machine 30 s ahead, are taken; 400 s is refused.
fn clock_skew_within_bound() {
    let t = relay_a().target();
    let base = now();
    let a = keys();
    let chain = one_computer(&t, base - 60, &a, &keys());
    let mut cfg = ottiri_protocol::ring::relay::RingClientConfig::new(chain.clone(), a.clone());
    cfg.tls = t.tls.clone();
    let client = RingClient::connect(cfg, contract::Recorder::new()).unwrap();
    let head = chain.head().clone();
    // (approver's issuedAt, joining machine's intent expiry, accepted)
    let n = now();
    let cases: [(&str, u64, u64, Option<&str>); 6] = [
        ("approver +30 s", n + 30, n + 120, None),
        ("approver -30 s", n - 30, n + 120, None),
        ("joiner +30 s", n, n + 630, None),
        ("joiner +30 s, approver -30 s", n - 30, n + 630, None),
        ("approver +400 s", n + 400, n + 500, Some("\"proposal\"")),
        ("joiner +400 s", n, n + 1000, Some("\"bounds\"")),
    ];
    for (i, (what, at, expires, refused)) in cases.into_iter().enumerate() {
        let guest = keys();
        let r = skew_enroll(&head, &a, &guest, at);
        let created = client.create_proposal(
            ottiri_protocol::ring::b64::encode(&[100 + i as u8; 32]),
            guest.sign_key(),
            [7; 32],
            expires,
            &r,
        );
        match (&created, refused) {
            (Ok(h), None) => client.cancel_proposal(h).unwrap(),
            (Err(e), Some(detail)) => {
                let e = format!("{e:?}");
                assert!(
                    e.contains("RosterInvalid") && e.contains(detail),
                    "{what}: {e}"
                );
            }
            _ => panic!("{what}: {created:?}"),
        }
    }
    // A completed Enroll stamped by an approver 30 s ahead is admitted (consent expiring before
    // the approver's issue time but within the skew, as near the end of a Join, is the Rust
    // `consent_window` and is covered by the TypeScript tests: the protocol client refuses it).
    let guest = keys();
    let n = now();
    let ahead = skew_complete(skew_enroll(&head, &a, &guest, n + 30), &a, &guest, n + 120);
    client.publish_roster(&ahead).unwrap();
    let guest = keys();
    let n = now();
    let far = skew_complete(
        skew_enroll(&ahead, &a, &guest, n + 400),
        &a,
        &guest,
        n + 500,
    );
    assert!(
        client.publish_roster(&far).is_err(),
        "approver +400 s published"
    );
    assert_eq!(relay_version(&t, ahead.ring_id()), ahead.version());
}

// ---- main ---------------------------------------------------------------------------------

fn trial(name: &str, f: fn()) -> Trial {
    Trial::test(name, move || {
        f();
        Ok::<(), Failed>(())
    })
}

fn main() {
    let args = Arguments::from_args();
    if let Ok(url) = std::env::var("RELAY_TARGET_URL") {
        libtest_mimic::run(&args, external_trials(url)).exit();
    }
    let mut trials = Vec::new();
    for &(name, f) in SCENARIOS.iter().chain(MEMBERSHIP_SCENARIOS.iter()) {
        trials.push(Trial::test(name, move || {
            f(&relay_a().target());
            Ok(())
        }));
    }
    for &(name, f) in PROPOSAL_SCENARIOS {
        trials.push(Trial::test(name, move || {
            f(&relay_m().target());
            Ok(())
        }));
    }
    for &(name, f) in HOSTED_SCENARIOS {
        trials.push(Trial::test(name, move || {
            f(&relay_h().target());
            Ok(())
        }));
    }
    for &(name, f) in QUOTA_SCENARIOS
        .iter()
        .chain(PROPOSAL_QUOTA_SCENARIOS.iter())
    {
        trials.push(Trial::test(name, move || {
            f(&relay_q().target());
            Ok(())
        }));
    }
    for &(name, f) in PAIR_TTL_SCENARIOS {
        trials.push(Trial::test(name, move || {
            f(&relay_e().target());
            Ok(())
        }));
    }
    for &(name, f) in PAIR_RATE_SCENARIOS {
        trials.push(Trial::test(name, move || {
            f(&relay_l().target());
            Ok(())
        }));
    }
    // With a client address header, the cap scenarios share one Relay; without one, each needs
    // a Relay where nothing else from the runner's prefix is outstanding.
    let own: [fn() -> &'static Relay; 3] = [relay_n0, relay_n1, relay_n2];
    for (&(name, f), relay) in PAIR_CAP_SCENARIOS.iter().zip(own) {
        trials.push(Trial::test(name, move || {
            f(&relay_k().target());
            Ok(())
        }));
        trials.push(Trial::test(
            format!("{name}::without_address_header"),
            move || {
                f(&relay().target());
                Ok(())
            },
        ));
    }
    for &(name, f) in PUSH_SCENARIOS {
        trials.push(Trial::test(name, move || {
            let _g = gateway_lock();
            f(&relay_g().target());
            Ok(())
        }));
    }
    for &(name, f) in PUSH_UNAVAILABLE_SCENARIOS {
        trials.push(Trial::test(name, move || {
            f(&relay_a().target());
            Ok(())
        }));
    }
    for &(name, f) in FOREGROUND_LEASE_SCENARIOS {
        trials.push(Trial::test(name, move || {
            f(&relay_f().target());
            Ok(())
        }));
    }
    let worker: &[(&str, fn())] = &[
        ("worker::scenario_counts", scenario_counts),
        (
            "worker::push_waits_for_a_silent_mobiles_lease",
            push_waits_for_a_silent_mobiles_lease,
        ),
        (
            "worker::push_busy_beyond_eight_in_flight",
            push_busy_beyond_eight_in_flight,
        ),
        (
            "worker::foreground_lease_renews_across_hibernation",
            foreground_lease_renews_across_hibernation,
        ),
        (
            "worker::vectors_match_local_protocol",
            vectors_match_local_protocol,
        ),
        ("worker::http_routes", http_routes),
        (
            "worker::relay_url_with_a_path_is_served",
            relay_url_with_a_path_is_served,
        ),
        (
            "worker::auth_after_auth_is_bad_request",
            auth_after_auth_is_bad_request,
        ),
        (
            "worker::pipelined_auth_chain_then_auth",
            pipelined_auth_chain_then_auth,
        ),
        (
            "worker::exact_pings_never_reach_the_object",
            exact_pings_never_reach_the_object,
        ),
        (
            "worker::spaced_ping_counts_against_the_quota",
            spaced_ping_counts_against_the_quota,
        ),
        (
            "worker::quota_streak_survives_hibernation",
            quota_streak_survives_hibernation,
        ),
        (
            "worker::hibernation_between_challenge_and_auth",
            hibernation_between_challenge_and_auth,
        ),
        (
            "worker::wake_with_a_replaced_socket_keeps_the_new_one",
            wake_with_a_replaced_socket_keeps_the_new_one,
        ),
        (
            "worker::state_survives_restart_and_online_becomes_unreachable",
            state_survives_restart_and_online_becomes_unreachable,
        ),
        (
            "worker::relay_origin_override_is_normalized",
            relay_origin_override_is_normalized,
        ),
        (
            "worker::pair_rate_limit_is_per_address",
            pair_rate_limit_is_per_address,
        ),
        ("worker::pair_slot_cap", pair_slot_cap),
        ("worker::clock_skew_within_bound", clock_skew_within_bound),
        (
            "worker::pair_pipe_survives_hibernation",
            pair_pipe_survives_hibernation,
        ),
    ];
    for &(name, f) in worker {
        trials.push(trial(name, f));
    }
    let conclusion = libtest_mimic::run(&args, trials);
    stop_all();
    conclusion.exit();
}
