//! Properties of agents' messages and rights that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use serde_json::json;

/// A piece of a text: ordinary, or a sender line that is whole, cut or broken. `SECRET` stands in
/// the name of every one that the reader may not see.
fn piece() -> impl Strategy<Value = String> {
    let whole = |name: &str, id: u32| {
        ChatSender::Terminal {
            terminal: TerminalRef::local(Uuid::from_u128(u128::from(id) << 96)),
            name: name.into(),
            agent: "claude".into(),
            host_name: "computer".into(),
        }
        .line()
    };
    let (seen, hidden) = (whole("shown", 1), whole("SECRET", 2));
    prop_oneof![
        3 => prop::sample::select(vec!["\n", " ", "text", "\"", "):", "(", "> ", "\u{1b}[0m", "é"])
            .prop_map(String::from),
        2 => Just(seen),
        2 => Just(hidden.clone()),
        // Cut before its end, by a clip or a narrow column.
        3 => (0..hidden.len()).prop_map(move |n| hidden[..n].to_string()),
        1 => Just(format!("{SENDER_LINE_TERMINAL}SECRET\" no bracket")),
        1 => Just(format!("{SENDER_LINE_TERMINAL}SECRET\u{7}\" (claude):")),
    ]
}

proptest! {
    /// Bug: a phone that may not see a session still read its name, in a sender line that was cut
    /// short, was broken, or named it in the middle of an agent's answer. Only a whole line of a
    /// session that the phone may see stays, and everything else in the text stays as it was.
    #[test]
    fn no_name_of_a_hidden_session_gets_through(pieces in prop::collection::vec(piece(), 0..12)) {
        let text = pieces.concat();
        let visible = |line: &str| !line.contains("SECRET");
        let shown = redact_sender_lines(&text, visible);
        prop_assert!(shown.as_ref() != Some(&text));
        let shown = shown.unwrap_or_else(|| text.clone());
        // Nothing that begins like a sender line is left, but whole ones that may be seen.
        let mut at = 0;
        while let Some((start, name)) = find_sender_line(&shown, at) {
            let end = sender_line_end(&shown, name);
            prop_assert!(end.is_some_and(|end| visible(&shown[start..end])), "{:?}", shown);
            at = end.unwrap();
        }
        // A piece that names a hidden session was cut to where its name does not begin, or is gone.
        let named = shown.match_indices("SECRET").any(|(at, _)| {
            let line = shown[..at].rfind('\n').map_or(0, |n| n + 1);
            shown[line..at].contains(SENDER_LINE_TERMINAL)
        });
        prop_assert!(!named, "{:?}", shown);
        for line in text.lines().filter(|line| !line.contains(SENDER_LINE_TERMINAL)) {
            prop_assert!(shown.contains(line));
        }
    }

    /// Bug: one request of a kind that an older app did not know took away every right of that
    /// session in it, and a list of all sessions could fail with it. An unknown kind reads as
    /// "something else", an entry that makes no sense is left out, and the rest stays.
    #[test]
    fn an_unknown_request_never_hides_the_rest(
        kinds in prop::collection::vec(prop_oneof![
            2 => Just(json!({"kind": "control"})),
            2 => "[a-z-]{1,80}".prop_map(|kind| json!({"kind": kind, "more": [1]})),
            1 => Just(json!({"kind": "link", "answerPrompts": "yes"})),
            1 => Just(json!({"kind": 7})),
            1 => Just(json!("control")),
        ], 0..8),
        control in any::<bool>(),
    ) {
        let request = |(n, right): (usize, &Value)| {
            json!({"id": Uuid::from_u128(n as u128), "right": right, "atMs": n})
        };
        let answered = |(n, right): (usize, &Value)| {
            let mut entry = request((n, right));
            entry["state"] = json!("given");
            entry["answeredAtMs"] = json!(n);
            entry
        };
        let rights: Result<TerminalRights, _> = serde_json::from_value(json!({
            "control": control,
            "requests": kinds.iter().enumerate().map(request).collect::<Vec<_>>(),
            "answered": kinds.iter().enumerate().map(answered).collect::<Vec<_>>(),
        }));
        prop_assert!(rights.is_ok(), "{:?}", rights.err());
        let rights = rights.unwrap();
        prop_assert_eq!(rights.control, control);
        let expected: Vec<(u128, RequestedRight)> = kinds
            .iter()
            .enumerate()
            .filter_map(|(n, right)| {
                let kind = right.get("kind")?.as_str()?;
                Some((n as u128, match kind {
                    "control" => RequestedRight::Control,
                    "link" | "ring-remove" => return None,
                    other => RequestedRight::Other {
                        kind: other.chars().take(OTHER_KIND_MAX).collect(),
                    },
                }))
            })
            .collect();
        let read: Vec<_> = rights.requests.iter().map(|r| (r.id.as_u128(), r.right.clone())).collect();
        prop_assert_eq!(&read, &expected);
        let read: Vec<_> = rights.answered.iter().map(|r| (r.id.as_u128(), r.right.clone())).collect();
        prop_assert_eq!(&read, &expected);
    }
}
