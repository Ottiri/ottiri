//! Chat View replies from the phone, against an in-process Daemon: a reply is typed into the
//! agent as one bracketed paste and Enter and shows in the Chat View through the session
//! stream; it never changes the Terminal's size; and nothing is sent while the agent needs
//! you, on an old session or without `term.submit`. A reply the agent cannot take yet waits
//! on the Host: its outcome comes later, also across a new Host session, and it can be
//! cancelled while it waits.
//!
//! The fake `claude` and `codex` of this file put their tty in raw mode and append every byte
//! they read to `input.bin`; every SIGWINCH appends `stty size` to `sizes.log`. They run
//! control files (`ctl.<n>` in the working directory, in order, acknowledged with `ack.<n>`):
//! the tests use them to print the composer and prompt fixtures of `ottiri-core` and to turn
//! bracketed paste on, as the real agents do. The Daemon takes a reply only while its screen
//! model shows the composer.
#![cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]

mod common;

use common::*;
use ottiri_ffi::{
    AgentState, ChatEvent, ChatItemView, ChatListener, FfiError, HostSession, LiveEvent,
    LiveListener, LiveState, ReplyListener, ReplyProgress, RingHandle, RingSnapshot, TerminalView,
};
use ottiri_host::server::{Config as DaemonConfig, TestHook, TestPoint};
use ottiri_protocol::agent_control::{AgentOp, TerminalArg};
use ottiri_protocol::msg::{AgentStatus, ClientMsg, OpenSpec, SUBMIT_NEEDS_YOU};
use ottiri_protocol::LaunchSpec;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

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

/// The bytes a reply of `text` is typed as.
fn typed(text: &str) -> Vec<u8> {
    let mut v = b"\x1b[200~".to_vec();
    v.extend_from_slice(text.as_bytes());
    v.extend_from_slice(b"\x1b[201~\r");
    v
}

// ---- The fake agents --------------------------------------------------------------------

/// This file's fake `claude` and `codex`, first in `PATH` (ahead of the common ones).
fn reply_agents() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The common fakes go into `PATH` once per binary: first, so these come before them.
        fake_agents();
        let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("reply-agents");
        std::fs::create_dir_all(&bin).unwrap();
        let script = r#"#!/bin/sh
trap '' HUP
[ -n "$OTTIRI_TERMINAL_ID" ] && echo "$OTTIRI_TERMINAL_ID" > "$PWD/.tid.${OTTIRI_TERMINAL_ID%.*}"
exec 3<&0
stty raw -echo
trap 'stty size >> sizes.log' WINCH
cat <&3 >> input.bin &
: > started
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

/// One fake agent Terminal.
struct Term {
    id: String,
    agent: &'static str,
    cwd: PathBuf,
    sid: String,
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

    /// Shows fixture `name` with bracketed paste on.
    fn show(&self, name: &str) {
        self.run(&format!(
            "printf '\\033[2J\\033[H'; cat '{}'; printf '\\033[?2004h'",
            fixture(name).display()
        ));
    }

    fn composer(&self) -> &'static str {
        match self.agent {
            "codex" => "codex-composer-idle",
            _ => "claude-composer-idle",
        }
    }

    /// Draws the agent's composer with `input` typed in it (bracketed paste on), from its
    /// idle fixture, as ottiri-host's own reply tests do.
    fn draw_input(&self, input: &str) {
        let raw = String::from_utf8(std::fs::read(fixture(self.composer())).unwrap()).unwrap();
        let screen = match self.agent {
            "codex" => raw.replace("\x1b[2mAsk Codex to do anything\x1b[0m", input),
            _ => raw.replace("\u{276f} \r\n", &format!("\u{276f} {input}\r\n")),
        };
        let n = *self.sent.lock().unwrap();
        let file = self.cwd.join(format!("drawn.{n}.raw"));
        std::fs::write(&file, screen).unwrap();
        self.run(&format!(
            "printf '\\033[2J\\033[H'; cat '{}'; printf '\\033[?2004h'",
            file.display()
        ));
    }

    /// The agent takes a reply that shows as `shown`: drawn in its composer, looked at by the
    /// Daemon, then the composer empty again. Without it the Daemon types no further reply
    /// into this run (its evidence that the last one was taken).
    fn took(&self, shown: &str) {
        self.draw_input(shown);
        std::thread::sleep(ms(400));
        self.draw_input("");
    }

    fn file(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.cwd.join(name)).unwrap_or_default()
    }

    fn input(&self) -> Vec<u8> {
        self.file("input.bin")
    }

    fn sizes(&self) -> String {
        String::from_utf8(self.file("sizes.log")).unwrap()
    }

    /// Waits until `input.bin` is as long as `want`, then checks it stays `want`.
    fn expect_input(&self, want: &[u8]) {
        let deadline = Instant::now() + T;
        while self.input().len() < want.len() && Instant::now() < deadline {
            std::thread::sleep(ms(20));
        }
        std::thread::sleep(ms(300));
        assert_eq!(
            String::from_utf8_lossy(&self.input()),
            String::from_utf8_lossy(want)
        );
    }

    /// The PTY's size as the fake sees it now (`rows cols`).
    fn size(&self) -> String {
        let _ = std::fs::remove_file(self.cwd.join("size.now"));
        self.run("stty size > size.now");
        String::from_utf8(self.file("size.now"))
            .unwrap()
            .trim()
            .to_string()
    }
}

// ---- Holding the Daemon at a test point -------------------------------------------------

/// The point to hold at, and how many threads reached it since it was set.
type Held = (Option<TestPoint>, usize);

/// Holds the thread that reaches a [`TestPoint`] while it is set (at most [`T`]); counts the
/// `term.submit` requests the Daemon took past their checks.
#[derive(Clone, Default)]
struct Hold(
    Arc<(Mutex<Held>, Condvar)>,
    Arc<std::sync::atomic::AtomicUsize>,
);

