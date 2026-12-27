//! Looks at what agents left running when their turns ended ([`ottiri_core::background`]): one
//! worker thread, asleep while there is nothing to watch.
//!
//! Claude Code runs each shell and monitor in a session of its own below itself. A shell writes
//! to `…/tasks/<id>.output`, which names the task; a monitor writes into a pipe, and its command
//! line holds the command.

use super::orphans::stat_fields;
use super::registry::Daemon;
use ottiri_core::background::{runs, test_run, Seen};
use ottiri_protocol::msg::BackgroundTask;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Something that only stays on is looked at this many times less often: only its end matters.
const RARELY: u32 = 5;

#[derive(Default)]
struct Queue {
    due: HashMap<Uuid, Instant>,
    stop: bool,
}

struct Inner {
    poll: Duration,
    queue: Mutex<Queue>,
    cv: Condvar,
    daemon: OnceLock<Weak<Daemon>>,
}

pub(crate) struct Backgrounds {
    inner: Arc<Inner>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

fn lock(m: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Backgrounds {
    pub fn new(poll: Duration) -> Backgrounds {
        Backgrounds {
            inner: Arc::new(Inner {
                poll,
                queue: Mutex::default(),
                cv: Condvar::new(),
                daemon: OnceLock::new(),
            }),
            worker: Mutex::new(None),
        }
    }

    /// Serves `d` from now on: starts the worker.
    pub fn bind(&self, d: Weak<Daemon>) {
        if self.inner.daemon.set(d).is_err() {
            return;
        }
        let inner = self.inner.clone();
        let started = std::thread::Builder::new()
            .name("backgrounds".into())
            .spawn(move || inner.run());
        match started {
            Ok(h) => *self.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(h),
            Err(e) => crate::log!("ERROR", "cannot start the background worker: {e}"),
        }
    }

    /// Look at what `terminal` left running, now and until it is over. Takes no other lock.
    pub fn watch(&self, terminal: Uuid) {
        lock(&self.inner.queue).due.insert(terminal, Instant::now());
        self.inner.cv.notify_all();
    }

    /// Stops the worker and waits for it.
    pub fn stop(&self) {
        lock(&self.inner.queue).stop = true;
        self.inner.cv.notify_all();
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = worker {
            let _ = h.join();
        }
    }
}

impl Inner {
    fn run(&self) {
        let mut q = lock(&self.queue);
        while !q.stop {
            let now = Instant::now();
            let next = q.due.iter().min_by_key(|(_, at)| **at);
            let Some((id, at)) = next.map(|(id, at)| (*id, *at)) else {
                q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if at > now {
                let waited = self.cv.wait_timeout(q, at - now);
                q = waited.unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            q.due.remove(&id);
            drop(q);
            let again = self.look(id);
            q = lock(&self.queue);
            if let Some(after) = again {
                // A turn that ended meanwhile asked for an earlier look.
                q.due.entry(id).or_insert(Instant::now() + after);
            }
        }
    }

    /// When to look again, if at all.
    fn look(&self, id: Uuid) -> Option<Duration> {
        let d = self.daemon.get()?.upgrade()?;
        let t = d.reg.lock().unwrap().terminals.get(&id).cloned()?;
        let works = t.look_at_background(&d)?;
        Some(if works { self.poll } else { self.poll * RARELY })
    }
}

#[derive(Clone, Copy)]
struct Process {
    pid: i32,
    session: i32,
}

/// The live processes of this computer, by their parent.
fn processes() -> HashMap<i32, Vec<Process>> {
    let mut children: HashMap<i32, Vec<Process>> = HashMap::new();
    let all = std::fs::read_dir("/proc");
    for pid in all.into_iter().flatten().flatten() {
        let pid = pid.file_name().to_str().and_then(|n| n.parse().ok());
        let Some((pid, f)) = pid.and_then(|pid: i32| Some((pid, stat_fields(pid)?))) else {
            continue;
        };
        let number = |at: usize| -> Option<i32> { f.get(at).and_then(|n| n.parse().ok()) };
        if let (Some(parent), Some(session), false) = (number(1), number(3), f[0] == "Z") {
            let process = Process { pid, session };
            children.entry(parent).or_default().push(process);
        }
    }
    children
}

/// Those below `root`.
fn below(children: &HashMap<i32, Vec<Process>>, root: i32) -> Vec<Process> {
    let of = |parent: i32| children.get(&parent).into_iter().flatten().copied();
    let mut found: Vec<Process> = of(root).collect();
    let mut at = 0;
    // The table is read piece by piece: a number that was used again could close a circle.
    while at < found.len() && found.len() < 100_000 {
        let next = of(found[at].pid);
        found.extend(next);
        at += 1;
    }
    found
}

fn argv(pid: i32) -> Vec<String> {
    let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let words = line.split(|b| *b == 0).filter(|w| !w.is_empty());
    words
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect()
}

/// The inodes of the TCP sockets of this computer that listen.
fn listening() -> HashSet<String> {
    let mut found = HashSet::new();
    for table in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
        let table = std::fs::read_to_string(table).unwrap_or_default();
        for line in table.lines().skip(1) {
            // sl local remote state queues timer retransmits uid timeout inode
            let f: Vec<&str> = line.split_ascii_whitespace().collect();
            if let (Some(&"0A"), Some(inode)) = (f.get(3), f.get(9)) {
                found.insert(format!("socket:[{inode}]"));
            }
        }
    }
    found
}

fn holds(pid: i32, sockets: &HashSet<String>) -> bool {
    let files = std::fs::read_dir(format!("/proc/{pid}/fd"));
    files.into_iter().flatten().flatten().any(|file| {
        let link = std::fs::read_link(file.path());
        link.is_ok_and(|to| to.to_str().is_some_and(|to| sockets.contains(to)))
    })
}

fn is_shell(pid: i32) -> bool {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    matches!(name.trim_end(), "sh" | "bash" | "zsh" | "dash" | "fish")
}

/// Whether `pid` is the process of `task`.
fn is_task(pid: i32, task: &BackgroundTask) -> bool {
    let output = std::fs::read_link(format!("/proc/{pid}/fd/1")).ok();
    let name = format!("{}.output", task.id);
    if output.is_some_and(|to| to.file_name().is_some_and(|n| *n == *name)) {
        return true;
    }
    let command = task.command.as_deref().unwrap_or_default();
    task.kind == "monitor" && runs(&argv(pid).join(" "), command)
}

/// What is seen of `tasks` below the agent's Terminal process `root`, and whether another shell
/// of the agent runs.
pub(super) fn look(root: u32, tasks: &[BackgroundTask]) -> (Vec<(String, Seen)>, bool) {
    let children = processes();
    let all = below(&children, root as i32);
    let leaders: Vec<i32> = all
        .iter()
        .filter(|p| p.pid == p.session)
        .map(|p| p.pid)
        .collect();
    let sockets = match tasks.is_empty() {
        true => HashSet::new(),
        false => listening(),
    };
    let mut taken = HashSet::new();
    let mut seen = Vec::new();
    for task in tasks {
        let leader = leaders.iter().find(|p| is_task(**p, task));
        let Some(&leader) = leader.filter(|p| taken.insert(**p)) else {
            seen.push((task.id.clone(), Seen::default()));
            continue;
        };
        let own = below(&children, leader);
        // A process that was left by its parent still belongs to the session.
        let left = all.iter().filter(|p| p.session == leader).map(|p| p.pid);
        let members: HashSet<i32> = own.iter().map(|p| p.pid).chain(left).collect();
        // Not a helper in a session of its own: the daemon of a build tool listens too.
        let mut serves = all.iter().filter(|p| p.session == leader);
        let listens = serves.any(|p| holds(p.pid, &sockets));
        // The shell holds the whole line: a build before a server says nothing about the server.
        let mut others = members.iter().filter(|p| **p != leader);
        let tests = listens && others.any(|p| test_run(&argv(*p)));
        let it = Seen {
            runs: true,
            listens,
            tests,
        };
        seen.push((task.id.clone(), it));
    }
    let mut others = leaders.iter().filter(|p| !taken.contains(p));
    let shells = others.any(|p| is_shell(*p));
    (seen, shells)
}
