//! Properties of a Host's connection, attachments and refusals that fixed bugs left behind.

use super::tests::{connect_full, handle, info, shared, shared_with, VecSink};
use super::*;
use crate::link::testpeer::{msg_frame, pair, slot, terminals_frame, Peer};
use crate::link::LinkLimits;
use ottiri_core::launch::LaunchSpec;
use ottiri_protocol::agent_control::RightsChange;
use ottiri_protocol::cap;
use ottiri_protocol::msg::{Hello, ProtocolRange, ServerMsg};
use ottiri_protocol::peer::ControlChange;
use ottiri_protocol::ring::{DeviceKeys, SignKey};
use proptest::prelude::*;
use proptest::sample::Index;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::mpsc;

const T5: Duration = Duration::from_secs(5);

fn key(seed: u8) -> SignKey {
    DeviceKeys::from_seeds(&[seed; 32], &[seed.wrapping_add(100); 32]).sign_key()
}

// ── Attachments over connections ──

#[derive(Debug, Clone)]
enum Step {
    Attach,
    /// The Daemon answers the oldest open attach request of this connection.
    Reply(bool),
    /// The oldest open attach request gets no answer in time.
    Timeout,
    /// An answer to a request that is over, of this connection or an earlier one.
    Stale(Index, bool),
    /// Output that connection `.0` carries (0: the current one, 1: the one before).
    Output(usize, Vec<u8>),
    List(bool),
    /// The receiver of the output goes away.
    Gone,
    Exit(i32),
    Reconnect(bool),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => Just(Step::Attach),
        4 => prop::bool::weighted(0.7).prop_map(Step::Reply),
        1 => Just(Step::Timeout),
        2 => (any::<Index>(), any::<bool>()).prop_map(|(i, ok)| Step::Stale(i, ok)),
        5 => (prop_oneof![4 => Just(0usize), 1 => Just(1)], prop::collection::vec(any::<u8>(), 1..9))
            .prop_map(|(l, b)| Step::Output(l, b)),
        2 => any::<bool>().prop_map(Step::List),
        2 => Just(Step::Gone),
        2 => any::<i32>().prop_map(Step::Exit),
        2 => prop::bool::weighted(0.8).prop_map(Step::Reconnect),
    ]
}

/// What one Terminal's attachment should be, in the words of the rules.
#[derive(Default)]
struct Expected {
    attached: bool,
    /// The sink that gets the output now.
    receiving: Option<usize>,
    /// The sink that takes over with the answer to its request.
    waiting: Option<(u64, usize)>,
    /// The request sent last.
    last: u64,
    /// Requests of this connection without an answer.
    open: VecDeque<u64>,
    over: Vec<(u64, u64)>,
}

impl Expected {
    fn detach(&mut self, gen: u64) {
        self.over.extend(self.open.drain(..).map(|r| (r, gen)));
        self.attached = false;
        self.receiving = None;
        self.waiting = None;
    }
}

