//! Pairing a phone with a real Desktop on the production Relay (workerd). Faults (lost
//! acknowledgments, failed saves, typed refusals) are in `pairing_faults.rs`.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;
mod computers;

use common::*;
use computers::*;
use ottiri_ffi::store::{Store, DEVICE_FILE, RING_FILE};
use ottiri_ffi::{parse_offer, DeviceStatus, FfiError, KeyProtection, Phase, RosterRole};
use ottiri_hostlink::ring::PairingEvent;
use ottiri_protocol::ring::membership::{ConsentFlow, Membership, RosterChange};
use ottiri_protocol::ring::pairing::{PairSecret, PairingOffer};
use ottiri_protocol::ring::relay::pair::PairPipe;
use ottiri_protocol::ring::{b64, testing, DeviceKeys, Roster, RosterChain, SignedRoster, Signer};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The Relay and a Computer with a Ring on it.
fn ring() -> (Workerd, Computer) {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    a.create();
    (relay, a)
}

#[test]
fn pairs_from_qr_text_and_connects_again_after_a_restart() {
    let (relay, a) = ring();
    let created = a.head();
    let phone = Phone::new();
    assert_eq!(phone.h.status(), unpaired());
    let (offer, ev) = a.offer();
    let preview = parse_offer(offer.clone()).unwrap();
    assert_eq!(preview.ring_id, created.ring_id().as_str());
    assert_eq!(preview.relay_url, relay.url());
    let s = phone.pair(&offer).expect("pairs");
    assert_eq!(s.ring_id, created.ring_id().as_str());
    assert_eq!(s.me.role, RosterRole::Mobile);
    assert_eq!(s.me.name, "Pixel test");
    assert!(s.me.is_me);
    // The phone signed its own enrollment (Pairing consent) on top of the offer's head.
    let key = key_of(&s);
    let chain = stored(&phone);
    assert_mobile_unit(&chain, &key);
    let head = chain.head();
    assert_eq!(head.version(), created.version() + 1);
    assert_eq!(chain.get(created.version()), Some(&created));
    assert_eq!(
        head.roster().signed_by,
        PairingOffer::parse(&offer).unwrap().sign_key
    );
    let RosterChange::Enroll { proofs, .. } = &head.roster().membership.change else {
        panic!("not an Enroll");
    };
    assert_eq!(proofs.len(), 1);
    assert_eq!(proofs[0].key, key);
    assert_eq!(proofs[0].context.kind, ConsentFlow::Pairing);
    // The Desktop saw it too.
    wait_until("the desktop reports paired", WAIT, || {
        let ev = ev.0.lock().unwrap();
        ev.iter().any(|e| matches!(e, PairingEvent::Paired { .. }))
    });
    wait_until("the desktop holds the new head", WAIT, || &a.head() == head);
    match phone.h.status() {
        DeviceStatus::Paired { ring, protection } => {
            assert_eq!(ring, s);
            assert_eq!(protection, KeyProtection::Software);
        }
        other => panic!("{other:?}"),
    }
    phone.connect();
    wait_connected(&phone, head.version());
    let phone = phone.restart(|_| {});
    assert!(matches!(phone.h.status(), DeviceStatus::Paired { ring, .. } if ring == s));
    assert_eq!(stored(&phone), chain);
    phone.connect();
    wait_connected(&phone, head.version());
}

#[test]
fn tampered_offer_anchors_are_refused_as_pin() {
    let (_relay, a) = ring();
    let created = a.head();
    type Tamper = fn(&mut PairingOffer);
    let tampers: [(&str, Tamper); 3] = [
        ("head hash", |o| o.head.hash = b64::encode(&[7; 32])),
        ("approver signing key", |o| {
            o.sign_key = DeviceKeys::generate().unwrap().sign_key()
        }),
        ("approver Noise key", |o| {
            o.noise_key = DeviceKeys::generate().unwrap().noise_key()
        }),
    ];
    for (what, tamper) in tampers {
        let (offer, _) = a.offer();
        let mut o = PairingOffer::parse(&offer).unwrap();
        tamper(&mut o);
        let phone = Phone::new();
        assert_eq!(pair_code(phone.pair(&o.encode())), "pin", "{what}");
        assert!(!phone.path(RING_FILE).exists(), "{what}");
        assert_eq!(phone.h.status(), unpaired(), "{what}");
        assert_eq!(a.head(), created, "{what}");
    }
}

