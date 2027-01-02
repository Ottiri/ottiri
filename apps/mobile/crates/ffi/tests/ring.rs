//! A paired phone on the Relay: its Hosts, their Terminals, presence, removal, protocol
//! mismatches, the keys at rest and the handle's lifecycle.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::store::{Store, DEVICE_FILE, RING_FILE};
use ottiri_ffi::vault::{self, soft::SoftVault, SeedVault, VaultError};
use ottiri_ffi::{
    DeviceStatus, FfiError, HostSession, Link, Phase, PresenceView, RingHandle, UpdateSide,
};
use ottiri_protocol::msg::ProtocolRange;
use ottiri_protocol::ring::{b64, SignKey};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

fn paired(w: &World) -> Phone {
    paired_with(w, |_| {})
}

fn paired_with(w: &World, tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> Phone {
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone
}

fn daemon_host(s: &ottiri_ffi::RingSnapshot) -> Option<ottiri_ffi::HostView> {
    s.hosts.first().cloned()
}

#[test]
fn snapshot_lists_daemon_host_online_with_terminals() {
    let w = World::new();
    let mut desk = w.desk();
    let cwd = w.home.project("p");
    let t1 = desk.open_agent(&cwd, "first");
    let phone = paired(&w);
    phone.connect();
    let s = phone.rec.wait("the host ready with its terminal", |s| {
        daemon_host(s).is_some_and(|h| h.session == HostSession::Ready && h.terminals.len() == 1)
    });
    assert!(matches!(s.link, Link::Connected { limited: false }));
    let h = daemon_host(&s).unwrap();
    assert_eq!(h.member.sign_key, w.daemon.sign_key.to_b64());
    assert!(matches!(h.member.presence, PresenceView::Online { .. }));
    let d = h.daemon.unwrap();
    assert_eq!(d.protocol, 1);
    let t = &h.terminals[0];
    assert_eq!(t.id, t1);
    assert_eq!(t.agent.as_deref(), Some("claude"));
    assert_eq!(t.title.as_deref(), Some("first"));
    // Its folder is in no repository, whatever the old name in its meta says.
    assert_eq!((&t.project, &t.project_name), (&None, &None));
    assert!(s.me.as_ref().is_some_and(|m| m.is_me));
    assert!(s.members.len() >= 3);
    // A second Terminal shows up within seconds; closing one too.
    let t2 = desk.open_agent(&cwd, "second");
    phone.rec.wait("two terminals", |s| {
        daemon_host(s).is_some_and(|h| h.terminals.iter().any(|t| t.id == t2))
    });
    desk.close(&t1);
    phone.rec.wait("the first one gone", |s| {
        daemon_host(s).is_some_and(|h| h.terminals.len() == 1 && h.terminals[0].id == t2)
    });
}

#[test]
fn daemon_shutdown_shows_closed_then_reconnects() {
    let mut w = World::new();
    let phone = paired(&w);
    phone.connect();
    phone.rec.wait("ready", |s| {
        daemon_host(s).is_some_and(|h| h.session == HostSession::Ready)
    });
    w.stop_daemon();
    let s = phone.rec.wait("Ottiri closed", |s| {
        daemon_host(s).is_some_and(|h| matches!(h.member.presence, PresenceView::Closed { .. }))
    });
    let h = daemon_host(&s).unwrap();
    assert!(matches!(&h.member.presence, PresenceView::Closed { reason, .. } if reason == "quit"));
    assert_eq!(h.session, HostSession::Offline);
    assert!(h.terminals.is_empty());
    // Same identity, back again: the phone opens a session by itself.
    w.start_daemon();
    phone.rec.wait("ready again", |s| {
        daemon_host(s).is_some_and(|h| {
            h.session == HostSession::Ready
                && matches!(h.member.presence, PresenceView::Online { .. })
        })
    });
}

#[test]
fn removed_phone_reports_removed() {
    // While it is connected, and before its first connection is installed.
    for installed in [true, false] {
        let w = World::new();
        type Removal = Box<dyn Fn() + Send>;
        let removal: Arc<std::sync::Mutex<Option<Removal>>> = Arc::default();
        let r2 = removal.clone();
        let phone = paired_with(&w, move |c| {
            c.hook = Some(Arc::new(move |p| {
                if p == Phase::ConnectStarted {
                    if let Some(f) = r2.lock().unwrap().take() {
                        f();
                    }
                }
            }))
        });
        let key = SignKey::parse(&phone.h.snapshot().me.unwrap().sign_key).unwrap();
        if installed {
            phone.connect();
            phone
                .rec
                .wait("connected", |s| matches!(s.link, Link::Connected { .. }));
            w.desktop.remove(&key);
        } else {
            let (desktop, relay, ring) = (w.desktop.clone(), w.relay.clone(), w.ring_id());
            let rec = phone.rec.clone();
            *removal.lock().unwrap() = Some(Box::new(move || {
                wait_until("online before install", T, || online(&relay, &ring, &key));
                desktop.remove(&key);
                rec.wait("closed", |s| matches!(s.link, Link::Removed { .. }));
            }));
            phone.connect();
        }
        // The signed history proves the removal, so the phone then sets its membership aside.
        phone.rec.wait("set aside", |s| s.me.is_none());
        assert!(matches!(
            phone.h.status(),
            ottiri_ffi::DeviceStatus::Unpaired {
                notice: Some(_),
                ..
            }
        ));
        let store = Store::new(phone.dir.path().to_path_buf());
        assert!(store.load_chain().unwrap().is_none());
    }
}

#[test]
fn protocol_mismatch_maps_to_needs_update() {
    let r = |min, max| ProtocolRange { min, max };
    assert_eq!(
        RingHandle::mismatch_session(r(2, 3), r(1, 1), "0.9.0".into()),
        HostSession::NeedsUpdate {
            update: UpdateSide::Daemon,
            ours: ottiri_ffi::Range { min: 2, max: 3 },
            theirs: ottiri_ffi::Range { min: 1, max: 1 },
            daemon_version: "0.9.0".into(),
        }
    );
    assert!(matches!(
        RingHandle::mismatch_session(r(1, 1), r(2, 4), "2.0.0".into()),
        HostSession::NeedsUpdate {
            update: UpdateSide::App,
            ..
        }
    ));
}

/// The real sequence against the in-process Daemon (protocol 1..1): the phone offers a
/// range with nothing in common.
fn needs_update_against_daemon(ours: ProtocolRange, side: UpdateSide) {
    let mut w = World::new();
    let phone = paired_with(&w, |c| c.protocol = ours);
    phone.connect();
    phone.rec.wait("needs update", |s| {
        daemon_host(s).is_some_and(
            |h| matches!(h.session, HostSession::NeedsUpdate { update, .. } if update == side),
        )
    });
    // Final for this connection of the Host: no new session while it stays online.
    let before = phone.rec.count();
    std::thread::sleep(Duration::from_millis(800));
    let s = phone.rec.last().unwrap();
    assert!(matches!(
        daemon_host(&s).unwrap().session,
        HostSession::NeedsUpdate { .. }
    ));
    assert!(phone.rec.count() <= before + 1, "no reopen churn");
    // The Host reconnects: the phone tries again (and finds the same mismatch).
    w.stop_daemon();
    phone.rec.wait("offline", |s| {
        daemon_host(s).is_some_and(|h| h.session == HostSession::Offline)
    });
    w.start_daemon();
    phone.rec.wait("needs update again", |s| {
        daemon_host(s).is_some_and(
            |h| matches!(h.session, HostSession::NeedsUpdate { update, .. } if update == side),
        )
    });
}

#[test]
fn needs_update_daemon_when_the_daemon_is_older() {
    needs_update_against_daemon(ProtocolRange { min: 2, max: 2 }, UpdateSide::Daemon);
}

#[test]
fn needs_update_app_when_the_app_is_older() {
    needs_update_against_daemon(ProtocolRange { min: 0, max: 0 }, UpdateSide::App);
}

// ---- Keys at rest ------------------------------------------------------------------------

#[test]
fn soft_vault_round_trip_and_aad_binding() {
    let d = tempfile::tempdir().unwrap();
    let v = SoftVault::new(d.path().join("k"));
    let k = ottiri_protocol::ring::DeviceKeys::generate().unwrap();
    let other = ottiri_protocol::ring::DeviceKeys::generate().unwrap();
    let w = v.wrap(&[5u8; 64], &vault::aad(&k.sign_key())).unwrap();
    assert_eq!(
        &v.unwrap(&w.alg, &w.blob, &vault::aad(&k.sign_key()))
            .unwrap()[..],
        &[5u8; 64][..]
    );
    assert!(matches!(
        v.unwrap(&w.alg, &w.blob, &vault::aad(&other.sign_key())),
        Err(VaultError::Unavailable(_))
    ));
    assert!(matches!(
        v.unwrap("other", &w.blob, &vault::aad(&k.sign_key())),
        Err(VaultError::Unavailable(_))
    ));
}

#[test]
fn device_json_never_contains_seeds() {
    let w = World::new();
    let phone = paired(&w);
    let raw = std::fs::read(phone.path(DEVICE_FILE)).unwrap();
    let text = String::from_utf8(raw).unwrap();
    let d = Store::new(phone.dir.path().to_path_buf())
        .load_device()
        .unwrap()
        .unwrap();
    let v = SoftVault::new(phone.path("soft-vault.key"));
    let seeds = v
        .unwrap(&d.vault.alg, &d.blob().unwrap(), &vault::aad(&d.sign_key))
        .unwrap();
    for seed in [&seeds[..32], &seeds[32..]] {
        let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!text.contains(&b64::encode(seed)));
        assert!(!text.contains(&hex));
        assert!(!text.to_lowercase().contains(&hex));
    }
    // Nor the ring file.
    let ring = std::fs::read_to_string(phone.path(RING_FILE)).unwrap();
    assert!(!ring.contains(&b64::encode(&seeds[..32])));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(phone.path(DEVICE_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "device.json is private");
    }
}

