//! Properties of the agents' operations that fixed bugs left behind.

use super::super::attribution::Attribution;
use super::super::peer_rights;
use super::super::peer_serve::PeerSession;
use super::super::property_kit::{agent, bench, few, host, id, join, list, shell, there, Bench};
use super::*;
use ottiri_protocol::agent_control::{InboundLink, Link, TerminalRights};
use ottiri_protocol::peer::{ControlRecord, PeerWrite};
use proptest::prelude::*;

const NEEDS: [Need; 10] = [
    Need::Any,
    Need::Agent,
    Need::User,
    Need::Powerful,
    Need::Control,
    Need::Use,
    Need::Command,
    Need::Answer,
    Need::RemoveLink,
    Need::Removal,
];

/// Terminals 0 to 2 are agents, 3 is a shell. Terminal 0 has Control if `control`, and Links
/// to the others as `links` says.
fn world(control: bool, links: &[Option<bool>]) -> (Bench, Vec<Arc<Terminal>>) {
    let b = bench();
    let ts: Vec<_> = (0..4)
        .map(|n| {
            list(
                &b.d,
                wide(n),
                if n == 3 {
                    shell()
                } else {
                    agent("claude", None)
                },
            )
        })
        .collect();
    let mut r = TerminalRights {
        control,
        ..Default::default()
    };
    for (n, l) in links.iter().enumerate() {
        let Some(answer_prompts) = *l else { continue };
        r.links.push(Link {
            target: TerminalRef::local(wide(n + 1)),
            answer_prompts,
            by: Grantor::Desktop,
            at_ms: 1,
        });
        let mut o = ts[n + 1].rights();
        o.inbound.push(InboundLink {
            holder: TerminalRef::local(wide(0)),
            answer_prompts,
            by: Grantor::Desktop,
            at_ms: 1,
            rev: 0,
            write: None,
            control: None,
        });
        ts[n + 1].set_rights(o);
    }
    ts[0].set_rights(r);
    (b, ts)
}

/// Ids that differ in their first digits, as real ones do.
fn wide(n: usize) -> Uuid {
    Uuid::from_u128((n as u128 + 0xa1) << 120 | n as u128)
}

fn run(b: &Bench, caller: &Caller, op: AgentOp) -> Result<Value, AgentError> {
    let mut target = String::new();
    Ops {
        d: &b.d,
        caller,
        target: &mut target,
        cancel: &AtomicBool::new(true),
    }
    .dispatch(op)
}

fn op(kind: usize, to: Uuid) -> AgentOp {
    let target = TerminalArg::new(to.to_string());
    match kind {
        0 => AgentOp::Read {
            target,
            limit: None,
            before: None,
        },
        1 => AgentOp::Send {
            target,
            text: "hi".into(),
            letter: None,
        },
        2 => AgentOp::Answer {
            target,
            prompt: 1,
            option: 1,
        },
        3 => AgentOp::Name {
            terminal: target,
            name: Some("new".into()),
        },
        4 => AgentOp::Rights { of: Some(target) },
        5 => AgentOp::LinkAdd {
            holder: None,
            target,
            answer_prompts: false,
        },
        6 => AgentOp::LinkAdd {
            holder: None,
            target,
            answer_prompts: true,
        },
        7 => AgentOp::Control {
            terminal: target,
            on: true,
        },
        8 => AgentOp::Close { terminal: target },
        9 => AgentOp::Command {
            target,
            command: AgentCommand::Compact,
            keep: None,
        },
        _ => AgentOp::Wait {
            target,
            reply: None,
            after: None,
            run: None,
            timeout_s: Some(0),
        },
    }
}

