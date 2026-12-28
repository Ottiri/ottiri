//! The Chat View's Rust side: a watch on an agent Terminal gets the newest page of its
//! conversation, then every new entry, across Host sessions, until it is closed.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{
    ChatEntryView, ChatEvent, ChatHandle, ChatItemView, ChatListener, ChatState, FfiError,
    HostSession, RingSnapshot,
};
use serde_json::json;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ---- A recording listener ---------------------------------------------------------------

#[derive(Default)]
struct Chat {
    events: Mutex<Vec<ChatEvent>>,
    cv: Condvar,
}

impl ChatListener for Chat {
    fn on_chat(&self, event: ChatEvent) -> Result<(), FfiError> {
        self.events.lock().unwrap().push(event);
        self.cv.notify_all();
        Ok(())
    }
}

impl Chat {
    fn count(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    /// Waits for an event after the first `from` that satisfies `pred`; returns its index.
    fn wait_from(&self, from: usize, what: &str, pred: impl Fn(&ChatEvent) -> bool) -> usize {
        let deadline = Instant::now() + T;
        let mut ev = self.events.lock().unwrap();
        loop {
            if let Some(i) = ev.iter().skip(from).position(&pred) {
                return from + i;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {what}; events: {ev:#?}"
            );
            ev = self.cv.wait_timeout(ev, left).unwrap().0;
        }
    }

    fn wait(&self, what: &str, pred: impl Fn(&ChatEvent) -> bool) -> usize {
        self.wait_from(0, what, pred)
    }

    fn get(&self, i: usize) -> ChatEvent {
        self.events.lock().unwrap()[i].clone()
    }

    /// What the app would show: every Reset replaces, Appends add, Olders go before.
    fn shown(&self) -> Vec<String> {
        let mut out: Vec<ChatEntryView> = vec![];
        for e in self.events.lock().unwrap().iter() {
            match e {
                ChatEvent::Reset { entries, .. } => out = entries.clone(),
                ChatEvent::Append { entries } => out.extend(entries.iter().cloned()),
                ChatEvent::Older { entries, .. } => {
                    let mut o = entries.clone();
                    o.extend(out);
                    out = o;
                }
                ChatEvent::State { .. } | ChatEvent::OlderFailed | ChatEvent::AgentSend { .. } => {}
            }
        }
        out.iter().map(text).collect()
    }

    fn last_state(&self) -> Option<ChatState> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| match e {
                ChatEvent::State { state } => Some(state.clone()),
                _ => None,
            })
    }