#[test]
fn keys_unavailable_when_blob_unwrappable_then_reset_and_pair_again() {
    let w = World::new();
    let phone = paired(&w);
    let phone = phone.restart(|_| {});
    // The hardware key is gone (a restore to another phone, a reset keystore).
    std::fs::remove_file(phone.path("soft-vault.key")).unwrap();
    assert_eq!(block_on(phone.h.connect()), Err(FfiError::KeysUnavailable));
    assert!(matches!(
        phone.h.status(),
        DeviceStatus::KeysUnavailable { ring: Some(_) }
    ));
    // A second connect does not make a new wrapping key while the ciphertext exists.
    assert_eq!(block_on(phone.h.connect()), Err(FfiError::KeysUnavailable));
    assert!(!phone.path("soft-vault.key").exists());
    block_on(phone.h.forget()).unwrap();
    assert_eq!(phone.h.status(), unpaired());
    w.pair(&phone);
    phone.connect();
    phone
        .rec
        .wait("connected", |s| matches!(s.link, Link::Connected { .. }));
}

/// Forget says that it is done only when the membership is gone from the phone, and it can be
/// tried again.
#[test]
fn a_forget_that_cannot_delete_says_so() {
    let w = World::new();
    let phone = paired(&w);
    for file in [RING_FILE, DEVICE_FILE] {
        // Something that cannot be deleted like a file is in its place.
        let kept = phone.path("kept");
        std::fs::rename(phone.path(file), &kept).unwrap();
        std::fs::create_dir(phone.path(file)).unwrap();
        let said = block_on(phone.h.forget());
        assert!(
            matches!(said, Err(FfiError::Storage { .. })),
            "{file}: {said:?}"
        );
        assert_ne!(phone.h.status(), unpaired(), "{file}");
        std::fs::remove_dir(phone.path(file)).unwrap();
        std::fs::rename(&kept, phone.path(file)).unwrap();
    }
    block_on(phone.h.forget()).expect("forgets");
    assert_eq!(phone.h.status(), unpaired());
    assert!(!phone.path(RING_FILE).exists() && !phone.path(DEVICE_FILE).exists());
}

