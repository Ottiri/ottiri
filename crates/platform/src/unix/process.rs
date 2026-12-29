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
        const ENDED: u32 = 5; // SZOMB
        const ALSO_ENDED: u64 = 1;
        // SAFETY: zero is valid for this struct, and the call writes at most its size.
        let info = unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of_val(&info) as libc::c_int;
            let out = (&raw mut info).cast();
            let written = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, ALSO_ENDED, out, size);
            (written == size).then_some(info)
        }?;
        Some(Facts {
            parent: info.pbi_ppid as i32,
            group: info.pbi_pgid as i32,
            // SAFETY: no conditions. -1 for a process that is gone by now: no session.
            session: unsafe { libc::getsid(pid) },
            start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            ended: info.pbi_status == ENDED,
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
/// replaced or deleted since.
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
            return Err(io::Error::last_os_error());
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

/// The shell of a new Terminal when nobody chose one.
pub fn usual_shell() -> PathBuf {
    "/bin/sh".into()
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
