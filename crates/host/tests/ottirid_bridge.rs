mod common;

use common::{range, raw_spec, Client};
use ottiri_protocol::msg::{ClientMsg, ServerMsg};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

const BANNER: &[u8] = b"OTTIRI/1\n";

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ottirid"))
}

fn command() -> Command {
    let mut command = Command::new(binary());
    command
        .env_remove("OTTIRID_INTERNAL_PROFILE")
        .env_remove("OTTIRID_INTERNAL_PID")
        .env_remove("OTTIRID_INTERNAL_USER_SHELL_ENV");
    command
}

struct Daemon {
    child: Child,
    home: PathBuf,
    root: PathBuf,
    socket: PathBuf,
}

impl Daemon {
    fn start(parent: &Path) -> Self {
        Self::start_with_shell_mode(parent, false)
    }

    fn start_with_shell_mode(parent: &Path, user_shell: bool) -> Self {
        let home = parent.join("home");
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let root = home.join(".ottiri-local");
        let socket = root.join("xdg/runtime/ottirid.sock");
        let mut command = command();
        if user_shell {
            command.arg("--user-shell-env");
        }
        let mut child = command
            .args(["--profile".as_ref(), root.as_os_str(), "serve".as_ref()])
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", parent.join("ignored-runtime"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if socket.exists() && root.join("xdg/state/host.running").exists() {
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                let stderr = child
                    .stderr
                    .take()
                    .map(std::io::read_to_string)
                    .transpose()
                    .unwrap()
                    .unwrap_or_default();
                panic!("ottirid exited before bridge readiness: {status}: {stderr}");
            }
            assert!(Instant::now() < deadline, "ottirid did not become ready");
            std::thread::sleep(Duration::from_millis(20));
        }
        Self {
            child,
            home,
            root,
            socket,
        }
    }

    fn stop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    let _ = self.child.kill();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.child.wait();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Bridge {
    child: Child,
    client: Option<Client>,
}

impl Bridge {
    fn connect(home: &Path) -> Self {
        Self::run(command(), home)
    }