// ---- Lifecycle ---------------------------------------------------------------------------

#[test]
fn connect_racing_disconnect_installs_nothing() {
    let w = World::new();
    let slot: Arc<std::sync::Mutex<Option<Arc<RingHandle>>>> = Arc::default();
    let s2 = slot.clone();
    let phone = paired_with(&w, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ConnectStarted {
                if let Some(h) = s2.lock().unwrap().take() {
                    std::thread::spawn(move || block_on(h.disconnect()));
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }))
    });
    *slot.lock().unwrap() = Some(phone.h.clone());
    let me = match phone.h.status() {
        DeviceStatus::Paired { ring, .. } => SignKey::parse(&ring.me.sign_key).unwrap(),
        s => panic!("{s:?}"),
    };
    phone.connect();
    // The superseded Connector was stopped: the phone ends up offline and idle.
    wait_until("the phone is not online", T, || {
        !online(&w.relay, &w.ring_id(), &me)
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(!online(&w.relay, &w.ring_id(), &me));
    assert_eq!(phone.h.snapshot().link, Link::Idle);
    // And a later connect works.
    phone.connect();
    wait_until("online", T, || online(&w.relay, &w.ring_id(), &me));
}

#[test]
fn disconnect_says_goodbye_and_connect_comes_back() {
    let w = World::new();
    let phone = paired(&w);
    let me = phone.h.snapshot().me.unwrap();
    let key = SignKey::parse(&me.sign_key).unwrap();
    phone.connect();
    wait_until("online", T, || online(&w.relay, &w.ring_id(), &key));
    block_on(phone.h.disconnect());
    assert_eq!(phone.h.snapshot().link, Link::Idle);
    let p = w.relay.presence(&w.ring_id(), &key).unwrap();
    assert!(!p.online);
    assert_eq!(p.last_reason.as_deref(), Some("background"));
    phone.connect();
    wait_until("online again", T, || online(&w.relay, &w.ring_id(), &key));
}

#[test]
fn second_open_returns_the_owner_with_the_new_listener() {
    let w = World::new();
    let phone = paired(&w);
    let rec2 = Arc::new(Recorder::default());
    let h2 = RingHandle::open_with(phone_config(phone.dir.path()), rec2.clone()).unwrap();
    assert_eq!(h2.status(), phone.h.status());
    h2.connect_blocking();
    rec2.wait("the new listener hears", |s| {
        matches!(s.link, Link::Connected { .. })
    });
    let old = phone.rec.count();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        phone.rec.count(),
        old,
        "the old listener is never called again"
    );
    // Another owner of the same files (another process) is refused.
    assert_eq!(
        Store::new(phone.dir.path().to_path_buf()).lock().err(),
        Some(FfiError::Busy)
    );
}

