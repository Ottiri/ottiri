//! The Terminal View's Rust side against a real Daemon: attaching gives the size and a
//! replay, viewing never resizes, input claims the size, leaving detaches, and the view
//! attaches again after the app comes back to the foreground.
#![cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]

mod common;
#[cfg(target_os = "linux")]
mod computers;

use common::*;
use ottiri_ffi::{
    FfiError, HostSession, LiveEvent, LiveListener, LiveState, LiveTerminal, RingSnapshot,
    TypingState,
};
use ottiri_protocol::LaunchSpec;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ---- A recording listener ---------------------------------------------------------------

#[derive(Default)]
struct View {
    events: Mutex<Vec<LiveEvent>>,
    cv: Condvar,
}

impl LiveListener for View {
    fn on_event(&self, event: LiveEvent) -> Result<(), FfiError> {
        self.events.lock().unwrap().push(event);
        self.cv.notify_all();
        Ok(())
    }
}

fn decode(b64: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap()
}

impl View {
    fn count(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    /// Waits for an event after the first `from` that satisfies `pred`; returns its index.
    fn wait_from(&self, from: usize, what: &str, pred: impl Fn(&LiveEvent) -> bool) -> usize {
        let deadline = Instant::now() + T;
        let mut ev = self.events.lock().unwrap();
        loop {
            if let Some(i) = ev.iter().skip(from).position(&pred) {
                return from + i;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {what}; states: {:?}",
                states(&ev)
            );
            ev = self.cv.wait_timeout(ev, left).unwrap().0;
        }
    }

    fn wait(&self, what: &str, pred: impl Fn(&LiveEvent) -> bool) -> usize {
        self.wait_from(0, what, pred)
    }

    /// The output after event `from`, as text.
    fn text_from(&self, from: usize) -> String {
        let ev = self.events.lock().unwrap();
        let mut out = vec![];
        for e in ev.iter().skip(from) {
            if let LiveEvent::Output { b64 } = e {
                out.extend(decode(b64));
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Waits until the output after event `from` contains `s`.
    fn wait_text(&self, from: usize, s: &str, within: Duration) {
        let deadline = Instant::now() + within;
        while !self.text_from(from).contains(s) {
            assert!(
                Instant::now() < deadline,
                "no {s:?} in the output: {:?}",
                self.text_from(from)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn states(&self) -> Vec<LiveState> {
        states(&self.events.lock().unwrap())
    }
}

fn states(ev: &[LiveEvent]) -> Vec<LiveState> {
    ev.iter()
        .filter_map(|e| match e {
            LiveEvent::State { state } => Some(state.clone()),
            _ => None,
        })
        .collect()
}

fn is_state(s: LiveState) -> impl Fn(&LiveEvent) -> bool {
    move |e| matches!(e, LiveEvent::State { state } if *state == s)
}

fn is_output(e: &LiveEvent) -> bool {
    matches!(e, LiveEvent::Output { .. })
}

// ---- Setup ------------------------------------------------------------------------------

fn host_key(s: &RingSnapshot) -> String {
    s.hosts[0].member.sign_key.clone()
}

/// The phone, paired and connected, with `id` listed by a Ready session.
fn connected(w: &World, id: &str) -> (Phone, String) {
    let phone = Phone::new();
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

/// A Project whose fake agent prints its size and a counter.
fn live_project(w: &World, name: &str) -> PathBuf {
    let cwd = w.home.project(name);
    std::fs::write(cwd.join(".live"), "").unwrap();
    cwd
}

/// The agent's PTY size, `rows cols`, as it last saw it.
fn size(cwd: &Path) -> String {
    std::fs::read_to_string(cwd.join(".size"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn wait_size(cwd: &Path, want: &str) {
    wait_until(&format!("size {want}"), T, || size(cwd) == want);
}

/// A Desktop attached to a new live agent Terminal at 100×30.
fn desktop_at_100x30(w: &World, cwd: &Path) -> (Desk, String) {
    let mut d = w.desk();
    let id = d.open_agent(cwd, "live");
    d.attach(&id);
    d.resize(&id, 100, 30);
    wait_size(cwd, "30 100");
    (d, id)
}

fn open(phone: &Phone, host: &str, id: &str) -> (Arc<View>, Arc<LiveTerminal>) {
    let view = Arc::new(View::default());
    let h = phone
        .h
        .open_live(host.into(), id.into(), view.clone())
        .expect("open_live");
    (view, h)
}

fn attached(w: &World) -> usize {
    w.srv.as_ref().unwrap().attached()
}

// ---- Tests ------------------------------------------------------------------------------

#[test]
fn live_attach_gives_size_then_replay_then_live_output() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let (_d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let (view, _h) = open(&phone, &host, &id);
    let size = view.wait("the size", |e| matches!(e, LiveEvent::Size { .. }));
    assert_eq!(
        view.events.lock().unwrap()[size],
        LiveEvent::Size {
            cols: 100,
            rows: 30
        }
    );
    let live = view.wait("live", is_state(LiveState::Live));
    assert_eq!(live, size + 1, "Size, then Live");
    let first = view.wait("output", is_output);
    assert!(first > live, "the replay follows Live");
    // The replay has the agent's banner; new output keeps coming.
    view.wait_text(live, "live agent banner", T);
    let n = view.count();
    view.wait_from(n, "more output", is_output);
}

#[test]
fn live_view_never_resizes_until_input() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let (_d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &id);
    h.resize(40, 20);
    view.wait("live", is_state(LiveState::Live));
    h.resize(41, 21);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(size(&cwd), "30 100", "viewing never resizes");
    let sizes: Vec<_> = view
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, LiveEvent::Size { .. }))
        .cloned()
        .collect();
    assert_eq!(
        sizes,
        [LiveEvent::Size {
            cols: 100,
            rows: 30
        }]
    );
}

#[test]
fn live_input_claims_size_and_echoes() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let (mut d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &id);
    h.resize(40, 20);
    let live = view.wait("live", is_state(LiveState::Live));
    let typed = Instant::now();
    assert!(h.input("hi".into(), None, 1));
    view.wait_from(live, "the phone's size", |e| {
        *e == LiveEvent::Size { cols: 40, rows: 20 }
    });
    wait_size(&cwd, "20 40");
    // The echo comes in the burst after input, well within a second.
    view.wait_text(live, "hi", Duration::from_secs(1));
    assert!(typed.elapsed() < Duration::from_secs(2));
    // The Desktop types: the size goes back, and the phone is told.
    let n = view.count();
    d.input(&id, "\r");
    view.wait_from(n, "the Desktop's size", |e| {
        *e == LiveEvent::Size {
            cols: 100,
            rows: 30,
        }
    });
    wait_size(&cwd, "30 100");
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_survives_relay_interruption() {
    handoff(Interruption::Confirmed);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_sends_lost_input_again() {
    handoff(Interruption::InFlight);
}

#[cfg(target_os = "linux")]
#[test]
fn live_handoff_does_not_repeat_input_read_without_feedback() {
    handoff(Interruption::ReadWithoutFeedback);
}

/// A connection that stands still is away like one that was cut: what is typed then is kept for a
/// moment and arrives once, and after that it is dropped and the person hears it.
#[cfg(target_os = "linux")]
#[test]
fn live_typing_waits_while_the_connection_stands_still() {
    use computers::{Computer, Workerd};
    let relay = Workerd::start();
    let computer = Computer::on(&relay.url(), |_| {});
    computer.create();
    let cwd = computer.home.project("still");
    std::fs::write(cwd.join(".handoff"), "").unwrap();
    let id = computer.desk().open_agent(&cwd, "agent");
    let phone = Phone::new();
    phone.pair(&computer.offer().0).expect("pairs");
    phone.connect();
    let list = phone.rec.wait("the list", |s| {
        s.hosts.first().is_some_and(|h| {
            h.session == HostSession::Ready
                && !h.stale
                && h.terminals
                    .iter()
                    .any(|t| t.id == id && t.exit_code.is_none())
        })
    });
    let epoch = list.hosts[0].session_epoch;
    let (view, live) = open(&phone, &host_key(&list), &id);
    live.resize(40, 20);
    view.wait("live", is_state(LiveState::Live));
    let types = |word: &str| live.input(format!("{word}\n"), None, epoch);
    let read = || -> Vec<String> {
        let all = std::fs::read_to_string(cwd.join("receipts.log")).unwrap_or_default();
        let word = |line: &str| line.split(' ').next_back().unwrap().to_string();
        all.lines().map(word).collect()
    };
    let arrived = |words: &[&str]| wait_until("it is read", T, || read() == words);
    assert!(types("one"));
    arrived(&["one"]);

    let n = view.count();
    relay.paused(true);
    assert!(types("unnoticed"));
    let n = view.wait_from(n, "away", is_state(LiveState::Waiting));
    assert!(types("kept"));
    relay.paused(false);
    view.wait_from(n, "back", is_state(LiveState::Live));
    arrived(&["one", "unnoticed", "kept"]);

    let n = view.count();
    relay.paused(true);
    assert!(types("unnoticed"));
    let n = view.wait_from(n, "away again", is_state(LiveState::Waiting));
    assert!(types("late"));
    let lost = |e: &LiveEvent| {
        matches!(
            e,
            LiveEvent::Typing {
                state: TypingState::Lost { .. }
            }
        )
    };
    let n = view.wait_from(n, "the person hears it", lost);
    assert!(!types("nobody waits for this"));
    relay.paused(false);
    view.wait_from(n, "back again", is_state(LiveState::Live));
    assert!(types("after"));
    arrived(&["one", "unnoticed", "kept", "unnoticed", "after"]);
}

#[cfg(target_os = "linux")]
enum Interruption {
    Confirmed,
    InFlight,
    ReadWithoutFeedback,
}

#[cfg(target_os = "linux")]
fn handoff(interruption: Interruption) {
    use computers::{
        fault_proxy::{Envelope, Fault, FaultProxy},
        Computer, Workerd,
    };
    use ottiri_protocol::{
        msg::{encode_msg, ClientMsg},
        ring::noise,
        typing::Stroke,
    };

    let relay = Workerd::start();
    let proxy = FaultProxy::start(&relay.url());
    let computer = Computer::on(&proxy.url(), |_| {});
    computer.create();
    let cwd = computer.home.project("handoff");
    std::fs::write(cwd.join(".handoff"), "").unwrap();
    let mut desk = computer.desk();
    let id = desk.open_agent(&cwd, "agent");
    let shell = desk.open(
        LaunchSpec {
            cwd: cwd.to_string_lossy().into_owned(),
            shell_mode: Some("raw".into()),
            shell_command: Some("/bin/sh".into()),
            ..Default::default()
        },
        "shell",
    );
    let list = computer
        .desk()
        .wait_terminals("both processes running", |list| {
            list.len() == 2
                && list
                    .iter()
                    .all(|t| t.pid.is_some() && t.exit_code.is_none())
        });
    let pid = list
        .iter()
        .find(|t| t.terminal.to_string() == id)
        .unwrap()
        .pid
        .unwrap();
    desk.attach(&id);
    desk.resize(&id, 100, 30);
    desk.input(&id, "start\n");

    let phone = Phone::new();
    phone.pair(&computer.offer().0).expect("pairs");
    phone.connect();
    let ready = |after| {
        phone.rec.wait("fresh agent list", |s| {
            s.hosts.first().is_some_and(|h| {
                h.session == HostSession::Ready
                    && !h.stale
                    && h.session_epoch > after
                    && h.terminals.iter().any(|t| t.id == id)
            })
        })
    };
    let first = ready(0);
    let host = host_key(&first);
    let epoch = first.hosts[0].session_epoch;
    assert!(!first.hosts[0].terminals.iter().any(|t| t.id == shell));
    let (hidden, denied) = open(&phone, &host, &shell);
    hidden.wait("raw shell denied", |e| {
        matches!(
            e,
            LiveEvent::State {
                state: LiveState::Gone | LiveState::Refused { .. }
            }
        )
    });
    assert!(!denied.input(":\n".into(), None, epoch));
    assert!(!hidden.states().contains(&LiveState::Live));
    assert!(hidden.text_from(0).is_empty());

    let desktop_size = |e: &LiveEvent| {
        *e == LiveEvent::Size {
            cols: 100,
            rows: 30,
        }
    };
    let (view, live) = open(&phone, &host, &id);
    live.resize(40, 20);
    view.wait("initial Desktop size", desktop_size);
    let attached = view.wait("live", is_state(LiveState::Live));
    view.wait_text(attached, &format!("{pid} 30 100 start"), T);
    assert!(live.input("mobile\n".into(), None, epoch));
    view.wait_text(attached, &format!("{pid} 20 40 mobile"), T);

    let receipts = || std::fs::read_to_string(cwd.join("receipts.log")).unwrap();
    let mut expected = format!("{pid} 30 100 start\n{pid} 20 40 mobile\n");
    let cut = view.count();
    let mut uncertain = None;
    if !matches!(interruption, Interruption::Confirmed) {
        // A distinctive length on just this phone → Daemon route, well below a PTY
        // line or a single stream chunk. A generic `env` could be unrelated traffic.
        let data = format!("uncertain-{}\n", "x".repeat(1024));
        let msg = ClientMsg::TermInput {
            terminal: id.parse().unwrap(),
            data: data.clone(),
            handled_completion_id: None,
            // Only its length counts here; "mobile" was the first.
            typed: Some(Stroke {
                writer: Default::default(),
                n: 2,
            }),
        };
        let frame = encode_msg(&msg, None).unwrap();
        assert!(frame.len() <= noise::MAX_STREAM_CHUNK);
        let envelope = Envelope {
            from: first.me.as_ref().unwrap().sign_key.clone(),
            to: host.clone(),
            // One inner stream kind byte precedes the framed message.
            payload_len: noise::HEADER_LEN + 1 + frame.len() + noise::TAG_LEN,
        };
        proxy.set_fault(Some(Fault::LostEnvelope(envelope.clone())));
        assert!(live.input(data.clone(), None, epoch));
        wait_until("phone input held before workerd", T, || proxy.holding());
        assert_eq!(receipts(), expected);
        if matches!(interruption, Interruption::ReadWithoutFeedback) {
            // Let the write through, but keep the phone deaf until the cut.
            proxy.release();
            expected.push_str(&format!("{pid} 20 40 {data}"));
            wait_until("agent read without phone feedback", T, || {
                receipts() == expected
            });
        }
        uncertain = Some(envelope);
    }
    proxy.set_down(true);
    proxy.cut();
    proxy.set_fault(None);
    let waiting = view.wait_from(cut, "link lost", is_state(LiveState::Waiting));
    assert!(!view.text_from(cut).contains("uncertain-"));
    assert!(live.input("offline\n".into(), None, epoch));
    proxy.set_down(false);
    let next = ready(epoch).hosts[0].session_epoch;
    view.wait_from(waiting, "disconnect released size", desktop_size);
    let back = view.wait_from(waiting, "reattached", is_state(LiveState::Live));
    view.wait_text(back, &format!("{pid} 20 40 mobile"), T);
    if matches!(interruption, Interruption::ReadWithoutFeedback) {
        view.wait_text(back, &format!("{pid} 20 40 uncertain-"), T);
    }
    view.wait_text(back, &format!("{pid} 20 40 offline"), T);
    assert!(!live.input("too new\n".into(), None, next + 1));
    assert!(live.input("resumed\n".into(), None, next));
    view.wait_text(back, &format!("{pid} 20 40 resumed"), T);

    let returning = view.count();
    desk.input(&id, "desktop\n");
    view.wait_from(returning, "Desktop size restored", desktop_size);
    view.wait_text(returning, &format!("{pid} 30 100 desktop"), T);
    // Everything was read once and in order: what was certain, what was lost on the way, and
    // what was typed while there was no connection.
    let in_flight = matches!(interruption, Interruption::InFlight);
    if in_flight {
        expected.push_str(&format!("{pid} 20 40 uncertain-{}\n", "x".repeat(1024)));
    }
    expected.push_str(&format!(
        "{pid} 20 40 offline\n{pid} 20 40 resumed\n{pid} 30 100 desktop\n"
    ));
    assert_eq!(receipts(), expected);
    if let Some(envelope) = uncertain {
        assert_eq!(
            proxy
                .seen()
                .iter()
                .filter(|s| s.envelope.as_ref() == Some(&envelope))
                .count(),
            1 + usize::from(in_flight),
            "the phone sends again only what did not arrive"
        );
    }
    assert_eq!(computer.home.launches(&cwd, &id).len(), 1);
}

#[test]
fn live_close_detaches() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let (_d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let before = attached(&w);
    assert_eq!(before, 1);
    let (view, h) = open(&phone, &host, &id);
    view.wait("live", is_state(LiveState::Live));
    wait_until("attached", T, || attached(&w) == before + 1);
    h.close();
    h.close();
    wait_until("detached", T, || attached(&w) == before);
    assert!(!h.input("x".into(), None, 1));
    // Dropping the handle does the same.
    let (view, h) = open(&phone, &host, &id);
    view.wait("live", is_state(LiveState::Live));
    wait_until("attached", T, || attached(&w) == before + 1);
    drop(h);
    wait_until("detached on drop", T, || attached(&w) == before);
    // Nothing more reaches a closed view.
    let n = view.count();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(view.count(), n);
}

#[test]
fn live_owning_phone_leaving_gives_the_size_back() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let (_d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &id);
    h.resize(40, 20);
    view.wait("live", is_state(LiveState::Live));
    assert!(h.input("x".into(), None, 1));
    wait_size(&cwd, "20 40");
    h.close();
    wait_size(&cwd, "30 100");
}

#[test]
fn live_reattaches_after_background_and_foreground() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let (_d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &id);
    view.wait("live", is_state(LiveState::Live));
    wait_until("attached", T, || attached(&w) == 2);
    // To the background.
    block_on(phone.h.disconnect());
    let n = view.count();
    view.wait("waiting", is_state(LiveState::Waiting));
    wait_until("the Daemon detached the phone", T, || attached(&w) == 1);
    // Back: the same handle attaches again with a fresh replay.
    phone.connect();
    let live = view.wait_from(n, "live again", is_state(LiveState::Live));
    view.wait_text(live, "live agent banner", T);
    wait_until("attached again", T, || attached(&w) == 2);
    let epoch = phone.h.snapshot().hosts[0].session_epoch;
    assert!(epoch > 1);
    // The app shows the new view by then.
    std::thread::sleep(Duration::from_millis(1_600));
    assert!(!h.input("obsolete action".into(), None, 1));
    assert!(h.input("y".into(), None, epoch));
}

#[test]
fn live_waits_while_the_daemon_is_away() {
    let mut w = World::new();
    let cwd = live_project(&w, "p");
    let mut d = w.desk();
    let id = d.open_agent(&cwd, "live");
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &id);
    let live = view.wait("live", is_state(LiveState::Live));
    drop(d);
    w.stop_daemon();
    view.wait_from(live, "waiting", is_state(LiveState::Waiting));
    assert!(h.input("x".into(), None, 1), "kept for a moment");
    w.start_daemon();
    // The restored Terminal is attached again.
    view.wait_from(live + 1, "live again", is_state(LiveState::Live));
    // The Terminal was started again with the Daemon: the key was meant for the one before.
    view.wait("what was typed is dropped", |e| {
        let LiveEvent::Typing { state } = e else {
            return false;
        };
        matches!(state, TypingState::Lost { part: false, .. })
    });
}

#[test]
fn live_opening_another_closes_previous() {
    let w = World::new();
    let cwd_a = live_project(&w, "a");
    let cwd_b = live_project(&w, "b");
    let mut d = w.desk();
    let a = d.open_agent(&cwd_a, "a");
    let b = d.open_agent(&cwd_b, "b");
    let (phone, host) = connected(&w, &b);
    let (va, ha) = open(&phone, &host, &a);
    va.wait("a live", is_state(LiveState::Live));
    wait_until("a attached", T, || attached(&w) == 1);
    let (vb, hb) = open(&phone, &host, &b);
    vb.wait("b live", is_state(LiveState::Live));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(attached(&w), 1, "a was detached");
    // A's handle closing (or typing) does nothing to B.
    let n = va.count();
    ha.close();
    drop(ha);
    assert!(hb.input("b".into(), None, 1));
    vb.wait_text(0, "tick", T);
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(va.count(), n, "nothing more for a");
    assert_eq!(attached(&w), 1);
}

#[test]
fn live_gone_for_unknown_terminal() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let mut d = w.desk();
    let id = d.open_agent(&cwd, "live");
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &uuid::Uuid::new_v4().to_string());
    view.wait("gone", is_state(LiveState::Gone));
    assert!(!h.input("x".into(), None, 1));
    // A listed Terminal that closes is gone too.
    let (view, _h) = open(&phone, &host, &id);
    let live = view.wait("live", is_state(LiveState::Live));
    d.close(&id);
    view.wait_from(live, "gone after close", |e| {
        matches!(
            e,
            LiveEvent::State {
                state: LiveState::Gone
            } | LiveEvent::Exit { .. }
        )
    });
}

#[test]
fn live_shell_terminal_is_never_shown() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let mut d = w.desk();
    let agent = d.open_agent(&cwd, "agent");
    let shell = d.open(
        LaunchSpec {
            cwd: cwd.to_string_lossy().into_owned(),
            shell_mode: Some("raw".into()),
            shell_command: Some("/bin/sh".into()),
            ..Default::default()
        },
        "shell",
    );
    let (phone, host) = connected(&w, &agent);
    let (view, h) = open(&phone, &host, &shell);
    // Not in the phone's list (a Mobile sees agent Terminals only), and the Daemon refuses
    // to attach a Mobile to it either way.
    view.wait("not shown", |e| {
        matches!(
            e,
            LiveEvent::State {
                state: LiveState::Gone | LiveState::Refused { .. }
            }
        )
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!view.states().contains(&LiveState::Live));
    assert!(!h.input("x".into(), None, 1));
    assert_eq!(attached(&w), 0);
}

#[test]
fn completion_attention_raw_observation_is_not_replaced_and_controls_do_not_handle() {
    use ottiri_protocol::msg::AgentStatus;
    // A Host before the notices: with them, the open session says that it was seen.
    let w = World::with_daemon(|c| c.hide_capabilities = vec!["notice".into()]);
    let cwd = live_project(&w, "attention");
    let (mut d, id) = desktop_at_100x30(&w, &cwd);
    let (phone, host) = connected(&w, &id);
    let (view, live) = open(&phone, &host, &id);
    view.wait("live", is_state(LiveState::Live));
    let run = w.home.run_of(&cwd, &id);
    let finish = |d: &mut Desk| {
        d.event(&id, run, AgentStatus::Working);
        phone.rec.wait("working", |s| {
            s.hosts[0]
                .terminals
                .iter()
                .any(|t| t.id == id && t.agent_status == Some(ottiri_ffi::AgentState::Working))
        });
        d.event(&id, run, AgentStatus::Finished);
        let s = phone.rec.wait("unread completion", |s| {
            s.hosts[0].terminals.iter().any(|t| t.id == id && t.unread)
        });
        (
            s.hosts[0]
                .terminals
                .iter()
                .find(|t| t.id == id)
                .unwrap()
                .completion_attention
                .as_ref()
                .unwrap()
                .completion_id
                .clone(),
            s.hosts[0].session_epoch,
        )
    };
    let (f, epoch) = finish(&mut d);
    let (g, _) = finish(&mut d);
    assert_ne!(f, g);
    assert!(live.input("old action".into(), Some(f), epoch));
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        phone.h.snapshot().hosts[0].terminals[0].unread,
        "stale observation cannot become g"
    );
    for controls in ["\r", "\t", "\x1b[A", "\x1b[?1;2c", "\x1b[200~\x1b[201~"] {
        assert!(live.input(controls.into(), Some(g.clone()), epoch));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(phone.h.snapshot().hosts[0].terminals[0].unread);
    assert!(!live.input("text".into(), Some(g.clone()), epoch + 1));
    assert!(phone.h.snapshot().hosts[0].terminals[0].unread);
    assert!(live.input("\x1b[200~你好 🦀\x1b[201~".into(), Some(g), epoch));
    phone
        .rec
        .wait("text frame handles", |s| !s.hosts[0].terminals[0].unread);
    live.close();
    assert!(!live.input("closed".into(), None, epoch));
    // The standalone request is both epoch- and current-list-fenced before transport.
    let token = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        block_on(
            phone
                .h
                .acknowledge_input(host.clone(), id.clone(), token.clone(), epoch + 1)
        ),
        Err(ottiri_ffi::FfiError::Stale { .. })
    ));
    assert!(matches!(
        block_on(
            phone
                .h
                .acknowledge_input(host, uuid::Uuid::new_v4().to_string(), token, epoch)
        ),
        Err(ottiri_ffi::FfiError::Stale { .. })
    ));
}

/// A Relaunch from the phone that ends the Terminal (its new start exits), then one that
/// starts it again: the same open view leaves its ended state, gets the new process's
/// output and takes input that the new process echoes.
#[test]
fn live_view_comes_back_after_ended_relaunch() {
    let w = World::new();
    let cwd = live_project(&w, "p");
    let sid = uuid::Uuid::new_v4().to_string();
    w.home.say(&cwd, &sid, true, "hello");
    let mut d = w.desk();
    let id = d.open_session("claude", &cwd, Some(&sid), "live");
    w.home.wait_launches(&cwd, &id, 1);
    let (phone, host) = connected(&w, &id);
    let (view, h) = open(&phone, &host, &id);
    view.wait("live", is_state(LiveState::Live));
    view.wait_text(0, "tick", T);
    let epoch = |p: &Phone| p.rec.last().map_or(0, |s| s.hosts[0].session_epoch);
    let apply = |list: &[&str]| {
        let op = phone.h.begin_startup_parameters();
        block_on(phone.h.apply_startup_parameters(
            host.clone(),
            id.clone(),
            list.iter().map(|s| s.to_string()).collect(),
            sid.clone(),
            epoch(&phone),
            op,
        ))
    };
    assert_eq!(apply(&["--ottiri-test-exit"]), Ok(true));
    let exit = view.wait("the exit", |e| matches!(e, LiveEvent::Exit { code: 3 }));
    phone.rec.wait("listed ended", |s| {
        s.hosts[0]
            .terminals
            .iter()
            .any(|t| t.id == id && t.exit_code == Some(3))
    });
    assert!(!h.input("x".into(), None, epoch(&phone)), "ended: no input");
    assert_eq!(apply(&[]), Ok(true));
    // The same view: Waiting, then Live again, then the new process's output.
    let back = view.wait_from(exit, "live again", is_state(LiveState::Live));
    assert!(view
        .states()
        .ends_with(&[LiveState::Waiting, LiveState::Live]));
    view.wait_text(back, "tick", T);
    let marker = format!("k{}", std::process::id());
    assert!(
        h.input(marker.clone(), None, epoch(&phone)),
        "input on again"
    );
    view.wait_text(back, &marker, T);
    w.home.wait_launches(&cwd, &id, 3);
}
