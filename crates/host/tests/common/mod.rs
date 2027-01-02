//! Shared harness for the Host's integration tests: temp homes, in-process servers, the
//! binary, and a protocol client built only from ottiri-protocol's codec.
#![allow(dead_code)]

pub mod ring;

use ottiri_core::claude::encode_project_name;
use ottiri_core::launch::LaunchSpec;
use ottiri_host::paths::{resolve, Paths};
use ottiri_host::server::{Config, Role, Server, ServerHandle};
use ottiri_platform::local::Stream;
use ottiri_protocol::frame::{read_frame, write_frame, Frame, FrameDecoder, MAX_FRAME_LEN};
use ottiri_protocol::msg::{
    decode_server, encode_msg, ClientMsg, Hello, OpenSpec, ProtocolRange, ServerMsg, TerminalInfo,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use uuid::Uuid;

/// How long something that must happen may take. Long, because a busy machine starts processes
/// slowly, and a test that passes never waits for it.
pub const T: Duration = Duration::from_secs(30);

/// `run` says how long the product took, and `limit` how long it may take. A product that takes
/// too long does so every time; a busy machine does not.
pub fn in_time(limit: impl Fn() -> Duration, run: impl Fn() -> Duration) {
    let mut took = vec![];
    for _ in 0..5 {
        let limit = limit();
        let t = run();
        if t < limit {
            return;
        }
        took.push((t, limit));
    }
    panic!("took too long every time (took, limit): {took:?}");
}

pub fn range(min: u32, max: u32) -> ProtocolRange {
    ProtocolRange { min, max }
}

// ── Temp homes ────────────────────────────────────────────────────────────

/// A folder with a profile as `ottirid` keeps it, and room for projects and scripts beside it.
pub struct TestHome {
    pub dir: TempDir,
    /// `dir` with symlinks resolved, so paths compare equal to what processes started in them
    /// report.
    root: PathBuf,
    profile: ottiri_profile::ProfilePaths,
}

impl Default for TestHome {
    fn default() -> Self {
        Self::new()
    }
}

/// Points this test process's `HOME` at an empty directory of its own, once per test binary,
/// so nothing a test starts (an in-process Daemon's Terminals and agents inherit this
/// process's environment) reads or writes the developer's real home: `~/.claude.json`,
/// `~/.claude/`, `~/.codex/`, shell rc files. Every Daemon a test starts serves its own
/// [`TestHome`]; this covers what falls back to the process's home. [`TestHome::new`] calls it.
pub fn isolate_home() -> &'static Path {
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::Builder::new()
            .prefix("xd-home")
            .tempdir_in("/tmp")
            .expect("tempdir")
            .keep();
        let dir = dir.canonicalize().unwrap();
        std::env::set_var("HOME", &dir);
        dir
    })
}

impl TestHome {
    /// Under /tmp so socket paths stay well inside `sun_path`.
    pub fn new() -> Self {
        isolate_home();
        let dir = tempfile::Builder::new()
            .prefix("xd")
            .tempdir_in("/tmp")
            .expect("tempdir");
        let root = dir.path().canonicalize().unwrap();
        let profile = ottiri_profile::prepare(&root.join("p"))
            .unwrap()
            .paths()
            .clone();
        Self { dir, root, profile }
    }

