//! Past sessions, resuming and favourites, against an in-process Daemon: a Project's pages, a
//! resume that starts the agent on its session (once), and favourites that stay on the phone.
//! A resume through the Daemon's atomic open: the Terminal it answers, two phones at once, an
//! older Daemon, and its two refusals.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{
    FavouriteView, FfiError, HostSession, PastSessionsCursorView, PastSessionsPageView, Phase,
    ResumeOutcome, RingSnapshot,
};
use ottiri_protocol::msg::{SESSION_CLOSING, SESSION_OPEN};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime};

fn touch(f: &Path, ago: Duration) {
    std::fs::File::options()
        .write(true)
        .open(f)
        .unwrap()
        .set_modified(SystemTime::now() - ago)
        .unwrap();
}

/// A Claude Code session `sid` in `cwd` whose first prompt is `title`, last changed `ago`.
fn claude_session(w: &World, cwd: &Path, sid: &str, title: &str, ago: Duration) -> PathBuf {
    let f = w.home.claude_file(cwd, sid);
    w.home.append_line(
        &f,
        &json!({"type": "user", "cwd": cwd, "gitBranch": "main",
            "message": {"role": "user", "content": title}}),
    );
    touch(&f, ago);
    f
}

/// A Codex session `sid` in `cwd` whose first prompt is `title`, last changed `ago`.
fn codex_session(w: &World, cwd: &Path, sid: &str, title: &str, ago: Duration) -> PathBuf {
    let f = w.home.codex_file(sid);
    w.home.append_line(
        &f,
        &json!({"timestamp": "2026-10-10T10:00:00Z", "type": "session_meta",
            "payload": {"id": sid, "cwd": cwd}}),
    );
    w.home.append_line(
        &f,
        &json!({"timestamp": "2026-10-10T10:00:01Z", "type": "event_msg",
            "payload": {"type": "user_message", "message": title}}),
    );
    touch(&f, ago);
    f
}

fn sid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn mins(n: u64) -> Duration {
    Duration::from_secs(60 * n)
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

/// A phone paired with `w`, Ready on its Host with a current list; the Host's key.
fn phone_on(w: &World, tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> (Phone, String) {
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let k = s.hosts[0].member.sign_key.clone();
    (phone, k)
}

fn page(
    phone: &Phone,
    host: &str,
    cwd: &Path,
    before: Option<PastSessionsCursorView>,
) -> Result<PastSessionsPageView, FfiError> {
    block_on(phone.h.list_past_sessions(host.into(), path(cwd), before))
}

fn resume(
    phone: &Phone,
    host: &str,
    cwd: &Path,
    agent: &str,
    sid: &str,
    title: &str,
) -> Result<ResumeOutcome, FfiError> {
    block_on(phone.h.resume_session(
        host.into(),
        path(cwd),
        agent.into(),
        sid.into(),
        title.into(),
        "proj".into(),
    ))
}

/// How many agents started in `cwd` so far (each start of a Terminal writes its argv).
fn starts(cwd: &Path) -> usize {
    std::fs::read_dir(cwd).map_or(0, |d| {
        d.flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".launches."))
            .map(|e| {
                std::fs::read(e.path())
                    .unwrap_or_default()
                    .iter()
                    .filter(|c| **c == b'\n')
                    .count()
            })
            .sum()
    })
}

/// Envelopes the phone sent to the Relay while it recorded (refused ones included).
fn sent_by_phone(w: &World, phone: &Phone) -> usize {
    let me = phone.rec.last().unwrap().me.unwrap().sign_key;
    w.relay
        .recorded_attempts()
        .iter()
        .filter(|(from, _, _)| from.to_b64() == me)
        .count()
}

