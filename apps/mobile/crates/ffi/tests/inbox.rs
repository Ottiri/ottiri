//! What the Inbox is built from: the agent Terminals of each Host with their Agent Status,
//! status time and last line, the last known Terminals of a Host without a session, read
//! marks, and the phone's foreground state at the Relay.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::store::{Store, READS_FILE};
use ottiri_ffi::{
    AgentState, HostSession, HostView, LastLineView, Link, Phase, PresenceView, RingHandle,
    RingSnapshot, Speaker, TerminalView,
};
use ottiri_protocol::msg::{AgentStatus, ClientMsg};
use ottiri_protocol::ring::SignKey;
use ottiri_protocol::LaunchSpec;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn paired(w: &World) -> Phone {
    paired_with(w, |_| {})
}

fn paired_with(w: &World, tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> Phone {
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone
}

fn host(s: &RingSnapshot) -> Option<HostView> {
    s.hosts.first().cloned()
}

fn term(s: &RingSnapshot, id: &str) -> Option<TerminalView> {
    host(s)?.terminals.into_iter().find(|t| t.id == id)
}

/// The Host is Ready and has listed its Terminals in this session.
fn current(s: &RingSnapshot) -> bool {
    host(s).is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

fn me(phone: &Phone) -> SignKey {
    SignKey::parse(&phone.h.snapshot().me.unwrap().sign_key).unwrap()
}

fn line(from: Speaker, text: &str) -> Option<LastLineView> {
    Some(LastLineView {
        from,
        text: text.into(),
        sender: None,
        sender_skip: 0,
    })
}

fn claude_with_session(cwd: &std::path::Path, sid: &str) -> LaunchSpec {
    LaunchSpec {
        agent: Some("claude".into()),
        shell_mode: Some("claude".into()),
        cwd: cwd.to_string_lossy().into_owned(),
        session_id: Some(sid.into()),
        ..Default::default()
    }
}

#[test]
fn mobile_list_has_direct_agents_only() {
    let w = World::new();
    let mut desk = w.desk();
    let cwd = w.home.project("p");
    let shell = desk.open(
        LaunchSpec {
            shell_mode: Some("raw".into()),
            cwd: cwd.to_string_lossy().into_owned(),
            ..Default::default()
        },
        "shell",
    );
    // No agent named: the Daemon runs claude.
    let claude = desk.open(
        LaunchSpec {
            shell_mode: Some("claude".into()),
            cwd: cwd.to_string_lossy().into_owned(),
            ..Default::default()
        },
        "claude",
    );
    let phone = paired(&w);
    phone.connect();
    let s = phone.rec.wait("the agent listed", |s| {
        current(s) && term(s, &claude).is_some()
    });
    assert_eq!(term(&s, &claude).unwrap().agent.as_deref(), Some("claude"));
    // The Daemon never tells a Mobile about shell Terminals.
    assert!(term(&s, &shell).is_none());
}

#[test]
fn status_at_and_last_line_reach_the_snapshot() {
    let w = World::new();
    let mut desk = w.desk();
    let cwd = w.home.project("p");
    let sid = uuid::Uuid::new_v4().to_string();
    w.home.say(&cwd, &sid, false, "Hello\nthere.");
    let id = desk.open(claude_with_session(&cwd, &sid), "t");
    let phone = paired(&w);
    phone.connect();
    let s = phone.rec.wait("the last line", |s| {
        term(s, &id).is_some_and(|t| t.last_line == line(Speaker::Agent, "Hello there."))
    });
    let t = term(&s, &id).unwrap();
    assert_eq!(
        (t.agent_status, t.status_at_ms, t.unread),
        (None, None, false)
    );
    let run = w.home.run_of(&cwd, &id);
    w.home.say(&cwd, &sid, true, "fix the tests");
    desk.event(&id, run, AgentStatus::Working);
    let s = phone.rec.wait("working, with the user's line", |s| {
        term(s, &id).is_some_and(|t| {
            t.agent_status == Some(AgentState::Working)
                && t.last_line == line(Speaker::User, "fix the tests")
        })
    });
    let working = term(&s, &id).unwrap().status_at_ms.expect("a status time");
    assert!(!term(&s, &id).unwrap().unread);
    w.home.say(&cwd, &sid, false, "Tests pass.");
    desk.event(&id, run, AgentStatus::Finished);
    let s = phone.rec.wait("finished, with the agent's line", |s| {
        term(s, &id).is_some_and(|t| {
            t.agent_status == Some(AgentState::Finished)
                && t.last_line == line(Speaker::Agent, "Tests pass.")
        })
    });
    assert!(term(&s, &id).unwrap().status_at_ms.unwrap() > working);
    phone
        .rec
        .wait("unread", |s| term(s, &id).is_some_and(|t| t.unread));
}

#[test]
fn offline_host_keeps_last_terminals_marked_stale() {
    let mut w = World::new();
    let id = w.desk().open_agent(&w.home.project("p"), "t");
    let phone = paired(&w);
    phone.connect();
    let s = phone
        .rec
        .wait("listed", |s| current(s) && term(s, &id).is_some());
    let synced = host(&s).unwrap().synced_at_ms.expect("a sync time");
    w.stop_daemon();
    let s = phone.rec.wait("Ottiri closed", |s| {
        host(s).is_some_and(|h| matches!(h.member.presence, PresenceView::Closed { .. }))
    });
    let h = host(&s).unwrap();
    assert_eq!(h.session, HostSession::Offline);
    assert!(h.stale);
    assert_eq!(h.synced_at_ms, Some(synced));
    assert_eq!(
        h.terminals.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        vec![id.clone()]
    );
    w.start_daemon();
    let s = phone.rec.wait("listed again", current);
    assert!(host(&s).unwrap().synced_at_ms.unwrap() >= synced);
}

#[test]
fn disconnect_keeps_terminals_stale_until_reconnected() {
    let w = World::new();
    let id = w.desk().open_agent(&w.home.project("p"), "t");
    let phone = paired(&w);
    phone.connect();
    phone
        .rec
        .wait("listed", |s| current(s) && term(s, &id).is_some());
    block_on(phone.h.disconnect());
    let s = phone.h.snapshot();
    assert_eq!(s.link, Link::Idle);
    let h = host(&s).unwrap();
    assert_eq!(h.session, HostSession::Offline);
    assert!(h.stale);
    assert!(term(&s, &id).is_some(), "the last known Terminals stay");
    phone.connect();
    phone
        .rec
        .wait("current again", |s| current(s) && term(s, &id).is_some());
}

#[test]
fn connect_reports_foreground_and_background_leaves() {
    let w = World::new();
    let srv = w.srv.as_ref().unwrap();
    let phone = paired(&w);
    let key = me(&phone);
    let base = srv.connections();
    phone.connect();
    wait_until("online in the foreground", T, || {
        w.relay
            .presence(&w.ring_id(), &key)
            .is_some_and(|p| p.online && p.foreground)
    });
    phone.rec.wait("a session to the Host", current);
    wait_until("the Daemon has the phone's session", T, || {
        srv.connections() > base
    });
    block_on(phone.h.disconnect());
    let p = w.relay.presence(&w.ring_id(), &key).unwrap();
    assert!(!p.online && !p.foreground);
    assert_eq!(p.last_reason.as_deref(), Some("background"));
    // No session stays open at the Daemon.
    wait_until("the phone's session ends at the Daemon", T, || {
        srv.connections() == base
    });
    phone.connect();
    wait_until("in the foreground again", T, || {
        w.relay
            .presence(&w.ring_id(), &key)
            .is_some_and(|p| p.online && p.foreground)
    });
}

/// Waits until the read marks on disk satisfy `pred`.
fn wait_reads(phone: &Phone, what: &str, pred: impl Fn(&ottiri_ffi::store::Reads) -> bool) {
    let store = Store::new(phone.dir.path().to_path_buf());
    wait_until(what, T, || pred(&store.load_reads()));
}

#[test]
fn finished_is_unread_until_marked_read_then_again_after_next_finish() {
    // A Host that says nothing about what was seen: this phone keeps its own mark.
    let w = World::with_daemon(|c| {
        c.hide_capabilities = vec!["term.completion-attention".into(), "notice".into()]
    });
    let mut desk = w.desk();
    let cwd = w.home.project("p");
    let id = desk.open_agent(&cwd, "t");
    let run = w.home.run_of(&cwd, &id);
    let phone = paired(&w);
    phone.connect();
    phone.rec.wait("listed", |s| term(s, &id).is_some());
    desk.event(&id, run, AgentStatus::Finished);
    let s = phone
        .rec
        .wait("unread", |s| term(s, &id).is_some_and(|t| t.unread));
    let host_key = host(&s).unwrap().member.sign_key;
    let first = term(&s, &id).unwrap().status_at_ms.unwrap();
    phone.h.mark_read(host_key.clone(), id.clone(), first, None);
    phone.rec.wait("read", |s| {
        term(s, &id).is_some_and(|t| !t.unread && t.agent_status == Some(AgentState::Finished))
    });
    wait_reads(&phone, "the mark is on disk", |r| {
        r.values().any(|at| *at == first)
    });
    // The mark survives a restart.
    let phone = phone.restart(|_| {});
    phone.connect();
    let s = phone.rec.wait("listed after the restart", |s| {
        current(s) && term(s, &id).is_some()
    });
    assert!(!term(&s, &id).unwrap().unread);
    // The next turn finishes: unread again.
    desk.event(&id, run, AgentStatus::Working);
    phone.rec.wait("working", |s| {
        term(s, &id).is_some_and(|t| t.agent_status == Some(AgentState::Working))
    });
    desk.event(&id, run, AgentStatus::Finished);
    let s = phone
        .rec
        .wait("unread again", |s| term(s, &id).is_some_and(|t| t.unread));
    let second = term(&s, &id).unwrap().status_at_ms.unwrap();
    assert!(second > first);
    // A tap on the row as it was before (the app had not seen the newer finish yet) leaves
    // the newer one unread.
    phone.h.mark_read(host_key.clone(), id.clone(), first, None);
    std::thread::sleep(Duration::from_millis(200));
    assert!(term(&phone.h.snapshot(), &id).unwrap().unread);
    phone.h.mark_read(host_key, id.clone(), second, None);
    phone
        .rec
        .wait("read again", |s| term(s, &id).is_some_and(|t| !t.unread));
}

#[test]
fn reads_are_pruned_and_wiped_on_forget() {
    let w = World::with_daemon(|c| c.hide_capabilities = vec!["term.completion-attention".into()]);
    let mut desk = w.desk();
    let cwd = w.home.project("p");
    let a = desk.open_agent(&cwd, "a");
    let b = desk.open_agent(&cwd, "b");
    let phone = paired(&w);
    phone.connect();
    let s = phone.rec.wait("both listed", |s| {
        current(s) && term(s, &a).is_some() && term(s, &b).is_some()
    });
    let host_key = host(&s).unwrap().member.sign_key;
    phone.h.mark_read(host_key.clone(), a.clone(), 0, None);
    phone.h.mark_read(host_key, b.clone(), 0, None);
    wait_reads(&phone, "both marks on disk", |r| r.len() == 2);
    // A list without `a` drops its mark.
    desk.close(&a);
    wait_reads(&phone, "a's mark pruned", |r| {
        r.len() == 1 && r.keys().all(|(_, t)| *t == b)
    });
    block_on(phone.h.forget()).unwrap();
    assert!(!phone.path(READS_FILE).exists());
    assert!(phone.h.snapshot().hosts.is_empty());
}

/// Nothing reaches the read marks for a moment (they are written on the operation queue).
fn no_mark_for(phone: &Phone, terminal: &str) {
    std::thread::sleep(Duration::from_millis(300));
    let reads = Store::new(phone.dir.path().to_path_buf()).load_reads();
    assert!(
        reads.keys().all(|(_, t)| t != terminal),
        "a mark for {terminal}: {reads:?}"
    );
}

#[test]
fn mark_read_ignores_a_terminal_no_longer_listed() {
    let w = World::new();
    let mut desk = w.desk();
    let cwd = w.home.project("p");
    let id = desk.open_agent(&cwd, "t");
    let run = w.home.run_of(&cwd, &id);
    let phone = paired(&w);
    phone.connect();
    phone.rec.wait("listed", |s| term(s, &id).is_some());
    desk.event(&id, run, AgentStatus::Finished);
    let s = phone
        .rec
        .wait("unread", |s| term(s, &id).is_some_and(|t| t.unread));
    let host_key = host(&s).unwrap().member.sign_key;
    let at = term(&s, &id).unwrap().status_at_ms.unwrap();
    desk.close(&id);
    phone
        .rec
        .wait("gone", |s| current(s) && term(s, &id).is_none());
    // The app taps the row it still shows.
    phone.h.mark_read(host_key, id.clone(), at, None);
    no_mark_for(&phone, &id);
}

#[test]
fn mark_read_ignores_a_host_removed_from_the_roster() {
    let w = World::new();
    // A second Host, of the same Ring.
    let SecondHost {
        home: home2,
        srv: srv2,
        member: id2,
    } = w.second_host(None);
    let mut desk2 = Desk::new(&srv2);
    let cwd = home2.project("p");
    let t = desk2.open_agent(&cwd, "t");
    let phone = paired(&w);
    phone.connect();
    let s = phone.rec.wait("the second Host lists its Terminal", |s| {
        hosts_by_name(s)
            .get("second")
            .is_some_and(|h| h.terminals.iter().any(|x| x.id == t))
    });
    let key = hosts_by_name(&s)["second"].member.sign_key.clone();
    // The Desktop removes the Host (no longer configured) from the Ring.
    w.desktop.remove(&id2.sign_key);
    phone.rec.wait("the Host is gone", |s| {
        !hosts_by_name(s).contains_key("second")
    });
    phone.h.mark_read(key, t.clone(), 1, None);
    no_mark_for(&phone, &t);
    srv2.shutdown();
}

#[test]
fn rows_stay_stale_after_hello_until_the_session_lists_them() {
    let w = World::new();
    let id = w.desk().open_agent(&w.home.project("p"), "t");
    // Armed: the next list a Host session gets waits for `release`.
    type Gate = Arc<Mutex<Option<mpsc::Receiver<()>>>>;
    let gate: Gate = Arc::default();
    let g2 = gate.clone();
    let (held_tx, held) = mpsc::channel::<()>();
    let held_tx = Mutex::new(held_tx);
    let phone = paired_with(&w, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::Listing {
                let rx = g2.lock().unwrap().take();
                if let Some(rx) = rx {
                    let _ = held_tx.lock().unwrap().send(());
                    let _ = rx.recv_timeout(T);
                }
            }
        }))
    });
    phone.connect();
    phone
        .rec
        .wait("listed", |s| current(s) && term(s, &id).is_some());
    block_on(phone.h.disconnect());
    let (release, rx) = mpsc::channel();
    *gate.lock().unwrap() = Some(rx);
    phone.connect();
    held.recv_timeout(T)
        .expect("the new session's list is held");
    // `hello` arrived (Ready), the list did not: the rows are last known.
    let s = phone.rec.wait("ready", |s| {
        host(s).is_some_and(|h| h.session == HostSession::Ready)
    });
    let h = host(&s).unwrap();
    assert!(h.stale, "stale until the session lists its Terminals");
    assert!(term(&s, &id).is_some());
    std::thread::sleep(Duration::from_millis(200));
    assert!(host(&phone.h.snapshot()).unwrap().stale);
    release.send(()).unwrap();
    phone
        .rec
        .wait("fresh", |s| current(s) && term(s, &id).is_some());
}