#[test]
fn listener_error_drops_listener_without_panic() {
    let w = World::new();
    let phone = paired(&w);
    phone.rec.fail.store(true, Ordering::Release);
    phone.connect();
    wait_until("the listener is dropped", T, || !phone.h.has_listener());
    let n = phone.rec.count();
    assert!(n >= 1);
    // Everything else goes on.
    wait_until("connected", T, || {
        matches!(phone.h.snapshot().link, Link::Connected { .. })
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(phone.rec.count(), n);
}

#[test]
fn dispose_stops_the_connection() {
    let w = World::new();
    let phone = paired(&w);
    let key = SignKey::parse(&phone.h.snapshot().me.unwrap().sign_key).unwrap();
    phone.connect();
    wait_until("online", T, || online(&w.relay, &w.ring_id(), &key));
    phone.h.dispose();
    assert!(!phone.h.has_listener());
    wait_until("offline", T, || !online(&w.relay, &w.ring_id(), &key));
}

trait ConnectBlocking {
    fn connect_blocking(&self);
}

impl ConnectBlocking for Arc<RingHandle> {
    fn connect_blocking(&self) {
        block_on(self.connect()).expect("connect");
    }
}

#[test]
fn callbacks_while_connecting_are_kept() {
    let w = World::new();
    // The hook holds the start until the Relay shows the phone online: the first
    // connection's callbacks all arrive before the connection is installed.
    type Probe = Box<dyn Fn() -> bool + Send>;
    let probe: Arc<std::sync::Mutex<Option<Probe>>> = Arc::default();
    let p2 = probe.clone();
    let phone = paired_with(&w, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ConnectStarted {
                if let Some(f) = p2.lock().unwrap().take() {
                    wait_until("online before install", T, f);
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }))
    });
    let me = SignKey::parse(&phone.h.snapshot().me.unwrap().sign_key).unwrap();
    let (relay, ring) = (w.relay.clone(), w.ring_id());
    *probe.lock().unwrap() = Some(Box::new(move || online(&relay, &ring, &me)));
    phone.connect();
    phone.rec.wait("connected and the host ready", |s| {
        matches!(s.link, Link::Connected { limited: false })
            && daemon_host(s).is_some_and(|h| h.session == HostSession::Ready)
    });
}

