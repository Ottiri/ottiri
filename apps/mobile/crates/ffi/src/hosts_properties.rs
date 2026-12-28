//! What the phone shows of a computer: only what that computer says now, or marked as old.

use super::*;
use crate::types::{PresenceView, RosterRole};
use ottiri_protocol::cap;
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Step {
    Opening,
    /// Its hello: whether it keeps rights, and whether it shows them to a phone.
    Ready(bool, bool),
    /// A list: for each Terminal whether it holds Control, has ended, and its title (its status goes with it).
    List(Vec<(bool, bool, u8)>),
    /// The session went away, or failed.
    Lost(bool),
    Refused,
    /// No common protocol, on the connection that began at this time.
    TooOld(u64),
    /// The computer is on the Relay since this time (`None`: it is not there).
    Seen(Option<u64>),
    RelayAgain,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        2 => Just(Step::Opening),
        4 => (any::<bool>(), any::<bool>()).prop_map(|(a, b)| Step::Ready(a, b)),
        6 => prop::collection::vec((any::<bool>(), any::<bool>(), 0..2u8), 0..3).prop_map(Step::List),
        1 => any::<bool>().prop_map(Step::Lost),
        1 => Just(Step::Refused),
        2 => (1..3u64).prop_map(Step::TooOld),
        2 => prop::option::of(1..3u64).prop_map(Step::Seen),
        1 => Just(Step::RelayAgain),
    ]
}

fn member() -> MemberView {
    MemberView {
        sign_key: "k".into(),
        name: "h".into(),
        role: RosterRole::Daemon,
        presence: PresenceView::Unknown,
        is_me: false,
    }
}

fn too_old() -> Mismatch {
    Mismatch {
        ours: ottiri_protocol::PROTOCOL,
        theirs: ottiri_protocol::msg::ProtocolRange { min: 1, max: 1 },
    }
}

fn online(since: u64) -> MemberPresence {
    MemberPresence::Online {
        since: Some(since),
        foreground_until: None,
    }
}

type Row = (String, Option<i32>, Option<RightsView>);

fn rows(l: &[TerminalView]) -> Vec<Row> {
    l.iter()
        .map(|t| (t.id.clone(), t.exit_code, t.rights.clone()))
        .collect()
}

proptest! {
    // Bug: Terminals of an earlier connection counted as current, so a tap went to one that
    // was gone; a computer that refused the phone kept showing them.
    // Bug: rights were shown from a computer that does not send a phone the whole of them.
    // Bug: "update Ottiri" stayed after the computer had been updated.
    #[test]
    fn a_computer_shows_what_it_said_on_this_connection(steps in prop::collection::vec(step(), 1..25)) {
        let mut h = Host::new();
        let control = RightsView { links: vec![], inbound: vec![], control: true, requests: vec![], answered: vec![] };
        let (mut ready, mut listed, mut shows, mut old) = (false, false, false, None::<u64>);
        for s in steps {
            let (before, rev, lists) = (rows(h.known_terminals()), h.rights_revision(), h.lists);
            match s {
                // A worker runs only while no "update Ottiri" stands.
                Step::Opening | Step::Ready(..) | Step::List(_) | Step::Lost(_) | Step::TooOld(_) if old.is_some() => continue,
                Step::Opening => {
                    h.set_session(HostSession::Opening);
                    (ready, listed) = (false, false);
                }
                Step::Ready(keeps, projects) => {
                    let mut capabilities = vec![];
                    if keeps { capabilities.push(cap::AGENT_CONTROL.to_string()); }
                    if projects { capabilities.push(cap::TERM_RIGHTS_MOBILE.to_string()); }
                    // A new session begins with `Opening` in the product.
                    h.set_session(HostSession::Opening);
                    h.daemon = Some(DaemonInfo { version: "1".into(), protocol: 1, capabilities });
                    h.set_session(HostSession::Ready);
                    (ready, listed, shows) = (true, false, keeps && projects);
                }
                Step::List(l) => {
                    if !ready { continue; }
                    let list: Vec<TerminalView> = l.iter().enumerate().map(|(i, (holds, ended, title))| {
                        let info: ottiri_protocol::msg::TerminalInfo = serde_json::from_value(serde_json::json!({
                            "terminal": uuid::Uuid::from_u128(i as u128), "spec": {"cwd": "/p"}, "meta": {},
                            "createdAtMs": 1, "pid": null, "exitCode": null
                        })).unwrap();
                        let mut t = TerminalView::from(&info);
                        t.exit_code = ended.then_some(0);
                        t.title = Some(title.to_string());
                        t.agent_status = (*title == 1).then_some(AgentState::Working);
                        t.rights = holds.then(|| control.clone());
                        t
                    }).collect();
                    h.install_list(list, 1);
                    listed = true;
                    let shown = rows(h.known_terminals());
                    prop_assert!(shown.iter().zip(&l).all(|(r, (holds, ..))| r.2.is_some() == (shows && *holds)));
                    // What was confirmed stands exactly while nothing of it changed.
                    prop_assert_eq!(h.rights_revision() != rev, shown != before);
                    prop_assert_eq!(h.lists, lists + 1);
                }
                Step::Lost(failed) => {
                    h.set_session(if failed { HostSession::Failed { reason: "x".into() } } else { HostSession::Offline });
                    (ready, listed) = (false, false);
                }
                Step::Refused => {
                    if old.is_some() { continue; }
                    h.refused("gone".into());
                    (ready, listed) = (false, false);
                    prop_assert!(h.known_terminals().is_empty());
                    prop_assert!(h.view(member()).synced_at_ms.is_none());
                }
                Step::TooOld(since) => {
                    h.set_session(needs_update(too_old(), "0.1".into()));
                    h.daemon = None;
                    h.latched = Some(Some(since));
                    (ready, listed, old) = (false, false, Some(since));
                }
                Step::Seen(since) => {
                    let p = match since {
                        Some(s) => online(s),
                        None => MemberPresence::Unreachable { at: None },
                    };
                    h.presence_changed(&p);
                    if old.is_some() && old != since { old = None; }
                }
                Step::RelayAgain => {
                    h.relay_connected();
                    old = None;
                }
            }
            prop_assert_eq!(matches!(h.session, HostSession::NeedsUpdate { .. }), old.is_some());
            prop_assert_eq!(h.current_terminals().is_some(), ready && listed);
            let v = h.view(member());
            prop_assert_eq!(v.stale, v.synced_at_ms.is_some() && !(ready && listed));
            for t in h.known_terminals() {
                prop_assert_eq!(h.current_terminal(&t.id).is_some(), ready && listed);
            }
        }
    }
}

proptest! {
    // Bug: a computer was shown with the number of a part inside it, not with its Ottiri.
    #[test]
    fn a_computer_is_named_by_its_build(version in "[1-9]\\.[0-9]", commit in "[0-9a-f]{12}", day in 0..28u64, built: bool) {
        let ClientMsg::Hello(mut h) = mobile_hello(ottiri_protocol::PROTOCOL, &version) else { unreachable!() };
        // 1 December 2026, in UTC.
        let time = 1_796_083_200 + day * 86_400;
        let date = format!("2026-12-{:02}", day + 1);
        h.build = built.then(|| ottiri_protocol::build::BuildId { commit: commit.clone(), dirty: None, time });
        let shown = shown_version(&h);
        if built {
            prop_assert!(shown.contains(&commit) && shown.contains(&date));
        } else {
            prop_assert_eq!(shown, version);
        }
    }
}