impl Hold {
    /// `term.submit` requests the Daemon took so far (any client).
    fn submits(&self) -> usize {
        self.1.load(std::sync::atomic::Ordering::Acquire)
    }

    fn hook(&self) -> TestHook {
        let me = self.clone();
        TestHook(Arc::new(move |_, p| {
            if p == TestPoint::ReplyChecked {
                me.1.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            let (m, cv) = &*me.0;
            let mut g = m.lock().unwrap();
            if g.0 == Some(p) {
                g.1 += 1;
                cv.notify_all();
                let deadline = Instant::now() + T;
                while g.0 == Some(p) && Instant::now() < deadline {
                    g = cv.wait_timeout(g, ms(50)).unwrap().0;
                }
            }
            false
        }))
    }

    fn at(&self, point: Option<TestPoint>) {
        let (m, cv) = &*self.0;
        let mut g = m.lock().unwrap();
        g.0 = point;
        g.1 = 0;
        cv.notify_all();
    }

    fn wait_held(&self) {
        let (m, cv) = &*self.0;
        let deadline = Instant::now() + T;
        let mut g = m.lock().unwrap();
        while g.1 == 0 {
            assert!(Instant::now() < deadline, "nothing was held");
            g = cv.wait_timeout(g, ms(50)).unwrap().0;
        }
    }
}

// ---- The world --------------------------------------------------------------------------

struct Env {
    w: World,
    desk: Desk,
    phone: Phone,
    host: String,
    hold: Hold,
}

/// A World with short prompt timings (and `term.submit` hidden when `hide`), a Desktop and a
/// phone Ready on its Host.
fn env(hide: bool) -> Env {
    env_hiding(if hide { &["term.submit"] } else { &[] })
}

/// [`env`] with the Daemon not advertising `hide`.
fn env_hiding(hide: &[&str]) -> Env {
    env_with_phone(hide, |_| {})
}

fn env_with_phone(hide: &[&str], tweak: impl FnOnce(&mut ottiri_ffi::Config)) -> Env {
    env_built(hide, tweak, |_| {})
}

fn env_built(
    hide: &[&str],
    tweak: impl FnOnce(&mut ottiri_ffi::Config),
    host: impl Fn(&mut DaemonConfig) + Send + Sync + 'static,
) -> Env {
    let hold = Hold::default();
    let hook = hold.hook();
    let hide: Vec<String> = hide.iter().map(|s| s.to_string()).collect();
    let w = World::with_daemon(move |c| {
        c.prompt_settle = ms(50);
        c.prompt_grace = Duration::from_secs(1);
        c.test_hook = Some(hook.clone());
        c.hide_capabilities = hide.clone();
        host(c);
    });
    reply_agents();
    let desk = w.desk();
    let phone = Phone::with(tweak);
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", ready);
    let host = s.hosts[0].member.sign_key.clone();
    Env {
        w,
        desk,
        phone,
        host,
        hold,
    }
}

fn ready(s: &RingSnapshot) -> bool {
    s.hosts
        .first()
        .is_some_and(|h| h.session == HostSession::Ready && !h.stale)
}

impl Env {
    /// An agent Terminal running the fake `agent` at 100×30 (the fixtures' size) on a session
    /// whose file exists, showing its composer with bracketed paste on; the Daemon would take
    /// a reply, and the phone lists it.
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
                        session_id: Some(sid.clone()),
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
            sid,
            sent: Mutex::new(0),
        };
        wait_until("the fake agent started", T, || {
            t.cwd.join("started").exists()
        });
        t.show(t.composer());
        self.wait_ready(&t, Ok(()));
        self.listed_where(&t, "listed", |_| true);
        t
    }

    /// Waits until the Daemon would answer a reply to `t` with `want` (its screen fed).
    fn wait_ready(&self, t: &Term, want: Result<(), &str>) {
        let want = want.map_err(str::to_string);
        let id: uuid::Uuid = t.id.parse().unwrap();
        let srv = self.w.srv.as_ref().unwrap();
        let deadline = Instant::now() + T;
        loop {
            let got = srv.reply_ready(id).expect("listed");
            if got == want {
                return;
            }
            assert!(Instant::now() < deadline, "{got:?}, not {want:?}");
            std::thread::sleep(ms(20));
        }
    }

    /// Waits until the phone's current list shows `t` as `pred` wants it.
    fn listed_where(
        &self,
        t: &Term,
        what: &str,
        pred: impl Fn(&TerminalView) -> bool,
    ) -> TerminalView {
        let s = self.phone.rec.wait(what, |s| {
            ready(s) && s.hosts[0].terminals.iter().any(|x| x.id == t.id && pred(x))
        });
        s.hosts[0]
            .terminals
            .iter()
            .find(|x| x.id == t.id)
            .unwrap()
            .clone()
    }

    fn listed(&self, t: &Term) -> Option<TerminalView> {
        self.phone
            .rec
            .last()
            .and_then(|s| s.hosts[0].terminals.iter().find(|x| x.id == t.id).cloned())
    }

    fn status(&mut self, t: &Term, status: AgentStatus) {
        let run = self.w.home.run_of(&t.cwd, &t.id);
        self.desk.event(&t.id, run, status);
    }

    fn epoch(&self) -> u64 {
        self.phone
            .rec
            .last()
            .map_or(0, |s| s.hosts[0].session_epoch)
    }

    fn reply(&self, t: &Term, text: &str) -> Result<(), FfiError> {
        self.reply_at(t, text, self.epoch())
    }

    fn reply_at(&self, t: &Term, text: &str, epoch: u64) -> Result<(), FfiError> {
        block_on(self.phone.h.send_reply(
            self.host.clone(),
            t.id.clone(),
            text.into(),
            None,
            epoch,
            None,
            ottiri_ffi::new_reply_id().unwrap(),
            Arc::new(Progress::default()),
        ))
    }

    /// A reply of `text` to `t` on a thread of its own, with its progress.
    fn send(&self, t: &Term, text: &str) -> Sending {
        self.send_on(&self.phone.h, t, text)
    }

    /// [`Env::send`] through handle `h` (another attachment of the phone's Core).
    fn send_on(&self, h: &Arc<RingHandle>, t: &Term, text: &str) -> Sending {
        let progress = Arc::new(Progress::default());
        let id = ottiri_ffi::new_reply_id().unwrap();
        let (h, host, term, epoch, text, rid, p) = (
            h.clone(),
            self.host.clone(),
            t.id.clone(),
            self.epoch(),
            text.to_string(),
            id.clone(),
            progress.clone(),
        );
        let join = std::thread::spawn(move || {
            block_on(h.send_reply(host, term, text, None, epoch, None, rid, p))
        });
        Sending { join, progress, id }
    }

    /// Takes reply `id` to `t` back.
    fn cancel(&self, t: &Term, id: &str) -> Result<bool, FfiError> {
        block_on(
            self.phone
                .h
                .cancel_reply(self.host.clone(), t.id.clone(), id.to_string()),
        )
    }

    /// Ends the phone's Relay connection and makes a new one; waits for a new Ready session
    /// that listed `t`.
    fn reconnect(&self, t: &Term) {
        let old = self.epoch();
        block_on(self.phone.h.disconnect());
        self.phone.connect();
        self.phone.rec.wait("a new session", |s| {
            ready(s) && s.hosts[0].session_epoch > old
        });
        self.listed_where(t, "listed again", |_| true);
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

    /// Runs `f` and checks it sent nothing to the Relay (only a barrier before and after).
    fn sends_nothing<R>(&self, t: &Term, f: impl FnOnce() -> R) -> R {
        self.w.relay.record_payloads(true);
        let n = self.sent();
        self.barrier(t);
        let k = self.sent() - n;
        assert!(k > 0, "a request is seen at the Relay");
        let n = self.sent();
        let r = f();
        self.barrier(t);
        assert_eq!(self.sent() - n, k, "only the barrier");
        self.w.relay.record_payloads(false);
        r
    }
}

