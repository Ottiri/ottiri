//! Push notifications on the Mobile end to end, on the Rust side: the protocol's test
//! Relay forwarding to a fake Push Gateway, a real in-process Daemon, and the phone's core,
//! whose push snapshot the opener reads as the Android service and the iOS extension do.

mod common;

use common::*;
use ottiri_ffi::push::files::{PushDir, PUSH_FILE, SEEN_FILE};
use ottiri_ffi::push::open::{open_notification, Outcome};
use ottiri_ffi::{FfiError, HostView, PushHostState, PushTexts, RingSnapshot};
use ottiri_protocol::msg::{AgentStatus, ClientMsg};
use ottiri_protocol::ring::relay::fake_gateway::{FakeGateway, Reply};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// How long "no push" is waited for.
const QUIET: Duration = Duration::from_millis(1500);

fn texts() -> PushTexts {
    PushTexts {
        needs_you: "{agent} needs you".into(),
        finished: "{agent} finished its turn".into(),
        body: "{project}".into(),
        body_with_title: "{project} · {title}".into(),
        more_need_you: "{count} agents need you on {host}".into(),
        more: "{count} more on {host}".into(),
        public_title: "Ottiri".into(),
        public_body: "Open the app to check for updates.".into(),
        dropped: "Couldn't show the notification details.".into(),
        channel_needs_you: "Requests".into(),
        channel_finished: "Finished turns".into(),
        asks_access: "{agent} asks for access".into(),
        channel_asks_access: "Access requests".into(),
        agent_claude: "Claude Code".into(),
        agent_codex: "Codex".into(),
    }
}

/// A World whose Relay forwards pushes to a fake gateway; the Daemon pushes at most once a
/// 300 ms window. `tweak` changes the Daemon further.
fn world(
    gw: &FakeGateway,
    tweak: impl Fn(&mut ottiri_host::server::Config) + Send + Sync + 'static,
) -> World {
    World::on_with(push_relay(gw), move |c| {
        c.push_window = Duration::from_millis(300);
        c.push_retry = Duration::from_millis(200);
        tweak(c);
    })
}

fn pair(w: &World) -> Phone {
    let phone = Phone::new();
    w.pair(&phone);
    phone
}

/// Commits a gateway registration with blob `blob`, as the app's sync does.
fn enroll(phone: &Phone, blob: &str) -> Result<(), FfiError> {
    let s = phone.h.push_state();
    block_on(phone.h.set_push_enrollment(
        s.ring_id.expect("paired"),
        s.identity.expect("paired"),
        s.revision,
        blob.into(),
        4_000_000_000,
        "digest".into(),
        texts(),
    ))
}

fn the_host(s: &RingSnapshot) -> HostView {
    s.hosts.first().cloned().expect("a host")
}

/// Waits for the core's own state, not the listener's: snapshots reach the listener from a
/// dispatcher thread, so its last one can still show a state that a call just replaced (a
/// `set_push_triggers` turns `Registered` into `Pending` before it returns).
fn wait_push(phone: &Phone, what: &str, want: PushHostState) {
    wait_until(what, T, || {
        phone
            .h
            .snapshot()
            .hosts
            .first()
            .is_some_and(|h| h.push == want)
    });
}

/// The phone goes to the background; returns once the Relay says it is gone and the
/// Daemon had time to see that (it pushes only while no Mobile is in front).
fn disconnect(w: &World, phone: &Phone) {
    let me = phone.h.snapshot().me.map(|m| m.sign_key);
    block_on(phone.h.disconnect());
    if let Some(k) = me.and_then(|k| ottiri_protocol::ring::SignKey::parse(&k).ok()) {
        let ring = w.ring_id();
        wait_until("the phone is offline at the Relay", T, || {
            !online(&w.relay, &ring, &k)
        });
    }
    std::thread::sleep(Duration::from_millis(300));
}

/// An agent Terminal on the World's Daemon and its run, for `Desk::event`.
fn agent(w: &World, project: &str) -> (Desk, String, u64) {
    agent_titled(w, project, "Fix the login")
}

/// [`agent`] with the Terminal title `title`.
fn agent_titled(w: &World, project: &str, title: &str) -> (Desk, String, u64) {
    let mut d = w.desk();
    let cwd = w.home.project(project);
    let id = d.open_agent(&cwd, title);
    let run = w.home.run_of(&cwd, &id);
    (d, id, run)
}

fn open_on(phone: &Phone, sealed: &str) -> Outcome {
    let dir = PushDir::new(phone.h.push_dir());
    let vault = ottiri_ffi::vault::seal_platform(dir.path());
    open_notification(
        &dir,
        vault.as_ref(),
        sealed,
        now_s() * 1000,
        Duration::from_secs(2),
    )
}