    pub fn profile(&self) -> &ottiri_profile::ProfilePaths {
        &self.profile
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn home(&self) -> PathBuf {
        self.profile.home.clone()
    }

    /// Where this profile's Desktop keeps its Ring.
    pub fn desktop(&self) -> PathBuf {
        self.profile().desktop_ring()
    }

    /// Let this profile join a Ring on `relay`, as asking for one does.
    pub fn permit(&self, relay: &str) {
        ottiri_profile::permit_enrollment(self.profile(), relay).unwrap();
    }

    pub fn run(&self) -> PathBuf {
        self.profile.xdg_runtime.clone()
    }

    pub fn paths(&self) -> Paths {
        resolve(
            &self.profile.home,
            Some(&self.profile.xdg_runtime),
            Some(&self.profile.daemon_socket),
        )
    }

    /// A project directory (a Terminal cwd).
    pub fn project(&self, name: &str) -> PathBuf {
        let p = self.root.join("projects").join(name);
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// An executable `#!/bin/sh` script in the temp dir's `bin/`.
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        let dir = self.root.join("bin");
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    pub fn state_json(&self) -> Value {
        match fs::read(self.paths().state) {
            Ok(b) => serde_json::from_slice(&b).unwrap(),
            Err(_) => Value::Null,
        }
    }

    pub fn state_ids(&self) -> Vec<Uuid> {
        self.state_json()["terminals"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|t| t["terminal"].as_str().unwrap().parse().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A raw Terminal running `program` directly (raw mode spawns the shell command as is).
pub fn raw_spec(cwd: &Path, program: &Path) -> LaunchSpec {
    LaunchSpec {
        cwd: cwd.to_string_lossy().into_owned(),
        shell_mode: Some("raw".into()),
        shell_command: Some(program.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

/// An interactive `/bin/sh`.
pub fn sh_spec(cwd: &Path) -> LaunchSpec {
    raw_spec(cwd, Path::new("/bin/sh"))
}

pub fn open_msg(id: Uuid, launch: LaunchSpec) -> ClientMsg {
    ClientMsg::TermOpen {
        spec: OpenSpec {
            terminal: id,
            launch,
            cols: 80,
            rows: 24,
            meta: Map::new(),
            first_message: None,
            adopt_existing: false,
        },
    }
}

// ── In-process server ─────────────────────────────────────────────────────

pub fn config(h: &TestHome) -> Config {
    let mut c = Config::new(h.home(), h.paths());
    // `current_exe` is this test binary: hooks run the real hook client.
    c.event_exe = Some(bin().into());
    c.kill_grace = Duration::from_millis(300);
    // The fake agents echo nothing of a reply's paste: Enter goes after the fixed pause.
    // The settle's own tests turn it on (`submit.rs`).
    c.submit_settle = false;
    c.write_stall_timeout = Duration::from_secs(1);
    c.resize_persist_delay = Duration::from_millis(200);
    c
}

pub fn start(h: &TestHome, tweak: impl FnOnce(&mut Config)) -> ServerHandle {
    let mut c = config(h);
    tweak(&mut c);
    Server::start(c).expect("server starts")
}

/// The start of a shell line that runs a program in a session of its own.
#[cfg(not(target_os = "macos"))]
pub const SETSID: &str = "setsid";
/// macOS has no such program.
#[cfg(target_os = "macos")]
pub const SETSID: &str = "perl -e 'use POSIX; setsid; exec @ARGV'";

// ── Processes ─────────────────────────────────────────────────────────────

pub fn alive(pid: i32) -> bool {
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // A zombie is dead for our purposes.
    if let Ok(s) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(rest) = s.rfind(')').map(|i| &s[i + 1..]) {
            if rest.split_whitespace().next() == Some("Z") {
                return false;
            }
        }
    }
    true
}

pub fn wait_dead(pid: i32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !alive(pid)
}

/// Kills the listed pids when dropped (tests that leave HUP-ignoring processes behind on
/// purpose clean them up even when an assertion fails first).
#[derive(Default)]
pub struct PidReaper(pub Vec<i32>);

impl Drop for PidReaper {
    fn drop(&mut self) {
        for &p in &self.0 {
            if p > 1 {
                unsafe { libc::kill(p, libc::SIGKILL) };
            }
        }
    }
}

// ── Fake agents ───────────────────────────────────────────────────────────

pub struct Fake {
    pub bin: PathBuf,
    pub argv_log: PathBuf,
    pub pids_log: PathBuf,
}

/// `fake-bin/claude`: ignores SIGHUP like a stubborn agent, logs argv (one record per launch,
/// see [`Fake::raw_launches`]) and then its pid, then sleeps. A logged pid means the trap is in place.
pub fn fake_claude(h: &TestHome) -> Fake {
    fake_claude_with(h, "trap '' HUP", "exec sleep 1000")
}

/// A fake agent with its own hangup handling (`trap`) and main loop (`body`).
pub fn fake_claude_with(h: &TestHome, trap: &str, body: &str) -> Fake {
    let bin = h.root().join("fake-bin");
    fs::create_dir_all(&bin).unwrap();
    let argv_log = h.root().join("argv.log");
    let pids_log = h.root().join("pids.log");
    let p = bin.join("claude");
    fs::write(
        &p,
        format!(
            "#!/bin/sh\n{trap}\nprintf '%s\\0' \"$#\" \"$@\" >> '{}'\necho $$ >> '{}'\n{body}\n",
            argv_log.display(),
            pids_log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    Fake {
        bin,
        argv_log,
        pids_log,
    }
}

/// Fake `claude`, `codex` and `cursor-agent` for in-process servers, whose Terminals inherit
/// this test process's environment: one shared directory, put in front of `PATH` once per
/// test binary. Each launch ignores SIGHUP, logs into its working directory (see
/// [`Fake::in_dir`]), prints `pid <pid> size <rows> <cols> args <argv>.`, runs
/// `./agent.sh` (sourced) if its working directory has one, and sleeps.
pub fn shared_fake_agents() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fake-agents");
        fs::create_dir_all(&bin).unwrap();
        for name in ["claude", "codex", "cursor-agent", "pi"] {
            // Written aside and renamed: another test binary may be running the old file.
            let tmp = bin.join(format!(".{name}.{}", std::process::id()));
            fs::write(
                &tmp,
                "#!/bin/sh\ntrap '' HUP\nprintf '%s\\0' \"$#\" \"$@\" >> argv.log\necho $$ >> pids.log\n\
                 echo \"pid $$ size $(stty size) args $*.\"\n\
                 if [ -f ./agent.sh ]; then . ./agent.sh; fi\nexec sleep 1000\n",
            )
            .unwrap();
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
            fs::rename(&tmp, bin.join(name)).unwrap();
        }
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        std::env::set_var("PATH", path);
    });
}

impl Fake {
    /// The logs of [`shared_fake_agents`] launched in `cwd`.
    pub fn in_dir(cwd: &Path) -> Fake {
        shared_fake_agents();
        Fake {
            bin: PathBuf::new(),
            argv_log: cwd.join("argv.log"),
            pids_log: cwd.join("pids.log"),
        }
    }

    pub fn path_env(&self) -> String {
        format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    /// argv blocks, one per launch, without the Agent Status hook arguments Ottiri adds
    /// (`--settings <file>` and the Ottiri `--mcp-config=` word for Claude, `-c <override>` for Codex; see [`Fake::raw_launches`]).
    /// Everything from a `--` on (a first message) is kept as given.
    pub fn launches(&self) -> Vec<Vec<String>> {
        self.raw_launches()
            .into_iter()
            .map(|argv| {
                let mut out = vec![];
                let mut it = argv.into_iter();
                while let Some(a) = it.next() {
                    if a == "--" {
                        out.push(a);
                        out.extend(it.by_ref());
                    } else if a == "--settings" || a == "-c" {
                        it.next();
                    } else if a.starts_with("--mcp-config=") {
                        // The Ottiri MCP server, one word.
                    } else {
                        out.push(a);
                    }
                }
                out
            })
            .collect()
    }

    /// argv blocks, one per launch, as the agent got them. The fakes log each launch as
    /// NUL-terminated fields, its argument count and then each argument (`printf '%s\0' "$#"
    /// "$@"`), so an argument may hold any text but NUL. A record still being written is left
    /// out.
    pub fn raw_launches(&self) -> Vec<Vec<String>> {
        let bytes = fs::read(&self.argv_log).unwrap_or_default();
        let done = bytes.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1);
        let s = String::from_utf8_lossy(&bytes[..done]);
        let mut fields: Vec<&str> = s.split('\0').collect();
        fields.pop(); // after the last NUL
        let mut out = vec![];
        let mut it = fields.into_iter();
        while let Some(n) = it.next().and_then(|n| n.parse::<usize>().ok()) {
            let argv: Vec<String> = it.by_ref().take(n).map(str::to_string).collect();
            if argv.len() < n {
                break;
            }
            out.push(argv);
        }
        out
    }

    pub fn wait_launches(&self, n: usize) -> Vec<Vec<String>> {
        let deadline = Instant::now() + T;
        loop {
            let l = self.launches();
            if l.len() >= n || Instant::now() >= deadline {
                return l;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn wait_pids(&self, n: usize) -> Vec<i32> {
        let deadline = Instant::now() + T;
        loop {
            let p = self.pids();
            if p.len() >= n || Instant::now() >= deadline {
                assert!(p.len() >= n, "only {} fake agent(s) started", p.len());
                return p;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn pids(&self) -> Vec<i32> {
        fs::read_to_string(&self.pids_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }
}

/// Kills every fake agent ever launched, whatever happens in the test.
pub struct FakeReaper(pub PathBuf);

impl Drop for FakeReaper {
    fn drop(&mut self) {
        for l in fs::read_to_string(&self.0).unwrap_or_default().lines() {
            if let Ok(p) = l.trim().parse::<i32>() {
                if p > 1 {
                    unsafe { libc::kill(p, libc::SIGKILL) };
                }
            }
        }
    }
}

pub fn claude_spec(cwd: &Path, session: Option<&str>) -> LaunchSpec {
    LaunchSpec {
        agent: Some("claude".into()),
        shell_mode: Some("claude".into()),
        session_id: session.map(str::to_string),
        cwd: cwd.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

pub fn make_jsonl(h: &TestHome, cwd: &Path, sid: &str) {
    let dir = h
        .home()
        .join(".claude/projects")
        .join(encode_project_name(&cwd.to_string_lossy()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{sid}.jsonl")), "{}\n").unwrap();
}

/// Claude history for `sid` in `cwd`, so the Daemon knows `cwd` as a Project.
pub fn claude_history(h: &TestHome, cwd: &Path, sid: &str) {
    let dir = h
        .home()
        .join(".claude/projects")
        .join(encode_project_name(&cwd.to_string_lossy()));
    fs::create_dir_all(&dir).unwrap();
    let line = json!({ "type": "user", "cwd": cwd, "sessionId": sid });
    fs::write(dir.join(format!("{sid}.jsonl")), format!("{line}\n")).unwrap();
}

/// A Codex rollout in `cwd`, so the Daemon knows `cwd` as a Project.
pub fn codex_history(h: &TestHome, cwd: &Path) {
    let dir = h.home().join(".codex/sessions/2026/01/01");
    fs::create_dir_all(&dir).unwrap();
    let line = json!({ "type": "session_meta", "payload": { "id": "r1", "cwd": cwd } });
    let name = format!(
        "rollout-{}.jsonl",
        encode_project_name(&cwd.to_string_lossy())
    );
    fs::write(dir.join(name), format!("{line}\n")).unwrap();
}

/// A Cursor chat in `cwd` (trusted workspace plus one chat with a conversation).
pub fn cursor_history(h: &TestHome, cwd: &Path) {
    let cwd = cwd.to_string_lossy();
    let ws = h.home().join(".cursor/projects/p1");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join(".workspace-trusted"),
        json!({ "workspacePath": cwd }).to_string(),
    )
    .unwrap();
    let digest = format!("{:x}", md5::compute(cwd.as_bytes()));
    let chat = h.home().join(".cursor/chats").join(digest).join("chat-1");
    fs::create_dir_all(&chat).unwrap();
    fs::write(
        chat.join("meta.json"),
        json!({ "hasConversation": true, "title": "t" }).to_string(),
    )
    .unwrap();
}

/// A git repository in `dir` with one commit (`a.txt`), one modified file (`a.txt`) and one
/// untracked file (`b.txt`). `false` when git is not on PATH.
pub fn git_fixture(dir: &Path) -> bool {
    let git = |args: &[&str]| {
        Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !git(&["init", "-q", "-b", "main"]) {
        return false;
    }
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    assert!(git(&["add", "a.txt"]) && git(&["commit", "-q", "-m", "first"]));
    assert!(git(&["branch", "other"]));
    fs::write(dir.join("a.txt"), "two\n").unwrap();
    fs::write(dir.join("b.txt"), "new\n").unwrap();
    true
}

/// Spawn `c`, retrying briefly on ETXTBSY: a file this test process just wrote may still be
/// open for writing in a child another test thread forked meanwhile.
pub fn spawn_retrying(c: &mut Command) -> std::io::Result<Child> {
    let mut tries = 0;
    loop {
        match c.spawn() {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && tries < 200 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            r => return r,
        }
    }
}

pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ottirid")
}

/// `ottirid` with the test home's environment.
pub fn bin_cmd(h: &TestHome) -> Command {
    let mut c = Command::new(bin());
    c.env("HOME", h.home()).env("XDG_RUNTIME_DIR", h.run());
    c
}

/// Ends the Daemon named by the test home's pidfile when dropped: SIGTERM (an orderly
/// shutdown), then SIGKILL after 5 s. Runs on assertion-failure paths too.
pub struct DaemonGuard {
    pidfile: PathBuf,
}

impl DaemonGuard {
    pub fn new(h: &TestHome) -> Self {
        Self {
            pidfile: h.paths().pid,
        }
    }

    pub fn pid(&self) -> Option<i32> {
        fs::read_to_string(&self.pidfile).ok()?.trim().parse().ok()
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid() {
            if alive(pid) {
                unsafe { libc::kill(pid, libc::SIGTERM) };
                if !wait_dead(pid, T) {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
        }
    }
}

/// `line` of `ottirid pair` with the commands it names shortened to `ottirid pair` and
/// `ottirid serve`, without this profile and Relay.
pub fn short_commands(line: &str) -> String {
    let mut short = String::new();
    let mut words = line.split(' ');
    while let Some(word) = words.next() {
        let last = match word {
            "--profile" => {
                words.next();
                continue;
            }
            // The Relay ends the command, so what follows it belongs to the sentence.
            "--relay" => words
                .next()
                .map(|url| url.trim_start_matches(|c| c != ';' && c != ')')),
            _ => None,
        };
        match (word, last) {
            ("--relay", rest) => short.push_str(rest.unwrap_or_default()),
            _ => {
                if !short.is_empty() {
                    short.push(' ');
                }
                short.push_str(word);
            }
        }
    }
    short
}

/// `ottirid serve` as a child. Dropping it SIGTERMs, then SIGKILLs after 5 s, and reaps.
pub struct ServeProc {
    pub child: Child,
}

impl ServeProc {
    pub fn start(h: &TestHome, env: &[(&str, &str)]) -> ServeProc {
        let mut c = bin_cmd(h);
        c.arg("--profile")
            .arg(&h.profile().root)
            .arg("serve")
            .env("OTTIRI_LOCAL_RELAY", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        for (k, v) in env {
            c.env(k, v);
        }
        ServeProc {
            child: c.spawn().unwrap(),
        }
    }

    /// Start `h`'s profile with this build once and stop it, as every profile that is
    /// paired has been.
    pub fn once(h: &TestHome) {
        let served = ServeProc::start(h, &[]);
        let deadline = Instant::now() + T;
        while std::os::unix::net::UnixStream::connect(h.paths().socket).is_err() {
            assert!(Instant::now() < deadline, "ottirid did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(served);
    }

    pub fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    pub fn wait_exit(&mut self, within: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return Some(s);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ServeProc {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            unsafe { libc::kill(self.pid(), libc::SIGTERM) };
            if self.wait_exit(T).is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }
}

/// Connect to the socket, retrying while the server comes up.
pub fn connect_socket(path: &Path) -> UnixStream {
    let deadline = Instant::now() + T;
    loop {
        match UnixStream::connect(path) {
            Ok(s) => return s,
            Err(e) if Instant::now() >= deadline => panic!("connect {}: {e}", path.display()),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

// ── Protocol client ───────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum Ev {
    Msg(ServerMsg),
    Out(Uuid, Vec<u8>),
}

/// A protocol client with a background reader. Everything received is kept in `log`, in
/// order; `expect_msg` consumes messages, output accumulates per Terminal.
pub struct Client {
    w: Box<dyn Write + Send>,
    rx: Receiver<Option<(Instant, Frame)>>,
    pub log: Vec<Ev>,
    /// When each `log` entry arrived (read off the socket).
    pub at: Vec<Instant>,
    consumed: HashSet<usize>,
    pub out: HashMap<Uuid, Vec<u8>>,
    marks: HashMap<Uuid, usize>,
    eof: bool,
    next_id: u64,
    /// Keep only a short tail of output and leave it out of `log` (for floods).
    pub quiet: bool,
    /// How long `expect_msg` (and so `request`) waits: [`T`] unless a test that only checks
    /// state, not latency, allows more on a loaded machine.
    pub timeout: Duration,
    _keep: Option<Stream>,
}

/// Its reader holds the stream too: without this, each client that a test is done with leaves a
/// connection with its threads behind.
impl Drop for Client {
    fn drop(&mut self) {
        if let Some(s) = &self._keep {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Client {
    pub fn connect(socket: &Path) -> Client {
        Client::over(connect_socket(socket))
    }

    /// A connection served in the test process with `role` (see
    /// `ServerHandle::connect_in_process`), after its hello.
    pub fn in_process(srv: &ServerHandle, role: Role) -> Client {
        Self::in_process_within(srv, role, T)
    }

    /// [`Client::in_process`], waiting up to `timeout` for each message.
    pub fn in_process_within(srv: &ServerHandle, role: Role, timeout: Duration) -> Client {
        Self::in_process_offering(srv, role, timeout, &[])
    }

    /// [`Client::in_process_within`] whose hello also lists `caps`.
    pub fn in_process_offering(
        srv: &ServerHandle,
        role: Role,
        timeout: Duration,
        caps: &[&str],
    ) -> Client {
        let s = srv.connect_in_process(role).unwrap();
        let mut c = Client::from_io(s.try_clone().unwrap(), s.try_clone().unwrap());
        c._keep = Some(s);
        c.timeout = timeout;
        c.hello_offering(range(1, 1), caps);
        c
    }

    /// A connection served in the test process with `role`, after a hello listing `caps`.
    pub fn in_process_caps(srv: &ServerHandle, role: Role, caps: &[&str]) -> Client {
        let s = srv.connect_in_process(role).unwrap();
        let mut c = Client::from_io(s.try_clone().unwrap(), s.try_clone().unwrap());
        c._keep = Some(s);
        c.hello_with(range(1, 1), caps);
        c
    }

    /// [`Client::in_process_caps`] as if from process `pid` (the owning Desktop's
    /// process is `GuiBound::parent_pid`).
    pub fn in_process_from(srv: &ServerHandle, role: Role, pid: u32, caps: &[&str]) -> Client {
        let s = srv.connect_in_process_from(role, pid).unwrap();
        let mut c = Client::from_io(s.try_clone().unwrap(), s.try_clone().unwrap());
        c._keep = Some(s);
        c.hello_with(range(1, 1), caps);
        c
    }

    /// A client over `s`, which stays open while the client lives.
    pub fn over(s: impl Into<Stream>) -> Client {
        let s = s.into();
        let mut c = Client::from_io(s.try_clone().unwrap(), s.try_clone().unwrap());
        c._keep = Some(s);
        c
    }

    /// The bare client of an in-process connection, before any hello.
    pub fn in_process_raw(srv: &ServerHandle, role: Role) -> Client {
        let s = srv.connect_in_process(role).unwrap();
        let mut c = Client::from_io(s.try_clone().unwrap(), s.try_clone().unwrap());
        c._keep = Some(s);
        c
    }

    pub fn from_io(r: impl Read + Send + 'static, w: impl Write + Send + 'static) -> Client {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(r);
            loop {
                match read_frame(&mut r, MAX_FRAME_LEN) {
                    Ok(Some(f)) => {
                        if tx.send(Some((Instant::now(), f))).is_err() {
                            return;
                        }
                    }
                    _ => {
                        let _ = tx.send(None);
                        return;
                    }
                }
            }
        });
        Client {
            w: Box::new(w),
            rx,
            log: Vec::new(),
            at: Vec::new(),
            consumed: HashSet::new(),
            out: HashMap::new(),
            marks: HashMap::new(),
            eof: false,
            next_id: 1000,
            quiet: false,
            timeout: T,
            _keep: None,
        }
    }

    pub fn shutdown(&self) {
        if let Some(s) = &self._keep {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn send(&mut self, msg: &ClientMsg, id: Option<u64>) {
        let f = encode_msg(msg, id).unwrap();
        let _ = self.w.write_all(&f).and_then(|_| self.w.flush());
    }

    pub fn send_raw(&mut self, bytes: &[u8]) {
        let _ = self.w.write_all(bytes).and_then(|_| self.w.flush());
    }

    /// Any JSON object as one frame (a message built by hand).
    pub fn send_json(&mut self, v: &Value) {
        self.send_frame(&Frame::Json(serde_json::to_vec(v).unwrap()));
    }

    pub fn send_frame(&mut self, f: &Frame) {
        let _ = write_frame(&mut self.w, f);
    }

    /// Receive one frame into the log. `false` on timeout or EOF.
    fn pump(&mut self, deadline: Instant) -> bool {
        if self.eof {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match self.rx.recv_timeout(left) {
            Ok(Some((at, Frame::Json(j)))) => {
                let m = decode_server(&j).unwrap_or_else(|e| panic!("bad server message: {e}"));
                self.log.push(Ev::Msg(m));
                self.at.push(at);
                true
            }
            Ok(Some((at, Frame::Output { terminal, data }))) => {
                let buf = self.out.entry(terminal).or_default();
                buf.extend_from_slice(&data);
                if self.quiet {
                    if buf.len() > 1 << 20 {
                        let cut = buf.len() - 4096;
                        buf.drain(..cut);
                        let m = self.marks.entry(terminal).or_default();
                        *m = m.saturating_sub(cut);
                    }
                } else {
                    self.log.push(Ev::Out(terminal, data));
                    self.at.push(at);
                }
                true
            }
            Ok(Some((_, Frame::Unknown { .. }))) => true,
            Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                self.eof = true;
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
        }
    }

    /// The first unconsumed message matching `pred`, waiting up to `within`.
    pub fn try_msg(
        &mut self,
        within: Duration,
        pred: impl Fn(&ServerMsg) -> bool,
    ) -> Option<ServerMsg> {
        let deadline = Instant::now() + within;
        let mut i = 0;
        loop {
            while i < self.log.len() {
                if !self.consumed.contains(&i) {
                    if let Ev::Msg(m) = &self.log[i] {
                        if pred(m) {
                            self.consumed.insert(i);
                            return Some(m.clone());
                        }
                    }
                }
                i += 1;
            }
            // Check the deadline even while frames keep coming.
            if Instant::now() >= deadline || (!self.pump(deadline) && self.eof) {
                return None;
            }
        }
    }

    pub fn expect_msg(&mut self, what: &str, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        let t = self.timeout;
        self.try_msg(t, pred)
            .unwrap_or_else(|| panic!("no {what} within {t:?}; log: {:?}", self.summary()))
    }

    /// A compact view of the log for failure messages.
    pub fn summary(&self) -> Vec<String> {
        self.log
            .iter()
            .map(|e| match e {
                Ev::Msg(m) => format!("{m:?}"),
                Ev::Out(t, d) => format!(
                    "out {} {:?}",
                    &t.to_string()[..8],
                    String::from_utf8_lossy(d)
                ),
            })
            .collect()
    }

    pub fn hello(&mut self, r: ProtocolRange) -> (Hello, Vec<TerminalInfo>) {
        self.hello_with(r, &["call", "term"])
    }

    /// The hello with `caps` listed after `call` and `term`.
    pub fn hello_offering(
        &mut self,
        r: ProtocolRange,
        caps: &[&str],
    ) -> (Hello, Vec<TerminalInfo>) {
        let mut all = vec!["call", "term"];
        all.extend_from_slice(caps);
        self.hello_with(r, &all)
    }

    /// [`Client::hello`], listing `caps` as this client's capabilities.
    pub fn hello_with(&mut self, r: ProtocolRange, caps: &[&str]) -> (Hello, Vec<TerminalInfo>) {
        self.send(
            &ClientMsg::Hello(Hello {
                protocol: r,
                version: "test".into(),
                capabilities: caps.iter().map(|c| c.to_string()).collect(),
                build: None,
            }),
            None,
        );
        let ServerMsg::Hello(h) = self.expect_msg("hello", |m| matches!(m, ServerMsg::Hello(_)))
        else {
            unreachable!()
        };
        let list = self.terminals();
        (h, list)
    }

    /// The next `terminals` list.
    pub fn terminals(&mut self) -> Vec<TerminalInfo> {
        match self.expect_msg("terminals", |m| matches!(m, ServerMsg::Terminals { .. })) {
            ServerMsg::Terminals { list } => list,
            _ => unreachable!(),
        }
    }

    /// Wait for a `terminals` list satisfying `pred`, skipping older ones.
    pub fn terminals_where(&mut self, pred: impl Fn(&[TerminalInfo]) -> bool) -> Vec<TerminalInfo> {
        let m = self.expect_msg(
            "matching terminals list",
            |m| matches!(m, ServerMsg::Terminals { list } if pred(list)),
        );
        match m {
            ServerMsg::Terminals { list } => list,
            _ => unreachable!(),
        }
    }

    pub fn request_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Send with an id and wait for its `res`.
    pub fn request(&mut self, msg: &ClientMsg) -> Result<Value, String> {
        let id = self.request_id();
        self.send(msg, Some(id));
        self.wait_res(id)
    }

    pub fn wait_res(&mut self, id: u64) -> Result<Value, String> {
        match self.expect_msg(
            &format!("res {id}"),
            |m| matches!(m, ServerMsg::Res(r) if r.id == id),
        ) {
            ServerMsg::Res(r) => r.outcome.into_result(),
            _ => unreachable!(),
        }
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request(&ClientMsg::Call {
            method: method.into(),
            params,
        })
    }

    pub fn open(&mut self, id: Uuid, launch: LaunchSpec) -> Value {
        self.request(&open_msg(id, launch))
            .unwrap_or_else(|e| panic!("term.open failed: {e}"))
    }

    pub fn attach(&mut self, t: Uuid) -> Value {
        self.request(&ClientMsg::TermAttach { terminal: t })
            .unwrap_or_else(|e| panic!("term.attach failed: {e}"))
    }

    pub fn input(&mut self, t: Uuid, data: &str) {
        self.send(
            &ClientMsg::TermInput {
                handled_completion_id: None,
                terminal: t,
                data: data.into(),
                typed: None,
            },
            None,
        );
    }

    pub fn resize(&mut self, t: Uuid, cols: u16, rows: u16) {
        self.request(&ClientMsg::TermResize {
            terminal: t,
            cols,
            rows,
        })
        .unwrap();
    }

    /// Output of `t` since the last match, up to and including `needle` (waits up to 5 s).
    pub fn try_output_until(
        &mut self,
        t: Uuid,
        needle: &[u8],
        within: Duration,
    ) -> Option<Vec<u8>> {
        let deadline = Instant::now() + within;
        loop {
            let mark = *self.marks.get(&t).unwrap_or(&0);
            if let Some(buf) = self.out.get(&t) {
                if let Some(i) = find(&buf[mark..], needle) {
                    let end = mark + i + needle.len();
                    let got = buf[mark..end].to_vec();
                    self.marks.insert(t, end);
                    return Some(got);
                }
            }
            // Check the deadline even while frames keep coming.
            if Instant::now() >= deadline || (!self.pump(deadline) && self.eof) {
                return None;
            }
        }
    }

    /// Forget output received so far: later matches only see newer bytes.
    pub fn skip_output(&mut self, t: Uuid) {
        let n = self.out.get(&t).map_or(0, |b| b.len());
        self.marks.insert(t, n);
    }

    pub fn output_until(&mut self, t: Uuid, needle: &str) -> Vec<u8> {
        let mark = *self.marks.get(&t).unwrap_or(&0);
        self.try_output_until(t, needle.as_bytes(), T)
            .unwrap_or_else(|| {
                let buf = self
                    .out
                    .get(&t)
                    .map(|b| &b[mark.min(b.len())..])
                    .unwrap_or(&[]);
                panic!(
                    "no {needle:?} from {t} within {T:?}; got {:?}",
                    String::from_utf8_lossy(buf)
                )
            })
    }

    /// Type `echo ab""c`-style input and wait for the joined marker, which only the
    /// command's output (not the echoed input line) contains.
    pub fn marker(&mut self, t: Uuid, word: &str) {
        let (a, b) = word.split_at(word.len() / 2);
        self.input(t, &format!("echo {a}\"\"{b}\n"));
        self.output_until(t, word);
    }

    /// Poll `stty size` until it reports `rows cols`. Polling, because an attach's redraw
    /// nudge briefly shrinks the Terminal by a row.
    pub fn expect_size(&mut self, t: Uuid, rows: u16, cols: u16) {
        let want = format!("{rows} {cols}\r\n");
        let deadline = Instant::now() + T;
        while Instant::now() < deadline {
            self.input(t, "stty size\n");
            if self
                .try_output_until(t, want.as_bytes(), Duration::from_millis(300))
                .is_some()
            {
                return;
            }
        }
        panic!("size never became {rows}x{cols}: {:?}", self.summary());
    }

    pub fn expect_eof(&mut self) {
        let deadline = Instant::now() + T;
        while !self.eof {
            if !self.pump(deadline) && Instant::now() >= deadline {
                panic!("connection still open after {T:?}");
            }
        }
    }

    /// Drain whatever arrives within `d`.
    pub fn drain_for(&mut self, d: Duration) {
        let deadline = Instant::now() + d;
        while Instant::now() < deadline {
            if !self.pump(deadline) && self.eof {
                break;
            }
        }
    }

    pub fn is_eof(&self) -> bool {
        self.eof
    }
}

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// What a [`RawClient`] read produced.
#[derive(Debug)]
pub enum Got {
    Frame(Frame),
    /// Nothing arrived in time; the connection is still open.
    Timeout,
    /// The Daemon closed (or reset) the connection.
    Eof,
}

/// A client that only reads when asked: nothing drains its socket in the background, so the
/// Daemon really sees a stalled peer. Reads wait with `poll` and feed a frame decoder, so a
/// timeout never loses a partial frame and needs no socket option.
pub struct RawClient {
    pub sock: UnixStream,
    dec: FrameDecoder,
    eof: bool,
    next_id: u64,
}

impl RawClient {
    pub fn connect(socket: &Path) -> RawClient {
        RawClient {
            sock: connect_socket(socket),
            dec: FrameDecoder::new(),
            eof: false,
            next_id: 1,
        }
    }

    pub fn send(&mut self, msg: &ClientMsg, id: Option<u64>) {
        self.sock.write_all(&encode_msg(msg, id).unwrap()).unwrap();
    }

    /// The next frame, a timeout, or EOF.
    pub fn read(&mut self, within: Duration) -> Got {
        let deadline = Instant::now() + within;
        loop {
            match self.dec.next_frame() {
                Ok(Some(f)) => return Got::Frame(f),
                Ok(None) => {}
                Err(e) => panic!("bad frame from the Daemon: {e}"),
            }
            if self.eof {
                return Got::Eof;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd: self.sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().min(i32::MAX as u128) as libc::c_int;
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n == 0 {
                return Got::Timeout;
            }
            if n < 0 {
                continue; // EINTR
            }
            let mut buf = [0u8; 64 * 1024];
            match (&self.sock).read(&mut buf) {
                Ok(0) | Err(_) => self.eof = true,
                Ok(k) => self.dec.feed(&buf[..k]),
            }
        }
    }

    /// Hello and wait for the first `terminals` list.
    pub fn hello(&mut self) {
        self.send(
            &ClientMsg::Hello(Hello {
                protocol: range(1, 1),
                version: "test".into(),
                capabilities: vec![],
                build: None,
            }),
            None,
        );
        loop {
            match self.read(T) {
                Got::Frame(Frame::Json(j)) => {
                    if matches!(decode_server(&j).unwrap(), ServerMsg::Terminals { .. }) {
                        return;
                    }
                }
                g => panic!("unexpected {g:?}"),
            }
        }
    }

    pub fn attach(&mut self, t: Uuid) {
        self.next_id += 1;
        self.send(&ClientMsg::TermAttach { terminal: t }, Some(self.next_id));
    }

    /// Read until EOF or until `within` passes. Returns `(eof, needle seen in any output)`.
    pub fn drain_until_eof(&mut self, within: Duration, needle: &[u8]) -> (bool, bool) {
        let deadline = Instant::now() + within;
        let mut seen = false;
        let mut tail: Vec<u8> = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.read(left) {
                Got::Frame(Frame::Output { data, .. }) => {
                    tail.extend_from_slice(&data);
                    if find(&tail, needle).is_some() {
                        seen = true;
                    }
                    let keep = tail.len().saturating_sub(needle.len());
                    tail.drain(..keep);
                }
                Got::Frame(_) => {}
                Got::Eof => return (true, seen),
                Got::Timeout => return (false, seen),
            }
        }
    }
}

pub fn ok_pid(v: &Value) -> i32 {
    v["pid"].as_i64().expect("pid") as i32
}

pub fn get_home(c: &mut Client) -> Value {
    c.call("get_home_dir", json!({})).unwrap()
}

// ── The agent surface ─────────────────────────────────────────────────────

/// The input for `ottirid mcp` that calls the tool `name` once.
pub fn mcp_call(name: &str, args: &Value) -> String {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": args}});
    format!("{call}\n")
}

/// The result of the one call [`mcp_call`] made, from everything the server wrote: `Ok` with
/// the operation's result, `Err` with the refusal's `code` and `message`.
pub fn mcp_result(out: &str) -> Result<Value, Value> {
    let answer: Value = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .find(|v: &Value| v["id"] == 1)
        .unwrap_or_else(|| panic!("no answer in {out:?}"));
    let result = &answer["result"];
    let body = result["structuredContent"].clone();
    match result["isError"].as_bool() {
        Some(false) => Ok(body),
        _ => Err(body),
    }
}

/// The fake Claude in `cwd` takes what was typed: its input box shows it as `shown`, then is
/// empty again. Until then the Daemon types nothing more. `run` executes a shell line in it.
pub fn composer_takes(run: impl Fn(&str), cwd: &Path, shown: &str) {
    let idle = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures/prompts/claude-composer-idle.raw");
    let idle = fs::read_to_string(idle).unwrap();
    for shown in [shown, ""] {
        let drawn = idle.replace("\u{276f} \r\n", &format!("\u{276f} {shown}\r\n"));
        fs::write(cwd.join("drawn"), drawn).unwrap();
        run("cat drawn");
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// [`composer_takes`] with the last message that the Daemon typed, of everything in `input`.
pub fn takes_last(run: impl Fn(&str), cwd: &Path, input: &str) {
    let last = input.rsplit("\u{1b}[200~").next().unwrap();
    let said = last.split("\u{1b}[201~").next().unwrap();
    let shown = match said.matches('\n').count() {
        0 => {
            let all: Vec<char> = said.chars().collect();
            let rows = all.chunks(90).map(|row| row.iter().collect::<String>());
            rows.collect::<Vec<_>>().join("\r\n  ")
        }
        lines => format!("[Pasted text #1 +{lines} lines]"),
    };
    composer_takes(run, cwd, &shown);
}

/// Call a tool as the agent of a Terminal in `cwd`: `run` executes a shell line in it.
pub fn terminal_mcp(
    run: impl Fn(&str),
    cwd: &Path,
    name: &str,
    args: Value,
) -> Result<Value, Value> {
    let id = Uuid::new_v4().simple().to_string();
    fs::write(cwd.join(format!("{id}.req")), mcp_call(name, &args)).unwrap();
    run(&format!("'{}' mcp < {id}.req > {id}.res", bin()));
    mcp_result(&fs::read_to_string(cwd.join(format!("{id}.res"))).unwrap())
}

/// Call a tool as the user: from this process, which runs in no Terminal.
pub fn user_mcp(h: &TestHome, name: &str, args: Value) -> Result<Value, Value> {
    let mut c = bin_cmd(h);
    for k in [
        "OTTIRI_EVENT_SOCKET",
        "OTTIRI_TERMINAL_ID",
        "OTTIRI_TERMINAL_KEY",
    ] {
        c.env_remove(k);
    }
    let mut child = c
        .args(["mcp", "--socket"])
        .arg(h.paths().socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(mcp_call(name, &args).as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    mcp_result(&String::from_utf8(out.stdout).unwrap())
}
