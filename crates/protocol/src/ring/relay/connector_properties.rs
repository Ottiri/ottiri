//! Properties of the Relay connection that fixed bugs left behind. Nothing is dialed: what an
//! attempt would hear is handed to it.

use super::*;
use crate::ring::{testing, DeviceKeys, Role};
use proptest::prelude::*;
use std::sync::OnceLock;

/// This device's keys, a Ring's chain at each length, and another Ring's on another Relay.
fn chains() -> &'static (Arc<DeviceKeys>, Vec<RosterChain>, Vec<RosterChain>) {
    static CHAINS: OnceLock<(Arc<DeviceKeys>, Vec<RosterChain>, Vec<RosterChain>)> =
        OnceLock::new();
    CHAINS.get_or_init(|| {
        let new = || DeviceKeys::generate().expect("randomness");
        let (me, phone, desk) = (Arc::new(new()), new(), new());
        let chain = |url: &str, desk: &DeviceKeys, two: &DeviceKeys| {
            let mut all = vec![testing::genesis(
                url,
                1_000,
                &[
                    &[("desk", Role::Desktop, desk), ("desk", Role::Daemon, two)],
                    &[("phone", Role::Mobile, &phone)],
                ],
            )];
            for at in 1..4 {
                all.push(testing::enroll_other(all.last().unwrap(), desk, 1_000 + at));
            }
            (1..=all.len())
                .map(|n| RosterChain::from_chain(all[..n].to_vec()).expect("chain"))
                .collect()
        };
        let ours = chain("ws://127.0.0.1:9", &desk, &me);
        let another = chain("ws://127.0.0.1:10", &me, &desk);
        (me, ours, another)
    })
}

/// The first `length` versions of one of the two Rings.
fn part(other: bool, length: usize) -> RosterChain {
    let (_, ours, another) = chains();
    (if other { another } else { ours })[length - 1].clone()
}

#[derive(Default)]
struct Told(Mutex<Vec<String>>);

