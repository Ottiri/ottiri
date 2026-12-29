//! Properties of following an agent's session that fixed bugs left behind.

use super::super::property_kit::{agent, bench, few, id, list, Bench};
use super::*;
use proptest::prelude::*;
use serde_json::json;
use std::path::PathBuf;

fn sid(n: usize) -> String {
    format!("0198a000-0000-7000-8000-{n:012}")
}

/// What is there under the name of a session.
#[derive(Clone, Copy, Debug, PartialEq)]
enum There {
    Nothing,
    Session,
    Directory,
    Symlink,
    /// Codex only: the file names another session, folder, or a subagent.
    Other,
    Elsewhere,
    Subagent,
}

fn put(b: &Bench, codex: bool, n: usize, there: There) {
    let home = b.dir.path();
    let (dir, name) = if codex {
        (
            home.join(".codex/sessions/2026/01/02"),
            format!("rollout-2026-01-02T03-04-05-{}.jsonl", sid(n)),
        )
    } else {
        (
            home.join(".claude/projects/-w"),
            format!("{}.jsonl", sid(n)),
        )
    };
    std::fs::create_dir_all(&dir).unwrap();
    let path: PathBuf = dir.join(name);
    let body = json!({"type": "session_meta", "payload": {
        "id": if there == There::Other { sid(99) } else { sid(n) },
        "cwd": if there == There::Elsewhere { "/other" } else { "/w" },
        "source": if there == There::Subagent { json!({"subagent": "x"}) } else { json!("cli") },
    }})
    .to_string()
        + "\n";
    match there {
        There::Nothing => {}
        There::Directory => std::fs::create_dir(&path).unwrap(),
        There::Symlink => {
            std::fs::write(home.join("real"), body).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(home.join("real"), &path).unwrap();
        }
        _ => std::fs::write(&path, body).unwrap(),
    }
}

fn report(n: usize) -> Report {
    Report {
        sid: sid(n),
        reason: None,
        incarnation: None,
        seq: None,
        cwd: None,
    }
}

/// As `term.event` takes a report.
fn told(b: &Bench, t: &Arc<Terminal>, r: Report) -> bool {
    let reg = b.d.reg.lock().unwrap();
    let ok = admit(&reg, t, t.run, &r).is_ok();
    if ok {
        t.request_link(r);
    }
    ok
}

