//! Properties of rights across Hosts that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, host, id, join, list, there};
use super::*;
use ottiri_protocol::peer::ControlOutcome;
use proptest::prelude::*;
use proptest::sample::Index;

#[derive(Clone, Debug)]
enum Op {
    Add(bool),
    Answer(bool),
    Remove { person: bool },
}

/// One write of a Desktop or a Peer: a new one at the revision it read, one `behind` that, or
/// one it sent before (delayed, or again after a lost answer).
#[derive(Clone, Debug)]
enum Sent {
    New { op: Op, behind: u64 },
    Again(Index),
}

fn sent() -> impl Strategy<Value = Sent> {
    let op = prop_oneof![
        3 => any::<bool>().prop_map(Op::Add),
        2 => any::<bool>().prop_map(Op::Answer),
        3 => any::<bool>().prop_map(|person| Op::Remove { person }),
    ];
    prop_oneof![
        3 => (op, prop_oneof![4 => Just(0u64), 1 => 1u64..3])
            .prop_map(|(op, behind)| Sent::New { op, behind }),
        2 => any::<Index>().prop_map(Sent::Again),
    ]
}

fn write(
    r: &mut TerminalRights,
    h: &TerminalRef,
    op: &Op,
    w: &PeerWrite,
) -> Result<Wrote, AgentError> {
    match op {
        Op::Add(answer) => inbound_add(r, h, *answer, Grantor::Desktop, None, w),
        Op::Answer(answer) => inbound_set_answer(r, h, *answer, w),
        Op::Remove { person } => inbound_remove(r, h, w, *person),
    }
}

proptest! {
    /// Bug: a write across Hosts that arrived late, or again, took effect: a removed Link came
    /// back, or Answer prompts went on after the person had turned it off. A write counts only at
    /// the revision it names, and a revision never goes back.
    #[test]
    fn a_late_or_repeated_write_never_undoes_a_newer_one(
        steps in prop::collection::vec((0usize..3, sent()), 1..40),
    ) {
        let mut r = TerminalRights::default();
        let mut log: Vec<(usize, Op, PeerWrite)> = Vec::new();
        for (n, (holder, s)) in steps.into_iter().enumerate() {
            let (holder, op, w) = match s {
                Sent::New { op, behind } => {
                    let expect = slot(&r, &there(0, holder)).rev.saturating_sub(behind);
                    let w = PeerWrite { id: Uuid::from_u128(n as u128 + 1), expect };
                    log.push((holder, op.clone(), w));
                    (holder, op, w)
                }
                Sent::Again(i) if !log.is_empty() => i.get(&log).clone(),
                Sent::Again(_) => continue,
            };
            let h = there(0, holder);
            let (before, at) = (r.clone(), slot(&r, &h));
            let done = write(&mut r, &h, &op, &w);
            let now = slot(&r, &h);
            match done {
                Ok(Wrote::Applied) => {
                    prop_assert_eq!(at.rev, w.expect, "applied at another revision");
                    prop_assert_eq!(now, Revision { rev: at.rev + 1, write: Some(w.id) });
                    let places = r.inbound.iter().filter(|l| l.holder == h).count()
                        + r.removed.iter().filter(|t| t.holder == h).count();
                    prop_assert_eq!(places, 1, "a holder takes one place");
                    match op {
                        Op::Add(on) | Op::Answer(on) => {
                            prop_assert_eq!(r.inbound_from(&h).map(|l| l.answer_prompts), Some(on));
                        }
                        Op::Remove { .. } => prop_assert!(r.inbound_from(&h).is_none()),
                    }
                }
                Ok(Wrote::Unchanged) => {
                    // Its own repeat, or a Peer's removal of what is not there now; never one that came late.
                    let nothing = matches!(op, Op::Remove { person: false }) && at.rev == w.expect;
                    prop_assert!(at.write == Some(w.id) || nothing, "said to be done: {:?}", op);
                    prop_assert_eq!(&r, &before);
                }
                Err(e) => {
                    prop_assert!(at.rev == 0 || at.write != Some(w.id), "the repeat of what counts now is no conflict");
                    prop_assert_eq!(e.code, ErrorCode::Conflict);
                    prop_assert_eq!(&r, &before);
                }
            }
            prop_assert!(now.rev >= at.rev);
        }
    }

    /// Bug: a removal that found no Link wrote nothing, so the Link a Desktop had given just
    /// before landed after its own removal. A person's removal leaves a barrier; a Peer's takes no
    /// place in the record.
    #[test]
    fn a_removal_without_a_link_stops_the_late_add(held in 0usize..4, person: bool) {
        let mut r = TerminalRights::default();
        let h = there(0, 0);
        let w = |n: usize, expect| PeerWrite { id: Uuid::from_u128(n as u128), expect };
        let mut rev = 0;
        for n in 0..held {
            inbound_add(&mut r, &h, false, Grantor::Desktop, None, &w(10 + n, rev)).unwrap();
            inbound_remove(&mut r, &h, &w(20 + n, rev + 1), true).unwrap();
            rev += 2;
        }
        let before = r.clone();
        inbound_remove(&mut r, &h, &w(1, rev), person).unwrap();
        if person {
            prop_assert!(inbound_add(&mut r, &h, true, Grantor::Desktop, None, &w(2, rev)).is_err());
            prop_assert!(r.inbound.is_empty());
        } else {
            prop_assert_eq!(r, before);
        }
    }
}