#[test]
fn connect_cancelled_while_starting_leaves_no_session() {
    let w = World::new();
    let srv = w.srv.as_ref().unwrap();
    let slot: Arc<Mutex<Option<Arc<RingHandle>>>> = Arc::default();
    let s2 = slot.clone();
    let phone = paired_with(&w, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ConnectStarted {
                if let Some(h) = s2.lock().unwrap().take() {
                    // The app left the foreground while the connect was starting.
                    std::thread::spawn(move || block_on(h.disconnect()));
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }))
    });
    *slot.lock().unwrap() = Some(phone.h.clone());
    let key = me(&phone);
    let base = srv.connections();
    phone.connect();
    wait_until("the phone is not online", T, || {
        !w.relay
            .presence(&w.ring_id(), &key)
            .is_some_and(|p| p.online)
    });
    std::thread::sleep(Duration::from_millis(800));
    let p = w.relay.presence(&w.ring_id(), &key).unwrap();
    assert!(!p.online && !p.foreground);
    assert_eq!(srv.connections(), base, "no session at the Daemon");
    assert_eq!(phone.h.snapshot().link, Link::Idle);
}

/// What was seen on the phone reaches the Host, also when more waits than one session takes at once and
/// the connection stays, and after a Host in between that does not know notices. So does "Done" for
/// something that was seen before. What the words of an older result leave out is said with them.
#[test]
fn all_that_was_seen_reaches_the_host() {
    const ALL: usize = 150;
    let mut w = World::with_daemon(|c| c.test_notices = true);
    let mut desk = w.desk();
    let id = desk.open_agent(&w.home.project("seen"), "t");
    let needed = uuid::Uuid::new_v4();
    let mut list: Vec<_> = (0..ALL)
        .map(|i| {
            serde_json::json!({"id": uuid::Uuid::new_v4(), "kind": "finished", "at": i, "text": "Ship it",
                "textAt": 0, "why": "closed", "who": {"name": "Tester"}})
        })
        .collect();
    list.push(serde_json::json!({"id": needed, "kind": "needed", "at": ALL, "text": "Accept it."}));
    let tell = |desk: &mut Desk, list: &[serde_json::Value]| {
        let method = "test_notices".into();
        let params = serde_json::json!({"terminal": id, "notices": list});
        desk.request(&ClientMsg::Call { method, params }).unwrap();
    };
    tell(&mut desk, &list);
    let phone = paired(&w);
    phone.connect();
    let notices = |s: &RingSnapshot| term(s, &id).map(|t| t.notices).unwrap_or_default();
    let s = phone
        .rec
        .wait("the notices", |s| notices(s).len() == ALL + 1);
    let words = notices(&s)[0].text.clone().unwrap();
    let lost = "Work finished, but Tester was closed before. ";
    assert_eq!(
        format!("{}. ", notices(&s)[0].title),
        lost,
        "beside the name"
    );
    assert!(
        words.starts_with(lost) && words.ends_with(": Ship it"),
        "{words}"
    );
    block_on(phone.h.disconnect());
    let key = host(&s).unwrap().member.sign_key;
    for n in notices(&s) {
        phone.h.notice_seen(key.clone(), id.clone(), n.id, false);
    }
    phone
        .h
        .notice_seen(key, id.clone(), needed.to_string(), true);
    tell(&mut desk, &[]);
    w.restart_daemon_with(|c| c.hide_capabilities = vec!["notice".into()]);
    phone.connect();
    phone.rec.wait("the older Host's list", |s| {
        current(s) && host(s).is_some_and(|h| h.features.is_some_and(|f| !f.notices))
    });
    block_on(phone.h.disconnect());
    w.restart_daemon_with(|c| c.test_notices = true);
    let mut desk = w.desk();
    tell(&mut desk, &list);
    phone.connect();
    let terminal: uuid::Uuid = id.parse().unwrap();
    desk.wait_terminals("all of them seen", |l| {
        let all = l.iter().filter(|t| t.terminal == terminal);
        let seen = |n: &&ottiri_protocol::notice::Notice| n.seen && n.id != needed;
        all.flat_map(|t| &t.notices).filter(seen).count() == ALL
    });
    desk.wait_terminals("what was needed is done", |l| {
        let one = l.iter().find(|t| t.terminal == terminal);
        one.is_some_and(|t| t.notices.iter().all(|n| n.id != needed))
    });
}

