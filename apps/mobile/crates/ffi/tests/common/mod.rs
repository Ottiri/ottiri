//! The world around the phone: the protocol's test Relay, a Ring this test signs itself, and
//! an in-process Daemon (`ottiri-host`). Pairing itself needs the real Relay and a real
//! Desktop: `tests/computers`.
#![allow(dead_code)]

use ottiri_ffi::{Config, FfiError, RingHandle, RingListener, RingSnapshot};
use ottiri_host::paths::resolve;
use ottiri_host::server::{Config as DaemonConfig, Role, Server, ServerHandle};
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use ottiri_protocol::msg::{
    decode_server, encode_msg, AgentStatus, ClientMsg, Hello, OpenSpec, ProtocolRange, ServerMsg,
};
use ottiri_protocol::ring::relay::contract;
use ottiri_protocol::ring::relay::pair::PairOptions;
use ottiri_protocol::ring::relay::test_relay::{TestRelay, TestRelayOptions};
use ottiri_protocol::ring::relay::{
    Connector, ConnectorConfig, ConnectorEvents, LinkState, RingTimeouts,
};
use ottiri_protocol::ring::{
    testing, DeviceKeys, Member, RingId, Role as MemberRole, RosterChain, SecretSeed, SignKey,
    SignedRoster,
};
use ottiri_protocol::LaunchSpec;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, Once};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

pub const T: Duration = Duration::from_secs(10);

// ---- This checkout -------------------------------------------------------------------------

/// This crate's directory, as `cargo test` gives it at run time. The compile-time value is
/// only a fallback (the binary run by hand): a target directory shared by two checkouts can
/// hand one checkout a test binary built in the other, with that one's path baked in.
pub fn manifest_dir() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

/// The `cargo` running this test (run time first, as [`manifest_dir`]).
pub fn cargo() -> std::ffi::OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into())
}