proptest! {
    #![proptest_config(few(16))]
    /// Bug: at the bound the oldest removal records were dropped, and with them the barrier: a
    /// write from before such a removal made the Link again. No record is dropped for a new one.
    #[test]
    fn a_full_record_refuses_new_holders_and_keeps_every_barrier(
        extra in 1usize..40,
        removed in prop::collection::vec(any::<bool>(), SLOTS_MAX),
        probe in 0..SLOTS_MAX,
    ) {
        let mut r = TerminalRights::default();
        let w = |n: usize, expect| PeerWrite { id: Uuid::from_u128(n as u128 + 1), expect };
        for (n, gone) in removed.iter().enumerate() {
            inbound_add(&mut r, &there(0, n), false, Grantor::Desktop, None, &w(n, 0)).unwrap();
            if *gone {
                inbound_remove(&mut r, &there(0, n), &w(10_000 + n, 1), true).unwrap();
            }
        }
        let full = r.clone();
        for n in SLOTS_MAX..SLOTS_MAX + extra {
            let e = inbound_add(&mut r, &there(0, n), false, Grantor::Desktop, None, &w(n, 0));
            prop_assert_eq!(e.unwrap_err().code, ErrorCode::LimitReached);
            let e = inbound_remove(&mut r, &there(0, n), &w(n, 0), true);
            prop_assert_eq!(e.unwrap_err().code, ErrorCode::LimitReached);
        }
        prop_assert_eq!(&r, &full);
        let late = inbound_add(&mut r, &there(0, probe), true, Grantor::Desktop, None, &w(90_000, 0));
        prop_assert_eq!(late.unwrap_err().code, ErrorCode::Conflict);
        prop_assert_eq!(&r, &full);
        // Who has a place keeps it: the next write there goes through.
        let h = there(0, probe);
        let next = w(90_001, slot(&r, &h).rev);
        let done = if removed[probe] {
            inbound_add(&mut r, &h, true, Grantor::Desktop, None, &next)
        } else {
            inbound_remove(&mut r, &h, &next, true)
        };
        prop_assert_eq!(done.unwrap(), Wrote::Applied);
    }
}

/// What happens to the Control of one Terminal of another Host.
#[derive(Clone, Debug)]
enum Gen {
    Set(u64),
    Remove(u64),
    /// The holder gives a Link to Terminal `.0` under the Control it holds.
    Give(usize),
    /// A person gives one.
    Person(usize),
    Closed,
}

fn gens() -> impl Strategy<Value = Vec<Gen>> {
    prop::collection::vec(
        prop_oneof![
            4 => (1u64..4).prop_map(Gen::Set),
            3 => (1u64..4).prop_map(Gen::Remove),
            4 => (0usize..2).prop_map(Gen::Give),
            1 => (0usize..2).prop_map(Gen::Person),
            1 => Just(Gen::Closed),
        ],
        4..24,
    )
}

