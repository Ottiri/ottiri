//! Startup Parameters: the entries reach the agent's argv after the
//! arguments Ottiri sets, are stored per agent session, survive restarts, follow a
//! Relaunch, and a refusal names the entry. The fake agents log their argv; a file in the
//! working directory makes them exit on a word ([`exit_on`]).

mod common;

use ottiri_core::launch::LaunchSpec;
use ottiri_core::terminal::replay::RESET;
use ottiri_core::terminal::state::{save_atomic_with, PersistedTerminal};
use ottiri_host::server::{Config, ServerHandle};
use ottiri_protocol::msg::{ClientMsg, ServerMsg, TerminalInfo};
use ottiri_protocol::startup_params::{Refusal, RefusalCode};
use port::*;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

const SID: &str = "11111111-2222-3333-4444-555555555555";
const SID_B: &str = "bbbbbbbb-2222-3333-4444-555555555555";
const SKIP: &str = "--dangerously-skip-permissions";

/// The Unix harness (`common`) under the names both platforms use.
mod port {
    use super::common;
    pub use common::{
        claude_spec, find, make_jsonl, open_msg, start, Client, Fake, FakeReaper, TestHome, T,
    };
    use ottiri_core::launch::LaunchSpec;
    use ottiri_host::server::{Role, ServerHandle};
    use ottiri_protocol::msg::{ClientMsg, TerminalInfo};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// A Desktop connection after its hello, and the Terminals listed to it.
    pub fn connect(h: &TestHome) -> (Client, Vec<TerminalInfo>) {
        let mut c = Client::connect(&h.paths().socket);
        let (_, list) = c.hello(common::range(1, 1));
        (c, list)
    }

    /// A Mobile connection served in this process, after its hello.
    pub fn mobile(srv: &ServerHandle) -> Client {
        Client::in_process(srv, Role::Mobile)
    }

    /// Send `msg` as a request without waiting for its answer; its request id.
    pub fn send_req(c: &mut Client, msg: &ClientMsg) -> u64 {
        let id = c.request_id();
        c.send(msg, Some(id));
        id
    }

    pub fn alive(pid: u32) -> bool {
        common::alive(pid as i32)
    }

    /// End `pid` at once, as a crash would.
    pub fn kill(pid: u32) {
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }

    /// The pid of the first fake agent `fake` logged: the process that ignores the hangup
    /// (here also the Terminal's own process).
    pub fn first_agent_pid(fake: &Fake) -> u32 {
        fake.pids()[0] as u32
    }

    /// The fakes started in `cwd` exit at once when their argv holds `word`.
    pub fn exit_on(cwd: &Path, word: &str) {
        fs::write(
            cwd.join("agent.sh"),
            format!("case \" $* \" in *\" {word} \"*) exit 2;; esac\n"),
        )
        .unwrap();
    }

    /// Undo [`exit_on`].
    pub fn exit_on_nothing(cwd: &Path) {
        fs::remove_file(cwd.join("agent.sh")).unwrap();
    }

    /// A raw Terminal whose program exits at once with code 3.
    pub fn quits_spec(h: &TestHome, cwd: &Path) -> LaunchSpec {
        common::raw_spec(cwd, &h.script("quits", "exit 3"))
    }

    /// While it lives the Daemon cannot save its state file: the state directory is
    /// read-only, so the temporary file next to it cannot be created.
    pub struct SavesBlocked(PathBuf);

    pub fn block_saves(h: &TestHome) -> SavesBlocked {
        let dir = h.paths().state.parent().unwrap().to_path_buf();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        SavesBlocked(dir)
    }

