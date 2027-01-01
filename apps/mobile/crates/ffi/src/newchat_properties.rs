//! The list of Projects for a new chat.

use super::*;
use proptest::prelude::*;

type Use = (String, Option<String>, Option<String>);

fn uses() -> impl Strategy<Value = Vec<Use>> {
    prop::collection::vec(
        (
            "|/a|/a/b|C:\\\\w\\\\x|/é/",
            prop::option::of("|n[12]"),
            prop::option::of("2026-0[1-4]"),
        ),
        0..6,
    )
}

fn json(list: &[Use]) -> Value {
    Value::Array(
        list.iter()
            .map(|(p, n, a)| serde_json::json!({ "path": p, "name": n, "last_active": a }))
            .chain([Value::Null, serde_json::json!({ "name": "no path" })])
            .collect(),
    )
}

proptest! {
    // Bug: a Project used with both agents was listed twice, or with the older of its times;
    // and one broken entry emptied the list.
    #[test]
    fn a_project_is_listed_once_newest_first(claude in uses(), codex in prop::option::of(uses())) {
        let none = vec![];
        let all = merge_projects(&json(&claude), &codex.as_ref().map_or(Value::Null, |c| json(c)), &Value::Null);
        let codex = codex.as_ref().unwrap_or(&none);
        let newest = |l: &[Use], p: &str| l.iter().filter(|u| u.0 == p).map(|u| u.2.clone().unwrap_or_default()).max();
        let mut paths: Vec<&str> = claude.iter().chain(codex).map(|u| u.0.as_str()).filter(|p| !p.is_empty()).collect();
        paths.sort();
        paths.dedup();
        let mut got: Vec<&str> = all.iter().map(|p| p.path.as_str()).collect();
        got.sort();
        prop_assert_eq!(got, paths);
        prop_assert!(all.windows(2).all(|w| w[0].last_active >= w[1].last_active));
        for p in &all {
            let (a, b) = (newest(&claude, &p.path), newest(codex, &p.path));
            prop_assert_eq!(p.last_active.clone(), a.clone().max(b.clone()).unwrap());
            prop_assert_eq!(p.agents.len(), usize::from(a.is_some()) + usize::from(b.is_some()));
            prop_assert_eq!(p.agents[0] == "claude", a.is_some() && a >= b);
            prop_assert!(!p.name.is_empty());
        }
    }
}
