//! Properties of the reply queue that fixed bugs left behind. Messages are sent, taken back and
//! typed while the agent works, asks or shows a draft, in every order, and the queue must do
//! with each what a person would expect.

use super::*;
use crate::server::terminal::REVOKED;
use proptest::prelude::*;
use proptest::sample::{select, Index};

const T: Uuid = Uuid::from_u128(7);

fn id(n: usize) -> Uuid {
    Uuid::from_u128(0xa0 + n as u128)
}

fn text(n: usize) -> String {
    format!("message {n}")
}

/// The delivery that was started: its bytes, its end and its attempt.
type Started = (Vec<u8>, SubmitDone, Arc<Attempt>);

/// A Terminal with an agent, as the queue sees it.
struct Agent {
    look: Mutex<Look>,
    started: Mutex<Option<Started>>,
    refuses: Mutex<Option<String>>,
}

impl Host for Agent {
    fn look(&self, _: Uuid) -> Option<Look> {
        Some(self.look.lock().unwrap().clone())
    }
    fn start(
        &self,
        _: Uuid,
        (typing, _): (&Typing, Option<Uuid>),
        at: Arc<Attempt>,
        done: SubmitDone,
    ) -> Result<(), String> {
        if let Some(e) = self.refuses.lock().unwrap().take() {
            return Err(e);
        }
        *self.started.lock().unwrap() = Some((typing.bytes().to_vec(), done, at));
        Ok(())
    }
    fn emit(&self, _: Uuid, _: Uuid, _: &ReplyState, _: bool) {}
    fn frozen(&self) -> bool {
        false
    }
}