// ---- A reply on its way ------------------------------------------------------------------

/// What a reply's listener heard.
#[derive(Default)]
struct Progress {
    seen: Mutex<Vec<ReplyProgress>>,
    cv: Condvar,
}

impl ReplyListener for Progress {
    fn on_progress(&self, progress: ReplyProgress) -> Result<(), FfiError> {
        self.seen.lock().unwrap().push(progress);
        self.cv.notify_all();
        Ok(())
    }
}

impl Progress {
    fn wait(&self, p: ReplyProgress) {
        let deadline = Instant::now() + T;
        let mut seen = self.seen.lock().unwrap();
        while !seen.contains(&p) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "never {p:?}: {seen:?}");
            seen = self.cv.wait_timeout(seen, left).unwrap().0;
        }
    }

    fn seen(&self) -> Vec<ReplyProgress> {
        self.seen.lock().unwrap().clone()
    }
}

struct Sending {
    join: std::thread::JoinHandle<Result<(), FfiError>>,
    progress: Arc<Progress>,
    id: String,
}

impl Sending {
    fn outcome(self) -> Result<(), FfiError> {
        self.join.join().unwrap()
    }
}

fn returned(reason: &str) -> Result<(), FfiError> {
    Err(FfiError::ReplyRefused {
        reason: reason.into(),
        returned: true,
    })
}

// ---- The Chat View ------------------------------------------------------------------------

#[derive(Default)]
struct Chat {
    events: Mutex<Vec<ChatEvent>>,
    cv: Condvar,
}

impl ChatListener for Chat {
    fn on_chat(&self, event: ChatEvent) -> Result<(), FfiError> {
        self.events.lock().unwrap().push(event);
        self.cv.notify_all();
        Ok(())
    }
}

impl Chat {
    fn wait(&self, what: &str, pred: impl Fn(&ChatEvent) -> bool) {
        let deadline = Instant::now() + T;
        let mut ev = self.events.lock().unwrap();
        while !ev.iter().any(&pred) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}: {ev:#?}");
            ev = self.cv.wait_timeout(ev, left).unwrap().0;
        }
    }
}

// ---- Tests ------------------------------------------------------------------------------

#[test]
fn reply_reaches_agent_and_shows_in_chat() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let s = e
        .phone
        .rec
        .wait("features", |s| ready(s) && s.hosts[0].features.is_some());
    assert!(s.hosts[0].features.unwrap().reply);
    let chat = Arc::new(Chat::default());
    let _h = e
        .phone
        .h
        .open_chat(e.host.clone(), t.id.clone(), chat.clone())
        .unwrap();
    chat.wait("the first page", |ev| matches!(ev, ChatEvent::Reset { .. }));
    // `\r\n` is a newline once the shared rules normalized it.
    assert_eq!(e.reply(&t, "fix the tests\r\nplease"), Ok(()));
    t.expect_input(&typed("fix the tests\nplease"));
    // The agent writes the message to its session: the Chat View shows it.
    e.w.home.say(&t.cwd, &t.sid, true, "fix the tests\nplease");
    chat.wait("the reply in the conversation", |ev| {
        matches!(ev, ChatEvent::Append { entries } if entries.iter().any(|x| matches!(
            &x.item, ChatItemView::User { text, .. } if text == "fix the tests\nplease")))
    });
    // Codex too, into its own composer; a slash command passes through.
    let c = e.open("codex", "api");
    assert_eq!(e.reply(&c, "/status"), Ok(()));
    // The space keeps its command menu closed.
    c.expect_input(&typed("/status "));
}

