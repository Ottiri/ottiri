//! The replies this phone sent that the Host still holds: a Chat View
//! reply the agent cannot take yet waits in the Terminal's reply queue on the Host, and its
//! final state comes later, as `term.submit-state` or in the answer to `term.submit-status`.
//!
//! - **Keyed by (Host, Terminal, reply id).** The reply id is the app's own
//!   ([`crate::new_reply_id`]), one per delivery attempt: a retry is a new id, so the Daemon's
//!   dedup never answers an old attempt's outcome for it.
//! - **Survives reconnects.** A Host session that ends does not end a waiting reply: each new
//!   Ready session asks `term.submit-status` for the replies of that Host that went out on an
//!   earlier session.
//! - **Events win over answers.** Each reply has a revision that every applied event bumps.
//!   A status or cancel answer (a snapshot taken before the Daemon queued its answer) is
//!   applied only when no event of that reply was applied since its request went out, and a
//!   cancel answer only when it is final. A final state always wins and ends the reply, so
//!   nothing overwrites it.
//! - **Progress before the outcome.** While a reply waits, its [`ReplyProgress`] goes to its
//!   listener, in order, from one thread per book. Nothing is reported before the admission
//!   answer was taken; then the newest state is. Progress a listener has not taken yet is
//!   coalesced (at most the last two, so a requeue still shows), and dropped when the reply
//!   ended.
//! - **Bounded.** A reply with no final state [`Config::reply_book_wait`] after it was sent
//!   (the Daemon's own wait bound is 30 minutes; measured on the monotonic clock, by a thread
//!   of its own, whatever the listeners do) is [`FfiError::Indeterminate`] `timeout`.
//! - **Scoped.** Forget and a removed phone fail every waiter (`ended`) and fence the book: a
//!   send that started before cannot enter after. A removed Host fails its own waiters. Each
//!   waiter belongs to the app attachment (lease) that sent it: a newer attachment fails the
//!   older one's, a disposed one fails only its own and takes no more. The phone never sends
//!   a reply again by itself.
//!
//! [`Config::reply_book_wait`]: crate::ring::Config::reply_book_wait

use crate::channel::Channel;
use crate::error::FfiError;
use crate::ring::lk;
use crate::{ReplyListener, ReplyProgress};
use futures_channel::oneshot;
use ottiri_protocol::msg::{
    ClientMsg, ReplyState, ReplyStatusEntry, ReturnReason, SUBMIT_STATUS_MAX,
};
use ottiri_protocol::ring::SignKey;
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long an admitted reply may wait for its outcome ([`crate::ring::Config::reply_book_wait`]):
/// the Daemon returns a reply after 30 minutes (`expired`), so one with no outcome 5 minutes
/// after that is lost to this phone.
pub(crate) const BOOK_WAIT: Duration = Duration::from_secs(35 * 60);
/// How long a status query waits for the Daemon.
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the book's expiry thread looks for replies past their bound.
const SWEEP_EVERY: Duration = Duration::from_millis(500);
/// Progress a listener has not taken yet, at most (the newest).
const UNSENT_MAX: usize = 2;

type Key = (SignKey, Uuid, Uuid);
type Outcome = Result<(), FfiError>;

struct Entry {
    /// The Host session (channel token) the `term.submit` went out on.
    token: u64,
    /// The app attachment that sent it.
    lease: u64,
    /// The admission answer was taken: progress may be reported.
    admitted: bool,
    /// The newest non-final state seen.
    last: Option<ReplyState>,
    /// Bumped by every event applied to it.
    rev: u64,
    progress: Arc<dyn ReplyListener>,
    /// Progress for the listener not taken by the progress thread yet.
    unsent: Vec<ReplyProgress>,
    done: Option<oneshot::Sender<Outcome>>,
    deadline: Instant,
}

struct BookSt {
    entries: HashMap<Key, Entry>,
    /// The thread that reports progress (started with the first reply): the replies whose
    /// `unsent` it has to take.
    jobs: Option<mpsc::Sender<Key>>,
    /// The expiry thread runs (started with the first reply).
    sweeping: bool,
    /// Bumped by [`ReplyBook::fail_all`]: a send that read an older one does not enter.
    fence: u64,
    /// The current app attachment.
    lease: u64,
    /// The newest disposed attachment.
    disposed: u64,
}

