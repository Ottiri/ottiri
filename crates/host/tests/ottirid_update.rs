//! A window of its owner moves a Host to a newer build: the real `ottirid`, and as the newer
//! build a script that names one and never serves. Nothing here is signed or downloaded.
mod common;

use base64::Engine;
use common::*;
use ottiri_pair::change;
use ottiri_protocol::build::BuildId;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn until<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited in vain: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A copy of this build in a folder of its own, as an installed one lies there.
fn installed(h: &TestHome, name: &str) -> PathBuf {
    let folder = h.root().join("builds").join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    let program = folder.join("ottirid");
    fs::copy(bin(), &program).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program
}

fn ottirid(program: &Path, h: &TestHome, step: &str, with: Option<&Path>) -> Child {
    Command::new(program)
        .arg("--profile")
        .arg(&h.profile().root)
        .arg(step)
        .args(with)
        .env("OTTIRI_LOCAL_RELAY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// The Host of this profile once it answers, when it is another process than `before`.
fn host_after(h: &TestHome, host: &DaemonGuard, before: i32) -> PathBuf {
    until("another Host runs", || {
        let now = host.pid().filter(|pid| *pid != before && alive(*pid))?;
        std::os::unix::net::UnixStream::connect(h.paths().socket).ok()?;
        fs::canonicalize(ottiri_platform::process::program(now).ok()?).ok()
    })
}

/// The process of the shell in `terminal`, which has to answer.
fn shell(h: &TestHome, c: &mut Client, terminal: Uuid) -> i32 {
    let answer = h.root().join(Uuid::new_v4().simple().to_string());
    c.input(terminal, &format!("echo $$. > {}\n", answer.display()));
    until("the shell answers", || {
        let said = fs::read_to_string(&answer).ok()?;
        said.trim().strip_suffix('.')?.parse().ok()
    })
}

/// A program that runs here, says that it is `build`, and fails when it should serve.
fn script(build: &BuildId) -> String {
    let stamp = format!("@@OTTIRI-BUILD-V1:{build}:{}@@", build.time);
    format!("#!/bin/sh\n# {stamp}\n[ \"$*\" = --version ]\n")
}

/// Give the Host `build` as a window does. The folder it now lies in is beside `own`.
fn hand_over(c: &mut Client, build: &BuildId) -> Result<Value, String> {
    let program = script(build);
    let programs = json!([{
        "name": "ottirid",
        "size": program.len(),
        "sha256": format!("{:x}", Sha256::digest(&program)),
    }]);
    c.call(
        "host_update_begin",
        json!({ "build": build, "programs": programs }),
    )?;
    let data = base64::engine::general_purpose::STANDARD.encode(&program);
    let piece = json!({ "name": "ottirid", "offset": 0, "data": data });
    c.call("host_update_put", piece)?;
    c.call("host_update_end", json!({}))
}

/// An update ends the sessions of a Host only once everything is in place: a later build, still
/// the one that was checked, and the sessions saved. Until then they go on, with their
/// processes. A build that then does not come up is undone, and the sessions return.
#[test]
fn an_update_ends_sessions_only_when_everything_is_in_place() {
    let h = TestHome::new();
    let own = installed(&h, "old");

    // Also the Host that starts by itself at the end.
    let host = DaemonGuard::new(&h);
    let _served = ServeProc {
        child: ottirid(&own, &h, "serve", None),
    };
    let mut c = Client::connect(&h.paths().socket);
    c.timeout = Duration::from_secs(30);
    let old = c.hello(range(1, 1)).0.build;
    let old = old.expect("this checkout has no commit, so its build cannot be updated");
    let session = Uuid::new_v4();
    c.open(session, sh_spec(&h.project("river")));
    let (process, before) = (shell(&h, &mut c, session), host.pid().unwrap());

    let build = |commit: &str, time| BuildId {
        commit: commit.into(),
        dirty: None,
        time,
    };
    let refused = |why: &str, c: &mut Client, answer: Result<Value, String>| {
        assert!(answer.is_err(), "{why}: {answer:?}");
        assert_eq!(shell(&h, c, session), process, "{why}");
        assert_eq!(host.pid(), Some(before), "{why}");
    };

    let answer = hand_over(&mut c, &build("0ddba11c0de5", old.time - 1));
    refused("an older build", &mut c, answer);

    let new = build("facade0ddba1", old.time + 1);
    let placed = h.root().join("builds").join(&new.commit).join("ottirid");
    let apply = json!({ "build": new });
    hand_over(&mut c, &new).unwrap();
    fs::write(&placed, script(&build("0ddba11c0de5", old.time + 2))).unwrap();
    let answer = c.call("host_update_apply", apply.clone());
    refused("another program lies there now", &mut c, answer);
    fs::remove_file(&placed).unwrap();
    fs::remove_dir(placed.parent().unwrap()).unwrap();
    hand_over(&mut c, &new).unwrap();

    // Something that no file can replace, whoever runs this test.
    let (records, aside) = (h.paths().state, h.root().join("aside"));
    fs::rename(&records, &aside).unwrap();
    fs::create_dir_all(records.join("in-the-way")).unwrap();
    let answer = c.call("host_update_apply", apply.clone());
    refused("the sessions cannot be saved", &mut c, answer);

    // The same request once they can.
    fs::remove_dir_all(&records).unwrap();
    fs::rename(&aside, &records).unwrap();
    c.call("host_update_apply", apply).unwrap();
    assert!(wait_dead(process, Duration::from_secs(30)));
    drop(c);
    assert_eq!(host_after(&h, &host, before), own);
    let mut c = Client::connect(&h.paths().socket);
    c.timeout = Duration::from_secs(30);
    c.hello(range(1, 1));
    c.attach(session);
    assert_ne!(shell(&h, &mut c, session), process);
    let info = c.call("host_update_info", json!({})).unwrap();
    assert!(info["lastFailure"].is_string(), "{info}");
}

/// A Host that was in its Ring is updated for good only once the new build is there again.
/// One that works on its own computer but does not get there is out of its owner's reach, so
/// until then the way back stays open.
#[test]
fn a_host_that_does_not_reach_its_ring_again_can_still_go_back() {
    let h = TestHome::new();
    let (old, new) = (installed(&h, "old"), installed(&h, "new"));
    // The same program, but another build to the profile.
    let mut other = fs::OpenOptions::new().append(true).open(&new).unwrap();
    std::io::Write::write_all(&mut other, b"\n").unwrap();
    drop(other);
    let host = DaemonGuard::new(&h);
    let first = ServeProc {
        child: ottirid(&old, &h, "serve", None),
    };
    drop(connect_socket(&h.paths().socket));
    drop(first);

    // As the old Host leaves it to the new one. This profile is in no Ring, so the new one
    // never gets there.
    let root = &h.profile().root;
    change::begin_trial(root, &old, &new, true).unwrap();
    let mut updated = ServeProc {
        child: ottirid(&new, &h, "take-over", Some(&old)),
    };
    let pid = updated.pid();
    let watched = pid.to_string();
    let mut watcher = ServeProc {
        child: ottirid(&old, &h, "watch-over", Some(Path::new(&watched))),
    };
    let mut c = Client::connect(&h.paths().socket);
    c.hello(range(1, 1));
    // Longer than a Host has to stay after everything else is good.
    let waited = Instant::now() + Duration::from_secs(5);
    while Instant::now() < waited {
        assert!(change::must_connect(root), "accepted without its Ring");
        std::thread::sleep(Duration::from_millis(50));
    }
    updated.child.kill().unwrap();
    updated.child.wait().unwrap();
    assert_eq!(host_after(&h, &host, pid), old);
    assert!(watcher.wait_exit(Duration::from_secs(60)).is_some());
    assert!(!change::must_connect(root));
    assert!(change::last_failure(root).is_some());
}
