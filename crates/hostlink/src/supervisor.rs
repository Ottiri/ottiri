//! One thread per Host: connect, handshake, re-attach, publish, park until the link drops,
//! back off, repeat. Every phase watches the run's cancel token.

use crate::cancel::CancelToken;
use crate::dial::{Connection, DialError, Dialer};
use crate::errors::HostErrorHint;
use crate::handle::{Shared, State};
use crate::link::{Link, LinkError};
use crate::pulse::{Pulse, Sign, Watch};
use crate::status::{now_ms, IncompatibleReason, StatusKind};
use crate::version::{classify, Classified};
use ottiri_protocol::build::BuildId;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FIRST_LIST_TIMEOUT: Duration = Duration::from_secs(5);
const OFFLINE_AFTER: u32 = 3;
/// The longest wait for a Host that a person looks at, in units of the schedule, and for how
/// many tries.
const WATCHED_WAIT: u32 = 5;
const WATCHED_TRIES: u32 = 30;
/// How often waits re-check the cancel token and the kick flag.
const POLL: Duration = Duration::from_millis(50);
const REATTACH_RETRIES: u32 = 30;

pub use ottiri_protocol::backoff::{backoff, Backoff};

struct Failure {
    message: String,
    hint: Option<HostErrorHint>,
    /// The reason, the Daemon's version and its build.
    incompatible: Option<(IncompatibleReason, String, Option<BuildId>)>,
}

struct Connected {
    /// Attachments not re-attached yet (the send queue was full).
    left: usize,
    link: Arc<Link>,
    conn: Box<dyn Connection>,
    gen: u64,
    at: Instant,
}

enum Attempt {
    Connected(Connected),
    Failed(Failure),
    Cancelled,
}

enum Parked {
    Stop,
    Closed(String),
}

enum Waited {
    Stop,
    Kick,
    Elapsed,
}

struct Sup {
    sh: Arc<Shared>,
    cancel: CancelToken,
    dialer: Box<dyn Dialer>,
    backoff: Backoff,
    last_gen: u64,
}

pub(crate) fn run(sh: Arc<Shared>, cancel: CancelToken) {
    let route = sh.lock().cfg.route.clone();
    let dialer = match &route {
        crate::config::HostRoute::Relay(d) => Box::new(d.clone()) as Box<dyn Dialer>,
        crate::config::HostRoute::Configured(cfg) => sh.mc.routes.dialer(cfg),
    };
    Sup {
        sh,
        cancel,
        dialer,
        backoff: Backoff::default(),
        last_gen: 0,
    }
    .run();
}

impl Sup {
    fn unit(&self) -> Duration {
        self.sh.mc.backoff_unit
    }

    fn run(&mut self) {
        let mut delay = Duration::ZERO;
        loop {
            if !delay.is_zero() {
                match self.wait(delay) {
                    Waited::Stop => break,
                    Waited::Kick | Waited::Elapsed => {}
                }
            }
            if self.cancel.is_cancelled() {
                break;
            }
            {
                let mut st = self.sh.lock();
                if st.status.status != StatusKind::Incompatible {
                    st.status
                        .set_kind(if self.backoff.failures < OFFLINE_AFTER {
                            StatusKind::Reconnecting
                        } else {
                            StatusKind::Offline
                        });
                }
                st.status.next_retry_at = None;
                self.sh.kick.store(false, Ordering::SeqCst);
                self.sh.publish(&mut st);
            }
            delay = match self.attempt() {
                Attempt::Cancelled => break,
                Attempt::Failed(f) => self.failed(f),
                Attempt::Connected(c) => match self.park(&c) {
                    Parked::Stop => {
                        c.link.close();
                        break;
                    }
                    Parked::Closed(why) => self.ended(c, why),
                },
            };
        }
        // Stopped: drop the link of our last generation (a reset may have fenced it).
        let link = {
            let mut st = self.sh.lock();
            if st.gen == self.last_gen {
                let l = st.link().cloned();
                self.sh.set_link(&mut st, None);
                l
            } else {
                None
            }
        };
        if let Some(l) = link {
            l.close();
        }
    }