    impl Drop for SavesBlocked {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
}

struct Env {
    c: Client,
    srv: ServerHandle,
    cwd: PathBuf,
    fake: Fake,
    _reaper: FakeReaper,
    h: TestHome,
}

fn env(tweak: impl FnOnce(&mut Config)) -> Env {
    env_in(TestHome::new(), tweak)
}

fn env_in(h: TestHome, tweak: impl FnOnce(&mut Config)) -> Env {
    let cwd = h.project("app");
    let fake = Fake::in_dir(&cwd);
    let srv = start(&h, tweak);
    let (c, _) = connect(&h);
    Env {
        c,
        srv,
        _reaper: FakeReaper(fake.pids_log.clone()),
        fake,
        cwd,
        h,
    }
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn with(spec: LaunchSpec, skip: bool, params: &[&str]) -> LaunchSpec {
    LaunchSpec {
        skip_permissions: skip.then_some(true),
        startup_parameters: (!params.is_empty()).then(|| strings(params)),
        ..spec
    }
}

fn relaunch_msg(t: Uuid, skip: Option<bool>, params: Option<&[&str]>) -> ClientMsg {
    ClientMsg::TermRelaunch {
        terminal: t,
        skip_permissions: skip,
        startup_parameters: params.map(strings),
    }
}

impl Env {
    fn claude(&self, sid: Option<&str>) -> LaunchSpec {
        claude_spec(&self.cwd, sid)
    }

    fn agent(&self, agent: &str, sid: Option<&str>) -> LaunchSpec {
        LaunchSpec {
            agent: Some(agent.into()),
            ..claude_spec(&self.cwd, sid)
        }
    }

    /// Open `spec` and wait for its launch; returns the Terminal and its argv.
    fn open(&mut self, spec: LaunchSpec) -> (Uuid, Vec<String>) {
        let n = self.fake.pids().len();
        let t = Uuid::new_v4();
        let r = self.c.request(&open_msg(t, spec)).expect("open");
        assert!(r["pid"].is_number(), "{r}");
        self.fake.wait_pids(n + 1);
        (t, self.fake.wait_launches(n + 1)[n].clone())
    }

    fn relaunch(&mut self, t: Uuid, skip: Option<bool>, params: Option<&[&str]>) -> Value {
        let n = self.fake.pids().len();
        let r = self
            .c
            .request(&relaunch_msg(t, skip, params))
            .expect("relaunch");
        if r["relaunched"] == json!(true) {
            self.fake.wait_pids(n + 1);
        }
        r
    }

    fn last_argv(&self) -> Vec<String> {
        self.fake.launches().last().cloned().expect("a launch")
    }

    /// The pid the Daemon reports for `t` (the fake agent's own pid is
    /// `first_agent_pid`).
    fn pid(&self, t: Uuid) -> u32 {
        self.info(t).pid.expect("a running Terminal")
    }

    fn info(&self, t: Uuid) -> TerminalInfo {
        let list = connect(&self.h).1;
        list.into_iter().find(|i| i.terminal == t).expect("listed")
    }

    fn settings(&self) -> Vec<Value> {
        self.h.state_json()["sessionSettings"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn stored(&self, sid: &str) -> Option<Value> {
        self.settings().into_iter().find(|e| e["sessionId"] == sid)
    }

    fn close(&mut self, t: Uuid) {
        self.c
            .request(&ClientMsg::TermClose { terminal: t })
            .unwrap();
        self.c
            .terminals_where(|l| !l.iter().any(|i| i.terminal == t));
    }

    /// Stop gracefully, start again with `tweak`, wait for `restored` launches.
    fn restart(&mut self, restored: usize, tweak: impl FnOnce(&mut Config)) {
        let n = self.fake.pids().len();
        self.srv.stopper().shutdown();
        assert!(self.srv.wait_timeout(T).is_some());
        self.srv = start(&self.h, tweak);
        self.fake.wait_pids(n + restored);
        self.c = connect(&self.h).0;
    }

    /// The fakes in this Project exit at once when their argv holds `word`.
    fn exit_on(&self, word: &str) {
        exit_on(&self.cwd, word);
    }
}

fn res_pid(v: &Value) -> u32 {
    v["pid"].as_u64().expect("pid") as u32
}

fn refusal(e: &str) -> Refusal {
    Refusal::parse(e).unwrap_or_else(|| panic!("not a refusal: {e}"))
}

#[test]
fn open_puts_words_after_ottiri_args() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, argv) = e.open(with(
        e.claude(Some(SID)),
        true,
        &["--model opus", "--append-system-prompt 'be brief'"],
    ));
    assert_eq!(
        argv,
        [
            SKIP,
            "--resume",
            SID,
            "--model",
            "opus",
            "--append-system-prompt",
            "be brief"
        ]
    );
    // The hook arguments come before the words (raw argv).
    let raw = e.fake.raw_launches()[0].clone();
    let settings = raw.iter().position(|a| a == "--settings").expect("hooks");
    let model = raw.iter().position(|a| a == "--model").unwrap();
    assert!(settings < model, "{raw:?}");
    let info = e.info(t);
    assert_eq!(
        info.spec.startup_parameters,
        Some(strings(&[
            "--model opus",
            "--append-system-prompt 'be brief'"
        ]))
    );
    let state = e.h.state_json();
    assert_eq!(
        state["terminals"][0]["spec"]["startupParameters"],
        json!(["--model opus", "--append-system-prompt 'be brief'"])
    );
    let entry = e.stored(SID).expect("an entry");
    assert_eq!(entry["agent"], "claude");
    assert_eq!(entry["skipPermissions"], json!(true));
}

#[test]
fn open_refuses_managed_parameter_naming_entry() {
    let mut e = env(|_| {});
    for (entry, code) in [
        ("--resume x", RefusalCode::Managed),
        (
            "--dangerously-skip-permissions",
            RefusalCode::SkipPermissions,
        ),
        ("--worktree", RefusalCode::MovesSession),
        ("hello", RefusalCode::NotOption),
        ("--model 'opus", RefusalCode::CannotSplit),
        ("--model x -- y", RefusalCode::BareSeparator),
    ] {
        let err =
            e.c.request(&open_msg(
                Uuid::new_v4(),
                with(e.claude(Some(SID)), false, &["--model opus", entry]),
            ))
            .unwrap_err();
        let r = refusal(&err);
        assert_eq!((r.code, r.entry.as_str()), (code, entry), "{err}");
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(e.fake.launches().is_empty());
    assert!(e.info_list().is_empty());
    assert!(e.h.state_ids().is_empty());
}

impl Env {
    fn info_list(&self) -> Vec<TerminalInfo> {
        connect(&self.h).1
    }
}

/// A credential is refused and never echoed, stored or listed.
#[test]
fn secret_is_refused_without_echo() {
    let mut e = env(|_| {});
    let err =
        e.c.request(&open_msg(
            Uuid::new_v4(),
            with(e.agent("pi", Some(SID)), false, &["--api-key sk-live-123"]),
        ))
        .unwrap_err();
    let r = refusal(&err);
    assert_eq!(r.code, RefusalCode::Secret);
    assert_eq!(r.entry, "--api-key …");
    assert!(!err.contains("sk-live"), "{err}");
    let state = fs::read_to_string(e.h.paths().state).unwrap_or_default();
    assert!(!state.contains("sk-live"));
}

#[test]
fn a_raw_shell_takes_no_parameters() {
    let mut e = env(|_| {});
    let raw = with(common::sh_spec(&e.cwd), false, &["--model opus"]);
    let err = e.c.request(&open_msg(Uuid::new_v4(), raw)).unwrap_err();
    assert_eq!(refusal(&err).code, RefusalCode::Shell);
}

#[test]
fn relaunch_replaces_parameters() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    let r = e.relaunch(t, Some(true), Some(&["--effort high"]));
    assert_eq!(r["relaunched"], json!(true));
    assert_eq!(e.last_argv(), [SKIP, "--resume", SID, "--effort", "high"]);
    let info = e.info(t);
    assert_eq!(
        info.spec.startup_parameters,
        Some(strings(&["--effort high"]))
    );
    assert_eq!(info.spec.skip_permissions, Some(true));
    let entry = e.stored(SID).unwrap();
    assert_eq!(entry["startupParameters"], json!(["--effort high"]));
    assert_eq!(entry["skipPermissions"], json!(true));
}

/// M-2: a skip-permissions change alone keeps the parameters.
#[test]
fn relaunch_without_field_keeps_parameters() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    e.relaunch(t, Some(true), None);
    assert_eq!(e.last_argv(), [SKIP, "--resume", SID, "--model", "opus"]);
    e.relaunch(t, Some(false), None);
    assert_eq!(e.last_argv(), ["--resume", SID, "--model", "opus"]);
}

#[test]
fn relaunch_empty_list_clears_and_removes_entry() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    assert!(e.stored(SID).is_some());
    e.relaunch(t, None, Some(&[]));
    assert_eq!(e.last_argv(), ["--resume", SID]);
    assert_eq!(e.info(t).spec.startup_parameters, None);
    let left = e.stored(SID).unwrap_or_default();
    assert!(left.get("startupParameters").is_none(), "{left}");
    assert!(e.h.state_json()["terminals"][0]["spec"]
        .get("startupParameters")
        .is_none());
}

