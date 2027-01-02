//! Close and Relaunch from the phone, against an in-process Daemon: every Desktop drops a
//! closed Terminal, a Relaunch resumes the session with the new skip-permissions value, and
//! nothing reaches the Daemon while the Host is offline.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{FfiError, HostSession, RingSnapshot, TerminalView};
use ottiri_host::server::{TestHook, TestPoint};
use ottiri_protocol::msg::TerminalInfo;
use ottiri_protocol::LaunchSpec;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SKIP: &str = "--dangerously-skip-permissions";

fn ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

/// A phone paired with `w`, Ready on its Host with a current list; the Host's key.
fn phone_on(w: &World) -> (Phone, String) {
    let phone = Phone::new();
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let k = s.hosts[0].member.sign_key.clone();
    (phone, k)
}

fn listed(phone: &Phone, id: &str) -> Option<TerminalView> {
    phone
        .rec
        .last()
        .and_then(|s| s.hosts[0].terminals.iter().find(|t| t.id == id).cloned())
}

fn wait_listed(phone: &Phone, what: &str, id: &str, pred: impl Fn(&TerminalView) -> bool) {
    phone.rec.wait(what, |s| {
        ready(s) && s.hosts[0].terminals.iter().any(|t| t.id == id && pred(t))
    });
}

/// A Claude Terminal on session `sid`, whose session file exists (a Relaunch resumes it).
fn claude_with_session(w: &World, desk: &mut Desk, project: &str) -> (std::path::PathBuf, String) {
    let cwd = w.home.project(project);
    let sid = uuid::Uuid::new_v4().to_string();
    w.home.say(&cwd, &sid, true, "hello");
    let id = desk.open_session("claude", &cwd, Some(&sid), "agent");
    w.home.wait_launches(&cwd, &id, 1);
    (cwd, id)
}

/// The Host's session the phone shows now.
fn epoch(phone: &Phone) -> u64 {
    phone.rec.last().map_or(0, |s| s.hosts[0].session_epoch)
}

/// Close, confirmed in the session the phone shows now.
fn close(phone: &Phone, host: &str, id: &str) -> Result<(), FfiError> {
    close_at(phone, host, id, epoch(phone))
}

fn close_at(phone: &Phone, host: &str, id: &str, epoch: u64) -> Result<(), FfiError> {
    block_on(phone.h.close_terminal(host.into(), id.into(), false, epoch))
}

/// Relaunch, confirmed in the session the phone shows now.
fn relaunch(phone: &Phone, host: &str, id: &str, skip: bool) -> Result<bool, FfiError> {
    relaunch_at(phone, host, id, skip, epoch(phone))
}

fn relaunch_at(
    phone: &Phone,
    host: &str,
    id: &str,
    skip: bool,
    epoch: u64,
) -> Result<bool, FfiError> {
    block_on(
        phone
            .h
            .relaunch_terminal(host.into(), id.into(), skip, epoch),
    )
}

fn stale(reason: &str) -> FfiError {
    FfiError::Stale {
        reason: reason.into(),
    }
}

/// Envelopes the phone sent to the Relay while it recorded (refused ones included).
fn sent_by_phone(w: &World, phone: &Phone) -> usize {
    let me = phone.rec.last().unwrap().me.unwrap().sign_key;
    w.relay
        .recorded_attempts()
        .iter()
        .filter(|(from, _, _)| from.to_b64() == me)
        .count()
}

fn sid_of(argv: &[String]) -> Option<&str> {
    argv.iter()
        .position(|a| a == "--resume")
        .and_then(|i| argv.get(i + 1))
        .map(String::as_str)
}

#[test]
fn close_from_mobile_removes_for_every_desktop() {
    let w = World::new();
    let mut desk = w.desk();
    let mut other = w.desk();
    let (_, id) = claude_with_session(&w, &mut desk, "web");
    let keep = desk.open_agent(&w.home.project("api"), "keep");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    close(&phone, &host, &id).expect("closes");
    for d in [&mut desk, &mut other] {
        // A list with the other Terminal but without this one (not one from before both).
        d.wait_terminals("the Terminal is gone", |l| {
            !l.iter().any(|t| t.terminal.to_string() == id)
                && l.iter().any(|t| t.terminal.to_string() == keep)
        });
    }
    phone.rec.wait("the phone drops it", |s| {
        ready(s)
            && !s.hosts[0].terminals.iter().any(|t| t.id == id)
            && s.hosts[0].terminals.iter().any(|t| t.id == keep)
    });
}

