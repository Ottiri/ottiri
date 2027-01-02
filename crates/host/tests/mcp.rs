//! `ottirid mcp` as real processes against a real `ottirid serve` with its
//! own home (ADR-0012): a fake agent runs the commands in its own Terminal, the Daemon binds
//! it by session, and a second fake agent receives what it sends. Never the user's Daemon.
//!
//! The fake `claude` sources the project's `agent.sh` (see `common::shared_fake_agents`): raw
//! tty, every byte read appended to `input.bin`, control files `ctl.<n>` run in order. The
//! test process is no Terminal, so what it runs through `ottirid mcp` is the user.

mod common;

use common::*;
use ottiri_core::agent_status::AgentStatus;
use ottiri_protocol::agent_control::{RightsChange, TerminalRef};
use ottiri_protocol::msg::{ClientMsg, OpenSpec};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

const AGENT: &str = r#"exec 3<&0
stty raw -echo
cat <&3 >> input.bin &
echo $! >> pids.log
echo "$OTTIRI_TERMINAL_ID $OTTIRI_TERMINAL_KEY" > terminal.id
: > started
n=0
while :; do
  if [ -f "ctl.$n" ]; then . "./ctl.$n"; : > "ack.$n"; n=$((n + 1)); else sleep 0.02; fi
done
"#;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/prompts")
        .join(format!("{name}.raw"))
}

fn claude_lines(texts: &[(&str, &str)]) -> String {
    let mut s = String::new();
    let mut parent = Value::Null;
    for (i, (role, text)) in texts.iter().enumerate() {
        let uuid = format!("00000000-0000-0000-0000-{i:012}");
        let content = if *role == "user" {
            json!(text)
        } else {
            json!([{"type": "text", "text": text}])
        };
        s.push_str(
            &json!({
                "type": role, "uuid": uuid, "parentUuid": parent,
                "timestamp": "2026-12-10T10:00:00Z",
                "message": {"role": role, "content": content},
            })
            .to_string(),
        );
        s.push('\n');
        parent = json!(uuid);
    }
    s
}

struct Term {
    id: Uuid,
    cwd: PathBuf,
}

impl Term {
    fn id8(&self) -> String {
        self.id.to_string()[..8].to_string()
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.cwd.join(name)).unwrap_or_default()
    }

    /// Wait for `name` to exist and be non-empty, and return it.
    fn wait_file(&self, name: &str, within: Duration) -> String {
        let deadline = Instant::now() + within;
        loop {
            let s = self.file(name);
            if !s.trim().is_empty() {
                return s;
            }
            assert!(
                Instant::now() < deadline,
                "no {name} in {}",
                self.cwd.display()
            );
            std::thread::sleep(ms(20));
        }
    }

    fn input(&self) -> String {
        String::from_utf8_lossy(&fs::read(self.cwd.join("input.bin")).unwrap_or_default())
            .into_owned()
    }

    fn wait_input(&self, needle: &str) {
        let deadline = Instant::now() + T;
        while !self.input().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "{needle:?} never typed; got {:?}",
                self.input()
            );
            std::thread::sleep(ms(20));
        }
    }

    /// Run `line` in this Terminal's shell, as its own process in its own session.
    fn run(&self, line: &str) {
        let n = (0..)
            .find(|n| !self.cwd.join(format!("ctl.{n}")).exists())
            .unwrap();
        let tmp = self.cwd.join(format!(".ctl.{n}"));
        fs::write(&tmp, format!("{line}\n")).unwrap();
        fs::rename(&tmp, self.cwd.join(format!("ctl.{n}"))).unwrap();
        let ack = self.cwd.join(format!("ack.{n}"));
        let deadline = Instant::now() + T;
        while !ack.exists() {
            assert!(Instant::now() < deadline, "{line:?} not run");
            std::thread::sleep(ms(10));
        }
    }

    /// Calls a tool as this Terminal's agent.
    fn mcp(&self, name: &str, args: Value) -> Result<Value, Value> {
        terminal_mcp(|line| self.run(line), &self.cwd, name, args)
    }

    /// `(<id>.<run>, <key>)` as its environment holds them.
    fn claim(&self) -> (String, String) {
        let s = self.wait_file("terminal.id", T);
        let (id, key) = s.trim().split_once(' ').unwrap();
        (id.to_string(), key.to_string())
    }
}

