//! Properties of a join that one window starts for another program, which fixed bugs left behind.

use super::tests::test_offer;
use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

#[derive(Debug, Clone)]
enum Ask {
    Start,
    /// The same number again, for another Ring or with another end.
    Other,
    Status,
    Cancel,
    Invalidate,
    Leave,
    /// The Desktop looks for work.
    Take,
    Later(u64),
}

const LIFE: u64 = 300;

proptest! {
    /// Bug: the Desktop read its secret keys and the whole history of the Ring ten times a
    /// second although nobody had asked for anything. It looks for work only when a request
    /// waits; each request is done once, and not after it was called off.
    #[test]
    fn a_join_runs_once_and_never_after_it_was_called_off(
        steps in prop::collection::vec((0u128..2, 1u128..4, prop_oneof![
            4 => Just(Ask::Start), 1 => Just(Ask::Other), 2 => Just(Ask::Status),
            2 => Just(Ask::Cancel), 1 => Just(Ask::Invalidate), 1 => Just(Ask::Leave),
            4 => Just(Ask::Take), 1 => (1u64..200).prop_map(Ask::Later),
        ]), 1..40)
    ) {
        use AdministrationStatus as S;
        #[derive(Clone, Debug, PartialEq)]
        enum Is { Waiting, Running, Over }
        let mut state = Administration::default();
        let (unix, clock) = (now(), Instant::now());
        let mut later = 0;
        let mut joins: BTreeMap<(Uuid, Uuid), (Is, u64)> = BTreeMap::new();
        let mut running: Vec<Dispatch> = Vec::new();
        let mut silenced: Vec<Uuid> = Vec::new();
        for (who, which, ask) in steps {
            let (client, operation) = (Uuid::from_u128(who + 1), Uuid::from_u128(which));
            let id = (client, operation);
            let mut request = |r: AdministrationRequest| {
                let at = clock + Duration::from_secs(later);
                state.request_at_with_clock(client, r, unix + later, at, later * 1_000_000_000)
            };
            let start = |other: bool, end: u64| {
                let mut offer = test_offer(unix + end);
                if other {
                    offer.relay_url = "ws://127.0.0.1:10".into();
                }
                AdministrationRequest::Start {
                    operation,
                    expires_at: unix + end,
                    offer,
                    monotonic_expires_at_ns: end * 1_000_000_000,
                }
            };
            let deaf = silenced.contains(&client);
            match ask {
                Ask::Start | Ask::Other => {
                    let other = matches!(ask, Ask::Other);
                    let end = joins.get(&id).map_or(later + LIFE, |j| j.1);
                    let answer = request(start(other, end));
                    let known = joins.get(&id).cloned();
                    match known {
                        _ if deaf => prop_assert_eq!(answer.unwrap(), S::OriginInvalidated),
                        Some((Is::Over, _)) => prop_assert_eq!(answer.unwrap(), S::Cancelled),
                        Some((_, end)) if later >= end => prop_assert_eq!(answer.unwrap(), S::Expired),
                        // `other` may be what the first request said.
                        Some(_) if answer.is_err() => {}
                        _ => {
                            prop_assert_eq!(answer.unwrap(), S::ComputerPending);
                            joins.entry(id).or_insert((Is::Waiting, end));
                        }
                    }
                }
                Ask::Status => {
                    let answer = request(AdministrationRequest::Status { operation }).unwrap();
                    let expected = match joins.get(&id) {
                        _ if deaf => S::OriginInvalidated,
                        None => S::Unknown,
                        Some((Is::Over, _)) => S::Cancelled,
                        Some((_, end)) if later >= *end => S::Expired,
                        Some(_) => S::ComputerPending,
                    };
                    prop_assert_eq!(answer, expected);
                }
                Ask::Cancel => {
                    let answer = request(AdministrationRequest::Cancel { operation }).unwrap();
                    if !deaf {
                        prop_assert_eq!(answer, S::Cancelled);
                        // Also before it started: its Start may still come, in time.
                        joins.entry(id).or_insert((Is::Over, later + LIFE)).0 = Is::Over;
                    }
                }
                Ask::Invalidate => {
                    request(AdministrationRequest::InvalidateOrigin {}).unwrap();
                    joins.retain(|(c, _), _| *c != client);
                    if !deaf {
                        silenced.push(client);
                    }
                }
                Ask::Leave => {
                    state.disconnect(client);
                    joins.retain(|(c, _), _| *c != client);
                    silenced.retain(|c| *c != client);
                }
                Ask::Take => {
                    let waiting = joins.values().any(|j| j.0 == Is::Waiting);
                    prop_assert_eq!(state.has_pending(), waiting, "work without a request");
                    match state.take_pending() {
                        Some(d) => {
                            let join = joins.get_mut(&(d.client, d.operation));
                            prop_assert!(matches!(&join, Some((Is::Waiting, _))), "ran again: {:?}", join);
                            let end = join.as_ref().unwrap().1;
                            prop_assert!(d.until <= clock + Duration::from_secs(end), "more time");
                            join.unwrap().0 = Is::Running;
                            running.push(d);
                        }
                        None => prop_assert!(!waiting),
                    }
                }
                Ask::Later(s) => later += s,
            }
            for d in &running {
                let on = joins.get(&(d.client, d.operation)).is_some_and(|j| j.0 == Is::Running);
                let told = d.cancel.load(Ordering::Acquire);
                prop_assert!(on || told, "it goes on after it was called off");
            }
        }
    }
}
