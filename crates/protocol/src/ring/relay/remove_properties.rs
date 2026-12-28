//! Properties of removals that fixed bugs left behind.

use super::*;
use crate::ring::{testing, DeviceKeys, Role};
use proptest::prelude::*;
use std::sync::OnceLock;

struct World {
    op: RemovalOp,
    candidate: SignedRoster,
    /// A chain, and what it says about the removal.
    chains: Vec<(RosterChain, Said)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Said {
    Done,
    Never,
    MayLand,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let new = || DeviceKeys::generate().expect("randomness");
        let (desk, daemon, phone) = (new(), new(), new());
        let first = testing::computer("ws://127.0.0.1:9", 1_000, &desk, &daemon);
        let second = testing::enroll(&first, &desk, 1_001, &[("phone", Role::Mobile, &phone)]);
        let before = RosterChain::from_chain(vec![first, second.clone()]).expect("chain");
        let unit = second.roster().membership.unit_for(&phone.sign_key());
        let unit = unit.expect("enrolled").id.clone();
        let op = removal_candidate(&before, &desk, &unit, 1_002);
        let op = op.expect("signed").expect("enrolled");
        let candidate = op.candidate().expect("a version");
        let and =
            |chain: &RosterChain, next: SignedRoster| chain.extended(&[next]).expect("chain").0;
        let gone = and(&before, candidate.clone());
        let taken = and(&before, testing::enroll_other(&second, &desk, 1_002));
        let by_another = testing::remove(taken.head(), &desk, 1_003, &phone.sign_key());
        let later = testing::enroll_other(gone.head(), &desk, 1_003);
        let chains = vec![
            (and(&gone, later), Said::Done),
            (gone, Said::Done),
            (and(&taken, by_another), Said::Done),
            (taken, Said::Never),
            (before, Said::MayLand),
        ];
        World {
            op,
            candidate,
            chains,
        }
    })
}

proptest! {
    /// Bug: when the answer to a removal was lost, the app said that nothing had happened as long
    /// as the Relay did not have it, though the removal could still land. It is done when the
    /// history has it or the device is gone anyway, it never happens once another change took its
    /// place, and until then it is sent again as it was.
    #[test]
    fn a_lost_answer_is_judged_by_the_signed_history(at in 0usize..5) {
        let world = world();
        let (chain, said) = &world.chains[at];
        let before = world.op.predecessor().unwrap().version;
        let known = removal_in(chain.clone(), &world.op, &world.candidate, before);
        prop_assert_eq!(known, match said {
            Said::Done => Some(Resume::Done(chain.clone())),
            Said::Never => Some(Resume::NotDone { standalone_removed: false }),
            Said::MayLand => None,
        });
    }

    /// Bug: a device that removed itself was cut off before it heard that this was done, and it
    /// reported an uncertain result or that somebody else had removed it. Whenever its removal may
    /// have happened it asks for the signed history first. It does not when nothing was sent.
    #[test]
    fn an_unclear_end_of_its_own_removal_is_looked_up(what in 0usize..7, link in 0usize..5) {
        let error = match what {
            0 => RemoveError::Offline,
            1 => RemoveError::Conflict,
            2 => RemoveError::Uncertain,
            3 => RemoveError::Refused("closed".into()),
            4 => RemoveError::NotAuthorized,
            5 => RemoveError::NotInRing,
            _ => RemoveError::Journal("full".into()),
        };
        let link = match link {
            0 => LinkState::Connecting { attempt: 1 },
            1 => LinkState::Connected { limited: false },
            2 => LinkState::Waiting { retry_in: Duration::ZERO, error: "closed".into() },
            3 => LinkState::Stopped { error: None },
            _ => LinkState::Stopped { error: Some("removed".into()) },
        };
        let told = matches!(link, LinkState::Stopped { error: Some(_) });
        let never_sent = what == 6 || what == 0 && !told;
        prop_assert_eq!(may_have_happened(&error, &link), !never_sent, "{} {:?}", error, link);
    }
}
