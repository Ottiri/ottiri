//! Restart and restore through the real binary: resume flags, PATH, crash leftovers and the
//! SIGTERM path. A fake `claude` records its argv and pid.

mod common;

use common::*;
use ottiri_protocol::msg::ClientMsg;
use std::time::Duration;
use uuid::Uuid;

fn serve(h: &TestHome, f: &Fake) -> ServeProc {
    ServeProc::start(h, &[("PATH", &f.path_env())])
}

fn client(h: &TestHome) -> (Client, Vec<ottiri_protocol::msg::TerminalInfo>) {
    let mut c = Client::connect(&h.paths().socket);
    let (_, list) = c.hello(range(1, 1));
    (c, list)
}

/// SIGKILL `serve` (a crash: no cleanup at all) and reap it.
fn crash(mut s: ServeProc) {
    unsafe { libc::kill(s.pid(), libc::SIGKILL) };
    assert!(s.wait_exit(T).is_some());
}

#[test]
fn restart_restores_with_resume_flags() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let _reaper = FakeReaper(f.pids_log.clone());
    let cwd = h.project("app");
    let sid = "11111111-2222-3333-4444-555555555555";
    let t = Uuid::new_v4();

    let s1 = serve(&h, &f);
    let (mut c, _) = client(&h);
    c.open(t, claude_spec(&cwd, Some(sid)));
    assert_eq!(f.wait_launches(1)[0], vec!["--session-id", sid]);
    f.wait_pids(1);
    make_jsonl(&h, &cwd, sid);
    drop(c);
    crash(s1);

    let _s2 = serve(&h, &f);
    let (_c, list) = client(&h);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].terminal, t);
    let launches = f.wait_launches(2);
    assert_eq!(launches[1], vec!["--resume", sid]);
}

#[test]
fn term_update_session_id_used_on_restore() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let _reaper = FakeReaper(f.pids_log.clone());
    let cwd = h.project("app");
    let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let t = Uuid::new_v4();

    let s1 = serve(&h, &f);
    let (mut c, _) = client(&h);
    c.open(t, claude_spec(&cwd, None));
    assert_eq!(f.wait_launches(1)[0], Vec::<String>::new());
    f.wait_pids(1);
    c.request(&ClientMsg::TermUpdate {
        terminal: t,
        session_id: Some(sid.into()),
        meta: None,
    })
    .unwrap();
    make_jsonl(&h, &cwd, sid);
    drop(c);
    crash(s1);

    let _s2 = serve(&h, &f);
    client(&h);
    assert_eq!(f.wait_launches(2)[1], vec!["--resume", sid]);
}

/// After a crash the HUP-ignoring agent survives; the restarted Daemon ends it before
/// relaunching, so exactly one instance runs.
#[test]
fn crash_leftovers_are_ended_before_relaunch() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let _reaper = FakeReaper(f.pids_log.clone());
    let cwd = h.project("app");
    let t = Uuid::new_v4();

    let s1 = serve(&h, &f);
    let (mut c, _) = client(&h);
    c.open(t, claude_spec(&cwd, Some("s")));
    let first = f.wait_pids(1)[0];
    drop(c);
    crash(s1);
    // The master closed, the agent ignored the hangup: it is still running.
    std::thread::sleep(Duration::from_millis(200));
    assert!(alive(first), "the fake agent should survive the crash");

    let _s2 = serve(&h, &f);
    client(&h);
    assert!(wait_dead(first, T), "leftover agent was not ended");
    let pids = f.wait_pids(2);
    assert_eq!(pids.len(), 2);
    assert_eq!(pids.iter().filter(|&&p| alive(p)).count(), 1);
    assert!(alive(pids[1]));
}

/// SIGTERM ends the Terminals (even HUP-ignoring ones) but keeps the state for a restore.
#[test]
fn sigterm_ends_terminals_and_keeps_state() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let _reaper = FakeReaper(f.pids_log.clone());
    let cwd = h.project("app");
    let t = Uuid::new_v4();

    let mut s1 = serve(&h, &f);
    let (mut c, _) = client(&h);
    c.open(t, claude_spec(&cwd, Some("s")));
    let agent = f.wait_pids(1)[0];
    unsafe { libc::kill(s1.pid(), libc::SIGTERM) };
    let st = s1
        .wait_exit(Duration::from_secs(10))
        .expect("serve exits on SIGTERM");
    assert!(st.success(), "{st}");
    c.expect_eof();
    assert!(wait_dead(agent, T));
    assert_eq!(h.state_ids(), vec![t]);
    assert!(!h.paths().socket.exists());
}

