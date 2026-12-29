use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ottirid"))
}

fn command() -> Command {
    let mut command = Command::new(binary());
    command
        .env_remove("OTTIRID_INTERNAL_PROFILE")
        .env_remove("OTTIRID_INTERNAL_PID");
    command
}

fn spawn_daemon(root: &Path) -> Child {
    command()
        .args(["--profile".as_ref(), root.as_os_str(), "serve".as_ref()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn wait_for_socket(child: &mut Child, socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if std::os::unix::net::UnixStream::connect(socket).is_ok() {
            return;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("ottirid exited before listening: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "ottirid did not create {socket:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop_cleanly(child: &mut Child) {
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let status = child.wait().unwrap();
    assert!(status.success(), "daemon exit: {status}");
}

#[test]
fn accepts_only_explicit_absolute_profile_serve() {
    for args in [
        vec![],
        vec!["serve"],
        vec!["--profile", "relative", "serve"],
        vec!["--profile", "/tmp/profile", "connect"],
        vec!["--profile", "/tmp/profile", "serve", "--socket", "/tmp/x"],
    ] {
        let output = command().args(args).output().unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn starts_one_isolated_daemon_and_ignores_inherited_overrides() {
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let socket = root.join("xdg/runtime/ottirid.sock");

    let mut daemon = command()
        .args(["--profile".as_ref(), root.as_os_str(), "serve".as_ref()])
        .env("HOME", "/")
        .env("XDG_RUNTIME_DIR", "/tmp")
        .env("OTTIRID_TEST_SERVE_FAIL_MODE", "exit")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&mut daemon, &socket);

    let inspected = ottiri_profile::inspect(&root).unwrap();
    assert_eq!(inspected.daemon_pid, root.join("xdg/runtime/daemon.pid"));
    assert!(inspected.daemon_pid.exists());
    let receipt = inspected.xdg_state.join("host.identity");
    assert_eq!(
        fs::metadata(&receipt).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let identity = fs::read_to_string(&receipt).unwrap();
    let fields: Vec<_> = identity.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "{identity:?}");
    assert_eq!(fields[0], daemon.id().to_string());
    let executable =
        fs::metadata(ottiri_platform::process::program(daemon.id() as i32).unwrap()).unwrap();
    assert_eq!(fields[1], executable.dev().to_string());
    assert_eq!(fields[2], executable.ino().to_string());

    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let second = command()
        .args(["--profile".as_ref(), root.as_os_str(), "serve".as_ref()])
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("already live"),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );

    stop_cleanly(&mut daemon);
}

#[test]
fn clean_shutdown_profile_restarts_without_terminals() {
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let socket = root.join("xdg/runtime/ottirid.sock");

    let mut first = spawn_daemon(&root);
    wait_for_socket(&mut first, &socket);
    stop_cleanly(&mut first);

    let mut restarted = spawn_daemon(&root);
    wait_for_socket(&mut restarted, &socket);
    stop_cleanly(&mut restarted);
}

#[test]
fn sigkill_stale_companion_socket_restarts_without_live_owner_or_terminals() {
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let socket = root.join("xdg/runtime/ottirid.sock");
    let companion = root
        .join("home")
        .join(ottiri_core::STATE_FOLDER)
        .join("daemon/ring/companion.sock");

    let mut first = spawn_daemon(&root);
    wait_for_socket(&mut first, &socket);
    // The main listener becomes reachable before the companion has bound.
    // Wait for the actual precondition of this crash-recovery case.
    wait_for_socket(&mut first, &companion);
    first.kill().unwrap();
    assert!(!first.wait().unwrap().success());
    assert!(
        companion.exists(),
        "SIGKILL should leave the companion socket"
    );

    let mut restarted = spawn_daemon(&root);
    wait_for_socket(&mut restarted, &socket);
    stop_cleanly(&mut restarted);
}
