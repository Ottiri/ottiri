//! Properties of the plugin settings that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: a project's settings file was read whatever it was, so one that never ends stopped the
    /// Host. Only a file of a size that settings have is read, and all of it.
    #[test]
    fn a_settings_file_without_end_is_not_read(
        plugins in proptest::collection::hash_map("[a-z@]{1,8}", any::<bool>(), 1..5),
        size in prop_oneof![0u64..4096, (1u64 << 20) - 3..(1 << 20) + 4],
    ) {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("settings.json");
        let mut text = serde_json::json!({ "enabledPlugins": plugins }).to_string();
        let more = (size as usize).saturating_sub(text.len());
        text.push_str(&" ".repeat(more));
        fs::write(&path, &text).unwrap();
        let want = if text.len() > 1 << 20 { HashMap::new() } else { plugins };
        prop_assert_eq!(read_enabled_plugins(&path), want);
        prop_assert!(read_enabled_plugins(t.path()).is_empty());
    }
}
