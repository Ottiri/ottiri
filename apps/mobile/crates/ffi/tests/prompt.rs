//! Permission Prompt buttons from the phone, against an in-process Daemon: the prompt reaches
//! the snapshot, an answer types its key once without taking the size, whoever answers first
//! wins, and nothing is sent without `agent.prompt`, on an old session or for a prompt the
//! phone's list no longer shows.
//!
//! The fake `claude` and `codex` of this file print the prompt fixtures of `ottiri-core`
//! (`crates/core/tests/fixtures/prompts`) when a control file says so (`ctl.<n>` in the
//! working directory, run in order and acknowledged with `ack.<n>`). A reader in the
//! background puts their tty in raw mode and logs every byte it reads as hex (`keys.log`, one
//! byte per line). Every SIGWINCH appends `stty size` to `sizes.log`.
#![cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]

mod common;

use common::*;
use ottiri_ffi::{
    AnswerOutcome, FfiError, HostSession, LiveEvent, LiveListener, LiveState, RingSnapshot,
    TerminalView,
};
use ottiri_protocol::msg::{AgentStatus, ClientMsg, OpenSpec};
use ottiri_protocol::LaunchSpec;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ---- Fixtures ---------------------------------------------------------------------------

/// `crates/core/tests/fixtures/prompts`.
fn fixtures() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let out = std::process::Command::new(cargo())
            .args(["metadata", "--format-version", "1", "--offline", "--locked"])
            .arg("--manifest-path")
            .arg(manifest_dir().join("Cargo.toml"))
            .output()
            .expect("cargo metadata");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let core = v["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "ottiri-core")
            .expect("ottiri-core in the tree (through ottirid)");
        let manifest = PathBuf::from(core["manifest_path"].as_str().unwrap());
        let dir = manifest.parent().unwrap().join("tests/fixtures/prompts");
        assert!(dir.is_dir(), "{}", dir.display());
        dir
    })
    .clone()
}

fn fixture(name: &str) -> PathBuf {
    let p = fixtures().join(format!("{name}.raw"));
    assert!(p.exists(), "{}", p.display());
    p
}

/// The labels a fixture's sidecar expects.
fn expected(name: &str) -> Vec<String> {
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixtures().join(format!("{name}.json"))).unwrap())
            .unwrap();
    v["expect"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

// ---- The fake agents --------------------------------------------------------------------

/// This file's fake `claude` and `codex`, first in `PATH` (ahead of the common ones).
fn prompt_agents() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The common fakes go into `PATH` once per binary: first, so these come before them.
        fake_agents();
        let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("prompt-agents");
        std::fs::create_dir_all(&bin).unwrap();
        let script = r#"#!/bin/sh
trap '' HUP
[ -n "$OTTIRI_TERMINAL_ID" ] && echo "$OTTIRI_TERMINAL_ID" > "$PWD/.tid.${OTTIRI_TERMINAL_ID%.*}"
[ -n "$OTTIRI_TERMINAL_ID" ] && { printf '%s\0' "$@"; echo; } >> "$PWD/.launches.${OTTIRI_TERMINAL_ID%.*}"
exec 3<&0
stty -icanon -echo min 1 time 0
trap 'stty size >> sizes.log' WINCH
(
  while :; do
    k=$(dd bs=1 count=1 <&3 2>/dev/null | od -An -tx1 | tr -d ' \n')
    [ -n "$k" ] || exit 0
    echo "$k" >> keys.log
  done
) &
echo "ready"
n=0
while :; do
  f="$PWD/ctl.$n"
  if [ -f "$f" ]; then . "$f"; : > "$PWD/ack.$n"; n=$((n + 1)); else sleep 0.02; fi
done
"#;
        for name in ["claude", "codex"] {
            let tmp = bin.join(format!(".{name}.{}", std::process::id()));
            std::fs::write(&tmp, script).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&tmp, bin.join(name)).unwrap();
        }
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        std::env::set_var("PATH", path);
    });
}

/// One fake agent Terminal: its id, agent and working directory.
struct Term {
    id: String,
    agent: &'static str,
    cwd: PathBuf,
    /// Control files written so far.
    sent: Mutex<u32>,
}

impl Term {
    /// Runs `line` in the fake and waits until it has.
    fn run(&self, line: &str) {
        let n = {
            let mut s = self.sent.lock().unwrap();
            *s += 1;
            *s - 1
        };
        let tmp = self.cwd.join(format!(".ctl.{n}"));
        std::fs::write(&tmp, format!("{line}\n")).unwrap();
        std::fs::rename(&tmp, self.cwd.join(format!("ctl.{n}"))).unwrap();
        let ack = self.cwd.join(format!("ack.{n}"));
        wait_until(&format!("{line:?} run"), T, || ack.exists());
    }