#[test]
fn invalid_text_is_refused_before_any_network() {
    let phone = Phone::new();
    assert!(matches!(
        parse_offer("hello".into()),
        Err(FfiError::InvalidOffer { .. })
    ));
    assert!(matches!(
        phone.pair("osp1.!!!"),
        Err(FfiError::InvalidOffer { .. })
    ));
    assert!(!phone.path(DEVICE_FILE).exists());
}

#[test]
fn used_offer_is_refused() {
    let (_relay, a) = ring();
    let (offer, _) = a.offer();
    Phone::new().pair(&offer).unwrap();
    let late = Phone::new();
    // The Desktop's slot is gone once used: nobody waits on it any more.
    let c = pair_code(late.pair(&offer));
    assert!(c == "not_found" || c == "used", "{c}");
}

/// The Relay's HTTP 429 on the phone's pairing open reaches the app as `rate_limited`, not as
/// a connection failure, and leaves nothing behind.
#[test]
fn pairing_open_over_the_relays_limit_is_rate_limited() {
    // One open a minute: the Desktop's own slot open for the offer uses it up.
    let relay = Workerd::start_with(&[("PAIR_OPENS_PER_MINUTE", "1")]);
    let a = Computer::new(&relay);
    a.create();
    let (offer, _) = a.offer();
    let phone = Phone::new();
    assert_eq!(pair_code(phone.pair(&offer)), "rate_limited");
    assert!(!phone.path(RING_FILE).exists());
    assert_eq!(phone.h.status(), unpaired());
}

#[test]
fn expired_offer_is_refused() {
    let relay = Workerd::start();
    // The same time limits the creation of the Ring.
    let a = Computer::with(&relay, |c| c.pair_ttl = Duration::from_secs(8));
    a.create();
    let (offer, ev) = a.offer();
    wait_until("the desktop gave up", T, || {
        ev.0.lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PairingEvent::Expired))
    });
    let phone = Phone::new();
    // Nobody waits on the slot of an expired offer.
    assert_eq!(pair_code(phone.pair(&offer)), "expired");
    assert!(!phone.path(RING_FILE).exists());
}

#[test]
fn already_paired_is_refused_and_forget_then_pair_again() {
    let (_relay, a) = ring();
    let phone = Phone::new();
    let (offer, _) = a.offer();
    let first = phone.pair(&offer).unwrap();
    let (offer2, _) = a.offer();
    assert_eq!(phone.pair(&offer2), Err(FfiError::AlreadyPaired));
    block_on(phone.h.forget()).unwrap();
    assert_eq!(phone.h.status(), unpaired());
    assert!(!phone.path(RING_FILE).exists());
    assert!(!phone.path(DEVICE_FILE).exists());
    assert!(!phone.path("soft-vault.key").exists());
    let (offer3, _) = a.offer();
    let second = phone.pair(&offer3).unwrap();
    // A new identity.
    assert_ne!(first.me.sign_key, second.me.sign_key);
}

// ---- Cancelling (bounded, fail-closed) ---------------------------------------------------

#[test]
fn cancel_while_dialing() {
    // A Relay that accepts the connection and never answers.
    let hole = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}", hole.local_addr().unwrap());
    let (_relay, a) = ring();
    let (offer, _) = a.offer();
    let mut o = PairingOffer::parse(&offer).unwrap();
    o.relay_url = url;
    let phone = Phone::with(|c| c.pair.step = Duration::from_secs(1));
    let h = phone.h.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        h.cancel_pairing();
    });
    let started = Instant::now();
    assert_eq!(pair_code(phone.pair(&o.encode())), "cancelled");
    assert!(started.elapsed() < Duration::from_secs(5));
    t.join().unwrap();
    assert!(!phone.path(RING_FILE).exists());
}

#[test]
fn cancel_during_the_handshake() {
    let r = relay();
    let (_relay, a) = ring();
    let (offer, _) = a.offer();
    // Our own offer on this Relay, whose "Desktop" takes the slot and never answers.
    let secret = PairSecret::generate().unwrap();
    let mut o = PairingOffer::parse(&offer).unwrap();
    o.relay_url = r.url();
    o.secret = secret.clone();
    let opts = ottiri_protocol::ring::relay::pair::PairOptions::default();
    let pipe = PairPipe::open(&r.url(), &secret.slot(), &opts).unwrap();
    let phone = Phone::new();
    let h = phone.h.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        h.cancel_pairing();
    });
    let started = Instant::now();
    assert_eq!(pair_code(phone.pair(&o.encode())), "cancelled");
    assert!(started.elapsed() < Duration::from_secs(3));
    t.join().unwrap();
    drop(pipe);
    assert!(!phone.path(RING_FILE).exists());
    // The keys were made before pairing and stay for the next try.
    assert!(phone.path(DEVICE_FILE).exists());
}

