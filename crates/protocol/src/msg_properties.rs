//! Properties of decoding that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use serde_json::json;

const WORDS: &str = "SECRET words";

/// Any JSON, with the words somewhere in it.
fn value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        4 => Just(json!(WORDS)),
        1 => Just(json!(7)),
        1 => Just(Value::Null),
        1 => Just(json!("approve")),
    ];
    leaf.prop_recursive(3, 12, 3, |inner| {
        let name = prop::sample::select(vec![
            "op", "kind", "code", "expect", "request", "auth", "nonce", "sig",
        ]);
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..3).prop_map(Value::from),
            prop::collection::vec((name, inner), 0..4).prop_map(|all| Value::Object(
                all.into_iter().map(|(k, v)| (k.into(), v)).collect()
            )),
        ]
    })
}

proptest! {
    /// Bug: when a message with the words of a pairing code was malformed, the refusal quoted what
    /// it could not read, and the words that let a device into the Ring stood in answers and logs.
    /// Such a refusal says the same for every content.
    #[test]
    fn a_refused_pairing_code_is_never_quoted(
        admin in any::<bool>(),
        fields in prop::collection::vec((prop::sample::select(vec!["args", "request", "auth", "caller"]), value()), 0..4),
        code in prop::option::of(value()),
        id in prop::option::of(0u64..100),
    ) {
        let mut message = serde_json::Map::new();
        for (name, value) in fields {
            message.insert(name.into(), value);
        }
        if admin {
            message.insert("t".into(), json!("desktop.ring-admin"));
        } else {
            message.insert("t".into(), json!("agent.op"));
            message.insert("op".into(), json!("ring-approve"));
            if let Some(code) = code {
                message.insert("args".into(), json!({ "code": code }));
            }
        }
        if let Some(id) = id {
            message.insert("id".into(), json!(id));
        }
        let json = serde_json::to_vec(&message).unwrap();
        for error in [decode_inbound(&json).err(), decode_server(&json).err()] {
            let Some(error) = error else { continue };
            let said = format!("{error} {error:?}");
            prop_assert!(!said.contains("SECRET"), "{said}");
        }
    }
}