    /// Waits until what the app would show is `want`.
    fn wait_shown(&self, want: &[&str]) {
        let deadline = Instant::now() + T;
        while self.shown() != want {
            assert!(
                Instant::now() < deadline,
                "timed out: shown {:?}, want {want:?}",
                self.shown()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn text(e: &ChatEntryView) -> String {
    match &e.item {
        ChatItemView::User { text, .. } => format!("u:{text}"),
        ChatItemView::Agent { text, .. } => format!("a:{text}"),
        ChatItemView::ToolCall { name, summary, .. } => format!("call:{name}:{summary}"),
        ChatItemView::ToolResult { text, error, .. } => format!("res:{text}:{error}"),
        ChatItemView::CommandFailed { command } => format!("failed:{command}"),
        ChatItemView::Compacted { summary, .. } => format!("compacted:{summary}"),
    }
}

fn is_state(s: ChatState) -> impl Fn(&ChatEvent) -> bool {
    move |e| matches!(e, ChatEvent::State { state } if *state == s)
}

fn is_reset(e: &ChatEvent) -> bool {
    matches!(e, ChatEvent::Reset { .. })
}

// ---- Setup ------------------------------------------------------------------------------

fn paired(w: &World) -> Phone {
    let phone = Phone::new();
    w.pair(&phone);
    phone
}

fn host_key(s: &RingSnapshot) -> String {
    s.hosts[0].member.sign_key.clone()
}

/// The phone, connected, with `id` listed by a Ready session.
fn connected(w: &World, id: &str) -> (Phone, String) {
    let phone = paired(w);
    phone.connect();
    let s = phone.rec.wait("listed", |s| {
        s.hosts.first().is_some_and(|h| {
            h.session == HostSession::Ready && !h.stale && h.terminals.iter().any(|t| t.id == id)
        })
    });
    let k = host_key(&s);
    (phone, k)
}

fn open(phone: &Phone, host: &str, id: &str) -> (Arc<Chat>, Arc<ChatHandle>) {
    let chat = Arc::new(Chat::default());
    let h = phone
        .h
        .open_chat(host.into(), id.into(), chat.clone())
        .expect("open_chat");
    (chat, h)
}

fn subs(w: &World) -> usize {
    w.srv.as_ref().unwrap().session_subs()
}

fn sid() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---- Tests ------------------------------------------------------------------------------

#[test]
fn chat_initial_page_then_live_append() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "fix the build");
    w.home.say(&cwd, &sid, false, "Looking.");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    let r = chat.wait("the first page", is_reset);
    match chat.get(r) {
        ChatEvent::Reset {
            session,
            entries,
            has_older,
        } => {
            assert_eq!(session.as_deref(), Some(sid.as_str()));
            assert_eq!(
                entries.iter().map(text).collect::<Vec<_>>(),
                ["u:fix the build", "a:Looking."]
            );
            assert!(!has_older);
        }
        _ => unreachable!(),
    }
    let live = chat.wait("live", is_state(ChatState::Live));
    assert!(live > r, "Reset comes before Live");
    w.home.say(&cwd, &sid, true, "go on");
    w.home
        .tool_use(&cwd, &sid, "c1", "Bash", json!({"command": "npm test"}));
    w.home.tool_result(&cwd, &sid, "c1", "3 passed", false);
    w.home.say(&cwd, &sid, false, "Done.");
    chat.wait_shown(&[
        "u:fix the build",
        "a:Looking.",
        "u:go on",
        "call:Bash:npm test",
        "res:3 passed:false",
        "a:Done.",
    ]);
    let appends = chat
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, ChatEvent::Append { .. }))
        .count();
    assert!(appends >= 1);
    assert_eq!(subs(&w), 1);
}

#[test]
fn chat_codex_terminal() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.codex_say(&sid, true, "list files");
    w.home.codex_say(&sid, false, "Here they are.");
    let id = w.desk().open_session("codex", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    chat.wait_shown(&["u:list files", "a:Here they are."]);
    chat.wait("live", is_state(ChatState::Live));
    w.home.codex_say(&sid, false, "Anything else?");
    chat.wait_shown(&["u:list files", "a:Here they are.", "a:Anything else?"]);
}

#[test]
fn chat_unlinked_codex_waits_then_resets_on_link() {
    let w = World::new();
    let cwd = w.home.project("p");
    let mut desk = w.desk();
    let id = desk.open_session("codex", &cwd, None, "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    let r = chat.wait("the first page", is_reset);
    assert!(
        matches!(chat.get(r), ChatEvent::Reset { session: None, ref entries, .. } if entries.is_empty())
    );
    let sid = sid();
    w.home.codex_say(&sid, true, "hello");
    desk.link(&id, &sid);
    let r2 = chat.wait_from(r + 1, "a reset with the session", is_reset);
    assert!(matches!(chat.get(r2), ChatEvent::Reset { session: Some(s), .. } if s == sid));
    chat.wait_shown(&["u:hello"]);
}

#[test]
fn chat_resubscribes_after_daemon_restart_and_phone_reconnect() {
    let mut w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "one");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    let live = chat.wait("live", is_state(ChatState::Live));
    // The phone goes to the background and comes back.
    block_on(phone.h.disconnect());
    let c = chat.wait_from(live, "connecting", is_state(ChatState::Connecting));
    assert_eq!(chat.shown(), ["u:one"], "entries stay while connecting");
    phone.connect();
    let r = chat.wait_from(c, "a reset", is_reset);
    let live = chat.wait_from(r, "live again", is_state(ChatState::Live));
    w.home.say(&cwd, &sid, false, "two");
    chat.wait_shown(&["u:one", "a:two"]);
    // The Daemon restarts: its Terminals are restored, the watch follows again.
    w.stop_daemon();
    let c = chat.wait_from(live, "connecting", is_state(ChatState::Connecting));
    w.start_daemon();
    let r = chat.wait_from(c, "a reset", is_reset);
    let next = chat.wait_from(r, "live or gone", |e| {
        matches!(
            e,
            ChatEvent::State {
                state: ChatState::Live | ChatState::Gone | ChatState::Unavailable { .. }
            }
        )
    });
    assert_eq!(
        chat.get(next),
        ChatEvent::State {
            state: ChatState::Live
        }
    );
    w.home.say(&cwd, &sid, true, "three");
    chat.wait_shown(&["u:one", "a:two", "u:three"]);
}