    /// Wait until stopped, kicked, or `d` passes. Polls the token and the kick flag:
    /// stopping and kicking never need the `State` lock.
    fn wait(&self, d: Duration) -> Waited {
        let deadline = Instant::now() + d;
        let mut st = self.sh.lock();
        loop {
            if self.cancel.is_cancelled() {
                return Waited::Stop;
            }
            if self.sh.kick.swap(false, Ordering::SeqCst) {
                return Waited::Kick;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Waited::Elapsed;
            }
            st = self.sh.cv.wait_timeout(st, left.min(POLL)).unwrap().0;
        }
    }

    /// A person looks at this Host: it is there again soon after the network is.
    fn hurried(&self, delay: Duration) -> Duration {
        if self.sh.is_watched() && self.backoff.failures <= WATCHED_TRIES {
            delay.min(self.unit() * WATCHED_WAIT)
        } else {
            delay
        }
    }

    fn failed(&mut self, f: Failure) -> Duration {
        let delay = self.backoff.failed(self.unit());
        let mut delay = self.hurried(delay);
        if self.sh.is_watched() {
            // The way to the Relay has waits of its own.
            self.dialer.redial();
        }
        let mut st = self.sh.lock();
        match f.incompatible {
            Some((reason, version, build)) => {
                delay = backoff(u32::MAX, self.unit());
                st.status.set_kind(StatusKind::Incompatible);
                st.status.incompatible_reason = Some(reason);
                st.status.daemon_version = Some(version);
                st.status.daemon_build = build;
            }
            None => {
                st.status
                    .set_kind(if self.backoff.failures < OFFLINE_AFTER {
                        StatusKind::Reconnecting
                    } else {
                        StatusKind::Offline
                    });
                st.status.incompatible_reason = None;
            }
        }
        st.status.last_error = Some(f.message);
        st.status.error_hint = f.hint;
        st.status.protocol = None;
        st.status.daemon_capabilities.clear();
        st.status.next_retry_at = Some(now_ms() + delay.as_millis() as u64);
        self.sh.publish(&mut st);
        delay
    }

    fn ended(&mut self, c: Connected, why: String) -> Duration {
        let up_for = c.at.elapsed();
        drop(c.link);
        // ssh has usually exited with the stream; make sure, and reap it.
        c.conn.end();
        let mut st = self.sh.lock();
        let delay = self
            .backoff
            .ended(up_for, self.sh.mc.stable_after, self.unit());
        let delay = self.hurried(delay);
        self.sh.set_link(&mut st, None);
        st.status
            .set_kind(if self.backoff.failures < OFFLINE_AFTER {
                StatusKind::Reconnecting
            } else {
                StatusKind::Offline
            });
        st.status.last_error = Some(why);
        st.status.error_hint = None;
        st.status.next_retry_at = (!delay.is_zero()).then(|| now_ms() + delay.as_millis() as u64);
        self.sh.publish(&mut st);
        delay
    }

    fn park(&self, c: &Connected) -> Parked {
        // Attachments the adoption could not send yet (queue full): bounded retries.
        let mut left = c.left;
        let mut retry_delay = Duration::from_millis(10);
        let mut retries = 0u32;
        let mut retry_at = Instant::now() + retry_delay;
        let mut pulse = Pulse::default();
        self.sh.check.store(false, Ordering::SeqCst);
        let mut st = self.sh.lock();
        loop {
            if self.cancel.is_cancelled() || st.gen != c.gen {
                return Parked::Stop;
            }
            if st.link_closed {
                return Parked::Closed(
                    st.close_reason
                        .clone()
                        .unwrap_or_else(|| "connection lost".into()),
                );
            }
            if self.sign(&mut pulse, &c.link, &mut st) == Sign::Gone {
                drop(st);
                self.dialer.redial();
                c.link.close();
                return Parked::Closed("the Host stopped answering".into());
            }
            // Fresh identity proof may make previously gated attachments eligible.
            // Preserve the same bounded backpressure retries as ordinary adoption.
            if self.sh.kick.swap(false, Ordering::SeqCst) {
                left = self.sh.reattach_locked(&mut st, c.gen, &c.link);
                retries = 0;
                retry_delay = Duration::from_millis(10);
                retry_at = Instant::now() + retry_delay;
            }
            let now = Instant::now();
            if left > 0 && retry_at <= now {
                left = self.sh.reattach_locked(&mut st, c.gen, &c.link);
                retries += 1;
                if left > 0 && retries >= REATTACH_RETRIES {
                    drop(st);
                    c.link.close();
                    return Parked::Closed(format!(
                        "could not re-attach {left} terminals; reconnecting"
                    ));
                }
                retry_delay = (retry_delay * 2).min(Duration::from_secs(1));
                retry_at = now + retry_delay;
            }
            let mut wait = POLL;
            if left > 0 {
                wait = wait.min(retry_at.saturating_duration_since(now));
            }
            st = self.sh.cv.wait_timeout(st, wait).unwrap().0;
        }
    }

