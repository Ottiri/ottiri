//! Properties of the background work that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use proptest::sample::select;

/// What becomes of a task after the turn, in seconds after its end.
#[derive(Debug, Clone, Copy)]
enum Fate {
    /// It runs, and is gone then.
    Ends(u64),
    /// It compiles, and is a server from then on.
    Serves(u64),
    /// It opens a port for a moment, every other time that it is looked at.
    Flickers,
}

fn fate() -> impl Strategy<Value = Fate> {
    prop_oneof![
        (0u64..200).prop_map(Fate::Ends),
        (0u64..200).prop_map(Fate::Serves),
        Just(Fate::Flickers),
    ]
}

proptest! {
    /// Bug: an agent that ended its turn to wait for its own compile was shown as finished. It
    /// works as long as one of its tasks is work, and a server that only stays on is none.
    #[test]
    fn an_agent_works_while_it_waits_for_something_that_ends(
        fates in prop::collection::vec((fate(), select(vec!["shell", "monitor"])), 1..5),
        gaps in prop::collection::vec(1u64..20, 1..40),
    ) {
        let start = Instant::now();
        let tasks: Vec<BackgroundTask> = fates
            .iter()
            .enumerate()
            .map(|(n, (_, kind))| BackgroundTask {
                id: format!("t{n}"),
                kind: (*kind).into(),
                status: Some("running".into()),
                command: Some(format!("./task-{n}.sh")),
            })
            .collect();
        let mut w = Watch::new(&tasks, &HashSet::new(), start).unwrap();
        prop_assert!(w.works());
        // When a look first saw each of them gone, or as a server.
        let mut since = vec![None; tasks.len()];
        let mut work = vec![true; tasks.len()];
        let mut at = 0;
        for (n, gap) in gaps.iter().enumerate() {
            at += gap;
            let mut seen = Vec::new();
            for (i, (fate, _)) in fates.iter().enumerate() {
                let (runs, listens, needed) = match fate {
                    Fate::Ends(end) => (at < *end, false, WAKES),
                    Fate::Serves(from) => (true, at >= *from, LISTENS),
                    Fate::Flickers => (true, n % 2 == 0, LISTENS),
                };
                let steady = !matches!(fate, Fate::Flickers) && (!runs || listens);
                if steady {
                    let since = *since[i].get_or_insert(at);
                    work[i] &= at - since < needed.as_secs();
                }
                seen.push((tasks[i].id.clone(), Seen { runs, listens, tests: false }));
            }
            w.look(&seen, false, &Times::default(), start + Duration::from_secs(at));
            prop_assert_eq!(w.works(), work.contains(&true), "after {} s", at);
            if let Some(shown) = w.shown() {
                prop_assert_eq!(shown.works, w.works());
            }
        }
        // The next turn knows its servers at once.
        let known: HashSet<String> = w.staying().map(String::from).collect();
        for (i, (fate, _)) in fates.iter().enumerate() {
            let serves = matches!(fate, Fate::Serves(_)) && !work[i];
            prop_assert_eq!(known.contains(&tasks[i].id), serves, "{:?}", fate);
        }
        let servers: Vec<_> = tasks.iter().filter(|t| known.contains(&t.id)).cloned().collect();
        if let Some(next) = Watch::new(&servers, &known, start) {
            prop_assert!(!next.works());
        }
    }

    /// Bug: the same with a command that is known to stay on: a server that the agent leaves
    /// running is no work from the first moment, however it is started.
    #[test]
    fn a_server_left_running_is_no_work_however_it_is_started(
        server in select(vec![
            "npm run dev", "pnpm dev", "npx vite", "python3 -m http.server 8000",
            "npm.cmd run dev", "python3.13 -m http.server", r"'C:\Program Files\Python\python.exe' -m http.server",
            "tail -f app.log", "docker compose up", "cargo watch -x check",
        ]),
        before in select(vec!["", "cd app && ", "npm ci; ", "PORT=3000 ", "nohup ", "timeout 60 "]),
        after in select(vec!["", " > out.log 2>&1", " 2>&1 | tee dev.log", " &"]),
        beside in any::<bool>(),
    ) {
        let task = |id: &str, command: &str| BackgroundTask {
            id: id.into(),
            kind: "shell".into(),
            status: None,
            command: Some(command.into()),
        };
        let mut tasks = vec![task("server", &format!("{before}{server}{after}"))];
        if beside {
            tasks.push(task("work", "cargo build --release"));
        }
        let w = Watch::new(&tasks, &HashSet::new(), Instant::now()).unwrap();
        prop_assert_eq!(w.works(), beside);
        let shown = w.shown().unwrap();
        prop_assert_eq!(shown.label == "cargo build", beside, "{}", shown.label);
    }
}
