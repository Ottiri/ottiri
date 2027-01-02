//! The emulator check's other side: the Relay (`services/relay`) on workerd, a real Desktop
//! (`DesktopRing`) and in-process Daemons with fake agent Terminals, all on this machine.
//! The phone reaches the Relay at `ws://127.0.0.1:PORT` through `adb reverse`.
//!
//! ```text
//! cargo run --manifest-path crates/ffi/Cargo.toml --example dev_desktop -- --port 47821 --hosts 2
//! ```
//!
//! The Relay must be built (`npm ci && npm run build` in `services/relay`). `--relay-dir <dir>`
//! names another build of it, `WORKERD` another workerd binary (default: the one npm
//! installed there). `--relay <url>` uses a Relay that already runs (a local one, say
//! `ws://127.0.0.1:8787`); `--hosted-keys`, `--quota`, `--push` and `XR` need the harness's own.
//!
//! `--hosted-keys <x,...>` makes the Relay act as the Hosted Relay for those Push Gateway
//! keys (b64u raw Ed25519, the fake gateway's `GATEWAY_KEY`): the Ring is limited until a
//! Hosted entitlement token is put. `--quota <n>` gives it a daily quota of `n` frames per
//! Ring (Hosted without it: the Hosted default).
//!
//! `--push` runs a fake Push Gateway on `127.0.0.1:<--push-port>` (default 47822; equal
//! to `--port`, it shares the Relay's port: `POST /v1/…` and `POST /v2/…` go to the gateway)
//! and has the Relay forward pushes to it: `/v2/register` (ADR-0010) verifies nothing and
//! answers a store or grant proof as a Push grant of that phone, with a push blob
//! (`opb1.dev.<n>`) when it names a device token; `/v1/push` records the push and prints it.
//! With `--adb <serial>` (only
//! an emulator: `emulator-<port>` or `127.0.0.1:<port>`) each push is delivered to the app's debug
//! receiver (`am broadcast`), as FCM would. With `--apns-dir <dir>` (the iOS simulator; with
//! `--adb` too, each phone gets its own pushes) each push is written to `<dir>/push-<k>.apns`, the body the Push Gateway sends
//! to APNs (`push/core/apns.ts`), for `xcrun simctl push <udid> <file>`. `PR <k>` delivers
//! recorded push `k` again (a replay).
//!
//! `--hosts N` runs N Daemons (Hosts 1..N). Host 1 and the harness's Desktop are one Computer,
//! which creates the Ring; each other Host joins as a Computer of its own. Commands, one
//! per line on stdin (`h` is a Host number, default 1; `i` a Terminal of that Host, counted
//! from 1 in the order opened, default the newest):
//!
//! - `o [h]` opens an agent Terminal with a Claude session id, and writes its session file
//!   under the harness's home (never the real `$HOME`). `oc [h]`: the same with Codex (a
//!   rollout under the harness's `~/.codex/sessions`).
//! - `c [h]` closes the newest Terminal of Host `h`.
//! - `k [h] [i]` ends a Terminal's agent process (`kill <pid>`): it stays listed as ended.
//! - `w|n|f [h|all] [i]` reports working, needs-you or finished for a Terminal (`all`: every
//!   open Terminal), as the agent's hook does.
//! - `l <text>` / `u <text>`: an agent / user message in the session of the Terminal that
//!   reported last, then its current status again (the Daemon reads the line then). `\n` in
//!   the text is a line break.
//! - `t <tool> <arg>`: a tool call in that session (`Bash` takes a command, others a path);
//!   `r [!] <text>`: the result of its newest call (`!`: failed).
//! - `L <n>`: n numbered messages in that session; `B`: one agent message of 40 KiB.
//! - `d [h]` stops Host `h`'s Daemon, `s [h]` starts it again (same identity).
//! - `H [h] <project>` deletes Host `h`'s Claude Code and Codex history of `<project>` (web,
//!   api, docs): it is no longer a known Project, so a new chat there is refused.
//! - `S [h] <n> [project]` writes n past sessions into Host `h`'s history of `<project>`
//!   (default web), alternating Claude Code and Codex, newest first a minute apart, titled
//!   "past 1" (the newest) to "past n": the drawer's past-sessions screen pages through them
//!   (50 at a time). The Daemon's calls are not observable here; the screen shows the paging.
//! - `v [h]` opens a live agent Terminal for the Terminal View: its fake agent prints a
//!   counter every 200 ms, `INT` on Ctrl-C, `size R C` on every WINCH and `key <hex>` for each
//!   byte it reads. The harness attaches to it as the Desktop and prints those lines.
//!   `vc [h]`: the same with a Codex Terminal.
//! - `z <cols> <rows>`: that Desktop resizes the newest live Terminal (it applies at once).
//! - `x [key]`: that Desktop types `key` there (default a newline), which takes the size
//!   back: `x 1` answers a Permission Prompt at the Desktop first.
//! - `y [h] <claude|codex|unknown|long>`: a Permission Prompt (`long`: nine options of
//!   about 90 characters, generated). The newest live Terminal of
//!   that agent (`v` for claude and unknown, `vc` for codex) is resized to 100×30 by the
//!   Desktop, stops its counter, prints the prompt fixture of ottiri-core (`unknown`: an elicitation form, a text-only prompt) and reports needs-you
//!   (the hook's report for Claude, OSC 9 for Codex). Typing an option's digit there clears
//!   the prompt from its screen (`answered <hex>`), restarts the counter and reports
//!   working; any other key leaves it (an ignored answer).
//! - `R [h]` opens a reply-ready Claude Terminal for Chat View replies: its fake agent
//!   draws the Claude Code composer fixture of ottiri-core at 100×30
//!   and turns bracketed paste on, as the real agent does, so the Daemon takes replies. The
//!   harness attaches to it as the Desktop at 100×30 and prints what the agent reads:
//!   `paste <text>` for a bracketed paste (newlines as `\n`), `enter` for Enter, `key <hex>`
//!   for any other byte, and `size R C` on every WINCH (the agent then draws its composer
//!   again). On `enter` after a paste the harness appends the pasted text as a user message
//!   to the Terminal's session, so the Chat View shows it as with the real agent. A photo
//!   from the phone: its path is pasted; the harness prints `dropped <path> <n> bytes,
//!   <W>x<H>, exif: none|PRESENT` for the file in the Daemon's drop directory, and the agent
//!   draws the composer with the image attached (`claude-composer-image`), which the Daemon
//!   waits for; the user message then has the image.
//! - `Y [h]` holds the answer of Host `h`'s next `term.submit` (after the reply is typed,
//!   `TestPoint::Submitted`) until its Daemon stops (`d`): the phone's reply has an unknown
//!   outcome.
//! - `P <h> [min max]` restarts Host `h`'s Daemon offering protocol range `min..max` (an
//!   older or newer Ottiri: the phone shows its update message); without a range, the
//!   default again.
//! - `K <h> [cap,cap|-]` restarts Host `h`'s Daemon without advertising those capabilities
//!   (`session.stream,term.mobile`: no Chat View, no Terminal View); `-` advertises all
//!   again (`--hide-cap` and `--no-session-stream` still apply). The Daemon still sends the
//!   fields `agent.status` and `agent.last-line` name: hiding those changes nothing.
//!   Both restart with a 1.1 s gap, as `d` then `s` would.
//! - `Q [h] [i] control|link <j|"hint"> [answer] [reason…]` (Agent access):
//!   Terminal `i`'s agent asks for a right through the agent surface, as a real agent would:
//!   its fake agent calls the tool `ottiri_request` (this binary's `--tool` mode) inside the
//!   Terminal, with the Terminal's own `OTTIRI_TERMINAL_ID`/`KEY`. `link j` names Terminal
//!   `j` of the same Host; `link "words"` is a pick-one request with that hint; `answer` asks
//!   to answer Permission Prompts too; the rest is the reason. The answer is printed
//!   (`[host n] ottiri_request: {…}`).
//! - `N <h> <i> <json>` (`--notices`): what Terminal `i` tells the user from now on, as
//!   `{"notices": [{"kind": "needed", "text": "…"}], "waitsFor": {"name": "…"}}` (NOTICES.md).
//!   `id` and `at` are added. `NS <h> <i> <k> [done]`: the user saw its notice `k` at the Desktop.
//! - `E <h> <i> <secs>`: a person is at the Desktop and looks at Terminal `i` for so long (at most 120;
//!   0: they left). A question of another session then waits before it is pushed.
//! - `M [h] <i> <j> <text>`: Terminal `i`'s agent sends `text` to Terminal `j`
//!   (the tool `ottiri_send`): it needs a Link to `j` (or Control). The Daemon types it with its
//!   sender line; the phone shows who sent it.
//! - `A <path> [title]`: the agent of Host 1's newest Terminal makes an Artifact of the file or
//!   folder at `path` (the tool `ottiri_artifact_publish`). The answer with its link is printed;
//!   say it with `l https://ottiri.com/artifact/<id>`.
//! - `p` a new pairing code, `q` quits.
//!
//! `--tool <socket> <tool> <json>` (first argument): calls one tool of the Daemon at `socket`,
//! as `ottirid mcp` does for an agent, prints the answer and exits; the fake agents use it for
//! `Q` and `M`.
//!
//! Each Host starts with Claude Code history for web, api and docs (last used 3, 2 and 5
//! days ago); Host 1 also has Codex history for api (1 day ago). Every agent start is printed
//! with its arguments (`[host n] launched <agent> argv=…`; a Relaunch is another start), every
//! Terminal a Host lists for the first time with its title, and each later change of a listed
//! Terminal's `skipPermissions`, pid or exit code, and its removal (`[host n] desk list: …`).
//!
//! Commands that change the Ring:
//!
//! - `W`: a new Computer (its own Desktop and Daemon, `join<k>`) shows a Device Code and
//!   waits to be added; it never asks for a confirmation. Its eight words go ONLY to the
//!   named pipe `--words-fifo <path>` (create it with `mkfifo`; `W` writes once a reader
//!   opens it, e.g. `cat <path>`), never to stdout, a file or a log. Printed: `[join k]
//!   code shown`, then `[join k] installed vN` or `[join k] code ended: <why>`; the words are
//!   useless after either line.
//! - `WX`: the newest waiting Computer closes its code screen (the words die with it).
//! - `X`: the Desktop removes every phone from the Ring (the phone learns it from the
//!   Relay's signed history and shows its removed notice).
//! - `XR`: cuts every Relay connection through the harness's port without any evidence (a
//!   refusal by the network, not the Ring): a phone must stay paired and reconnect.
//!
//! The pairing code is also written to `--offer-file` (default `/tmp/ottiri-offer.txt`).
//! `--no-session-stream`: the Daemons do not advertise `session.stream` (the app
//! then shows its fallback instead of the Chat View). `--hide-cap <c>`: the Daemons do not
//! advertise capability `c` either (`term.first-message`: no new chats from the phone).
//! Each change of the Ring is printed with every member's presence, and each change of the
//! number of connections attached to a Daemon's Terminals (`attached = N`).

use ottiri_host::paths::resolve;
use ottiri_host::server::{Config, Role, Server, ServerHandle, TestHook, TestPoint};
use ottiri_hostlink::ring::{
    DesktopRing, DesktopRingConfig, PairingEvent, PairingObserver, RingObserver, RingView,
};
use ottiri_protocol::frame::{read_frame, Frame, MAX_FRAME_LEN};
use ottiri_protocol::msg::{
    decode_server, encode_msg, AgentStatus, ClientMsg, Hello, OpenSpec, ProtocolRange, ServerMsg,
};
use ottiri_protocol::ring::Role as MemberRole;
use ottiri_protocol::ring::SignKey;
use ottiri_protocol::LaunchSpec;
use serde_json::json;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

// ---- The Relay on workerd, Computers joining by words -----------------------------------

/// The Relay (`relay_dir`, built) on workerd at an ephemeral port.
struct Workerd {
    child: std::process::Child,
    port: u16,
    _data: tempfile::TempDir,
}

impl Workerd {
    fn start(relay_dir: &Path, env: &[(&str, String)]) -> Workerd {
        let root = relay_dir.canonicalize().expect("the relay directory");
        assert!(
            root.join("dist/index.js").is_file(),
            "no relay build in {}: run `npm ci && npm run build` there",
            root.display()
        );
        let bin = std::env::var_os("WORKERD")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("node_modules/@cloudflare/workerd-linux-64/bin/workerd"));
        let data = tempfile::Builder::new()
            .prefix("of-dev-workerd")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir(data.path().join("disk")).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = std::fs::File::create(data.path().join("workerd.log")).unwrap();
        let mut cmd = std::process::Command::new(&bin);
        cmd.current_dir(&root)
            .arg("serve")
            .arg("--experimental")
            // The Relay as shipped, and it also reaches the fake gateway on this computer.
            .arg("workerd/config.test.capnp")
            .arg(format!("--socket-addr=http=127.0.0.1:{port}"))
            .arg(format!(
                "--directory-path=disk={}",
                data.path().join("disk").display()
            ))
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        for v in [
            "RELAY_ORIGIN",
            "GATEWAY_PUBLIC_KEYS",
            "QUOTA_FRAMES_PER_DAY",
            "PUSH_GATEWAY_URL",
        ] {
            cmd.env_remove(v);
        }
        cmd.envs(env.iter().map(|(k, v)| (*k, v)));
        let child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("workerd {}: {e}", bin.display()));
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(std::time::Instant::now() < until, "workerd did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Workerd {
            child,
            port,
            _data: data,
        }
    }
}