    fn show(&self, name: &str) {
        self.run(&format!("cat '{}'", fixture(name).display()));
    }

    fn lines(&self, file: &str) -> Vec<String> {
        std::fs::read_to_string(self.cwd.join(file))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn keys(&self) -> Vec<String> {
        self.lines("keys.log")
    }

    /// Waits until `keys.log` holds as many keys as `want`, then checks it stays `want`.
    fn expect_keys(&self, want: &[&str]) {
        let deadline = Instant::now() + T;
        while self.keys().len() < want.len() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(self.keys(), want);
    }

    /// The PTY's size as the fake sees it now (`rows cols`).
    fn size(&self) -> String {
        let _ = std::fs::remove_file(self.cwd.join("size.now"));
        self.run("stty size > size.now");
        std::fs::read_to_string(self.cwd.join("size.now"))
            .unwrap()
            .trim()
            .to_string()
    }
}

// ---- The world --------------------------------------------------------------------------

struct Env {
    w: World,
    desk: Desk,
    phone: Phone,
    host: String,
}

/// A World with short prompt timings (and `agent.prompt` hidden when `hide`), a Desktop and a
/// phone Ready on its Host.
fn env(hide: bool) -> Env {
    let w = World::with_daemon(move |c| {
        c.prompt_settle = Duration::from_millis(50);
        c.prompt_grace = Duration::from_secs(1);
        c.prompt_recheck = Duration::from_millis(400);
        if hide {
            c.hide_capabilities = vec!["agent.prompt".into()];
        }
    });
    prompt_agents();
    let desk = w.desk();
    let phone = Phone::new();
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let host = s.hosts[0].member.sign_key.clone();
    Env {
        w,
        desk,
        phone,
        host,
    }
}

fn ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

impl Env {
    /// An agent Terminal running the fake `agent` at 100×30 (the fixtures' size), on a session
    /// whose file exists (a no-op Relaunch then works as a barrier).
    fn open(&mut self, agent: &'static str, project: &str) -> Term {
        let cwd = self.w.home.project(project);
        let sid = uuid::Uuid::new_v4().to_string();
        if agent == "claude" {
            self.w.home.say(&cwd, &sid, true, "hello");
        } else {
            self.w.home.codex_say(&sid, true, "hello");
        }
        let id = uuid::Uuid::new_v4();
        self.desk
            .request(&ClientMsg::TermOpen {
                spec: OpenSpec {
                    terminal: id,
                    launch: LaunchSpec {
                        agent: Some(agent.into()),
                        shell_mode: Some("claude".into()),
                        cwd: cwd.to_string_lossy().into_owned(),
                        session_id: Some(sid),
                        ..Default::default()
                    },
                    cols: 100,
                    rows: 30,
                    meta: Default::default(),
                    first_message: None,
                    adopt_existing: false,
                },
            })
            .expect("term.open");
        let t = Term {
            id: id.to_string(),
            agent,
            cwd,
            sent: Mutex::new(0),
        };
        self.w.home.run_of(&t.cwd, &t.id);
        t
    }

    /// What the agent's hook (Claude) or its OSC 9 (Codex) reports.
    fn needs_you(&mut self, t: &Term) {
        if t.agent == "codex" {
            t.run(r"printf '\033]9;Approval requested\007'");
        } else {
            let run = self.w.home.run_of(&t.cwd, &t.id);
            self.desk.event(&t.id, run, AgentStatus::NeedsYou);
        }
    }

    /// `name`'s prompt on `t`, as the phone's snapshot shows it.
    fn published(&mut self, t: &Term, name: &str) -> ottiri_ffi::PromptView {
        t.show(name);
        self.needs_you(t);
        let p = self.wait_prompt(t, "the prompt", |p| {
            p.is_some_and(|p| !p.options.is_empty())
        });
        assert_eq!(p.options, expected(name));
        p
    }

    fn listed(&self, t: &Term) -> Option<TerminalView> {
        self.phone
            .rec
            .last()
            .and_then(|s| s.hosts[0].terminals.iter().find(|x| x.id == t.id).cloned())
    }

    /// Waits until the phone's current list shows `t` with a prompt that satisfies `pred`.
    fn wait_prompt(
        &self,
        t: &Term,
        what: &str,
        pred: impl Fn(Option<&ottiri_ffi::PromptView>) -> bool,
    ) -> ottiri_ffi::PromptView {
        let s = self.phone.rec.wait(what, |s| {
            ready(s)
                && s.hosts[0]
                    .terminals
                    .iter()
                    .any(|x| x.id == t.id && pred(x.prompt.as_ref()))
        });
        let v = s.hosts[0].terminals.iter().find(|x| x.id == t.id).unwrap();
        v.prompt.clone().unwrap_or(ottiri_ffi::PromptView {
            id: 0,
            text: String::new(),
            options: vec![],
        })
    }

