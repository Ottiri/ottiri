//! The phone and its Ring: it adds a machine by its eight words, removes any unit (itself
//! included), learns its own removal from the Relay's signed history, joins without a
//! confirmation and finishes an interrupted join by itself; one change at a time, journals
//! cleared last, crash cuts at every boundary.
//!
//! Against the production Relay on workerd (`computers`) with real Computers; the phone is
//! the app's `RingHandle`.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;
mod computers;

use common::*;
use computers::fault_proxy::{Fault, FaultProxy};
use computers::*;
use ottiri_ffi::store::{Store, ASIDE_FILE, DEVICE_FILE, JOIN_FILE, PENDING_FILE, RING_FILE};
use ottiri_ffi::vault::{SeedVault, VaultError, Wrapped};
use ottiri_ffi::{
    ApprovedView, AsideReason, DeviceStatus, FfiError, KeyProtection, Link, MachineKind, OpOutcome,
    PendingOpKind, Phase, RingHandle,
};
use ottiri_hostlink::ring::adoption::AdoptionOutcome;
use ottiri_protocol::ring::device_code::DeviceCode;
use ottiri_protocol::ring::SignKey;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---- Helpers -------------------------------------------------------------------------

/// A created Ring (Computer `a`) with the phone paired and connected.
fn ring_with_phone(
    relay: &Workerd,
    tweak: impl FnOnce(&mut ottiri_ffi::Config),
) -> (Computer, Phone, SignKey) {
    ring_with_phone_at(&relay.url(), tweak)
}

/// [`ring_with_phone`] whose Ring names `url` as its Relay (a fault proxy).
fn ring_with_phone_at(
    url: &str,
    tweak: impl FnOnce(&mut ottiri_ffi::Config),
) -> (Computer, Phone, SignKey) {
    let a = Computer::on(url, |_| {});
    a.create();
    let (offer, _) = a.offer();
    let phone = Phone::with(tweak);
    let s = phone.pair(&offer).expect("the phone pairs");
    phone.connect();
    wait_connected(&phone, stored(&phone).head().version());
    (a, phone, key_of(&s))
}

/// Computer `b` starts a GUI join; its eight words.
fn join_offer(b: &Computer) -> (ottiri_hostlink::ring::adoption::JoinOffer, String) {
    let companion = b.companion();
    b.ring.register_companion(&companion).unwrap();
    let offer = b.ring.begin_join(&companion).unwrap();
    let words = offer.code.format().to_string();
    (offer, words)
}

fn approve(phone: &Phone, words: &str) -> Result<ApprovedView, FfiError> {
    block_on(phone.h.approve_device_code(words.to_string()))
}

fn remove(phone: &Phone, id: &str) -> Result<(), FfiError> {
    block_on(phone.h.remove_machine(id.to_string()))
}

fn ring_code<T: std::fmt::Debug>(r: Result<T, FfiError>) -> String {
    match r {
        Err(FfiError::Ring { code }) => code,
        other => panic!("expected a Ring change error, got {other:?}"),
    }
}

/// The phone adds `b` by its words; `b` installs without any confirmation.
fn phone_adds(phone: &Phone, b: &Computer) -> ApprovedView {
    let (offer, words) = join_offer(b);
    let approved = std::thread::scope(|s| {
        let joined = s.spawn(move || offer.wait());
        let approved = approve(phone, &words).expect("the phone approves");
        match joined.join().unwrap().expect("the join ends") {
            AdoptionOutcome::Installed { .. } => {}
            _ => panic!("the join was not installed"),
        }
        approved
    });
    b.connected();
    approved
}

/// The enrollment unit of `key` in the phone's stored head.
fn unit_of(phone: &Phone, key: &SignKey) -> Option<String> {
    stored(phone)
        .head()
        .roster()
        .membership
        .unit_for(key)
        .map(|u| u.id.clone())
}

fn aside_files(phone: &Phone, prefix: &str) -> usize {
    std::fs::read_dir(phone.dir.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(prefix)
        })
        .count()
}

fn wait_status(phone: &Phone, what: &str, f: impl Fn(&DeviceStatus) -> bool) -> DeviceStatus {
    wait_until(what, WAIT, || f(&phone.h.status()));
    phone.h.status()
}

/// A vault that counts `destroy`.
struct CountingVault(Arc<AtomicUsize>);
impl SeedVault for CountingVault {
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
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// ---- Adding a machine by its words ----------------------------------------------------

#[test]
fn phone_approves_computer_words() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |_| {});
    let b = Computer::new(&relay);
    let approved = phone_adds(&phone, &b);
    assert_eq!(approved.kind, MachineKind::Computer);
    assert!(!approved.replaced_standalone);
    assert!(
        approved.names.iter().any(|n| n == "desk"),
        "{:?}",
        approved.names
    );
    // Stored and shown: B's Computer unit holds both its keys.
    let b_key = b.sign_key();
    assert_eq!(
        unit_of(&phone, &b_key).as_deref(),
        Some(approved.enrollment_id.as_str())
    );
    let snap = phone.rec.wait("the phone lists B's computer", |s| {
        s.machines
            .iter()
            .any(|m| m.enrollment_id == approved.enrollment_id)
    });
    let m = snap
        .machines
        .iter()
        .find(|m| m.enrollment_id == approved.enrollment_id)
        .unwrap();
    assert_eq!(m.kind, MachineKind::Computer);
    assert_eq!(m.member_keys.len(), 2);
    assert!(!m.is_me);
    assert!(snap
        .machines
        .iter()
        .any(|m| m.is_me && m.kind == MachineKind::Mobile));
    assert_eq!(snap.pending, None);
    assert!(!phone.path(PENDING_FILE).exists(), "the journal is cleared");
    a.wait_head(stored(&phone).head());
}

