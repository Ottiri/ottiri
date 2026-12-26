//! Seam 2: sessions through the Relay into the Daemon. The test Relay, the real
//! `DesktopRing`, in-process Daemons and the protocol's Ring client standing in for
//! the phone. A session is one more protocol connection with the peer's Roster role.

mod common;

use common::ring::*;
use common::*;
use ottiri_host::server::{Role, ServerHandle};
use ottiri_hostlink::ring::store::{RingState, Store};
use ottiri_hostlink::ring::{DesktopRing, DesktopRingConfig, RingObserver, RingView};
use ottiri_protocol::msg::{ClientMsg, ServerMsg};
use ottiri_protocol::ring::noise::{Header, Initiator, Kind};
use ottiri_protocol::ring::relay::contract;
use ottiri_protocol::ring::relay::sessions::SessionError;
use ottiri_protocol::ring::relay::test_relay::{TestRelay, Verdict};
use ottiri_protocol::ring::relay::wire::{ClientFrame, ErrorCode, RelayFrame};
use ottiri_protocol::ring::relay::LinkState;
use ottiri_protocol::ring::testing;
use ottiri_protocol::ring::{b64, DeviceKeys, RingError, Role as RingRole, RosterChain, SignKey};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const FORBIDDEN: &str = "forbidden for mobile";

// ---- A real DesktopRing with its Hosts

struct Quiet;
impl RingObserver for Quiet {
    fn changed(&self, _: &RingView) {}
}

fn desktop_ring(dir: &std::path::Path, url: &str) -> Arc<DesktopRing> {
    let mut cfg = DesktopRingConfig::new(dir.join("ring"), "desk".into());
    cfg.default_relay_url = url.into();
    cfg.hosted_relay_url = url.into();
    cfg.backoff_unit = Duration::from_millis(10);
    cfg.timeouts = timeouts();
    cfg.owner_retry = Duration::from_millis(50);
    DesktopRing::open(cfg, Arc::new(Quiet))
}

fn add_phone(r: &TestRelay, desk: &Desk, phone: &DeviceKeys) -> RosterChain {
    add_device(r, desk, RingRole::Mobile, phone)
}

/// Add a device to the Ring of `desk`: a member at the Relay and the Desktop when this
/// returns. Signed here, as the test Relay carries no pairing (`mobile_pairing.rs` pairs on
/// the real one).
fn add_device(r: &TestRelay, desk: &Desk, role: RingRole, keys: &DeviceKeys) -> RosterChain {
    let mut chain = desk.ring.chain().unwrap();
    let device = [("added", role, keys)];
    let next = testing::enroll(chain.head(), &desk.keys, contract::now(), &device);
    let (client, _) = contract::connect(&r.target(), &chain, desk.keys.clone());
    client.publish_roster(&next).unwrap();
    drop(client);
    chain.accept(std::slice::from_ref(&next)).unwrap();
    // The connection above took the Desktop's place for a moment.
    wait_until("the Desktop is back, with the device", T, || {
        desk.ring.chain().unwrap().head() == &next && desk.ring.view().connection == "connected"
    });
    std::thread::sleep(Duration::from_millis(300));
    wait_until("the Desktop stays connected", T, || {
        desk.ring.view().connection == "connected"
    });
    chain
}

struct Desk {
    ring: Arc<DesktopRing>,
    keys: Arc<DeviceKeys>,
}
impl std::ops::Deref for Desk {
    type Target = DesktopRing;
    fn deref(&self) -> &DesktopRing {
        &self.ring
    }
}

