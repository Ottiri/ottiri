//! What a computer says, as the phone shows it: nothing guessed, nothing beyond the text.

use super::*;
use proptest::prelude::*;
use serde_json::json;

fn view(more: serde_json::Value) -> TerminalView {
    let mut v = json!({
        "terminal": uuid::Uuid::from_u128(1), "spec": { "cwd": "/p" }, "meta": {}, "createdAtMs": 1,
        "pid": null, "exitCode": null
    });
    for (k, x) in more.as_object().unwrap() {
        v[k] = x.clone();
    }
    let info: ottiri_protocol::msg::TerminalInfo = serde_json::from_value(v).unwrap();
    TerminalView::from(&info)
}

proptest! {
    // Bug: a request of a new kind made all rights of the Terminal disappear, or was read as a
    // request for Control.
    #[test]
    fn a_request_of_a_new_kind_costs_nothing_else(
        control: bool,
        kinds in prop::collection::vec("control|link|broken-link|no-kind|new-[a-z]", 0..6),
    ) {
        let requests: Vec<_> = kinds.iter().enumerate().map(|(i, k)| {
            let right = match k.as_str() {
                "broken-link" => json!({ "kind": "link", "answerPrompts": "no" }),
                "no-kind" => json!({ "answerPrompts": true }),
                k => json!({ "kind": k, "more": 1 }),
            };
            json!({ "id": uuid::Uuid::from_u128(i as u128), "right": right, "atMs": 1 })
        }).collect();
        let got = view(json!({ "rights": { "control": control, "requests": requests } })).rights;
        let want: Vec<_> = kinds.iter().enumerate().filter_map(|(i, k)| Some((uuid::Uuid::from_u128(i as u128).to_string(), match k.as_str() {
            "broken-link" | "no-kind" => return None,
            "control" => RequestedRightView::Control,
            "link" => RequestedRightView::Link { target: None, target_hint: None, answer_prompts: false },
            k => RequestedRightView::Other { kind: k.into() },
        }))).collect();
        prop_assert_eq!(got.is_some(), control || !want.is_empty());
        if let Some(r) = got {
            prop_assert_eq!(r.control, control);
            prop_assert_eq!(r.requests.into_iter().map(|q| (q.id, q.right)).collect::<Vec<_>>(), want);
        }
    }

    // Bug: the length of a sender line that is not in the text emptied the line, or cut it in
    // the middle of a character.
    #[test]
    fn a_sender_line_never_takes_more_than_the_text(text in "[aé😀 ]{0,12}", skip in 0..40u32, sent: bool) {
        let mut line = json!({ "from": "user", "text": text });
        if sent { line["sender"] = json!({ "kind": "user", "hostName": "h", "skip": skip }); }
        let l = view(json!({ "lastLine": line })).last_line.unwrap();
        prop_assert_eq!(l.sender_skip, if sent { skip.min(text.chars().count() as u32) } else { 0 });
        prop_assert_eq!(l.sender.is_some(), sent);
    }
}
