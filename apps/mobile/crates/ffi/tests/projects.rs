//! Projects across Hosts from the phone, against in-process Daemons with real repositories: one
//! repository is one Project wherever it is, what a person changes on the phone reaches every
//! Host, and an older Host is shown by folder.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{FfiError, HostSession, HostView, RingSnapshot, TerminalView};
use ottiri_protocol::msg::{ClientMsg, TerminalInfo};
use ottiri_protocol::projects::{chosen, folder_id, Held};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

const REPO: &str = "git:example.com/team/relay";

/// Makes `folder` a repository with this remote.
fn repository(folder: &Path) {
    let url = "git@example.com:team/relay.git";
    for args in [&["init", "-q"][..], &["remote", "add", "origin", url]] {
        let mut git = std::process::Command::new("git");
        assert!(git
            .current_dir(folder)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
}

/// An agent worked in `folder`: only then does a Host say anything about it to a phone.
fn history(home: &DaemonHome, folder: &Path) {
    let sid = uuid::Uuid::new_v4().to_string();
    let file = home.claude_file(folder, &sid);
    let line = json!({"type": "user", "cwd": folder, "message": {"role": "user", "content": "hi"}});
    home.append_line(&file, &line);
}

fn paired(w: &World) -> Phone {
    let phone = Phone::new();
    w.pair(&phone);
    phone.connect();
    phone
}

fn terminal(s: &RingSnapshot, id: &str) -> Option<(HostView, TerminalView)> {
    let mut all = s.hosts.iter();
    all.find_map(|h| Some((h.clone(), h.terminals.iter().find(|t| t.id == id)?.clone())))
}

fn wait_project(phone: &Phone, what: &str, id: &str, project: Option<&str>) -> RingSnapshot {
    phone.rec.wait(what, |s| {
        terminal(s, id).is_some_and(|(h, t)| {
            h.session == HostSession::Ready && !h.stale && t.project.as_deref() == project
        })
    })
}

fn move_to(phone: &Phone, id: &str, project: &str) -> Result<(), FfiError> {
    let (h, _) = terminal(&phone.rec.last().unwrap(), id).expect("listed");
    let (host, epoch) = (h.member.sign_key, h.session_epoch);
    block_on(
        phone
            .h
            .move_terminal(host, id.into(), project.into(), epoch),
    )
}

fn choice(list: &[TerminalInfo], id: &str) -> Option<String> {
    let t = list.iter().find(|t| t.terminal.to_string() == id)?;
    chosen(&t.meta).map(str::to_owned)
}

/// The Host's own list says `name` for `project`; `None`: nothing about it.
fn wait_host_name(desk: &mut Desk, project: &str, name: Option<&str>) {
    let ask = ClientMsg::Call {
        method: "projects_get".into(),
        params: json!({}),
    };
    let until = std::time::Instant::now() + T;
    loop {
        let held: Held = serde_json::from_value(desk.request(&ask).unwrap()).unwrap();
        let mut entries = held.list.entries().filter(|(id, _)| *id == project);
        if entries.next().and_then(|(_, it)| it.name.as_deref()) == name {
            return;
        }
        assert!(std::time::Instant::now() < until, "{:?}", held.list);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn one_repository_on_two_hosts_is_one_project_and_an_older_host_is_shown_by_folder() {
    let w = World::new();
    let second = w.second_host(None);
    let older = w.second_host(Some(Arc::new(|c| {
        c.hide_capabilities = vec![ottiri_protocol::cap::PROJECTS.into()];
    })));
    let mut ids = vec![];
    for (home, srv, name) in [
        (&w.home, w.srv.as_ref().unwrap(), "relay"),
        (&second.home, &second.srv, "work/other-name"),
        (&older.home, &older.srv, "relay"),
    ] {
        let folder = home.project(name);
        repository(&folder);
        ids.push(Desk::new(srv).open_agent(&folder, "chat"));
    }
    let outside = w.desk().open_agent(&w.home.project("notes"), "chat");
    let phone = paired(&w);
    wait_project(&phone, "the first", &ids[0], Some(REPO));
    wait_project(&phone, "the second", &ids[1], Some(REPO));
    wait_project(&phone, "outside a repository", &outside, None);
    let old = folder_id(&older.home.project("relay").to_string_lossy());
    let s = wait_project(&phone, "the older Host", &ids[2], Some(&old));
    let shown: Vec<_> = s
        .projects
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str(), p.changeable))
        .collect();
    assert_eq!(
        shown,
        [(REPO, "relay", true), (&old[..], "relay", false)],
        "sorted by name, then by id"
    );
    let unsupported = Err(FfiError::Unsupported {
        capability: "projects".into(),
    });
    assert_eq!(move_to(&phone, &ids[2], REPO), unsupported);

    // Renamed on the phone: one name on both, and the older Host is not asked.
    phone
        .h
        .rename_project(REPO.into(), " Core ".into())
        .unwrap();
    for srv in [w.srv.as_ref().unwrap(), &second.srv] {
        wait_host_name(&mut Desk::new(srv), REPO, Some("Core"));
    }
    let (_, t) = terminal(&phone.rec.last().unwrap(), &ids[1]).unwrap();
    assert_eq!(t.project_name.as_deref(), Some("Core"));
}

/// Also when the app was closed in between: what is not carried yet is kept.
#[test]
fn what_was_changed_while_a_host_was_offline_reaches_it_later() {
    let mut w = World::new();
    let second = w.second_host(None);
    let mut desk = Desk::new(&second.srv);
    let id = desk.open_agent(&second.home.project("web"), "chat");
    let phone = paired(&w);
    let first = w.daemon.sign_key.to_b64();
    phone.rec.wait("both", |s| {
        let ready = |h: &&HostView| h.session == HostSession::Ready && !h.stale;
        s.hosts.iter().filter(ready).count() == 2 && s.hosts.iter().any(|h| h.terminals.len() == 1)
    });
    w.stop_daemon();
    phone.rec.wait("the first is offline", |s| {
        let mut hosts = s.hosts.iter();
        hosts.any(|h| h.member.sign_key == first && h.session != HostSession::Ready)
    });
    let project = phone.h.create_project("Launch".into()).unwrap();
    move_to(&phone, &id, &project).unwrap();
    desk.wait_terminals("the choice", |l| {
        choice(l, &id).as_deref() == Some(&project)
    });
    wait_host_name(&mut desk, &project, Some("Launch"));
    // Its last change is written before the app is gone.
    wait_until("the list is kept", T, || {
        std::fs::read_to_string(phone.path("projects.json"))
            .is_ok_and(|text| text.contains("Launch"))
    });
    let phone = phone.restart(|_| {});
    second.srv.shutdown();
    w.start_daemon();
    phone.connect();
    wait_host_name(&mut w.desk(), &project, Some("Launch"));
    // It belongs to the Ring.
    block_on(phone.h.forget()).unwrap();
    assert!(!phone.path("projects.json").exists());
    assert_eq!(phone.h.create_project("x".into()), Err(FfiError::NotPaired));
}

#[test]
fn a_session_is_moved_to_a_project_to_none_and_back_to_its_folders() {
    let w = World::new();
    let folder = w.home.project("relay");
    repository(&folder);
    let mut desk = w.desk();
    let id = desk.open_agent(&folder, "chat");
    let phone = paired(&w);
    wait_project(&phone, "suggested", &id, Some(REPO));

    move_to(&phone, &id, "").unwrap();
    let s = wait_project(&phone, "none", &id, None);
    desk.wait_terminals("chosen: none", |l| choice(l, &id).as_deref() == Some(""));
    let offered = terminal(&s, &id).unwrap().1.suggested_project.unwrap();
    assert_eq!((&offered.id[..], &offered.name[..]), (REPO, "relay"));

    // A deleted one is still offered, and is there again for whoever chooses it.
    phone.h.delete_project(REPO.into()).unwrap();
    let s = phone.rec.wait("deleted", |s| s.projects.is_empty());
    assert_eq!(
        terminal(&s, &id).unwrap().1.suggested_project,
        Some(offered)
    );
    move_to(&phone, &id, REPO).unwrap();
    wait_project(&phone, "back", &id, Some(REPO));
    // It follows its folder: a later change of the folder's Project counts for it.
    desk.wait_terminals("no choice", |l| choice(l, &id).is_none());
    let core = phone.h.create_project("Core".into()).unwrap();
    phone.h.join_project(REPO.into(), core.clone()).unwrap();
    let s = wait_project(&phone, "joined", &id, Some(&core));
    let parts = &s.projects[0].parts;
    assert_eq!((parts.len(), &parts[0].id[..]), (1, REPO));
    phone.h.separate_project(REPO.into()).unwrap();
    wait_project(&phone, "separated", &id, Some(REPO));

    assert_eq!(
        phone.h.create_project("a\nb".into()),
        Err(FfiError::InvalidName {
            reason: "controls".into(),
            max_chars: 80
        })
    );
    let stale = block_on(
        phone
            .h
            .move_terminal(w.daemon.sign_key.to_b64(), id.clone(), core, 99),
    );
    let session = Err(FfiError::Stale {
        reason: "session".into(),
    });
    assert_eq!(stale, session);
}

#[test]
fn a_new_chat_has_a_choice_only_when_a_person_made_one() {
    let w = World::new();
    let (relay, notes) = (w.home.project("relay"), w.home.project("notes"));
    repository(&relay);
    for folder in [&relay, &notes] {
        history(&w.home, folder);
    }
    let unknown = w.home.project("unknown");
    repository(&unknown);
    let mut desk = w.desk();
    let phone = paired(&w);
    let host = w.daemon.sign_key.to_b64();
    phone.rec.wait("ready", |s| {
        s.hosts.iter().any(|h| h.session == HostSession::Ready)
    });
    let path = |it: &Path| it.to_string_lossy().into_owned();
    let folders = [&relay, &notes, &unknown].map(|it| path(it)).to_vec();
    let at = block_on(phone.h.projects_at(host.clone(), folders)).unwrap();
    let at: Vec<_> = at.into_iter().map(|it| it.map(|it| it.name)).collect();
    assert_eq!(at, [Some("relay".into()), None, None]);

    let project = phone.h.create_project("Launch".into()).unwrap();
    for chosen in [None, Some(String::new()), Some(project.clone())] {
        let id = block_on(phone.h.start_chat(
            host.clone(),
            path(&relay),
            "claude".into(),
            "go".into(),
            "relay".into(),
            chosen.clone(),
        ))
        .unwrap();
        let list = desk.wait_terminals("started", |l| {
            l.iter().any(|t| t.terminal.to_string() == id)
        });
        assert_eq!(choice(&list, &id), chosen);
        let shown = match chosen.as_deref() {
            None => Some(REPO),
            Some("") => None,
            Some(id) => Some(id),
        };
        wait_project(&phone, "shown", &id, shown);
    }
    wait_host_name(&mut desk, &project, Some("Launch"));
}