/// P-9: an agent without a skip-permissions flag is relaunched when only parameters change.
#[test]
fn relaunch_parameters_only_for_pi() {
    let mut e = env(|_| {});
    let (t, argv) = e.open(e.agent("pi", Some(SID)));
    assert_eq!(argv[..2], ["--session-id", SID]);
    e.relaunch(t, None, Some(&["--thinking high"]));
    let argv = e.last_argv();
    assert!(
        argv.ends_with(&strings(&["--thinking", "high"])),
        "{argv:?}"
    );
    assert_eq!(argv[..2], ["--session-id", SID]);
    let err =
        e.c.request(&relaunch_msg(t, Some(true), Some(&["--thinking low"])))
            .unwrap_err();
    assert_eq!(err, "pi has no flag to skip permission prompts");
    let err = e.c.request(&relaunch_msg(t, Some(true), None)).unwrap_err();
    assert_eq!(err, "pi has no flag to skip permission prompts");
}

#[test]
fn relaunch_same_settings_is_noop() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), true, &["--model opus"]));
    let pid = e.info(t).pid;
    let r = e.relaunch(t, Some(true), Some(&[" --model opus "]));
    assert_eq!(r["relaunched"], json!(false));
    assert_eq!(r["pid"], json!(pid));
    let r = e.relaunch(t, None, Some(&["--model opus"]));
    assert_eq!(r["relaunched"], json!(false));
    assert_eq!(e.fake.launches().len(), 1);
}

/// A request with neither setting is refused.
#[test]
fn relaunch_with_neither_field_refused() {
    let mut e = env(|_| {});
    let (t, _) = e.open(e.claude(Some(SID)));
    let err = e.c.request(&relaunch_msg(t, None, None)).unwrap_err();
    assert_eq!(
        err,
        "term.relaunch needs skipPermissions or startupParameters"
    );
    assert_eq!(e.fake.launches().len(), 1);
}

#[test]
fn relaunch_refused_parameter_leaves_process() {
    let mut e = env(|_| {});
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    let (pid, agent) = (e.pid(t), first_agent_pid(&e.fake));
    let err =
        e.c.request(&relaunch_msg(
            t,
            None,
            Some(&["--model opus", "--session-id x"]),
        ))
        .unwrap_err();
    let r = refusal(&err);
    assert_eq!(
        (r.code, r.entry.as_str()),
        (RefusalCode::Managed, "--session-id x")
    );
    // Two witnesses: the process the Daemon reports and the one the fake logged itself.
    assert!(alive(pid) && alive(agent));
    assert_eq!(e.fake.launches().len(), 1);
    assert_eq!(
        e.info(t).spec.startup_parameters,
        Some(strings(&["--model opus"]))
    );
}

