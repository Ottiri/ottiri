//! Properties of windows that share one connection, which fixed bugs left behind: one window
//! owns it, the others ask it, and the owner may go at any time.

use super::rights_tests::client_with_host;
use super::*;
use crate::manager::tests::{test_config, NullObserver};
use ottiri_protocol::agent_control::{RightsChange, TerminalRef};
use ottiri_protocol::peer::ControlChange;
use proptest::prelude::*;
use serde_json::json;
use std::sync::mpsc;

const T5: Duration = Duration::from_secs(5);

const FEATURES: [&str; 10] = [
    FEATURE_RIGHTS,
    FEATURE_RING_CONTROL,
    FEATURE_RIGHTS_READ,
    FEATURE_CONTROL_DEBT,
    FEATURE_ANSWER,
    FEATURE_STOP,
    FEATURE_COMMANDS,
    FEATURE_NOTICE,
    FEATURE_REPLY,
    FEATURE_CONVERSATION,
];

/// Asks number `what`; what the owner must be able to do, whether it changes something, and
/// the outcome's error code.
fn ask(
    p: &BrokerHostProxy,
    what: usize,
) -> (
    Option<&'static str>,
    bool,
    mpsc::Receiver<crate::HostErrorCode>,
) {
    fn tell<T>(
        tx: mpsc::Sender<crate::HostErrorCode>,
    ) -> Box<dyn FnOnce(Result<T, HostError>) + Send> {
        Box::new(move |r| {
            let _ = tx.send(r.err().unwrap().code);
        })
    }
    let (tx, rx) = mpsc::channel();
    let t = Uuid::from_u128(1);
    let (needs, changes) = match what {
        0 => {
            p.term_rights(t, RightsChange::Control { on: true }, tell(tx));
            (Some(FEATURE_RIGHTS), true)
        }
        1 => {
            p.ring_control(ControlChange::List, tell(tx));
            (Some(FEATURE_RING_CONTROL), true)
        }
        2 => {
            p.term_rights_read(t, tell(tx));
            (Some(FEATURE_RIGHTS_READ), false)
        }
        3 => {
            p.term_control_removed(t, "k".into(), 1, tell(tx));
            (Some(FEATURE_CONTROL_DEBT), true)
        }
        4 => {
            p.term_control_sent(t, "k".into(), 1, tell(tx));
            (Some(FEATURE_CONTROL_DEBT), true)
        }
        5 => {
            p.term_answer(t, 1, 1, tell(tx));
            (Some(FEATURE_ANSWER), true)
        }
        6 => {
            p.term_stop(t, 1, tell(tx));
            (Some(FEATURE_STOP), true)
        }
        7 => {
            p.term_commands(t, tell(tx));
            (Some(FEATURE_COMMANDS), false)
        }
        8 => {
            p.notice_seen(t, t, false, tell(tx));
            (Some(FEATURE_NOTICE), false)
        }
        _ => {
            p.term_close(t, tell(tx));
            (None, true)
        }
    };
    (needs, changes, rx)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: when the window that owned the connection closed, a change that it might have made
    /// was reported as not made.
    #[test]
    fn a_new_owner_gets_only_what_it_knows_and_a_lost_one_leaves_changes_open(
        owners in prop::collection::vec((
            prop::collection::hash_set(prop::sample::select(&FEATURES[..]), 0..10),
            prop::collection::vec(0usize..10, 0..6),
            prop::option::of(any::<bool>()),
        ), 1..4)
    ) {
        let (client, host) = client_with_host(vec![]);
        client.disconnected();
        let mut old: Vec<BrokerHostProxy> = Vec::new();
        for (features, asks, kick) in owners {
            client.receive(Event::Welcome {
                version: VERSION,
                profile_id: "profile".into(),
                owner_epoch: Uuid::new_v4(),
                client_id: Uuid::new_v4(),
                features: features.iter().map(|f| f.to_string()).collect(),
            }).unwrap();
            {
                let mut st = client.state.lock().unwrap();
                st.snapshots[0].status.set_kind(crate::StatusKind::Connected);
            }
            *client.out.lock().unwrap() = Some(Outbox::new(Arc::new(Assembly::default())));
            for before in &old {
                let (.., answer) = ask(before, 9);
                prop_assert_eq!(answer.recv_timeout(T5).unwrap(), crate::HostErrorCode::Offline);
            }
            let proxy = client.proxy(&host).unwrap();
            let mut open = Vec::new();
            for what in asks {
                let pending = client.state.lock().unwrap().pending.len();
                let (needs, changes, answer) = ask(&proxy, what);
                let sent = client.state.lock().unwrap().pending.len() > pending;
                prop_assert_eq!(sent, needs.is_none_or(|f| features.contains(f)), "request {}", what);
                if sent {
                    open.push((changes, answer));
                } else {
                    prop_assert_eq!(answer.recv_timeout(T5).unwrap(), crate::HostErrorCode::Invalid);
                }
            }
            if let Some(linked_before) = kick {
                // Also while the computer is not connected: that is what it is for.
                {
                    let status = &mut client.state.lock().unwrap().snapshots[0].status;
                    status.set_kind(crate::StatusKind::Offline);
                    status.link_generation = u64::from(linked_before);
                }
                let pending = client.state.lock().unwrap().pending.len();
                proxy.kick();
                prop_assert_eq!(client.state.lock().unwrap().pending.len(), pending + 1);
            }
            client.disconnected();
            for (changes, answer) in open {
                prop_assert_eq!(answer.recv_timeout(T5).unwrap(), if changes {
                    crate::HostErrorCode::Indeterminate
                } else {
                    crate::HostErrorCode::Offline
                });
            }
            old.push(proxy);
        }
        client.stop();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Runs {
    /// The window that owns the connection itself.
    Here,
    Outside,
    InATerminal,
    Unchecked,
    Unknown,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: an agent gave itself Control: it started a program in its Terminal that asked the
    /// open window for it, and the window took it for a person. What only a person may do is
    /// passed on only for a program that runs outside every Terminal.
    #[test]
    fn a_program_in_a_terminal_never_passes_for_a_person(
        runs in prop::sample::select(vec![
            Runs::Here, Runs::Outside, Runs::InATerminal, Runs::Unchecked, Runs::Unknown]),
        asks in prop::collection::vec(0usize..7, 1..6),
    ) {
        let manager = Arc::new(Manager::new(test_config(Arc::new(NullObserver))));
        let broker = Broker::new("rights".into(), &manager);
        let origin = match runs {
            Runs::Here => Origin::Own,
            Runs::Unknown => Origin::Process(None),
            _ => Origin::Process(Some(4242)),
        };
        let session = broker.session_from(Outbox::new(broker.assembly.clone()), origin);
        session.receive(ClientMessage::Hello {
            version: VERSION,
            profile_id: "rights".into(),
            features: vec![],
        }).unwrap();
        let key = ottiri_protocol::ring::DeviceKeys::from_seeds(&[1; 32], &[2; 32]).sign_key();
        let cfg = crate::config::test_host("h_abcdefgh", "rights");
        let host = manager.test_publish_broker_target(cfg, key);
        // One Host stands for both: this computer and the one that is changed.
        manager.test_set_local_handle(host.clone());
        let t = Uuid::from_u128(1);
        let (mut peer, _link, gen, _) = crate::handle::tests::connect_full(
            &host.sh, vec![crate::handle::tests::info(t)], crate::link::LinkLimits::default(),
            &[ottiri_protocol::cap::AGENT_CONTROL, ottiri_protocol::cap::AGENT_PEER,
              ottiri_protocol::cap::TERM_CONTROL_DEBT]);
        prop_assert!(host.sh.observe_identity(gen, key));
        let holder = TerminalRef { host: Some("k".into()), terminal: t };
        for (id, what) in asks.into_iter().enumerate() {
            let rights = |change| BrokerOperation::Rights { terminal: t, change };
            let (operation, person, sends) = match what {
                0 => (rights(RightsChange::Control { on: true }), true, "term.rights"),
                1 => (rights(RightsChange::Grant {
                    request: t, target: None, answer_prompts: false }), true, "term.rights"),
                2 => (rights(RightsChange::LinkRemove {
                    target: TerminalRef::local(t) }), false, "term.rights"),
                3 => (BrokerOperation::RingControl {
                    change: ControlChange::Set { holder: holder.clone(), generation: 1 } }, true, "ring.control"),
                4 => (BrokerOperation::RingControl { change: ControlChange::List }, false, "ring.control"),
                5 => (BrokerOperation::ControlRemoved {
                    terminal: t, host: "k".into(), generation: 1 }, true, "term.control.removed"),
                _ => (BrokerOperation::ControlSent {
                    terminal: t, host: "k".into(), generation: 1 }, true, "term.control.sent"),
            };
            session.receive(ClientMessage::Request(Box::new(BrokerRequest {
                owner_epoch: broker.epoch,
                request_id: id as u64 + 1,
                host: "h_abcdefgh".into(),
                canonical: key,
                expected: host.input_target(),
                operation,
            }))).unwrap();
            if person && !matches!(runs, Runs::Here | Runs::Unknown) {
                let question = peer.read_json();
                prop_assert_eq!(&question["t"], "desktop.origin");
                peer.reply(question["id"].as_u64().unwrap(), match runs {
                    Runs::Unchecked => Err("caller_unverified: no".into()),
                    _ => Ok(json!({"inTerminal": runs == Runs::InATerminal})),
                });
            }
            // What follows on the same connection tells whether it was passed on.
            let passed = !person || matches!(runs, Runs::Here | Runs::Outside);
            if passed {
                prop_assert_eq!(&peer.read_json()["t"], sends);
            }
            let marker = Uuid::from_u128(1000 + id as u128);
            // The refusal is made by the thread that read the answer: wait until it is done.
            let deadline = Instant::now() + T5;
            while !passed && session.pending.lock().unwrap().contains_key(&(id as u64 + 1)) {
                assert!(Instant::now() < deadline, "no refusal");
                std::thread::yield_now();
            }
            host.term_close(marker, Box::new(|_| {}));
            prop_assert_eq!(&peer.read_json()["terminal"], &json!(marker), "passed on for {:?}", runs);
        }
        broker.stop();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Bug: "try again" in a second window was refused while the first one was just trying, as
    /// the window did not know that attempt yet; and it could restart the connection to another
    /// computer that answered at the same address by then.
    #[test]
    fn trying_again_needs_the_same_settings_and_no_other_computer(
        links in 1usize..5, seen in any::<prop::sample::Index>(), edited in prop::bool::weighted(0.3),
        proven in prop::option::of(any::<bool>()),
    ) {
        let manager = Arc::new(Manager::new(test_config(Arc::new(NullObserver))));
        let broker = Broker::new("again".into(), &manager);
        let session = broker.session_from(Outbox::new(broker.assembly.clone()), Origin::Own);
        session.receive(ClientMessage::Hello {
            version: VERSION,
            profile_id: "again".into(),
            features: vec![],
        }).unwrap();
        let key = |n: u8| ottiri_protocol::ring::DeviceKeys::from_seeds(&[n; 32], &[n + 1; 32]).sign_key();
        let host = manager.test_publish_broker_target(
            crate::config::test_host("h_abcdefgh", "again"), key(1));
        let mut known = vec![host.input_target()];
        let mut keep = Vec::new();
        for _ in 0..links {
            let up = crate::handle::tests::connect_full(
                &host.sh, vec![], crate::link::LinkLimits::default(), &[]);
            known.push(host.input_target());
            keep.push(up);
        }
        if let Some(ours) = proven {
            let gen = known.last().unwrap().link_generation;
            let who = key(if ours { 1 } else { 5 });
            prop_assert!(host.sh.observe_identity(gen, who));
        }
        let mut expected = *seen.get(&known);
        expected.config_generation += u64::from(edited);
        host.sh.kick.store(false, Ordering::Release);
        for (request_id, operation) in [(1, BrokerOperation::Kick), (2, BrokerOperation::Watch { ttl_ms: 9000 })] {
            session.receive(ClientMessage::Request(Box::new(BrokerRequest {
                owner_epoch: broker.epoch,
                request_id,
                host: "h_abcdefgh".into(),
                canonical: key(1),
                expected,
                operation,
            }))).unwrap();
        }
        let done = !edited && proven != Some(false);
        prop_assert_eq!(host.sh.kick.load(Ordering::Acquire), done);
        prop_assert_eq!(host.sh.is_watched(), done);
        broker.stop();
    }
}
