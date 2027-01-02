//! A notification is shown once, in time, for this enrollment, and leads to its Terminal.

use super::tests::{Fixture, NOW};
use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;

const MINUTE: u64 = 60_000;

#[derive(Debug, Clone)]
enum Step {
    /// A push: by which computer, its number, how old it is in minutes, for which status.
    Push {
        other: bool,
        seq: u64,
        old: u64,
        status: u8,
    },
    /// The n-th newest notification is tapped.
    Tap(usize),
    /// The other computer leaves the Ring, or comes back.
    Member(bool),
    /// The key for notifications changes; the enrollment stays.
    NewKey,
    /// This phone's record of what it has seen is gone.
    LoseSeen,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        8 => (any::<bool>(), 1..8u64, prop_oneof![4 => 0..5u64, 1 => 5..5000u64], 0..3u8)
            .prop_map(|(other, seq, old, status)| Step::Push { other, seq, old, status }),
        4 => (0..3usize).prop_map(Step::Tap),
        2 => any::<bool>().prop_map(Step::Member),
        1 => Just(Step::NewKey),
        1 => Just(Step::LoseSeen),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    // Bug: an old notification came again, or one of a computer that is not in the Ring any
    // more; and a tap opened the conversation when the Terminal had asked for access.
    #[test]
    fn a_push_is_shown_once_and_a_tap_opens_what_it_is_about(steps in prop::collection::vec(step(), 1..14)) {
        let mut f = Fixture::new();
        let me = f.dir.load_push().unwrap().unwrap().daemons;
        let guest = DaemonEntry { sign_key: f.other.sign_key().to_b64(), noise_key: f.other.noise_key().to_b64(), name: "Guest".into() };
        let (mut member, mut lost) = (false, false);
        let mut highest = BTreeMap::<bool, u64>::new();
        let mut taps: Vec<(String, u128, &str)> = vec![];
        for (i, s) in steps.into_iter().enumerate() {
            match s {
                Step::Push { other, seq, old, status } => {
                    let from = if other { &f.other } else { &f.daemon };
                    let (status, name) = [(PushStatus::NeedsYou, "needs-you"), (PushStatus::Finished, "finished"), (PushStatus::AsksAccess, "asks-access")][usize::from(status)];
                    let mut p = f.payload(status, seq, NOW - old * MINUTE);
                    p.host = from.sign_key();
                    p.terminal = uuid::Uuid::from_u128(i as u128);
                    let fresh = check_fresh(&p, NOW, highest.get(&other).copied()).is_ok();
                    let ok = !lost && (member || !other) && fresh;
                    match f.open(&f.seal_from(from, &f.seals[0], &p)) {
                        Outcome::Show(v) => {
                            prop_assert!(ok);
                            prop_assert_eq!(&v.status, name);
                            prop_assert_eq!(&v.subtitle, if other { "Guest" } else { "Studio" });
                            taps.push((v.tap.unwrap(), i as u128, name));
                            highest.insert(other, seq);
                        }
                        Outcome::Seen(_) => prop_assert!(false, "no such push"),
                        Outcome::Drop(..) => prop_assert!(!ok),
                    }
                }
                Step::Tap(n) => if n < taps.len() {
                    let (handle, terminal, status) = taps.remove(taps.len() - 1 - n);
                    let e = take_tap(&f.dir, &handle, Duration::from_secs(2));
                    if lost && e.is_none() { continue; }
                    let e = e.expect("its tap opens it");
                    prop_assert_eq!(e.terminal, uuid::Uuid::from_u128(terminal).to_string());
                    prop_assert_eq!(&e.status, status);
                    prop_assert!(take_tap(&f.dir, &handle, Duration::from_secs(2)).is_none(), "once");
                },
                Step::Member(on) => {
                    member = on;
                    let mut d = me.clone();
                    if on { d.push(guest.clone()); }
                    f.edit(|s| s.daemons = d.clone());
                    prop_assert!(f.dir.publish_members(&d));
                }
                Step::NewKey => if !lost { f.add_seal(); },
                Step::LoseSeen => {
                    let _ = std::fs::remove_file(f.dir.path().join(crate::push::files::SEEN_FILE));
                    // Noticed with the next push that opens; from then on nothing is shown.
                    lost = true;
                }
            }
        }
    }

    // Bug: a long name of a Project or a computer pushed the rest of the line away; and a name
    // that is all dots or that ends in dots made the phone hang.
    #[test]
    fn a_text_fits_and_keeps_every_value(
        a in "[a-cé]{0,120}|[a-c…é]{0,120}",
        b in "[a-cé]{0,120}|[a-c…é]{0,120}",
        template in "[x ]{0,6}\\{a\\}[ ·]{1,3}\\{b\\}[y ]{0,6}",
    ) {
        let s = fill(&template, &[("a", &a), ("b", &b)]);
        prop_assert!(s.chars().count() <= MAX_TEXT);
        let whole = template.replace("{a}", &a).replace("{b}", &b);
        if whole.chars().count() <= MAX_TEXT {
            prop_assert_eq!(s, whole);
        } else {
            let head = template.split("{a}").next().unwrap();
            let tail = template.split("{b}").nth(1).unwrap();
            prop_assert!(s.starts_with(head) && s.ends_with(tail), "{s:?}");
            prop_assert!(s.contains(ELLIPSIS));
        }
    }

    // Bug: a notification showed the whole path of a Project.
    #[test]
    fn a_project_is_named_by_its_folder(parts in prop::collection::vec("[a-z é.]{1,8}", 1..5), sep in "/|\\\\", end in "|/|\\\\", root in any::<bool>()) {
        let path = format!("{}{}{end}", if root { sep.as_str() } else { "" }, parts.join(&sep));
        prop_assert_eq!(project_name(&path), parts.last().unwrap().clone());
    }
}
