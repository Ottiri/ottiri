//! Scripted agents on one or more Hosts in this process. They are Pi: each step of theirs is a call of
//! the test, so nothing waits for a screen.
#![allow(dead_code)]

use super::common::*;
use ottiri_core::agent_status::AgentStatus;
use ottiri_core::launch::LaunchSpec;
use ottiri_host::server::{Config, Role, ServerHandle};
use ottiri_protocol::agent_control::{AgentOp, CallerClaim, TerminalArg};
use ottiri_protocol::msg::{ClientMsg, Hello, TerminalInfo, TurnFacts};
use ottiri_protocol::notice::{Notice, NoticeKind, NotifyKind, WaitsFor};
use ottiri_protocol::projects::Projects;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

const AGENT: &str = r#"echo "$OTTIRI_TERMINAL_ID $OTTIRI_TERMINAL_KEY" > id.tmp
mv id.tmp terminal.id
"#;

pub struct Host {
    pub h: TestHome,
    srv: Option<ServerHandle>,
    desk: Option<Client>,
}

pub struct Agent {
    pub id: Uuid,
    cwd: PathBuf,
    host: usize,
    /// Another agent writes its own where this one wrote it.
    claim: Option<CallerClaim>,
}

pub struct World {
    pub hosts: Vec<Host>,
    pub agents: Vec<Agent>,
}

/// What an agent was given: each reply id with its text.
pub type Given = Vec<(Uuid, String)>;