/// Nothing is typed for Pi: its extension takes the reply, which is sent once Pi has it.
#[test]
fn reply_reaches_pi() {
    let mut e = env(false);
    let cwd = e.w.home.project("web");
    let sid = uuid::Uuid::new_v4().to_string();
    let id = e.desk.open_session("pi", &cwd, Some(&sid), "pi");
    let claim = e.w.home.claim_of(&cwd, &id);
    let mut pi = Desk::surface(e.w.srv.as_ref().unwrap());
    let mut look = |taken: Vec<uuid::Uuid>, wait: u64| {
        let op = AgentOp::Inbox {
            fresh: false,
            taken,
            refused: vec![],
            timeout_s: Some(wait),
            commands: None,
        };
        let caller = Some(claim.clone());
        pi.request(&ClientMsg::AgentOp { caller, op }).unwrap()
    };
    look(vec![], 0);
    let t = Term {
        id,
        agent: "pi",
        cwd,
        sid,
        sent: Mutex::new(0),
    };
    e.listed_where(&t, "takes replies", |x| x.takes_replies);
    let sending = e.send(&t, "make it longer");
    let got = look(vec![], 20);
    assert_eq!(got["messages"][0]["text"], "make it longer", "{got}");
    let reply = got["messages"][0]["reply"].as_str().unwrap();
    look(vec![reply.parse().unwrap()], 0);
    assert_eq!(sending.outcome(), Ok(()));
}

/// A message of an agent that stayed in the input box is told to whoever opens the conversation
/// later: a person who does not know of it would send it with their own words.
#[test]
fn a_message_left_in_the_input_is_told_to_a_conversation_opened_later() {
    // The fake echoes nothing, so this Host does not press Enter.
    let mut e = env_built(&[], |_| {}, |c| c.submit_settle = true);
    let t = e.open("claude", "web");
    let mut agent = Desk::surface(e.w.srv.as_ref().unwrap());
    let mut user = |op| agent.request(&ClientMsg::AgentOp { caller: None, op });
    let target = TerminalArg::new(t.id.clone());
    let sent = user(AgentOp::Send {
        target: target.clone(),
        text: "deploy it".into(),
        letter: None,
    })
    .expect("send");
    let reply = sent["reply"].as_str().unwrap().to_string();
    let waited = user(AgentOp::Wait {
        target,
        reply: Some(reply.parse().unwrap()),
        after: None,
        run: None,
        timeout_s: Some(20),
    })
    .expect("wait");
    assert_eq!(waited["leftInInput"], true, "{waited}");
    // The phone has heard everything that the Host said so far.
    e.barrier(&t);
    for look in ["the note about the message", "the note again"] {
        let chat = Arc::new(Chat::default());
        let _h = e
            .phone
            .h
            .open_chat(e.host.clone(), t.id.clone(), chat.clone())
            .unwrap();
        chat.wait(look, |ev| {
            matches!(ev, ChatEvent::AgentSend { reply: r, left_in_input: true, .. } if *r == reply)
        });
    }
}

#[test]
fn reply_never_resizes_other_desktops() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    e.desk.attach(&t.id);
    e.desk.resize(&t.id, 100, 30);
    std::thread::sleep(ms(500));
    let before = t.sizes();
    assert_eq!(t.size(), "30 100");
    assert_eq!(e.reply(&t, "one"), Ok(()));
    // The next one waits until the agent took the first.
    let two = e.send(&t, "two");
    two.progress.wait(ReplyProgress::Queued);
    t.took("one");
    assert_eq!(two.outcome(), Ok(()));
    std::thread::sleep(ms(1000));
    assert_eq!(t.sizes(), before, "no SIGWINCH");
    assert_eq!(t.size(), "30 100");
    let mut want = typed("one");
    want.extend(typed("two"));
    t.expect_input(&want);
}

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

/// The real path: Chat View → Terminal View (typing takes the size) → back to the Chat View
/// (the size returns), then a reply: no further size change.
#[test]
fn reply_after_terminal_view_never_resizes() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    e.desk.attach(&t.id);
    e.desk.resize(&t.id, 100, 30);
    std::thread::sleep(ms(500));
    let view = Arc::new(View::default());
    let live = e
        .phone
        .h
        .open_live(e.host.clone(), t.id.clone(), view.clone())
        .unwrap();
    view.wait_live();
    live.resize(40, 20);
    std::thread::sleep(ms(300));
    assert!(live.input("x".into(), None, e.epoch()));
    wait_until("the phone's size", T, || t.sizes().ends_with("20 40\n"));
    live.close();
    wait_until("the Desktop's size again", T, || {
        t.sizes().ends_with("30 100\n")
    });
    // The agent redraws its composer at the size it has again.
    t.show(t.composer());
    e.wait_ready(&t, Ok(()));
    std::thread::sleep(ms(300));
    let before = t.sizes();
    assert_eq!(e.reply(&t, "after"), Ok(()));
    std::thread::sleep(ms(1000));
    assert_eq!(t.sizes(), before, "no SIGWINCH");
    assert_eq!(t.size(), "30 100");
    let mut want = b"x".to_vec();
    want.extend(typed("after"));
    t.expect_input(&want);
}

#[test]
fn reply_refused_while_needs_you() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    // The phone's list says so: refused here, nothing goes out.
    e.status(&t, AgentStatus::NeedsYou);
    e.listed_where(&t, "needs you", |x| {
        x.agent_status == Some(AgentState::NeedsYou)
    });
    let r = e.sends_nothing(&t, || e.reply(&t, "2"));
    assert_eq!(
        r,
        Err(FfiError::ReplyRefused {
            reason: "needs-you".into(),
            returned: false
        })
    );
    e.status(&t, AgentStatus::Working);
    e.listed_where(&t, "working", |x| {
        x.agent_status == Some(AgentState::Working)
    });
    // A prompt on the screen the phone's list does not show yet (the prompt worker is held
    // before it commits): the Daemon refuses with the same reason.
    e.hold.at(Some(TestPoint::PromptRead));
    t.show("claude-bash-100x30");
    e.wait_ready(&t, Err(SUBMIT_NEEDS_YOU));
    let shown = e.listed(&t).unwrap();
    assert!(shown.prompt.is_none() && shown.agent_status == Some(AgentState::Working));
    assert_eq!(
        e.reply(&t, "1"),
        Err(FfiError::ReplyRefused {
            reason: "needs-you".into(),
            returned: false
        })
    );
    e.hold.at(None);
    t.expect_input(b"");
    // The composer back: a reply is typed.
    t.show(t.composer());
    e.wait_ready(&t, Ok(()));
    e.listed_where(&t, "no prompt", |x| x.prompt.is_none());
    assert_eq!(e.reply(&t, "go on"), Ok(()));
    t.expect_input(&typed("go on"));
}