/// A leftover that forks a HUP-immune child while handling each hangup: cleanup must rescan
/// the session and end the child born during its own grace period too.
#[test]
fn crash_leftover_forking_on_hup_is_ended() {
    let h = TestHome::new();
    let kids = h.root().join("kids.log");
    let trap = format!(
        "trap 'sh -c \"trap \\\"\\\" HUP; echo \\$\\$ >> {}; exec sleep 1000\" &' HUP",
        kids.display()
    );
    let f = fake_claude_with(&h, &trap, "while :; do sleep 0.1; done");
    let _reaper = FakeReaper(f.pids_log.clone());
    let _kid_reaper = FakeReaper(kids.clone());
    let cwd = h.project("app");
    let t = Uuid::new_v4();

    let s1 = serve(&h, &f);
    let (mut c, _) = client(&h);
    c.open(t, claude_spec(&cwd, Some("s")));
    let first = f.wait_pids(1)[0];
    drop(c);
    crash(s1);
    let read_kids = || -> Vec<i32> {
        std::fs::read_to_string(&kids)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    };
    // Whatever the crash's hangup forked has had time to log itself.
    std::thread::sleep(Duration::from_millis(500));
    let before = read_kids().len();

    let _s2 = serve(&h, &f);
    client(&h);
    assert!(wait_dead(first, T), "leftover agent was not ended");
    let pids = f.wait_pids(2);
    // Cleanup's own SIGHUP made the leftover fork a child after the first session scan.
    let spawned = read_kids();
    eprintln!(
        "children: {before} after the crash, {} in total",
        spawned.len()
    );
    assert!(
        spawned.len() > before,
        "no child was forked during cleanup: {spawned:?}"
    );
    for k in spawned {
        assert!(!alive(k), "child {k} forked during cleanup survived");
    }
    assert!(alive(pids[1]), "the relaunched agent is not running");
}

/// Real binary restore repairs only the reserved field, keeping the UUID, automatic title,
/// other metadata and Terminal, including records from before custom names existed.
#[test]
fn custom_title_restore_and_clear_keep_uuid_and_current_automatic_title() {
    use ottiri_core::terminal::state::{load, save_atomic};
    use serde_json::json;
    let h = TestHome::new();
    let t = Uuid::new_v4();
    let s = ServeProc::start(&h, &[]);
    let (mut c, _) = client(&h);
    c.open(t, sh_spec(&h.project("app")));
    c.request(&ClientMsg::TermUpdate {
        terminal: t,
        session_id: None,
        meta: Some(
            json!({"customTitle":"Review", "title":"latest", "other":42})
                .as_object()
                .unwrap()
                .clone(),
        ),
    })
    .unwrap();
    drop(c);
    drop(s);
    let s = ServeProc::start(&h, &[]);
    let (mut c, list) = client(&h);
    assert_eq!(list[0].terminal, t);
    assert_eq!(list[0].meta["customTitle"], "Review");
    assert_eq!(list[0].meta["title"], "latest");
    c.request(&ClientMsg::TermUpdate {
        terminal: t,
        session_id: None,
        meta: Some(json!({"customTitle":null}).as_object().unwrap().clone()),
    })
    .unwrap();
    drop(c);
    drop(s);
    // Clear and old-record absence both restore without reintroducing an override.
    let s = ServeProc::start(&h, &[]);
    let (c, list) = client(&h);
    assert_eq!(list[0].terminal, t);
    assert!(!list[0].meta.contains_key("customTitle"));
    assert_eq!(list[0].meta["title"], "latest");
    drop(c);
    drop(s);
    for (value, expected) in [
        (json!("  normalized  "), Some("normalized")),
        (json!("bad\n"), None),
        (json!(null), None),
        (json!(7), None),
    ] {
        let mut saved = load(&h.paths().state).unwrap().terminals;
        saved[0].meta.insert("customTitle".into(), value);
        save_atomic(&h.paths().state, &saved).unwrap();
        let s = ServeProc::start(&h, &[]);
        let (c, list) = client(&h);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].terminal, t);
        assert_eq!(
            list[0].meta.get("customTitle").and_then(|v| v.as_str()),
            expected
        );
        assert_eq!(list[0].meta["title"], "latest");
        assert_eq!(list[0].meta["other"], 42);
        drop(c);
        drop(s);
        assert_eq!(
            h.state_json()["terminals"][0]["meta"]
                .get("customTitle")
                .and_then(|v| v.as_str()),
            expected
        );
    }
}

