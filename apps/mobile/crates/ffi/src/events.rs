//! The one thread that calls into JavaScript. Changes mark the snapshot dirty; the
//! dispatcher builds the latest snapshot and hands it to the listener, at most once per
//! `coalesce`. It is never called under a lock, nor from a Connector, session or IO thread.
//! A listener that fails (a stale handle after a reload) is dropped.

use crate::types::RingSnapshot;
use crate::RingListener;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

struct St {
    listener: Option<Arc<dyn RingListener>>,
    dirty: bool,
    stop: bool,
    /// Bumped by every listener change, so a listener replaced while a call was being
    /// prepared is not called.
    epoch: u64,
    lease: u64,
}

pub(crate) struct Dispatcher {
    st: Mutex<St>,
    cv: Condvar,
}

fn lk(m: &Mutex<St>) -> std::sync::MutexGuard<'_, St> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Dispatcher {
    /// Starts the thread. `snapshot` builds the current snapshot (`None`: the owner is
    /// gone); it must not call out.
    pub(crate) fn start(
        listener: Arc<dyn RingListener>,
        coalesce: Duration,
        snapshot: Box<dyn Fn() -> Option<RingSnapshot> + Send>,
    ) -> Arc<Dispatcher> {
        let d = Arc::new(Dispatcher {
            st: Mutex::new(St {
                listener: Some(listener),
                dirty: false,
                stop: false,
                epoch: 0,
                lease: 1,
            }),
            cv: Condvar::new(),
        });
        let w = Arc::downgrade(&d);
        let _ = std::thread::Builder::new()
            .name("ottiri-ffi-events".into())
            .spawn(move || run(w, coalesce, snapshot));
        d
    }

    pub(crate) fn changed(&self) {
        let mut st = lk(&self.st);
        st.dirty = true;
        self.cv.notify_all();
    }

    /// A new listener (the app opened the store again). The old one is never called again.
    pub(crate) fn set_listener_for_lease(
        &self,
        lease: u64,
        listener: Option<Arc<dyn RingListener>>,
    ) {
        let old = {
            let mut st = lk(&self.st);
            if lease < st.lease {
                return;
            }
            st.lease = lease;
            st.epoch += 1;
            st.dirty = true;
            std::mem::replace(&mut st.listener, listener)
        };
        self.cv.notify_all();
        drop(old); // Foreign listener destruction never happens under the dispatcher lock.
    }

    pub(crate) fn has_listener(&self) -> bool {
        lk(&self.st).listener.is_some()
    }

    pub(crate) fn stop(&self) {
        let mut st = lk(&self.st);
        st.stop = true;
        let old = st.listener.take();
        drop(st);
        self.cv.notify_all();
        drop(old);
    }
}

fn run(
    d: Weak<Dispatcher>,
    coalesce: Duration,
    snapshot: Box<dyn Fn() -> Option<RingSnapshot> + Send>,
) {
    let mut last: Option<Instant> = None;
    loop {
        let Some(disp) = d.upgrade() else { return };
        // Wait for a change.
        {
            let mut st = lk(&disp.st);
            loop {
                if st.stop {
                    return;
                }
                if st.dirty && st.listener.is_some() {
                    break;
                }
                st = disp
                    .cv
                    .wait_timeout(st, Duration::from_secs(1))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                if Arc::strong_count(&disp) == 1 {
                    return;
                }
            }
        }
        // At most one call per `coalesce`.
        if let Some(t) = last {
            let next = t + coalesce;
            let now = Instant::now();
            if now < next {
                std::thread::sleep(next - now);
            }
        }
        let (listener, epoch) = {
            let mut st = lk(&disp.st);
            if st.stop {
                return;
            }
            st.dirty = false;
            (st.listener.clone(), st.epoch)
        };
        let Some(listener) = listener else { continue };
        let Some(snap) = snapshot() else {
            return;
        };
        last = Some(Instant::now());
        // Revocable until the last moment: a listener replaced or disposed while the
        // snapshot was being built is not called. (The JS side checks again when the call
        // runs on its thread; see app/src/ring/native.ts.) Disposal never waits for a call
        // in progress.
        let still = {
            let st = lk(&disp.st);
            st.epoch == epoch && !st.stop
        };
        drop(disp);
        if !still {
            continue;
        }
        if listener.on_snapshot(snap).is_err() {
            if let Some(disp) = d.upgrade() {
                let old = {
                    let mut st = lk(&disp.st);
                    if st.epoch == epoch {
                        st.listener.take()
                    } else {
                        None
                    }
                };
                drop(old);
            }
        }
    }
}
