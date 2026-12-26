//! Version skew against a real Daemon whose protocol range or capabilities are faked
//! (`Config.protocol`, `Config.hide_capabilities`): which side must update, recovery once
//! the Host is fixed or the phone reconnects, and one gate per capability.
#![cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]

mod common;

use common::*;
use ottiri_ffi::{
    ChatEvent, ChatListener, ChatState, FfiError, HostSession, HostView, LiveEvent, LiveListener,
    LiveState, PresenceView, Range, RingSnapshot, UpdateSide,
};
use ottiri_protocol::cap;
use ottiri_protocol::msg::ProtocolRange;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ---- Recording listeners ----------------------------------------------------------------

struct Rec<E> {
    events: Mutex<Vec<E>>,
    cv: Condvar,
}

impl<E> Default for Rec<E> {
    fn default() -> Self {
        Rec {
            events: Mutex::new(vec![]),
            cv: Condvar::new(),
        }
    }
}

impl<E: Clone + std::fmt::Debug> Rec<E> {
    fn push(&self, e: E) {
        self.events.lock().unwrap().push(e);
        self.cv.notify_all();
    }

    fn wait(&self, what: &str, pred: impl Fn(&E) -> bool) {
        let deadline = Instant::now() + T;
        let mut ev = self.events.lock().unwrap();
        while !ev.iter().any(&pred) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {what}; events: {ev:#?}"
            );
            ev = self.cv.wait_timeout(ev, left).unwrap().0;
        }
    }

    fn any(&self, pred: impl Fn(&E) -> bool) -> bool {
        self.events.lock().unwrap().iter().any(pred)
    }
}

impl ChatListener for Rec<ChatEvent> {
    fn on_chat(&self, event: ChatEvent) -> Result<(), FfiError> {
        self.push(event);
        Ok(())
    }
}

impl LiveListener for Rec<LiveEvent> {
    fn on_event(&self, event: LiveEvent) -> Result<(), FfiError> {
        self.push(event);
        Ok(())
    }
}

fn chat_state(s: ChatState) -> impl Fn(&ChatEvent) -> bool {
    move |e| matches!(e, ChatEvent::State { state } if *state == s)
}

fn live_state(s: LiveState) -> impl Fn(&LiveEvent) -> bool {
    move |e| matches!(e, LiveEvent::State { state } if *state == s)
}

fn is_reset(e: &ChatEvent) -> bool {
    matches!(e, ChatEvent::Reset { .. })
}

// ---- Setup ------------------------------------------------------------------------------

fn r(min: u32, max: u32) -> ProtocolRange {
    ProtocolRange { min, max }
}

fn host(s: &RingSnapshot) -> HostView {
    s.hosts.first().cloned().expect("the Host")
}

fn is_ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

fn needs_update(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| matches!(h.session, HostSession::NeedsUpdate { .. }))
}