#[test]
fn dispose_from_a_superseded_attachment_changes_nothing() {
    let w = World::new();
    let phone = paired(&w);
    let key = SignKey::parse(&phone.h.snapshot().me.unwrap().sign_key).unwrap();
    let rec_b = Arc::new(Recorder::default());
    let b = RingHandle::open_with(phone_config(phone.dir.path()), rec_b.clone()).unwrap();
    b.connect_blocking();
    wait_until("online", T, || online(&w.relay, &w.ring_id(), &key));
    // A (the old JS runtime) disposes: B keeps its listener and its connection.
    phone.h.dispose();
    assert!(b.has_listener());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(online(&w.relay, &w.ring_id(), &key));
    let n = rec_b.count();
    w.desk().open_agent(&w.home.project("p"), "after");
    wait_until("B still hears", T, || rec_b.count() > n);
}

#[test]
fn needs_update_clears_when_the_host_comes_back_compatible() {
    let mut w = World::new();
    let phone = paired_with(&w, |c| c.protocol = ProtocolRange { min: 2, max: 2 });
    phone.connect();
    phone.rec.wait("needs update", |s| {
        daemon_host(s).is_some_and(|h| matches!(h.session, HostSession::NeedsUpdate { .. }))
    });
    block_on(phone.h.disconnect());
    phone.h.set_protocol(ProtocolRange { min: 1, max: 1 });
    w.stop_daemon();
    // `since` has a resolution of one second: a new connection is a new `since`.
    std::thread::sleep(Duration::from_millis(1100));
    w.start_daemon();
    phone.connect();
    phone.rec.wait("ready with the restarted daemon", |s| {
        daemon_host(s).is_some_and(|h| h.session == HostSession::Ready)
    });
}

/// A listener whose first call blocks until released, as a busy JS thread does.
struct Blocking {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl ottiri_ffi::RingListener for Blocking {
    fn on_snapshot(&self, _: ottiri_ffi::RingSnapshot) -> Result<(), FfiError> {
        if self.calls.fetch_add(1, Ordering::AcqRel) == 0 {
            let _ = self.entered.send(());
            let _ = self.release.lock().unwrap().recv();
        }
        Ok(())
    }
}

#[test]
fn dispose_never_waits_on_a_busy_listener_and_nothing_follows() {
    let w = World::new();
    let paired_phone = paired(&w);
    let dir = paired_phone.dir;
    paired_phone.h.dispose();
    drop(paired_phone.h);
    wait_until("the old owner is gone", T, || {
        Store::new(dir.path().to_path_buf()).lock().is_ok()
    });
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let l = Arc::new(Blocking {
        entered: entered_tx,
        release: std::sync::Mutex::new(release_rx),
        calls: Default::default(),
    });
    let h = RingHandle::open_with(phone_config(dir.path()), l.clone()).unwrap();
    entered
        .recv_timeout(T)
        .expect("the first snapshot is delivered");
    // JS is busy in the first call; snapshots pile up behind it.
    h.connect_blocking();
    let t = std::time::Instant::now();
    h.dispose();
    assert!(t.elapsed() < Duration::from_millis(200), "dispose waited");
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(l.calls.load(Ordering::Acquire), 1, "a revoked delivery ran");
}

// ---- The App lock's timeout ----------------------------------------------------------------

#[test]
fn app_lock_setting_persists_across_restart_and_resets_on_forget() {
    let w = World::new();
    let phone = paired(&w);
    assert_eq!(phone.h.app_lock_after_s(), 300, "the default");
    block_on(phone.h.set_app_lock_after_s(60)).expect("stores");
    // Resolved after the write: the file holds it already.
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(phone.path("prefs.json")).unwrap()).unwrap();
    assert_eq!(v["appLockAfterS"], 60);
    assert_eq!(phone.h.app_lock_after_s(), 60);
    let phone = phone.restart(|_| {});
    assert_eq!(phone.h.app_lock_after_s(), 60);
    block_on(phone.h.forget()).expect("forgets");
    assert_eq!(phone.h.app_lock_after_s(), 300);
    // Without a Ring nothing is stored.
    assert_eq!(
        block_on(phone.h.set_app_lock_after_s(0)),
        Err(FfiError::NotPaired)
    );
    assert!(!phone.path("prefs.json").exists());
}

