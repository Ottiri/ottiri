//! Properties of the dropped files a reply holds that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Step {
    Reserve(Vec<usize>),
    Release(usize),
    Sweep,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => prop::collection::vec(0usize..6, 1..4).prop_map(Step::Reserve),
        2 => (0usize..4).prop_map(Step::Release),
        2 => Just(Step::Sweep),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..Default::default() })]
    /// Bug: a photo sent with a message was deleted before the agent had read it. A file that a
    /// waiting message names stays; a refused message holds nothing.
    #[test]
    fn a_file_stays_while_a_message_needs_it(
        steps in prop::collection::vec(step(), 1..16), graced: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = HostCtx::with_home(dir.path().join("home"), dir.path().join("tmp"));
        let drops = Drops::new(if graced { Duration::from_secs(60) } else { Duration::ZERO });
        // Files 0 to 3 are dropped ones; 4 lies elsewhere and 5 is not there.
        let mut files: Vec<String> = (0..4)
            .map(|n| ottiri_core::files::save_dropped_file(&ctx, "aGk=".into(), format!("p{n}.png")).unwrap())
            .collect();
        let other = dir.path().join("other.png");
        std::fs::write(&other, "x").unwrap();
        files.push(other.to_str().unwrap().into());
        files.push(dir.path().join("none.png").to_str().unwrap().into());
        let mut held: Vec<(Vec<usize>, Reservation)> = Vec::new();
        let mut graces = std::collections::HashSet::new();
        let mut there = [true; 4];
        for s in steps {
            match s {
                Step::Reserve(which) => {
                    let names: Vec<String> = which.iter().map(|n| files[*n].clone()).collect();
                    let fits = which.iter().all(|n| *n < 4 && there[*n]);
                    match drops.reserve(&ctx, &names) {
                        Ok((typed, r)) => {
                            prop_assert!(fits);
                            prop_assert_eq!(typed.len(), names.len());
                            held.push((which, r));
                        }
                        Err(e) => prop_assert!(!fits && e == SUBMIT_NOT_DROPPED),
                    }
                }
                Step::Release(n) if n < held.len() => {
                    let (which, _) = held.remove(n);
                    if graced {
                        graces.extend(which);
                    }
                }
                Step::Release(_) => {}
                Step::Sweep => {
                    // Long after: everything nobody needs is old.
                    let later = SystemTime::now() + Duration::from_secs(9_999);
                    drops.sweep(&ctx, Duration::from_secs(10), later);
                    for (n, was) in there.iter_mut().enumerate() {
                        let needed = held.iter().any(|(w, _)| w.contains(&n)) || graces.contains(&n);
                        let now = Path::new(&files[n]).exists();
                        prop_assert_eq!(now, *was && needed, "file {}", n);
                        *was = now;
                    }
                }
            }
        }
    }
}