/// The mark a phone sets shows on every device, and the usual Close no longer ends the
/// Terminal: only the confirmed one does.
#[test]
fn a_persistent_terminal_closes_only_when_confirmed() {
    let w = World::new();
    let mut desk = w.desk();
    let id = desk.open_agent(&w.home.project("web"), "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |t| !t.persistent);
    let persist = |on| {
        block_on(
            phone
                .h
                .persist_terminal(host.clone(), id.clone(), on, epoch(&phone)),
        )
    };
    persist(true).expect("marks");
    wait_listed(&phone, "marked", &id, |t| t.persistent);
    desk.wait_terminals("the Desktop sees the mark", |l| {
        l.iter().any(|t| {
            t.terminal.to_string() == id && ottiri_protocol::terminal_meta::persistent(&t.meta)
        })
    });
    assert!(matches!(
        close(&phone, &host, &id),
        Err(FfiError::Daemon { .. })
    ));
    persist(false).expect("removes the mark");
    wait_listed(&phone, "not marked", &id, |t| !t.persistent);
    persist(true).expect("marks again");
    wait_listed(&phone, "still there and marked", &id, |t| t.persistent);
    let end = phone
        .h
        .close_terminal(host.clone(), id.clone(), true, epoch(&phone));
    block_on(end).expect("closes");
    desk.wait_terminals("gone", |l| l.iter().all(|t| t.terminal.to_string() != id));
}

#[test]
fn close_ended_terminal_removes_it() {
    let w = World::new();
    let mut desk = w.desk();
    let (_, id) = claude_with_session(&w, &mut desk, "web");
    // Not `desk`: its `term.open` request skipped the lists pushed before the answer, and
    // nothing may change after it. A Desktop that connects now gets the current list.
    let list = w
        .desk()
        .wait_terminals("its pid", |l| l.iter().any(|t| t.pid.is_some()));
    let pid = list[0].pid.unwrap();
    let (phone, host) = phone_on(&w);
    std::process::Command::new("kill")
        .arg(pid.to_string())
        .status()
        .unwrap();
    wait_listed(&phone, "ended", &id, |t| t.exit_code.is_some());
    close(&phone, &host, &id).expect("removes");
    desk.wait_terminals("removed", |l| l.is_empty());
    phone.rec.wait("the phone drops it", |s| {
        ready(s) && s.hosts[0].terminals.is_empty()
    });
}

#[test]
fn relaunch_on_resumes_with_flag() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |t| {
        t.has_session && !t.skip_permissions
    });
    let sid = listed_sid(&w, &id);
    assert_eq!(relaunch(&phone, &host, &id, true), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 2);
    assert!(!l[0].contains(&SKIP.to_string()), "{:?}", l[0]);
    assert!(l[1].contains(&SKIP.to_string()), "{:?}", l[1]);
    assert_eq!(sid_of(&l[1]), Some(sid.as_str()), "resumes: {:?}", l[1]);
    desk.wait_terminals("skip on", |l| {
        l.iter()
            .any(|t| t.terminal.to_string() == id && t.spec.skip_permissions == Some(true))
    });
    wait_listed(&phone, "skip on", &id, |t| t.skip_permissions);
    // The same Terminal (same id), still running.
    assert_eq!(listed(&phone, &id).unwrap().exit_code, None);
}

/// Terminal `id`'s session, from the list a Desktop that connects now gets (a Desk that
/// made a request may have skipped the lists pushed meanwhile; none may follow).
fn listed_sid(w: &World, id: &str) -> String {
    let list = w
        .desk()
        .wait_terminals("listed", |l| l.iter().any(|t| t.terminal.to_string() == id));
    list.iter()
        .find(|t| t.terminal.to_string() == id)
        .and_then(|t| t.spec.session_id.clone())
        .expect("a session")
}

#[test]
fn relaunch_off_again() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    assert_eq!(relaunch(&phone, &host, &id, true), Ok(true));
    wait_listed(&phone, "skip on", &id, |t| t.skip_permissions);
    // The list can precede the fake agent's startup log; observe that launch before replacing it again.
    w.home.wait_launches(&cwd, &id, 2);
    assert_eq!(relaunch(&phone, &host, &id, false), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 3);
    assert!(!l[2].contains(&SKIP.to_string()), "{:?}", l[2]);
    assert!(sid_of(&l[2]).is_some(), "resumes: {:?}", l[2]);
    wait_listed(&phone, "skip off", &id, |t| !t.skip_permissions);
}

#[test]
fn relaunch_same_value_returns_false_no_launch() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    assert_eq!(relaunch(&phone, &host, &id, false), Ok(false));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(w.home.launches(&cwd, &id).len(), 1);
    assert!(!listed(&phone, &id).unwrap().skip_permissions);
}

#[test]
fn relaunch_unlinked_codex_refused() {
    let w = World::new();
    let mut desk = w.desk();
    let cwd = w.home.project("api");
    let id = desk.open_session("codex", &cwd, None, "codex");
    w.home.wait_launches(&cwd, &id, 1);
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    assert!(!listed(&phone, &id).unwrap().has_session);
    // Refused before anything is sent (the Daemon would refuse it too: no session to
    // resume).
    let e = relaunch(&phone, &host, &id, true).unwrap_err();
    assert_eq!(e, stale("terminal"));
    assert!(!e.is_indeterminate());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.home.launches(&cwd, &id).len(), 1);
}

/// What the Daemon did about Close and Relaunch: the test points of a Relaunch and of a
/// process's exit.
fn counting_world() -> (World, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let w = World::with_daemon(move |c| {
        let n = n2.clone();
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            if matches!(
                p,
                TestPoint::StartWorker
                    | TestPoint::Signalled
                    | TestPoint::Waited { .. }
                    | TestPoint::ReplacementSpawned { .. }
                    | TestPoint::ExitHandled { .. }
            ) {
                n.fetch_add(1, Ordering::SeqCst);
            }
            false
        })));
    });
    (w, n)
}

/// A phone paired with `w` whose session writer takes `hold` before each frame (a held
/// lock: frames wait, then go out in order).
fn phone_with_hold(w: &World, hold: Arc<Mutex<()>>) -> (Phone, String) {
    let phone = Phone::with(move |c| c.channel_hold = Some(hold));
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let k = s.hosts[0].member.sign_key.clone();
    (phone, k)
}