/// A screen that is not the composer (the model picker): the reply waits on the Host, and is
/// typed once, after the composer shows.
#[test]
fn reply_while_not_ready_queued_then_sent() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    t.show("claude-model-picker");
    e.wait_ready(&t, Err(NOT_YET));
    let r = e.send(&t, "hello");
    r.progress.wait(ReplyProgress::Queued);
    let tid: uuid::Uuid = t.id.parse().unwrap();
    assert_eq!(e.w.srv.as_ref().unwrap().queued_replies(tid), 1);
    std::thread::sleep(ms(300));
    assert!(t.input().is_empty(), "nothing typed while it waits");
    t.show(t.composer());
    let progress = r.progress.clone();
    assert_eq!(r.outcome(), Ok(()));
    assert_eq!(
        progress.seen(),
        vec![ReplyProgress::Queued, ReplyProgress::Typing]
    );
    t.expect_input(&typed("hello"));
}

/// The agent begins needing you while a reply waits: it comes back, nothing typed.
#[test]
fn queued_returned_needs_you() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    t.show("claude-model-picker");
    e.wait_ready(&t, Err(NOT_YET));
    let r = e.send(&t, "later");
    r.progress.wait(ReplyProgress::Queued);
    e.status(&t, AgentStatus::NeedsYou);
    assert_eq!(r.outcome(), returned("needs-you"));
    t.show(t.composer());
    t.expect_input(b"");
}

/// The phone's session ends while its reply waits (the phone sleeps); the agent takes it
/// meanwhile. The next session asks, and the outcome is `Ok`.
#[test]
fn outcome_survives_host_session_drop() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    t.show("claude-model-picker");
    e.wait_ready(&t, Err(NOT_YET));
    let r = e.send(&t, "while away");
    r.progress.wait(ReplyProgress::Queued);
    let old = e.epoch();
    block_on(e.phone.h.disconnect());
    e.phone
        .rec
        .wait("no session", |s| s.hosts[0].session != HostSession::Ready);
    // Typed while the phone is away: the event goes nowhere.
    t.show(t.composer());
    t.expect_input(&typed("while away"));
    assert!(!r.join.is_finished(), "the outcome waits for a session");
    e.phone.connect();
    e.phone.rec.wait("a new session", |s| {
        ready(s) && s.hosts[0].session_epoch > old
    });
    assert_eq!(r.outcome(), Ok(()));
    // Still waiting when the session comes back: its events reach the phone on the new one.
    // (It waits for the agent to take the first: then it is typed.)
    let r = e.send(&t, "second");
    r.progress.wait(ReplyProgress::Queued);
    e.reconnect(&t);
    t.took("while away");
    assert_eq!(r.outcome(), Ok(()));
    let mut want = typed("while away");
    want.extend(typed("second"));
    t.expect_input(&want);
}

/// The Daemon forgets a reply while the phone is away (it is pushed past the dedup horizon:
/// it comes back while the phone is away, then 64 later replies of a Desktop end): the next session's status says `unknown`, and the
/// outcome is indeterminate, never "not sent", and nothing is sent again.
#[test]
fn daemon_forgot_queued_reply_is_indeterminate() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    t.show("claude-model-picker");
    e.wait_ready(&t, Err(NOT_YET));
    let r = e.send(&t, "lost");
    r.progress.wait(ReplyProgress::Queued);
    // The phone away first, so the Daemon's `returned` event cannot reach it.
    let old = e.epoch();
    block_on(e.phone.h.disconnect());
    e.phone
        .rec
        .wait("no session", |s| s.hosts[0].session != HostSession::Ready);
    let tid: uuid::Uuid = t.id.parse().unwrap();
    e.status(&t, AgentStatus::NeedsYou);
    wait_until("the reply returned", T, || {
        e.w.srv.as_ref().unwrap().queued_replies(tid) == 0
    });
    e.status(&t, AgentStatus::Working);
    // 64 replies of a Desktop, each taken back: the ledger's horizon.
    for _ in 0..64 {
        let reply = uuid::Uuid::new_v4();
        let got = e.desk.request(&ClientMsg::TermSubmit {
            terminal: tid,
            reply,
            text: "x".into(),
            files: vec![],
            handled_completion_id: None,
        });
        assert_eq!(got, Ok(serde_json::json!({"state": "queued"})));
        let got = e.desk.request(&ClientMsg::TermSubmitCancel {
            terminal: tid,
            reply,
        });
        assert_eq!(
            got,
            Ok(serde_json::json!({"state": "returned", "reason": "cancelled"}))
        );
    }
    assert!(!r.join.is_finished(), "the outcome waits for a session");
    let submits = e.hold.submits();
    let id = r.id.clone();
    e.phone.connect();
    e.phone.rec.wait("a new session", |s| {
        ready(s) && s.hosts[0].session_epoch > old
    });
    // The original reply's outcome: unknown.
    let got = r.outcome();
    assert_eq!(
        got,
        Err(FfiError::Indeterminate {
            reason: "unknown".into()
        })
    );
    assert!(got.unwrap_err().is_indeterminate());
    // The Daemon knows nothing of that id, and no `term.submit` went out after the reconnect
    // (counted at the Daemon, not on the PTY).
    assert_eq!(e.cancel(&t, &id), Ok(false));
    std::thread::sleep(ms(1000));
    assert_eq!(e.hold.submits(), submits, "nothing was sent again");
}

