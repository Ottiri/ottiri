//! The Host as a Ring member: `ring.identity`, its Relay connection (presence, reconnect,
//! goodbyes) and what it keeps on disk, against the in-process test Relay.

mod common;

use common::ring::*;
use common::*;
use ottiri_host::server::{ExitReason, Role, Server, ServerHandle, StartError};
use ottiri_protocol::msg::ClientMsg;
use ottiri_protocol::ring::relay::contract;
use ottiri_protocol::ring::relay::test_relay::TestRelay;
use ottiri_protocol::ring::relay::wire::MemberPresence;
use ottiri_protocol::ring::{Role as RingRole, SignKey};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::time::Duration;

fn desktop(srv: &ServerHandle) -> Client {
    Client::in_process(srv, Role::Desktop)
}

fn whoami(c: &mut Client) -> Value {
    c.request(&ClientMsg::RingIdentity).expect("ring.identity")
}

fn mode(p: &std::path::Path) -> u32 {
    fs::metadata(p).unwrap().mode() & 0o777
}

/// A Host that is a member of a Ring but not started yet.
fn member(r: &TestRelay) -> (TestHome, Ring, SignKey) {
    let h = TestHome::new();
    let (ring, key) = make_member(r, &h);
    (h, ring, key)
}

fn make_member(r: &TestRelay, h: &TestHome) -> (Ring, SignKey) {
    let host = host_keys(h);
    let ring = Ring::new(&r.url(), &host);
    join(h, &ring.chain);
    (ring, host.sign_key())
}

fn presence(r: &TestRelay, ring: &Ring, key: &SignKey) -> Option<MemberPresence> {
    r.presence(ring.chain.ring_id(), key)
        .map(|p| MemberPresence::from(&p))
}

fn wait_presence(
    r: &TestRelay,
    ring: &Ring,
    key: &SignKey,
    pred: impl Fn(&MemberPresence) -> bool,
) {
    wait_until("the presence", T, || {
        presence(r, ring, key).is_some_and(|p| pred(&p))
    });
}

fn is_online(m: &MemberPresence) -> bool {
    matches!(m, MemberPresence::Online { .. })
}

fn closed_with(reason: &'static str) -> impl Fn(&MemberPresence) -> bool {
    move |m| matches!(m, MemberPresence::Closed { reason: r, .. } if r == reason)
}

#[test]
fn identity_is_stable_and_private() {
    let h = TestHome::new();
    let dir = h.paths().ring_dir;
    {
        let srv = start(&h, fast);
        let mut c = desktop(&srv);
        let a = whoami(&mut c);
        assert_eq!(a, whoami(&mut c));
        assert!(a["ring"].is_null());
        let name = a["name"].as_str().unwrap();
        assert!(!name.is_empty() && name.len() <= 64);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("keys.json")), 0o600);
        // A broader mode found later is tightened, and the keys stay the same.
        fs::set_permissions(dir.join("keys.json"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        srv.shutdown();
        let srv = start(&h, fast);
        let mut c = desktop(&srv);
        assert_eq!(whoami(&mut c)["signKey"], a["signKey"]);
        assert_eq!(mode(&dir.join("keys.json")), 0o600);
        assert_eq!(mode(&dir), 0o700);
        srv.shutdown();
    }
    // A keys file that is a symlink is refused, never followed or replaced.
    let real = h.root().join("elsewhere.json");
    fs::rename(dir.join("keys.json"), &real).unwrap();
    std::os::unix::fs::symlink(&real, dir.join("keys.json")).unwrap();
    let srv = start(&h, fast);
    let mut c = desktop(&srv);
    let e = c.request(&ClientMsg::RingIdentity).unwrap_err();
    assert!(e.contains("symlink"), "{e}");
    assert!(fs::symlink_metadata(dir.join("keys.json"))
        .unwrap()
        .file_type()
        .is_symlink());
    // A ring dir that is a symlink is refused too.
    srv.shutdown();
    let h2 = TestHome::new();
    let other = h2.root().join("other");
    fs::create_dir(&other).unwrap();
    fs::create_dir_all(h2.paths().ring_dir.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&other, h2.paths().ring_dir).unwrap();
    // The protected counterpart now checks this directory before the server starts,
    // rather than deferring its rejection until the first identity request.
    match Server::start(config(&h2)) {
        Err(StartError::Io(_)) => {}
        Err(e) => panic!("unsafe Ring directory should fail private startup: {e}"),
        Ok(srv) => {
            srv.shutdown();
            panic!("server followed an unsafe Ring directory");
        }
    }
    assert!(fs::symlink_metadata(h2.paths().ring_dir)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::read_dir(&other).unwrap().count(),
        0,
        "nothing written there"
    );
}