#[test]
fn close_relaunch_host_offline() {
    let (mut w, acted) = counting_world();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let hold = Arc::new(Mutex::new(()));
    let (phone, host) = phone_with_hold(&w, hold.clone());
    wait_listed(&phone, "listed", &id, |_| true);
    let before = w.desk().wait_terminals("the list", |_| true);
    // Malformed requests are refused before any Host is looked at.
    assert!(matches!(
        relaunch(&phone, &host, "not-an-id", true),
        Err(FfiError::Internal { .. })
    ));
    assert_eq!(
        relaunch(&phone, "not-a-key", &id, true),
        Err(FfiError::UnknownHost)
    );
    assert_eq!(close(&phone, "not-a-key", &id), Err(FfiError::UnknownHost));

    // The Relay records every envelope the phone tries to send, before any check, from now
    // to the end. Each check below runs through an ordered barrier (a no-op Relaunch,
    // answered on the same connection after everything written before it) and compares the
    // count with the barrier's own.
    w.relay.record_payloads(true);
    let barrier = || assert_eq!(relaunch(&phone, &host, &id, false), Ok(false));
    let sent = || sent_by_phone(&w, &phone);
    let n = sent();
    barrier();
    let k = sent() - n;
    assert!(k > 0, "a request is seen at the Relay");
    // Opening a session takes a number of envelopes that depends on retries (a slow
    // machine times a handshake out and tries again): counts start once a session is Ready.
    // Until then the phone has no channel to queue a request in, and the Daemon's effects
    // are checked below.
    let reconnect = || {
        block_on(phone.h.disconnect());
        phone
            .rec
            .wait("offline", |s| s.hosts[0].session != HostSession::Ready);
    };

    // 1. The app goes to the background: the Host's session ends, the Daemon keeps running.
    let first = epoch(&phone);
    reconnect();
    let n = sent();
    assert_eq!(
        relaunch_at(&phone, &host, &id, true, first),
        Err(FfiError::HostOffline)
    );
    assert_eq!(
        close_at(&phone, &host, &id, first),
        Err(FfiError::HostOffline)
    );
    assert_eq!(sent() - n, 0, "nothing left the phone while offline");
    phone.connect();
    let s = phone.rec.wait("ready again", ready);
    assert!(s.hosts[0].session_epoch > first, "a new session");
    let n = sent();
    barrier();
    assert_eq!(
        sent() - n,
        k,
        "nothing went out later either: only the barrier"
    );

    // 2. A confirmation given in the old session sends nothing on the new one, even before
    // the app has seen the new session.
    let n = sent();
    assert_eq!(
        relaunch_at(&phone, &host, &id, true, first),
        Err(stale("session"))
    );
    assert_eq!(close_at(&phone, &host, &id, first), Err(stale("session")));
    barrier();
    assert_eq!(sent() - n, k, "only the barrier");

    // The count does see a request that goes out late: a no-op Relaunch held in the
    // session's writer, released after a while, then the barrier.
    let n = sent();
    let held = hold.lock().unwrap();
    let h = phone.h.clone();
    let (host2, id2, e) = (host.clone(), id.clone(), epoch(&phone));
    let late = std::thread::spawn(move || block_on(h.relaunch_terminal(host2, id2, false, e)));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sent() - n, 0, "still held");
    drop(held);
    assert_eq!(late.join().unwrap(), Ok(false));
    barrier();
    assert_eq!(sent() - n, 2 * k, "the late request is counted");

    assert_eq!(
        acted.load(Ordering::SeqCst),
        0,
        "the Daemon closed or relaunched nothing"
    );
    assert_eq!(w.home.launches(&cwd, &id).len(), 1, "one start only");
    // A Desktop that connects now gets the current list.
    let after = w.desk().wait_terminals("the list", |_| true);
    let pick = |l: &[TerminalInfo]| {
        l.iter()
            .map(|t| (t.terminal, t.pid, t.exit_code, t.spec.skip_permissions))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pick(&after),
        pick(&before),
        "the Desktop's list is unchanged"
    );
    assert!(after[0].pid.is_some_and(alive), "the agent still runs");
    // The counter does see a Relaunch that is delivered.
    assert_eq!(relaunch(&phone, &host, &id, true), Ok(true));
    assert!(acted.load(Ordering::SeqCst) > 0);

    // 3. The phone stays at the Relay, the Daemon goes away: nothing is sent to it, then or
    // once it is back (its first barrier).
    let now = epoch(&phone);
    let n = sent_by_phone(&w, &phone);
    w.stop_daemon();
    phone
        .rec
        .wait("host offline", |s| s.hosts[0].session != HostSession::Ready);
    let gone = sent_by_phone(&w, &phone) - n;
    assert_eq!(
        relaunch_at(&phone, &host, &id, false, now),
        Err(FfiError::HostOffline)
    );
    assert_eq!(
        close_at(&phone, &host, &id, now),
        Err(FfiError::HostOffline)
    );
    assert_eq!(
        sent_by_phone(&w, &phone) - n,
        gone,
        "nothing left the phone while the Host was gone"
    );
    // Back (the Daemon restores the Terminal as it was, skip on): once Ready, only the
    // barrier, a no-op, goes out, and the Daemon closed and relaunched nothing.
    w.start_daemon();
    wait_listed(&phone, "restored", &id, |t| t.skip_permissions);
    let effects = acted.load(Ordering::SeqCst);
    let n = sent_by_phone(&w, &phone);
    assert_eq!(relaunch(&phone, &host, &id, true), Ok(false));
    assert_eq!(sent_by_phone(&w, &phone) - n, k, "only the barrier");
    assert_eq!(
        acted.load(Ordering::SeqCst),
        effects,
        "nothing closed or relaunched"
    );
    let list = w.desk().wait_terminals("the list", |_| true);
    assert!(
        list.iter().any(|t| t.terminal.to_string() == id
            && t.exit_code.is_none()
            && t.spec.skip_permissions == Some(true)),
        "still listed, still on: {list:?}"
    );
    w.relay.record_payloads(false);
}