    fn epoch(&self) -> u64 {
        self.phone
            .rec
            .last()
            .map_or(0, |s| s.hosts[0].session_epoch)
    }

    fn answer(&self, t: &Term, prompt: u64, option: u32) -> Result<AnswerOutcome, FfiError> {
        self.answer_at(t, prompt, option, self.epoch())
    }

    fn answer_at(
        &self,
        t: &Term,
        prompt: u64,
        option: u32,
        epoch: u64,
    ) -> Result<AnswerOutcome, FfiError> {
        block_on(
            self.phone
                .h
                .answer_prompt(self.host.clone(), t.id.clone(), prompt, option, epoch),
        )
    }

    /// Envelopes the phone sent to the Relay while it recorded.
    fn sent(&self) -> usize {
        let me = self.phone.rec.last().unwrap().me.unwrap().sign_key;
        self.w
            .relay
            .recorded_attempts()
            .iter()
            .filter(|(from, _, _)| from.to_b64() == me)
            .count()
    }

    /// A request that goes out and changes nothing (a Relaunch to the value `t` has),
    /// answered after everything the phone wrote before it.
    fn barrier(&self, t: &Term) {
        let r = block_on(self.phone.h.relaunch_terminal(
            self.host.clone(),
            t.id.clone(),
            false,
            self.epoch(),
        ));
        assert_eq!(r, Ok(false));
    }
}

// ---- Tests ------------------------------------------------------------------------------

#[test]
fn prompt_reaches_snapshot() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let s = e
        .phone
        .rec
        .wait("features", |s| ready(s) && s.hosts[0].features.is_some());
    assert!(s.hosts[0].features.unwrap().prompt_buttons);
    let p = e.published(&t, "claude-bash-100x30");
    assert!(p.id > 0);
    assert!(p.text.contains("Do you want to proceed?"), "{:?}", p.text);
    // Codex too, with its own screen and OSC 9.
    let c = e.open("codex", "api");
    let p = e.published(&c, "codex-exec-100x30");
    assert!(p.text.contains("Would you like to run"), "{:?}", p.text);
    assert!(t.keys().is_empty() && c.keys().is_empty(), "nothing typed");
}

#[test]
fn answer_types_key_once() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let p = e.published(&t, "claude-bash-100x30");
    assert_eq!(e.answer(&t, p.id, 1), Ok(AnswerOutcome::Answered));
    t.expect_keys(&["32"]);
    e.wait_prompt(&t, "the prompt is gone", |p| p.is_none());
}

#[test]
fn second_answer_already_answered_without_sending() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let p = e.published(&t, "claude-bash-100x30");
    assert_eq!(e.answer(&t, p.id, 0), Ok(AnswerOutcome::Answered));
    // At once: the phone's list may still show it, the Daemon refuses it.
    assert_eq!(e.answer(&t, p.id, 1), Ok(AnswerOutcome::AlreadyAnswered));
    e.wait_prompt(&t, "the prompt is gone", |p| p.is_none());
    // Once the list dropped it, nothing goes out at all (the local fence).
    e.w.relay.record_payloads(true);
    let n = e.sent();
    e.barrier(&t);
    let k = e.sent() - n;
    assert!(k > 0, "a request is seen at the Relay");
    let n = e.sent();
    assert_eq!(e.answer(&t, p.id, 0), Ok(AnswerOutcome::AlreadyAnswered));
    // An option the prompt never had, or another id: the same.
    assert_eq!(
        e.answer(&t, p.id + 1, 0),
        Ok(AnswerOutcome::AlreadyAnswered)
    );
    e.barrier(&t);
    assert_eq!(e.sent() - n, k, "only the barrier");
    e.w.relay.record_payloads(false);
    t.expect_keys(&["31"]);
}

#[test]
fn option_out_of_range_sends_nothing() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let p = e.published(&t, "claude-bash-100x30");
    e.w.relay.record_payloads(true);
    let n = e.sent();
    e.barrier(&t);
    let k = e.sent() - n;
    let n = e.sent();
    let past = p.options.len() as u32;
    assert_eq!(e.answer(&t, p.id, past), Ok(AnswerOutcome::AlreadyAnswered));
    e.barrier(&t);
    assert_eq!(e.sent() - n, k, "only the barrier");
    e.w.relay.record_payloads(false);
    t.expect_keys(&[]);
    // Still shown, still answerable.
    assert_eq!(e.listed(&t).unwrap().prompt.map(|x| x.id), Some(p.id));
}