/// The Core's replies waiting for an outcome.
pub(crate) struct ReplyBook {
    st: Mutex<BookSt>,
    wait: Duration,
    me: Weak<ReplyBook>,
}

/// A reply in the book, for the future of `send_reply`: dropping it takes the reply out.
pub(crate) struct Waiting {
    book: Weak<ReplyBook>,
    key: Key,
    rx: Option<oneshot::Receiver<Outcome>>,
}

impl Waiting {
    /// The admission answer: `state` is where the reply is now. Then waits for the outcome
    /// (the reply book's; see the module docs).
    pub(crate) async fn admitted(mut self, state: ReplyState) -> Outcome {
        if let Some(b) = self.book.upgrade() {
            b.admit(&self.key, state);
        }
        let rx = self.rx.take().expect("one wait");
        rx.await.unwrap_or_else(|_| Err(ended()))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(b) = self.book.upgrade() {
            lk(&b.st).entries.remove(&self.key);
        }
    }
}

fn ended() -> FfiError {
    FfiError::Indeterminate {
        reason: "ended".into(),
    }
}

/// The `ReplyRefused` reason of a reply returned with `r`.
pub(crate) fn return_reason(r: ReturnReason) -> &'static str {
    match r {
        ReturnReason::NeedsYou => "needs-you",
        ReturnReason::Ended => "ended",
        ReturnReason::Expired => "expired",
        ReturnReason::NotReady => "not-ready",
        ReturnReason::Cancelled => "cancelled",
        ReturnReason::Stopping => "stopping",
        ReturnReason::Stuck => "stuck",
        _ => "other",
    }
}

/// What a reply's state means for the app: `None` while it still waits (queued, typing).
pub(crate) fn final_outcome(s: &ReplyState) -> Option<Outcome> {
    Some(match s {
        ReplyState::Queued | ReplyState::Typing => return None,
        ReplyState::Sent => Ok(()),
        ReplyState::Unconfirmed => Err(FfiError::Indeterminate {
            reason: "unconfirmed".into(),
        }),
        ReplyState::Unknown => Err(FfiError::Indeterminate {
            reason: "unknown".into(),
        }),
        ReplyState::Returned { reason } => Err(FfiError::ReplyRefused {
            reason: return_reason(*reason).into(),
            returned: true,
        }),
    })
}

fn progress_of(s: &ReplyState) -> Option<ReplyProgress> {
    match s {
        ReplyState::Queued => Some(ReplyProgress::Queued),
        ReplyState::Typing => Some(ReplyProgress::Typing),
        _ => None,
    }
}

/// Where an answer to a request about a reply comes from (see the module docs).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    Status,
    Cancel,
}

impl ReplyBook {
    pub(crate) fn new(wait: Duration) -> Arc<ReplyBook> {
        Arc::new_cyclic(|me| ReplyBook {
            st: Mutex::new(BookSt {
                entries: HashMap::new(),
                jobs: None,
                sweeping: false,
                fence: 0,
                // The Core's first attachment.
                lease: 1,
                disposed: 0,
            }),
            wait,
            me: me.clone(),
        })
    }

    /// The fence a send reads before it starts (see [`ReplyBook::register`]).
    pub(crate) fn fence(&self) -> u64 {
        lk(&self.st).fence
    }

