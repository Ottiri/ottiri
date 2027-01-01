//! A new chat from the phone: the Projects a Host knows, and starting Claude Code or Codex
//! there with a first message, against an in-process Daemon.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{FfiError, HostSession, RingSnapshot};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(24 * 3600);

/// Claude Code history for `cwd`, last used `ago`.
fn claude_history(w: &World, cwd: &Path, ago: Duration) -> PathBuf {
    let sid = uuid::Uuid::new_v4().to_string();
    let f = w.home.claude_file(cwd, &sid);
    w.home.append_line(
        &f,
        &json!({"type": "user", "cwd": cwd, "message": {"role": "user", "content": "hi"}}),
    );
    touch(&f, ago);
    f
}

/// A Codex rollout in `cwd`, last used `ago`.
fn codex_history(w: &World, cwd: &Path, ago: Duration) -> PathBuf {
    let sid = uuid::Uuid::new_v4().to_string();
    let f = w.home.codex_file(&sid);
    w.home.append_line(
        &f,
        &json!({"timestamp": "2026-10-10T10:00:00Z", "type": "session_meta",
            "payload": {"id": sid, "cwd": cwd}}),
    );
    touch(&f, ago);
    f
}

fn touch(f: &Path, ago: Duration) {
    std::fs::File::options()
        .write(true)
        .open(f)
        .unwrap()
        .set_modified(SystemTime::now() - ago)
        .unwrap();
}

/// web (Claude, 3 days), api (Claude 2 days, Codex 1 day), docs (Claude, 5 days).
fn seeded(w: &World) -> (PathBuf, PathBuf, PathBuf) {
    let (web, api, docs) = (
        w.home.project("web"),
        w.home.project("api"),
        w.home.project("docs"),
    );
    claude_history(w, &web, 3 * DAY);
    claude_history(w, &api, 2 * DAY);
    codex_history(w, &api, DAY);
    claude_history(w, &docs, 5 * DAY);
    (web, api, docs)
}

fn ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready)
}

