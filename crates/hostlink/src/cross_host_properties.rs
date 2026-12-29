//! Properties of Links and Control across Hosts that fixed bugs left behind: whatever fails,
//! is lost or is changed by somebody else on the way.

use super::*;
use proptest::prelude::*;
use std::collections::BTreeSet;

const G_LINK_OPS: [&str; 3] = ["inbound-add", "inbound-set-answer", "inbound-remove"];
const H_LINK_OPS: [&str; 3] = ["link-add", "link-set-answer", "link-remove"];

/// Somebody else removes the Link and gives it again: a grant this window's person never saw.
fn someone_gives_it_again(ring: &Ring) {
    let (t2, h) = (Uuid::from_u128(2), holder(Uuid::from_u128(1)));
    someone(ring, t2, &h, false);
    someone(ring, t2, &h, true);
}

/// The same, and the holder's Terminal is closed, so that its Host refuses the change.
fn someone_gives_it_again_and_the_holder_ends(ring: &Ring) {
    someone_gives_it_again(ring);
    move_holder(ring, 1, 99);
}

fn move_holder(ring: &Ring, from: u128, to: u128) {
    ring.with("h", |d| {
        if let Some(t) = d.terminals.remove(&Uuid::from_u128(from)) {
            d.terminals.insert(Uuid::from_u128(to), t);
        }
    });
}

fn someone(ring: &Ring, t2: Uuid, h: &TerminalRef, give: bool) {
    let write = PeerWrite {
        id: Uuid::new_v4(),
        expect: slot_of(&ring.rights("g", t2), h).rev.rev,
    };
    let holder = h.clone();
    let change = if give {
        RightsChange::InboundAdd {
            holder,
            answer_prompts: false,
            write,
        }
    } else {
        RightsChange::InboundRemove { holder, write }
    };
    let _ = ring.with("g", |d| apply(d.terminals.get_mut(&t2).unwrap(), &change));
}