#[test]
fn past_sessions_page_newest_first() {
    let w = World::new();
    let (api, web) = (w.home.project("api"), w.home.project("web"));
    let ids: Vec<String> = (0..5).map(|_| sid()).collect();
    claude_session(&w, &api, &ids[0], "claude newest", mins(1));
    codex_session(&w, &api, &ids[1], "codex second", mins(2));
    claude_session(&w, &api, &ids[2], "claude third", mins(3));
    codex_session(&w, &api, &ids[3], "codex fourth", mins(4));
    claude_session(&w, &api, &ids[4], "claude oldest", mins(5));
    // Codex history of another directory, and Claude Code history of another Project.
    codex_session(&w, &web, &sid(), "elsewhere", mins(1));
    claude_session(&w, &web, &sid(), "elsewhere too", mins(1));
    let (phone, host) = phone_on(&w, |_| {});
    let p = page(&phone, &host, &api, None).expect("lists");
    let rows: Vec<(&str, &str, &str)> = p
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), s.agent.as_str(), s.title.as_str()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (ids[0].as_str(), "claude", "claude newest"),
            (ids[1].as_str(), "codex", "codex second"),
            (ids[2].as_str(), "claude", "claude third"),
            (ids[3].as_str(), "codex", "codex fourth"),
            (ids[4].as_str(), "claude", "claude oldest"),
        ]
    );
    assert!(p.next.is_none());
    assert!(p
        .sessions
        .windows(2)
        .all(|w| w[0].modified_ms >= w[1].modified_ms));
    assert_eq!(p.sessions[0].git_branch.as_deref(), Some("main"));
    assert!(p.sessions.iter().all(|s| s.message_count >= 1));
    // An unknown Project lists nothing (the Daemon refuses it for a Mobile).
    let other = w.home.project("nothing-here");
    match page(&phone, &host, &other, None) {
        Ok(p) => assert!(p.sessions.is_empty()),
        Err(e) => assert!(e.is_forbidden(), "{e:?}"),
    }
}

#[test]
fn past_sessions_pages_through_cursor() {
    let w = World::new();
    let api = w.home.project("api");
    for i in 0..120u64 {
        claude_session(
            &w,
            &api,
            &sid(),
            &format!("past {i}"),
            Duration::from_secs(10 * (i + 1)),
        );
    }
    let (phone, host) = phone_on(&w, |_| {});
    let mut seen = std::collections::HashSet::new();
    let mut sizes = vec![];
    let mut before = None;
    loop {
        let p = page(&phone, &host, &api, before).expect("a page");
        sizes.push(p.sessions.len());
        for s in &p.sessions {
            assert!(seen.insert(s.id.clone()), "{} twice", s.id);
        }
        match p.next {
            Some(n) => before = Some(n),
            None => break,
        }
    }
    assert_eq!(sizes, [50, 50, 20]);
    assert_eq!(seen.len(), 120);
}

#[test]
fn resume_claude_appears_on_desktop() {
    let w = World::new();
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "fix the login bug", mins(5));
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    let title = page(&phone, &host, &web, None).unwrap().sessions[0]
        .title
        .clone();
    let r = resume(&phone, &host, &web, "claude", &s, &title).expect("resumes");
    assert!(!r.existing);
    let list = desk.wait_terminals("the resumed chat", |l| {
        l.iter().any(|t| t.terminal.to_string() == r.terminal)
    });
    let t = list
        .iter()
        .find(|t| t.terminal.to_string() == r.terminal)
        .unwrap();
    assert_eq!(t.spec.session_id.as_deref(), Some(s.as_str()));
    assert_eq!(t.spec.agent.as_deref(), Some("claude"));
    assert_eq!(t.spec.skip_permissions, None);
    assert_eq!(t.meta["title"], json!("fix the login bug"));
    assert_eq!(t.meta["projectName"], json!("proj"));
    let argv = w.home.argv_of(&web, &r.terminal);
    let at = argv.iter().position(|a| a == "--resume").expect("--resume");
    assert_eq!(argv.get(at + 1), Some(&s), "{argv:?}");
    // The phone lists it with its session, and a resume never sets the new-chat Host.
    let snap = phone.rec.wait("the phone lists it", |x| {
        x.hosts[0].terminals.iter().any(|t| t.id == r.terminal)
    });
    let v = snap.hosts[0]
        .terminals
        .iter()
        .find(|t| t.id == r.terminal)
        .unwrap();
    assert_eq!(v.session_id.as_deref(), Some(s.as_str()));
    assert_eq!(phone.h.last_chat_host(), None);
}

#[test]
fn resume_codex_appears_on_desktop() {
    let w = World::new();
    let api = w.home.project("api");
    let s = sid();
    codex_session(&w, &api, &s, "update deps", mins(5));
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    // A blank title gets the resumed-chat title.
    let r = resume(&phone, &host, &api, "codex", &s, "  ").expect("resumes");
    let list = desk.wait_terminals("the resumed chat", |l| {
        l.iter().any(|t| t.terminal.to_string() == r.terminal)
    });
    let t = list
        .iter()
        .find(|t| t.terminal.to_string() == r.terminal)
        .unwrap();
    assert_eq!(t.spec.agent.as_deref(), Some("codex"));
    assert_eq!(t.spec.session_id.as_deref(), Some(s.as_str()));
    assert_eq!(t.meta["title"], json!("Resumed chat"));
    let argv = w.home.argv_of(&api, &r.terminal);
    let at = argv.iter().position(|a| a == "resume").expect("resume");
    assert_eq!(argv.get(at + 1), Some(&s), "{argv:?}");
}

