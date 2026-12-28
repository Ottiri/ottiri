//! One thing in a file that this version cannot read costs only itself.

use super::*;
use proptest::prelude::*;
use serde_json::{json, Value};

/// A value of any kind but the right one.
fn odd() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        Just(json!(7)),
        Just(json!([])),
        Just(json!({ "a": 1 })),
        Just(json!("")),
        Just(json!(true)),
    ]
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().to_path_buf());
    (dir, store)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    // Bug: one broken favourite or Startup Parameter emptied the whole file: the lock time and
    // the notification switches were back at their defaults, and the next save made it final.
    #[test]
    fn a_broken_preference_costs_only_itself(
        favourites in prop::collection::vec(prop_oneof![
            3 => ("[a-c]{0,2}", "/[a-c]{0,2}").prop_map(|(h, p)| json!({ "host": h, "path": p, "name": "n", "addedAtMs": 1 })),
            2 => odd(),
        ], 0..6),
        parameters in prop::collection::vec(prop_oneof![
            3 => "--[a-c]".prop_map(Value::from),
            1 => " --a|--b |-\u{7}".prop_map(Value::from),
            1 => odd(),
        ], 0..6),
        list_is_odd in prop::option::weighted(0.2, odd()),
        lock in 0..5usize,
        push: bool,
        new in "[a-z]{1,4}",
    ) {
        let (_dir, store) = store();
        let good: Vec<&Value> = favourites.iter().filter(|f| f["host"].as_str().is_some_and(|h| !h.is_empty())).collect();
        let mut offered: Vec<&str> = vec![];
        for p in parameters.iter().filter_map(Value::as_str) {
            if p.starts_with("--") && !p.ends_with(' ') && !offered.contains(&p) { offered.push(p); }
        }
        let list = |v: &Vec<Value>| list_is_odd.clone().unwrap_or(json!(v));
        let file = json!({
            "v": 1, "appLockAfterS": APP_LOCK_CHOICES_S[lock], "pushFinished": push, "favourites": list(&favourites),
            "startupParameters": { "claude": list(&parameters), "": ["--x"] }, "later": new,
        });
        fs::write(store.dir().join(PREFS_FILE), file.to_string()).unwrap();
        for _ in 0..2 {
            let p = store.load_prefs();
            prop_assert_eq!(p.app_lock_after_s(), APP_LOCK_CHOICES_S[lock]);
            prop_assert_eq!(p.push_triggers(), (true, push, true));
            prop_assert_eq!(&p.other["later"], &json!(new));
            let (good, offered) = if list_is_odd.is_some() { (vec![], vec![]) } else { (good.clone(), offered.clone()) };
            prop_assert_eq!(p.favourites.iter().map(|f| (json!(f.host), json!(f.path))).collect::<Vec<_>>(),
                good.iter().map(|f| (f["host"].clone(), f["path"].clone())).collect::<Vec<_>>());
            prop_assert_eq!(p.startup_parameters.get("claude").cloned().unwrap_or_default(), offered);
            prop_assert_eq!(p.startup_parameters.get(""), None);
            // Saved and read again it is the same.
            store.save_prefs(&p).unwrap();
        }
    }

    // Bug: the record of this phone's access from another version took the Ring's pass with it.
    #[test]
    fn a_broken_own_record_leaves_the_pass(phone in odd(), install in prop::option::of("[a-z]{3}")) {
        let (_dir, store) = store();
        let mut file = json!({ "v": 1, "refresh": "r", "phone": phone });
        if let Some(i) = &install { file["install"] = json!(i); }
        fs::write(store.dir().join(ENTITLEMENT_FILE), file.to_string()).unwrap();
        let c = store.load_entitlement();
        prop_assert_eq!((c.install, c.refresh.as_deref(), c.phone), (install, Some("r"), None));
    }
}
