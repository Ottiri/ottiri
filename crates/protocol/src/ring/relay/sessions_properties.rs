//! Properties of sessions that fixed bugs left behind. The Relay is a closure here, so the order
//! of everything that arrives is the test's choice.

use super::super::connector::ConnectorConfig;
use super::super::wire::CloseReason;
use super::super::RingClientConfig;
use super::*;
use crate::ring::noise::Session;
use crate::ring::{kem, testing, RingId};
use proptest::prelude::*;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, OnceLock};

const URL: &str = "ws://127.0.0.1:9";
const HOUR: Duration = Duration::from_secs(3600);

/// A Ring with this device's computer, another computer and a phone, in five versions: the phone
/// comes in 2 and goes in 4, this device goes in 5.
struct Ring {
    me: Arc<DeviceKeys>,
    other: Arc<DeviceKeys>,
    phone: Arc<DeviceKeys>,
    chain: RosterChain,
}

fn ring() -> &'static Ring {
    static RING: OnceLock<Ring> = OnceLock::new();
    RING.get_or_init(|| {
        let new = || Arc::new(DeviceKeys::generate().expect("randomness"));
        let (desk, me, desk_two, other, phone) = (new(), new(), new(), new(), new());
        let first = testing::genesis(
            URL,
            1_000,
            &[
                &[("one", Role::Desktop, &desk), ("one", Role::Daemon, &me)],
                &[
                    ("two", Role::Desktop, &desk_two),
                    ("two", Role::Daemon, &other),
                ],
            ],
        );
        let with = testing::enroll(&first, &desk, 1_001, &[("phone", Role::Mobile, &phone)]);
        let more = testing::enroll_other(&with, &desk, 1_002);
        let without = testing::remove(&more, &desk, 1_003, &phone.sign_key());
        let alone = testing::remove(&without, &desk_two, 1_004, &me.sign_key());
        let chain = RosterChain::from_chain(vec![first, with, more, without, alone]);
        Ring {
            me,
            other,
            phone,
            chain: chain.expect("chain"),
        }
    })
}

impl Ring {
    fn id(&self) -> &RingId {
        self.chain.ring_id()
    }

    fn head(&self, version: u64) -> &SignedRoster {
        self.chain.get(version).expect("version")
    }

    fn up_to(&self, version: u64) -> RosterChain {
        let some = &self.chain.versions()[..version as usize];
        RosterChain::from_chain(some.to_vec()).expect("chain")
    }

    fn member(&self, keys: &DeviceKeys) -> Member {
        self.head(2)
            .member(&keys.sign_key())
            .expect("member")
            .clone()
    }

    /// What `from` sends to open a session with `to`.
    fn first_message(&self, from: &DeviceKeys, to: &DeviceKeys, ts: u64) -> (Initiator, Vec<u8>) {
        Initiator::start(from, self.id(), &self.member(to), ts).expect("first message")
    }

    /// A session that `from` opened to `to`, both ends.
    fn session(&self, from: &DeviceKeys, to: &DeviceKeys) -> (Session, Session) {
        let (mut init, hello) = self.first_message(from, to, 1);
        let hello = read_hello(to, self.id(), &from.sign_key(), self.head(2), &hello);
        let (theirs, answer) = hello.expect("hello").accept().expect("answer");
        (init.finish(&answer).expect("session"), theirs)
    }

    /// The connection of `keys`, which knows the Ring up to `version`.
    fn connector(
        &self,
        keys: &Arc<DeviceKeys>,
        version: u64,
        wire: super::super::connector::Wire,
    ) -> Arc<Connector> {
        let cfg = RingClientConfig::new(self.up_to(version), keys.clone());
        let cfg = ConnectorConfig::new(cfg);
        Arc::new(Connector::wired(cfg, Arc::new(Quiet), Some(wire)))
    }
}

struct Quiet;
impl ConnectorEvents for Quiet {}

fn config(keys: &Arc<DeviceKeys>) -> SessionsConfig {
    SessionsConfig {
        candidate_timeout: HOUR,
        ..SessionsConfig::new(keys.clone())
    }
}

/// Takes what is accepted, in order.
fn acceptor() -> (Arc<Mutex<Vec<SessionStream>>>, Acceptor) {
    let accepted: Arc<Mutex<Vec<SessionStream>>> = Arc::default();
    let to = accepted.clone();
    (
        accepted,
        Arc::new(move |new: Incoming| lk(&to).push(new.stream)),
    )
}

