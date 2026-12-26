use ottiri_protocol::frame::{read_frame, write_frame, Frame, MAX_FRAME_LEN};
use ottiri_protocol::msg::{decode_inbound, encode_msg, ClientMsg, Inbound};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

const PROFILE_NAME: &str = ".ottiri-local";
const PROFILE_LOCK: &str = ".ottirid-launch.lock";
const DAEMON_LOCK: &str = "daemon.lock";
const RECEIPT_NAME: &str = "host.running";
const RECEIPT_HEADER: &str = "ottirid-running-v1";
const BANNER: &[u8] = b"OTTIRI/1\n";
const O_NOFOLLOW_LINUX: i32 = 0o400000;

/// Join the running Host of this account for a Desktop on another computer, which gets
/// everything a Desktop on this machine may do: the account that runs this command could open
/// the Host's socket itself.
pub(crate) fn run() -> i32 {
    match connect_verified().and_then(proxy) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ottirid: cannot connect: {error}");
            1
        }
    }
}

pub(crate) fn write_receipt(paths: &ottiri_profile::ProfilePaths) -> io::Result<()> {
    let pid = std::process::id() as i32;
    let identity = process_identity(pid)?;
    let body = format!(
        "{RECEIPT_HEADER}\npid={}\nstart={}\ndev={}\nino={}\n",
        identity.pid, identity.start, identity.dev, identity.ino
    );
    let receipt = paths.xdg_state.join(RECEIPT_NAME);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = paths.xdg_state.join(format!(
        ".{RECEIPT_NAME}.{}.{nonce}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, &receipt)?;
        File::open(&paths.xdg_state)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn connect_verified() -> Result<UnixStream, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    let root = PathBuf::from(home).join(PROFILE_NAME);
    let paths = ottiri_profile::inspect(&root).map_err(|error| error.to_string())?;
    verify_socket_path(&paths.daemon_socket)?;

    let stream = UnixStream::connect(&paths.daemon_socket)
        .map_err(|error| format!("cannot connect existing Host: {error}"))?;
    let peer = peer_identity(&stream)?;
    if peer.uid != unsafe { libc::geteuid() } {
        return Err("connected Host belongs to another user".into());
    }

    let receipt = read_receipt(&paths.xdg_state.join(RECEIPT_NAME))?;
    let pid = read_pid(&paths.daemon_pid)?;
    if pid != peer.pid || receipt.pid != peer.pid {
        return Err("connected Host does not match its profile receipts".into());
    }
    let actual = process_identity(peer.pid)
        .map_err(|error| format!("cannot inspect connected Host: {error}"))?;
    if receipt != actual {
        return Err("connected Host running receipt is stale or forged".into());
    }
    // This command is intentionally a same-build route: a selected, upgraded, or replaced
    // executable must not inherit another build's receipt. After an update the
    // command on the PATH is still the old one, so the running program does it instead.
    let connector = fs::metadata("/proc/self/exe")
        .map_err(|error| format!("cannot inspect bridge executable: {error}"))?;
    if receipt.dev != connector.dev() || receipt.ino != connector.ino() {
        if std::env::var_os(HANDED_OVER).is_none() {
            return Err(hand_over(peer.pid, &receipt));
        }
        return Err("connected Host runs a different ottirid build".into());
    }

    require_held_lock(&paths.root.join(PROFILE_LOCK), "profile lifecycle")?;
    require_held_lock(&paths.xdg_runtime.join(DAEMON_LOCK), "daemon lifecycle")?;

    let still_actual = process_identity(peer.pid)
        .map_err(|error| format!("cannot recheck connected Host: {error}"))?;
    if still_actual != actual {
        return Err("connected Host changed during verification".into());
    }
    Ok(stream)
}

/// Set for the program that [`hand_over`] starts, which never does it again.
const HANDED_OVER: &str = "OTTIRID_INTERNAL_BRIDGE";

/// Become the bridge of the running Host, whose receipts were just verified. Returns only
/// when that fails.
fn hand_over(pid: i32, receipt: &ProcessIdentity) -> String {
    use std::os::unix::process::CommandExt;
    let failed = |why: String| format!("connected Host runs a different ottirid build: {why}");
    let program = match fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(program) => program,
        Err(error) => return failed(error.to_string()),
    };
    match fs::metadata(&program) {
        Ok(found) if (found.dev(), found.ino()) == (receipt.dev, receipt.ino) => {}
        _ => return failed("its program is gone".into()),
    }
    let error = std::process::Command::new(program)
        .args(std::env::args_os().skip(1))
        .env(HANDED_OVER, "1")
        .exec();
    failed(error.to_string())
}

fn proxy(stream: UnixStream) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(BANNER)
        .and_then(|_| stdout.flush())
        .map_err(|error| format!("cannot write bridge banner: {error}"))?;
    drop(stdout);

    let input_stream = stream
        .try_clone()
        .map_err(|error| format!("cannot clone Host connection: {error}"))?;
    let (result_tx, result_rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("bridge-input".into())
        .spawn(move || {
            let result = copy_input(&input_stream);
            let failed = result.is_err();
            let _ = result_tx.send(result);
            let _ = input_stream.shutdown(if failed {
                std::net::Shutdown::Both
            } else {
                std::net::Shutdown::Write
            });
        })
        .map_err(|error| format!("cannot start bridge input: {error}"))?;

    // Output owns the foreground so Host loss ends this process even when ssh keeps stdin open.
    let output_result = copy_output(
        stream
            .try_clone()
            .map_err(|error| format!("cannot clone Host connection for output: {error}"))?,
    );
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let input_result = result_rx
        .recv_timeout(std::time::Duration::from_millis(100))
        .unwrap_or(Ok(()));
    input_result.and(output_result)
}

fn copy_output(mut stream: UnixStream) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => stdout
                .write_all(&buffer[..count])
                .and_then(|_| stdout.flush())
                .map_err(|error| format!("cannot write bridge output: {error}"))?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("cannot read Host output: {error}")),
        }
    }
}

