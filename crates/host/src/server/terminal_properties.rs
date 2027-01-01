//! Properties of a Terminal that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use proptest::sample::{select, Index};
use std::cell::RefCell;

/// The input of a PTY. Each write takes as much as `takes` says, 0 is nothing for now.
#[derive(Default)]
struct Pty {
    writes: Vec<Vec<u8>>,
    takes: Vec<usize>,
}

impl Pty {
    fn input(&self) -> Vec<u8> {
        self.writes.concat()
    }
}

impl Write for Pty {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.writes.push(b.to_vec());
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl PtyIn for Pty {
    fn write_now(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.takes.pop().unwrap_or(b.len()).min(b.len());
        if n == 0 {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.write(&b[..n])
    }
}

/// What a Terminal's record looks like after a restart.
fn record(agent: &str, cols: u16, rows: u16) -> PersistedTerminal {
    PersistedTerminal {
        rights: Default::default(),
        terminal: Uuid::new_v4(),
        spec: LaunchSpec {
            agent: Some(agent.into()),
            ..Default::default()
        },
        meta: Map::new(),
        cols,
        rows,
        created_at_ms: 0,
        leader: None,
        prompt_id_floor: None,
        closing: false,
        unheard: false,
        ended: None,
    }
}

/// A Terminal that runs `agent` and shows a recorded screen of it, without a process.
fn running(d: &Arc<Daemon>, agent: HookAgent, screen: &str) -> Arc<Terminal> {
    let name = match agent {
        HookAgent::Claude => "claude",
        _ => "codex",
    };
    let p = record(name, 100, 30);
    let spec = p.spec.clone();
    let t = unresolved(d, p);
    t.life.lock().unwrap().exited = None;
    t.status.lock().unwrap().tracker = Tracker::new(&spec);
    let mut model = ScreenModel::new(100, 30);
    model.feed(b"\x1b[?2004h");
    *t.screen.lock().unwrap() = Some(Screen { model, agent });
    show(&t, screen);
    t
}

/// The screen of `t` becomes a recorded one.
fn show(t: &Terminal, screen: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/prompts");
    let raw = std::fs::read(dir.join(format!("{screen}.raw"))).unwrap();
    let mut g = t.screen.lock().unwrap();
    let m = &mut g.as_mut().unwrap().model;
    m.feed(b"\x1b[2J\x1b[H");
    m.feed(&raw);
    m.feed(b"\x1b[?2004h");
}

/// What the gate says to a write.
#[derive(Debug, Clone, Copy)]
enum Says {
    Go,
    /// Not now, but soon: the screen is behind, has not settled, or a picture is read.
    Wait(&'static str),
    No(&'static str),
}

fn says() -> impl Strategy<Value = Says> {
    prop_oneof![
        12 => Just(Says::Go),
        3 => select(vec![UNFED, SETTLING, ATTACHING]).prop_map(Says::Wait),
        1 => select(vec![NOT_YET, REVOKED, SUBMIT_NEEDS_YOU]).prop_map(Says::No),
    ]
}

proptest! {
    /// Bug: Enter reached the agent in one read with the message, or before the agent had shown
    /// all of it, and became a part of the text. It is a write of its own, after a pause, and only
    /// when the whole message was written; a message that stops part way is closed and never sent;
    /// and what became of it is told once.
    #[test]
    fn enter_comes_alone_and_only_after_the_whole_message(
        text in "[a-zäß漢 \n]{1,60}",
        files in prop::collection::vec("/[a-z]{1,8}\\.png", 0..3),
        piece in 1usize..40,
        takes in prop::collection::vec(prop_oneof![3 => 1usize..50, 1 => Just(0)], 0..40),
        answers in prop::collection::vec(says(), 0..30),
    ) {
        let typing = Typing::reply(&files, Some(&text));
        let whole = typing.bytes().to_vec();
        let mut answers = answers.into_iter();
        let revoked = Arc::new(AtomicBool::new(false));
        let r = revoked.clone();
        let gate: SubmitGate = Box::new(move |step, write| {
            // What completes a paste is always written.
            if let SubmitStep::Close = step {
                return Ok(write());
            }
            match answers.next().unwrap_or(Says::Go) {
                Says::Go => Ok(write()),
                Says::Wait(why) | Says::No(why) => {
                    r.fetch_or(why == REVOKED, Ordering::SeqCst);
                    Err(why.into())
                }
            }
        });
        let ends = Arc::new(Mutex::new(Vec::new()));
        let e = ends.clone();
        let done: SubmitDone = Box::new(move |end| e.lock().unwrap().push(end));
        let pause = Duration::from_millis(50);
        let mut s = Submit::new(typing, pause, gate, done);
        s.max_piece = piece;
        let mut pty = Pty { takes, ..Pty::default() };
        let slept = RefCell::new(Vec::new());
        let entered = write_item(&mut pty, Input::Submit(Box::new(s)), &|d| {
            slept.borrow_mut().push(d);
        })
        .unwrap();

        let ends = ends.lock().unwrap().clone();
        prop_assert_eq!(ends.len(), 1, "{:?}", ends);
        let sent = ends[0] == SubmitOutcome::Typed;
        prop_assert_eq!(entered, sent);
        let input = pty.input();
        prop_assert_eq!(input.contains(&b'\r'), sent);
        if sent {
            prop_assert_eq!(&pty.writes.last().unwrap()[..], b"\r");
            prop_assert_eq!(&input[..input.len() - 1], &whole[..]);
            prop_assert!(slept.borrow().contains(&pause));
        } else {
            // What was written is the start of it, and the last paste is closed.
            let same = input.iter().zip(&whole).take_while(|(a, b)| a == b).count();
            let rest = &input[same..];
            prop_assert!(PASTE_END.ends_with(rest), "{:?}", String::from_utf8_lossy(&input));
            let count = |mark: &[u8]| input.windows(mark.len()).filter(|w| *w == mark).count();
            prop_assert_eq!(count(PASTE_START), count(PASTE_END));
            prop_assert!(std::str::from_utf8(&input).is_ok(), "a character is cut");
        }
        match &ends[0] {
            SubmitOutcome::NotTyped(_) => prop_assert!(input.is_empty()),
            SubmitOutcome::Withheld => prop_assert!(revoked.load(Ordering::SeqCst)),
            SubmitOutcome::Unconfirmed => {
                prop_assert!(!input.is_empty() && !revoked.load(Ordering::SeqCst));
            }
            SubmitOutcome::Typed => {}
        }
    }

    /// Bug: a message that is a command, or ends in the name of a file, stayed in the agent's
    /// input: its list was open and took the Enter. A space closes the last word, and nothing
    /// else is ever added.
    #[test]
    fn the_last_word_is_closed_and_nothing_else_is_added(
        before in "([a-z.]{1,8}[ \n]){0,4}",
        last in prop_oneof![
            "[@$][a-z/.]{1,10}".prop_map(|w| (w, true)),
            "[a-z]{1,8}[@$][a-z]{0,8}".prop_map(|w| (w, false)),
            "[a-z.,?]{1,8}".prop_map(|w| (w, false)),
            select(vec!["@", "$", "/", ""]).prop_map(|w| (w.to_string(), false)),
        ],
        command in "/[a-z-]{1,8}( [a-z/]{1,8}){0,3}",
    ) {
        let (last, names) = last;
        let text = format!("{before}{last}");
        let space = if names { " " } else { "" };
        prop_assert_eq!(pasted_text(&text), format!("{text}{space}"));
        prop_assert_eq!(pasted_text(&command), format!("{command} "));
        let closed = format!("{command} ");
        prop_assert_eq!(pasted_text(&closed), &closed[..]);
    }
}

/// Bug: a message was typed behind a draft in the agent's own input, and both were sent as one.
/// It waits while anything is typed there, also when the agent works.
#[test]
fn a_message_waits_while_the_input_holds_text() {
    let dir = tempfile::tempdir().unwrap();
    let d = super::super::role::tests::daemon(dir.path());
    proptest!(ProptestConfig::with_cases(64), |(
        works in any::<bool>(),
        drafts in prop::collection::vec("[a-z]{0,8}( [a-zäö]{1,8}){0,3}", 1..5),
        held in any::<bool>(),
    )| {
        let screen = if works { "claude-composer-working" } else { "claude-composer-idle" };
        let t = running(&d, HookAgent::Claude, screen);
        prop_assert_eq!(t.readiness(), Readiness::Now);
        let at = {
            let g = t.screen.lock().unwrap();
            let rows = g.as_ref().unwrap().model.rows();
            rows.iter().rposition(|r| r.starts_with('❯')).unwrap() + 1
        };
        for draft in drafts {
            let typed = !draft.trim().is_empty();
            let mut out = format!("\x1b[{at};3H\x1b[K{draft}").into_bytes();
            if held {
                // The start of a character: the rest of it is still to come.
                out.push(0xc3);
            }
            t.screen.lock().unwrap().as_mut().unwrap().model.feed(&out);
            let want = if typed || held { Readiness::Later(None) } else { Readiness::Now };
            prop_assert_eq!(t.readiness(), want, "{:?}", draft);
            if held {
                t.screen.lock().unwrap().as_mut().unwrap().model.feed(b"\xa4");
                prop_assert_eq!(t.readiness(), Readiness::Later(None));
            }
        }
    });
}

/// Bug: under load Codex drew its input before it asked whether to trust the folder, and the Host
/// had stopped looking. Until the agent reports something, a question is seen whenever it comes.
#[test]
fn a_question_at_the_start_is_seen_whenever_it_comes() {
    let dir = tempfile::tempdir().unwrap();
    let d = super::super::role::tests::daemon(dir.path());
    let agents = [
        (
            HookAgent::Claude,
            "claude-composer-idle",
            "claude-2.1.358-trust-",
        ),
        (
            HookAgent::Codex,
            "codex-composer-idle",
            "codex-0.175.0-trust-",
        ),
    ];
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/prompts");
    let names: Vec<String> = std::fs::read_dir(prompts)
        .unwrap()
        .filter_map(|e| {
            Some(
                e.ok()?
                    .file_name()
                    .to_str()?
                    .strip_suffix(".raw")?
                    .to_string(),
            )
        })
        .collect();
    proptest!(ProptestConfig::with_cases(48), |(
        which in 0usize..2,
        looks in prop::collection::vec(any::<bool>(), 1..8),
        reports in prop::option::of(any::<Index>()),
    )| {
        let (agent, input, head) = agents[which];
        let question = names.iter().find(|n| n.starts_with(head) && n.contains("100x30"));
        let question = question.or(names.iter().find(|n| n.starts_with(head))).unwrap();
        let t = running(&d, agent, input);
        let over = reports.map_or(usize::MAX, |at| at.index(looks.len()));
        for (n, asks) in looks.iter().enumerate() {
            if n == over {
                let mut c = t.status.lock().unwrap();
                c.tracker.on_event(AgentStatus::Finished).unwrap();
            }
            show(&t, if *asks { question } else { input });
            t.read_question(&d);
            let want = match n >= over {
                true => Some(AgentStatus::Finished),
                false => asks.then_some(AgentStatus::NeedsYou),
            };
            prop_assert_eq!(t.agent_status(), want, "look {}", n);
        }
    });
}

/// Bug: after a short answer a window in another size said that the agent shows a screen of its
/// own. Only an Enter that began no turn can open one: not one that was answered, however short
/// the answer was, and not keys typed since.
#[test]
fn a_short_turn_or_typing_opens_no_screen_of_the_agents_own() {
    #[derive(Debug, Clone, Copy)]
    enum Step {
        /// Enter, and whether a turn follows and is over at once.
        Enter {
            turn: bool,
            over: bool,
        },
        Types,
        /// The input is on the screen, or not: a redraw, or a screen of its own.
        Looks {
            hidden: bool,
        },
    }
    let step = prop_oneof![
        (any::<bool>(), any::<bool>()).prop_map(|(turn, over)| Step::Enter { turn, over }),
        Just(Step::Types),
        any::<bool>().prop_map(|hidden| Step::Looks { hidden }),
    ];
    let dir = tempfile::tempdir().unwrap();
    let d = super::super::role::tests::daemon(dir.path());
    proptest!(ProptestConfig::with_cases(96), |(
        steps in prop::collection::vec(step, 1..25),
    )| {
        let t = running(&d, HookAgent::Claude, "claude-composer-idle");
        // Whether an Enter waits for what it opens, whether something is open, and whether the last
        // Enter began a turn.
        let (mut opens, mut open, mut turned) = (false, false, false);
        for step in steps {
            match step {
                Step::Enter { turn, over } => {
                    t.entered_at.store(stamp_of(Instant::now()), Ordering::SeqCst);
                    t.typed_after.store(false, Ordering::SeqCst);
                    opens = !turn;
                    let mut changes = Vec::new();
                    if turn {
                        changes.push(AgentStatus::Working);
                        if over {
                            changes.push(AgentStatus::Finished);
                        }
                    }
                    for status in changes {
                        let (status, stamp) = {
                            let mut c = t.status.lock().unwrap();
                            c.tracker.on_event(status).unwrap();
                            c.stamp(true, now_ms());
                            c.listed()
                        };
                        t.follow_status(&d, status, stamp);
                    }
                    turned = turn;
                }
                Step::Types => {
                    t.typed_after.store(true, Ordering::SeqCst);
                    opens = false;
                }
                Step::Looks { hidden } => {
                    // One that is open stays until the input is back or a turn is seen.
                    open = hidden && !turned && (open || opens);
                    t.read_own_screen(&d, hidden);
                }
            }
            if let Step::Looks { .. } = step {
                let since = t.unsent.lock().unwrap().screen_since;
                prop_assert_eq!(since.is_some(), open, "{:?}", step);
            }
        }
    });
}

/// Bug: a session came back in an older conversation than the one on the screen, because a late
/// report of the agent replaced a newer one. The newest report of the newest process counts,
/// in whatever order they arrive and are checked.
#[test]
fn a_terminal_follows_the_newest_report_of_its_agent() {
    let dir = tempfile::tempdir().unwrap();
    let d = super::super::role::tests::daemon(dir.path());
    proptest!(ProptestConfig::with_cases(128), |(
        // Which process, and which of its reports; then whether the worker checks one.
        arrivals in prop::collection::vec((0usize..4, 0u64..6, any::<bool>()), 1..30),
    )| {
        let t = running(&d, HookAgent::Claude, "claude-composer-idle");
        let mut newest: Option<(usize, u64)> = None;
        let mut gone: Vec<usize> = Vec::new();
        let mut linked = None;
        let sid = |(p, n): (usize, u64)| format!("session-{p}-{n}");
        for (process, seq, checks) in arrivals {
            let name = format!("process-{process}");
            let late = gone.contains(&process)
                || newest.is_some_and(|(p, high)| p == process && seq < high);
            prop_assert_eq!(t.admit_report(Some(&name), Some(seq)).is_err(), late);
            let before = t.pending_link();
            if !late {
                t.request_link(Report {
                    sid: sid((process, seq)),
                    incarnation: Some(name),
                    seq: Some(seq),
                    ..Report::default()
                });
                if let Some((p, _)) = newest.filter(|(p, _)| *p != process) {
                    gone.push(p);
                }
                newest = Some((process, seq));
                // A check of an earlier one that ends only now links nothing.
                let pending = t.pending_link().unwrap();
                if let Some(old) = before.filter(|b| b.gen != pending.gen) {
                    prop_assert!(!t.commit_link(old.gen) && !t.drop_link(old.gen));
                }
            }
            if checks {
                if let Some(p) = t.pending_link() {
                    prop_assert!(t.commit_link(p.gen));
                    linked = Some(p.sid);
                }
                prop_assert_eq!(&linked, &newest.map(sid));
            }
            prop_assert_eq!(t.agent_session(), linked.clone());
        }
    });
}

/// Bug: a session that had ended ran again after an update or a restart of the Host. Its end is
/// kept over any number of them.
#[test]
fn a_session_that_ended_stays_ended() {
    let dir = tempfile::tempdir().unwrap();
    let d = super::super::role::tests::daemon(dir.path());
    proptest!(ProptestConfig::with_cases(64), |(
        code in any::<i32>(),
        size in (1u16..300, 1u16..100),
        title in "\\PC{0,20}",
        restarts in 1usize..5,
    )| {
        let mut p = record("claude", size.0, size.1);
        p.meta.insert("title".into(), title.into());
        p.ended = Some(code);
        for _ in 0..restarts {
            let t = ended(&d, p.clone());
            prop_assert_eq!(t.info().exit_code, Some(code));
            prop_assert_eq!(t.session_hold(), SessionHold::Ended);
            prop_assert_eq!(&t.persisted(), &p);
            p = t.persisted();
        }
    });
}