#[test]
fn chat_unsupported_without_capability() {
    let w = World::with_daemon(|c| c.hide_capabilities = vec!["session.stream".into()]);
    let cwd = w.home.project("p");
    let id = w.desk().open_session("claude", &cwd, Some(&sid()), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    chat.wait("unsupported", is_state(ChatState::Unsupported));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(subs(&w), 0);
    assert!(!chat.events.lock().unwrap().iter().any(is_reset));
}

#[test]
fn chat_load_older_pages_to_start() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    for n in 0..320 {
        w.home.say(&cwd, &sid, n % 2 == 0, &format!("m{n}"));
    }
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, h) = open(&phone, &host, &id);
    let r = chat.wait("the first page", is_reset);
    assert!(
        matches!(chat.get(r), ChatEvent::Reset { ref entries, has_older: true, .. } if entries.len() == 50)
    );
    chat.wait("live", is_state(ChatState::Live));
    let mut at = chat.count();
    let mut olders = 0;
    loop {
        // A second ask while one is on its way does nothing.
        h.load_older();
        h.load_older();
        let i = chat.wait_from(at, "an older page", |e| {
            matches!(e, ChatEvent::Older { .. })
        });
        olders += 1;
        at = i + 1;
        if let ChatEvent::Older { has_older, .. } = chat.get(i) {
            if !has_older {
                break;
            }
        }
    }
    assert_eq!(olders, 2, "50 + 200 + 70");
    let want: Vec<String> = (0..320)
        .map(|n| format!("{}:m{n}", if n % 2 == 0 { "u" } else { "a" }))
        .collect();
    assert_eq!(chat.shown(), want);
    // At the start: nothing more.
    h.load_older();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(chat.count(), at);
}

#[test]
fn chat_close_unsubscribes_and_silences() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, h) = open(&phone, &host, &id);
    chat.wait("live", is_state(ChatState::Live));
    wait_until("subscribed at the Daemon", T, || subs(&w) == 1);
    h.close();
    h.close();
    wait_until("unsubscribed at the Daemon", T, || subs(&w) == 0);
    let n = chat.count();
    w.home.say(&cwd, &sid, false, "after");
    h.load_older();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(chat.count(), n, "nothing after close");
}

#[test]
fn chat_watches_share_one_subscription() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (a, ha) = open(&phone, &host, &id);
    a.wait("a live", is_state(ChatState::Live));
    let (b, hb) = open(&phone, &host, &id);
    b.wait_shown(&["u:hi"]);
    b.wait("b live", is_state(ChatState::Live));
    assert_eq!(subs(&w), 1);
    ha.close();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(subs(&w), 1, "b still watches");
    w.home.say(&cwd, &sid, false, "more");
    b.wait_shown(&["u:hi", "a:more"]);
    hb.close();
    wait_until("unsubscribed", T, || subs(&w) == 0);
}

#[test]
fn chat_close_while_subscribing_unsubscribes() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    for _ in 0..5 {
        let (_c, h) = open(&phone, &host, &id);
        h.close();
    }
    std::thread::sleep(Duration::from_millis(500));
    wait_until("no subscription is left", T, || subs(&w) == 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(subs(&w), 0);
}