/// ADR-0010: the Push Gateway answers `roster_stale` when this phone's chain is behind. The
/// phone reads the chain from its Relay without a connection, and its next registration
/// carries it and verifies.
#[test]
fn refresh_roster_takes_a_newer_chain_without_a_connection() {
    use ottiri_ffi::{GatewayPlatform, GatewayProof};
    use ottiri_protocol::ring::gateway::register_message;
    use ottiri_protocol::ring::{verify, Signature};
    let relay = Workerd::start();
    let (a, phone, key) = ring_with_phone(&relay, |_| {});
    let ring = stored(&phone).ring_id().as_str().to_string();
    let sign = |p: &Phone| {
        block_on(p.h.gateway_request(
            ring.clone(),
            GatewayPlatform::Ios,
            None,
            None,
            now_s(),
            GatewayProof::Grant,
        ))
    };
    block_on(phone.h.disconnect());
    let v0 = stored(&phone).head().version();
    assert_eq!(sign(&phone).unwrap().rosters.len() as u64, v0);
    // The Ring grows while this phone is away.
    let (offer, _) = a.offer();
    let second = Phone::with(|_| {});
    second.pair(&offer).expect("a second phone pairs");
    assert_eq!(stored(&phone).head().version(), v0);
    let v = block_on(phone.h.refresh_roster()).expect("reads the chain");
    assert!(v > v0, "a newer head: {v} after {v0}");
    assert_eq!(stored(&phone).head().version(), v);
    assert_eq!(phone.h.snapshot().roster_version, v);
    let r = sign(&phone).unwrap();
    assert_eq!(r.rosters.len() as u64, v);
    assert_eq!(r.rosters.last().unwrap(), stored(&phone).head().token());
    assert!(verify(
        &key,
        &register_message(&r.request),
        &Signature::parse(&r.sig).unwrap()
    ));
    // Nothing newer: the same version again.
    assert_eq!(block_on(phone.h.refresh_roster()), Ok(v));
    // Connected, the chain is already the Relay's.
    phone.connect();
    wait_connected(&phone, v);
    assert_eq!(block_on(phone.h.refresh_roster()), Ok(v));
}

/// The roster refresh learns, without a connection, that this phone was removed: the
/// membership is set aside as the connection's own check does. Nothing is left to sign a
/// registration with, and this phone's entitlement goes with the Ring.
#[test]
fn refresh_roster_offline_sets_a_removed_phone_aside() {
    use ottiri_ffi::{GatewayPlatform, GatewayProof, OwnEntitlement, Tier};
    let relay = Workerd::start();
    let (a, phone, key) = ring_with_phone(&relay, |_| {});
    let ring = stored(&phone).ring_id().as_str().to_string();
    block_on(phone.h.note_own_entitlement(
        ring.clone(),
        key.to_b64(),
        Some(OwnEntitlement {
            entitlement_ref: format!("grant:phone:{}", key.to_b64()),
            tier: Tier::Push,
            entitled_until: now_s() + 3600,
            lifetime: false,
            store_purchase: false,
            subscription: None,
        }),
    ))
    .unwrap();
    assert!(phone.h.snapshot().own_entitlement.is_some());
    block_on(phone.h.disconnect());
    a.ring
        .remove_member(&key)
        .expect("the desktop removes the phone");
    // Not connected: the phone has not heard of it.
    assert!(matches!(phone.h.status(), DeviceStatus::Paired { .. }));
    let r = block_on(phone.h.refresh_roster());
    assert!(
        matches!(&r, Err(FfiError::Stale { reason }) if reason == "not_a_member"),
        "{r:?}"
    );
    let st = wait_status(&phone, "the phone sets its membership aside", |s| {
        matches!(
            s,
            DeviceStatus::Unpaired {
                notice: Some(_),
                ..
            }
        )
    });
    let DeviceStatus::Unpaired {
        notice: Some(n), ..
    } = st
    else {
        unreachable!()
    };
    assert_eq!(n.reason, AsideReason::Removed);
    assert_eq!(n.ring_id, ring);
    assert_eq!(aside_files(&phone, "ring.json.removed-"), 1);
    assert!(!phone.path(DEVICE_FILE).exists());
    assert!(!phone.path(ottiri_ffi::store::ENTITLEMENT_FILE).exists());
    let s = phone.h.snapshot();
    assert!(s.own_entitlement.is_none() && s.support_id.is_none() && s.ring_id.is_none());
    // The old chain signs nothing any more.
    let signed = block_on(phone.h.gateway_request(
        ring,
        GatewayPlatform::Ios,
        None,
        None,
        now_s(),
        GatewayProof::Grant,
    ));
    assert!(
        matches!(
            signed,
            Err(FfiError::NotPaired) | Err(FfiError::Stale { .. })
        ),
        "{signed:?}"
    );
}

#[test]
fn check_device_code_never_echoes_words() {
    let code = DeviceCode::generate().unwrap();
    let words = code.format().to_string();
    assert_eq!(ottiri_ffi::check_device_code(words.clone()), Ok(()));
    assert_eq!(
        ottiri_ffi::check_device_code(words.replace('-', " ")),
        Ok(())
    );
    let short = words.split('-').take(7).collect::<Vec<_>>().join(" ");
    let e = ottiri_ffi::check_device_code(short).unwrap_err();
    assert_eq!(
        e,
        FfiError::Ring {
            code: "invalid_code".into()
        }
    );
    let mut bad: Vec<&str> = words.split('-').collect();
    bad[3] = "zzzzqqq";
    let e = ottiri_ffi::check_device_code(bad.join("-")).unwrap_err();
    assert_eq!(
        e,
        FfiError::Ring {
            code: "unknown_word".into()
        }
    );
    for w in words.split('-') {
        assert!(!format!("{e:?}{e}").contains(w));
    }
}

#[test]
fn approve_unknown_words_not_found() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |_| {});
    let before = a.head();
    let words = DeviceCode::generate().unwrap().format().to_string();
    assert_eq!(ring_code(approve(&phone, &words)), "not_found");
    assert!(!phone.path(PENDING_FILE).exists());
    assert_eq!(a.head(), before);
    // Invalid words never reach the network.
    assert_eq!(ring_code(approve(&phone, "one two three")), "invalid_code");
}

