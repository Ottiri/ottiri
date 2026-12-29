//! Looks at what agents left running when their turns ended ([`ottiri_core::background`]): one
//! worker thread, asleep while there is nothing to watch.
//!
//! Claude Code runs each shell and monitor in a session of its own below itself. A shell writes
//! to `…/tasks/<id>.output`, which names the task; a monitor writes into a pipe, and its command
//! line holds the command.

use super::registry::Daemon;
#[cfg(windows)]
use ottiri_core::background::Seen;
#[cfg(windows)]
use ottiri_protocol::msg::BackgroundTask;
use std::collections::HashMap;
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

#[cfg(unix)]
#[path = "background/unix.rs"]
mod system;
#[cfg(unix)]
pub(super) use system::look;

/// Nothing is seen here yet, so an agent waits for none of its tasks.
#[cfg(windows)]
pub(super) fn look(_: u32, tasks: &[BackgroundTask]) -> (Vec<(String, Seen)>, bool) {
    let gone = |task: &BackgroundTask| (task.id.clone(), Seen::default());
    (tasks.iter().map(gone).collect(), false)
}