impl Drop for Workerd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct NoRoutes;
impl ottiri_hostlink::Routes for NoRoutes {
    fn dialer(&self, _: &ottiri_hostlink::HostConfig) -> Box<dyn ottiri_hostlink::Dialer> {
        panic!("no configured Hosts in the harness")
    }
}
struct NoHosts;
impl ottiri_hostlink::Observer for NoHosts {
    fn status(&self, _: &ottiri_hostlink::HostStatus) {}
    fn terminals(&self, _: &str, _: &[ottiri_protocol::msg::TerminalInfo]) {}
}

fn manager() -> Arc<ottiri_hostlink::Manager> {
    Arc::new(ottiri_hostlink::Manager::new(
        ottiri_hostlink::ManagerConfig::new("1.5.0", Arc::new(NoRoutes), Arc::new(NoHosts)),
    ))
}

/// The companion client of a running Daemon.
fn companion(srv: &ServerHandle) -> ottiri_hostlink::ring::companion_ipc::CompanionClient {
    let endpoint = srv
        .companion_endpoint()
        .expect("the Daemon's companion endpoint");
    ottiri_hostlink::ring::companion_ipc::CompanionClient::for_store(
        endpoint.parent().expect("a store directory"),
    )
    .expect("a companion client")
}

/// The words pipe, opened for writing: never through a symlink (`O_NOFOLLOW`), and only
/// when the opened descriptor is a FIFO (`fstat`). A regular file (the words would land on
/// disk) or anything else is refused before a byte is written. Blocks until a reader opens
/// the pipe.
fn open_words_fifo(path: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    let f = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let kind = f.metadata().map_err(|e| e.to_string())?.file_type();
    if !kind.is_fifo() {
        return Err(format!("{} is not a named pipe (mkfifo)", path.display()));
    }
    Ok(f)
}

/// `--words-fifo` before anything starts: an existing FIFO, not a symlink.
fn check_words_fifo(path: &Path) {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_fifo() => {}
        Ok(_) => panic!(
            "--words-fifo {}: not a named pipe (mkfifo it)",
            path.display()
        ),
        Err(e) => panic!("--words-fifo {}: {e} (mkfifo it first)", path.display()),
    }
}

/// `W`: a Computer waiting to be added by its words.
struct Joiner {
    k: usize,
    ring: Arc<DesktopRing>,
    _srv: ServerHandle,
    _manager: Arc<ottiri_hostlink::Manager>,
    cancel: Arc<AtomicBool>,
}

/// The folder of one Ottiri, whose Desktop and Daemon may form a Computer over `url`.
fn profile(dir: &Path, url: &str) -> ottiri_profile::ProfilePaths {
    let paths = ottiri_profile::prepare(dir)
        .expect("a new profile")
        .paths()
        .clone();
    ottiri_profile::permit_enrollment(&paths, url).expect("the profile may join a Ring");
    paths
}

fn paths(profile: &ottiri_profile::ProfilePaths) -> ottiri_host::paths::Paths {
    resolve(&profile.home, Some(&profile.xdg_runtime), None)
}

fn join_computer(root: &Path, k: usize, url: &str, fifo: &Path) -> Joiner {
    let profile = profile(&root.join(format!("join{k}")), url);
    let mut c = Config::new(profile.home.clone(), paths(&profile));
    c.event_exe = Some(PathBuf::from("/bin/true"));
    let srv = Server::start(c).expect("the joining Daemon starts");
    let mut cfg = DesktopRingConfig::new(profile.desktop_ring(), format!("join {k}"));
    cfg.default_relay_url = url.into();
    cfg.hosted_relay_url = url.into();
    cfg.backoff_unit = Duration::from_millis(200);
    let ring = DesktopRing::open(cfg, Arc::new(Quiet));
    let manager = manager();
    ring.attach_manager(&manager)
        .expect("the joining Desktop's manager");
    let client = companion(&srv);
    ring.register_companion(&client).expect("register");
    let offer = ring.begin_join(&client).expect("begin_join");
    let cancel = Arc::new(AtomicBool::new(false));
    // The words go to the pipe only, written once a reader opens it.
    let words = zeroize::Zeroizing::new(format!("{}\n", offer.code.format().as_str()));
    let fifo = fifo.to_path_buf();
    std::thread::spawn(move || match open_words_fifo(&fifo) {
        Ok(mut f) => {
            let _ = f.write_all(words.as_bytes());
        }
        Err(e) => println!("[join {k}] words not handed over: {e}"),
    });
    println!("[join {k}] code shown (words in the pipe; valid until this machine joins or WX)");
    let stop = cancel.clone();
    std::thread::spawn(move || {
        use ottiri_hostlink::ring::adoption::JoinStatus;
        loop {
            if stop.load(Ordering::SeqCst) {
                // `WX`: the code screen closes; the words die with it.
                offer.cancel_join();
                break;
            }
            if matches!(
                offer.join_status(),
                JoinStatus::Installed { .. } | JoinStatus::Failed { .. }
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        match offer.wait() {
            Ok(ottiri_hostlink::ring::adoption::AdoptionOutcome::Installed { chain, .. }) => {
                println!("[join {k}] installed v{}", chain.head().version())
            }
            Ok(_) => println!("[join {k}] code ended: not installed"),
            Err(e) => println!("[join {k}] code ended: {e}"),
        }
    });
    Joiner {
        k,
        ring,
        _srv: srv,
        _manager: manager,
        cancel,
    }
}

/// The Desktop of a Host other than the first.
struct OwnDesktop {
    ring: Arc<DesktopRing>,
    _manager: Arc<ottiri_hostlink::Manager>,
}

struct Quiet;
impl RingObserver for Quiet {
    fn changed(&self, _: &RingView) {}
}

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter()
        .position(|x| x == name)
        .and_then(|i| a.get(i + 1).cloned())
}

/// Forwards a fixed port to the Relay (which binds an ephemeral one), keeping each connection
/// so that `XR` can cut them all. With `gateway` (`--push-port` equal to `--port`), a
/// connection that starts with `POST /v1/` or `POST /v2/` goes to the fake Push Gateway
/// instead: one port for both through `adb reverse`.
fn forward(
    port: u16,
    to: std::net::SocketAddr,
    gateway: Option<std::net::SocketAddr>,
) -> Arc<std::sync::Mutex<Vec<TcpStream>>> {
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| panic!("bind {port}: {e}"));
    let conns: Arc<std::sync::Mutex<Vec<TcpStream>>> = Arc::default();
    let kept = conns.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let kept = kept.clone();
            std::thread::spawn(move || {
                let mut dest = to;
                if let Some(g) = gateway {
                    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut head = [0u8; 9];
                    if matches!(c.peek(&mut head), Ok(9))
                        && (&head == b"POST /v1/" || &head == b"POST /v2/")
                    {
                        dest = g;
                    }
                    let _ = c.set_read_timeout(None);
                }
                if dest == to {
                    if let Ok(k) = c.try_clone() {
                        kept.lock().unwrap().push(k);
                    }
                }
                connect_pipe(c, dest);
            });
        }
    });
    conns
}

fn connect_pipe(c: TcpStream, to: std::net::SocketAddr) {
    let Ok(up) = TcpStream::connect(to) else {
        return;
    };
    let _ = c.set_nodelay(true);
    let _ = up.set_nodelay(true);
    let (Ok(mut c2), Ok(mut up2)) = (c.try_clone(), up.try_clone()) else {
        return;
    };
    let (mut c, mut up) = (c, up);
    std::thread::spawn(move || pipe(&mut c2, &mut up));
    std::thread::spawn(move || pipe(&mut up2, &mut c));
}

