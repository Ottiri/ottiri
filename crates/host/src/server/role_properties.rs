//! Properties of what a phone may do that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, list, shell};
use super::*;
use proptest::prelude::*;
use serde_json::json;

proptest! {
    #![proptest_config(few(128))]
    /// Bug: with the right to rename an agent a phone could have changed its session or its other
    /// data, or a Terminal it is not shown. It may set or clear the name, nothing else.
    #[test]
    fn a_phone_changes_nothing_but_the_name_of_an_agent_it_sees(
        session in prop::option::weighted(0.2, "[a-z]{1,4}"),
        keys in prop::collection::btree_map(
            prop::sample::select(vec!["customTitle", "title", "tabId", "customtitle"]), 0usize..4, 0..3,
        ),
        none in prop::bool::weighted(0.1), kind in 0usize..3,
    ) {
        let b = bench();
        let mut wrapped = agent("claude", None);
        wrapped.shell_mode = Some("raw".into());
        let t = list(&b.d, id(0), [agent("claude", None), shell(), wrapped][kind].clone());
        let value = |v: usize| [json!("name"), json!(null), json!(3), json!({"a": 1})][v].clone();
        let meta: serde_json::Map<String, Value> = keys.iter().map(|(k, v)| (k.to_string(), value(*v))).collect();
        let msg = ClientMsg::TermUpdate { terminal: t.id, session_id: session.clone(), meta: (!none).then_some(meta) };
        let reg = b.d.reg.lock().unwrap();
        let may = check(Role::Mobile, &b.d.ctx, &msg).is_ok() && listed(&reg, Role::Mobile, &t.id).is_ok();
        let only_name = keys.len() == 1 && keys.get("customTitle").is_some_and(|v| *v < 2);
        prop_assert_eq!(may, session.is_none() && !none && only_name && kind == 0);
        // Another Host's connection may send none of this.
        prop_assert!(check(Role::Peer, &b.d.ctx, &msg).is_err() && listed(&reg, Role::Peer, &t.id).is_err());
        prop_assert!(check(Role::Desktop, &b.d.ctx, &msg).is_ok());
    }
}
