//! Properties of the Daemon's list of Terminals that fixed bugs left behind.

use super::super::outbox::Outbox;
use super::super::property_kit::{agent, bench, few, id, list, record, shell, ROOT};
use super::super::terminal::{ended, UNRESOLVED_EXIT};
use super::super::OPTIONAL_FIELDS_BYTES;
use super::*;
use crate::server::TestHook;
use ottiri_core::terminal::state::{Leader, PersistedTerminal};
use proptest::prelude::*;
use serde_json::json;
use std::collections::{BTreeSet, HashSet};

/// Terminals 0 and 1 run Claude Code, 2 and 3 Pi in two Projects, 4 is Claude Code that ended.
fn spec(n: usize, session: &str) -> LaunchSpec {
    let mut s = agent(
        if n == 2 || n == 3 { "pi" } else { "claude" },
        Some(session),
    );
    if n == 3 {
        s.cwd = "/other".into();
    }
    s.skip_permissions = Some(n == 0);
    s
}

/// Pi's session ids mean something only in their Project.
fn same_agent(a: usize, b: usize) -> bool {
    let kind = |n| match n {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    kind(a) == kind(b)
}

proptest! {
    #![proptest_config(few(64))]
    /// Bug: two Terminals could run one agent session, also when an agent moved to it by itself;
    /// and a move whose save failed was in force although the state file did not have it.
    #[test]
    fn a_session_is_in_one_running_terminal_and_a_failed_save_changes_nothing(
        steps in prop::collection::vec((0usize..5, 0usize..4, prop::bool::weighted(0.2)), 1..14),
    ) {
        let b = bench();
        let mut on: Vec<String> = (0..5).map(|n| format!("own{n}")).collect();
        let ts: Vec<_> = (0..5)
            .map(|n| match n {
                4 => {
                    let t = ended(&b.d, record(id(4), spec(4, &on[4]), Map::new()));
                    b.d.reg.lock().unwrap().terminals.insert(t.id, t.clone());
                    t
                }
                n => list(&b.d, id(n), spec(n, &on[n])),
            })
            .collect();
        for (n, s, broken) in steps {
            let reg = b.d.reg.lock().unwrap();
            b.break_saves(broken);
            let to = format!("s{s}");
            let held = (0..4).any(|o| o != n && same_agent(o, n) && on[o] == to);
            let (next, meta) = ts[n].updated(Some(to.clone()), None);
            let settings = b.d.stage_settings();
            let done = b.d.apply_record(&reg, &ts[n], next, meta);
            prop_assert_eq!(done.is_ok(), !broken && (on[n] == to || !held), "{:?}", done);
            if done.is_ok() {
                on[n] = to.clone();
                // Its settings go with it.
                let kept = b.d.stage_settings();
                let of = kept.get(if n == 2 || n == 3 { "pi" } else { "claude" }, &to, &ts[n].spec().cwd);
                prop_assert!(n != 0 || of.is_some_and(|e| e.skip_permissions));
            } else {
                prop_assert!(b.d.stage_settings() == settings);
            }
            for (t, s) in ts.iter().zip(&on) {
                prop_assert_eq!(t.spec().session_id, Some(s.clone()));
            }
            if !broken && done.is_ok() {
                let saved = state::load(&b.d.cfg.paths.state).unwrap().terminals;
                for t in saved {
                    let n = ts.iter().position(|o| o.id == t.terminal).unwrap();
                    prop_assert_eq!(t.spec.session_id.as_ref(), Some(&on[n]));
                }
            }
        }
    }

    /// Bug: names and other data of Terminals made the list too large to send, and every client
    /// lost its connection. What would do so is refused before anything changes.
    #[test]
    fn the_list_of_terminals_can_always_be_sent(
        steps in prop::collection::vec((0usize..4, 0usize..60_000), 1..16),
    ) {
        const ONE: usize = 20_000 + OPTIONAL_FIELDS_BYTES;
        const ALL: usize = 65_000 + 4 * OPTIONAL_FIELDS_BYTES;
        let mut b = bench();
        b.cfg().max_terminal_bytes = ONE;
        b.cfg().max_list_bytes = ALL;
        let ts: Vec<_> = (0..4).map(|n| list(&b.d, id(n), agent("claude", None))).collect();
        let reg = b.d.reg.lock().unwrap();
        for (step, (n, size)) in steps.into_iter().enumerate() {
            let before = ts[n].info().meta;
            let meta = json!({ "title": "\u{1}".repeat(size / 6), "x": "y".repeat(size % 6) });
            let done = b.d.apply_record(&reg, &ts[n], ts[n].spec(), meta.as_object().unwrap().clone());
            if done.is_err() {
                prop_assert_eq!(ts[n].info().meta, before);
            }
            let list = b.d.list(&reg);
            for info in &list {
                prop_assert!(serde_json::to_vec(info).unwrap().len() <= ONE);
            }
            let sent = frame(&ServerMsg::Terminals { list }).unwrap().len();
            prop_assert!(sent <= ALL);
            // Not refused for nothing.
            prop_assert!(done.is_ok() || step > 0 || size > 15_000);
        }
    }

    /// Bug: something a phone is not shown changed, and it got the same list once more, so it
    /// could tell that something had happened.
    #[test]
    fn a_phone_gets_a_list_only_when_what_it_sees_changed(
        steps in prop::collection::vec((0usize..2, 0usize..3), 1..12),
    ) {
        let b = bench();
        let ts = [list(&b.d, id(0), agent("claude", None)), list(&b.d, id(1), shell())];
        let mut reg = b.d.reg.lock().unwrap();
        let obs: Vec<_> = [Role::Mobile, Role::Desktop].into_iter().enumerate().map(|(n, role)| {
            let ob = Outbox::new(1 << 20, 1 << 21, None);
            reg.conns.insert(n as u64 + 1, Peer { ob: ob.clone(), role, open_url: false, ring_admin: false });
            ob
        }).collect();
        b.d.broadcast_terminals(&reg);
        obs.iter().for_each(|o| drop(o.take_all()));
        let mut name = usize::MAX;
        for (n, title) in steps {
            let meta = json!({ "customTitle": format!("name {title}") });
            ts[n].set_record(ts[n].spec(), meta.as_object().unwrap().clone());
            b.d.broadcast_terminals(&reg);
            let told = !obs[0].take_all().is_empty();
            prop_assert_eq!(told, n == 0 && title != name);
            prop_assert!(!obs[1].take_all().is_empty());
            if n == 0 { name = title; }
        }
    }
}

proptest! {
    /// Bug: a restart started two agents on one session, or another one than had been running.
    #[test]
    fn a_restart_starts_each_session_once(
        all in prop::collection::vec((0usize..4, 0usize..4, any::<bool>(), 0u64..4, 0usize..6), 0..10),
    ) {
        let records: Vec<PersistedTerminal> = all.iter().enumerate().map(|(n, (kind, session, ran, at, over))| {
            let mut p = record(id(n), spec(*kind, &format!("s{session}")), Map::new());
            if *session == 0 { p.spec.session_id = None; }
            p.leader = ran.then(|| Leader { pid: 9, start_time: None, groups: vec![] });
            p.created_at_ms = *at;
            p.closing = *over == 0;
            p.ended = (*over == 1).then_some(0);
            p
        }).collect();
        let starts = session_starters(&records);
        let may = |p: &&PersistedTerminal| !p.closing && p.ended.is_none();
        let mut seen = HashSet::new();
        for p in records.iter().filter(|p| starts.contains(&p.terminal)) {
            prop_assert!(may(&p));
            prop_assert!(session_key(&p.spec).is_none_or(|k| seen.insert(k)));
        }
        for p in records.iter().filter(may) {
            let Some(k) = session_key(&p.spec) else {
                prop_assert!(starts.contains(&p.terminal));
                continue;
            };
            // The one that ran goes before one that did not, then the newer one.
            let first = records.iter().find(|o| starts.contains(&o.terminal) && session_key(&o.spec) == Some(k.clone())).unwrap();
            prop_assert!((first.leader.is_some(), first.created_at_ms) >= (p.leader.is_some(), p.created_at_ms));
        }
    }
}

/// A Daemon that is stopped while it starts loses nothing: every Terminal is still saved, also
/// one that was back already and ended meanwhile.
#[test]
fn a_stop_during_the_start_keeps_every_terminal() {
    for before in 0..3 {
        let mut b = bench();
        let records: Vec<_> = (0..3)
            .map(|n| {
                let mut s = shell();
                s.cwd = ROOT.into();
                record(id(n), s, Map::new())
            })
            .collect();
        state::save_atomic_with(&b.d.cfg.paths.state, &records, &[]).unwrap();
        let stop = Arc::new(crate::server::StopLatch::default());
        b.cfg().abort = Some(stop.clone());
        let (ended, end) = std::sync::mpsc::channel();
        let ended = Mutex::new(ended);
        b.cfg().test_hook = Some(TestHook(Arc::new(move |terminal, point| {
            if point == TestPoint::Restore && terminal == id(before) {
                stop.trigger();
            }
            if matches!(point, TestPoint::ExitHandled { .. }) {
                let _ = ended.lock().unwrap().send(());
            }
            false
        })));
        assert!(!b.d.restore().unwrap());
        let back: Vec<_> =
            b.d.reg
                .lock()
                .unwrap()
                .terminals
                .values()
                .cloned()
                .collect();
        assert_eq!(back.len(), before);
        for t in &back {
            t.kill(Duration::from_millis(1));
        }
        for _ in &back {
            end.recv_timeout(Duration::from_secs(30)).expect("it ends");
        }
        let saved = state::load(&b.d.cfg.paths.state).unwrap().terminals;
        let saved: Vec<_> = saved.iter().map(|p| p.terminal).collect();
        assert_eq!(saved, [id(0), id(1), id(2)], "stopped before {before}");
    }
}

/// One session in one Terminal only, also when an older list names it twice: a Terminal that was
/// closed holds its session while something of it may still run, and a Project is the same with
/// and without a slash at its end.
#[test]
fn a_restart_never_starts_a_second_agent_on_a_session() {
    let odd = Some(Leader {
        pid: 101,
        start_time: None,
        groups: vec![],
    });
    // What the first record is: closed, and what may still run of it holds the session; or open
    // too, in the same Project written in another way.
    for (closing, slash) in [(true, false), (false, true)] {
        for closed_first in [true, false] {
            let mut b = bench();
            b.cfg().cleanup_override = Some(cleaned);
            let of = |n: usize, cwd: &str| {
                let mut s = agent("pi", Some("s"));
                s.cwd = cwd.into();
                record(id(n), s, Map::new())
            };
            let cwd = b.dir.path().to_str().unwrap().to_string();
            let mut one = of(0, &cwd);
            one.leader = odd.clone();
            one.closing = closing;
            one.created_at_ms = 2;
            let two = of(
                1,
                &if slash {
                    format!("{cwd}/")
                } else {
                    cwd.clone()
                },
            );
            let mut records = vec![one, two];
            if !closed_first {
                records.reverse();
            }
            state::save_atomic_with(&b.d.cfg.paths.state, &records, &[]).unwrap();
            assert!(b.d.restore().unwrap());
            let reg = b.d.reg.lock().unwrap();
            // Both are listed, and neither runs: started, the second one would run or be gone.
            let listed: Vec<_> = reg
                .terminals
                .iter()
                .map(|(id, t)| (*id, t.info().exit_code))
                .collect();
            assert_eq!(
                listed,
                [
                    (id(0), Some(UNRESOLVED_EXIT)),
                    (id(1), Some(UNRESOLVED_EXIT))
                ],
                "closing {closing}, slash {slash}, that one first {closed_first}"
            );
        }
    }
}

/// What the previous run left of Terminal `n`: an agent whose leftovers may run (they do when
/// its leader's number is odd), one that ended, or a shell.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Left {
    Agent,
    AgentEnded,
    Shell,
    ShellClosing,
    AgentClosing,
}