fn same(slot: Option<&SinkSlot>, sink: Option<&Arc<VecSink>>) -> bool {
    slot.map(|s| Arc::as_ptr(&s.sink) as *const ()) == sink.map(|s| Arc::as_ptr(s) as *const ())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Bug: a Tab lost its output for good. The new view of a Terminal was dropped together
    /// with the old one that had closed; an answer to an earlier request or of an earlier
    /// connection changed the current attachment; an attach without an answer was never made
    /// again; a list that was made before the attach removed it.
    #[test]
    fn only_the_newest_answered_view_of_a_terminal_gets_its_output(
        steps in prop::collection::vec(step(), 1..40)
    ) {
        let sh = shared();
        let h = handle(&sh);
        let t = Uuid::from_u128(7);
        let mut peers = Vec::new();
        let connect = |peers: &mut Vec<(Peer, Arc<Link>)>, has: bool| {
            let list = if has { vec![info(t)] } else { vec![] };
            let (peer, link, gen, left) = connect_full(&sh, list, LinkLimits::default(), &[]);
            assert_eq!(left, 0);
            peers.push((peer, link));
            gen
        };
        let mut gen = connect(&mut peers, true);
        let mut up = true;
        let mut sinks: Vec<Arc<VecSink>> = Vec::new();
        let mut m = Expected::default();
        for step in steps {
            match step {
                Step::Attach => {
                    let sink = Arc::new(VecSink::default());
                    sinks.push(sink.clone());
                    h.term_attach(t, sink, Box::new(|_| {}));
                    if up {
                        m.last = sh.lock().atts[&t].epoch;
                        m.open.push_back(m.last);
                        let new = sinks.len() - 1;
                        if m.attached {
                            m.waiting = Some((m.last, new));
                        } else {
                            (m.attached, m.receiving) = (true, Some(new));
                        }
                    }
                }
                Step::Reply(ok) => {
                    let Some(request) = m.open.pop_front() else { continue };
                    m.over.push((request, gen));
                    let refused = HostError::remote("no");
                    let done = if ok { Done::Ok } else { Done::Err(&refused) };
                    sh.attach_done(t, request, gen, done, None);
                    let its = m.waiting.filter(|w| w.0 == request).map(|w| w.1);
                    match (its, ok) {
                        (Some(sink), true) => (m.receiving, m.waiting) = (Some(sink), None),
                        (Some(_), false) => m.waiting = None,
                        _ => {}
                    }
                    let nobody = m.receiving.is_none() && m.waiting.is_none();
                    if !ok && (nobody || its.is_none() && m.last == request) {
                        m.detach(gen);
                    }
                }
                Step::Timeout => {
                    let Some(request) = m.open.pop_front() else { continue };
                    m.over.push((request, gen));
                    let late = HostError::timeout("late");
                    sh.attach_done(t, request, gen, Done::Err(&late), None);
                    m.over.extend(m.open.drain(..).map(|r| (r, gen)));
                    up = false;
                    prop_assert!(sh.lock().link_closed, "nothing attaches it again");
                    prop_assert!(peers.last().unwrap().1.is_closed());
                }
                Step::Stale(which, ok) => {
                    if m.over.is_empty() {
                        continue;
                    }
                    let (request, of) = *which.get(&m.over);
                    let refused = HostError::remote("no");
                    let done = if ok { Done::Ok } else { Done::Err(&refused) };
                    sh.attach_done(t, request, of, done, None);
                }
                Step::Output(back, bytes) => {
                    let of = gen.saturating_sub(back as u64);
                    let before: Vec<usize> =
                        sinks.iter().map(|s| s.data.lock().unwrap().len()).collect();
                    sh.events(of).output(t, &bytes);
                    let gone = m.receiving.is_some_and(|r| sinks[r].gone.load(Ordering::SeqCst));
                    for (i, s) in sinks.iter().enumerate() {
                        let new = &s.data.lock().unwrap()[before[i]..];
                        if back == 0 && m.receiving == Some(i) && !gone {
                            prop_assert_eq!(new, &bytes[..]);
                        } else {
                            prop_assert!(new.is_empty(), "sink {} heard another view's output", i);
                        }
                    }
                    if back == 0 && gone {
                        match m.waiting {
                            Some(_) => m.receiving = None,
                            None => m.detach(gen),
                        }
                    }
                }
                Step::List(has) => {
                    sh.events(gen).terminals(if has { vec![info(t)] } else { vec![] });
                    if !has && m.open.is_empty() {
                        m.detach(gen);
                    }
                }
                Step::Gone => {
                    if let Some(r) = m.receiving {
                        sinks[r].gone.store(true, Ordering::SeqCst);
                    }
                }
                Step::Exit(code) => {
                    sh.events(gen).term_exit(t, code);
                    if let Some(r) = m.receiving {
                        let bytes = sinks[r].data.lock().unwrap().len() as u64;
                        let last = sinks[r].exits.lock().unwrap().last().copied();
                        prop_assert_eq!(last, Some((code, bytes)), "an exit names what came before it");
                    }
                }
                Step::Reconnect(has) => {
                    m.over.extend(m.open.drain(..).map(|r| (r, gen)));
                    gen = connect(&mut peers, has);
                    up = true;
                    if !has {
                        m.detach(gen);
                    } else if m.attached {
                        if let Some((_, sink)) = m.waiting.take() {
                            m.receiving = Some(sink);
                        }
                        m.last = sh.lock().atts[&t].epoch;
                        m.open.push_back(m.last);
                    }
                }
            }
            let st = sh.lock();
            let a = st.atts.get(&t);
            prop_assert_eq!(a.is_some(), m.attached);
            let receiving = a.and_then(|a| a.sink.as_ref());
            prop_assert!(same(receiving, m.receiving.map(|i| &sinks[i])), "wrong receiver");
            let waiting = a.and_then(|a| a.pending.as_ref()).map(|p| &p.1);
            prop_assert!(same(waiting, m.waiting.map(|(_, i)| &sinks[i])), "wrong successor");
        }
    }

    /// Bug: with a full queue a Terminal counted as attached although its request was never
    /// sent, so after a reconnect its Tab stayed silent. What does not fit is reported and sent
    /// later, and everything is attached exactly once.
    #[test]
    fn a_reconnect_attaches_every_terminal_once_also_with_a_full_queue(
        n in 1usize..9, room in 1usize..5
    ) {
        struct Tell(mpsc::Sender<Uuid>, Uuid);
        impl TermSink for Tell {
            fn data(&self, _: &[u8]) -> bool {
                self.0.send(self.1).is_ok()
            }
            fn exit(&self, _: i32, _: u64) {}
        }
        let sh = shared();
        let h = handle(&sh);
        let ids: Vec<Uuid> = (0..n).map(|i| Uuid::from_u128(i as u128 + 1)).collect();
        let list: Vec<_> = ids.iter().map(|t| info(*t)).collect();
        let _first = connect_full(&sh, list.clone(), LinkLimits::default(), &[]);
        let (tx, heard) = mpsc::channel();
        for t in &ids {
            h.term_attach(*t, Arc::new(Tell(tx.clone(), *t)), Box::new(|_| {}));
        }
        let limits = LinkLimits { max_pending: room, ..Default::default() };
        let (mut peer, link, gen, mut left) = connect_full(&sh, list, limits, &[]);
        let mut attached = Vec::new();
        loop {
            prop_assert_eq!(left, n - attached.len() - room.min(n - attached.len()));
            // Sent after the attaches: what is read before it is all of them.
            link.notify(ClientMsg::PushUnregister).unwrap();
            let mut last = None;
            loop {
                let m = peer.read_json();
                if m["t"] == "push.unregister" {
                    break;
                }
                prop_assert_eq!(&m["t"], "term.attach");
                let t: Uuid = m["terminal"].as_str().unwrap().parse().unwrap();
                attached.push(t);
                peer.reply(m["id"].as_u64().unwrap(), Ok(json!({})));
                last = Some(t);
            }
            prop_assert!(last.is_some(), "a Terminal is not attached again");
            // Output comes after the answers, so they are handled when it is heard.
            peer.write(&crate::link::testpeer::out_frame(last.unwrap(), b"x"));
            prop_assert_eq!(heard.recv_timeout(T5).ok(), last);
            if attached.len() == n {
                break;
            }
            left = sh.reattach_locked(&mut sh.lock(), gen, &link);
        }
        attached.sort();
        prop_assert_eq!(attached, ids);
        prop_assert_eq!(sh.reattach_locked(&mut sh.lock(), gen, &link), 0);
    }

    /// Bug: opening a session that already runs in another Terminal left a receiver and a size
    /// behind for a Terminal that never existed, when its attach could not be queued.
    #[test]
    fn a_session_found_elsewhere_leaves_nothing_of_the_asked_terminal(
        queue_full in any::<bool>(), attach_first in any::<bool>(), attach_ok in any::<bool>(),
        cols in 1u16..500, rows in 1u16..200,
    ) {
        let sh = shared();
        let h = handle(&sh);
        let limits = LinkLimits {
            max_pending: if queue_full { 1 } else { 9 },
            ..Default::default()
        };
        let (mut peer, ..) = connect_full(&sh, vec![], limits, &[cap::TERM_OPEN_EXISTING]);
        let (asked, owner) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (tx, done) = mpsc::channel();
        let spec = OpenSpec {
            terminal: asked,
            launch: LaunchSpec::default(),
            cols,
            rows,
            meta: Default::default(),
            first_message: None,
            adopt_existing: true,
        };
        h.term_open(spec, Arc::new(VecSink::default()), Box::new(move |r| tx.send(r).unwrap()));
        let open = peer.expect("term.open")["id"].as_u64().unwrap();
        let mut answers = vec![(open, Ok(json!({"pid": 5, "terminal": owner, "existed": true})))];
        if !queue_full {
            let attach = peer.expect("term.attach")["id"].as_u64().unwrap();
            let answer = if attach_ok { Ok(json!({})) } else { Err("no such terminal".into()) };
            answers.insert(if attach_first { 0 } else { 1 }, (attach, answer));
        }
        for (id, answer) in answers {
            peer.reply(id, answer);
        }
        prop_assert_eq!(done.recv_timeout(T5).unwrap().unwrap().terminal, Some(owner));
        prop_assert!(!sh.lock().atts.contains_key(&asked));
        prop_assert!(!sh.sizes.lock().unwrap().contains_key(&asked));
    }

    /// Bug: a Tab drew the output at its own size while another computer had set the Terminal to
    /// a different one. The size counts only from a Host that also reports each change of it.
    #[test]
    fn an_attach_tells_the_size_only_when_later_changes_come_too(
        links in prop::collection::vec((any::<bool>(), prop::option::of((1u16..400, 1u16..200))), 1..4)
    ) {
        let sh = shared();
        let h = handle(&sh);
        let t = Uuid::from_u128(1);
        let sink = Arc::new(VecSink::default());
        let mut keep = Vec::new();
        let mut told = Vec::new();
        for (i, (reports, size)) in links.into_iter().enumerate() {
            let caps: &[&str] = if reports { &[cap::TERM_SIZE_DESKTOP] } else { &[] };
            keep.push(connect_full(&sh, vec![info(t)], LinkLimits::default(), caps));
            let gen = keep.last().unwrap().2;
            if i == 0 {
                h.term_attach(t, sink.clone(), Box::new(|_| {}));
            }
            let request = sh.lock().atts[&t].epoch;
            sh.attach_done(t, request, gen, Done::Ok, size);
            told.extend(size.filter(|_| reports));
            prop_assert_eq!(&*sink.sizes.lock().unwrap(), &told);
        }
    }
}