#[test]
fn desktop_first_then_phone_already_answered() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let p = e.published(&t, "claude-bash-100x30");
    e.desk.input(&t.id, "1");
    t.expect_keys(&["31"]);
    // Whether the phone's list has caught up or not: nothing more is typed.
    assert_eq!(e.answer(&t, p.id, 1), Ok(AnswerOutcome::AlreadyAnswered));
    e.wait_prompt(&t, "the prompt is gone", |p| p.is_none());
    assert_eq!(e.answer(&t, p.id, 1), Ok(AnswerOutcome::AlreadyAnswered));
    t.expect_keys(&["31"]);
}

#[test]
fn answer_unsupported_without_capability() {
    let mut e = env(true);
    let t = e.open("claude", "web");
    let s = e
        .phone
        .rec
        .wait("features", |s| ready(s) && s.hosts[0].features.is_some());
    assert!(!s.hosts[0].features.unwrap().prompt_buttons);
    t.show("claude-bash-100x30");
    e.needs_you(&t);
    // Whatever the list carries, the phone does not answer.
    std::thread::sleep(Duration::from_millis(500));
    let id = e.listed(&t).and_then(|v| v.prompt).map_or(1, |p| p.id);
    e.w.relay.record_payloads(true);
    let n = e.sent();
    e.barrier(&t);
    let k = e.sent() - n;
    let n = e.sent();
    assert_eq!(
        e.answer(&t, id, 0),
        Err(FfiError::Unsupported {
            capability: "agent.prompt".into()
        })
    );
    e.barrier(&t);
    assert_eq!(e.sent() - n, k, "only the barrier");
    e.w.relay.record_payloads(false);
    t.expect_keys(&[]);
}

#[test]
fn answer_stale_epoch() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let p = e.published(&t, "claude-bash-100x30");
    let old = e.epoch();
    block_on(e.phone.h.disconnect());
    e.phone.connect();
    e.phone.rec.wait("a new session", |s| {
        ready(s) && s.hosts[0].session_epoch > old
    });
    // The prompt is still shown in the new session, under the same id.
    let again = e.wait_prompt(&t, "the prompt again", |x| x.is_some());
    assert_eq!(again.id, p.id);
    e.w.relay.record_payloads(true);
    let n = e.sent();
    e.barrier(&t);
    let k = e.sent() - n;
    let n = e.sent();
    assert_eq!(
        e.answer_at(&t, p.id, 0, old),
        Err(FfiError::Stale {
            reason: "session".into()
        })
    );
    e.barrier(&t);
    assert_eq!(e.sent() - n, k, "only the barrier");
    e.w.relay.record_payloads(false);
    t.expect_keys(&[]);
    // In the session it shows, it works.
    assert_eq!(e.answer(&t, p.id, 0), Ok(AnswerOutcome::Answered));
    t.expect_keys(&["31"]);
}

// ---- The Terminal View's recorded size --------------------------------------------------

#[derive(Default)]
struct View {
    events: Mutex<Vec<LiveEvent>>,
    cv: Condvar,
}

impl LiveListener for View {
    fn on_event(&self, event: LiveEvent) -> Result<(), FfiError> {
        self.events.lock().unwrap().push(event);
        self.cv.notify_all();
        Ok(())
    }
}

impl View {
    fn wait_live(&self) {
        let deadline = Instant::now() + T;
        let mut ev = self.events.lock().unwrap();
        while !ev
            .iter()
            .any(|e| matches!(e, LiveEvent::State { state } if *state == LiveState::Live))
        {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "not live: {ev:?}");
            ev = self.cv.wait_timeout(ev, left).unwrap().0;
        }
    }
}

#[test]
fn answer_never_resizes() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let p = e.published(&t, "claude-bash-100x30");
    assert_eq!(t.size(), "30 100");
    // The phone opened the Terminal View (its size recorded, not applied), then left it.
    let view = Arc::new(View::default());
    let live = e
        .phone
        .h
        .open_live(e.host.clone(), t.id.clone(), view.clone())
        .unwrap();
    view.wait_live();
    live.resize(40, 20);
    std::thread::sleep(Duration::from_millis(300));
    live.close();
    // Attaching nudged the size to repaint (a SIGWINCH there and back); settled since.
    std::thread::sleep(Duration::from_millis(300));
    let before = t.lines("sizes.log");
    assert_eq!(t.size(), "30 100");
    assert_eq!(e.answer(&t, p.id, 0), Ok(AnswerOutcome::Answered));
    t.expect_keys(&["31"]);
    assert_eq!(t.size(), "30 100", "the size did not change");
    assert_eq!(t.lines("sizes.log"), before, "no SIGWINCH");
    let list = e.w.desk().wait_terminals("the list", |_| true);
    assert!(list.iter().any(|x| x.terminal.to_string() == t.id));
}
