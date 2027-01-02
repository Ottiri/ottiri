//! Properties of what a phone is told about rights that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, host, id, join, list, shell, there, Bench};
use super::super::terminal::Terminal;
use super::*;
use ottiri_protocol::agent_control::{InboundLink, Link, RemovedLink, RequestState};
use ottiri_protocol::msg::{Step, StepKind};
use ottiri_protocol::ring_admin::RemovalMember;
use proptest::prelude::*;
use serde_json::json;
use std::sync::Arc;

/// Terminals 0 and 1 are agents; 2 and 3 are shells, which a phone is not shown.
const ALL: usize = 4;
/// In the name of everything a phone is not shown.
const SECRET: &str = "secret";

fn world() -> (Bench, Vec<Arc<Terminal>>) {
    let b = bench();
    let ts: Vec<_> = (0..ALL)
        .map(|n| {
            let hidden = n > 1;
            let t = list(
                &b.d,
                wide(n),
                if hidden {
                    shell()
                } else {
                    agent("claude", None)
                },
            );
            let name = format!("{} {n}", if hidden { SECRET } else { "open" });
            t.set_record(
                t.spec(),
                json!({ "customTitle": name }).as_object().unwrap().clone(),
            );
            t
        })
        .collect();
    (b, ts)
}

/// Ids that differ in their first digits, as real ones do.
fn wide(n: usize) -> Uuid {
    Uuid::from_u128((n as u128 + 0xa1) << 120 | n as u128)
}

/// Terminal `n` here (below 4), or one of another Host.
fn named(n: usize) -> TerminalRef {
    if n < ALL {
        TerminalRef::local(wide(n))
    } else {
        there(1, n)
    }
}

/// A sender line of Terminal `n`, perhaps cut or of an old name.
fn line_of(ts: &[Arc<Terminal>], n: usize, broken: usize) -> String {
    let line = match ts.get(n) {
        Some(t) => {
            super::super::rights_ops::terminal_sender(t, super::super::ring::host_name()).line()
        }
        None => sender_of(ts, n).line(),
    };
    match broken {
        0 => line,
        1 => line[..line.len() - 3].to_string(),
        _ => line.replace("Terminal \"", &format!("Terminal \"{SECRET} ")),
    }
}

fn sender_of(ts: &[Arc<Terminal>], n: usize) -> ChatSender {
    match ts.get(n) {
        Some(t) => super::super::rights_ops::terminal_sender(t, super::super::ring::host_name()),
        None => ChatSender::Terminal {
            terminal: named(n),
            name: format!("{SECRET} far"),
            agent: "claude".into(),
            host_name: format!("{SECRET} host"),
        },
    }
}

type Seed = (usize, usize, bool);

fn rights_from(ts: &[Arc<Terminal>], kinds: &[Seed]) -> TerminalRights {
    let mut r = TerminalRights {
        control: true,
        ..Default::default()
    };
    for (n, (kind, who, by_agent)) in kinds.iter().enumerate() {
        let by = if *by_agent {
            Grantor::Terminal {
                terminal: named((who + 1) % 6),
            }
        } else {
            Grantor::Desktop
        };
        let hides = !(*who < 2);
        let note = |s: &str| Some(format!("{} {s}", if hides { SECRET } else { "open" }));
        let link = RequestedRight::Link {
            target: Some(named(*who)),
            target_hint: note("box"),
            answer_prompts: false,
        };
        match kind {
            0 => r.links.push(Link {
                target: named(*who),
                answer_prompts: true,
                by,
                at_ms: 1,
            }),
            1 => r.inbound.push(InboundLink {
                holder: named(*who),
                answer_prompts: true,
                by,
                at_ms: 1,
                rev: 1,
                write: None,
                control: None,
            }),
            2 => r.removed.push(RemovedLink {
                holder: named(*who),
                rev: 1,
                write: None,
            }),
            3 => r.requests.push(RightRequest {
                id: id(100 + n),
                right: link,
                reason: note("work"),
                at_ms: 1,
            }),
            _ => r.answered.push(AnsweredRequest {
                id: id(100 + n),
                right: link,
                state: RequestState::Given,
                at_ms: 1,
                answered_at_ms: 1,
                outcome: None,
            }),
        }
    }
    let _ = ts;
    r
}

fn seeds() -> impl Strategy<Value = Vec<Seed>> {
    prop::collection::vec((0usize..5, 0usize..6, any::<bool>()), 0..8)
}