#[test]
fn approve_reused_words_not_found_after_the_join() {
    let relay = Workerd::start();
    let (_a, phone, _) = ring_with_phone(&relay, |_| {});
    let b = Computer::new(&relay);
    let (offer, words) = join_offer(&b);
    std::thread::scope(|s| {
        let joined = s.spawn(move || offer.wait());
        approve(&phone, &words).expect("first approval");
        joined.join().unwrap().unwrap();
    });
    let head = stored(&phone).head().clone();
    // The joined machine left its code screen: the words lead nowhere and change nothing.
    let code = ring_code(approve(&phone, &words));
    assert!(code == "not_found" || code == "already_used", "{code}");
    assert_eq!(stored(&phone).head(), &head);
}

#[test]
fn approve_offline_returns_offline_stores_nothing() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |_| {});
    block_on(phone.h.disconnect());
    let b = Computer::new(&relay);
    let (offer, words) = join_offer(&b);
    assert_eq!(ring_code(approve(&phone, &words)), "offline");
    assert!(!phone.path(PENDING_FILE).exists());
    // Nobody met B: it still waits for an approver; the Ring did not change.
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        matches!(
            offer.join_status(),
            ottiri_hostlink::ring::adoption::JoinStatus::Waiting
        ),
        "{:?}",
        offer.join_status()
    );
    let before = a.head();
    offer.cancel_join();
    assert_eq!(a.head(), before);
}

#[test]
fn approve_crash_after_publication_resumes_done_on_reconnect() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |c| c.crash_at = Some(Phase::ChangePublished));
    let b = Computer::new(&relay);
    let (offer, words) = join_offer(&b);
    std::thread::scope(|s| {
        let joined = s.spawn(move || offer.wait());
        // Published, then the app "died" before it stored the chain.
        let e = approve(&phone, &words).unwrap_err();
        assert!(matches!(e, FfiError::Internal { .. }), "{e:?}");
        joined.join().unwrap().unwrap();
    });
    assert!(
        phone.path(PENDING_FILE).exists(),
        "the journal survives the cut"
    );
    // No words in the journal.
    let journal = std::fs::read_to_string(phone.path(PENDING_FILE)).unwrap();
    assert!(!journal.contains(&words));
    assert!(!journal.contains(&words.replace('-', " ")));
    let b_key = b.sign_key();
    let phone = phone.restart(|_| {});
    assert!(
        phone.h.snapshot().pending.is_some(),
        "Finishing… after the restart"
    );
    phone.connect();
    let snap = phone.rec.wait("the change settles on connect", |s| {
        s.pending.is_none() && s.outcome.is_some()
    });
    assert!(matches!(
        snap.outcome,
        Some(OpOutcome::Done { kind: PendingOpKind::Approve, ref names }) if names.iter().any(|n| n == "desk")
    ));
    assert!(!phone.path(PENDING_FILE).exists());
    assert!(unit_of(&phone, &b_key).is_some());
    a.wait_head(stored(&phone).head());
    phone.h.dismiss_outcome();
    phone
        .rec
        .wait("the outcome is dismissed", |s| s.outcome.is_none());
}

// ---- Removing ------------------------------------------------------------------------

#[test]
fn phone_removes_computer_unit_both_keys_gone() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |_| {});
    let b = Computer::new(&relay);
    let added = phone_adds(&phone, &b);
    let unit = stored(&phone)
        .head()
        .roster()
        .membership
        .unit(&added.enrollment_id)
        .cloned()
        .unwrap();
    remove(&phone, &added.enrollment_id).expect("removed");
    let head = stored(&phone).head().clone();
    for k in &unit.members {
        assert!(head.member(k).is_none(), "a key of the unit survived");
    }
    assert!(head
        .roster()
        .membership
        .retired
        .contains(&added.enrollment_id));
    assert!(!phone.path(PENDING_FILE).exists());
    phone.rec.wait("the phone no longer lists B", |s| {
        s.machines
            .iter()
            .all(|m| m.enrollment_id != added.enrollment_id)
    });
    a.wait_head(&head);
    // Already gone: done, nothing published.
    remove(&phone, &added.enrollment_id).expect("already removed is done");
    assert_eq!(stored(&phone).head(), &head);
}

#[test]
fn remove_offline_publishes_nothing_even_after_reconnect() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |_| {});
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    block_on(phone.h.disconnect());
    let before = a.head();
    assert_eq!(ring_code(remove(&phone, &a_unit)), "offline");
    assert!(!phone.path(PENDING_FILE).exists());
    phone.connect();
    wait_connected(&phone, before.version());
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(a.head(), before, "nothing was queued");
    assert_eq!(stored(&phone).head(), &before);
}

#[test]
fn remove_crash_after_publication_resumes_done() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |c| c.crash_at = Some(Phase::ChangePublished));
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    let e = remove(&phone, &a_unit).unwrap_err();
    assert!(matches!(e, FfiError::Internal { .. }), "{e:?}");
    assert!(phone.path(PENDING_FILE).exists());
    let phone = phone.restart(|_| {});
    phone.connect();
    phone
        .rec
        .wait("the removal settles", |s| s.pending.is_none());
    assert!(!phone.path(PENDING_FILE).exists());
    assert_eq!(unit_of(&phone, &a_key), None);
    assert!(stored(&phone)
        .head()
        .roster()
        .membership
        .retired
        .contains(&a_unit));
}

#[test]
fn pending_change_settles_on_try_again_without_reconnect() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |c| c.crash_at = Some(Phase::ChangeChainStored));
    let b = Computer::new(&relay);
    let added = phone_adds_crashing(&phone, &b);
    // The chain is stored, the journal is not cleared yet.
    assert!(phone.path(PENDING_FILE).exists());
    assert_eq!(
        unit_of(&phone, &b.sign_key()).as_deref(),
        Some(added.as_str())
    );
    // Busy while it is finishing.
    let words = DeviceCode::generate().unwrap().format().to_string();
    assert_eq!(ring_code(approve(&phone, &words)), "busy");
    let link_before = phone.h.snapshot().link;
    assert!(matches!(link_before, Link::Connected { .. }));
    phone.h.check_pending();
    phone
        .rec
        .wait("settled on Try again", |s| s.pending.is_none());
    assert!(!phone.path(PENDING_FILE).exists());
    let _ = a;
}

