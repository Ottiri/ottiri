//! Properties of the tools' arguments that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

proptest! {
    /// Bug: an agent for another Host was started on this one, with its first message, where the
    /// Host was not understood. It is another operation, or refused.
    #[test]
    fn an_agent_for_another_host_never_starts_here(
        host in prop_oneof![
            3 => "[a-z]{0,6}".prop_map(|h| json!(h)), 1 => Just(json!(3)), 1 => Just(json!({"key": "a"})),
            1 => Just(Value::Null),
        ],
        given: bool, message in prop::option::of("[a-z]{1,5}"),
    ) {
        let mut a = json!({"agent": "claude", "project": "/w"});
        if given { a["host"] = host.clone(); }
        if let Some(m) = &message { a["firstMessage"] = json!(m); }
        let here = !given || host.is_null();
        match (find("ottiri_open").unwrap().to_op)(&a) {
            Ok(AgentOp::Open { first_message, .. }) => {
                prop_assert!(here);
                prop_assert_eq!(first_message, message);
            }
            Ok(AgentOp::OpenOn { host: h, first_message, .. }) => {
                prop_assert_eq!(json!(h), host);
                prop_assert_eq!(first_message, message);
            }
            Ok(other) => prop_assert!(false, "{:?}", other),
            Err(_) => prop_assert!(!here && !host.is_string()),
        }
    }
}