#[derive(Debug, Clone)]
enum Step {
    /// The phone opens another session. Its answer may be lost.
    Open,
    /// A first message from before arrives again.
    Again(usize),
    /// A message on one of the sessions.
    Data(usize),
    /// The newest session waited too long for its first message.
    Expire,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => Just(Step::Open),
        1 => (0usize..4).prop_map(Step::Again),
        5 => (0usize..4).prop_map(Step::Data),
        1 => Just(Step::Expire),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: a computer dropped the session in use as soon as a phone asked for a new one. When the
    /// answer to that was lost, or the request was an old one again, the phone was left with a
    /// session that nobody had, and its screen stood still. The one in use lives until the first
    /// message on a newer one, and only the one in use delivers anything.
    #[test]
    fn a_session_in_use_lives_until_a_newer_one_speaks(steps in prop::collection::vec(step(), 1..14)) {
        let ring = ring();
        let answers: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let to = answers.clone();
        let connector = ring.connector(&ring.me, 3, Box::new(move |_, sent| {
            lk(&to).push(sent.to_vec());
            Ok(())
        }));
        let (accepted, accept) = acceptor();
        let sessions = Sessions::new(config(&ring.me), Some(accept));
        sessions.attach(&connector);
        let phone = ring.phone.sign_key();

        // Newest last: the phone's end, its first message, and what must have arrived.
        let mut opened: Vec<(Sealer, Vec<u8>, usize)> = vec![];
        let (mut in_use, mut waiting, mut late) = (None::<usize>, None::<usize>, None::<usize>);
        let mut taken: Vec<usize> = vec![];
        for step in steps {
            match step {
                Step::Open => {
                    lk(&answers).clear();
                    let ts = 10 + opened.len() as u64;
                    let (mut init, hello) = ring.first_message(&ring.phone, &ring.me, ts);
                    sessions.envelope(phone, &hello);
                    let answer = lk(&answers).pop();
                    prop_assert!(answer.is_some(), "a new request gets an answer");
                    let session = init.finish(&answer.unwrap()).unwrap();
                    waiting = Some(opened.len());
                    opened.push((session.split().0, hello, 0));
                }
                Step::Again(back) if back < opened.len() => {
                    lk(&answers).clear();
                    sessions.envelope(phone, &opened[opened.len() - 1 - back].1);
                    prop_assert!(lk(&answers).is_empty(), "an old request got an answer");
                }
                Step::Data(back) if back < opened.len() => {
                    let at = opened.len() - 1 - back;
                    let message = opened[at].0.seal(inner::STREAM, b"typed").unwrap();
                    sessions.envelope(phone, &message);
                    if waiting == Some(at) {
                        (in_use, waiting, late) = (Some(at), None, None);
                        taken.push(at);
                    }
                    if in_use == Some(at) {
                        opened[at].2 += 1;
                    }
                    if late == Some(at) {
                        late = None;
                    }
                }
                Step::Expire => {
                    let hub = &sessions.inner;
                    let due = lk(&hub.st)
                        .live
                        .get_mut(&phone)
                        .and_then(|slot| slot.expire(None, Instant::now() + HOUR));
                    if let Some(due) = due {
                        hub.retire_expired(&due);
                        late = waiting.take();
                    }
                }
                _ => {}
            }
            prop_assert_eq!(sessions.peers().len(), usize::from(in_use.is_some()));
            let streams = lk(&accepted);
            prop_assert_eq!(streams.len(), taken.len());
            for (stream, at) in streams.iter().zip(&taken) {
                prop_assert_eq!(stream.is_open(), in_use == Some(*at));
                if in_use == Some(*at) {
                    prop_assert_eq!(lk(&stream.s.rx).bytes, opened[*at].2 * b"typed".len());
                }
            }
        }
        sessions.stop();
    }