#[test]
fn a_replaced_session_or_ineligible_terminal_sends_nothing() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let ended = desk.open_agent(&w.home.project("api"), "ended");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    let old = epoch(&phone);
    // The session is replaced underneath (the app has not rendered the new one).
    block_on(phone.h.disconnect());
    phone.connect();
    phone.rec.wait("a new session", |s| {
        ready(s) && s.hosts[0].session_epoch > old
    });
    w.relay.record_payloads(true);
    // One no-op request: what a barrier sends.
    assert_eq!(relaunch(&phone, &host, &id, false), Ok(false));
    let k = sent_by_phone(&w, &phone);
    assert!(k > 0);
    assert_eq!(
        relaunch_at(&phone, &host, &id, true, old),
        Err(stale("session"))
    );
    assert_eq!(close_at(&phone, &host, &id, old), Err(stale("session")));
    // Unknown Terminals and ended ones are not relaunched.
    let other = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        relaunch(&phone, &host, &other, true),
        Err(stale("terminal"))
    );
    assert_eq!(close(&phone, &host, &other), Err(stale("terminal")));
    // The barrier: answered after everything written before it on this connection.
    assert_eq!(relaunch(&phone, &host, &id, false), Ok(false));
    w.relay.record_payloads(false);
    assert_eq!(
        sent_by_phone(&w, &phone),
        2 * k,
        "only the two no-op requests"
    );
    // A Desktop that connects now gets the current list.
    let list = w.desk().wait_terminals("pids", |l| {
        l.iter()
            .any(|t| t.terminal.to_string() == ended && t.pid.is_some())
    });
    let pid = list
        .iter()
        .find(|t| t.terminal.to_string() == ended)
        .and_then(|t| t.pid)
        .unwrap();
    std::process::Command::new("kill")
        .arg(pid.to_string())
        .status()
        .unwrap();
    wait_listed(&phone, "ended", &ended, |t| t.exit_code.is_some());
    assert_eq!(
        relaunch(&phone, &host, &ended, true),
        Err(stale("terminal"))
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.home.launches(&cwd, &id).len(), 1);
    // With the session it shows, it works, and the Relay sees it go out (the recording
    // does see what the phone sends).
    w.relay.record_payloads(true);
    assert_eq!(relaunch(&phone, &host, &id, true), Ok(true));
    w.relay.record_payloads(false);
    assert!(sent_by_phone(&w, &phone) > 0);
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn relaunch_session_ends_midway_fails_not_hangs() {
    type Gate = Arc<Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>>;
    let gate: Gate = Arc::default();
    let g2 = gate.clone();
    let w = World::with_daemon(move |c| {
        let g = g2.clone();
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            if p == TestPoint::Signalled {
                if let Some((entered, release)) = g.lock().unwrap().take() {
                    let _ = entered.send(());
                    let _ = release.recv_timeout(T);
                }
            }
            false
        })));
    });
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    let (etx, entered) = std::sync::mpsc::channel();
    let (release, rrx) = std::sync::mpsc::channel();
    *gate.lock().unwrap() = Some((etx, rrx));
    let h = phone.h.clone();
    let (host2, id2) = (host.clone(), id.clone());
    let e = epoch(&phone);
    let t = std::thread::spawn(move || block_on(h.relaunch_terminal(host2, id2, true, e)));
    entered
        .recv_timeout(T)
        .expect("the Daemon holds the Relaunch");
    let start = Instant::now();
    block_on(phone.h.disconnect());
    let r = t.join().unwrap();
    assert_eq!(
        r,
        Err(FfiError::Indeterminate {
            reason: "ended".into()
        })
    );
    assert!(start.elapsed() < Duration::from_secs(5), "no hang");
    // The Relaunch finishes after all: the next list shows the new value.
    release.send(()).unwrap();
    w.home.wait_launches(&cwd, &id, 2);
    phone.connect();
    wait_listed(&phone, "skip on after reconnect", &id, |t| {
        t.skip_permissions
    });
}

#[test]
fn terminal_view_skip_and_session_fields() {
    let info = |skip: Option<bool>, sid: Option<&str>| TerminalInfo {
        rights: None,
        terminal: uuid::Uuid::new_v4(),
        spec: LaunchSpec {
            agent: Some("claude".into()),
            shell_mode: Some("claude".into()),
            cwd: "/p".into(),
            session_id: sid.map(str::to_string),
            skip_permissions: skip,
            ..Default::default()
        },
        meta: Default::default(),
        created_at_ms: 1,
        pid: Some(5),
        exit_code: None,
        agent_status: None,
        background: None,
        status_at_ms: None,
        completion_attention: None,
        last_line: None,
        artifacts: Vec::new(),
        permission_prompt: None,
        input_refused: false,
        input_held: false,
        own_screen: false,
        conversation: None,
        older_agent: None,
        place: None,
        projects: None,
        notices: Vec::new(),
        waits_for: None,
        quiet: false,
    };
    let v = |skip, sid| TerminalView::from(&info(skip, sid));
    assert!(v(Some(true), Some("s")).skip_permissions);
    assert!(!v(Some(false), Some("s")).skip_permissions);
    assert!(!v(None, Some("s")).skip_permissions);
    assert!(v(None, Some("s")).has_session);
    assert!(!v(None, Some("")).has_session);
    assert!(!v(None, None).has_session);
}