fn sealed_of(req: &serde_json::Value) -> String {
    req["sealedPayload"]
        .as_str()
        .expect("sealedPayload")
        .to_string()
}

/// Whether `needle` is in `sealed` or in the bytes of one of its `.`-separated base64 parts.
fn in_clear(sealed: &str, needle: &str) -> bool {
    use base64::Engine;
    let engines = [
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
    ];
    sealed.contains(needle)
        || sealed.split('.').any(|part| {
            engines.iter().any(|e| {
                e.decode(part.trim_end_matches('='))
                    .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
            })
        })
}

/// A phone paired, enrolled, registered with the Daemon and back in the background.
fn registered(w: &World, blob: &str) -> Phone {
    let phone = pair(w);
    enroll(&phone, blob).expect("enrolls");
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    // The app learns it too: a first registration (never Registered before, so no stale
    // snapshot can stand in for it) reaches the listener.
    phone.rec.wait("the listener sees the registration", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.push == PushHostState::Registered)
    });
    disconnect(w, &phone);
    phone
}

#[test]
fn registers_on_every_session_and_push_opens() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = registered(&w, "opb1.phone-one");
    // Long, distinct markers: a short one ("web") would match random ciphertext now and then.
    let (project, title) = ("projectmarker-5d0e8c2a", "titlemarker-91f4b7e3");
    let (mut d, id, run) = agent_titled(&w, project, title);
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(1, T);
    assert_eq!(reqs.len(), 1, "exactly one push");
    let r = &reqs[0];
    let mut keys: Vec<&String> = r.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["blob", "collapseId", "sealedPayload"]);
    assert_eq!(r["blob"], "opb1.phone-one");
    let sealed = sealed_of(r);
    // Neither the project nor the title travels in the clear: not in the text, not in its
    // base64 parts.
    for marker in [project, title] {
        assert!(!in_clear(&sealed, marker), "{marker} in {sealed}");
    }
    match open_on(&phone, &sealed) {
        Outcome::Show(v) => {
            assert_eq!(v.title, format!("{title} needs your input"));
            assert_eq!(v.subtitle, the_host(&phone.rec.last().unwrap()).member.name);
            assert_eq!(v.body, project);
            assert_eq!(v.thread_id, r["collapseId"].as_str().unwrap());
        }
        o => panic!("{o:?}"),
    }
    // A replay of that very payload shows nothing.
    assert!(matches!(open_on(&phone, &sealed), Outcome::Drop(..)));
    // The next session registers again (the Daemon's registration is replaced).
    phone.connect();
    wait_push(&phone, "registered again", PushHostState::Registered);
}

#[test]
fn reregisters_after_reconnect_and_daemon_restart() {
    let gw = FakeGateway::start();
    let mut w = world(&gw, |_| {});
    let phone = registered(&w, "opb1.phone-one");
    let (mut d, id, run) = agent(&w, "web");
    // The gateway says the device is gone: the Daemon makes the registration dormant.
    gw.respond(Reply::refusal(410, "device_gone"));
    d.event(&id, run, AgentStatus::NeedsYou);
    gw.wait_requests(1, T);
    std::thread::sleep(Duration::from_millis(400));
    d.event(&id, run, AgentStatus::Working);
    d.event(&id, run, AgentStatus::Finished);
    std::thread::sleep(QUIET);
    assert_eq!(gw.requests().len(), 1, "dormant: nothing more");
    // The phone's next session registers again, which re-arms it.
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    disconnect(&w, &phone);
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(2, T);
    assert_eq!(reqs.len(), 2);
    assert!(matches!(
        open_on(&phone, &sealed_of(&reqs[1])),
        Outcome::Show(_)
    ));
    // A Daemon restart: the next session registers again too.
    drop(d);
    w.stop_daemon();
    w.start_daemon();
    phone.connect();
    phone.rec.wait("ready after the restart", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == ottiri_ffi::HostSession::Ready)
    });
    wait_push(
        &phone,
        "registered after the restart",
        PushHostState::Registered,
    );
    disconnect(&w, &phone);
    let (mut d, id, run) = agent(&w, "api");
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(3, T);
    assert!(matches!(
        open_on(&phone, &sealed_of(&reqs[2])),
        Outcome::Show(_)
    ));
}

#[test]
fn trigger_off_stops_that_kind() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    block_on(phone.h.set_push_triggers(true, false, true)).unwrap();
    assert_eq!(
        phone.h.push_state().triggers,
        ottiri_ffi::PushTriggersView {
            needs_you: true,
            finished: false,
            asks_access: true,
        }
    );
    wait_push(
        &phone,
        "registered with the new triggers",
        PushHostState::Registered,
    );
    disconnect(&w, &phone);
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::Finished);
    std::thread::sleep(QUIET);
    assert!(gw.requests().is_empty(), "no push for finished");
    d.event(&id, run, AgentStatus::NeedsYou);
    assert_eq!(gw.wait_requests(1, T).len(), 1);
}

