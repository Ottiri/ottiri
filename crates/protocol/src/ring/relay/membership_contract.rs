//! Contracts of the Worker's membership service: a new Ring and the cleanup of devices that
//! leave. The in-process TestRelay has none of it.
use super::contract::{keys, now, Recorder, RelayTarget, WAIT};
use super::{DepartureClient, DepartureStatus, RingClient, RingClientConfig};
use crate::ring::{
    b64,
    membership::{Enrollment, EnrollmentKind, RosterChange},
    testing, DeviceKeys, Member, Role, Roster, RosterChain, SignKey, Signature, SignedRoster,
    Signer,
};
use std::sync::Arc;

pub type MembershipScenario = (&'static str, fn(&RelayTarget));

pub const SCENARIOS: &[MembershipScenario] = &[
    ("membership_genesis", genesis),
    (
        "membership_departure_and_reused_keys",
        departure_and_reused_keys,
    ),
    ("membership_last_departure", last_departure),
    (
        "membership_departure_resigns_after_concurrent_commit",
        departure_resigns_after_concurrent_commit,
    ),
];

/// A Ring of computers on `t`.
struct Computers {
    keys: Vec<(Arc<DeviceKeys>, Arc<DeviceKeys>)>,
    chain: RosterChain,
}

impl Computers {
    fn new(t: &RelayTarget, count: usize) -> Computers {
        let keys: Vec<_> = (0..count).map(|_| (keys(), keys())).collect();
        let devices: Vec<[_; 2]> = keys
            .iter()
            .map(|(desktop, daemon)| {
                [
                    ("desktop", Role::Desktop, &**desktop),
                    ("daemon", Role::Daemon, &**daemon),
                ]
            })
            .collect();
        let devices: Vec<testing::Device<'_>> = devices.iter().map(|d| &d[..]).collect();
        let genesis = testing::genesis(&t.url, now(), &devices);
        Computers {
            chain: RosterChain::from_chain(vec![genesis]).unwrap(),
            keys,
        }
    }

    fn desktop(&self, n: usize) -> Arc<DeviceKeys> {
        self.keys[n].0.clone()
    }

    fn daemon(&self, n: usize) -> Arc<DeviceKeys> {
        self.keys[n].1.clone()
    }

    fn unit(&self, n: usize) -> Enrollment {
        unit(self.chain.head(), &self.desktop(n).sign_key())
    }
}

fn unit(head: &SignedRoster, key: &SignKey) -> Enrollment {
    head.roster().membership.unit_for(key).unwrap().clone()
}

fn draft(chain: &RosterChain, signer: &DeviceKeys, change: RosterChange) -> Roster {
    let head = chain.head();
    let mut r = head.roster().clone();
    r.version += 1;
    r.prev = Some(head.hash());
    r.signed_by = signer.sign_key();
    r.issued_at = now();
    r.membership.change = change;
    r
}

fn dial(t: &RelayTarget, chain: RosterChain, k: Arc<DeviceKeys>) -> RingClient {
    let mut cfg = RingClientConfig::new(chain, k);
    cfg.tls = t.tls.clone();
    RingClient::connect(cfg, Recorder::new()).unwrap()
}

fn assert_gone(status: DepartureStatus) {
    assert!(matches!(status, DepartureStatus::Absent(_)));
}

pub fn genesis(t: &RelayTarget) {
    let r = Computers::new(t, 1);
    let client = dial(t, r.chain.clone(), r.desktop(0));
    assert_eq!(client.chain(), r.chain);
}

pub fn departure_and_reused_keys(t: &RelayTarget) {
    let r = Computers::new(t, 2);
    let (desktop, daemon, other) = (r.desktop(0), r.daemon(0), r.desktop(1));
    let target = r.unit(0);
    let b = dial(t, r.chain.clone(), other.clone());
    let leave = |chain: RosterChain, signer: Arc<DeviceKeys>| {
        DepartureClient::connect(chain, signer, target.clone(), t.tls.clone(), WAIT).unwrap()
    };
    let mut departure = leave(r.chain.clone(), daemon.clone());
    // Advance the actual head before cleanup: the departing client must fetch and sign anew.
    b.publish_roster(&testing::enroll_other(r.chain.head(), &other, now()))
        .unwrap();
    assert_gone(departure.complete().unwrap());
    let absent = departure.chain().clone();
    // The same keys may come back, with fresh consent and a new enrollment.
    drop(b);
    let b = dial(t, absent.clone(), other.clone());
    let back = testing::enroll(
        absent.head(),
        &other,
        now(),
        &[
            ("desktop", Role::Desktop, &*desktop),
            ("daemon", Role::Daemon, &*daemon),
        ],
    );
    b.publish_roster(&back).unwrap();
    // Cleaning up the old enrollment again proves its absence; the new one stays.
    let mut old = leave(absent, daemon);
    assert_gone(old.complete().unwrap());
    assert_ne!(unit(old.chain().head(), &desktop.sign_key()).id, target.id);
}

pub fn last_departure(t: &RelayTarget) {
    let r = Computers::new(t, 1);
    drop(dial(t, r.chain.clone(), r.desktop(0)));
    let leave = |signer| {
        DepartureClient::connect(r.chain.clone(), signer, r.unit(0), t.tls.clone(), WAIT).unwrap()
    };
    let mut first = leave(r.daemon(0));
    assert_gone(first.complete().unwrap());
    assert!(first.chain().head().roster().members.is_empty());
    let mut second = leave(r.desktop(0));
    assert_gone(second.sync().unwrap());
    assert!(second.chain().head().roster().members.is_empty());
}

/// Force a real competing publication after the departing client fetched its exact head,
/// but before it signs. Only scheduling is controlled; signatures and sockets are real.
pub fn departure_resigns_after_concurrent_commit(t: &RelayTarget) {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };
    struct RacingSigner {
        inner: Arc<DeviceKeys>,
        advance: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        count: AtomicUsize,
    }
    impl Signer for RacingSigner {
        fn sign_key(&self) -> crate::ring::SignKey {
            self.inner.sign_key()
        }
        fn sign(&self, msg: &[u8]) -> Result<[u8; 64], crate::ring::SignError> {
            if msg.starts_with(crate::ring::ROSTER_CONTEXT.as_bytes()) {
                self.count.fetch_add(1, Ordering::SeqCst);
                if let Some(f) = self.advance.lock().unwrap().take() {
                    f();
                }
            }
            self.inner.sign(msg)
        }
    }
    let r = Computers::new(t, 2);
    let other = r.desktop(1);
    let b = Arc::new(dial(t, r.chain.clone(), other.clone()));
    let phone = keys();
    let device: testing::Device<'_> = &[("concurrent", Role::Mobile, &*phone)];
    let successor = testing::enroll(r.chain.head(), &other, now(), device);
    let signer = Arc::new(RacingSigner {
        inner: r.daemon(0),
        advance: Mutex::new(Some(Box::new(move || {
            b.publish_roster(&successor).unwrap()
        }))),
        count: AtomicUsize::new(0),
    });
    let mut leave = DepartureClient::connect(
        r.chain.clone(),
        signer.clone(),
        r.unit(0),
        t.tls.clone(),
        WAIT,
    )
    .unwrap();
    assert_gone(leave.complete().unwrap());
    assert_eq!(signer.count.load(Ordering::SeqCst), 2);
    assert!(leave.chain().head().member(&phone.sign_key()).is_some());
}

#[path = "proposal_contract.rs"]
mod proposals;
pub use proposals::{QUOTA_SCENARIOS as PROPOSAL_QUOTA_SCENARIOS, SCENARIOS as PROPOSAL_SCENARIOS};
