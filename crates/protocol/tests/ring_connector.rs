//! The Connector against the in-process test Relay: reconnect with backoff, goodbye, removal,
//! quota refusals, and fenced attempts.

use ottiri_protocol::ring::entitlement::{sign_entitlement, GatewayKeys, Tier};
use ottiri_protocol::ring::relay::contract::{
    config, connect, fake_entitlement, keys, now, TestRing, QUIET, WAIT,
};
use ottiri_protocol::ring::relay::test_relay::{
    Fault, GetFault, TestRelay, TestRelayOptions, TrickleProxy,
};
use ottiri_protocol::ring::relay::wire::{ByeReason, ErrorCode, MemberPresence};
use ottiri_protocol::ring::relay::{
    Check, Connector, ConnectorConfig, ConnectorEvents, LinkState, RingTimeouts,
};
use ottiri_protocol::ring::{testing, DeviceKeys, RingError, RingId, RosterChain, SignKey, Signer};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
enum Ev {
    State(LinkState),
    Chain(u64),
    Entitlement(Option<String>),
    Error(ErrorCode, Option<SignKey>),
    Accepted,
    Removed,
}

#[derive(Default)]
struct Rec {
    ev: Mutex<Vec<Ev>>,
    cv: Condvar,
}

impl Rec {
    fn new() -> Arc<Rec> {
        Arc::new(Rec::default())
    }

    fn all(&self) -> Vec<Ev> {
        self.ev.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.ev.lock().unwrap().clear();
    }

    /// Waits for an event matching `pred`, seen or arriving within `t`.
    fn wait(&self, t: Duration, pred: impl Fn(&Ev) -> bool) -> Option<Ev> {
        let deadline = Instant::now() + t;
        let mut ev = self.ev.lock().unwrap();
        loop {
            if let Some(e) = ev.iter().find(|e| pred(e)) {
                return Some(e.clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            ev = self.cv.wait_timeout(ev, left).unwrap().0;
        }
    }

    fn connected(&self) -> bool {
        self.wait(WAIT, |e| {
            matches!(e, Ev::State(LinkState::Connected { .. }))
        })
        .is_some()
    }
}

impl ConnectorEvents for Rec {
    fn state(&self, s: &LinkState) {
        self.ev.lock().unwrap().push(Ev::State(s.clone()));
        self.cv.notify_all();
    }
    fn roster(&self, c: &RosterChain) {
        self.ev.lock().unwrap().push(Ev::Chain(c.head().version()));
        self.cv.notify_all();
    }
    fn entitlement(&self, token: Option<&str>) {
        self.ev
            .lock()
            .unwrap()
            .push(Ev::Entitlement(token.map(str::to_string)));
        self.cv.notify_all();
    }
    fn error(&self, code: &ErrorCode, to: Option<SignKey>) {
        self.ev.lock().unwrap().push(Ev::Error(code.clone(), to));
        self.cv.notify_all();
    }
    fn removed(&self) {
        self.ev.lock().unwrap().push(Ev::Removed);
        self.cv.notify_all();
    }
    fn accepted(&self) {
        self.ev.lock().unwrap().push(Ev::Accepted);
        self.cv.notify_all();
    }
}

/// A Relay behind a `TrickleProxy`: the trickle alone takes about half a second up to the
/// challenge, so the 500 ms auth deadline of `relay()` would race it; this one keeps the
/// default 10 s.
fn slow_relay() -> TestRelay {
    TestRelay::start()
}

fn relay() -> TestRelay {
    TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        ..TestRelayOptions::default()
    })
}

fn timeouts() -> RingTimeouts {
    RingTimeouts {
        connect: Duration::from_secs(5),
        ping_interval: Duration::from_millis(300),
        dead_after: Duration::from_secs(3),
        request: Duration::from_secs(2),
        bye: Duration::from_millis(800),
    }
}

fn cfg(r: &TestRelay, chain: &RosterChain, who: Arc<dyn Signer>) -> ConnectorConfig {
    let mut c = ConnectorConfig::new(config(&r.target(), chain, who));
    c.client.timeouts = timeouts();
    c.backoff_unit = Duration::from_millis(50);
    c.stable_after = Duration::from_secs(30);
    c
}

fn start(c: ConnectorConfig) -> (Connector, Arc<Rec>) {
    let rec = Rec::new();
    (Connector::start(c, rec.clone()).unwrap(), rec)
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn online(r: &TestRelay, ring: &TestRing, key: &SignKey) -> bool {
    r.presence(&ring.ring_id(), key).is_some_and(|p| p.online)
}

#[test]
fn reconnects_after_kick_with_backoff() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let key = ring.daemon.sign_key();
    let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(rec.connected());
    assert_eq!(r.head_version(&ring.ring_id()), Some(2), "chain staged");

    for (n, wait) in [(1, 50u64), (2, 100)] {
        rec.clear();
        assert!(r.kick(&ring.ring_id(), &key, 1011));
        let w = rec
            .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Waiting { .. })))
            .expect("waiting after the kick");
        match w {
            Ev::State(LinkState::Waiting { retry_in, .. }) => {
                assert_eq!(retry_in, Duration::from_millis(wait), "kick {n}")
            }
            other => panic!("{other:?}"),
        }
        assert!(rec.connected(), "reconnected after kick {n}");
        wait_until("online again", || online(&r, &ring, &key));
    }
    c.stop(ByeReason::quit());
}

#[test]
fn stable_connection_resets_backoff() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let key = ring.daemon.sign_key();
    let mut cc = cfg(&r, &ring.chain, ring.daemon.clone());
    cc.stable_after = Duration::ZERO;
    let (c, rec) = start(cc);
    assert!(rec.connected());
    for _ in 0..3 {
        rec.clear();
        assert!(r.kick(&ring.ring_id(), &key, 1011));
        assert!(rec.connected());
        assert!(
            !rec.all()
                .iter()
                .any(|e| matches!(e, Ev::State(LinkState::Waiting { .. }))),
            "a stable connection retries at once: {:?}",
            rec.all()
        );
        assert!(rec
            .all()
            .iter()
            .any(|e| matches!(e, Ev::State(LinkState::Connecting { attempt: 0 }))));
    }
    c.stop(ByeReason::quit());
}

