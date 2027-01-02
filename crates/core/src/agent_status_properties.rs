//! Properties of the Agent Status that fixed bugs left behind. An agent is played through random
//! turns: what it writes, what its hooks report and what the user types goes to the
//! [`Tracker`], and the status must be what the played agent does.

use super::*;
use proptest::prelude::*;
use proptest::sample::{select, Index};
use serde_json::json;

fn tracker(agent: &str) -> Tracker {
    Tracker::new(&LaunchSpec {
        agent: Some(agent.into()),
        ..Default::default()
    })
}

fn codex_says(state: &str) -> Vec<u8> {
    let kind = if state == "blocked" {
        ":kind=permission"
    } else {
        ""
    };
    format!("\x1b]7501;state={state}:app=codex{kind}\x1b\\").into_bytes()
}

/// What may happen to a Codex. A step that cannot happen now is left out.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// A message, and Enter.
    Message,
    /// A command that starts no turn (`/status`), and Enter.
    Command,
    /// It asks for a permission.
    Asks,
    Yes,
    No,
    Interrupt,
    /// The turn ends, and `notify` reports it, or does not (`/compact`, `!ls`).
    Ends {
        reported: bool,
    },
    /// Enter with nothing typed, an arrow, or what the terminal sends by itself.
    Nothing,
}

fn step() -> impl Strategy<Value = Step> {
    use Step::*;
    prop_oneof![
        3 => Just(Message),
        1 => Just(Command),
        3 => Just(Asks),
        2 => Just(Yes),
        2 => Just(No),
        1 => Just(Interrupt),
        2 => any::<bool>().prop_map(|reported| Ends { reported }),
        1 => Just(Nothing),
    ]
}

/// What may happen to a Claude Code. A step that cannot happen now is left out.
#[derive(Debug, Clone, Copy)]
enum ClaudeStep {
    Message,
    Asks,
    /// Its screen says that it goes on, before a hook does.
    Yes,
    /// Its screen says that the turn was interrupted. No hook does.
    No,
    Esc(u8),
    Ends {
        waits: bool,
    },
    WorkIsOver,
    Looks,
}

fn claude_step() -> impl Strategy<Value = ClaudeStep> {
    use ClaudeStep::*;
    prop_oneof![
        3 => Just(Message),
        3 => Just(Asks),
        2 => Just(Yes),
        2 => Just(No),
        1 => select(vec![0x1b, 0x03]).prop_map(Esc),
        3 => any::<bool>().prop_map(|waits| Ends { waits }),
        1 => Just(WorkIsOver),
        1 => Just(Looks),
    ]
}

/// Output of a program in pieces, as reads may cut it.
fn output(t: &mut Tracker, bytes: &[u8], cuts: &[Index], told: &mut Vec<AgentStatus>) {
    let mut at: Vec<usize> = cuts.iter().map(|c| c.index(bytes.len() + 1)).collect();
    at.push(bytes.len());
    at.sort_unstable();
    let mut from = 0;
    for to in at {
        if t.on_output(&bytes[from..to]) {
            told.extend(t.status());
        }
        from = to;
    }
}