// ---- Async -----------------------------------------------------------------------------

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a future on this thread (the exports' futures need no runtime).
pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

pub fn wait_until(what: &str, within: Duration, f: impl Fn() -> bool) {
    let deadline = Instant::now() + within;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---- The phone -------------------------------------------------------------------------

/// Records every snapshot; can be told to fail.
#[derive(Default)]
pub struct Recorder {
    pub snaps: Mutex<Vec<RingSnapshot>>,
    pub fail: std::sync::atomic::AtomicBool,
}

impl RingListener for Recorder {
    fn on_snapshot(&self, snapshot: RingSnapshot) -> Result<(), FfiError> {
        self.snaps.lock().unwrap().push(snapshot);
        if self.fail.load(std::sync::atomic::Ordering::Acquire) {
            return Err(FfiError::Internal {
                message: "stale".into(),
            });
        }
        Ok(())
    }
}

impl Recorder {
    pub fn last(&self) -> Option<RingSnapshot> {
        self.snaps.lock().unwrap().last().cloned()
    }

    pub fn count(&self) -> usize {
        self.snaps.lock().unwrap().len()
    }

    /// Waits for a snapshot (the latest) that satisfies `pred`.
    pub fn wait(&self, what: &str, pred: impl Fn(&RingSnapshot) -> bool) -> RingSnapshot {
        let deadline = Instant::now() + T;
        loop {
            if let Some(s) = self.last() {
                if pred(&s) {
                    return s;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; last snapshot: {:#?}",
                self.last()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub fn timeouts() -> RingTimeouts {
    RingTimeouts {
        connect: Duration::from_secs(5),
        ping_interval: Duration::from_millis(300),
        dead_after: Duration::from_secs(3),
        request: Duration::from_secs(2),
        bye: Duration::from_millis(800),
    }
}

/// The phone's configuration with short timeouts; the software vault in `dir`.
pub fn phone_config(dir: &Path) -> Config {
    let mut c = Config::new(dir.to_path_buf());
    c.timeouts = timeouts();
    c.backoff_unit = Duration::from_millis(20);
    c.pair = PairOptions {
        step: Duration::from_secs(5),
        ring: timeouts(),
        ..PairOptions::default()
    };
    c.hs_timeout = Duration::from_millis(500);
    c.open_timeout = Duration::from_secs(5);
    c.coalesce = Duration::from_millis(20);
    c
}

/// `DeviceStatus::Unpaired` without a notice, not joining.
pub fn unpaired() -> ottiri_ffi::DeviceStatus {
    ottiri_ffi::DeviceStatus::Unpaired {
        notice: None,
        joining: false,
    }
}

pub struct Phone {
    pub dir: tempfile::TempDir,
    pub rec: Arc<Recorder>,
    pub h: Arc<RingHandle>,
}

impl Phone {
    pub fn new() -> Phone {
        Phone::with(|_| {})
    }

    pub fn with(tweak: impl FnOnce(&mut Config)) -> Phone {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = phone_config(dir.path());
        tweak(&mut cfg);
        let rec = Arc::new(Recorder::default());
        let h = RingHandle::open_with(cfg, rec.clone()).unwrap();
        Phone { dir, rec, h }
    }

    /// Drops this handle and opens the same store again, as an app restart does.
    pub fn restart(self, tweak: impl FnOnce(&mut Config)) -> Phone {
        let Phone { dir, h, .. } = self;
        h.dispose();
        drop(h);
        // The owner goes once its last handle and its threads are gone: its lock is free.
        wait_until("the old owner is gone", T, || {
            ottiri_ffi::store::Store::new(dir.path().to_path_buf())
                .lock()
                .is_ok()
        });
        let rec = Arc::new(Recorder::default());
        let mut cfg = phone_config(dir.path());
        tweak(&mut cfg);
        let h = RingHandle::open_with(cfg, rec.clone()).expect("reopen");
        Phone { dir, rec, h }
    }

    pub fn path(&self, f: &str) -> PathBuf {
        self.dir.path().join(f)
    }

    pub fn pair(&self, offer: &str) -> Result<ottiri_ffi::RingSummary, FfiError> {
        block_on(self.h.pair(offer.to_string(), "Pixel test".to_string()))
    }

    pub fn connect(&self) {
        block_on(self.h.connect()).expect("connect");
    }
}

// ---- The Relay -------------------------------------------------------------------------

pub fn relay() -> TestRelay {
    TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        ..TestRelayOptions::default()
    })
}

pub fn online(r: &TestRelay, ring: &RingId, key: &ottiri_protocol::ring::SignKey) -> bool {
    r.presence(ring, key).is_some_and(|p| p.online)
}

// ---- The Daemon ------------------------------------------------------------------------

/// Changes an in-process Daemon's configuration before it starts.
pub type DaemonTweak = Arc<dyn Fn(&mut DaemonConfig) + Send + Sync>;

/// A home for an in-process Daemon, under /tmp so socket paths stay short.
pub struct DaemonHome {
    pub dir: tempfile::TempDir,
    /// The projects are here; the Daemon's own files are in `profile`.
    pub root: PathBuf,
    pub profile: ottiri_profile::ProfilePaths,
    /// Applied on every start.
    pub tweak: Option<DaemonTweak>,
}

impl DaemonHome {
    pub fn new() -> DaemonHome {
        let dir = tempfile::Builder::new()
            .prefix("of")
            .tempdir_in("/tmp")
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        // The layout of an installed Ottiri: the Daemon forms a Computer only with the
        // Desktop of its own profile.
        let profile = ottiri_profile::prepare(&root.join("p"))
            .unwrap()
            .paths()
            .clone();
        DaemonHome {
            dir,
            root,
            profile,
            tweak: None,
        }
    }

    pub fn paths(&self) -> ottiri_host::paths::Paths {
        resolve(&self.profile.home, Some(&self.profile.xdg_runtime), None)
    }

    /// Makes the Daemon of this home the Ring member `keys`, trusting `chain`, before it
    /// starts: the Host's own files (ottiri-host `ring.rs`).
    pub fn enroll(&self, keys: &DeviceKeys, chain: &RosterChain) {
        use ottiri_platform::files::{self, Open as _};
        let paths = self.paths();
        let above: Vec<_> = paths.ring_dir.ancestors().collect();
        for dir in above.into_iter().rev().filter(|dir| !dir.exists()) {
            files::create_private_dir(dir).unwrap();
        }
        let (sign, noise) = keys.seeds();
        let tokens: Vec<&str> = chain.versions().iter().map(|r| r.token()).collect();
        for (file, body) in [
            (
                "keys.json",
                json!({"v": 1, "signSeed": SecretSeed::new(&sign),
                    "noiseSeed": SecretSeed::new(&noise)}),
            ),
            ("roster.json", json!({"v": 1, "rosters": tokens})),
        ] {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .private()
                .open(paths.ring_dir.join(file))
                .unwrap()
                .write_all(body.to_string().as_bytes())
                .unwrap();
        }
    }

    pub fn start(&self) -> ServerHandle {
        fake_agents();
        let paths = self.paths();
        let mut c = DaemonConfig::new(self.profile.home.clone(), paths);
        // The fake agents echo nothing of a paste, so the Daemon would wait for the screen to
        // settle and withhold Enter.
        c.submit_settle = false;
        // Agents launch with hooks (and `OTTIRI_TERMINAL_ID`), so they report Agent Status;
        // the fake agents never run the event client, the tests send `term.event` instead.
        c.event_exe = Some(PathBuf::from("/bin/true"));
        c.last_line_retry = Duration::from_millis(200);
        c.kill_grace = Duration::from_millis(300);
        c.ring_backoff_unit = Duration::from_millis(10);
        c.ring_timeouts = timeouts();
        c.session_poll = Duration::from_millis(100);
        if let Some(t) = &self.tweak {
            t(&mut c);
        }
        Server::start(c).expect("the daemon starts")
    }

    pub fn project(&self, name: &str) -> PathBuf {
        let p = self.root.join("projects").join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// The Claude session file of `sid` for the Project at `cwd`, in the Daemon's home.
    pub fn claude_file(&self, cwd: &Path, sid: &str) -> PathBuf {
        let enc: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.profile
            .home
            .join(".claude/projects")
            .join(enc)
            .join(format!("{sid}.jsonl"))
    }

    /// Appends a user (`user`) or agent message to a Claude session file.
    pub fn say(&self, cwd: &Path, sid: &str, user: bool, text: &str) {
        let f = self.claude_file(cwd, sid);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let (ty, role) = if user {
            ("user", "user")
        } else {
            ("assistant", "assistant")
        };
        let line = json!({"type": ty, "message": {"role": role, "content": [{"type": "text", "text": text}]}});
        let mut o = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(f)
            .unwrap();
        writeln!(o, "{line}").unwrap();
    }

    /// Appends one JSON line to a session file.
    pub fn append_line(&self, f: &Path, line: &Value) {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let mut o = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(f)
            .unwrap();
        writeln!(o, "{line}").unwrap();
    }

    /// The agent calls tool `name` (call id `call`) with `input` in a Claude session.
    pub fn tool_use(&self, cwd: &Path, sid: &str, call: &str, name: &str, input: Value) {
        let line = json!({"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": call, "name": name, "input": input}]}});
        self.append_line(&self.claude_file(cwd, sid), &line);
    }

    /// Tool call `call`'s result in a Claude session.
    pub fn tool_result(&self, cwd: &Path, sid: &str, call: &str, out: &str, error: bool) {
        let line = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": call, "content": out, "is_error": error}]}});
        self.append_line(&self.claude_file(cwd, sid), &line);
    }

    /// The Codex rollout of session `sid`, in the Daemon's home.
    pub fn codex_file(&self, sid: &str) -> PathBuf {
        self.profile
            .home
            .join(".codex/sessions/2026/10/10")
            .join(format!("rollout-2026-10-10T10-00-00-{sid}.jsonl"))
    }

    /// Appends a user (`user`) or agent message to a Codex rollout.
    pub fn codex_say(&self, sid: &str, user: bool, text: &str) {
        let kind = if user {
            "user_message"
        } else {
            "agent_message"
        };
        let line = json!({"timestamp": "2026-10-10T10:00:01Z", "type": "event_msg",
            "payload": {"type": kind, "message": text}});
        self.append_line(&self.codex_file(sid), &line);
    }

    /// The run of agent Terminal `id`, from the `OTTIRI_TERMINAL_ID` its fake agent wrote.
    pub fn run_of(&self, cwd: &Path, id: &str) -> u64 {
        let f = cwd.join(format!(".tid.{id}"));
        let deadline = Instant::now() + T;
        loop {
            let v = std::fs::read_to_string(&f).unwrap_or_default();
            if let Some(run) = v.trim().rsplit_once('.').and_then(|(_, r)| r.parse().ok()) {
                return run;
            }
            assert!(
                Instant::now() < deadline,
                "no terminal id from {id}'s agent"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl DaemonHome {
    /// The agent surface's claim of Terminal `id`'s agent (it runs in `cwd`): its
    /// `OTTIRI_TERMINAL_ID` and `OTTIRI_TERMINAL_KEY`.
    pub fn claim_of(&self, cwd: &Path, id: &str) -> ottiri_protocol::agent_control::CallerClaim {
        let run = self.run_of(cwd, id);
        let f = cwd.join(format!(".tkey.{id}"));
        let deadline = Instant::now() + T;
        let key = loop {
            let v = std::fs::read_to_string(&f).unwrap_or_default();
            if !v.trim().is_empty() {
                break v.trim().to_string();
            }
            assert!(
                Instant::now() < deadline,
                "no terminal key from {id}'s agent"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        ottiri_protocol::agent_control::CallerClaim {
            terminal: id.parse().unwrap(),
            run,
            key,
        }
    }

    /// The arguments Terminal `id`'s fake agent was started with (it runs in `cwd`).
    pub fn argv_of(&self, cwd: &Path, id: &str) -> Vec<String> {
        let f = cwd.join(format!(".argv.{id}"));
        let deadline = Instant::now() + T;
        loop {
            if let Ok(b) = std::fs::read(&f) {
                if !b.is_empty() {
                    return b
                        .split(|c| *c == 0)
                        .filter(|w| !w.is_empty())
                        .map(|w| String::from_utf8_lossy(w).into_owned())
                        .collect();
                }
            }
            assert!(Instant::now() < deadline, "no argv from {id}'s agent");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The arguments of every start of Terminal `id`'s fake agent so far (a Relaunch is a
    /// new start), oldest first.
    pub fn launches(&self, cwd: &Path, id: &str) -> Vec<Vec<String>> {
        let b = std::fs::read(cwd.join(format!(".launches.{id}"))).unwrap_or_default();
        b.split(|c| *c == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| {
                l.split(|c| *c == 0)
                    .filter(|w| !w.is_empty())
                    .map(|w| String::from_utf8_lossy(w).into_owned())
                    .collect()
            })
            .collect()
    }

    /// Waits until Terminal `id`'s fake agent has started `n` times; their arguments.
    pub fn wait_launches(&self, cwd: &Path, id: &str, n: usize) -> Vec<Vec<String>> {
        let deadline = Instant::now() + T;
        loop {
            let l = self.launches(cwd, id);
            if l.len() >= n {
                return l;
            }
            assert!(
                Instant::now() < deadline,
                "{id} started {} times, not {n}",
                l.len()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether any fake agent started in `cwd`.
    pub fn launched_in(&self, cwd: &Path) -> bool {
        std::fs::read_dir(cwd).is_ok_and(|d| {
            d.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".argv."))
        })
    }
}

/// A fake `claude`, `codex` and `pi` first in `PATH`: the Daemon's agent Terminals run them.
pub fn fake_agents() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fake-agents");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["claude", "codex", "pi"] {
            let tmp = bin.join(format!(".{name}.{}", std::process::id()));
            std::fs::write(
                &tmp,
                concat!(
                    "#!/bin/sh\ntrap '' HUP\n",
                    "[ -n \"$OTTIRI_TERMINAL_ID\" ] && echo \"$OTTIRI_TERMINAL_ID\" > \"$PWD/.tid.${OTTIRI_TERMINAL_ID%.*}\"\n",
                    // Its caller key (the agent surface's claim, [`DaemonHome::claim_of`]).
                    "[ -n \"$OTTIRI_TERMINAL_KEY\" ] && echo \"$OTTIRI_TERMINAL_KEY\" > \"$PWD/.tkey.${OTTIRI_TERMINAL_ID%.*}\"\n",
                    // Its arguments, NUL-separated ([`DaemonHome::argv_of`]).
                    "[ -n \"$OTTIRI_TERMINAL_ID\" ] && printf '%s\\0' \"$@\" > \"$PWD/.argv.${OTTIRI_TERMINAL_ID%.*}\"\n",
                    // Every start of the Terminal, one line each ([`DaemonHome::launches`]).
                    "[ -n \"$OTTIRI_TERMINAL_ID\" ] && { printf '%s\\0' \"$@\"; echo; } >> \"$PWD/.launches.${OTTIRI_TERMINAL_ID%.*}\"\n",
                    // `--ottiri-test-exit` among its arguments: it ends by itself (exit 3).
                    "for a in \"$@\"; do [ \"$a\" = --ottiri-test-exit ] && { echo exiting; exit 3; }; done\n",
                    // Record what the agent actually read, independently of PTY echo or replay.
                    r#"if [ -f "$PWD/.handoff" ]; then
  stty -echo
  while IFS= read -r line; do
    receipt="$$ $(stty size) $line"
    printf '%s\n' "$receipt" >> receipts.log
    printf '%s\n' "$receipt"
  done
  exit
fi
"#,
                    // A Project with `.live` (the Terminal View tests): the PTY size in
                    // `.size` and on every WINCH, `INT` on Ctrl-C, a counter every 200 ms.
                    "if [ -f \"$PWD/.live\" ]; then\n",
                    "  trap 'stty size > \"$PWD/.size\"; echo \"size $(stty size)\"' WINCH\n",
                    "  trap 'echo INT' INT\n",
                    "  stty size > \"$PWD/.size\"\n",
                    "  echo live agent banner\n",
                    "  n=0\n",
                    "  while :; do n=$((n+1)); echo \"tick $n\"; sleep 0.2; done\n",
                    "fi\n",
                    "echo fake agent\nexec sleep 1000\n",
                ),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            std::fs::rename(&tmp, bin.join(name)).unwrap();
        }
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        std::env::set_var("PATH", path);
    });
}

/// A protocol client to the in-process Daemon, as the Desktop.
pub struct Desk {
    w: Box<dyn Write + Send>,
    rx: Receiver<Option<ServerMsg>>,
    next: u64,
}

impl Desk {
    pub fn new(srv: &ServerHandle) -> Desk {
        Desk::with_caps(srv, &["call", "term"])
    }

    /// A connection of the agent surface (`ottirid mcp`): it sends only `agent.op`.
    pub fn surface(srv: &ServerHandle) -> Desk {
        Desk::with_caps(srv, &[ottiri_protocol::cap::AGENT_SURFACE])
    }

    /// Runs `op` as the agent the claim names ([`DaemonHome::claim_of`]).
    pub fn agent_op(
        &mut self,
        claim: &ottiri_protocol::agent_control::CallerClaim,
        op: ottiri_protocol::agent_control::AgentOp,
    ) -> Result<Value, String> {
        self.request(&ClientMsg::AgentOp {
            caller: Some(claim.clone()),
            op,
        })
    }

    fn with_caps(srv: &ServerHandle, caps: &[&str]) -> Desk {
        let s = srv.connect_in_process(Role::Desktop).unwrap();
        let r = s.try_clone().unwrap();
        Desk::over(r, s, caps)
    }

    /// The Desktop of a Daemon in another process, over its socket.
    #[cfg(unix)]
    pub fn at(socket: &Path) -> Desk {
        let s = std::os::unix::net::UnixStream::connect(socket).unwrap();
        let r = s.try_clone().unwrap();
        Desk::over(r, s, &["call", "term"])
    }

    fn over(
        r: impl std::io::Read + Send + 'static,
        s: impl Write + Send + 'static,
        caps: &[&str],
    ) -> Desk {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(r);
            loop {
                match read_frame(&mut r, MAX_FRAME_LEN) {
                    Ok(Some(Frame::Json(j))) => {
                        if tx.send(decode_server(&j).ok()).is_err() {
                            return;
                        }
                    }
                    Ok(Some(_)) => {}
                    _ => {
                        let _ = tx.send(None);
                        return;
                    }
                }
            }
        });
        let mut d = Desk {
            w: Box::new(s),
            rx,
            next: 1,
        };
        d.send(
            &ClientMsg::Hello(Hello {
                protocol: ProtocolRange { min: 1, max: 1 },
                version: "test".into(),
                capabilities: caps.iter().map(|c| c.to_string()).collect(),
                build: None,
            }),
            None,
        );
        d
    }

    fn send(&mut self, m: &ClientMsg, id: Option<u64>) {
        let f = encode_msg(m, id).unwrap();
        self.w.write_all(&f).unwrap();
        self.w.flush().unwrap();
    }

    pub fn request(&mut self, m: &ClientMsg) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.send(m, Some(id));
        let deadline = Instant::now() + T;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Some(ServerMsg::Res(r))) if r.id == id => return r.outcome.into_result(),
                Ok(Some(_)) => {}
                Ok(None) => return Err("closed".into()),
                Err(_) => return Err("timeout".into()),
            }
        }
    }

    /// Opens an agent Terminal running the fake `claude` in `cwd`.
    pub fn open_agent(&mut self, cwd: &Path, title: &str) -> String {
        self.open(
            LaunchSpec {
                agent: Some("claude".into()),
                shell_mode: Some("claude".into()),
                cwd: cwd.to_string_lossy().into_owned(),
                ..Default::default()
            },
            title,
        )
    }

    /// Opens a Terminal with `launch`.
    pub fn open(&mut self, launch: LaunchSpec, title: &str) -> String {
        let id = uuid::Uuid::new_v4();
        let mut meta = Map::new();
        meta.insert("title".into(), json!(title));
        meta.insert("projectName".into(), json!("demo"));
        self.request(&ClientMsg::TermOpen {
            spec: OpenSpec {
                terminal: id,
                launch,
                cols: 80,
                rows: 24,
                meta,
                first_message: None,
                adopt_existing: false,
            },
        })
        .expect("term.open");
        id.to_string()
    }

    /// Reports `status` for `id`'s run `run`, as its agent's hook does.
    pub fn event(&mut self, id: &str, run: u64, status: AgentStatus) {
        self.request(&ClientMsg::TermEvent {
            terminal: id.parse().unwrap(),
            run,
            status,
            session_id: None,
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: false,
            session_cwd: None,
            background: Vec::new(),
            aside: false,
            turn: None,
        })
        .expect("term.event");
    }

    /// Opens an agent Terminal running `agent` (the fake `claude` or `codex`) on session
    /// `sid` in `cwd`.
    pub fn open_session(
        &mut self,
        agent: &str,
        cwd: &Path,
        sid: Option<&str>,
        title: &str,
    ) -> String {
        self.open(
            LaunchSpec {
                agent: Some(agent.into()),
                shell_mode: Some("claude".into()),
                cwd: cwd.to_string_lossy().into_owned(),
                session_id: sid.map(str::to_string),
                ..Default::default()
            },
            title,
        )
    }

    /// Links Terminal `id` to session `sid`, as the Desktop's title sync does.
    pub fn link(&mut self, id: &str, sid: &str) {
        self.request(&ClientMsg::TermUpdate {
            terminal: id.parse().unwrap(),
            session_id: Some(sid.into()),
            meta: None,
        })
        .expect("term.update");
    }

    /// Waits for a pushed `terminals` list that satisfies `pred` (the newest one first).
    pub fn wait_terminals(
        &mut self,
        what: &str,
        pred: impl Fn(&[ottiri_protocol::msg::TerminalInfo]) -> bool,
    ) -> Vec<ottiri_protocol::msg::TerminalInfo> {
        let deadline = Instant::now() + T;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Some(ServerMsg::Terminals { list })) if pred(&list) => return list,
                Ok(Some(_)) => {}
                Ok(None) => panic!("the Desk's connection closed waiting for {what}"),
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    /// Attaches to `id` as the Desktop does (its output is ignored here).
    pub fn attach(&mut self, id: &str) -> Value {
        self.request(&ClientMsg::TermAttach {
            terminal: id.parse().unwrap(),
        })
        .expect("term.attach")
    }

    /// A Desktop resize: it applies at once.
    pub fn resize(&mut self, id: &str, cols: u16, rows: u16) {
        self.send(
            &ClientMsg::TermResize {
                terminal: id.parse().unwrap(),
                cols,
                rows,
            },
            None,
        );
    }

    /// Desktop input: it takes the size back.
    pub fn input(&mut self, id: &str, data: &str) {
        self.send(
            &ClientMsg::TermInput {
                handled_completion_id: None,
                terminal: id.parse().unwrap(),
                data: data.into(),
                typed: None,
            },
            None,
        );
    }

    pub fn close(&mut self, id: &str) {
        let terminal = id.parse().unwrap();
        self.request(&ClientMsg::TermClose { terminal })
            .expect("term.close");
    }
}

// ---- The Ring --------------------------------------------------------------------------

struct Quiet;
impl ConnectorEvents for Quiet {}

/// The Ring's Desktop: its keys, and the connection its Roster versions go out on.
pub struct Desktop {
    pub keys: Arc<DeviceKeys>,
    connector: Connector,
}

impl Desktop {
    /// Starts the Ring `chain` on `relay`.
    pub fn start(relay: &TestRelay, keys: Arc<DeviceKeys>, chain: &RosterChain) -> Desktop {
        let mut client = contract::config(&relay.target(), chain, keys.clone());
        client.timeouts = timeouts();
        let mut cfg = ConnectorConfig::new(client);
        cfg.backoff_unit = Duration::from_millis(10);
        let connector = Connector::start(cfg, Arc::new(Quiet)).unwrap();
        wait_until("the desktop is connected", T, || {
            matches!(connector.state(), LinkState::Connected { .. })
        });
        Desktop { keys, connector }
    }

    pub fn chain(&self) -> RosterChain {
        self.connector.chain()
    }

    /// Publishes `next`, the version after the head.
    pub fn publish(&self, next: SignedRoster) -> RosterChain {
        let mut chain = self.chain();
        chain.accept(std::slice::from_ref(&next)).unwrap();
        self.connector
            .publish_until(&next, Instant::now() + T, None)
            .expect("published");
        self.connector.set_chain(chain.clone());
        chain
    }

    /// Adds a phone or a standalone Host.
    pub fn enroll(&self, name: &str, role: MemberRole, keys: &DeviceKeys) -> RosterChain {
        let head = self.chain().head().clone();
        self.publish(testing::enroll(
            &head,
            &self.keys,
            now_s(),
            &[(name, role, keys)],
        ))
    }

    /// Removes the device `key` belongs to.
    pub fn remove(&self, key: &SignKey) -> RosterChain {
        let head = self.chain().head().clone();
        self.publish(testing::remove(&head, &self.keys, now_s(), key))
    }
}

/// A Relay, a Ring with one computer (`desktop` and `daemon`), and that computer's Daemon
/// online.
pub struct World {
    pub relay: Arc<TestRelay>,
    pub desktop: Arc<Desktop>,
    pub home: DaemonHome,
    pub srv: Option<ServerHandle>,
    pub daemon: Member,
}

/// A second, standalone Host of a [`World`]'s Ring, online.
pub struct SecondHost {
    pub home: DaemonHome,
    pub srv: ServerHandle,
    pub member: Member,
}

impl World {
    pub fn new() -> World {
        World::build(relay(), None)
    }

    /// A World whose Daemon starts with `tweak` applied (every start).
    pub fn with_daemon(tweak: impl Fn(&mut DaemonConfig) + Send + Sync + 'static) -> World {
        World::build(relay(), Some(Arc::new(tweak)))
    }

    /// A World on `relay` (a Hosted one, one with a quota).
    pub fn on(relay: TestRelay) -> World {
        World::build(relay, None)
    }

    /// A World on `relay` whose Daemon starts with `tweak` applied (push: a Relay with a
    /// gateway, a short push window).
    pub fn on_with(
        relay: TestRelay,
        tweak: impl Fn(&mut DaemonConfig) + Send + Sync + 'static,
    ) -> World {
        World::build(relay, Some(Arc::new(tweak)))
    }

    fn build(relay: TestRelay, tweak: Option<DaemonTweak>) -> World {
        let relay = Arc::new(relay);
        let (desktop, daemon) = (contract::keys(), contract::keys());
        let genesis = testing::computer(&relay.url(), now_s(), &desktop, &daemon);
        let member = genesis.member(&daemon.sign_key()).unwrap().clone();
        let chain = RosterChain::from_chain(vec![genesis]).unwrap();
        let desktop = Arc::new(Desktop::start(&relay, desktop, &chain));
        let mut home = DaemonHome::new();
        home.tweak = tweak;
        home.enroll(&daemon, &chain);
        let srv = home.start();
        wait_until("the daemon is online", T, || {
            online(&relay, chain.ring_id(), &member.sign_key)
        });
        World {
            relay,
            desktop,
            home,
            srv: Some(srv),
            daemon: member,
        }
    }

    pub fn ring_id(&self) -> RingId {
        self.desktop.chain().ring_id().clone()
    }

    /// Puts `phone` in the Ring (its Desktop signs it in; no pairing).
    pub fn pair(&self, phone: &Phone) -> ottiri_ffi::RingSummary {
        let desktop = self.desktop.clone();
        phone
            .h
            .enroll_for_tests("Pixel test", move |keys| {
                desktop.enroll("Pixel test", MemberRole::Mobile, keys)
            })
            .expect("enrolls");
        match phone.h.status() {
            ottiri_ffi::DeviceStatus::Paired { ring, .. } => ring,
            other => panic!("{other:?}"),
        }
    }

    /// Adds a standalone Host called `second`, whose Daemon starts with `tweak` applied.
    pub fn second_host(&self, tweak: Option<DaemonTweak>) -> SecondHost {
        let keys = contract::keys();
        let chain = self.desktop.enroll("second", MemberRole::Daemon, &keys);
        let member = chain.head().member(&keys.sign_key()).unwrap().clone();
        let mut home = DaemonHome::new();
        home.tweak = tweak;
        home.enroll(&keys, &chain);
        let srv = home.start();
        wait_until("the second Host is online", T, || {
            online(&self.relay, chain.ring_id(), &member.sign_key)
        });
        SecondHost { home, srv, member }
    }

    pub fn desk(&self) -> Desk {
        Desk::new(self.srv.as_ref().unwrap())
    }

    pub fn stop_daemon(&mut self) {
        if let Some(s) = self.srv.take() {
            s.shutdown();
        }
    }

    pub fn start_daemon(&mut self) {
        assert!(self.srv.is_none());
        self.srv = Some(self.home.start());
    }

    /// Starts the Daemon with `tweak` applied, now and on every later start (it replaces
    /// the World's tweak).
    pub fn start_daemon_with(&mut self, tweak: impl Fn(&mut DaemonConfig) + Send + Sync + 'static) {
        self.home.tweak = Some(Arc::new(tweak));
        self.start_daemon();
    }

    /// Stops the Daemon, waits past the second presence `since` resolves to, and starts it
    /// with `tweak` (see [`World::start_daemon_with`]).
    pub fn restart_daemon_with(
        &mut self,
        tweak: impl Fn(&mut DaemonConfig) + Send + Sync + 'static,
    ) {
        self.stop_daemon();
        std::thread::sleep(Duration::from_millis(1100));
        self.start_daemon_with(tweak);
    }
}

pub fn hosts_by_name(s: &RingSnapshot) -> HashMap<String, ottiri_ffi::HostView> {
    s.hosts
        .iter()
        .map(|h| (h.member.name.clone(), h.clone()))
        .collect()
}

// ---- Push ------------------------------------------------------------------------------

/// A test Relay that forwards pushes to `gateway`.
pub fn push_relay(gateway: &ottiri_protocol::ring::relay::fake_gateway::FakeGateway) -> TestRelay {
    TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        push_gateway: Some(gateway.url()),
        push_timeout: Duration::from_secs(3),
        ..TestRelayOptions::default()
    })
}

// ---- Subscriptions ---------------------------------------------------------------------

/// A test Relay acting as the Hosted Relay for `gateway`'s keys (`hosted`), and/or with a
/// daily frame quota.
pub fn hosted_relay(gateway: Option<&Gateway>, quota: Option<u64>) -> TestRelay {
    TestRelay::start_with(TestRelayOptions {
        auth_timeout: Duration::from_millis(500),
        hosted: gateway.map(|g| g.keys()),
        quota_frames_per_day: quota,
        ..TestRelayOptions::default()
    })
}

/// A Push Gateway's signing key: it signs entitlement tokens as the gateway does.
pub struct Gateway {
    pub key: ottiri_protocol::ring::DeviceKeys,
}

impl Gateway {
    pub fn new() -> Gateway {
        Gateway {
            key: ottiri_protocol::ring::DeviceKeys::generate().unwrap(),
        }
    }

    pub fn keys(&self) -> ottiri_protocol::ring::entitlement::GatewayKeys {
        ottiri_protocol::ring::entitlement::GatewayKeys::new(&[self.key.sign_key()])
    }

    /// The public key as the app gets it (`set_gateway_keys`).
    pub fn x(&self) -> String {
        self.key.sign_key().to_b64()
    }

    /// A token for `ring` that expires `exp_in` seconds from now (negative: in the past).
    pub fn token(
        &self,
        ring: &RingId,
        tier: ottiri_protocol::ring::entitlement::Tier,
        exp_in: i64,
    ) -> String {
        let now = now_s();
        let exp = (now as i64 + exp_in).max(1) as u64;
        ottiri_protocol::ring::entitlement::sign_entitlement(
            &self.key,
            ring,
            tier,
            "ios:2000000000001",
            now.min(exp.saturating_sub(1)),
            exp,
        )
        .unwrap()
    }
}

pub fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