fn pipe(from: &mut TcpStream, to: &mut TcpStream) {
    let mut buf = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

struct Log;
impl RingObserver for Log {
    fn changed(&self, v: &RingView) {
        let members: Vec<String> = v
            .members
            .iter()
            .map(|m| format!("{} ({:?}, {})", m.name, m.role, m.presence.kind))
            .collect();
        println!(
            "[desktop] ring v{:?} {}: {}",
            v.version,
            v.connection,
            members.join(", ")
        );
    }
}

struct Pairing;
impl PairingObserver for Pairing {
    fn pairing(&self, e: &PairingEvent) {
        match e {
            PairingEvent::Paired { name, role } => println!("[desktop] paired: {name} as {role:?}"),
            other => println!("[desktop] pairing: {other:?}"),
        }
    }
}

struct Desk {
    w: Box<dyn Write + Send>,
    rx: std::sync::mpsc::Receiver<ServerMsg>,
    next: u64,
}

impl Desk {
    fn new(srv: &ServerHandle) -> Desk {
        let s = srv.connect_in_process(Role::Desktop).unwrap();
        let r = s.try_clone().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(r);
            while let Ok(Some(f)) = read_frame(&mut r, MAX_FRAME_LEN) {
                if let Frame::Json(j) = f {
                    if let Ok(m) = decode_server(&j) {
                        if tx.send(m).is_err() {
                            return;
                        }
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
                version: "dev-desktop".into(),
                capabilities: vec!["call".into(), "term".into()],
                build: None,
            }),
            None,
        );
        d
    }

    fn send(&mut self, m: &ClientMsg, id: Option<u64>) {
        let f = encode_msg(m, id).unwrap();
        let _ = self.w.write_all(&f);
    }

    fn request(&mut self, m: &ClientMsg) -> Result<serde_json::Value, String> {
        self.next += 1;
        let id = self.next;
        self.send(m, Some(id));
        loop {
            match self.rx.recv_timeout(Duration::from_secs(10)) {
                Ok(ServerMsg::Res(r)) if r.id == id => return r.outcome.into_result(),
                Ok(_) => {}
                Err(_) => return Err("no answer".into()),
            }
        }
    }
}

fn offer(ring: &DesktopRing, file: &Path) {
    let o = ring.pair_phone(Arc::new(Pairing)).expect("pair_phone");
    std::fs::write(file, &o.payload).unwrap();
    let qr = qrcode::QrCode::new(o.payload.as_bytes()).unwrap();
    let art = qr
        .render::<char>()
        .quiet_zone(true)
        .module_dimensions(2, 1)
        .dark_color('#')
        .light_color(' ')
        .build();
    println!("{art}");
    println!(
        "[desktop] pairing code (also in {}):\n{}",
        file.display(),
        o.payload
    );
}

/// The fake agent's Terminal View mode, in a Project with `.live` (`v`): a counter, `INT` on
/// SIGINT, `size R C` on WINCH, and every byte typed as `key <hex>` (no echo, no line
/// editing; Ctrl-C still interrupts).
const LIVE_BRANCH: &str = concat!(
    "if [ -f \"$PWD/.live\" ]; then\n",
    "  trap 'echo \"size $(stty size)\"' WINCH\n",
    "  trap 'echo INT' INT\n",
    "  echo \"live agent, size $(stty size)\"\n",
    "  stty -icanon -echo min 1\n",
    // The keys are read in the background (from fd 3: an asynchronous list's stdin is
    // /dev/null), so the traps run between the counter's short sleeps.
    "  exec 3<&0\n",
    "  ( while :; do\n",
    "    b=$(dd bs=1 count=1 <&3 2>/dev/null | od -An -tx1 | tr -d ' ')\n",
    "    [ -n \"$b\" ] && echo \"key $b\"\n",
    // A digit answers the prompt `y` showed (`.quiet`): cleared, `.answered` for the harness.
    "    case \"$b\" in 3[1-9]) if [ -f \"$PWD/.quiet\" ]; then\n",
    "      printf '\\033[2J\\033[H'; echo \"answered $b\"; rm -f \"$PWD/.quiet\"\n",
    "      : > \"$PWD/.answered\"; fi ;; esac\n",
    "  done ) &\n",
    // `y` writes the fixture's path to `.show` (and `.osc` for Codex's OSC 9): the counter
    // stops while the prompt is shown (`.quiet`).
    "  n=0; while :; do\n",
    "    if [ -f \"$PWD/.show\" ]; then\n",
    "      f=$(cat \"$PWD/.show\"); rm -f \"$PWD/.show\"; : > \"$PWD/.quiet\"\n",
    "      printf '\\033[2J\\033[H'; cat \"$f\"\n",
    "      if [ -f \"$PWD/.osc\" ]; then rm -f \"$PWD/.osc\"; printf '\\033]9;Approval requested\\007'; fi\n",
    "    fi\n",
    "    [ -f \"$PWD/.quiet\" ] || { n=$((n+1)); echo \"tick $n\"; }\n",
    "    sleep 0.2\n",
    "  done\n",
    "fi\n",
);

/// The fake agent's reply mode, in a Project with `.reply` (`R`; the file holds the composer
/// fixture's path): it draws the composer with bracketed paste on (again after every WINCH,
/// whose size goes to `sizes.log`, and whenever the harness creates `.redraw`, after it put
/// another fixture's path in `.reply`), and appends every byte it reads to `input.bin`, raw.
/// A new agent process (a Daemon restart relaunches it) starts with an empty composer: the
/// `.reply-idle` fixture again, and `.restarted` tells the harness.
const REPLY_BRANCH: &str = concat!(
    "if [ -f \"$PWD/.reply\" ]; then\n",
    "  [ -f \"$PWD/.reply-idle\" ] && cp \"$PWD/.reply-idle\" \"$PWD/.reply\" && : > \"$PWD/.restarted\"\n",
    "  draw() { printf '\\033[2J\\033[H'; cat \"$(cat \"$PWD/.reply\")\"; printf '\\033[?2004h'; }\n",
    "  trap 'stty size >> \"$PWD/sizes.log\"; draw' WINCH\n",
    "  exec 3<&0\n",
    "  stty raw -echo\n",
    "  cat <&3 >> \"$PWD/input.bin\" &\n",
    "  tools &\n",
    "  draw\n",
    "  while :; do\n",
    "    sleep 0.1\n",
    "    if [ -f \"$PWD/.redraw\" ]; then rm -f \"$PWD/.redraw\"; draw; fi\n",
    "  done\n",
    "fi\n",
);

/// A fake `claude` and `codex` first in `PATH`: each writes its `OTTIRI_TERMINAL_ID`
/// (`<uuid>.<run>`) to `.tid.<uuid>` in its working directory, so the harness can report for
/// its run.
fn fake_agent(dir: &Path) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.join("argv.log");
    for name in ["claude", "codex"] {
        let p = bin.join(name);
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\ntrap '' HUP\n[ -n \"$OTTIRI_TERMINAL_ID\" ] && echo \"$OTTIRI_TERMINAL_ID\" > \"$PWD/.tid.${{OTTIRI_TERMINAL_ID%.*}}\"\n{{ printf '%s {name}' \"$PWD\"; for a in \"$@\"; do printf ' [%s]' \"$a\"; done; echo; }} | tr '\\n' ' ' >> '{}'; echo >> '{}'\ntools() {{\n{tools}}}\n{live}{reply}echo \"fake {name} $*\"\ntools\n",
                log.display(),
                log.display(),
                live = LIVE_BRANCH,
                reply = REPLY_BRANCH,
                tools = TOOL_LOOP,
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    std::env::set_var("PATH", path);
}

/// The fake agent's last part (instead of a plain `sleep`): it waits, and runs an agent
/// surface command the harness puts in `.tool.<uuid>` (`Q`, `M`) inside this Terminal, so
/// the Daemon sees a caller in its own Terminal; the output and `exit <code>` go to
/// `.tool.<uuid>.out` (renamed into place once complete).
const TOOL_LOOP: &str = concat!(
    "f=\"$PWD/.tool.${OTTIRI_TERMINAL_ID%.*}\"\n",
    "while :; do\n",
    "  if [ -n \"$OTTIRI_TERMINAL_ID\" ] && [ -f \"$f\" ]; then\n",
    "    mv \"$f\" \"$f.run\"; sh \"$f.run\" > \"$f.tmp\" 2>&1; echo \"exit $?\" >> \"$f.tmp\"\n",
    "    mv \"$f.tmp\" \"$f.out\"\n",
    "  fi\n",
    "  sleep 0.2\n",
    "done\n",
);

/// `s` quoted for `sh` (single quotes).
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Words of a harness command line: spaces split, `"…"` keeps them.
fn words(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut any) = (vec![], String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => {
                q = !q;
                any = true;
            }
            c if c.is_whitespace() && !q => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// A tool call of a fake agent: the tool's name and its arguments.
type ToolCall = (&'static str, serde_json::Value);

/// What `Q` asks: the Host and Terminal as typed, and the call, with `target(j)` the full id
/// of Terminal `j` (counted from 1).
fn q_call(
    rest: &str,
    target: impl Fn(usize) -> Option<String>,
) -> Result<(Option<String>, Option<usize>, ToolCall), String> {
    const USAGE: &str = "Q [h] [i] control|link <j|\"hint\"> [answer] [reason…]";
    let w = words(rest);
    let mut k = 0;
    let mut nums = vec![];
    while k < w.len() && k < 2 && w[k].parse::<usize>().is_ok() {
        nums.push(w[k].clone());
        k += 1;
    }
    let (h, i) = match nums.as_slice() {
        [] => (None, None),
        [i] => (None, Some(i.parse::<usize>().unwrap())),
        [h, i] => (Some(h.clone()), Some(i.parse::<usize>().unwrap())),
        _ => unreachable!(),
    };
    let mut args = match w.get(k).map(String::as_str) {
        Some("control") => {
            k += 1;
            json!({"right": "control"})
        }
        Some("link") => {
            let spec = w.get(k + 1).ok_or(USAGE)?;
            // A number is a Terminal of this Host; anything else (quoted) is a hint.
            let quoted = rest.contains(&format!("\"{spec}\""));
            let mut args = match spec.parse::<usize>() {
                Ok(j) if !quoted => {
                    json!({"right": "link", "target": target(j).ok_or("no such Terminal")?})
                }
                _ => json!({"right": "link", "targetHint": spec}),
            };
            k += 2;
            if w.get(k).map(String::as_str) == Some("answer") {
                args["answerPrompts"] = true.into();
                k += 1;
            }
            args
        }
        _ => return Err(USAGE.into()),
    };
    let reason = w[k.min(w.len())..].join(" ");
    if !reason.is_empty() {
        args["reason"] = reason.into();
    }
    Ok((h, i, ("ottiri_request", args)))
}

/// What `M` sends: `[h] <i> <j> <text>` as (Host, i, the call).
fn m_call(
    rest: &str,
    target: impl Fn(usize) -> Option<String>,
) -> Result<(Option<String>, usize, ToolCall), String> {
    const USAGE: &str = "M [h] <i> <j> <text>";
    let w: Vec<&str> = rest.split_whitespace().collect();
    let nums = w
        .iter()
        .take(3)
        .take_while(|x| x.parse::<usize>().is_ok())
        .count();
    let (h, i, j, text_at) = match nums {
        3 if w.len() > 3 => (Some(w[0].to_string()), w[1], w[2], 3),
        2 | 3 => (None, w[0], w[1], 2),
        _ => return Err(USAGE.into()),
    };
    let text = w[text_at..].join(" ").replace("\\n", "\n");
    if text.is_empty() {
        return Err(USAGE.into());
    }
    let j: usize = j.parse().map_err(|_| USAGE)?;
    let id = target(j).ok_or("no such Terminal")?;
    Ok((
        h,
        i.parse().map_err(|_| USAGE)?,
        ("ottiri_send", json!({"target": id, "text": text})),
    ))
}

/// `--tool <socket> <tool> <json>`: one tool call with this Terminal's identity. Prints the
/// answer; the exit code is 0, 1 for a refusal and 2 for a bad call.
fn tool_main(args: &[String]) -> i32 {
    use ottiri_host::agent_client::{call, call_timeout, claim_from_env};
    let op = match args {
        [_, tool, json] => serde_json::from_str(json)
            .map_err(|e| e.to_string())
            .and_then(|a| ottiri_host::mcp::tool_op(tool, &a).ok_or("no such tool")?),
        _ => Err("usage: --tool <socket> <tool> <json>".into()),
    };
    let (op, claim) = match (op, claim_from_env(&|k| std::env::var_os(k))) {
        (Ok(op), Ok(claim)) => (op, claim),
        (Err(e), _) | (_, Err(e)) => {
            println!("{e}");
            return 2;
        }
    };
    match call(Path::new(&args[0]), claim.as_ref(), &op, call_timeout(&op)) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            println!("{e:?}");
            1
        }
    }
}

const PROJECTS: [&str; 3] = ["web", "api", "docs"];

struct Term {
    id: uuid::Uuid,
    agent: &'static str,
    cwd: PathBuf,
    sid: String,
    status: Option<AgentStatus>,
    /// Tool calls so far (their ids are `call-<n>`).
    calls: usize,
    /// A live Terminal (`v`): the Desktop attached to it.
    viewer: Option<Viewer>,
}

/// A Desktop connection attached to a live Terminal: prints the agent's `size`, `INT` and
/// `key` lines, and resizes or types as the Desktop.
struct Viewer {
    w: Box<dyn Write + Send>,
    id: uuid::Uuid,
}

impl Viewer {
    fn attach(srv: &ServerHandle, n: usize, id: uuid::Uuid) -> Option<Viewer> {
        let s = srv.connect_in_process(Role::Desktop).ok()?;
        let r = s.try_clone().ok()?;
        std::thread::spawn(move || {
            let mut r = std::io::BufReader::new(r);
            let mut line: Vec<u8> = vec![];
            while let Ok(Some(f)) = read_frame(&mut r, MAX_FRAME_LEN) {
                let Frame::Output { data, .. } = f else {
                    continue;
                };
                for b in data {
                    if b != b'\n' && b != b'\r' {
                        line.push(b);
                        continue;
                    }
                    let l = String::from_utf8_lossy(&line).trim().to_string();
                    line.clear();
                    // A `key` or `answered` line may follow a prompt's last row (no newline).
                    let tagged = ["key ", "answered "].iter().find_map(|tag| {
                        let i = l.rfind(tag)?;
                        let hex = &l[i + tag.len()..];
                        (hex.len() == 2 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                            .then(|| l[i..].to_string())
                    });
                    if let Some(t) = tagged {
                        println!("[host {n}] agent: {t}");
                    } else if l.starts_with("size ") || l.contains("INT") {
                        println!("[host {n}] agent: {l}");
                    }
                }
            }
        });
        let mut v = Viewer { w: Box::new(s), id };
        v.send(
            &ClientMsg::Hello(Hello {
                protocol: ProtocolRange { min: 1, max: 1 },
                version: "dev-desktop".into(),
                capabilities: vec!["call".into(), "term".into()],
                build: None,
            }),
            None,
        );
        v.send(&ClientMsg::TermAttach { terminal: id }, Some(1));
        Some(v)
    }

    fn send(&mut self, m: &ClientMsg, id: Option<u64>) {
        let f = encode_msg(m, id).unwrap();
        let _ = self.w.write_all(&f);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let terminal = self.id;
        self.send(
            &ClientMsg::TermResize {
                terminal,
                cols,
                rows,
            },
            None,
        );
    }

    fn type_text(&mut self, data: &str) {
        let terminal = self.id;
        self.send(
            &ClientMsg::TermInput {
                handled_completion_id: None,
                terminal,
                data: data.into(),
                typed: None,
            },
            None,
        );
    }
}

/// Prints each agent start the fake agents log (`<cwd> <agent> [arg]…`), with its Host.
fn watch_launches(root: PathBuf) {
    std::thread::spawn(move || {
        let log = root.join("argv.log");
        let mut seen = 0usize;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let Ok(text) = std::fs::read_to_string(&log) else {
                continue;
            };
            for line in text.lines().skip(seen) {
                seen += 1;
                let Some(rest) = line.strip_prefix(&*root.to_string_lossy()) else {
                    continue;
                };
                // `/host<n>/projects/<project> <agent> [arg]…`
                let host = rest
                    .split('/')
                    .nth(1)
                    .unwrap_or("?")
                    .trim_start_matches("host");
                let mut words = rest.splitn(2, ' ');
                let cwd = words.next().unwrap_or("");
                let project = cwd.rsplit('/').next().unwrap_or("");
                let (agent, argv) = words
                    .next()
                    .unwrap_or("")
                    .split_once(' ')
                    .unwrap_or(("?", ""));
                println!(
                    "[host {host}] launched {agent} in {project} argv={}",
                    argv.trim()
                );
            }
        }
    });
}

/// Prints every Terminal Host `n` lists for the first time, with its title (as a Desktop's
/// new Tab would show it).
fn watch_list(n: usize, d: Desk) {
    std::thread::spawn(move || {
        let mut known = std::collections::HashSet::new();
        // Each listed Terminal's (skipPermissions, pid, exit code), to print what changes.
        let mut seen: std::collections::HashMap<uuid::Uuid, (bool, Option<u32>, Option<i32>)> =
            Default::default();
        while let Ok(m) = d.rx.recv() {
            if let ServerMsg::Terminals { list } = m {
                let now: std::collections::HashMap<_, _> = list
                    .iter()
                    .map(|t| {
                        let skip = t.spec.skip_permissions == Some(true);
                        (t.terminal, (skip, t.pid, t.exit_code))
                    })
                    .collect();
                for (id, (skip, pid, exit)) in &now {
                    match seen.get(id) {
                        Some((s, p, e)) if (s, p, e) != (skip, pid, exit) => println!(
                            "[host {n}] desk list: {id} skipPermissions={skip} pid={pid:?} exit={exit:?}"
                        ),
                        _ => {}
                    }
                }
                for id in seen.keys().filter(|id| !now.contains_key(id)) {
                    println!("[host {n}] desk list: {id} removed");
                }
                seen = now;
                for t in list {
                    if known.insert(t.terminal) {
                        let meta = |k: &str| {
                            t.meta
                                .get(k)
                                .and_then(|v| v.as_str())
                                .unwrap_or("-")
                                .to_string()
                        };
                        println!(
                            "[host {n}] desk lists {} title={:?} project={:?} agent={} skipPermissions={}",
                            t.terminal,
                            meta("title"),
                            meta("projectName"),
                            t.spec.agent.as_deref().unwrap_or("-"),
                            t.spec.skip_permissions == Some(true)
                        );
                    }
                }
            }
        }
    });
}

/// One Host: its Daemon's directory, the Daemon while it runs, its Terminals.
struct Host {
    n: usize,
    root: PathBuf,
    profile: ottiri_profile::ProfilePaths,
    srv: Option<Arc<ServerHandle>>,
    terms: Vec<Term>,
    /// `--no-session-stream`.
    no_stream: bool,
    /// `--hide-cap`.
    hide: Vec<String>,
    /// The ids of what each Terminal tells the user (`N`).
    told: std::collections::HashMap<uuid::Uuid, Vec<uuid::Uuid>>,
    /// `P`: the protocol range offered, if not the default.
    protocol: Option<ProtocolRange>,
    /// `K`: capabilities hidden on top of `hide`.
    hidden: Vec<String>,
    /// `Y`: the next `term.submit`'s answer is held.
    hold_submit: Arc<AtomicBool>,
    /// The connection of the person at the Desktop (`E`).
    person: Option<Desk>,
    /// Set while the Daemon stops: a held answer is let go.
    stopping: Arc<AtomicBool>,
}

impl Host {
    fn new(base: &Path, n: usize, url: &str, no_stream: bool, hide: Vec<String>) -> Host {
        let root = base.join(format!("host{n}"));
        std::fs::create_dir_all(&root).unwrap();
        let profile = profile(&root.join("p"), url);
        let mut h = Host {
            n,
            root,
            profile,
            srv: None,
            terms: vec![],
            no_stream,
            hide,
            told: Default::default(),
            protocol: None,
            hidden: vec![],
            hold_submit: Arc::new(AtomicBool::new(false)),
            person: None,
            stopping: Arc::new(AtomicBool::new(false)),
        };
        h.seed();
        h.start();
        h
    }

    fn start(&mut self) {
        if self.srv.is_some() {
            return;
        }
        let mut c = Config::new(self.profile.home.clone(), paths(&self.profile));
        // Agents launch with hooks, so they have `OTTIRI_TERMINAL_ID` and report Agent
        // Status; the harness sends their reports (`w`, `n`, `f`).
        c.event_exe = Some(PathBuf::from("/bin/true"));
        c.ring_backoff_unit = Duration::from_millis(200);
        // The fake agent's console echoes nothing of a paste, so the Daemon's reply settle check
        // ("no-echo-yet") would never pass: off, as the Daemon's own probes switch it.
        c.submit_settle = false;
        c.test_notices = std::env::args().any(|a| a == "--notices");
        if self.no_stream {
            c.hide_capabilities = vec!["session.stream".into()];
        }
        c.hide_capabilities.extend(self.hide.iter().cloned());
        c.hide_capabilities.extend(self.hidden.iter().cloned());
        self.stopping.store(false, Ordering::SeqCst);
        let (hold, stopping, n) = (self.hold_submit.clone(), self.stopping.clone(), self.n);
        c.test_hook = Some(TestHook(Arc::new(move |id, p| {
            if p == TestPoint::Submitted && hold.swap(false, Ordering::SeqCst) {
                println!("[host {n}] {id}: the reply is typed; its answer is held until `d`");
                let until = std::time::Instant::now() + Duration::from_secs(600);
                while !stopping.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            false
        })));
        if let Some(r) = self.protocol {
            c.protocol = r;
        }
        let srv = Arc::new(Server::start(c).expect("the daemon starts"));
        watch_attached(self.n, Arc::downgrade(&srv));
        self.srv = Some(srv);
        if let Some(d) = self.desk() {
            watch_list(self.n, d);
        }
    }

    fn project_dir(&self, project: &str) -> PathBuf {
        self.root.join("projects").join(project)
    }

    /// The history a new chat picks its Project from (see the module docs).
    fn seed(&self) {
        let day = 24 * 3600;
        for (project, ago) in [("web", 3 * day), ("api", 2 * day), ("docs", 5 * day)] {
            let cwd = self.project_dir(project);
            std::fs::create_dir_all(&cwd).unwrap();
            let t = Term {
                id: uuid::Uuid::new_v4(),
                agent: "claude",
                cwd: cwd.clone(),
                sid: uuid::Uuid::new_v4().to_string(),
                status: None,
                calls: 0,
                viewer: None,
            };
            self.append(
                &t,
                &serde_json::json!({"type": "user", "cwd": cwd,
                "message": {"role": "user", "content": format!("Earlier work in {project}.")}}),
            );
            touch(&self.session_file(&t), ago);
        }
        if self.n == 1 {
            let cwd = self.project_dir("api");
            let t = Term {
                id: uuid::Uuid::new_v4(),
                agent: "codex",
                cwd: cwd.clone(),
                sid: uuid::Uuid::new_v4().to_string(),
                status: None,
                calls: 0,
                viewer: None,
            };
            self.append(
                &t,
                &serde_json::json!({"timestamp": now_iso(), "type": "session_meta",
                "payload": {"id": t.sid, "cwd": cwd}}),
            );
            touch(&self.session_file(&t), day);
        }
    }

    /// `S`: `n` past sessions in `project`, alternating Claude Code and Codex, "past 1" the
    /// newest (see the module docs).
    fn seed_past(&self, n: usize, project: &str) {
        let cwd = self.project_dir(project);
        std::fs::create_dir_all(&cwd).unwrap();
        for k in 1..=n {
            let agent = if k % 2 == 1 { "claude" } else { "codex" };
            let t = Term {
                id: uuid::Uuid::new_v4(),
                agent,
                cwd: cwd.clone(),
                sid: uuid::Uuid::new_v4().to_string(),
                status: None,
                calls: 0,
                viewer: None,
            };
            let title = format!("past {k}");
            if agent == "codex" {
                self.append(
                    &t,
                    &serde_json::json!({"timestamp": now_iso(), "type": "session_meta",
                    "payload": {"id": t.sid, "cwd": cwd, "git": {"branch": "main"}}}),
                );
            } else {
                self.append(
                    &t,
                    &serde_json::json!({"type": "user", "cwd": cwd, "gitBranch": "main",
                    "message": {"role": "user", "content": title}}),
                );
            }
            if agent == "codex" {
                self.say(&t, true, &title);
            }
            self.say(&t, false, &format!("Done with {title}."));
            touch(&self.session_file(&t), 60 * k as u64);
        }
        println!(
            "[host {}] wrote {n} past sessions in {project} (past 1 newest, past {n} oldest)",
            self.n
        );
    }

    /// `H`: forgets `project`'s Claude Code and Codex history on this Host.
    fn forget_project(&self, project: &str) {
        let cwd = self.project_dir(project);
        let enc: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let _ = std::fs::remove_dir_all(self.profile.home.join(".claude/projects").join(enc));
        let mut removed = 0;
        let mut stack = vec![self.profile.home.join(".codex/sessions")];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let first = std::fs::read_to_string(&p).unwrap_or_default();
                let first = first.lines().next().unwrap_or("");
                let v: serde_json::Value = serde_json::from_str(first).unwrap_or_default();
                if v["payload"]["cwd"].as_str() == Some(&*cwd.to_string_lossy()) {
                    let _ = std::fs::remove_file(&p);
                    removed += 1;
                }
            }
        }
        println!(
            "[host {}] forgot the history of {project} (Claude Code, and {removed} Codex rollouts)",
            self.n
        );
    }

    fn desk(&self) -> Option<Desk> {
        match &self.srv {
            Some(s) => Some(Desk::new(s)),
            None => {
                println!("[host {}] stopped", self.n);
                None
            }
        }
    }

    /// Makes this Host and a Desktop of its own a Computer of `approver`'s Ring.
    fn join(&self, url: &str, approver: &DesktopRing) -> OwnDesktop {
        let name = format!("Host {}", self.n);
        let mut cfg = DesktopRingConfig::new(self.profile.desktop_ring(), name);
        cfg.default_relay_url = url.into();
        cfg.hosted_relay_url = url.into();
        cfg.backoff_unit = Duration::from_millis(200);
        let ring = DesktopRing::open(cfg, Arc::new(Quiet));
        let manager = manager();
        ring.attach_manager(&manager)
            .expect("the Desktop's manager");
        let client = companion(self.srv.as_ref().expect("running"));
        ring.register_companion(&client).expect("register");
        let offer = ring.begin_join(&client).expect("begin_join");
        let code = offer.code.clone();
        std::thread::scope(|s| {
            let approval = s.spawn(|| approver.approve_device_code(&code).map(|_| ()));
            offer.wait().expect("the Host joins");
            approval.join().unwrap().expect("the Host is approved");
        });
        OwnDesktop {
            ring,
            _manager: manager,
        }
    }

    fn session_file(&self, t: &Term) -> PathBuf {
        if t.agent == "codex" {
            return self
                .profile
                .home
                .join(".codex/sessions/2026/10/10")
                .join(format!("rollout-2026-10-10T10-00-00-{}.jsonl", t.sid));
        }
        let enc: String = t
            .cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.profile
            .home
            .join(".claude/projects")
            .join(enc)
            .join(format!("{}.jsonl", t.sid))
    }

    fn append(&self, t: &Term, line: &serde_json::Value) {
        let f = self.session_file(t);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let mut o = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(f)
            .unwrap();
        writeln!(o, "{line}").unwrap();
    }

    /// Appends a message to `t`'s session file (Claude or Codex).
    fn say(&self, t: &Term, user: bool, text: &str) {
        let line = if t.agent == "codex" {
            let kind = if user {
                "user_message"
            } else {
                "agent_message"
            };
            serde_json::json!({"timestamp": now_iso(), "type": "event_msg",
                "payload": {"type": kind, "message": text}})
        } else {
            let ty = if user { "user" } else { "assistant" };
            serde_json::json!({"type": ty, "timestamp": now_iso(), "message": {"role": ty,
                "content": [{"type": "text", "text": text}]}})
        };
        self.append(t, &line);
    }

    /// A tool call in `t`'s session: `Bash` with a command, any other tool with a path.
    fn tool_use(&self, t: &mut Term, tool: &str, arg: &str) {
        t.calls += 1;
        let call = format!("call-{}", t.calls);
        let line = if t.agent == "codex" {
            let args = serde_json::json!({"command": ["bash", "-lc", arg]}).to_string();
            serde_json::json!({"timestamp": now_iso(), "type": "response_item",
                "payload": {"type": "function_call", "name": "shell", "arguments": args,
                    "call_id": call}})
        } else {
            let input = if tool == "Bash" {
                serde_json::json!({"command": arg})
            } else {
                serde_json::json!({"file_path": arg})
            };
            serde_json::json!({"type": "assistant", "timestamp": now_iso(),
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": call, "name": tool, "input": input}]}})
        };
        self.append(t, &line);
    }

    /// The result of `t`'s newest tool call.
    fn tool_result(&self, t: &Term, error: bool, text: &str) {
        let call = format!("call-{}", t.calls);
        let line = if t.agent == "codex" {
            let out = serde_json::json!({"output": text,
                "metadata": {"exit_code": if error { 1 } else { 0 }}})
            .to_string();
            serde_json::json!({"timestamp": now_iso(), "type": "response_item",
                "payload": {"type": "function_call_output", "call_id": call, "output": out}})
        } else {
            serde_json::json!({"type": "user", "timestamp": now_iso(),
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": call, "content": text,
                     "is_error": error}]}})
        };
        self.append(t, &line);
    }

    fn open(&mut self, agent: &'static str) {
        let Some(mut d) = self.desk() else { return };
        let k = self.terms.len();
        let project = PROJECTS[k % PROJECTS.len()];
        let cwd = self.root.join("projects").join(project);
        std::fs::create_dir_all(&cwd).unwrap();
        let t = Term {
            id: uuid::Uuid::new_v4(),
            agent,
            cwd,
            sid: uuid::Uuid::new_v4().to_string(),
            status: None,
            calls: 0,
            viewer: None,
        };
        self.say(&t, true, &format!("Look at {project}."));
        self.say(&t, false, &format!("Looking at {project} now."));
        let mut meta = serde_json::Map::new();
        meta.insert("title".into(), format!("agent {}", k + 1).into());
        meta.insert("projectName".into(), project.into());
        match d.request(&ClientMsg::TermOpen {
            spec: OpenSpec {
                terminal: t.id,
                launch: LaunchSpec {
                    agent: Some(agent.into()),
                    shell_mode: Some("claude".into()),
                    cwd: t.cwd.to_string_lossy().into_owned(),
                    session_id: Some(t.sid.clone()),
                    ..Default::default()
                },
                cols: 80,
                rows: 24,
                meta,
                first_message: None,
                adopt_existing: false,
            },
        }) {
            Ok(_) => {
                println!(
                    "[host {}] opened {agent} terminal {} ({project})",
                    self.n, t.id
                );
                self.terms.push(t);
            }
            Err(e) => println!("[host {}] term.open failed: {e}", self.n),
        }
    }

    /// A live agent Terminal (`v`, `vc`), with the Desktop attached to it.
    fn open_live(&mut self, agent: &'static str) {
        let Some(mut d) = self.desk() else { return };
        let k = self.terms.len();
        let cwd = self.root.join("projects").join(format!("live-{}", k + 1));
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join(".live"), "").unwrap();
        let id = uuid::Uuid::new_v4();
        let mut meta = serde_json::Map::new();
        meta.insert("title".into(), format!("live {}", k + 1).into());
        meta.insert("projectName".into(), "live".into());
        let r = d.request(&ClientMsg::TermOpen {
            spec: OpenSpec {
                terminal: id,
                launch: LaunchSpec {
                    agent: Some(agent.into()),
                    shell_mode: Some("claude".into()),
                    cwd: cwd.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                cols: 80,
                rows: 24,
                meta,
                ..Default::default()
            },
        });
        if let Err(e) = r {
            println!("[host {}] term.open failed: {e}", self.n);
            return;
        }
        let viewer = self
            .srv
            .as_ref()
            .and_then(|s| Viewer::attach(s, self.n, id));
        println!("[host {}] opened live {agent} terminal {id}", self.n);
        self.terms.push(Term {
            id,
            agent,
            cwd,
            sid: String::new(),
            status: None,
            calls: 0,
            viewer,
        });
    }

    /// A reply-ready Claude Terminal (`R`), with the Desktop attached at 100×30.
    fn open_reply(&mut self) {
        let Some(mut d) = self.desk() else { return };
        let Some(fixture) = prompt_fixtures().map(|f| f.join("claude-composer-idle.raw")) else {
            return;
        };
        let k = self.terms.len();
        let cwd = self.root.join("projects").join(format!("reply-{}", k + 1));
        // A closed reply Terminal leaves its directory (`input.bin`, `sizes.log`) behind, and
        // the next `R` reuses the name: the new watcher would replay the old input.
        let _ = std::fs::remove_dir_all(&cwd);
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join(".reply"), fixture.to_string_lossy().as_bytes()).unwrap();
        std::fs::write(
            cwd.join(".reply-idle"),
            fixture.to_string_lossy().as_bytes(),
        )
        .unwrap();
        let t = Term {
            id: uuid::Uuid::new_v4(),
            agent: "claude",
            cwd,
            sid: uuid::Uuid::new_v4().to_string(),
            status: None,
            calls: 0,
            viewer: None,
        };
        self.say(&t, true, "Can you look at the failing test?");
        self.say(&t, false, "Sure. Reply when you want me to go on.");
        let mut meta = serde_json::Map::new();
        meta.insert("title".into(), format!("reply {}", k + 1).into());
        meta.insert("projectName".into(), "reply".into());
        let r = d.request(&ClientMsg::TermOpen {
            spec: OpenSpec {
                terminal: t.id,
                launch: LaunchSpec {
                    agent: Some("claude".into()),
                    shell_mode: Some("claude".into()),
                    cwd: t.cwd.to_string_lossy().into_owned(),
                    session_id: Some(t.sid.clone()),
                    ..Default::default()
                },
                // The fixture's size.
                cols: 100,
                rows: 30,
                meta,
                first_message: None,
                adopt_existing: false,
            },
        });
        if let Err(e) = r {
            println!("[host {}] term.open failed: {e}", self.n);
            return;
        }
        let mut viewer = self
            .srv
            .as_ref()
            .and_then(|s| Viewer::attach(s, self.n, t.id));
        if let Some(v) = viewer.as_mut() {
            v.resize(100, 30);
        }
        // The Daemon's drop directory (`save_dropped_file`): a photo's path points there.
        let drops = paths(&self.profile).tmp.join("ottiri-clipboard");
        watch_reply(self.n, &t, self.session_file(&t), drops, fixture);
        println!(
            "[host {}] opened reply-ready claude terminal {} (terminal {})",
            self.n,
            t.id,
            k + 1
        );
        self.terms.push(Term { viewer, ..t });
    }

    /// The Desktop attached to the newest live Terminal.
    fn viewer(&mut self) -> Option<&mut Viewer> {
        self.terms.iter_mut().rev().find_map(|t| t.viewer.as_mut())
    }

    /// `y`: Permission Prompt `kind` (`claude`, `codex` or `unknown`) on the newest live
    /// Terminal of its agent (see the module docs).
    fn show_prompt(&mut self, kind: &str) {
        let (agent, fixture) = match kind {
            "claude" => ("claude", "claude-bash-100x30"),
            "codex" => ("codex", "codex-exec-100x30"),
            "unknown" => ("claude", "unknown-elicitation"),
            "long" => ("claude", "long"),
            _ => {
                println!("[harness] y [h] <claude|codex|unknown|long>");
                return;
            }
        };
        let Some(i) = self
            .terms
            .iter()
            .rposition(|t| t.viewer.is_some() && t.agent == agent)
        else {
            let open = if agent == "codex" { "vc" } else { "v" };
            println!("[harness] no live {agent} Terminal ({open} first)");
            return;
        };
        let t = &mut self.terms[i];
        let raw = if kind == "long" {
            // Nine options with labels near the 100-character cap (the card must keep every
            // one reachable), in the Claude dialog's shape.
            let p = t.cwd.join("long-prompt.raw");
            std::fs::write(&p, long_prompt()).unwrap();
            p
        } else {
            let Some(dir) = prompt_fixtures() else {
                return;
            };
            dir.join(format!("{fixture}.raw"))
        };
        // The fixtures' size; the Desktop's resize applies at once.
        if let Some(v) = t.viewer.as_mut() {
            v.resize(100, 30);
        }
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_file(t.cwd.join(".answered"));
        if agent == "codex" {
            std::fs::write(t.cwd.join(".osc"), "").unwrap();
        }
        std::fs::write(t.cwd.join(".show"), raw.to_string_lossy().as_bytes()).unwrap();
        println!(
            "[host {}] terminal {} shows the {kind} prompt ({fixture})",
            self.n,
            i + 1
        );
        if agent == "claude" {
            // The fake prints it within 200 ms; the hook reports after the dialog is drawn.
            std::thread::sleep(Duration::from_millis(400));
            self.report(i, AgentStatus::NeedsYou);
        }
        if let Some(srv) = &self.srv {
            watch_answer(
                self.n,
                Arc::downgrade(srv),
                self.terms[i].id,
                self.terms[i].cwd.clone(),
                agent,
            );
        }
    }

    fn close(&mut self) {
        let Some(mut d) = self.desk() else { return };
        if let Some(t) = self.terms.pop() {
            let r = d.request(&ClientMsg::TermClose { terminal: t.id });
            println!("[host {}] closed {}: {r:?}", self.n, t.id);
        }
    }

    /// Ends Terminal `i`'s agent process (`kill <pid>`, the pid from the Daemon's list): the
    /// Terminal stays listed as ended.
    fn kill(&mut self, i: usize) {
        let Some(d) = self.desk() else { return };
        let Some(id) = self.terms.get(i).map(|t| t.id) else {
            println!("[host {}] no terminal {}", self.n, i + 1);
            return;
        };
        // A new connection gets the current list first.
        let pid = loop {
            match d.rx.recv_timeout(Duration::from_secs(5)) {
                Ok(ServerMsg::Terminals { list }) => {
                    break list.iter().find(|t| t.terminal == id).and_then(|t| t.pid)
                }
                Ok(_) => {}
                Err(_) => break None,
            }
        };
        match pid {
            Some(pid) => {
                let r = std::process::Command::new("kill")
                    .arg(pid.to_string())
                    .status();
                println!(
                    "[host {}] killed terminal {} ({id}) pid {pid}: {r:?}",
                    self.n,
                    i + 1
                );
            }
            None => println!("[host {}] terminal {} has no process", self.n, i + 1),
        }
    }

    /// The run of `t`'s current process, from the id its fake agent wrote.
    fn run_of(t: &Term) -> Option<u64> {
        let v = std::fs::read_to_string(t.cwd.join(format!(".tid.{}", t.id))).ok()?;
        v.trim().rsplit_once('.')?.1.parse().ok()
    }

    /// Calls a tool inside Terminal `i` (its fake agent's `TOOL_LOOP`) and prints the answer
    /// once it is there (at most 20 s).
    fn tool(&self, i: usize, (tool, args): ToolCall) {
        let Some(t) = self.terms.get(i) else {
            println!("[host {}] no terminal {}", self.n, i + 1);
            return;
        };
        let exe = std::env::current_exe().expect("this binary");
        let line = format!(
            "exec {} --tool {} {tool} {}\n",
            sh_quote(&exe.to_string_lossy()),
            sh_quote(&paths(&self.profile).socket.to_string_lossy()),
            sh_quote(&args.to_string()),
        );
        let f = t.cwd.join(format!(".tool.{}", t.id));
        let out = t.cwd.join(format!(".tool.{}.out", t.id));
        let _ = std::fs::remove_file(&out);
        let tmp = t.cwd.join(format!(".tool.{}.new", t.id));
        std::fs::write(&tmp, line).unwrap();
        std::fs::rename(&tmp, &f).unwrap();
        let n = self.n;
        std::thread::spawn(move || {
            for _ in 0..100 {
                if let Ok(s) = std::fs::read_to_string(&out) {
                    let _ = std::fs::remove_file(&out);
                    println!("[host {n}] {tool}: {}", s.trim().replace('\n', " | "));
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            println!("[host {n}] {tool}: no answer (is the Terminal's agent running?)");
        });
    }

    fn report(&mut self, i: usize, status: AgentStatus) {
        let Some(mut d) = self.desk() else { return };
        let Some(t) = self.terms.get_mut(i) else {
            println!("[host {}] no terminal {}", self.n, i + 1);
            return;
        };
        let Some(run) = Host::run_of(t) else {
            println!("[host {}] terminal {} has no run yet", self.n, i + 1);
            return;
        };
        let r = d.request(&ClientMsg::TermEvent {
            terminal: t.id,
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
        });
        t.status = Some(status);
        println!(
            "[host {}] terminal {} ({}) {status:?}: {r:?}",
            self.n,
            i + 1,
            t.id
        );
    }

    /// `N` and `NS`: Terminal `i` tells the user `json`, or the user saw its notice `k`.
    fn notices(&mut self, i: usize, rest: &str, seen: bool) -> Result<(), String> {
        let id = self.terms.get(i).ok_or("no such Terminal")?.id;
        let mut desk = self.desk().ok_or("the Host is stopped")?;
        if seen {
            let (k, done) = rest.split_once(' ').unwrap_or((rest, ""));
            let told = self.told.get(&id);
            let at = k.parse::<usize>().ok().and_then(|k| k.checked_sub(1));
            let notice = at.and_then(|k| told?.get(k).copied());
            desk.request(&ClientMsg::NoticeSeen {
                terminal: id,
                notice: notice.ok_or("no such notice")?,
                done: done == "done",
            })?;
            return Ok(());
        }
        let mut params: serde_json::Value =
            serde_json::from_str(rest).map_err(|e| e.to_string())?;
        let now = std::time::SystemTime::now();
        let now = now.duration_since(std::time::UNIX_EPOCH).unwrap();
        let mut ids = vec![];
        let list = params.get_mut("notices").and_then(|it| it.as_array_mut());
        for notice in list.into_iter().flatten() {
            ids.push(uuid::Uuid::new_v4());
            notice["id"] = json!(ids.last());
            notice["at"] = json!(now.as_millis() as u64);
        }
        params["terminal"] = json!(id);
        let method = "test_notices".into();
        desk.request(&ClientMsg::Call { method, params })?;
        self.told.insert(id, ids);
        Ok(())
    }

    /// `E`: a person looks at Terminal `i` at the Desktop for `secs`.
    fn person(&mut self, i: usize, secs: u64) -> Result<(), String> {
        let id = self.terms.get(i).ok_or("no such Terminal")?.id;
        // The Host forgets them with the connection.
        self.person = None;
        let mut desk = self.desk().ok_or("the Host is stopped")?;
        desk.request(&ClientMsg::TermAttended {
            terminals: vec![id],
            ttl_ms: secs * 1000,
            attendant: uuid::Uuid::new_v4(),
        })?;
        self.person = (secs > 0).then_some(desk);
        Ok(())
    }

    /// `P` and `K`: stop, wait past the second presence `since` resolves to, start.
    fn restart(&mut self) {
        self.stop();
        std::thread::sleep(Duration::from_millis(1100));
        self.start();
        let range = self.protocol.unwrap_or(ottiri_protocol::PROTOCOL);
        println!(
            "[host {}] daemon started again: protocol {}..{}, hidden {:?}",
            self.n, range.min, range.max, self.hidden
        );
    }

    fn stop(&mut self) {
        let Some(mut s) = self.srv.take() else {
            return;
        };
        self.stopping.store(true, Ordering::SeqCst);
        for t in &mut self.terms {
            t.viewer = None;
        }
        // The watcher holds it only for a moment.
        loop {
            match Arc::try_unwrap(s) {
                Ok(h) => {
                    h.shutdown();
                    break;
                }
                Err(again) => {
                    s = again;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        println!("[host {}] daemon stopped (said goodbye: quit)", self.n);
    }
}

/// Sets `f`'s modification time to `ago_secs` seconds ago.
fn touch(f: &Path, ago_secs: u64) {
    if let Ok(o) = std::fs::File::options().write(true).open(f) {
        let _ = o.set_modified(std::time::SystemTime::now() - Duration::from_secs(ago_secs));
    }
}

/// Now as RFC 3339 (UTC), as the agents write their timestamps.
fn now_iso() -> String {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = s.as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        s.subsec_millis()
    )
}

// ---- The fake Push Gateway (--push) -----------------------------------------------------

/// What the fake gateway recorded, and where it delivers.
struct PushGateway {
    pushes: std::sync::Mutex<Vec<serde_json::Value>>,
    /// The platform of each registration: push blob `opb1.dev.<n>` is the n-th.
    phones: std::sync::Mutex<Vec<String>>,
    adb: Option<String>,
    apns_dir: Option<PathBuf>,
}

impl PushGateway {
    /// Delivers recorded push `k` (1-based) to the emulator's debug receiver, or writes it
    /// for the iOS simulator.
    fn deliver(&self, k: usize) {
        if self.adb.is_none() && self.apns_dir.is_none() {
            println!("[push] no --adb or --apns-dir: not delivered");
            return;
        }
        let push = self.pushes.lock().unwrap().get(k.wrapping_sub(1)).cloned();
        let Some((push, sealed)) =
            push.and_then(|p| Some((p.clone(), p["sealedPayload"].as_str()?.to_string())))
        else {
            println!("[push] no push #{k}");
            return;
        };
        let ios = push["blob"]
            .as_str()
            .and_then(|b| b.strip_prefix("opb1.dev.")?.parse::<usize>().ok())
            .and_then(|n| self.phones.lock().unwrap().get(n.wrapping_sub(1)).cloned())
            .is_some_and(|p| p == "ios");
        // With both given, each phone gets its own pushes.
        let adb = self
            .adb
            .as_ref()
            .filter(|_| !ios || self.apns_dir.is_none());
        let Some(serial) = adb else {
            let Some(dir) = &self.apns_dir else {
                println!("[push] push #{k}: no --apns-dir: not delivered");
                return;
            };
            let file = dir.join(format!("push-{k}.apns"));
            let body = serde_json::json!({
                "Simulator Target Bundle": "com.ottiri.app",
                "aps": {"alert": {"title": "Ottiri", "body": "Agent update"}, "mutable-content": 1},
                "p": sealed,
            });
            match std::fs::write(&file, body.to_string()) {
                Ok(()) => println!("[push] push #{k} written to {}", file.display()),
                Err(e) => println!("[push] push #{k}: {}: {e}", file.display()),
            }
            return;
        };
        let out = std::process::Command::new("adb")
            .args([
                "-s",
                serial,
                "shell",
                "am",
                "broadcast",
                "-n",
                "com.ottiri.app/com.ottiri.app.push.DebugPushReceiver",
                "-a",
                "com.ottiri.app.push.DEBUG_DELIVER",
                "--es",
                "p",
                &sealed,
            ])
            .output();
        match out {
            Ok(o) if o.status.success() => println!("[push] push #{k} delivered to {serial}"),
            Ok(o) => println!(
                "[push] push #{k}: adb failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => println!("[push] push #{k}: adb: {e}"),
        }
    }

    fn serve(self: &Arc<Self>, tcp: TcpStream) {
        let mut r = std::io::BufReader::new(match tcp.try_clone() {
            Ok(t) => t,
            Err(_) => return,
        });
        let mut line = String::new();
        if r.read_line(&mut line).is_err() {
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
        let mut len = 0usize;
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; len.min(1 << 20)];
        if r.read_exact(&mut body).is_err() {
            return;
        }
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let (status, answer) = match path.as_str() {
            // ADR-0010: the signed registration. This fake checks nothing: it reads the
            // request and answers as a gateway that grants every phone Push.
            "/v2/register" => {
                let req: serde_json::Value = v["request"]
                    .as_str()
                    .and_then(|r| ottiri_protocol::ring::b64::decode(r).ok())
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default();
                let n = {
                    let mut phones = self.phones.lock().unwrap();
                    phones.push(req["platform"].as_str().unwrap_or("?").to_string());
                    phones.len()
                };
                let token = req["deviceToken"].as_str();
                let proof = req["proof"]["type"].as_str().unwrap_or("?");
                println!(
                    "[push] /v2/register platform={} deviceToken={}… proof={} rosters={}",
                    req["platform"].as_str().unwrap_or("?"),
                    token.unwrap_or("").chars().take(12).collect::<String>(),
                    proof,
                    v["rosters"].as_array().map(Vec::len).unwrap_or(0)
                );
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let exp = now + 30 * 86400;
                if proof == "hosted" {
                    // A renewal of the Ring's pass: this fake issues none.
                    (
                        "403 Forbidden",
                        r#"{"error":{"code":"ring_not_credited","message":"ring_not_credited"}}"#
                            .to_string(),
                    )
                } else {
                    let mut a = serde_json::json!({
                        "ref": format!("grant:phone:{}", v["signKey"].as_str().unwrap_or("")),
                        "tier": "push", "entitledUntil": exp, "hosted": null});
                    if token.is_some() {
                        a["pushBlob"] = format!("opb1.dev.{n}").into();
                        a["pushBlobExpiresAt"] = exp.into();
                    }
                    ("200 OK", a.to_string())
                }
            }
            "/v1/push" => {
                let k = {
                    let mut p = self.pushes.lock().unwrap();
                    p.push(v.clone());
                    p.len()
                };
                println!(
                    "[push] push #{k} blob={} collapseId={} sealed={} chars",
                    v["blob"].as_str().unwrap_or("?"),
                    v["collapseId"].as_str().unwrap_or("?"),
                    v["sealedPayload"].as_str().map(str::len).unwrap_or(0)
                );
                let me = self.clone();
                std::thread::spawn(move || me.deliver(k));
                ("200 OK", r#"{"delivered":true}"#.to_string())
            }
            _ => (
                "404 Not Found",
                r#"{"error":{"code":"not_found","message":"not_found"}}"#.to_string(),
            ),
        };
        let mut w = tcp;
        let _ = write!(
            w,
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
    }
}

/// Whether `--adb` accepts this serial: an emulator of this machine or one tunnelled to it,
/// never a physical phone (`192.0.2.7:5555`, `adb-…`).
fn is_emulator(serial: &str) -> bool {
    ["emulator-", "127.0.0.1:"]
        .iter()
        .filter_map(|prefix| serial.strip_prefix(prefix))
        .any(|port| port.parse::<u16>().is_ok_and(|port| port >= 1024))
}

/// Starts the fake gateway on `127.0.0.1:port` (0: an ephemeral port); its address.
fn start_push_gateway(
    port: u16,
    adb: Option<String>,
    apns_dir: Option<PathBuf>,
) -> (Arc<PushGateway>, std::net::SocketAddr) {
    if let Some(s) = &adb {
        assert!(
            is_emulator(s),
            "--adb takes only emulators (emulator-<port> or 127.0.0.1:<port>), not {s}"
        );
    }
    let gw = Arc::new(PushGateway {
        pushes: Default::default(),
        phones: Default::default(),
        adb,
        apns_dir,
    });
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("--push-port is free");
    let addr = listener.local_addr().expect("an address");
    let g = gw.clone();
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let g = g.clone();
            std::thread::spawn(move || g.serve(tcp));
        }
    });
    println!("[push] fake Push Gateway on http://{addr}");
    (gw, addr)
}

/// The width and height in a JPEG's frame header (SOFn), if it has one.
fn jpeg_size(b: &[u8]) -> Option<(u16, u16)> {
    let mut i = 2;
    while i + 9 < b.len() && b[i] == 0xFF {
        let m = b[i + 1];
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]);
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]);
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// A photo the phone sent: its path was pasted, and it is a file in the Daemon's drop
/// directory `drops`. Prints `dropped <path> <n> bytes, <W>x<H>, exif: none|PRESENT`.
fn photo_dropped(n: usize, text: &str, drops: &Path) -> bool {
    let p = Path::new(text);
    let inside = p.parent().and_then(|d| d.canonicalize().ok()) == drops.canonicalize().ok();
    let Some(bytes) = inside.then(|| std::fs::read(p).ok()).flatten() else {
        return false;
    };
    let size = jpeg_size(&bytes).map_or("?x?".into(), |(w, h)| format!("{w}x{h}"));
    let exif = bytes.windows(6).any(|w| w == b"Exif\0\0");
    println!(
        "[host {n}] dropped {text} {} bytes, {size}, exif: {}",
        bytes.len(),
        if exif { "PRESENT" } else { "none" }
    );
    true
}

/// Prints what a reply-ready Terminal's fake agent reads (`input.bin`: `paste <text>`,
/// `enter`, `key <hex>`) and each size it gets (`sizes.log`). On Enter after a paste, appends
/// the pasted text to the session file `session` as a user message, as Claude Code does.
///
/// A pasted path of a photo in the drop directory `drops` is attached as Claude Code
/// does it: the harness prints `dropped …`, the agent draws the composer with the image chip
/// (`claude-composer-image`, next to the `idle` fixture), which the Daemon waits for before
/// it types the rest, and the user message then has an image (`[image]` in the Chat View).
fn watch_reply(n: usize, t: &Term, session: PathBuf, drops: PathBuf, idle: PathBuf) {
    let cwd = t.cwd.clone();
    let image = idle.with_file_name("claude-composer-image.raw");
    let draw = move |cwd: &Path, f: &Path| {
        let _ = std::fs::write(cwd.join(".reply"), f.to_string_lossy().as_bytes());
        let _ = std::fs::write(cwd.join(".redraw"), b"");
    };
    std::thread::spawn(move || {
        let (mut read, mut sizes) = (0usize, 0usize);
        let mut buf: Vec<u8> = vec![];
        let mut last_paste: Option<String> = None;
        // Photos attached since the last Enter.
        let mut images = 0usize;
        loop {
            std::thread::sleep(Duration::from_millis(50));
            if !cwd.exists() {
                return;
            }
            // A new agent process: nothing pasted, no photo attached.
            if std::fs::remove_file(cwd.join(".restarted")).is_ok() {
                images = 0;
                last_paste = None;
            }
            if let Ok(s) = std::fs::read_to_string(cwd.join("sizes.log")) {
                for l in s.lines().skip(sizes) {
                    println!("[host {n}] agent: size {l}");
                    sizes += 1;
                }
            }
            let input = std::fs::read(cwd.join("input.bin")).unwrap_or_default();
            if input.len() > read {
                buf.extend_from_slice(&input[read..]);
                read = input.len();
            }
            loop {
                const START: &[u8] = b"\x1b[200~";
                const END: &[u8] = b"\x1b[201~";
                if buf.starts_with(START) {
                    let Some(e) = buf.windows(END.len()).position(|w| w == END) else {
                        break;
                    };
                    let text = String::from_utf8_lossy(&buf[START.len()..e]).into_owned();
                    println!("[host {n}] agent: paste {}", text.replace('\n', "\\n"));
                    if photo_dropped(n, &text, &drops) {
                        images += 1;
                        draw(&cwd, &image);
                    } else {
                        last_paste = Some(text);
                    }
                    buf.drain(..e + END.len());
                } else if START.starts_with(&buf) && !buf.is_empty() {
                    // The start of a paste marker: wait for the rest.
                    break;
                } else if let Some(&b) = buf.first() {
                    buf.remove(0);
                    if b == b'\r' {
                        println!("[host {n}] agent: enter");
                        let mut content: Vec<serde_json::Value> = (0..images)
                            .map(|_| {
                                serde_json::json!({"type": "image", "source":
                                {"type": "base64", "media_type": "image/jpeg", "data": ""}})
                            })
                            .collect();
                        if let Some(text) = last_paste.take() {
                            content.push(serde_json::json!({"type": "text", "text": text}));
                        }
                        if images > 0 {
                            images = 0;
                            draw(&cwd, &idle);
                        }
                        if !content.is_empty() {
                            let line = serde_json::json!({"type": "user", "timestamp": now_iso(),
                                "message": {"role": "user", "content": content}});
                            if let Ok(mut o) =
                                std::fs::OpenOptions::new().append(true).open(&session)
                            {
                                let _ = writeln!(o, "{line}");
                            }
                        }
                    } else {
                        println!("[host {n}] agent: key {b:02x}");
                        // The space after a photo's path belongs to the message.
                        if !(b == b' ' && images > 0) {
                            last_paste = None;
                        }
                    }
                } else {
                    break;
                }
            }
        }
    });
}

/// Prints each change of the number of connections attached to `srv`'s Terminals.
fn watch_attached(n: usize, srv: Weak<ServerHandle>) {
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let Some(s) = srv.upgrade() else { return };
            let now = s.attached();
            drop(s);
            if last != Some(now) {
                println!("[host {n}] attached = {now}");
                last = Some(now);
            }
        }
    });
}

