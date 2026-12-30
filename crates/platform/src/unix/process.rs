//! Facts about running processes.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// What the system knows about a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub parent: i32,
    /// The process group.
    pub group: i32,
    /// The session, named by the process that began it.
    pub session: i32,
    /// When it started, in a unit of the system. With the pid it names one process for good:
    /// a number that is used again has another start.
    pub start: u64,
    /// It has ended, and only its parent has not noticed yet.
    pub ended: bool,
}

/// The facts of `pid`, or `None` when there is no such process.
pub fn facts(pid: i32) -> Option<Facts> {
    #[cfg(target_os = "linux")]
    {
        parse(&std::fs::read(format!("/proc/{pid}/stat")).ok()?)
    }
    #[cfg(target_os = "macos")]
    {
        // `proc_pidinfo` keeps the processes of others to itself, and a window that was started
        // in a terminal has some among its ancestors: `login` and `sshd` run as root.
        const SIZE: usize = 648; // struct kinfo_proc of <sys/sysctl.h>
        const ENDED: u8 = 5; // SZOMB
        let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
        let mut info = [0u8; SIZE];
        let mut size = SIZE;
        // SAFETY: the buffer is writable for the size given.
        let read = unsafe {
            let (name, out) = (name.as_mut_ptr(), info.as_mut_ptr().cast());
            libc::sysctl(name, 4, out, &mut size, std::ptr::null_mut(), 0)
        };
        // Without such a process nothing is written.
        if read != 0 || size != SIZE {
            return None;
        }
        let at = |from: usize| {
            i32::from_ne_bytes([info[from], info[from + 1], info[from + 2], info[from + 3]])
        };
        // kp_proc.p_starttime is a timeval: 8 bytes of seconds, 4 of microseconds.
        let seconds = u64::from(at(0) as u32) | u64::from(at(4) as u32) << 32;
        Some(Facts {
            parent: at(560), // kp_eproc.e_ppid
            group: at(564),  // kp_eproc.e_pgid
            // SAFETY: no conditions. -1 for a process that is gone by now: no session.
            session: unsafe { libc::getsid(pid) },
            start: seconds * 1_000_000 + at(8) as u64,
            ended: info[36] == ENDED, // kp_proc.p_stat
        })
    }
}

/// Read `/proc/<pid>/stat`. The name of the program can hold anything, also brackets and bytes
/// that are not UTF-8.
#[cfg(target_os = "linux")]
fn parse(stat: &[u8]) -> Option<Facts> {
    let name = stat.iter().rposition(|b| *b == b')')?;
    let fields = std::str::from_utf8(&stat[name + 1..]).ok()?;
    let mut fields = fields.split_whitespace();
    Some(Facts {
        ended: fields.next()? == "Z",
        parent: fields.next()?.parse().ok()?,
        group: fields.next()?.parse().ok()?,
        session: fields.next()?.parse().ok()?,
        start: fields.nth(15)?.parse().ok()?,
    })
}

/// When `pid` started (see [`Facts::start`]), while it runs.
pub fn start(pid: i32) -> Option<u64> {
    facts(pid).filter(|it| !it.ended).map(|it| it.start)
}

/// The numbers of all processes. Some can have ended when the caller looks.
pub fn all() -> Vec<i32> {
    #[cfg(target_os = "linux")]
    {
        let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        entries
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: without a buffer the call only counts.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) }.max(0) as usize;
        // Others start meanwhile.
        let mut pids = vec![0i32; count + 256];
        let size = std::mem::size_of_val(&pids[..]) as libc::c_int;
        // SAFETY: the buffer is writable for the size given.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        pids.truncate(count.max(0) as usize);
        pids.retain(|pid| *pid > 0);
        pids
    }
}

/// The program file that `pid` runs. On Linux this path opens that very file, also when it was
/// replaced or deleted since. `NotFound` when there is no such process.
pub fn program(pid: i32) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let path = PathBuf::from(format!("/proc/{pid}/exe"));
        std::fs::metadata(&path).map(|_| path)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is writable for the size given.
        let size = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        if size <= 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ESRCH) => io::ErrorKind::NotFound.into(),
                _ => error,
            });
        }
        path.truncate(size as usize);
        Ok(OsString::from_vec(path).into())
    }
}