#[test]
fn resume_twice_returns_existing() {
    let w = World::new();
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "one session", mins(5));
    let (phone, host) = phone_on(&w, |_| {});
    let first = resume(&phone, &host, &web, "claude", &s, "t").expect("resumes");
    w.home.wait_launches(&web, &first.terminal, 1);
    let again = resume(&phone, &host, &web, "claude", &s, "t").expect("the same");
    assert_eq!(
        again,
        ResumeOutcome {
            terminal: first.terminal.clone(),
            existing: true
        }
    );
    // A Terminal the Desktop opened on that session counts too.
    let s2 = sid();
    claude_session(&w, &web, &s2, "desk", mins(6));
    let desk_id = w.desk().open_session("claude", &web, Some(&s2), "desk");
    phone.rec.wait("listed", |x| {
        x.hosts[0].terminals.iter().any(|t| t.id == desk_id)
    });
    let r = resume(&phone, &host, &web, "claude", &s2, "t").unwrap();
    assert_eq!((r.terminal.as_str(), r.existing), (desk_id.as_str(), true));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&web), 2, "one agent per session");
}

#[test]
fn resume_after_close_starts_new() {
    let w = World::new();
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "again", mins(5));
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    let first = resume(&phone, &host, &web, "claude", &s, "t").unwrap();
    w.home.wait_launches(&web, &first.terminal, 1);
    // The phone lists it live first: "closed" below must be the close, not "not listed yet".
    phone.rec.wait("listed live", |x| {
        x.hosts[0]
            .terminals
            .iter()
            .any(|t| t.id == first.terminal && t.exit_code.is_none())
    });
    desk.close(&first.terminal);
    phone.rec.wait("closed", |x| {
        ready(x)
            && x.hosts[0]
                .terminals
                .iter()
                .all(|t| t.id != first.terminal || t.exit_code.is_some())
    });
    let second = resume(&phone, &host, &web, "claude", &s, "t").unwrap();
    assert!(!second.existing);
    assert_ne!(second.terminal, first.terminal);
    w.home.wait_launches(&web, &second.terminal, 1);
}

#[test]
fn resume_outside_known_project_forbidden() {
    let w = World::new();
    let web = w.home.project("web");
    claude_session(&w, &web, &sid(), "known", mins(5));
    let elsewhere = w.home.project("elsewhere");
    let mut desk = w.desk();
    let (phone, host) = phone_on(&w, |_| {});
    let e = resume(&phone, &host, &elsewhere, "claude", &sid(), "t").unwrap_err();
    assert!(e.is_forbidden(), "{e:?}");
    assert!(!e.is_indeterminate());
    std::thread::sleep(Duration::from_millis(300));
    assert!(!w.home.launched_in(&elsewhere), "nothing started");
    assert!(desk.wait_terminals("a list", |_| true).is_empty());
}

#[test]
fn resume_checks_its_input_before_sending() {
    let w = World::new();
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "known", mins(5));
    let (phone, host) = phone_on(&w, |_| {});
    for (h, cwd, agent, id) in [
        (host.as_str(), path(&web), "cursor", s.as_str()),
        (host.as_str(), String::new(), "claude", s.as_str()),
        (host.as_str(), path(&web), "claude", " "),
    ] {
        let r = block_on(phone.h.resume_session(
            h.into(),
            cwd,
            agent.into(),
            id.into(),
            "t".into(),
            String::new(),
        ));
        assert!(matches!(r, Err(FfiError::Internal { .. })), "{r:?}");
    }
    assert_eq!(
        resume(&phone, "not-a-key", &web, "claude", &s, "t"),
        Err(FfiError::UnknownHost)
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(!w.home.launched_in(&web));
}