    /// Asks the Host for a sign of life when it is time to, and shows when none comes.
    fn sign(&self, pulse: &mut Pulse, link: &Link, st: &mut State) -> Sign {
        if self.sh.local_host.load(Ordering::SeqCst) {
            return Sign::Alive;
        }
        let watch = match (self.sh.is_watched(), self.dialer.far()) {
            (false, _) => Watch::No,
            (true, false) => Watch::Near,
            (true, true) => Watch::Far,
        };
        let changed = self.sh.check.swap(false, Ordering::SeqCst);
        if changed {
            pulse.check();
        }
        if changed || watch == Watch::Far {
            self.dialer.watch(changed);
        }
        let relay = self.dialer.unanswered();
        let (ask, sign) = pulse.look(
            Instant::now(),
            link.traffic(),
            watch,
            relay,
            self.dialer.full(),
        );
        if ask {
            link.ask();
        }
        st.status.interrupted = sign != Sign::Alive;
        self.sh.publish(st);
        sign
    }

    fn attempt(&mut self) -> Attempt {
        let mc = self.sh.mc.clone();
        let failed = |message: String| {
            Attempt::Failed(Failure {
                message,
                hint: None,
                incompatible: None,
            })
        };
        let dialed = match self.dialer.dial(&self.cancel) {
            Ok(d) => d,
            Err(DialError::Cancelled) => return Attempt::Cancelled,
            Err(DialError::Failed { message, hint, .. }) => {
                return Attempt::Failed(Failure {
                    message,
                    hint,
                    incompatible: None,
                })
            }
        };
        let conn = dialed.conn;
        let gen = self.sh.begin_link(conn.pid());
        self.last_gen = gen;
        let established = Link::establish_with(
            dialed.io,
            mc.ours,
            &mc.desktop_version,
            self.sh.events(gen),
            mc.hello_timeout,
            mc.link_limits,
        );
        let (link, hello, noise) = match established {
            Ok(x) => x,
            Err(_) if self.cancel.is_cancelled() => return Attempt::Cancelled,
            Err(e) => return Attempt::Failed(self.link_failure(&*conn, e)),
        };
        if let Some(n) = noise {
            ottiri_protocol::diag!(
                // Its size only: a login script's output may hold anything, and this line
                // is kept in the Desktop log.
                "ottiri: host {}: ignored {} bytes of output before the handshake",
                self.sh.id,
                n.trim().len()
            );
        }
        if self.cancel.is_cancelled() || !self.dialer.authorized() {
            link.close();
            return Attempt::Cancelled;
        }
        let negotiated = match classify(mc.ours, &hello) {
            Classified::Compatible(negotiated) => negotiated,
            Classified::Incompatible { reason, message } => {
                link.close();
                return Attempt::Failed(Failure {
                    message,
                    hint: None,
                    incompatible: Some((reason, hello.version, hello.build)),
                });
            }
        };
        if !self.sh.wait_first_list(gen, FIRST_LIST_TIMEOUT) {
            link.close();
            if self.cancel.is_cancelled() {
                return Attempt::Cancelled;
            }
            return failed("ottirid sent no terminals list".into());
        }
        let adopted = self.sh.adopt(gen, &link, |st| {
            st.status.set_kind(StatusKind::Connected);
            st.status.daemon_version = Some(hello.version.clone());
            st.status.daemon_build = hello.build.clone();
            st.status.protocol = Some(negotiated);
            st.status.daemon_capabilities = hello.capabilities.clone();
            st.status.last_error = None;
            st.status.error_hint = None;
            st.status.incompatible_reason = None;
            st.status.next_retry_at = None;
        });
        let Some(left) = adopted else {
            link.close();
            if self.cancel.is_cancelled() {
                return Attempt::Cancelled;
            }
            let why = self.sh.lock().close_reason.clone();
            return failed(why.unwrap_or_else(|| "connection lost".into()));
        };
        Attempt::Connected(Connected {
            link,
            conn,
            gen,
            at: Instant::now(),
            left,
        })
    }