    fn run(mut command: Command, home: &Path) -> Self {
        let mut child = command
            .arg("connect")
            .env("HOME", home)
            .env("XDG_RUNTIME_DIR", home.join("wrong-runtime"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut banner = vec![0; BANNER.len()];
        stdout.read_exact(&mut banner).unwrap();
        assert_eq!(banner, BANNER);
        Self {
            child,
            client: Some(Client::from_io(stdout, stdin)),
        }
    }

    fn client(&mut self) -> &mut Client {
        self.client.as_mut().unwrap()
    }

    fn finish(mut self) -> (std::process::ExitStatus, String) {
        drop(self.client.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                let stderr = self
                    .child
                    .stderr
                    .take()
                    .map(read_stderr)
                    .unwrap_or_default();
                return (status, stderr);
            }
            assert!(Instant::now() < deadline, "bridge did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn read_stderr(stderr: ChildStderr) -> String {
    std::io::read_to_string(stderr).unwrap()
}

fn open_shell(daemon: &Daemon) -> (Client, Uuid, i32) {
    let project = daemon.home.join("project");
    fs::create_dir(&project).unwrap();
    let mut direct = Client::connect(&daemon.socket);
    direct.hello(range(1, 1));
    let terminal = Uuid::new_v4();
    let reply = direct.open(terminal, raw_spec(&project, Path::new("/bin/sh")));
    let pid = reply["pid"].as_i64().unwrap() as i32;
    (direct, terminal, pid)
}

#[test]
fn bridge_command_is_literal_and_accepts_no_path_or_command() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let before: Vec<_> = fs::read_dir(&home).unwrap().collect();
    for args in [
        vec!["connect", "serve"],
        vec!["connect", "--profile", "/tmp/other"],
    ] {
        let output = command()
            .args(args)
            .env("HOME", &home)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
    }
    let after: Vec<_> = fs::read_dir(&home).unwrap().collect();
    assert_eq!(after.len(), before.len());
}

#[test]
fn verified_bridge_acknowledges_input_and_resize_then_detach_keeps_pty() {
    let temp = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(temp.path());
    let daemon_pid = daemon.child.id();
    let (mut direct, terminal, shell_pid) = open_shell(&daemon);

    let mut bridge = Bridge::connect(&daemon.home);
    bridge
        .client()
        .hello_offering(range(1, 1), &["term.size.desktop"]);
    bridge
        .client()
        .request(&ClientMsg::TermAttach { terminal })
        .unwrap();
    bridge
        .client()
        .request(&ClientMsg::TermInput {
            terminal,
            data: "printf 'bridge-ack\\n'\n".into(),
            handled_completion_id: None,
            typed: None,
        })
        .unwrap();
    bridge.client().output_until(terminal, "bridge-ack");
    bridge
        .client()
        .request(&ClientMsg::TermResize {
            terminal,
            cols: 91,
            rows: 27,
        })
        .unwrap();
    bridge
        .client()
        .expect_msg("authoritative term.size after resize", |message| {
            matches!(
                message,
                ServerMsg::TermSize {
                    terminal: id,
                    cols: 91,
                    rows: 27,
                } if *id == terminal
            )
        });
    bridge
        .client()
        .request(&ClientMsg::TermDetach { terminal })
        .unwrap();
    let (status, stderr) = bridge.finish();
    assert!(status.success(), "{status}: {stderr}");

    assert_eq!(daemon.child.id(), daemon_pid, "bridge replaced the Host");
    assert!(common::alive(shell_pid), "detach ended the PTY process");
    direct.attach(terminal);
    direct.marker(terminal, "survived-detach");
}

#[test]
fn desktop_bridge_creates_and_ends_sessions_in_either_shell_mode() {
    for user_shell in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let daemon = Daemon::start_with_shell_mode(temp.path(), user_shell);
        let project = daemon.home.join("project");
        fs::create_dir(&project).unwrap();
        let mut bridge = Bridge::connect(&daemon.home);
        let client = bridge.client();
        client.hello(range(1, 1));
        let terminal = Uuid::new_v4();
        let reply = client.open(terminal, raw_spec(&project, Path::new("/bin/sh")));
        let pid = reply["pid"].as_i64().unwrap() as i32;
        client.attach(terminal);
        client.marker(terminal, "through-desktop-bridge");
        client.request(&ClientMsg::TermClose { terminal }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while common::alive(pid) {
            assert!(Instant::now() < deadline, "End left the shell running");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn host_loss_exits_while_bridge_input_stays_open() {
    let temp = tempfile::tempdir().unwrap();
    let mut daemon = Daemon::start(temp.path());
    let (_direct, terminal, _) = open_shell(&daemon);
    let mut bridge = Bridge::connect(&daemon.home);
    bridge.client().hello(range(1, 1));
    bridge
        .client()
        .request(&ClientMsg::TermAttach { terminal })
        .unwrap();

    daemon.child.kill().unwrap();
    let _ = daemon.child.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(status) = bridge.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "bridge stayed blocked on its still-open stdin after Host loss"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "bridge exit after Host loss: {status}");
    assert!(
        bridge.client.is_some(),
        "test closed bridge input prematurely"
    );
}

/// The bridge itself refuses a hello that asks for the agent surface, under whatever name it
/// is installed.
#[test]
fn the_bridge_refuses_the_agent_surface_under_any_name() {
    let temp = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(temp.path());
    let renamed = temp.path().join("remote-helper");
    fs::copy(binary(), &renamed).unwrap();
    for program in [binary(), renamed] {
        let mut bridge = Bridge::run(Command::new(program), &daemon.home);
        bridge.client().send(
            &ClientMsg::Hello(ottiri_protocol::msg::Hello {
                protocol: range(1, 1),
                version: "test".into(),
                capabilities: vec!["agent.surface".into()],
                build: None,
            }),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while bridge.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the bridge went on");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn stale_wrong_profile_receipt_is_denied_before_banner() {
    let first_temp = tempfile::tempdir().unwrap();
    let second_temp = tempfile::tempdir().unwrap();
    let first = Daemon::start(first_temp.path());
    let second = Daemon::start(second_temp.path());
    fs::copy(
        second.root.join("xdg/state/host.running"),
        first.root.join("xdg/state/host.running"),
    )
    .unwrap();

    let output = command()
        .arg("connect")
        .env("HOME", &first.home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "banner leaked: {:?}",
        output.stdout
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does not match its profile receipts")
            || stderr.contains("stale or forged"),
        "{stderr}"
    );
}

#[test]
fn missing_existing_host_fails_once_without_preparing_or_retrying() {
    let temp = tempfile::tempdir().unwrap();
    let mut daemon = Daemon::start(temp.path());
    daemon.stop();
    let marker_before = fs::read(daemon.root.join(".ottiri-profile-v2")).unwrap();
    let receipt_before = fs::read(daemon.root.join("xdg/state/host.running")).unwrap();

    let started = Instant::now();
    let output = command()
        .arg("connect")
        .env("HOME", &daemon.home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        fs::read(daemon.root.join(".ottiri-profile-v2")).unwrap(),
        marker_before
    );
    assert_eq!(
        fs::read(daemon.root.join("xdg/state/host.running")).unwrap(),
        receipt_before
    );
    assert!(!daemon.socket.exists());
}