    /// Bug: an older version of the Ring that arrived late ended the sessions of a device that a
    /// newer version had added, and a device that was removed itself kept its sessions to the
    /// others until the Relay dropped it. The newest version seen decides, for both ends.
    #[test]
    fn the_newest_version_seen_decides_which_sessions_live(
        versions in prop::collection::vec(prop_oneof![1u64..=3, 1u64..=5], 1..6),
        connected in 1u64..=5,
    ) {
        let ring = ring();
        let connector = ring.connector(&ring.me, connected, Box::new(|_, _| Ok(())));
        let (_, accept) = acceptor();
        let pair = SessionPair::new(config(&ring.me), accept, config(&ring.me));
        pair.attach(&connector);
        pair.sweep(ring.head(2));
        let add = |to: &Sessions, peer: &DeviceKeys, session: Session| {
            let member = ring.member(peer);
            let s = Shared::new(member.clone(), member.role, session);
            lk(&to.inner.st).live.entry(member.sign_key).or_default().confirmed = Some(s.clone());
            s
        };
        let phone = add(pair.inbound(), &ring.phone, ring.session(&ring.phone, &ring.me).1);
        let other = add(pair.outbound(), &ring.other, ring.session(&ring.me, &ring.other).0);
        let mut newest = 2;
        for version in versions {
            pair.sweep(ring.head(version));
            newest = newest.max(version);
            prop_assert_eq!(!phone.ended(), newest < 4, "the phone's, version {}", version);
            prop_assert_eq!(!other.ended(), newest < 5, "the other computer's, version {}", version);
            // Nor does a new one come in that either of the two versions does not allow.
            let allows = |hub: &Inner, m: &Member| hub.may_install(&lk(&hub.st), m);
            let phone = ring.member(&ring.phone);
            prop_assert_eq!(
                allows(&pair.inbound().inner, &phone),
                newest < 4 && (2..4).contains(&connected)
            );
            let other = ring.member(&ring.other);
            prop_assert_eq!(allows(&pair.outbound().inner, &other), newest < 5 && connected < 5);
        }
        pair.stop();
    }
}

/// What the wire of the two devices carries, and a mark that all before it was handled.
enum Carried {
    ToHost(Vec<u8>),
    ToPhone(Vec<u8>),
    Mark(mpsc::Sender<()>),
    End,
}

struct EndCarrier(mpsc::Sender<Carried>);