pub fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + T;
    loop {
        if let Some(it) = f() {
            return it;
        }
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Host {
    pub fn srv(&self) -> &ServerHandle {
        self.srv.as_ref().unwrap()
    }

    pub fn desk(&mut self) -> &mut Client {
        self.desk.as_mut().unwrap()
    }

    /// Stops, in the middle of everything.
    pub fn stops(&mut self) {
        drop((self.desk.take(), self.srv.take()));
    }

    fn starts(&mut self, tweak: impl Fn(&mut Config)) {
        let srv = start(&self.h, tweak);
        self.desk = Some(Client::in_process(&srv, Role::Desktop));
        self.srv = Some(srv);
    }
}

/// The Project that all agents belong to, in which they may write to each other.
pub fn project() -> Projects {
    let mut list = Projects::default();
    list.create("one", "One", 1).unwrap();
    list.set_talk("one", true, 2).unwrap();
    list
}

impl World {
    /// `n` agents on one Host.
    pub fn new(n: usize, tweak: impl Fn(&mut Config)) -> World {
        World::on(vec![TestHome::new()], &vec![0; n], |_, c| tweak(c))
    }

    /// An agent on each of `hosts`, which are numbers of `homes`.
    pub fn on(homes: Vec<TestHome>, hosts: &[usize], tweak: impl Fn(usize, &mut Config)) -> World {
        shared_fake_agents();
        let hosts_of = homes.into_iter().enumerate().map(|(n, h)| {
            let mut host = Host {
                h,
                srv: None,
                desk: None,
            };
            host.starts(|c| tweak(n, c));
            host
        });
        let mut w = World {
            hosts: hosts_of.collect(),
            agents: Vec::new(),
        };
        for (n, host) in hosts.iter().enumerate() {
            w.opens(*host, &format!("p{n}"));
        }
        w.knows(&project());
        w
    }

    fn opens(&mut self, host: usize, name: &str) {
        let Host { h, desk, .. } = &mut self.hosts[host];
        let (id, cwd) = (Uuid::new_v4(), h.project(name));
        fs::write(cwd.join("agent.sh"), AGENT).unwrap();
        let spec = LaunchSpec {
            agent: Some("pi".into()),
            shell_mode: Some("claude".into()),
            cwd: cwd.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let desk = desk.as_mut().unwrap();
        desk.open(id, spec);
        let meta = json!({ "project": "one" }).as_object().cloned();
        let put = ClientMsg::TermUpdate {
            terminal: id,
            session_id: None,
            meta,
        };
        desk.request(&put).unwrap();
        self.agents.push(Agent {
            id,
            cwd,
            host,
            claim: None,
        });
        self.looks(self.agents.len() - 1, &[]);
    }

    /// Agent `a` opens another one with a first message, in the folder of `b` and on its Host.
    pub fn opens_on(&mut self, a: usize, b: usize, message: &str) {
        self.agents[b].claim = Some(self.claim(b));
        let Agent { cwd, host, .. } = &self.agents[b];
        let (cwd, host) = (cwd.clone(), *host);
        claude_history(&self.hosts[host].h, &cwd, &Uuid::new_v4().to_string());
        _ = fs::remove_file(cwd.join("terminal.id"));
        let open = AgentOp::OpenOn {
            host: self.target(a, b).host.unwrap(),
            agent: "pi".into(),
            project: cwd.to_string_lossy().into_owned(),
            params: vec![],
            first_message: Some(message.into()),
            skip_permissions: None,
            in_project: None,
            role: None,
            chosen: None,
            letter: None,
        };
        let opened = self.op(a, open).unwrap();
        let id = opened["terminal"].as_str().unwrap().parse().unwrap();
        self.agents.push(Agent {
            id,
            cwd,
            host,
            claim: None,
        });
    }

    /// Each Host has this list of Projects.
    pub fn knows(&mut self, list: &Projects) {
        for host in &mut self.hosts {
            let list = json!({ "list": list });
            host.desk().call("projects_merge", list).unwrap();
        }
    }

    pub fn desk(&mut self, a: usize) -> &mut Client {
        self.hosts[self.agents[a].host].desk()
    }

    fn srv(&self, a: usize) -> &ServerHandle {
        self.hosts[self.agents[a].host].srv()
    }

    /// The Terminals of the Host of agent `a`.
    pub fn listed(&self, a: usize) -> Vec<TerminalInfo> {
        let mut c = Client::in_process_raw(self.srv(a), Role::Desktop);
        c.hello(range(1, 1)).1
    }

    pub fn claim(&self, a: usize) -> CallerClaim {
        let Agent { id, cwd, claim, .. } = &self.agents[a];
        if let Some(claim) = claim {
            return claim.clone();
        }
        until("the agent starts", || {
            let text = fs::read_to_string(cwd.join("terminal.id")).ok()?;
            let (name, key) = text.trim().split_once(' ')?;
            let run = name.split_once('.')?.1.parse().ok()?;
            Some(CallerClaim {
                terminal: *id,
                run,
                key: key.to_string(),
            })
        })
    }

    pub fn op(&self, a: usize, op: AgentOp) -> Result<Value, String> {
        self.asking(a, op)()
    }

    /// The same, for another thread.
    pub fn asking(&self, a: usize, op: AgentOp) -> impl FnOnce() -> Result<Value, String> + Send {
        let mut c = Client::in_process_raw(self.srv(a), Role::Desktop);
        let hello = Hello {
            protocol: range(1, 1),
            version: "test".into(),
            capabilities: vec!["agent.surface".into()],
            build: None,
        };
        c.send(&ClientMsg::Hello(hello), None);
        let caller = Some(self.claim(a));
        move || c.request(&ClientMsg::AgentOp { caller, op })
    }

    /// The agent's extension asks for what waits, and says that it has `taken` those before.
    pub fn looks(&self, a: usize, taken: &[Uuid]) -> Given {
        let look = AgentOp::Inbox {
            fresh: false,
            taken: taken.to_vec(),
            refused: vec![],
            timeout_s: Some(0),
            commands: Some(vec![]),
        };
        let got = self.op(a, look).unwrap();
        let all = got["messages"].as_array().unwrap().iter();
        let read = |m: &Value| {
            let id = m["reply"].as_str().unwrap().parse().unwrap();
            (id, m["text"].as_str().unwrap_or_default().to_string())
        };
        all.map(read).collect()
    }

    /// The program of the agent starts again in its Terminal: what waited for it comes back.
    pub fn starts_again(&self, a: usize) {
        let look = AgentOp::Inbox {
            fresh: true,
            taken: vec![],
            refused: vec![],
            timeout_s: Some(0),
            commands: Some(vec![]),
        };
        assert_eq!(self.op(a, look).unwrap()["messages"], json!([]));
    }

    /// Nothing comes for agent `a`, for longer than its Host needs to tell it that a message came back.
    pub fn hears_nothing(&self, a: usize, why: &str) {
        let end = Instant::now() + Duration::from_secs(6);
        while Instant::now() < end {
            assert_eq!(self.looks(a, &[]), [], "{why}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn hook(&mut self, a: usize, status: AgentStatus, turn: TurnFacts) {
        let claim = self.claim(a);
        let event = ClientMsg::TermEvent {
            terminal: claim.terminal,
            run: claim.run,
            status,
            session_id: None,
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: false,
            session_cwd: None,
            background: Vec::new(),
            aside: false,
            turn: Some(turn),
        };
        self.desk(a).request(&event).unwrap();
    }

    /// The agent takes what waits and begins a turn with it: what it reads in it.
    pub fn begins(&mut self, a: usize) -> Vec<String> {
        let mut read = Vec::new();
        let mut taken = Vec::new();
        let mut first = Some(until("something waits for the agent", || {
            let got = self.looks(a, &[]);
            (!got.is_empty()).then_some(got)
        }));
        loop {
            let got = first.take().unwrap_or_else(|| self.looks(a, &taken));
            taken = got.iter().map(|(id, _)| *id).collect();
            if got.is_empty() {
                break;
            }
            read.extend(got.into_iter().map(|(_, text)| text));
        }
        for text in &read {
            let turn = TurnFacts {
                message: Some(text.clone()),
                ..Default::default()
            };
            self.hook(a, AgentStatus::Working, turn);
        }
        read
    }

    pub fn ends(&mut self, a: usize, read: Vec<String>) {
        let turn = TurnFacts {
            read: Some(read),
            ..Default::default()
        };
        self.hook(a, AgentStatus::Finished, turn);
    }

    pub fn user_says(&mut self, a: usize, text: &str) {
        let ask = ClientMsg::TermSubmit {
            terminal: self.agents[a].id,
            reply: Uuid::new_v4(),
            text: text.into(),
            files: vec![],
            handled_completion_id: None,
        };
        self.desk(a).request(&ask).unwrap();
    }

    /// Agent `b`, as `a` names it.
    pub fn target(&self, a: usize, b: usize) -> TerminalArg {
        let (from, to) = (&self.agents[a], &self.agents[b]);
        let host = || {
            let key = ring::host_keys(&self.hosts[to.host].h).sign_key();
            key.to_b64()
        };
        TerminalArg {
            host: (from.host != to.host).then(host),
            terminal: to.id.to_string(),
        }
    }

    /// Agent `a` writes to `b`; the id of the message there.
    pub fn sends(&self, a: usize, b: usize, text: &str) -> Uuid {
        let send = AgentOp::Send {
            target: self.target(a, b),
            text: text.into(),
            letter: None,
        };
        let sent = self.op(a, send).unwrap();
        sent["reply"].as_str().unwrap().parse().unwrap()
    }

    /// Agent `a` tells the user something: who hears it.
    pub fn notifies(&self, a: usize, kind: NotifyKind, text: &str) -> Result<Value, String> {
        let text = text.into();
        Ok(self.op(a, AgentOp::Notify { kind, text })?["told"].clone())
    }

    /// What the Host of agent `a` wrote down.
    pub fn file(&self, a: usize) -> Value {
        let home = &self.hosts[self.agents[a].host].h;
        let path = home.paths().state.with_file_name("letters.json");
        let text = fs::read(path).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or(Value::Null)
    }

    /// That Host stops in the middle of everything and starts again.
    pub fn restarts(&mut self, host: usize, tweak: impl Fn(&mut Config)) {
        self.hosts[host].stops();
        for agent in self.agents.iter().filter(|it| it.host == host) {
            _ = fs::remove_file(agent.cwd.join("terminal.id"));
        }
        self.hosts[host].starts(tweak);
        // They are ready for messages again.
        for a in (0..self.agents.len()).filter(|a| self.agents[*a].host == host) {
            let id = self.agents[a].id;
            if self.listed(a).iter().any(|it| it.terminal == id) {
                self.looks(a, &[]);
            }
        }
    }

    /// What the user is told of agent `a`, and whom it waits for.
    pub fn told(&self, a: usize) -> (Vec<Notice>, Option<WaitsFor>, bool) {
        let one = self
            .listed(a)
            .into_iter()
            .find(|it| it.terminal == self.agents[a].id);
        let one = one.expect("listed");
        (one.notices, one.waits_for, one.quiet)
    }

    pub fn kinds(&self, a: usize) -> Vec<NoticeKind> {
        self.told(a).0.iter().map(|it| it.kind).collect()
    }

    /// Nobody is told anything, for longer than an end takes to be told.
    pub fn silence(&self, why: &str) {
        let end = Instant::now() + Duration::from_secs(7);
        while Instant::now() < end {
            for a in 0..self.agents.len() {
                assert_eq!(self.kinds(a), [], "agent {a}: {why}");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The end of agent `a`'s request, told once and to nobody else.
    pub fn finished(&self, a: usize) -> Notice {
        let told = until("the user hears the end", || self.told(a).0.pop());
        assert_eq!(told.kind, NoticeKind::Finished);
        for other in (0..self.agents.len()).filter(|it| *it != a) {
            assert_eq!(self.kinds(other), [], "agent {other}");
        }
        assert!(!self.told(a).2, "an older device hears it too");
        told
    }

    /// The first thing that waits for agent `a`, when something does.
    pub fn takes(&self, a: usize) -> Option<Uuid> {
        self.looks(a, &[]).first().map(|it| it.0)
    }

    pub fn renamed(&mut self, a: usize, name: &str) {
        self.updates(a, json!({ "customTitle": name }));
    }

    pub fn updates(&mut self, a: usize, meta: Value) {
        let update = ClientMsg::TermUpdate {
            terminal: self.agents[a].id,
            session_id: None,
            meta: meta.as_object().cloned(),
        };
        self.desk(a).request(&update).unwrap();
    }
}