proptest! {
    #![proptest_config(few(96))]
    /// Bug: messages about Control across Hosts arrive in any order. A late "on" gave Control back
    /// that had been removed; a removal answered "stale" left the Links the holder had given under
    /// the old Control; and a closed Terminal got Control again.
    #[test]
    fn a_removed_control_generation_never_returns_and_leaves_no_link(ops in gens()) {
        let b = bench();
        join(&b.d, &[1]);
        let targets: Vec<_> = (0..2).map(|n| list(&b.d, id(n), agent("claude", None))).collect();
        let h = there(1, 7);
        let (mut active, mut removed, mut closed) = (None::<u64>, 0u64, false);
        for (n, op) in ops.into_iter().enumerate() {
            match op {
                Gen::Set(generation) => {
                    let answer = ring_control(&b.d, ControlChange::Set { holder: h.clone(), generation }).unwrap();
                    let answer: ControlAnswer = serde_json::from_value(answer).unwrap();
                    if active == Some(generation) {
                        prop_assert_eq!(answer.outcome, ControlOutcome::Unchanged);
                    } else if closed || generation <= removed || active > Some(generation) {
                        prop_assert_eq!(answer.outcome, ControlOutcome::Stale);
                    } else {
                        prop_assert_eq!(answer.outcome, ControlOutcome::Applied);
                        active = Some(generation);
                    }
                }
                Gen::Remove(generation) => {
                    ring_control(&b.d, ControlChange::Remove { holder: h.clone(), generation, at_ms: 1 }).unwrap();
                    removed = removed.max(generation);
                    active = active.filter(|a| *a > generation);
                }
                Gen::Give(t) | Gen::Person(t) => {
                    let person = matches!(op, Gen::Person(_));
                    let mut r = targets[t].rights();
                    let to = if person { there(1, 8) } else { there(1, 9) };
                    let w = PeerWrite { id: Uuid::from_u128(n as u128 + 1), expect: slot(&r, &to).rev };
                    let by = if person { Grantor::Desktop } else { Grantor::Terminal { terminal: h.clone() } };
                    if (person || active.is_some())
                        && inbound_add(&mut r, &to, false, by, active.filter(|_| !person), &w).is_ok()
                    {
                        targets[t].set_rights(r);
                    }
                }
                Gen::Closed => {
                    forget(&b.d, &host(1), &[h.terminal], true, true).unwrap();
                    (active, removed, closed) = (None, u64::MAX, true);
                }
            }
            prop_assert_eq!(b.d.reg.lock().unwrap().peer.active(&h), active);
            for t in &targets {
                for l in t.rights().inbound {
                    if matches!(&l.by, Grantor::Terminal { terminal } if *terminal == h) {
                        prop_assert!(l.control.unwrap() > removed, "a Link of generation {:?} is left", l.control);
                    }
                }
            }
        }
    }
}

/// What a person does with the Control of a Terminal of this Host, and what is delivered.
#[derive(Clone, Debug)]
enum Hold {
    Turn(bool),
    /// A Desktop says it delivered the removal up to the generation removed `behind` removals ago.
    Delivered {
        host: usize,
        behind: usize,
    },
    /// A Desktop asks whether it may send the Control it read `behind` grants ago.
    Send {
        host: usize,
        behind: usize,
    },
}

