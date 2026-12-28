//! Properties of a profile's way through the builds that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use uuid::Uuid;

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("op-{}", Uuid::new_v4().simple())))
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn named(n: usize) -> String {
    format!("{n:064x}")
}

proptest! {
    // Each case writes real files.
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Bug: after two updates a starter that still named the first build opened that one, which
    /// could not serve the profile. A way back and another update make a circle.
    #[test]
    fn a_profile_knows_every_build_it_left(moves in prop::collection::vec(0usize..6, 1..12)) {
        let root = Root::new();
        let _held = ottiri_profile::prepare(&root.0).unwrap();
        let mut from = [None; 7];
        let mut now = 6;
        for to in moves {
            if to == now {
                continue;
            }
            let record = serde_json::json!({"from": named(now)}).to_string();
            let file = format!("host.upgrade.{}", named(to));
            fs::write(state(&root.0).unwrap().join(file), record).unwrap();
            from[to] = Some(now);
            now = to;
            let mut left = Vec::new();
            let mut at = now;
            while let Some(before) = from[at].filter(|before| !left.contains(before)) {
                left.push(before);
                at = before;
            }
            for old in 0..8 {
                prop_assert_eq!(descends(&root.0, &named(now), &named(old)), left.contains(&old), "{} to {}", old, now);
            }
        }
    }
}