/// `ottirid` as a command that reaches only the test's own Daemon: a developer's shell may
/// itself be an Ottiri Terminal, whose environment names another Daemon and Terminal.
fn cmd(h: &TestHome) -> Command {
    let mut c = bin_cmd(h);
    for k in [
        "OTTIRI_EVENT_SOCKET",
        "OTTIRI_TERMINAL_ID",
        "OTTIRI_TERMINAL_KEY",
        "OTTIRI_EVENT_EXE",
    ] {
        c.env_remove(k);
    }
    c
}

struct World {
    h: TestHome,
    serve: Option<ServeProc>,
    desk: Client,
    reapers: Vec<FakeReaper>,
    n: usize,
}

impl World {
    fn new() -> World {
        shared_fake_agents();
        let h = TestHome::new();
        std::env::remove_var("OTTIRI_EVENT_SOCKET");
        std::env::remove_var("OTTIRI_TERMINAL_ID");
        std::env::remove_var("OTTIRI_TERMINAL_KEY");
        let serve = World::serve(&h);
        let mut desk = Client::connect(&h.paths().socket);
        desk.hello(range(1, 1));
        World {
            h,
            serve: Some(serve),
            desk,
            reapers: vec![],
            n: 0,
        }
    }

    fn serve(h: &TestHome) -> ServeProc {
        ServeProc::start(
            h,
            &[
                ("OTTIRI_EVENT_EXE", bin()),
                // The fake agents echo nothing of a paste.
                ("OTTIRID_TEST_SUBMIT_SETTLE", "off"),
            ],
        )
    }

    /// SIGKILL the Daemon (no cleanup at all) and start it again on the same home.
    fn crash_and_restart(&mut self) {
        let mut s = self.serve.take().unwrap();
        unsafe { libc::kill(s.pid(), libc::SIGKILL) };
        assert!(s.wait_exit(T).is_some());
        self.serve = Some(World::serve(&self.h));
        self.desk = Client::connect(&self.h.paths().socket);
        self.desk.hello(range(1, 1));
    }

    /// A Claude Terminal with its composer showing, and a conversation file `lines`.
    fn agent(&mut self, lines: &[(&str, &str)]) -> Term {
        self.n += 1;
        let cwd = self.h.project(&format!("p{}", self.n));
        fs::write(cwd.join("agent.sh"), AGENT).unwrap();
        let sid = Uuid::new_v4().to_string();
        make_jsonl(&self.h, &cwd, &sid);
        if !lines.is_empty() {
            let file = self
                .h
                .home()
                .join(".claude/projects")
                .join(ottiri_core::claude::encode_project_name(
                    &cwd.to_string_lossy(),
                ))
                .join(format!("{sid}.jsonl"));
            fs::write(file, claude_lines(lines)).unwrap();
        }
        self.reapers.push(FakeReaper(cwd.join("pids.log")));
        let id = Uuid::new_v4();
        self.desk
            .request(&ClientMsg::TermOpen {
                spec: OpenSpec {
                    terminal: id,
                    launch: claude_spec(&cwd, Some(&sid)),
                    // The prompt fixtures are drawn for this size.
                    cols: 100,
                    rows: 30,
                    meta: Default::default(),
                    first_message: None,
                    adopt_existing: false,
                },
            })
            .unwrap();
        let t = Term { id, cwd };
        let deadline = Instant::now() + T;
        while !t.cwd.join("started").exists() {
            assert!(Instant::now() < deadline, "the fake agent did not start");
            std::thread::sleep(ms(20));
        }
        t.run(&format!(
            "cat '{}'; printf '\\033[?2004h'",
            fixture("claude-composer-idle").display()
        ));
        t
    }

    fn status(&mut self, t: &Term, s: AgentStatus) {
        let run: u64 = t.claim().0.rsplit_once('.').unwrap().1.parse().unwrap();
        self.desk
            .request(&ClientMsg::TermEvent {
                terminal: t.id,
                run,
                status: s,
                session_id: None,
                session_reason: None,
                session_incarnation: None,
                session_seq: None,
                link_only: false,
                session_cwd: None,
                background: Vec::new(),
                aside: false,
                turn: None,
            })
            .unwrap();
    }

    /// Calls a tool as the user (a child of the test, not of any Terminal).
    fn user(&self, name: &str, args: Value) -> Result<Value, Value> {
        user_mcp(&self.h, name, args)
    }