proptest! {
    #![proptest_config(few(48))]
    /// Bug: turning Control on again forgot that its removal was still owed to a Host that had
    /// been away, a late report cleared a newer debt, and an outdated grant could still be sent.
    #[test]
    fn a_removal_stays_owed_to_each_host_until_it_got_that_one(
        ops in prop::collection::vec(prop_oneof![
            4 => any::<bool>().prop_map(Hold::Turn),
            3 => (1usize..3, 0usize..3).prop_map(|(host, behind)| Hold::Delivered { host, behind }),
            2 => (1usize..4, 0usize..3).prop_map(|(host, behind)| Hold::Send { host, behind }),
        ], 1..16),
    ) {
        let b = bench();
        join(&b.d, &[1, 2]);
        let t = list(&b.d, id(0), agent("claude", None));
        let mut owed: BTreeMap<String, u64> = BTreeMap::new();
        let (mut given, mut removed, mut on) = (vec![], vec![], false);
        for op in ops {
            match op {
                Hold::Turn(to) => {
                    let mut reg = b.d.reg.lock().unwrap();
                    let c = ottiri_protocol::agent_control::RightsChange::Control { on: to };
                    rights::change(&b.d, &mut reg, &Grantor::Desktop, &t, c).unwrap();
                    let h = reg.peer.held.get(&id(0)).cloned().unwrap_or_default();
                    if to && !on {
                        let newest = given.iter().chain(&removed).max().copied().unwrap_or(0);
                        prop_assert!(h.generation > newest);
                        given.push(h.generation);
                    } else if !to && on {
                        prop_assert_eq!(Some(&h.removed), given.last());
                        removed.push(h.removed);
                        for n in [1, 2] {
                            owed.insert(host(n), h.removed);
                        }
                    }
                    on = to;
                }
                Hold::Delivered { host: n, behind } => {
                    let g = removed.iter().rev().nth(behind).copied().unwrap_or(0);
                    let said = control_removed(&b.d, id(0), &host(n), g).unwrap();
                    let covers = owed.get(&host(n)).is_some_and(|o| *o <= g);
                    prop_assert_eq!(said, serde_json::json!({ "cleared": covers }));
                    if covers {
                        owed.remove(&host(n));
                    }
                }
                Hold::Send { host: n, behind } => {
                    let g = given.iter().rev().nth(behind).copied().unwrap_or(0);
                    let ok = control_sent(&b.d, id(0), &host(n), g).is_ok();
                    prop_assert_eq!(ok, on && n < 3 && g > 0 && Some(&g) == given.last());
                }
            }
            let reg = b.d.reg.lock().unwrap();
            let now = reg.peer.held.get(&id(0)).map(|h| h.owed.clone()).unwrap_or_default();
            prop_assert_eq!(&now, &owed);
        }
    }

    /// Bug: past its bound this Host forgot that a Terminal elsewhere was closed, or refused the
    /// whole message: closed Terminals kept their rights, or could get new ones. Every named one
    /// loses its rights, and the answer names exactly those that are not barred.
    #[test]
    fn a_closed_holder_loses_its_rights_even_past_the_bound(
        max in 0usize..5,
        rounds in prop::collection::vec(prop::collection::btree_set(0usize..8, 1..5), 1..4),
    ) {
        let mut b = bench();
        b.cfg().peer_closed_max = max;
        join(&b.d, &[1]);
        let t = list(&b.d, id(100), agent("claude", None));
        let mut r = TerminalRights::default();
        for n in 0..8 {
            let w = PeerWrite { id: Uuid::from_u128(n as u128 + 1), expect: 0 };
            inbound_add(&mut r, &there(1, n), true, Grantor::Desktop, None, &w).unwrap();
        }
        t.set_rights(r);
        let mut barred = BTreeSet::new();
        for round in rounds {
            let named: Vec<Uuid> = round.iter().map(|n| id(*n)).collect();
            let (_, left) = forget(&b.d, &host(1), &named, true, true).unwrap();
            for n in round {
                prop_assert!(t.rights().inbound_from(&there(1, n)).is_none());
                if !left.contains(&id(n)) {
                    barred.insert(n);
                }
                let w = PeerWrite { id: Uuid::from_u128(500), expect: slot(&t.rights(), &there(1, n)).rev };
                let mut reg = b.d.reg.lock().unwrap();
                let again = rights::change(&b.d, &mut reg, &Grantor::Desktop, &t,
                    ottiri_protocol::agent_control::RightsChange::InboundAdd {
                        holder: there(1, n), answer_prompts: false, write: w,
                    });
                if barred.contains(&n) {
                    prop_assert_eq!(again.unwrap_err().code, ErrorCode::NoRight);
                } else {
                    // Not barred: put away again for the next round.
                    prop_assert!(again.is_ok());
                }
                drop(reg);
                if barred.contains(&n) {
                    let set = ring_control(&b.d, ControlChange::Set { holder: there(1, n), generation: u64::MAX - 1 }).unwrap();
                    prop_assert_eq!(&set["outcome"], "stale");
                }
            }
            prop_assert!(barred.len() <= max);
            prop_assert_eq!(b.d.reg.lock().unwrap().peer.closed_count(), barred.len());
        }
    }

    /// Bug: when this Host already owed another Host the cleanup of too many closed Terminals, the
    /// next close went on without recording its own: the Links there stayed for good. Such a close
    /// is refused, changes nothing and names the Host.
    #[test]
    fn a_close_that_cannot_be_owed_is_refused(
        max in 1usize..4,
        closes in prop::collection::vec((0usize..6, prop::option::of(0usize..6)), 1..12),
    ) {
        let mut b = bench();
        b.cfg().peer_owed_max = max;
        join(&b.d, &[1, 2]);
        for (n, linked) in closes {
            let mut r = TerminalRights::default();
            if let Some(h) = linked {
                r.links.push(ottiri_protocol::agent_control::Link {
                    target: there(h, 50), answer_prompts: false, by: Grantor::Desktop, at_ms: 0,
                });
            }
            let mut reg = b.d.reg.lock().unwrap();
            let before = reg.peer.clone();
            match owe_before_close(&b.d, &mut reg, id(n), &r) {
                Ok(()) => {
                    for h in [Some(1), Some(2), linked].into_iter().flatten() {
                        prop_assert!(reg.peer.owed[&host(h)].contains(&id(n)));
                    }
                }
                Err(e) => {
                    prop_assert_eq!(&reg.peer, &before);
                    let full: Vec<_> = before.owed.iter().filter(|(_, s)| s.len() >= max).collect();
                    prop_assert!(full.iter().any(|(h, _)| e.contains(key8(h))), "{e}");
                }
            }
            prop_assert!(reg.peer.owed.values().all(|s| s.len() <= max));
        }
    }

    /// Bug: a computer that left the Ring kept its Links and Control here. Every record that names
    /// it ends, in memory and in the file, and no other one does.
    #[test]
    fn a_host_that_left_is_named_by_no_record(
        gone in prop::collection::btree_set(1usize..5, 0..4),
        named in prop::collection::vec((1usize..5, 0usize..5), 0..12),
    ) {
        let b = bench();
        join(&b.d, &[1, 2, 3, 4]);
        let t = list(&b.d, id(100), agent("claude", None));
        let mut r = TerminalRights::default();
        {
            let mut reg = b.d.reg.lock().unwrap();
            for (h, kind) in &named {
                let (h, holder) = (host(*h), there(*h, 1));
                match kind {
                    0 => r.inbound.push(InboundLink {
                        holder, answer_prompts: true, by: Grantor::Desktop, at_ms: 0, rev: 1,
                        write: None, control: None,
                    }),
                    1 => bury(&mut r, holder, 3, None),
                    2 => reg.peer.entry(&holder).unwrap().record.active = Some(4),
                    3 => drop(reg.peer.owed.entry(h).or_default().insert(id(5))),
                    _ => drop(reg.peer.held.entry(id(100)).or_default().owed.insert(h, 3)),
                }
            }
            t.set_rights(r.clone());
            let left: BTreeSet<String> = gone.iter().map(|n| host(*n)).collect();
            let before = reg.peer.clone();
            drop_hosts(&b.d, &mut reg, &|h| left.contains(h), "test");
            let text = serde_json::to_string(&(&reg.peer.control, &reg.peer.owed, &reg.peer.held, &t.rights())).unwrap();
            for h in &left {
                prop_assert!(!text.contains(h.as_str()));
            }
            let stays = |h: &TerminalRef| !left.contains(h.host.as_ref().unwrap());
            prop_assert_eq!(reg.peer.control.len(), before.control.iter().filter(|c| stays(&c.holder)).count());
            prop_assert_eq!(t.rights().inbound.len(), r.inbound.iter().filter(|l| stays(&l.holder)).count());
            prop_assert_eq!(t.rights().removed.len(), r.removed.iter().filter(|l| stays(&l.holder)).count());
        }
    }

    /// Bug: the Daemon ended after it had saved a removal of Control and before it had dropped the
    /// Links given under it; after the restart they were there again. The restart also served the
    /// records of the old Ring before it knew which Ring it is in.
    #[test]
    fn a_restart_finishes_a_saved_removal(
        removed in 0u64..6,
        links in prop::collection::vec((1u64..6, 0u64..4), 0..5),
    ) {
        let b = bench();
        join(&b.d, &[1]);
        let t = list(&b.d, id(100), agent("claude", None));
        let h = there(1, 7);
        let mut r = TerminalRights::default();
        for (n, (control, rev)) in links.iter().enumerate() {
            r.inbound.push(InboundLink {
                holder: there(1, 10 + n), answer_prompts: false, at_ms: 0, rev: *rev, write: None,
                by: Grantor::Terminal { terminal: h.clone() }, control: Some(*control),
            });
        }
        t.set_rights(r.clone());
        let mut reg = b.d.reg.lock().unwrap();
        reg.peer.entry(&h).unwrap().record.removed = removed;
        save(&b.d, &reg.peer).unwrap();
        reg.peer = PeerState::default();
        restore(&b.d, &mut reg);
        let now = t.rights();
        for l in &r.inbound {
            let gone = l.control.unwrap() <= removed;
            prop_assert_eq!(now.inbound_from(&l.holder).is_none(), gone);
            if gone {
                // A write from before the removal conflicts.
                prop_assert!(slot(&now, &l.holder).rev > l.rev);
            }
        }
        prop_assert!(!reg.peer.member(&host(1)));
        drop(reg);
        prop_assert_eq!(ring_control(&b.d, ControlChange::List).unwrap_err().code, ErrorCode::Busy);
    }
}
