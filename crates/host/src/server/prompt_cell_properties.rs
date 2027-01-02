//! Properties of the Permission Prompt's state that fixed bugs left behind.

use super::*;
use ottiri_core::prompt::FoundOption;
use proptest::prelude::*;

const GRACE: Duration = Duration::from_secs(3);
const RECHECK: Duration = Duration::from_secs(1);

fn found(n: u64) -> Found {
    Found {
        text: format!("prompt {n}"),
        options: vec![FoundOption {
            label: "Yes".into(),
            keys: vec![b'1'],
        }],
        focus: 0,
        fingerprint: n,
    }
}

#[derive(Clone, Debug)]
enum Step {
    NeedsYou,
    LeftNeedsYou,
    /// The worker reads the screen, which shows this prompt.
    Look {
        shows: Option<u64>,
        recheck: bool,
    },
    /// Output came, and the screen shows this prompt now.
    Output(Option<u64>),
    /// An answer or typing.
    Type,
    /// The floor that was asked for is saved, or not.
    Saved(bool),
    /// The agent is started again, or the Daemon is.
    Relaunch,
    Restart,
    /// The clock jumps.
    Clock(i64),
    Wait(u64),
}

fn step() -> impl Strategy<Value = Step> {
    let shows = || prop::option::weighted(0.75, 1u64..4);
    prop_oneof![
        2 => Just(Step::NeedsYou),
        1 => Just(Step::LeftNeedsYou),
        6 => (shows(), any::<bool>()).prop_map(|(shows, recheck)| Step::Look { shows, recheck }),
        3 => shows().prop_map(Step::Output),
        2 => Just(Step::Type),
        4 => prop::bool::weighted(0.8).prop_map(Step::Saved),
        1 => Just(Step::Relaunch),
        1 => Just(Step::Restart),
        1 => (-1_000_000i64..1_000_000).prop_map(Step::Clock),
        2 => (0u64..5_000).prop_map(Step::Wait),
    ]
}

proptest! {
    /// Bug: clients went on showing a question that was no longer on the screen, also when the next
    /// one did not fit on it; a number that had named one question named another after a
    /// restart; and a question that had been answered was offered again.
    #[test]
    fn clients_know_the_question_that_can_be_answered(
        steps in prop::collection::vec(step(), 1..60),
    ) {
        let mut cell = PromptCell::new(0);
        let start = Instant::now();
        let (mut now, mut clock) = (start, 1_000_000u64);
        // What clients list, what is saved, and what waits to be saved.
        let (mut shown, mut saved, mut wait) = (None::<PermissionPrompt>, 0u64, None::<u64>);
        let mut rev = 1u64;
        let mut stamp = 0;
        let mut ids: Vec<(u64, String)> = Vec::new();
        // The question answered in this episode, until a later look may offer it again.
        let mut answered: Option<(u64, bool)> = None;
        for s in steps {
            match s {
                Step::NeedsYou => {
                    stamp += 1;
                    cell.needs_you(stamp, now);
                    answered = None;
                }
                // The status goes with the list that has no prompt any more.
                Step::LeftNeedsYou => {
                    cell.left_needs_you();
                    shown = None;
                }
                Step::Look { shows, recheck } => {
                    let f = shows.map(found);
                    let out = cell.commit(&Read {
                        found: f.as_ref(),
                        tail: &|| "something".into(),
                        rev, recheck,
                        written: (0, 0),
                        queued: 0,
                        now, now_ms: clock,
                        grace: GRACE, recheck_delay: RECHECK,
                    });
                    if out.changed { shown = cell.listed(); }
                    wait = out.reserve.or(wait);
                    // After a look, clients list what is there.
                    prop_assert_eq!(&shown, &cell.listed());
                    if let Some(p) = shown.as_ref().filter(|p| !p.options.is_empty()) {
                        prop_assert_eq!(Some(&p.text), f.as_ref().map(|f| &f.text));
                    }
                    if let (Some((n, _)), Some(p)) = (answered, &shown) {
                        let same = p.text == format!("prompt {n}");
                        prop_assert!(recheck || !same);
                        // The key was ignored: the question is open again.
                        if same { answered = None; }
                    }
                }
                Step::Output(shows) => {
                    rev += 1;
                    cell.observe(shows);
                }
                Step::Type => {
                    let current = shown.clone().filter(|p| !p.options.is_empty() && cell.check_answer(p.id, 0).is_ok());
                    if cell.spend(0, rev, now) { shown = None; }
                    if let Some(p) = current {
                        answered = Some((p.text[7..].parse().unwrap(), true));
                    }
                }
                Step::Saved(ok) => {
                    let Some(floor) = wait.take() else { continue };
                    if ok { saved = saved.max(floor); }
                    if cell.confirm(floor, ok) { shown = cell.listed(); }
                }
                Step::Relaunch => {
                    let (high, kept) = (cell.high_water(), cell.reserved());
                    cell = PromptCell::new(0);
                    cell.inherit(high, kept);
                    (shown, wait, answered) = (None, None, None);
                }
                Step::Restart => {
                    cell = PromptCell::new(0);
                    cell.restored(saved);
                    (shown, wait, answered) = (None, None, None);
                }
                Step::Clock(by) => clock = clock.saturating_add_signed(by).max(1),
                Step::Wait(ms) => {
                    now += Duration::from_millis(ms);
                    clock += ms;
                }
            }
            if let Some(p) = &shown {
                // Saved before it is shown, and above everything shown before.
                prop_assert!(p.id <= saved);
                match ids.last() {
                    Some((id, text)) if *id == p.id => prop_assert_eq!(text, &p.text),
                    Some((id, _)) => prop_assert!(p.id > *id),
                    None => {}
                }
                if ids.last().is_none_or(|(id, _)| *id != p.id) {
                    ids.push((p.id, p.text.clone()));
                }
            }
            // Only the newest number answers, and only while clients list it.
            for (id, _) in &ids {
                if cell.check_answer(*id, 0).is_ok() {
                    prop_assert_eq!(shown.as_ref().map(|p| p.id), Some(*id));
                }
            }
        }
    }
}