/// Open a shell in `cwd` with a job in the background, as job control starts it: in a process
/// group of its own. Answers the job's pid.
fn shell_with_job(c: &mut Client, t: Uuid, cwd: &std::path::Path, job: &str) -> i32 {
    let mut spec = sh_spec(cwd);
    spec.shell_command = Some("bash".into());
    c.open(t, spec);
    c.attach(t);
    c.input(t, &format!("{job} & echo $! > job.part; mv job.part job\n"));
    let file = cwd.join("job");
    let until = std::time::Instant::now() + T;
    while !file.exists() {
        assert!(std::time::Instant::now() < until, "the job did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let job = std::fs::read_to_string(file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(job));
    job
}

/// A command that sleeps. A Mac shows nobody the environment of its own programs, so that a
/// `sleep` whose shell is gone cannot be told from a stranger's.
fn nap() -> String {
    if cfg!(target_os = "macos") {
        let me = std::env::current_exe().unwrap();
        format!("env NAP=1 '{}' --exact the_nap", me.display())
    } else {
        "sleep 5000".into()
    }
}

#[test]
fn the_nap() {
    if std::env::var_os("NAP").is_some() {
        std::thread::sleep(Duration::from_secs(5000));
    }
}

/// A background job ends with its Host, also one that ignores the hangup, and the shell
/// comes back.
#[test]
fn a_background_job_ends_with_the_host_and_its_shell_returns() {
    for job in [
        "sleep 5000",
        "nohup sleep 5000 >/dev/null 2>&1",
        // Nothing in it names the Terminal.
        "env -i nohup sleep 5000 >/dev/null 2>&1",
    ] {
        let h = TestHome::new();
        let f = fake_claude(&h);
        let t = Uuid::new_v4();
        let mut s1 = serve(&h, &f);
        let (mut c, _) = client(&h);
        let job = shell_with_job(&mut c, t, &h.project("app"), job);
        unsafe { libc::kill(s1.pid(), libc::SIGTERM) };
        assert!(s1.wait_exit(Duration::from_secs(15)).unwrap().success());
        assert!(!alive(job), "the job outlived its Host");
        drop(c);

        let _s2 = serve(&h, &f);
        let (_c, list) = client(&h);
        assert_eq!((list[0].terminal, list[0].exit_code), (t, None));
        assert!(list[0].pid.is_some());
    }
}

/// After a crash the shell is gone and its job is not. The job names its Terminal, so it is
/// ended before the shell starts again.
#[test]
fn a_background_job_that_survived_a_crash_is_ended() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let t = Uuid::new_v4();
    let s1 = serve(&h, &f);
    let (mut c, list) = client(&h);
    assert!(list.is_empty());
    let job = shell_with_job(
        &mut c,
        t,
        &h.project("app"),
        &format!("nohup {} >/dev/null 2>&1", nap()),
    );
    let shell = h.state_json()["terminals"][0]["leader"]["pid"]
        .as_i64()
        .unwrap() as i32;
    drop(c);
    crash(s1);
    unsafe { libc::kill(shell, libc::SIGKILL) };
    assert!(wait_dead(shell, T));
    assert!(alive(job));

    let _s2 = serve(&h, &f);
    let (_c, list) = client(&h);
    assert!(!alive(job), "the job survived the restart");
    assert_eq!((list[0].terminal, list[0].exit_code), (t, None));
}

/// A program that ended by itself stays ended, with its exit code, through two restarts.
#[test]
fn an_ended_session_stays_ended() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let (t, running) = (Uuid::new_v4(), Uuid::new_v4());
    let cwd = h.project("app");
    let mut s = serve(&h, &f);
    let (mut c, _) = client(&h);
    c.open(t, sh_spec(&cwd));
    c.open(running, sh_spec(&cwd));
    c.attach(t);
    c.input(t, "exit 7\n");
    let entry = |h: &TestHome| {
        let all = h.state_json()["terminals"].as_array().unwrap().clone();
        all.into_iter()
            .find(|e| e["terminal"] == t.to_string())
            .unwrap()
    };
    let until = std::time::Instant::now() + T;
    while entry(&h).get("ended").is_none() {
        assert!(std::time::Instant::now() < until, "the end was not saved");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(c);
    for _ in 0..2 {
        unsafe { libc::kill(s.pid(), libc::SIGTERM) };
        assert!(s.wait_exit(Duration::from_secs(15)).unwrap().success());
        s = serve(&h, &f);
        let (_c, list) = client(&h);
        let of = |id| list.iter().find(|i| i.terminal == id).unwrap();
        assert_eq!((of(t).exit_code, of(t).pid), (Some(7), None));
        assert_eq!(of(running).exit_code, None);
    }
}

/// A computer that shuts down ends the programs a moment before the Host: they come back.
#[test]
fn a_session_that_ended_together_with_the_host_returns() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let t = Uuid::new_v4();
    let mut s1 = serve(&h, &f);
    let (mut c, _) = client(&h);
    let pid = ok_pid(&c.open(t, sh_spec(&h.project("app"))));
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert!(wait_dead(pid, T));
    unsafe { libc::kill(s1.pid(), libc::SIGTERM) };
    assert!(s1.wait_exit(Duration::from_secs(15)).unwrap().success());
    drop(c);
    let _s2 = serve(&h, &f);
    let (_c, list) = client(&h);
    assert_eq!((list[0].terminal, list[0].exit_code), (t, None));
}

