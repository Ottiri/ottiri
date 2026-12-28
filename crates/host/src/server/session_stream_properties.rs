//! Properties of a conversation's messages that fixed bugs left behind.

use super::*;
use ottiri_protocol::agent_control::{ChatSender, TerminalRef};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..Default::default() })]
    /// Bug: messages that only just fitted were not sent at all once they named their sender. They
    /// go without it, with the same text.
    #[test]
    fn a_message_that_fits_is_sent_also_with_its_sender(
        n in 1usize..40, slack in -4000i64..9000, named: bool,
    ) {
        let terminal = Uuid::from_u128(1);
        let from = ChatSender::Terminal {
            terminal: TerminalRef::local(terminal), name: "n".repeat(40), agent: "claude".into(),
            host_name: "h".repeat(40),
        };
        let items = |len: usize, named: bool| -> Vec<ChatEntry> {
            (0..n).map(|i| ChatEntry { id: format!("1:{i}"), at_ms: None, item: ChatItem::User {
                text: "x".repeat(len), truncated: false, from: named.then(|| from.clone()),
            }}).collect()
        };
        let size = |v: Vec<ChatEntry>| append_frame(terminal, 1, false, None, v, None).unwrap().len();
        let room = CHAT_PAGE_MAX_BYTES as i64 - size(items(0, false)) as i64 - slack;
        let len = (room / n as i64) as usize;
        let plain = size(items(len, false));
        let sent = fitted_append(terminal, 1, false, None, items(len, named), None);
        prop_assert_eq!(sent.is_some(), plain <= CHAT_PAGE_MAX_BYTES);
        let Some(f) = sent else { return Ok(()) };
        prop_assert!(f.len() <= CHAT_PAGE_MAX_BYTES);
        let v: Value = serde_json::from_slice(&f[5..]).unwrap();
        let got = v["items"].as_array().unwrap();
        prop_assert_eq!(got.len(), n);
        prop_assert!(got.iter().all(|i| i["text"].as_str().unwrap().len() == len));
        let fits = named && size(items(len, true)) <= CHAT_PAGE_MAX_BYTES;
        prop_assert!(got.iter().all(|i| i.get("from").is_some_and(|f| !f.is_null()) == fits));
    }
}