impl Told {
    fn push(&self, what: impl Into<String>) {
        self.0.lock().unwrap().push(what.into());
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl ConnectorEvents for Told {
    fn roster(&self, chain: &RosterChain) {
        self.push(format!("roster {}", chain.head().version()));
    }
    fn presence(&self, _: SignKey, _: &MemberPresence) {
        self.push("presence");
    }
    fn envelope(&self, _: SignKey, _: Vec<u8>) {
        self.push("envelope");
    }
    fn error(&self, _: &ErrorCode, _: Option<SignKey>) {
        self.push("error");
    }
    fn quota(&self, relay: &str, _: Option<SignKey>) {
        self.push(format!("quota {relay}"));
    }
    fn accepted(&self) {
        self.push("accepted");
    }
    fn entitlement(&self, _: Option<&str>) {
        self.push("entitlement");
    }
}

fn connector(chain: RosterChain, told: &Arc<Told>) -> Connector {
    let cfg = ConnectorConfig::new(RingClientConfig::new(chain, chains().0.clone()));
    Connector::wired(cfg, told.clone(), None)
}

#[derive(Debug, Clone)]
enum Step {
    /// Another attempt, to the Relay that the trusted chain names now.
    Dial,
    /// The owner trusts a chain: of another Ring or not, and how much of it.
    Trust(bool, usize),
    /// Attempt number, counted from the newest, hears of a chain of this length.
    Chain(usize, usize),
    /// It hears something else.
    Hears(usize, usize),
    Stop,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => Just(Step::Dial),
        4 => (any::<bool>(), 1usize..=4).prop_map(|(other, n)| Step::Trust(other, n)),
        4 => (0usize..3, 1usize..=4).prop_map(|(back, n)| Step::Chain(back, n)),
        8 => (0usize..3, 0usize..6).prop_map(|(back, what)| Step::Hears(back, what)),
        // The newest attempt hears of the quota, also when its Relay is not the Ring's any more.
        8 => (0usize..2).prop_map(|what| Step::Hears(0, what)),
        1 => Just(Step::Stop),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: a connection that had been replaced, or was being stopped, still reported that the
    /// Ring was over its quota, also for a Relay that the Ring did not use any more, and the notice
    /// stayed in the window. And when the app saved a version it had been told of while a newer
    /// one came in, the connection went back to the older one and dialed again. Only the newest
    /// attempt reports, about the quota only of the Ring's own Relay, and a Ring's chain never
    /// gets shorter.
    #[test]
    fn only_the_newest_attempt_reports_and_no_version_is_lost(steps in prop::collection::vec(step(), 1..24)) {
        let told = Arc::new(Told::default());
        let connector = connector(part(false, 2), &told);
        let inner = &connector.inner;
        let (mut other, mut length, mut stopped) = (false, 2, false);
        let mut attempts: Vec<Attempt> = vec![];
        for step in steps {
            let mut expected = vec![];
            match step {
                Step::Dial => {
                    let mut st = lock(&inner.st);
                    st.gen += 1;
                    st.dirty = false;
                    attempts.push(Attempt {
                        inner: Arc::downgrade(inner),
                        gen: st.gen,
                        dialed: st.chain.head().roster().relay_url.clone(),
                    });
                }
                Step::Trust(ring, n) => {
                    lock(&inner.st).dirty = false;
                    connector.set_chain(part(ring, n));
                    let changes = ring != other || n > length;
                    prop_assert_eq!(lock(&inner.st).dirty, changes, "an echo is not a change");
                    if changes {
                        (other, length) = (ring, n);
                    }
                }
                Step::Chain(back, n) if back < attempts.len() => {
                    let attempt = &attempts[attempts.len() - 1 - back];
                    // What it hears is of the Ring that it dialed.
                    let ring = attempt.dialed == "ws://127.0.0.1:10";
                    attempt.chain(&part(ring, n));
                    if back == 0 && !stopped && ring == other && n > length {
                        length = n;
                        expected.push(format!("roster {n}"));
                    }
                }
                Step::Hears(back, what) if back < attempts.len() => {
                    let attempt = &attempts[attempts.len() - 1 - back];
                    let current = back == 0 && !stopped;
                    let same = attempt.dialed == part(other, 1).head().roster().relay_url;
                    let key = chains().0.sign_key();
                    let (heard, reported) = match what {
                        0 => (format!("quota {}", attempt.dialed), current && same),
                        1 => ("accepted".into(), current && same),
                        2 => ("error".into(), current),
                        3 => ("envelope".into(), current),
                        4 => ("presence".into(), current),
                        _ => ("entitlement".to_string(), current),
                    };
                    match what {
                        0 => attempt.error(ErrorCode::Quota, None, None),
                        1 => attempt.accepted(),
                        2 => attempt.error(ErrorCode::Offline, None, None),
                        3 => attempt.envelope(key, vec![1]),
                        4 => attempt.presence(key, MemberPresence::NeverConnected),
                        _ => attempt.entitlement(None),
                    }
                    expected.extend(reported.then_some(heard));
                    if what == 0 {
                        // A connect or a close that the Relay refused for quota.
                        inner.report_quota(attempt.gen, &attempt.dialed);
                        expected.extend(expected.clone());
                    }
                }
                Step::Stop => {
                    stopped = true;
                    lock(&inner.st).stop = Some(Stop { reason: None });
                }
                _ => {}
            }
            prop_assert_eq!(told.take(), expected);
            prop_assert!(connector.chain() == part(other, length), "the wrong chain");
        }
    }

    /// Bug: a Ring over its quota was dialed again at once whenever the Relay closed it, because
    /// each connection had been up long enough to count as a good one. Every close for quota waits
    /// longer than the one before, until a connection ends well for another reason. What the
    /// Relay said before, for example about the quota, does not make a close one for quota.
    #[test]
    fn closes_for_quota_wait_longer_each_time(
        ends in prop::collection::vec((any::<bool>(), any::<bool>(), 10u64..90_000), 1..12),
    ) {
        let told = Arc::new(Told::default());
        let connector = connector(part(false, 1), &told);
        let inner = &connector.inner;
        let (mut backoff, mut in_a_row) = (Backoff::default(), 0);
        for (quota, said, up_for) in ends {
            let why = CloseReason::Relay {
                close_code: Some(if quota { close::QUOTA } else { 1001 }),
                error: said.then_some(ErrorCode::Quota),
            };
            let wait = inner.retry_after(&mut backoff, &why, Duration::from_secs(up_for));
            prop_assert_eq!(quota_error(&RingError::Closed(why)), quota);
            if quota {
                prop_assert_eq!(wait, crate::backoff::backoff(in_a_row, inner.backoff_unit));
                in_a_row += 1;
            } else {
                prop_assert_eq!(wait, Duration::ZERO);
                in_a_row = 0;
            }
        }
    }

    /// Bug: pairing a phone failed when the computer was just connecting to the Relay, or was
    /// still sending the versions before the new one. Those are waited out until the code ends.
    /// What the Relay or this device refuses for good is not tried again.
    #[test]
    fn a_new_version_is_sent_again_only_when_that_can_help(
        trusted in 1usize..=4,
        next in 1usize..=4,
        what in 0usize..8,
    ) {
        let told = Arc::new(Told::default());
        let connector = connector(part(false, trusted), &told);
        let relay = |code| RingError::Relay { code, detail: None };
        let (error, again) = match what {
            0 => (RingError::Closed(CloseReason::Local), true),
            1 => (RingError::Timeout, true),
            2 => (relay(ErrorCode::RosterStale), true),
            3 => (RingError::Roster(RosterError::Gap), next <= trusted),
            4 => (relay(ErrorCode::RosterConflict), false),
            5 => (relay(ErrorCode::Quota), false),
            6 => (relay(ErrorCode::NotMember), false),
            _ => (RingError::Roster(RosterError::PrevMismatch), false),
        };
        let next = part(false, next);
        prop_assert_eq!(connector.retryable(&error, next.head()), again, "{}", error);
    }
}
