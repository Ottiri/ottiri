//! Pairing faults through the app's `RingHandle`, on the production Relay (workerd) with real
//! Computers.
//!
//! The faults are made from outside, as they happen in the field:
//! a proxy in front of the Relay drops exactly one acknowledgment or one connection, the
//! phone's store refuses a write, a second Desktop moves the head, the Ring fills up, and a
//! phone holds keys that collide with a member's. Every case checks the code the app sees,
//! that the phone kept its signing and Noise keys, and what the Relay and Desktop hold.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;
mod computers;

use common::*;
use computers::*;
use ottiri_ffi::{FfiError, Phase, RosterRole};
use ottiri_protocol::ring::roster::MAX_MEMBERS;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

/// A Computer behind `proxy` whose Relay connection stays quiet (no pings) and whose local
/// Daemon is stopped after Create, so the only Ring connection that speaks while a fault is
/// armed is the Desktop publishing.
fn quiet_computer(proxy: &Proxy) -> (Computer, ottiri_protocol::ring::RosterChain) {
    quiet_computer_ttl(proxy, None)
}

/// [`quiet_computer`] whose pairing codes live `ttl`.
fn quiet_computer_ttl(
    proxy: &Proxy,
    ttl: Option<Duration>,
) -> (Computer, ottiri_protocol::ring::RosterChain) {
    let mut c = Computer::on(&proxy.url(), |c| {
        c.timeouts = quiet_timeouts();
        c.pair_publish_wait = Duration::from_millis(1500);
        if let Some(t) = ttl {
            c.pair_ttl = t;
        }
    });
    let created = c.create();
    c.stop_daemon();
    (c, created)
}

/// The phone's pairing: nothing kept, keys unchanged.
fn assert_unpaired_with(
    phone: &Phone,
    keys: &(
        ottiri_protocol::ring::SignKey,
        ottiri_protocol::ring::NoiseKey,
    ),
) {
    assert!(!has_chain(phone));
    assert_eq!(
        &identity(phone),
        keys,
        "the phone kept its signing and Noise keys"
    );
}

// ---- Lost acknowledgment and failed saves ----------------------------------------------

#[test]
fn lost_acknowledgment_finishes_by_itself() {
    let relay = Workerd::start();
    let proxy = Arc::new(Proxy::start(relay.port));
    let a = Computer::on(&proxy.url(), |_| {});
    let created = a.create();
    let ring = created.ring_id().clone();
    let (offer, _) = a.offer();
    // Once the phone approves, the Desktop's answer on the phone's pipe is lost.
    let from = proxy.count();
    let p = proxy.clone();
    let (phone, keys) = fresh_phone(Some((
        Phase::Consenting,
        Box::new(move |_| p.set(Rule::CutPairDownstream { from })),
    )));
    let c = pair_code(phone.pair(&offer));
    assert!(proxy.fired());
    // The pipe broke before the answer: the app sees `relay`.
    assert_eq!(c, "relay");
    // The Desktop committed the phone anyway.
    let committed = created.head().version() + 1;
    assert_eq!(relay.head_version(&ring), committed);
    wait_until("the desktop holds it", WAIT, || {
        a.head().version() == committed
    });
    assert_eq!(a.head().member(&keys.0).unwrap().noise_key, keys.1);
    // The phone's join record was stored before its proofs left: it finishes by itself
    // against the Relay, with no second scan, no new version and the same identity.
    proxy.set(Rule::Pass);
    wait_until("the join finishes by itself", WAIT, || has_chain(&phone));
    assert!(matches!(
        phone.h.status(),
        ottiri_ffi::DeviceStatus::Paired { .. }
    ));
    assert_eq!(stored(&phone).head(), &a.head());
    assert_eq!(relay.head_version(&ring), committed);
    assert_eq!(identity(&phone), keys);
    phone.connect();
    wait_connected(&phone, committed);
}

type PhoneHook = Box<dyn Fn(&ottiri_ffi::RingHandle) + Send + Sync>;
type Keys = (
    ottiri_protocol::ring::SignKey,
    ottiri_protocol::ring::NoiseKey,
);