fn completion(s: &RingSnapshot, id: &str) -> String {
    term(s, id)
        .unwrap()
        .completion_attention
        .unwrap()
        .completion_id
}

#[test]
fn completion_attention_local_reads_are_independent_shared_input_and_next_finish() {
    // A Host before the notices.
    let w = World::with_daemon(|c| c.hide_capabilities = vec!["notice".into()]);
    let mut desk = w.desk();
    let cwd = w.home.project("attention");
    let id = desk.open_agent(&cwd, "t");
    let run = w.home.run_of(&cwd, &id);
    let a = paired(&w);
    let b = paired(&w);
    a.connect();
    b.connect();
    a.rec.wait("startup without completion", |s| {
        current(s) && term(s, &id).is_some_and(|t| !t.unread && t.completion_attention.is_none())
    });
    b.rec
        .wait("B listed", |s| current(s) && term(s, &id).is_some());
    desk.event(&id, run, AgentStatus::Finished);
    let s = a
        .rec
        .wait("A unread f", |s| term(s, &id).is_some_and(|t| t.unread));
    b.rec
        .wait("B unread f", |s| term(s, &id).is_some_and(|t| t.unread));
    let f = completion(&s, &id);
    let h = host(&s).unwrap();
    w.relay.record_payloads(true);
    a.h.mark_read(
        h.member.sign_key.clone(),
        id.clone(),
        u64::MAX,
        Some(f.clone()),
    );
    a.rec.wait("A read locally", |s| {
        term(s, &id).is_some_and(|t| !t.unread)
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(term(&b.h.snapshot(), &id).unwrap().unread);
    assert!(
        w.relay
            .recorded_attempts()
            .iter()
            .all(|(from, _, _)| *from != me(&a)),
        "viewing sent a network envelope"
    );
    w.relay.record_payloads(false);
    // An unsent insertion still handles f after A locally read it. No draft is supplied.
    block_on(a.h.acknowledge_input(
        h.member.sign_key.clone(),
        id.clone(),
        f.clone(),
        h.session_epoch,
    ))
    .unwrap();
    b.rec.wait("shared handled f", |s| {
        term(s, &id).is_some_and(|t| {
            !t.unread
                && t.completion_attention
                    .as_ref()
                    .is_some_and(|a| a.input_handled)
        })
    });
    desk.event(&id, run, AgentStatus::Working);
    a.rec.wait("working", |s| {
        term(s, &id).is_some_and(|t| t.agent_status == Some(AgentState::Working))
    });
    desk.event(&id, run, AgentStatus::Finished);
    let s = a.rec.wait("next completion g unread", |s| {
        term(s, &id).is_some_and(|t| t.unread)
    });
    let g = completion(&s, &id);
    assert_ne!(f, g);
    a.h.mark_read(h.member.sign_key.clone(), id.clone(), u64::MAX, None);
    a.h.mark_read(
        h.member.sign_key.clone(),
        id.clone(),
        u64::MAX,
        Some(f.clone()),
    );
    block_on(a.h.acknowledge_input(
        h.member.sign_key.clone(),
        id.clone(),
        f.clone(),
        h.session_epoch,
    ))
    .unwrap();
    assert!(term(&a.h.snapshot(), &id).unwrap().unread);
    a.h.mark_read(h.member.sign_key.clone(), id.clone(), 0, Some(g.clone()));
    a.rec.wait("g locally read", |s| {
        term(s, &id).is_some_and(|t| !t.unread)
    });
    // Delayed mark(f) cannot overwrite already seen g.
    a.h.mark_read(h.member.sign_key.clone(), id.clone(), u64::MAX, Some(f));
    let store = Store::new(a.dir.path().to_path_buf());
    wait_until("g persisted", T, || {
        store
            .load_completion_reads()
            .values()
            .any(|t| t.to_string() == g)
    });
    assert!(!term(&a.h.snapshot(), &id).unwrap().unread);
    // Offline viewing retains new-capability provenance, even with an old numeric mark.
    let mut reads = store.load_reads();
    reads.insert(
        (SignKey::parse(&h.member.sign_key).unwrap(), id.clone()),
        u64::MAX,
    );
    store
        .save_reads(
            &reads,
            &store.load_completion_reads(),
            &store.load_notices(),
        )
        .unwrap();
    let a = a.restart(|_| {});
    a.connect();
    let s = a
        .rec
        .wait("restored read g", |s| current(s) && term(s, &id).is_some());
    assert!(!term(&s, &id).unwrap().unread);
    desk.event(&id, run, AgentStatus::Working);
    a.rec.wait("working again", |s| {
        term(s, &id).is_some_and(|t| t.agent_status == Some(AgentState::Working))
    });
    desk.event(&id, run, AgentStatus::Finished);
    let s = a.rec.wait("high timestamp does not hide next token", |s| {
        term(s, &id).is_some_and(|t| t.unread)
    });
    let next = completion(&s, &id);
    block_on(a.h.disconnect());
    assert!(
        a.h.snapshot().hosts[0]
            .features
            .unwrap()
            .completion_attention
    );
    a.h.mark_read(h.member.sign_key.clone(), id.clone(), 0, Some(next));
    assert!(!term(&a.h.snapshot(), &id).unwrap().unread);
    assert!(matches!(
        block_on(a.h.acknowledge_input(h.member.sign_key.clone(), id.clone(), g, h.session_epoch)),
        Err(ottiri_ffi::FfiError::HostOffline)
    ));
    a.connect();
    a.rec.wait("reconnected for authoritative prune", current);
    desk.close(&id);
    wait_until("completion marks pruned", T, || {
        Store::new(a.dir.path().to_path_buf())
            .load_completion_reads()
            .is_empty()
    });
    block_on(a.h.forget()).unwrap();
    assert!(!a.path(READS_FILE).exists());
}

#[test]
fn completion_attention_standalone_is_capability_epoch_and_list_fenced() {
    let w = World::with_daemon(|c| c.hide_capabilities = vec!["term.completion-attention".into()]);
    let mut desk = w.desk();
    let cwd = w.home.project("web");
    let id = desk.open_agent(&cwd, "t");
    let p = paired(&w);
    p.connect();
    let s = p
        .rec
        .wait("listed", |s| current(s) && term(s, &id).is_some());
    let h = host(&s).unwrap();
    let token = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        block_on(p.h.acknowledge_input(h.member.sign_key, id, token, h.session_epoch)),
        Err(ottiri_ffi::FfiError::Unsupported { .. })
    ));
}