// ---- Startup Parameters -----------------------------------------------

/// Applies `list` as the Startup Parameters of `id`, confirmed in the session and for the
/// agent session the phone shows now.
fn apply(phone: &Phone, host: &str, id: &str, list: &[&str]) -> Result<bool, FfiError> {
    let sid = listed(phone, id)
        .and_then(|t| t.session_id)
        .unwrap_or_default();
    apply_as(phone, host, id, list, &sid, epoch(phone))
}

fn apply_as(
    phone: &Phone,
    host: &str,
    id: &str,
    list: &[&str],
    sid: &str,
    epoch: u64,
) -> Result<bool, FfiError> {
    let op = phone.h.begin_startup_parameters();
    block_on(phone.h.apply_startup_parameters(
        host.into(),
        id.into(),
        list.iter().map(|s| s.to_string()).collect(),
        sid.into(),
        epoch,
        op,
    ))
}

fn words(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| s.to_string()).collect()
}

fn offered(s: &RingSnapshot, agent: &str) -> Vec<String> {
    s.offered_parameters
        .iter()
        .find(|o| o.agent == agent)
        .map(|o| o.entries.clone())
        .unwrap_or_default()
}

/// A fake Pi Terminal on session `sid` in `cwd`.
fn pi_with_session(w: &World, desk: &mut Desk, project: &str) -> (std::path::PathBuf, String) {
    let cwd = w.home.project(project);
    let sid = uuid::Uuid::new_v4().to_string();
    let id = desk.open_session("pi", &cwd, Some(&sid), "pi");
    w.home.wait_launches(&cwd, &id, 1);
    (cwd, id)
}

#[test]
fn params_apply_from_mobile_relaunches_with_words() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |t| t.startup_parameters.is_empty());
    let sid = listed_sid(&w, &id);
    assert_eq!(apply(&phone, &host, &id, &["--model opus"]), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 2);
    assert_eq!(sid_of(&l[1]), Some(sid.as_str()), "resumes: {:?}", l[1]);
    assert!(
        l[1].ends_with(&words(&["--model", "opus"])),
        "the words after the resume: {:?}",
        l[1]
    );
    assert_eq!(l[1].len(), l[0].len() + 2, "only the two words: {:?}", l[1]);
    wait_listed(&phone, "listed with them", &id, |t| {
        t.startup_parameters == ["--model opus"] && t.exit_code.is_none()
    });
    // Seen on a Terminal: offered for claude, with nothing asked of the phone.
    let s = phone
        .rec
        .wait("offered", |s| offered(s, "claude") == ["--model opus"]);
    assert!(offered(&s, "codex").is_empty());
}

#[test]
fn params_apply_keeps_skip_and_skip_change_keeps_parameters() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    // Skip on first, then parameters: both.
    assert_eq!(relaunch(&phone, &host, &id, true), Ok(true));
    wait_listed(&phone, "skip on", &id, |t| t.skip_permissions);
    w.home.wait_launches(&cwd, &id, 2);
    assert_eq!(apply(&phone, &host, &id, &["--model opus"]), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 3);
    assert!(l[2].contains(&SKIP.to_string()), "{:?}", l[2]);
    assert!(l[2].ends_with(&words(&["--model", "opus"])), "{:?}", l[2]);
    wait_listed(&phone, "both", &id, |t| {
        t.skip_permissions && t.startup_parameters == ["--model opus"]
    });
    // M-2: the skip switch leaves the parameters as they are.
    assert_eq!(relaunch(&phone, &host, &id, false), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 4);
    assert!(!l[3].contains(&SKIP.to_string()), "{:?}", l[3]);
    assert!(l[3].ends_with(&words(&["--model", "opus"])), "{:?}", l[3]);
    wait_listed(&phone, "skip off, parameters kept", &id, |t| {
        !t.skip_permissions && t.startup_parameters == ["--model opus"]
    });
}

#[test]
fn params_empty_list_clears_and_same_set_returns_false() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    assert_eq!(
        apply(&phone, &host, &id, &["--model opus", "--effort high"]),
        Ok(true)
    );
    wait_listed(&phone, "set", &id, |t| t.startup_parameters.len() == 2);
    w.home.wait_launches(&cwd, &id, 2);
    // The same set: nothing restarts.
    assert_eq!(
        apply(&phone, &host, &id, &["--model opus", "--effort high"]),
        Ok(false)
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(w.home.launches(&cwd, &id).len(), 2);
    assert_eq!(apply(&phone, &host, &id, &[]), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 3);
    assert_eq!(l[2].len(), l[0].len(), "no words: {:?} {:?}", l[0], l[2]);
    assert!(!l[2].iter().any(|a| a == "--model" || a == "--effort"));
    wait_listed(&phone, "cleared", &id, |t| t.startup_parameters.is_empty());
}

