//! What the person reads when a reply was not typed.

use super::*;
use proptest::prelude::*;

proptest! {
    // Bug: on a computer that cannot take replies the phone said only that something went
    // wrong, or that the reply may have arrived.
    // Bug: a refusal this phone does not know was taken for one it knows.
    #[test]
    fn a_refusal_is_known_exactly_or_passed_on(
        known in prop::sample::select(vec![
            (SUBMIT_NEEDS_YOU, "needs-you"), (SUBMIT_QUEUE_FULL, "queue-full"), (SUBMIT_NOT_CHAT, "not-chat"),
            (EXITED, "ended"), (BACKLOG_FULL, "backlog-full"), (SUBMIT_STUCK, "stuck"),
            (SUBMIT_NO_NONBLOCK, "no-nonblock"), (SUBMIT_UNSUPPORTED, "unsupported"), (UNKNOWN_TERMINAL, "gone"),
        ]),
        before in "|x",
        after in "|: 7f3a|s",
    ) {
        let (text, reason) = known;
        let message = format!("{before}{text}{after}");
        let exact = before.is_empty() && (after.is_empty() || text == UNKNOWN_TERMINAL);
        let want = if exact { refused(reason) } else { FfiError::Daemon { message: message.clone() } };
        let got = admission(Err(FfiError::Daemon { message })).unwrap_err();
        prop_assert!(!got.is_indeterminate());
        prop_assert_eq!(got, want);
    }

    // Bug: a text with a broken photo, or one over the limit, was refused with no reason.
    #[test]
    fn a_text_rule_of_the_computer_reads_as_on_the_phone(rule in prop::sample::select(vec![SubmitTextError::Blank, SubmitTextError::TooLong, SubmitTextError::Control])) {
        let got = admission(Err(FfiError::Daemon { message: rule.to_string() })).unwrap_err();
        prop_assert_eq!(got, invalid(rule));
    }
}