#[test]
fn stop_says_bye_and_relay_records_reason() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let key = ring.daemon.sign_key();
    for reason in [ByeReason::quit(), ByeReason::idle(), ByeReason::upgrade()] {
        let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
        assert!(rec.connected());
        wait_until("online", || online(&r, &ring, &key));
        c.stop(reason.clone());
        let p = r.presence(&ring.ring_id(), &key).unwrap();
        assert!(!p.online);
        assert_eq!(p.last_reason.as_deref(), Some(reason.as_str()));
        assert_eq!(c.state(), LinkState::Stopped { error: None });
        // Idempotent.
        c.stop(ByeReason::quit());
    }
}

#[test]
fn dropping_without_stop_reports_unreachable() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let key = ring.daemon.sign_key();
    let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(rec.connected());
    c.abandon();
    // No goodbye: the Relay notices the dropped socket on its own, shortly after.
    wait_until("unreachable", || {
        r.presence(&ring.ring_id(), &key)
            .is_some_and(|p| matches!(MemberPresence::from(&p), MemberPresence::Unreachable { .. }))
    });
}

#[test]
fn removed_close_and_not_member_fire_removed_once() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let mobile = ring.mobile.sign_key();
    let removed = |rec: &Rec| {
        rec.all()
            .iter()
            .filter(|e| matches!(e, Ev::Removed))
            .count()
    };
    // Closed as removed while connected.
    let (c, rec) = start(cfg(&r, &ring.chain, ring.mobile.clone()));
    assert!(rec.connected());
    assert_eq!(removed(&rec), 0, "a connected member hears no removal");
    let (desk, _) = connect(&r.target(), &ring.chain, ring.desktop.clone());
    let v3 = ring.remove(&mobile);
    desk.publish_roster(&v3).unwrap();
    assert!(rec.wait(WAIT, |e| matches!(e, Ev::Removed)).is_some());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(removed(&rec), 1, "{:?}", rec.all());
    // The Relay's word only: the owner checks and, still a member after all, kicks: the
    // Connector dials again and is refused again, once more reported.
    rec.clear();
    c.kick();
    assert!(rec.wait(WAIT, |e| matches!(e, Ev::Removed)).is_some());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(removed(&rec), 1, "{:?}", rec.all());
    c.stop(ByeReason::quit());
    // Refused as not a member at connect.
    let (c, rec) = start(cfg(&r, &ring.up_to(2), ring.mobile.clone()));
    assert!(rec.wait(WAIT, |e| matches!(e, Ev::Removed)).is_some());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(removed(&rec), 1, "{:?}", rec.all());
    c.stop(ByeReason::quit());
}

#[test]
fn removed_or_not_member_stops_without_retry() {
    // Stopped and Removed are separate callbacks. Clearing the log between
    // them mistook the expected Removed for a retry on a busy machine.
    let assert_stopped = |rec: &Rec| {
        assert!(rec.wait(WAIT, |e| matches!(e, Ev::Removed)).is_some());
        std::thread::sleep(Duration::from_millis(400));
        let events = rec.all();
        let stopped = events
            .iter()
            .position(|e| matches!(e, Ev::State(LinkState::Stopped { .. })))
            .unwrap();
        assert!(
            matches!(&events[stopped + 1..], [Ev::Removed]),
            "no retry: {events:?}"
        );
    };
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let mobile = ring.mobile.sign_key();
    // Connected, then removed.
    let (c, rec) = start(cfg(&r, &ring.chain, ring.mobile.clone()));
    assert!(rec.connected());
    let (desk, _) = connect(&r.target(), &ring.chain, ring.desktop.clone());
    let v3 = ring.remove(&mobile);
    desk.publish_roster(&v3).unwrap();
    assert!(rec
        .wait(WAIT, |e| matches!(
            e,
            Ev::State(LinkState::Stopped { error: Some(_) })
        ))
        .is_some());
    assert_stopped(&rec);
    c.stop(ByeReason::quit());

    // Removed while away: the Relay's head no longer lists it.
    let (c, rec) = start(cfg(&r, &ring.up_to(2), ring.mobile.clone()));
    let e = rec
        .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Stopped { .. })))
        .unwrap();
    assert!(
        matches!(&e, Ev::State(LinkState::Stopped { error: Some(m) }) if m.contains("not_member")),
        "{e:?}"
    );
    assert_stopped(&rec);
    c.stop(ByeReason::quit());
}

#[test]
fn publish_while_disconnected_is_err() {
    // Nothing listens there.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://127.0.0.1:{}", dead.local_addr().unwrap().port());
    drop(dead);
    let mut ring = TestRing::new(&url);
    let mut cc = ConnectorConfig::new(ottiri_protocol::ring::relay::RingClientConfig::new(
        ring.chain.clone(),
        ring.desktop.clone(),
    ));
    cc.client.timeouts = timeouts();
    cc.backoff_unit = Duration::from_millis(50);
    let (c, rec) = start(cc);
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Waiting { .. })))
        .is_some());
    let v3 = ring.touch();
    assert!(matches!(c.publish(&v3), Err(RingError::Closed(_))));
    assert!(c.members().is_none());
    c.stop(ByeReason::quit());
}

#[test]
fn set_chain_publishes_new_versions_on_the_same_relay() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    ring.touch();
    ring.touch();
    c.set_chain(ring.chain.clone());
    wait_until("published", || r.head_version(&ring.ring_id()) == Some(4));
    c.stop(ByeReason::quit());
}

#[test]
fn chain_is_reported_whole_after_catch_up() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (desk, _) = connect(&r.target(), &ring.chain, ring.desktop.clone());
    for _ in 0..3 {
        let v = ring.touch();
        desk.publish_roster(&v).unwrap();
    }
    // A daemon that only knew version 2 catches up during connect.
    let (c, rec) = start(cfg(&r, &ring.up_to(2), ring.daemon.clone()));
    assert!(rec.wait(WAIT, |e| matches!(e, Ev::Chain(5))).is_some());
    assert_eq!(c.chain(), ring.chain);
    c.stop(ByeReason::quit());
}