#[test]
fn chat_gone_when_terminal_closed() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let mut desk = w.desk();
    let id = desk.open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    let live = chat.wait("live", is_state(ChatState::Live));
    desk.close(&id);
    chat.wait_from(live, "gone", is_state(ChatState::Gone));
    assert_eq!(chat.shown(), ["u:hi"], "what was shown stays");
    assert_eq!(chat.last_state(), Some(ChatState::Gone));
}

#[test]
fn chat_unknown_terminal_is_gone_once_listed() {
    let w = World::new();
    let cwd = w.home.project("p");
    let id = w.desk().open_session("claude", &cwd, Some(&sid()), "t");
    let (phone, host) = connected(&w, &id);
    // Not in the list: gone at once.
    let (chat, _h) = open(&phone, &host, &uuid::Uuid::new_v4().to_string());
    chat.wait("gone", is_state(ChatState::Gone));
    assert_eq!(subs(&w), 0);
}

#[test]
fn chat_other_agent_unavailable() {
    let w = World::new();
    let cwd = w.home.project("p");
    // A shell: listed for the Desktop, refused to a Mobile.
    let id = w.desk().open(
        ottiri_protocol::LaunchSpec {
            shell_mode: Some("raw".into()),
            cwd: cwd.to_string_lossy().into_owned(),
            ..Default::default()
        },
        "shell",
    );
    let phone = paired(&w);
    phone.connect();
    let s = phone.rec.wait("ready and listed", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
    });
    // The Mobile's list never has it: it is gone for this phone.
    let (chat, _h) = open(&phone, &host_key(&s), &id);
    chat.wait("gone", is_state(ChatState::Gone));
}

#[test]
fn chat_unknown_terminal_unavailable() {
    let w = World::new();
    let cwd = w.home.project("p");
    let id = w.desk().open_session("claude", &cwd, Some(&sid()), "t");
    let (phone, host) = connected(&w, &id);
    block_on(phone.h.disconnect());
    // A Terminal id the phone never saw, opened before the next session lists anything:
    // the Daemon says no.
    let (chat, _h) = open(&phone, &host, &uuid::Uuid::new_v4().to_string());
    phone.connect();
    chat.wait("unavailable or gone", |e| {
        matches!(
            e,
            ChatEvent::State {
                state: ChatState::Unavailable { .. } | ChatState::Gone
            }
        )
    });
}

#[test]
fn chat_forget_revokes_watches() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    let (chat, _h) = open(&phone, &host, &id);
    chat.wait("live", is_state(ChatState::Live));
    block_on(phone.h.forget()).unwrap();
    let n = chat.count();
    w.home.say(&cwd, &sid, false, "after");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(chat.count(), n, "nothing after forget");
}

// ---- Held deliveries --------------------------------------------------------------------