/// A waiting reply taken back: it comes back `cancelled`, and is never typed.
#[test]
fn cancel_queued_reply() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    t.show("claude-model-picker");
    e.wait_ready(&t, Err(NOT_YET));
    let r = e.send(&t, "never mind");
    r.progress.wait(ReplyProgress::Queued);
    assert_eq!(e.cancel(&t, &r.id), Ok(true));
    let id = r.id.clone();
    assert_eq!(r.outcome(), returned("cancelled"));
    // Again: it stays cancelled (the Daemon's answer is its state).
    assert_eq!(e.cancel(&t, &id), Ok(true));
    t.show(t.composer());
    e.wait_ready(&t, Ok(()));
    t.expect_input(b"");
    // A reply being typed is not taken back: the writer is held in `typing`, Cancel comes
    // before it is let go, and its answer (`typing`, a snapshot) changes nothing.
    e.hold.at(Some(TestPoint::ReplyClaimed));
    let r = e.send(&t, "go");
    // Claimed: `typing` on the Daemon, its writer held.
    e.hold.wait_held();
    let id = r.id.clone();
    assert_eq!(e.cancel(&t, &id), Ok(false));
    e.hold.at(None);
    let progress = r.progress.clone();
    assert_eq!(r.outcome(), Ok(()));
    assert_eq!(progress.seen().last(), Some(&ReplyProgress::Typing));
    t.expect_input(&typed("go"));
    // Sent: still not taken back.
    assert_eq!(e.cancel(&t, &id), Ok(false));
}

/// A waiting reply belongs to the app attachment that sent it. A newer
/// attachment (a reloaded JS runtime) fails the old one's at once; the old attachment's
/// late dispose leaves the new one's alone.
#[test]
fn a_replaced_attachment_fails_only_its_own_replies() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    t.show("claude-model-picker");
    e.wait_ready(&t, Err(NOT_YET));
    let old = e.send(&t, "from the old runtime");
    old.progress.wait(ReplyProgress::Queued);
    let rec = Arc::new(Recorder::default());
    let h2 = RingHandle::open_with(phone_config(e.phone.dir.path()), rec.clone()).unwrap();
    assert_eq!(
        old.outcome(),
        Err(FfiError::Indeterminate {
            reason: "ended".into()
        })
    );
    // The old handle can send no more.
    let late = e.send(&t, "late");
    assert_eq!(
        late.outcome(),
        Err(FfiError::Indeterminate {
            reason: "ended".into()
        })
    );
    let new = e.send_on(&h2, &t, "from the new runtime");
    new.progress.wait(ReplyProgress::Queued);
    e.phone.h.dispose();
    std::thread::sleep(ms(300));
    assert!(
        !new.join.is_finished(),
        "the new attachment's reply still waits"
    );
    assert_eq!(
        block_on(h2.cancel_reply(e.host.clone(), t.id.clone(), new.id.clone())),
        Ok(true)
    );
    assert_eq!(new.outcome(), returned("cancelled"));
    h2.dispose();
}

/// The Daemon's text for "not the composer" (ottiri-host `terminal::NOT_YET`; no longer on the
/// wire: it queues the reply).
const NOT_YET: &str = "agent does not accept pasted input yet";

#[test]
fn reply_stale_epoch_sends_nothing() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let old = e.epoch();
    block_on(e.phone.h.disconnect());
    e.phone.connect();
    e.phone.rec.wait("a new session", |s| {
        ready(s) && s.hosts[0].session_epoch > old
    });
    e.listed_where(&t, "listed again", |_| true);
    let r = e.sends_nothing(&t, || e.reply_at(&t, "late", old));
    assert_eq!(
        r,
        Err(FfiError::Stale {
            reason: "session".into()
        })
    );
    t.expect_input(b"");
    assert_eq!(e.reply(&t, "now"), Ok(()));
    t.expect_input(&typed("now"));
}

#[test]
fn reply_unsupported_without_capability() {
    let mut e = env(true);
    let t = e.open("claude", "web");
    let s = e
        .phone
        .rec
        .wait("features", |s| ready(s) && s.hosts[0].features.is_some());
    assert!(!s.hosts[0].features.unwrap().reply);
    let r = e.sends_nothing(&t, || e.reply(&t, "hello"));
    assert_eq!(
        r,
        Err(FfiError::Unsupported {
            capability: "term.submit".into()
        })
    );
    t.expect_input(b"");
}

/// The reply is admitted, and the session ends before its answer: "sent, outcome unknown".
#[test]
fn reply_unanswered_is_indeterminate() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    e.hold.at(Some(TestPoint::ReplyQueued));
    let r = e.send(&t, "maybe");
    e.hold.wait_held();
    // The phone's session ends while the Daemon holds the answer back.
    block_on(e.phone.h.disconnect());
    let got = r.outcome();
    assert_eq!(
        got,
        Err(FfiError::Indeterminate {
            reason: "ended".into()
        })
    );
    assert!(got.unwrap_err().is_indeterminate());
    e.hold.at(None);
}

// ---- Photos -----------------------------------------------------------------------

/// A segment `FF m` with `body` (the length is added).
fn seg(m: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, m];
    v.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(body);
    v
}

const JFIF: &[u8] = b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0";

/// A small JPEG as the phone's re-encode produces it, without metadata, with `data` bytes
/// of scan data: what reaches the Host.
fn clean_jpeg(data: usize) -> Vec<u8> {
    let mut j = vec![0xFF, 0xD8];
    j.extend(seg(0xE0, JFIF));
    j.extend(seg(0xDB, &[0u8; 65]));
    j.extend(seg(0xC0, b"\x08\0\x10\0\x10\x01\x01\x11\0"));
    j.extend(seg(0xC4, &[0u8; 20]));
    j.extend(seg(0xDA, b"\x01\x01\0\0\x3f\0"));
    j.extend(std::iter::repeat_n(0x42u8, data));
    j.extend([0xFF, 0xD9]);
    j
}