#[test]
fn stop_during_authentication_then_reconnect() {
    let r = slow_relay();
    // Every byte from the Relay arrives slowly, so the connect is still authenticating when
    // stop comes.
    let proxy = TrickleProxy::start(r.addr(), 8, Duration::from_millis(15));
    let url = format!("ws://127.0.0.1:{}", proxy.addr().port());
    r.set_origin(&url);
    let ring = TestRing::new(&url);
    let key = ring.daemon.sign_key();
    let mut cc = ConnectorConfig::new(ottiri_protocol::ring::relay::RingClientConfig::new(
        ring.chain.clone(),
        ring.daemon.clone(),
    ));
    cc.client.timeouts = timeouts();
    cc.backoff_unit = Duration::from_millis(50);
    let (old, orec) = start(cc.clone());
    assert!(orec
        .wait(WAIT, |e| matches!(
            e,
            Ev::State(LinkState::Connecting { .. })
        ))
        .is_some());
    std::thread::sleep(Duration::from_millis(100));
    old.stop(ByeReason::quit());
    // Stop returned: the old attempt ended (it may have authenticated and said goodbye).
    assert!(
        !online(&r, &ring, &key),
        "nothing of the old attempt is online"
    );
    orec.clear();

    let (new, nrec) = start(cc);
    assert!(nrec
        .wait(Duration::from_secs(10), |e| matches!(
            e,
            Ev::State(LinkState::Connected { .. })
        ))
        .is_some());
    // Nothing of the old attempt replaces the new socket later.
    std::thread::sleep(Duration::from_millis(800));
    assert!(online(&r, &ring, &key));
    assert!(
        !nrec
            .all()
            .iter()
            .any(|e| matches!(e, Ev::State(LinkState::Waiting { .. }))),
        "{:?}",
        nrec.all()
    );
    assert!(orec.all().is_empty(), "the stopped attempt stays silent");
    new.stop(ByeReason::quit());
}

// ---- publish_until ----------------------------------------------------------

use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn publish_until_succeeds_when_sync_published_first() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    for _ in 0..5 {
        let next = ring.touch();
        // The worker's sync and this call race to upload the same version.
        c.set_chain(ring.chain.clone());
        c.publish_until(&next, Instant::now() + WAIT, None)
            .expect("published");
        assert_eq!(r.head_version(&ring.ring_id()), Some(next.version()));
    }
    c.stop(ByeReason::quit());
}

#[test]
fn publish_until_waits_for_connection() {
    let r = relay();
    // Ring authentication fails (the signed origin is wrong) until the origin is restored.
    let real = r.origin();
    r.set_origin("https://wrong.example");
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Waiting { .. })))
        .is_some());
    let next = ring.touch();
    c.set_chain(ring.chain.clone());
    assert!(c.connection().is_none());
    assert!(
        matches!(c.publish(&next), Err(RingError::Closed(_))),
        "plain publish fails at once"
    );
    let started = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            r.set_origin(&real);
        });
        c.publish_until(&next, Instant::now() + WAIT, None)
            .expect("published once connected");
    });
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(r.head_version(&ring.ring_id()), Some(next.version()));
    c.stop(ByeReason::quit());
}

#[test]
fn publish_until_is_bounded_while_puts_go_unanswered() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    r.ignore_roster_puts(true);
    let next = ring.touch();
    // Far below the client's 2 s request timeout.
    let t = Instant::now();
    let e = c
        .publish_until(&next, t + Duration::from_millis(400), None)
        .unwrap_err();
    assert!(matches!(e, RingError::Timeout), "{e:?}");
    let took = t.elapsed();
    assert!(
        took < Duration::from_millis(1200),
        "bounded by the deadline: {took:?}"
    );
    // Cancellation ends a wait for an answer, too.
    let cancel = AtomicBool::new(false);
    let t = Instant::now();
    let e = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::Release);
        });
        c.publish_until(&next, t + WAIT, Some(&cancel)).unwrap_err()
    });
    assert!(matches!(e, RingError::Closed(_)), "{e:?}");
    assert!(
        t.elapsed() < Duration::from_millis(1200),
        "{:?}",
        t.elapsed()
    );
    // Already cancelled: no success reported even though the Relay would accept it.
    r.ignore_roster_puts(false);
    let e = c
        .publish_until(&next, Instant::now() + WAIT, Some(&cancel))
        .unwrap_err();
    assert!(matches!(e, RingError::Closed(_)), "{e:?}");
    c.stop(ByeReason::quit());
}

/// An admitted publication asks before every upload, the retry after an
/// unanswered one included, and a refusal ends it with nothing more enqueued; an admission
/// already past when the enqueue comes is asked again, never used.
#[test]
fn admitted_publication_asks_before_every_upload() {
    use std::sync::atomic::AtomicUsize;
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    let before = r.head_version(&ring.ring_id());
    let next = ring.touch();
    r.ignore_roster_puts(true);
    let asked = AtomicUsize::new(0);
    let revoked = || -> Result<Instant, RingError> {
        if asked.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(Instant::now() + Duration::from_secs(60))
        } else {
            Err(RingError::Invalid("revoked".into()))
        }
    };
    // The Relay leaves the upload unanswered, then drops the connection: a retry.
    let e = std::thread::scope(|scope| {
        scope.spawn(|| {
            while asked.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(200));
            assert!(r.kick(&ring.ring_id(), &ring.desktop.sign_key(), 1011));
        });
        c.publish_admitted_until(&next, Instant::now() + WAIT, None, Some(&revoked))
            .unwrap_err()
    });
    assert!(matches!(e, RingError::Invalid(_)), "{e:?}");
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "asked again before the retry"
    );
    assert_eq!(r.head_version(&ring.ring_id()), before, "nothing published");
    r.ignore_roster_puts(false);
    let asked = AtomicUsize::new(0);
    let stale_first = || -> Result<Instant, RingError> {
        if asked.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(Instant::now() - Duration::from_millis(1))
        } else {
            Ok(Instant::now() + Duration::from_secs(60))
        }
    };
    c.publish_admitted_until(&next, Instant::now() + WAIT, None, Some(&stale_first))
        .expect("published under the second admission");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(r.head_version(&ring.ring_id()), Some(next.version()));
    c.stop(ByeReason::quit());
}