/// A Desktop and the Hosts of `homes` in one Ring, every Host started and online.
fn desktop_with_hosts(
    r: &TestRelay,
    dir: &std::path::Path,
    homes: &[&TestHome],
) -> (Desk, Vec<ServerHandle>) {
    let hosts: Vec<_> = homes.iter().map(|h| host_keys(h)).collect();
    let desk = contract::keys();
    let mut chain = vec![testing::computer(
        &r.url(),
        contract::now(),
        &desk,
        &hosts[0],
    )];
    for host in &hosts[1..] {
        let device = [("second", RingRole::Daemon, &**host)];
        let next = testing::enroll(chain.last().unwrap(), &desk, contract::now(), &device);
        chain.push(next);
    }
    let chain = RosterChain::from_chain(chain).unwrap();
    let state = RingState {
        keys: desk.clone(),
        chain: chain.clone(),
        local_member: Some(hosts[0].sign_key()),
        host_members: Default::default(),
    };
    Store::new(dir.join("ring"))
        .transact(|_, _| Ok((Some(state), ())))
        .unwrap();
    let ring = desktop_ring(dir, &r.url());
    let mut servers = vec![];
    for (h, host) in homes.iter().zip(&hosts) {
        join(h, &chain);
        servers.push(start(h, fast));
        wait_until("the Host is online", T, || {
            online(r, chain.ring_id(), &host.sign_key())
        });
    }
    (Desk { ring, keys: desk }, servers)
}

#[test]
fn paired_mobile_session_enforces_mobile_role() {
    let r = relay();
    let h = TestHome::new();
    let t = tempfile::tempdir().unwrap();
    let (ring, mut servers) = desktop_with_hosts(&r, t.path(), &[&h]);
    let srv = servers.pop().unwrap();
    let (daemon, _, _) = identity(&srv);
    let phone_keys = contract::keys();
    let chain = add_phone(&r, &ring, &phone_keys);
    let phone = Peer::new(&r, &chain, &phone_keys);
    // Opened on the Host before the phone connects: a shell and a direct agent.
    let project = h.project("p");
    let fake = Fake::in_dir(&project);
    let _reaper = FakeReaper(fake.pids_log.clone());
    let mut d = Client::in_process(&srv, Role::Desktop);
    let (shell, agent) = (Uuid::new_v4(), Uuid::new_v4());
    d.open(shell, sh_spec(&project));
    d.open(agent, claude_spec(&project, None));
    // The phone's first list names only the agent.
    let s = phone.sessions.open(&daemon).expect("session opens");
    let mut c = Client::from_io(s.try_clone(), s);
    let (_, list) = c.hello(range(1, 1));
    let ids: Vec<Uuid> = list.iter().map(|i| i.terminal).collect();
    assert_eq!(ids, vec![agent]);
    let cwd = project.to_string_lossy().into_owned();
    // Files: refused. Session data: served.
    assert_eq!(
        c.call("list_dir", json!({ "path": cwd })),
        Err(format!("{FORBIDDEN}: call list_dir"))
    );
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    // A shell Terminal: refused.
    let e = c
        .request(&open_msg(Uuid::new_v4(), sh_spec(&h.project("p"))))
        .unwrap_err();
    assert!(e.starts_with(FORBIDDEN), "{e}");
    refused_attach(&mut c, shell);
    // The local Desktop is unaffected and may do all of it.
    assert!(d.call("list_dir", json!({ "path": cwd })).is_ok());
    ring.quit();
}

#[track_caller]
fn refused_attach(c: &mut Client, t: Uuid) {
    let e = c
        .request(&ClientMsg::TermAttach { terminal: t })
        .unwrap_err();
    assert!(e.starts_with(FORBIDDEN), "{e}");
}

#[test]
fn every_daemon_accepts_new_member_within_seconds() {
    let r = relay();
    let (h1, h2) = (TestHome::new(), TestHome::new());
    let t = tempfile::tempdir().unwrap();
    let (ring, servers) = desktop_with_hosts(&r, t.path(), &[&h1, &h2]);
    let (srv1, srv2) = (&servers[0], &servers[1]);
    let (d2, _, _) = identity(srv2);

    // A phone pairs; both Daemons take its sessions within seconds of the new version.
    let (d1, _, _) = identity(srv1);
    let phone_keys = contract::keys();
    let chain = add_phone(&r, &ring, &phone_keys);
    let paired = Instant::now();
    let phone = Peer::new(&r, &chain, &phone_keys);
    for d in [d1, d2] {
        let mut c = phone.client(&d);
        assert!(c.call("list_claude_projects", json!({})).is_ok());
    }
    assert!(
        paired.elapsed() < Duration::from_secs(5),
        "{:?}",
        paired.elapsed()
    );
    ring.quit();
}

