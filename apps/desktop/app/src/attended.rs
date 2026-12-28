//! Tells a Host which session a person is looking at, so that it does not notify their phone
//! about it. The report is a lease that lapses by itself. When in doubt nothing is reported:
//! that costs one notification, a wrong report silences the phone.
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Nobody is at the computer after this long without input to the window.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// How long a Host keeps a report that is not renewed. Renewed by the window's 30 s tick.
const TTL: Duration = Duration::from_secs(90);
const RENEW: Duration = Duration::from_secs(25);

/// One session over one connection. A new connection starts without a lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watched {
    pub host: String,
    pub terminal: Uuid,
    pub link: u64,
}

#[derive(Default)]
pub struct Attended {
    active: Option<Instant>,
    lease: Option<(Watched, Instant)>,
}

impl Attended {
    /// The person did something in the window. Returns whether they were away before.
    pub fn activity(&mut self, now: Instant) -> bool {
        let away = self.idle(now);
        self.active = Some(now);
        away
    }

    pub fn present(&self, now: Instant) -> bool {
        !self.idle(now)
    }

    fn idle(&self, now: Instant) -> bool {
        self.active
            .is_none_or(|last| now.duration_since(last) >= IDLE)
    }

    /// Bring the Hosts up to date. `send(host, terminals, ttl_ms)` returns whether
    /// the report went out; one that did not is tried again on the next call.
    pub fn update(
        &mut self,
        showing: Option<Watched>,
        now: Instant,
        mut send: impl FnMut(&str, Vec<Uuid>, u64) -> bool,
    ) {
        let watched = showing.filter(|_| !self.idle(now));
        if let Some((old, since)) = &self.lease {
            let same_host = watched.as_ref().is_some_and(|new| new.host == old.host);
            let lapsed = now.duration_since(*since) >= TTL;
            // A report for the same Host replaces the old one.
            if !same_host && !lapsed && !send(&old.host, Vec::new(), 0) {
                return;
            }
            if !same_host {
                self.lease = None;
            }
        }
        let Some(watched) = watched else {
            return;
        };
        let current = self
            .lease
            .as_ref()
            .is_some_and(|(lease, since)| *lease == watched && now.duration_since(*since) < RENEW);
        let ttl = TTL.as_millis() as u64;
        if !current && send(&watched.host, vec![watched.terminal], ttl) {
            self.lease = Some((watched, now));
        }
    }
}

#[cfg(test)]
#[path = "attended_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;

    fn watched(host: &str, terminal: u128, link: u64) -> Option<Watched> {
        Some(Watched {
            host: host.into(),
            terminal: Uuid::from_u128(terminal),
            link,
        })
    }

    #[test]
    fn a_lease_follows_the_person() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut attended = Attended::default();
        // Host and session reported at a time; 0 ends the lease.
        let mut step = |showing: Option<Watched>, now, reachable: bool, active: bool| {
            if active {
                attended.activity(now);
            }
            let mut sent = Vec::new();
            attended.update(showing, now, |host, ids, ttl| {
                assert_eq!(ids.is_empty(), ttl == 0);
                sent.push((host.to_owned(), ids.first().map_or(0, |id| id.as_u128())));
                reachable
            });
            sent
        };
        let sent = |list: &[(&str, u128)]| -> Vec<(String, u128)> {
            list.iter()
                .map(|(host, id)| ((*host).into(), *id))
                .collect()
        };
        assert_eq!(step(watched("a", 1, 1), at(0), true, false), sent(&[]));
        assert_eq!(
            step(watched("a", 1, 1), at(1), true, true),
            sent(&[("a", 1)])
        );
        assert_eq!(step(watched("a", 1, 1), at(2), true, true), sent(&[]));
        assert_eq!(
            step(watched("a", 1, 1), at(31), true, false),
            sent(&[("a", 1)])
        );
        // Another session, another connection.
        assert_eq!(
            step(watched("a", 2, 1), at(32), true, false),
            sent(&[("a", 2)])
        );
        assert_eq!(
            step(watched("a", 2, 2), at(33), true, false),
            sent(&[("a", 2)])
        );
        // Another Host: the first one is told. What did not go out is sent again.
        assert_eq!(
            step(watched("b", 3, 1), at(34), false, false),
            sent(&[("a", 0)])
        );
        assert_eq!(
            step(watched("b", 3, 1), at(35), true, false),
            sent(&[("a", 0), ("b", 3)])
        );
        // Out of focus, back, then away from the computer.
        assert_eq!(step(None, at(36), true, false), sent(&[("b", 0)]));
        assert_eq!(
            step(watched("b", 3, 1), at(37), true, false),
            sent(&[("b", 3)])
        );
        assert_eq!(step(watched("b", 3, 1), at(310), true, false), sent(&[]));
        assert_eq!(
            step(watched("b", 3, 1), at(311), true, true),
            sent(&[("b", 3)])
        );
        assert_eq!(
            step(None, at(500), true, false),
            sent(&[]),
            "lapsed by itself"
        );
    }
}