/// [`phone_adds`] for a phone that "dies" after publishing: the unit id.
fn phone_adds_crashing(phone: &Phone, b: &Computer) -> String {
    let (offer, words) = join_offer(b);
    std::thread::scope(|s| {
        let joined = s.spawn(move || offer.wait());
        let _ = approve(phone, &words);
        joined.join().unwrap().unwrap();
    });
    unit_of(phone, &b.sign_key()).expect("stored before the cut")
}

// ---- Removing this phone, and being removed -------------------------------------------

/// The Relay takes the removal, and its confirmation is lost with the connection. The signed
/// history says what happened.
#[test]
fn a_self_removal_without_its_confirmation_is_still_known() {
    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let (_a, phone, key) = ring_with_phone_at(&proxy.url(), |_| {});
    let own = unit_of(&phone, &key).unwrap();
    proxy.set_fault(Some(Fault::DeafAfter("roster.put")));
    remove(&phone, &own).expect("removed itself");
    let st = wait_status(&phone, "the phone is unpaired", |s| {
        matches!(s, DeviceStatus::Unpaired { .. })
    });
    assert_eq!(st, unpaired(), "no notice after removing itself");
}

#[test]
fn a_computer_leaving_without_its_confirmation_is_still_known() {
    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let (a, _phone, _) = ring_with_phone_at(&proxy.url(), |_| {});
    proxy.set_fault(Some(Fault::DeafAfter("roster.put")));
    a.ring.remove_member(&a.sign_key()).expect("left the Ring");
    assert!(a.ring.chain().is_none(), "the membership is set aside");
}

#[test]
fn phone_removes_itself_sets_aside_without_notice_new_identity() {
    let relay = Workerd::start();
    let vault_destroyed = Arc::new(AtomicUsize::new(0));
    let counted = vault_destroyed.clone();
    let (a, phone, key) =
        ring_with_phone(&relay, move |c| c.vault = Arc::new(CountingVault(counted)));
    let own = unit_of(&phone, &key).unwrap();
    let snap = phone.h.snapshot();
    assert!(snap
        .machines
        .iter()
        .any(|m| m.is_me && m.enrollment_id == own));
    remove(&phone, &own).expect("removed itself");
    let st = wait_status(&phone, "the phone is unpaired", |s| {
        matches!(s, DeviceStatus::Unpaired { .. })
    });
    assert_eq!(st, unpaired(), "no notice after removing itself");
    assert!(!phone.path(DEVICE_FILE).exists(), "the identity is gone");
    assert!(!phone.path(RING_FILE).exists());
    assert!(!phone.path(ASIDE_FILE).exists());
    assert_eq!(aside_files(&phone, "ring.json.self-"), 1);
    assert!(vault_destroyed.load(Ordering::SeqCst) >= 1);
    wait_until("the desktop no longer lists the phone", WAIT, || {
        a.head().member(&key).is_none()
    });
    // Pairing again makes a new identity.
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("pairs again");
    assert_ne!(key_of(&s), key);
}

#[test]
fn removed_phone_verifies_and_sets_aside_with_notice() {
    let relay = Workerd::start();
    let (a, phone, key) = ring_with_phone(&relay, |_| {});
    let ring = stored(&phone).ring_id().as_str().to_string();
    a.ring
        .remove_member(&key)
        .expect("the desktop removes the phone");
    let st = wait_status(&phone, "the phone sets its membership aside", |s| {
        matches!(
            s,
            DeviceStatus::Unpaired {
                notice: Some(_),
                ..
            }
        )
    });
    let DeviceStatus::Unpaired {
        notice: Some(n),
        joining,
    } = st
    else {
        unreachable!()
    };
    assert_eq!(n.reason, AsideReason::Removed);
    assert_eq!(n.ring_id, ring);
    assert!(!joining);
    assert_eq!(aside_files(&phone, "ring.json.removed-"), 1);
    assert!(!phone.path(DEVICE_FILE).exists());
    // The notice survives a restart, and goes once a pairing makes new keys.
    let phone = phone.restart(|_| {});
    assert!(matches!(
        phone.h.status(),
        DeviceStatus::Unpaired {
            notice: Some(_),
            ..
        }
    ));
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("pairs again");
    assert_ne!(key_of(&s), key);
    assert!(!phone.path(ASIDE_FILE).exists());
}

/// The phone's key as it appears on the wire.
fn wire(key: &SignKey) -> String {
    key.to_b64()
}

fn refusals(proxy: &FaultProxy, key: &str) -> Vec<std::time::Instant> {
    proxy
        .auths(key)
        .into_iter()
        .filter(|s| s.refused)
        .map(|s| s.at)
        .collect()
}

/// The Relay refuses this phone's connection (a real refusal, no signed removal exists):
/// the phone shows "checking", verifies its signed history, stays a member and dials
/// again with backoff (not a tight loop); once admitted it is back.
#[test]
fn relay_refusal_without_evidence_keeps_membership_and_reconnects() {
    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let (_a, phone, key) = ring_with_phone_at(&proxy.url(), |_| {});
    let head = stored(&phone).head().version();
    let k = wire(&key);
    proxy.set_fault(Some(Fault::RefuseAuth {
        keys: vec![k.clone()],
        code: "not_member",
        detail: None,
    }));
    proxy.cut();
    phone.rec.wait("the refusal shows as checking", |s| {
        matches!(s.link, Link::Removed { .. })
    });
    wait_until("refused twice", WAIT, || refusals(&proxy, &k).len() >= 2);
    let r = refusals(&proxy, &k);
    assert!(
        r[1].duration_since(r[0]) >= std::time::Duration::from_millis(100),
        "dialed again after {:?}: a tight loop",
        r[1].duration_since(r[0])
    );
    proxy.set_fault(None);
    wait_connected(&phone, head);
    assert!(matches!(phone.h.status(), DeviceStatus::Paired { .. }));
    assert!(phone.path(DEVICE_FILE).exists());
    assert!(!phone.path(ASIDE_FILE).exists());
}

type OnceAction = Box<dyn Fn() + Send>;