/// A phone paired with `w` and Ready on its Host; the Host's key.
fn phone_on(w: &World, tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> (Phone, String) {
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let k = s.hosts[0].member.sign_key.clone();
    (phone, k)
}

fn start(
    phone: &Phone,
    host: &str,
    cwd: &Path,
    agent: &str,
    msg: &str,
) -> Result<String, FfiError> {
    block_on(phone.h.start_chat(
        host.into(),
        cwd.to_string_lossy().into_owned(),
        agent.into(),
        msg.into(),
        String::new(),
        None,
        None,
    ))
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn list_projects_merges_and_orders() {
    let w = World::new();
    let (web, api, docs) = seeded(&w);
    let (phone, host) = phone_on(&w, |_| {});
    let got = block_on(phone.h.list_projects(host)).expect("lists");
    let rows: Vec<(String, String, Vec<String>)> = got
        .iter()
        .map(|p| (p.path.clone(), p.name.clone(), p.agents.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                path(&api),
                "api".into(),
                vec!["codex".into(), "claude".into()]
            ),
            (path(&web), "web".into(), vec!["claude".into()]),
            (path(&docs), "docs".into(), vec!["claude".into()]),
        ]
    );
    assert!(got.iter().all(|p| !p.last_active.is_empty()));
}

#[test]
fn start_chat_appears_on_desktop_and_inbox() {
    let w = World::new();
    let (web, _, _) = seeded(&w);
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    assert_eq!(phone.h.last_chat_host(), None);
    let id = start(&phone, &host, &web, "claude", "first msg").expect("starts");
    // The Desktop lists it, titled like its own new chats, without skip-permissions.
    let list = desk.wait_terminals("the new chat", |l| {
        l.iter().any(|t| t.terminal.to_string() == id)
    });
    let t = list.iter().find(|t| t.terminal.to_string() == id).unwrap();
    assert_eq!(t.meta["title"], json!("New Chat"));
    assert_eq!(t.meta["projectName"], json!("web"));
    assert_eq!(t.spec.agent.as_deref(), Some("claude"));
    assert_eq!(t.spec.skip_permissions, None);
    assert!(t.spec.session_id.is_some(), "Claude gets its session id");
    let listed = serde_json::to_value(t).unwrap();
    assert!(
        !listed.to_string().contains("first msg"),
        "the message is never listed"
    );
    // The agent got it as its prompt, last.
    let argv = w.home.argv_of(&web, &id);
    assert_eq!(&argv[argv.len() - 2..], ["--", "first msg"], "{argv:?}");
    assert!(argv.contains(&"--session-id".to_string()), "{argv:?}");
    // The phone's Inbox has it.
    phone.rec.wait("the phone lists it", |s| {
        s.hosts[0].terminals.iter().any(|t| t.id == id)
    });
    wait_until("the Host is remembered", T, || {
        phone.h.last_chat_host().as_deref() == Some(host.as_str())
    });
}

#[test]
fn start_codex_chat() {
    let w = World::new();
    let (_, api, _) = seeded(&w);
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    let id = start(&phone, &host, &api, "codex", "update").expect("starts");
    let list = desk.wait_terminals("the new chat", |l| {
        l.iter().any(|t| t.terminal.to_string() == id)
    });
    let t = list.iter().find(|t| t.terminal.to_string() == id).unwrap();
    assert_eq!(t.spec.agent.as_deref(), Some("codex"));
    assert_eq!(t.spec.session_id, None);
    let argv = w.home.argv_of(&api, &id);
    // One word gets a trailing space: never a subcommand.
    assert_eq!(&argv[argv.len() - 2..], ["--", "update "], "{argv:?}");
}

#[test]
fn start_chat_unknown_project_refused_by_daemon() {
    let w = World::new();
    seeded(&w);
    let elsewhere = w.home.project("elsewhere");
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    let e = start(&phone, &host, &elsewhere, "claude", "hi").unwrap_err();
    assert!(e.is_forbidden(), "{e:?}");
    assert!(!e.is_indeterminate());
    std::thread::sleep(Duration::from_millis(300));
    assert!(!w.home.launched_in(&elsewhere), "nothing started");
    let list = desk.wait_terminals("a list", |_| true);
    assert!(list.is_empty());
    assert_eq!(phone.h.last_chat_host(), None);
}

#[test]
fn start_chat_host_offline_unknown_or_unsupported_sends_nothing() {
    // A Daemon without `term.first-message` (an older Host).
    let w = World::with_daemon(|c| c.hide_capabilities = vec!["term.first-message".into()]);
    let (web, _, _) = seeded(&w);
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    assert_eq!(
        start(&phone, &host, &web, "claude", "hi"),
        Err(FfiError::Unsupported {
            capability: "term.first-message".into()
        })
    );
    // The Project list needs no capability.
    assert_eq!(
        block_on(phone.h.list_projects(host.clone())).unwrap().len(),
        3
    );
    assert_eq!(
        start(&phone, "not-a-key", &web, "claude", "hi"),
        Err(FfiError::UnknownHost)
    );
    assert_eq!(
        start(&phone, &phone_key(&phone), &web, "claude", "hi"),
        Err(FfiError::UnknownHost),
        "a member that is not a Host"
    );
    assert!(desk.wait_terminals("a list", |_| true).is_empty());
    let mut w = w;
    w.stop_daemon();
    phone.rec.wait("offline", |s| !ready(s));
    assert_eq!(
        start(&phone, &host, &web, "claude", "hi"),
        Err(FfiError::HostOffline)
    );
    assert_eq!(
        block_on(phone.h.list_projects(host)),
        Err(FfiError::HostOffline)
    );
    assert!(!w.home.launched_in(&web));
}

fn phone_key(phone: &Phone) -> String {
    phone.rec.last().unwrap().me.unwrap().sign_key
}

#[test]
fn start_chat_checks_its_input_before_sending() {
    let w = World::new();
    let (web, _, _) = seeded(&w);
    let (phone, host) = phone_on(&w, |_| {});
    for (agent, msg) in [
        ("cursor", "hi"),
        ("claude", "   "),
        ("claude", "a\0b"),
        ("claude", &"x".repeat(16 * 1024 + 1)),
    ] {
        assert!(matches!(
            start(&phone, &host, &web, agent, msg),
            Err(FfiError::Internal { .. })
        ));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(!w.home.launched_in(&web));
}

#[test]
fn last_chat_host_persists_across_restart_and_forget_clears_it() {
    let w = World::new();
    let (web, _, _) = seeded(&w);
    let (phone, host) = phone_on(&w, |_| {});
    start(&phone, &host, &web, "claude", "hi").expect("starts");
    wait_until("saved", T, || phone.path("prefs.json").exists());
    let phone = phone.restart(|_| {});
    assert_eq!(phone.h.last_chat_host().as_deref(), Some(host.as_str()));
    block_on(phone.h.forget()).expect("forgets");
    assert!(!phone.path("prefs.json").exists());
    assert_eq!(phone.h.last_chat_host(), None);
}

#[test]
fn prefs_keep_fields_this_version_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let store = ottiri_ffi::store::Store::new(dir.path().to_path_buf());
    assert_eq!(store.load_prefs(), Default::default());
    std::fs::write(
        dir.path().join("prefs.json"),
        r#"{"v":1,"lastChatHost":"h1","future":["a"]}"#,
    )
    .unwrap();
    let mut p = store.load_prefs();
    assert_eq!(p.last_chat_host.as_deref(), Some("h1"));
    p.last_chat_host = Some("h2".into());
    store.save_prefs(&p).unwrap();
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("prefs.json")).unwrap()).unwrap();
    assert_eq!(v, json!({"v": 1, "lastChatHost": "h2", "future": ["a"]}));
    // Unreadable or another version: none.
    std::fs::write(
        dir.path().join("prefs.json"),
        r#"{"v":2,"lastChatHost":"h"}"#,
    )
    .unwrap();
    assert_eq!(store.load_prefs(), Default::default());
    std::fs::write(dir.path().join("prefs.json"), "nope").unwrap();
    assert_eq!(store.load_prefs(), Default::default());
}