#[test]
fn cancel_after_the_desktop_committed_ends_the_call_and_the_join_finishes_by_itself() {
    let (_relay, a) = ring();
    let slot: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
    let s2 = slot.clone();
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::Paired {
                if let Some(h) = s2.lock().unwrap().take() {
                    h.cancel_pairing();
                }
            }
        }))
    });
    *slot.lock().unwrap() = Some(phone.h.clone());
    let (offer, _) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled");
    let before = Store::new(phone.dir.path().to_path_buf())
        .load_device()
        .unwrap()
        .unwrap();
    // The Desktop added it: nothing is left half done, and the keys are the same.
    assert!(a.head().member(&before.sign_key).is_some());
    wait_until("the join finished", T, || {
        matches!(phone.h.status(), DeviceStatus::Paired { ref ring, .. }
            if ring.me.sign_key == before.sign_key.to_b64())
    });
    assert!(phone.path(RING_FILE).exists());
}

#[test]
fn pair_racing_forget_leaves_nothing() {
    let (_relay, a) = ring();
    let slot: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
    let s2 = slot.clone();
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::Paired {
                if let Some(h) = s2.lock().unwrap().take() {
                    // forget() bumps the generation when it is first polled.
                    std::thread::spawn(move || block_on(h.forget()));
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }))
    });
    *slot.lock().unwrap() = Some(phone.h.clone());
    let (offer, _) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled");
    forget_ran(&phone);
}

/// Waits for the `forget` a hook started: it wipes the files first and clears the state
/// after, so the files alone do not say it is done.
fn forget_ran(phone: &Phone) {
    wait_until("forget ran", T, || {
        phone.h.status() == unpaired() && !phone.path(DEVICE_FILE).exists()
    });
    assert!(!phone.path(RING_FILE).exists());
}

// ---- The commit gate ---------------------------------------------------------------------

fn hooked_phone(on_persist: impl Fn(Arc<ottiri_ffi::RingHandle>) + Send + Sync + 'static) -> Phone {
    let slot: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
    let s2 = slot.clone();
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::Persisting {
                if let Some(h) = s2.lock().unwrap().take() {
                    on_persist(h);
                }
            }
        }))
    });
    *slot.lock().unwrap() = Some(phone.h.clone());
    phone
}

#[test]
fn cancel_during_persistence_comes_wholly_after_the_commit() {
    let (_relay, a) = ring();
    let phone = hooked_phone(|h| {
        // Blocks on the gate until the chain is in place.
        std::thread::spawn(move || h.cancel_pairing());
        std::thread::sleep(Duration::from_millis(300));
    });
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("the commit wins");
    assert!(phone.path(RING_FILE).exists());
    assert!(matches!(phone.h.status(), DeviceStatus::Paired { ring, .. } if ring == s));
    // No staging file left behind.
    assert!(!phone.path(".ring.json.tmp").exists());
}

#[test]
fn committed_pairing_survives_a_late_cancel_or_disconnect() {
    for disconnect in [false, true] {
        let (_relay, a) = ring();
        let (completed_tx, completed_rx) = std::sync::mpsc::channel();
        let phone = hooked_phone(move |h| {
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let completed = completed_tx.clone();
            std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                if disconnect {
                    block_on(h.disconnect());
                } else {
                    h.cancel_pairing();
                }
                completed.send(()).unwrap();
            });
            // The pairing holds the commit gate: the other call has started, but comes
            // after the commit.
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let (offer, _) = a.offer();
        phone.pair(&offer).expect("the commit wins");
        completed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(phone.path(RING_FILE).exists());
        assert!(matches!(phone.h.status(), DeviceStatus::Paired { .. }));
    }
}

#[test]
fn forget_during_persistence_runs_after_it_and_leaves_nothing() {
    let (_relay, a) = ring();
    let phone = hooked_phone(|h| {
        std::thread::spawn(move || block_on(h.forget()));
        std::thread::sleep(Duration::from_millis(300));
    });
    let (offer, _) = a.offer();
    phone.pair(&offer).expect("the commit wins");
    forget_ran(&phone);
}