#[test]
fn concurrent_self_removal_ends_unpaired_without_notice() {
    let relay = Workerd::start();
    let (slot, hook) = self_hook(Phase::ChangeStored, |_| {});
    let gate: Arc<Mutex<Option<OnceAction>>> = Arc::new(Mutex::new(None));
    let g2 = gate.clone();
    let (a, phone, key) = ring_with_phone(&relay, move |c| {
        c.hook = Some(Arc::new(move |p| {
            hook(p);
            if p == Phase::ChangeStored {
                if let Some(f) = g2.lock().unwrap().take() {
                    f();
                }
            }
        }))
    });
    bind(&slot, &phone);
    let own = unit_of(&phone, &key).unwrap();
    let ring = a.ring.clone();
    // The Desktop removes the phone between the phone's journal and its publication.
    *gate.lock().unwrap() = Some(Box::new(move || {
        ring.remove_member(&key)
            .expect("the desktop removes the phone");
    }));
    let _ = remove(&phone, &own);
    let st = wait_status(&phone, "the phone is unpaired", |s| {
        matches!(s, DeviceStatus::Unpaired { .. })
    });
    assert_eq!(
        st,
        unpaired(),
        "a pending self-removal ends without the removed notice"
    );
    assert!(!phone.path(DEVICE_FILE).exists());
    assert!(!phone.path(PENDING_FILE).exists());
}

// ---- One change at a time, fenced -------------------------------------------------

#[test]
fn second_change_while_one_runs_is_busy() {
    let relay = Workerd::start();
    let started = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let (s2, r2) = (started.clone(), release.clone());
    let (a, phone, _) = ring_with_phone(&relay, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ChangeStored {
                *s2.0.lock().unwrap() = true;
                s2.1.notify_all();
                let mut go = r2.0.lock().unwrap();
                while !*go {
                    go = r2.1.wait(go).unwrap();
                }
            }
        }))
    });
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    std::thread::scope(|s| {
        let first = s.spawn(|| remove(&phone, &a_unit));
        {
            let mut st = started.0.lock().unwrap();
            while !*st {
                st = started.1.wait(st).unwrap();
            }
        }
        // A double tap, and an approval meanwhile.
        assert_eq!(ring_code(remove(&phone, &a_unit)), "busy");
        let words = DeviceCode::generate().unwrap().format().to_string();
        assert_eq!(ring_code(approve(&phone, &words)), "busy");
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        first.join().unwrap().expect("the first removal");
    });
    assert_eq!(unit_of(&phone, &a_key), None);
}

#[test]
fn background_during_prepare_cancels_before_publication() {
    let relay = Workerd::start();
    let (slot, hook) = self_hook(Phase::ChangePrepared, |h| {
        block_on(h.disconnect());
    });
    let (a, phone, _) = ring_with_phone(&relay, move |c| c.hook = Some(hook));
    bind(&slot, &phone);
    let before = a.head();
    let b = Computer::new(&relay);
    let (offer, words) = join_offer(&b);
    assert_eq!(ring_code(approve(&phone, &words)), "cancelled");
    assert!(!phone.path(PENDING_FILE).exists(), "nothing journaled");
    offer.cancel_join();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(a.head(), before, "nothing was published");
}

#[test]
fn attachment_replaced_during_prepare_cancels() {
    let relay = Workerd::start();
    let dir: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::new(Mutex::new(None));
    let d2 = dir.clone();
    let reopened: Arc<Mutex<Vec<Arc<RingHandle>>>> = Arc::default();
    let r2 = reopened.clone();
    let (a, phone, key) = ring_with_phone(&relay, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ChangePrepared {
                let path = d2.lock().unwrap().clone().unwrap();
                let cfg = phone_config(&path);
                // A new JS runtime attaches to the same store (the app reloaded).
                let h = RingHandle::open_with(cfg, Arc::new(Recorder::default())).unwrap();
                r2.lock().unwrap().push(h);
            }
        }))
    });
    *dir.lock().unwrap() = Some(phone.dir.path().to_path_buf());
    let before = a.head();
    let own = unit_of(&phone, &key).unwrap();
    assert_eq!(ring_code(remove(&phone, &own)), "cancelled");
    assert!(!phone.path(PENDING_FILE).exists());
    assert_eq!(a.head(), before);
    assert!(phone.path(DEVICE_FILE).exists());
}

// ---- Crash cuts -------------------------------------------------------------------

#[test]
fn crash_before_the_journal_publishes_nothing() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |c| c.crash_at = Some(Phase::ChangePrepared));
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    let before = a.head();
    assert!(remove(&phone, &a_unit).is_err());
    assert!(!phone.path(PENDING_FILE).exists());
    let phone = phone.restart(|_| {});
    phone.connect();
    wait_connected(&phone, before.version());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(a.head(), before);
}

#[test]
fn crash_after_the_journal_before_publication_settles_not_done_or_done() {
    let relay = Workerd::start();
    let (a, phone, _) = ring_with_phone(&relay, |c| c.crash_at = Some(Phase::ChangeStored));
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    assert!(remove(&phone, &a_unit).is_err());
    assert!(phone.path(PENDING_FILE).exists());
    let phone = phone.restart(|_| {});
    phone.connect();
    // The head is still the record's predecessor: resume re-sends the identical signed
    // candidate (the user's own action), never a new one.
    phone.rec.wait("settled", |s| s.pending.is_none());
    assert!(!phone.path(PENDING_FILE).exists());
    assert_eq!(unit_of(&phone, &a_key), None);
}

