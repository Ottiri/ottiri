//! Properties of rights across computers that fixed bugs left behind: what arrives late, twice or
//! in another order.

use super::*;
use crate::agent_control::InboundLink;
use proptest::prelude::*;

fn holder() -> TerminalRef {
    TerminalRef {
        host: Some("host".into()),
        ..TerminalRef::local(Uuid::from_u128(1))
    }
}

#[derive(Debug, Clone)]
enum Write {
    /// Somebody who saw the record this many changes ago writes it.
    New(u64),
    /// A write from before arrives again, or only now.
    Again(usize),
}

proptest! {
    /// Bug: a Link that had been removed came back when the answer to an older change was lost and
    /// that change was sent again later. A change counts only for the record that its sender saw:
    /// none works twice, a repeated newest one says that it was done, and every other is refused.
    #[test]
    fn a_change_that_arrives_late_or_twice_changes_nothing(
        steps in prop::collection::vec(prop_oneof![
            2 => prop_oneof![3 => Just(0u64), 1 => 1u64..3].prop_map(Write::New),
            3 => (0usize..6).prop_map(Write::Again),
        ], 1..30),
    ) {
        let mut record = Revision::default();
        let mut sent: Vec<PeerWrite> = vec![];
        let mut done: Vec<Uuid> = vec![];
        for step in steps {
            let write = match step {
                Write::New(ago) => {
                    let write = PeerWrite {
                        id: Uuid::from_u128(100 + sent.len() as u128),
                        expect: record.rev.saturating_sub(ago),
                    };
                    sent.push(write);
                    write
                }
                Write::Again(back) => match sent.len().checked_sub(back + 1) {
                    Some(at) => sent[at],
                    None => continue,
                },
            };
            let newest = done.last() == Some(&write.id);
            match record.check(&write) {
                WriteCheck::Apply(next) => {
                    prop_assert!(!done.contains(&write.id), "it worked twice");
                    prop_assert_eq!(write.expect, done.len() as u64, "its sender saw another record");
                    done.push(write.id);
                    record = next;
                }
                WriteCheck::Unchanged => prop_assert!(newest),
                WriteCheck::Conflict => {
                    prop_assert!(!newest && write.expect != done.len() as u64);
                }
            }
        }
    }

    /// Bug: Control that had been taken from an agent came back when the older "on" arrived after
    /// the "off", and taking it away left Links that the agent had given itself, or also removed
    /// what it was given later. Whatever the order, and however often each arrives, the newest
    /// change decides, what it gave under a removed Control goes, and what a person or a newer
    /// Control gave stays.
    #[test]
    fn control_that_was_taken_away_stays_away(
        mut changes in prop::collection::vec((any::<bool>(), 1u64..7), 1..12),
        given in prop::collection::vec(prop::option::of(1u64..8), 1..6),
    ) {
        // A generation is given out once: either it was turned on, or it was only removed.
        let holder = holder();
        let mut links: Vec<InboundLink> = given
            .iter()
            .map(|control| InboundLink {
                holder: holder.clone(),
                answer_prompts: false,
                by: match control {
                    Some(_) => Grantor::Terminal { terminal: holder.clone() },
                    None => Grantor::User,
                },
                at_ms: 0,
                rev: 1,
                write: None,
                control: *control,
            })
            .collect();
        let mut record = ControlRecord::default();
        let (mut set, mut removed) = (0, 0);
        changes.push((false, 0));
        for (on, generation) in changes {
            let change = match on {
                true => ControlChange::Set { holder: holder.clone(), generation },
                false => ControlChange::Remove { holder: holder.clone(), generation, at_ms: 0 },
            };
            let step = record.apply(&change);
            if on {
                set = set.max(generation);
            } else {
                removed = removed.max(generation);
            }
            if let Some(upto) = step.cleanup {
                links.retain(|link| survives_cleanup(link, &holder, upto));
            }
            prop_assert_eq!(record.active, (set > removed).then_some(set));
            prop_assert_eq!(record.removed, removed);
            let left: Vec<_> = links.iter().map(|link| link.control).collect();
            let expected: Vec<_> = given
                .iter()
                .copied()
                .filter(|control| control.is_none_or(|g| g > removed))
                .collect();
            prop_assert_eq!(left, expected);
        }
    }
}