fn cleaned(l: &Leader, _: Duration) -> Cleanup {
    if l.pid % 2 == 1 {
        Cleanup::Unresolved
    } else {
        Cleanup::Empty
    }
}

proptest! {
    #![proptest_config(few(10))]
    /// Bug: after a crash an agent was started beside what was left of it; a shell with something
    /// left did not come back; a closed Terminal came back; and a session that had ended started
    /// again. It is the same at the next start.
    #[test]
    fn a_restart_brings_back_what_was_open_and_nothing_else(
        all in prop::collection::vec((prop::sample::select(vec![
            Left::Agent, Left::AgentEnded, Left::Shell, Left::ShellClosing, Left::AgentClosing,
        ]), any::<bool>()), 1..5),
    ) {
        let start = || {
            let mut b = bench();
            b.cfg().cleanup_override = Some(cleaned);
            // What was saved under other limits comes back all the same.
            b.cfg().max_terminal_bytes = 1;
            b.cfg().max_list_bytes = 1;
            b
        };
        let records: Vec<_> = all.iter().enumerate().map(|(n, (left, runs))| {
            let is_agent = !matches!(left, Left::Shell | Left::ShellClosing);
            let mut s = if is_agent { agent("claude", Some(&format!("s{n}"))) } else { shell() };
            s.cwd = ROOT.into();
            let mut p = record(id(n), s, Map::new());
            // Never really started here: a living agent always has something left.
            let odd = *runs || *left == Left::Agent;
            p.leader = Some(Leader { pid: 100 + u32::from(odd), start_time: None, groups: vec![] });
            p.closing = matches!(left, Left::ShellClosing | Left::AgentClosing);
            p.ended = (*left == Left::AgentEnded).then_some(3);
            p
        }).collect();
        let odd = |n: usize| all[n].1 || all[n].0 == Left::Agent;
        let first = start();
        state::save_atomic_with(&first.d.cfg.paths.state, &records, &[]).unwrap();
        let mut now = first;
        for round in 0..2 {
            prop_assert!(now.d.restore().unwrap());
            let reg = now.d.reg.lock().unwrap();
            let there: BTreeSet<Uuid> = reg.terminals.keys().copied().collect();
            let want: BTreeSet<Uuid> = (0..all.len())
                .filter(|n| !records[*n].closing || odd(*n))
                .map(id)
                .collect();
            prop_assert_eq!(&there, &want, "round {}", round);
            for (n, (left, _)) in all.iter().enumerate() {
                let Some(t) = reg.terminals.get(&id(n)) else { continue };
                let info = t.info();
                match left {
                    Left::Shell => prop_assert!(info.exit_code.is_none()),
                    Left::AgentEnded if !odd(n) => prop_assert_eq!(info.exit_code, Some(3)),
                    _ => {
                        prop_assert_eq!(info.exit_code, Some(UNRESOLVED_EXIT));
                        // The next start looks again.
                        prop_assert!(t.persisted().leader.is_some());
                        prop_assert_eq!(t.close_intent(), records[n].closing);
                    }
                }
            }
            // As if it had crashed: the shells' new leaders are gone. Read before they end, because
            // a shell that ends leaves the list.
            let mut kept = state::load(&now.d.cfg.paths.state).unwrap().terminals;
            for t in reg.terminals.values().filter(|t| t.info().exit_code.is_none()) {
                t.kill(Duration::from_millis(1));
            }
            drop(reg);
            for p in &mut kept {
                if !p.spec.is_direct_agent() && !p.closing {
                    p.leader = None;
                }
            }
            now = start();
            state::save_atomic_with(&now.d.cfg.paths.state, &kept, &[]).unwrap();
        }
    }
}

/// A list of Terminals that cannot be read at a start is still there for the next one: the Host
/// does not start, says which file it is, and saves nothing over it.
#[cfg(unix)]
#[test]
fn a_list_that_cannot_be_read_is_not_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let b = bench();
    let path = b.d.cfg.paths.state.clone();
    let mut s = agent("claude", Some("s1"));
    s.cwd = ROOT.into();
    state::save_atomic_with(&path, &[record(id(0), s, Map::new())], &[]).unwrap();
    let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    assert!(state::load(&path).is_err(), "readable all the same");
    let why = b.d.restore().unwrap_err().to_string();
    assert!(why.contains(path.to_str().unwrap()), "{why}");
    b.d.exit(crate::server::ExitReason::Shutdown);
    mode(0o600);
    let there = state::load(&path).unwrap().terminals;
    assert_eq!(
        there.iter().map(|t| t.terminal).collect::<Vec<_>>(),
        [id(0)]
    );
}