#[test]
fn crash_after_the_aside_marker_finishes_at_start() {
    // The cut exactly: a paired phone whose app died right after the set-aside marker was
    // written (the keys and the chain still on disk). In a live app the removal check
    // finishes it at once; here nothing runs until the next start, which must finish it.
    let relay = Workerd::start();
    let (_a, phone, key) = ring_with_phone(&relay, |_| {});
    let ring = stored(&phone).ring_id().as_str().to_string();
    let dir = phone.dir.path().to_path_buf();
    phone.h.dispose();
    let Phone { dir: tmp, h, .. } = phone;
    drop(h);
    wait_until("the old owner is gone", WAIT, || {
        Store::new(dir.clone()).lock().is_ok()
    });
    Store::new(dir.clone())
        .begin_set_aside(&ottiri_ffi::store::AsideFile {
            v: 1,
            reason: "self".into(),
            ring_id: ring,
            at_ms: 7,
        })
        .unwrap();
    assert!(dir.join(DEVICE_FILE).exists() && dir.join(RING_FILE).exists());
    let cfg = phone_config(&dir);
    let rec = Arc::new(Recorder::default());
    let h = RingHandle::open_with(cfg, rec.clone()).unwrap();
    let phone = Phone { dir: tmp, rec, h };
    assert_eq!(phone.h.status(), unpaired());
    assert!(
        !phone.path(DEVICE_FILE).exists(),
        "old keys are never reusable"
    );
    assert!(!phone.path(RING_FILE).exists());
    assert!(!phone.path(ASIDE_FILE).exists());
    assert_eq!(aside_files(&phone, "ring.json.self-"), 1);
    let _ = key;
}

// ---- Joining without confirmation; the phone's own join finishes by itself ---------

#[test]
fn phone_cancel_after_consent_never_declines() {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    a.create();
    let (offer, ev) = a.offer();
    let calls = Arc::new(AtomicUsize::new(0));
    // Cancelled right after the consent (the join record is stored, the proofs leave).
    let (slot, hook) = self_hook(Phase::JoinRecorded, |h| h.cancel_pairing());
    let phone = Phone::with(|c| c.hook = Some(hook));
    bind(&slot, &phone);
    calls.fetch_add(1, Ordering::SeqCst);
    let r = phone.pair(&offer);
    // Cancelled here, but the consent was given: the join finishes by itself.
    let st = wait_status(&phone, "the join finishes by itself", |s| {
        matches!(s, DeviceStatus::Paired { .. })
    });
    let DeviceStatus::Paired { ring, .. } = st else {
        unreachable!()
    };
    if let Ok(s) = r {
        assert_eq!(s.me.sign_key, ring.me.sign_key);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "pair() was called once");
    assert!(!phone.path(JOIN_FILE).exists());
    wait_until("the desktop lists the phone", WAIT, || {
        a.head()
            .member(&SignKey::parse(&ring.me.sign_key).unwrap())
            .is_some()
    });
    // The Desktop never heard a decline or a cancellation.
    let events = ev.0.lock().unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ottiri_hostlink::ring::PairingEvent::Failed { .. })),
        "{events:?}"
    );
}

#[test]
fn join_cut_after_proofs_finishes_after_restart() {
    let relay = Workerd::start();
    let a = Computer::new(&relay);
    a.create();
    let (offer, _) = a.offer();
    // The app dies after its proofs left and before it stored the chain.
    let (slot, hook) = self_hook(Phase::Paired, |h| h.dispose());
    let phone = Phone::with(|c| c.hook = Some(hook));
    bind(&slot, &phone);
    assert!(phone.pair(&offer).is_err());
    assert!(phone.path(JOIN_FILE).exists(), "the join record survives");
    assert!(!phone.path(RING_FILE).exists());
    let phone = phone.restart(|_| {});
    let st = wait_status(&phone, "reconciled at start", |s| {
        matches!(s, DeviceStatus::Paired { .. })
    });
    assert!(matches!(st, DeviceStatus::Paired { .. }));
    assert!(!phone.path(JOIN_FILE).exists());
    let key = SignKey::parse(&phone.h.snapshot().me.unwrap().sign_key).unwrap();
    assert_mobile_unit(&stored(&phone), &key);
}

#[test]
fn join_cut_before_publication_returns_to_pair_after_expiry() {
    let relay = Workerd::start();
    let proxy = Arc::new(Proxy::start(relay.port));
    let a = Computer::on(&proxy.url(), |c| {
        c.pair_ttl = std::time::Duration::from_secs(6)
    });
    a.create();
    let before = a.head();
    let (offer, _) = a.offer();
    let p2 = proxy.clone();
    // Once the phone consented, the pairing pipe is cut: the Desktop never gets the
    // phone's proof and publishes nothing.
    let phone = Phone::with(move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::JoinRecorded {
                p2.set(Rule::CutPairDownstream { from: 0 });
            }
        }))
    });
    assert!(phone.pair(&offer).is_err());
    assert!(proxy.fired());
    proxy.set(Rule::Pass);
    // Unknown here: finishing (the approver could still publish until the code expires).
    assert_eq!(
        phone.h.status(),
        DeviceStatus::Unpaired {
            notice: None,
            joining: true
        }
    );
    assert!(phone.path(JOIN_FILE).exists());
    // A second pairing is refused while the first may still land.
    let (again, _) = a.offer();
    assert_eq!(phone.pair(&again), Err(FfiError::Busy));
    // The app dies meanwhile: at the next start the phone shows Finishing at once (the
    // record is read at open), never the plain Pair form.
    let phone = phone.restart(|_| {});
    assert!(matches!(
        phone.h.status(),
        DeviceStatus::Unpaired { joining: true, .. }
    ));
    // Not enrolled once the code expired: back to Pair with the "not done" notice, no
    // second scan needed.
    let st = wait_status(&phone, "back to Pair after the expiry", |s| {
        matches!(s, DeviceStatus::Unpaired { joining: false, .. })
    });
    let DeviceStatus::Unpaired {
        notice: Some(n), ..
    } = st
    else {
        panic!("dropped silently: {st:?}");
    };
    assert_eq!(n.reason, AsideReason::JoinNotDone);
    assert!(!phone.path(JOIN_FILE).exists());
    assert_eq!(a.head(), before);
    // A new pairing clears the notice.
    let (again, _) = a.offer();
    phone.pair(&again).expect("pairs with a new code");
    assert!(matches!(phone.h.status(), DeviceStatus::Paired { .. }));
}

// ---- Review round: lost acknowledgements, cancellation, durability, attachments --------