/// The "already open" check needs the session's current list. Held between `hello` and
/// the first `terminals`, a resume waits and then gives up without sending; released, it
/// finds the open Terminal.
#[test]
fn resume_waits_for_the_current_list() {
    let w = World::new();
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "open on the desk", mins(5));
    let desk_id = w.desk().open_session("claude", &web, Some(&s), "desk");
    w.home.wait_launches(&web, &desk_id, 1);
    type Gate = Arc<Mutex<Option<mpsc::Receiver<()>>>>;
    let gate: Gate = Arc::default();
    let g2 = gate.clone();
    let (held_tx, held) = mpsc::channel::<()>();
    let held_tx = Mutex::new(held_tx);
    let (phone, host) = phone_on(&w, move |c| {
        c.resume_list_wait = Duration::from_millis(400);
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::Listing {
                let rx = g2.lock().unwrap().take();
                if let Some(rx) = rx {
                    let _ = held_tx.lock().unwrap().send(());
                    let _ = rx.recv_timeout(T);
                }
            }
        }))
    });
    phone.rec.wait("listed", |x| {
        ready(x) && x.hosts[0].terminals.iter().any(|t| t.id == desk_id)
    });
    block_on(phone.h.disconnect());
    let (release, rx) = mpsc::channel();
    *gate.lock().unwrap() = Some(rx);
    phone.connect();
    held.recv_timeout(T)
        .expect("the new session's list is held");
    phone.rec.wait("ready, last known", |x| {
        x.hosts[0].session == HostSession::Ready && x.hosts[0].stale
    });
    // Last known says it is open; that is no answer for now: nothing is sent.
    assert_eq!(
        resume(&phone, &host, &web, "claude", &s, "t"),
        Err(FfiError::Stale {
            reason: "list".into()
        })
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&web), 1, "no second agent");
    // While it waits, the list arrives: the open Terminal.
    let (h, cwd, s2) = (phone.h.clone(), path(&web), s.clone());
    let host2 = host.clone();
    let t = std::thread::spawn(move || {
        block_on(h.resume_session(host2, cwd, "claude".into(), s2, "t".into(), String::new()))
    });
    std::thread::sleep(Duration::from_millis(100));
    release.send(()).unwrap();
    let r = t.join().unwrap().expect("resolves");
    assert_eq!(
        r,
        ResumeOutcome {
            terminal: desk_id,
            existing: true
        }
    );
    assert_eq!(starts(&web), 1);
}

/// The answer came, but no list showing the new Terminal did within the short wait
/// (the Daemon coalesces lists). The session stays reserved: a second resume is that
/// Terminal, never a second `term.open`. The Daemon lacks `term.open-existing` (an older
/// one would start a second agent) and counts the opens it gets: a reservation dropped
/// early would show as a second open, not hidden by the Daemon adopting its Terminal.
#[test]
fn resume_reserved_until_the_list_shows_it() {
    use ottiri_host::server::{TestHook, TestPoint};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let opens: Arc<Mutex<Vec<uuid::Uuid>>> = Arc::default();
    let o2 = opens.clone();
    let w = World::with_daemon(move |c| {
        c.hide_capabilities = vec!["term.open-existing".into()];
        let o = o2.clone();
        c.test_hook = Some(TestHook(Arc::new(move |t, p| {
            if p == TestPoint::OpenDecide {
                o.lock().unwrap().push(t);
            }
            false
        })));
    });
    let (web, api) = (w.home.project("web"), w.home.project("api"));
    let s = sid();
    claude_session(&w, &web, &s, "slow list", mins(5));
    claude_session(&w, &api, &sid(), "other", mins(6));
    let lose = Arc::new(AtomicBool::new(false));
    let reserved = Arc::new(AtomicBool::new(false));
    let (l2, r2, s2) = (lose.clone(), reserved.clone(), s.clone());
    let (phone, host) = phone_on(&w, move |c| {
        c.resume_shown_wait = Duration::from_millis(300);
        c.hook = Some(Arc::new(move |p| {
            if p == Phase::ResumeReserved {
                r2.store(true, SeqCst);
            }
        }));
        // Lists that show the resumed session are lost while `lose` is set.
        c.list_gate = Some(Arc::new(move |list| {
            !(l2.load(SeqCst) && list.iter().any(|t| t.session_id.as_deref() == Some(&s2)))
        }));
    });
    lose.store(true, SeqCst);
    let first = resume(&phone, &host, &web, "claude", &s, "t").expect("resumes");
    assert!(!first.existing);
    w.home.wait_launches(&web, &first.terminal, 1);
    assert!(reserved.load(SeqCst), "returned before any list showed it");
    // Well past the short wait, and the phone's list still does not show it.
    std::thread::sleep(Duration::from_millis(500));
    assert!(phone.rec.last().unwrap().hosts[0]
        .terminals
        .iter()
        .all(|t| t.id != first.terminal));
    assert!(
        !phone.rec.last().unwrap().hosts[0]
            .features
            .unwrap()
            .atomic_resume
    );
    let again = resume(&phone, &host, &web, "claude", &s, "t").expect("the reserved one");
    assert_eq!(
        again,
        ResumeOutcome {
            terminal: first.terminal.clone(),
            existing: true
        }
    );
    // Still hidden: the answer came from the reservation, and one open reached the Daemon.
    std::thread::sleep(Duration::from_millis(300));
    assert!(phone.rec.last().unwrap().hosts[0]
        .terminals
        .iter()
        .all(|t| t.id != first.terminal));
    let ids: Vec<String> = opens
        .lock()
        .unwrap()
        .iter()
        .map(|t| t.to_string())
        .collect();
    assert_eq!(
        ids,
        std::slice::from_ref(&first.terminal),
        "one term.open reached the Daemon"
    );
    // The next list shows it (any change on the Host sends one).
    lose.store(false, SeqCst);
    w.desk().open_agent(&api, "another");
    phone.rec.wait("listed", |x| {
        x.hosts[0].terminals.iter().any(|t| t.id == first.terminal)
    });
    let third = resume(&phone, &host, &web, "claude", &s, "t").unwrap();
    assert_eq!(
        (third.terminal.as_str(), third.existing),
        (first.terminal.as_str(), true)
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&web), 1, "exactly one term.open in web");
    // The only other open is the Desktop's, in api.
    let opens = opens.lock().unwrap();
    assert_eq!(opens.len(), 2, "{opens:?}");
    assert_eq!(opens[0].to_string(), first.terminal);
}