/// Records like [`Chat`], but holds its first call until released: everything after it waits
/// in the dispatcher's queue.
struct Held {
    chat: Chat,
    gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl ChatListener for Held {
    fn on_chat(&self, event: ChatEvent) -> Result<(), FfiError> {
        let gate = self.gate.lock().unwrap().take();
        self.chat.on_chat(event)?;
        if let Some(rx) = gate {
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = rx.recv_timeout(T);
        }
        Ok(())
    }
}

/// A watch whose first event is held; returns it and the release.
fn open_held(
    phone: &Phone,
    host: &str,
    id: &str,
) -> (Arc<Held>, Arc<ChatHandle>, std::sync::mpsc::Sender<()>) {
    let (release, rx) = std::sync::mpsc::channel();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let held = Arc::new(Held {
        chat: Chat::default(),
        gate: Mutex::new(Some(rx)),
        entered: Mutex::new(Some(entered_tx)),
    });
    let h = phone
        .h
        .open_chat(host.into(), id.into(), held.clone())
        .expect("open_chat");
    entered.recv_timeout(T).expect("the first event is held");
    (held, h, release)
}

fn has_content(c: &Chat) -> bool {
    c.events
        .lock()
        .unwrap()
        .iter()
        .any(|e| !matches!(e, ChatEvent::State { .. }))
}

/// A Claude Terminal with one message, the phone connected and listing it.
fn world_with_one() -> (World, std::path::PathBuf, String, String, Phone, String) {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = connected(&w, &id);
    (w, cwd, sid, id, phone, host)
}

#[test]
fn held_content_is_dropped_by_forget() {
    let (w, cwd, sid, id, phone, host) = world_with_one();
    let (held, _h, release) = open_held(&phone, &host, &id);
    // The page and an append are queued behind the held call.
    wait_until("subscribed", T, || subs(&w) == 1);
    w.home.say(&cwd, &sid, false, "more");
    std::thread::sleep(Duration::from_millis(400));
    block_on(phone.h.forget()).unwrap();
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !has_content(&held.chat),
        "{:?}",
        held.chat.events.lock().unwrap()
    );
    assert_eq!(
        held.chat.count(),
        1,
        "only the call that was already running"
    );
}

#[test]
fn held_content_is_dropped_by_refusal() {
    let (w, _cwd, _sid, id, phone, host) = world_with_one();
    let (held, _h, release) = open_held(&phone, &host, &id);
    wait_until("subscribed", T, || subs(&w) == 1);
    std::thread::sleep(Duration::from_millis(300));
    phone.h.revoke_host_chats(&host);
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        held.chat.count(),
        1,
        "{:?}",
        held.chat.events.lock().unwrap()
    );
    wait_until("unsubscribed at the Daemon", T, || subs(&w) == 0);
}

#[test]
fn held_content_of_an_old_connection_is_dropped_on_reconnect() {
    let (w, cwd, sid, id, phone, host) = world_with_one();
    let (held, _h, release) = open_held(&phone, &host, &id);
    wait_until("subscribed", T, || subs(&w) == 1);
    std::thread::sleep(Duration::from_millis(300));
    // The app goes to the background and comes back while the page waits.
    block_on(phone.h.disconnect());
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !has_content(&held.chat),
        "nothing of the old connection: {:?}",
        held.chat.events.lock().unwrap()
    );
    phone.connect();
    held.chat.wait("a fresh page", is_reset);
    w.home.say(&cwd, &sid, false, "after");
    held.chat.wait_shown(&["u:hi", "a:after"]);
}

#[test]
fn chat_subscribe_timeout_unsubscribes_at_the_daemon() {
    use ottiri_host::server::{TestHook, TestPoint};
    // The Daemon's session-stream worker holds its next read (the subscribe) until released.
    type Gate = Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>;
    let gate: Gate = Arc::default();
    let g2 = gate.clone();
    let w = World::with_daemon(move |c| {
        let g = g2.clone();
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            if p == TestPoint::SessionRead {
                let rx = g.lock().unwrap().take();
                if let Some(rx) = rx {
                    let _ = rx.recv_timeout(T);
                }
            }
            false
        })));
    });
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let phone = Phone::with(|c| c.chat_timeout = Duration::from_millis(300));
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("listed", |s| {
        s.hosts.first().is_some_and(|h| {
            h.session == HostSession::Ready && !h.stale && h.terminals.iter().any(|t| t.id == id)
        })
    });
    let (release, rx) = std::sync::mpsc::channel();
    *gate.lock().unwrap() = Some(rx);
    let (chat, h) = open(&phone, &host_key(&s), &id);
    chat.wait("timed out", |e| {
        matches!(e, ChatEvent::State { state: ChatState::Unavailable { reason } } if reason == "timed out")
    });
    // The Daemon now completes the subscribe, then takes the unsubscribe behind it.
    release.send(()).unwrap();
    h.close();
    wait_until("no subscription is left at the Daemon", T, || subs(&w) == 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(subs(&w), 0);
    assert!(!has_content(&chat), "the late page never reaches the app");
}

