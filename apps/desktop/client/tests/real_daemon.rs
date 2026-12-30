//! On Windows the window tests cover this: they drive the same client with a real Host.
#![cfg(unix)]

use ottiri_client::{Client, Event, Reader};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(15);

enum Received {
    Event(Event),
    Error(String),
}

struct Daemon {
    child: Child,
    _home: TempDir,
    project: PathBuf,
    socket: PathBuf,
}

impl Daemon {
    fn start() -> Self {
        let daemon = std::env::var_os("OTTIRI_TEST_DAEMON")
            .map(PathBuf::from)
            .expect("Set OTTIRI_TEST_DAEMON to the absolute path of a locally built ottirid");
        assert!(
            daemon.is_file(),
            "real test Daemon missing: {}",
            daemon.display()
        );

        let home = tempfile::Builder::new()
            .prefix("ottiri-client-")
            .tempdir_in(std::fs::canonicalize("/tmp").unwrap())
            .unwrap();
        let runtime = home.path().join("run");
        let project = home.path().join("project");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&project).unwrap();

        let child = Command::new(&daemon)
            .arg("--profile")
            .arg(home.path().join("profile"))
            .arg("serve")
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let endpoint = home.path().join("profile/home/.ottiri/run/daemon.endpoint");
        let deadline = Instant::now() + WAIT;
        let socket = loop {
            if let Ok(record) = fs::read_to_string(&endpoint) {
                let mut lines = record.lines();
                let recorded_pid: u32 = lines.next().unwrap().parse().unwrap();
                let socket = PathBuf::from(lines.next().unwrap());
                assert_eq!(recorded_pid, child.id());
                if socket.exists() {
                    break socket;
                }
            }
            assert!(Instant::now() < deadline, "Daemon did not publish endpoint");
            thread::sleep(Duration::from_millis(20));
        };

        Self {
            child,
            _home: home,
            project,
            socket,
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pump(mut reader: Reader) -> (Receiver<Received>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || loop {
        match reader.next_event() {
            Ok(event) => {
                if tx.send(Received::Event(event)).is_err() {
                    break;
                }
            }
            Err(error) => {
                let _ = tx.send(Received::Error(format!("{error:#}")));
                break;
            }
        }
    });
    (rx, handle)
}

fn receive(rx: &Receiver<Received>) -> Received {
    rx.recv_timeout(WAIT)
        .expect("timed out waiting for terminal event")
}

fn wait_for(
    rx: &Receiver<Received>,
    output: &mut Vec<u8>,
    mut predicate: impl FnMut(&Event, &[u8]) -> bool,
) -> Event {
    loop {
        match receive(rx) {
            Received::Event(event) => {
                if let Event::Output(data) = &event {
                    output.extend_from_slice(data);
                }
                if predicate(&event, output) {
                    return event;
                }
            }
            Received::Error(error) => panic!("reader failed: {error}"),
        }
    }
}

fn expected_title(shell: &Path) -> String {
    shell.file_name().unwrap().to_string_lossy().into_owned()
}

#[test]
fn real_isolated_daemon_open_attach_replay_and_close() {
    let daemon = Daemon::start();
    let wrong = daemon.pid().checked_add(1).unwrap();
    let error = Client::connect(&daemon.socket, wrong)
        .err()
        .expect("wrong peer PID must be refused");
    assert!(format!("{error:#}").contains("does not match expected PID"));

    let terminal = Uuid::new_v4();
    let shell = Path::new("/bin/sh");
    let mut client = Client::connect(&daemon.socket, daemon.pid()).unwrap();
    assert!(client.list().unwrap().is_empty());
    client.open_shell(terminal, &daemon.project, shell).unwrap();
    let sessions = client.list().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, terminal);
    assert_eq!(sessions[0].title, expected_title(shell));
    assert_eq!(
        sessions[0].cwd,
        daemon.project.canonicalize().unwrap().to_string_lossy()
    );
    assert!(sessions[0].running);