// ── What a Host may be asked ──

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ask {
    Relaunch,
    Rights,
    RingControl,
    RightsRead,
    ControlRemoved,
    ControlSent,
    Answer,
    Stop,
    NoticeSeen,
    Commands,
    Page,
    Submit,
    SubmitStatus,
    SubmitCancel,
    CustomTitle,
    Identity,
    Follow,
    Attended,
    File(usize),
}

impl Ask {
    fn needs(self) -> &'static str {
        match self {
            Ask::Relaunch => cap::TERM_RELAUNCH,
            Ask::Rights => cap::AGENT_CONTROL,
            Ask::RingControl => cap::AGENT_PEER,
            Ask::RightsRead => cap::TERM_RIGHTS_READ,
            Ask::ControlRemoved | Ask::ControlSent => cap::TERM_CONTROL_DEBT,
            Ask::Answer => cap::AGENT_PROMPT,
            Ask::Stop => cap::TERM_STOP,
            Ask::NoticeSeen => cap::NOTICE,
            Ask::Commands => cap::TERM_COMMANDS,
            Ask::Page | Ask::Follow => cap::SESSION_STREAM,
            Ask::Submit | Ask::SubmitStatus | Ask::SubmitCancel => cap::TERM_SUBMIT,
            Ask::CustomTitle => cap::TERM_CUSTOM_TITLE,
            Ask::Identity => RING_CAPABILITY,
            Ask::Attended => cap::TERM_ATTENDED,
            Ask::File(_) => cap::FILE_TRANSFER,
        }
    }
    /// Asks it; the receiver gets the outcome's error code, if it is answered at once.
    fn send(self, h: &HostHandle, t: Uuid) -> mpsc::Receiver<Option<HostErrorCode>> {
        fn tell<T>(
            tx: mpsc::Sender<Option<HostErrorCode>>,
        ) -> Box<dyn FnOnce(Result<T, HostError>) + Send> {
            Box::new(move |r| {
                let _ = tx.send(r.err().map(|e| e.code));
            })
        }
        struct Deaf;
        impl crate::ConversationSink for Deaf {
            fn update(&self, _: &crate::ConversationUpdate) -> bool {
                true
            }
            fn ended(&self) {}
        }
        let (tx, rx) = mpsc::channel();
        match self {
            Ask::Relaunch => h.term_relaunch(t, Some(true), None, tell(tx)),
            Ask::Rights => h.term_rights(t, RightsChange::Control { on: true }, tell(tx)),
            Ask::RingControl => h.ring_control(ControlChange::List, tell(tx)),
            Ask::RightsRead => h.term_rights_read(t, tell(tx)),
            Ask::ControlRemoved => h.term_control_removed(t, "k".into(), 1, tell(tx)),
            Ask::ControlSent => h.term_control_sent(t, "k".into(), 1, tell(tx)),
            Ask::Answer => h.term_answer(t, 1, 1, tell(tx)),
            Ask::Stop => h.term_stop(t, 1, tell(tx)),
            Ask::NoticeSeen => h.notice_seen(t, t, false, tell(tx)),
            Ask::Commands => h.term_commands(t, tell(tx)),
            Ask::Page => h.conversation_page(t, 1, 1, tell(tx)),
            Ask::Follow => h.conversation_follow(t, t, Arc::new(Deaf), tell(tx)),
            Ask::Submit => h.reply_submit(t, t, "hi".into(), None, tell(tx)),
            Ask::SubmitStatus => h.reply_status(t, vec![t], tell(tx)),
            Ask::SubmitCancel => h.reply_cancel(t, t, tell(tx)),
            Ask::CustomTitle => {
                let mut meta = Map::new();
                let name = ottiri_protocol::terminal_meta::CUSTOM_TITLE_KEY;
                meta.insert(name.into(), json!("name"));
                h.term_update(t, None, Some(meta), tell(tx))
            }
            Ask::Identity => h.ring_identity(h.link_generation(), tell(tx)),
            Ask::Attended => tell(tx)(h.term_attended(t, vec![t], 1)),
            Ask::File(i) => h.call(FILE_TRANSFER_METHODS[i].into(), json!({}), tell(tx)),
        }
        rx
    }
}