/// The words `pid` was started with, the name of the program first.
pub fn arguments(pid: i32) -> io::Result<Vec<OsString>> {
    #[cfg(target_os = "linux")]
    {
        Ok(texts(&std::fs::read(format!("/proc/{pid}/cmdline"))?))
    }
    #[cfg(target_os = "macos")]
    {
        started_with(pid).map(|(words, _)| words)
    }
}

/// The environment `pid` was started with, as `NAME=value`. Only for a process of this user.
/// macOS leaves it out for the programs that belong to the system, such as `/bin/zsh`.
pub fn environment(pid: i32) -> io::Result<Vec<OsString>> {
    #[cfg(target_os = "linux")]
    {
        Ok(texts(&std::fs::read(format!("/proc/{pid}/environ"))?))
    }
    #[cfg(target_os = "macos")]
    {
        started_with(pid).map(|(_, environment)| environment)
    }
}

/// Texts that each end with NUL.
#[cfg(target_os = "linux")]
fn texts(bytes: &[u8]) -> Vec<OsString> {
    use std::os::unix::ffi::OsStringExt;
    let bytes = bytes.strip_suffix(b"\0").unwrap_or(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    let texts = bytes.split(|b| *b == 0);
    texts.map(|it| OsString::from_vec(it.to_vec())).collect()
}

/// Arguments and environment.
#[cfg(target_os = "macos")]
fn started_with(pid: i32) -> io::Result<(Vec<OsString>, Vec<OsString>)> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut limit = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let mut size: libc::c_int = 0;
    let mut length = std::mem::size_of_val(&size);
    // SAFETY: each buffer is writable for the length given with it.
    let read = unsafe {
        let nothing = std::ptr::null_mut();
        let out = (&raw mut size).cast();
        if libc::sysctl(limit.as_mut_ptr(), 2, out, &mut length, nothing, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut bytes = vec![0u8; size.max(4) as usize];
        length = bytes.len();
        let out = bytes.as_mut_ptr().cast();
        if libc::sysctl(name.as_mut_ptr(), 3, out, &mut length, nothing, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        bytes.truncate(length);
        bytes
    };
    // The number of arguments, the path of the program, NULs, the arguments, the environment
    // and after an empty text what the system adds for itself.
    let odd = || io::Error::from(io::ErrorKind::InvalidData);
    let (count, rest) = read.split_first_chunk::<4>().ok_or_else(odd)?;
    let count = i32::from_ne_bytes(*count).max(0) as usize;
    let path = rest.iter().position(|b| *b == 0).ok_or_else(odd)?;
    let pad = rest[path..].iter().take_while(|b| **b == 0).count();
    let mut all = rest[path + pad..].split(|b| *b == 0);
    let words: Vec<_> = all.by_ref().take(count).collect();
    let environment: Vec<_> = all.take_while(|it| !it.is_empty()).collect();
    let own = |list: Vec<&[u8]>| {
        use std::os::unix::ffi::OsStringExt;
        let list = list.into_iter();
        list.map(|it| OsString::from_vec(it.to_vec())).collect()
    };
    Ok((own(words), own(environment)))
}

/// The environment for a new Terminal: that of this process.
pub fn environment_for_terminals() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

/// The short name of what `pid` runs, as a list of processes shows it.
pub fn name(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(name.trim_end().to_owned())
    }
    #[cfg(target_os = "macos")]
    {
        let program = program(pid).ok()?;
        Some(program.file_name()?.to_string_lossy().into_owned())
    }
}

/// The file that `pid` writes its output to. `None` when that is no file. Only for a process of
/// this user.
pub fn output(pid: i32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/fd/1")).ok()
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        const VNODE_PATH: libc::c_int = 2; // PROC_PIDFDVNODEPATHINFO
        const PATH: usize = 176; // vnode_fdinfowithpath.pvip.vip_path
        let file: [u8; 1200] = descriptor(pid, 1, VNODE_PATH)?;
        let path = file[PATH..].split(|b| *b == 0).next()?;
        (!path.is_empty()).then(|| OsString::from_vec(path.to_vec()).into())
    }
}

/// What `<sys/proc_info.h>` tells about one open descriptor. `N` is the size of its struct.
#[cfg(target_os = "macos")]
fn descriptor<const N: usize>(pid: i32, fd: i32, what: libc::c_int) -> Option<[u8; N]> {
    let mut info = [0u8; N];
    let out = info.as_mut_ptr().cast();
    // SAFETY: the buffer is writable for the size given.
    let size = unsafe { libc::proc_pidfdinfo(pid, fd, what, out, N as libc::c_int) };
    (size == N as libc::c_int).then_some(info)
}