/// A Daemon that holds the next started Terminal (its process is running, its `term.open`
/// not answered yet) while armed; `entered` says it is holding.
type Armed = Arc<Mutex<Option<(std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>)>>>;

fn holding_world() -> (World, Armed) {
    use ottiri_host::server::{TestHook, TestPoint};
    let arm: Armed = Arc::default();
    let a2 = arm.clone();
    let w = World::with_daemon(move |c| {
        let a = a2.clone();
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            if p == TestPoint::StartInput {
                let armed = a.lock().unwrap().take();
                if let Some((rx, entered)) = armed {
                    let _ = entered.send(());
                    let _ = rx.recv_timeout(T);
                }
            }
            false
        })));
    });
    (w, arm)
}

fn hold(arm: &Armed) -> (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
    let (release, rx) = std::sync::mpsc::channel();
    let (etx, entered) = std::sync::mpsc::channel();
    *arm.lock().unwrap() = Some((rx, etx));
    (release, entered)
}

#[test]
fn start_chat_timeout_after_sending_is_indeterminate() {
    let (w, arm) = holding_world();
    let (web, _, _) = seeded(&w);
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |c| c.start_chat_timeout = Duration::from_millis(500));
    let (release, entered) = hold(&arm);
    let e = start(&phone, &host, &web, "claude", "held msg").unwrap_err();
    entered.recv_timeout(T).expect("the Daemon held the start");
    assert_eq!(
        e,
        FfiError::Indeterminate {
            reason: "timeout".into()
        }
    );
    assert!(e.is_indeterminate());
    // The launch completes after all: the chat exists, so "check the Inbox" was right.
    release.send(()).unwrap();
    let list = desk.wait_terminals("the held chat", |l| !l.is_empty());
    let id = list[0].terminal.to_string();
    let argv = w.home.argv_of(&web, &id);
    assert_eq!(argv.last().map(String::as_str), Some("held msg"));
    phone.rec.wait("the phone lists it", |s| {
        s.hosts[0].terminals.iter().any(|t| t.id == id)
    });
    // The late answer was ignored; the session goes on.
    assert!(ready(&phone.rec.last().unwrap()));
    assert_eq!(phone.h.last_chat_host(), None, "not a confirmed start");
}

#[test]
fn start_chat_session_ends_mid_request_is_indeterminate() {
    let (w, arm) = holding_world();
    let (web, _, _) = seeded(&w);
    let (phone, host) = phone_on(&w, |_| {});
    let (release, entered) = hold(&arm);
    let h = phone.h.clone();
    let cwd = path(&web);
    let host2 = host.clone();
    let t = std::thread::spawn(move || {
        block_on(h.start_chat(
            host2,
            cwd,
            "claude".into(),
            "msg".into(),
            String::new(),
            None,
            None,
        ))
    });
    entered.recv_timeout(T).expect("the Daemon holds the start");
    // The app goes to the background: the session ends with the request unanswered.
    block_on(phone.h.disconnect());
    let r = t.join().unwrap();
    assert_eq!(
        r,
        Err(FfiError::Indeterminate {
            reason: "ended".into()
        })
    );
    release.send(()).unwrap();
}