const ASKS: [Ask; 18] = [
    Ask::Relaunch,
    Ask::Rights,
    Ask::RingControl,
    Ask::RightsRead,
    Ask::ControlRemoved,
    Ask::ControlSent,
    Ask::Answer,
    Ask::Stop,
    Ask::NoticeSeen,
    Ask::Commands,
    Ask::Page,
    Ask::Follow,
    Ask::Submit,
    Ask::SubmitStatus,
    Ask::SubmitCancel,
    Ask::CustomTitle,
    Ask::Identity,
    Ask::Attended,
];

fn ask() -> impl Strategy<Value = Ask> {
    prop_oneof![
        3 => prop::sample::select(&ASKS[..]),
        1 => (0..FILE_TRANSFER_METHODS.len()).prop_map(Ask::File),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Bug: a Host with an older Daemon was sent requests it does not know, such as a file
    /// transfer or a restart, and answered with an error nobody understood. After a reconnect
    /// the abilities of the Daemon before it counted.
    #[test]
    fn a_host_is_asked_only_what_its_daemon_can_do_now(
        links in prop::collection::vec((prop::collection::vec(ask(), 1..8), any::<u32>()), 1..4)
    ) {
        let sh = shared();
        let h = handle(&sh);
        let t = Uuid::from_u128(1);
        let mut old = Vec::new();
        for (asks, has) in links {
            // Also what is not asked now, so that a later Daemon can lack what this one had.
            let mut caps: Vec<&str> = ASKS.iter().map(|a| a.needs()).collect();
            caps.push(cap::FILE_TRANSFER);
            caps.sort();
            caps.dedup();
            let mut i = 0;
            caps.retain(|_| {
                i += 1;
                has >> i & 1 == 1
            });
            let (mut peer, link, ..) = connect_full(&sh, vec![], LinkLimits::default(), &caps);
            for a in asks {
                let can = caps.contains(&a.needs());
                let answer = a.send(&h, t);
                let marker = Uuid::new_v4();
                h.term_close(marker, Box::new(|_| {}));
                let next = peer.read_json();
                if can {
                    prop_assert_ne!(&next["terminal"], &json!(marker), "{:?} was not sent", a);
                    prop_assert_eq!(&peer.read_json()["terminal"], &json!(marker));
                } else {
                    prop_assert_eq!(&next["terminal"], &json!(marker), "{:?} was sent", a);
                    prop_assert_eq!(answer.recv_timeout(T5).unwrap(), Some(HostErrorCode::Invalid));
                }
            }
            old.push((peer, link));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    NotConnected,
    ClosedAfterSending,
    NoAnswer,
    Refused,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Bug: a change of rights, or the last step of an upload, whose connection broke after it
    /// was sent was reported as never sent, and was done twice. Only what was not sent, or was
    /// refused, has a known outcome.
    #[test]
    fn a_change_that_was_sent_and_not_answered_has_an_open_outcome(
        what in 0usize..7, end in prop::sample::select(vec![
            End::NotConnected, End::ClosedAfterSending, End::NoAnswer, End::Refused]),
        through_a_window in any::<bool>(),
    ) {
        let sh = shared_with(|c| {
            let wait = Duration::from_millis(if end == End::NoAnswer { 4 } else { 60_000 });
            (c.term_timeout, c.call_timeout, c.long_call_timeout) = (wait, wait, wait);
        });
        let caps = [cap::AGENT_CONTROL, cap::AGENT_PEER, cap::TERM_SUBMIT, cap::FILE_TRANSFER,
            cap::TERM_RELAUNCH, cap::TERM_CONTROL_DEBT];
        let (mut peer, link, ..) = connect_full(&sh, vec![], LinkLimits::default(), &caps);
        let mut h = Arc::new(handle(&sh));
        if through_a_window {
            let target = h.input_target();
            h = HostHandle::for_generation(h, target).unwrap();
        }
        if end == End::NotConnected {
            link.close();
        }
        let t = Uuid::from_u128(1);
        let (tx, rx) = mpsc::channel();
        fn tell<T: 'static>(
            tx: mpsc::Sender<HostErrorCode>,
        ) -> Box<dyn FnOnce(Result<T, HostError>) + Send> {
            Box::new(move |r| tx.send(r.err().unwrap().code).unwrap())
        }
        // Whether a timeout keeps its own name when the window has the connection itself.
        let timeout_named = match what {
            0 => { h.term_rights(t, RightsChange::Control { on: true }, tell(tx)); true }
            1 => { h.ring_control(ControlChange::List, tell(tx)); true }
            2 => { h.call("upload_commit".into(), json!({}), tell(tx)); false }
            3 => { h.reply_submit(t, t, "hi".into(), None, tell(tx)); false }
            _ if !through_a_window => return Ok(()),
            4 => { h.term_relaunch(t, None, None, tell(tx)); false }
            5 => { h.term_close(t, tell(tx)); false }
            _ => { h.term_control_removed(t, "k".into(), 1, tell(tx)); false }
        };
        // Without an answer it may run out before it is written: then nothing comes to be read.
        if matches!(end, End::ClosedAfterSending | End::Refused) {
            let id = peer.read_json()["id"].as_u64().unwrap();
            match end {
                End::ClosedAfterSending => link.close(),
                End::Refused => peer.reply(id, Err("no".into())),
                _ => {}
            }
        }
        let code = rx.recv_timeout(T5).unwrap();
        prop_assert_eq!(code, match end {
            End::NotConnected => HostErrorCode::Offline,
            End::Refused => HostErrorCode::Remote,
            End::NoAnswer if timeout_named && !through_a_window => HostErrorCode::Timeout,
            _ => HostErrorCode::Indeterminate,
        });
    }
}

// ── Which connection, which Daemon ──

#[derive(Debug, Clone)]
enum Turn {
    Link {
        proof: Option<u8>,
    },
    /// Proof that arrives for the connection `.0` back.
    Proof(usize, u8),
    Configure,
    View(u8),
}

fn turn() -> impl Strategy<Value = Turn> {
    prop_oneof![
        4 => prop::option::of(1u8..4).prop_map(|proof| Turn::Link { proof }),
        3 => (0usize..3, 1u8..4).prop_map(|(b, k)| Turn::Proof(b, k)),
        1 => Just(Turn::Configure),
        3 => (1u8..4).prop_map(Turn::View),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Bug: while a new connection was being taken over, what was typed for the one before it
    /// went to the new one: into another agent run, or into another computer's Terminal.
    #[test]
    fn input_goes_only_to_the_connection_it_was_typed_for(links in 1usize..5, later in any::<bool>()) {
        let sh = shared();
        let h = handle(&sh);
        let t = Uuid::from_u128(1);
        let mut seen: Vec<InputTarget> = vec![h.input_target()];
        let mut keep = Vec::new();
        for _ in 0..links {
            let (io, mut peer) = pair();
            let mut hello = msg_frame(&ServerMsg::Hello(Hello {
                protocol: ProtocolRange { min: 1, max: 1 },
                version: "1.5.0".into(),
                capabilities: vec![],
                build: None,
            }));
            hello.extend(terminals_frame(vec![]));
            peer.write(&hello);
            let gen = sh.begin_link(None);
            let range = ProtocolRange { min: 1, max: 1 };
            let (link, ..) = Link::establish(io, range, "1.5.0", sh.events(gen), T5).unwrap();
            assert!(sh.wait_first_list(gen, T5));
            let try_all = |seen: &[InputTarget]| {
                for (i, target) in seen.iter().enumerate() {
                    let sent = h.term_input(t, format!("{i}"), None, None, Some(*target)).is_ok();
                    prop_assert_eq!(sent, target.link_generation == gen, "{:?} on {}", target, gen);
                }
                Ok(())
            };
            // Inside the takeover: the new link is there, its status is not published yet.
            let mut during = Ok(());
            sh.adopt(gen, &link, |st| {
                seen.push(h.input_target());
                during = try_all(&seen);
                st.status.set_kind(StatusKind::Connected);
            }).unwrap();
            during?;
            if later {
                seen.push(h.input_target());
            }
            try_all(&seen)?;
            keep.push((peer, link));
        }
    }

    /// Bug: a retry asked for one computer of the Ring, or input for it, reached another one that
    /// now answers at the same address. A late proof of an earlier connection counted.
    #[test]
    fn access_to_one_computer_never_reaches_another_at_its_address(
        turns in prop::collection::vec(turn(), 1..14)
    ) {
        let sh = shared();
        let h = Arc::new(handle(&sh));
        let t = Uuid::from_u128(1);
        let mut keep = Vec::new();
        let mut gens = vec![];
        let (mut config, mut proven, mut up) = (1u64, None::<u8>, false);
        let mut views: Vec<(u8, u64, Arc<HostHandle>)> = Vec::new();
        for turn in turns {
            match turn {
                Turn::Link { proof } => {
                    let (peer, link, gen, _) = connect_full(&sh, vec![], LinkLimits::default(), &[]);
                    keep.push((peer, link));
                    gens.push(gen);
                    (up, proven) = (true, proof);
                    if let Some(k) = proof {
                        prop_assert!(sh.observe_identity(gen, key(k)));
                    }
                }
                Turn::Proof(back, k) => {
                    let Some(gen) = gens.iter().rev().nth(back) else { continue };
                    let current = back == 0 && up;
                    prop_assert_eq!(sh.observe_identity(*gen, key(k)), current);
                    if current {
                        proven = Some(k);
                    }
                }
                Turn::Configure => {
                    config += 1;
                    h.reset(crate::config::test_host("h_ab12cd34", "y"), config);
                    (up, proven) = (false, None);
                }
                Turn::View(k) => {
                    views.push((k, config, HostHandle::for_identity(h.clone(), key(k))))
                }
            }
            for (k, of, view) in &views {
                let same_route = *of == config;
                let may = up && same_route && proven == Some(*k);
                prop_assert_eq!(view.term_input(t, "x".into(), None, None, None).is_ok(), may);
                prop_assert_eq!(view.term_resize(t, 80, 24).is_ok(), may);
                prop_assert_eq!(view.status().usable(), may);
                let kick = same_route && proven.is_none_or(|p| p == *k);
                prop_assert_eq!(view.kick_admitted().is_ok(), kick, "a retry for {} at {:?}", k, proven);
            }
        }
    }
}

// ── What the window waits for ──

#[derive(Debug, Clone, Copy)]
enum Quick {
    Input,
    Resize,
    Snapshot,
    Kick,
    Attended,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Bug: the window froze while one Tab was slow to take its output, because typing, resizing
    /// and reading the state waited for the same lock.
    #[test]
    fn typing_resizing_and_reading_never_wait_for_a_delivery(
        ops in prop::collection::vec(prop::sample::select(vec![
            Quick::Input, Quick::Resize, Quick::Snapshot, Quick::Kick, Quick::Attended]), 1..12)
    ) {
        let sh = shared();
        let t = Uuid::from_u128(1);
        let _link = connect_full(&sh, vec![info(t)], LinkLimits::default(), &[cap::TERM_ATTENDED]);
        let delivering = sh.lock();
        let h = handle(&sh);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for op in ops {
                match op {
                    Quick::Input => h.term_input(t, "x".into(), None, None, None).unwrap(),
                    Quick::Resize => h.term_resize(t, 80, 24).unwrap(),
                    Quick::Snapshot => assert!(h.snapshot().status.usable()),
                    Quick::Kick => h.kick(),
                    Quick::Attended => h.term_attended(t, vec![t], 1).unwrap(),
                }
            }
            tx.send(()).unwrap();
        });
        prop_assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok(), "it waited");
        drop(delivering);
    }

    /// Bug: a new session showed late on a busy computer. The window was told that the list had
    /// changed before the new list could be read, and it read the old one.
    #[test]
    fn who_hears_of_a_new_list_can_read_it(
        lists in prop::collection::vec(prop::collection::vec(1u128..9, 0..5), 1..8)
    ) {
        #[derive(Default)]
        struct Reads {
            sh: Mutex<Weak<Shared>>,
            wrong: Mutex<Vec<usize>>,
        }
        impl crate::Observer for Reads {
            fn status(&self, _: &HostStatus) {}
            fn terminals(&self, _: &str, list: &[TerminalInfo]) {
                let sh = self.sh.lock().unwrap().upgrade().unwrap();
                if sh.snapshot().terminals.as_deref() != Some(list) {
                    self.wrong.lock().unwrap().push(list.len());
                }
            }
        }
        let reads = Arc::new(Reads::default());
        let sh = shared_with(|c| c.observer = reads.clone());
        *reads.sh.lock().unwrap() = Arc::downgrade(&sh);
        let gen = sh.begin_link(None);
        for list in lists {
            sh.events(gen).terminals(list.into_iter().map(|t| info(Uuid::from_u128(t))).collect());
            prop_assert!(reads.wrong.lock().unwrap().is_empty(), "the old list was read");
        }
    }
}