/// A restart in the middle of a Relaunch restores what the user asked for.
#[test]
fn relaunch_interrupted_restores_with_parameters() {
    use ottiri_host::server::{TestHook, TestPoint};
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    let (reached_tx, reached) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    let (reached_tx, release_rx) = (Mutex::new(reached_tx), Mutex::new(release_rx));
    let hook = TestHook(Arc::new(move |_, p| {
        if p == TestPoint::Signalled {
            let _ = reached_tx.lock().unwrap().send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
        }
        false
    }));
    let mut e = env(|c| c.test_hook = Some(hook));
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(e.claude(Some(SID)));
    send_req(&mut e.c, &relaunch_msg(t, None, Some(&["--model opus"])));
    reached.recv_timeout(T).unwrap();
    assert_eq!(
        e.h.state_json()["terminals"][0]["spec"]["startupParameters"],
        json!(["--model opus"])
    );
    let n = e.fake.pids().len();
    e.srv.stopper().shutdown();
    let _ = release.send(());
    assert!(e.srv.wait_timeout(T).is_some());
    // The session's settings were saved in the same snapshot as the pending spec.
    let entry = e
        .stored(SID)
        .expect("the pending settings are stored with the record");
    assert_eq!(entry["startupParameters"], json!(["--model opus"]));
    e.srv = start(&e.h, |_| {});
    e.fake.wait_pids(n + 1);
    assert_eq!(e.last_argv(), ["--resume", SID, "--model", "opus"]);
    // Closed and opened again, the session has the settings the restored
    // Terminal ran with.
    e.c = connect(&e.h).0;
    e.close(t);
    let (_, argv) = e.open(e.claude(Some(SID)));
    assert_eq!(argv, ["--resume", SID, "--model", "opus"]);
}

/// P-8: a session with stored settings starts with them, whatever the request carries.
#[test]
fn reopen_closed_session_uses_stored_settings() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), true, &["--model opus"]));
    e.close(t);
    let (t2, argv) = e.open(with(e.claude(Some(SID)), false, &["--effort low"]));
    assert_eq!(argv, [SKIP, "--resume", SID, "--model", "opus"]);
    let info = e.info(t2);
    assert_eq!(
        info.spec.startup_parameters,
        Some(strings(&["--model opus"]))
    );
    assert_eq!(info.spec.skip_permissions, Some(true));
}

/// The effective spec is checked: a request whose own parameters would be refused
/// opens a session with stored settings, which replace them.
#[test]
fn open_checks_the_effective_spec() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    e.close(t);
    let (_, argv) = e.open(with(e.claude(Some(SID)), false, &["--resume other"]));
    assert_eq!(argv, ["--resume", SID, "--model", "opus"]);
}

/// P-8: a new chat starts with what the request carries.
#[test]
fn new_chat_uses_request_settings() {
    let mut e = env(|_| {});
    let (_, argv) = e.open(with(e.claude(Some(SID_B)), false, &["--effort low"]));
    assert_eq!(argv, ["--session-id", SID_B, "--effort", "low"]);
    let (_, argv) = e.open(with(e.agent("codex", None), false, &["-m o3"]));
    assert_eq!(argv, ["-m", "o3"]);
}

#[test]
fn stored_settings_survive_restart() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    e.restart(1, |_| {});
    assert_eq!(e.last_argv(), ["--resume", SID, "--model", "opus"]);
    e.close(t);
    let (_, argv) = e.open(e.claude(Some(SID)));
    assert_eq!(argv, ["--resume", SID, "--model", "opus"]);
}