    /// The user gives `a` a Link to `b`, or takes it back.
    fn link(&self, a: &Term, b: &Term, on: bool) {
        let name = if on {
            "ottiri_link_add"
        } else {
            "ottiri_link_remove"
        };
        self.user(name, json!({"holder": a.id8(), "target": b.id8()}))
            .unwrap();
    }
}

#[test]
fn a_call_inside_a_terminal_binds_by_session() {
    let mut w = World::new();
    let a = w.agent(&[]);
    let x = bin();
    // With its environment, and with the claim stripped: still that Terminal.
    fs::write(a.cwd.join("who"), mcp_call("ottiri_whoami", &json!({}))).unwrap();
    a.run(&format!("'{x}' mcp < who > who1"));
    a.run(&format!(
        "env -u OTTIRI_TERMINAL_ID -u OTTIRI_TERMINAL_KEY '{x}' mcp < who > who2"
    ));
    for f in ["who1", "who2"] {
        let v = mcp_result(&a.file(f)).unwrap();
        assert_eq!(v["kind"], "terminal", "{f}: {v}");
        assert_eq!(v["terminal"], a.id.to_string(), "{f}: {v}");
    }
    // The test process is no Terminal: the user.
    let v = w.user("ottiri_whoami", json!({})).unwrap();
    assert_eq!(v["kind"], "user", "{v}");
}

#[test]
fn send_wait_and_read_between_two_agents() {
    let mut w = World::new();
    let a = w.agent(&[]);
    let b = w.agent(&[("user", "Use mcp"), ("assistant", "PONG")]);
    let send = |text: &str| a.mcp("ottiri_send", json!({"target": b.id8(), "text": text}));

    // Without a Link: refused, nothing typed.
    let e = send("nope").unwrap_err();
    assert_eq!(e["code"], "unknown_terminal", "{e}");
    assert!(!b.input().contains("nope"));

    w.link(&a, &b, true);
    let sent = send("reply with the word PONG").unwrap();
    // B's screen shows the header the Daemon wrote, naming A, then the text.
    b.wait_input("reply with the word PONG");
    let typed = b.input();
    assert!(typed.contains("From Ottiri Terminal"), "{typed:?}");
    assert!(typed.contains(&a.id8()), "{typed:?}");
    assert!(
        typed.find("From Ottiri Terminal") < typed.find("reply with the word PONG"),
        "{typed:?}"
    );

    // A waits for B's answer to that message (in the background of A's shell).
    let wait = json!({"target": b.id8(), "reply": sent["reply"], "timeoutS": 30});
    fs::write(a.cwd.join("wait"), mcp_call("ottiri_wait", &wait)).unwrap();
    a.run(&format!("('{}' mcp < wait > wait.out) &", bin()));
    std::thread::sleep(ms(300));
    w.status(&b, AgentStatus::Working);
    std::thread::sleep(ms(100));
    w.status(&b, AgentStatus::Finished);
    let waited = mcp_result(&a.wait_file("wait.out", Duration::from_secs(15))).unwrap();
    assert_eq!(waited["outcome"], "finished", "{waited}");

    let read = a
        .mcp("ottiri_read", json!({"target": b.id8(), "limit": 3}))
        .unwrap();
    assert!(read["entries"].to_string().contains("PONG"), "{read}");

    // The Link removed: the same send fails again.
    w.link(&a, &b, false);
    let e = send("again").unwrap_err();
    assert_eq!(e["code"], "unknown_terminal", "{e}");
}

