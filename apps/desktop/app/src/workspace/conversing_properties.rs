//! Properties of the box for a reply that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use slint::platform::Key as Pressed;

proptest! {
    /// Bug: what was typed after a click on the messages was lost. It goes to the cursor of the
    /// reply, in place of what is selected there, and never costs anything else.
    #[test]
    fn typed_text_goes_to_the_cursor(
        draft in "[a-zé界 ]{0,12}",
        text in "[a-zé界 ]{1,4}",
        anchor in 0usize..40,
        cursor in 0usize..40,
    ) {
        let (now, at) = put(&draft, (anchor, cursor), &text);
        let (start, end) = (anchor.min(cursor), anchor.max(cursor));
        prop_assert!(now[..at].ends_with(&text));
        let before = &now[..at - text.len()];
        let after = &now[at..];
        if draft.is_char_boundary(start) && draft.is_char_boundary(end) {
            prop_assert_eq!((before, after), (&draft[..start], &draft[end..]));
        } else {
            // The draft is another one by now.
            prop_assert_eq!((before, after), (draft.as_str(), ""));
        }
    }

    /// Bug: keys that write nothing, such as an arrow, would write a box into the reply.
    #[test]
    fn only_text_is_typed(text in "[a-zß@é 👍界]{0,3}", key in prop::sample::select(vec![
        Pressed::UpArrow, Pressed::F1, Pressed::Home, Pressed::Delete, Pressed::Escape,
        Pressed::Tab, Pressed::Return, Pressed::Backspace, Pressed::Shift, Pressed::Control,
        Pressed::Alt, Pressed::AltGr,
    ])) {
        prop_assert_eq!(printable(&text), !text.is_empty());
        let key = slint::SharedString::from(key);
        prop_assert!(!printable(&key), "{key:?}");
    }

    /// Bug: one failed connection made the window say for good that a session has no
    /// Conversation. Only an answer of the Host itself is a refusal.
    #[test]
    fn a_lost_connection_is_no_refusal(message in ".{0,9}", code in prop::sample::select(vec![
        HostErrorCode::UnknownHost, HostErrorCode::Offline, HostErrorCode::Incompatible,
        HostErrorCode::Timeout, HostErrorCode::Busy, HostErrorCode::Indeterminate,
        HostErrorCode::Remote, HostErrorCode::Invalid,
    ])) {
        let answered = matches!(code, HostErrorCode::Remote | HostErrorCode::Invalid);
        prop_assert_eq!(refuses(&HostError::new(code, message)), answered);
    }
}