#[test]
fn settings_bound_evicts_oldest() {
    let mut e = env(|c| c.session_settings_max = 2);
    let mut ts = vec![];
    for (i, sid) in [SID, SID_B, "cccccccc-2222-3333-4444-555555555555"]
        .iter()
        .enumerate()
    {
        let (t, _) = e.open(with(e.claude(Some(sid)), false, &[&format!("--p{i}")]));
        ts.push(t);
    }
    let sids: Vec<String> = e
        .settings()
        .iter()
        .map(|s| s["sessionId"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(sids, [SID_B, "cccccccc-2222-3333-4444-555555555555"]);
}

/// P-7 through a Desktop's `term.update`: the new session gets the Terminal's settings, an
/// older entry of another session stays.
#[test]
fn term_update_link_stores_settings_for_new_session() {
    let mut e = env(|_| {});
    let (other, _) = e.open(with(e.claude(Some(SID_B)), true, &[]));
    let (t, _) = e.open(with(e.agent("codex", None), false, &["-m o3"]));
    e.c.request(&ClientMsg::TermUpdate {
        terminal: t,
        session_id: Some(SID.into()),
        meta: None,
    })
    .unwrap();
    let entry = e.stored(SID).expect("the linked session's entry");
    assert_eq!(entry["agent"], "codex");
    assert_eq!(entry["startupParameters"], json!(["-m o3"]));
    assert!(e.stored(SID_B).is_some());
    let _ = other;
}

/// A parameter that makes the agent exit at once ends the Terminal; a Relaunch of
/// the ended Terminal starts it again with other parameters, and every connection that
/// still shows it, attached before or after the exit, gets the new process's output.
#[test]
fn ended_terminal_relaunch_restarts_and_reattaches() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    e.exit_on("--bogus");
    let t = Uuid::new_v4();
    e.c.request(&open_msg(t, with(e.claude(Some(SID)), false, &["--bogus"])))
        .unwrap();
    e.c.attach(t);
    e.c.expect_msg(
        "term.exit",
        |m| matches!(m, ServerMsg::TermExit { terminal, .. } if *terminal == t),
    );
    // A second Desktop attaches after the exit.
    let mut late = connect(&e.h).0;
    late.attach(t);
    late.expect_msg(
        "term.exit",
        |m| matches!(m, ServerMsg::TermExit { terminal, .. } if *terminal == t),
    );
    // And a Mobile.
    let mut mob = mobile(&e.srv);
    mob.attach(t);
    mob.expect_msg(
        "term.exit",
        |m| matches!(m, ServerMsg::TermExit { terminal, .. } if *terminal == t),
    );
    assert!(e.info(t).exit_code.is_some());
    let n = e.fake.pids().len();
    let r =
        e.c.request(&relaunch_msg(t, None, Some(&["--model opus"])))
            .unwrap();
    assert_eq!(r["relaunched"], json!(true));
    let pid = res_pid(&r);
    e.fake.wait_pids(n + 1);
    assert_eq!(e.last_argv(), ["--resume", SID, "--model", "opus"]);
    for c in [&mut e.c, &mut late, &mut mob] {
        let got = c.output_until(t, &format!("pid {pid} "));
        assert!(find(&got, RESET).is_some(), "a reset before the new output");
    }
    let info = e.info(t);
    assert_eq!(info.exit_code, None);
    assert_eq!(info.pid, Some(pid));
    // The same settings start an ended Terminal again (no no-op for an ended one).
    e.exit_on("--effort");
    let r =
        e.c.request(&relaunch_msg(t, None, Some(&["--effort high"])))
            .unwrap();
    assert_eq!(r["relaunched"], json!(true));
    // Wait on the list, not on a `term.exit`: the first exit may have reached this client
    // twice (broadcast, and again on its attach), so a stale one could match.
    let second = res_pid(&r);
    e.c.terminals_where(|l| {
        l.iter()
            .any(|i| i.terminal == t && i.pid == Some(second) && i.exit_code.is_some())
    });
    exit_on_nothing(&e.cwd);
    let r =
        e.c.request(&relaunch_msg(t, None, Some(&["--effort high"])))
            .unwrap();
    assert_eq!(r["relaunched"], json!(true));
    assert_eq!(e.info(t).exit_code, None);
}

/// An ended Terminal is not relaunched while another Terminal runs its session.
#[test]
fn ended_terminal_relaunch_refused_while_session_runs() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(e.claude(Some(SID)));
    // Point it at another session, end it, then open the session elsewhere.
    e.c.request(&ClientMsg::TermUpdate {
        terminal: t,
        session_id: Some(SID_B.into()),
        meta: None,
    })
    .unwrap();
    kill(e.pid(t));
    e.c.terminals_where(|l| l.iter().any(|i| i.terminal == t && i.exit_code.is_some()));
    let (_, _) = e.open(e.claude(Some(SID_B)));
    let n = e.fake.launches().len();
    let err = e.c.request(&relaunch_msg(t, Some(true), None)).unwrap_err();
    assert_eq!(err, ottiri_protocol::msg::SESSION_OPEN);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(e.fake.launches().len(), n);
}

/// A Relaunch whose last save failed says so; the replacement runs. (The intent was
/// saved; the state directory fails only from the signal on.)
#[test]
fn relaunch_save_failure_is_reported() {
    let (reached, release, hook) = gate_hook(ottiri_host::server::TestPoint::Signalled);
    let mut e = env(|c| c.test_hook = Some(hook));
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(e.claude(Some(SID)));
    let n = e.fake.pids().len();
    let id = send_req(&mut e.c, &relaunch_msg(t, None, Some(&["--model opus"])));
    reached.recv_timeout(T).unwrap();
    let blocked = block_saves(&e.h);
    release.send(()).unwrap();
    let m = e.c.expect_msg(
        "the relaunch reply",
        |m| matches!(m, ServerMsg::Res(r) if r.id == id),
    );
    drop(blocked);
    let err = format!("{m:?}");
    assert!(err.contains("relaunched (pid "), "{err}");
    e.fake.wait_pids(n + 1);
    assert_eq!(e.last_argv(), ["--resume", SID, "--model", "opus"]);
}

/// Closing an ended Terminal whose record cannot be removed from the state file is
/// refused, and the Terminal stays listed.
#[test]
fn close_of_ended_terminal_refused_when_not_saved() {
    let mut e = env(|_| {});
    let t = Uuid::new_v4();
    e.c.request(&open_msg(t, quits_spec(&e.h, &e.cwd)))
        .expect("open");
    e.c.terminals_where(|l| l.iter().any(|i| i.terminal == t && i.exit_code.is_some()));
    let blocked = block_saves(&e.h);
    let r = e.c.request(&ClientMsg::TermClose { terminal: t });
    drop(blocked);
    assert!(r.is_err(), "{r:?}");
    assert!(e.info_list().iter().any(|i| i.terminal == t));
    e.close(t);
    assert!(e.info_list().is_empty());
}

