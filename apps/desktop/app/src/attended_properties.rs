//! Properties of the report about the session in front of a person that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::collections::HashMap;

/// What a Host knows: the session somebody looks at, until when, and over which connection.
type Leases = HashMap<String, (Uuid, Instant)>;

proptest! {
    /// Bug: the phone rang for an agent whose session was in front of the person all the time.
    /// The other way round is worse: a Host that keeps a report for too long silences the phone.
    #[test]
    fn a_host_knows_what_is_in_front_of_the_person(
        steps in prop::collection::vec(
            (
                prop::option::weighted(0.8, (0usize..2, 0u128..3)),
                prop_oneof![4 => 0u64..31, 1 => 31u64..400],
                any::<bool>(),
                prop::bool::weighted(0.1),
                prop::bool::weighted(0.8),
            ),
            1..40,
        ),
    ) {
        let mut now = Instant::now();
        let mut attended = Attended::default();
        let mut hosts = Leases::new();
        let mut links = [1, 1];
        let mut active: Option<Instant> = None;
        for (showing, seconds, acts, reconnects, reachable) in steps {
            now += Duration::from_secs(seconds);
            if acts {
                attended.activity(now);
                active = Some(now);
            }
            if let Some((host, _)) = showing.filter(|_| reconnects) {
                // A Host forgets what an ended connection had told it.
                links[host] += 1;
                hosts.remove(&host.to_string());
            }
            let watched = showing.map(|(host, terminal)| Watched {
                host: host.to_string(),
                terminal: Uuid::from_u128(terminal),
                link: links[host],
            });
            let mut said = Vec::new();
            attended.update(watched.clone(), now, |host, terminals, ttl| {
                said.extend(terminals.first().map(|terminal| (host.to_owned(), *terminal)));
                if reachable {
                    hosts.remove(host);
                    let until = now + Duration::from_millis(ttl);
                    hosts.extend(terminals.first().map(|it| (host.to_owned(), (*it, until))));
                }
                reachable
            });
            let there = active.is_some_and(|last| now - last < IDLE);
            let wanted = watched.filter(|_| there).map(|it| (it.host, it.terminal));
            // Nothing else is ever reported.
            prop_assert!(said.iter().all(|told| Some(told) == wanted.as_ref()), "{said:?}");
            if reachable {
                // Also when nothing happens until the next tick.
                let later = now + Duration::from_secs(30);
                let known: Vec<_> = hosts
                    .iter()
                    .filter(|(_, (_, until))| *until > later || wanted.is_none() && *until > now)
                    .map(|(host, (terminal, _))| (host.clone(), *terminal))
                    .collect();
                prop_assert_eq!(known, Vec::from_iter(wanted));
            }
        }
    }
}