// ── Conversations ──

#[derive(Debug, Clone, Copy)]
enum Talk {
    Follow(Answer),
    Unfollow(usize),
    Append,
}

#[derive(Debug, Clone, Copy)]
enum Answer {
    Page,
    Refused,
    Unreadable,
}

struct Heard(mpsc::Sender<Option<(u64, bool)>>);
impl crate::ConversationSink for Heard {
    fn update(&self, u: &crate::ConversationUpdate) -> bool {
        self.0.send(Some((u.gen, u.reset))).is_ok()
    }
    fn ended(&self) {
        let _ = self.0.send(None);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Bug: a window's Conversation stood still. Another window's subscription had replaced the
    /// shared one and then failed, and the first waited for additions that no longer came. Who
    /// follows hears each new page and each addition, or that it is over.
    #[test]
    fn whoever_follows_hears_every_part_or_the_end(
        steps in prop::collection::vec(prop_oneof![
            5 => prop::sample::select(vec![Answer::Page, Answer::Page, Answer::Refused, Answer::Unreadable])
                .prop_map(Talk::Follow),
            2 => (0usize..4).prop_map(Talk::Unfollow),
            3 => Just(Talk::Append),
        ], 1..16)
    ) {
        let sh = shared();
        let h = handle(&sh);
        let t = Uuid::from_u128(1);
        let (mut peer, ..) =
            connect_full(&sh, vec![info(t)], LinkLimits::default(), &[cap::SESSION_STREAM]);
        let mut next = 0;
        // The generation the Host serves, and who follows.
        let mut serves = None;
        type Ear = mpsc::Receiver<Option<(u64, bool)>>;
        let mut all: Vec<(Uuid, Ear)> = Vec::new();
        for step in steps {
            match step {
                Talk::Follow(answer) => {
                    next += 1;
                    let id = Uuid::from_u128(next.into());
                    let (tx, heard) = mpsc::channel();
                    let (w, done) = slot();
                    h.conversation_follow(t, id, Arc::new(Heard(tx)), w);
                    let request = peer.expect("session.subscribe")["id"].as_u64().unwrap();
                    peer.reply(request, match answer {
                        Answer::Page => Ok(json!({"gen": next, "session": "s", "items": []})),
                        Answer::Refused => Err("not now".into()),
                        Answer::Unreadable => Ok(json!({"gen": "?"})),
                    });
                    let ok = done.recv_timeout(T5).unwrap().is_ok();
                    match answer {
                        Answer::Page => {
                            prop_assert!(ok);
                            serves = Some(next);
                            all.push((id, heard));
                            for (_, heard) in &all {
                                prop_assert_eq!(heard.try_recv(), Ok(Some((next, true))));
                            }
                        }
                        Answer::Refused => {
                            prop_assert!(!ok);
                            prop_assert!(heard.try_recv().is_err());
                        }
                        Answer::Unreadable => {
                            prop_assert!(!ok);
                            for (_, heard) in all.drain(..) {
                                prop_assert_eq!(heard.try_recv(), Ok(None), "left waiting");
                            }
                            serves = None;
                        }
                    }
                }
                Talk::Unfollow(i) if i < all.len() => {
                    h.conversation_unfollow(t, all.remove(i).0);
                    if all.is_empty() {
                        serves = None;
                    }
                }
                Talk::Unfollow(_) => {}
                Talk::Append => {
                    let Some(gen) = serves else { continue };
                    peer.write(&msg_frame(&ServerMsg::SessionAppend {
                        terminal: t,
                        gen,
                        reset: false,
                        session: Some("s".into()),
                        items: vec![],
                        before: None,
                    }));
                    for (_, heard) in &all {
                        prop_assert_eq!(heard.recv_timeout(T5), Ok(Some((gen, false))));
                    }
                }
            }
            for (_, heard) in &all {
                prop_assert!(heard.try_recv().is_err(), "told twice");
            }
        }
    }
}