proptest! {
    #![proptest_config(few(128))]
    /// Bug: the tools an agent was shown did not match what the Daemon allowed, and Control
    /// answered a Permission Prompt. What an agent is shown is what it can do for some Terminal.
    #[test]
    fn a_tool_is_shown_exactly_when_it_works_for_some_terminal(
        control: bool, links in prop::collection::vec(prop::option::of(any::<bool>()), 3),
    ) {
        // Nobody gives a Link to a shell.
        let links = [links[0], links[1], None];
        let (_b, ts) = world(control, &links);
        let me = Caller::Terminal { t: ts[0].clone(), run: ts[0].run };
        let h = held(&me);
        for n in NEEDS {
            let any = ts[1..].iter().any(|t| authorize(&me, n, Some(t)).is_ok());
            prop_assert_eq!(may(n, &h), any, "{:?}", n);
        }
        for (n, t) in ts[1..].iter().enumerate() {
            let answers = authorize(&me, Need::Answer, Some(t)).is_ok();
            prop_assert_eq!(answers, links[n] == Some(true));
        }
    }

    /// Bug: the answer to an agent without rights told it whether a Terminal exists, and a caller
    /// that had been started again kept acting. Such an operation reads the same for a hidden and
    /// for a missing Terminal, and changes nothing.
    #[test]
    fn an_agent_learns_and_changes_nothing_without_the_right(
        kind in 0usize..11, to in 1usize..4, linked in 0usize..3, stale: bool,
    ) {
        let mut links = [None; 3];
        if linked > 0 {
            links[linked - 1] = Some(false);
        }
        let (b, ts) = world(stale, &links);
        let me = Caller::Terminal { t: ts[0].clone(), run: ts[0].run };
        if stale {
            // Started again since: also with Control the old run does nothing.
            list(&b.d, wide(0), agent("claude", None)).set_rights(ts[0].rights());
        }
        prop_assume!(stale || links[to - 1].is_none() || (kind > 1 && kind < 9));
        let before: Vec<_> = ts.iter().map(|t| (t.rights(), t.info().meta)).collect();
        let done = run(&b, &me, op(kind, wide(to)));
        prop_assert!(done.is_err());
        let after: Vec<_> = ts.iter().map(|t| (t.rights(), t.info().meta)).collect();
        prop_assert_eq!(after, before);
        prop_assert!(ts.iter().all(|t| !t.close_intent()));
        let e = done.unwrap_err();
        if stale {
            prop_assert!([ErrorCode::CallerStaleRun, ErrorCode::PersonOnly].contains(&e.code), "{:?}", e);
        } else if links[to - 1].is_none() {
            let gone = Uuid::from_u128(0xff << 120);
            let missing = run(&b, &me, op(kind, gone)).unwrap_err();
            prop_assert_eq!(e.wire().replace(&wide(to).to_string(), "?"), missing.wire().replace(&gone.to_string(), "?"));
        }
    }

    /// Bug: another computer's agent gave a Link after its Control had been renewed or taken away,
    /// for a Terminal that was closed, with Answer prompts, or for a third computer.
    #[test]
    fn another_computer_gives_a_link_only_under_the_control_it_has_now(
        now in prop::option::weighted(0.9, 1u64..4), later in prop_oneof![6 => Just(None), 1 => Just(Some(0u64)), 1 => (1u64..4).prop_map(Some)],
        closed in prop::bool::weighted(0.3), answer in prop::bool::weighted(0.1),
        bound in prop::bool::weighted(0.9), to_shell in prop::bool::weighted(0.1),
        holder in prop_oneof![4 => 0usize..2, 1 => Just(2)],
        member in prop::bool::weighted(0.85), cut in prop::bool::weighted(0.15),
    ) {
        let (b, ts) = world(false, &[]);
        join(&b.d, if member { &[1] } else { &[2] });
        let me = there(1, 50);
        // Issued under the Control of now, under none, or under another.
        let issued = match later {
            None => now,
            Some(0) => None,
            other => other,
        };
        {
            let mut reg = b.d.reg.lock().unwrap();
            reg.peer.control.push(peer_rights::ForeignControl {
                holder: me.clone(),
                record: ControlRecord { active: now, removed: 0 },
                by: Grantor::Desktop,
                at_ms: 1,
            });
            if closed {
                reg.peer.closed.entry(host(1)).or_default().insert(id(51));
            }
        }
        let session = PeerSession(Arc::default());
        if cut {
            session.0.cut();
        }
        let caller = Caller::Peer {
            host: host(1), host_name: "far".into(), terminal: id(50), run: 1, name: None, agent: None,
            // As read when the request came: it may be out of date.
            team: None,
            key: id(50),
            control: Some(9), issued, session,
        };
        let from = [there(1, 50), there(1, 51), there(2, 50)][holder].clone();
        let at = if to_shell { 3 } else { 1 };
        let op = AgentOp::LinkAdd {
            holder: Some(TerminalArg { host: from.host.clone(), terminal: from.terminal.to_string() }),
            target: TerminalArg::new(wide(at).to_string()),
            answer_prompts: answer,
        };
        let write = bound.then(|| PeerWrite { id: id(90), expect: 0 });
        let done = serve_peer_op(&b.d, &caller, write, op, &AtomicBool::new(false), &mut String::new());
        let right = now.is_some() && issued == now && !answer && bound && !to_shell && member && !cut
            && holder != 2 && !(closed && holder == 1);
        prop_assert_eq!(done.is_ok(), right, "{:?}", done);
        prop_assert_eq!(ts[at].rights().inbound_from(&from).is_some(), right);
        prop_assert!(ts[at].rights().inbound.iter().all(|l| !l.answer_prompts && l.control == now));
    }

    /// Bug: after a restart an agent could not tell a message that was lost from one it had never
    /// sent.
    #[test]
    fn a_lost_message_is_told_from_an_unknown_one(
        sent in prop::collection::vec(0usize..3, 1..6), other in any::<u128>(), bit in 0u32..128,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("attribution.json");
        let mut a = Attribution::load(Some(path.clone()));
        let mut ops = AgentOps::default();
        let mut replies: Vec<(Uuid, usize)> = Vec::new();
        let mut starts = 0;
        for n in sent {
            if n == 0 {
                (a, ops, starts) = (Attribution::load(Some(path.clone())), AgentOps::default(), starts + 1);
            }
            replies.push((mint_reply(ops.run_tag(), |d| a.reply_mac(d)), starts));
        }
        let ids: std::collections::HashSet<Uuid> = replies.iter().map(|(r, _)| *r).collect();
        prop_assert_eq!(ids.len(), replies.len(), "one id for two messages");
        let another = Attribution::load(None);
        for (r, at) in replies {
            let e = ops.unknown_reply(r, |d| a.reply_mac(d), "m".into());
            prop_assert_eq!(e.code == ErrorCode::ReplyLost, at < starts);
            prop_assert_eq!((r.get_version_num(), r.get_variant()), (4, uuid::Variant::RFC4122));
            // Another Daemon gave it, or nobody did: that one never says it was lost.
            for (r, by) in [(r, &another), (Uuid::from_u128(r.as_u128() ^ 1 << bit), &a)] {
                let e = ops.unknown_reply(r, |d| by.reply_mac(d), "m".into());
                prop_assert_eq!((e.code, e.message.as_str()), (ErrorCode::UnknownReply, "m"));
            }
        }
        let e = ops.unknown_reply(Uuid::from_u128(other), |d| a.reply_mac(d), "m".into());
        prop_assert_eq!(e.code, ErrorCode::UnknownReply);
    }
}