#[test]
fn publish_until_waits_for_the_versions_before_it() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    // The worker's upload of v3 goes unanswered: the client stays at v2.
    r.ignore_roster_puts(true);
    ring.touch();
    c.set_chain(ring.chain.clone());
    let v4 = ring.touch();
    c.set_chain(ring.chain.clone());
    // A version that skips one and is not in the trusted chain is refused at once.
    let alt3 = testing::enroll_other(ring.up_to(2).head(), &ring.desktop, now());
    let alt4 = testing::enroll_other(&alt3, &ring.desktop, now());
    let t = Instant::now();
    let e = c.publish_until(&alt4, t + WAIT, None).unwrap_err();
    assert!(matches!(e, RingError::Roster(_)), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(1));
    let t = Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            r.ignore_roster_puts(false);
        });
        // v4 cannot go before v3 (a Gap for the client): it waits for ordered sync.
        c.publish_until(&v4, Instant::now() + Duration::from_secs(8), None)
            .expect("published after v3");
    });
    assert!(t.elapsed() >= Duration::from_millis(300), "it waited");
    assert_eq!(r.head_version(&ring.ring_id()), Some(4));
    c.stop(ByeReason::quit());
}

#[test]
fn publish_until_accepts_exactly_a_version_the_relay_moved_past() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let me = ring.desktop.sign_key();
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    wait_until("online", || online(&r, &ring, &me));
    // This client stops hearing broadcasts, so it never sees what the other Desktop
    // publishes; the Relay's direct answers still reach it.
    assert!(r.fault(&ring.ring_id(), &me, Fault::Mute));
    let v2 = ring.chain.head().clone();
    let v3 = ring.touch();
    ring.touch();
    let (other, orec) = start(cfg(&r, &ring.up_to(2), ring.desktop2.clone()));
    assert!(orec.connected());
    other.set_chain(ring.chain.clone());
    wait_until("v4 on the Relay", || {
        r.head_version(&ring.ring_id()) == Some(4)
    });
    // The exact historical bytes: the Relay answers `roster_stale` while this client has
    // not seen v3; it retries, and once a new connection brings it the Relay's chain, v3 is
    // held.
    let stale_before = r.stale_roster_puts();
    std::thread::scope(|s| {
        s.spawn(|| {
            wait_until("a stale answer", || r.stale_roster_puts() > stale_before);
            std::thread::sleep(Duration::from_millis(100));
            assert!(r.kick(&ring.ring_id(), &me, 1011));
        });
        c.publish_until(&v3, Instant::now() + WAIT, None)
            .expect("v3 is held");
    });
    assert!(r.stale_roster_puts() > stale_before);
    // Different bytes at version 3: refused, not waited out.
    let alt = testing::enroll_other(&v2, &ring.desktop, now());
    assert_eq!(alt.version(), 3);
    assert_ne!(alt.token(), v3.token());
    let t = Instant::now();
    let e = c.publish_until(&alt, t + WAIT, None).unwrap_err();
    assert!(matches!(e, RingError::Roster(_)), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    other.stop(ByeReason::quit());
    c.stop(ByeReason::quit());
}

// ---- Entitlement ---------------------------------------------------------

/// A Hosted test Relay and the gateway key it trusts.
fn hosted_relay() -> (TestRelay, Arc<DeviceKeys>) {
    let gw = keys();
    let r = TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        hosted: Some(GatewayKeys::new(&[gw.sign_key()])),
        ..TestRelayOptions::default()
    });
    (r, gw)
}

fn token(gw: &DeviceKeys, ring: &RingId, tier: Tier, expires_at: u64) -> String {
    sign_entitlement(gw, ring, tier, "purchase", now(), expires_at).unwrap()
}

fn connected_as(rec: &Rec, limited: bool) -> bool {
    rec.wait(
        WAIT,
        |e| matches!(e, Ev::State(LinkState::Connected { limited: l }) if *l == limited),
    )
    .is_some()
}

/// The events after the first `Connected` report.
fn after_connected(rec: &Rec) -> Vec<Ev> {
    rec.all()
        .into_iter()
        .skip_while(|e| !matches!(e, Ev::State(LinkState::Connected { .. })))
        .skip(1)
        .collect()
}

#[test]
fn connector_put_entitlement_lifts_limit() {
    let (r, gw) = hosted_relay();
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(connected_as(&rec, true));
    // The welcome's empty slot follows the `Connected` report.
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::Entitlement(None)))
        .is_some());
    assert!(matches!(
        after_connected(&rec).first(),
        Some(Ev::Entitlement(None))
    ));
    assert!(!c.routing());
    assert_eq!(c.entitlement(), None);

    let t = token(&gw, &ring.ring_id(), Tier::Hosted, now() + 3600);
    // In two steps: queued at once, answered through the ticket.
    c.put_entitlement_start(&t)
        .expect("queued")
        .wait(WAIT)
        .expect("put");
    assert!(connected_as(&rec, false));
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::Entitlement(Some(x)) if *x == t))
        .is_some());
    wait_until("routing", || c.routing());
    assert_eq!(c.entitlement().as_deref(), Some(t.as_str()));
    // A token the Hosted Relay refuses comes back as its error.
    let foreign = token(&keys(), &ring.ring_id(), Tier::Hosted, now() + 3600);
    assert!(matches!(
        c.put_entitlement(&foreign),
        Err(RingError::Relay {
            code: ErrorCode::EntitlementInvalid,
            ..
        })
    ));
    c.stop(ByeReason::quit());
}

