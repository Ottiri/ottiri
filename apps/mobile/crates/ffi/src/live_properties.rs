//! The Terminal View shows one Terminal of one connection, whole and in order.

use super::*;
use crate::FfiError;
use ottiri_protocol::msg::Outcome;
use proptest::prelude::*;
use serde_json::json;
use std::time::Instant;

#[derive(Default)]
struct Seen(Mutex<Vec<LiveEvent>>);

impl LiveListener for Seen {
    fn on_event(&self, e: LiveEvent) -> Result<(), FfiError> {
        lk(&self.0).push(e);
        Ok(())
    }
}

/// The messages that went out.
#[derive(Clone, Default)]
struct Line(Arc<Mutex<Vec<Value>>>);

impl std::io::Write for Line {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
        let Ok(Some(Frame::Json(j))) = read_frame(&mut &b[..], MAX_FRAME_LEN) else {
            panic!("not a frame");
        };
        lk(&self.0).push(serde_json::from_slice(&j).unwrap());
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// The view of a Terminal opens; the one before closes.
    Open,
    Close,
    /// The computer connects again; the connection before may be noticed as ended.
    Connect {
        ended: bool,
    },
    /// It answers the request to attach.
    Attached,
    /// From the current connection, or from the one before.
    Output {
        old: bool,
    },
    Exit {
        old: bool,
    },
    /// A list: the Terminal is there (and runs), or it is not.
    Listed(Option<bool>),
    Fit(u16),
    Type,
}

fn step() -> impl Strategy<Value = Step> {
    let old = || prop::bool::weighted(0.3);
    prop_oneof![
        2 => Just(Step::Open),
        1 => Just(Step::Close),
        3 => any::<bool>().prop_map(|ended| Step::Connect { ended }),
        6 => Just(Step::Attached),
        5 => old().prop_map(|old| Step::Output { old }),
        4 => old().prop_map(|old| Step::Exit { old }),
        5 => prop::option::weighted(0.8, any::<bool>()).prop_map(Step::Listed),
        2 => (2..90u16).prop_map(Step::Fit),
        3 => Just(Step::Type),
    ]
}

fn key() -> SignKey {
    static KEY: std::sync::OnceLock<SignKey> = std::sync::OnceLock::new();
    *KEY.get_or_init(|| {
        ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key()
    })
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::yield_now();
    }
}

struct Conn {
    ch: Channel,
    line: Line,
}

/// Its two threads end now, not up to a second later: thousands of cases run in that second, and
/// a Mac allows 4096 threads.
impl Drop for Conn {
    fn drop(&mut self) {
        self.ch.fail_all();
    }
}

/// The view as it should be.
struct View {
    id: u64,
    seen: Arc<Seen>,
    /// The connection it is attached on, and whether that is confirmed.
    on: Option<(usize, bool)>,
    exited: bool,
    fit: Option<u16>,
    want: Vec<LiveEvent>,
    state: Option<LiveState>,
    /// It was attached, and that connection ended.
    away: bool,
    /// Keys that wait for the next one.
    kept: usize,
}

impl View {
    fn state(&mut self, s: LiveState) {
        if self.state.as_ref() != Some(&s) {
            self.state = Some(s.clone());
            self.want.push(LiveEvent::State { state: s });
        }
    }
}

