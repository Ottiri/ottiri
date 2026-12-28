//! Properties of the rights records that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, join, list, shell, there, Bench};
use super::*;
use ottiri_protocol::agent_control::{RightRequest, REQUEST_TTL_MS};
use proptest::prelude::*;

const SHELL: usize = 3;

/// Three agent Terminals and a shell.
fn four() -> (Bench, Vec<Arc<Terminal>>) {
    let b = bench();
    let ts = (0..4)
        .map(|n| {
            list(
                &b.d,
                id(n),
                if n == SHELL {
                    shell()
                } else {
                    agent("claude", None)
                },
            )
        })
        .collect();
    (b, ts)
}

/// Both records of every Link on this Host agree, and a shell has no rights.
fn both_ends_agree(reg: &Registry) -> Result<(), TestCaseError> {
    for t in reg.terminals.values() {
        let (r, me) = (t.rights(), TerminalRef::local(t.id));
        if !is_agent(&t.spec()) {
            prop_assert!(r.links.is_empty() && !r.control);
        }
        for l in r.links.iter().filter(|l| l.target.is_local()) {
            let other = reg.terminals.get(&l.target.terminal).map(|o| o.rights());
            let there = other.and_then(|o| o.inbound_from(&me).cloned());
            prop_assert_eq!(there.map(|i| i.answer_prompts), Some(l.answer_prompts));
        }
        for l in r.inbound.iter().filter(|l| l.holder.is_local()) {
            let other = reg.terminals.get(&l.holder.terminal).map(|o| o.rights());
            prop_assert!(other.is_some_and(|o| o.link_to(&me).is_some()));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
enum Step {
    Change(usize, RightsChange),
    Close(usize),
    /// Saves fail from here on, or work again.
    Saves(bool),
}

fn step() -> impl Strategy<Value = Step> {
    let change = (0usize..4, any::<bool>(), 0usize..4).prop_map(|(t, answer_prompts, kind)| {
        let target = TerminalRef::local(id(t));
        match kind {
            0 | 1 => RightsChange::LinkAdd {
                target,
                answer_prompts,
            },
            2 => RightsChange::LinkSetAnswer {
                target,
                answer_prompts,
            },
            _ => RightsChange::LinkRemove { target },
        }
    });
    let control = any::<bool>().prop_map(|on| RightsChange::Control { on });
    prop_oneof![
        8 => (0usize..4, change).prop_map(|(t, c)| Step::Change(t, c)),
        2 => (0usize..4, control).prop_map(|(t, c)| Step::Change(t, c)),
        1 => (0usize..4).prop_map(Step::Close),
        2 => any::<bool>().prop_map(Step::Saves),
    ]
}

fn request(right: RequestedRight, at_ms: u64) -> RightRequest {
    RightRequest {
        id: id(900),
        right,
        reason: None,
        at_ms,
    }
}

fn inbound(holder: TerminalRef, answer_prompts: bool) -> InboundLink {
    InboundLink {
        holder,
        answer_prompts,
        by: Grantor::Desktop,
        at_ms: 1,
        rev: 0,
        write: None,
        control: None,
    }
}

fn outbound(target: TerminalRef, answer_prompts: bool, at_ms: u64) -> Link {
    Link {
        target,
        answer_prompts,
        by: Grantor::Desktop,
        at_ms,
    }
}

proptest! {
    #![proptest_config(few(48))]
    /// Bug: a right took effect although saving it had failed, and closing a Terminal left the
    /// other half of its Links. A change that fails changes nothing; after any change both
    /// records of a Link agree.
    #[test]
    fn a_failed_change_changes_nothing_and_both_ends_agree(steps in prop::collection::vec(step(), 1..20)) {
        let (b, ts) = four();
        join(&b.d, &[1]);
        let mut reg = b.d.reg.lock().unwrap();
        let mut broken = false;
        for s in steps {
            match s {
                Step::Saves(ok) => { broken = !ok; b.break_saves(broken); }
                Step::Close(n) => {
                    let undo = on_closed(&reg, id(n));
                    if broken {
                        undo.rollback();
                    } else {
                        reg.terminals.remove(&id(n));
                    }
                }
                Step::Change(n, c) => {
                    if !reg.terminals.contains_key(&id(n)) {
                        continue;
                    }
                    let before: Vec<_> = ts.iter().map(|t| t.rights()).collect();
                    let held = reg.peer.held.clone();
                    let done = change(&b.d, &mut reg, &Grantor::Desktop, &ts[n], c.clone());
                    let now: Vec<_> = ts.iter().map(|t| t.rights()).collect();
                    if done.is_err() || broken {
                        prop_assert_eq!(now, before, "{:?} was refused", c);
                        prop_assert_eq!(&reg.peer.held, &held);
                    }
                }
            }
            both_ends_agree(&reg)?;
        }
    }

    /// Bug: after a restart a Link could be there on one side only: the holder showed a right that
    /// did not work, or the target honoured one that nobody saw. Whatever the records hold, both
    /// ends agree after a restore, and the target's record decides.
    #[test]
    fn a_restore_makes_both_ends_agree(
        links in prop::collection::vec((0usize..4, 0usize..5, any::<bool>()), 0..8),
        ins in prop::collection::vec((0usize..4, 0usize..5, any::<bool>()), 0..8),
        control in prop::collection::vec(any::<bool>(), 4),
    ) {
        let (b, ts) = four();
        for (n, t) in ts.iter().enumerate() {
            let mut r = TerminalRights { control: control[n], ..Default::default() };
            for (_, to, a) in links.iter().filter(|l| l.0 == n && l.1 != n) {
                let to = TerminalRef::local(id(*to));
                if r.link_to(&to).is_none() {
                    r.links.push(outbound(to, *a, 1));
                }
            }
            for (_, from, a) in ins.iter().filter(|l| l.0 == n && l.1 != n) {
                let from = TerminalRef::local(id(*from));
                if r.inbound_from(&from).is_none() {
                    r.inbound.push(inbound(from, *a));
                }
            }
            t.set_rights(r);
        }
        let reg = b.d.reg.lock().unwrap();
        let before: Vec<_> = ts.iter().map(|t| t.rights()).collect();
        sweep_restored(&reg);
        both_ends_agree(&reg)?;
        prop_assert!(ts[SHELL].rights().is_empty());
        for (n, t) in ts.iter().enumerate() {
            // Nothing was given that the target's record did not have.
            for l in t.rights().inbound {
                prop_assert!(before[n].inbound.contains(&l));
            }
        }
        prop_assert!(!sweep_restored(&reg));
    }

    /// Bug: granting a request for a Link gave Answer prompts because the agent had asked for it,
    /// and granting one without it took it away from a Link that had it. Only the person's
    /// choice counts, and it only ever adds.
    #[test]
    fn a_grant_gives_answer_prompts_only_when_the_person_chose_it(
        (asked, chosen, names) in any::<(bool, bool, bool)>(),
        had in prop::option::of(any::<bool>()),
        picked in 1usize..3,
    ) {
        let (b, ts) = four();
        let mut reg = b.d.reg.lock().unwrap();
        if let Some(answer_prompts) = had {
            let c = RightsChange::LinkAdd { target: TerminalRef::local(id(picked)), answer_prompts };
            change(&b.d, &mut reg, &Grantor::Desktop, &ts[0], c).unwrap();
        }
        let mut r = ts[0].rights();
        r.requests.push(request(RequestedRight::Link {
            target: names.then(|| TerminalRef::local(id(3 - picked))),
            target_hint: Some("x".into()),
            answer_prompts: asked,
        }, now_ms()));
        ts[0].set_rights(r);
        let r = change(&b.d, &mut reg, &Grantor::Desktop, &ts[0], RightsChange::Grant {
            request: id(900), target: Some(TerminalRef::local(id(picked))), answer_prompts: chosen,
        }).unwrap();
        prop_assert_eq!(r.links.len(), 1);
        prop_assert_eq!(&r.links[0].target, &TerminalRef::local(id(picked)));
        prop_assert_eq!(r.links[0].answer_prompts, chosen || had == Some(true));
        prop_assert_eq!(r.answered.last().map(|a| a.state), Some(RequestState::Given));
        both_ends_agree(&reg)?;
    }

    /// Bug: "this request was granted on another Host" was believed for any request, so one for
    /// Control or for removing a device was shown as given though nothing had happened. It holds
    /// only for a Link that is recorded here.
    #[test]
    fn granted_elsewhere_needs_the_link_it_speaks_of(
        kind in 0usize..4,
        copies in prop::collection::btree_set(0usize..3, 0..3),
        named in prop::option::of(0usize..3),
        said in prop::option::of(0usize..3),
        local: bool,
    ) {
        let (b, ts) = four();
        let at = |n: usize| if local { TerminalRef::local(id(n)) } else { there(1, n) };
        let right = match kind {
            0 => RequestedRight::Control,
            1 => RequestedRight::Other { kind: "new".into() },
            2 => RequestedRight::RingRemove {
                member: ottiri_protocol::ring_admin::RemovalMember {
                    key: "k".into(), name: "n".into(), role: "daemon".into(), kind: "daemon".into(),
                },
                enrollment: "e".into(), ring: "r".into(), expires_at_ms: u64::MAX, removal: id(901),
            },
            _ => RequestedRight::Link { target: named.map(at), target_hint: None, answer_prompts: false },
        };
        let r = TerminalRights {
            links: copies.iter().map(|n| outbound(at(*n), false, 1)).collect(),
            requests: vec![request(right, now_ms())],
            ..Default::default()
        };
        ts[0].set_rights(r.clone());
        let mut reg = b.d.reg.lock().unwrap();
        let done = change(&b.d, &mut reg, &Grantor::Desktop, &ts[0],
            RightsChange::GrantGiven { request: id(900), target: said.map(at) });
        let ok = kind == 3 && !local && said.or(named).is_some_and(|n| copies.contains(&n));
        prop_assert_eq!(done.is_ok(), ok);
        prop_assert_eq!(ts[0].rights().requests.is_empty(), ok);
        prop_assert_eq!(ts[0].rights().links, r.links);
    }

    /// Bug: another Host's list of Links, asked for before a Link was given again, took away the
    /// new one. Only a Link exactly as it was before the question goes.
    #[test]
    fn an_old_answer_removes_only_the_links_it_was_about(
        links in prop::collection::vec((0usize..6, any::<bool>(), 0u64..3), 0..8),
        seen in prop::collection::vec((0usize..6, any::<bool>(), 0u64..3), 0..8),
        keep in prop::collection::btree_set(0usize..6, 0..4),
    ) {
        let (b, ts) = four();
        let of = |v: &[(usize, bool, u64)]| -> Vec<Link> {
            v.iter().map(|(n, a, at)| outbound(there(1, *n), *a, *at)).collect()
        };
        let (links, seen) = (of(&links), of(&seen));
        ts[0].set_rights(TerminalRights { links: links.clone(), ..Default::default() });
        let keep: Vec<Uuid> = keep.into_iter().map(id).collect();
        let reg = b.d.reg.lock().unwrap();
        let n = drop_copies(&b.d, &reg, id(0), &seen, &keep).unwrap();
        let left: Vec<Link> = links.iter()
            .filter(|l| keep.contains(&l.target.terminal) || !seen.contains(l))
            .cloned()
            .collect();
        prop_assert_eq!(n, links.len() - left.len());
        prop_assert_eq!(ts[0].rights().links, left);
    }

    /// Bug: rights were not counted in the size of the list of Terminals, so enough of them made a
    /// list no client could read. Every change keeps each entry and the list within its bound.
    #[test]
    fn rights_keep_the_list_within_its_bound(
        (more, more_in_all) in (0usize..1500, 0usize..3000),
        steps in prop::collection::vec((0usize..3, 0usize..12), 1..30),
    ) {
        let mut b = bench();
        let one = list(&b.d, id(0), agent("claude", None)).entry_bytes();
        b.d.reg.lock().unwrap().terminals.clear();
        let (entry, all) = (one + more, 3 * one + more_in_all);
        (b.cfg().max_terminal_bytes, b.cfg().max_list_bytes) = (entry, all);
        let ts: Vec<_> = (0..3).map(|n| list(&b.d, id(n), agent("claude", None))).collect();
        let mut reg = b.d.reg.lock().unwrap();
        for (n, to) in steps {
            let _ = change(&b.d, &mut reg, &Grantor::Desktop, &ts[n], RightsChange::LinkAdd {
                target: there(1, to), answer_prompts: true,
            });
            let real = |t: &Arc<Terminal>| serde_json::to_vec(&t.rights()).unwrap().len();
            prop_assert!(ts.iter().all(|t| t.rights().is_empty() || one + real(t) <= entry));
            let sum: usize = ts.iter().filter(|t| !t.rights().is_empty()).map(real).sum();
            prop_assert!(3 * one + sum <= all);
        }
    }

    /// Bug: a request nobody answered vanished, and the agent could not tell how it had ended; one
    /// for removing a device came back after a restart. Each stays readable as expired.
    #[test]
    fn a_request_that_ends_by_itself_says_so(
        old: bool, removal: bool, restart: bool, age in 0u64..REQUEST_TTL_MS / 2,
    ) {
        let (b, ts) = four();
        let right = if removal {
            RequestedRight::RingRemove {
                member: ottiri_protocol::ring_admin::RemovalMember {
                    key: "k".into(), name: "n".into(), role: "daemon".into(), kind: "daemon".into(),
                },
                enrollment: "e".into(), ring: "r".into(), expires_at_ms: u64::MAX, removal: id(901),
            }
        } else {
            RequestedRight::Control
        };
        let at = now_ms() - age - if old { REQUEST_TTL_MS } else { 0 };
        ts[0].set_rights(TerminalRights { requests: vec![request(right, at)], ..Default::default() });
        let reg = b.d.reg.lock().unwrap();
        if restart {
            sweep_restored(&reg);
        } else {
            sweep_requests(&b.d, &reg);
        }
        let r = ts[0].rights();
        // Older than its answer is kept: gone altogether.
        let ends = old || (restart && removal);
        prop_assert_eq!(r.requests.is_empty(), ends);
        if ends {
            prop_assert_eq!(r.answered.last().map(|a| (a.id, a.state)), Some((id(900), RequestState::Expired)));
        }
    }
}