#[test]
fn connector_reports_entitlement_to_other_member() {
    let (r, gw) = hosted_relay();
    let ring = TestRing::new(&r.url());
    let (a, rec_a) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    let (b, rec_b) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(connected_as(&rec_a, true) && connected_as(&rec_b, true));
    let t = token(&gw, &ring.ring_id(), Tier::Hosted, now() + 3600);
    a.put_entitlement(&t).expect("put");
    // The other member learns the token from the broadcast, without putting anything.
    assert!(rec_b
        .wait(WAIT, |e| matches!(e, Ev::Entitlement(Some(x)) if *x == t))
        .is_some());
    assert!(connected_as(&rec_b, false));
    assert_eq!(b.entitlement().as_deref(), Some(t.as_str()));
    wait_until("b routing", || b.routing());
    // A member connecting later gets it from `welcome`, right after `Connected`.
    let (m, rec_m) = start(cfg(&r, &ring.chain, ring.mobile.clone()));
    assert!(connected_as(&rec_m, false));
    assert!(rec_m
        .wait(WAIT, |e| matches!(e, Ev::Entitlement(Some(x)) if *x == t))
        .is_some());
    assert!(matches!(
        after_connected(&rec_m).first(),
        Some(Ev::Entitlement(Some(x))) if *x == t
    ));
    assert_eq!(m.entitlement().as_deref(), Some(t.as_str()));
    // A worse token is acknowledged but the slot keeps the better one (section 12).
    let push = token(&gw, &ring.ring_id(), Tier::Push, now() + 7200);
    b.put_entitlement(&push).expect("acknowledged");
    std::thread::sleep(QUIET);
    assert_eq!(a.entitlement().as_deref(), Some(t.as_str()));
    assert!(a.routing());
    for c in [a, b, m] {
        c.stop(ByeReason::quit());
    }
}

#[test]
fn connector_put_entitlement_not_connected() {
    // Never connected.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://127.0.0.1:{}", dead.local_addr().unwrap().port());
    drop(dead);
    let ring = TestRing::new(&url);
    let mut cc = ConnectorConfig::new(ottiri_protocol::ring::relay::RingClientConfig::new(
        ring.chain.clone(),
        ring.desktop.clone(),
    ));
    cc.client.timeouts = timeouts();
    cc.backoff_unit = Duration::from_millis(50);
    let (c, rec) = start(cc);
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Waiting { .. })))
        .is_some());
    let t = fake_entitlement(&ring.ring_id());
    assert!(matches!(c.put_entitlement(&t), Err(RingError::Closed(_))));
    assert!(matches!(
        c.put_entitlement_start(&t),
        Err(RingError::Closed(_))
    ));
    assert_eq!(c.entitlement(), None);
    c.stop(ByeReason::quit());

    // Dropped and waiting out a long backoff: refused, and nothing is put on the next
    // connection.
    let (r, gw) = hosted_relay();
    let ring = TestRing::new(&r.url());
    let mut cc = cfg(&r, &ring.chain, ring.desktop.clone());
    cc.backoff_unit = Duration::from_secs(30);
    let (c, rec) = start(cc);
    assert!(connected_as(&rec, true));
    rec.clear();
    assert!(r.kick(&ring.ring_id(), &ring.desktop.sign_key(), 1011));
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Waiting { .. })))
        .is_some());
    let t = token(&gw, &ring.ring_id(), Tier::Hosted, now() + 3600);
    assert!(matches!(c.put_entitlement(&t), Err(RingError::Closed(_))));
    assert_eq!(c.entitlement(), None);
    rec.clear();
    c.kick();
    assert!(connected_as(&rec, true));
    std::thread::sleep(QUIET);
    assert!(!c.routing());
    assert_eq!(c.entitlement(), None);
    let (probe, _) = connect(&r.target(), &ring.chain, ring.mobile.clone());
    assert_eq!(probe.entitlement(), None);
    assert!(probe.limited());
    c.stop(ByeReason::quit());
}

#[test]
fn connector_quota_refusal_of_a_request_reaches_error() {
    let r = TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        quota_frames_per_day: Some(6),
        ..TestRelayOptions::default()
    });
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    let t = fake_entitlement(&ring.ring_id());
    let mut refused = None;
    for _ in 0..20 {
        match c.put_entitlement(&t) {
            Ok(()) => {}
            Err(e) => {
                refused = Some(e);
                break;
            }
        }
    }
    // The request gets its answer …
    assert!(
        matches!(
            refused,
            Some(RingError::Relay {
                code: ErrorCode::Quota,
                ..
            })
        ),
        "{refused:?}"
    );
    // … and the shared path hears of it too.
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::Error(ErrorCode::Quota, None)))
        .is_some());
    c.stop(ByeReason::quit());
}

// ---- Quota probes -------------------------------------------------------------

use ottiri_protocol::ring::relay::contract::{Event, RawConn, Recorder};
use ottiri_protocol::ring::relay::wire::{ClientFrame, RelayFrame};
use ottiri_protocol::ring::relay::RingClient;
use ottiri_protocol::ring::Role;

fn quota_relay(limit: u64) -> TestRelay {
    TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        quota_frames_per_day: Some(limit),
        ..TestRelayOptions::default()
    })
}

/// Uses up the Ring's quota for the day from the phone's own socket.
fn use_up_quota(r: &TestRelay, ring: &TestRing) {
    let mut m = RawConn::login(&r.target(), &ring.chain, &*ring.mobile);
    let head = ring.chain.head().version();
    for id in 1..=1000 {
        m.send(&ClientFrame::RosterGet { id, since: head }.encode())
            .expect("send roster.get");
        match m.frame(WAIT) {
            Some(RelayFrame::RosterChain { .. }) => {}
            Some(RelayFrame::Error {
                code: ErrorCode::Quota,
                ..
            }) => return,
            other => panic!("expected roster.chain or quota, got {other:?}"),
        }
    }
    panic!("the quota was never reached");
}

/// The Desktop connected to a Relay that leaves every `roster.get` unanswered: a probe's
/// only answers are the frames injected for it.
fn deaf(r: &TestRelay, ring: &TestRing) -> (RingClient, Arc<Recorder>) {
    let mut cfg = config(&r.target(), &ring.chain, ring.desktop.clone());
    cfg.timeouts.request = Duration::from_millis(800);
    let rec = Recorder::new();
    let c = RingClient::connect(cfg, rec.clone()).unwrap();
    r.ignore_roster_gets(true);
    (c, rec)
}

fn chain_frame(id: u64, rosters: Vec<String>) -> String {
    RelayFrame::RosterChain {
        id,
        rosters,
        more: false,
    }
    .encode()
}

#[test]
fn connector_probe_answers_ok_then_quota() {
    let r = quota_relay(8);
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    assert_eq!(c.probe_start().unwrap().wait(WAIT), Ok(()));
    use_up_quota(&r, &ring);
    match c.probe_start().unwrap().wait(WAIT) {
        Err(RingError::Relay {
            code: ErrorCode::Quota,
            ..
        }) => {}
        other => panic!("expected a quota refusal, got {other:?}"),
    }
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::Error(ErrorCode::Quota, None)))
        .is_some());
    c.stop(ByeReason::quit());
}