#[test]
fn foreground_suppresses() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    let (mut d, id, run) = agent(&w, "web");
    // In front: nothing is pushed.
    d.event(&id, run, AgentStatus::NeedsYou);
    std::thread::sleep(QUIET);
    assert!(
        gw.requests().is_empty(),
        "no push while the phone is in front"
    );
    disconnect(&w, &phone);
    std::thread::sleep(Duration::from_millis(300));
    d.event(&id, run, AgentStatus::Working);
    d.event(&id, run, AgentStatus::NeedsYou);
    assert_eq!(gw.wait_requests(1, T).len(), 1);
}

/// An app that resigned active (iOS `inactive`) keeps its connection but is not in front:
/// another phone of the Ring gets the push.
#[test]
fn inactive_phone_does_not_hold_pushes_back() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let a = pair(&w);
    let b = registered(&w, "opb1.phone-b");
    a.connect();
    a.rec.wait("a connected", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == ottiri_ffi::HostSession::Ready)
    });
    a.h.set_foreground(false);
    let ring = w.ring_id();
    let a_key = a.h.snapshot().me.unwrap().sign_key;
    let a_key = ottiri_protocol::ring::SignKey::parse(&a_key).unwrap();
    wait_until("a is online and not in front", T, || {
        w.relay
            .presence(&ring, &a_key)
            .is_some_and(|p| p.online && !p.foreground)
    });
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(1, T);
    assert_eq!(reqs.len(), 1, "b gets the push while a is inactive");
    assert_eq!(reqs[0]["blob"], "opb1.phone-b");
    assert!(matches!(
        open_on(&b, &sealed_of(&reqs[0])),
        Outcome::Show(_)
    ));
    // Active again: pushes are held back.
    a.h.set_foreground(true);
    wait_until("a is in front", T, || {
        w.relay
            .presence(&ring, &a_key)
            .is_some_and(|p| p.foreground)
    });
    std::thread::sleep(Duration::from_millis(400));
    d.event(&id, run, AgentStatus::Working);
    d.event(&id, run, AgentStatus::NeedsYou);
    std::thread::sleep(QUIET);
    assert_eq!(gw.requests().len(), 1);
}

#[test]
fn forget_unregisters_reachable_hosts() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    let push_dir = phone.h.push_dir();
    assert!(push_dir.join(PUSH_FILE).exists());
    assert!(push_dir.join(ottiri_ffi::vault::SOFT_SEAL_KEY).exists());
    block_on(phone.h.forget()).unwrap();
    assert!(!push_dir.join(PUSH_FILE).exists());
    assert!(!push_dir.join(SEEN_FILE).exists());
    assert!(
        !push_dir.join(ottiri_ffi::vault::SOFT_SEAL_KEY).exists(),
        "the seal key is destroyed"
    );
    assert!(!phone.path(ottiri_ffi::store::PUSH_REG_FILE).exists());
    assert_eq!(phone.h.push_state().enrollment, None);
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    std::thread::sleep(QUIET);
    assert!(
        gw.requests().is_empty(),
        "the Daemon dropped the registration"
    );
}

#[test]
fn daemon_without_push_capability() {
    let gw = FakeGateway::start();
    let w = world(&gw, |c| c.hide_capabilities = vec!["push".into()]);
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    let s = phone.rec.wait("ready", |s| {
        s.hosts.first().is_some_and(|h| h.features.is_some())
    });
    let h = the_host(&s);
    assert!(!h.features.unwrap().push);
    assert_eq!(h.push, PushHostState::Unsupported);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        the_host(&phone.rec.last().unwrap()).push,
        PushHostState::Unsupported
    );
    disconnect(&w, &phone);
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    std::thread::sleep(QUIET);
    assert!(
        gw.requests().is_empty(),
        "nothing registered, nothing pushed"
    );
}

#[test]
fn seal_rotation_reregisters_and_retires() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    let dir = PushDir::new(phone.h.push_dir());
    let before = dir.load_push().unwrap().unwrap();
    assert_eq!(before.seals.len(), 1);
    // Wait until the Daemon's acknowledgement is on disk.
    wait_until("the ack", T, || {
        dir.load_push().unwrap().unwrap().seals[0].acked_by.len() == 1
    });
    phone.h.rotate_push_seal().unwrap();
    // The new key is registered with the Ready Host; once it acknowledged, the old seal goes.
    wait_until("the old seal is retired", T, || {
        let s = dir.load_push().unwrap().unwrap();
        s.seals.len() == 1 && s.seals[0].key != before.seals[0].key
    });
    let after = dir.load_push().unwrap().unwrap();
    assert_eq!(
        after.generation, before.generation,
        "a rotation keeps the replay state"
    );
    disconnect(&w, &phone);
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(1, T);
    assert!(matches!(
        open_on(&phone, &sealed_of(&reqs[0])),
        Outcome::Show(_)
    ));
}

