//! Properties of removals from the Ring that fixed bugs left behind.

use super::*;
use ottiri_protocol::ring::testing;
use proptest::prelude::*;

fn keys(seed: u8) -> DeviceKeys {
    DeviceKeys::from_seeds(&[seed; 32], &[seed.wrapping_add(100); 32])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Bug: a device that was removed while there was no connection was gone on this computer
    /// only: the removal was stored before the Relay had it. When the Relay then refused it, this
    /// computer held a Ring that nobody else had.
    #[test]
    fn a_removal_is_stored_only_when_the_relay_has_it(
        who in prop::collection::vec(0usize..6, 1..6)
    ) {
        let t = tempfile::tempdir().unwrap();
        let x = super::membership_tests::fixture_with(&t, None, Duration::from_secs(60));
        let before = x.ring.chain().unwrap();
        for n in who {
            let listed = before.head().roster().members.get(n).map(|m| m.sign_key);
            let done = x.ring.remove_member(&listed.unwrap_or(keys(99).sign_key()));
            // Somebody who is in no list needs no removal.
            prop_assert_eq!(done.is_ok(), listed.is_none());
            let stored = Store::new(t.path().join("ring")).load().unwrap().0.unwrap();
            prop_assert_eq!(stored.chain.head(), before.head(), "stored");
            let shown = x.ring.chain().unwrap();
            prop_assert_eq!(shown.head(), before.head(), "shown");
        }
        x.ring.quit();
    }
}

#[derive(Debug, Clone, Copy)]
enum Change {
    Phone,
    ThePhoneGoes,
    TheOtherComputerGoes,
    WeAreRemoved,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Bug: after this computer had been removed from the Ring, its Daemon could still have
    /// agents' changes to the Ring carried out until the window noticed: the window went by the
    /// list it showed. What the connection already knows counts.
    #[test]
    fn a_removed_computer_has_no_say_as_soon_as_the_connection_knows(
        changes in prop::collection::vec(prop_oneof![
            3 => Just(Change::Phone), 1 => Just(Change::ThePhoneGoes),
            1 => Just(Change::TheOtherComputerGoes), 2 => Just(Change::WeAreRemoved),
        ], 1..6)
    ) {
        let t = tempfile::tempdir().unwrap();
        let x = super::membership_tests::fixture_with(&t, None, Duration::from_secs(60));
        let deadline = Instant::now() + Duration::from_secs(5);
        let connector = loop {
            if let Some(c) = x.ring.lock().connector.clone() {
                break c;
            }
            assert!(Instant::now() < deadline, "no connection");
            std::thread::sleep(Duration::from_millis(1));
        };
        let mut chain = x.ring.chain().unwrap();
        for (i, change) in changes.into_iter().enumerate() {
            let head = chain.head();
            let (me, other) = (x.keys.sign_key(), x.desk2.sign_key());
            let at = 1010 + i as u64;
            // Someone who is still in the Ring signs.
            let signer = if head.member(&me).is_some() { &x.keys } else { &x.desk2 };
            let next = match change {
                Change::Phone => testing::enroll(head, signer, at,
                    &[("new", Role::Mobile, &keys(20 + i as u8))]),
                Change::ThePhoneGoes => {
                    let phone = head.roster().members.iter().find(|m| m.role == Role::Mobile);
                    let Some(phone) = phone else { continue };
                    testing::remove(head, signer, at, &phone.sign_key)
                }
                Change::TheOtherComputerGoes if head.member(&me).is_some() && head.member(&other).is_some() =>
                    testing::remove(head, &x.keys, at, &other),
                Change::WeAreRemoved if head.member(&me).is_some() && head.member(&other).is_some() =>
                    testing::remove(head, &x.desk2, at, &me),
                _ => continue,
            };
            chain = chain.extended(&[next]).unwrap().0;
            connector.set_chain(chain.clone());
            let expected = if chain.member(&me).is_some() {
                Ok((chain.ring_id().clone(), x.my_daemon.sign_key()))
            } else {
                Err("unauthenticated")
            };
            prop_assert_eq!(x.ring.verified_own_daemon(), expected, "after {:?}", change);
        }
        x.ring.quit();
    }
}