proptest! {
    // A case that fails waits for its time to end: few steps to make it smaller.
    #![proptest_config(ProptestConfig { cases: 1000, max_shrink_iters: 20, ..ProptestConfig::default() })]

    // Bug: what an earlier connection had sent was drawn over the fresh screen; typing went to
    // a Terminal that had ended, or to one that was closed on the phone; after a Relaunch the
    // view stayed dead; and the computer did not learn the size of the phone again.
    #[test]
    fn a_view_shows_its_own_connection_only(attached: bool, more in prop::collection::vec(step(), 1..40)) {
        let first = [Step::Open, Step::Connect { ended: false }, Step::Attached];
        let steps = first.into_iter().filter(|_| attached).chain(more);
        let lives = Lives::new(Weak::new());
        let terminal = Uuid::nil();
        let mut conns: Vec<Conn> = vec![];
        let mut view: Option<View> = None;
        let mut n = 0u32;
        let target = |c: Option<&Conn>, list: Option<Option<bool>>| LiveTarget {
            channel: c.map(|c| c.ch.clone()),
            supported: true,
            listed: true,
            has_terminal: list.is_none_or(|l| l.is_some()),
            running: list.is_none_or(|l| l == Some(true)),
            seen: ottiri_protocol::typing::Seen { run: Some(1), asks: None },
            ..LiveTarget::none()
        };
        // What a new attach must send: the request, and the phone's size right behind it.
        let attaches = |c: &Conn, fit: Option<u16>, before: usize| {
            let more = 1 + usize::from(fit.is_some());
            wait("the request to attach", || lk(&c.line.0).len() >= before + more);
            let sent = lk(&c.line.0)[before..].to_vec();
            assert_eq!(sent[0]["t"], json!("term.attach"));
            if let Some(cols) = fit {
                assert_eq!((&sent[1]["t"], &sent[1]["cols"]), (&json!("term.resize"), &json!(cols)));
            }
        };
        // Everything before this is written: a message of another kind went out behind it.
        let quiet = |c: &Conn| {
            let marks = || lk(&c.line.0).iter().filter(|m| m["t"] == json!("session.unsubscribe")).count();
            let before = marks();
            c.ch.send(&ClientMsg::SessionUnsubscribe { terminal }).unwrap();
            wait("the queue", || marks() > before);
            lk(&c.line.0).len()
        };
        for s in steps {
            let last = conns.len().checked_sub(1);
            match s {
                Step::Open => {
                    let seen = Arc::new(Seen::default());
                    let id = lives.open(key(), terminal, seen.clone());
                    let mut v = View { id, seen, on: None, exited: false, fit: None, want: vec![], state: None, away: false, kept: 0 };
                    v.state(LiveState::Waiting);
                    if let Some(i) = last {
                        // The detach of the view before goes first.
                        std::thread::yield_now();
                        let before = quiet(&conns[i]);
                        lives.start(&mut lk(&lives.inner.st), target(Some(&conns[i]), None));
                        let skip = lk(&conns[i].line.0)[before..].iter().take_while(|m| m["t"] == json!("term.detach")).count();
                        attaches(&conns[i], None, before + skip);
                        v.on = Some((i, false));
                    }
                    view = Some(v);
                }
                Step::Close => if let Some(v) = view.take() {
                    wait("its events", || lk(&v.seen.0).len() >= v.want.len());
                    lives.close(v.id);
                    prop_assert!(!lives.input_for_test(v.id, "x".into()));
                    prop_assert_eq!(&*lk(&v.seen.0), &v.want);
                },
                Step::Connect { ended } => {
                    if let (true, Some(i)) = (ended, last) {
                        lives.session_ended(key(), conns[i].ch.token());
                        if let Some(v) = view.as_mut().filter(|v| v.on.is_none_or(|(on, _)| on == i)) {
                            v.on = None;
                            v.away |= v.state == Some(LiveState::Live);
                            if v.state != Some(LiveState::Gone) { v.state(LiveState::Waiting); }
                        }
                    }
                    let line = Line::default();
                    let ch = Channel::with_writer(Box::new(line.clone()), 0, Default::default()).unwrap();
                    conns.push(Conn { ch, line });
                    let i = conns.len() - 1;
                    if let Some(v) = view.as_mut() {
                        lives.start(&mut lk(&lives.inner.st), target(Some(&conns[i]), None));
                        attaches(&conns[i], v.fit, 0);
                        v.on = Some((i, false));
                    }
                }
                Step::Attached => if let Some((v, (i, false))) = view.as_mut().and_then(|v| v.on.map(|on| (v, on))) {
                    let id = lk(&conns[i].line.0).iter().filter(|m| m["t"] == json!("term.attach")).filter_map(|m| m["id"].as_u64()).max().unwrap();
                    let keys = || lk(&conns[i].line.0).iter().filter(|m| m["data"] == json!("kept")).count();
                    let before = keys();
                    conns[i].ch.complete(id, Outcome::Ok { ok: json!({"exitCode": null, "cols": 100, "rows": 30}) });
                    v.on = Some((i, true));
                    (v.exited, v.away) = (false, false);
                    v.want.push(LiveEvent::Size { cols: 100, rows: 30 });
                    v.state(LiveState::Live);
                    let kept = std::mem::take(&mut v.kept);
                    if kept > 0 {
                        v.want.push(LiveEvent::Typing { state: TypingState::Sent });
                    }
                    wait("the keys that waited", || keys() >= before + kept);
                    prop_assert_eq!(keys(), before + kept);
                },
                Step::Output { old } | Step::Exit { old } => {
                    let Some(i) = conns.len().checked_sub(1 + usize::from(old)) else { continue };
                    n += 1;
                    let text = n.to_string();
                    let token = conns[i].ch.token();
                    let exit = matches!(s, Step::Exit { .. });
                    if exit { lives.exit(key(), token, terminal, n as i32); } else { lives.output(key(), token, terminal, text.clone().into_bytes()); }
                    // Another Terminal's output is never this one's.
                    lives.output(key(), token, Uuid::from_u128(9), b"other".to_vec());
                    if let Some(v) = view.as_mut().filter(|v| v.on == Some((i, true))) {
                        if exit { v.exited = true; }
                        v.want.push(if exit { LiveEvent::Exit { code: n as i32 } } else {
                            LiveEvent::Output { b64: base64::engine::general_purpose::STANDARD.encode(text) }
                        });
                    }
                }
                Step::Listed(list) => if let Some(i) = last {
                    let fit = view.as_ref().and_then(|v| v.fit);
                    let before = quiet(&conns[i]);
                    lives.listed_with(key(), terminal, target(Some(&conns[i]), Some(list)));
                    if let Some(v) = view.as_mut() {
                        let attaching = matches!(v.on, Some((_, false)));
                        if list.is_none() {
                            // Attached or not: nothing of it is drawn any more.
                            v.on = None;
                            v.state(LiveState::Gone);
                            if std::mem::take(&mut v.kept) > 0 {
                                let state = TypingState::Lost { why: TypingLost::TooLong, part: false };
                                v.want.push(LiveEvent::Typing { state });
                            }
                        } else if v.state == Some(LiveState::Gone) {
                            attaches(&conns[i], fit, before);
                            v.on = Some((i, false));
                        } else if list == Some(true) && v.exited && !attaching {
                            v.state(LiveState::Waiting);
                            attaches(&conns[i], fit, before);
                            v.on = Some((i, false));
                        }
                    }
                },
                Step::Fit(cols) => if let Some(v) = view.as_mut() {
                    lives.resize(v.id, cols, 20);
                    v.fit = Some(cols);
                },
                Step::Type => if let Some(v) = view.as_mut().filter(|v| v.away && !v.exited && v.state == Some(LiveState::Waiting)) {
                    prop_assert!(lives.input_for_test(v.id, "kept".into()));
                    if v.kept == 0 {
                        v.want.push(LiveEvent::Typing { state: TypingState::Kept });
                    }
                    v.kept += 1;
                } else if let Some(v) = view.as_ref() {
                    let ok = matches!(v.on, Some((_, true))) && !v.exited;
                    let before = v.on.map(|(i, _)| quiet(&conns[i]));
                    prop_assert_eq!(lives.input_for_test(v.id, "x".into()), ok);
                    prop_assert!(!lives.input_for_test(v.id + 1, "x".into()));
                    if let (true, Some((i, _)), Some(before)) = (ok, v.on, before) {
                        wait("the key", || lk(&conns[i].line.0).len() > before);
                        prop_assert_eq!(&lk(&conns[i].line.0)[before]["data"], &json!("x"));
                    }
                },
            }
            if let Some(v) = &view {
                wait("its events", || lk(&v.seen.0).len() >= v.want.len());
                prop_assert_eq!(&*lk(&v.seen.0), &v.want);
            }
        }
    }
}
