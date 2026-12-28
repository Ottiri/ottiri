//! What a refused Startup Parameter says.

use super::*;
use proptest::prelude::*;

proptest! {
    // Bug: a refusal with a reason code newer than this app was shown as a bare failure, and
    // an entry with quotes, colons or line breaks in it lost its reason.
    #[test]
    fn a_refused_parameter_keeps_its_entry_code_and_reason(
        entry in prop::collection::vec(prop::sample::select(vec!["a", "\"", ": ", "\\", "\n", "é", "--x"]), 1..6).prop_map(|v| v.concat()),
        code in "unknown|secret|[a-z][A-Za-z0-9]{2,12}",
        reason in "[a-z]([a-z :\"]{0,20}[a-z])?",
        before in "|term.relaunch: ",
    ) {
        use ottiri_protocol::startup_params::STARTUP_PARAMETER_REFUSED;
        let message = format!("{before}{STARTUP_PARAMETER_REFUSED}: {}: {code}: {reason}", serde_json::to_string(&entry).unwrap());
        prop_assert_eq!(refusal(FfiError::Daemon { message }), FfiError::ParameterRefused { entry, code, reason });
    }

    // Anything else stays as the computer said it.
    #[test]
    fn another_failure_is_passed_on(message in "[ -~]{0,40}") {
        prop_assume!(!message.contains(ottiri_protocol::startup_params::STARTUP_PARAMETER_REFUSED) && !message.starts_with(RELAUNCHED_NOT_SAVED));
        let e = FfiError::Daemon { message };
        prop_assert_eq!(refusal(e.clone()), e);
    }
}