/// Reports working for Terminal `id` once its fake agent cleared the prompt `y` showed (an
/// option's digit; `.answered` in `cwd`), as the agent's hook would. A Codex Terminal needs
/// no report: the Daemon sees the digit (its input) and says working itself.
fn watch_answer(n: usize, srv: Weak<ServerHandle>, id: uuid::Uuid, cwd: PathBuf, agent: &str) {
    let claude = agent == "claude";
    std::thread::spawn(move || {
        let flag = cwd.join(".answered");
        let deadline = std::time::Instant::now() + Duration::from_secs(30 * 60);
        while !flag.exists() {
            if std::time::Instant::now() > deadline || cwd.join(".show").exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_file(&flag);
        println!("[host {n}] {id}: the prompt was answered");
        if !claude {
            return;
        }
        let Some(s) = srv.upgrade() else { return };
        let Some(run) = std::fs::read_to_string(cwd.join(format!(".tid.{id}")))
            .ok()
            .and_then(|v| v.trim().rsplit_once('.')?.1.parse().ok())
        else {
            return;
        };
        let mut d = Desk::new(&s);
        drop(s);
        let r = d.request(&ClientMsg::TermEvent {
            terminal: id,
            run,
            status: AgentStatus::Working,
            session_id: None,
            session_reason: None,
            session_incarnation: None,
            session_seq: None,
            link_only: false,
            session_cwd: None,
            background: Vec::new(),
            aside: false,
            turn: None,
        });
        println!("[host {n}] {id} Working: {r:?}");
    });
}

/// `y long`: a Claude permission dialog with nine options of about 90 characters each.
fn long_prompt() -> String {
    let rule = "\u{2500}".repeat(100);
    let mut s = format!(
        "\x1b[2m{rule}\x1b[0m\r\n \x1b[1mBash command\x1b[0m\r\n\r\n   make release-all --everything\r\n\r\n Do you want to proceed?\r\n"
    );
    for n in 1..=9 {
        let label = format!(
            "Option number {n}: yes, and do not ask again for commands like this one in this project dir"
        );
        let marker = if n == 1 { "\u{276f}" } else { " " };
        s.push_str(&format!(" {marker} {n}. {label}\r\n"));
    }
    s.push_str("\r\n \x1b[2mEsc to cancel\x1b[0m");
    s
}

/// `crates/core/tests/fixtures/prompts`.
fn prompt_fixtures() -> Option<PathBuf> {
    let out = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--offline", "--locked"])
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let dir = v["packages"]
        .as_array()?
        .iter()
        .find(|p| p["name"] == "ottiri-core")
        .and_then(|p| p["manifest_path"].as_str())
        .map(|m| {
            Path::new(m)
                .parent()
                .unwrap()
                .join("tests/fixtures/prompts")
        });
    if dir.as_ref().is_none_or(|d| !d.is_dir()) {
        println!("[harness] no prompt fixtures: is ottiri-core in `cargo metadata`?");
        return None;
    }
    dir
}

/// `[h]` (default 1), as an index into the Hosts.
fn host_arg(a: Option<&str>, n: usize) -> Option<usize> {
    let h = a.map_or(Some(1), |s| s.parse().ok())?;
    (1..=n).contains(&h).then(|| h - 1)
}

fn main() {
    // `--tool …`: a fake agent's call (`Q` and `M`).
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).is_some_and(|a| a == "--tool") {
        std::process::exit(tool_main(&argv[2..]));
    }
    let port: u16 = arg("--port")
        .map(|p| p.parse().expect("--port"))
        .unwrap_or(47821);
    let words_fifo = arg("--words-fifo").map(PathBuf::from);
    if let Some(p) = &words_fifo {
        check_words_fifo(p);
    }
    let n_hosts: usize = arg("--hosts")
        .map(|p| p.parse().expect("--hosts"))
        .unwrap_or(1)
        .max(1);
    let offer_file =
        PathBuf::from(arg("--offer-file").unwrap_or_else(|| "/tmp/ottiri-offer.txt".into()));
    let no_stream = std::env::args().any(|a| a == "--no-session-stream");
    let hide: Vec<String> = arg("--hide-cap").into_iter().collect();
    let running_relay = arg("--relay");
    let url = running_relay
        .clone()
        .unwrap_or_else(|| format!("ws://127.0.0.1:{port}"));
    let hosted: Option<Vec<SignKey>> = arg("--hosted-keys").map(|v| {
        v.split(',')
            .filter(|k| !k.is_empty())
            .map(|k| SignKey::parse(k.trim()).expect("--hosted-keys: b64u Ed25519 keys"))
            .collect()
    });
    let quota: Option<u64> = arg("--quota").map(|q| q.parse().expect("--quota"));
    let push_port: u16 = arg("--push-port")
        .map(|p| p.parse().expect("--push-port"))
        .unwrap_or(47822);
    let shared_port = push_port == port;
    let push = std::env::args().any(|a| a == "--push").then(|| {
        start_push_gateway(
            if shared_port { 0 } else { push_port },
            arg("--adb"),
            arg("--apns-dir").map(PathBuf::from),
        )
    });
    let workerd = running_relay.is_none().then(|| {
        let dir = arg("--relay-dir").map(PathBuf::from).unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../services/relay")
        });
        let gateway = push.as_ref().map(|(_, a)| *a);
        let mut env = vec![];
        if let Some(keys) = &hosted {
            let keys: Vec<String> = keys.iter().map(|k| k.to_b64()).collect();
            println!(
                "[relay] Hosted: limited until a Hosted token from {} gateway key(s)",
                keys.len()
            );
            env.push(("GATEWAY_PUBLIC_KEYS", keys.join(",")));
        }
        if let Some(q) = quota {
            println!("[relay] quota: {q} frames per Ring per day");
            env.push(("QUOTA_FRAMES_PER_DAY", q.to_string()));
        }
        if let Some(a) = gateway {
            env.push(("PUSH_GATEWAY_URL", format!("http://{a}")));
        }
        let w = Workerd::start(&dir, &env);
        let conns = forward(
            port,
            ([127, 0, 0, 1], w.port).into(),
            gateway.filter(|_| shared_port),
        );
        println!("[relay] on workerd at 127.0.0.1:{} (as {url})", w.port);
        (w, conns)
    });
    let push = push.map(|(g, _)| g);

    let work = tempfile::Builder::new()
        .prefix("of-dev")
        .tempdir_in("/tmp")
        .unwrap();
    let root = work.path().canonicalize().unwrap();
    fake_agent(&root);
    watch_launches(root.clone());

    let mut hosts: Vec<Host> = (1..=n_hosts)
        .map(|n| Host::new(&root, n, &url, no_stream, hide.clone()))
        .collect();
    let mut cfg = DesktopRingConfig::new(hosts[0].profile.desktop_ring(), "dev-desktop".into());
    cfg.default_relay_url = url.clone();
    cfg.hosted_relay_url = url.clone();
    cfg.backoff_unit = Duration::from_millis(200);
    let ring = DesktopRing::open(cfg, Arc::new(Log));

    let desktop_manager = manager();
    // This Desktop and Host 1's Daemon are the Ring's first Computer.
    ring.attach_manager(&desktop_manager)
        .expect("the Desktop's manager");
    let client = companion(hosts[0].srv.as_ref().expect("Host 1 runs"));
    ring.register_companion(&client)
        .expect("register the Daemon");
    match ring
        .create_computer(&client, |p, lease| {
            Ok(ottiri_hostlink::ring::adoption::CreateDecision::Confirm(
                lease.confirm(&p.proposal_hash)?,
            ))
        })
        .expect("Create")
    {
        ottiri_hostlink::ring::adoption::AdoptionOutcome::Installed { chain, .. } => {
            println!("[desktop] created a Ring v{}", chain.head().version())
        }
        _ => panic!("Create was not installed"),
    }
    let others: Vec<OwnDesktop> = hosts[1..].iter().map(|h| h.join(&url, &ring)).collect();
    for h in hosts.iter_mut() {
        h.open("claude");
    }
    offer(&ring, &offer_file);
    println!(
        "[harness] commands: o|oc [h], c [h], k [h] [i], w|n|f [h|all] [i], l|u <text>, t <tool> <arg>, r [!] <text>, L <n>, B, v|vc [h], y [h] <claude|codex|unknown|long>, R [h], Y [h], z <cols> <rows>, x [key], d [h], s [h], S [h] <n> [project], H [h] <project>, P <h> [min max], K <h> [cap,cap|-], N|NS <h> <i> …, PR <k>, p, W (words to --words-fifo), WX, X, XR, q"
    );
    let mut joiners: Vec<Joiner> = vec![];
    // The Terminal that reported last (Host index, Terminal index), for `l` and `u`.
    let mut current: Option<(usize, usize)> = None;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        let args: Vec<&str> = rest.split_whitespace().collect();
        let status = match cmd {
            "w" => Some(AgentStatus::Working),
            "n" => Some(AgentStatus::NeedsYou),
            "f" => Some(AgentStatus::Finished),
            _ => None,
        };
        if let Some(status) = status {
            if args.first() == Some(&"all") {
                for h in hosts.iter_mut() {
                    for i in 0..h.terms.len() {
                        h.report(i, status);
                    }
                }
                continue;
            }
            let Some(hi) = host_arg(args.first().copied(), n_hosts) else {
                println!("[harness] no such Host");
                continue;
            };
            let h = &mut hosts[hi];
            let i = match args.get(1) {
                Some(i) => match i.parse::<usize>() {
                    Ok(i) if i >= 1 => i - 1,
                    _ => {
                        println!("[harness] no such Terminal");
                        continue;
                    }
                },
                None => h.terms.len().saturating_sub(1),
            };
            h.report(i, status);
            current = Some((hi, i));
            continue;
        }
        match cmd {
            "k" => {
                let Some(hi) = host_arg(args.first().copied(), n_hosts) else {
                    println!("[harness] no such Host");
                    continue;
                };
                let h = &mut hosts[hi];
                let i = match args.get(1).map(|i| i.parse::<usize>()) {
                    Some(Ok(i)) if i >= 1 => i - 1,
                    Some(_) => {
                        println!("[harness] no such Terminal");
                        continue;
                    }
                    None => h.terms.len().saturating_sub(1),
                };
                h.kill(i);
            }
            "R" | "Y" => {
                let Some(hi) = host_arg(args.first().copied(), n_hosts) else {
                    println!("[harness] no such Host");
                    continue;
                };
                if cmd == "R" {
                    hosts[hi].open_reply();
                } else {
                    hosts[hi].hold_submit.store(true, Ordering::SeqCst);
                    println!("[host {}] the next reply's answer is held", hi + 1);
                }
            }
            "v" => {
                let Some(hi) = host_arg(args.first().copied(), n_hosts) else {
                    println!("[harness] no such Host");
                    continue;
                };
                hosts[hi].open_live("claude");
            }
            "vc" => {
                let Some(hi) = host_arg(args.first().copied(), n_hosts) else {
                    println!("[harness] no such Host");
                    continue;
                };
                hosts[hi].open_live("codex");
            }
            "y" => {
                let (h, kind) = match args.as_slice() {
                    [k] => (None, *k),
                    [h, k] => (Some(*h), *k),
                    _ => {
                        println!("[harness] y [h] <claude|codex|unknown|long>");
                        continue;
                    }
                };
                match host_arg(h, n_hosts) {
                    Some(hi) => hosts[hi].show_prompt(kind),
                    None => println!("[harness] no such Host"),
                }
            }
            "z" | "x" => {
                let Some(v) = hosts.iter_mut().find_map(|h| h.viewer()) else {
                    println!("[harness] no live Terminal (v first)");
                    continue;
                };
                if cmd == "x" {
                    v.type_text(if rest.is_empty() { "\r" } else { rest });
                    continue;
                }
                match (
                    args.first().and_then(|c| c.parse().ok()),
                    args.get(1).and_then(|r| r.parse().ok()),
                ) {
                    (Some(c), Some(r)) => v.resize(c, r),
                    _ => println!("[harness] z <cols> <rows>"),
                }
            }
            "o" | "oc" | "c" | "d" | "s" => {
                let Some(hi) = host_arg(args.first().copied(), n_hosts) else {
                    println!("[harness] no such Host");
                    continue;
                };
                let h = &mut hosts[hi];
                match cmd {
                    "o" => h.open("claude"),
                    "oc" => h.open("codex"),
                    "c" => h.close(),
                    "d" => h.stop(),
                    _ => {
                        if h.srv.is_none() {
                            h.start();
                            println!("[host {}] daemon started again (same identity)", h.n);
                        }
                    }
                }
            }
            "l" | "u" | "t" | "r" | "L" | "B" => {
                let Some((hi, i)) = current else {
                    println!("[harness] no Terminal reported yet (w, n or f first)");
                    continue;
                };
                let h = &mut hosts[hi];
                let Some(mut t) = (i < h.terms.len()).then(|| h.terms.remove(i)) else {
                    continue;
                };
                let text = rest.replace("\\n", "\n");
                match cmd {
                    "l" | "u" => h.say(&t, cmd == "u", &text),
                    "t" => {
                        let (tool, a) = rest.split_once(' ').unwrap_or((rest, ""));
                        h.tool_use(&mut t, tool, a.trim_matches('"'));
                    }
                    "r" => {
                        let (error, text) = match text.strip_prefix('!') {
                            Some(x) => (true, x.trim_start().to_string()),
                            None => (false, text.clone()),
                        };
                        h.tool_result(&t, error, text.trim_matches('"'));
                    }
                    "L" => {
                        let n: usize = rest.trim().parse().unwrap_or(10);
                        for k in 1..=n {
                            h.say(&t, k % 2 == 1, &format!("Message {k} of {n}."));
                        }
                    }
                    _ => {
                        let line = "All work and no play makes a long message. ".repeat(40);
                        let big = (0..24)
                            .map(|k| format!("Paragraph {k}: {line}"))
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        h.say(&t, false, &big);
                    }
                }
                let status = t.status.unwrap_or(AgentStatus::Working);
                h.terms.insert(i, t);
                h.report(i, status);
            }
            "S" => {
                let num = |a: Option<&&str>| a.and_then(|x| x.parse::<usize>().ok());
                let (h, n, project) = match (num(args.first()), num(args.get(1))) {
                    (Some(_), Some(n)) => (args.first().copied(), n, args.get(2)),
                    (Some(n), None) => (None, n, args.get(1)),
                    _ => {
                        println!("[harness] S [h] <n> [project]");
                        continue;
                    }
                };
                match host_arg(h, n_hosts) {
                    Some(hi) => hosts[hi].seed_past(n, project.copied().unwrap_or("web")),
                    None => println!("[harness] no such Host"),
                }
            }
            "H" => {
                let (h, project) = match args.as_slice() {
                    [p] => (None, *p),
                    [h, p] => (Some(*h), *p),
                    _ => {
                        println!("[harness] H [h] <project>");
                        continue;
                    }
                };
                match host_arg(h, n_hosts) {
                    Some(hi) => hosts[hi].forget_project(project),
                    None => println!("[harness] no such Host"),
                }
            }
            "P" | "K" => {
                let Some(hi) = args.first().and_then(|h| host_arg(Some(*h), n_hosts)) else {
                    println!("[harness] {cmd} <h> …: no such Host");
                    continue;
                };
                let h = &mut hosts[hi];
                if cmd == "P" {
                    match (args.get(1), args.get(2)) {
                        (None, None) => h.protocol = None,
                        (Some(a), Some(b)) => match (a.parse(), b.parse()) {
                            (Ok(min), Ok(max)) if min <= max => {
                                h.protocol = Some(ProtocolRange { min, max })
                            }
                            _ => {
                                println!("[harness] P <h> [min max]");
                                continue;
                            }
                        },
                        _ => {
                            println!("[harness] P <h> [min max]");
                            continue;
                        }
                    }
                } else {
                    h.hidden = match args.get(1) {
                        None | Some(&"-") => vec![],
                        Some(list) => list
                            .split(',')
                            .filter(|c| !c.is_empty())
                            .map(str::to_string)
                            .collect(),
                    };
                }
                h.restart();
            }
            "N" | "NS" | "E" => {
                let mut parts = rest.splitn(3, ' ');
                let host = parts.next().and_then(|h| host_arg(Some(h), n_hosts));
                let i = parts
                    .next()
                    .and_then(|i| i.parse::<usize>().ok()?.checked_sub(1));
                let (Some(hi), Some(i), Some(rest)) = (host, i, parts.next()) else {
                    println!(
                        "[harness] N <h> <i> <json> | NS <h> <i> <k> [done] | E <h> <i> <secs>"
                    );
                    continue;
                };
                let done = if cmd == "E" {
                    let secs = rest.parse().map_err(|_| "how many seconds?".to_string());
                    secs.and_then(|secs| hosts[hi].person(i, secs))
                } else {
                    hosts[hi].notices(i, rest, cmd == "NS")
                };
                match done {
                    Ok(()) => println!("[host {}] {cmd} ok", hi + 1),
                    Err(e) => println!("[host {}] {cmd}: {e}", hi + 1),
                }
            }
            "Q" | "M" => {
                let id_of = |hi: usize, j: usize| {
                    hosts
                        .get(hi)
                        .and_then(|h| h.terms.get(j.checked_sub(1)?))
                        .map(|t| t.id.to_string())
                };
                // The Host first (the target is counted on it).
                let host_of = |h: Option<&str>| host_arg(h, n_hosts);
                let first_host = {
                    let w = words(rest);
                    let nums = w.iter().take_while(|x| x.parse::<usize>().is_ok()).count();
                    let with_host = if cmd == "Q" {
                        nums >= 2
                    } else {
                        nums >= 3 && w.len() > 3
                    };
                    host_of(with_host.then(|| w[0].as_str()))
                };
                let Some(hi) = first_host else {
                    println!("[harness] no such Host");
                    continue;
                };
                let parsed = if cmd == "Q" {
                    q_call(rest, |j| id_of(hi, j)).map(|(_, i, a)| (i, a))
                } else {
                    m_call(rest, |j| id_of(hi, j)).map(|(_, i, a)| (Some(i), a))
                };
                match parsed {
                    Ok((i, a)) => {
                        let h = &hosts[hi];
                        let i = match i {
                            Some(i) if i >= 1 => i - 1,
                            Some(_) => {
                                println!("[harness] no such Terminal");
                                continue;
                            }
                            None => h.terms.len().saturating_sub(1),
                        };
                        h.tool(i, a);
                    }
                    Err(e) => println!("[harness] {e}"),
                }
            }
            "A" => {
                let (path, title) = rest.split_once(' ').unwrap_or((rest, "A page"));
                let args = json!({"path": path, "title": title});
                let newest = hosts[0].terms.len().saturating_sub(1);
                hosts[0].tool(newest, ("ottiri_artifact_publish", args));
            }
            "p" => offer(&ring, &offer_file),
            "W" => match &words_fifo {
                Some(fifo) => joiners.push(join_computer(&root, joiners.len() + 1, &url, fifo)),
                None => println!("[harness] W needs --words-fifo"),
            },
            "WX" => match joiners.last() {
                Some(j) => {
                    j.cancel.store(true, Ordering::SeqCst);
                    println!("[join {}] closing its code screen", j.k);
                }
                None => println!("[harness] no joining Computer"),
            },
            "X" => {
                let phones: Vec<(SignKey, String)> = ring
                    .chain()
                    .map(|c| {
                        c.head()
                            .roster()
                            .members
                            .iter()
                            .filter(|m| m.role == MemberRole::Mobile)
                            .map(|m| (m.sign_key, m.name.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                if phones.is_empty() {
                    println!("[harness] no phone in the Ring");
                }
                for (k, name) in phones {
                    match ring.remove_member(&k) {
                        Ok(c) => println!(
                            "[desktop] removed phone {name} (Ring v{})",
                            c.head().version()
                        ),
                        Err(e) => println!("[desktop] removing {name} failed: {e}"),
                    }
                }
            }
            "XR" => match &workerd {
                Some((_, conns)) => {
                    let cut: Vec<TcpStream> = std::mem::take(&mut *conns.lock().unwrap());
                    for c in &cut {
                        let _ = c.shutdown(std::net::Shutdown::Both);
                    }
                    println!(
                        "[relay] cut {} connection(s) without any evidence",
                        cut.len()
                    );
                }
                None => println!("[harness] XR needs the harness's own Relay"),
            },
            "PR" => match (&push, args.first().and_then(|k| k.parse::<usize>().ok())) {
                (Some(g), Some(k)) => {
                    let g = g.clone();
                    std::thread::spawn(move || g.deliver(k));
                }
                _ => println!("[harness] PR <k> needs --push"),
            },
            "q" => break,
            "" => {}
            other => println!("[harness] unknown command {other:?}"),
        }
    }
    for j in &joiners {
        j.cancel.store(true, Ordering::SeqCst);
        j.ring.quit();
    }
    for h in hosts.iter_mut() {
        h.stop();
    }
    for d in &others {
        d.ring.quit();
    }
    ring.quit();
    drop(desktop_manager);
    drop(workerd);
}

#[cfg(test)]
mod tests {
    use super::is_emulator;
    use serde_json::json;

    fn ids(j: usize) -> Option<String> {
        (1..=3)
            .contains(&j)
            .then(|| format!("0000000{j}-0000-4000-8000-000000000000"))
    }

    #[test]
    fn q_builds_the_request() {
        let request = |s: &str| {
            let (h, i, (tool, args)) = super::q_call(s, ids).unwrap();
            assert_eq!(tool, "ottiri_request");
            // The Daemon's own tool takes these arguments.
            ottiri_host::mcp::tool_op(tool, &args).unwrap().unwrap();
            (h, i, args)
        };
        assert_eq!(
            request("control"),
            (None, None, json!({"right": "control"}))
        );
        assert_eq!(
            request("2 control to deploy now"),
            (
                None,
                Some(2),
                json!({"right": "control", "reason": "to deploy now"})
            )
        );
        assert_eq!(
            request("1 3 link 2 answer run the tests"),
            (
                Some("1".into()),
                Some(3),
                json!({"right": "link", "target": "00000002-0000-4000-8000-000000000000",
                    "answerPrompts": true, "reason": "run the tests"})
            )
        );
        assert_eq!(
            request("link \"the api agent\" why").2,
            json!({"right": "link", "targetHint": "the api agent", "reason": "why"})
        );
        // A quoted number is a hint, not a Terminal.
        assert_eq!(
            request("link \"2\"").2,
            json!({"right": "link", "targetHint": "2"})
        );
        assert!(super::q_call("link 9", ids).is_err());
        assert!(super::q_call("link", ids).is_err());
        assert!(super::q_call("grant", ids).is_err());
    }

    #[test]
    fn m_builds_the_send() {
        let id2 = "00000002-0000-4000-8000-000000000000";
        let send = |s: &str| {
            let (h, i, (tool, args)) = super::m_call(s, ids).unwrap();
            assert_eq!(tool, "ottiri_send");
            ottiri_host::mcp::tool_op(tool, &args).unwrap().unwrap();
            (h, i, args)
        };
        assert_eq!(
            send("1 2 hello there"),
            (None, 1, json!({"target": id2, "text": "hello there"}))
        );
        assert_eq!(
            send("1 3 2 --not an option\\nsecond"),
            (
                Some("1".into()),
                3,
                json!({"target": id2, "text": "--not an option\nsecond"})
            )
        );
        assert!(super::m_call("1 2", ids).is_err());
        assert!(super::m_call("1 9 hi", ids).is_err());
        assert!(super::m_call("hi", ids).is_err());
    }

    #[test]
    fn sh_quote_survives_the_shell() {
        let s = "it's a \"test\" $HOME `x`";
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf %s {}", super::sh_quote(s)))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), s);
    }

    /// The fake agent's loop runs a command the harness drops in its Terminal, with the
    /// Terminal's environment, and hands back the output and exit code.
    #[test]
    fn the_tool_loop_runs_the_command_inside_the_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(super::TOOL_LOOP)
            .current_dir(dir.path())
            .env("OTTIRI_TERMINAL_ID", format!("{id}.7"))
            .env("OTTIRI_TERMINAL_KEY", "k3y")
            .spawn()
            .unwrap();
        let f = dir.path().join(format!(".tool.{id}"));
        std::fs::write(
            &f,
            "echo \"$OTTIRI_TERMINAL_ID $OTTIRI_TERMINAL_KEY\"; exit 3\n",
        )
        .unwrap();
        let out = dir.path().join(format!(".tool.{id}.out"));
        let mut got = None;
        for _ in 0..50 {
            if let Ok(s) = std::fs::read_to_string(&out) {
                got = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            got.as_deref(),
            Some(format!("{id}.7 k3y\nexit 3\n").as_str())
        );
    }

    /// A malformed call sends nothing.
    #[test]
    fn a_bad_tool_call_is_exit_2() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(super::tool_main(&v(&["/nowhere", "no_such_tool", "{}"])), 2);
        assert_eq!(super::tool_main(&v(&["/nowhere", "ottiri_send", "{}"])), 2);
        assert_eq!(super::tool_main(&v(&["/nowhere"])), 2);
    }

    #[test]
    fn words_go_only_into_a_fifo() {
        let dir = tempfile::tempdir().unwrap();
        // A regular file: refused, nothing written.
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        assert!(super::open_words_fifo(&plain).is_err());
        assert_eq!(std::fs::read(&plain).unwrap(), b"");
        // A symlink to a FIFO: refused (O_NOFOLLOW).
        let fifo = dir.path().join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        assert!(super::open_words_fifo(&link).is_err());
        // The FIFO itself: accepted once a reader is there.
        let reader = {
            let fifo = fifo.clone();
            std::thread::spawn(move || std::fs::read_to_string(fifo).unwrap())
        };
        use std::io::Write;
        super::open_words_fifo(&fifo)
            .unwrap()
            .write_all(b"w\n")
            .unwrap();
        assert_eq!(reader.join().unwrap(), "w\n");
    }

    #[test]
    fn adb_takes_only_emulators() {
        assert!(is_emulator("127.0.0.1:15557") && is_emulator("emulator-5554"));
        for s in [
            "192.0.2.7:5555",
            "adb-0123456789ABCD-abcdef._adb-tls-connect._tcp",
            "127.0.0.1:",
            "emulator-x",
            "0123456789ABCD",
        ] {
            assert!(!is_emulator(s), "{s}");
        }
    }
}
