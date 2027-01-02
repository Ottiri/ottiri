//! Rights per Terminal (ADR-0012): Links, Answer prompts, Control and requests, kept in the
//! Terminals' records, changed by a person at a Desktop (`term.rights`) and by the agent
//! surface (`agent.op`). In process, with fake agents; never the user's Daemon.

mod common;

use common::*;
use ottiri_core::launch::LaunchSpec;
use ottiri_core::terminal::state::{save_atomic, PersistedTerminal};
use ottiri_host::server::{Role, ServerHandle};
use ottiri_platform::process;
use ottiri_protocol::agent_control::{
    Grantor, InboundLink, Link, RightsChange, TerminalRef, TerminalRights,
};
use ottiri_protocol::msg::{ClientMsg, OpenSpec, TerminalInfo};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

struct Env {
    desk: Client,
    srv: ServerHandle,
    cwd: PathBuf,
    _reaper: FakeReaper,
    h: TestHome,
}

fn env_in(h: TestHome) -> Env {
    let cwd = h.project("app");
    let fake = Fake::in_dir(&cwd);
    let srv = start(&h, |_| {});
    Env {
        desk: Client::in_process(&srv, Role::Desktop),
        srv,
        _reaper: FakeReaper(fake.pids_log.clone()),
        cwd,
        h,
    }
}

fn env() -> Env {
    env_in(TestHome::new())
}

fn local(t: Uuid) -> TerminalRef {
    TerminalRef::local(t)
}

impl Env {
    fn claude(&mut self) -> Uuid {
        let t = Uuid::new_v4();
        self.desk.open(t, claude_spec(&self.cwd, None));
        t
    }

    /// A Claude Terminal on a session of its own with history (one a Relaunch resumes).
    fn claude_session(&mut self) -> Uuid {
        let sid = Uuid::new_v4().to_string();
        claude_history(&self.h, &self.cwd, &sid);
        let t = Uuid::new_v4();
        self.desk.open(t, claude_spec(&self.cwd, Some(&sid)));
        t
    }

    fn shell(&mut self) -> Uuid {
        let t = Uuid::new_v4();
        self.desk.open(t, sh_spec(&self.cwd));
        t
    }

    fn rights(&mut self, terminal: Uuid, change: RightsChange) -> Result<TerminalRights, String> {
        self.desk
            .request(&ClientMsg::TermRights { terminal, change })
            .map(|v| serde_json::from_value(v).unwrap())
    }

    fn link(&mut self, holder: Uuid, target: Uuid, answer: bool) -> Result<TerminalRights, String> {
        self.rights(
            holder,
            RightsChange::LinkAdd {
                target: local(target),
                answer_prompts: answer,
            },
        )
    }

