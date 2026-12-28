//! A confirmed change of rights goes out only for what the person saw and agreed to.

use super::*;
use crate::hosts::Host;
use crate::types::{GrantorView, LinkView, RequestView, RequestedRightView, TerminalRefView};
use proptest::prelude::*;

/// Terminal `n`, request `n`.
fn t(n: usize) -> String {
    Uuid::from_u128(n as u128 + 1).to_string()
}
fn r(n: usize) -> String {
    Uuid::from_u128(n as u128 + 0x100).to_string()
}

fn at(n: usize) -> TerminalRefView {
    TerminalRefView {
        host: None,
        terminal: t(n),
    }
}

/// A link names one of four Terminals; the last is never listed.
const N: usize = 4;

fn right() -> impl Strategy<Value = RequestedRightView> {
    prop_oneof![
        4 => (prop::option::of((0..N, prop::bool::weighted(0.2))), any::<bool>()).prop_map(|(target, answer_prompts)| {
            RequestedRightView::Link {
                target: target.map(|(n, far)| TerminalRefView { host: far.then(|| "elsewhere".into()), ..at(n) }),
                target_hint: None,
                answer_prompts,
            }
        }),
        2 => Just(RequestedRightView::Control),
        1 => Just(RequestedRightView::RingRemove { device: "old".into(), expires_at_ms: 9 }),
        1 => Just(RequestedRightView::Other { kind: "new".into() }),
    ]
}

fn terminal(n: usize) -> impl Strategy<Value = TerminalView> {
    let rights = (
        prop::collection::btree_map(0..N, any::<bool>(), 0..3),
        any::<bool>(),
        prop::collection::btree_map(0..2usize, right(), 0..3),
    )
        .prop_map(|(links, control, requests)| RightsView {
            links: links
                .into_iter()
                .map(|(n, answer_prompts)| LinkView {
                    target: at(n),
                    answer_prompts,
                    by: GrantorView::Desktop,
                    at_ms: 0,
                })
                .collect(),
            inbound: vec![],
            control,
            requests: requests
                .into_iter()
                .map(|(n, right)| RequestView {
                    id: r(n),
                    right,
                    reason: None,
                    at_ms: 0,
                })
                .collect(),
            answered: vec![],
        });
    (
        prop::bool::weighted(0.85),
        prop::bool::weighted(0.15),
        prop::option::weighted(0.85, rights),
    )
        .prop_map(move |(agent, ended, rights)| {
            let info: ottiri_protocol::msg::TerminalInfo =
                serde_json::from_value(serde_json::json!({
                    "terminal": t(n), "spec": {"cwd": "/p"}, "meta": {}, "createdAtMs": 1,
                    "pid": null, "exitCode": null
                }))
                .unwrap();
            let mut v = TerminalView::from(&info);
            v.agent = agent.then(|| "claude".to_string());
            v.exit_code = ended.then_some(0);
            v.rights = rights;
            v
        })
}

fn list() -> impl Strategy<Value = Vec<TerminalView>> {
    (terminal(0), terminal(1), terminal(2)).prop_map(|(a, b, c)| vec![a, b, c])
}

fn change() -> impl Strategy<Value = RightsChangeView> {
    use RightsChangeView::*;
    let on = any::<bool>();
    prop_oneof![
        1 => (0..N, on).prop_map(|(n, answer_prompts)| LinkAdd {
            target: t(n),
            answer_prompts
        }),
        1 => (0..N, on).prop_map(|(n, answer_prompts)| LinkSetAnswer {
            target: t(n),
            answer_prompts
        }),
        1 => (0..N).prop_map(|n| LinkRemove { target: t(n) }),
        1 => on.prop_map(|on| Control { on }),
        4 => (0..2usize, prop::option::of(0..N), on).prop_map(|(q, n, answer_prompts)| Grant {
            request: r(q),
            target: n.map(t),
            answer_prompts,
        }),
        1 => (0..2usize).prop_map(|q| Decline { request: r(q) }),
    ]
}

/// Whether the change does what it says, on `list` as it is now.
fn makes_sense(list: &[TerminalView], holder: usize, c: &RightsChangeView) -> bool {
    use RightsChangeView::*;
    let runs = |id: &str| {
        list.iter()
            .any(|x| x.id == id && x.agent.is_some() && x.exit_code.is_none())
    };
    if !runs(&t(holder)) {
        return false;
    }
    let none = RightsView {
        links: vec![],
        inbound: vec![],
        control: false,
        requests: vec![],
        answered: vec![],
    };
    let has = list[holder].rights.as_ref().unwrap_or(&none);
    let link = |id: &str| has.links.iter().find(|l| l.target.terminal == *id);
    let partner = |id: &str| *id != t(holder) && runs(id);
    match c {
        LinkAdd { target, .. } => partner(target) && link(target).is_none(),
        LinkSetAnswer {
            target,
            answer_prompts,
        } => partner(target) && link(target).is_some_and(|l| l.answer_prompts != *answer_prompts),
        LinkRemove { target } => link(target).is_some(),
        Control { on } => has.control != *on,
        Decline { request } => has.requests.iter().any(|q| q.id == *request),
        Grant {
            request, target, ..
        } => match has
            .requests
            .iter()
            .find(|q| q.id == *request)
            .map(|q| &q.right)
        {
            Some(RequestedRightView::Link { target: named, .. }) => match (target, named) {
                (Some(picked), _) => partner(picked),
                (None, Some(n)) => n.host.is_none() && partner(&n.terminal),
                (None, None) => false,
            },
            Some(RequestedRightView::Control) => target.is_none(),
            _ => false,
        },
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    // Bug: a right was given although the list had changed since the person confirmed it: the
    // Terminal had ended, the request was withdrawn, or the right was there already. And a
    // request to remove a device, or of a kind this phone does not know, was given as Control.
    #[test]
    fn a_change_goes_out_only_on_what_was_confirmed(
        shown in list(),
        later in prop::option::weighted(0.3, list()),
        holder in 0..3usize,
        c in change(),
        other_session in prop::bool::weighted(0.1),
    ) {
        let mut host = Host::listed_for_test(shown.clone(), 4);
        let basis = RightsBasis {
            session_epoch: if other_session { 3 } else { 4 },
            rights_revision: host.rights_revision(),
        };
        if let Some(l) = &later {
            host.relist_for_test(l.clone());
        }
        let facts = |l: &[TerminalView]| l.iter().map(|x| (x.agent.clone(), x.exit_code, x.rights.clone())).collect::<Vec<_>>();
        let same = later.as_ref().is_none_or(|l| facts(l) == facts(&shown));
        let ok = !other_session && same && makes_sense(&shown, holder, &c);
        prop_assert_eq!(fence(&host, basis, &t(holder), &c).is_ok(), ok);
    }

    // Bug: a confirmation counted for another change than the one that was read out.
    #[test]
    fn a_confirmation_is_for_one_change(a in change(), other in prop::option::of(change()), ha in "[ab]{0,2}", hb in "[ab]{0,2}", xa in "[ab]{0,2}", xb in "[ab]{0,2}") {
        let b = other.unwrap_or(a.clone());
        let same = a == b && ha == hb && xa == xb;
        prop_assert_eq!(digest(&xa, &ha, &a) == digest(&xb, &hb, &b), same);
    }
}