#[test]
fn mobile_cannot_ask_for_the_ring_identity() {
    let h = TestHome::new();
    let srv = start(&h, fast);
    // Private startup may create Ring state before any client request. Mobile denial
    // must preserve that state, not assume its directory was never initialized.
    let dir = h.paths().ring_dir;
    let contents = || {
        let mut names = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let before = contents();
    let keys_before = fs::read(dir.join("keys.json")).ok();
    let mut m = Client::in_process(&srv, Role::Mobile);
    let e = m.request(&ClientMsg::RingIdentity).unwrap_err();
    assert!(e.starts_with("forbidden for mobile"), "{e}");
    assert_eq!(contents(), before, "forbidden requests created Ring state");
    assert!(
        fs::read(dir.join("keys.json")).ok() == keys_before,
        "forbidden requests changed retained keys"
    );
    assert!(!dir.join("roster.json").exists(), "no membership granted");
    assert_eq!(mode(&dir), 0o700);
}

#[test]
fn a_member_connects_and_keeps_every_version() {
    let r = relay();
    let (h, mut ring, key) = member(&r);
    let srv = start(&h, fast);
    wait_presence(&r, &ring, &key, is_online);
    let mut c = desktop(&srv);
    // The Relay can show the Host online before the Host records its own state.
    wait_until("the Host's own state", T, || {
        let mut c = desktop(&srv);
        whoami(&mut c)["ring"]["state"] == "connected"
    });
    let i = whoami(&mut c);
    assert_eq!(i["ring"]["ringId"], ring.chain.ring_id().as_str());
    assert_eq!(i["ring"]["version"], 1);
    assert_eq!(i["ring"]["relayUrl"], r.url());
    // Versions published while it is connected are kept, all of them.
    for _ in 0..2 {
        ring.add(&contract::keys(), RingRole::Desktop);
        ring.publish(&r);
    }
    wait_until("three versions stored", T, || stored_versions(&h) == 3);
    assert_eq!(mode(&h.paths().ring_dir.join("roster.json")), 0o600);
    srv.shutdown();
    // It catches up on several published while it was away, and stores the whole chain.
    for _ in 0..3 {
        ring.add(&contract::keys(), RingRole::Desktop);
        ring.publish(&r);
    }
    let srv = start(&h, fast);
    wait_until("six versions stored", T, || stored_versions(&h) == 6);
    assert_eq!(whoami(&mut desktop(&srv))["ring"]["version"], 6);
    srv.shutdown();
    // And from disk again.
    let srv = start(&h, fast);
    wait_presence(&r, &ring, &key, is_online);
    assert_eq!(whoami(&mut desktop(&srv))["ring"]["version"], 6);
}

#[test]
fn shutdown_says_bye_quit() {
    let r = relay();
    let (h, ring, key) = member(&r);
    let srv = start(&h, fast);
    wait_presence(&r, &ring, &key, is_online);
    assert_eq!(srv.shutdown(), ExitReason::Shutdown);
    // The goodbye is over when the Host has exited.
    assert!(closed_with("quit")(&presence(&r, &ring, &key).unwrap()));
}

#[test]
fn idle_exit_says_bye_idle() {
    let r = relay();
    let (h, ring, key) = member(&r);
    // The Relay connection does not keep the Host from going idle.
    let srv = start(&h, |c| {
        fast(c);
        c.idle_timeout = Some(Duration::from_millis(600));
    });
    wait_presence(&r, &ring, &key, is_online);
    assert_eq!(srv.wait_timeout(T), Some(ExitReason::Idle));
    wait_presence(&r, &ring, &key, closed_with("idle"));
}

#[test]
fn reconnects_after_relay_drops_it() {
    let r = relay();
    let (h, ring, key) = member(&r);
    let srv = start(&h, fast);
    wait_presence(&r, &ring, &key, is_online);
    // The Desktop's view of the Relay's presence pushes: each drop and reconnect shows up
    // as an event, however short the gap (sampling the record can miss it).
    let (_desk, rec) = contract::connect(&r.target(), &ring.chain, ring.desk.clone());
    let count = |want: fn(&MemberPresence) -> bool| {
        rec.events()
            .iter()
            .filter(|e| {
                matches!(e, contract::Event::Presence { key: k, presence }
                    if *k == key && want(presence))
            })
            .count()
    };
    for n in 1..=3 {
        assert!(r.kick(ring.chain.ring_id(), &key, 1011));
        wait_until("dropped and back", T, || {
            count(|m| matches!(m, MemberPresence::Unreachable { .. })) >= n && count(is_online) >= n
        });
    }
    srv.shutdown();
}

#[test]
fn crash_shows_unreachable() {
    let r = relay();
    let h = TestHome::new();
    ServeProc::once(&h);
    let (ring, key) = make_member(&r, &h);
    let mut p = ServeProc::start(&h, &[]);
    wait_presence(&r, &ring, &key, is_online);
    unsafe { libc::kill(p.pid(), libc::SIGKILL) };
    assert!(p.wait_exit(T).is_some());
    wait_presence(&r, &ring, &key, |m| {
        matches!(m, MemberPresence::Unreachable { .. })
    });
}