/// A phone whose identity exists before it pairs (so the test knows it up front), with an
/// optional self hook at `at`.
fn fresh_phone(hook: Option<(Phase, PhoneHook)>) -> (Phone, Keys) {
    let keys = ottiri_protocol::ring::DeviceKeys::generate().unwrap();
    let phone = match hook {
        None => phone_with_keys(&keys, |_| {}),
        Some((at, f)) => {
            let (slot, h) = self_hook(at, f);
            let phone = phone_with_keys(&keys, |c| c.hook = Some(h));
            bind(&slot, &phone);
            phone
        }
    };
    let id = identity(&phone);
    assert_eq!(id, (keys.sign_key(), keys.noise_key()));
    (phone, id)
}

#[test]
fn failed_local_save_recovers_as_already_enrolled() {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    let created = a.create();
    let ring = created.ring_id().clone();
    // The phone's store refuses the write that would put the chain in place.
    let dir: Arc<std::sync::OnceLock<std::path::PathBuf>> = Arc::default();
    let d = dir.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    let (phone, keys) = fresh_phone(Some((
        Phase::Persisting,
        Box::new(move |_| {
            // Once: the retry saves normally.
            let Some(p) = d.get() else { return };
            if done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o500)).unwrap();
        }),
    )));
    dir.set(phone.dir.path().to_path_buf()).unwrap();
    let (offer, _) = a.offer();
    let r = phone.pair(&offer);
    std::fs::set_permissions(phone.dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(r, Err(FfiError::Storage { .. })), "{r:?}");
    let committed = created.head().version() + 1;
    assert_eq!(relay.head_version(&ring), committed);
    // The proofs had left: the own-join reconciliation finishes it by itself, with
    // the same keys, no second scan and no new version, and it survives a restart.
    wait_until("the join finishes by itself", WAIT, || has_chain(&phone));
    assert!(matches!(
        phone.h.status(),
        ottiri_ffi::DeviceStatus::Paired { .. }
    ));
    assert!(!phone.path(ottiri_ffi::store::JOIN_FILE).exists());
    assert_eq!(relay.head_version(&ring), committed);
    let phone = phone.restart(|c| c.vault = Arc::new(PlainVault));
    assert_eq!(stored(&phone).head().version(), committed);
    assert_eq!(identity(&phone), keys);
}

#[test]
fn recovery_after_another_desktop_signed_a_newer_head() {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    a.create();
    let b = Computer::new(&relay);
    b.join(&a);
    a.wait_head(&b.head());
    // The app dies between the verified chain and its save (a reload: its handle goes).
    let lost = std::sync::atomic::AtomicBool::new(false);
    let (phone, keys) = fresh_phone(Some((
        Phase::Paired,
        Box::new(move |h| {
            if !lost.swap(true, std::sync::atomic::Ordering::SeqCst) {
                h.dispose()
            }
        }),
    )));
    let (offer, _) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled");
    assert_unpaired_with(&phone, &keys);
    let first = a.head();
    assert!(first.member(&keys.0).is_some());
    // Desktop B pairs another phone: the head is now signed by B.
    b.wait_head(&first);
    let other = b.enroll_guest(&seeded(51, 151));
    let newer = other.chain.head().clone();
    assert_eq!(newer.roster().signed_by, b.sign_key());
    a.wait_head(&newer);
    // At the next start the join record is reconciled: the phone is installed at B's
    // head and keeps exactly that, with no second scan.
    assert!(phone.path(ottiri_ffi::store::JOIN_FILE).exists());
    let phone = phone.restart(|c| c.vault = Arc::new(PlainVault));
    wait_until("reconciled at start", WAIT, || has_chain(&phone));
    let chain = stored(&phone);
    assert_eq!(chain.head(), &newer);
    assert_eq!(chain.head().roster().signed_by, b.sign_key());
    assert_mobile_unit(&chain, &keys.0);
    assert_eq!(relay.head_version(chain.ring_id()), newer.version());
    assert_eq!(identity(&phone), keys);
}

// ---- Typed refusals --------------------------------------------------------------------