#[test]
fn past_sessions_unsupported_without_capability() {
    // Without Projects either: the phone would ask for their list at any time.
    let hidden = ["project.sessions", ottiri_protocol::cap::PROJECTS];
    let w = World::with_daemon(move |c| c.hide_capabilities = hidden.map(str::to_owned).to_vec());
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "old daemon", mins(5));
    let (phone, host) = phone_on(&w, |_| {});
    let f = phone.rec.last().unwrap().hosts[0].features.unwrap();
    assert!(!f.past_sessions && f.chat_view);
    w.relay.record_payloads(true);
    let n = sent_by_phone(&w, &phone);
    assert_eq!(
        page(&phone, &host, &web, None),
        Err(FfiError::Unsupported {
            capability: "project.sessions".into()
        })
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sent_by_phone(&w, &phone), n, "no call reaches the Daemon");
    // Resuming needs only `term`: still works.
    let r = resume(&phone, &host, &web, "claude", &s, "t").expect("resumes");
    assert!(!r.existing);
    w.relay.record_payloads(false);
}

fn fav(
    phone: &Phone,
    host: &str,
    p: &str,
    name: &str,
    on: bool,
) -> Result<Vec<FavouriteView>, FfiError> {
    block_on(
        phone
            .h
            .set_favourite(host.into(), p.into(), name.into(), on),
    )
}

fn keys(f: &[FavouriteView]) -> Vec<(String, String, String)> {
    f.iter()
        .map(|f| (f.host.clone(), f.path.clone(), f.name.clone()))
        .collect()
}

#[test]
fn favourites_persist_across_restart() {
    let w = World::new();
    let (phone, host) = phone_on(&w, |_| {});
    assert!(phone.h.favourites().is_empty());
    fav(&phone, &host, "/p/web", "web", true).unwrap();
    let after = fav(&phone, &host, "/p/api", "api", true).unwrap();
    // Idempotent; the key is the Host and the exact path.
    assert_eq!(fav(&phone, &host, "/p/api", "api", true).unwrap(), after);
    let with_slash = fav(&phone, &host, "/p/api/", "api/", true).unwrap();
    assert_eq!(with_slash.len(), 3);
    let now = fav(&phone, &host, "/p/api/", "", false).unwrap();
    assert_eq!(now, after);
    assert!(after.iter().all(|f| f.added_at_ms > 0));
    let phone = phone.restart(|_| {});
    assert_eq!(
        keys(&phone.h.favourites()),
        vec![
            (host.clone(), "/p/web".into(), "web".into()),
            (host.clone(), "/p/api".into(), "api".into()),
        ]
    );
    // Not a Host key, or no path: refused, nothing written.
    assert_eq!(
        fav(&phone, "nope", "/p/x", "x", true),
        Err(FfiError::UnknownHost)
    );
    assert!(matches!(
        fav(&phone, &host, "", "x", true),
        Err(FfiError::Internal { .. })
    ));
    assert_eq!(phone.h.favourites().len(), 2);
}

#[test]
fn favourites_capped() {
    let w = World::new();
    let (phone, host) = phone_on(&w, |_| {});
    for i in 0..200 {
        fav(&phone, &host, &format!("/p/{i}"), "n", true).unwrap();
    }
    assert!(matches!(
        fav(&phone, &host, "/p/one-more", "n", true),
        Err(FfiError::Internal { .. })
    ));
    assert_eq!(phone.h.favourites().len(), 200);
    // Removing still works.
    assert_eq!(fav(&phone, &host, "/p/0", "n", false).unwrap().len(), 199);
}