/// The TCP sockets of this computer that wait for connections.
pub struct Listening {
    /// As `/proc/<pid>/fd` names them.
    #[cfg(target_os = "linux")]
    sockets: std::collections::HashSet<PathBuf>,
}

impl Listening {
    pub fn now() -> Self {
        #[cfg(target_os = "linux")]
        {
            let mut sockets = std::collections::HashSet::new();
            for table in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
                let table = std::fs::read_to_string(table).unwrap_or_default();
                for line in table.lines().skip(1) {
                    // sl local remote state queues timer retransmits uid timeout inode
                    let f: Vec<&str> = line.split_ascii_whitespace().collect();
                    if let (Some(&"0A"), Some(inode)) = (f.get(3), f.get(9)) {
                        sockets.insert(format!("socket:[{inode}]").into());
                    }
                }
            }
            Self { sockets }
        }
        // There each process is asked for its own.
        #[cfg(target_os = "macos")]
        Self {}
    }

    /// Whether `pid` has one of them open. Only for a process of this user.
    pub fn held_by(&self, pid: i32) -> bool {
        #[cfg(target_os = "linux")]
        {
            let files = std::fs::read_dir(format!("/proc/{pid}/fd"));
            files.into_iter().flatten().flatten().any(|file| {
                std::fs::read_link(file.path()).is_ok_and(|to| self.sockets.contains(&to))
            })
        }
        #[cfg(target_os = "macos")]
        {
            const SOCKET: libc::c_int = 3; // PROC_PIDFDSOCKETINFO
            const KIND: usize = 256; // socket_fdinfo.psi.soi_kind
            const STATE: usize = 344; // socket_fdinfo.psi.soi_proto.pri_tcp.tcpsi_state
            const TCP: i32 = 2; // SOCKINFO_TCP
            const LISTEN: i32 = 1; // TSI_S_LISTEN
            let mut files: Vec<libc::proc_fdinfo> = Vec::with_capacity(64);
            loop {
                let one = std::mem::size_of::<libc::proc_fdinfo>();
                let room = (files.capacity() * one) as libc::c_int;
                let out = files.as_mut_ptr().cast();
                // SAFETY: the buffer is writable for the size given, and the call says how much
                // of it was written.
                let size = unsafe {
                    let list = libc::PROC_PIDLISTFDS;
                    let size = libc::proc_pidinfo(pid, list, 0, out, room).max(0);
                    files.set_len(size as usize / one);
                    size
                };
                // A full list may be a cut one.
                if size < room {
                    break;
                }
                files.clear();
                files.reserve(room as usize / one * 2);
            }
            let socket = |file: &libc::proc_fdinfo| {
                file.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32
                    && descriptor::<792>(pid, file.proc_fd, SOCKET).is_some_and(|it| {
                        let at = |from: usize| {
                            i32::from_ne_bytes([it[from], it[from + 1], it[from + 2], it[from + 3]])
                        };
                        at(KIND) == TCP && at(STATE) == LISTEN
                    })
            };
            files.iter().any(socket)
        }
    }
}

/// One process, and never another one that got its number later.
#[cfg(target_os = "linux")]
pub struct Handle(std::os::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl Handle {
    /// `Unsupported` on a kernel before 5.3.
    pub fn open(pid: i32) -> io::Result<Self> {
        use std::os::fd::{FromRawFd, OwnedFd};
        // SAFETY: no pointers. A new descriptor is ours alone.
        unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
            if fd < 0 {
                let error = io::Error::last_os_error();
                return Err(match error.raw_os_error() {
                    Some(libc::ESRCH) => io::ErrorKind::NotFound.into(),
                    _ => error,
                });
            }
            Ok(Self(OwnedFd::from_raw_fd(fd as i32)))
        }
    }

    /// Whether the signal was sent.
    pub fn signal(&self, signal: i32) -> bool {
        use std::os::fd::AsRawFd;
        let nothing = std::ptr::null::<libc::siginfo_t>();
        let fd = self.0.as_raw_fd();
        // SAFETY: a valid pidfd, no signal info and no flags.
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd, signal, nothing, 0) == 0 }
    }

    /// Whether it ends within `wait`.
    pub fn ended(&self, wait: Duration) -> bool {
        use std::os::fd::AsRawFd;
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let mut poll = libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let time = left.as_millis().min(i32::MAX as u128) as libc::c_int;
            // SAFETY: one initialized pollfd.
            match unsafe { libc::poll(&mut poll, 1, time) } {
                1 => return true,
                _ if left.is_zero() => return false,
                _ => {}
            }
        }
    }
}