#[test]
fn params_refused_entry_is_parameter_refused() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    let pid = w
        .desk()
        .wait_terminals("its pid", |l| l.iter().any(|t| t.pid.is_some()))[0]
        .pid
        .unwrap();
    let e = apply(&phone, &host, &id, &["--resume x"]).unwrap_err();
    match &e {
        FfiError::ParameterRefused {
            entry,
            code,
            reason,
        } => {
            assert_eq!(entry, "--resume x");
            assert!(
                ["managed", "movesSession"].contains(&code.as_str()),
                "{code}"
            );
            assert!(!reason.is_empty());
        }
        other => panic!("{other:?}"),
    }
    assert!(!e.is_indeterminate());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.home.launches(&cwd, &id).len(), 1, "no new launch");
    assert!(alive(pid), "the old process still runs");
    // The shared rules are checked on the phone: nothing goes out.
    assert_eq!(
        apply(&phone, &host, &id, &["--a", " --a"]),
        Err(FfiError::InvalidParameter {
            reason: "duplicate".into()
        })
    );
}

#[test]
fn params_for_pi_without_skip_flag_and_secret_redacted() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = pi_with_session(&w, &mut desk, "pi");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |t| {
        t.agent.as_deref() == Some("pi") && t.has_session
    });
    let e = apply(&phone, &host, &id, &["--api-key sk-test"]).unwrap_err();
    match &e {
        FfiError::ParameterRefused {
            entry,
            code,
            reason,
        } => {
            assert_eq!(code, "secret");
            assert!(!entry.contains("sk-test"), "{entry}");
            assert!(!reason.contains("sk-test"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(apply(&phone, &host, &id, &["--thinking high"]), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 2);
    assert!(
        l[1].ends_with(&words(&["--thinking", "high"])),
        "{:?}",
        l[1]
    );
    wait_listed(&phone, "listed", &id, |t| {
        t.startup_parameters == ["--thinking high"]
    });
    // The skip switch still does not relaunch Pi (no skip-permissions flag).
    assert_eq!(relaunch(&phone, &host, &id, true), Err(stale("terminal")));
}

#[test]
fn params_on_ended_terminal_starts_again() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    assert_eq!(apply(&phone, &host, &id, &["--ottiri-test-exit"]), Ok(true));
    wait_listed(&phone, "ended by itself", &id, |t| t.exit_code == Some(3));
    w.home.wait_launches(&cwd, &id, 2);
    // The skip switch is not for an ended Terminal; parameters are.
    assert_eq!(relaunch(&phone, &host, &id, true), Err(stale("terminal")));
    assert_eq!(apply(&phone, &host, &id, &[]), Ok(true));
    let l = w.home.wait_launches(&cwd, &id, 3);
    assert!(
        !l[2].contains(&"--ottiri-test-exit".to_string()),
        "{:?}",
        l[2]
    );
    wait_listed(&phone, "running again", &id, |t| {
        t.exit_code.is_none() && t.startup_parameters.is_empty()
    });
}

#[test]
fn params_stale_or_offline_sends_nothing() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let codex = desk.open_session("codex", &w.home.project("api"), None, "codex");
    let (phone, host) = phone_on(&w);
    wait_listed(&phone, "listed", &id, |_| true);
    wait_listed(&phone, "codex listed", &codex, |_| true);
    let sid = listed_sid(&w, &id);
    let old = epoch(&phone);
    block_on(phone.h.disconnect());
    phone
        .rec
        .wait("offline", |s| s.hosts[0].session != HostSession::Ready);
    assert_eq!(
        apply_as(&phone, &host, &id, &["--model opus"], &sid, old),
        Err(FfiError::HostOffline)
    );
    phone.connect();
    phone.rec.wait("a new session", |s| {
        ready(s) && s.hosts[0].session_epoch > old
    });
    w.relay.record_payloads(true);
    let n = sent_by_phone(&w, &phone);
    // The old session, an unlisted Terminal, one without a session, another agent session.
    assert_eq!(
        apply_as(&phone, &host, &id, &["--model opus"], &sid, old),
        Err(stale("session"))
    );
    let other = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        apply(&phone, &host, &other, &["--model opus"]),
        Err(stale("terminal"))
    );
    assert_eq!(
        apply(&phone, &host, &codex, &["--model opus"]),
        Err(stale("terminal"))
    );
    assert_eq!(
        apply_as(
            &phone,
            &host,
            &id,
            &["--model opus"],
            "another",
            epoch(&phone)
        ),
        Err(stale("terminal"))
    );
    assert_eq!(
        apply(&phone, &host, &id, &["--a\tb"]),
        Err(FfiError::InvalidParameter {
            reason: "control".into()
        })
    );
    assert_eq!(sent_by_phone(&w, &phone) - n, 0, "nothing left the phone");
    w.relay.record_payloads(false);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.home.launches(&cwd, &id).len(), 1);
}