#[test]
fn connector_probe_when_not_connected_is_closed() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let mut cc = cfg(&r, &ring.chain, ring.desktop.clone());
    cc.backoff_unit = Duration::from_secs(30);
    let (c, rec) = start(cc);
    assert!(rec.connected());
    rec.clear();
    assert!(r.kick(&ring.ring_id(), &ring.desktop.sign_key(), 1011));
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::State(LinkState::Waiting { .. })))
        .is_some());
    assert!(matches!(c.probe_start(), Err(RingError::Closed(_))));
    c.stop(ByeReason::quit());
}

/// A `roster.chain` carrying another request's id leaves that request waiting, and an `ok`
/// carrying a probe's id leaves the probe waiting: each takes only its own kind of answer.
#[test]
fn probe_answers_are_typed() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, _rec) = deaf(&r, &ring);
    let c = Arc::new(c);
    let (rid, me) = (ring.ring_id(), ring.desktop.sign_key());
    let probe = c.probe_start().unwrap();
    let ok = RelayFrame::Ok { id: probe.id() }.encode();
    assert!(r.inject(&rid, &me, &ok));
    assert_eq!(
        probe.wait(Duration::from_millis(600)),
        Err(RingError::Timeout),
        "an ok does not answer a probe"
    );
    // A roster.put the Relay leaves unanswered takes the next id.
    r.ignore_roster_puts(true);
    let next = c.probe_start().unwrap();
    let put_id = next.id() + 1;
    let v3 = ring.add("d3", Role::Daemon, &keys());
    let c2 = c.clone();
    let put = std::thread::spawn(move || c2.publish_roster(&v3));
    std::thread::sleep(QUIET);
    assert!(r.inject(&rid, &me, &chain_frame(put_id, Vec::new())));
    assert_eq!(
        put.join().unwrap(),
        Err(RingError::Timeout),
        "a chain does not answer a roster.put"
    );
    // The probe's own chain answers it.
    assert!(r.inject(&rid, &me, &chain_frame(next.id(), Vec::new())));
    assert_eq!(next.wait(WAIT), Ok(()));
}

/// A chain that fails verification still answers the probe (the Relay accepted the frame);
/// the refusal is reported as before and the trusted head stands.
#[test]
fn probe_answered_by_a_rejected_chain_is_accepted_traffic() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let (c, rec) = deaf(&r, &ring);
    let phone = keys();
    let device: testing::Device<'_> = &[("another phone", Role::Mobile, &*phone)];
    let forged = testing::enroll_unchecked(ring.chain.head(), &ring.daemon, now(), device);
    let probe = c.probe_start().unwrap();
    assert!(r.inject(
        &ring.ring_id(),
        &ring.desktop.sign_key(),
        &chain_frame(probe.id(), vec![forged.token().to_string()]),
    ));
    assert_eq!(probe.wait(WAIT), Ok(()));
    assert!(rec
        .wait_for(WAIT, |e| matches!(e, Event::RosterRejected(_)))
        .is_some());
    assert_eq!(c.roster().version(), 2);
}

/// A chain with a gap answers the probe too; the client asks for the missing versions as
/// before and trusts nothing it cannot verify.
#[test]
fn probe_answered_by_a_chain_with_a_gap_is_accepted_traffic() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let (c, rec) = deaf(&r, &ring);
    let v3 = testing::enroll_other(ring.chain.head(), &ring.desktop, now());
    let v4 = testing::enroll_other(&v3, &ring.desktop, now());
    let probe = c.probe_start().unwrap();
    assert!(r.inject(
        &ring.ring_id(),
        &ring.desktop.sign_key(),
        &chain_frame(probe.id(), vec![v4.token().to_string()]),
    ));
    assert_eq!(probe.wait(WAIT), Ok(()));
    assert_eq!(c.roster().version(), 2);
    assert!(!rec
        .events()
        .iter()
        .any(|e| matches!(e, Event::RosterRejected(_) | Event::Roster { .. })));
}

/// A Relay ahead of the client answers the probe with the newer versions: the probe is
/// answered and the client trusts them, through the same path as any chain.
#[test]
fn probe_of_a_relay_that_is_ahead_brings_the_newer_head() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = connect(&r.target(), &ring.chain, ring.desktop.clone());
    // This socket misses the broadcast of v3.
    assert!(r.fault(&ring.ring_id(), &ring.desktop.sign_key(), Fault::Mute));
    let (other, _) = connect(&r.target(), &ring.chain, ring.desktop2.clone());
    let v3 = ring.add("d3", Role::Daemon, &keys());
    other.publish_roster(&v3).unwrap();
    assert_eq!(r.head_version(&ring.ring_id()), Some(3));
    std::thread::sleep(QUIET);
    assert_eq!(c.roster().version(), 2, "the broadcast was withheld");
    assert_eq!(c.probe_start().unwrap().wait(WAIT), Ok(()));
    assert!(rec
        .wait_for(WAIT, |e| matches!(e, Event::Roster { version: 3 }))
        .is_some());
    assert_eq!(c.roster().version(), 3);
}

/// An `ok` and a probe's `roster.chain` are reported as accepted frames, before the request
/// gets its answer; a quota refusal is not.
#[test]
fn connector_reports_accepted_frames() {
    let r = quota_relay(3);
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.desktop.clone()));
    assert!(rec.connected());
    let accepted = |rec: &Rec| {
        rec.all()
            .iter()
            .filter(|e| matches!(e, Ev::Accepted))
            .count()
    };
    rec.clear();
    c.put_entitlement(&fake_entitlement(&ring.ring_id()))
        .unwrap();
    assert_eq!(accepted(&rec), 1, "the ok");
    assert_eq!(c.probe_start().unwrap().wait(WAIT), Ok(()));
    assert_eq!(accepted(&rec), 2, "the chain");
    use_up_quota(&r, &ring);
    assert!(c.probe_start().unwrap().wait(WAIT).is_err());
    assert!(rec
        .wait(WAIT, |e| matches!(e, Ev::Error(ErrorCode::Quota, None)))
        .is_some());
    assert_eq!(accepted(&rec), 2, "a refusal is not accepted");
    c.stop(ByeReason::quit());
}