/// The shell was left with `exit` and its job went on: the job still ends with the Host.
#[test]
fn a_job_of_an_ended_shell_ends_with_the_host() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let t = Uuid::new_v4();
    let mut s = serve(&h, &f);
    let (mut c, _) = client(&h);
    let job = format!("nohup {} >/dev/null 2>&1", nap());
    let job = shell_with_job(&mut c, t, &h.project("app"), &job);
    c.input(t, "exit\n");
    c.terminals_where(|l| l.iter().any(|i| i.exit_code.is_some()));
    assert!(alive(job));
    unsafe { libc::kill(s.pid(), libc::SIGTERM) };
    assert!(s.wait_exit(Duration::from_secs(15)).unwrap().success());
    assert!(!alive(job), "the job outlived its Host");
}

/// Two records name one agent session. The one that did not start stays ended, also after
/// the other one ended.
#[test]
fn a_duplicate_does_not_start_after_the_other_ended() {
    let h = TestHome::new();
    let f = fake_claude(&h);
    let _reaper = FakeReaper(f.pids_log.clone());
    let cwd = h.project("app");
    let record = |at: u64| ottiri_core::terminal::state::PersistedTerminal {
        rights: Default::default(),
        terminal: Uuid::new_v4(),
        spec: claude_spec(&cwd, Some("s")),
        meta: Default::default(),
        cols: 80,
        rows: 24,
        created_at_ms: at,
        leader: None,
        prompt_id_floor: None,
        closing: false,
        unheard: false,
        ended: None,
    };
    let (old, new) = (record(1), record(2));
    // A Host takes over the state of a profile only when it ran there before.
    let mut s = serve(&h, &f);
    drop(client(&h));
    unsafe { libc::kill(s.pid(), libc::SIGTERM) };
    assert!(s.wait_exit(Duration::from_secs(15)).unwrap().success());
    ottiri_core::terminal::state::save_atomic(&h.paths().state, &[old, new]).unwrap();
    let mut s = serve(&h, &f);
    let (c, list) = client(&h);
    assert_eq!(list.len(), 2, "{list:?}");
    let pid = f.wait_pids(1)[0];
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let until = std::time::Instant::now() + T;
    while h.state_json()["terminals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e.get("ended").is_none())
    {
        assert!(std::time::Instant::now() < until, "the end was not saved");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(c);
    unsafe { libc::kill(s.pid(), libc::SIGTERM) };
    assert!(s.wait_exit(Duration::from_secs(15)).unwrap().success());
    let _s = serve(&h, &f);
    let (_c, list) = client(&h);
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|i| i.exit_code.is_some()), "{list:?}");
    assert_eq!(f.wait_pids(1).len(), 1);
}
