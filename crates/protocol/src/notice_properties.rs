//! What a device and a Host of another version may rely on (ADR-0014), and the examples of
//! `testdata/notice.json`.

use super::*;
use crate::agent_control::{AgentOp, TerminalArg};
use crate::msg::{decode_inbound, encode_msg, ClientMsg, TerminalInfo};
use proptest::prelude::*;
use serde_json::json;

const KINDS: [NoticeKind; 7] = [
    NoticeKind::Question,
    NoticeKind::Access,
    NoticeKind::Needed,
    NoticeKind::Finished,
    NoticeKind::Stopped,
    NoticeKind::NoNews,
    NoticeKind::StillGoing,
];

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn plain(n: u128, kind: NoticeKind) -> Notice {
    Notice {
        id: id(n),
        kind,
        at: 1_798_800_000_000,
        seen: false,
        text: None,
        text_at: None,
        belongs_to: None,
        why: None,
        who: None,
        more: 0,
        worked: 0,
        took_ms: None,
    }
}

fn session(n: u128, name: &str) -> NoticeSession {
    NoticeSession {
        terminal: Some(TerminalRef::local(id(n))),
        name: Some(name.into()),
    }
}

fn info() -> Value {
    json!({"terminal": id(1), "spec": {"agent": "claude", "sessionId": null, "cwd": "/p",
            "shellMode": null, "shellCommand": null, "skipPermissions": null},
        "meta": {}, "createdAtMs": 1, "pid": 2, "exitCode": null})
}

proptest! {
    /// A notice or a field of a newer Host never hides the session or another notice: what this
    /// side can read stays, in its order, and the rest is absent.
    #[test]
    fn a_newer_host_hides_nothing(
        kinds in prop::collection::vec(prop::option::of(0..KINDS.len()), 0..8),
        odd in prop::sample::select(vec![json!("new"), json!(7), json!({"a": 1}), json!([])]),
    ) {
        let mut list = Vec::new();
        let mut want = Vec::new();
        for (n, kind) in kinds.iter().enumerate() {
            let notice = plain(n as u128, kind.map_or(NoticeKind::Finished, |k| KINDS[k]));
            let mut one = serde_json::to_value(&notice).unwrap();
            for field in ["why", "who", "for", "textAt", "tookMs", "later"] {
                one[field] = odd.clone();
            }
            match kind {
                Some(_) => want.push((notice.id, notice.kind)),
                None => one["kind"] = odd.clone(),
            }
            list.push(one);
        }
        let mut raw = info();
        raw["notices"] = json!(list);
        raw["waitsFor"] = json!("new");
        let read: TerminalInfo = serde_json::from_value(raw).unwrap();
        let got: Vec<_> = read.notices.iter().map(|n| (n.id, n.kind)).collect();
        prop_assert_eq!(got, want);
        prop_assert!(read.notices.iter().all(|n| n.why.is_none()));
    }
}

/// A Host without notices lists none, and one with them adds nothing to a session that has none:
/// the same bytes as before.
#[test]
fn nothing_to_tell_is_nothing_on_the_wire() {
    let read: TerminalInfo = serde_json::from_value(info()).unwrap();
    assert!(read.notices.is_empty() && read.waits_for.is_none());
    let text = serde_json::to_string(&read).unwrap();
    assert!(!text.contains("notices") && !text.contains("waitsFor"));
    let send = AgentOp::Send {
        target: TerminalArg::new("a41d0000"),
        text: "hi".into(),
        letter: None,
    };
    assert!(!serde_json::to_string(&send).unwrap().contains("letter"));
}