// ---- Quota refusals at connect and quota closes ------------------------------

use ottiri_protocol::ring::relay::wire::{close, QUOTA_REFUSALS_BEFORE_CLOSE};

fn quota_errors(rec: &Rec) -> Vec<Option<SignKey>> {
    rec.all()
        .into_iter()
        .filter_map(|e| match e {
            Ev::Error(ErrorCode::Quota, to) => Some(to),
            _ => None,
        })
        .collect()
}

fn is_waiting(e: &Ev) -> bool {
    matches!(e, Ev::State(LinkState::Waiting { .. }))
}

/// A Relay that is ahead of the Daemon's chain, with the Ring's quota used up: the Relay
/// refuses the catch-up the connect asks for.
fn ahead_and_over_quota() -> (TestRelay, TestRing) {
    let r = quota_relay(8);
    let mut ring = TestRing::new(&r.url());
    let (desk, _) = connect(&r.target(), &ring.chain, ring.desktop.clone());
    let v3 = ring.touch();
    desk.publish_roster(&v3).unwrap();
    use_up_quota(&r, &ring);
    (r, ring)
}

#[test]
fn connect_refused_for_quota_reports_quota() {
    let (r, ring) = ahead_and_over_quota();
    let (c, rec) = start(cfg(&r, &ring.up_to(2), ring.daemon.clone()));
    let waiting = rec
        .wait(WAIT, is_waiting)
        .expect("waiting after the refusal");
    match &waiting {
        Ev::State(LinkState::Waiting { error, .. }) => assert!(error.contains("quota"), "{error}"),
        other => panic!("{other:?}"),
    }
    let all = rec.all();
    let report = all
        .iter()
        .position(|e| matches!(e, Ev::Error(ErrorCode::Quota, None)))
        .expect("the refusal is reported as quota");
    let first_wait = all.iter().position(is_waiting).unwrap();
    assert!(report < first_wait, "reported before Waiting: {all:?}");
    // Each refused attempt reports it.
    wait_until("a second report", || quota_errors(&rec).len() >= 2);
    assert!(quota_errors(&rec).iter().all(Option::is_none));
    assert!(!rec
        .all()
        .iter()
        .any(|e| matches!(e, Ev::State(LinkState::Connected { .. }))));
    c.stop(ByeReason::quit());
}

#[test]
fn quota_close_after_refusals_reports_quota() {
    let r = quota_relay(8);
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(rec.connected());
    use_up_quota(&r, &ring);
    rec.clear();
    let phone = ring.mobile.sign_key();
    for _ in 0..QUOTA_REFUSALS_BEFORE_CLOSE {
        c.send(&phone, b"x").unwrap();
    }
    assert!(rec.wait(WAIT, is_waiting).is_some(), "{:?}", rec.all());
    let all = rec.all();
    let first_wait = all.iter().position(is_waiting).unwrap();
    let before: Vec<_> = all[..first_wait]
        .iter()
        .filter_map(|e| match e {
            Ev::Error(ErrorCode::Quota, to) => Some(*to),
            _ => None,
        })
        .collect();
    assert_eq!(before.len(), QUOTA_REFUSALS_BEFORE_CLOSE + 1, "{all:?}");
    assert!(before[..QUOTA_REFUSALS_BEFORE_CLOSE]
        .iter()
        .all(|to| *to == Some(phone)));
    assert_eq!(before[QUOTA_REFUSALS_BEFORE_CLOSE], None, "the close");
    // Authentication costs no quota: the Daemon connects again.
    assert!(rec.connected());
    c.stop(ByeReason::quit());
}

#[test]
fn quota_close_code_alone_reports_quota() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(rec.connected());
    rec.clear();
    assert!(r.kick(&ring.ring_id(), &ring.daemon.sign_key(), close::QUOTA));
    assert!(rec.wait(WAIT, is_waiting).is_some());
    let all = rec.all();
    let report = all
        .iter()
        .position(|e| matches!(e, Ev::Error(ErrorCode::Quota, None)))
        .expect("the close is reported as quota");
    assert!(report < all.iter().position(is_waiting).unwrap(), "{all:?}");
    assert!(rec.connected());
    c.stop(ByeReason::quit());
}

#[test]
fn other_close_reports_no_quota() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(rec.connected());
    rec.clear();
    assert!(r.kick(&ring.ring_id(), &ring.daemon.sign_key(), 1011));
    assert!(rec.connected());
    std::thread::sleep(QUIET);
    assert!(quota_errors(&rec).is_empty(), "{:?}", rec.all());
    c.stop(ByeReason::quit());
}

/// A stable connection retries at once after an ordinary drop (see
/// `stable_connection_resets_backoff`), but not after a close for quota.
#[test]
fn quota_close_backs_off_even_after_a_stable_connection() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let mut cc = cfg(&r, &ring.chain, ring.daemon.clone());
    cc.stable_after = Duration::ZERO;
    let (c, rec) = start(cc);
    assert!(rec.connected());
    rec.clear();
    assert!(r.kick(&ring.ring_id(), &ring.daemon.sign_key(), close::QUOTA));
    match rec.wait(WAIT, is_waiting) {
        Some(Ev::State(LinkState::Waiting { retry_in, .. })) => {
            assert_eq!(retry_in, Duration::from_millis(50))
        }
        other => panic!("{other:?}: {:?}", rec.all()),
    }
    assert!(rec.connected());
    c.stop(ByeReason::quit());
}

/// An owner that hands back an older prefix of the chain held (its persisted report of v2,
/// arriving after v4 came) changes nothing: no rewind, no redial.
#[test]
fn an_older_prefix_from_the_owner_is_an_echo() {
    let r = relay();
    let mut ring = TestRing::new(&r.url());
    let (c, rec) = start(cfg(&r, &ring.chain, ring.daemon.clone()));
    assert!(rec.connected());
    let (desk, _) = connect(&r.target(), &ring.chain, ring.desktop.clone());
    for _ in 0..2 {
        desk.publish_roster(&ring.touch()).unwrap();
    }
    assert!(rec.wait(WAIT, |e| matches!(e, Ev::Chain(4))).is_some());
    rec.clear();
    c.set_chain(ring.up_to(2));
    c.set_chain(ring.up_to(4));
    std::thread::sleep(QUIET);
    assert_eq!(c.chain().head().version(), 4);
    assert!(rec.all().is_empty(), "{:?}", rec.all());
    c.stop(ByeReason::quit());
}