#[test]
fn desktop_cancel_phone_decline_and_expiry_commit_nothing() {
    let relay = Workerd::start();
    let a = Arc::new(Computer::with(&relay, |c| {
        c.pair_ttl = Duration::from_secs(3)
    }));
    let created = a.create();
    let v = created.head().clone();

    // The Desktop cancels while the phone is about to approve: `cancelled_by_desktop`.
    let desk = a.ring.clone();
    let (phone, keys) = fresh_phone(Some((
        Phase::Consenting,
        Box::new(move |_| desk.cancel_pairing()),
    )));
    let (offer, _) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled_by_desktop");
    assert_unpaired_with(&phone, &keys);
    assert_eq!(a.head(), v);
    assert_eq!(relay.head_version(v.ring_id()), v.version());

    // The Desktop cancels before the phone scanned (the phone
    // was on its preview). The late phone is told `cancelled_by_desktop` at once instead
    // of waiting out the offer in "Pairing…".
    let (phone, keys) = fresh_phone(None);
    let (offer, _) = a.offer();
    a.ring.cancel_pairing();
    let started = std::time::Instant::now();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled_by_desktop");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_unpaired_with(&phone, &keys);
    assert_eq!(a.head(), v);
    assert_eq!(relay.head_version(v.ring_id()), v.version());

    // The phone cancels at the same point: a decline, `cancelled`.
    let (phone, keys) = fresh_phone(Some((Phase::Consenting, Box::new(|h| h.cancel_pairing()))));
    let (offer, ev) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled");
    assert_unpaired_with(&phone, &keys);
    assert_eq!(a.head(), v);
    // The Desktop hears the phone's authenticated decline (its typed `cancelled`), not a
    // broken pipe or a timeout.
    wait_until("the desktop reports the outcome", WAIT, || {
        ev.0.lock()
            .unwrap()
            .iter()
            .any(|e| *e != ottiri_hostlink::ring::PairingEvent::Waiting)
    });
    let outcome: Vec<_> =
        ev.0.lock()
            .unwrap()
            .iter()
            .filter(|e| **e != ottiri_hostlink::ring::PairingEvent::Waiting)
            .cloned()
            .collect();
    assert_eq!(
        outcome,
        vec![ottiri_hostlink::ring::PairingEvent::Failed {
            code: "cancelled".into()
        }]
    );

    // An offer that expired before the scan: `expired`, nothing committed.
    let (offer, _) = a.offer();
    std::thread::sleep(Duration::from_millis(3500));
    let phone = Phone::new();
    let c = pair_code(phone.pair(&offer));
    assert!(c == "expired" || c == "not_found", "{c}");
    assert_eq!(a.head(), v);
    assert_eq!(relay.head_version(v.ring_id()), v.version());

    // Only then a pairing goes through, on the same unchanged head.
    let (offer, _) = a.offer();
    let s = Phone::new().pair(&offer).expect("pairs");
    assert_eq!(s.me.role, RosterRole::Mobile);
    assert_eq!(a.head().version(), v.version() + 1);
}

#[test]
fn stale_offer_after_another_desktop_moved_the_head() {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    a.create();
    let b = Computer::new(&relay);
    b.join(&a);
    a.wait_head(&b.head());
    let (offer, _) = a.offer();
    // B changes the membership after A showed its code.
    let moved = b.enroll_guest(&seeded(52, 152)).chain.head().clone();
    a.wait_head(&moved);
    let (phone, keys) = fresh_phone(None);
    assert_eq!(pair_code(phone.pair(&offer)), "stale");
    assert_unpaired_with(&phone, &keys);
    assert_eq!(a.head(), moved);
    assert_eq!(relay.head_version(moved.ring_id()), moved.version());
    // A fresh code works, with the same keys.
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("pairs");
    assert_eq!(key_of(&s), keys.0);
    assert_eq!(stored(&phone).head().version(), moved.version() + 1);
}

#[test]
fn colliding_keys_are_refused_as_duplicate() {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    a.create();
    let member = seeded(53, 153);
    let head = a.enroll_guest(&member).chain.head().clone();
    let ring = head.ring_id().clone();
    for (what, keys) in [
        ("the member's signing key", seeded(53, 54)),
        ("the member's Noise key", seeded(55, 153)),
    ] {
        let phone = phone_with_keys(&keys, |_| {});
        let before = identity(&phone);
        assert_eq!((before.0, before.1), (keys.sign_key(), keys.noise_key()));
        let (offer, _) = a.offer();
        assert_eq!(pair_code(phone.pair(&offer)), "duplicate", "{what}");
        assert_unpaired_with(&phone, &before);
        assert_eq!(a.head(), head, "{what}");
        assert_eq!(relay.head_version(&ring), head.version(), "{what}");
    }
}