    /// The listed rights of `t` once a fresh connection's list shows `pred` true for them
    /// (an answer comes after its broadcast, so the first list is usually it).
    fn listed(&mut self, t: Uuid, pred: impl Fn(&TerminalRights) -> bool) -> TerminalRights {
        let deadline = std::time::Instant::now() + T;
        loop {
            let mut c = Client::in_process_raw(&self.srv, Role::Desktop);
            let (_, list) = c.hello(range(1, 1));
            let r = list
                .iter()
                .find(|i| i.terminal == t)
                .map(|i: &TerminalInfo| i.rights.clone().unwrap_or_default());
            match r {
                Some(r) if pred(&r) => return r,
                r => assert!(
                    std::time::Instant::now() < deadline,
                    "rights of {t} never matched: {r:?}"
                ),
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn state_rights(&self, t: Uuid) -> Value {
        self.h.state_json()["terminals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["terminal"] == json!(t))
            .map(|e| e.get("rights").cloned().unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    }
}

fn code(e: &str) -> &str {
    e.split(": ").next().unwrap()
}

#[test]
fn a_desktop_link_is_kept_on_both_ends_and_saved() {
    let mut e = env();
    let (a, b) = (e.claude(), e.claude());
    let r = e.link(a, b, true).unwrap();
    assert_eq!(r.links.len(), 1);
    assert_eq!(r.links[0].target, local(b));
    assert!(r.links[0].answer_prompts);
    assert_eq!(r.links[0].by, Grantor::Desktop);
    let rb = e.listed(b, |r| !r.inbound.is_empty());
    assert_eq!(rb.inbound[0].holder, local(a));
    assert!(rb.inbound[0].answer_prompts);
    // The list shows it, and the state file has it before the answer.
    let ra = e.listed(a, |r| !r.links.is_empty());
    assert_eq!(ra, r);
    assert_eq!(
        e.state_rights(a)["links"][0]["target"]["terminal"],
        json!(b)
    );
    assert_eq!(
        e.state_rights(b)["inbound"][0]["holder"]["terminal"],
        json!(a)
    );

    // Answer prompts is changed on both ends; a second Link is refused.
    assert_eq!(code(&e.link(a, b, false).unwrap_err()), "already_held");
    let r = e
        .rights(
            a,
            RightsChange::LinkSetAnswer {
                target: local(b),
                answer_prompts: false,
            },
        )
        .unwrap();
    assert!(!r.links[0].answer_prompts);
    assert!(!e.listed(b, |r| !r.inbound[0].answer_prompts).inbound[0].answer_prompts);

    // Removed on both ends.
    e.rights(a, RightsChange::LinkRemove { target: local(b) })
        .unwrap();
    assert!(e.listed(b, |r| r.is_empty()).is_empty());
    assert!(e.listed(a, |r| r.is_empty()).is_empty());
    assert_eq!(e.state_rights(a), Value::Null);
    assert_eq!(
        code(
            &e.rights(a, RightsChange::LinkRemove { target: local(b) })
                .unwrap_err()
        ),
        "not_found"
    );
}

#[test]
fn only_agent_terminals_hold_rights() {
    let mut e = env();
    let (a, s) = (e.claude(), e.shell());
    assert_eq!(code(&e.link(a, s, false).unwrap_err()), "not_agent");
    assert_eq!(code(&e.link(s, a, false).unwrap_err()), "not_agent");
    assert_eq!(code(&e.link(a, a, false).unwrap_err()), "self_target");
    assert_eq!(
        code(&e.rights(s, RightsChange::Control { on: true }).unwrap_err()),
        "not_agent"
    );
    assert_eq!(
        code(&e.link(a, Uuid::new_v4(), false).unwrap_err()),
        "unknown_terminal"
    );
    let remote = TerminalRef {
        host: Some("k".into()),
        terminal: Uuid::new_v4(),
    };
    // On the holder's Host a Link to another Host's Terminal is a display copy
    // only (the target's Host keeps the record that authorizes); no inbound record here.
    let r = e
        .rights(
            a,
            RightsChange::LinkAdd {
                target: remote.clone(),
                answer_prompts: false,
            },
        )
        .unwrap();
    assert_eq!(r.links[0].target, remote);
    let r = e
        .rights(a, RightsChange::LinkRemove { target: remote })
        .unwrap();
    assert!(r.links.is_empty());
    let r = e.rights(a, RightsChange::Control { on: true }).unwrap();
    assert!(r.control);
    assert!(e.listed(a, |r| r.control).control);
    assert!(
        !e.rights(a, RightsChange::Control { on: false })
            .unwrap()
            .control
    );
    assert_eq!(
        code(
            &e.rights(
                a,
                RightsChange::Grant {
                    request: Uuid::new_v4(),
                    target: None,
                    answer_prompts: false,
                }
            )
            .unwrap_err()
        ),
        "not_found"
    );
}

#[test]
fn closing_either_end_ends_the_link() {
    let mut e = env();
    let (a, b, c) = (e.claude(), e.claude(), e.claude());
    e.link(a, b, true).unwrap();
    e.link(c, a, false).unwrap();
    e.rights(a, RightsChange::Control { on: true }).unwrap();
    // The target closes: the holder's Link goes in the same save.
    e.desk
        .request(&ClientMsg::TermClose { terminal: b })
        .unwrap();
    let ra = e.listed(a, |r| r.links.is_empty());
    assert!(ra.control && ra.inbound.len() == 1, "{ra:?}");
    assert_eq!(e.state_rights(a)["links"], Value::Null);
    // The holder closes: the target's inbound record goes.
    e.desk
        .request(&ClientMsg::TermClose { terminal: c })
        .unwrap();
    let ra = e.listed(a, |r| r.inbound.is_empty());
    assert!(ra.links.is_empty() && ra.control);
    // A Terminal being closed cannot be linked.
    e.desk
        .request(&ClientMsg::TermClose { terminal: a })
        .unwrap();
    let d = e.claude();
    let err = e.link(d, a, false);
    assert!(err.is_err(), "{err:?}");
}

#[test]
fn a_save_that_fails_changes_no_rights() {
    let mut e = env();
    let (a, b) = (e.claude(), e.claude());
    // Where they started is saved a moment later.
    e.desk
        .terminals_where(|l| l.iter().all(|i| i.meta.contains_key("startPlace")));
    let tmp = e.h.paths().state.with_file_name("terminals.json.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let err = e.link(a, b, true).unwrap_err();
    assert_eq!(code(&err), "save_failed", "{err}");
    std::fs::remove_dir(&tmp).unwrap();
    assert!(e.listed(a, |_| true).is_empty());
    assert!(e.listed(b, |_| true).is_empty());
    // The close's own save fails: the Link stays on both ends.
    e.link(a, b, true).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    assert!(e
        .desk
        .request(&ClientMsg::TermClose { terminal: b })
        .is_err());
    std::fs::remove_dir(&tmp).unwrap();
    assert_eq!(e.listed(a, |_| true).links.len(), 1);
    assert_eq!(e.listed(b, |_| true).inbound.len(), 1);
}

#[test]
fn rights_survive_relaunch_and_restart() {
    let mut e = env();
    let (a, b) = (e.claude(), e.claude_session());
    e.link(a, b, true).unwrap();
    e.rights(b, RightsChange::Control { on: true }).unwrap();
    e.desk
        .request(&ClientMsg::TermRelaunch {
            terminal: b,
            skip_permissions: Some(true),
            startup_parameters: None,
        })
        .map(|v| assert_eq!(v["relaunched"], json!(true)))
        .unwrap();
    let rb = e.listed(b, |r| r.control);
    assert_eq!(rb.inbound.len(), 1);
    let before = (e.listed(a, |_| true), rb);

    let Env { desk, srv, h, .. } = e;
    drop(desk);
    srv.shutdown();
    let mut e = env_in(h);
    assert_eq!(e.listed(a, |r| !r.links.is_empty()), before.0);
    assert_eq!(e.listed(b, |r| r.control), before.1);
}

fn in_project(terminal: Uuid, id: Value) -> ClientMsg {
    ClientMsg::TermUpdate {
        terminal,
        session_id: None,
        meta: json!({ "project": id }).as_object().cloned(),
    }
}

/// A session whose Terminal just closed can be opened again once its program has ended.
fn until_open(desk: &mut Client, open: ClientMsg) {
    let end = Instant::now() + Duration::from_secs(20);
    while let Err(e) = desk.request(&open) {
        assert!(e.contains("still closing") && Instant::now() < end, "{e}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The folder suggests the Project and a person decides, on a computer or a phone: two sessions
/// in one folder can have different ones. The choice outlives a restart and comes back when the
/// session is resumed, and every device hears that the list of Projects changed.
#[test]
fn a_session_keeps_the_project_a_person_chose() {
    use ottiri_protocol::projects::{Held, Projects};
    let mut e = env();
    assert!(git_fixture(&e.cwd));
    let sid = "11111111-2222-3333-4444-555555555555";
    claude_history(&e.h, &e.cwd, sid);
    let (follows, chosen) = (e.claude(), Uuid::new_v4());
    let resume = claude_spec(&e.cwd, Some(sid));
    e.desk.open(chosen, resume.clone());
    let mut phone = Client::in_process(&e.srv, Role::Mobile);
    // Asked for again and again: the folder can be known before a client is there to be told.
    let placed = |srv: &ServerHandle| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let mut now = Client::in_process_raw(srv, Role::Mobile);
            let list = now.hello(range(1, 1)).1;
            if !list.is_empty() && list.iter().all(|it| it.place.is_some()) {
                return list;
            }
            assert!(Instant::now() < end, "{list:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let list = placed(&e.srv);
    let place = list[0].place.clone().unwrap();
    assert_eq!(place.name, e.cwd.file_name().unwrap().to_str().unwrap());
    assert_eq!(list[0].projects, None);

    let mut mine = Projects::default();
    mine.create("one", "Website", 5).unwrap();
    let held = phone.call("projects_merge", json!({ "list": mine }));
    let held: Held = serde_json::from_value(held.unwrap()).unwrap();
    assert_eq!((&held.list, held.digest.clone()), (&mine, mine.digest()));
    let told = |l: &[TerminalInfo]| {
        l.iter()
            .all(|it| it.projects.as_ref() == Some(&held.digest))
    };
    e.desk.terminals_where(told);
    phone.request(&in_project(chosen, json!("one"))).unwrap();
    let as_role = ClientMsg::TermUpdate {
        terminal: chosen,
        session_id: None,
        meta: json!({ "role": "designer" }).as_object().cloned(),
    };
    phone.request(&as_role).unwrap();
    assert!(phone.request(&in_project(chosen, json!(7))).is_err());
    let of = |list: &[TerminalInfo], t: Uuid| {
        let info = list.iter().find(|it| it.terminal == t).unwrap().clone();
        let id = mine.of(&info.meta, &info.spec.cwd, info.place.as_ref());
        id.map(str::to_owned)
    };
    let role = |list: &[TerminalInfo], t: Uuid| {
        let info = list.iter().find(|it| it.terminal == t).unwrap();
        info.meta.get("role").cloned().unwrap_or_default()
    };
    let check = |list: Vec<TerminalInfo>| {
        assert_eq!(of(&list, chosen).as_deref(), Some("one"));
        assert_eq!(role(&list, chosen), "designer");
        assert_eq!(of(&list, follows).as_ref(), Some(&place.id));
    };
    check(
        e.desk
            .terminals_where(|l| l.iter().any(|it| it.meta.contains_key("role"))),
    );

    // A phone learns nothing about a folder in which no agent worked.
    let other = e.h.project("other");
    assert!(git_fixture(&other));
    let ask = json!({ "folders": [e.cwd, other, "/"] });
    let said = phone.call("projects_at", ask.clone()).unwrap();
    assert_eq!(
        (&said[0]["id"], &said[1], &said[2]),
        (&json!(place.id), &Value::Null, &Value::Null)
    );
    assert!(e.desk.call("projects_at", ask).unwrap()[1]["id"].is_string());

    drop(phone);
    let Env { desk, srv, h, .. } = e;
    drop(desk);
    srv.shutdown();
    let mut e = env_in(h);
    let mut desk = Client::in_process_raw(&e.srv, Role::Desktop);
    desk.hello(range(1, 1));
    check(placed(&e.srv));
    let held: Held = serde_json::from_value(desk.call("projects_get", json!({})).unwrap()).unwrap();
    assert_eq!(held.list, mine);

    // Ended, and resumed later: with nothing said about a Project.
    desk.request(&ClientMsg::TermClose { terminal: chosen })
        .unwrap();
    let again = Uuid::new_v4();
    desk.terminals_where(|l| l.iter().all(|it| it.terminal != chosen));
    until_open(&mut e.desk, open_msg(again, resume.clone()));
    let list = desk.terminals_where(|l| l.iter().any(|it| it.terminal == again));
    assert_eq!(of(&list, again).as_deref(), Some("one"));
    assert_eq!(role(&list, again), "designer");

    // What a person chooses when it is resumed counts more than what it had.
    desk.request(&ClientMsg::TermClose { terminal: again })
        .unwrap();
    desk.terminals_where(|l| l.iter().all(|it| it.terminal != again));
    let last = Uuid::new_v4();
    let mut open = open_msg(last, resume);
    if let ClientMsg::TermOpen { spec } = &mut open {
        spec.meta.insert("project".into(), json!(""));
    }
    until_open(&mut e.desk, open);
    let list = desk.terminals_where(|l| l.iter().any(|it| it.terminal == last));
    assert_eq!(of(&list, last), None);
}

/// Whatever asks, a persistent Terminal, running or ended, goes only after a person confirmed
/// exactly that. The mark is a person's too, and outlives a relaunch and a restart.
#[test]
fn a_persistent_terminal_ends_only_when_a_person_confirms_it() {
    let mut e = env();
    let (caller, runs, ended) = (e.claude(), e.claude_session(), e.shell());
    let mark = |terminal: Uuid, on: Value| ClientMsg::TermUpdate {
        terminal,
        session_id: None,
        meta: json!({ "persistent": on }).as_object().cloned(),
    };
    let listed = |e: &mut Env, t: Uuid| {
        let list = Client::in_process_raw(&e.srv, Role::Desktop)
            .hello(range(1, 1))
            .1;
        let info = list.into_iter().find(|it| it.terminal == t);
        info.map(|it| ottiri_protocol::terminal_meta::persistent(&it.meta))
    };
    let mut phone = Client::in_process(&e.srv, Role::Mobile);
    phone.request(&mark(runs, json!(true))).unwrap();
    e.desk.request(&mark(ended, json!(true))).unwrap();
    assert!(e.desk.request(&mark(runs, json!("yes"))).is_err());
    let mut open = open_msg(Uuid::new_v4(), sh_spec(&e.cwd));
    if let ClientMsg::TermOpen { spec } = &mut open {
        spec.meta.insert("persistent".into(), json!(true));
    }
    assert!(e.desk.request(&open).is_err());
    e.desk
        .request(&ClientMsg::TermUpdate {
            terminal: runs,
            session_id: None,
            meta: json!({ "customTitle": "Stays" }).as_object().cloned(),
        })
        .unwrap();

    let relaunch = ClientMsg::TermRelaunch {
        terminal: runs,
        skip_permissions: Some(true),
        startup_parameters: None,
    };
    e.desk.request(&relaunch).unwrap();
    let Env { desk, srv, h, .. } = e;
    drop((desk, phone));
    srv.shutdown();
    let mut e = env_in(h);
    let mut phone = Client::in_process(&e.srv, Role::Mobile);

    e.desk.attach(ended);
    e.desk.input(ended, "exit\n");
    e.desk.terminals_where(|l| {
        l.iter()
            .any(|i| i.terminal == ended && i.exit_code.is_some())
    });

    let list = Client::in_process_raw(&e.srv, Role::Desktop)
        .hello(range(1, 1))
        .1;
    let pid = list.iter().find(|i| i.terminal == caller).unwrap().pid;
    let mut inside = Client::over(
        e.srv
            .connect_in_process_from(Role::Desktop, pid.unwrap())
            .unwrap(),
    );
    inside.hello(range(1, 1));
    for terminal in [runs, ended] {
        for msg in [
            mark(terminal, Value::Null),
            ClientMsg::TermEndPersistent { terminal },
            // No agent puts itself or another one into a Project this way (ADR-0018).
            in_project(terminal, json!("one")),
            ClientMsg::Call {
                method: "projects_merge".into(),
                params: json!({ "list": {} }),
            },
        ] {
            let said = inside.request(&msg).unwrap_err();
            assert_eq!(code(&said), "person_only", "{said}");
        }
        // What an older app sends, and one that did not see the mark yet.
        let close = ClientMsg::TermClose { terminal };
        let mut all = vec![&mut inside, &mut e.desk];
        if terminal == runs {
            all.push(&mut phone);
        }
        for client in all {
            let said = client.request(&close).unwrap_err();
            assert_eq!(said, ottiri_protocol::msg::PERSISTENT);
        }
        assert_eq!(listed(&mut e, terminal), Some(true));
    }

    phone
        .request(&ClientMsg::TermEndPersistent { terminal: runs })
        .unwrap();
    // Without the mark it closes like every other one.
    e.desk.request(&mark(ended, json!(false))).unwrap();
    assert_eq!(listed(&mut e, ended), Some(false));
    e.desk
        .request(&ClientMsg::TermClose { terminal: ended })
        .unwrap();
    e.desk
        .terminals_where(|l| l.iter().all(|i| ![runs, ended].contains(&i.terminal)));
}

/// Its folder can be on a disk that is not there yet when the Host starts.
#[test]
fn a_persistent_terminal_that_cannot_start_stays_listed_until_it_can() {
    let mut e = env();
    let folder = e.cwd.parent().unwrap().join("away");
    let hidden = folder.with_extension("hidden");
    std::fs::create_dir(&folder).unwrap();
    let t = Uuid::new_v4();
    e.desk.open(t, sh_spec(&folder));
    let meta = json!({ "persistent": true }).as_object().cloned();
    e.desk
        .request(&ClientMsg::TermUpdate {
            terminal: t,
            session_id: None,
            meta,
        })
        .unwrap();
    for there in [false, false, true] {
        let Env { desk, srv, h, .. } = e;
        drop(desk);
        srv.shutdown();
        if there {
            std::fs::rename(&hidden, &folder).unwrap();
        } else if folder.exists() {
            std::fs::rename(&folder, &hidden).unwrap();
        }
        e = env_in(h);
        let list = Client::in_process_raw(&e.srv, Role::Desktop)
            .hello(range(1, 1))
            .1;
        let info = list.iter().find(|i| i.terminal == t).unwrap();
        assert_eq!(info.exit_code.is_none(), there);
        assert!(ottiri_protocol::terminal_meta::persistent(&info.meta));
    }
}

fn persisted(t: Uuid, spec: LaunchSpec, rights: TerminalRights) -> PersistedTerminal {
    PersistedTerminal {
        terminal: t,
        spec,
        meta: Default::default(),
        cols: 80,
        rows: 24,
        created_at_ms: 1,
        leader: None,
        prompt_id_floor: None,
        closing: false,
        unheard: false,
        ended: None,
        rights,
    }
}

/// A restore keeps a Link only when both of its records came back, and a shell keeps none.
#[test]
fn a_restore_drops_links_missing_an_end() {
    let h = TestHome::new();
    let cwd = h.project("app");
    Fake::in_dir(&cwd);
    let (a, b, gone, s) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let link = |t: Uuid| Link {
        target: local(t),
        answer_prompts: false,
        by: Grantor::Desktop,
        at_ms: 1,
    };
    let inbound = |t: Uuid, answer: bool| InboundLink {
        holder: local(t),
        answer_prompts: answer,
        by: Grantor::Desktop,
        at_ms: 1,
        rev: 0,
        write: None,
        control: None,
    };
    save_atomic(
        &h.paths().state,
        &[
            // a → b on both ends (b's record says Answer prompts: it decides);
            // a → gone, whose Terminal is not there.
            persisted(
                a,
                claude_spec(&cwd, None),
                TerminalRights {
                    links: vec![link(b), link(gone)],
                    ..Default::default()
                },
            ),
            // b also names an inbound Link from s, which holds none (a shell).
            persisted(
                b,
                claude_spec(&cwd, None),
                TerminalRights {
                    inbound: vec![inbound(a, true), inbound(s, false)],
                    ..Default::default()
                },
            ),
            persisted(
                s,
                sh_spec(&cwd),
                TerminalRights {
                    control: true,
                    links: vec![link(b)],
                    ..Default::default()
                },
            ),
        ],
    )
    .unwrap();
    let mut e = env_in(h);
    let ra = e.listed(a, |r| r.links.len() == 1);
    assert_eq!(ra.links[0].target, local(b));
    assert!(ra.links[0].answer_prompts, "the target's record decides");
    let rb = e.listed(b, |r| r.inbound.len() == 1);
    assert_eq!(rb.inbound[0].holder, local(a));
    assert!(e.listed(s, |_| true).is_empty());
    assert_eq!(e.state_rights(s), Value::Null);
    assert_eq!(e.state_rights(a)["links"].as_array().unwrap().len(), 1);
}

/// A restore keeps the record's request history within its bound, and a request that waited
/// past its time while the Daemon was down comes back ended (`expired`).
#[test]
fn a_restore_ends_overdue_requests_and_bounds_the_history() {
    use ottiri_protocol::agent_control::{
        AnsweredRequest, RequestState, RequestedRight, RightRequest, ANSWERED_TTL_MS,
        REQUEST_TTL_MS,
    };
    let h = TestHome::new();
    let cwd = h.project("app");
    Fake::in_dir(&cwd);
    let a = Uuid::new_v4();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let (overdue, waiting, old, fresh) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let pending = |id, at_ms| RightRequest {
        id,
        right: RequestedRight::Control,
        reason: None,
        at_ms,
    };
    let answered = |id, answered_at_ms| AnsweredRequest {
        id,
        right: RequestedRight::Control,
        state: RequestState::Declined,
        at_ms: 1,
        answered_at_ms,
        outcome: None,
    };
    save_atomic(
        &h.paths().state,
        &[persisted(
            a,
            claude_spec(&cwd, None),
            TerminalRights {
                requests: vec![
                    pending(overdue, now - REQUEST_TTL_MS - 1000),
                    pending(waiting, now - 1000),
                ],
                answered: vec![
                    answered(old, now - ANSWERED_TTL_MS - 1000),
                    answered(fresh, now - 2000),
                ],
                ..Default::default()
            },
        )],
    )
    .unwrap();
    let mut e = env_in(h);
    let r = e.listed(a, |r| r.requests.len() == 1);
    assert_eq!(r.requests[0].id, waiting);
    let ended: Vec<_> = r.answered.iter().map(|x| (x.id, x.state)).collect();
    assert_eq!(
        ended,
        vec![
            (fresh, RequestState::Declined),
            (overdue, RequestState::Expired)
        ]
    );
    // Saved so.
    let saved = e.state_rights(a);
    assert_eq!(saved["requests"].as_array().unwrap().len(), 1);
    assert_eq!(saved["answered"].as_array().unwrap().len(), 2);
    assert_eq!(saved["answered"][1]["state"], json!("expired"));
}

// ── The agent surface: its connection and its caller ─────────────

use ottiri_protocol::agent_control::{AgentOp, CallerClaim};
use ottiri_protocol::msg::{Hello, ServerMsg};

/// A client of the agent surface over `c`: its hello lists `agent.surface`.
fn surface_hello(c: &mut Client) {
    c.send(
        &ClientMsg::Hello(Hello {
            protocol: range(1, 1),
            version: "test".into(),
            capabilities: vec!["agent.surface".into()],
            build: None,
        }),
        None,
    );
    c.expect_msg("hello", |m| matches!(m, ServerMsg::Hello(_)));
}

fn surface(srv: &ServerHandle) -> Client {
    let mut c = Client::in_process_raw(srv, Role::Desktop);
    surface_hello(&mut c);
    c
}

/// A surface connection as if from process `pid`.
fn surface_from(srv: &ServerHandle, pid: u32) -> Client {
    let mut c = Client::over(srv.connect_in_process_from(Role::Desktop, pid).unwrap());
    surface_hello(&mut c);
    c
}

fn op(c: &mut Client, caller: Option<CallerClaim>, op: AgentOp) -> Result<Value, String> {
    c.request(&ClientMsg::AgentOp { caller, op })
}

/// The `OTTIRI_TERMINAL_ID` and `OTTIRI_TERMINAL_KEY` every fake agent started in `cwd`
/// saw, as claims, oldest first.
fn claims(cwd: &std::path::Path, n: usize) -> Vec<CallerClaim> {
    let f = cwd.join("ids.log");
    let deadline = std::time::Instant::now() + T;
    loop {
        let s = std::fs::read_to_string(&f).unwrap_or_default();
        let v: Vec<CallerClaim> = s
            .lines()
            .filter_map(|l| {
                let (id, key) = l.split_once(' ')?;
                let (t, run) = id.split_once('.')?;
                Some(CallerClaim {
                    terminal: t.parse().ok()?,
                    run: run.parse().ok()?,
                    key: key.to_string(),
                })
            })
            .collect();
        if v.len() >= n {
            return v;
        }
        assert!(std::time::Instant::now() < deadline, "ids.log: {s:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

const SAY_IDS: &str =
    "printf '%s %s\\n' \"$OTTIRI_TERMINAL_ID\" \"$OTTIRI_TERMINAL_KEY\" >> ids.log\n";

/// The byte stream of the surface over the real socket: the Daemon's hello, the client's
/// hello with `agent.surface`, one `agent.op` and its `res`, and nothing else: no
/// `terminals` list, no broadcast, and no other message is served.
#[test]
fn the_surface_handshake_carries_agent_op_only() {
    let mut e = env();
    let a = e.claude();
    let mut c = Client::connect(&e.srv.socket);
    surface_hello(&mut c);
    let who = op(&mut c, None, AgentOp::Whoami).unwrap();
    assert_eq!(who["kind"], json!("user"));
    assert_eq!(who["agentTerminal"], json!(false));
    assert!(who["hostName"].as_str().is_some_and(|n| !n.is_empty()));
    // A change on the Host is not broadcast to it.
    let b = e.claude_session();
    e.link(a, b, false).unwrap();
    let open = c.request(&open_msg(Uuid::new_v4(), sh_spec(&e.cwd)));
    assert!(open.unwrap_err().starts_with("unsupported: "));
    assert!(c
        .try_msg(std::time::Duration::from_millis(300), |m| !matches!(
            m,
            ServerMsg::Res(_)
        ))
        .is_none());
    // Byte for byte: the hello, then the two answers, nothing between.
    let kinds: Vec<String> = c
        .summary()
        .iter()
        .map(|s| s.split(['(', ' ']).next().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["Hello", "Res", "Res"], "{:?}", c.summary());
    // `agent.op` on a Desktop's own connection is refused.
    let err = e
        .desk
        .request(&ClientMsg::AgentOp {
            caller: None,
            op: AgentOp::Whoami,
        })
        .unwrap_err();
    assert!(err.starts_with("unsupported: "), "{err}");
}

/// A Mobile and the SSH bridge (any `ottirid` peer that is not `ctl` or `mcp`) are not
/// this Host's own.
#[test]
fn the_surface_is_local_only() {
    let e = env();
    let mut m = Client::in_process_raw(&e.srv, Role::Mobile);
    surface_hello(&mut m);
    let err = op(&mut m, None, AgentOp::Whoami).unwrap_err();
    assert!(err.starts_with("not_local: "), "{err}");
    let mut b = Client::over(e.srv.connect_bridged_for_test().unwrap());
    surface_hello(&mut b);
    let err = op(&mut b, None, AgentOp::Whoami).unwrap_err();
    assert!(err.starts_with("not_local: "), "{err}");
}

#[test]
fn a_claim_names_the_caller_only_with_its_key_and_run() {
    let mut e = env();
    std::fs::write(e.cwd.join("agent.sh"), SAY_IDS).unwrap();
    let a = e.claude_session();
    let s = {
        let t = Uuid::new_v4();
        e.desk.open(
            t,
            common::raw_spec(
                &e.cwd,
                &e.h.script(
                    "sh-ids",
                    &format!("cd '{}'\n{SAY_IDS}exec sleep 1000", e.cwd.display()),
                ),
            ),
        );
        t
    };
    let ids = claims(&e.cwd, 2);
    let ca = ids.iter().find(|c| c.terminal == a).unwrap().clone();
    let cs = ids.iter().find(|c| c.terminal == s).unwrap().clone();
    assert_eq!(ca.key.len(), 64);
    assert_ne!(ca.key, cs.key);
    let mut c = surface(&e.srv);
    let who = op(&mut c, Some(ca.clone()), AgentOp::Whoami).unwrap();
    assert_eq!(who["kind"], json!("terminal"));
    assert_eq!(who["terminal"], json!(a));
    assert_eq!(who["run"], json!(ca.run));
    assert_eq!(who["agent"], json!("claude"));
    assert_eq!(who["agentTerminal"], json!(true));
    // A shell has an identity too, and runs no agent.
    let who = op(&mut c, Some(cs.clone()), AgentOp::Whoami).unwrap();
    assert_eq!(who["terminal"], json!(s));
    assert_eq!(who["agentTerminal"], json!(false));

    let refused = |c: &mut Client, claim: CallerClaim| {
        let e = op(c, Some(claim), AgentOp::Whoami).unwrap_err();
        e.split(':').next().unwrap().to_string()
    };
    let mut bad = ca.clone();
    bad.key = cs.key.clone();
    assert_eq!(refused(&mut c, bad), "caller_unverified");
    let mut bad = ca.clone();
    bad.run += 1000;
    assert_eq!(refused(&mut c, bad), "caller_stale_run");
    let mut bad = ca.clone();
    bad.terminal = Uuid::new_v4();
    assert_eq!(refused(&mut c, bad), "caller_unknown");

    // After a Relaunch the old run's claim is stale; the new run has a new key.
    e.desk
        .request(&ClientMsg::TermRelaunch {
            terminal: a,
            skip_permissions: Some(true),
            startup_parameters: None,
        })
        .map(|v| assert_eq!(v["relaunched"], json!(true)))
        .unwrap();
    assert_eq!(refused(&mut c, ca.clone()), "caller_stale_run");
    let next = claims(&e.cwd, 3)
        .into_iter()
        .rfind(|x| x.terminal == a)
        .unwrap();
    assert_ne!(next.key, ca.key);
    assert_eq!(
        op(&mut c, Some(next), AgentOp::Whoami).unwrap()["terminal"],
        json!(a)
    );
}

/// The process decides: a caller found in a Terminal is that Terminal, whatever it claims
/// (the Daemon reads the process's session).
#[test]
fn an_observed_caller_is_its_terminal_whatever_it_claims() {
    let mut e = env();
    std::fs::write(e.cwd.join("agent.sh"), SAY_IDS).unwrap();
    let (a, b) = (e.claude(), e.claude());
    let ids = claims(&e.cwd, 2);
    let cb = ids.iter().find(|c| c.terminal == b).unwrap().clone();
    let pid = e
        .desk
        .terminals_where(|l| l.iter().any(|i| i.terminal == a && i.pid.is_some()))
        .into_iter()
        .find(|i| i.terminal == a)
        .unwrap()
        .pid
        .unwrap();
    let mut c = surface_from(&e.srv, pid);
    // No claim: still A, not the user.
    assert_eq!(
        op(&mut c, None, AgentOp::Whoami).unwrap()["terminal"],
        json!(a)
    );
    // B's valid claim from A's process: A.
    assert_eq!(
        op(&mut c, Some(cb.clone()), AgentOp::Whoami).unwrap()["terminal"],
        json!(a)
    );
    // A process outside every Terminal with no claim: the user.
    let mut u = surface_from(&e.srv, std::process::id());
    assert_eq!(
        op(&mut u, None, AgentOp::Whoami).unwrap()["kind"],
        json!("user")
    );
}

/// A child that left the Terminal's session (`setsid`) with a stripped environment is still
/// that Terminal: its ancestors lead to the Terminal's leader.
#[test]
fn a_detached_child_without_environment_is_still_its_terminal() {
    let mut e = env();
    let cwd = e.h.project("detached");
    let _reaper = FakeReaper(Fake::in_dir(&cwd).pids_log);
    std::fs::write(
        cwd.join("agent.sh"),
        format!("{SETSID} sh -c 'echo $$ > detached.pid; exec env -i sleep 1000' &\n"),
    )
    .unwrap();
    let a = Uuid::new_v4();
    e.desk.open(a, claude_spec(&cwd, None));
    let f = cwd.join("detached.pid");
    let deadline = std::time::Instant::now() + T;
    let pid: u32 = loop {
        if let Some(p) = std::fs::read_to_string(&f)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            break p;
        }
        assert!(std::time::Instant::now() < deadline, "no detached child");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let _child = PidReaper(vec![pid as i32]);
    while process::name(pid as i32).as_deref() != Some("sleep") {
        assert!(
            std::time::Instant::now() < deadline,
            "the child never became sleep"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let environ = process::environment(pid as i32).unwrap_or_default();
    assert!(!environ
        .iter()
        .any(|it| it.to_string_lossy().contains("OTTIRI_TERMINAL")));
    let mut c = surface_from(&e.srv, pid);
    let who = op(&mut c, None, AgentOp::Whoami).unwrap();
    assert_eq!(who["kind"], json!("terminal"));
    assert_eq!(who["terminal"], json!(a));
}

// ── Bounds and races ───────────────────────────────────────────────

/// The pid in `file` once a fake agent wrote it, and `runs` agrees.
fn pid_in(file: &std::path::Path, runs: impl Fn(u32) -> bool) -> u32 {
    let deadline = std::time::Instant::now() + T;
    let pid: u32 = loop {
        if let Some(p) = std::fs::read_to_string(file)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            break p;
        }
        assert!(std::time::Instant::now() < deadline, "no pid in {file:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    while !runs(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "{pid} never got there"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    pid
}

/// A detached process of a Terminal whose name is not UTF-8 is still that
/// Terminal (its `/proc` lines are read as bytes), never the user.
#[cfg(target_os = "linux")]
#[test]
fn a_caller_whose_process_name_is_not_utf8_is_still_its_terminal() {
    let mut e = env();
    let cwd = e.h.project("bytes");
    let _reaper = FakeReaper(Fake::in_dir(&cwd).pids_log);
    std::fs::write(
        cwd.join("agent.sh"),
        // The process renames itself (no file name here need be valid UTF-8).
        "setsid env -i sh -c 'printf \"z\\377\" > /proc/$$/comm; echo $$ > detached.pid; \
         while :; do \"$0\" 1; done' \"$(command -v sleep)\" </dev/null >/dev/null 2>&1 &\n",
    )
    .unwrap();
    let a = Uuid::new_v4();
    e.desk.open(a, claude_spec(&cwd, None));
    let pid = pid_in(&cwd.join("detached.pid"), |pid| {
        std::fs::read(format!("/proc/{pid}/comm")).unwrap_or_default() == b"z\xff\n"
    });
    let _child = PidReaper(vec![pid as i32]);
    let mut c = surface_from(&e.srv, pid);
    let who = op(&mut c, None, AgentOp::Whoami).unwrap();
    assert_eq!(who["kind"], json!("terminal"), "{who}");
    assert_eq!(who["terminal"], json!(a));
}

/// A process left in a Terminal's session after its leader ended is still that
/// Terminal: membership lasts as long as the session.
#[test]
fn a_caller_left_in_the_session_after_its_leader_ended_is_still_its_terminal() {
    let mut e = env();
    let cwd = e.h.project("orphan");
    let _reaper = FakeReaper(Fake::in_dir(&cwd).pids_log);
    std::fs::write(
        cwd.join("agent.sh"),
        "sh -c 'trap \"\" HUP; echo $$ > kid.pid; exec sleep 1000' </dev/null >/dev/null 2>&1 &\n\
         while [ ! -s kid.pid ]; do sleep 0.02; done\nexit 0\n",
    )
    .unwrap();
    let a = Uuid::new_v4();
    e.desk.open(a, claude_spec(&cwd, None));
    let pid = pid_in(&cwd.join("kid.pid"), |pid| {
        process::name(pid as i32).as_deref() == Some("sleep")
    });
    let _child = PidReaper(vec![pid as i32]);
    // The leader has ended.
    e.desk
        .terminals_where(|l| l.iter().any(|i| i.terminal == a && i.exit_code.is_some()));
    let mut c = surface_from(&e.srv, pid);
    let who = op(&mut c, None, AgentOp::Whoami).unwrap();
    assert_eq!(who["kind"], json!("terminal"), "{who}");
    assert_eq!(who["terminal"], json!(a));
}

/// A caller whose process cannot be inspected and that names no valid claim is
/// refused, not taken for the user.
#[test]
fn a_caller_that_cannot_be_inspected_is_refused_not_the_user() {
    let e = env();
    // No such process: nothing about it can be read.
    let mut c = surface_from(&e.srv, 999_999_999);
    let err = op(&mut c, None, AgentOp::Whoami).unwrap_err();
    assert_eq!(code(&err), "caller_unverified", "{err}");
}

/// Whatever the bridge executable is called, a connection that came through it
/// (its hello says `link.bridged`) is not this Host's own, over the real socket and the
/// production classifier.
#[test]
fn a_bridged_hello_is_not_local_whatever_the_bridge_is_called() {
    let e = env();
    let mut c = Client::connect(&e.srv.socket);
    c.send(
        &ClientMsg::Hello(ottiri_protocol::msg::Hello {
            protocol: range(1, 1),
            version: "test".into(),
            capabilities: vec!["agent.surface".into(), "link.bridged".into()],
            build: None,
        }),
        None,
    );
    c.expect_msg("hello", |m| {
        matches!(m, ottiri_protocol::msg::ServerMsg::Hello(_))
    });
    let err = op(&mut c, None, AgentOp::Whoami).unwrap_err();
    assert_eq!(code(&err), "not_local", "{err}");
}

/// An edit of a Terminal's record counts its own rights against the budget.
#[test]
fn a_record_edit_counts_the_terminals_own_rights() {
    let h = TestHome::new();
    let cwd = h.project("app");
    let fake = Fake::in_dir(&cwd);
    let srv = start(&h, |c| {
        c.max_terminal_bytes = 3000 + ottiri_host::server::OPTIONAL_FIELDS_BYTES;
    });
    let mut e = Env {
        desk: Client::in_process(&srv, Role::Desktop),
        srv,
        _reaper: FakeReaper(fake.pids_log.clone()),
        cwd,
        h,
    };
    let a = e.claude();
    let title = |e: &mut Env, n: usize| {
        let mut meta = serde_json::Map::new();
        meta.insert("title".into(), json!("x".repeat(n)));
        e.desk.request(&ClientMsg::TermUpdate {
            terminal: a,
            session_id: None,
            meta: Some(meta),
        })
    };
    // The longest title that fits while it holds no rights.
    let (mut lo, mut hi) = (0usize, 4000usize);
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if title(&mut e, mid).is_ok() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    assert!(lo > 500, "{lo}");
    title(&mut e, 0).unwrap();
    // Links make its rights a few hundred bytes.
    for _ in 0..3 {
        let b = e.claude();
        e.link(a, b, true).unwrap();
    }
    let err = title(&mut e, lo - 20).unwrap_err();
    assert!(err.contains("too large"), "{err}");
}

// ── Person-only changes// ── Person-only changes need a connection a person can be at ──

/// A Desktop-role connection on the local route whose process runs inside a Terminal is an
/// agent speaking the Desktop protocol: Control on, Answer prompts on and every grant are
/// refused `person_only` and change nothing; other changes and the same changes from a
/// process outside every Terminal go through. `desktop.origin` tells the broker where a
/// process runs, and is itself refused to a connection from inside a Terminal.
#[test]
fn a_desktop_connection_from_inside_a_terminal_cannot_make_person_only_changes() {
    let mut e = env();
    let (a, b) = (e.claude(), e.claude());
    let pid = e
        .desk
        .terminals_where(|l| l.iter().any(|i| i.terminal == a && i.pid.is_some()))
        .into_iter()
        .find(|i| i.terminal == a)
        .unwrap()
        .pid
        .unwrap();
    // A Link without Answer prompts, given by a person, so the Answer change has one to act on.
    e.link(a, b, false).unwrap();
    let mut inside = Client::over(e.srv.connect_in_process_from(Role::Desktop, pid).unwrap());
    inside.hello(range(1, 1));
    // What it starts gets into no Project, so into no team either.
    let id = Uuid::new_v4();
    let meta = json!({ "project": "theirs", "role": "programmer" });
    let launch = e.desk.terminals_where(|_| true).remove(0).spec;
    let spec = OpenSpec {
        terminal: id,
        launch: LaunchSpec {
            session_id: None,
            ..launch
        },
        cols: 80,
        rows: 24,
        meta: meta.as_object().unwrap().clone(),
        first_message: None,
        adopt_existing: false,
    };
    inside.request(&ClientMsg::TermOpen { spec }).unwrap();
    let all = e
        .desk
        .terminals_where(|l| l.iter().any(|i| i.terminal == id));
    let meta = &all.iter().find(|i| i.terminal == id).unwrap().meta;
    assert_eq!(meta.get("project"), Some(&json!("")), "{meta:?}");
    assert!(!meta.contains_key("role"), "{meta:?}");
    // Nor does it give a role to itself or another one.
    for terminal in [a, b] {
        let role = ClientMsg::TermUpdate {
            terminal,
            session_id: None,
            meta: json!({ "role": "reviewer" }).as_object().cloned(),
        };
        let said = inside.request(&role).unwrap_err();
        assert!(said.starts_with("person_only"), "{said}");
    }

    let person_only = [
        RightsChange::Control { on: true },
        RightsChange::LinkAdd {
            target: local(b),
            answer_prompts: true,
        },
        RightsChange::LinkSetAnswer {
            target: local(b),
            answer_prompts: true,
        },
        RightsChange::Grant {
            request: Uuid::new_v4(),
            target: None,
            answer_prompts: false,
        },
    ];
    for change in &person_only {
        let err = inside
            .request(&ClientMsg::TermRights {
                terminal: a,
                change: change.clone(),
            })
            .unwrap_err();
        assert_eq!(code(&err), "person_only", "{change:?}: {err}");
    }
    // Nor does it say for the user that they saw something, or that it is done.
    let seen = ClientMsg::NoticeSeen {
        terminal: b,
        notice: Uuid::new_v4(),
        done: true,
    };
    assert_eq!(code(&inside.request(&seen).unwrap_err()), "person_only");
    let r = e.listed(a, |_| true);
    assert!(!r.control);
    assert!(r.links.iter().all(|l| !l.answer_prompts), "{r:?}");
    // Not person-only: allowed from there too.
    for change in [
        RightsChange::Control { on: false },
        RightsChange::LinkRemove { target: local(b) },
    ] {
        inside
            .request(&ClientMsg::TermRights {
                terminal: a,
                change,
            })
            .unwrap();
    }
    // Across Hosts: a Link given on the target's Host and Control on are a
    // person's too; refused before anything is looked up.
    let remote = ottiri_protocol::agent_control::TerminalRef {
        host: Some("gkey".into()),
        terminal: Uuid::new_v4(),
    };
    let err = inside
        .request(&ClientMsg::TermRights {
            terminal: a,
            change: RightsChange::InboundAdd {
                holder: remote.clone(),
                answer_prompts: false,
                write: ottiri_protocol::peer::PeerWrite {
                    id: Uuid::new_v4(),
                    expect: 0,
                },
            },
        })
        .unwrap_err();
    assert_eq!(code(&err), "person_only", "{err}");
    let err = inside
        .request(&ClientMsg::RingControl {
            change: ottiri_protocol::peer::ControlChange::Set {
                holder: remote,
                generation: 1,
            },
        })
        .unwrap_err();
    assert_eq!(code(&err), "person_only", "{err}");
    // `desktop.origin` from inside a Terminal: refused.
    let err = inside
        .request(&ClientMsg::DesktopOrigin { pid })
        .unwrap_err();
    assert_eq!(code(&err), "person_only", "{err}");

    // A process outside every Terminal: every one of them goes through.
    let me = std::process::id();
    let mut outside = Client::over(e.srv.connect_in_process_from(Role::Desktop, me).unwrap());
    outside.hello(range(1, 1));
    e.link(a, b, false).unwrap();
    // (Not the Link add: the Link exists already, and adding it again is `already_held`.)
    for change in [&person_only[0], &person_only[2]] {
        outside
            .request(&ClientMsg::TermRights {
                terminal: a,
                change: change.clone(),
            })
            .unwrap();
    }
    let r = e.listed(a, |r| r.control);
    assert!(r.links.iter().any(|l| l.answer_prompts), "{r:?}");
    // And it can ask where a process runs.
    assert_eq!(
        outside.request(&ClientMsg::DesktopOrigin { pid }).unwrap(),
        json!({"inTerminal": true})
    );
    assert_eq!(
        outside
            .request(&ClientMsg::DesktopOrigin { pid: me })
            .unwrap(),
        json!({"inTerminal": false})
    );
    assert_eq!(
        code(
            &outside
                .request(&ClientMsg::DesktopOrigin { pid: 999_999_999 })
                .unwrap_err()
        ),
        "caller_unverified"
    );

    // A process that cannot be read: refused.
    let mut unknown = Client::over(
        e.srv
            .connect_in_process_from(Role::Desktop, 999_999_999)
            .unwrap(),
    );
    unknown.hello(range(1, 1));
    let err = unknown
        .request(&ClientMsg::TermRights {
            terminal: b,
            change: RightsChange::Control { on: true },
        })
        .unwrap_err();
    assert_eq!(code(&err), "person_only", "{err}");
    assert!(!e.listed(b, |_| true).control);
}