/// One of each message, as `testdata/notice.json` has it for the programs in other languages.
fn examples() -> Value {
    let finished = Notice {
        text: Some("The import is ready to try.".into()),
        worked: 2,
        took_ms: Some(2_280_000),
        ..plain(1, NoticeKind::Finished)
    };
    let gap = Notice {
        seen: true,
        text: Some("The import is ready to try.".into()),
        text_at: Some(1_798_799_000_000),
        why: Some(NoticeWhy::Unchecked),
        who: Some(session(8, "Tester")),
        more: 1,
        worked: 3,
        took_ms: Some(2_280_000),
        ..plain(2, NoticeKind::Finished)
    };
    let question = Notice {
        belongs_to: Some(session(7, "Import")),
        ..plain(3, NoticeKind::Question)
    };
    let silent = Notice {
        why: Some(NoticeWhy::Offline),
        who: Some(NoticeSession::default()),
        ..plain(4, NoticeKind::NoNews)
    };
    let needed = Notice {
        text: Some("Please accept the licence in Xcode.".into()),
        ..plain(5, NoticeKind::Needed)
    };
    let others = [
        NoticeKind::Access,
        NoticeKind::Stopped,
        NoticeKind::StillGoing,
    ];
    let mut notices = vec![finished, gap, question, silent, needed];
    notices.extend((6u128..).zip(others).map(|(n, kind)| plain(n, kind)));
    let waits = WaitsFor {
        who: session(8, "Programmer"),
        more: 1,
        text: Some("The import is ready to try.".into()),
    };
    let message = |id, msg: &ClientMsg| -> Value {
        let frame = encode_msg(msg, Some(id)).unwrap();
        assert_eq!(&decode_inbound(&frame[5..]).unwrap().msg, msg);
        serde_json::from_slice(&frame[5..]).unwrap()
    };
    let seen = |done| ClientMsg::NoticeSeen {
        terminal: id(7),
        notice: id(5),
        done,
    };
    let notify = ClientMsg::AgentOp {
        caller: None,
        op: AgentOp::Notify {
            kind: NotifyKind::Needed,
            text: "Please accept the licence in Xcode.".into(),
        },
    };
    let ask = ClientMsg::PeerOp {
        caller: None,
        write: None,
        op: AgentOp::Receipts {
            letters: vec![id(0xa), id(0xd)],
        },
    };
    let empty = Receipt {
        letter: id(0xd),
        state: ReceiptState::Unknown,
        sent: Vec::new(),
        cut: false,
        session: None,
        why: None,
        silent_ms: None,
        back: None,
        held: false,
        pending: false,
        needs_you: false,
    };
    let receipts = Receipts {
        receipts: vec![
            Receipt {
                letter: id(0xa),
                state: ReceiptState::Lost,
                sent: vec![
                    LetterRef {
                        letter: id(0xb),
                        host: None,
                    },
                    LetterRef {
                        letter: id(0xc),
                        host: Some("<sign key>".into()),
                    },
                ],
                session: Some(session(8, "Programmer")),
                why: Some(NoticeWhy::Closed),
                silent_ms: Some(1_000),
                back: Some(crate::msg::ReturnReason::NotReady),
                held: true,
                pending: true,
                needs_you: true,
                ..empty.clone()
            },
            empty,
        ],
    };
    let told = [
        Told::User,
        Told::UserAtTheEnd,
        Told::Manager,
        Told::ManagerAndUser,
        Told::Asker,
    ]
    .map(|told| Notified { told });
    json!({
        "notices": notices,
        "waitsFor": waits,
        "seen": message(7, &seen(false)),
        "done": message(8, &seen(true)),
        "notify": message(9, &notify),
        "notified": told,
        "receipts": message(10, &ask),
        "receiptsAnswer": receipts,
    })
}

/// The examples are what this version writes, and it reads them back unchanged. After a change
/// that is meant: `OTTIRI_BLESS=1 cargo test -p ottiri-protocol examples_are`.
#[test]
fn the_examples_are_what_is_written() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/notice.json");
    let now = examples();
    if std::env::var_os("OTTIRI_BLESS").is_some() {
        std::fs::write(path, serde_json::to_string_pretty(&now).unwrap() + "\n").unwrap();
    }
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(kept, now);
    let notices: Vec<Notice> = serde_json::from_value(kept["notices"].clone()).unwrap();
    assert!(KINDS.iter().all(|k| notices.iter().any(|n| n.kind == *k)));
    assert_eq!(json!(notices), kept["notices"]);
    let waits: WaitsFor = serde_json::from_value(kept["waitsFor"].clone()).unwrap();
    assert_eq!(json!(waits), kept["waitsFor"]);
    let receipts: Receipts = serde_json::from_value(kept["receiptsAnswer"].clone()).unwrap();
    assert_eq!(json!(receipts), kept["receiptsAnswer"]);
}