/// One agent compacts another and gives it a new session: only with a Link, only between two
/// turns, and `wait` says when it is done and why it was not.
#[test]
fn an_agent_compacts_another_and_starts_its_new_session() {
    let mut w = World::new();
    let a = w.agent(&[]);
    let b = w.agent(&[("user", "Fix it"), ("assistant", "Done")]);
    let run = |args: Value| {
        let mut all = json!({"target": b.id8()});
        for (k, v) in args.as_object().unwrap() {
            all[k] = v.clone();
        }
        a.mcp("ottiri_command", all)
    };
    let refused = |args: Value| run(args).unwrap_err()["code"].clone();
    let compact = || json!({"command": "compact"});
    assert_eq!(refused(compact()), "unknown_terminal");
    w.link(&a, &b, true);
    w.status(&b, AgentStatus::Working);
    assert_eq!(refused(compact()), "busy");
    w.status(&b, AgentStatus::NeedsYou);
    assert_eq!(refused(compact()), "needs_you");
    w.status(&b, AgentStatus::Finished);
    assert!(!b.input().contains("/compact"));

    let dir = w.h.home().join(".claude/projects");
    let dir = dir.join(ottiri_core::claude::encode_project_name(
        &b.cwd.to_string_lossy(),
    ));
    let session = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let says = |text: &str| {
        let mut f = fs::OpenOptions::new().append(true).open(&session).unwrap();
        writeln!(f, "{}", json!({"type": "system", "content": text})).unwrap();
    };
    let took = |shown: &str| composer_takes(|line| b.run(line), &b.cwd, shown);
    let wait = |reply: &Value| {
        let args = json!({"target": b.id8(), "reply": reply, "timeoutS": 1});
        a.mcp("ottiri_wait", args).unwrap()
    };
    // Its words stay one line, so that they cannot be a message of their own.
    let sent = run(json!({"command": "compact", "keep": "the plan\n/model x"})).unwrap();
    assert_eq!(sent["state"], "sent", "{sent}");
    b.wait_input("/compact the plan /model x");
    took("/compact the plan /model x");
    assert!(!b.input().contains("From Ottiri"), "{:?}", b.input());
    assert_eq!(wait(&sent["reply"])["done"], false);
    says("<local-command-stdout>Compacted</local-command-stdout>");
    let done = wait(&sent["reply"]);
    assert_eq!(done["outcome"], "finished", "{done}");
    assert_eq!(done.get("error"), None, "{done}");

    let sent = run(compact()).unwrap();
    took("/compact");
    // The one before it still runs.
    assert_eq!(refused(json!({"command": "new-session"})), "busy");
    says("<local-command-stderr>Error: No messages to compact</local-command-stderr>");
    let done = wait(&sent["reply"]);
    assert_eq!(done["error"], "No messages to compact", "{done}");

    let sent = run(json!({"command": "new-session"})).unwrap();
    b.wait_input("/clear");
    took("/clear");
    assert_eq!(wait(&sent["reply"])["done"], false);
    let new = Uuid::new_v4().to_string();
    make_jsonl(&w.h, &b.cwd, &new);
    let run_no = b.claim().0.rsplit_once('.').unwrap().1.parse().unwrap();
    w.desk
        .request(&ClientMsg::TermEvent {
            terminal: b.id,
            run: run_no,
            status: AgentStatus::Working,
            session_id: Some(new),
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: true,
            session_cwd: Some(b.cwd.to_string_lossy().into_owned()),
            background: Vec::new(),
            aside: false,
            turn: None,
        })
        .unwrap();
    let done = wait(&sent["reply"]);
    assert_eq!(done["outcome"], "finished", "{done}");

    // An agent that ends its turn without a word about the compaction did not do it.
    let sent = run(compact()).unwrap();
    took("/compact");
    w.status(&b, AgentStatus::Working);
    w.status(&b, AgentStatus::Finished);
    let done = wait(&sent["reply"]);
    assert_eq!(done["outcome"], "finished", "{done}");
    assert!(done["error"].is_string(), "{done}");

    // A whole turn while the command waits behind a draft: the conversation has gone on.
    let idle = fs::read_to_string(fixture("claude-composer-idle")).unwrap();
    let draft = idle.replace("\u{276f} \r\n", "\u{276f} go on\r\n");
    fs::write(b.cwd.join("draft"), draft).unwrap();
    b.run("cat draft");
    let typed = b.input();
    let args = json!({"target": b.id8(), "command": "new-session"});
    fs::write(a.cwd.join("late"), mcp_call("ottiri_command", &args)).unwrap();
    a.run(&format!("('{}' mcp < late > late.out) &", bin()));
    std::thread::sleep(ms(1000));
    w.status(&b, AgentStatus::Working);
    w.status(&b, AgentStatus::Finished);
    fs::write(b.cwd.join("drawn"), &idle).unwrap();
    b.run("cat drawn");
    let late = mcp_result(&a.wait_file("late.out", Duration::from_secs(15)));
    assert_eq!(late.unwrap_err()["code"], "busy");
    assert_eq!(b.input(), typed);

    // The Link goes with the Terminal, not with its session.
    a.mcp(
        "ottiri_send",
        json!({"target": b.id8(), "text": "next task"}),
    )
    .unwrap();
    b.wait_input("next task");
}