impl Handle {
    /// Ask it to end by itself. `false` when it is gone.
    pub fn ask_to_end(&self) -> bool {
        self.signal(libc::SIGTERM)
    }

    /// End it now.
    pub fn kill(&self) -> bool {
        self.signal(libc::SIGKILL)
    }
}

/// One process, and never another one that got its number later. macOS has no way to signal
/// through a handle, so the start is compared right before: numbers come round only after all
/// others were used.
#[cfg(target_os = "macos")]
pub struct Handle {
    pid: i32,
    start: u64,
}

#[cfg(target_os = "macos")]
impl Handle {
    pub fn open(pid: i32) -> io::Result<Self> {
        let start = start(pid).ok_or(io::ErrorKind::NotFound)?;
        Ok(Self { pid, start })
    }

    fn lives(&self) -> bool {
        start(self.pid) == Some(self.start)
    }

    /// Whether the signal was sent.
    pub fn signal(&self, signal: i32) -> bool {
        // SAFETY: no pointers and no conditions.
        self.lives() && unsafe { libc::kill(self.pid, signal) == 0 }
    }

    /// Whether it ends within `wait`.
    pub fn ended(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        while self.lives() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(20)));
        }
        true
    }
}

/// A program and everything it starts, ended together.
pub struct Tree {
    group: i32,
    /// The group was seen empty: another one can have its number now.
    gone: bool,
}

impl Tree {
    /// Call it before the start of what [`Tree::of`] gets. It also keeps a Ctrl+C in the
    /// terminal of this program from the other one.
    pub fn prepare(command: &mut Command) {
        std::os::unix::process::CommandExt::process_group(command, 0);
    }

    pub fn of(child: &Child) -> io::Result<Self> {
        Ok(Self {
            group: child.id() as i32,
            gone: false,
        })
    }

