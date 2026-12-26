mod common;

use common::{range, raw_spec, Client};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ottirid"))
}

fn wait_for_socket(child: &mut Child, socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if std::os::unix::net::UnixStream::connect(socket).is_ok() {
            return;
        }
        if let Some(status) = child.try_wait().unwrap() {
            let stderr = child
                .stderr
                .take()
                .map(|stderr| std::io::read_to_string(stderr).unwrap())
                .unwrap_or_default();
            panic!("ottirid exited before listening: {status}: {stderr}");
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

struct EnvironmentGuard(Vec<(&'static str, Option<OsString>)>);

impl EnvironmentGuard {
    fn set(values: &[(&'static str, Option<&Path>)]) -> Self {
        let saved = values
            .iter()
            .map(|(name, _)| (*name, std::env::var_os(name)))
            .collect();
        for (name, value) in values {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        Self(saved)
    }
}

impl Drop for EnvironmentGuard {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

#[test]
fn opt_in_shell_uses_synthetic_user_environment_and_fences_live_mode() {
    let _serial = TEST_LOCK.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let user_home = temp.path().join("user-home");
    let runtime = temp.path().join("user-runtime");
    let config = temp.path().join("user-config");
    let cache = temp.path().join("user-cache");
    let state = temp.path().join("user-state");
    let project = user_home.join("project");
    for directory in [&user_home, &runtime, &config, &cache, &state, &project] {
        fs::create_dir_all(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(user_home.join(".profile"), "SYNTHETIC_PROFILE=loaded\n").unwrap();

    let probe = user_home.join("probe-shell");
    fs::write(
        &probe,
        r#"#!/bin/sh
. "$HOME/.profile"
printf 'HOME=%s\n' "$HOME"
printf 'RUNTIME=%s\n' "$XDG_RUNTIME_DIR"
printf 'CONFIG=%s\n' "$XDG_CONFIG_HOME"
printf 'DATA=%s\n' "${XDG_DATA_HOME-unset}"
printf 'CACHE=%s\n' "$XDG_CACHE_HOME"
printf 'STATE=%s\n' "$XDG_STATE_HOME"
printf 'NO_PROXY=%s\n' "${NO_PROXY-unset}"
printf 'PERSONAL=%s\n' "${PERSONAL_SENTINEL-unset}"
printf 'PROFILE=%s\n' "${SYNTHETIC_PROFILE-unset}"
printf 'CWD=%s\n' "$PWD"
printf 'EVENT_ID=%s\n' "${OTTIRI_TERMINAL_ID:+set}"
printf 'EVENT_SOCKET=%s\n' "${OTTIRI_EVENT_SOCKET:+set}"
if env | grep -Eq '^(OTTIRI_POISON=|OTTIRID_)'; then
  printf 'CONTROL_LEAK\n'
else
  printf 'CONTROLS_CLEAN\n'
fi
exec sleep 1000
"#,
    )
    .unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)).unwrap();

    let socket = root.join("xdg/runtime/ottirid.sock");
    let mut daemon = Command::new(binary())
        .args([
            "--user-shell-env".as_ref(),
            "--profile".as_ref(),
            root.as_os_str(),
            "serve".as_ref(),
        ])
        .env("HOME", &user_home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", &config)
        .env_remove("XDG_DATA_HOME")
        .env("XDG_CACHE_HOME", &cache)
        .env("XDG_STATE_HOME", &state)
        .env("NO_PROXY", "synthetic.invalid")
        .env("PERSONAL_SENTINEL", "present")
        .env("OTTIRI_POISON", "must-not-reach-shell")
        .env("OTTIRID_POISON", "must-not-reach-shell")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&mut daemon, &socket);

    let paths = ottiri_profile::inspect(&root).unwrap();
    assert_eq!(
        fs::metadata(paths.xdg_state.join("shell.mode"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(ottiri_profile::verify_shell_mode(&paths, false).is_err());
    assert!(ottiri_profile::verify_shell_mode(&paths, true).is_err());
    {
        let _environment = EnvironmentGuard::set(&[
            ("HOME", Some(&user_home)),
            ("XDG_RUNTIME_DIR", Some(&runtime)),
            ("XDG_CONFIG_HOME", Some(&config)),
            ("XDG_DATA_HOME", None),
            ("XDG_CACHE_HOME", Some(&cache)),
            ("XDG_STATE_HOME", Some(&state)),
        ]);
        ottiri_profile::verify_shell_mode(&paths, true).unwrap();
    }
    let terminal = Uuid::new_v4();
    let mut desktop = Client::connect(&socket);
    desktop.hello(range(1, 1));
    desktop.open(terminal, raw_spec(&project, &probe));
    desktop.attach(terminal);
    let output = desktop.output_until(terminal, "CONTROLS_CLEAN");
    let output = String::from_utf8_lossy(&output);
    for expected in [
        format!("HOME={}", user_home.display()),
        format!("RUNTIME={}", runtime.display()),
        format!("CONFIG={}", config.display()),
        "DATA=unset".into(),
        format!("CACHE={}", cache.display()),
        format!("STATE={}", state.display()),
        "NO_PROXY=synthetic.invalid".into(),
        "PERSONAL=present".into(),
        "PROFILE=loaded".into(),
        format!("CWD={}", project.display()),
        "EVENT_ID=set".into(),
        "EVENT_SOCKET=set".into(),
    ] {
        assert!(
            output.contains(&expected),
            "missing {expected:?} in {output:?}"
        );
    }
    assert!(!output.contains("CONTROL_LEAK"), "{output}");
    assert!(paths.home.join(ottiri_core::STATE_FOLDER).exists());
    assert!(!user_home.join(".ottiri").exists());

    stop_cleanly(&mut daemon);
}

fn run_to_socket(mut command: Command, root: &Path) -> Child {
    let socket = root.join("xdg/runtime/ottirid.sock");
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&mut child, &socket);
    child
}

fn failed_start(mut command: Command) -> String {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn restart_refuses_switching_an_existing_profile_shell_mode() {
    let _serial = TEST_LOCK.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let user_home = temp.path().join("user-home");
    fs::create_dir(&user_home).unwrap();

    let mut isolated_command = Command::new(binary());
    isolated_command.args(["--profile".as_ref(), root.as_os_str(), "serve".as_ref()]);
    let mut isolated = run_to_socket(isolated_command, &root);
    stop_cleanly(&mut isolated);

    let mut user_command = Command::new(binary());
    user_command
        .args([
            "--user-shell-env".as_ref(),
            "--profile".as_ref(),
            root.as_os_str(),
            "serve".as_ref(),
        ])
        .env("HOME", &user_home);
    let stderr = failed_start(user_command);
    assert!(stderr.contains("mode differs"), "{stderr}");
}

#[test]
fn restart_refuses_changed_user_home_for_existing_profile() {
    let _serial = TEST_LOCK.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let first_home = temp.path().join("first-home");
    let second_home = temp.path().join("second-home");
    fs::create_dir(&first_home).unwrap();
    fs::create_dir(&second_home).unwrap();

    let user_command = |home: &Path| {
        let mut command = Command::new(binary());
        command
            .args([
                "--user-shell-env".as_ref(),
                "--profile".as_ref(),
                root.as_os_str(),
                "serve".as_ref(),
            ])
            .env("HOME", home)
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_STATE_HOME");
        command
    };
    let mut first = run_to_socket(user_command(&first_home), &root);
    stop_cleanly(&mut first);

    let stderr = failed_start(user_command(&second_home));
    assert!(stderr.contains("HOME differs"), "{stderr}");
}

#[test]
fn agents_use_the_users_home_and_report_through_the_host_executable() {
    let _serial = TEST_LOCK.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("profile");
    let user_home = temp.path().join("user-home");
    let tools = temp.path().join("tools");
    let project = user_home.join("project");
    for directory in [&user_home, &tools, &project] {
        fs::create_dir(directory).unwrap();
    }
    let encoded: String = project
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let sessions = user_home.join(".claude/projects").join(&encoded);
    fs::create_dir_all(&sessions).unwrap();
    let line = serde_json::json!({
        "type": "user", "cwd": project, "timestamp": "2026-12-01T10:00:00Z",
        "message": {"role": "user", "content": "an earlier question"},
    });
    fs::write(sessions.join("earlier.jsonl"), format!("{line}\n")).unwrap();
    let claude = tools.join("claude");
    fs::write(
        &claude,
        "#!/bin/sh\n\"$HOST_EXE\" event - working </dev/null\nenv | grep -Eq '=(foreign|/bin/false)$' && exit 1\nprintf 'AGENT_HOME=%s;\\n' \"$HOME\"\nexec sleep 1000\n",
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();

    let path = format!(
        "{}:{}",
        tools.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut command = Command::new(binary());
    command
        .args([
            "--user-shell-env".as_ref(),
            "--profile".as_ref(),
            root.as_os_str(),
            "serve".as_ref(),
        ])
        .env("HOME", &user_home)
        .env("SHELL", "/bin/sh")
        .env("PATH", path)
        .env("HOST_EXE", binary());
    // As from inside a session of another Host, on an account that has its state.
    let theirs = user_home.join(".ottiri");
    fs::create_dir_all(theirs.join("run")).unwrap();
    let foreign_socket = theirs.join("run/daemon.sock");
    let foreign = UnixListener::bind(&foreign_socket).unwrap();
    foreign.set_nonblocking(true).unwrap();
    let record = format!("{}\n{}\n", std::process::id(), foreign_socket.display());
    fs::write(theirs.join("run/daemon.endpoint"), &record).unwrap();
    command
        .env("OTTIRI_EVENT_SOCKET", &foreign_socket)
        .env("OTTIRI_EVENT_EXE", "/bin/false")
        .env("OTTIRI_TERMINAL_ID", format!("{}.7", Uuid::new_v4()))
        .env("OTTIRI_TERMINAL_KEY", "foreign")
        .env("OTTIRI_BROWSER_ID", "foreign");
    let mut daemon = run_to_socket(command, &root);
    let mut desktop = Client::connect(&root.join("xdg/runtime/ottirid.sock"));
    desktop.hello(range(1, 1));

    let listed = desktop
        .call(
            "get_sessions",
            serde_json::json!({"encodedName": encoded, "projectPath": project}),
        )
        .unwrap();
    assert_eq!(listed[0]["id"], "earlier", "{listed}");

    let terminal = Uuid::new_v4();
    desktop.open(terminal, common::claude_spec(&project, Some("earlier")));
    desktop.terminals_where(|list| {
        list.iter().any(|info| {
            info.terminal == terminal
                && info.agent_status == Some(ottiri_protocol::msg::AgentStatus::Working)
        })
    });
    desktop.attach(terminal);
    desktop.output_until(terminal, &format!("AGENT_HOME={};", user_home.display()));
    stop_cleanly(&mut daemon);
    let left =
        fs::read_dir(&theirs).unwrap().count() + fs::read_dir(theirs.join("run")).unwrap().count();
    assert_eq!(left, 3, "the folder of the other Host changed");
    assert_eq!(
        fs::read_to_string(theirs.join("run/daemon.endpoint")).unwrap(),
        record
    );
    assert_eq!(
        foreign.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn terminal_helpers_need_the_socket_of_their_host() {
    let run = |args: &[&str]| {
        Command::new(binary())
            .args(args)
            .env_remove("OTTIRI_EVENT_SOCKET")
            .stdin(Stdio::null())
            .output()
            .unwrap()
            .status
            .code()
    };
    for args in [
        &["event", "-", "working"][..],
        &["mcp", "--terminal-only"],
        &["open-url", "--", "--socket"],
        &["ctl", "--socket", "/none"],
    ] {
        assert_eq!(run(args), Some(2), "{args:?}");
    }
    assert_eq!(
        run(&["open-url", "--socket", "/none", "--", "https://e.x/"]),
        Some(1)
    );
}