// ---- Second review --------------------------------------------------------------------

/// A Daemon whose session-stream worker holds its next read while armed; `entered` says it
/// is holding.
type Armed = Arc<Mutex<Option<(std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>)>>>;

struct DaemonGate {
    arm: Armed,
}

impl DaemonGate {
    fn world() -> (World, DaemonGate) {
        use ottiri_host::server::{TestHook, TestPoint};
        let arm: Armed = Arc::default();
        let a2 = arm.clone();
        let w = World::with_daemon(move |c| {
            let a = a2.clone();
            c.test_hook = Some(TestHook(Arc::new(move |_, p| {
                if p == TestPoint::SessionRead {
                    let armed = a.lock().unwrap().take();
                    if let Some((rx, entered)) = armed {
                        let _ = entered.send(());
                        let _ = rx.recv_timeout(T);
                    }
                }
                false
            })));
        });
        (w, DaemonGate { arm })
    }

    /// Holds the next read; returns (release, entered).
    fn hold(&self) -> (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
        let (release, rx) = std::sync::mpsc::channel();
        let (etx, entered) = std::sync::mpsc::channel();
        *self.arm.lock().unwrap() = Some((rx, etx));
        (release, entered)
    }
}

fn pair_and_list(
    w: &World,
    id: &str,
    tweak: impl FnOnce(&mut ottiri_ffi::Config),
) -> (Phone, String) {
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("listed", |s| {
        s.hosts.first().is_some_and(|h| {
            h.session == HostSession::Ready && !h.stale && h.terminals.iter().any(|t| t.id == id)
        })
    });
    let k = host_key(&s);
    (phone, k)
}

#[test]
fn content_checked_before_a_disconnect_is_not_delivered_after_it() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    // Armed: the next push stops between its check and its queueing.
    type Barrier = Arc<Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>>;
    let barrier: Barrier = Arc::default();
    let b2 = barrier.clone();
    let after: Arc<Mutex<bool>> = Arc::default();
    let after2 = after.clone();
    let (phone, host) = pair_and_list(&w, &id, move |c| {
        c.hook = Some(Arc::new(move |p| {
            if p == ottiri_ffi::Phase::ChatQueue {
                let armed = b2.lock().unwrap().take();
                if let Some((entered, release)) = armed {
                    let _ = entered.send(());
                    let _ = release.recv_timeout(T);
                    *after2.lock().unwrap() = true;
                }
            }
            // Keep the session's reader here a moment, so the dispatcher looks at the push
            // while its session has not ended yet: only the generation can stop it.
            if p == ottiri_ffi::Phase::ChatQueued && std::mem::take(&mut *after2.lock().unwrap()) {
                std::thread::sleep(Duration::from_millis(400));
            }
        }))
    });
    let (chat, _h) = open(&phone, &host, &id);
    chat.wait("live", is_state(ChatState::Live));
    let (etx, entered) = std::sync::mpsc::channel();
    let (release, rrx) = std::sync::mpsc::channel();
    *barrier.lock().unwrap() = Some((etx, rrx));
    w.home
        .say(&cwd, &sid, false, "checked before the disconnect");
    entered
        .recv_timeout(T)
        .expect("the push is between check and queue");
    // The app goes to the background right there.
    let h2 = phone.h.clone();
    let done = std::thread::spawn(move || block_on(h2.disconnect()));
    std::thread::sleep(Duration::from_millis(200));
    release.send(()).unwrap();
    done.join().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(chat.shown(), ["u:hi"], "{:?}", chat.events.lock().unwrap());
}

