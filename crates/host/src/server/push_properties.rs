//! Properties of the notifications to a phone that fixed bugs left behind.

use super::*;
use ottiri_protocol::ring::testing;
use proptest::prelude::*;

const WINDOW: u64 = 30_000;

#[derive(Debug, Clone, Copy)]
enum Step {
    /// An agent has something to say, about one of a few sessions.
    Event(u8),
    /// The notification is sent, or dropped just before.
    Ends { sent: bool },
    /// The worker looks after so many milliseconds.
    Later(u64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => (0u8..4).prop_map(Step::Event),
        3 => any::<bool>().prop_map(|sent| Step::Ends { sent }),
        3 => (0..WINDOW * 3 / 2).prop_map(Step::Later),
        1 => Just(Step::Later(WINDOW)),
    ]
}

proptest! {
    /// Bug: a notification that was dropped just before it was sent began the quiet time too, and
    /// the next one came late or not at all. Only one that was sent does; until then the next goes
    /// at once, and what is kept in the quiet time goes at its end, the newest first.
    #[test]
    fn only_a_sent_notification_makes_the_next_one_wait(
        steps in prop::collection::vec(step(), 1..50),
    ) {
        let mut d = Debounce::new(Duration::from_millis(WINDOW));
        let start = Instant::now();
        let (mut at, mut number) = (0, 0u32);
        // The attempt under way, when one was sent, and what is kept, newest last.
        let (mut attempt, mut sent_at): (Option<u64>, Option<u64>) = (None, None);
        let mut kept: Vec<(u8, u32)> = Vec::new();
        let mut attempts = 0;
        for step in steps {
            let now = |at: u64| start + Duration::from_millis(at);
            let quiet = |at: u64| sent_at.is_some_and(|s| at < s + WINDOW);
            match step {
                Step::Event(session) => {
                    number += 1;
                    attempts += 1;
                    let e = (session, number);
                    let goes = attempt.is_none() && kept.is_empty() && !quiet(at);
                    let went = d.offer(now(at), e, |a, b| a.0 == b.0, attempts);
                    prop_assert_eq!(went, goes.then_some(e));
                    if goes {
                        attempt = Some(attempts);
                    } else {
                        kept.retain(|k| k.0 != session);
                        kept.push(e);
                    }
                }
                Step::Ends { sent } => {
                    let Some(id) = attempt.take() else { continue };
                    if sent {
                        d.sent(now(at));
                        sent_at = Some(at);
                    }
                    prop_assert!(!d.done(id + 1000), "another attempt frees it");
                    prop_assert!(d.done(id));
                }
                Step::Later(ms) => {
                    at += ms;
                    attempts += 1;
                    let goes = attempt.is_none() && !quiet(at);
                    let mut want = if goes { std::mem::take(&mut kept) } else { Vec::new() };
                    want.reverse();
                    if !want.is_empty() {
                        attempt = Some(attempts);
                    }
                    prop_assert_eq!(d.take(now(at), attempts), want);
                }
            }
        }
    }

    /// Bug: the phone told of every message of an agent that the person was typing to on a
    /// computer. A session is attended while a window says so, and not a moment longer: not after
    /// the window names others, its connection closes, or it says nothing any more.
    #[test]
    fn a_session_is_attended_only_while_a_window_says_so(
        steps in prop::collection::vec(
            (0u64..3, 0u128..2, prop::collection::btree_set(0u128..4, 0..3), 0u64..200_000,
             0u64..90_000, any::<bool>()),
            1..30,
        ),
    ) {
        let id = Uuid::from_u128;
        let start = Instant::now();
        let mut a = Attendance::default();
        let mut says: HashMap<(u64, u128), (u64, std::collections::BTreeSet<u128>)> = HashMap::new();
        let mut at = 0;
        for (conn, window, names, ttl, later, closes) in steps {
            let now = start + Duration::from_millis(at);
            if closes {
                a.drop_conn(conn);
                says.retain(|k, _| k.0 != conn);
            } else {
                let list: Vec<Uuid> = names.iter().copied().map(id).collect();
                a.set(now, conn, id(100 + window), &list, ttl);
                says.insert((conn, window), (at + ttl.min(ATTENDED_MAX_TTL_MS), names));
            }
            at += later;
            let now = start + Duration::from_millis(at);
            for session in 0..4 {
                let attended = says.values().any(|(until, set)| at < *until && set.contains(&session));
                prop_assert_eq!(a.is_attended(now, &id(session)), attended);
                prop_assert_eq!(!a.attendants(now, &id(session)).is_empty(), attended);
            }
        }
    }
}