/// [`clean_jpeg`] as a camera writes it: EXIF with a GPS position, XMP and a comment before
/// the image, and a payload after its end.
fn camera_jpeg(data: usize) -> Vec<u8> {
    let clean = clean_jpeg(data);
    let app0 = 2 + seg(0xE0, JFIF).len();
    let mut j = clean[..app0].to_vec();
    j.extend(seg(
        0xE1,
        b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x88\x25\0\x04\0\0\0\x01\0\0\0\x1aGPS 48.2082N 16.3738E",
    ));
    j.extend(seg(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>"));
    j.extend(seg(0xFE, b"taken at home"));
    j.extend_from_slice(&clean[app0..]);
    j.extend(b"trailing vendor data");
    j
}

fn b64(b: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// `text` as one bracketed paste.
fn pasted(text: &str) -> Vec<u8> {
    let mut v = b"\x1b[200~".to_vec();
    v.extend_from_slice(text.as_bytes());
    v.extend_from_slice(b"\x1b[201~");
    v
}

impl Term {
    /// Waits for the first bracketed paste the fake read, and returns its text.
    fn wait_paste(&self) -> String {
        let deadline = Instant::now() + T;
        loop {
            let input = self.input();
            if let Some(rest) = input.strip_prefix(b"\x1b[200~") {
                if let Some(end) = rest.windows(6).position(|w| w == b"\x1b[201~") {
                    return String::from_utf8(rest[..end].to_vec()).unwrap();
                }
            }
            assert!(Instant::now() < deadline, "no paste: {input:?}");
            std::thread::sleep(ms(20));
        }
    }
}

impl Env {
    /// The Daemon's drop directory (`save_dropped_file`).
    fn drop_dir(&self) -> PathBuf {
        self.w.home.paths().tmp.join("ottiri-clipboard")
    }

    fn dropped(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.drop_dir())
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    }

    /// A reply with `photo` to `t`, on a thread of its own (it waits for the agent).
    fn photo_reply(
        &self,
        t: &Term,
        text: &str,
        photo: &[u8],
    ) -> std::thread::JoinHandle<Result<(), FfiError>> {
        let (h, host, id, epoch) = (
            self.phone.h.clone(),
            self.host.clone(),
            t.id.clone(),
            self.epoch(),
        );
        let (text, photo) = (text.to_string(), b64(photo));
        std::thread::spawn(move || {
            block_on(h.send_reply(
                host,
                id,
                text,
                Some(photo),
                epoch,
                None,
                ottiri_ffi::new_reply_id().unwrap(),
                Arc::new(Progress::default()),
            ))
        })
    }

    fn features(&self) -> ottiri_ffi::HostFeatures {
        let s = self
            .phone
            .rec
            .wait("features", |s| ready(s) && s.hosts[0].features.is_some());
        s.hosts[0].features.unwrap()
    }
}

/// Acceptance 1: the photo lands in the Host's private drop directory without its
/// metadata, and the agent gets its path as a paste of its own, then the caption and Enter.
#[test]
fn photo_lands_in_drop_dir_and_path_reaches_agent() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    assert!(e.features().photo);
    let r = e.photo_reply(&t, "what is this", &camera_jpeg(5000));
    let path = t.wait_paste();
    // The Daemon waits for the agent to show the image attached before it goes on.
    t.expect_input(&pasted(&path));
    t.show("claude-composer-image");
    assert_eq!(r.join().unwrap(), Ok(()));
    let mut want = pasted(&path);
    want.push(b' ');
    want.extend(typed("what is this"));
    t.expect_input(&want);
    // In the drop directory, private to the Daemon's user, without the camera's metadata.
    let file = PathBuf::from(&path);
    let dir = e.drop_dir().canonicalize().unwrap();
    assert_eq!(file.parent().unwrap(), dir);
    assert_eq!(e.dropped().len(), 1);
    assert!(file
        .file_name()
        .unwrap()
        .to_string_lossy()
        .ends_with("photo.jpg"));
    let saved = std::fs::read(&file).unwrap();
    assert_eq!(saved, clean_jpeg(5000));
    for secret in [
        &b"Exif\0\0"[..],
        b"GPS",
        b"xmpmeta",
        b"taken at home",
        b"vendor",
    ] {
        assert!(!has(&saved, secret), "{}", String::from_utf8_lossy(secret));
    }
    use std::os::unix::fs::PermissionsExt;
    let private = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o077 == 0;
    // The Daemon's temp dir (0700) holds the drop directory; the file is its owner's only.
    assert!(private(dir.parent().unwrap()) && private(&file));

    // Codex, without a caption: the path, then Enter.
    let c = e.open("codex", "api");
    let r = e.photo_reply(&c, " \n", &camera_jpeg(100));
    let path = c.wait_paste();
    c.show("codex-composer-image");
    assert_eq!(r.join().unwrap(), Ok(()));
    let mut want = pasted(&path);
    want.extend(b" \r");
    c.expect_input(&want);
    assert_eq!(std::fs::read(&path).unwrap(), clean_jpeg(100));
}

/// A Host without `term.submit-files` (an older Daemon would ignore the files): refused
/// here, nothing uploaded; text replies still go.
#[test]
fn photo_unsupported_without_capability() {
    let mut e = env_hiding(&["term.submit-files"]);
    let t = e.open("claude", "web");
    let f = e.features();
    assert!(f.reply && !f.photo);
    let r = e.sends_nothing(&t, || {
        e.photo_reply(&t, "look", &camera_jpeg(100)).join().unwrap()
    });
    assert_eq!(
        r,
        Err(FfiError::Unsupported {
            capability: "term.submit-files".into()
        })
    );
    assert!(e.dropped().is_empty());
    t.expect_input(b"");
    assert_eq!(e.reply(&t, "text only"), Ok(()));
    t.expect_input(&typed("text only"));
}

/// The upload reached the Host and its answer never came: nothing was typed into the agent,
/// so the reply was not sent (safe to try again), never "couldn't confirm".
#[test]
fn photo_upload_unanswered_is_not_indeterminate() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let me = e.phone.rec.last().unwrap().me.unwrap().sign_key;
    let me = ottiri_protocol::ring::SignKey::parse(&me).unwrap();
    // The Relay drops everything to the phone from here on.
    let drop_all: ottiri_protocol::ring::relay::test_relay::Tamper =
        Box::new(|_, _| ottiri_protocol::ring::relay::test_relay::Verdict::Deliver(vec![]));
    e.w.relay.tamper(&e.w.ring_id(), &me, Some(drop_all));
    let r = e.photo_reply(&t, "look", &camera_jpeg(100));
    wait_until("the upload saved on the Host", T, || e.dropped().len() == 1);
    block_on(e.phone.h.disconnect());
    let got = r.join().unwrap();
    assert_eq!(got, Err(FfiError::HostOffline));
    assert!(!got.unwrap_err().is_indeterminate());
    t.expect_input(b"");
}