#[test]
fn favourites_never_leave_the_phone() {
    // Without Projects: the phone would ask for their list at any time.
    let hidden = vec![ottiri_protocol::cap::PROJECTS.to_owned()];
    let w = World::with_daemon(move |c| c.hide_capabilities = hidden.clone());
    let (phone, host) = phone_on(&w, |_| {});
    w.relay.record_payloads(true);
    let n = sent_by_phone(&w, &phone);
    for i in 0..5 {
        fav(&phone, &host, &format!("/p/{i}"), "secret-project", true).unwrap();
        fav(
            &phone,
            &host,
            &format!("/p/{i}"),
            "secret-project",
            i % 2 == 0,
        )
        .unwrap();
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(sent_by_phone(&w, &phone), n, "nothing went to the Relay");
    w.relay.record_payloads(false);
    // The Host still answers: the session was up the whole time.
    assert!(ready(&phone.rec.last().unwrap()));
    assert_eq!(phone.h.favourites().len(), 3);
}

#[test]
fn favourites_cleared_by_forget() {
    let w = World::new();
    let (phone, host) = phone_on(&w, |_| {});
    fav(&phone, &host, "/p/web", "web", true).unwrap();
    assert_eq!(phone.h.favourites().len(), 1);
    block_on(phone.h.forget()).expect("forgets");
    assert!(phone.h.favourites().is_empty());
    assert_eq!(
        fav(&phone, &host, "/p/web", "web", true),
        Err(FfiError::NotPaired)
    );
    assert!(phone.h.favourites().is_empty());
    assert!(!phone.path("prefs.json").exists());
}

// ---- Resuming through the Daemon's atomic open ------------------------

type Held = (mpsc::Sender<()>, mpsc::Receiver<()>);

/// Holds the next `term.open` at the Daemon, after the phone decided to send it and before
/// the Daemon looks for the Terminal that runs its session: what the Host does meanwhile is
/// what the phone's own check could not see.
#[derive(Clone, Default)]
struct OpenGate(Arc<Mutex<Option<Held>>>);

impl OpenGate {
    fn hook(&self) -> ottiri_host::server::TestHook {
        let g = self.clone();
        ottiri_host::server::TestHook(Arc::new(move |_, p| {
            if p == ottiri_host::server::TestPoint::OpenDecide {
                let armed = g.0.lock().unwrap().take();
                if let Some((held, release)) = armed {
                    let _ = held.send(());
                    let _ = release.recv_timeout(T);
                }
            }
            false
        }))
    }

    /// Arms the gate; returns what says the next open is held, and what releases it.
    fn arm(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.0.lock().unwrap() = Some((held_tx, release_rx));
        (held_rx, release_tx)
    }
}

/// A World whose Daemon has `gate` and `tweak`.
fn gated_world(gate: &OpenGate, tweak: fn(&mut ottiri_host::server::Config)) -> World {
    let g = gate.clone();
    World::with_daemon(move |c| {
        c.test_hook = Some(g.hook());
        tweak(c);
    })
}

/// How many resumes the Daemon answered for a phone (`Phase::ResumeSent`; not refusals),
/// and how many of them it left reserved.
#[derive(Clone, Default)]
struct Counts {
    sent: Arc<std::sync::atomic::AtomicUsize>,
    reserved: Arc<std::sync::atomic::AtomicUsize>,
}

impl Counts {
    fn sent(&self) -> usize {
        self.sent.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn reserved(&self) -> usize {
        self.reserved.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A phone like [`phone_on`] that counts its resumes in `c`.
fn counted_phone(w: &World, c: &Counts) -> (Phone, String) {
    use std::sync::atomic::Ordering::SeqCst;
    let c = c.clone();
    phone_on(w, move |cfg| {
        cfg.hook = Some(Arc::new(move |p| match p {
            Phase::ResumeSent => {
                c.sent.fetch_add(1, SeqCst);
            }
            Phase::ResumeReserved => {
                c.reserved.fetch_add(1, SeqCst);
            }
            _ => {}
        }));
    })
}

/// `resume` on a thread of its own.
fn resume_in_background(
    phone: &Phone,
    host: &str,
    cwd: &Path,
    sid: &str,
) -> std::thread::JoinHandle<Result<ResumeOutcome, FfiError>> {
    let (h, host, cwd, sid) = (
        phone.h.clone(),
        host.to_string(),
        path(cwd),
        sid.to_string(),
    );
    std::thread::spawn(move || {
        block_on(h.resume_session(host, cwd, "claude".into(), sid, "t".into(), "proj".into()))
    })
}

/// The Daemon's Terminals on session `sid`, from a Desktop's next list.
fn listed_on(w: &World, sid: &str) -> Vec<String> {
    w.desk()
        .wait_terminals("a list", |_| true)
        .iter()
        .filter(|t| t.spec.session_id.as_deref() == Some(sid))
        .map(|t| t.terminal.to_string())
        .collect()
}

/// The key case: the phone checked its list (the session is not open) and sent its open;
/// before the Daemon took it, the Desktop resumed the session. The Daemon answers with the
/// Desktop's Terminal (`existed`): the resume opens it, nothing starts, and the session is
/// not left reserved under the id the phone drew.
#[test]
fn resume_opens_the_terminal_the_daemon_answers() {
    let gate = OpenGate::default();
    let w = gated_world(&gate, |_| {});
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "on the desk", mins(5));
    let counts = Counts::default();
    let (phone, host) = counted_phone(&w, &counts);
    assert!(
        phone.rec.last().unwrap().hosts[0]
            .features
            .unwrap()
            .atomic_resume
    );
    let (held, release) = gate.arm();
    let t = resume_in_background(&phone, &host, &web, &s);
    held.recv_timeout(T).expect("the phone's open is held");
    let desk_id = w.desk().open_session("claude", &web, Some(&s), "desk");
    w.home.wait_launches(&web, &desk_id, 1);
    release.send(()).unwrap();
    let r = t.join().unwrap().expect("the desk's Terminal");
    assert_eq!(
        r,
        ResumeOutcome {
            terminal: desk_id.clone(),
            existing: true
        }
    );
    assert_eq!((counts.sent(), counts.reserved()), (1, 0));
    // The phone's list shows it by now; nothing is reserved under another id, so the next
    // resume is that Terminal, from the list.
    phone.rec.wait("listed", |x| {
        x.hosts[0].terminals.iter().any(|t| t.id == desk_id)
    });
    let again = resume(&phone, &host, &web, "claude", &s, "t").unwrap();
    assert_eq!(
        (again.terminal.as_str(), again.existing),
        (desk_id.as_str(), true)
    );
    assert_eq!(counts.sent(), 1, "found on the list: nothing sent");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&web), 1, "one agent per session");
    assert_eq!(listed_on(&w, &s), [desk_id]);
}

/// Two phones resume one session at the same moment, each on a list where it is not open:
/// the Daemon holds both opens until both have arrived, then starts one agent. One phone
/// opens the Terminal it started, the other the same Terminal, as existing.
#[test]
fn two_phones_resuming_at_once_share_one_agent() {
    use ottiri_host::server::{TestHook, TestPoint};
    use std::sync::Condvar;
    // Every `term.open` waits (bounded) before the Daemon's lock until two have arrived.
    let meet: Arc<(Mutex<usize>, Condvar)> = Arc::default();
    let m2 = meet.clone();
    let w = World::with_daemon(move |c| {
        let m = m2.clone();
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            if p == TestPoint::OpenDecide {
                let (n, cv) = &*m;
                let mut n = n.lock().unwrap();
                *n += 1;
                cv.notify_all();
                let _ = cv.wait_timeout_while(n, T, |n| *n < 2).unwrap();
            }
            false
        })));
    });
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "two phones", mins(5));
    let (ca, cb) = (Counts::default(), Counts::default());
    let (a, host) = counted_phone(&w, &ca);
    let (b, host_b) = counted_phone(&w, &cb);
    assert_eq!(host, host_b);
    let (ra, rb) = (
        resume_in_background(&a, &host, &web, &s),
        resume_in_background(&b, &host, &web, &s),
    );
    let ra = ra.join().unwrap().expect("phone A resumes");
    let rb = rb.join().unwrap().expect("phone B resumes");
    assert_eq!(*meet.0.lock().unwrap(), 2, "both opens reached the Daemon");
    assert_eq!((ca.sent(), cb.sent()), (1, 1));
    assert_eq!(ra.terminal, rb.terminal, "one Terminal");
    let mut existing = [ra.existing, rb.existing];
    existing.sort();
    assert_eq!(existing, [false, true], "one started it, one found it");
    w.home.wait_launches(&web, &ra.terminal, 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&web), 1, "one agent");
    assert_eq!(listed_on(&w, &s), [ra.terminal]);
}