/// How a delivery goes.
#[derive(Debug, Clone, Copy)]
enum End {
    /// Refused before anything was written, for a reason that passes.
    NotYet(&'static str),
    /// The handoff itself is refused.
    Refused,
    /// The agent asks something: nothing is written.
    Asks,
    /// The sender lost its right before anything was written.
    Revoked,
    /// Typed and sent; whether the input showed it at once.
    Typed { drawn: bool },
    /// The paste stopped part way.
    Stopped,
    /// Pasted, but its sender lost the right before Enter.
    Withheld,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Send,
    /// The worker looks, and the delivery it starts ends like this.
    Look(End),
    /// The agent draws what was typed, or takes it, or the person clears the input.
    Draws,
    Takes,
    /// The person types in the agent's own input, or clears it.
    Draft,
    /// The agent asked something for a moment.
    Asked,
    TakeBack(Index),
    /// The agent starts or ends a turn, or says nothing about it.
    Works(Option<bool>),
}

fn end() -> impl Strategy<Value = End> {
    prop_oneof![
        1 => select(vec![NOT_YET, FROZEN, CHANGED, "terminal has exited", "input backlog full"])
            .prop_map(End::NotYet),
        1 => Just(End::Refused),
        1 => Just(End::Asks),
        1 => Just(End::Revoked),
        4 => any::<bool>().prop_map(|drawn| End::Typed { drawn }),
        1 => Just(End::Stopped),
        2 => Just(End::Withheld),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => Just(Step::Send),
        8 => end().prop_map(Step::Look),
        2 => Just(Step::Draws),
        4 => Just(Step::Takes),
        1 => Just(Step::Draft),
        1 => Just(Step::Asked),
        1 => any::<Index>().prop_map(Step::TakeBack),
        1 => any::<Option<bool>>().prop_map(Step::Works),
    ]
}

/// The agent's input.
#[derive(Debug, Clone, PartialEq)]
enum Input {
    Empty,
    Draft,
    /// A message was written there. Whether the screen shows it yet.
    Holds {
        text: String,
        drawn: bool,
    },
}

fn returned(reason: ReturnReason) -> ReplyState {
    ReplyState::Returned { reason }
}

proptest! {
    /// Bug: a message waited for the end of the turn or was refused; it was typed behind a draft
    /// or behind a message that the agent had not taken; and a sender that lost its right took
    /// the messages of others with it. Each message is typed at most once, in order, into an
    /// empty input, at the first look that finds one, and has one end that everybody is told.
    #[test]
    fn a_message_is_typed_once_and_in_order_into_an_empty_input(
        steps in prop::collection::vec(step(), 1..60),
    ) {
        let long = Duration::from_secs(3600);
        let queue = Replies::new(Bounds { wait: long, idle: long, settle: Duration::ZERO });
        let past = Instant::now();
        let agent = Agent {
            look: Mutex::new(Look {
                run: 1,
                readiness: Readiness::Now,
                quiet_since: Some(past),
                input: Some(String::new()),
                rev: 1,
                written: 0,
                prompt_epoch: 0,
                status_stamp: 0,
                pause: 0,
                working: None,
                relaunching: false,
                wait: None,
                input_queued: false,
                output_unfed: false,
            }),
            started: Mutex::default(),
            refuses: Mutex::default(),
        };
        // What each message must be, and at which question it was sent.
        let mut want: Vec<(ReplyState, u64)> = Vec::new();
        let mut told: Vec<ReplyState> = Vec::new();
        let mut input = Input::Empty;
        let mut last: Option<Arc<Attempt>> = None;
        for step in steps {
            let epoch = agent.look.lock().unwrap().prompt_epoch;
            match step {
                Step::Send => {
                    let n = want.len();
                    let text = text(n);
                    let payload = Payload {
                        typing: Typing::reply(&[], Some(&text)),
                        handled: None,
                        hold: None,
                        expect: Expect::of(Some(&text), 0, Some(ChatAgent::Claude)),
                    };
                    let waiting = want.iter().filter(|w| w.0 == ReplyState::Queued).count();
                    let r = queue.inner.insert(T, id(n), payload, true, epoch, None);
                    prop_assert_eq!(r.is_ok(), waiting < SUBMIT_QUEUE_MAX);
                    if r.is_ok() {
                        queue.inner.announce(T, id(n));
                        want.push((ReplyState::Queued, epoch));
                        told.push(ReplyState::Queued);
                    }
                }
                Step::Look(end) => {
                    if let End::Refused = end {
                        *agent.refuses.lock().unwrap() = Some(CHANGED.into());
                    }
                    queue.inner.step(&agent, T);
                    agent.refuses.lock().unwrap().take();
                    // Those sent before a question are returned.
                    for w in want.iter_mut() {
                        if w.0 == ReplyState::Queued && w.1 < epoch {
                            w.0 = returned(ReturnReason::NeedsYou);
                        }
                    }
                    let head = want.iter().position(|w| w.0 == ReplyState::Queued);
                    let Some((bytes, done, at)) = agent.started.lock().unwrap().take() else {
                        let free = input == Input::Empty && !matches!(end, End::Refused);
                        prop_assert!(!free || head.is_none(), "it waits for nothing");
                        continue;
                    };
                    prop_assert_eq!(&input, &Input::Empty, "typed into an input that holds text");
                    let n = head.expect("a message to type");
                    prop_assert_eq!(bytes, Typing::reply(&[], Some(&text(n))).bytes().to_vec());
                    prop_assert_eq!(queue.known(T, id(n)), Some(ReplyState::Typing));
                    prop_assert_eq!(queue.cancel(T, id(n)), ReplyState::Typing);
                    let wrote = |drawn: bool| {
                        at.evidence.before(Some(""));
                        let mut look = agent.look.lock().unwrap();
                        if drawn {
                            look.rev += 1;
                            look.input = Some(text(n));
                            look.readiness = Readiness::Later(None);
                            at.evidence.see(look.input.as_deref(), look.rev);
                        }
                        Input::Holds { text: text(n), drawn }
                    };
                    match end {
                        End::NotYet(why) => done(SubmitOutcome::NotTyped(why.into())),
                        End::Refused => unreachable!("handed over"),
                        End::Asks => {
                            done(SubmitOutcome::NotTyped(SUBMIT_NEEDS_YOU.into()));
                            for w in want.iter_mut().filter(|w| w.0 == ReplyState::Queued) {
                                w.0 = returned(ReturnReason::NeedsYou);
                            }
                        }
                        End::Revoked => {
                            done(SubmitOutcome::NotTyped(REVOKED.into()));
                            want[n].0 = returned(ReturnReason::Cancelled);
                        }
                        End::Typed { drawn } => {
                            input = wrote(drawn);
                            done(SubmitOutcome::Typed);
                            want[n].0 = ReplyState::Sent;
                            last = Some(at);
                        }
                        End::Stopped => {
                            input = wrote(true);
                            done(SubmitOutcome::Unconfirmed);
                            for w in want.iter_mut().filter(|w| w.0 == ReplyState::Queued) {
                                w.0 = returned(ReturnReason::NotReady);
                            }
                            want[n].0 = ReplyState::Unconfirmed;
                            last = Some(at);
                        }
                        End::Withheld => {
                            input = wrote(true);
                            done(SubmitOutcome::Withheld);
                            want[n].0 = ReplyState::Unconfirmed;
                            last = Some(at);
                        }
                    }
                }
                Step::Draws | Step::Takes | Step::Draft => {
                    input = match (step, input) {
                        (Step::Draws, Input::Holds { text, .. }) => Input::Holds { text, drawn: true },
                        (Step::Takes, Input::Holds { drawn: true, .. } | Input::Draft) => Input::Empty,
                        (Step::Draft, Input::Empty) => Input::Draft,
                        (_, same) => same,
                    };
                    let mut look = agent.look.lock().unwrap();
                    look.rev += 1;
                    look.input = Some(match &input {
                        Input::Draft => "half a thou".into(),
                        Input::Holds { text, drawn: true } => text.clone(),
                        _ => String::new(),
                    });
                    look.readiness = match look.input.as_deref() {
                        Some("") => Readiness::Now,
                        _ => Readiness::Later(None),
                    };
                    // Every update of the screen is seen while the last message counts.
                    if let Some(at) = &last {
                        at.evidence.see(look.input.as_deref(), look.rev);
                    }
                }
                Step::Asked => agent.look.lock().unwrap().prompt_epoch += 1,
                Step::TakeBack(which) => {
                    if want.is_empty() {
                        continue;
                    }
                    let n = which.index(want.len());
                    if want[n].0 == ReplyState::Queued {
                        want[n].0 = returned(ReturnReason::Cancelled);
                    }
                    let now = queue.cancel(T, id(n));
                    prop_assert_eq!(&now, &want[n].0);
                }
                Step::Works(working) => {
                    let mut look = agent.look.lock().unwrap();
                    look.working = working;
                    look.status_stamp += 1;
                }
            }
            for (_, reply, state, _) in std::mem::take(&mut lock(&queue.inner.state).events) {
                let n = (reply.as_u128() - 0xa0) as usize;
                let open = matches!(told[n], ReplyState::Queued | ReplyState::Typing);
                prop_assert!(open, "{state:?} after {:?}", told[n]);
                told[n] = state;
            }
            for (n, w) in want.iter().enumerate() {
                let now = queue.known(T, id(n));
                prop_assert_eq!(now.as_ref(), Some(&w.0), "message {}", n);
                prop_assert_eq!(&told[n], &w.0, "told of message {}", n);
            }
        }
    }

    /// Bug: Enter was pressed before the agent showed the whole message, and went into the
    /// paste. Only the whole text, wrapped as the input wraps it, or its own short form is the
    /// message.
    #[test]
    fn only_the_whole_message_is_the_message(
        words in prop::collection::vec("[a-zA-Zäß,.]{1,10}", 2..12),
        breaks in prop::collection::vec(select(vec![" ", "\n", "\n  "]), 12),
        wraps in prop::collection::vec(select(vec![" ", "\n", "\n  "]), 12),
        part in any::<Index>(),
        number in 1u32..200,
        codex in any::<bool>(),
        more in "[a-z]{1,6}",
    ) {
        let join = |with: &[&str]| {
            let all = words.iter().zip(with).flat_map(|(w, b)| [w.as_str(), *b]);
            all.collect::<String>().trim_end().to_string()
        };
        let (typed, shown) = (join(&breaks), join(&wraps));
        let agent = if codex { ChatAgent::Codex } else { ChatAgent::Claude };
        let e = Expect::of(Some(&typed), 0, Some(agent));
        prop_assert!(e.shown_by(&shown, true, false));
        prop_assert!(e.shown_by(&shown, false, false));
        let some = shown.chars().take(1 + part.index(shown.chars().count() - 1));
        let some: String = some.collect();
        prop_assert_eq!(e.shown_by(&some, true, false), squash(&some) == squash(&shown));
        let longer = format!("{shown} {more}");
        prop_assert!(!e.shown_by(&longer, true, false));
        let lines = typed.matches('\n').count();
        let short = |lines: usize, chars: usize| match (codex, lines) {
            (true, _) => format!("[Pasted Content {chars} chars]"),
            (false, 0) => format!("[Pasted text #{number}]"),
            (false, _) => format!("[Pasted text #{number} +{lines} lines]"),
        };
        let chars = typed.chars().count();
        prop_assert!(e.shown_by(&short(lines, chars), true, false));
        prop_assert!(!e.shown_by(&short(lines, chars), false, false), "after a draft");
        prop_assert!(!e.shown_by(&short(lines + 1, chars + 1), true, false));
    }

    /// Bug: a message that is the path of a picture was typed and never sent, because the agent
    /// shows the picture in its place; and one that names a picture that is missing waited for
    /// it. Any of the pictures may be attached, in front, and the rest is still text.
    #[test]
    fn a_picture_is_shown_in_place_of_its_path(
        lines in prop::collection::vec(prop_oneof![
            "[a-z]{1,8}( [a-z]{1,8}){0,2}".prop_map(|t| (t, None)),
            ("(/[a-z]{1,6}){1,3}\\.(png|jpg|JPEG|gif|webp)", any::<bool>(), any::<bool>())
                .prop_map(|(p, there, quoted)| {
                    (if quoted { format!("\"{p}\"") } else { p }, Some(there))
                }),
        ], 1..6),
        first in 1u32..20,
    ) {
        let message: Vec<&str> = lines.iter().map(|(l, _)| l.as_str()).collect();
        let e = Expect::of(Some(&message.join("\n")), 0, Some(ChatAgent::Claude));
        let attached = lines.iter().filter(|(_, there)| *there == Some(true)).count();
        let mut shown: Vec<String> =
            (0..attached).map(|n| format!("[Image #{}]", first + n as u32)).collect();
        let rest = lines.iter().filter(|(_, there)| *there != Some(true));
        shown.extend(rest.map(|(l, _)| l.clone()));
        prop_assert!(e.shown_by(&shown.join("\n"), true, false), "{shown:?}");
        if attached > 0 {
            // One picture more than it names, or a word that it does not have.
            let named = lines.iter().filter(|(_, there)| there.is_some()).count();
            let many: String = (0..=named).map(|n| format!("[Image #{}] ", n + 1)).collect();
            prop_assert!(!e.shown_by(&many, true, false));
            shown.push("other".into());
            prop_assert!(!e.shown_by(&shown.join("\n"), true, false));
        }
        // Keys wait for a picture only when one is named.
        let named = lines.iter().any(|(_, there)| there.is_some());
        prop_assert_eq!(Evidence::new(e).may_attach(), named);
    }
}