    /// Puts reply `reply` to Terminal `terminal` of Host `host`, about to go out on the
    /// session whose channel token is `token`, for app attachment `lease`, into the book.
    /// Before the `term.submit` is sent, so no state of it is missed. Refused (`ended`) when
    /// the book was failed since the send read `fence`, or `lease` is not the current,
    /// undisposed attachment.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register(
        &self,
        host: SignKey,
        terminal: Uuid,
        reply: Uuid,
        token: u64,
        lease: u64,
        fence: u64,
        progress: Arc<dyn ReplyListener>,
    ) -> Result<Waiting, FfiError> {
        let key = (host, terminal, reply);
        let (tx, rx) = oneshot::channel();
        let mut st = lk(&self.st);
        if st.fence != fence || st.lease != lease || st.disposed >= lease {
            return Err(ended());
        }
        if st.entries.contains_key(&key) {
            return Err(FfiError::internal("this reply is on its way already"));
        }
        if st.jobs.is_none() {
            st.jobs = Some(self.start_progress()?);
        }
        if !st.sweeping {
            self.start_expiry()?;
            st.sweeping = true;
        }
        st.entries.insert(
            key,
            Entry {
                token,
                lease,
                admitted: false,
                last: None,
                rev: 0,
                progress,
                unsent: vec![],
                done: Some(tx),
                deadline: Instant::now() + self.wait,
            },
        );
        Ok(Waiting {
            book: self.me.clone(),
            key,
            rx: Some(rx),
        })
    }

    /// The thread that hands progress to the listeners, in order per reply.
    fn start_progress(&self) -> Result<mpsc::Sender<Key>, FfiError> {
        let (tx, rx) = mpsc::channel::<Key>();
        let book = self.me.clone();
        std::thread::Builder::new()
            .name("ottiri-ffi-replies".into())
            .spawn(move || {
                while let Ok(key) = rx.recv() {
                    let Some(b) = book.upgrade() else {
                        return;
                    };
                    let job = {
                        let mut st = lk(&b.st);
                        st.entries
                            .get_mut(&key)
                            .map(|e| (e.progress.clone(), std::mem::take(&mut e.unsent)))
                    };
                    drop(b);
                    // Ended meanwhile: its progress goes with it.
                    let Some((l, ps)) = job else {
                        continue;
                    };
                    for p in ps {
                        // An error (a stale handle after a reload): later calls fail too.
                        let _ = l.on_progress(p);
                    }
                }
            })
            .map_err(FfiError::internal)?;
        Ok(tx)
    }

    /// The thread that ends replies past their bound, whatever the listeners do.
    fn start_expiry(&self) -> Result<(), FfiError> {
        let book = self.me.clone();
        std::thread::Builder::new()
            .name("ottiri-ffi-reply-expiry".into())
            .spawn(move || loop {
                std::thread::sleep(SWEEP_EVERY);
                match book.upgrade() {
                    Some(b) => b.sweep(Instant::now()),
                    None => return,
                }
            })
            .map_err(FfiError::internal)?;
        Ok(())
    }

    /// Ends replies past their bound: `Indeterminate { timeout }`.
    fn sweep(&self, now: Instant) {
        let mut st = lk(&self.st);
        let late: Vec<Key> = st
            .entries
            .iter()
            .filter(|(_, e)| e.deadline <= now && e.done.is_some())
            .map(|(k, _)| *k)
            .collect();
        for k in late {
            Self::finish(
                &mut st,
                &k,
                Err(FfiError::Indeterminate {
                    reason: "timeout".into(),
                }),
            );
        }
    }

    /// Sends `outcome` to the reply's waiter and takes the reply out.
    fn finish(st: &mut BookSt, key: &Key, outcome: Outcome) {
        if let Some(mut e) = st.entries.remove(key) {
            if let Some(tx) = e.done.take() {
                let _ = tx.send(outcome);
            }
        }
    }

    /// Hands `s` to the reply's listener (coalesced: see the module docs).
    fn report(st: &mut BookSt, key: &Key, s: &ReplyState) {
        let Some(p) = progress_of(s) else {
            return;
        };
        let Some(e) = st.entries.get_mut(key) else {
            return;
        };
        let idle = e.unsent.is_empty();
        if e.unsent.last() == Some(&p) {
            return;
        }
        e.unsent.push(p);
        if e.unsent.len() > UNSENT_MAX {
            e.unsent.remove(0);
        }
        if idle {
            if let Some(jobs) = st.jobs.as_ref() {
                let _ = jobs.send(*key);
            }
        }
    }

    /// The admission answer of a reply in the book: its state then, unless a newer one came
    /// first (the events follow the answer on the wire, but the reader gets to them before
    /// the future of `send_reply` runs again).
    fn admit(&self, key: &Key, state: ReplyState) {
        let mut st = lk(&self.st);
        let Some(e) = st.entries.get_mut(key) else {
            return; // Finished already: its outcome waits in the channel.
        };
        e.admitted = true;
        let now = e.last.clone().unwrap_or(state);
        if let Some(o) = final_outcome(&now) {
            Self::finish(&mut st, key, o);
            return;
        }
        Self::report(&mut st, key, &now);
    }

    /// Reply `reply` to Terminal `terminal` of Host `host` is in `state` now: an event
    /// (`term.submit-state`). A reply the book does not hold is ignored.
    pub(crate) fn state(&self, host: SignKey, terminal: Uuid, reply: Uuid, state: ReplyState) {
        let key = (host, terminal, reply);
        let mut st = lk(&self.st);
        let Some(e) = st.entries.get_mut(&key) else {
            return;
        };
        e.rev += 1;
        Self::apply(&mut st, &key, state);
    }

    fn apply(st: &mut BookSt, key: &Key, state: ReplyState) {
        if let Some(o) = final_outcome(&state) {
            Self::finish(st, key, o);
            return;
        }
        let Some(e) = st.entries.get_mut(key) else {
            return;
        };
        e.last = Some(state.clone());
        if e.admitted {
            Self::report(st, key, &state);
        }
    }

    /// The revision of a reply in the book (`None`: not in it), read before a request about
    /// it goes out.
    pub(crate) fn revision(&self, host: SignKey, terminal: Uuid, reply: Uuid) -> Option<u64> {
        lk(&self.st)
            .entries
            .get(&(host, terminal, reply))
            .map(|e| e.rev)
    }

    /// The answer to a status (`from`) or cancel request about a reply, sent when its
    /// revision was `since`: a final state ends it; a non-final one is applied only from a
    /// status answer and only if no event was applied since (see the module docs).
    pub(crate) fn answer(
        &self,
        host: SignKey,
        terminal: Uuid,
        reply: Uuid,
        state: ReplyState,
        since: u64,
        from: Answer,
    ) {
        let key = (host, terminal, reply);
        let mut st = lk(&self.st);
        let Some(e) = st.entries.get(&key) else {
            return;
        };
        if final_outcome(&state).is_none() && (from == Answer::Cancel || e.rev != since) {
            return;
        }
        Self::apply(&mut st, &key, state);
    }

    /// The `term.submit-status` queries for a new Ready session of Host `host` (channel
    /// `token`): every reply of that Host that went out on an earlier session, with its
    /// revision, per Terminal, at most [`SUBMIT_STATUS_MAX`] each.
    fn queries(&self, host: SignKey, token: u64) -> Vec<(Uuid, Vec<(Uuid, u64)>)> {
        let st = lk(&self.st);
        let mut by_terminal: HashMap<Uuid, Vec<(Uuid, u64)>> = HashMap::new();
        for ((h, t, r), e) in &st.entries {
            if *h == host && e.token != token {
                by_terminal.entry(*t).or_default().push((*r, e.rev));
            }
        }
        let mut out = vec![];
        for (t, mut replies) in by_terminal {
            replies.sort();
            for chunk in replies.chunks(SUBMIT_STATUS_MAX) {
                out.push((t, chunk.to_vec()));
            }
        }
        out
    }

    /// A session of Host `host` became Ready on `ch`: ask where its earlier replies are. An
    /// unanswered query changes nothing (the next session asks again).
    pub(crate) fn session_ready(&self, host: SignKey, ch: &Channel) {
        for (terminal, asked) in self.queries(host, ch.token()) {
            let book = self.me.clone();
            let replies = asked.iter().map(|(r, _)| *r).collect();
            let msg = ClientMsg::TermSubmitStatus { terminal, replies };
            let _ = ch.request_then(&msg, STATUS_TIMEOUT, move |r| {
                let Some(book) = book.upgrade() else {
                    return;
                };
                let since = |reply: Uuid| asked.iter().find(|(r, _)| *r == reply).map(|a| a.1);
                match r {
                    Ok(Ok(v)) => {
                        let Ok(entries) = serde_json::from_value::<Vec<ReplyStatusEntry>>(v) else {
                            return;
                        };
                        for e in entries {
                            if let Some(rev) = since(e.reply) {
                                book.answer(host, terminal, e.reply, e.state, rev, Answer::Status);
                            }
                        }
                    }
                    // Refused (this phone may not see the Terminal any more): it will not
                    // learn where they are.
                    Ok(Err(_)) => {
                        for (reply, rev) in &asked {
                            book.answer(
                                host,
                                terminal,
                                *reply,
                                ReplyState::Unknown,
                                *rev,
                                Answer::Status,
                            );
                        }
                    }
                    // Unanswered: the next session asks again.
                    Err(_) => {}
                }
            });
        }
    }

    fn fail_where(st: &mut BookSt, f: impl Fn(&Key, &Entry) -> bool) {
        let keys: Vec<Key> = st
            .entries
            .iter()
            .filter(|(k, e)| f(k, e))
            .map(|(k, _)| *k)
            .collect();
        for k in keys {
            Self::finish(st, &k, Err(ended()));
        }
    }

    /// Every waiter fails (`ended`) and no send that started before enters: Forget, a
    /// removed phone.
    pub(crate) fn fail_all(&self) {
        let mut st = lk(&self.st);
        st.fence += 1;
        Self::fail_where(&mut st, |_, _| true);
    }

    /// Host `host` left the Ring: its waiters fail (`ended`). Called after it is out of the
    /// Core's Hosts, so a send that still finds it there entered before.
    pub(crate) fn fail_host(&self, host: SignKey) {
        let mut st = lk(&self.st);
        Self::fail_where(&mut st, |(h, _, _), _| *h == host);
    }

    /// App attachment `lease` replaced the one before: the older attachments' waiters fail.
    pub(crate) fn attach(&self, lease: u64) {
        let mut st = lk(&self.st);
        st.lease = st.lease.max(lease);
        Self::fail_where(&mut st, |_, e| e.lease < lease);
    }

    /// App attachment `lease` is disposed: its own waiters fail, and it takes no more.
    pub(crate) fn dispose(&self, lease: u64) {
        let mut st = lk(&self.st);
        st.disposed = st.disposed.max(lease);
        Self::fail_where(&mut st, |_, e| e.lease == lease);
    }

    /// Replies in the book (tests).
    #[cfg(test)]
    fn len(&self) -> usize {
        lk(&self.st).entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Seen(Mutex<Vec<ReplyProgress>>);
    impl ReplyListener for Seen {
        fn on_progress(&self, p: ReplyProgress) -> Result<(), FfiError> {
            lk(&self.0).push(p);
            Ok(())
        }
    }

    fn new_key() -> SignKey {
        ottiri_protocol::ring::DeviceKeys::generate()
            .unwrap()
            .sign_key()
    }

    fn host() -> SignKey {
        static KEY: std::sync::OnceLock<SignKey> = std::sync::OnceLock::new();
        *KEY.get_or_init(new_key)
    }

    fn id(n: u8) -> Uuid {
        Uuid::from_bytes([n; 16])
    }

    fn wait_for(f: impl Fn() -> bool) {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(std::time::Instant::now() < until, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        use std::task::{Context, Poll, Wake, Waker};
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut f = std::pin::pin!(f);
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park();
        }
    }

    #[test]
    fn mapping_of_final_states() {
        assert_eq!(final_outcome(&ReplyState::Queued), None);
        assert_eq!(final_outcome(&ReplyState::Typing), None);
        assert_eq!(final_outcome(&ReplyState::Sent), Some(Ok(())));
        for (s, reason) in [
            (ReplyState::Unconfirmed, "unconfirmed"),
            (ReplyState::Unknown, "unknown"),
        ] {
            let got = final_outcome(&s).unwrap().unwrap_err();
            assert!(got.is_indeterminate());
            assert_eq!(
                got,
                FfiError::Indeterminate {
                    reason: reason.into()
                }
            );
        }
        for (r, reason) in [
            (ReturnReason::NeedsYou, "needs-you"),
            (ReturnReason::Ended, "ended"),
            (ReturnReason::Expired, "expired"),
            (ReturnReason::NotReady, "not-ready"),
            (ReturnReason::Cancelled, "cancelled"),
            (ReturnReason::Stopping, "stopping"),
            (ReturnReason::Stuck, "stuck"),
            (ReturnReason::Other, "other"),
        ] {
            assert_eq!(
                final_outcome(&ReplyState::Returned { reason: r }),
                Some(Err(FfiError::ReplyRefused {
                    reason: reason.into(),
                    returned: true
                })),
                "{reason}"
            );
        }
    }

    #[test]
    fn events_before_admission_wait_then_the_newest_is_reported() {
        let book = ReplyBook::new(Duration::from_secs(60));
        let seen = Arc::new(Seen::default());
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, seen.clone())
            .unwrap();
        // The reader got `typing` before the future took the `queued` answer.
        book.state(host(), id(1), id(2), ReplyState::Typing);
        assert!(lk(&seen.0).is_empty(), "nothing before admission");
        let book2 = book.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            book2.state(host(), id(1), id(2), ReplyState::Sent);
        });
        assert_eq!(block_on(w.admitted(ReplyState::Queued)), Ok(()));
        t.join().unwrap();
        wait_for(|| !lk(&seen.0).is_empty());
        assert_eq!(*lk(&seen.0), vec![ReplyProgress::Typing]);
        assert_eq!(book.len(), 0);
    }

    #[test]
    fn a_final_event_before_admission_is_the_outcome() {
        let book = ReplyBook::new(Duration::from_secs(60));
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        book.state(
            host(),
            id(1),
            id(2),
            ReplyState::Returned {
                reason: ReturnReason::NeedsYou,
            },
        );
        assert_eq!(
            block_on(w.admitted(ReplyState::Queued)),
            Err(FfiError::ReplyRefused {
                reason: "needs-you".into(),
                returned: true
            })
        );
    }

    #[test]
    fn progress_in_order_after_admission() {
        let book = ReplyBook::new(Duration::from_secs(60));
        let seen = Arc::new(Seen::default());
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, seen.clone())
            .unwrap();
        let book2 = book.clone();
        let seen2 = seen.clone();
        let t = std::thread::spawn(move || {
            wait_for(|| lk(&seen2.0).len() == 1);
            book2.state(host(), id(1), id(2), ReplyState::Typing);
            wait_for(|| lk(&seen2.0).len() == 2);
            // A transient refusal puts it back at the head.
            book2.state(host(), id(1), id(2), ReplyState::Queued);
            wait_for(|| lk(&seen2.0).len() == 3);
            book2.state(host(), id(1), id(2), ReplyState::Sent);
        });
        assert_eq!(block_on(w.admitted(ReplyState::Queued)), Ok(()));
        t.join().unwrap();
        use ReplyProgress::*;
        assert_eq!(*lk(&seen.0), vec![Queued, Typing, Queued]);
    }

    /// Ends the book's waiters when a helper thread's assertion fails, so the test fails
    /// instead of waiting for an outcome forever.
    struct FailOnPanic(Arc<ReplyBook>);
    impl Drop for FailOnPanic {
        fn drop(&mut self) {
            if std::thread::panicking() {
                self.0.fail_all();
            }
        }
    }

    /// A listener that blocks until it is let go.
    struct Held {
        seen: Mutex<Vec<ReplyProgress>>,
        go: Mutex<bool>,
        cv: std::sync::Condvar,
    }
    impl Held {
        fn new() -> Arc<Held> {
            Arc::new(Held {
                seen: Mutex::new(vec![]),
                go: Mutex::new(false),
                cv: std::sync::Condvar::new(),
            })
        }
        fn release(&self) {
            *lk(&self.go) = true;
            self.cv.notify_all();
        }
    }
    impl ReplyListener for Held {
        fn on_progress(&self, p: ReplyProgress) -> Result<(), FfiError> {
            lk(&self.seen).push(p);
            let mut go = lk(&self.go);
            while !*go {
                go = self.cv.wait(go).unwrap();
            }
            Ok(())
        }
    }

    /// Progress a blocked listener has not taken is coalesced (the newest
    /// two, so a requeue still shows), and the bound ends a reply whatever the listener does.
    #[test]
    fn progress_coalesced_and_the_bound_runs_while_a_listener_blocks() {
        let book = ReplyBook::new(Duration::from_millis(1500));
        let held = Held::new();
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, held.clone())
            .unwrap();
        let book2 = book.clone();
        let held2 = held.clone();
        let t = std::thread::spawn(move || {
            let _guard = FailOnPanic(book2.clone());
            // The listener blocks in its first call (queued).
            wait_for(|| lk(&held2.seen).len() == 1);
            for s in [
                ReplyState::Typing,
                ReplyState::Queued,
                ReplyState::Typing,
                ReplyState::Queued,
                ReplyState::Typing,
            ] {
                book2.state(host(), id(1), id(2), s);
            }
            let unsent = lk(&book2.st).entries[&(host(), id(1), id(2))]
                .unsent
                .clone();
            assert_eq!(unsent, vec![ReplyProgress::Queued, ReplyProgress::Typing]);
        });
        let started = Instant::now();
        assert_eq!(
            block_on(w.admitted(ReplyState::Queued)),
            Err(FfiError::Indeterminate {
                reason: "timeout".into()
            })
        );
        assert!(started.elapsed() < Duration::from_secs(4));
        t.join().unwrap();
        // The reply ended: what it had not taken is dropped.
        held.release();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(*lk(&held.seen), vec![ReplyProgress::Queued]);
    }

    /// A status or cancel answer is a snapshot from before; an event
    /// applied since wins, a non-final cancel answer is never applied, and a final state
    /// always ends it.
    #[test]
    fn answers_older_than_an_event_are_ignored() {
        let book = ReplyBook::new(Duration::from_secs(60));
        let seen = Arc::new(Seen::default());
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, seen.clone())
            .unwrap();
        let book2 = book.clone();
        let seen2 = seen.clone();
        let t = std::thread::spawn(move || {
            use ReplyProgress::*;
            let _guard = FailOnPanic(book2.clone());
            wait_for(|| *lk(&seen2.0) == [Queued]);
            let (h, t, r) = (host(), id(1), id(2));
            // A status request goes out; it is typed, then put back: both events first.
            let since = book2.revision(h, t, r).unwrap();
            book2.state(h, t, r, ReplyState::Typing);
            book2.state(h, t, r, ReplyState::Queued);
            wait_for(|| *lk(&seen2.0) == [Queued, Typing, Queued]);
            // The answer says typing: stale, so the reply stays queued.
            book2.answer(h, t, r, ReplyState::Typing, since, Answer::Status);
            // A cancel answer that is not final is never applied.
            let now = book2.revision(h, t, r).unwrap();
            book2.answer(h, t, r, ReplyState::Typing, now, Answer::Cancel);
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(*lk(&seen2.0), [Queued, Typing, Queued]);
            let last = lk(&book2.st).entries[&(h, t, r)].last.clone();
            assert_eq!(last, Some(ReplyState::Queued));
            // A status answer with no event since is.
            book2.answer(h, t, r, ReplyState::Typing, now, Answer::Status);
            wait_for(|| *lk(&seen2.0) == [Queued, Typing, Queued, Typing]);
            // A final answer wins even after an event.
            book2.state(h, t, r, ReplyState::Queued);
            book2.answer(
                h,
                t,
                r,
                ReplyState::Returned {
                    reason: ReturnReason::Cancelled,
                },
                now,
                Answer::Cancel,
            );
            // Nothing overwrites it.
            book2.state(h, t, r, ReplyState::Sent);
        });
        assert_eq!(
            block_on(w.admitted(ReplyState::Queued)),
            Err(FfiError::ReplyRefused {
                reason: "cancelled".into(),
                returned: true
            })
        );
        t.join().unwrap();
    }

    /// A removed Host, a newer attachment and a disposed one fail only
    /// their own waiters; a send that read the fence before Forget, or of a disposed or
    /// replaced attachment, cannot enter.
    #[test]
    fn cleanup_is_scoped_and_fenced() {
        let book = ReplyBook::new(Duration::from_secs(60));
        let other = new_key();
        let a = book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        let b = book
            .register(other, id(1), id(3), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        book.fail_host(other);
        assert_eq!(book.len(), 1);
        assert_eq!(block_on(b.admitted(ReplyState::Queued)), Err(ended()));
        // A newer attachment: the old one's waiters fail, and it sends no more.
        book.attach(2);
        assert_eq!(block_on(a.admitted(ReplyState::Queued)), Err(ended()));
        assert!(book
            .register(host(), id(1), id(4), 1, 1, 0, Arc::new(Seen::default()))
            .is_err());
        let c = book
            .register(host(), id(1), id(5), 1, 2, 0, Arc::new(Seen::default()))
            .unwrap();
        // The old attachment's late dispose leaves the new one's alone.
        book.dispose(1);
        assert_eq!(book.len(), 1);
        book.dispose(2);
        assert_eq!(block_on(c.admitted(ReplyState::Queued)), Err(ended()));
        assert!(book
            .register(host(), id(1), id(6), 1, 2, 0, Arc::new(Seen::default()))
            .is_err());
        // Forget: a send that read the fence before cannot enter after.
        book.attach(3);
        let fence = book.fence();
        book.fail_all();
        assert_eq!(
            book.register(host(), id(1), id(7), 1, 3, fence, Arc::new(Seen::default()))
                .err(),
            Some(ended())
        );
        assert!(book
            .register(
                host(),
                id(1),
                id(8),
                1,
                3,
                book.fence(),
                Arc::new(Seen::default())
            )
            .is_ok());
    }

    #[test]
    fn unknown_replies_are_ignored_and_dropping_takes_it_out() {
        let book = ReplyBook::new(Duration::from_secs(60));
        book.state(host(), id(1), id(9), ReplyState::Sent);
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        // The same id twice is refused (a new attempt is a new id).
        assert!(book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .is_err());
        assert_eq!(book.len(), 1);
        drop(w);
        assert_eq!(book.len(), 0);
    }

    #[test]
    fn queries_only_for_replies_of_earlier_sessions_chunked() {
        let book = ReplyBook::new(Duration::from_secs(60));
        let other = new_key();
        let mut keep = vec![];
        for n in 0..(SUBMIT_STATUS_MAX as u8 + 2) {
            keep.push(
                book.register(
                    host(),
                    id(1),
                    id(100 + n),
                    1,
                    1,
                    0,
                    Arc::new(Seen::default()),
                )
                .unwrap(),
            );
        }
        // Sent on the new session itself: its own admission answers it.
        keep.push(
            book.register(host(), id(1), id(50), 2, 1, 0, Arc::new(Seen::default()))
                .unwrap(),
        );
        keep.push(
            book.register(other, id(1), id(51), 1, 1, 0, Arc::new(Seen::default()))
                .unwrap(),
        );
        let q = book.queries(host(), 2);
        assert_eq!(q.len(), 2);
        let total: usize = q.iter().map(|(_, r)| r.len()).sum();
        assert_eq!(total, SUBMIT_STATUS_MAX + 2);
        assert!(q.iter().all(|(t, r)| *t == id(1)
            && r.len() <= SUBMIT_STATUS_MAX
            && !r.iter().any(|(x, _)| *x == id(50) || *x == id(51))));
    }

    #[test]
    fn bound_and_fail_all() {
        let book = ReplyBook::new(Duration::from_millis(1));
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        // The book's thread sweeps it.
        assert_eq!(
            block_on(w.admitted(ReplyState::Queued)),
            Err(FfiError::Indeterminate {
                reason: "timeout".into()
            })
        );
        let book = ReplyBook::new(Duration::from_secs(60));
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        book.fail_all();
        assert_eq!(block_on(w.admitted(ReplyState::Queued)), Err(ended()));
        // The book gone: its waiters end.
        let book = ReplyBook::new(Duration::from_secs(60));
        let w = book
            .register(host(), id(1), id(2), 1, 1, 0, Arc::new(Seen::default()))
            .unwrap();
        drop(book);
        assert_eq!(block_on(w.admitted(ReplyState::Queued)), Err(ended()));
    }
}

#[cfg(test)]
#[path = "reply_book_properties.rs"]
mod properties;