/// A Daemon without `term.open-existing`: the resume is the plain open it always was (no
/// `adoptExisting`): a new Terminal under the id the phone drew, then that Terminal from the
/// list. This Daemon still keeps a second agent off a session, so an open that lost the
/// race to the Desktop is refused with `SESSION_OPEN`: nothing started, nothing reserved.
#[test]
fn resume_without_the_capability_is_a_plain_open() {
    let gate = OpenGate::default();
    let w = gated_world(&gate, |c| {
        c.hide_capabilities = vec!["term.open-existing".into()];
    });
    let web = w.home.project("web");
    let (s, s2) = (sid(), sid());
    claude_session(&w, &web, &s, "on the desk", mins(5));
    claude_session(&w, &web, &s2, "from the phone", mins(6));
    let counts = Counts::default();
    let (phone, host) = counted_phone(&w, &counts);
    let features = phone.rec.last().unwrap().hosts[0].features.unwrap();
    assert!(!features.atomic_resume && features.past_sessions);
    let first = resume(&phone, &host, &web, "claude", &s2, "t").expect("resumes");
    assert!(!first.existing);
    w.home.wait_launches(&web, &first.terminal, 1);
    phone.rec.wait("listed", |x| {
        x.hosts[0].terminals.iter().any(|t| t.id == first.terminal)
    });
    let again = resume(&phone, &host, &web, "claude", &s2, "t").unwrap();
    assert_eq!(
        (again.terminal.as_str(), again.existing),
        (first.terminal.as_str(), true)
    );
    assert_eq!(counts.sent(), 1);
    // The race: the Desktop resumes `s` while the phone's open is on its way.
    let (held, release) = gate.arm();
    let t = resume_in_background(&phone, &host, &web, &s);
    held.recv_timeout(T).expect("the phone's open is held");
    let desk_id = w.desk().open_session("claude", &web, Some(&s), "desk");
    w.home.wait_launches(&web, &desk_id, 1);
    release.send(()).unwrap();
    let e = t.join().unwrap().unwrap_err();
    assert_eq!(
        e,
        FfiError::Daemon {
            message: format!("{SESSION_OPEN}: {desk_id}")
        }
    );
    assert!(!e.is_indeterminate() && !e.is_forbidden());
    // Not reserved: once listed, the next resume is the Desktop's Terminal.
    phone.rec.wait("listed", |x| {
        x.hosts[0].terminals.iter().any(|t| t.id == desk_id)
    });
    let r = resume(&phone, &host, &web, "claude", &s, "t").unwrap();
    assert_eq!((r.terminal.as_str(), r.existing), (desk_id.as_str(), true));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(starts(&web), 2, "no second agent on the desk's session");
}