/// The Relay takes the removal, its acknowledgement never reaches the phone and the Relay
/// stays unreachable past the publication's deadline (a lost answer the protocol cannot
/// recover by reconnecting): `uncertain`, journaled, then settled by itself once the phone
/// is connected again.
#[test]
fn remove_lost_ack_resumes_done() {
    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let (a, phone, _) = ring_with_phone_at(&proxy.url(), |_| {});
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    proxy.set_fault(Some(Fault::DeafAfter("roster.put")));
    proxy.set_down(true);
    let r = remove(&phone, &a_unit);
    assert!(phone.path(PENDING_FILE).exists());
    proxy.set_fault(None);
    proxy.set_down(false);
    match r {
        Err(FfiError::Ring { code }) => assert_eq!(code, "uncertain"),
        Ok(()) => panic!("the acknowledgement was not lost"),
        Err(e) => panic!("{e:?}"),
    }
    phone.rec.wait("settled by itself", |s| s.pending.is_none());
    assert!(!phone.path(PENDING_FILE).exists());
    assert_eq!(unit_of(&phone, &a_key), None);
}

/// The Enroll lands at the Relay, its acknowledgement is lost: settled by itself as done.
#[test]
fn approve_lost_ack_resumes_done() {
    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let (_a, phone, _) = ring_with_phone_at(&proxy.url(), |_| {});
    let b = Computer::on(&proxy.url(), |_| {});
    let (offer, words) = join_offer(&b);
    proxy.set_fault(Some(Fault::DeafAfter("roster.put")));
    let r = std::thread::scope(|s| {
        let joined = s.spawn(move || offer.wait());
        let r = approve(&phone, &words);
        let _ = joined.join();
        r
    });
    proxy.set_fault(None);
    assert_eq!(ring_code(r), "uncertain");
    phone.rec.wait("settled by itself", |s| {
        s.pending.is_none() && matches!(s.outcome, Some(OpOutcome::Done { .. }))
    });
    // B's Computer unit is in the stored head (B itself never heard the answer).
    let machines = phone.h.snapshot().machines;
    assert_eq!(
        machines
            .iter()
            .filter(|m| m.kind == MachineKind::Computer)
            .count(),
        2
    );
    assert!(!phone.path(PENDING_FILE).exists());
}

/// Locking during preparation (the app calls cancel_approval) cancels the native change
/// before it publishes: for a removal and for an approval.
#[test]
fn lock_during_preparation_publishes_nothing() {
    let relay = Workerd::start();
    let (slot, hook) = self_hook(Phase::ChangePrepared, |h| h.cancel_approval());
    let (a, phone, _) = ring_with_phone(&relay, move |c| c.hook = Some(hook));
    bind(&slot, &phone);
    let before = a.head();
    let a_unit = unit_of(&phone, &a.sign_key()).unwrap();
    assert_eq!(ring_code(remove(&phone, &a_unit)), "cancelled");
    assert!(!phone.path(PENDING_FILE).exists());
    let b = Computer::new(&relay);
    let (offer, words) = join_offer(&b);
    assert_eq!(ring_code(approve(&phone, &words)), "cancelled");
    assert!(!phone.path(PENDING_FILE).exists());
    offer.cancel_join();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(a.head(), before, "nothing was published");
    assert_eq!(stored(&phone).head(), &before);
}

/// A failed `ring.json` write keeps the journal, even when a roster event already
/// put the newer chain in memory; once writes work, the change settles and is stored.
#[test]
fn chain_write_failure_keeps_the_journal() {
    let relay = Workerd::start();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = fail.clone();
    let (a, phone, _) = ring_with_phone(&relay, move |c| {
        c.fail_chain_writes = Some(f2.clone());
        let f3 = f2.clone();
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ChangeStored {
                f3.store(true, Ordering::SeqCst);
            }
        }));
    });
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    let before = stored(&phone).head().clone();
    let e = remove(&phone, &a_unit).unwrap_err();
    assert!(matches!(e, FfiError::Storage { .. }), "{e:?}");
    assert!(phone.path(PENDING_FILE).exists(), "the journal is kept");
    assert_eq!(stored(&phone).head(), &before, "nothing newer on disk");
    fail.store(false, Ordering::SeqCst);
    phone.h.check_pending();
    // The snapshot may already show no pending change while the record is kept (the
    // failed write ended the attempt): wait for the record itself to go.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while phone.path(PENDING_FILE).exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "settled once writes work"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    phone
        .rec
        .wait("settled once writes work", |s| s.pending.is_none());
    assert_eq!(unit_of(&phone, &a_key), None);
}

/// A result that arrives after the attachment was replaced (the app reloaded) stays
/// journaled; the new attachment settles it.
#[test]
fn attachment_replaced_after_publication_stays_journaled() {
    let relay = Workerd::start();
    let dir: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::new(Mutex::new(None));
    let reopened: Arc<Mutex<Vec<Arc<RingHandle>>>> = Arc::default();
    // The settlement under the new lease passes `ChangePublished` before it clears the
    // record: it waits there until the test lets it go, so the old attachment's call can be
    // judged alone.
    let gate: Arc<(Mutex<bool>, std::sync::Condvar)> = Arc::default();
    let held = Arc::new(AtomicUsize::new(0));
    let (d2, r2, g2, h2) = (dir.clone(), reopened.clone(), gate.clone(), held.clone());
    let (a, phone, _) = ring_with_phone(&relay, move |c| {
        let once = std::sync::atomic::AtomicBool::new(false);
        c.hook = Some(Arc::new(move |p| {
            if p != Phase::ChangePublished {
                return;
            }
            if !once.swap(true, Ordering::SeqCst) {
                // The old attachment's publication: the app reloads now.
                let path = d2.lock().unwrap().clone().unwrap();
                let cfg = phone_config(&path);
                let h = RingHandle::open_with(cfg, Arc::new(Recorder::default())).unwrap();
                r2.lock().unwrap().push(h);
                return;
            }
            // A settlement: held until released (bounded, so a failed test cannot hang it).
            h2.fetch_add(1, Ordering::SeqCst);
            let (open, cv) = &*g2;
            let _ = cv
                .wait_timeout_while(open.lock().unwrap(), WAIT * 3, |open| !*open)
                .unwrap();
        }))
    });
    *dir.lock().unwrap() = Some(phone.dir.path().to_path_buf());
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    assert_eq!(ring_code(remove(&phone, &a_unit)), "uncertain");
    // The core settles the record under the new lease at once; it is held before it clears
    // anything, so the file here is the old attachment's doing alone.
    wait_until("the settlement reaches its hold", WAIT, || {
        held.load(Ordering::SeqCst) > 0
    });
    assert!(
        phone.path(PENDING_FILE).exists(),
        "the old attachment cleared nothing"
    );
    {
        let (open, cv) = &*gate;
        *open.lock().unwrap() = true;
        cv.notify_all();
    }
    let h2 = reopened.lock().unwrap()[0].clone();
    block_on(h2.connect()).unwrap();
    h2.check_pending();
    wait_until("the new attachment settles it", WAIT, || {
        !phone.path(PENDING_FILE).exists()
    });
    assert_eq!(unit_of(&phone, &a_key), None);
}

