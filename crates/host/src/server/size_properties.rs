//! Properties of the Terminal's size that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

/// Connections 0 to 2 are Desktops, 3 and 4 Mobiles.
const CONNS: u64 = 5;

fn mobile(c: ConnId) -> bool {
    c >= 3
}

#[derive(Clone, Debug)]
enum Step {
    Resize(ConnId, (u16, u16)),
    Input(ConnId),
    Leave(ConnId),
}

fn step() -> impl Strategy<Value = Step> {
    let size = prop::sample::select(vec![(80u16, 24u16), (100, 30), (40, 20), (60, 50)]);
    prop_oneof![
        3 => (0..CONNS, size).prop_map(|(c, s)| Step::Resize(c, s)),
        3 => (0..CONNS).prop_map(Step::Input),
        2 => (0..CONNS).prop_map(Step::Leave),
    ]
}

proptest! {
    /// Bug: looking at a Terminal on a phone, or replying from its Chat View, changed the size for
    /// the Desktop; a click on another Desktop did not take the size; when the phone left, the
    /// size stayed small; and a size the Terminal had refused was believed to be there.
    #[test]
    fn the_size_follows_whoever_used_the_terminal_last(
        steps in prop::collection::vec((step(), any::<bool>(), any::<bool>()), 1..40),
    ) {
        let mut s = SizeArbiter::new(80, 24);
        let mut applied = (80, 24);
        let mut wanted: HashMap<ConnId, (u16, u16)> = HashMap::new();
        // Everyone who took the size and is still there, the latest last.
        let mut order: Vec<ConnId> = Vec::new();
        let mut owner: Option<ConnId> = None;
        for (step, works, retries) in steps {
            let (acted, ask) = match step {
                Step::Resize(c, size) => {
                    wanted.insert(c, size);
                    let takes = !mobile(c) || owner == Some(c);
                    if takes { owner = Some(c); }
                    let ask = s.on_resize(c, size.0, size.1, mobile(c));
                    (takes, ask)
                }
                Step::Input(c) => {
                    let takes = !mobile(c) || wanted.contains_key(&c);
                    if takes { owner = Some(c); }
                    let ask = s.on_input(c, mobile(c));
                    (takes, ask)
                }
                Step::Leave(c) => {
                    wanted.remove(&c);
                    order.retain(|o| *o != c);
                    let was = owner == Some(c);
                    if was {
                        // Only a phone gives the size back, to the Desktop that had it last.
                        owner = order.iter().rev().find(|o| {
                            mobile(c) && !mobile(**o) && wanted.contains_key(o)
                        }).copied();
                    }
                    let ask = s.forget(c);
                    (was, ask)
                }
            };
            if let Some(o) = owner {
                order.retain(|x| *x != o);
                order.push(o);
            }
            // Asked for exactly when the owner's size is not the one that is there.
            let of_owner = owner.and_then(|o| wanted.get(&o)).copied();
            prop_assert_eq!(ask, of_owner.filter(|w| acted && *w != applied));
            prop_assert_eq!(s.current(), applied);
            if let (Some(size), true) = (ask, works) {
                s.set_applied(size);
                applied = size;
            }
            if let (Some(o), true) = (owner, retries) {
                // A size that was refused is asked for again.
                let again = s.on_input(o, mobile(o));
                prop_assert_eq!(again, of_owner.filter(|w| *w != applied));
            }
            prop_assert!(s.tracked() <= wanted.len() + usize::from(owner.is_some()));
        }
        for c in 0..CONNS {
            s.forget(c);
        }
        prop_assert_eq!(s.tracked(), 0);
    }
}
