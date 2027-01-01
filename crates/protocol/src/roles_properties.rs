//! Properties of the list of roles.

use super::*;
use crate::projects::{Carrier, Held, Projects, Step};
use proptest::prelude::*;

const NOW: u64 = 1_000;
const IDS: [&str; 4] = ["reviewer", "designer", "one", "two"];

#[derive(Debug, Clone)]
enum Do {
    Set(usize, String),
    Delete(usize),
}

fn change() -> impl Strategy<Value = Do> {
    prop_oneof![
        3 => (0..IDS.len(), "[a-z]{6}").prop_map(|(id, text)| Do::Set(id, text)),
        2 => (0..IDS.len()).prop_map(Do::Delete),
    ]
}

fn apply(list: &mut Roles, what: &Do, now: u64) {
    _ = match what {
        Do::Set(id, text) => list.set(IDS[*id], text, text, now),
        Do::Delete(id) => list.delete(IDS[*id], now),
    };
}

proptest! {
    /// Devices that were apart end with the same roles, and for each role the last thing a person
    /// did to it counts as a whole: a role deleted here and edited there afterwards stays.
    #[test]
    fn the_last_change_of_each_role_counts_on_every_device(
        steps in prop::collection::vec((0usize..2, change(), any::<bool>()), 1..20),
    ) {
        let mut devices = [Carrier::default(), Carrier::default()];
        let mut host = (Projects::default(), Roles::default());
        let mut last = BTreeMap::new();
        let mut meet = |device: &mut Carrier| {
            for _ in 0..10 {
                let digest = host.0.digest_with(&host.1);
                let Some(step) = device.next("h", None, Some(&digest), NOW) else { return };
                if let Step::Merge(list, roles) = step {
                    host.0.merge(&list, NOW);
                    host.1.merge(&roles, NOW);
                }
                let digest = host.0.digest_with(&host.1);
                let held = Held { digest, list: host.0.clone(), roles: host.1.clone() };
                device.got("h", false, held, NOW);
            }
            panic!("it never stops");
        };
        for (at, (who, what, online)) in steps.iter().enumerate() {
            let device = &mut devices[*who];
            let before = device.roles().clone();
            device.change_roles(|list| apply(list, what, 1 + at as u64));
            if *device.roles() != before {
                let id = match what { Do::Set(id, _) | Do::Delete(id) => IDS[*id] };
                last.insert(id, device.roles().get(id));
            }
            if *online {
                meet(device);
            }
        }
        for who in [0, 1, 0] {
            meet(&mut devices[who]);
        }
        prop_assert_eq!(devices[0].roles(), devices[1].roles());
        for (id, role) in last {
            prop_assert_eq!(devices[0].roles().get(id), role, "{}", id);
        }
    }
}

/// An entry that a person's change made outlives each new version, and a provided role that nobody
/// touched has no entry, so a new version can word it better.
#[test]
fn a_provided_role_is_the_persons_once_it_was_touched() {
    let mut list = Roles::default();
    let names = |list: &Roles| list.all().into_iter().map(|it| it.name).collect::<Vec<_>>();
    let provided = [
        "Programmer",
        "Reviewer",
        "Designer",
        "Marketing",
        "Researcher",
        "Project manager",
    ];
    assert_eq!(names(&list), provided);
    assert_eq!(serde_json::to_value(&list).unwrap(), serde_json::json!({}));
    list.set("designer", "Artist", "Draws.", 5).unwrap();
    list.delete("marketing", 5).unwrap();
    list.set("own", "Accountant", "", 5).unwrap();
    assert!(list.set("other", "artist", "", 5).is_err());
    for n in 0..2 * ENTRIES_MAX {
        let id = format!("x{n}");
        list.set(&id, &id, "", 9).unwrap();
        list.delete(&id, 10).unwrap();
    }
    let list = Roles::restored(serde_json::from_value(serde_json::json!(list)).unwrap());
    assert_eq!(
        names(&list),
        [
            "Programmer",
            "Reviewer",
            "Artist",
            "Researcher",
            "Project manager",
            "Accountant"
        ]
    );
}