/// A message accepted before the Daemon was killed: after its restart a wait for the reply
/// says it was lost (it may not have been typed), while an id the Daemon never gave stays
/// unknown.
#[test]
fn a_reply_from_before_a_daemon_crash_is_lost_not_unknown() {
    let mut w = World::new();
    let b = w.agent(&[]);
    let send = |w: &World, text: &str| {
        w.user("ottiri_send", json!({"target": b.id8(), "text": text}))
            .unwrap()["reply"]
            .clone()
    };
    let wait = |w: &World, reply: &Value| {
        w.user(
            "ottiri_wait",
            json!({"target": b.id8(), "reply": reply, "timeoutS": 1}),
        )
    };
    let reply = send(&w, "are you there");
    // Known before the crash.
    assert_eq!(wait(&w, &reply).unwrap()["done"], false);

    w.crash_and_restart();
    let deadline = Instant::now() + T;
    let e = loop {
        let e = wait(&w, &reply).unwrap_err();
        if e["code"] != "unknown_terminal" || Instant::now() > deadline {
            break e;
        }
        std::thread::sleep(ms(100));
    };
    assert_eq!(e["code"], "reply_lost", "{e}");
    assert_eq!(
        e["message"],
        "The Daemon restarted before this message was confirmed. It may not have been typed: check with read.",
        "{e}"
    );
    let e = wait(&w, &json!(Uuid::new_v4())).unwrap_err();
    assert_eq!(e["code"], "unknown_reply", "{e}");

    // A message sent in this run is known again.
    let reply = send(&w, "again");
    assert_eq!(wait(&w, &reply).unwrap()["done"], false);
}

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Every line the server writes, read on a thread of its own.
    out: std::sync::mpsc::Receiver<Value>,
    /// Notifications read while looking for an answer.
    notes: Vec<Value>,
    next: u64,
}