    let (reader, mut writer) = client.attach(terminal).unwrap();
    let (rx, reader_thread) = pump(reader);
    assert!(matches!(receive(&rx), Received::Event(Event::Size(80, 24))));
    writer
        .input(1, "printf x >> receipt; printf 'REPLAY-%s\\n' 'MARK'\r")
        .unwrap();
    let mut output = Vec::new();
    let mut acked = false;
    let mut marked = false;
    while !(acked && marked) {
        match receive(&rx) {
            Received::Event(Event::Ack(1)) => acked = true,
            Received::Event(Event::Output(data)) => {
                output.extend_from_slice(&data);
                marked = output
                    .windows(b"REPLAY-MARK".len())
                    .any(|w| w == b"REPLAY-MARK");
            }
            Received::Event(event) => panic!("unexpected first-attach event: {event:?}"),
            Received::Error(error) => panic!("reader failed: {error}"),
        }
    }
    assert_eq!(fs::read(daemon.project.join("receipt")).unwrap(), b"x");

    writer.shutdown().unwrap();
    // The shell's next prompt can still be on its way.
    let last = loop {
        match receive(&rx) {
            Received::Event(Event::Output(_)) => {}
            last => break last,
        }
    };
    match last {
        Received::Error(error) => {
            assert!(error.contains("shut down") || error.contains("disconnected"))
        }
        Received::Event(event) => panic!("shutdown did not wake reader with closure: {event:?}"),
    }
    reader_thread.join().unwrap();

    let client = Client::connect(&daemon.socket, daemon.pid()).unwrap();
    let (reader, mut writer) = client.attach(terminal).unwrap();
    let (rx, reader_thread) = pump(reader);
    assert!(matches!(receive(&rx), Received::Event(Event::Size(80, 24))));
    let mut replay = Vec::new();
    wait_for(&rx, &mut replay, |_, bytes| {
        bytes
            .windows(b"REPLAY-MARK".len())
            .any(|w| w == b"REPLAY-MARK")
    });

    writer.resize(2, 100, 30).unwrap();
    let mut saw_size = false;
    let mut saw_resize_ack = false;
    while !(saw_size && saw_resize_ack) {
        match receive(&rx) {
            Received::Event(Event::Size(100, 30)) => saw_size = true,
            Received::Event(Event::Ack(2)) => saw_resize_ack = true,
            Received::Event(Event::Output(_)) => {}
            Received::Event(event) => panic!("unexpected resize event: {event:?}"),
            Received::Error(error) => panic!("reader failed: {error}"),
        }
    }

    writer.input(3, "printf 'LIVE-%s\\n' 'MARK'\r").unwrap();
    let mut live = Vec::new();
    let mut ack3 = false;
    let mut live_mark = false;
    while !(ack3 && live_mark) {
        match receive(&rx) {
            Received::Event(Event::Ack(3)) => ack3 = true,
            Received::Event(Event::Output(data)) => {
                live.extend_from_slice(&data);
                live_mark = live.windows(b"LIVE-MARK".len()).any(|w| w == b"LIVE-MARK");
            }
            Received::Event(event) => panic!("unexpected live event: {event:?}"),
            Received::Error(error) => panic!("reader failed: {error}"),
        }
    }

    writer.input(5, "exit 0\r").unwrap();
    let mut exit_ack = false;
    let mut ended = false;
    while !(exit_ack && ended) {
        match receive(&rx) {
            Received::Event(Event::Ack(5)) => exit_ack = true,
            Received::Event(Event::Ended) => ended = true,
            Received::Event(Event::Output(_)) => {}
            Received::Event(event) => panic!("unexpected exit event: {event:?}"),
            Received::Error(error) => panic!("reader failed before terminal exit: {error}"),
        }
    }
    writer.input(6, "x").unwrap();
    match receive(&rx) {
        Received::Event(Event::Rejected(6, message)) => {
            assert!(message.contains("terminal has exited"), "{message}");
        }
        Received::Event(event) => panic!("expected post-exit rejection, got {event:?}"),
        Received::Error(error) => panic!("reader failed before rejection: {error}"),
    }
    writer.shutdown().unwrap();
    assert!(matches!(receive(&rx), Received::Error(_)));
    reader_thread.join().unwrap();

    let mut client = Client::connect(&daemon.socket, daemon.pid()).unwrap();
    let sessions = client.list().unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(!sessions[0].running);
    client.close(terminal).unwrap();
    assert!(client.list().unwrap().is_empty());
}