impl Drop for EndCarrier {
    fn drop(&mut self) {
        let _ = self.0.send(Carried::End);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Bug: when a phone opened two sessions to a computer at once, an older request could go out
    /// after a newer one. The computer kept the one session and the phone the other, and
    /// everything the phone asked was never answered. However the opens overlap, the session that
    /// the phone ends up with is one that the computer has.
    #[test]
    fn overlapping_opens_end_with_one_session_that_both_sides_have(
        begin in Just(vec![0usize, 1, 2]).prop_shuffle(),
        go_on in Just(vec![0usize, 1, 2]).prop_shuffle(),
        many in 2usize..=3,
    ) {
        let ring = ring();
        let (wire, carried) = mpsc::channel::<Carried>();
        let (to_host, to_phone) = (Mutex::new(wire.clone()), Mutex::new(wire.clone()));
        let gone = |_| RingError::Closed(CloseReason::Local);
        let phone_side = ring.connector(&ring.phone, 3, Box::new(move |_, sent| {
            lk(&to_host).send(Carried::ToHost(sent.to_vec())).map_err(gone)
        }));
        let host_side = ring.connector(&ring.me, 3, Box::new(move |_, sent| {
            lk(&to_phone).send(Carried::ToPhone(sent.to_vec())).map_err(gone)
        }));
        let (accepted, accept) = acceptor();
        let host = Sessions::new(config(&ring.me), Some(accept));
        host.attach(&host_side);
        let mut cfg = config(&ring.phone);
        cfg.open_timeout = Duration::from_secs(2);
        let phone = Sessions::new(cfg, None);
        phone.attach(&phone_side);

        // Every open says which step it reached, and waits there for its turn.
        let (arrive, arrived) = mpsc::channel::<()>();
        let arrive = Mutex::new(arrive);
        let (turns, gates): (Vec<_>, Vec<_>) = (0..many)
            .map(|_| mpsc::channel::<()>())
            .map(|(turn, gate)| (turn, Mutex::new(gate)))
            .unzip();
        *lk(&phone.inner.open_step) = Some(Arc::new(move |_| {
            let name = std::thread::current().name().and_then(|n| n.parse::<usize>().ok());
            let _ = lk(&arrive).send(());
            let _ = lk(&gates[name.expect("an opener")]).recv_timeout(Duration::from_secs(5));
        }));
        let within = Duration::from_secs(5);
        let kept: Vec<SessionStream> = std::thread::scope(|scope| {
            let (h, p) = (host.clone(), phone.clone());
            scope.spawn(move || {
                while let Ok(next) = carried.recv() {
                    match next {
                        Carried::ToHost(sent) => h.envelope(ring.phone.sign_key(), &sent),
                        Carried::ToPhone(sent) => p.envelope(ring.me.sign_key(), &sent),
                        Carried::Mark(seen) => {
                            let _ = seen.send(());
                        }
                        Carried::End => return,
                    }
                }
            });
            // However this ends, the carrier ends with it.
            let _end = EndCarrier(wire.clone());
            let mut opens: Vec<_> = (0..many)
                .map(|n| {
                    let phone = phone.clone();
                    let open = std::thread::Builder::new()
                        .name(n.to_string())
                        .spawn_scoped(scope, move || phone.open(&ring.me.sign_key()));
                    arrived.recv_timeout(within).expect("the open began");
                    Some(open.expect("a thread"))
                })
                .collect();
            for n in begin.iter().filter(|n| **n < many) {
                turns[*n].send(()).expect("its turn");
                arrived.recv_timeout(within).expect("its request is due");
            }
            let ends = go_on.iter().filter(|n| **n < many).filter_map(|n| {
                turns[*n].send(()).expect("its turn");
                // A second try, after no answer came, passes every step.
                for _ in 0..8 {
                    let _ = turns[*n].send(());
                }
                opens[*n].take().expect("once").join().expect("no panic").ok()
            });
            let mut kept: Vec<_> = ends.collect();
            kept.retain(SessionStream::is_open);
            for stream in &mut kept {
                let _ = stream.write(b"typed");
            }
            let (seen, all) = mpsc::channel();
            let _ = wire.send(Carried::Mark(seen));
            let _ = all.recv_timeout(within);
            kept
        });
        prop_assert_eq!(kept.len(), 1, "the phone keeps one session");
        let has = lk(&accepted)
            .iter()
            .any(|s| s.sid() == kept[0].sid() && s.is_open() && !lk(&s.s.rx).queue.is_empty());
        prop_assert!(has, "the computer does not have the phone's session");
        host.stop();
        phone.stop();
    }

    /// Bug: a computer that answers sessions and opens its own could take one session id in both
    /// directions at once, and what arrived on it went to the wrong one. And an open that was
    /// under way when everything stopped still sent its request. Each id has one direction, and
    /// nothing is recorded or sent after the stop.
    #[test]
    fn a_session_id_has_one_direction_and_none_after_a_stop(
        theirs in 0u8..2,
        ours in 0u8..2,
        stopped in prop::bool::weighted(0.3),
    ) {
        let ring = ring();
        let connector = ring.connector(&ring.me, 3, Box::new(|_, _| Ok(())));
        let (_, accept) = acceptor();
        let pair = SessionPair::new(config(&ring.me), accept, config(&ring.me));
        pair.attach(&connector);
        let start = |from: &DeviceKeys, to: &DeviceKeys, id: u8| {
            let key = kem::KemKey::generate().expect("randomness");
            let to = ring.member(to);
            Initiator::start_with(from, ring.id(), &to, 5, [id; 16], key, None).expect("start")
        };
        let (_, hello) = start(&ring.other, &ring.me, theirs);
        let (init, _) = start(&ring.me, &ring.other, ours);
        // Both have looked before either records, if nothing keeps them apart.
        let looked = Arc::new(AtomicUsize::new(0));
        for side in [pair.inbound(), pair.outbound()] {
            let looked = looked.clone();
            *lk(&side.inner.after_sibling_check) = Some(Box::new(move |_| {
                looked.fetch_add(1, Ordering::SeqCst);
                let until = Instant::now() + Duration::from_millis(10);
                while looked.load(Ordering::SeqCst) < 2 && Instant::now() < until {
                    std::thread::yield_now();
                }
            }));
        }
        if stopped {
            pair.stop();
        }
        let other = ring.other.sign_key();
        let pending = Pending {
            init,
            member: ring.member(&ring.other),
            until: Instant::now() + HOUR,
            done: None,
        };
        let sent = AtomicUsize::new(0);
        let taken = std::thread::scope(|scope| {
            scope.spawn(|| pair.envelope(other, &hello));
            let send = || sent.fetch_add(1, Ordering::SeqCst);
            pair.outbound().inner.reserve(&other, pending, send).taken()
        });
        let holds = |side: &Sessions, id: u8| side.inner.holds(&other, &[id; 16]);
        let (inbound, outbound) = (holds(pair.inbound(), theirs), holds(pair.outbound(), ours));
        prop_assert_eq!(taken, outbound);
        prop_assert_eq!(sent.load(Ordering::SeqCst), usize::from(taken));
        match (stopped, theirs == ours) {
            (true, _) => prop_assert!(!inbound && !outbound, "after the stop"),
            (false, true) => prop_assert!(inbound != outbound, "one id, two directions"),
            (false, false) => prop_assert!(inbound && outbound),
        }
        pair.stop();
    }
}

proptest! {
    /// Bug: one device of the Ring could keep a computer busy with first messages, each of which
    /// costs it a key agreement. It gets a bounded number of answers in any minute, a device
    /// that stays below that gets every one, and nobody pays for another.
    #[test]
    fn each_device_gets_a_bounded_number_of_answers_a_minute(
        steps in prop::collection::vec((0usize..3, prop_oneof![9 => 0u64..900, 1 => 0u64..70_000]), 1..220),
        busy in 0usize..3,
    ) {
        let ring = ring();
        let keys = [&ring.phone, &ring.other, &ring.me].map(|k| k.sign_key());
        let start = Instant::now();
        let (mut hellos, mut at) = (Hellos::default(), 0);
        let mut answered: [Vec<u64>; 3] = Default::default();
        for (who, later) in steps {
            at += later;
            // Most of them are from one device.
            let who = if who == 0 { (busy + 1) % 3 } else { busy };
            let window = HELLO_WINDOW.as_millis() as u64;
            let recent = answered[who].iter().filter(|t| at - **t < window).count();
            let yes = hellos.spend(keys[who], start + Duration::from_millis(at));
            prop_assert_eq!(yes, recent < HELLO_BUDGET, "{} answers in the last minute", recent);
            if yes {
                answered[who].push(at);
            }
        }
    }
}

/// Writes down what it is told.
#[derive(Default)]
struct Told(Mutex<Vec<&'static str>>);

impl ConnectorEvents for Told {
    fn state(&self, _: &LinkState) {
        lk(&self.0).push("state");
    }
    fn roster(&self, _: &RosterChain) {
        lk(&self.0).push("roster");
    }
    fn presence(&self, _: SignKey, _: &MemberPresence) {
        lk(&self.0).push("presence");
    }
    fn removed(&self) {
        lk(&self.0).push("removed");
    }
    fn envelope(&self, _: SignKey, _: Vec<u8>) {
        lk(&self.0).push("envelope");
    }
    fn error(&self, _: &ErrorCode, _: Option<SignKey>) {
        lk(&self.0).push("error");
    }
    fn quota(&self, _: &str, _: Option<SignKey>) {
        lk(&self.0).push("quota");
    }
    fn accepted(&self) {
        lk(&self.0).push("accepted");
    }
    fn entitlement(&self, _: Option<&str>) {
        lk(&self.0).push("entitlement");
    }
}

proptest! {
    /// Bug: the sessions between the Relay's connection and the app swallowed "this device was
    /// removed", so a removed device never said so and never checked its removal. Everything the
    /// connection reports goes on, once and in its order, whichever sessions are in between.
    #[test]
    fn everything_the_connection_reports_is_passed_on(
        events in prop::collection::vec(prop::sample::select(vec![
            "state", "roster", "presence", "removed", "envelope", "error", "quota", "accepted",
            "entitlement",
        ]), 1..20),
        both in any::<bool>(),
    ) {
        let ring = ring();
        let told = Arc::new(Told::default());
        let next: Option<Arc<dyn ConnectorEvents>> = Some(told.clone());
        let through: Box<dyn ConnectorEvents> = if both {
            let pair = SessionPair::new(config(&ring.me), acceptor().1, config(&ring.me));
            Box::new(SessionPairEvents { pair, next })
        } else {
            let sessions = Sessions::new(config(&ring.me), None);
            Box::new(SessionEvents { sessions, next })
        };
        let peer = ring.phone.sign_key();
        for event in &events {
            match *event {
                "state" => through.state(&LinkState::Connected { limited: false }),
                "roster" => through.roster(&ring.chain),
                "presence" => through.presence(peer, &MemberPresence::NeverConnected),
                "removed" => through.removed(),
                "envelope" => through.envelope(peer, vec![0; 40]),
                "error" => through.error(&ErrorCode::Offline, Some(peer)),
                "quota" => through.quota(URL, None),
                "accepted" => through.accepted(),
                _ => through.entitlement(None),
            }
        }
        prop_assert_eq!(&*lk(&told.0), &events);
    }
}