#[test]
fn desktop_role_session_is_desktop() {
    let s = setup();
    let desk = Peer::new(&s.r, &s.ring.chain, &s.desk2);
    let mut c = desk.client(&s.daemon);
    let cwd = s.h.project("p").to_string_lossy().into_owned();
    assert!(c.call("list_dir", json!({ "path": cwd })).is_ok());
}

#[test]
fn daemon_role_session_is_a_peer() {
    let mut s = setup();
    let other = contract::keys();
    let next = s.ring.add(&other, RingRole::Daemon);
    let (c, _) = contract::connect(&s.r.target(), &s.ring.chain, s.ring.desk.clone());
    c.publish_roster(&next).ok();
    let peer = Peer::new(&s.r, &s.ring.chain, &other);
    // A Daemon takes another Daemon's session (ADR-0012) and serves it as a Peer: its
    // hello must list `agent.peer`, and it is sent no `terminals`.
    let (mut c, session) = peer_client(&peer.sessions, &s.daemon, &["agent.peer"]);
    assert_eq!(session.role(), RingRole::Daemon);
    let e = c
        .request(&ClientMsg::PeerOp {
            caller: None,
            write: None,
            op: ottiri_protocol::agent_control::AgentOp::Whoami,
        })
        .unwrap_err();
    // The user on another Host (`caller: null`) acts here only through listings.
    assert!(e.starts_with("person_only: "), "{e}");
    // Without `agent.peer` (a Daemon that does not speak the Peer protocol): refused and
    // closed, inside the encryption.
    let (mut c, session) = peer_client(&peer.sessions, &s.daemon, &["call", "term"]);
    let m = c.expect_msg("error", |m| matches!(m, ServerMsg::Error { .. }));
    assert!(
        matches!(&m, ServerMsg::Error { code, .. } if code == "needs_update"),
        "{m:?}"
    );
    c.expect_eof();
    assert!(session.wait_closed(Duration::from_secs(10)));
    assert!(!session.is_killed());
}

#[test]
fn unknown_noise_key_dropped() {
    // A member that answers the handshake with another Noise key than the Roster's: the
    // Daemon finds no member by that key and stays silent.
    let mut s = setup();
    let real = contract::keys();
    let (sign_seed, _) = real.seeds();
    let liar = Arc::new(DeviceKeys::from_seeds(&sign_seed, &[42; 32]));
    let next = s.ring.add(&real, RingRole::Mobile);
    let (c, _) = contract::connect(&s.r.target(), &s.ring.chain, s.ring.desk.clone());
    c.publish_roster(&next).unwrap();
    let peer = Peer::new(&s.r, &s.ring.chain, &liar);
    let base = settled(&s.srv);
    let t0 = Instant::now();
    assert_eq!(
        peer.sessions.open(&s.daemon).err(),
        Some(SessionError::Timeout)
    );
    assert!(t0.elapsed() >= Duration::from_secs(4));
    assert_eq!(s.srv.connections(), base);
}