/// A first message follows the parameters, behind `--`.
#[test]
fn first_message_follows_parameters() {
    let mut e = env(|_| {});
    let t = Uuid::new_v4();
    let mut msg = open_msg(t, with(e.claude(Some(SID_B)), false, &["--model opus"]));
    if let ClientMsg::TermOpen { spec } = &mut msg {
        spec.first_message = Some("hi there".into());
    }
    e.c.request(&msg).unwrap();
    assert_eq!(
        e.fake.wait_launches(1)[0],
        ["--session-id", SID_B, "--model", "opus", "--", "hi there"]
    );
}

/// Once the registry is frozen (a stop is under way) a Close of a live
/// Terminal is refused, never acknowledged and then undone by the restore.
#[test]
fn close_refused_while_frozen() {
    let mut e = env(|c| c.kill_grace = Duration::from_secs(3));
    let (t, _) = e.open(e.claude(Some(SID)));
    let stopper = e.srv.stopper();
    let stop = std::thread::spawn(move || stopper.shutdown());
    // Frozen once a record update is refused as such.
    let deadline = std::time::Instant::now() + T;
    loop {
        let r = e.c.request(&ClientMsg::TermUpdate {
            terminal: t,
            session_id: None,
            meta: Some(serde_json::from_value(json!({"title": "x"})).unwrap()),
        });
        if matches!(&r, Err(err) if err.contains("shutting down")) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "never frozen: {r:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let r = e.c.request(&ClientMsg::TermClose { terminal: t });
    assert_eq!(r, Err("ottirid is upgrading or shutting down".to_string()));
    stop.join().unwrap();
    assert!(e.srv.wait_timeout(T).is_some());
    // The record is kept as it was: a restart starts it again (the Close was refused).
    let st = e.h.state_json();
    assert_eq!(st["terminals"][0]["terminal"], json!(t));
    assert!(st["terminals"][0].get("closing").is_none(), "{st}");
}

/// A Close accepted is in the state file before it is acknowledged; a
/// restart before the process has ended ends it and does not start the Terminal again.
#[test]
fn accepted_close_survives_a_restart() {
    let mut e = env(|c| c.kill_grace = Duration::from_secs(3));
    let (t, _) = e.open(e.claude(Some(SID)));
    let pid = first_agent_pid(&e.fake);
    e.c.request(&ClientMsg::TermClose { terminal: t }).unwrap();
    // The fake ignores the hangup: it still runs, and the state file names the intent.
    assert!(alive(pid));
    let st = e.h.state_json();
    assert_eq!(st["terminals"][0]["closing"], json!(true), "{st}");
    // A crash now: the next start finds the record with its intent.
    // Limit: the shutdown below ends the process itself, so this does not show that the
    // restart cleans up a process a real crash leaves running.
    let saved = fs::read(e.h.paths().state).unwrap();
    e.srv.stopper().shutdown();
    assert!(e.srv.wait_timeout(T).is_some());
    fs::write(e.h.paths().state, saved).unwrap();
    let n = e.fake.launches().len();
    e.srv = start(&e.h, |_| {});
    let (c, list) = connect(&e.h);
    e.c = c;
    assert!(list.is_empty(), "{list:?}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        e.fake.launches().len(),
        n,
        "a closed Terminal was started again"
    );
    assert!(e.h.state_json()["terminals"].as_array().unwrap().is_empty());
}

/// An open whose save was put in place but not confirmed durable keeps the
/// Terminal listed and says so; it is never reported as failed.
///
/// "Put in place but not confirmed durable" is a failed sync of the state directory after
/// the rename.
#[test]
fn open_with_uncertain_save_stays_listed() {
    use ottiri_host::server::{TestHook, TestPoint};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let fail = Arc::new(AtomicBool::new(false));
    let f = fail.clone();
    let mut e = env(|c| {
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            p == TestPoint::StateDirectorySync && f.swap(false, Ordering::SeqCst)
        })))
    });
    fail.store(true, Ordering::SeqCst);
    let t = Uuid::new_v4();
    let r =
        e.c.request(&open_msg(
            t,
            with(e.claude(Some(SID)), false, &["--model opus"]),
        ))
        .expect("an uncertain save is not a failure");
    assert_eq!(r["saveUncertain"], json!(true), "{r}");
    assert!(r["pid"].is_number());
    e.fake.wait_pids(1);
    assert!(e.info_list().iter().any(|i| i.terminal == t));
    assert_eq!(e.h.state_json()["terminals"][0]["terminal"], json!(t));
    // A durable open does not carry the field.
    let (_, _) = e.open(e.claude(Some(SID_B)));
}