#[test]
fn stale_attachment_cannot_cancel_current_pairing_at_commit() {
    let (_relay, a) = ring();
    let stale: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
    let callback = stale.clone();
    let phone = Phone::with(move |cfg| {
        cfg.hook = Some(Arc::new(move |phase| {
            if phase == Phase::Paired {
                callback.lock().unwrap().as_ref().unwrap().cancel_pairing();
            }
        }));
    });
    *stale.lock().unwrap() = Some(phone.h.clone());
    let current =
        ottiri_ffi::RingHandle::open_with(phone_config(phone.dir.path()), phone.rec.clone())
            .unwrap();
    let (offer, _) = a.offer();
    let result = block_on(current.pair(offer, "current phone".into()));
    // Remove the retained handle before assertion to avoid extending the fixture lifetime.
    stale.lock().unwrap().take();
    assert!(result.is_ok());
}

#[test]
fn attachment_replacement_between_lease_check_and_reservation_rejects_old_pair() {
    let (_relay, a) = ring();
    let current: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
    let replaced = current.clone();
    let phone = Phone::with(move |cfg| {
        let dir = cfg.data_dir.clone();
        cfg.hook = Some(Arc::new(move |phase| {
            if phase == Phase::BeforePairReservation && replaced.lock().unwrap().is_none() {
                *replaced.lock().unwrap() = Some(replacement_handle(&dir));
            }
        }));
    });
    let (offer, _) = a.offer();
    assert_eq!(pair_code(phone.pair(&offer)), "cancelled");
    assert!(!phone.path(RING_FILE).exists());
    let handle = current.lock().unwrap().as_ref().unwrap().clone();
    let result = block_on(handle.pair(offer, "current phone".into()));
    current.lock().unwrap().take();
    result.expect("replacement can reserve");
}

fn replacement_handle(dir: &std::path::Path) -> Arc<ottiri_ffi::RingHandle> {
    ottiri_ffi::RingHandle::open_with(phone_config(dir), Arc::new(Recorder::default())).unwrap()
}

#[test]
fn cancel_after_the_final_check_and_before_admission_wins() {
    for by in ["cancel", "lease"] {
        let (_relay, a) = ring();
        let slot: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
        let callback = slot.clone();
        let phone = Phone::with(move |cfg| {
            let data_dir = cfg.data_dir.clone();
            cfg.hook = Some(Arc::new(move |phase| {
                if phase != Phase::BeforeCommitAdmission {
                    return;
                }
                let handle = callback.lock().unwrap().as_ref().unwrap().clone();
                match by {
                    "cancel" => handle.cancel_pairing(),
                    "lease" => {
                        ottiri_ffi::RingHandle::open_with(
                            phone_config(&data_dir),
                            Arc::new(Recorder::default()),
                        )
                        .unwrap();
                    }
                    _ => unreachable!(),
                }
            }));
        });
        *slot.lock().unwrap() = Some(phone.h.clone());
        let (offer, _) = a.offer();
        let result = phone.pair(&offer);
        slot.lock().unwrap().take();
        assert_eq!(pair_code(result), "cancelled", "{by}");
        assert!(!phone.path(RING_FILE).exists());
    }
}

#[test]
fn cancel_during_admitted_persistence_does_not_wait_and_the_commit_wins() {
    let (_relay, a) = ring();
    let slot: Arc<std::sync::Mutex<Option<Arc<ottiri_ffi::RingHandle>>>> = Arc::default();
    let callback = slot.clone();
    let phone = Phone::with(move |cfg| {
        cfg.hook = Some(Arc::new(move |phase| {
            if phase != Phase::CommitAdmitted {
                return;
            }
            let handle = callback.lock().unwrap().as_ref().unwrap().clone();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                handle.cancel_pairing();
                done_tx.send(()).unwrap();
            });
            // Persistence is paused here; the cancellation must return all the same.
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("a cancellation cannot wait for the disk");
        }));
    });
    *slot.lock().unwrap() = Some(phone.h.clone());
    let (offer, _) = a.offer();
    let result = phone.pair(&offer);
    slot.lock().unwrap().take();
    assert!(result.is_ok(), "{result:?}");
    assert!(phone.path(RING_FILE).exists());
}

