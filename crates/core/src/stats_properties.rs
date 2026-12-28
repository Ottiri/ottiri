//! Properties of the usage figures that fixed bugs left behind.

use super::*;
use crate::testutil::Fixture;
use proptest::prelude::*;
use serde_json::json;
use std::time::Duration;

proptest! {
    /// Bug: the chip with the usage limits went blank whenever the newest session had no figures
    /// yet. The newest file that has some is used, however many newer ones have none.
    #[test]
    fn the_newest_known_limits_are_shown(
        files in proptest::collection::hash_map(0u64..1000, (0usize..5, 0u32..100), 0..8),
    ) {
        let fx = Fixture::new();
        let dir = stats_dir(&fx.home());
        fs::create_dir_all(&dir).unwrap();
        for (at, (kind, pct)) in &files {
            let text = match kind {
                0 => json!({"rate_limits": {"five_hour": {"used_percentage": pct}}}).to_string(),
                1 => json!({"rate_limits": {"seven_day": {"used_percentage": pct}}}).to_string(),
                2 => json!({"cost": {}}).to_string(),
                3 => json!({"rate_limits": {}}).to_string(),
                _ => "{".into(),
            };
            let path = dir.join(format!("s{at}.json"));
            fs::write(&path, text).unwrap();
            fx.set_mtime(&path, SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + at));
        }
        let shown = get_global_rate_limits(&fx.ctx());
        let want = files.iter().filter(|f| f.1 .0 < 2).max_by_key(|f| f.0);
        prop_assert_eq!(shown.source_session_id, want.map(|w| format!("s{}", w.0)));
        prop_assert_eq!(shown.five_hour_pct, want.filter(|w| w.1 .0 == 0).map(|w| f64::from(w.1 .1)));
        prop_assert_eq!(shown.seven_day_pct, want.filter(|w| w.1 .0 == 1).map(|w| f64::from(w.1 .1)));
    }
}