/// Nothing of `text` names a Terminal a phone is not shown.
fn keeps_the_secret(text: &str) -> Result<(), TestCaseError> {
    for n in 2..6 {
        prop_assert!(
            !text.contains(&named(n).terminal.to_string()),
            "names Terminal {n}: {text}"
        );
    }
    prop_assert!(!text.contains(SECRET) && !text.contains(&host(1)), "{text}");
    Ok(())
}

proptest! {
    #![proptest_config(few(96))]
    /// Bug: a phone was told of Terminals it is not shown, and of Terminals of other computers: as
    /// holder, target, grantor or sender, in a request's reason, a title or the text of a message,
    /// also in a sender line that was cut or carried an old name.
    #[test]
    fn a_phone_never_reads_of_a_terminal_it_is_not_shown(
        kinds in seeds(),
        texts in prop::collection::vec((0usize..6, 0usize..3, any::<bool>()), 1..5),
    ) {
        let (b, ts) = world();
        join(&b.d, &[1]);
        let r = rights_from(&ts, &kinds);
        ts[0].set_rights(r.clone());
        let mut title = String::new();
        let mut items = Vec::new();
        let mut quoted = Vec::new();
        for (n, (who, broken, known)) in texts.iter().enumerate() {
            let line = line_of(&ts, *who, *broken);
            title.push_str(&format!("{line}\n"));
            let from = known.then(|| sender_of(&ts, *who));
            let text = format!("{line}\nhello");
            items.push(ChatEntry { id: format!("1:{n}"), at_ms: None, item: ChatItem::User {
                text: text.clone(), truncated: false, from,
            }});
            items.push(ChatEntry { id: format!("1:{n}.1"), at_ms: None, item: ChatItem::Agent {
                text: text.clone(), truncated: false,
            }});
            // Wherever else a conversation can quote it.
            for item in [
                ChatItem::ToolCall {
                    call: None, name: "Bash".into(), summary: text.clone(), input: Some(text.clone()),
                    truncated: false, step: Some(Step {
                        kind: StepKind::Run, target: text.clone(), about: Some(text.clone()),
                        added: None, removed: None,
                    }),
                },
                ChatItem::ToolResult {
                    call: None, text: text.clone(), error: false, truncated: false, declined: false,
                },
                ChatItem::CommandFailed { command: text.clone() },
                ChatItem::Compacted { summary: text, truncated: false },
            ] {
                quoted.push(ChatEntry { id: format!("2:{n}"), at_ms: None, item });
            }
        }
        ts[0].set_record(ts[0].spec(), json!({ "customTitle": "open 0", "title": title }).as_object().unwrap().clone());
        let reg = b.d.reg.lock().unwrap();
        // What the user is told about the one that it sees can name others. Another Host gives no
        // name that a phone may not see.
        let here: Vec<_> = texts.iter().map(|(who, ..)| *who).filter(|who| *who < ALL).collect();
        let named = |who: usize| ottiri_protocol::notice::NoticeSession {
            terminal: Some(TerminalRef::local(ts[who].id)),
            name: ts[who].record().1.get("customTitle").and_then(Value::as_str).map(str::to_owned),
        };
        let told = super::super::notices::Told {
            notices: here.iter().map(|who| serde_json::from_value(json!({
                "id": Uuid::new_v4(), "kind": "question", "at": 1, "for": named(*who), "who": named(*who),
            })).unwrap()).collect(),
            waits_for: here.first().map(|who| serde_json::from_value(json!(named(*who))).unwrap()),
        };
        super::super::notices::set(&b.d, &reg, ts[0].id, told);
        let shown = Shown::of(&reg);
        shown.entries(&mut items);
        keeps_the_secret(&serde_json::to_string(&items).unwrap())?;
        shown.entries(&mut quoted);
        keeps_the_secret(&serde_json::to_string(&quoted).unwrap())?;
        let frame = b.d.terminals_frame(&reg, Role::Mobile).unwrap();
        let text = String::from_utf8_lossy(&frame[5..]).into_owned();
        keeps_the_secret(&text)?;
        // What it is shown stays: the Links to Terminals it sees.
        let v: Value = serde_json::from_str(&text).unwrap();
        prop_assert_eq!(v["list"].as_array().unwrap().len(), 2);
        let open = r.links.iter().filter(|l| shown.terminal(&l.target)).count();
        let now = shown.rights(&r);
        prop_assert_eq!(now.links.len(), open);
        prop_assert_eq!(now.requests.len(), r.requests.len());
        // A whole line of a Terminal it sees is kept.
        for (item, (who, broken, _)) in items.iter().step_by(2).zip(&texts) {
            let ChatItem::User { text, .. } = &item.item else { unreachable!() };
            if *who < 2 && *broken == 0 {
                let line = line_of(&ts, *who, 0);
                prop_assert!(text.starts_with(&line));
            }
        }
    }

    /// Bug: a change of something a phone is not shown still sent it a new list, so it could tell
    /// that something was there.
    #[test]
    fn a_hidden_change_sends_a_phone_nothing_new(before in seeds(), who in 2usize..6, kind in 0usize..3) {
        let (b, ts) = world();
        join(&b.d, &[1]);
        ts[0].set_rights(rights_from(&ts, &before));
        let frame = |b: &Bench| {
            let reg = b.d.reg.lock().unwrap();
            b.d.terminals_frame(&reg, Role::Mobile).unwrap().to_vec()
        };
        let old = frame(&b);
        let mut r = ts[0].rights();
        let more = rights_from(&ts, &[(kind, who, false)]);
        r.links.extend(more.links);
        r.inbound.extend(more.inbound);
        r.removed.extend(more.removed);
        ts[0].set_rights(r);
        ts[2].set_rights(TerminalRights { control: true, ..Default::default() });
        prop_assert_eq!(frame(&b), old);
    }

    /// Bug: the refusal of a phone's change said whether a Terminal it is not shown exists, how full
    /// its hidden records are, or let it approve the removal of a device.
    #[test]
    fn a_refusal_tells_a_phone_nothing_about_what_is_hidden(
        holder in 0usize..5, target in 0usize..6, kind in 0usize..5, full: bool,
    ) {
        let (b, ts) = world();
        join(&b.d, &[1]);
        // 4 stands for a Terminal that does not exist.
        let at = |n: usize| if n == 4 { TerminalRef::local(id(77)) } else { named(n) };
        let mut r = TerminalRights::default();
        if full {
            for n in 0..ottiri_protocol::agent_control::LINKS_MAX {
                r.links.push(Link { target: there(1, 200 + n), answer_prompts: false, by: Grantor::Desktop, at_ms: 1 });
            }
        }
        r.requests.push(RightRequest { id: id(1), reason: None, at_ms: 1, right: RequestedRight::RingRemove {
            member: RemovalMember { key: "k".into(), name: "n".into(), role: "daemon".into(), kind: "daemon".into() },
            enrollment: "e".into(), ring: "r".into(), expires_at_ms: u64::MAX, removal: id(2),
        }});
        r.requests.push(RightRequest { id: id(3), reason: None, at_ms: 1, right: RequestedRight::Link {
            target: Some(at(target)), target_hint: None, answer_prompts: false,
        }});
        ts[0].set_rights(r.clone());
        ts[1].set_rights(r.clone());
        let change = |to: TerminalRef| match kind {
            0 => RightsChange::LinkAdd { target: to, answer_prompts: true },
            1 => RightsChange::LinkRemove { target: to },
            2 => RightsChange::Grant { request: id(1), target: None, answer_prompts: false },
            3 => RightsChange::Grant { request: id(3), target: Some(to), answer_prompts: false },
            _ => RightsChange::Grant { request: id(3), target: None, answer_prompts: false },
        };
        let to = at(target);
        let before: Vec<_> = ts.iter().map(|t| t.rights()).collect();
        let done = term_rights(&b.d, at(holder).terminal, change(to.clone()));
        let hidden_target = kind != 2 && (2..5).contains(&target);
        if done.is_err() || holder > 1 || hidden_target || target == 5 || kind == 2 {
            let e = done.unwrap_err();
            prop_assert_eq!(ts.iter().map(|t| t.rights()).collect::<Vec<_>>(), before);
            if holder > 1 {
                // The same words for a hidden and a missing one.
                prop_assert_eq!(e, unknown(at(holder).terminal));
            } else if kind == 2 {
                prop_assert!(e.starts_with(ErrorCode::PersonOnly.as_str()));
            } else if hidden_target && kind < 4 {
                prop_assert_eq!(e, unknown(to.terminal));
            } else if e.starts_with(ErrorCode::LimitReached.as_str()) {
                prop_assert!(!e.chars().any(|c| c.is_ascii_digit()), "{e}");
            }
        } else {
            keeps_the_secret(&done.unwrap().to_string())?;
        }
    }
}