impl Mcp {
    fn start(w: &World, env: &[(&str, &str)]) -> Mcp {
        let mut c = cmd(&w.h);
        c.arg("mcp")
            .env("OTTIRI_EVENT_SOCKET", w.h.paths().socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for (k, v) in env {
            c.env(k, v);
        }
        let mut child = c.spawn().unwrap();
        let stdin = child.stdin.take();
        let mut lines = BufReader::new(child.stdout.take().unwrap());
        let (tx, out) = std::sync::mpsc::channel();
        std::thread::spawn(move || loop {
            let mut s = String::new();
            if lines.read_line(&mut s).unwrap_or(0) == 0 {
                return;
            }
            if tx.send(serde_json::from_str(&s).unwrap()).is_err() {
                return;
            }
        });
        Mcp {
            child,
            stdin,
            out,
            notes: vec![],
            next: 1,
        }
    }

    fn write(&mut self, v: &Value) {
        let w = self.stdin.as_mut().unwrap();
        writeln!(w, "{v}").unwrap();
        w.flush().unwrap();
    }

    /// Send a request, return its id.
    fn req(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn line(&mut self) -> Value {
        self.out
            .recv_timeout(T)
            .expect("ottirid mcp wrote nothing, or closed its output")
    }

    /// The answer to `id`; notifications on the way are kept in `notes`.
    fn answer(&mut self, id: u64) -> Value {
        loop {
            let v = self.line();
            if v.get("id").is_none() {
                self.notes.push(v);
                continue;
            }
            assert_eq!(v["id"], id, "{v}");
            return v;
        }
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        let id = self.req("tools/call", json!({"name": name, "arguments": args}));
        self.answer(id)["result"].clone()
    }

    /// The names `tools/list` gives now.
    fn tools(&mut self) -> Vec<String> {
        let id = self.req("tools/list", json!({}));
        self.answer(id)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// Wait for `notifications/tools/list_changed` (one already read counts).
    fn list_changed(&mut self) {
        let v = if self.notes.is_empty() {
            self.line()
        } else {
            self.notes.remove(0)
        };
        assert_eq!(v["method"], "notifications/tools/list_changed", "{v}");
    }

    /// Nothing more within `d`.
    fn quiet(&mut self, d: Duration) {
        assert!(self.notes.is_empty(), "{:?}", self.notes);
        if let Ok(v) = self.out.recv_timeout(d) {
            panic!("unexpected: {v}");
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_child_process_full_session() {
    let mut w = World::new();
    let a = w.agent(&[]);
    let b = w.agent(&[("user", "Use mcp"), ("assistant", "PONG")]);
    let c = w.agent(&[]);
    let (id, key) = a.claim();
    let mut m = Mcp::start(
        &w,
        &[("OTTIRI_TERMINAL_ID", &id), ("OTTIRI_TERMINAL_KEY", &key)],
    );

    let i = m.req("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
    assert_eq!(m.answer(i)["result"]["serverInfo"]["name"], "ottiri");
    m.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    // No rights yet: only what works for everyone.
    assert_eq!(
        m.tools(),
        [
            "ottiri_whoami",
            "ottiri_notify",
            "ottiri_request",
            "ottiri_terminals",
            "ottiri_send",
            "ottiri_read",
            "ottiri_wait",
            "ottiri_artifact_publish",
            "ottiri_artifact_list",
            "ottiri_artifact_delete"
        ]
    );

    // Bound by the claim: the process is no child of A's shell.
    let who = m.call("ottiri_whoami", json!({}));
    assert_eq!(who["structuredContent"]["kind"], "terminal", "{who}");
    assert_eq!(who["structuredContent"]["terminal"], a.id.to_string());

    // No Link: a Terminal the caller may not see is unknown to it (and says so as a tool
    // result with the code).
    let r = m.call("ottiri_send", json!({"target": b.id8(), "text": "hi"}));
    assert_eq!(r["isError"], true, "{r}");
    assert_eq!(r["structuredContent"]["code"], "unknown_terminal");
    let r = m.call("ottiri_read", json!({"target": c.id8()}));
    assert_eq!(r["structuredContent"]["code"], "unknown_terminal");

    w.link(&a, &b, true);
    m.list_changed();
    let r = m.call(
        "ottiri_send",
        json!({"target": b.id8(), "text": "say PONG"}),
    );
    assert_eq!(r["isError"], false, "{r}");
    let reply = r["structuredContent"]["reply"]
        .as_str()
        .unwrap()
        .to_string();
    b.wait_input("say PONG");
    assert!(b.input().contains("From Ottiri Terminal"));

    // A wait is pending; ping and tools/list are answered meanwhile, then the wait ends.
    let wid = m.req(
        "tools/call",
        json!({"name": "ottiri_wait", "arguments": {"target": b.id8(), "reply": reply, "timeoutS": 20}}),
    );
    std::thread::sleep(ms(300));
    let p = m.req("ping", json!({}));
    assert_eq!(m.answer(p)["result"], json!({}));
    let l = m.req("tools/list", json!({}));
    assert_eq!(m.answer(l)["result"]["tools"].as_array().unwrap().len(), 12);
    w.status(&b, AgentStatus::Working);
    std::thread::sleep(ms(100));
    w.status(&b, AgentStatus::Finished);
    let done = m.answer(wid);
    assert_eq!(
        done["result"]["structuredContent"]["outcome"], "finished",
        "{done}"
    );

    let r = m.call("ottiri_read", json!({"target": b.id8(), "limit": 3}));
    assert!(
        r["content"][0]["text"].as_str().unwrap().contains("PONG"),
        "{r}"
    );

    // A timed-out wait is resumed with its `resume` object.
    let r = m.call(
        "ottiri_wait",
        json!({"target": b.id8(), "after": 99999999999999u64, "timeoutS": 1}),
    );
    assert_eq!(r["structuredContent"]["outcome"], "timeout", "{r}");
    assert_eq!(r["structuredContent"]["done"], false);
    let resume = r["structuredContent"]["resume"].clone();
    let r = m.call("ottiri_wait", json!({"resume": resume, "timeoutS": 1}));
    assert_eq!(r["structuredContent"]["outcome"], "timeout", "{r}");

    // Closing stdin ends the server cleanly.
    drop(m.stdin.take());
    let deadline = Instant::now() + T;
    loop {
        if let Some(s) = m.child.try_wait().unwrap() {
            assert!(s.success());
            break;
        }
        assert!(Instant::now() < deadline, "ottirid mcp did not exit");
        std::thread::sleep(ms(20));
    }
}

/// The tools `ottirid mcp` lists follow the Terminal's rights while it runs:
/// each change is told with `notifications/tools/list_changed`; a tool not listed is still
/// refused by the Daemon as before.
#[test]
fn mcp_tools_follow_the_terminals_rights() {
    let mut w = World::new();
    let a = w.agent(&[]);
    let b = w.agent(&[]);
    let (id, key) = a.claim();
    let mut m = Mcp::start(
        &w,
        &[("OTTIRI_TERMINAL_ID", &id), ("OTTIRI_TERMINAL_KEY", &key)],
    );
    let i = m.req(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
    );
    let init = m.answer(i);
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
    m.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let own = [
        "ottiri_whoami",
        "ottiri_notify",
        "ottiri_request",
        "ottiri_terminals",
        "ottiri_send",
        "ottiri_read",
        "ottiri_wait",
        "ottiri_artifact_publish",
        "ottiri_artifact_list",
        "ottiri_artifact_delete",
    ];
    assert_eq!(m.tools(), own);
    m.quiet(ms(500));

    // Not listed: refused by the Daemon exactly as before.
    let r = m.call(
        "ottiri_open",
        json!({"agent": "claude", "project": a.cwd.to_string_lossy()}),
    );
    assert_eq!(r["structuredContent"]["code"], "no_right", "{r}");
    let r = m.call("ottiri_send", json!({"target": b.id8(), "text": "hi"}));
    assert_eq!(r["structuredContent"]["code"], "unknown_terminal", "{r}");

    // A Link given.
    w.link(&a, &b, true);
    m.list_changed();
    let with_link = [
        "ottiri_whoami",
        "ottiri_notify",
        "ottiri_request",
        "ottiri_terminals",
        "ottiri_send",
        "ottiri_command",
        "ottiri_read",
        "ottiri_wait",
        "ottiri_link_remove",
        "ottiri_artifact_publish",
        "ottiri_artifact_list",
        "ottiri_artifact_delete",
    ];
    assert_eq!(m.tools(), with_link);
    let who = m.call("ottiri_whoami", json!({}));
    assert_eq!(
        who["structuredContent"]["rights"]["links"][0]["target"]["terminal"],
        b.id.to_string(),
        "{who}"
    );

    // Answer prompts on for that Link (the Desktop's change).
    let set = |w: &mut World, change: RightsChange| {
        w.desk
            .request(&ClientMsg::TermRights {
                terminal: a.id,
                change,
            })
            .unwrap();
    };
    set(
        &mut w,
        RightsChange::LinkSetAnswer {
            target: TerminalRef::local(b.id),
            answer_prompts: true,
        },
    );
    m.list_changed();
    assert!(m.tools().contains(&"ottiri_answer".to_string()));

    // Control on: everything.
    set(&mut w, RightsChange::Control { on: true });
    m.list_changed();
    assert_eq!(m.tools().len(), 27);

    // All taken back: the tools go.
    set(&mut w, RightsChange::Control { on: false });
    m.list_changed();
    w.link(&a, &b, false);
    // One or two notifications, as the changes are seen; the list ends with an agent's own tools.
    let deadline = Instant::now() + T;
    loop {
        if m.tools() == own {
            break;
        }
        assert!(Instant::now() < deadline, "the tools never went");
        std::thread::sleep(ms(100));
    }
    let r = m.call("ottiri_read", json!({"target": b.id8()}));
    assert_eq!(r["structuredContent"]["code"], "unknown_terminal", "{r}");
}

/// The Daemon killed while `ottirid mcp` runs: its list falls to what needs no rights (told
/// with `list_changed`), and comes back once the restarted Daemon confirms the caller. Without
/// a claim the fallback is never the user's set.
#[test]
fn mcp_list_falls_back_while_the_daemon_is_gone_and_recovers() {
    let mut w = World::new();
    let mut m = Mcp::start(&w, &[]);
    let i = m.req("initialize", json!({"protocolVersion": "2025-06-18"}));
    m.answer(i);
    m.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let user = m.tools();
    assert_eq!(user.len(), 21, "{user:?}");
    assert!(!user.contains(&"ottiri_request".to_string()));

    let mut s = w.serve.take().unwrap();
    unsafe { libc::kill(s.pid(), libc::SIGKILL) };
    assert!(s.wait_exit(T).is_some());
    m.list_changed();
    assert_eq!(m.tools(), ["ottiri_whoami"]);

    w.serve = Some(World::serve(&w.h));
    m.list_changed();
    assert_eq!(m.tools(), user);
}
