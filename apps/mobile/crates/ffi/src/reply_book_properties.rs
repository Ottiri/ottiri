//! Every reply gets one outcome, the right one, whatever order the news about it comes in.

use super::*;
use proptest::prelude::*;
use std::sync::OnceLock;

struct Quiet;
impl ReplyListener for Quiet {
    fn on_progress(&self, _: ReplyProgress) -> Result<(), FfiError> {
        Ok(())
    }
}

fn hosts() -> &'static [SignKey; 2] {
    static K: OnceLock<[SignKey; 2]> = OnceLock::new();
    K.get_or_init(|| {
        [0, 1].map(|_| {
            ottiri_protocol::ring::DeviceKeys::generate()
                .unwrap()
                .sign_key()
        })
    })
}

fn state() -> impl Strategy<Value = ReplyState> {
    prop_oneof![
        4 => Just(ReplyState::Queued),
        4 => Just(ReplyState::Typing),
        1 => Just(ReplyState::Sent),
        1 => Just(ReplyState::Unconfirmed),
        1 => Just(ReplyState::Unknown),
        1 => prop::sample::select(vec![ReturnReason::NeedsYou, ReturnReason::Expired, ReturnReason::Cancelled, ReturnReason::Stuck])
            .prop_map(|reason| ReplyState::Returned { reason }),
    ]
}

#[derive(Debug, Clone)]
enum Step {
    /// A reply goes out; `stale`: its send began before the last Forget.
    Send {
        host: usize,
        stale: bool,
    },
    Admitted(usize, ReplyState),
    Event(usize, ReplyState),
    /// A question about it goes out, and its answer comes at `Answered`.
    Ask(usize),
    Answered(usize, ReplyState, bool),
    Late,
    Forget,
    Removed(usize),
    Attach,
    Dispose,
}

fn step() -> impl Strategy<Value = Step> {
    let r = 0..3usize;
    prop_oneof![
        5 => (0..2usize, prop::bool::weighted(0.2)).prop_map(|(host, stale)| Step::Send { host, stale }),
        5 => (r.clone(), state()).prop_map(|(r, s)| Step::Admitted(r, s)),
        6 => (r.clone(), state()).prop_map(|(r, s)| Step::Event(r, s)),
        4 => r.clone().prop_map(Step::Ask),
        4 => (r, state(), any::<bool>()).prop_map(|(r, s, c)| Step::Answered(r, s, c)),
        1 => Just(Step::Late),
        1 => Just(Step::Forget),
        1 => (0..2usize).prop_map(Step::Removed),
        1 => Just(Step::Attach),
        1 => Just(Step::Dispose),
    ]
}