#[test]
fn proposal_connection_capture_does_not_replace_the_creator_socket() {
    let relay = relay();
    let ring = TestRing::new(&relay.url());
    let chain = ring.up_to(1);
    let events = Rec::new();
    let connector =
        Connector::start(cfg(&relay, &chain, ring.desktop.clone()), events.clone()).unwrap();
    assert!(events.connected());
    let before = connector.connection().unwrap();
    let captured = connector.proposal_connection().unwrap();
    assert_eq!(connector.connection(), Some(before));
    connector.stop(ByeReason::quit());
    assert!(connector.proposal_connection().is_err());
    let guest = keys();
    let intent = ottiri_protocol::ring::pairing::adoption::AdoptionIntent {
        operation: ottiri_protocol::ring::b64::encode(&[31; 32]),
        expires_at: now() + 600,
        target: ottiri_protocol::ring::pairing::adoption::JoinTarget::StandaloneDaemon {
            daemon: ottiri_protocol::ring::pairing::adoption::PublicIdentity {
                name: "computer".into(),
                sign_key: guest.sign_key(),
                noise_key: guest.noise_key(),
            },
        },
    };
    let error = captured
        .create(&intent, [32; 32], chain.head().roster())
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("creator connection or predecessor changed"));
}

#[test]
fn accepted_chain_readback_uses_existing_client_and_rejects_wrong_pin() {
    use ottiri_protocol::ring::relay::{ChainPin, RingClient};
    let relay = relay();
    let ring = TestRing::new(&relay.url());
    let chain = ring.up_to(1);
    let client = RingClient::connect(
        config(&relay.target(), &chain, ring.desktop.clone()),
        ottiri_protocol::ring::relay::contract::Recorder::new(),
    )
    .unwrap();
    let accepted = client
        .read_accepted_chain(&ChainPin {
            version: 1,
            hash: chain.head().hash(),
        })
        .unwrap();
    assert_eq!(accepted, chain);
    assert!(client
        .read_accepted_chain(&ChainPin {
            version: 1,
            hash: ottiri_protocol::ring::b64::encode(&[99; 32])
        })
        .is_err());
    assert!(!client.is_closed());
    assert_eq!(client.chain(), chain);
    client.bye(ByeReason::quit()).unwrap();
}

#[test]
fn accepted_chain_readback_timeout_does_not_replace_or_poison_the_client() {
    use ottiri_protocol::ring::relay::{ChainPin, RingClient};
    let relay = relay();
    let ring = TestRing::new(&relay.url());
    let chain = ring.up_to(1);
    let mut config = config(&relay.target(), &chain, ring.desktop.clone());
    config.timeouts.request = Duration::from_millis(150);
    let client = RingClient::connect(
        config,
        ottiri_protocol::ring::relay::contract::Recorder::new(),
    )
    .unwrap();
    relay.fail_next_roster_get(GetFault::Ignore);
    let pin = ChainPin {
        version: 1,
        hash: chain.head().hash(),
    };
    let started = Instant::now();
    assert!(matches!(
        client.read_accepted_chain(&pin),
        Err(RingError::Timeout)
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(!client.is_closed());
    assert_eq!(client.read_accepted_chain(&pin).unwrap(), chain);
    client.bye(ByeReason::quit()).unwrap();
}

/// Bug: a check during a large upload ended the healthy connection, and the upload with it.
#[test]
fn a_check_ends_a_silent_connection_but_never_a_busy_one() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let mut cc = cfg(&r, &ring.chain, ring.daemon.clone());
    cc.stable_after = Duration::ZERO;
    let (c, rec) = start(cc);
    assert!(rec.connected());
    let within = Duration::from_millis(300);
    assert_eq!(c.check(within), Check::Answers);

    rec.clear();
    let desktop = ring.desktop.sign_key();
    for _ in 0..6 {
        c.send(&desktop, &[0; 60 * 1024]).unwrap();
    }
    r.fail_next_roster_get(GetFault::Ignore);
    assert_eq!(c.check(within), Check::Busy);
    std::thread::sleep(within);
    assert!(
        !rec.all().iter().any(|e| matches!(e, Ev::State(_))),
        "the connection stays: {:?}",
        rec.all()
    );

    // Another one, with nothing on the line.
    assert!(r.kick(&ring.ring_id(), &ring.daemon.sign_key(), 1011));
    assert!(rec.connected());
    rec.clear();
    r.fail_next_roster_get(GetFault::Ignore);
    assert_eq!(c.check(within), Check::Gone);
    assert!(rec.connected(), "dialed again at once");
    c.stop(ByeReason::quit());
}

/// All Hosts share the connection to the Relay. One that is silent asks for a new connection
/// again and again: that ends only one on which the Relay itself does not answer.
#[test]
fn a_redial_ends_only_a_connection_on_which_the_relay_is_silent() {
    let r = relay();
    let ring = TestRing::new(&r.url());
    let mut cc = cfg(&r, &ring.chain, ring.desktop.clone());
    cc.stable_after = Duration::ZERO;
    cc.client.timeouts.dead_after = Duration::from_secs(60);
    let (c, rec) = start(cc);
    assert!(rec.connected());
    rec.clear();
    // Nothing is owed yet.
    c.redial();
    assert!(r.fault(
        &ring.ring_id(),
        &ring.desktop.sign_key(),
        Fault::StopReading
    ));
    let owed = || {
        c.watch(false);
        c.unanswered().unwrap_or_default()
    };
    wait_until("a ping is on its way", || owed() > Duration::ZERO);
    c.redial();
    // A new connection would owe nothing.
    wait_until("it is overdue on the same connection", || {
        owed() > Duration::from_millis(2100)
    });
    assert!(!rec.all().iter().any(|e| matches!(e, Ev::State(_))));
    c.redial();
    assert!(rec.connected(), "dialed again at once");
    c.stop(ByeReason::quit());
}