#[test]
fn roster_change_updates_snapshot() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    // A second Host, of the same Ring.
    let SecondHost {
        home: home2,
        srv: srv2,
        member: id2,
    } = w.second_host(Some(Arc::new(|c: &mut ottiri_host::server::Config| {
        c.push_window = Duration::from_millis(300);
    })));
    let mut desk2 = Desk::new(&srv2);
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    phone.rec.wait("both registered", |s| {
        s.hosts.len() == 2 && s.hosts.iter().all(|h| h.push == PushHostState::Registered)
    });
    disconnect(&w, &phone);
    let cwd = home2.project("p");
    let t = desk2.open_agent(&cwd, "t");
    let run = home2.run_of(&cwd, &t);
    desk2.event(&t, run, AgentStatus::NeedsYou);
    let first = gw.wait_requests(1, T);
    assert_eq!(first.len(), 1);
    // The Desktop removes the second Host; the phone learns the new head.
    w.desktop.remove(&id2.sign_key);
    phone.connect();
    let dir = PushDir::new(phone.h.push_dir());
    wait_until("the snapshot drops the Host", T, || {
        dir.load_push().unwrap().is_some_and(|s| {
            s.daemons.len() == 1
                && s.daemons
                    .iter()
                    .all(|x| x.sign_key != id2.sign_key.to_b64())
        })
    });
    // The recorded push stands in for its next one: with its watermark cleared, only the
    // membership check is left to refuse it.
    let l = dir.lock(Duration::from_secs(1)).unwrap();
    let mut seen = match dir.load_seen() {
        ottiri_ffi::push::files::SeenRead::Ok(s) => s,
        r => panic!("{r:?}"),
    };
    seen.highest.clear();
    dir.save_seen(&l, &seen).unwrap();
    drop(l);
    match open_on(&phone, &sealed_of(&first[0])) {
        Outcome::Drop(r, _) => assert_eq!(r.code(), "not_member"),
        o => panic!("{o:?}"),
    }
    srv2.shutdown();
}

/// A sync's commit is fenced to the Ring, identity and revision it started from: a
/// response that arrives after Forget and pairing again, or after a newer sync committed,
/// writes nothing.
#[test]
fn deferred_enrollment_is_refused_after_forget_repair_and_newer_sync() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    // Two syncs start from the same state (a token refresh racing an app open).
    let a = phone.h.push_state();
    let b = phone.h.push_state();
    let commit = |s: &ottiri_ffi::PushStateView, blob: &str| {
        block_on(phone.h.set_push_enrollment(
            s.ring_id.clone().unwrap(),
            s.identity.clone().unwrap(),
            s.revision,
            blob.into(),
            4_000_000_000,
            "d".into(),
            texts(),
        ))
    };
    // The newer one completes first; the older one's late answer is refused.
    commit(&b, "opb1.newer").expect("the first commit");
    assert!(matches!(
        commit(&a, "opb1.older"),
        Err(FfiError::Stale { reason }) if reason == "enrollment"
    ));
    let reg = std::fs::read_to_string(phone.path(ottiri_ffi::store::PUSH_REG_FILE)).unwrap();
    assert!(reg.contains("opb1.newer") && !reg.contains("opb1.older"));
    // A sync that started before Forget and pairing again.
    let before = phone.h.push_state();
    block_on(phone.h.forget()).unwrap();
    w.pair(&phone);
    let after = phone.h.push_state();
    assert_ne!(before.identity, after.identity, "a new identity");
    assert!(matches!(
        commit(&before, "opb1.stale"),
        Err(FfiError::Stale { .. })
    ));
    assert!(!phone.path(ottiri_ffi::store::PUSH_REG_FILE).exists());
    assert!(!PushDir::new(phone.h.push_dir())
        .path()
        .join(PUSH_FILE)
        .exists());
    commit(&after, "opb1.fresh").expect("the current sync commits");
    // A malformed blob is refused, nothing written.
    let now = phone.h.push_state();
    assert!(commit(&now, "not-a-blob").is_err());
}