proptest! {
    #![proptest_config(few(96))]
    /// Bug: a Terminal stayed on its old session after /clear or /resume, or followed a report to a
    /// session that is not there, belongs to another folder or a subagent, or runs in another
    /// Terminal. A restart then resumed the wrong conversation.
    #[test]
    fn a_terminal_follows_its_agent_only_to_a_session_that_can_be_its_own(
        codex: bool,
        there in prop::sample::select(vec![
            There::Session, There::Session, There::Session, There::Nothing, There::Directory,
            if cfg!(unix) { There::Symlink } else { There::Nothing }, There::Other, There::Elsewhere, There::Subagent,
        ]),
        from_elsewhere in prop::bool::weighted(0.15), held in prop::bool::weighted(0.15),
        frozen in prop::bool::weighted(0.1), broken in prop::bool::weighted(0.1),
        bad_id in prop::bool::weighted(0.1),
    ) {
        let mut b = bench();
        // How long a file may be late: a busy computer must not use it up.
        b.cfg().last_line_retry = Duration::from_secs(60);
        let name = if codex { "codex" } else { "claude" };
        let t = list(&b.d, id(0), agent(name, Some("old")));
        put(&b, codex, 1, there);
        if held {
            list(&b.d, id(1), agent(name, Some(&sid(1))));
        }
        let mut r = report(1);
        if bad_id { r.sid = format!("../{}", r.sid); }
        r.cwd = Some(if from_elsewhere { "/other".into() } else { "/w".into() });
        prop_assert!(told(&b, &t, r));
        b.d.reg.lock().unwrap().frozen = frozen;
        b.break_saves(broken);
        resolve(&b.d, &t);
        let ours = match there {
            There::Session => true,
            // What a file of Claude Code says is not read.
            There::Other | There::Elsewhere | There::Subagent => !codex,
            _ => false,
        };
        let ok = ours && !held && !frozen && !broken && !bad_id && (codex || !from_elsewhere);
        let now = t.spec().session_id;
        prop_assert_eq!(now, Some(if ok { sid(1) } else { "old".into() }));
        // From then on a client cannot name another one.
        prop_assert_eq!(t.agent_session(), ok.then(|| sid(1)));
        // A file that is late is waited for, but not for good.
        let nothing = there == There::Nothing || codex && there == There::Directory;
        let waits = nothing && !bad_id && (codex || !from_elsewhere);
        prop_assert_eq!(t.pending_link().is_some(), waits || frozen);
        if there == There::Nothing && waits && !frozen && !broken && !held {
            put(&b, codex, 1, There::Session);
            finish_for_relaunch(&b.d, &t);
            prop_assert_eq!(t.spec().session_id, Some(sid(1)));
        }
        finish_for_relaunch(&b.d, &t);
        prop_assert!(t.pending_link().is_none());
        prop_assert!(!told(&b, &t, report(2)), "reports are closed");
    }

    /// Bug: a session that the agent named while an update or a stop was under way was lost when
    /// that failed, or an older one of them won.
    #[test]
    fn the_newest_report_counts_after_a_failed_update(
        steps in prop::collection::vec((0usize..4, 0usize..6), 1..14),
        last in prop::option::of(0usize..6),
    ) {
        let b = bench();
        let t = list(&b.d, id(0), agent("claude", Some("old")));
        for n in 0..6 {
            put(&b, false, n, There::Session);
        }
        let mut stops = Vec::new();
        let mut newest = None;
        for (what, n) in steps {
            match what {
                0 | 1 => {
                    let taken = told(&b, &t, report(n));
                    let frozen = b.d.reg.lock().unwrap().frozen;
                    prop_assert_eq!(taken, stops.is_empty() && !frozen);
                    newest = Some(n);
                }
                2 if stops.len() < 2 => stops.push(settle_all(&b.d)),
                2 => {
                    let mut reg = b.d.reg.lock().unwrap();
                    reg.frozen = !reg.frozen;
                    readmit(&b.d, &reg);
                }
                _ if !stops.is_empty() => { stops.pop(); }
                _ => {}
            }
        }
        {
            let mut reg = b.d.reg.lock().unwrap();
            reg.frozen = false;
            readmit(&b.d, &reg);
        }
        drop(stops);
        // Frozen, and nothing else that closes reports: refused all the same, and not lost.
        if let Some(n) = last {
            b.d.reg.lock().unwrap().frozen = true;
            prop_assert!(!told(&b, &t, report(n)), "taken after the last state was saved");
            let mut reg = b.d.reg.lock().unwrap();
            reg.frozen = false;
            readmit(&b.d, &reg);
            newest = Some(n);
        }
        resolve(&b.d, &t);
        let want = newest.map_or("old".into(), sid);
        prop_assert_eq!(t.spec().session_id, Some(want));
    }
}

proptest! {
    /// Bug: reports of Pi that arrived out of order, or late from a Pi that had ended, moved the
    /// Terminal back to an older session.
    #[test]
    fn an_older_report_never_replaces_a_newer_one(
        reports in prop::collection::vec((0usize..3, 0u64..5), 1..16),
    ) {
        let b = bench();
        let t = list(&b.d, id(0), agent("pi", Some("old")));
        let mut now: Option<(usize, u64)> = None;
        let mut past = Vec::new();
        let mut last = None;
        for (i, (process, seq)) in reports.into_iter().enumerate() {
            let r = Report {
                sid: format!("s{i}"),
                incarnation: Some(format!("p{process}")),
                seq: Some(seq),
                ..report(0)
            };
            let late = past.contains(&process) || now.is_some_and(|(p, high)| p == process && seq < high);
            prop_assert_eq!(told(&b, &t, r), !late);
            if !late {
                if let Some((p, _)) = now.filter(|(p, _)| *p != process) { past.push(p); }
                now = Some((process, seq));
                last = Some(format!("s{i}"));
            }
            prop_assert_eq!(t.pending_link().map(|p| p.sid), last.clone());
        }
    }
}