/// Bug: an app that does not know requests for access was sent one after an update of the Host or
/// the app, or lost what it had turned on when an older app only said hello. What the phone is told
/// is what its last registration asked for and that app can read, also after a restart.
#[test]
fn a_phone_is_told_what_its_app_registered_for_and_can_read() {
    let keys = DeviceKeys::from_seeds(&[10; 32], &[11; 32]);
    let me = Member::new("m", Role::Mobile, keys.sign_key(), keys.noise_key(), 2);
    let seeds = |s: u8| DeviceKeys::from_seeds(&[s; 32], &[s + 1; 32]);
    let first = testing::computer("wss://r.example", 1, &seeds(1), &seeds(101));
    let second = testing::enroll(&first, &seeds(1), 2, &[("m", Role::Mobile, &keys)]);
    let ring = RosterChain::from_chain(vec![first, second]).unwrap();
    let seal = DeviceKeys::from_seeds(&[200; 32], &[201; 32])
        .noise_key()
        .to_b64();
    proptest!(ProptestConfig::with_cases(32), |(
        // What the app asks for, whether it knows requests for access, and whether the Host
        // starts again after it.
        registers in prop::collection::vec((any::<[bool; 3]>(), any::<bool>(), any::<bool>()), 1..6),
    )| {
        let dir = tempfile::tempdir().unwrap();
        let cfg = || PushConfig {
            window: Duration::from_secs(10),
            timeout: Duration::from_secs(10),
            retry: Duration::from_secs(10),
            hold: Duration::from_secs(10),
            hooks: PushHooks::default(),
        };
        let mut push = Push::new(dir.path().join("ring"), cfg());
        push.on_head(1, &ring);
        for ([needs_you, finished, asks_access], reads, restarts) in registers {
            let asked = PushTriggers { needs_you, finished, asks_access };
            push.register(Some(&me), "opb1.k.AAAA", &seal, asked, Reads { asks_access: reads, ..Default::default() }).unwrap();
            if restarts {
                push = Push::new(dir.path().join("ring"), cfg());
                push.on_head(1, &ring);
            }
            let told = lock(&push.inner).file.mobiles[&me.sign_key].triggers;
            prop_assert_eq!(wants(&told, &What::Notice(Uuid::nil(), NoticeKind::Question)), needs_you);
            prop_assert_eq!(wants(&told, &What::Notice(Uuid::nil(), NoticeKind::Finished)), finished);
            prop_assert_eq!(wants(&told, &What::Notice(Uuid::nil(), NoticeKind::Access)), asks_access && reads);
        }
    });
}

#[derive(Debug, Clone, Copy)]
enum Told {
    Asks(u8),
    Seen(u8),
    /// A person is at a Desktop, or not any more.
    Person(bool),
    /// Everything that waits goes to the phone.
    Sent,
    Restart,
}

/// Bug: a question that waited for a person at the Desktop was lost when the Host started again. One
/// that came while a person was there waits exactly once until it is sent, whatever else happens.
#[test]
fn an_open_question_waits_once_until_it_is_sent() {
    let keys = DeviceKeys::from_seeds(&[10; 32], &[11; 32]);
    let me = Member::new("m", Role::Mobile, keys.sign_key(), keys.noise_key(), 2);
    let seeds = |s: u8| DeviceKeys::from_seeds(&[s; 32], &[s + 1; 32]);
    let first = testing::computer("wss://r.example", 1, &seeds(1), &seeds(101));
    let second = testing::enroll(&first, &seeds(1), 2, &[("m", Role::Mobile, &keys)]);
    let ring = RosterChain::from_chain(vec![first, second]).unwrap();
    let seal = DeviceKeys::from_seeds(&[200; 32], &[201; 32])
        .noise_key()
        .to_b64();
    let id = |n: u8| Uuid::from_u128(u128::from(n) + 1);
    let step = prop_oneof![
        3 => (0u8..4).prop_map(Told::Asks),
        1 => (0u8..4).prop_map(Told::Seen),
        1 => any::<bool>().prop_map(Told::Person),
        1 => Just(Told::Sent),
        2 => Just(Told::Restart),
    ];
    proptest!(ProptestConfig::with_cases(64), |(steps in prop::collection::vec(step, 1..20))| {
        let dir = tempfile::tempdir().unwrap();
        let start = || {
            let cfg = PushConfig {
                window: Duration::from_secs(10),
                timeout: Duration::from_secs(10),
                retry: Duration::from_secs(10),
                hold: Duration::from_secs(10),
                hooks: PushHooks::default(),
            };
            let push = Push::new(dir.path().join("ring"), cfg);
            push.on_head(1, &ring);
            push
        };
        let notice = |n: u8| -> Notice {
            serde_json::from_value(serde_json::json!({"id": id(n), "kind": "question", "at": 1})).unwrap()
        };
        let mut push = start();
        let all = PushTriggers { needs_you: true, finished: true, asks_access: true };
        push.register(Some(&me), "opb1.k.AAAA", &seal, all, Reads::default()).unwrap();
        // The open questions, one in each session, and whether it waits. Is a person there?
        let (mut open, mut person) = (std::collections::BTreeMap::new(), false);
        for step in steps {
            match step {
                Told::Asks(n) => {
                    open.entry(n).or_insert(person);
                    push.notices(id(n), 1, &[notice(n)]);
                    let asked = lock(&push.inner).queue.pop_front();
                    asked.into_iter().for_each(|ev| push.inner.offer(ev, false));
                }
                Told::Seen(n) => {
                    if open.remove(&n).is_some() {
                        push.notices(id(n), 1, &[]);
                        let mut st = lock(&push.inner);
                        st.queue.clear();
                        st.held.retain(|(_, ev)| ev.terminal != id(n));
                    }
                }
                Told::Person(there) => {
                    person = there;
                    let ttl = if there { 30_000 } else { 0 };
                    push.attend(1, crate::server::role::Role::Desktop, id(100), &[id(9)], ttl);
                }
                Told::Sent => {
                    lock(&push.inner).held.clear();
                    open.values_mut().for_each(|waits| *waits = false);
                }
                Told::Restart => {
                    push.inner.save().unwrap();
                    push = start();
                    person = false;
                    for n in open.keys() {
                        push.restored(id(*n), 1, &[notice(*n)]);
                    }
                }
            }
            let st = lock(&push.inner);
            for (n, waits) in &open {
                let held = st.held.iter().filter(|(_, ev)| ev.terminal == id(*n)).count();
                prop_assert_eq!(held, usize::from(*waits));
            }
        }
    });
}