fn wait_connections(srv: &ServerHandle, n: usize, within: Duration) {
    let deadline = Instant::now() + within;
    while srv.connections() != n {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {n} connections (have {})",
            srv.connections()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The Ring's head as the Relay sends it to the Daemon, whatever the Relay itself holds.
fn push_head(s: &Setup) {
    let frame = RelayFrame::Roster {
        roster: s.ring.chain.head().token().to_string(),
    };
    assert!(s
        .r
        .inject(s.ring.chain.ring_id(), &s.daemon, &frame.encode()));
}

#[test]
fn removal_cuts_live_session() {
    // The Relay keeps the old head (it withholds its answer to the new version, for longer
    // than the test runs) and keeps routing; the Daemon is sent the removal and cuts the
    // session at once, with its Relay connection untouched.
    let mut s = setup_with(|c| {
        fast(c);
        c.ring_timeouts.request = Duration::from_secs(30);
    });
    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    let base = settled(&s.srv);
    let mut c = phone.client(&s.daemon);
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    assert_eq!(s.srv.connections(), base + 1);
    s.r.ignore_roster_puts(true);
    let mkey = s.mobile.sign_key();
    s.ring.remove(&mkey);
    let t0 = Instant::now();
    push_head(&s);
    wait_connections(&s.srv, base, Duration::from_secs(3));
    assert!(t0.elapsed() < Duration::from_secs(3));
    // The Relay still has the old head and still routes to the phone; the Daemon refuses it.
    let id = s.ring.chain.ring_id().clone();
    assert_eq!(s.r.head_version(&id), Some(3));
    assert!(online(&s.r, &id, &s.mobile.sign_key()));
    assert!(phone.sessions.open(&s.daemon).is_err());
}

#[test]
fn removal_rules_even_when_it_cannot_be_saved() {
    // The roster file cannot be written and the Relay withholds its answers: the removal
    // still disconnects the phone at once, and a fresh handshake from it is refused.
    let mut s = setup_with(|c| {
        fast(c);
        c.ring_timeouts.request = Duration::from_secs(30);
    });
    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    let base = settled(&s.srv);
    let mut c = phone.client(&s.daemon);
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    s.r.ignore_roster_puts(true);
    let roster = s.h.paths().ring_dir.join("roster.json");
    std::fs::remove_file(&roster).unwrap();
    std::fs::create_dir(&roster).unwrap();
    let mkey = s.mobile.sign_key();
    s.ring.remove(&mkey);
    let t0 = Instant::now();
    push_head(&s);
    wait_connections(&s.srv, base, Duration::from_secs(3));
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert!(phone.sessions.open(&s.daemon).is_err());
}

#[test]
fn an_orderly_close_delivers_every_byte_first() {
    // A Desktop sends a lot, then its last request, then closes the session at once: the
    // bridge into the Daemon is still busy with the bulk when the close arrives, and the
    // last request must still be served.
    let s = setup();
    let mut d = Client::in_process(&s.srv, Role::Desktop);
    let term = Uuid::new_v4();
    d.open(term, sh_spec(&s.h.project("p")));
    let peer = Peer::new(&s.r, &s.ring.chain, &s.desk2);
    let stream = peer.sessions.open(&s.daemon).unwrap();
    let mut c = Client::from_io(stream.try_clone(), stream.try_clone());
    c.hello(range(1, 1));
    // Frames of a kind the Daemon skips: about 2 MiB of bulk.
    let mut bulk = Vec::new();
    let payload = vec![0u8; 256 * 1024];
    for _ in 0..8 {
        bulk.extend_from_slice(&((payload.len() + 1) as u32).to_be_bytes());
        bulk.push(9);
        bulk.extend_from_slice(&payload);
    }
    c.send_raw(&bulk);
    c.send(&ClientMsg::TermClose { terminal: term }, None);
    stream.close("done");
    // The last request reached the Daemon: the Terminal ended.
    d.expect_msg("the terminal's exit", |m| {
        matches!(m, ottiri_protocol::msg::ServerMsg::TermExit { terminal, .. } if *terminal == term)
    });
}

#[test]
fn presence_drop_ends_session() {
    let s = setup();
    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    let base = settled(&s.srv);
    let mut c = phone.client(&s.daemon);
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    assert_eq!(s.srv.connections(), base + 1);
    // The phone vanishes from the Relay without a word.
    phone.connector.abandon();
    wait_connections(&s.srv, base, T);
}

#[test]
fn relay_reconnect_ends_sessions() {
    let s = setup();
    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    let base = settled(&s.srv);
    let mut c = phone.client(&s.daemon);
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    // The Daemon's Relay socket drops; it reconnects, and the session is gone.
    assert!(s.r.kick(s.ring.chain.ring_id(), &s.daemon, 1011));
    wait_connections(&s.srv, base, T);
    let id = s.ring.chain.ring_id().clone();
    wait_until("the daemon is back", T, || online(&s.r, &id, &s.daemon));
    // A new session works.
    let mut c = phone.client(&s.daemon);
    assert!(c.call("list_claude_projects", json!({})).is_ok());
}

#[test]
fn tampering_relay_end_to_end() {
    let s = setup();
    // A Terminal the local Desktop runs.
    let mut d = Client::in_process(&s.srv, Role::Desktop);
    let term = Uuid::new_v4();
    d.open(term, sh_spec(&s.h.project("p")));
    let base = settled(&s.srv);
    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    s.r.record_payloads(true);
    let mut c = phone.client(&s.daemon);
    let marker = "TAMPER-MARKER-77a1";
    let _ = c.call("list_claude_projects", json!({ "marker": marker }));
    // The Relay saw only ciphertext.
    for p in s.r.recorded_payloads() {
        assert!(!p.windows(marker.len()).any(|w| w == marker.as_bytes()));
    }
    // It flips a bit in the phone's next message: the session dies, nothing reaches the
    // Daemon, and the Terminal runs on.
    s.r.tamper(
        s.ring.chain.ring_id(),
        &s.daemon,
        Some(Box::new(|_, mut p: Vec<u8>| {
            if Header::parse(&p).is_ok_and(|(h, _)| h.kind == Kind::Data) {
                let last = p.len() - 1;
                p[last] ^= 1;
            }
            Verdict::Deliver(vec![p])
        })),
    );
    c.send(&ClientMsg::TermClose { terminal: term }, Some(77));
    wait_connections(&s.srv, base, T);
    s.r.tamper(s.ring.chain.ring_id(), &s.daemon, None);
    let list = d.terminals_where(|l| l.iter().any(|t| t.terminal == term));
    assert!(
        list.iter()
            .any(|t| t.terminal == term && t.exit_code.is_none()),
        "{list:?}"
    );
    d.attach(term);
    d.marker(term, "still-here");
}

// ---- Roster management -------------------------------------------------------------------

/// Acceptance (a): the Desktop removes a paired phone, and every Daemon cuts it within
/// seconds through the Relay alone. The phone stops, and can neither log in nor open a session again.
#[test]
fn removing_a_phone_cuts_it_on_every_daemon_within_seconds() {
    let r = relay();
    let (h1, h2) = (TestHome::new(), TestHome::new());
    let t = tempfile::tempdir().unwrap();
    let (ring, servers) = desktop_with_hosts(&r, t.path(), &[&h1, &h2]);
    let (srv1, srv2) = (&servers[0], &servers[1]);
    let ((d1, _, _), (d2, _, _)) = (identity(srv1), identity(srv2));
    let phone_keys = contract::keys();
    let chain = add_phone(&r, &ring, &phone_keys);
    let phone = Peer::new(&r, &chain, &phone_keys);
    let (base1, base2) = (settled(srv1), settled(srv2));
    let mut c1 = phone.client(&d1);
    let mut c2 = phone.client(&d2);
    assert!(c1.call("list_claude_projects", json!({})).is_ok());
    assert!(c2.call("list_claude_projects", json!({})).is_ok());
    assert_eq!(
        (srv1.connections(), srv2.connections()),
        (base1 + 1, base2 + 1)
    );

    let t0 = Instant::now();
    let c = ring.remove_member(&phone_keys.sign_key()).unwrap();
    assert!(c.head().member(&phone_keys.sign_key()).is_none());
    wait_connections(srv1, base1, Duration::from_secs(5));
    wait_connections(srv2, base2, Duration::from_secs(5));
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());

    wait_until("the phone stops", T, || {
        matches!(
            phone.connector.state(),
            LinkState::Stopped { error: Some(_) }
        )
    });
    match contract::try_connect(&r.target(), &chain, phone_keys.clone()) {
        Err(RingError::Relay { code, .. }) => assert_eq!(code, ErrorCode::NotMember),
        Err(e) => panic!("expected not_member, got {e}"),
        Ok(_) => panic!("the removed phone logged in"),
    }
    assert!(phone.sessions.open(&d1).is_err());
    assert!(phone.sessions.open(&d2).is_err());
    assert!(ring
        .view()
        .members
        .iter()
        .all(|m| m.sign_key != phone_keys.sign_key()));
    ring.quit();
}

fn env_frame(from: &SignKey, payload: &[u8]) -> String {
    json!({"t": "env", "from": from, "payload": b64::encode(payload)}).to_string()
}

/// Acceptance (b): a version a Host signed (adding an intruder's Computer) is refused by the
/// Relay, and by the Hosts and the Desktop when a Relay sends it anyway; the intruder it names
/// gets no session. Only a Desktop or a Mobile adds devices.
#[test]
fn host_signed_roster_is_refused_by_every_device() {
    let r = relay();
    let h = TestHome::new();
    let t = tempfile::tempdir().unwrap();
    let (ring, mut servers) = desktop_with_hosts(&r, t.path(), &[&h]);
    let srv = servers.pop().unwrap();
    let (daemon, _, _) = identity(&srv);
    let phone_keys = contract::keys();
    add_phone(&r, &ring, &phone_keys);
    // A Host of this Ring that turned against it.
    let rogue = contract::keys();
    let chain = add_device(&r, &ring, RingRole::Daemon, &rogue);
    let rid = chain.ring_id().clone();
    let version = chain.head().version();
    let me = ring
        .view()
        .members
        .iter()
        .find(|m| m.this_app)
        .unwrap()
        .sign_key;
    let intruder = contract::keys();
    let its_host = contract::keys();
    let device = [
        ("intruder", RingRole::Desktop, &*intruder),
        ("its host", RingRole::Daemon, &*its_host),
    ];
    let forged = testing::enroll_unchecked(chain.head(), &rogue, contract::now(), &device);

    // The Relay refuses the Host's upload.
    {
        let mut raw = contract::RawConn::login(&r.target(), &chain, &*rogue);
        raw.send(
            &ClientFrame::RosterPut {
                id: 1,
                roster: forged.token().to_string(),
            }
            .encode(),
        )
        .unwrap();
        let e = raw.error(contract::WAIT).expect("an error");
        assert_eq!(
            (e.0, e.1, e.2.as_deref()),
            (ErrorCode::RosterInvalid, Some(1), Some("invalid"))
        );
    }
    assert_eq!(r.head_version(&rid), Some(version));

    // A live phone session.
    let phone = Peer::new(&r, &chain, &phone_keys);
    let base = settled(&srv);
    let mut c = phone.client(&daemon);
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    let daemon_version = || identity(&srv).2["ring"]["version"].as_u64();
    assert_eq!(daemon_version(), Some(version));

    // A Relay sends the forged version anyway, to the Daemon and to the Desktop.
    let frame = RelayFrame::Roster {
        roster: forged.token().to_string(),
    }
    .encode();
    assert!(r.inject(&rid, &daemon, &frame));
    assert!(r.inject(&rid, &me, &frame));
    // Markers behind it on the same sockets, so the checks below come after it was handled:
    // the session's next call (Daemon) and a presence frame (Desktop).
    assert!(c.call("list_claude_projects", json!({})).is_ok());
    let marker = json!({
        "t": "presence", "signKey": daemon, "online": false,
        "lastSeen": 1, "lastReason": "marker-22",
    })
    .to_string();
    assert!(r.inject(&rid, &me, &marker));
    wait_until("the desktop handled the marker", T, || {
        ring.view()
            .members
            .iter()
            .filter(|m| m.daemon_key == Some(daemon))
            .filter_map(|m| m.daemon_presence.as_ref())
            .any(|p| p.reason.as_deref() == Some("marker-22"))
    });
    assert_eq!(daemon_version(), Some(version));
    let v = ring.view();
    assert_eq!(v.version, Some(version));
    assert!(v.members.iter().any(|m| m.this_app));
    assert!(v.members.iter().all(|m| m.sign_key != intruder.sign_key()));
    assert_eq!(ring.chain().unwrap().head().version(), version);

    // The intruder's handshake, injected straight to the Daemon (no client of its own would
    // send it): no session, and no answer. The test Relay records every envelope the Daemon
    // sends, before it refuses one to a non-member. The phone's own handshake, injected the
    // same way right after, is the marker: the Daemon handles its envelopes in order, so once
    // it answered the phone it had handled the intruder's.
    let dm = chain.head().member(&daemon).unwrap().clone();
    r.record_payloads(true);
    let (ii, hs1) = Initiator::start(&intruder, &rid, &dm, contract::now_ms()).unwrap();
    assert!(r.inject(&rid, &daemon, &env_frame(&intruder.sign_key(), &hs1)));
    let (pi, hs1) = Initiator::start(&phone_keys, &rid, &dm, contract::now_ms() + 60_000).unwrap();
    assert!(r.inject(&rid, &daemon, &env_frame(&phone_keys.sign_key(), &hs1)));
    let answered = |sid| {
        r.recorded_attempts().iter().any(|(from, _, p)| {
            *from == daemon
                && Header::parse(p).is_ok_and(|(h, _)| h.kind == Kind::Hs2 && h.sid == sid)
        })
    };
    wait_until("the daemon answers the phone", T, || answered(pi.sid()));
    let attempts = r.recorded_attempts();
    assert!(
        attempts.iter().all(|(_, to, _)| *to != intruder.sign_key()),
        "the daemon answered the intruder"
    );
    assert!(!answered(ii.sid()));
    // No session for the intruder (the phone's new handshake replaces its old session).
    assert!(srv.connections() <= base + 1);
    ring.quit();
}

/// The Terminal View through the Relay bridge: the attach `res` carries the size and the
/// replay follows; output is paced; the phone's resize is recorded until it types, and then
/// it is told the size it took.
#[test]
fn mobile_terminal_view_over_relay() {
    let s = setup();
    let project = s.h.project("p");
    std::fs::write(
        project.join("agent.sh"),
        "trap 'echo \"size $(stty size)\"' WINCH\necho ready\n\
         while :; do echo tick; sleep 0.02; done\n",
    )
    .unwrap();
    let fake = Fake::in_dir(&project);
    let _reaper = FakeReaper(fake.pids_log.clone());
    let mut d = Client::in_process(&s.srv, Role::Desktop);
    let term = Uuid::new_v4();
    d.open(term, claude_spec(&project, None));
    d.resize(term, 100, 30);
    d.attach(term);
    d.output_until(term, "ready");
    d.drain_for(Duration::from_millis(400));
    d.skip_output(term);

    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    let mut c = phone.client(&s.daemon);
    let attached = Instant::now();
    assert_eq!(
        c.request(&ClientMsg::TermAttach { terminal: term }),
        Ok(json!({ "exitCode": null, "cols": 100, "rows": 30 }))
    );
    c.output_until(term, "tick");
    // Idle: about one frame per second.
    c.drain_for(Duration::from_millis(2500).saturating_sub(attached.elapsed()));
    let frames = c
        .log
        .iter()
        .filter(|e| matches!(e, Ev::Out(t, _) if *t == term))
        .count();
    assert!((2..=4).contains(&frames), "{frames} frames in 2.5 s");
    // Viewing never resizes; typing claims the recorded size.
    c.resize(term, 40, 20);
    assert!(d
        .try_output_until(term, b"size ", Duration::from_millis(500))
        .is_none());
    c.input(term, "\r");
    d.output_until(term, "size 20 40");
    c.expect_msg(
        "term.size",
        |m| matches!(m, ServerMsg::TermSize { terminal, cols: 40, rows: 20 } if *terminal == term),
    );
}

/// A Desktop through the Relay bridge is paced too (every write there is a message the Relay
/// counts): about two output frames per second idle, many more right after it typed.
#[test]
fn desktop_output_over_relay_is_paced() {
    let s = setup();
    let project = s.h.project("p");
    std::fs::write(
        project.join("agent.sh"),
        "echo ready\nwhile :; do echo tick; sleep 0.02; done\n",
    )
    .unwrap();
    let fake = Fake::in_dir(&project);
    let _reaper = FakeReaper(fake.pids_log.clone());
    let mut d = Client::in_process(&s.srv, Role::Desktop);
    let term = Uuid::new_v4();
    d.open(term, claude_spec(&project, None));
    d.attach(term);
    d.output_until(term, "ready");

    let desk = Peer::new(&s.r, &s.ring.chain, &s.desk2);
    let mut c = desk.client(&s.daemon);
    c.attach(term);
    c.output_until(term, "tick");
    let frames = |c: &Client| {
        c.log
            .iter()
            .filter(|e| matches!(e, Ev::Out(t, _) if *t == term))
            .count()
    };
    let c0 = frames(&c);
    c.drain_for(Duration::from_millis(2500));
    let idle = frames(&c) - c0;
    // Unpaced, a write every 20 ms is over a hundred frames.
    assert!((3..=8).contains(&idle), "{idle} frames in 2.5 s");
    // Typing: output comes at the burst interval.
    c.input(term, "x");
    let c1 = frames(&c);
    c.drain_for(Duration::from_millis(1000));
    let burst = frames(&c) - c1;
    assert!(burst >= 8, "{burst} frames in 1 s after input");
}

/// A Permission Prompt through the Relay bridge: the phone is told the prompt in its list and
/// answers it; the key reaches the agent.
#[test]
fn mobile_answers_prompt_over_relay() {
    use ottiri_protocol::msg::OpenSpec;
    let s = setup();
    let project = s.h.project("p");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/prompts/codex-exec-100x30.raw");
    std::fs::write(
        project.join("agent.sh"),
        format!(
            "exec 3<&0\nstty -icanon -echo min 1 time 0\ncat '{}'\n\
             printf '\\033]9;Approval requested\\007'\n\
             while :; do k=$(dd bs=1 count=1 <&3 2>/dev/null | od -An -tx1 | tr -d ' \\n')\n\
             [ -n \"$k\" ] || exit 0; echo \"$k\" >> keys.log; done\n",
            fixture.display()
        ),
    )
    .unwrap();
    let fake = Fake::in_dir(&project);
    let _reaper = FakeReaper(fake.pids_log.clone());
    let mut d = Client::in_process(&s.srv, Role::Desktop);
    let term = Uuid::new_v4();
    d.request(&ClientMsg::TermOpen {
        spec: OpenSpec {
            terminal: term,
            launch: ottiri_core::launch::LaunchSpec {
                agent: Some("codex".into()),
                ..claude_spec(&project, None)
            },
            cols: 100,
            rows: 30,
            meta: Default::default(),
            first_message: None,
            adopt_existing: false,
        },
    })
    .unwrap();

    let phone = Peer::new(&s.r, &s.ring.chain, &s.mobile);
    let session = phone.sessions.open(&s.daemon).expect("session opens");
    let mut c = Client::from_io(session.try_clone(), session);
    // The list after `hello` may carry the prompt already.
    let (_, first) = c.hello(range(1, 1));
    let has = |l: &[ottiri_protocol::msg::TerminalInfo]| {
        l.iter()
            .find(|i| i.terminal == term)
            .and_then(|i| i.permission_prompt.clone())
    };
    let p = match has(&first) {
        Some(p) => p,
        None => has(&c.terminals_where(|l| has(l).is_some())).unwrap(),
    };
    assert_eq!(p.options[0].label, "Yes, proceed");
    assert_eq!(
        c.request(&ClientMsg::TermAnswer {
            terminal: term,
            prompt: p.id,
            option: 0,
        }),
        Ok(Value::Null)
    );
    wait_until("the key", T, || {
        std::fs::read_to_string(project.join("keys.log")).unwrap_or_default() == "31\n"
    });
    c.terminals_where(|l| {
        l.iter()
            .any(|i| i.terminal == term && i.permission_prompt.is_none())
    });
}
