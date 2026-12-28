//! Properties of learning that this computer was removed, which fixed bugs left behind.

use super::*;
use ottiri_protocol::ring::testing;
use proptest::prelude::*;

fn keys(seed: u8) -> DeviceKeys {
    DeviceKeys::from_seeds(&[seed; 32], &[seed.wrapping_add(100); 32])
}

const URL: &str = "ws://127.0.0.1:9";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Meanwhile {
    Nothing,
    /// The stored history grew.
    Newer,
    /// This computer left and has new keys.
    NewKeys,
    Left,
    AnotherRing,
    /// The stored history took another way.
    Forked,
    /// Removed and joined again with the same keys.
    BackAgain,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Bug: a computer that had left its Ring and joined again was thrown out by a late answer
    /// about its old membership. A removal counts only for the membership that was asked about,
    /// and only when it really ends that one.
    #[test]
    fn a_late_answer_about_an_old_membership_removes_nobody(
        meanwhile in prop::sample::select(vec![
            Meanwhile::Nothing, Meanwhile::Newer, Meanwhile::NewKeys, Meanwhile::Left,
            Meanwhile::AnotherRing, Meanwhile::Forked, Meanwhile::BackAgain]),
        phones in 0u64..4, later in 0u64..3, removes_us in any::<bool>(),
    ) {
        let phone = |head: &SignedRoster, signer: &DeviceKeys, n: u64| {
            testing::enroll(head, signer, 10 + n, &[("phone", Role::Mobile, &keys(30 + n as u8))])
        };
        let ours: [(&str, Role, &DeviceKeys); 2] =
            [("pc", Role::Desktop, &keys(1)), ("pc", Role::Daemon, &keys(2))];
        let first = testing::computer(URL, 1, &keys(5), &keys(6));
        let mut history = vec![first.clone(), testing::enroll(&first, &keys(5), 2, &ours)];
        for n in 0..phones {
            history.push(phone(history.last().unwrap(), &keys(5), n));
        }
        let profile = |own: u8, chain: Option<Vec<SignedRoster>>| ProfileState {
            keys: Arc::new(keys(own)),
            membership: chain.map(|c| RingState {
                keys: Arc::new(keys(own)),
                chain: RosterChain::from_chain(c).unwrap(),
                local_member: None,
                host_members: Default::default(),
            }),
            journal: None,
            companion: None,
            pending_join: None,
            outgoing: None,
            removed: None,
        };
        let asked = RemovalFence::of(&profile(1, Some(history.clone()))).unwrap();

        // What the Relay answers later.
        let mut answer = history.clone();
        for n in 0..later {
            answer.push(phone(answer.last().unwrap(), &keys(5), 10 + n));
        }
        let grown = answer.clone();
        if removes_us {
            answer.push(testing::remove(answer.last().unwrap(), &keys(5), 40, &keys(1).sign_key()));
        }
        let now = match meanwhile {
            Meanwhile::Nothing => profile(1, Some(history)),
            Meanwhile::Newer => profile(1, Some(grown)),
            Meanwhile::NewKeys => profile(9, Some(history)),
            Meanwhile::Left => profile(1, None),
            Meanwhile::AnotherRing => profile(1, Some(vec![testing::computer(URL, 1, &keys(1), &keys(2))])),
            Meanwhile::Forked => {
                let other = phone(&first, &keys(5), 20);
                profile(1, Some(vec![first, other]))
            }
            Meanwhile::BackAgain => {
                let gone = testing::remove(answer.last().filter(|_| !removes_us)
                    .unwrap_or(grown.last().unwrap()), &keys(5), 40, &keys(1).sign_key());
                let back = testing::enroll(&gone, &keys(5), 41, &ours);
                let mut all = grown;
                all.extend([gone, back]);
                profile(1, Some(all))
            }
        };
        let good = removes_us && matches!(meanwhile, Meanwhile::Nothing | Meanwhile::Newer);
        let said = asked.admits(&now, &RosterChain::from_chain(answer).unwrap());
        prop_assert_eq!(said.is_ok(), good, "{:?}: {:?}", meanwhile, said);
    }
}