/// After the opener found the replay state lost (every seal dropped), the
/// next connection commits a new seal under a new generation and registers it.
#[test]
fn lost_replay_state_rotates_on_next_connect() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = registered(&w, "opb1.phone-one");
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    let first = gw.wait_requests(1, T);
    assert!(matches!(
        open_on(&phone, &sealed_of(&first[0])),
        Outcome::Show(_)
    ));
    let dir = PushDir::new(phone.h.push_dir());
    let before = dir.load_push().unwrap().unwrap();
    std::fs::remove_file(dir.path().join(SEEN_FILE)).unwrap();
    // The recorded push (or any other) no longer opens: fail closed.
    match open_on(&phone, &sealed_of(&first[0])) {
        Outcome::Drop(r, _) => assert_eq!(r.code(), "seen_lost"),
        o => panic!("{o:?}"),
    }
    assert!(dir.load_push().unwrap().unwrap().seals.is_empty());
    phone.connect();
    wait_push(
        &phone,
        "registered with the new seal",
        PushHostState::Registered,
    );
    let after = dir.load_push().unwrap().unwrap();
    assert_ne!(after.generation, before.generation);
    assert_eq!(after.seals.len(), 1);
    assert_ne!(after.seals[0].key, before.seals[0].key);
    assert!(!after.lost);
    disconnect(&w, &phone);
    std::thread::sleep(Duration::from_millis(400));
    d.event(&id, run, AgentStatus::Working);
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(2, T);
    let o = open_on(&phone, &sealed_of(&reqs[1]));
    assert!(matches!(o, Outcome::Show(_)), "{o:?} {}", reqs.len());
    // The old ciphertext stays dead.
    assert!(matches!(
        open_on(&phone, &sealed_of(&first[0])),
        Outcome::Drop(..)
    ));
}

// ---- Races and stale state --------------------------------------------------------------

/// A World with a second Host (another Host's Daemon) and a phone registered with both
/// (`tweak` changes the phone), back in the background; the second Host's identity,
/// Daemon, Desk and home.
fn two_hosts(
    gw: &FakeGateway,
    tweak: impl FnOnce(&mut ottiri_ffi::Config),
) -> (
    World,
    Phone,
    ottiri_protocol::ring::Member,
    ottiri_host::server::ServerHandle,
    Desk,
    DaemonHome,
) {
    let w = world(gw, |_| {});
    let SecondHost {
        home: home2,
        srv: srv2,
        member: id2,
    } = w.second_host(Some(Arc::new(|c: &mut ottiri_host::server::Config| {
        c.push_window = Duration::from_millis(300);
    })));
    let desk2 = Desk::new(&srv2);
    let phone = Phone::with(tweak);
    w.pair(&phone);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    phone.rec.wait("both registered", |s| {
        s.hosts.len() == 2 && s.hosts.iter().all(|h| h.push == PushHostState::Registered)
    });
    disconnect(&w, &phone);
    (w, phone, id2, srv2, desk2, home2)
}

/// The second Host's next push, recorded at the gateway.
fn second_host_push(gw: &FakeGateway, desk2: &mut Desk, home2: &DaemonHome) -> String {
    let cwd = home2.project("p");
    let t = desk2.open_agent(&cwd, "t");
    let run = home2.run_of(&cwd, &t);
    desk2.event(&t, run, AgentStatus::NeedsYou);
    sealed_of(&gw.wait_requests(1, T)[0])
}

fn drop_code(o: Outcome) -> String {
    match o {
        Outcome::Drop(r, _) => r.code().to_string(),
        o => panic!("shown: {o:?}"),
    }
}

/// A Host removed while the push lock is held (the snapshot update cannot be written): its
/// pushes are refused at once, and the snapshot follows once the lock is free.
#[test]
fn removal_while_the_snapshot_is_locked_is_refused() {
    let gw = FakeGateway::start();
    let (w, phone, id2, srv2, mut desk2, home2) =
        two_hosts(&gw, |c| c.push_lock_timeout = Duration::from_millis(200));
    let sealed = second_host_push(&gw, &mut desk2, &home2);
    let dir = PushDir::new(phone.h.push_dir());
    let key2 = id2.sign_key.to_b64();
    let held = dir.lock(Duration::from_secs(1)).unwrap();
    w.desktop.remove(&id2.sign_key);
    phone.connect();
    wait_until("the members drop the Host", T, || {
        dir.load_members()
            .is_some_and(|m| m.len() == 1 && m.iter().all(|d| d.sign_key != key2))
    });
    // Past the core's lock timeout: its update is pending, push.json still lists the Host.
    std::thread::sleep(Duration::from_millis(400));
    let snap = dir.load_push().unwrap().unwrap();
    assert!(snap.daemons.iter().any(|d| d.sign_key == key2));
    drop(held);
    assert_eq!(drop_code(open_on(&phone, &sealed)), "not_member");
    // The retry writes the snapshot.
    wait_until("the snapshot drops the Host", T, || {
        dir.load_push()
            .unwrap()
            .is_some_and(|s| s.daemons.iter().all(|d| d.sign_key != key2))
    });
    srv2.shutdown();
}