// ---- A paired phone and what the Relay delivers ------------------------------------------

/// Signs `roster` as `keys` without [`Roster::sign`]'s own checks, so that a Roster that
/// breaks the rules still carries a genuine signature.
fn sign_unchecked(roster: &Roster, keys: &DeviceKeys, like: &SignedRoster) -> String {
    let prefix = like.token().split('.').next().unwrap();
    let payload = b64::encode(&serde_json::to_vec(roster).unwrap());
    let signed = format!("ottiri-roster-v1\n{payload}");
    let sig = Signer::sign(keys, signed.as_bytes()).unwrap();
    format!("{prefix}.{payload}.{}", b64::encode(&sig))
}

#[test]
fn invalid_successors_are_refused_live_from_genesis_and_from_the_store() {
    let w = World::new();
    let phone = Phone::new();
    let me = key_of(&w.pair(&phone));
    phone.connect();
    let anchor = stored(&phone);
    let head = anchor.head().clone();
    wait_connected(&phone, head.version());
    let desk = w.desktop.keys.clone();
    let at = head.roster().issued_at + 1;
    let valid = testing::enroll_other(&head, &desk, at);
    let unit_of = |m: &Membership, k| m.enrollments.iter().position(|e| e.members == [k]).unwrap();
    type Edit = Box<dyn FnOnce(&mut Roster)>;
    let cases: Vec<(&str, Edit)> = vec![
        (
            "the phone's Noise key altered",
            Box::new(move |r| {
                let p = r.members.iter_mut().find(|x| x.sign_key == me).unwrap();
                p.noise_key = DeviceKeys::generate().unwrap().noise_key();
            }),
        ),
        (
            "the phone's name altered",
            Box::new(move |r| {
                let p = r.members.iter_mut().find(|x| x.sign_key == me).unwrap();
                p.name = "evil".into();
            }),
        ),
        (
            "the phone dropped by an Enroll",
            Box::new(move |r| {
                r.members.retain(|x| x.sign_key != me);
                let i = unit_of(&r.membership, me);
                r.membership.enrollments.remove(i);
            }),
        ),
        (
            "the phone's unit with an earlier baseline",
            Box::new(move |r| {
                let i = unit_of(&r.membership, me);
                r.membership.enrollments[i].enrolled_at -= 1;
            }),
        ),
        (
            "a retired identity nobody had",
            Box::new(|r| r.membership.retired.push(b64::encode(&[99; 32]))),
        ),
        (
            "a new device without its consent",
            Box::new(|r| r.membership.proofs_mut().unwrap().clear()),
        ),
    ];
    let ring = anchor.ring_id().clone();
    let deliver = |token: &str| {
        wait_connected(&phone, head.version());
        let frame = serde_json::json!({ "t": "roster", "roster": token }).to_string();
        assert!(w.relay.inject(&ring, &me, &frame), "delivered");
    };
    for (what, edit) in cases {
        let mut roster = valid.roster().clone();
        edit(&mut roster);
        // Correctly signed by the Desktop: only what it says is wrong (the control is the
        // valid version below, signed the same way).
        let token = sign_unchecked(&roster, &desk, &valid);
        if let Ok(parsed) = SignedRoster::parse(&token) {
            assert!(
                anchor.clone().accept(&[parsed]).is_err(),
                "{what}: accepted"
            );
        }
        let all: Vec<String> = anchor
            .versions()
            .iter()
            .map(|r| r.token().to_string())
            .chain([token.clone()])
            .collect();
        assert!(
            RosterChain::from_tokens(&all).is_err(),
            "{what}: from genesis"
        );
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_path_buf());
        store.ensure_dir().unwrap();
        let body = serde_json::json!({ "v": 1, "tokens": all });
        std::fs::write(dir.path().join(RING_FILE), body.to_string()).unwrap();
        assert!(store.load_chain().is_err(), "{what}: from the store");
        // Live: the Relay pushes it to the phone's Connector as a new head.
        deliver(&token);
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(phone.h.snapshot().roster_version, head.version(), "{what}");
        assert_eq!(stored(&phone), anchor, "{what}: persisted");
    }
    let token = sign_unchecked(valid.roster(), &desk, &valid);
    deliver(&token);
    phone.rec.wait("the phone takes the valid version", |s| {
        s.roster_version == head.version() + 1
    });
    wait_until("the phone keeps it", T, || {
        stored(&phone).head().token() == token
    });
}