#[test]
fn set_app_lock_rejects_unlisted_values() {
    let w = World::new();
    let phone = paired(&w);
    for s in [1, 59, 301, 86_400, u32::MAX] {
        assert!(
            matches!(
                block_on(phone.h.set_app_lock_after_s(s)),
                Err(FfiError::Internal { .. })
            ),
            "{s} refused"
        );
    }
    assert_eq!(phone.h.app_lock_after_s(), 300);
    for s in [0, 60, 300, 900, 3600] {
        block_on(phone.h.set_app_lock_after_s(s)).expect("an offered value");
        assert_eq!(phone.h.app_lock_after_s(), s);
    }
}

// ---- Pull to refresh ------------------------------------------------------------------------

fn is_ready(s: &ottiri_ffi::RingSnapshot) -> bool {
    matches!(s.link, Link::Connected { .. })
        && daemon_host(s).is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

/// A phone that would take a minute to notice or to retry anything by itself.
fn patient(c: &mut ottiri_ffi::Config) {
    c.timeouts.dead_after = Duration::from_secs(60);
    c.backoff_unit = Duration::from_secs(60);
    c.stable_after = Duration::from_secs(600);
    c.check_within = Duration::from_millis(700);
}

fn my_key(phone: &Phone) -> SignKey {
    let me = phone.rec.wait("this phone", |s| s.me.is_some()).me.unwrap();
    SignKey::parse(&me.sign_key).unwrap()
}

#[test]
fn a_refresh_of_a_live_connection_ends_soon_and_keeps_it() {
    let w = World::new();
    let phone = paired_with(&w, patient);
    phone.connect();
    let epoch = |s: &ottiri_ffi::RingSnapshot| daemon_host(s).unwrap().session_epoch;
    let before = epoch(&phone.rec.wait("ready", is_ready));
    let at = std::time::Instant::now();
    block_on(phone.h.refresh());
    assert!(at.elapsed() < Duration::from_secs(5));
    let after = phone.rec.last().unwrap();
    assert!(is_ready(&after));
    assert_eq!(epoch(&after), before);
}

#[test]
fn a_refresh_retries_now_instead_of_waiting() {
    let w = World::new();
    let phone = paired_with(&w, patient);
    phone.connect();
    phone.rec.wait("ready", is_ready);
    let me = my_key(&phone);
    assert!(w.relay.kick(&w.ring_id(), &me, 1011));
    phone
        .rec
        .wait("waiting", |s| matches!(s.link, Link::Waiting { .. }));
    block_on(phone.h.refresh());
    assert!(is_ready(&phone.h.snapshot()));
}

#[test]
fn a_refresh_finds_a_dead_connection() {
    let w = World::new();
    let phone = paired_with(&w, patient);
    phone.connect();
    phone.rec.wait("ready", is_ready);
    let me = my_key(&phone);
    assert!(w.relay.fault(
        &w.ring_id(),
        &me,
        ottiri_protocol::ring::relay::test_relay::Fault::PongsOnly
    ));
    let epoch = daemon_host(&phone.rec.last().unwrap())
        .unwrap()
        .session_epoch;
    block_on(phone.h.refresh());
    // Bug: it ended while the dead connection still looked alive, before the next one was tried.
    let s = phone.h.snapshot();
    assert!(is_ready(&s) && daemon_host(&s).unwrap().session_epoch > epoch);
}

#[test]
fn a_refresh_finds_a_host_that_does_not_answer_and_always_ends() {
    let w = World::new();
    let phone = paired_with(&w, |c| {
        patient(c);
        c.refresh_limit = Duration::from_secs(4);
    });
    phone.connect();
    phone.rec.wait("ready", is_ready);
    let me = my_key(&phone);
    // The Relay answers; nothing from the Host arrives.
    assert!(w.relay.fault(
        &w.ring_id(),
        &me,
        ottiri_protocol::ring::relay::test_relay::Fault::Mute
    ));
    let at = std::time::Instant::now();
    block_on(phone.h.refresh());
    assert!(at.elapsed() < Duration::from_secs(8));
    phone.rec.wait("the session is not shown as ready", |s| {
        daemon_host(s).is_some_and(|h| h.session != HostSession::Ready)
    });
}

#[test]
fn a_refresh_connects_nothing_that_the_app_disconnected() {
    let w = World::new();
    let phone = paired_with(&w, patient);
    phone.connect();
    phone.rec.wait("ready", is_ready);
    block_on(phone.h.disconnect());
    block_on(phone.h.refresh());
    phone.rec.wait("idle", |s| s.link == Link::Idle);
}