/// A Host removed while the members file cannot be written: nobody is trusted until it is,
/// then the remaining Host is and the removed one is not.
#[test]
fn removal_with_an_unwritable_members_file_fails_closed() {
    let gw = FakeGateway::start();
    let (w, phone, id2, srv2, mut desk2, home2) = two_hosts(&gw, |_| {});
    let sealed2 = second_host_push(&gw, &mut desk2, &home2);
    let dir = PushDir::new(phone.h.push_dir());
    // A non-empty directory where members.json goes: no write or removal there succeeds.
    let blocker = dir.path().join(ottiri_ffi::push::files::MEMBERS_FILE);
    std::fs::remove_file(&blocker).unwrap();
    std::fs::create_dir_all(blocker.join("x")).unwrap();
    w.desktop.remove(&id2.sign_key);
    phone.connect();
    phone
        .rec
        .wait("the phone has the new head", |s| s.hosts.len() == 1);
    wait_until("the members file is unreadable", T, || {
        dir.load_members().is_none()
    });
    assert_eq!(drop_code(open_on(&phone, &sealed2)), "not_member");
    disconnect(&w, &phone);
    // Host 1 pushes meanwhile: refused too (fail closed).
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(2, T);
    let sealed1 = sealed_of(&reqs[1]);
    assert_eq!(drop_code(open_on(&phone, &sealed1)), "not_member");
    // The disk is writable again: the retry publishes the head.
    std::fs::remove_dir_all(&blocker).unwrap();
    wait_until("the members are back", T, || {
        dir.load_members().is_some_and(|m| m.len() == 1)
    });
    assert!(matches!(open_on(&phone, &sealed1), Outcome::Show(_)));
    assert_eq!(drop_code(open_on(&phone, &sealed2)), "not_member");
    srv2.shutdown();
}

/// A seal vault whose first wraps fail (a busy keystore).
struct FlakyVault {
    inner: ottiri_ffi::vault::soft::SoftVault,
    fail: std::sync::Mutex<u32>,
}

impl ottiri_ffi::vault::SeedVault for FlakyVault {
    fn wrap(
        &self,
        plain: &[u8],
        aad: &[u8],
    ) -> Result<ottiri_ffi::vault::Wrapped, ottiri_ffi::vault::VaultError> {
        let mut left = self.fail.lock().unwrap();
        if *left > 0 {
            *left -= 1;
            return Err(ottiri_ffi::vault::VaultError::Failed("busy".into()));
        }
        self.inner.wrap(plain, aad)
    }
    fn unwrap(
        &self,
        alg: &str,
        blob: &[u8],
        aad: &[u8],
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, ottiri_ffi::vault::VaultError> {
        self.inner.unwrap(alg, blob, aad)
    }
    fn destroy(&self) -> Result<(), ottiri_ffi::vault::VaultError> {
        self.inner.destroy()
    }
}

/// A first enrollment whose seal setup fails commits nothing; the next sync (no reconnect)
/// sets it up and the Ready Host registers.
#[test]
fn failed_seal_setup_is_not_an_enrollment() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = Phone::with(|c| {
        c.seal_vault = Arc::new(FlakyVault {
            inner: ottiri_ffi::vault::soft::SoftVault::new(
                c.push_dir.join(ottiri_ffi::vault::SOFT_SEAL_KEY),
            ),
            fail: std::sync::Mutex::new(1),
        });
    });
    w.pair(&phone);
    phone.connect();
    phone.rec.wait("ready", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == ottiri_ffi::HostSession::Ready)
    });
    let before = phone.h.push_state();
    assert!(enroll(&phone, "opb1.phone-one").is_err());
    let after = phone.h.push_state();
    assert_eq!(after.enrollment, None, "nothing committed");
    assert_eq!(after.revision, before.revision);
    assert!(!phone.path(ottiri_ffi::store::PUSH_REG_FILE).exists());
    assert_eq!(
        the_host(&phone.rec.last().unwrap()).push,
        PushHostState::Off
    );
    // The app's next sync: it registers again, and the setup succeeds.
    enroll(&phone, "opb1.phone-one").expect("enrolls");
    wait_push(&phone, "registered", PushHostState::Registered);
    disconnect(&w, &phone);
    let (mut d, id, run) = agent(&w, "web");
    d.event(&id, run, AgentStatus::NeedsYou);
    let reqs = gw.wait_requests(1, T);
    assert!(matches!(
        open_on(&phone, &sealed_of(&reqs[0])),
        Outcome::Show(_)
    ));
}

