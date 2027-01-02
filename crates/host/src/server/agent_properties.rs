//! Properties of links and reports of agents that fixed bugs left behind.

use super::super::outbox::Outbox;
use super::super::property_kit::{agent, bench, few, id, list, shell};
use super::super::registry::Peer;
use super::super::Role;
use super::*;
use proptest::prelude::*;

proptest! {
    #![proptest_config(few(96))]
    /// Bug: a link of a session on another Host opened a browser there. It goes to the Desktop
    /// on which that Terminal was used last, to no other device, and else nowhere.
    #[test]
    fn a_link_opens_where_its_terminal_is_used(
        conns in prop::collection::vec((0usize..4, prop::bool::weighted(0.8)), 1..5),
        reports in prop::collection::vec((0usize..5, prop::sample::select(vec![0usize, 0, 0, 1, 2])), 0..8),
        old_run in prop::bool::weighted(0.1),
        url in prop::sample::select(vec!["https://a.b/c", "https://a.b/c", "http://a.b", "file:///etc/passwd", "javascript:x"]),
    ) {
        let b = bench();
        let t = list(&b.d, id(0), agent("claude", None));
        list(&b.d, id(1), shell());
        let mut obs = Vec::new();
        for (n, (role, open_url)) in conns.iter().enumerate() {
            let role = [Role::Desktop, Role::Desktop, Role::Desktop, Role::Mobile][*role];
            let ob = Outbox::new(1 << 20, 1 << 21, None);
            obs.push((ob.clone(), role, *open_url));
            let peer = Peer { ob, role, open_url: *open_url, ring_admin: false };
            b.d.reg.lock().unwrap().conns.insert(n as u64, peer);
        }
        // Who uses Terminal 0, the last one last.
        let mut users: Vec<usize> = Vec::new();
        for (conn, what) in reports {
            let Some((_, role, _)) = obs.get(conn) else { continue };
            b.d.push.attend(conn as u64, *role, id(100 + conn), &[id(what)][..usize::from(what < 2)], 30_000);
            if *role == Role::Desktop {
                users.retain(|u| *u != conn);
                if what == 0 { users.push(conn); }
            }
        }
        let run = t.run + u64::from(old_run);
        let sent = open_url(&b.d, id(0), run, url);
        let to = users.iter().rev().find(|u| obs[**u].2).copied()
            .filter(|_| !old_run && url.starts_with("http"));
        prop_assert_eq!(sent.is_ok(), to.is_some(), "{:?}", sent);
        for (n, (ob, _, _)) in obs.iter().enumerate() {
            prop_assert_eq!(ob.take_all().len(), usize::from(to == Some(n)));
        }
    }

    /// Bug: when Claude Code went to another session, the report of the old one's end marked the
    /// agent as ended. A report that only names a session changes no status, nor does one of
    /// a process before the present one.
    #[test]
    fn a_report_that_only_names_a_session_changes_no_status(
        steps in prop::collection::vec((0usize..4, any::<bool>(), prop::bool::weighted(0.2)), 1..8),
    ) {
        let b = bench();
        let t = list(&b.d, id(0), agent("claude", Some("old")));
        t.reset_status_for_test();
        let ob = Outbox::new(1 << 20, 1 << 21, None);
        for (n, (status, link_only, old)) in steps.into_iter().enumerate() {
            let status = [
                AgentStatus::Working, AgentStatus::NeedsYou, AgentStatus::Finished,
                AgentStatus::Ended,
            ][status];
            let before = t.agent_status();
            let sid = format!("0198a000-0000-7000-8000-{n:012}");
            let waiting = t.pending_link().map(|p| p.sid);
            on_event(&b.d, &ob, None, id(0), t.run + u64::from(old), status, SessionReport {
                session: Some(sid.clone()), reason: None, incarnation: None, seq: None,
                link_only, cwd: None, background: vec![], aside: false, turn: None,
            });
            if link_only || old {
                prop_assert_eq!(t.agent_status(), before);
            } else if before == Some(AgentStatus::Ended) {
                // Final for the run.
                prop_assert_eq!(t.agent_status(), before);
            } else {
                prop_assert_eq!(t.agent_status(), Some(status));
            }
            let now = t.pending_link().map(|p| p.sid);
            prop_assert_eq!(now, if old { waiting } else { Some(sid) });
        }
    }
}