/// A reply as it should be.
struct Reply {
    host: usize,
    lease: u64,
    waiting: Waiting,
    /// The newest state an event or a good answer gave.
    last: Option<ReplyState>,
    events: u64,
    asked: Option<(u64, u64)>,
    end: Option<Outcome>,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    // Bug: an answer that was older than an event put a reply back to "waiting", or ended it
    // twice; a reply waited for ever when its computer or the app had gone; and one sent
    // before a Forget came back after it.
    #[test]
    fn a_reply_ends_once_with_its_newest_state(steps in prop::collection::vec(step(), 1..40)) {
        let book = ReplyBook::new(Duration::from_secs(3600));
        let mut all: Vec<Reply> = vec![];
        let (mut lease, mut disposed, mut before_forget) = (1u64, 0u64, None);
        let terminal = Uuid::from_u128(1);
        let name = |i: usize| Uuid::from_u128(100 + i as u128);
        for s in steps {
            // "The n-th from the end".
            let at = |n: usize| all.len().checked_sub(n + 1);
            match s {
                Step::Send { host, stale } => {
                    let fence = if stale { before_forget.unwrap_or(book.fence()) } else { book.fence() };
                    let ok = fence == book.fence() && disposed < lease;
                    let r = book.register(hosts()[host], terminal, name(all.len()), 1, lease, fence, Arc::new(Quiet));
                    prop_assert_eq!(r.is_ok(), ok);
                    if let Ok(waiting) = r {
                        all.push(Reply { host, lease, waiting, last: None, events: 0, asked: None, end: None });
                    }
                }
                Step::Admitted(n, s) => if let Some(i) = at(n) {
                    book.admit(&(hosts()[all[i].host], terminal, name(i)), s.clone());
                    let r = &mut all[i];
                    // The answer is older than every event.
                    let now = r.last.clone().unwrap_or(s);
                    if r.end.is_none() { r.end = final_outcome(&now); }
                },
                Step::Event(n, s) => if let Some(i) = at(n) {
                    book.state(hosts()[all[i].host], terminal, name(i), s.clone());
                    let r = &mut all[i];
                    if r.end.is_none() {
                        r.events += 1;
                        r.end = final_outcome(&s);
                        r.last = Some(s);
                    }
                },
                Step::Ask(n) => if let Some(i) = at(n) {
                    let rev = book.revision(hosts()[all[i].host], terminal, name(i));
                    prop_assert_eq!(rev.is_some(), all[i].end.is_none());
                    let events = all[i].events;
                    all[i].asked = rev.map(|rev| (rev, events));
                },
                Step::Answered(n, s, cancel) => if let Some(i) = at(n) {
                    if let Some((rev, events)) = all[i].asked.take() {
                        let from = if cancel { Answer::Cancel } else { Answer::Status };
                        book.answer(hosts()[all[i].host], terminal, name(i), s.clone(), rev, from);
                        let r = &mut all[i];
                        if r.end.is_none() {
                            r.end = final_outcome(&s);
                            // News only if nothing happened since the question.
                            if !cancel && events == r.events { r.last = Some(s); }
                        }
                    }
                },
                Step::Late => {
                    book.sweep(Instant::now() + Duration::from_secs(1));
                    prop_assert_eq!(book.len(), all.iter().filter(|r| r.end.is_none()).count());
                    book.sweep(Instant::now() + Duration::from_secs(3601));
                    for r in &mut all {
                        r.end.get_or_insert(Err(FfiError::Indeterminate { reason: "timeout".into() }));
                    }
                }
                Step::Forget => {
                    before_forget = Some(book.fence());
                    book.fail_all();
                    for r in &mut all { r.end.get_or_insert(Err(ended())); }
                }
                Step::Removed(h) => {
                    book.fail_host(hosts()[h]);
                    for r in all.iter_mut().filter(|r| r.host == h) { r.end.get_or_insert(Err(ended())); }
                }
                Step::Attach => {
                    lease += 1;
                    book.attach(lease);
                    for r in &mut all { r.end.get_or_insert(Err(ended())); }
                }
                Step::Dispose => {
                    disposed = lease;
                    book.dispose(lease);
                    for r in all.iter_mut().filter(|r| r.lease == lease) { r.end.get_or_insert(Err(ended())); }
                }
            }
            prop_assert_eq!(book.len(), all.iter().filter(|r| r.end.is_none()).count());
            for (i, r) in all.iter().enumerate().filter(|(_, r)| r.end.is_none()) {
                let st = lk(&book.st);
                prop_assert_eq!(&st.entries[&(hosts()[r.host], terminal, name(i))].last, &r.last);
            }
        }
        for r in &mut all {
            let got = r.waiting.rx.as_mut().unwrap().try_recv();
            match (&r.end, got) {
                (None, Ok(None)) => {}
                (Some(want), Ok(Some(got))) => prop_assert_eq!(want, &got),
                (want, got) => prop_assert!(false, "{want:?} expected, {got:?} told"),
            }
        }
        // Nobody waits any more: nothing stays behind.
        drop(all);
        prop_assert_eq!(book.len(), 0);
    }

    // Bug: after a reconnection the computer refused the question about many replies, or was
    // asked about ones that had just been sent on the new connection.
    #[test]
    fn a_new_connection_asks_once_about_every_earlier_reply(sent in prop::collection::vec((0..2usize, 0..2u8, 1..3u64), 0..200)) {
        let book = ReplyBook::new(Duration::from_secs(3600));
        let mut waiting = vec![];
        let mut want = vec![];
        for (i, (host, terminal, token)) in sent.iter().enumerate() {
            let (t, r) = (Uuid::from_u128(u128::from(*terminal)), Uuid::from_u128(100 + i as u128));
            waiting.push(book.register(hosts()[*host], t, r, *token, 1, 0, Arc::new(Quiet)).unwrap());
            if *host == 0 && *token != 2 { want.push((t, r)); }
        }
        let asked = book.queries(hosts()[0], 2);
        prop_assert!(asked.iter().all(|(_, r)| !r.is_empty() && r.len() <= SUBMIT_STATUS_MAX));
        let mut got: Vec<_> = asked.iter().flat_map(|(t, r)| r.iter().map(|(r, _)| (*t, *r))).collect();
        got.sort();
        want.sort();
        prop_assert_eq!(got, want);
    }
}