/// Forget takes the push settings with it: after pairing again the triggers are both on.
#[test]
fn forget_resets_the_triggers() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    block_on(phone.h.set_push_triggers(false, false, false)).unwrap();
    assert_eq!(
        phone.h.push_state().triggers,
        ottiri_ffi::PushTriggersView {
            needs_you: false,
            finished: false,
            asks_access: false,
        }
    );
    block_on(phone.h.forget()).unwrap();
    w.pair(&phone);
    let s = phone.h.push_state();
    assert_eq!(
        s.triggers,
        ottiri_ffi::PushTriggersView {
            needs_you: true,
            finished: true,
            asks_access: true,
        }
    );
    assert_eq!(s.enrollment, None);
}

/// A seal setup that started before a Host's removal (it holds the push
/// lock) must not write that Host back once the removal is accepted: the head is read under
/// the publication lock the Roster is accepted under.
#[test]
fn a_setup_that_started_before_a_removal_does_not_restore_the_host() {
    use std::sync::{Condvar, Mutex};
    #[derive(Default)]
    struct Gate {
        armed: bool,
        reached: bool,
        released: bool,
    }
    let gate: Arc<(Mutex<Gate>, Condvar)> = Arc::default();
    let g = gate.clone();
    let gw = FakeGateway::start();
    let (w, phone, id2, srv2, mut desk2, home2) = two_hosts(&gw, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p != ottiri_ffi::Phase::PushPublish {
                return;
            }
            let (m, cv) = &*g;
            let mut s = m.lock().unwrap();
            if !s.armed {
                return;
            }
            s.armed = false;
            s.reached = true;
            cv.notify_all();
            while !s.released {
                s = cv.wait(s).unwrap();
            }
        }));
    });
    let sealed2 = second_host_push(&gw, &mut desk2, &home2);
    let dir = PushDir::new(phone.h.push_dir());
    let key2 = id2.sign_key.to_b64();
    let seal_before = dir.load_push().unwrap().unwrap().seals[0].key.clone();
    phone.connect();
    phone.rec.wait("both Ready", |s| {
        s.hosts.len() == 2
            && s.hosts
                .iter()
                .all(|h| h.session == ottiri_ffi::HostSession::Ready)
    });
    // A rotation starts and stops right before it publishes (the push lock held).
    gate.0.lock().unwrap().armed = true;
    let h = phone.h.clone();
    let rotation = std::thread::spawn(move || h.rotate_push_seal());
    {
        let (m, cv) = &*gate;
        let mut s = m.lock().unwrap();
        while !s.reached {
            s = cv.wait(s).unwrap();
        }
    }
    // Meanwhile the Host is removed and the phone takes the new head.
    w.desktop.remove(&id2.sign_key);
    phone
        .rec
        .wait("the phone has the new head", |s| s.hosts.len() == 1);
    wait_until("the members drop the Host", T, || {
        dir.load_members()
            .is_some_and(|m| m.iter().all(|d| d.sign_key != key2))
    });
    // The rotation resumes and publishes.
    {
        let (m, cv) = &*gate;
        m.lock().unwrap().released = true;
        cv.notify_all();
    }
    rotation.join().unwrap().expect("rotated");
    let members = dir.load_members().expect("members");
    assert!(members.iter().all(|d| d.sign_key != key2), "{members:?}");
    let snap = dir.load_push().unwrap().unwrap();
    assert!(snap.daemons.iter().all(|d| d.sign_key != key2));
    assert_ne!(snap.seals[0].key, seal_before, "rotated");
    // Not shown: refused as no member (or, once Host 1 took the new key and the old seal it
    // was sealed to is retired, as retired).
    let code = drop_code(open_on(&phone, &sealed2));
    assert!(code == "not_member" || code == "retired", "{code}");
    srv2.shutdown();
}

/// An agent's access request: this phone registered for it (its hello
/// lists `push.asks-access`), so the Daemon pushes `asks-access`; it opens with its own
/// title and channel, and its tap names the Terminal (no request id).
#[test]
fn an_access_request_pushes_asks_access() {
    use ottiri_protocol::agent_control::{AgentOp, RequestedRight};
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = registered(&w, "opb1.phone-one");
    let cwd = w.home.project("access");
    let (_d, id, _run) = agent(&w, "access");
    let claim = w.home.claim_of(&cwd, &id);
    Desk::surface(w.srv.as_ref().unwrap())
        .agent_op(
            &claim,
            AgentOp::Request {
                right: RequestedRight::Control,
                reason: None,
            },
        )
        .expect("request");
    let reqs = gw.wait_requests(1, T);
    assert_eq!(reqs.len(), 1);
    match open_on(&phone, &sealed_of(&reqs[0])) {
        Outcome::Show(v) => {
            assert_eq!(v.status, "asks-access");
            assert_eq!(v.channel, "asks-access");
            assert_eq!(v.channel_name, "Access requests");
            assert_eq!(v.title, "Fix the login asks for access");
            let tap = phone
                .h
                .take_push_tap(v.tap.expect("a tap"))
                .expect("its target");
            assert_eq!(tap.terminal, id);
        }
        o => panic!("{o:?}"),
    }
}

