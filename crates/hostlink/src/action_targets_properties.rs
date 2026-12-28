//! Properties of the tokens that name a connection to the window, which fixed bugs left behind.

use super::*;
use crate::ring::hosts::{relay_host_id, Reachability};
use ottiri_protocol::ring::DeviceKeys;
use proptest::prelude::*;

fn key(seed: u8) -> SignKey {
    DeviceKeys::from_seeds(&[seed; 32], &[seed.wrapping_add(100); 32]).sign_key()
}

fn row(key: SignKey) -> AvailableHost {
    AvailableHost {
        id: "local".into(),
        aliases: vec!["local".into(), relay_host_id(&key)],
        name: "Local".into(),
        color: None,
        daemon_key: Some(key),
        routes: vec![RouteKind::Local, RouteKind::Relay],
        active_route: RouteKind::Local,
        reachability: Reachability::Online,
    }
}

#[derive(Default)]
struct Seen(Mutex<Vec<String>>);
impl crate::Observer for Seen {
    fn status(&self, s: &HostStatus) {
        self.0.lock().unwrap().push(format!("status {}", s.host));
    }
    fn terminals(&self, host: &str, list: &[ottiri_protocol::msg::TerminalInfo]) {
        self.0
            .lock()
            .unwrap()
            .push(format!("terminals {host} {}", list.len()));
    }
    fn renamed(&self, host: &str) {
        self.0.lock().unwrap().push(format!("renamed {host}"));
    }
    fn available(&self, hosts: &[AvailableHost]) {
        self.0
            .lock()
            .unwrap()
            .push(format!("available {}", hosts.len()));
    }
    fn open_url(&self, host: &str, t: Uuid, url: &str) {
        self.0
            .lock()
            .unwrap()
            .push(format!("open {host} {t} {url}"));
    }
    fn ring_admin(&self, call: crate::manager::RingAdminCall) {
        self.0.lock().unwrap().push(format!("admin {}", call.op));
    }
}

proptest! {
    /// Bug: an agent asked its computer to pair a device and nothing happened: the request was
    /// dropped on the way to the window. Whatever a Host reports arrives.
    #[test]
    fn every_report_of_a_host_reaches_the_window(
        calls in prop::collection::vec((0usize..5, 0u128..9), 1..20)
    ) {
        use crate::Observer;
        let seen = Arc::new(Seen::default());
        let public = PublicObserver { targets: ActionTargets::default(), inner: seen.clone() };
        for (call, n) in calls {
            let (host, t) = (format!("h{n}"), Uuid::from_u128(n));
            let expected = match call {
                0 => {
                    let list = vec![crate::handle::tests::info(t); n as usize];
                    public.terminals(&host, &list);
                    format!("terminals {host} {n}")
                }
                1 => {
                    public.renamed(&host);
                    format!("renamed {host}")
                }
                2 => {
                    public.available(&vec![row(key(1)); n as usize]);
                    format!("available {n}")
                }
                3 => {
                    public.open_url(&host, t, "https://example.org");
                    format!("open {host} {t} https://example.org")
                }
                _ => {
                    let auth = ottiri_protocol::ring_admin::RingAdminAuth {
                        ring: "r".into(),
                        nonce: "n".into(),
                        expires_at_ms: 0,
                        key: "k".into(),
                        sig: "s".into(),
                    };
                    let status = ottiri_protocol::ring_admin::RingAdminRequest::Status;
                    public.ring_admin(crate::manager::RingAdminCall::for_test(t, status, auth));
                    format!("admin {t}")
                }
            };
            prop_assert_eq!(seen.0.lock().unwrap().pop(), Some(expected));
        }
    }
}