    fn link_failure(&self, conn: &dyn Connection, e: LinkError) -> Failure {
        match e {
            LinkError::Incompatible { hello, message } => {
                let reason = match classify(self.sh.mc.ours, &hello) {
                    Classified::Incompatible { reason, .. } => reason,
                    Classified::Compatible(_) => IncompatibleReason::DaemonOlder,
                };
                conn.end();
                Failure {
                    message,
                    hint: None,
                    incompatible: Some((reason, hello.version, hello.build)),
                }
            }
            LinkError::Failed(m) => {
                let d = conn.diagnose(m);
                Failure {
                    message: d.message,
                    hint: d.hint,
                    incompatible: None,
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "supervisor_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {

    use super::*;
    use crate::config::test_host;
    use crate::manager::tests::{script, test_config, Recorder};
    use crate::manager::Manager;
    use crate::status::HostStatus;

    /// The schedule lives in `ottiri_protocol::backoff`; supervision uses it as is.
    #[test]
    fn backoff_schedule() {
        let s: Vec<u64> = (0..8)
            .map(|n| backoff(n, Duration::from_secs(1)).as_secs())
            .collect();
        assert_eq!(s, [1, 2, 4, 8, 16, 32, 60, 60]);
    }

    fn manager_with(sh: &str, rec: Arc<Recorder>) -> (Manager, String) {
        let mut mc = test_config(rec);
        mc.routes = script(sh);
        mc.backoff_unit = Duration::from_millis(10);
        let m = Manager::new(mc);
        let h = test_host("h_ab12cd34", "x");
        m.configure(vec![h]).unwrap();
        (m, "h_ab12cd34".into())
    }

    #[test]
    fn offline_after_three_failures() {
        let rec = Recorder::new();
        let (m, id) = manager_with("exit 1", rec.clone());
        let got = rec.wait_status(|s| s.status == StatusKind::Offline && s.next_retry_at.is_some());
        assert_eq!(got.host, id);
        let kinds: Vec<StatusKind> = rec.statuses().iter().map(|s| s.status).collect();
        let first_offline = kinds
            .iter()
            .position(|k| *k == StatusKind::Offline)
            .unwrap();
        assert!(kinds[..first_offline]
            .iter()
            .all(|k| *k == StatusKind::Reconnecting));
        // Three failed attempts published their retry while still reconnecting.
        let retries = rec
            .statuses()
            .iter()
            .filter(|s| s.status == StatusKind::Reconnecting && s.next_retry_at.is_some())
            .count();
        assert_eq!(retries, 2, "{kinds:?}");
        m.shutdown();
    }

    #[test]
    fn stderr_tail_is_last_error() {
        let rec = Recorder::new();
        let (m, _) = manager_with(
            "echo 'Permission denied (publickey).' >&2; exit 255",
            rec.clone(),
        );
        let s = rec.wait_status(|s| s.last_error.is_some());
        assert!(
            s.last_error
                .as_deref()
                .unwrap()
                .contains("Permission denied (publickey)."),
            "{s:?}"
        );
        assert_eq!(s.error_hint, Some(HostErrorHint::PermissionDenied));
        m.shutdown();
    }

    fn pid_alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    #[test]
    fn stop_kills_child() {
        let rec = Recorder::new();
        let (m, id) = manager_with("exec sleep 1000", rec.clone());
        let h = m.host(&id).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            if let Some(p) = h.child_pid() {
                break p;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(pid_alive(pid));
        let start = Instant::now();
        m.shutdown();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!pid_alive(pid), "child {pid} survived");
    }

    #[test]
    fn kick_retries_now() {
        let rec = Recorder::new();
        let mut mc = test_config(rec.clone());
        mc.routes = script("exit 1");
        mc.backoff_unit = Duration::from_secs(60);
        let m = Manager::new(mc);
        let h = test_host("h_ab12cd34", "x");
        m.configure(vec![h]).unwrap();
        let failed = |s: &HostStatus| s.next_retry_at.is_some();
        rec.wait_status(failed);
        let n = rec.statuses().iter().filter(|s| failed(s)).count();
        let start = Instant::now();
        m.host("h_ab12cd34").unwrap().kick();
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if rec.statuses().iter().filter(|s| failed(s)).count() > n {
                break;
            }
            assert!(Instant::now() < deadline, "no retry after the kick");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(start.elapsed() < Duration::from_millis(500));
        m.shutdown();
    }
}