/// The third trigger off (stored, registered again): an access request pushes nothing,
/// a Permission Prompt still does.
#[test]
fn asks_access_trigger_off_stops_access_pushes_only() {
    use ottiri_protocol::agent_control::{AgentOp, RequestedRight};
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    enroll(&phone, "opb1.phone-one").unwrap();
    phone.connect();
    wait_push(&phone, "registered", PushHostState::Registered);
    block_on(phone.h.set_push_triggers(true, true, false)).unwrap();
    assert!(!phone.h.push_state().triggers.asks_access);
    wait_push(&phone, "registered again", PushHostState::Registered);
    disconnect(&w, &phone);
    let cwd = w.home.project("access");
    let (mut d, id, run) = agent(&w, "access");
    let claim = w.home.claim_of(&cwd, &id);
    Desk::surface(w.srv.as_ref().unwrap())
        .agent_op(
            &claim,
            AgentOp::Request {
                right: RequestedRight::Control,
                reason: None,
            },
        )
        .expect("request");
    std::thread::sleep(QUIET);
    assert!(gw.requests().is_empty(), "no push for the request");
    d.event(&id, run, AgentStatus::NeedsYou);
    assert_eq!(gw.wait_requests(1, T).len(), 1);
}

/// Only asks-access on: the phone stays registered (the app's "all off → stop push" rule
/// counts the third trigger), and the setting survives a restart of the app.
#[test]
fn access_only_triggers_survive_a_restart() {
    let gw = FakeGateway::start();
    let w = world(&gw, |_| {});
    let phone = pair(&w);
    block_on(phone.h.set_push_triggers(false, false, true)).unwrap();
    let phone = phone.restart(|_| {});
    assert_eq!(
        phone.h.push_state().triggers,
        ottiri_ffi::PushTriggersView {
            needs_you: false,
            finished: false,
            asks_access: true,
        }
    );
}

/// What the Host tells the user reaches the phone with the same words and sound. What was seen
/// elsewhere goes, and what is left is shown without a sound.
#[test]
fn a_notice_opens_as_the_host_sealed_it() {
    let gw = FakeGateway::start();
    let w = world(&gw, |c| c.test_notices = true);
    let phone = registered(&w, "opb1.phone-one");
    let (mut d, first, _) = agent_titled(&w, "web", "Import");
    let (_other, second, _) = agent_titled(&w, "api", "Tester");
    let (one, two, three) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut pushes = 0;
    let mut next = || {
        pushes += 1;
        open_on(&phone, &sealed_of(&gw.wait_requests(pushes, T)[pushes - 1]))
    };
    let tell = |d: &mut Desk, terminal: &str, notice: serde_json::Value| {
        let params = json!({"terminal": terminal, "notices": [notice]});
        let method = "test_notices".into();
        d.request(&ClientMsg::Call { method, params }).unwrap();
    };
    let seen = |d: &mut Desk, terminal: &str, notice: Uuid| {
        let terminal = terminal.parse().unwrap();
        let done = false;
        d.request(&ClientMsg::NoticeSeen {
            terminal,
            notice,
            done,
        })
        .unwrap();
    };
    let shows = |o: Outcome, title: &str, words: &str, silent: bool, notice: Uuid| match o {
        Outcome::Show(v) => {
            assert_eq!((v.title.as_str(), v.silent), (title, silent));
            assert!(v.body.starts_with(words), "{}", v.body);
            assert_eq!(v.notice, Some(notice.to_string()));
        }
        o => panic!("{o:?}"),
    };
    tell(
        &mut d,
        &first,
        json!({"id": one, "kind": "finished", "at": 1, "text": "It works."}),
    );
    shows(next(), "Import", "It works.", false, one);
    tell(
        &mut d,
        &second,
        json!({"id": two, "kind": "needed", "at": 2, "text": "Accept it."}),
    );
    shows(next(), "Tester needs you", "Accept it.", false, two);
    seen(&mut d, &second, two);
    shows(next(), "Import", "It works.", true, one);
    seen(&mut d, &first, one);
    match next() {
        Outcome::Seen(gone) => assert!(gone.notices.contains(&one.to_string()), "{gone:?}"),
        o => panic!("{o:?}"),
    }
    tell(
        &mut d,
        &first,
        json!({"id": three, "kind": "no-news", "at": 3}),
    );
    shows(next(), "Import: no news for 30 minutes", "", true, three);
}