/// Mark the connection as bridged: the Host must not take a remote Desktop for its own. The agent surface stays on the Host's own socket.
fn copy_input(mut stream: &UnixStream) -> Result<(), String> {
    let mut stdin = io::stdin().lock();
    let Some(frame) = read_frame(&mut stdin, MAX_FRAME_LEN)
        .map_err(|error| format!("invalid client frame: {error}"))?
    else {
        return Ok(());
    };
    write_frame(&mut stream, &bridged_hello(frame)?)
        .map_err(|error| format!("cannot forward client frame: {error}"))?;
    io::copy(&mut stdin, &mut stream)
        .map(|_| ())
        .map_err(|error| format!("cannot forward client input: {error}"))
}

fn bridged_hello(frame: Frame) -> Result<Frame, String> {
    use ottiri_protocol::cap::{AGENT_SURFACE, LINK_BRIDGED};
    let Frame::Json(json) = frame else {
        return Err("the first client message must be a hello".into());
    };
    let Ok(Inbound {
        id: None,
        msg: ClientMsg::Hello(mut hello),
    }) = decode_inbound(&json)
    else {
        return Err("the first client message must be a hello".into());
    };
    if hello.capabilities.iter().any(|cap| cap == AGENT_SURFACE) {
        return Err("the agent surface is not served over SSH".into());
    }
    if !hello.capabilities.iter().any(|cap| cap == LINK_BRIDGED) {
        hello.capabilities.push(LINK_BRIDGED.into());
    }
    decode_encoded_frame(
        encode_msg(&ClientMsg::Hello(hello), None)
            .map_err(|error| format!("cannot encode hello: {error}"))?,
    )
}

fn decode_encoded_frame(encoded: Vec<u8>) -> Result<Frame, String> {
    read_frame(&mut encoded.as_slice(), MAX_FRAME_LEN)
        .map_err(|error| format!("cannot decode client message: {error}"))?
        .ok_or_else(|| "client message encoded empty".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: i32,
    start: u64,
    dev: u64,
    ino: u64,
}

struct PeerIdentity {
    pid: i32,
    uid: u32,
}

fn peer_identity(stream: &UnixStream) -> Result<PeerIdentity, String> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 || length as usize != std::mem::size_of::<libc::ucred>() || cred.pid <= 0 {
        return Err(format!(
            "cannot identify connected Host: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(PeerIdentity {
        pid: cred.pid,
        uid: cred.uid,
    })
}

fn process_identity(pid: i32) -> io::Result<ProcessIdentity> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let close = stat
        .rfind(')')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid process stat"))?;
    let start = stat[close + 1..]
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing process start time"))?
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid process start time"))?;
    let executable = fs::metadata(format!("/proc/{pid}/exe"))?;
    Ok(ProcessIdentity {
        pid,
        start,
        dev: executable.dev(),
        ino: executable.ino(),
    })
}

fn read_receipt(path: &Path) -> Result<ProcessIdentity, String> {
    let mut file = open_private_file(path, "running receipt")?;
    let mut body = String::new();
    (&mut file)
        .take(4097)
        .read_to_string(&mut body)
        .map_err(|error| format!("cannot read running receipt: {error}"))?;
    if body.len() > 4096 {
        return Err("running receipt is too large".into());
    }
    parse_receipt(&body)
}