/// The Terminal that runs the session is being closed when the phone's open arrives:
/// refused with the retryable `SESSION_CLOSING`, nothing started or reserved; once it has
/// gone, the resume starts the session again.
#[test]
fn resume_while_the_session_closes_is_retryable() {
    let gate = OpenGate::default();
    // The fake agents ignore SIGHUP: a close takes the whole grace.
    let w = gated_world(&gate, |c| c.kill_grace = Duration::from_secs(3));
    let web = w.home.project("web");
    let s = sid();
    claude_session(&w, &web, &s, "closing", mins(5));
    let counts = Counts::default();
    let (phone, host) = counted_phone(&w, &counts);
    let (held, release) = gate.arm();
    let t = resume_in_background(&phone, &host, &web, &s);
    held.recv_timeout(T).expect("the phone's open is held");
    let mut desk = w.desk();
    let desk_id = desk.open_session("claude", &web, Some(&s), "desk");
    w.home.wait_launches(&web, &desk_id, 1);
    desk.close(&desk_id);
    release.send(()).unwrap();
    let e = t.join().unwrap().unwrap_err();
    assert_eq!(
        e,
        FfiError::Daemon {
            message: SESSION_CLOSING.into()
        }
    );
    assert!(!e.is_indeterminate());
    assert_eq!(starts(&web), 1);
    desk.wait_terminals("the closed one gone", |l| {
        l.iter().all(|t| t.terminal.to_string() != desk_id)
    });
    phone.rec.wait("gone from the phone's list", |x| {
        ready(x)
            && x.hosts[0]
                .terminals
                .iter()
                .all(|t| t.id != desk_id || t.exit_code.is_some())
    });
    let r = resume(&phone, &host, &web, "claude", &s, "t").expect("starts again");
    assert!(!r.existing);
    assert_ne!(r.terminal, desk_id);
    w.home.wait_launches(&web, &r.terminal, 1);
    assert_eq!(counts.sent(), 1, "only the second open was answered");
}