#[derive(Debug, Clone, Copy)]
enum Do {
    Add,
    Answer(bool),
    Remove,
    /// Give a request of the agent, with or without Answer prompts.
    Grant(bool),
    /// Send what is owed.
    Deliver,
    Someone(bool),
    Online(&'static str, bool),
}

/// A call that goes wrong: which one, and how.
type Trouble = (usize, usize);

fn trouble() -> impl Strategy<Value = Vec<Trouble>> {
    // Anywhere, or one after another at the same call.
    prop_oneof![
        prop::collection::vec((0usize..6, 0usize..6), 0..4),
        (0usize..6, prop::collection::vec(0usize..6, 2..4))
            .prop_map(|(op, how)| how.into_iter().map(|h| (op, h)).collect()),
    ]
}

fn link_step() -> impl Strategy<Value = (Do, bool, Vec<Trouble>)> {
    let what = prop_oneof![
        4 => Just(Do::Add),
        2 => any::<bool>().prop_map(Do::Answer),
        4 => Just(Do::Remove),
        2 => any::<bool>().prop_map(Do::Grant),
        3 => Just(Do::Deliver),
        2 => any::<bool>().prop_map(Do::Someone),
        2 => (prop::sample::select(vec!["g", "h"]), any::<bool>())
            .prop_map(|(h, on)| Do::Online(h, on)),
    ];
    (what, prop::bool::weighted(0.8), trouble())
}

fn cause(ring: &Ring, troubles: &[Trouble], grant: bool) {
    let mut lost = [false; 3];
    for (op, how) in troubles {
        let which = *op;
        let (host, op) = if *op < 3 {
            ("g", G_LINK_OPS[*op])
        } else {
            ("h", H_LINK_OPS[*op - 3])
        };
        let fault = match how {
            0 => Fault::Refuse("timeout"),
            // Refused after a lost answer: see the property after this one.
            1 if host == "g" && lost[which] => Fault::Refuse("timeout"),
            1 => Fault::Refuse("failed"),
            2 | 3 => Fault::LoseAnswer,
            5 if op == "link-add" => Fault::Before(someone_gives_it_again_and_the_holder_ends),
            // Only a grant reads the target's Host again after the holder's.
            _ if host == "h" && !grant => Fault::LoseAnswer,
            _ => Fault::Before(someone_gives_it_again),
        };
        if host == "g" && !matches!(fault, Fault::Refuse("failed")) {
            lost[which] = true;
        }
        ring.fault(host, op, fault);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Bug: a removal that had waited for an offline computer deleted a Link which somebody
    /// had given again since. An answer that was lost made somebody else's Link count as ours,
    /// and a failed change was undone over a newer one. A removal was reported as done while
    /// the Link was there, or while a delayed request could still bring it back.
    #[test]
    fn a_link_change_touches_only_what_the_person_saw_and_reports_what_is_true(
        steps in prop::collection::vec(link_step(), 1..14)
    ) {
        let s = two();
        let (h_ref, g_ref) = (holder(s.t1), target(s.t2));
        let x = cross(&s.ring);
        let slot = || slot_of(&s.ring.rights("g", s.t2), &h_ref);
        let copy = || {
            let links = s.ring.rights("h", s.t1).links;
            links.into_iter().find(|l| l.target == g_ref).map(|l| l.answer_prompts)
        };
        let mut older = 0;
        // The revisions at which this window sent an Add.
        let mut adds: Vec<u64> = vec![];
        for (n, (what, sees_now, troubles)) in steps.into_iter().enumerate() {
            let was = slot();
            let seen = if sees_now { was.rev.rev } else { older };
            let grant = matches!(what, Do::Grant(_)) && was.link.is_some();
            cause(&s.ring, &troubles, grant);
            let races = |s: &Two| {
                let q = s.ring.faults.lock().unwrap();
                q.iter().filter(|(_, _, f)| matches!(f, Fault::Before(_))).count()
            };
            let planned = races(&s);
            let owed = x.store.state().removals;
            let request = Uuid::from_u128(1000 + n as u128);
            let mut done = None;
            match what {
                Do::Add => {
                    adds.push(was.rev.rev);
                    done = Some(x.link(&s.ends, ADD));
                }
                Do::Answer(on) => done = Some(x.link(&s.ends, set_answer(on, seen))),
                Do::Remove => done = Some(x.link(&s.ends, remove(seen))),
                Do::Grant(answer_prompts) => {
                    s.ring.with("h", |d| {
                        d.terminals.get_mut(&s.t1).unwrap().requests = vec![RightRequest {
                            id: request,
                            right: RequestedRight::Link {
                                target: Some(g_ref.clone()),
                                target_hint: Default::default(),
                                answer_prompts,
                            },
                            reason: None,
                            at_ms: 1,
                        }]
                    });
                    adds.push(was.rev.rev);
                    done = Some(x.link(&s.ends, LinkChange::Add {
                        answer_prompts,
                        request: Some(request),
                        rev: Some(seen),
                    }));
                }
                Do::Deliver => {
                    x.deliver_pending();
                }
                Do::Someone(give) => someone(&s.ring, s.t2, &h_ref, give),
                Do::Online(host, on) => s.ring.set_online(host, on),
            }
            move_holder(&s.ring, 99, 1);
            let raced = races(&s) < planned;
            s.ring.faults.lock().unwrap().clear();
            let now = slot();
            let owes = x.store.state().removals;
            if raced {
                let ours = s.ring.writes().iter().any(|w| w.2.is_some() && w.2 == now.rev.write);
                prop_assert!(now.link.is_some() && !ours, "somebody else's Link went: {:?}", now);
            }
            match (what, &done) {
                (Do::Remove, Some(Ok(d))) if !d.pending => {
                    prop_assert!(raced || now.link.is_none(), "reported as removed");
                    if d.holder_error.is_none() && s.ring.with("h", |d| d.online) {
                        prop_assert_eq!(copy(), None);
                    }
                    prop_assert!(owes.is_empty());
                    // Not one of the Adds sent before may still arrive.
                    if !raced && s.ring.with("g", |d| d.online && !d.terminals.is_empty()) {
                        prop_assert!(adds.iter().all(|rev| *rev != now.rev.rev), "not fenced");
                    }
                }
                (Do::Remove, Some(Ok(_))) => {
                    prop_assert_eq!(owes.len(), 1);
                    prop_assert_eq!(owes[0].write.expect, seen, "owed at what the person saw");
                }
                (Do::Add | Do::Grant(_), Some(Ok(d))) => {
                    prop_assert!(now.link.is_some());
                    if d.holder_error.is_none() && !raced {
                        prop_assert_eq!(copy(), now.link.as_ref().map(|l| l.answer_prompts));
                    }
                }
                (Do::Answer(on), Some(Ok(_))) => {
                    prop_assert_eq!(now.link.as_ref().map(|l| l.answer_prompts), Some(on));
                }
                (Do::Add | Do::Grant(_) | Do::Answer(_), Some(Err(e))) => {
                    // Undone, unless the refusal says that this is not known.
                    if e.code != HALF_LINKED && e.code != "indeterminate" && !raced && !grant {
                        let answer = |s: &Slot| s.link.as_ref().map(|l| l.answer_prompts);
                        prop_assert_eq!(answer(&now), answer(&was), "left behind after {:?}", e);
                    }
                }
                (Do::Remove, Some(Err(_))) => prop_assert_eq!(&owes, &owed),
                _ => {}
            }
            // A Link goes, or an empty place is closed, only by a removal at what was seen.
            if !matches!(what, Do::Someone(_)) && !raced && now.link.is_none() && now.rev != was.rev {
                let asked = match what {
                    Do::Remove => seen == was.rev.rev,
                    Do::Deliver => owed.iter().any(|r| r.write.expect == was.rev.rev),
                    // The way back of our own Add.
                    Do::Add | Do::Grant(_) => was.link.is_none(),
                    _ => false,
                };
                prop_assert!(asked, "{:?} at {} removed {:?}", what, seen, was);
            }
            // A request counts as given only for the Link that its confirmation showed.
            if grant {
                let given = s.ring.rights("h", s.t1).requests.is_empty();
                prop_assert!(!given || (seen == was.rev.rev && !raced));
            }
            older = was.rev.rev;
        }
        // Once both are back, each owed removal is done, or is shown to the person because the
        // Link was changed by somebody.
        s.ring.set_online("g", true);
        s.ring.set_online("h", true);
        x.deliver_pending();
        for r in x.store.state().removals {
            prop_assert_eq!(r.state, RemovalState::Conflict);
            prop_assert_ne!(r.write.expect, slot().rev.rev);
        }
    }
}

proptest! {
    /// Bug: a Link that the other computer had made was reported as refused, and only that
    /// computer knew of it: the answer was lost, and the repeated request was refused, for
    /// example because the connection was too busy. Only what is known not to be there is refused.
    #[test]
    fn a_refused_repeat_never_hides_that_the_first_request_landed(
        answer_prompts in any::<bool>(), set in any::<bool>(), lost in 1usize..3,
        code in prop::sample::select(vec!["busy", "unknown_host", "failed"]),
    ) {
        let s = two();
        let x = cross(&s.ring);
        if set {
            x.link(&s.ends, ADD).unwrap();
        }
        let answer = || {
            let link = slot_of(&s.ring.rights("g", s.t2), &holder(s.t1)).link;
            link.map(|l| l.answer_prompts)
        };
        let before = answer();
        let (op, change) = if set {
            ("inbound-set-answer", set_answer(answer_prompts, 1))
        } else {
            ("inbound-add", LinkChange::Add { answer_prompts, request: None, rev: None })
        };
        for _ in 0..lost {
            s.ring.fault("g", op, Fault::LoseAnswer);
        }
        s.ring.fault("g", op, Fault::Refuse(code));
        if let Err(e) = x.link(&s.ends, change) {
            if e.code != "indeterminate" && e.code != HALF_LINKED {
                prop_assert_eq!(answer(), before, "there, but reported as {:?}", e);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Ctl {
    /// This window's person turns it on or off.
    Turn(bool),
    /// Somebody turns it on or off elsewhere, for example on a phone.
    Someone(bool),
    Tick,
    Reconcile,
    Online(&'static str, bool),
    /// The holder's Host learns that `f` belongs to the Ring.
    Learns,
}

fn off_on_h(ring: &Ring) {
    // As its Host does it: what is in force is owed to the others.
    let t1 = Uuid::from_u128(1);
    let others: Vec<String> = ring.with("h", |d| {
        d.members
            .clone()
            .unwrap_or_else(|| vec!["key-f".into(), "key-g".into()])
    });
    ring.with("h", |d| {
        let r = d.terminals.get_mut(&t1).unwrap();
        if !std::mem::take(&mut r.control) {
            return;
        }
        let c = d.held.entry(t1).or_default();
        c.removed_generation = c.generation;
        for host in others.into_iter().filter(|k| k != "key-h") {
            c.owed.retain(|o| o.host != host);
            c.owed.push(OwedRemoval {
                host,
                generation: c.generation,
            });
        }
    });
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(160))]

    /// Bug: an agent kept Control on a computer after a person had turned it off. The removal
    /// was forgotten when the computer was offline, when it refused, or when Control was turned
    /// on again; a late "on" was sent although it no longer held; what a phone changed never
    /// reached the others. The holder's Host owes the removal until it is acknowledged.
    #[test]
    fn control_anywhere_is_in_force_or_its_removal_is_owed(
        f_known in any::<bool>(),
        steps in prop::collection::vec((
            prop_oneof![
                4 => any::<bool>().prop_map(Ctl::Turn),
                2 => any::<bool>().prop_map(Ctl::Someone),
                3 => Just(Ctl::Tick),
                2 => Just(Ctl::Reconcile),
                3 => (prop::sample::select(vec!["f", "g", "h"]), any::<bool>())
                    .prop_map(|(h, on)| Ctl::Online(h, on)),
                1 => Just(Ctl::Learns),
            ],
            prop::collection::vec((0usize..6, 0usize..3), 0..3),
        ), 1..12)
    ) {
        let (ring, t1, h_ref) = three();
        ring.with("h", |d| {
            d.members = (!f_known).then(|| vec!["key-g".into(), "key-h".into()]);
        });
        let x = cross(&ring);
        for (what, troubles) in steps {
            for (op, how) in troubles {
                let (host, op) = [("g", "control-set"), ("g", "control-remove"),
                    ("f", "control-set"), ("f", "control-remove"),
                    ("h", "control-removed"), ("h", "control-sent")][op];
                ring.fault(host, op, match (op, how) {
                    ("control-sent", 1..) => Fault::Before(off_on_h),
                    ("control-removed", _) | (_, 0) => Fault::Refuse("failed"),
                    (_, 1) => Fault::LoseAnswer,
                    _ => Fault::Refuse("timeout"),
                });
            }
            let before = ["f", "g"].map(|g| ring.record(g, &h_ref).active);
            let up = |h: &str| ring.with(h, |d| d.online);
            match what {
                Ctl::Turn(on) => {
                    if let Ok(report) = x.control("h", t1, on, None) {
                        prop_assert_eq!(report.on, on);
                        for g in report.hosts {
                            let active = ring.record(&g.host.unwrap(), &h_ref).active;
                            if g.state == HostState::Done {
                                let expected = on.then_some(report.generation);
                                prop_assert_eq!(active, expected, "reported as done");
                            }
                        }
                    }
                }
                Ctl::Someone(on) if up("h") => person_on_holder(&ring, "h", t1, on),
                Ctl::Tick => {
                    x.deliver_held();
                }
                Ctl::Reconcile => {
                    x.reconcile();
                    let in_force = ring.rights("h", t1).control;
                    for (g, was) in ["f", "g"].iter().zip(before) {
                        let now = ring.record(g, &h_ref).active;
                        let current = in_force && was == Some(ring.held("h", t1).generation);
                        if current || !up("h") {
                            prop_assert_eq!(now, was, "Control in force was removed");
                        }
                    }
                }
                Ctl::Online(h, on) => ring.set_online(h, on),
                Ctl::Learns => ring.with("h", |d| d.members = None),
                _ => {}
            }
            ring.faults.lock().unwrap().clear();
            let (on, held) = (ring.rights("h", t1).control, ring.held("h", t1));
            for g in ["f", "g"] {
                let Some(active) = ring.record(g, &h_ref).active else { continue };
                let owes = held.owed.iter().any(|o| o.host == format!("key-{g}") && o.generation >= active);
                prop_assert!(on && active == held.generation || owes,
                    "{} keeps {} and nobody owes its removal: {:?}", g, active, held);
            }
        }
        // Everything reachable: a tick or two brings every Host to what holds.
        for h in ["f", "g", "h"] {
            ring.set_online(h, true);
        }
        ring.with("h", |d| d.members = None);
        x.deliver_held();
        x.deliver_held();
        let held = ring.held("h", t1);
        let on = ring.rights("h", t1).control;
        prop_assert!(held.owed.is_empty(), "{:?}", held);
        for g in ["f", "g"] {
            prop_assert_eq!(ring.record(g, &h_ref).active, on.then_some(held.generation));
        }
    }

    /// Bug: Control was taken away on the other computers because the agent's own computer
    /// could not be read, was too old to say, or did not list the Terminal at that moment. Only
    /// a clear no at this moment counts.
    #[test]
    fn control_is_reconciled_away_only_on_a_clear_no(
        online in prop::bool::weighted(0.8), readable in prop::bool::weighted(0.8),
        exists in prop::bool::weighted(0.8), tells in prop::bool::weighted(0.8),
        on in any::<bool>(), issued in 1u64..4, there in 1u64..4,
    ) {
        let (ring, t1, h_ref) = three();
        ring.with("h", |d| {
            d.online = online;
            d.unreadable = !readable;
            d.no_debt = !tells;
            d.terminals.get_mut(&t1).unwrap().control = on;
            if !exists {
                d.terminals.clear();
            }
            d.held.insert(t1, HeldControl { generation: issued, ..Default::default() });
        });
        ring.give_control("g", &h_ref, ControlRecord { active: Some(there), ..Default::default() });
        cross(&ring).reconcile();
        let no = online && readable && exists && tells && (!on || issued != there);
        prop_assert_eq!(ring.record("g", &h_ref).active.is_none(), no);
    }

    /// Bug: a Host that was not ready to prove its rights counted as having none, and the
    /// revision of a removed Link was not known, so a change was made on top of it.
    #[test]
    fn a_hosts_read_gives_each_link_the_state_of_its_slot(
        bound in prop::bool::weighted(0.9),
        listed in prop::collection::btree_set(0u128..5, 0..5),
        slots in prop::collection::btree_map(0u128..5, (any::<bool>(), 1u64..9, any::<bool>()), 0..5),
        kept in prop::option::of((any::<bool>(), 1u64..9, 1u64..9)),
    ) {
        let who = |n: u128| holder(Uuid::from_u128(n + 1));
        let inbound: Vec<Value> = listed.iter().map(|n| serde_json::json!({"holder": who(*n),
            "answerPrompts": false, "by": {"kind": "desktop"}, "atMs": 1, "rev": 77})).collect();
        let rows: Vec<Value> = slots.iter().map(|(n, (removed, rev, answer))| serde_json::json!({
            "holder": who(*n), "rev": rev, "write": Uuid::from_u128(*n), "removed": removed,
            "answerPrompts": answer})).collect();
        let read = serde_json::from_value(serde_json::json!({"terminal": Uuid::from_u128(2),
            "rights": {"inbound": inbound}, "slots": rows, "control": [], "bound": bound,
            "heldControl": kept.map(|(on, n, owed)| serde_json::json!({"on": on, "generation": n, "removedGeneration": 0,
                "owed": [{"host": "key-g", "generation": owed}]}))})).unwrap();
        let read = match RightsRead::from_daemon(read) {
            Ok(_) if !bound => return Err(TestCaseError::fail("no proof was taken for none")),
            Err(e) => {
                prop_assert!(!bound && e.code == "busy");
                return Ok(());
            }
            Ok(r) => r,
        };
        // What the Host keeps of Control elsewhere, or nothing when it is too old to say.
        let held = read.held.map(|h| (h.on, h.generation, h.owed.iter().map(|o| o.generation).collect()));
        prop_assert_eq!(held, kept.map(|(on, n, owed)| (on, n, vec![owed])));
        for (n, (removed, rev, answer)) in slots {
            let slot = slot_of(&read.rights, &who(n));
            let expected = Revision { rev, write: Some(Uuid::from_u128(n)) };
            if removed || listed.contains(&n) {
                prop_assert_eq!(slot.rev, expected);
                let link = slot.link.map(|l| l.answer_prompts);
                prop_assert_eq!(link, (!removed).then_some(answer));
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: what one window owed was lost when a second window saved, and an unreadable file
    /// was replaced without a word. Without a place to keep it, a removal was still sent.
    #[test]
    fn what_is_owed_survives_other_windows_and_a_broken_file(
        steps in prop::collection::vec(prop_oneof![
            6 => (0usize..3, 1u64..9, any::<bool>()).prop_map(Some),
            1 => Just(None),
        ], 1..12)
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cross-host.json");
        let windows: Vec<Store> = (0..3).map(|_| Store::open(path.clone())).collect();
        let mut owed: BTreeSet<u64> = BTreeSet::new();
        let mut broken = 0;
        for step in steps {
            match step {
                Some((w, n, add)) => {
                    windows[w].update(|s| {
                        s.removals.retain(|r| r.write.expect != n);
                        if add {
                            s.removals.push(owed_removal(n));
                        }
                    }).unwrap();
                    if add { owed.insert(n) } else { owed.remove(&n) };
                }
                None => {
                    broken += 1;
                    std::fs::write(&path, format!("{{broken {broken}")).unwrap();
                    let again = Store::open(path.clone());
                    prop_assert!(again.error().is_some(), "nobody was told");
                    owed.clear();
                }
            }
            for w in &windows {
                let has: BTreeSet<u64> = w.state().removals.iter().map(|r| r.write.expect).collect();
                prop_assert_eq!(&has, &owed);
            }
            let kept = std::fs::read_dir(dir.path()).unwrap()
                .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains("corrupt"))
                .count();
            prop_assert_eq!(kept, broken, "a broken file is kept");
        }
        // No place to keep it: refused, and nothing was sent.
        let s = two();
        let x = CrossHost::with_clock(s.ring.clone(), Store::unsaved("no place".into()), || NOW);
        x.link(&s.ends, ADD).unwrap();
        let sent = s.ring.ops().len();
        s.ring.set_online("g", broken == 0);
        let e = x.link(&s.ends, remove(1)).unwrap_err();
        prop_assert!(e.code == "save_failed" && e.message.contains("no place"), "{:?}", e);
        prop_assert_eq!(s.ring.ops().len(), sent);
    }
}