fn parse_receipt(body: &str) -> Result<ProcessIdentity, String> {
    let mut lines = body.lines();
    if lines.next() != Some(RECEIPT_HEADER) {
        return Err("invalid running receipt header".into());
    }
    let pid = parse_receipt_field::<i32>(&mut lines, "pid")?;
    let start = parse_receipt_field::<u64>(&mut lines, "start")?;
    let dev = parse_receipt_field::<u64>(&mut lines, "dev")?;
    let ino = parse_receipt_field::<u64>(&mut lines, "ino")?;
    if lines.next().is_some() {
        return Err("trailing running receipt data".into());
    }
    Ok(ProcessIdentity {
        pid,
        start,
        dev,
        ino,
    })
}

fn parse_receipt_field<T: std::str::FromStr>(
    lines: &mut std::str::Lines<'_>,
    name: &str,
) -> Result<T, String> {
    let line = lines
        .next()
        .ok_or_else(|| format!("missing running receipt {name}"))?;
    let value = line
        .strip_prefix(&format!("{name}="))
        .ok_or_else(|| format!("invalid running receipt {name}"))?;
    value
        .parse()
        .map_err(|_| format!("invalid running receipt {name}"))
}

fn read_pid(path: &Path) -> Result<i32, String> {
    let mut file = open_private_file(path, "daemon pid receipt")?;
    let mut body = String::new();
    (&mut file)
        .take(64)
        .read_to_string(&mut body)
        .map_err(|error| format!("cannot read daemon pid receipt: {error}"))?;
    body.trim()
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| "invalid daemon pid receipt".into())
}

fn open_private_file(path: &Path, label: &str) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_LINUX)
        .open(path)
        .map_err(|error| format!("cannot open {label}: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect {label}: {error}"))?;
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || mode != 0o600
    {
        return Err(format!("{label} is not an owner-only regular file"));
    }
    Ok(file)
}

fn verify_socket_path(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect existing Host socket: {error}"))?;
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.file_type().is_socket()
        || metadata.uid() != unsafe { libc::geteuid() }
        || mode != 0o600
    {
        return Err("existing Host socket is not an owner-only Unix socket".into());
    }
    Ok(())
}

fn require_held_lock(path: &Path, label: &str) -> Result<(), String> {
    let file = open_private_file(path, label)?;
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            Err(format!("{label} lock is not held"))
        }
        Err(fs::TryLockError::WouldBlock) => Ok(()),
        Err(fs::TryLockError::Error(error)) => Err(format!("cannot verify {label} lock: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn a_desktop_hello_is_marked_as_bridged_and_never_an_agent_surface() {
        let hello = |capabilities: &[&str]| {
            let hello = Hello {
                protocol: ProtocolRange { min: 1, max: 1 },
                version: "x".into(),
                capabilities: capabilities.iter().map(|cap| cap.to_string()).collect(),
                build: None,
            };
            bridged_hello(
                decode_encoded_frame(encode_msg(&ClientMsg::Hello(hello), None).unwrap()).unwrap(),
            )
        };
        let Frame::Json(json) = hello(&["term"]).unwrap() else {
            panic!("not JSON");
        };
        let ClientMsg::Hello(marked) = decode_inbound(&json).unwrap().msg else {
            panic!("not a hello");
        };
        assert_eq!(marked.capabilities, ["term", "link.bridged"]);
        assert!(hello(&["agent.surface"]).is_err());
        let attach = encode_msg(
            &ClientMsg::TermAttach {
                terminal: Uuid::nil(),
            },
            Some(1),
        );
        assert!(bridged_hello(decode_encoded_frame(attach.unwrap()).unwrap()).is_err());
    }
    use ottiri_protocol::msg::{Hello, ProtocolRange};

    #[test]
    fn receipt_parser_is_exact() {
        let receipt =
            parse_receipt("ottirid-running-v1\npid=12\nstart=34\ndev=56\nino=78\n").unwrap();
        assert_eq!(
            receipt,
            ProcessIdentity {
                pid: 12,
                start: 34,
                dev: 56,
                ino: 78,
            }
        );
        assert!(parse_receipt("ottirid-running-v1\npid=12\nstart=34\ndev=56\n").is_err());
        assert!(
            parse_receipt("ottirid-running-v1\npid=12\nstart=34\ndev=56\nino=78\nextra=1\n")
                .is_err()
        );
    }
}