/// Another change takes the slot between the phone's journal and its publication: the
/// retry's fresh candidate is journaled before it is sent (resume judges what may land).
#[test]
fn conflict_retry_journals_the_replacement_first() {
    let relay = Workerd::start();
    let ring: Arc<Mutex<Option<Arc<ottiri_hostlink::ring::DesktopRing>>>> = Arc::default();
    let victim: Arc<Mutex<Option<SignKey>>> = Arc::default();
    let (r2, v2) = (ring.clone(), victim.clone());
    let (a, phone, _) = ring_with_phone(&relay, move |c| {
        c.crash_at = Some(Phase::ChangePublished);
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ChangeStored {
                if let (Some(r), Some(k)) = (r2.lock().unwrap().take(), v2.lock().unwrap().take()) {
                    r.remove_member(&k).expect("A removes another phone first");
                }
            }
        }))
    });
    // A second phone to be removed by A meanwhile.
    let (offer, _) = a.offer();
    let other = Phone::with(|_| {});
    let other_key = key_of(&other.pair(&offer).unwrap());
    a.wait_head(&stored(&other).head().clone());
    phone.rec.wait("the phone sees the second phone", |s| {
        s.roster_version == stored(&other).head().version()
    });
    let journaled_before = stored(&phone).head().version() + 1;
    *ring.lock().unwrap() = Some(a.ring.clone());
    *victim.lock().unwrap() = Some(other_key);
    let a_key = a.sign_key();
    let a_unit = unit_of(&phone, &a_key).unwrap();
    // Published (after the retry), then the app "dies" before storing the chain.
    assert!(remove(&phone, &a_unit).is_err());
    let f: serde_json::Value =
        serde_json::from_slice(&std::fs::read(phone.path(PENDING_FILE)).unwrap()).unwrap();
    let op: ottiri_protocol::ring::relay::remove::RemovalOp =
        serde_json::from_value(f["op"].clone()).unwrap();
    assert_eq!(
        op.candidate().unwrap().version(),
        journaled_before + 1,
        "the stored record is the retry's candidate, not the original"
    );
    let phone = phone.restart(|_| {});
    phone.connect();
    phone.rec.wait("settled", |s| s.pending.is_none());
    assert_eq!(unit_of(&phone, &a_key), None);
}

// ---- Pairing again in the same process -------------------------------------

/// Removed by the Desktop while the app runs: Pair again with a fresh code in the SAME
/// process (one handle) pairs at once, with a new identity.
#[test]
fn removed_then_pair_again_in_the_same_process() {
    let relay = Workerd::start();
    let (a, phone, key) = ring_with_phone(&relay, |_| {});
    a.ring
        .remove_member(&key)
        .expect("the desktop removes the phone");
    wait_status(&phone, "set aside with the notice", |s| {
        matches!(
            s,
            DeviceStatus::Unpaired {
                notice: Some(_),
                ..
            }
        )
    });
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("pairs again in the same process");
    assert_ne!(key_of(&s), key);
    phone.connect();
    wait_connected(&phone, stored(&phone).head().version());
}

/// The app dies after its proofs left while the Desktop's publication is still on its way:
/// at the next start the phone shows Finishing, and once the publication lands it is
/// installed by itself.
#[test]
fn join_death_while_the_desktop_publishes_later_finishes_after_restart() {
    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let a = Computer::on(&proxy.url(), |_| {});
    a.create();
    let (offer, _) = a.offer();
    let phone = Phone::with(|_| {});
    // The Desktop's Enroll publication is held at the proxy.
    proxy.set_fault(Some(Fault::HoldFrom("roster.put")));
    let dir = phone.dir.path().to_path_buf();
    let h = phone.h.clone();
    let pairing = std::thread::spawn(move || block_on(h.pair(offer, "Pixel test".into())));
    wait_until("the Desktop's publication is held", WAIT, || {
        proxy.holding()
    });
    assert!(
        dir.join(JOIN_FILE).exists(),
        "the join record precedes the proofs"
    );
    // The app dies (its handle goes) while nothing has landed yet.
    phone.h.dispose();
    let _ = pairing.join();
    let phone = phone.restart(|_| {});
    assert!(matches!(
        phone.h.status(),
        DeviceStatus::Unpaired { joining: true, .. }
    ));
    proxy.release();
    let st = wait_status(&phone, "installed by itself", |s| {
        matches!(s, DeviceStatus::Paired { .. })
    });
    assert!(matches!(st, DeviceStatus::Paired { .. }));
    assert!(!phone.path(JOIN_FILE).exists());
}

/// Self-removal, then Pair again in the same process.
#[test]
fn self_removed_then_pair_again_in_the_same_process() {
    let relay = Workerd::start();
    let (a, phone, key) = ring_with_phone(&relay, |_| {});
    let own = unit_of(&phone, &key).unwrap();
    remove(&phone, &own).expect("removed itself");
    wait_status(&phone, "unpaired", |s| *s == unpaired());
    let (offer, _) = a.offer();
    let s = phone.pair(&offer).expect("pairs again in the same process");
    assert_ne!(key_of(&s), key);
    phone.connect();
    wait_connected(&phone, stored(&phone).head().version());
}