/// A pull to refresh never ends a session whose answers are only late behind a photo, also when
/// the photo starts after the pull has asked the Host.
#[test]
fn a_refresh_leaves_a_session_alone_that_uploads() {
    use ottiri_protocol::ring::relay::test_relay::{Tamper, Verdict};
    let mut e = env(false);
    let t = e.open("claude", "web");
    let (h, epoch) = (e.phone.h.clone(), e.epoch());
    let me = e.phone.rec.last().unwrap().me.unwrap().sign_key;
    let me = ottiri_protocol::ring::SignKey::parse(&me).unwrap();
    // The Relay itself answers; what the Host says does not arrive in time.
    let late: Tamper = Box::new(|_, _| Verdict::Deliver(vec![]));
    e.w.relay.tamper(&e.w.ring_id(), &me, Some(late));
    e.w.relay.record_payloads(true);
    let refresh = std::thread::spawn(move || block_on(h.refresh()));
    wait_until("the question to the Host", T, || {
        e.w.relay.recorded_attempts().iter().any(|a| a.0 == me)
    });
    assert!(!refresh.is_finished());
    let photo = e.photo_reply(&t, "look", &camera_jpeg(1_000_000));
    refresh.join().unwrap();
    assert_eq!(e.dropped().len(), 1, "the photo went out meanwhile");
    let s = e.phone.h.snapshot();
    assert!(ready(&s), "{:?}", s.hosts[0].session);
    assert_eq!(s.hosts[0].session_epoch, epoch);
    block_on(e.phone.h.disconnect());
    let _ = photo.join().unwrap();
}

/// Over 2 MiB once cleaned, or not a JPEG: refused on the phone, nothing goes out.
#[test]
fn oversized_photo_refused_before_upload() {
    let mut e = env(false);
    let t = e.open("claude", "web");
    let limit = 2 * 1024 * 1024;
    let over = clean_jpeg(limit);
    assert!(over.len() > limit);
    let r = e.sends_nothing(&t, || e.photo_reply(&t, "look", &over).join().unwrap());
    assert_eq!(
        r,
        Err(FfiError::InvalidReply {
            reason: "photo-too-large".into()
        })
    );
    let r = e.sends_nothing(&t, || {
        e.photo_reply(&t, "look", b"\x89PNG\r\n\x1a\nxx")
            .join()
            .unwrap()
    });
    assert_eq!(
        r,
        Err(FfiError::InvalidReply {
            reason: "photo".into()
        })
    );
    assert!(e.dropped().is_empty());
    t.expect_input(b"");
}

#[test]
fn completion_attention_send_and_photo_keep_observation_through_queued_await() {
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };
    for photo in [None, Some(b64(&camera_jpeg(100)))] {
        let has_photo = photo.is_some();
        let hold = Arc::new(Mutex::new(()));
        let h2 = hold.clone();
        let mut e = env_with_phone(&["notice"], move |c| c.channel_hold = Some(h2));
        let t = e.open("claude", "web");
        let finish = |e: &mut Env| {
            e.status(&t, AgentStatus::Working);
            e.phone.rec.wait("working", |s| {
                s.hosts[0]
                    .terminals
                    .iter()
                    .any(|v| v.id == t.id && v.agent_status == Some(AgentState::Working))
            });
            e.status(&t, AgentStatus::Finished);
            let s = e.phone.rec.wait("unread", |s| {
                s.hosts[0]
                    .terminals
                    .iter()
                    .any(|v| v.id == t.id && v.unread)
            });
            s.hosts[0]
                .terminals
                .iter()
                .find(|v| v.id == t.id)
                .unwrap()
                .completion_attention
                .as_ref()
                .unwrap()
                .completion_id
                .clone()
        };
        let f = finish(&mut e);
        let held = hold.lock().unwrap();
        let handle = e.phone.h.clone();
        let mut send = Box::pin(handle.send_reply(
            e.host.clone(),
            t.id.clone(),
            "actual user text".into(),
            photo,
            e.epoch(),
            Some(f.clone()),
            ottiri_ffi::new_reply_id().unwrap(),
            Arc::new(Progress::default()),
        ));
        let waker = Waker::noop();
        assert!(matches!(
            send.as_mut().poll(&mut Context::from_waker(waker)),
            Poll::Pending
        ));
        // Core now knows g before the queued Send or photo upload can leave the writer.
        let g = finish(&mut e);
        assert_ne!(f, g);
        drop(held);
        let result = std::thread::scope(|scope| {
            let sent = scope.spawn(|| block_on(send));
            if has_photo {
                t.wait_paste();
                t.show("claude-composer-image");
            }
            sent.join().unwrap()
        });
        assert_eq!(result, Ok(()));
        assert!(t.input().ends_with(&typed("actual user text")));
        let current = e.listed(&t).unwrap();
        assert_eq!(current.completion_attention.unwrap().completion_id, g);
        assert!(
            current.unread,
            "old Send observation must not become the post-await token"
        );
    }
}