/// A stored entry the agent's rules refuse is dropped at load, so it
/// cannot lock its session out of being opened.
#[test]
fn bad_stored_settings_entry_is_dropped_at_load() {
    let h = TestHome::new();
    let cwd = h.project("app");
    let entry = ottiri_core::terminal::state::PersistedSessionSettings {
        manager_key: None,
        started_by: None,
        project: None,
        role: None,
        started: None,
        agent: "claude".into(),
        session_id: SID.into(),
        cwd: cwd.to_string_lossy().into_owned(),
        skip_permissions: false,
        startup_parameters: vec!["--resume other".into()],
    };
    save_atomic_with(&h.paths().state, &[], &[entry]).unwrap();
    let mut e = env_in(h, |_| {});
    assert!(e.stored(SID).is_none(), "{:?}", e.settings());
    let (_, argv) = e.open(e.claude(Some(SID)));
    assert_eq!(argv, ["--session-id", SID]);
}

/// A `term.update` cannot move a Terminal onto a session another live
/// Terminal runs.
#[test]
fn term_update_refused_onto_a_held_session() {
    let mut e = env(|_| {});
    let (_a, _) = e.open(e.claude(Some(SID)));
    let (b, _) = e.open(e.claude(Some(SID_B)));
    let err =
        e.c.request(&ClientMsg::TermUpdate {
            terminal: b,
            session_id: Some(SID.into()),
            meta: None,
        })
        .unwrap_err();
    assert_eq!(err, ottiri_protocol::msg::SESSION_OPEN);
    assert_eq!(e.info(b).spec.session_id.as_deref(), Some(SID_B));
}

/// A later word that names a subcommand is refused on a new Codex chat.
#[test]
fn subcommand_word_refused_on_codex() {
    let mut e = env(|_| {});
    let err =
        e.c.request(&open_msg(
            Uuid::new_v4(),
            with(e.agent("codex", None), false, &["--search resume"]),
        ))
        .unwrap_err();
    let r = refusal(&err);
    assert_eq!(
        (r.code, r.entry.as_str()),
        (RefusalCode::NotOption, "--search resume")
    );
    assert!(e.fake.launches().is_empty());
}

/// A hook that holds the thread reaching `point` until released; and fails `fail` points
/// while the flag is set.
fn gate_hook(
    point: ottiri_host::server::TestPoint,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    ottiri_host::server::TestHook,
) {
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    let (reached_tx, reached) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    let (reached_tx, release_rx) = (Mutex::new(reached_tx), Mutex::new(release_rx));
    let hook = ottiri_host::server::TestHook(Arc::new(move |_, p| {
        if p == point {
            let _ = reached_tx.lock().unwrap().send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
        }
        false
    }));
    (reached, release, hook)
}

/// A link to session B during a Relaunch: the state file's record and
/// B's stored settings both come from the pending spec, and a restart then a close and a
/// reopen of B start it with the pending settings.
#[test]
fn link_during_relaunch_stores_the_pending_settings_for_the_new_session() {
    let (reached, release, hook) = gate_hook(ottiri_host::server::TestPoint::Signalled);
    let mut e = env(|c| c.test_hook = Some(hook));
    make_jsonl(&e.h, &e.cwd, SID);
    make_jsonl(&e.h, &e.cwd, SID_B);
    let (t, _) = e.open(with(e.claude(Some(SID)), false, &["--model opus"]));
    send_req(&mut e.c, &relaunch_msg(t, None, Some(&["--effort high"])));
    reached.recv_timeout(T).unwrap();
    // A Desktop links the Terminal to B while the old process is being ended.
    let mut d2 = connect(&e.h).0;
    d2.request(&ClientMsg::TermUpdate {
        terminal: t,
        session_id: Some(SID_B.into()),
        meta: None,
    })
    .unwrap();
    let st = e.h.state_json();
    assert_eq!(st["terminals"][0]["spec"]["sessionId"], json!(SID_B));
    assert_eq!(
        st["terminals"][0]["spec"]["startupParameters"],
        json!(["--effort high"])
    );
    let b = e.stored(SID_B).expect("B's entry");
    assert_eq!(b["startupParameters"], json!(["--effort high"]), "{st}");
    // A crash now (the saved file kept): the restart and a reopen of B agree.
    let saved = fs::read(e.h.paths().state).unwrap();
    let n = e.fake.pids().len();
    e.srv.stopper().shutdown();
    let _ = release.send(());
    assert!(e.srv.wait_timeout(T).is_some());
    fs::write(e.h.paths().state, saved).unwrap();
    e.srv = start(&e.h, |_| {});
    e.fake.wait_pids(n + 1);
    assert_eq!(e.last_argv(), ["--resume", SID_B, "--effort", "high"]);
    e.c = connect(&e.h).0;
    e.close(t);
    let (_, argv) = e.open(e.claude(Some(SID_B)));
    assert_eq!(argv, ["--resume", SID_B, "--effort", "high"]);
}

/// The first save of a Relaunch failing fails the Relaunch; nothing is
/// signalled and nothing starts.
#[test]
fn relaunch_whose_intent_cannot_be_saved_fails_before_signalling() {
    let mut e = env(|_| {});
    make_jsonl(&e.h, &e.cwd, SID);
    let (t, _) = e.open(e.claude(Some(SID)));
    let (pid, agent) = (e.pid(t), first_agent_pid(&e.fake));
    let blocked = block_saves(&e.h);
    let err =
        e.c.request(&relaunch_msg(t, None, Some(&["--model opus"])))
            .unwrap_err();
    drop(blocked);
    assert!(err.starts_with("cannot save the relaunch: "), "{err}");
    std::thread::sleep(Duration::from_millis(500));
    // Two witnesses: the process the Daemon reports and the one the fake logged itself.
    assert!(alive(pid) && alive(agent));
    assert_eq!(e.fake.launches().len(), 1);
    assert_eq!(e.info(t).pid, Some(pid));
    assert_eq!(e.info(t).spec.startup_parameters, None);
}