#[test]
fn content_on_its_way_survives_a_failed_resubscribe() {
    let (w, gate) = DaemonGate::world();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = pair_and_list(&w, &id, |c| c.chat_timeout = Duration::from_millis(500));
    // Watch A: its deliveries wait behind its first call.
    let (a, _ha, release_a) = open_held(&phone, &host, &id);
    wait_until("subscribed", T, || subs(&w) == 1);
    w.home.say(&cwd, &sid, false, "more");
    std::thread::sleep(Duration::from_millis(400));
    // Watch B re-subscribes; the Daemon holds it past the deadline: it fails.
    let (release_d, entered) = gate.hold();
    let (b, _hb) = open(&phone, &host, &id);
    entered
        .recv_timeout(T)
        .expect("the Daemon holds the re-subscribe");
    // (Its events wait behind A's held call, like A's own: the deadline passes meanwhile.)
    std::thread::sleep(Duration::from_millis(1200));
    // A's queued page and append still arrive.
    release_a.send(()).unwrap();
    a.chat.wait_shown(&["u:hi", "a:more"]);
    b.wait("b timed out", |e| {
        matches!(
            e,
            ChatEvent::State {
                state: ChatState::Unavailable { .. }
            }
        )
    });
    release_d.send(()).unwrap();
    wait_until("nothing is left at the Daemon", T, || subs(&w) == 0);
}

#[test]
fn last_close_unsubscribes_through_a_saturated_queue() {
    let w = World::new();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let hold: Arc<Mutex<()>> = Arc::default();
    let h2 = hold.clone();
    let (phone, host) = pair_and_list(&w, &id, move |c| c.channel_hold = Some(h2));
    let (chat, h) = open(&phone, &host, &id);
    chat.wait("live", is_state(ChatState::Live));
    wait_until("subscribed", T, || subs(&w) == 1);
    let held = hold.lock().unwrap();
    let n = phone.h.fill_host_queue(&host);
    assert!(n > 0, "the queue took fillers");
    h.close();
    drop(held);
    wait_until("unsubscribed at the Daemon", T, || subs(&w) == 0);
}

#[test]
fn timeout_cleanup_goes_through_a_saturated_queue() {
    let (w, gate) = DaemonGate::world();
    let cwd = w.home.project("p");
    let sid = sid();
    w.home.say(&cwd, &sid, true, "hi");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let hold: Arc<Mutex<()>> = Arc::default();
    let h2 = hold.clone();
    let (phone, host) = pair_and_list(&w, &id, move |c| {
        c.channel_hold = Some(h2);
        c.chat_timeout = Duration::from_millis(500);
    });
    let (release_d, entered) = gate.hold();
    let (chat, h) = open(&phone, &host, &id);
    entered
        .recv_timeout(T)
        .expect("the Daemon holds the subscribe");
    // The subscribe is written; now the Relay stalls and the queue fills up.
    let held = hold.lock().unwrap();
    assert!(phone.h.fill_host_queue(&host) > 0);
    chat.wait("timed out", |e| {
        matches!(e, ChatEvent::State { state: ChatState::Unavailable { reason } } if reason == "timed out")
    });
    release_d.send(()).unwrap();
    drop(held);
    wait_until("no subscription is left at the Daemon", T, || subs(&w) == 0);
    h.close();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(subs(&w), 0);
}

#[test]
fn a_failed_older_page_says_so_once() {
    let (w, gate) = DaemonGate::world();
    let cwd = w.home.project("p");
    let sid = sid();
    for n in 0..80 {
        w.home.say(&cwd, &sid, true, &format!("m{n}"));
    }
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let (phone, host) = pair_and_list(&w, &id, |c| c.chat_timeout = Duration::from_millis(400));
    let (chat, h) = open(&phone, &host, &id);
    chat.wait("live", is_state(ChatState::Live));
    let (release_d, entered) = gate.hold();
    let at = chat.count();
    h.load_older();
    entered.recv_timeout(T).expect("the Daemon holds the page");
    chat.wait_from(at, "older failed", |e| matches!(e, ChatEvent::OlderFailed));
    release_d.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let failed = chat
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, ChatEvent::OlderFailed | ChatEvent::Older { .. }))
        .count();
    assert_eq!(failed, 1, "one answer, the late page ignored");
    // Asked again, it works.
    let at = chat.count();
    h.load_older();
    chat.wait_from(at, "an older page", |e| {
        matches!(e, ChatEvent::Older { .. })
    });
}
