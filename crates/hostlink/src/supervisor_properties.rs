//! Properties of trying a connection again that fixed bugs left behind.

use super::*;
use crate::handle::tests::{connect_full, shared_with};
use crate::link::LinkLimits;
use proptest::prelude::*;

/// A connection and a dialer that do nothing: the test says what happened.
struct Fake;
impl Connection for Fake {
    fn pid(&self) -> Option<u32> {
        None
    }
    fn end(&self) {}
    fn diagnose(&self, message: String) -> crate::dial::Diagnosis {
        crate::dial::Diagnosis {
            message,
            hint: None,
        }
    }
}
impl Dialer for Fake {
    fn dial(&self, _: &CancelToken) -> Result<crate::dial::Dialed, DialError> {
        Err(DialError::Cancelled)
    }
    fn describe(&self) -> String {
        "fake".into()
    }
}

const STABLE: Duration = Duration::from_secs(60);

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: a computer that took every connection and dropped it at once was called again
    /// without a pause for ever, and was never shown as offline. Only a connection that held
    /// for a while starts the count anew.
    #[test]
    fn a_connection_that_drops_at_once_counts_as_a_failure(
        ends in prop::collection::vec(prop_oneof![
            1 => Just(None),
            3 => prop_oneof![3 => 0u64..59, 1 => 61u64..9000].prop_map(Some),
        ], 1..12)
    ) {
        let sh = shared_with(|c| c.stable_after = STABLE);
        let mut sup = Sup {
            sh: sh.clone(),
            cancel: CancelToken::new(),
            dialer: Box::new(Fake),
            backoff: Backoff::default(),
            last_gen: 0,
        };
        let mut failures = 0;
        for held in ends {
            let delay = match held {
                None => sup.failed(Failure { message: "no".into(), hint: None, incompatible: None }),
                Some(secs) => {
                    let (_peer, link, gen, left) = connect_full(&sh, vec![], LinkLimits::default(), &[]);
                    let at = Instant::now().checked_sub(Duration::from_secs(secs)).unwrap();
                    sup.ended(Connected { left, link, conn: Box::new(Fake), gen, at }, "gone".into())
                }
            };
            let held = held.is_some_and(|secs| Duration::from_secs(secs) >= STABLE);
            failures = if held { 0 } else { failures + 1 };
            prop_assert_eq!(delay.is_zero(), held, "after {} failures", failures);
            let shown = sh.lock().status.status;
            let offline = failures >= OFFLINE_AFTER;
            prop_assert_eq!(shown == StatusKind::Offline, offline, "{:?} after {}", shown, failures);
        }
    }
}