fn paired(w: &World, tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> Phone {
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone
}

/// A phone paired and connected, with the Host Ready and listed.
fn ready(w: &World) -> (Phone, HostView) {
    let phone = paired(w, |_| {});
    phone.connect();
    let s = phone.rec.wait("ready", is_ready);
    (phone, host(&s))
}

/// Waits for a snapshot at index `from` or later that satisfies `pred`; returns its index.
fn wait_from(
    phone: &Phone,
    from: usize,
    what: &str,
    pred: impl Fn(&RingSnapshot) -> bool,
) -> usize {
    let deadline = Instant::now() + T;
    loop {
        if let Some(i) = phone
            .rec
            .snaps
            .lock()
            .unwrap()
            .iter()
            .skip(from)
            .position(&pred)
        {
            return from + i;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn since(h: &HostView) -> Option<u64> {
    match h.member.presence {
        PresenceView::Online { since } => since,
        _ => None,
    }
}

// ---- Protocol ranges ----------------------------------------------------------------------

/// Pairs at the default range, then restarts the Daemon at `theirs`: a real older or newer
/// Daemon.
fn needs_update_from(theirs: ProtocolRange, side: UpdateSide) {
    let mut w = World::new();
    let id = w.desk().open_agent(&w.home.project("p"), "t");
    let phone = paired(&w, |_| {});
    phone.connect();
    let before = host(&phone.rec.wait("listed", |s| {
        is_ready(s) && host(s).terminals.iter().any(|t| t.id == id)
    }));
    let version = before.daemon.expect("hello").version;
    w.restart_daemon_with(move |c| c.protocol = theirs);
    let h = host(&phone.rec.wait("needs update", needs_update));
    assert_eq!(
        h.session,
        HostSession::NeedsUpdate {
            update: side,
            ours: Range { min: 1, max: 1 },
            theirs: theirs.into(),
            daemon_version: version,
        }
    );
    // No features from a Daemon the phone cannot speak with; the last known rows stay.
    assert_eq!((h.daemon, h.features), (None, None));
    assert!(h.stale && h.terminals.iter().any(|t| t.id == id));
}

#[test]
fn too_new_daemon_says_update_app() {
    needs_update_from(r(2, 2), UpdateSide::App);
}

#[test]
fn too_old_daemon_says_update_daemon() {
    needs_update_from(r(0, 0), UpdateSide::Daemon);
}

/// Proves overlap negotiation only (the support window itself is a rule on releases).
#[test]
fn overlapping_newer_daemon_negotiates_the_overlap() {
    let mut w = World::new();
    let (phone, _) = ready(&w);
    let from = phone.rec.count();
    w.restart_daemon_with(|c| c.protocol = r(1, 2));
    // The restart is seen first (offline), then the new session: searched in order, so a
    // quick restart cannot hide the transition behind the newest snapshot.
    let off = wait_from(&phone, from, "offline", |s| !is_ready(s));
    let on = wait_from(&phone, off + 1, "ready again", is_ready);
    let h = host(&phone.rec.snaps.lock().unwrap()[on]);
    assert_eq!(h.daemon.expect("hello").protocol, 1);
}

#[test]
fn needs_update_lifts_after_daemon_update() {
    let mut w = World::new();
    let (phone, _) = ready(&w);
    w.restart_daemon_with(|c| c.protocol = r(2, 2));
    phone.rec.wait("needs update", needs_update);
    // Ottiri on the Host is updated: the phone finds it without an app restart.
    w.restart_daemon_with(|_| {});
    let h = host(&phone.rec.wait("ready after the update", is_ready));
    assert!(h.features.is_some_and(|f| f.chat_view && f.terminal_view));
}

/// The phone misses the Host's offline transition (it is in the background) and finds the
/// same presence `since`: a new Relay connection still negotiates again.
#[test]
fn needs_update_recovers_on_a_new_relay_connection_with_the_same_since() {
    let w = World::new();
    let phone = paired(&w, |c| c.protocol = r(2, 2));
    phone.connect();
    let s = phone.rec.wait("needs update", needs_update);
    let first = since(&host(&s));
    assert!(first.is_some());
    // Within this connection the latch holds.
    let n = phone.rec.count();
    std::thread::sleep(Duration::from_millis(500));
    assert!(needs_update(&phone.rec.last().unwrap()));
    assert!(phone.rec.count() <= n + 1, "no reopen churn");
    // Background, an app-side fix (here: the range), foreground. The Daemon never restarted.
    block_on(phone.h.disconnect());
    phone.h.set_protocol(r(1, 1));
    phone.connect();
    let h = host(&phone.rec.wait("ready on the new connection", is_ready));
    assert_eq!(since(&h), first, "the same presence");
}

// ---- One gate per capability ------------------------------------------------------------

/// A World whose Daemon hides `hidden`, with a direct Claude Terminal that has a
/// conversation, and a phone with it listed.
fn hiding(hidden: &'static [&'static str]) -> (World, Phone, String, String) {
    let w = World::with_daemon(move |c| {
        c.hide_capabilities = hidden.iter().map(|s| s.to_string()).collect()
    });
    let cwd = w.home.project("p");
    let sid = uuid::Uuid::new_v4().to_string();
    w.home.say(&cwd, &sid, true, "hello");
    let id = w.desk().open_session("claude", &cwd, Some(&sid), "t");
    let phone = paired(&w, |_| {});
    phone.connect();
    let s = phone.rec.wait("listed", |s| {
        is_ready(s) && host(s).terminals.iter().any(|t| t.id == id)
    });
    let key = host(&s).member.sign_key;
    (w, phone, key, id)
}

fn capabilities(phone: &Phone) -> Vec<String> {
    host(&phone.rec.last().unwrap())
        .daemon
        .expect("hello")
        .capabilities
}

#[test]
fn without_term_mobile_only_the_terminal_view_is_off() {
    let (w, phone, key, id) = hiding(&[cap::TERM_MOBILE]);
    let f = host(&phone.rec.last().unwrap()).features.expect("hello");
    assert!(!f.terminal_view && f.chat_view);
    let caps = capabilities(&phone);
    assert!(!caps.iter().any(|c| c == cap::TERM_MOBILE));
    assert!(caps.iter().any(|c| c == cap::SESSION_STREAM));
    // The Terminal View: unsupported, and nothing attaches.
    let live = Arc::new(Rec::<LiveEvent>::default());
    let _l = phone
        .h
        .open_live(key.clone(), id.clone(), live.clone())
        .expect("open_live");
    live.wait("unsupported", live_state(LiveState::Unsupported));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.srv.as_ref().unwrap().attached(), 0);
    assert!(!live.any(live_state(LiveState::Live)));
    // The Chat View still works.
    let chat = Arc::new(Rec::<ChatEvent>::default());
    let _c = phone.h.open_chat(key, id, chat.clone()).expect("open_chat");
    chat.wait("the first page", is_reset);
    chat.wait("live", chat_state(ChatState::Live));
    assert_eq!(w.srv.as_ref().unwrap().session_subs(), 1);
}

#[test]
fn without_session_stream_only_the_chat_view_is_off() {
    let (w, phone, key, id) = hiding(&[cap::SESSION_STREAM]);
    let f = host(&phone.rec.last().unwrap()).features.expect("hello");
    assert!(!f.chat_view && f.terminal_view);
    let caps = capabilities(&phone);
    assert!(!caps.iter().any(|c| c == cap::SESSION_STREAM));
    assert!(caps.iter().any(|c| c == cap::TERM_MOBILE));
    // The Chat View: unsupported, and the phone never subscribes.
    let chat = Arc::new(Rec::<ChatEvent>::default());
    let _c = phone
        .h
        .open_chat(key.clone(), id.clone(), chat.clone())
        .expect("open_chat");
    chat.wait("unsupported", chat_state(ChatState::Unsupported));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(w.srv.as_ref().unwrap().session_subs(), 0);
    assert!(!chat.any(is_reset));
    // The Terminal View still attaches.
    let live = Arc::new(Rec::<LiveEvent>::default());
    let _l = phone.h.open_live(key, id, live.clone()).expect("open_live");
    live.wait("live", live_state(LiveState::Live));
    wait_until("attached", T, || w.srv.as_ref().unwrap().attached() == 1);
}