#[test]
fn params_withdrawn_or_late_in_the_writer_never_go_out() {
    let w = World::new();
    let mut desk = w.desk();
    let (cwd, id) = claude_with_session(&w, &mut desk, "web");
    let hold = Arc::new(Mutex::new(()));
    let (phone, host) = phone_with_hold(&w, hold.clone());
    wait_listed(&phone, "listed", &id, |_| true);
    let sid = listed_sid(&w, &id);
    let e = epoch(&phone);
    let start = |op: u64| {
        let h = phone.h.clone();
        let (host, id, sid) = (host.clone(), id.clone(), sid.clone());
        std::thread::spawn(move || {
            block_on(h.apply_startup_parameters(host, id, vec!["--model opus".into()], sid, e, op))
        })
    };
    // 1. Withdrawn while the real writer is blocked (on a no-op Relaunch ahead of it):
    // never written.
    let held = hold.lock().unwrap();
    let blocker = {
        let h = phone.h.clone();
        let (host, id) = (host.clone(), id.clone());
        std::thread::spawn(move || block_on(h.relaunch_terminal(host, id, false, e)))
    };
    std::thread::sleep(Duration::from_millis(200));
    let op1 = phone.h.begin_startup_parameters();
    let t = start(op1);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        phone.h.cancel_startup_parameters(op1),
        "withdrawn before the send"
    );
    assert_eq!(t.join().unwrap(), Err(stale("cancelled")));
    // 2. Past its send deadline in the blocked writer: never written.
    let t = start(phone.h.begin_startup_parameters());
    let r = t.join().unwrap();
    assert_eq!(r, Err(FfiError::Timeout));
    // 3. Withdrawn before it started: kept until its call consumes it, then it never sends.
    let op3 = phone.h.begin_startup_parameters();
    for _ in 0..40 {
        // Many other operations come and go meanwhile: the withdrawal is not forgotten.
        let other = phone.h.begin_startup_parameters();
        assert!(phone.h.cancel_startup_parameters(other));
    }
    assert!(phone.h.cancel_startup_parameters(op3));
    assert!(phone.h.cancel_startup_parameters(op3), "still withdrawn");
    assert_eq!(start(op3).join().unwrap(), Err(stale("cancelled")));
    // Consumed: nothing left to withdraw.
    assert!(!phone.h.cancel_startup_parameters(op3));
    // Never begun: not withdrawn, and a call with it is refused.
    assert!(!phone.h.cancel_startup_parameters(u64::MAX));
    assert!(matches!(
        start(u64::MAX).join().unwrap(),
        Err(FfiError::Internal { .. })
    ));
    drop(held);
    // The writer goes on; nothing of these reached the Daemon.
    assert_eq!(blocker.join().unwrap(), Ok(false));
    assert_eq!(relaunch(&phone, &host, &id, false), Ok(false));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.home.launches(&cwd, &id).len(), 1, "no Relaunch");
    // Once written it is the Daemon's: a withdrawal while the Relaunch runs says so.
    let op4 = phone.h.begin_startup_parameters();
    let t = start(op4);
    w.home.wait_launches(&cwd, &id, 2);
    assert!(!phone.h.cancel_startup_parameters(op4), "already sent");
    assert_eq!(t.join().unwrap(), Ok(true));
    // The call has ended: nothing to withdraw.
    assert!(!phone.h.cancel_startup_parameters(op4));
}

#[test]
fn offered_list_merges_seen_adds_and_removes() {
    let w = World::new();
    let mut desk = w.desk();
    let cwd = w.home.project("api");
    let sid = uuid::Uuid::new_v4().to_string();
    let codex = desk.open(
        LaunchSpec {
            agent: Some("codex".into()),
            shell_mode: Some("claude".into()),
            cwd: cwd.to_string_lossy().into_owned(),
            session_id: Some(sid),
            startup_parameters: Some(vec!["-m o3".into()]),
            ..Default::default()
        },
        "codex",
    );
    w.home.wait_launches(&cwd, &codex, 1);
    let (phone, host) = phone_on(&w);
    // A Desktop's parameters are offered without any app call, and written.
    phone
        .rec
        .wait("offered", |s| offered(s, "codex") == ["-m o3"]);
    wait_until("prefs.json", T, || {
        std::fs::read_to_string(phone.path("prefs.json")).is_ok_and(|p| p.contains("\"-m o3\""))
    });
    // Added after an Apply: new entries only, in order.
    block_on(
        phone
            .h
            .add_offered_parameters("claude".into(), words(&["--a", "--b", "--a"])),
    )
    .unwrap();
    block_on(
        phone
            .h
            .add_offered_parameters("claude".into(), words(&["--b", "--c"])),
    )
    .unwrap();
    phone
        .rec
        .wait("added", |s| offered(s, "claude") == ["--a", "--b", "--c"]);
    // Removing: refused while a Terminal of that agent holds it.
    assert_eq!(
        block_on(
            phone
                .h
                .remove_offered_parameter("codex".into(), "-m o3".into())
        ),
        Ok(false)
    );
    assert_eq!(
        block_on(
            phone
                .h
                .remove_offered_parameter("claude".into(), "--b".into())
        ),
        Ok(true)
    );
    phone
        .rec
        .wait("removed", |s| offered(s, "claude") == ["--a", "--c"]);
    // Held only by another agent: removable.
    block_on(
        phone
            .h
            .add_offered_parameters("claude".into(), words(&["-m o3"])),
    )
    .unwrap();
    assert_eq!(
        block_on(
            phone
                .h
                .remove_offered_parameter("claude".into(), "-m o3".into())
        ),
        Ok(true)
    );
    // Last known lists count too: the Host offline, its Terminal still holds the entry.
    block_on(phone.h.disconnect());
    phone
        .rec
        .wait("offline", |s| s.hosts[0].session != HostSession::Ready);
    assert_eq!(
        block_on(
            phone
                .h
                .remove_offered_parameter("codex".into(), "-m o3".into())
        ),
        Ok(false)
    );
    // The Terminal closed: the entry can go, and comes back when seen again.
    phone.connect();
    phone.rec.wait("ready", ready);
    assert_eq!(close(&phone, &host, &codex), Ok(()));
    phone
        .rec
        .wait("closed", |s| ready(s) && s.hosts[0].terminals.is_empty());
    assert_eq!(
        block_on(
            phone
                .h
                .remove_offered_parameter("codex".into(), "-m o3".into())
        ),
        Ok(true)
    );
    phone.rec.wait("gone", |s| offered(s, "codex").is_empty());
    let (_, again) = claude_with_session(&w, &mut desk, "web");
    // A second Desktop can see the new Terminal before the phone receives its list.
    // Apply is fenced against the phone's own current snapshot.
    wait_listed(&phone, "replacement listed on phone", &again, |_| true);
    assert_eq!(apply(&phone, &host, &again, &["--model opus"]), Ok(true));
    phone.rec.wait("seen again", |s| {
        offered(s, "claude").contains(&"--model opus".to_string())
    });
}

