//! A paired phone keeps working with a native Ottiri Host: the real `ottirid` executable
//! joins the phone's Ring as an additional Host over the production Relay code on workerd,
//! then restarts, moves to another build and back, and is removed. `OTTIRI_TEST_HOST` names
//! an isolated local build of `ottirid`; without it the test is ignored.
#![cfg(target_os = "linux")]

mod common;
mod computers;

use common::*;
use computers::{Computer, Workerd, WAIT};
use ottiri_ffi::{FfiError, HostSession, LiveEvent, LiveListener, LiveState};
use ottiri_protocol::ring::device_code::DeviceCode;
use ottiri_protocol::ring::{Member, SignKey};
use ottiri_protocol::LaunchSpec;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct View(Mutex<Vec<LiveState>>);
impl LiveListener for View {
    fn on_event(&self, event: LiveEvent) -> Result<(), FfiError> {
        if let LiveEvent::State { state } = event {
            self.0.lock().unwrap().push(state);
        }
        Ok(())
    }
}

struct Native {
    profile: PathBuf,
    child: Option<Child>,
}
impl Native {
    fn command(&self, build: &Path, args: &[&std::ffi::OsStr]) -> Command {
        let mut c = Command::new(build);
        c.arg("--profile").arg(&self.profile).args(args);
        c.stdin(Stdio::null());
        c
    }
    fn start(&mut self, build: &Path) {
        let mut c = self.command(build, &["serve".as_ref()]);
        self.child = Some(c.stdout(Stdio::null()).spawn().unwrap());
        wait_until("the native Host listens", WAIT, || {
            std::os::unix::net::UnixStream::connect(self.socket()).is_ok()
        });
    }
    fn stop(&mut self) {
        let mut child = self.child.take().unwrap();
        let pid = child.id().to_string();
        assert!(Command::new("kill").arg(pid).status().unwrap().success());
        assert!(child.wait().unwrap().success());
    }
    fn change(&self, build: &Path, args: &[&std::ffi::OsStr]) {
        let status = self.command(build, args).stdout(Stdio::null()).status();
        assert!(status.unwrap().success(), "{args:?}");
    }
    fn socket(&self) -> PathBuf {
        self.profile.join("xdg/runtime/ottirid.sock")
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn key_text(key: &SignKey) -> String {
    let v = serde_json::to_value(key).unwrap();
    v.as_str().unwrap().to_string()
}

/// The phone types `text` into `agent` on a session later than epoch `after`; returns the
/// pid of the agent that read it, once, and the epoch.
fn steer(
    phone: &Phone,
    host: &str,
    agent: &str,
    project: &Path,
    text: &str,
    after: u64,
) -> (u32, u64) {
    let ready = |h: &&ottiri_ffi::HostView| {
        h.member.sign_key == host
            && h.session == HostSession::Ready
            && !h.stale
            && h.session_epoch > after
            && h.terminals.iter().any(|t| t.id == agent)
    };
    let s = phone.rec.wait("the native Host lists the agent", |s| {
        s.hosts.iter().any(|h| ready(&h))
    });
    let epoch = s.hosts.iter().find(ready).unwrap().session_epoch;
    let view = Arc::new(View::default());
    let live = phone
        .h
        .open_live(host.into(), agent.into(), view.clone())
        .expect("open_live");
    wait_until("live", WAIT, || {
        view.0.lock().unwrap().contains(&LiveState::Live)
    });
    // Input meant for the Host's previous run is refused, never delivered to this one.
    if after > 0 {
        assert!(!live.input("obsolete\r".into(), None, after));
    }
    assert!(live.input(format!("{text}\r"), None, epoch));
    let receipts = || {
        let all = std::fs::read_to_string(project.join("receipts.log")).unwrap_or_default();
        let mine = all.lines().filter(|l| l.ends_with(&format!(" {text}")));
        mine.map(str::to_string).collect::<Vec<_>>()
    };
    wait_until("the agent read the phone's input", WAIT, || {
        !receipts().is_empty()
    });
    live.close();
    let got = receipts();
    assert_eq!(got.len(), 1, "input delivered once: {got:?}");
    let all = std::fs::read_to_string(project.join("receipts.log")).unwrap();
    assert!(!all.contains("obsolete"));
    (got[0].split(' ').next().unwrap().parse().unwrap(), epoch)
}

#[test]
#[ignore = "needs OTTIRI_TEST_HOST, an isolated local ottirid build"]
fn a_phone_keeps_a_native_host_across_restart_upgrade_rollback_and_loses_it_on_removal() {
    fake_agents();
    let first = PathBuf::from(std::env::var_os("OTTIRI_TEST_HOST").expect("OTTIRI_TEST_HOST"));
    let temp = tempfile::Builder::new()
        .prefix("nh-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    // Another build: a trailing byte changes the digest, not the program.
    let second = root.join("ottirid-second");
    std::fs::copy(&first, &second).unwrap();
    let mut image = std::fs::OpenOptions::new()
        .append(true)
        .open(&second)
        .unwrap();
    image.write_all(b"X").unwrap();
    drop(image);

    // The phone is paired with the existing Computer first, as in daily use.
    let relay = Workerd::start();
    let desk = Computer::new(&relay);
    desk.create();
    let phone = Phone::new();
    let (offer, _) = desk.offer();
    phone.pair(&offer).expect("pairs");
    phone.connect();

    let mut native = Native {
        profile: root.join("profile"),
        child: None,
    };
    native.start(&first);
    let url = relay.url();
    let mut pairing = native
        .command(&first, &["pair".as_ref(), "--relay".as_ref(), url.as_ref()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut words = String::new();
    BufReader::new(pairing.stdout.as_mut().unwrap())
        .read_line(&mut words)
        .unwrap();
    let code = DeviceCode::parse(words.trim()).unwrap();
    let before = desk.head();
    desk.ring.approve_device_code(&code).unwrap();
    assert!(pairing.wait().unwrap().success());
    let host = {
        let after = desk.head();
        let added = |m: &&Member| before.member(&m.sign_key).is_none();
        after.roster().members.iter().find(added).unwrap().sign_key
    };

    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join(".handoff"), "").unwrap();
    let (agent, shell) = {
        let mut d = Desk::at(&native.socket());
        let agent = d.open_agent(&project, "agent");
        let shell = d.open(
            LaunchSpec {
                cwd: project.to_string_lossy().into_owned(),
                shell_mode: Some("raw".into()),
                shell_command: Some("/bin/sh".into()),
                ..Default::default()
            },
            "shell",
        );
        (agent, shell)
    };
    let host_key = key_text(&host);

    let (pid, epoch) = steer(&phone, &host_key, &agent, &project, "first", 0);
    let again = steer(&phone, &host_key, &agent, &project, "second", 0);
    assert_eq!((pid, epoch), again, "the same agent process");

    // The raw shell is neither listed nor opened, though the phone may name it.
    let hidden = |what: &str| {
        let s = phone.rec.last().unwrap();
        let listed = s.hosts.iter().flat_map(|h| &h.terminals);
        assert!(listed.clone().all(|t| t.id != shell), "{what}");
        let view = Arc::new(View::default());
        let live = phone
            .h
            .open_live(host_key.clone(), shell.clone(), view.clone())
            .expect("open_live");
        wait_until("the raw shell is refused", WAIT, || {
            let states = view.0.lock().unwrap();
            let end = |s: &LiveState| matches!(s, LiveState::Gone | LiveState::Refused { .. });
            states.iter().any(end)
        });
        assert!(!view.0.lock().unwrap().contains(&LiveState::Live), "{what}");
        let epochs = s.hosts.iter().map(|h| h.session_epoch);
        for epoch in epochs {
            assert!(!live.input("x".into(), None, epoch));
        }
        live.close();
    };
    hidden("before restart");

    native.stop();
    native.start(&first);
    let (restarted, epoch) = steer(&phone, &host_key, &agent, &project, "after-restart", epoch);
    assert_ne!(restarted, pid, "a restart starts a new process");

    native.stop();
    let from = ["upgrade".as_ref(), "--from".as_ref(), first.as_os_str()];
    native.change(&second, &from);
    native.start(&second);
    let (_, epoch) = steer(&phone, &host_key, &agent, &project, "after-upgrade", epoch);
    hidden("after upgrade");

    native.stop();
    let to = ["rollback".as_ref(), "--to".as_ref(), first.as_os_str()];
    native.change(&second, &to);
    native.start(&first);
    steer(&phone, &host_key, &agent, &project, "after-rollback", epoch);
    hidden("after rollback");

    // Removing the native Host leaves the phone and the original Computer as they were.
    desk.ring.remove_member(&host).unwrap();
    phone.rec.wait("only the native Host left", |s| {
        s.hosts.len() == 1 && s.hosts[0].member.sign_key != host_key
    });
    desk.connected();
}