/// A failed Relaunch leaves the session settings exactly as they were,
/// also an entry the pending settings would have evicted.
#[test]
fn failed_relaunch_restores_the_store() {
    use ottiri_host::server::{TestHook, TestPoint};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let refuse = Arc::new(AtomicBool::new(false));
    let r2 = refuse.clone();
    let mut e = env(|c| {
        c.session_settings_max = 2;
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            p == TestPoint::StartWorker && r2.load(Ordering::SeqCst)
        })));
    });
    let a = "aaaaaaaa-2222-3333-4444-555555555555";
    e.open(with(e.claude(Some(a)), false, &["--p-a"]));
    e.open(with(e.claude(Some(SID_B)), false, &["--p-b"]));
    let (t, _) = e.open(e.claude(Some(SID)));
    // Where each was started is written a moment after it runs.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    let before = loop {
        let now = e.settings();
        if now.iter().all(|it| !it["started"].is_null()) {
            break now;
        }
        assert!(std::time::Instant::now() < end, "{now:?}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(before.len(), 2);
    refuse.store(true, Ordering::SeqCst);
    let err =
        e.c.request(&relaunch_msg(t, None, Some(&["--p-s"])))
            .unwrap_err();
    assert!(err.starts_with("cannot start the relaunch"), "{err}");
    assert_eq!(e.settings(), before, "the store is as before the Relaunch");
    assert!(e.stored(SID).is_none());
    assert_eq!(e.info(t).spec.startup_parameters, None);
}

/// A closed Terminal whose process a restart cannot confirm gone stays
/// a cleanup record: listed, its leader kept, its session held; another Close keeps it.
#[test]
fn unresolved_closed_record_stays_until_confirmed_gone() {
    use ottiri_core::terminal::state::Leader;
    fn unkillable(_: &Leader, _: Duration) -> ottiri_host::server::Cleanup {
        ottiri_host::server::Cleanup::Unresolved
    }
    let h = TestHome::new();
    let cwd = h.project("app");
    let t = Uuid::new_v4();
    let record = PersistedTerminal {
        ended: None,
        rights: Default::default(),
        terminal: t,
        spec: claude_spec(&cwd, Some(SID)),
        meta: serde_json::Map::new(),
        cols: 80,
        rows: 24,
        created_at_ms: 1,
        leader: Some(Leader {
            pid: 999_999,
            start_time: Some(42),
            groups: vec![],
        }),
        prompt_id_floor: None,
        closing: true,
        unheard: false,
    };
    save_atomic_with(&h.paths().state, &[record], &[]).unwrap();
    let mut e = env_in(h, |c| c.cleanup_override = Some(unkillable));
    assert!(e.info_list().iter().any(|i| i.terminal == t));
    e.c.request(&ClientMsg::TermClose { terminal: t }).unwrap();
    assert!(e.info_list().iter().any(|i| i.terminal == t));
    let st = e.h.state_json();
    assert_eq!(st["terminals"][0]["closing"], json!(true));
    assert_eq!(st["terminals"][0]["leader"]["pid"], json!(999_999));
    // Its session is held: a new Terminal on it is refused.
    let err =
        e.c.request(&open_msg(Uuid::new_v4(), e.claude(Some(SID))))
            .unwrap_err();
    assert!(err.starts_with(ottiri_protocol::msg::SESSION_OPEN), "{err}");
}

/// A Close whose save was put in place but not confirmed durable is a
/// success: the process is signalled and the Close is in the state file.
#[test]
fn close_with_uncertain_save_succeeds() {
    use ottiri_host::server::{TestHook, TestPoint};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let fail = Arc::new(AtomicBool::new(false));
    let f = fail.clone();
    let mut e = env(|c| {
        c.test_hook = Some(TestHook(Arc::new(move |_, p| {
            p == TestPoint::StateDirectorySync && f.swap(false, Ordering::SeqCst)
        })))
    });
    let (t, _) = e.open(e.claude(Some(SID)));
    fail.store(true, Ordering::SeqCst);
    e.c.request(&ClientMsg::TermClose { terminal: t })
        .expect("an uncertain save is not a refusal");
    e.c.terminals_where(|l| !l.iter().any(|i| i.terminal == t));
}

/// Inline configuration refused as managed is never shown.
#[test]
fn managed_inline_settings_never_shown() {
    let mut e = env(|_| {});
    let err =
        e.c.request(&open_msg(
            Uuid::new_v4(),
            with(
                e.claude(Some(SID)),
                false,
                &[r#"--settings '{"env":{"TOKEN":"abc"}}'"#],
            ),
        ))
        .unwrap_err();
    let r = refusal(&err);
    assert_eq!(
        (r.code, r.entry.as_str()),
        (RefusalCode::Managed, "--settings …")
    );
    assert!(!err.contains("abc"), "{err}");
}