#[test]
fn offered_keeps_what_each_list_showed() {
    let w = World::new();
    let mut desk = w.desk();
    let (_cwd, id) = claude_with_session(&w, &mut desk, "web");
    // Every change of the offered list waits while `gate` is held.
    let gate = Arc::new(Mutex::new(()));
    let g2 = gate.clone();
    let phone = Phone::with(move |c| {
        let g = g2.clone();
        c.offered_hook = Some(Arc::new(move || drop(g.lock().unwrap())));
    });
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let host = s.hosts[0].member.sign_key.clone();
    wait_listed(&phone, "listed", &id, |_| true);
    // A list shows --a, then one shows --b, while the writes wait on the queue: the write
    // of the first list still offers --a (it carries what that list showed).
    let held = gate.lock().unwrap();
    assert_eq!(apply(&phone, &host, &id, &["--a"]), Ok(true));
    wait_listed(&phone, "shows --a", &id, |t| {
        t.startup_parameters == ["--a"]
    });
    assert_eq!(apply(&phone, &host, &id, &["--b"]), Ok(true));
    wait_listed(&phone, "shows --b", &id, |t| {
        t.startup_parameters == ["--b"]
    });
    drop(held);
    phone.rec.wait("both offered", |s| {
        let o = offered(s, "claude");
        o.contains(&"--a".to_string()) && o.contains(&"--b".to_string())
    });
}

#[test]
fn offered_needs_ring_and_forget_clears_it() {
    let w = World::new();
    // Every change of the offered list waits while `gate` is held.
    let gate = Arc::new(Mutex::new(()));
    let g2 = gate.clone();
    let phone = Phone::with(move |c| {
        let g = g2.clone();
        c.offered_hook = Some(Arc::new(move || drop(g.lock().unwrap())));
    });
    w.pair(&phone);
    phone.connect();
    phone.rec.wait("ready", ready);
    block_on(
        phone
            .h
            .add_offered_parameters("claude".into(), words(&["--a"])),
    )
    .unwrap();
    phone
        .rec
        .wait("offered", |s| offered(s, "claude") == ["--a"]);
    // A write made for the first Ring still queued when the forget runs: the queue is held
    // by an earlier write, the forget is queued behind it, the late write behind the forget
    // (its enrollment taken before the forget ran). The late write finds another enrollment
    // and writes nothing; nothing of it reaches the next pairing.
    let held = gate.lock().unwrap();
    let h = phone.h.clone();
    let first = std::thread::spawn(move || {
        block_on(h.add_offered_parameters("claude".into(), vec!["--first".into()]))
    });
    std::thread::sleep(Duration::from_millis(100));
    let h = phone.h.clone();
    let forget = std::thread::spawn(move || block_on(h.forget()));
    std::thread::sleep(Duration::from_millis(100));
    let h = phone.h.clone();
    let late = std::thread::spawn(move || {
        block_on(h.add_offered_parameters("claude".into(), vec!["--late".into()]))
    });
    std::thread::sleep(Duration::from_millis(100));
    drop(held);
    assert_eq!(first.join().unwrap(), Ok(()));
    forget.join().unwrap().unwrap();
    assert_eq!(late.join().unwrap(), Err(FfiError::NotPaired));
    assert!(
        !std::fs::read_to_string(phone.path("prefs.json"))
            .unwrap_or_default()
            .contains("--late"),
        "the late write wrote nothing"
    );
    let s = phone.rec.wait("unpaired", |s| s.ring_id.is_none());
    assert!(s.offered_parameters.is_empty());
    assert_eq!(
        block_on(
            phone
                .h
                .add_offered_parameters("claude".into(), words(&["--b"]))
        ),
        Err(FfiError::NotPaired)
    );
    assert_eq!(
        block_on(
            phone
                .h
                .remove_offered_parameter("claude".into(), "--a".into())
        ),
        Err(FfiError::NotPaired)
    );
    assert!(
        !phone.path("prefs.json").exists() || {
            let p = std::fs::read_to_string(phone.path("prefs.json")).unwrap();
            !p.contains("startupParameters")
        }
    );
    // Paired again: nothing of the first Ring.
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready again", ready);
    assert!(s.offered_parameters.is_empty());
}