proptest! {
    /// Bug: messages that were refused counted against an agent's limit. Only what was done counts,
    /// and nothing counts for another.
    #[test]
    fn only_what_was_done_counts_against_a_limit(
        steps in prop::collection::vec((0usize..3, prop::bool::weighted(0.3)), 1..120),
    ) {
        let ops = AgentOps::default();
        let (max, _) = Kind::Send.limit();
        let mut done = [0usize; 3];
        for (who, refused) in steps {
            match ops.hit(id(who), Kind::Send) {
                Ok(()) => {
                    prop_assert!(done[who] < max);
                    if refused { ops.refund(id(who), Kind::Send) } else { done[who] += 1 }
                }
                Err(e) => {
                    prop_assert_eq!(e.code, ErrorCode::RateLimited);
                    prop_assert_eq!(done[who], max);
                }
            }
        }
    }

    /// An agent starts another with a model and an effort of its choice, and with nothing else:
    /// no parameter that skips permission questions or changes where the other agent sends its
    /// work, what it reads or what it runs.
    #[test]
    fn an_agent_sets_only_the_model_and_the_effort(
        value in "[a-z0-9][a-z0-9._:/-]{0,12}",
        noise in "[a-z ;$`'-]{0,16}",
    ) {
        let can = |agent: &str, option: &str| match agent {
            "claude" | "cursor" => option == "--model",
            "codex" => ["--model", "-m", "-c model_reasoning_effort", "--config model_reasoning_effort"].contains(&option),
            "pi" => ["--model", "--thinking"].contains(&option),
            "opencode" => ["--model", "-m"].contains(&option),
            _ => false,
        };
        let ok = |agent: &str, p: String| check_allowed_params(agent, &[p]).is_ok();
        for (agent, effort) in [("codex", "-c model_reasoning_effort=high"), ("pi", "--thinking high")] {
            let both = [format!("--model {value}"), effort.to_string()];
            prop_assert!(check_allowed_params(agent, &both).is_ok(), "{} {:?}", agent, both);
        }
        for agent in ["claude", "codex", "pi", "cursor", "opencode", "antigravity"] {
            for option in [
                "--model", "-m", "--thinking", "-c model_reasoning_effort", "--config model_reasoning_effort",
                // Close to those, and every one of them does something else.
                "--models", "--model-provider", "--mode", "-c model_provider", "-c model_instructions_file",
                "--config model_providers.x.base_url", "-c model", "-c sandbox_mode", "-c approval_policy",
                "-c notify", "--dangerously-skip-permissions", "--yolo", "--permission-mode", "--settings",
                "--mcp-config", "--append-system-prompt", "--resume", "-p", "--add-dir",
            ] {
                let key = option.contains(' ');
                let allowed = can(agent, option);
                if !key {
                    prop_assert_eq!(ok(agent, format!("{option} {value}")), allowed, "{} {} {}", agent, option, value);
                    prop_assert!(!ok(agent, option.into()), "{} {} alone", agent, option);
                }
                if key || option.starts_with("--") {
                    prop_assert_eq!(ok(agent, format!("{option}={value}")), allowed, "{} {}={}", agent, option, value);
                }
                // Nothing rides along, neither in the same parameter nor in the next one.
                let sep = if key { '=' } else { ' ' };
                for more in [" --yolo", " x", ";x", "$(x)", "`x`"] {
                    prop_assert!(!ok(agent, format!("{option}{sep}{value}{more}")), "{} {} {}{}", agent, option, value, more);
                    if !key && option.starts_with("--") {
                        prop_assert!(!ok(agent, format!("{option}={value}{more}")), "{} {}={}{}", agent, option, value, more);
                    }
                }
                prop_assert!(!ok(agent, format!("{option}{sep}{}", value.repeat(101))), "{} {} without an end", agent, option);
                let two = [format!("{option}{sep}{value}"), "--yolo".to_string()];
                prop_assert!(check_allowed_params(agent, &two).is_err(), "{} {:?}", agent, two);
            }
            prop_assert!(!ok(agent, noise.clone()), "{} {}", agent, noise);
        }
    }

    /// Bug: every call that waited for a change of rights kept its place, so an agent that asked
    /// again and again took them all. Each caller has one, its newest, and there are only so many.
    #[test]
    fn a_waiting_caller_has_one_place(
        max in 1usize..4, steps in prop::collection::vec((0usize..5, any::<bool>()), 1..30),
    ) {
        let ops = AgentOps::default();
        let mut open: Vec<(usize, HeldSlot<'_>)> = Vec::new();
        for (who, ends) in steps {
            if ends {
                open.retain(|(w, _)| *w != who);
                continue;
            }
            let waiting: std::collections::HashSet<usize> = open.iter().map(|(w, _)| *w).collect();
            match ops.enter_held(HeldKey::Terminal(id(who)), max) {
                Ok(s) => {
                    prop_assert!(waiting.contains(&who) || waiting.len() < max);
                    open.push((who, s));
                }
                Err(e) => {
                    prop_assert_eq!(e.code, ErrorCode::Busy);
                    prop_assert!(!waiting.contains(&who) && waiting.len() >= max);
                }
            }
            for (n, (w, s)) in open.iter().enumerate() {
                prop_assert_eq!(s.replaced(), open[n + 1..].iter().any(|(o, _)| o == w));
            }
        }
    }
}

proptest! {
    #![proptest_config(few(2))]
    /// Bug: what the Daemon remembered about messages and limits grew with every caller.
    #[test]
    fn what_is_remembered_about_callers_is_bounded(over in 1usize..40) {
        let ops = AgentOps::default();
        for n in 0..SENDS_KEPT_MAX + over {
            ops.record_send(id(n), SendRecord {
                target: id(0), run: 1, typed: None, print: Default::default(), handed: None, at: Instant::now(), mark: None, from: None,
                command: None,
            });
        }
        prop_assert_eq!(ops.sends.lock().unwrap().len(), SENDS_KEPT_MAX);
        prop_assert!(ops.send_record(id(SENDS_KEPT_MAX + over - 1)).is_some());
        for n in 0..LIMITS_TRACKED_MAX + over {
            ops.hit(id(n), Kind::Send).unwrap();
        }
        prop_assert_eq!(ops.limits.lock().unwrap().len(), LIMITS_TRACKED_MAX);
    }
}