proptest! {
    /// Bug: "No" to a question of Codex left the session on Running, Enter on a command without a
    /// turn began one that never ended, `/compact` never ended, and an Esc at a question was told
    /// twice. Codex writes its state itself, and that counts.
    #[test]
    fn the_status_of_codex_is_what_codex_does(
        steps in prop::collection::vec(step(), 1..25),
        cuts in prop::collection::vec(any::<Index>(), 0..6),
        bell in any::<bool>(),
    ) {
        use AgentStatus::*;
        let mut t = tracker("codex");
        let mut now = None;
        let mut first = Vec::new();
        output(&mut t, &codex_says("idle"), &cuts, &mut first);
        for step in steps {
            let mut told = Vec::new();
            let key = |t: &mut Tracker, data: &[u8], told: &mut Vec<AgentStatus>| {
                if t.on_input(data) {
                    told.extend(t.status());
                }
            };
            let was = now;
            let turn = matches!(now, Some(Working | NeedsYou));
            let out: Vec<u8> = match step {
                Step::Message | Step::Command if turn => continue,
                Step::Asks if now != Some(Working) => continue,
                Step::Yes | Step::No if now != Some(NeedsYou) => continue,
                Step::Interrupt if !turn => continue,
                Step::Ends { .. } if now != Some(Working) => continue,
                Step::Message => {
                    key(&mut t, b"fix it", &mut told);
                    key(&mut t, b"\r", &mut told);
                    now = Some(Working);
                    codex_says("working")
                }
                Step::Command => {
                    key(&mut t, b"/status", &mut told);
                    key(&mut t, b"\r", &mut told);
                    b"  Model: x\r\n".to_vec()
                }
                Step::Asks => {
                    now = Some(NeedsYou);
                    let mut out = codex_says("blocked");
                    let end: &[u8] = if bell { b"\x07" } else { b"\x1b\\" };
                    out.extend([&b"\x1b]9;Approval requested: rm -r x"[..], end].concat());
                    out
                }
                Step::Yes => {
                    key(&mut t, b"1", &mut told);
                    now = Some(Working);
                    codex_says("working")
                }
                Step::No => {
                    key(&mut t, b"3", &mut told);
                    now = Some(Finished);
                    [codex_says("working"), codex_says("idle")].concat()
                }
                Step::Interrupt => {
                    key(&mut t, b"\x1b", &mut told);
                    now = Some(Finished);
                    [codex_says("working"), codex_says("idle")].concat()
                }
                Step::Ends { reported } => {
                    now = Some(Finished);
                    let out = codex_says("done");
                    output(&mut t, &out, &cuts, &mut told);
                    let late = if reported {
                        t.on_event(Finished).unwrap()
                    } else {
                        t.on_done_unreported()
                    };
                    if late {
                        told.extend(t.status());
                    }
                    // Neither is told again.
                    prop_assert!(!t.on_done_unreported() && !t.on_event(Finished).unwrap());
                    Vec::new()
                }
                Step::Nothing => {
                    key(&mut t, b"\x1b[A", &mut told);
                    key(&mut t, b"\x1b[I", &mut told);
                    if !turn {
                        key(&mut t, b"\r", &mut told);
                    }
                    Vec::new()
                }
            };
            output(&mut t, &out, &cuts, &mut told);
            prop_assert_eq!(t.status(), now, "{:?}, told {:?}", step, told);
            let ends = told.iter().filter(|s| **s == Finished).count();
            let want = usize::from(now == Some(Finished) && was != now);
            prop_assert_eq!(ends, want, "{:?} told {:?}", step, told);
        }
    }

    /// Bug: "No" ended a turn of Claude Code and no hook said so, and an agent that ended its turn
    /// to wait for its own compile was shown as finished. The status is what the played agent
    /// does: it runs, asks, waits for work it left running, or is done.
    #[test]
    fn the_status_of_claude_is_what_claude_does(
        steps in prop::collection::vec(claude_step(), 1..30),
    ) {
        use AgentStatus::*;
        let mut t = tracker("claude");
        // Whether a turn runs, it asks, and it left work running.
        let (mut turn, mut asks, mut left) = (false, false, false);
        for step in steps {
            let was = t.status();
            let changed = match step {
                ClaudeStep::Message if !asks => {
                    (turn, left) = (true, false);
                    t.on_event(Working).unwrap()
                }
                // A subagent that it waits for can ask as well.
                ClaudeStep::Asks if (turn || left) && !asks => {
                    asks = true;
                    t.on_event(NeedsYou).unwrap()
                }
                ClaudeStep::Yes if asks => {
                    asks = false;
                    if left { t.on_aside() } else { t.on_resumed() }
                }
                ClaudeStep::No if asks => {
                    (asks, turn) = (false, false);
                    t.on_interrupted()
                }
                ClaudeStep::Esc(key) if turn || asks => {
                    (asks, turn) = (false, false);
                    t.on_input(&[key])
                }
                ClaudeStep::Ends { waits } if turn && !asks => {
                    (turn, left) = (false, waits);
                    t.on_turn_end(waits).unwrap()
                }
                ClaudeStep::WorkIsOver if left && !asks => {
                    left = false;
                    t.on_waited()
                }
                // It says so whenever it is looked at: nothing is new.
                ClaudeStep::Looks if !asks => t.on_aside() || (!left && t.on_waited()),
                _ => continue,
            };
            let now = match () {
                _ if asks => NeedsYou,
                _ if turn || left => Working,
                _ if was.is_none() => continue,
                _ => Finished,
            };
            prop_assert_eq!(t.status(), Some(now), "{:?}", step);
            prop_assert_eq!(changed, was != Some(now), "{:?}", step);
            prop_assert_eq!(t.waits(), left, "{:?}", step);
        }
        prop_assert!(t.on_exit() && !t.on_exit());
        for s in [Working, NeedsYou, Finished] {
            prop_assert_eq!(t.on_event(s), Ok(false));
        }
        prop_assert_eq!(t.status(), Some(Ended));
    }

    /// Bug: any Enter began a turn of a Codex that does not write its state, also in an empty
    /// input: the session was on Running until the next message.
    #[test]
    fn enter_begins_a_turn_only_when_something_was_typed(
        keys in prop::collection::vec(select(vec![
            (&b"\x7f"[..], false), (b"\x15", false), (b"\x17", false), (b" ", false),
            // What a terminal sends by itself.
            (b"\x1b[I", false), (b"\x1b[O", false), (b"\x1b[12;40R", false),
            (b"\x1b[?62;c", false), (b"\x1b[<0;10;5M", false),
            (b"\x1b]11;rgb:0/0/0\x07", false),
            (b"h", true), (b"/status", true), (b"\x1b[200~two\nlines\x1b[201~", true),
            // It may bring an earlier message back.
            (b"\x1b[A", true),
        ]), 0..8),
        asked in any::<bool>(),
    ) {
        let mut t = tracker("codex");
        if asked {
            // The question at the start was answered with keys that are no text.
            t.on_question(Some("a"));
            t.on_input(b"1");
            t.on_question(None);
        }
        t.on_empty_composer();
        let mut typed = false;
        for (key, types) in keys {
            typed |= types;
            prop_assert!(!t.on_input(key), "{key:?}");
        }
        prop_assert_eq!(t.on_input(b"\r"), typed);
        prop_assert_eq!(t.status(), typed.then_some(AgentStatus::Working));
    }

    /// Bug: nothing showed that an agent asks at its start whether to trust the folder, and the
    /// Host stopped looking when Codex drew its input first. It is asked until the question is
    /// gone, whatever is typed, another question counts anew, and the start is over only with a report of the agent.
    #[test]
    fn a_question_at_the_start_needs_an_answer_until_it_is_gone(
        agent in select(vec!["claude", "codex"]),
        looks in prop::collection::vec(select(vec![None, Some("a"), Some("b")]), 1..10),
        key in select(vec![&b"1"[..], b"\r", b"\x1b", b"y", b"\x1b[B"]),
        at in any::<Index>(),
        report in select(vec![AgentStatus::Working, AgentStatus::Finished, AgentStatus::NeedsYou]),
    ) {
        let mut t = tracker(agent);
        let over = at.index(looks.len());
        let mut before = None;
        for (i, shown) in looks.iter().enumerate() {
            if i == over {
                t.on_event(report).unwrap();
            }
            let changed = t.on_question(*shown);
            prop_assert_eq!(t.started(), i >= over);
            if i >= over {
                prop_assert!(!changed);
                prop_assert_eq!(t.status(), Some(report));
                continue;
            }
            prop_assert_eq!(changed, *shown != before);
            before = *shown;
            prop_assert_eq!(t.status(), shown.map(|_| AgentStatus::NeedsYou));
            if shown.is_some() {
                prop_assert!(!t.on_input(key), "{key:?}");
                prop_assert!(!t.on_interrupted() && !t.on_resumed());
            }
        }
    }

    /// Bug: a turn of Claude Code that failed (no login, a rate limit) was on Running for ever:
    /// another hook fires then. Each hook runs the Host's program, wherever it is, and says what
    /// its event means.
    #[test]
    fn every_end_of_a_claude_turn_is_reported(exe in "/[a-zA-Z0-9 '\"$\\\\_.-]{1,30}") {
        let v: serde_json::Value =
            serde_json::from_str(&claude_settings_json(Path::new(&exe))).unwrap();
        for (event, status) in [
            ("UserPromptSubmit", "working"),
            ("PostToolUse", "working"),
            ("Notification", "needs-you"),
            ("Stop", "finished"),
            ("StopFailure", "finished"),
            ("SessionEnd", "ended"),
        ] {
            let hook = &v["hooks"][event][0]["hooks"][0];
            // Windows starts the program itself, elsewhere a shell does.
            let (command, args) = match cfg!(windows) {
                true => (exe.clone(), serde_json::json!(["event", "-", status, "--stdin"])),
                false => {
                    let line = format!("{} event - {status} --stdin", posix_quote(&exe));
                    (line, serde_json::Value::Null)
                }
            };
            prop_assert_eq!(hook["command"].as_str(), Some(&*command), "{}", event);
            prop_assert_eq!(&hook["args"], &args, "{}", event);
        }
    }

    /// Bug: `/clear` and `/resume` in Claude Code end its session, and the Terminal was shown as
    /// ended for good although the agent went on in the next session.
    #[test]
    fn only_an_end_that_starts_no_other_session_is_an_end(
        reason in prop_oneof![
            select(vec!["clear", "resume", "logout", "prompt_input_exit", "other"]).prop_map(String::from),
            "[a-z_]{1,12}",
        ],
        event in select(vec!["SessionEnd", "Stop", "SessionStart"]),
        id in "[0-9a-f]{8}",
    ) {
        let input = json!({ "session_id": id, "hook_event_name": event, "reason": reason });
        let goes_on = event == "SessionEnd" && ["clear", "resume"].contains(&reason.as_str());
        prop_assert_eq!(hook_input_continues(&input.to_string()), goes_on);
    }

    /// Bug: Codex makes a title in a thread of its own, and that thread's end was taken for the
    /// end of the turn. Told by its files, a real end was lost too. It is told by its prompt and
    /// its answer, both together, and every other end counts.
    #[test]
    fn only_the_thread_that_makes_a_title_is_no_turn(
        thread in "[0-9a-f]{8}-[0-9a-f]{4}",
        user in "\\PC{0,40}",
        length in 1u32..1000,
        title in "\\PC{0,20}",
        prompt_is in any::<bool>(),
        answer_is in any::<bool>(),
        more in prop::option::of("\\PC{0,10}"),
    ) {
        let (head, body, tail) = CODEX_TITLE_PROMPT;
        let asked = if prompt_is {
            format!("{head}{length}{body}{tail}{user}")
        } else {
            user
        };
        let mut messages = vec![asked];
        messages.extend(more.clone());
        let answer = if answer_is { json!({ "title": title }).to_string() } else { title };
        let payload = json!({
            "type": "agent-turn-complete",
            "thread-id": thread,
            "input-messages": messages,
            "last-assistant-message": answer,
        });
        let own = prompt_is && answer_is && more.is_none();
        // An answer that is such an object by itself is as good.
        prop_assume!(answer_is || !answer.starts_with('{'));
        let end = payload_turn_end(&payload.to_string());
        prop_assert_eq!(end, (!own).then_some(Some(thread)));
    }

    /// Bug: a Pi that had just started was shown as finished, with something to read.
    #[test]
    fn a_pi_that_did_nothing_has_no_status(idle in 1usize..5, turns in 0usize..4) {
        let mut t = tracker("pi");
        for _ in 0..idle {
            prop_assert_eq!(t.on_event(AgentStatus::Finished), Ok(false));
            prop_assert_eq!(t.status(), None);
        }
        for _ in 0..turns {
            prop_assert_eq!(t.on_event(AgentStatus::Working), Ok(true));
            prop_assert_eq!(t.on_event(AgentStatus::Finished), Ok(true));
        }
        prop_assert_eq!(t.status().is_some(), turns > 0);
    }

    /// A dialog of a Pi extension needs the user, and after it Pi is what it was before.
    #[test]
    fn a_dialog_of_pi_changes_nothing_else(turns in 0usize..3, works in any::<bool>()) {
        let mut t = tracker("pi");
        for _ in 0..turns {
            t.on_event(AgentStatus::Working).unwrap();
            t.on_event(AgentStatus::Finished).unwrap();
        }
        if works {
            t.on_event(AgentStatus::Working).unwrap();
        }
        let before = t.status();
        prop_assert_eq!(t.on_event(AgentStatus::NeedsYou), Ok(true));
        prop_assert_eq!(t.on_event(AgentStatus::NeedsYou), Ok(false));
        prop_assert_eq!(t.status(), Some(AgentStatus::NeedsYou));
        let goes_on = if works { AgentStatus::Working } else { AgentStatus::Finished };
        prop_assert_eq!(t.on_event(goes_on), Ok(true));
        prop_assert_eq!(t.status(), before);
        prop_assert_eq!(t.only_asked(), !works);
    }
}