#[test]
fn a_full_ring_is_refused_as_full() {
    let relay = Workerd::start_with(&[("PAIR_OPENS_PER_MINUTE", "100000")]);
    let a = Computer::new(&relay);
    let created = a.create();
    let mut n = created.head().roster().members.len();
    let mut i = 0u8;
    while n < MAX_MEMBERS {
        let (offer, _) = a.offer();
        guest(&offer, &seeded(100 + i, i))
            .unwrap_or_else(|e| panic!("guest {i} at {n} members: {e:?}"));
        i += 1;
        n += 1;
    }
    let head = a.head();
    assert_eq!(head.roster().members.len(), MAX_MEMBERS);
    let (phone, keys) = fresh_phone(None);
    let (offer, _) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "full");
    assert_unpaired_with(&phone, &keys);
    assert_eq!(a.head(), head);
    assert_eq!(relay.head_version(head.ring_id()), head.version());
}

#[test]
fn desktop_without_its_relay_connection_commits_nothing() {
    let relay = Workerd::start();
    let proxy = Proxy::start(relay.port);
    let (a, created) = quiet_computer(&proxy);
    let v = created.head().clone();
    let (offer, _) = a.offer();
    // The Desktop loses its Ring connection (pairing pipes still work).
    proxy.set(Rule::BlockRing);
    let (phone, keys) = fresh_phone(None);
    assert_eq!(pair_code(phone.pair(&offer)), "not_committed");
    assert_unpaired_with(&phone, &keys);
    assert_eq!(relay.head_version(v.ring_id()), v.version());
    assert_eq!(a.head(), v);
    // Back online: the same keys pair on a fresh code.
    proxy.set(Rule::Pass);
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("pairs");
    assert_eq!(key_of(&s), keys.0);
    assert_eq!(relay.head_version(v.ring_id()), v.version() + 1);
}

/// The Desktop's publication is cut right after (`forward`) or instead of reaching the
/// Relay: `publication_uncertain`, and a retry with the same keys finishes either way.
fn publication_uncertain(forward: bool) {
    let relay = Workerd::start();
    let proxy = Arc::new(Proxy::start(relay.port));
    let (a, created) = quiet_computer_ttl(&proxy, Some(Duration::from_secs(6)));
    let v = created.head().clone();
    let ring = v.ring_id().clone();
    let (offer, _) = a.offer();
    // Only connections that existed before the scan (the Desktop's) are cut.
    let before = proxy.count();
    let p = proxy.clone();
    let (phone, keys) = fresh_phone(Some((
        Phase::Consenting,
        Box::new(move |_| p.set(Rule::CutRingAfterUpstream { before, forward })),
    )));
    assert_eq!(pair_code(phone.pair(&offer)), "publication_uncertain");
    assert!(proxy.fired());
    let landed = relay.head_version(&ring);
    assert_eq!(landed, v.version() + u64::from(forward), "the Relay holds");
    proxy.set(Rule::Pass);
    if forward {
        // It landed: the join record finishes it by itself, no retry.
        wait_until("the join finishes by itself", WAIT, || has_chain(&phone));
    } else {
        // Not landed: still "finishing" (unknown until the code expires); a second pairing
        // is refused meanwhile. Once the code expired the join is known not to have
        // happened, and a retry with the same keys finishes it.
        assert_unpaired_with(&phone, &keys);
        assert!(matches!(
            phone.h.status(),
            ottiri_ffi::DeviceStatus::Unpaired { joining: true, .. }
        ));
        a.connected();
        let (offer, _) = a.offer();
        assert_eq!(phone.pair(&offer), Err(FfiError::Busy));
        wait_until("the code expired: back to Pair, saying so", WAIT, || {
            matches!(
                phone.h.status(),
                ottiri_ffi::DeviceStatus::Unpaired {
                    joining: false,
                    notice: Some(ottiri_ffi::AsideNotice {
                        reason: ottiri_ffi::AsideReason::JoinNotDone,
                        ..
                    }),
                }
            )
        });
        let (offer, _) = a.offer();
        let s = phone.pair(&offer).expect("the retry finishes");
        assert_eq!(key_of(&s), keys.0);
        assert!(!phone.path(ottiri_ffi::store::JOIN_FILE).exists());
    }
    let chain = stored(&phone);
    assert_eq!(
        chain.head().version(),
        v.version() + 1,
        "exactly one enrollment"
    );
    assert_mobile_unit(&chain, &keys.0);
    assert_eq!(relay.head_version(&ring), v.version() + 1);
    assert_eq!(identity(&phone), keys);
}

#[test]
fn publication_uncertain_after_the_relay_took_it_recovers_as_already_enrolled() {
    publication_uncertain(true);
}

#[test]
fn publication_uncertain_before_the_relay_took_it_enrolls_on_retry() {
    publication_uncertain(false);
}