    /// End all of it now. `true` while something was left. A group keeps its number while it
    /// has members, also when its first program has ended.
    pub fn kill(&mut self) -> bool {
        // SAFETY: no pointers.
        if !self.gone && unsafe { libc::kill(-self.group, libc::SIGKILL) } != 0 {
            self.gone = io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        !self.gone
    }
}

/// The first program of the terminal session that this one runs in. It may have ended.
pub fn session_leader() -> Option<i32> {
    // SAFETY: no pointers and no preconditions.
    Some(unsafe { libc::getsid(0) })
}

/// Start `command` so that it outlives this program and its terminal.
pub fn detach(command: &mut Command) {
    let alone = || match unsafe { libc::setsid() } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    // SAFETY: setsid may be called there, and the child accesses no locks.
    unsafe { std::os::unix::process::CommandExt::pre_exec(command, alone) };
}

/// Let `command` take the place of this program. Returns only when that fails.
pub fn replace(command: &mut Command) -> io::Error {
    std::os::unix::process::CommandExt::exec(command)
}

/// What a person who opens an app expects its Terminals to have, as if a shell had started it. A
/// Mac starts apps with a `PATH` that has none of the programs people install, and without a
/// language, so that a shell garbles all but plain letters. Call it before there are threads.
pub fn take_user_environment() {
    #[cfg(target_os = "macos")]
    {
        let set = |name| std::env::var_os(name).is_some_and(|it| !it.is_empty());
        let shell = std::env::var_os("SHELL").filter(|it| !it.is_empty());
        let shell = shell.map(PathBuf::from).or_else(shell_of_user);
        let path = shell
            .as_deref()
            .and_then(|it| path_in(it, Duration::from_secs(5)));
        // SAFETY: the caller has no other threads yet.
        unsafe {
            if let Some(shell) = shell {
                std::env::set_var("SHELL", shell);
            }
            if let Some(path) = path {
                std::env::set_var("PATH", path);
            }
            if !["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(set) {
                std::env::set_var("LANG", "en_US.UTF-8");
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn shell_of_user() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    // SAFETY: the entry stays valid until the next such call, and nothing else runs yet.
    let shell = unsafe {
        let user = libc::getpwuid(libc::getuid());
        if user.is_null() || (*user).pw_shell.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr((*user).pw_shell)
            .to_bytes()
            .to_vec()
    };
    (!shell.is_empty()).then(|| OsString::from_vec(shell).into())
}

/// The `PATH` that `shell` has when a person opens it. Its settings may print anything, start
/// programs that go on, or never end.
#[cfg(any(target_os = "macos", test))]
fn path_in(shell: &std::path::Path, limit: Duration) -> Option<OsString> {
    use std::{io::Read, os::unix::ffi::OsStringExt, process::Stdio};
    const MARK: &[u8] = b"@@ottiri-path@@";
    let mark = String::from_utf8_lossy(MARK);
    let mut command = Command::new(shell);
    command
        .arg("-lic")
        .arg(format!(
            "printf %s {mark}; /usr/bin/printenv PATH; printf %s {mark}"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    detach(&mut command);
    let mut child = command.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let (send, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut said, mut part) = (Vec::new(), [0; 4096]);
        let find = |text: &[u8]| text.windows(MARK.len()).position(|it| it == MARK);
        while let Ok(count @ 1..) = out.read(&mut part) {
            said.extend_from_slice(&part[..count]);
            let from = find(&said).map(|at| at + MARK.len());
            let end = from.and_then(|from| Some(from + find(&said[from..])?));
            if let (Some(from), Some(end)) = (from, end) {
                let _ = send.send(said[from..end].to_vec());
                return;
            }
        }
    });
    let path = answer.recv_timeout(limit).ok();
    let _ = child.kill();
    let _ = child.wait();
    let path = path?.trim_ascii_end().to_vec();
    (!path.is_empty()).then(|| OsString::from_vec(path))
}

/// Let this process have as many files open as it needs. A Mac starts programs with room for
/// 256, which the Terminals of a Host use up.
pub fn many_files() {
    #[cfg(target_os = "macos")]
    // SAFETY: both calls get a valid limit of this process.
    unsafe {
        // OPEN_MAX of the system: it refuses more, although it names no limit.
        const MOST: libc::rlim_t = 10_240;
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            let most = limit.rlim_max.min(MOST);
            if limit.rlim_cur < most {
                limit.rlim_cur = most;
                libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            }
        }
    }
}

/// The shell of a new Terminal when nobody chose one.
pub fn usual_shell() -> PathBuf {
    "/bin/sh".into()
}

/// The shells to choose from, with their names. `SHELL` says it here, so there is no choice.
pub fn shells() -> Vec<(&'static str, PathBuf)> {
    Vec::new()
}

/// Wait for the end of `pid` if this program started it, before it became another one. Without
/// that it would stay as a dead entry. Returns at once when it is no child of ours.
pub fn reap(pid: i32) {
    // SAFETY: no status is asked for.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
}

/// Nanoseconds on a clock that all programs of this computer share and that never goes back.
pub fn shared_clock() -> io::Result<u64> {
    // SAFETY: plain numbers and a writable place for them.
    unsafe {
        let mut now: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    #[test]
    fn the_path_of_a_shell_is_found_whatever_its_settings_print_or_leave_running() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("ottiri-shell-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let shell = |name: &str, settings: &str| {
            let file = folder.join(name);
            let text = format!("#!/bin/sh\n{settings}\nexec /bin/sh -c \"$2\"\n");
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            file
        };
        let talks = shell(
            "talks",
            "echo Welcome; PATH='/a b/bin:/usr/bin:/bin'; export PATH; sleep 20 &",
        );
        let long = Duration::from_secs(10);
        let begun = Instant::now();
        assert_eq!(path_in(&talks, long), Some("/a b/bin:/usr/bin:/bin".into()));
        assert!(begun.elapsed() < long, "it waited for what still runs");
        let hangs = shell("hangs", "sleep 20");
        assert_eq!(path_in(&hangs, Duration::from_millis(300)), None);
        assert_eq!(path_in(&folder.join("missing"), long), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(target_os = "linux")]
    proptest::proptest! {
        /// Bug: a process whose name is not UTF-8, or holds a bracket and spaces, could not be
        /// read.
        #[test]
        fn a_process_is_read_whatever_its_name(
            name in proptest::collection::vec(proptest::prop_oneof![
                3 => proptest::prelude::any::<u8>(),
                1 => proptest::sample::select(b") (".to_vec()),
            ], 0..16),
            (parent, group, session, start) in proptest::prelude::any::<(i32, i32, i32, u64)>(),
        ) {
            let mut line = b"7 (".to_vec();
            line.extend(&name);
            let zeros = "0 ".repeat(15);
            line.extend(format!(") S {parent} {group} {session} {zeros}{start} 0\n").as_bytes());
            let read = Facts { parent, group, session, start, ended: false };
            proptest::prop_assert_eq!(parse(&line), Some(read));
        }
    }

    /// Not a test: what [`child`] runs. macOS does not tell the environment of its own programs.
    #[test]
    #[ignore]
    fn wait_for_the_end_of_the_input() {
        io::copy(&mut io::stdin(), &mut io::sink()).unwrap();
    }

    const WORDS: [&str; 2] = ["--ignored", "wait_for_the_end_of_the_input"];

    /// A program that ends when its input does.
    fn child() -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args(WORDS)
            .env("OTTIRI_TEST_WORD", "a = b")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Bug: on a Mac nothing was known about the processes of another user. The Host then took
    /// a window that was started in a terminal for a program that hides where it runs.
    #[test]
    fn a_process_of_another_user_is_known() {
        let first = facts(1).unwrap();
        assert_eq!((first.parent, first.ended), (0, false));
        assert_eq!(facts(i32::MAX), None);
    }

    #[test]
    fn a_process_is_known_until_it_ends() {
        let me = std::process::id() as i32;
        let mut child = child();
        let pid = child.id() as i32;
        let known = facts(pid).unwrap();
        let ours = facts(me).unwrap();
        assert_eq!(known.parent, me);
        assert_eq!((known.group, known.session), (ours.group, ours.session));
        assert_eq!(start(pid), Some(known.start));
        assert!(!known.ended && all().contains(&pid));
        let handle = Handle::open(pid).unwrap();
        assert!(!handle.ended(Duration::from_millis(30)));
        drop(child.stdin.take());
        assert!(handle.ended(Duration::from_secs(10)));
        // Nobody has waited for it yet.
        assert_eq!(facts(pid).map(|it| it.ended), Some(true));
        assert_eq!(start(pid), None);
        child.wait().unwrap();
        assert_eq!(facts(pid), None);
        assert!(!handle.signal(0));
        assert_eq!(program(pid).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_process_tells_what_it_was_started_with() {
        let mut child = child();
        let pid = child.id() as i32;
        // Between fork and exec it is still this program.
        let end = Instant::now() + Duration::from_secs(10);
        while !arguments(pid).is_ok_and(|it| it.get(1..).is_some_and(|it| it == WORDS)) {
            assert!(Instant::now() < end, "{:?}", arguments(pid));
            std::thread::sleep(Duration::from_millis(5));
        }
        let environment = environment(pid).unwrap();
        assert!(environment.contains(&"OTTIRI_TEST_WORD=a = b".into()));
        assert!(Handle::open(pid).unwrap().signal(libc::SIGKILL));
        child.wait().unwrap();
    }

    #[test]
    fn a_process_tells_its_output_and_whether_it_listens() {
        let me = std::process::id() as i32;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap().join("b1.output");
        let mut child = Command::new("sh")
            .args(["-c", "read line; exit"])
            .stdin(Stdio::piped())
            .stdout(std::fs::File::create(&path).unwrap())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let end = Instant::now() + Duration::from_secs(10);
        while output(pid).as_ref() != Some(&path) {
            assert!(Instant::now() < end, "{:?}", output(pid));
            std::thread::sleep(Duration::from_millis(5));
        }
        // More descriptors than the first question has room for.
        let files: Vec<_> = (0..100)
            .map(|_| std::fs::File::open(&path).unwrap())
            .collect();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(server.local_addr().unwrap()).unwrap();
        let listening = Listening::now();
        assert!(listening.held_by(me));
        assert!(!listening.held_by(pid));
        drop((client, files));
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!((output(pid), name(pid)), (None, None));
    }

    #[test]
    fn the_program_of_a_process_is_the_file_that_runs() {
        use std::os::unix::fs::MetadataExt;
        let id = |path| {
            let file = std::fs::metadata(path).unwrap();
            (file.dev(), file.ino())
        };
        let ours = program(std::process::id() as i32).unwrap();
        assert_eq!(id(ours), id(std::env::current_exe().unwrap()));
    }
}
